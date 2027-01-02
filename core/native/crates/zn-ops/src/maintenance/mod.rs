//! Library maintenance: tag rename/merge/delete/prune, trash/erase, and attachment file rename planning & execution.
//! Exact parity with `core/src/maintenance/{tags,erase,rename-files}.ts`, portable across native and `wasm32-unknown-unknown`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};
use zn_base::html::strip_html;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::util::format_iso_utc;
use zn_base::util::venue::venue_of;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::rename_file;
use zn_db::files::storage::same_on_disk;
use zn_db::files::zotmoov::title_after_rename;

pub const USER_LIBRARY: i64 = 1;
pub const RELATIVE_PREFIX: &str = "attachments:";
const KEY_CHARS: &[u8] = b"23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";
const RELATION_PREDICATE: &str = "dc:relation";
const JUNK_FILES: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini"];

static KEY_COUNTER: AtomicU64 = AtomicU64::new(1);

// -----------------------------------------------------------------------------
// Portable time, key generation, and path helpers
// -----------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(target_arch = "wasm32")]
pub fn now_ms() -> i64 {
    0
}

pub fn default_now_iso() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        format_iso_utc(now_ms())
    }
    #[cfg(target_arch = "wasm32")]
    {
        "1970-01-01T00:00:00Z".to_owned()
    }
}

pub(crate) fn generate_key() -> String {
    let seq = KEY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut x = seq
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(now_ms() as u64);
    let stack_salt = (&x as *const u64 as usize) as u64;
    x ^= stack_salt.rotate_left(17);
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let idx = (x as usize) % KEY_CHARS.len();
        out.push(KEY_CHARS[idx] as char);
    }
    out
}

pub(crate) fn with_tx<T>(db: &dyn SqlBackend, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
    db.begin_transaction()?;
    match f() {
        Ok(v) => {
            db.commit()?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

fn sql_placeholders(n: usize) -> String {
    let mut s = String::with_capacity(n.saturating_mul(2));
    for i in 0..n {
        if i > 0 {
            s.push(',');
        }
        s.push('?');
    }
    s
}

fn is_win_platform() -> bool {
    cfg!(windows)
}

fn has_drive_prefix(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn normalize_lexical(raw: &str) -> String {
    let mut p = raw.replace('\\', "/");
    if let Some(stripped) = p.strip_prefix("//?/") {
        p = stripped.to_owned();
    }
    let is_abs = p.starts_with('/') || has_drive_prefix(&p);
    #[cfg(not(target_arch = "wasm32"))]
    if !is_abs {
        if let Ok(cwd) = std::env::current_dir() {
            let base = cwd.to_string_lossy().replace('\\', "/");
            p = format!("{}/{}", base.trim_end_matches('/'), p);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = is_abs;

    let (root, rest) = if has_drive_prefix(&p) {
        let drive = &p[..2];
        let after = &p[2..];
        let prefix = if after.starts_with('/') {
            format!("{drive}/")
        } else {
            drive.to_owned()
        };
        (prefix, after.trim_start_matches('/'))
    } else if p.starts_with("//") {
        ("//".to_owned(), p.trim_start_matches('/'))
    } else if let Some(after) = p.strip_prefix('/') {
        ("/".to_owned(), after)
    } else {
        (String::new(), p.as_str())
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if !stack.is_empty() && *stack.last().unwrap() != ".." {
                stack.pop();
            } else if root.is_empty() {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }
    if root.is_empty() {
        stack.join("/")
    } else {
        format!("{root}{}", stack.join("/"))
    }
}

fn fold_case_path(p: &str) -> String {
    if is_win_platform() {
        p.to_lowercase()
    } else {
        p.to_owned()
    }
}

/// Path of `file` below `dir` with forward slashes, or `None` when `file` is not strictly inside `dir`.
pub fn relative_under(file: &str, dir: &str) -> Option<String> {
    let f = normalize_lexical(file);
    let mut d = normalize_lexical(dir);
    while d.len() > 1 && d.ends_with('/') && !(d.len() == 3 && has_drive_prefix(&d)) {
        d.pop();
    }
    if d.is_empty() {
        return None;
    }
    let ff = fold_case_path(&f);
    let fd = fold_case_path(&d);
    if fd == "/" {
        return if ff.starts_with('/') && ff.len() > 1 {
            Some(f[1..].to_owned())
        } else {
            None
        };
    }
    if fd.ends_with('/') {
        // e.g., C:/
        if ff.len() > fd.len() && ff.starts_with(&fd) {
            return Some(f[d.len()..].to_owned());
        }
        return None;
    }
    if ff.len() <= fd.len() + 1 {
        return None;
    }
    let prefix = format!("{fd}/");
    if ff.starts_with(&prefix) {
        Some(f[d.len() + 1..].to_owned())
    } else {
        None
    }
}

/// True when `file` is strictly inside `dir` (path comparison only; case-insensitive on Windows).
pub fn is_inside(file: &str, dir: &str) -> bool {
    relative_under(file, dir).is_some()
}

pub(crate) fn path_dirname(p: &str) -> &str {
    let trimmed = p.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(0) => &trimmed[..1],
        Some(idx) => {
            if idx == 2 && has_drive_prefix(trimmed) {
                &trimmed[..3]
            } else {
                &trimmed[..idx]
            }
        }
        None => ".",
    }
}

pub(crate) fn path_basename(p: &str) -> &str {
    let trimmed = p.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

pub(crate) fn path_extname(p: &str) -> &str {
    let base = path_basename(p);
    match base.rfind('.') {
        Some(idx) if idx > 0 => &base[idx..],
        _ => "",
    }
}

pub(crate) fn path_join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir == "." {
        return name.to_owned();
    }
    #[cfg(windows)]
    let sep = if dir.contains('\\') || !dir.contains('/') { '\\' } else { '/' };
    #[cfg(not(windows))]
    let sep = '/';
    let clean_dir = dir.trim_end_matches(['/', '\\']);
    let clean_name = name.trim_start_matches(['/', '\\']);
    format!("{clean_dir}{sep}{clean_name}")
}

pub fn resolve_stored_path(raw: Option<&str>, base_dir: Option<&str>) -> Option<String> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    if !raw.starts_with(RELATIVE_PREFIX) {
        return Some(raw.to_owned());
    }
    let b = base_dir?;
    if b.is_empty() {
        return None;
    }
    let rel = raw[RELATIVE_PREFIX.len()..].replace('\\', "/");
    let full = path_join(b, &rel);
    if relative_under(&full, b).is_none() {
        None
    } else {
        Some(full)
    }
}

pub fn to_stored_path(abs: &str, base_dir: Option<&str>) -> String {
    if abs.starts_with(RELATIVE_PREFIX) {
        return abs.to_owned();
    }
    if let Some(b) = base_dir
        && let Some(rel) = relative_under(abs, b)
    {
        return format!("{RELATIVE_PREFIX}{rel}");
    }
    abs.to_owned()
}

// -----------------------------------------------------------------------------
// Shared DB helpers (libraries, relations, derived columns, search index)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct LibraryInfo {
    pub group_id: Option<i64>,
    pub name: String,
    pub editable: bool,
    pub files_editable: bool,
}

pub(crate) fn get_library(db: &dyn SqlBackend, id: i64) -> CoreResult<Option<LibraryInfo>> {
    let rows = db.query_rows(
        "SELECT group_id, name, editable, files_editable FROM libraries WHERE id = ?",
        &[SqlValue::Integer(id)],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(LibraryInfo {
        group_id: r.get_i64("group_id"),
        name: r.get_str("name").unwrap_or("").to_owned(),
        editable: r.get_i64("editable").unwrap_or(0) != 0,
        files_editable: r.get_i64("files_editable").unwrap_or(0) != 0,
    }))
}

pub fn library_of_item(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<i64>> {
    let rows = db.query_rows(
        "SELECT library_id AS id FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("id")))
}

pub fn library_of_collection(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<i64>> {
    let rows = db.query_rows(
        "SELECT library_id AS id FROM collections WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("id")))
}

pub fn assert_writable(db: &dyn SqlBackend, library_id: i64) -> CoreResult<()> {
    if library_id == USER_LIBRARY {
        return Ok(());
    }
    let Some(lib) = get_library(db, library_id)? else {
        return Err(CoreError::http(404, "library not found"));
    };
    if !lib.editable {
        return Err(CoreError::http(403, format!("\"{}\" is a read-only library", lib.name)));
    }
    Ok(())
}

pub fn assert_files_writable(db: &dyn SqlBackend, library_id: i64) -> CoreResult<()> {
    if library_id == USER_LIBRARY {
        return Ok(());
    }
    assert_writable(db, library_id)?;
    let lib = get_library(db, library_id)?
        .ok_or_else(|| CoreError::http(404, "library not found"))?;
    if !lib.files_editable {
        return Err(CoreError::http(
            403,
            format!("\"{}\" does not allow file changes", lib.name),
        ));
    }
    Ok(())
}

pub fn assert_item_writable(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    if let Some(lib) = library_of_item(db, item_key)? {
        assert_writable(db, lib)?;
    }
    Ok(())
}

fn local_uri_base(db: &dyn SqlBackend) -> CoreResult<String> {
    let rows = db.query_rows("SELECT value FROM meta WHERE name = 'library_key'", &[])?;
    let key = if let Some(k) = rows.first().and_then(|r| r.get_str("value")).filter(|s| !s.is_empty()) {
        k.to_owned()
    } else {
        let k = generate_key();
        db.execute(
            "INSERT INTO meta(name, value) VALUES('library_key', ?)",
            &[SqlValue::Text(k.clone())],
        )?;
        k
    };
    Ok(format!("http://zotero.org/users/local/{key}"))
}

pub(crate) fn library_uri_base(db: &dyn SqlBackend, library_id: i64) -> CoreResult<String> {
    if library_id != USER_LIBRARY {
        if let Some(g) = get_library(db, library_id)?.and_then(|l| l.group_id) {
            return Ok(format!("http://zotero.org/groups/{g}"));
        }
    }
    if let Ok(rows) = db.query_rows("SELECT value FROM sync_state WHERE name = 'web_user_id'", &[]) {
        if let Some(uid) = rows.first().and_then(|r| r.get_str("value"))
            && !uid.is_empty()
            && uid.bytes().all(|b| b.is_ascii_digit())
        {
            return Ok(format!("http://zotero.org/users/{uid}"));
        }
    }
    local_uri_base(db)
}

pub(crate) fn library_uri_bases(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<String>> {
    let canonical = library_uri_base(db, library_id)?;
    let mut out = vec![canonical];
    if library_id == USER_LIBRARY {
        let local = local_uri_base(db)?;
        if !out.contains(&local) {
            out.push(local);
        }
    }
    Ok(out)
}

pub(crate) fn item_uri(db: &dyn SqlBackend, library_id: i64, key: &str) -> CoreResult<String> {
    Ok(format!("{}/items/{key}", library_uri_base(db, library_id)?))
}

pub(crate) fn uri_key(uri: &str) -> Option<&str> {
    let idx = uri.rfind("/items/")?;
    let tail = &uri[idx + "/items/".len()..];
    if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
        Some(tail)
    } else {
        None
    }
}

pub(crate) fn relation_uris_from_map(data: &Map<String, Value>, predicate: &str) -> Vec<String> {
    let Some(rels) = data.get("relations").and_then(Value::as_object) else {
        return Vec::new();
    };
    match rels.get(predicate) {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn items_relating_to(db: &dyn SqlBackend, key: &str) -> CoreResult<Vec<String>> {
    let lib = library_of_item(db, key)?.unwrap_or(USER_LIBRARY);
    let rows = db.query_rows(
        "SELECT key, data FROM items WHERE library_id = ? AND key <> ? AND instr(data, ?) > 0",
        &[
            SqlValue::Integer(lib),
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(format!("/items/{key}")),
        ],
    )?;
    let mut out = Vec::new();
    for r in rows {
        let Some(k) = r.get_str("key") else {
            continue;
        };
        let Some(data_str) = r.get_str("data") else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(data_str) else {
            continue;
        };
        if relation_uris_from_map(&map, RELATION_PREDICATE)
            .iter()
            .any(|u| uri_key(u) == Some(key))
        {
            out.push(k.to_owned());
        }
    }
    Ok(out)
}

fn set_relations_in_tx(
    db: &dyn SqlBackend,
    key: &str,
    uris: &[String],
    now: &str,
) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT data FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(data_str) = rows.first().and_then(|r| r.get_str("data")) else {
        return Ok(());
    };
    let mut map: Map<String, Value> = serde_json::from_str(data_str)?;
    let mut relations = map
        .get("relations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if uris.is_empty() {
        relations.remove(RELATION_PREDICATE);
    } else if uris.len() == 1 {
        relations.insert(RELATION_PREDICATE.to_owned(), Value::String(uris[0].clone()));
    } else {
        relations.insert(
            RELATION_PREDICATE.to_owned(),
            Value::Array(uris.iter().cloned().map(Value::String).collect()),
        );
    }
    map.insert("relations".to_owned(), Value::Object(relations));
    map.insert("dateModified".to_owned(), Value::String(now.to_owned()));
    let json = serde_json::to_string(&Value::Object(map))?;
    db.execute(
        "UPDATE items SET data = ?, date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(json),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(())
}

pub(crate) fn change_related_in_tx(
    db: &dyn SqlBackend,
    key: &str,
    others: &[String],
    add: bool,
    now: &str,
) -> CoreResult<()> {
    let exists = !db
        .query_rows("SELECT 1 FROM items WHERE key = ?", &[SqlValue::Text(key.to_owned())])?
        .is_empty();
    if !exists {
        return Err(CoreError::http(404, "item not found"));
    }
    let lib = library_of_item(db, key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;
    for k in others {
        if k == key {
            return Err(CoreError::http(400, "an item cannot be related to itself"));
        }
        let other_lib = library_of_item(db, k)?;
        if add && other_lib.is_none() {
            return Err(CoreError::http(404, format!("item not found: {k}")));
        }
        if add && other_lib != Some(lib) {
            return Err(CoreError::http(400, format!("item {k} is in another library")));
        }
    }

    let apply = |from: &str, to: &str| -> CoreResult<()> {
        let rows = db.query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(from.to_owned())],
        )?;
        let Some(data_str) = rows.first().and_then(|r| r.get_str("data")) else {
            return Ok(());
        };
        let map: Map<String, Value> = serde_json::from_str(data_str)?;
        let uris = relation_uris_from_map(&map, RELATION_PREDICATE);
        let has = uris.iter().any(|u| uri_key(u) == Some(to));
        if add && !has {
            let mut next = uris;
            next.push(item_uri(db, lib, to)?);
            set_relations_in_tx(db, from, &next, now)?;
        } else if !add && has {
            let next: Vec<String> = uris
                .into_iter()
                .filter(|u| uri_key(u) != Some(to))
                .collect();
            set_relations_in_tx(db, from, &next, now)?;
        }
        Ok(())
    };

    for k in others {
        apply(key, k)?;
        if library_of_item(db, k)? == Some(lib) {
            apply(k, key)?;
        }
    }
    Ok(())
}

pub(crate) fn parse_year(date: Option<&str>) -> Option<i64> {
    let s = date?;
    let b = s.as_bytes();
    let mut i = 0;
    while i + 4 <= b.len() {
        let prev_ok = i == 0 || !b[i - 1].is_ascii_digit();
        let next_ok = i + 4 == b.len() || !b[i + 4].is_ascii_digit();
        if prev_ok && next_ok && b[i..i + 4].iter().all(u8::is_ascii_digit) {
            if let Ok(y) = s[i..i + 4].parse::<i64>() {
                return Some(y);
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn creators_summary(creators: Option<&[Value]>) -> String {
    let Some(list) = creators else {
        return String::new();
    };
    if list.is_empty() {
        return String::new();
    }
    let authors: Vec<&Map<String, Value>> = list
        .iter()
        .filter_map(Value::as_object)
        .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .collect();
    let all_objs: Vec<&Map<String, Value>> = if authors.is_empty() {
        list.iter().filter_map(Value::as_object).collect()
    } else {
        authors
    };
    let names: Vec<String> = all_objs
        .into_iter()
        .filter_map(|c| {
            let raw = c
                .get("lastName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    c.get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    c.get("firstName")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })?;
            Some(raw.to_owned())
        })
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

pub(crate) struct DerivedColumns {
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
    pub publication: Option<String>,
}

pub(crate) fn derive_columns(data: &Map<String, Value>) -> DerivedColumns {
    let mut title = data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    if title.is_empty() && item_type == "note" {
        if let Some(note) = data.get("note").and_then(Value::as_str) {
            let stripped = strip_html(note);
            title = stripped.chars().take(120).collect();
        }
    }
    let creators = data.get("creators").and_then(Value::as_array).map(Vec::as_slice);
    let date_field = zn_base::schema::field_for(item_type, "date").unwrap_or("date");
    let date = data
        .get(date_field)
        .or_else(|| data.get("date"))
        .and_then(Value::as_str);
    DerivedColumns {
        title,
        creators_summary: creators_summary(creators),
        year: parse_year(date),
        publication: venue_of(data, None),
    }
}

/// Refresh search within the caller's maintenance transaction.
pub fn index_item(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    zn_search::search::fts::index_item_in_transaction(db, key)
}

// -----------------------------------------------------------------------------
// Tag maintenance (`core/src/maintenance/tags.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagRenameReport {
    pub items: usize,
    pub merged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagDeleteReport {
    pub tags: usize,
    pub items: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagCount {
    pub tag: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagColor {
    pub name: String,
    pub color: String,
    pub position: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagPruneReport {
    pub colors_removed: usize,
}

fn is_valid_hex_color(c: &str) -> bool {
    let Some(hex) = c.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 3 || hex.len() == 6) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn get_tag_colors(db: &dyn SqlBackend) -> CoreResult<Vec<TagColor>> {
    let rows = db.query_rows("SELECT value FROM meta WHERE name = 'tagColors'", &[])?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("value")) else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_str::<Vec<TagColor>>(raw).unwrap_or_default())
}

pub fn normalize_tag_colors(input: &[(String, String)]) -> CoreResult<Vec<TagColor>> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(input.len());
    for (name, color) in input {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::http(400, "tag colour name is required"));
        }
        if !is_valid_hex_color(color) {
            return Err(CoreError::http(
                400,
                format!("invalid colour for \"{trimmed}\": expected hex like #FF6666"),
            ));
        }
        if !seen.insert(trimmed.to_owned()) {
            return Err(CoreError::http(
                400,
                format!("duplicate tag colour name: {trimmed}"),
            ));
        }
        out.push(TagColor {
            name: trimmed.to_owned(),
            color: color.clone(),
            position: out.len(),
        });
    }
    Ok(out)
}

pub fn set_tag_colors(db: &dyn SqlBackend, input: &[(String, String)]) -> CoreResult<Vec<TagColor>> {
    let colors = normalize_tag_colors(input)?;
    let json = serde_json::to_string(&colors)?;
    db.execute(
        "INSERT INTO meta(name, value) VALUES('tagColors', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(json)],
    )?;
    Ok(colors)
}

fn sync_data_tags(db: &dyn SqlBackend, item_key: &str, now: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let mut arr = Vec::with_capacity(rows.len());
    for r in rows {
        let tag = r.get_str("tag").unwrap_or("").to_owned();
        let t = r.get_i64("type").unwrap_or(0);
        let mut obj = Map::new();
        obj.insert("tag".to_owned(), Value::String(tag));
        if t != 0 {
            obj.insert("type".to_owned(), Value::Number(t.into()));
        }
        arr.push(Value::Object(obj));
    }
    let tags_json = serde_json::to_string(&Value::Array(arr))?;
    db.execute(
        "UPDATE items SET data = json_set(data, '$.tags', json(?), '$.dateModified', ?), date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(tags_json),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(item_key.to_owned()),
        ],
    )?;
    Ok(())
}

fn finish_tag_items(db: &dyn SqlBackend, item_keys: &[String], now: &str) -> CoreResult<()> {
    for k in item_keys {
        sync_data_tags(db, k, now)?;
        index_item(db, k)?;
    }
    Ok(())
}

fn items_with_tag(
    db: &dyn SqlBackend,
    tag: &str,
    lib: i64,
    only_automatic: bool,
) -> CoreResult<Vec<String>> {
    let sql = if only_automatic {
        "SELECT t.item_key FROM item_tags t JOIN items i ON i.key = t.item_key WHERE t.tag = ? AND i.library_id = ? AND t.type = 1"
    } else {
        "SELECT t.item_key FROM item_tags t JOIN items i ON i.key = t.item_key WHERE t.tag = ? AND i.library_id = ?"
    };
    let rows = db.query_rows(sql, &[SqlValue::Text(tag.to_owned()), SqlValue::Integer(lib)])?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("item_key").map(str::to_owned))
        .collect())
}

fn tag_exists_anywhere(db: &dyn SqlBackend, tag: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM item_tags WHERE tag = ? LIMIT 1",
        &[SqlValue::Text(tag.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

pub fn rename_tag(
    db: &dyn SqlBackend,
    from: &str,
    to_raw: &str,
    library_id: i64,
) -> CoreResult<TagRenameReport> {
    rename_tag_at(db, from, to_raw, library_id, &default_now_iso())
}

pub fn rename_tag_at(
    db: &dyn SqlBackend,
    from: &str,
    to_raw: &str,
    library_id: i64,
    now_iso: &str,
) -> CoreResult<TagRenameReport> {
    let to = to_raw.trim();
    if from.is_empty() {
        return Err(CoreError::http(400, "from is required"));
    }
    if to.is_empty() {
        return Err(CoreError::http(400, "new tag name cannot be empty"));
    }
    assert_writable(db, library_id)?;
    if from == to {
        return Ok(TagRenameReport {
            items: 0,
            merged: false,
        });
    }

    with_tx(db, || {
        let keys = items_with_tag(db, from, library_id, false)?;
        let merged = !items_with_tag(db, to, library_id, false)?.is_empty();
        for k in &keys {
            let dup = db.query_rows(
                "SELECT type FROM item_tags WHERE item_key = ? AND tag = ?",
                &[SqlValue::Text(k.clone()), SqlValue::Text(to.to_owned())],
            )?;
            if let Some(dup_row) = dup.first() {
                let old = db.query_rows(
                    "SELECT type FROM item_tags WHERE item_key = ? AND tag = ?",
                    &[SqlValue::Text(k.clone()), SqlValue::Text(from.to_owned())],
                )?;
                let old_type = old.first().and_then(|r| r.get_i64("type")).unwrap_or(0);
                let dup_type = dup_row.get_i64("type").unwrap_or(0);
                db.execute(
                    "DELETE FROM item_tags WHERE item_key = ? AND tag = ?",
                    &[SqlValue::Text(k.clone()), SqlValue::Text(from.to_owned())],
                )?;
                if dup_type != 0 && old_type == 0 {
                    db.execute(
                        "UPDATE item_tags SET type = 0 WHERE item_key = ? AND tag = ?",
                        &[SqlValue::Text(k.clone()), SqlValue::Text(to.to_owned())],
                    )?;
                }
            } else {
                db.execute(
                    "UPDATE item_tags SET tag = ? WHERE item_key = ? AND tag = ?",
                    &[
                        SqlValue::Text(to.to_owned()),
                        SqlValue::Text(k.clone()),
                        SqlValue::Text(from.to_owned()),
                    ],
                )?;
            }
        }
        finish_tag_items(db, &keys, now_iso)?;

        let colors = get_tag_colors(db)?;
        let has_old = colors.iter().any(|c| c.name == from);
        if has_old && !tag_exists_anywhere(db, from)? {
            let to_has_color = colors.iter().any(|c| c.name != from && c.name == to);
            let next: Vec<(String, String)> = if to_has_color {
                colors
                    .into_iter()
                    .filter(|c| c.name != from)
                    .map(|c| (c.name, c.color))
                    .collect()
            } else {
                colors
                    .into_iter()
                    .map(|c| {
                        if c.name == from {
                            (to.to_owned(), c.color)
                        } else {
                            (c.name, c.color)
                        }
                    })
                    .collect()
            };
            set_tag_colors(db, &next)?;
        }

        Ok(TagRenameReport {
            items: keys.len(),
            merged,
        })
    })
}

fn delete_tag_rows(
    db: &dyn SqlBackend,
    tags: &[String],
    only_automatic: bool,
    library_id: i64,
    now_iso: &str,
) -> CoreResult<TagDeleteReport> {
    assert_writable(db, library_id)?;
    with_tx(db, || {
        let mut affected = Vec::new();
        let mut affected_set = HashSet::new();
        let mut names = HashSet::new();
        let del_sql = if only_automatic {
            "DELETE FROM item_tags WHERE item_key = ? AND tag = ? AND type = 1"
        } else {
            "DELETE FROM item_tags WHERE item_key = ? AND tag = ?"
        };

        for tag in tags {
            let keys = items_with_tag(db, tag, library_id, only_automatic)?;
            if keys.is_empty() {
                continue;
            }
            names.insert(tag.clone());
            for k in keys {
                if affected_set.insert(k.clone()) {
                    affected.push(k.clone());
                }
                db.execute(del_sql, &[SqlValue::Text(k), SqlValue::Text(tag.clone())])?;
            }
        }

        finish_tag_items(db, &affected, now_iso)?;

        let colors = get_tag_colors(db)?;
        let mut gone = HashSet::new();
        for c in &colors {
            if names.contains(&c.name) && !tag_exists_anywhere(db, &c.name)? {
                gone.insert(c.name.clone());
            }
        }
        if !gone.is_empty() {
            let next: Vec<(String, String)> = colors
                .into_iter()
                .filter(|c| !gone.contains(&c.name))
                .map(|c| (c.name, c.color))
                .collect();
            set_tag_colors(db, &next)?;
        }

        Ok(TagDeleteReport {
            tags: names.len(),
            items: affected.len(),
        })
    })
}

pub fn delete_tags(
    db: &dyn SqlBackend,
    tags: &[String],
    library_id: i64,
) -> CoreResult<TagDeleteReport> {
    delete_tags_at(db, tags, library_id, &default_now_iso())
}

pub fn delete_tags_at(
    db: &dyn SqlBackend,
    tags: &[String],
    library_id: i64,
    now_iso: &str,
) -> CoreResult<TagDeleteReport> {
    let mut seen = HashSet::new();
    let unique: Vec<String> = tags
        .iter()
        .filter(|t| seen.insert((*t).clone()))
        .cloned()
        .collect();
    delete_tag_rows(db, &unique, false, library_id, now_iso)
}

pub fn automatic_tags(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<TagCount>> {
    let rows = db.query_rows(
        "SELECT t.tag, count(*) AS count FROM item_tags t JOIN items i ON i.key = t.item_key
         WHERE t.type = 1 AND i.deleted = 0 AND i.library_id = ? GROUP BY t.tag ORDER BY t.tag COLLATE NOCASE",
        &[SqlValue::Integer(library_id)],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(TagCount {
                tag: r.get_str("tag")?.to_owned(),
                count: r.get_i64("count").unwrap_or(0) as usize,
            })
        })
        .collect())
}

pub fn delete_automatic_tags(
    db: &dyn SqlBackend,
    library_id: i64,
) -> CoreResult<TagDeleteReport> {
    delete_automatic_tags_at(db, library_id, &default_now_iso())
}

pub fn delete_automatic_tags_at(
    db: &dyn SqlBackend,
    library_id: i64,
    now_iso: &str,
) -> CoreResult<TagDeleteReport> {
    assert_writable(db, library_id)?;
    let rows = db.query_rows(
        "SELECT DISTINCT t.tag FROM item_tags t JOIN items i ON i.key = t.item_key WHERE t.type = 1 AND i.library_id = ?",
        &[SqlValue::Integer(library_id)],
    )?;
    let names: Vec<String> = rows
        .into_iter()
        .filter_map(|r| r.get_str("tag").map(str::to_owned))
        .collect();
    delete_tag_rows(db, &names, true, library_id, now_iso)
}

/// One row of `item_tags`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TagRow {
    pub item_key: String,
    pub tag: String,
    pub kind: i64,
}

/// The tags of a library and the tag colours at one moment, to record what a change did to them.
#[derive(Debug, Clone)]
pub struct TagSnapshot {
    library_id: i64,
    tags: Option<Vec<String>>,
    rows: BTreeSet<TagRow>,
    colors: Vec<TagColor>,
}

/// What a change did to tags and tag colours; [`apply_tag_change`] takes it back or does it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagChange {
    pub removed: Vec<TagRow>,
    pub added: Vec<TagRow>,
    /// The colours before and after, if they changed.
    pub colors: Option<(Vec<TagColor>, Vec<TagColor>)>,
}

impl TagSnapshot {
    /// The rows of `tags`, or of every tag when it is `None`.
    pub fn take(db: &dyn SqlBackend, library_id: i64, tags: Option<&[&str]>) -> CoreResult<Self> {
        let tags: Option<Vec<String>> = tags.map(|tags| tags.iter().map(|t| (*t).to_owned()).collect());
        let rows = tag_rows(db, library_id, tags.as_deref())?;
        Ok(Self { library_id, tags, rows, colors: get_tag_colors(db)? })
    }

    /// What changed since this snapshot.
    pub fn change_until_now(self, db: &dyn SqlBackend) -> CoreResult<TagChange> {
        let now = tag_rows(db, self.library_id, self.tags.as_deref())?;
        let colors = get_tag_colors(db)?;
        Ok(TagChange {
            removed: self.rows.difference(&now).cloned().collect(),
            added: now.difference(&self.rows).cloned().collect(),
            colors: (colors != self.colors).then_some((self.colors, colors)),
        })
    }
}

fn tag_rows(db: &dyn SqlBackend, library_id: i64, tags: Option<&[String]>) -> CoreResult<BTreeSet<TagRow>> {
    let mut sql = "SELECT t.item_key, t.tag, t.type FROM item_tags t JOIN items i ON i.key = t.item_key
         WHERE i.library_id = ?"
        .to_owned();
    let mut params = vec![SqlValue::Integer(library_id)];
    if let Some(tags) = tags {
        sql.push_str(&format!(" AND t.tag IN ({})", sql_placeholders(tags.len())));
        params.extend(tags.iter().map(|tag| SqlValue::Text(tag.clone())));
    }
    Ok(db
        .query_rows(&sql, &params)?
        .iter()
        .filter_map(|row| {
            Some(TagRow {
                item_key: row.get_str("item_key")?.to_owned(),
                tag: row.get_str("tag")?.to_owned(),
                kind: row.get_i64("type").unwrap_or(0),
            })
        })
        .collect())
}

/// Take `change` back (`undo`) or do it again. Items that are gone for good are left out, and colours that somebody
/// changed since then stay. Returns the items it wrote to.
pub fn apply_tag_change(db: &dyn SqlBackend, change: &TagChange, undo: bool) -> CoreResult<Vec<String>> {
    let (remove, add) = if undo { (&change.added, &change.removed) } else { (&change.removed, &change.added) };
    with_tx(db, || {
        let mut items = Vec::new();
        for key in remove.iter().chain(add).map(|row| &row.item_key).collect::<BTreeSet<_>>() {
            let library = db.query_rows("SELECT library_id FROM items WHERE key = ?", &[SqlValue::Text(key.clone())])?;
            if let Some(library) = library.first().and_then(|row| row.get_i64("library_id")) {
                assert_writable(db, library)?;
                items.push(key.clone());
            }
        }
        for row in remove {
            db.execute(
                "DELETE FROM item_tags WHERE item_key = ? AND tag = ? AND type = ?",
                &[
                    SqlValue::Text(row.item_key.clone()),
                    SqlValue::Text(row.tag.clone()),
                    SqlValue::Integer(row.kind),
                ],
            )?;
        }
        // `items` is in order.
        for row in add.iter().filter(|row| items.binary_search(&row.item_key).is_ok()) {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                &[
                    SqlValue::Text(row.item_key.clone()),
                    SqlValue::Text(row.tag.clone()),
                    SqlValue::Integer(row.kind),
                ],
            )?;
        }
        finish_tag_items(db, &items, &default_now_iso())?;
        if let Some((before, after)) = &change.colors {
            let (from, to) = if undo { (after, before) } else { (before, after) };
            if get_tag_colors(db)? == *from {
                let to: Vec<(String, String)> = to.iter().map(|c| (c.name.clone(), c.color.clone())).collect();
                set_tag_colors(db, &to)?;
            }
        }
        Ok(items)
    })
}

/// Remove `tagColors` entries whose tag no longer exists anywhere in `item_tags`.
pub fn prune_unused_tag_colors(db: &dyn SqlBackend) -> CoreResult<TagPruneReport> {
    let colors = get_tag_colors(db)?;
    if colors.is_empty() {
        return Ok(TagPruneReport { colors_removed: 0 });
    }
    let mut kept = Vec::new();
    let mut removed = 0usize;
    for c in colors {
        if tag_exists_anywhere(db, &c.name)? {
            kept.push((c.name, c.color));
        } else {
            removed += 1;
        }
    }
    if removed > 0 {
        set_tag_colors(db, &kept)?;
    }
    Ok(TagPruneReport {
        colors_removed: removed,
    })
}

// -----------------------------------------------------------------------------
// Erase / Trash (`core/src/maintenance/erase.ts` + `files/cleanup.ts` subset)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EraseStorageConfig {
    pub dir: Option<String>,
    pub delete_files: bool,
    #[serde(default = "default_true")]
    pub prune_empty_dirs: bool,
    pub base_dir: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EraseReport {
    pub erased: usize,
    pub top_level: usize,
    pub files_removed: usize,
    pub files_kept: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_files_removed: Option<usize>,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashCounts {
    pub items: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PendingEraseFiles {
    pub report_base: EraseReportShell,
    pub own_files: Vec<String>,
    pub managed_linked_files: Vec<String>,
    pub storage_cfg: Option<EraseStorageConfig>,
    pub own_storage_dir: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EraseReportShell {
    pub erased: usize,
    pub top_level: usize,
    pub files_kept: usize,
    pub missing: Vec<String>,
    pub has_managed: bool,
}

pub fn with_descendants(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for chunk in keys.chunks(500) {
        let ph = sql_placeholders(chunk.len());
        let sql = format!(
            "WITH RECURSIVE d(key) AS (
                SELECT key FROM items WHERE key IN ({ph})
                UNION SELECT i.key FROM items i JOIN d ON i.parent_key = d.key
            ) SELECT key FROM d"
        );
        let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
        for r in db.query_rows(&sql, &params)? {
            if let Some(k) = r.get_str("key")
                && seen.insert(k.to_owned())
            {
                all.push(k.to_owned());
            }
        }
    }
    Ok(all)
}

fn managed_linked_files(
    db: &dyn SqlBackend,
    keys: &[String],
    cfg: Option<&EraseStorageConfig>,
) -> CoreResult<Option<Vec<String>>> {
    let Some(cfg) = cfg else {
        return Ok(None);
    };
    let Some(dir) = cfg.dir.as_deref() else {
        return Ok(None);
    };
    if !cfg.delete_files || keys.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for chunk in keys.chunks(500) {
        let ph = sql_placeholders(chunk.len());
        let sql = format!(
            "SELECT path FROM attachments WHERE link_mode = 'linked_file' AND path IS NOT NULL AND item_key IN ({ph})"
        );
        let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
        for r in db.query_rows(&sql, &params)? {
            if let Some(p) = resolve_stored_path(r.get_str("path"), cfg.base_dir.as_deref())
                && relative_under(&p, dir).is_some()
            {
                out.push(p);
            }
        }
    }
    Ok(Some(out))
}

/// Runs the DB portion of `erase_items` inside an already-open transaction and returns pending file deletions.
pub(crate) fn erase_items_in_tx(
    db: &dyn SqlBackend,
    requested: &[String],
    own_storage_dir: Option<&str>,
    storage_cfg: Option<&EraseStorageConfig>,
    now_iso: &str,
) -> CoreResult<PendingEraseFiles> {
    let mut seen = HashSet::new();
    let keys: Vec<String> = requested
        .iter()
        .filter(|k| seen.insert((*k).clone()))
        .cloned()
        .collect();
    for k in &keys {
        assert_item_writable(db, k)?;
    }

    let all = with_descendants(db, &keys)?;
    let mut existing = HashSet::new();
    if !keys.is_empty() {
        for chunk in keys.chunks(500) {
            let ph = sql_placeholders(chunk.len());
            let sql = format!("SELECT key FROM items WHERE key IN ({ph})");
            let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
            for r in db.query_rows(&sql, &params)? {
                if let Some(k) = r.get_str("key") {
                    existing.insert(k.to_owned());
                }
            }
        }
    }
    let missing: Vec<String> = keys
        .iter()
        .filter(|k| !existing.contains(*k))
        .cloned()
        .collect();
    if all.is_empty() {
        return Ok(PendingEraseFiles {
            report_base: EraseReportShell {
                erased: 0,
                top_level: 0,
                files_kept: 0,
                missing,
                has_managed: false,
            },
            ..Default::default()
        });
    }

    let mut own_files = Vec::new();
    let mut files_kept = 0usize;
    for chunk in all.chunks(500) {
        let ph = sql_placeholders(chunk.len());
        let sql = format!("SELECT link_mode, path FROM attachments WHERE item_key IN ({ph})");
        let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
        for r in db.query_rows(&sql, &params)? {
            let Some(path) = r.get_str("path") else {
                continue;
            };
            let link_mode = r.get_str("link_mode").unwrap_or("");
            if link_mode.starts_with("imported_")
                && own_storage_dir.is_some_and(|dir| is_inside(path, dir))
            {
                own_files.push(path.to_owned());
            } else {
                files_kept += 1;
            }
        }
    }

    let managed = managed_linked_files(db, &all, storage_cfg)?;
    let has_managed = managed.as_ref().is_some_and(|v| !v.is_empty());

    let in_set: HashSet<&str> = all.iter().map(String::as_str).collect();
    for k in &all {
        for r in items_relating_to(db, k)? {
            if !in_set.contains(r.as_str()) {
                let _ = change_related_in_tx(db, &r, std::slice::from_ref(k), false, now_iso);
            }
        }
    }

    let mut parents = Vec::new();
    let mut parent_seen = HashSet::new();
    for chunk in all.chunks(500) {
        let ph = sql_placeholders(chunk.len());
        let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();

        let p_rows = db.query_rows(
            &format!("SELECT parent_key FROM items WHERE key IN ({ph}) AND parent_key IS NOT NULL"),
            &params,
        )?;
        for r in p_rows {
            if let Some(pk) = r.get_str("parent_key")
                && !in_set.contains(pk)
                && parent_seen.insert(pk.to_owned())
            {
                parents.push(pk.to_owned());
            }
        }

        let rowids: Vec<SqlValue> = db
            .query_rows(&format!("SELECT rowid FROM items WHERE key IN ({ph})"), &params)?
            .into_iter()
            .filter_map(|r| r.get_i64("rowid").map(SqlValue::Integer))
            .collect();
        if !rowids.is_empty() {
            let rph = sql_placeholders(rowids.len());
            db.execute(&format!("DELETE FROM search WHERE rowid IN ({rph})"), &rowids)?;
        }

        db.execute(&format!("DELETE FROM annotations WHERE attachment_key IN ({ph})"), &params)?;
        db.execute(&format!("DELETE FROM view_state WHERE attachment_key IN ({ph})"), &params)?;
        db.execute(&format!("DELETE FROM fulltext WHERE attachment_key IN ({ph})"), &params)?;
        db.execute(&format!("DELETE FROM attachments WHERE item_key IN ({ph})"), &params)?;
        db.execute(&format!("DELETE FROM item_tags WHERE item_key IN ({ph})"), &params)?;
        db.execute(&format!("DELETE FROM collection_items WHERE item_key IN ({ph})"), &params)?;
    }

    // Delete deepest children first so nothing relies on cascade order.
    let mut parent_of: HashMap<String, Option<String>> = HashMap::with_capacity(all.len());
    for chunk in all.chunks(500) {
        let ph = sql_placeholders(chunk.len());
        let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
        for r in db.query_rows(&format!("SELECT key, parent_key FROM items WHERE key IN ({ph})"), &params)? {
            if let Some(k) = r.get_str("key") {
                parent_of.insert(k.to_owned(), r.get_str("parent_key").map(str::to_owned));
            }
        }
    }

    let mut depth_map: HashMap<String, usize> = HashMap::with_capacity(all.len());
    fn calc_depth(
        k: &str,
        parent_of: &HashMap<String, Option<String>>,
        depth_map: &mut HashMap<String, usize>,
        visiting: &mut HashSet<String>,
    ) -> usize {
        if let Some(&d) = depth_map.get(k) {
            return d;
        }
        if !visiting.insert(k.to_owned()) {
            return 0;
        }
        let d = match parent_of.get(k).and_then(|p| p.as_deref()) {
            Some(p) if parent_of.contains_key(p) => calc_depth(p, parent_of, depth_map, visiting) + 1,
            _ => 0,
        };
        visiting.remove(k);
        depth_map.insert(k.to_owned(), d);
        d
    }

    let mut visiting = HashSet::new();
    for k in &all {
        calc_depth(k, &parent_of, &mut depth_map, &mut visiting);
    }
    let mut ordered = all.clone();
    ordered.sort_by(|a, b| {
        let da = depth_map.get(a).copied().unwrap_or(0);
        let db_depth = depth_map.get(b).copied().unwrap_or(0);
        db_depth.cmp(&da)
    });
    for k in &ordered {
        db.execute("DELETE FROM items WHERE key = ?", &[SqlValue::Text(k.clone())])?;
    }

    for chunk in all.chunks(500) {
        let ph = sql_placeholders(chunk.len());
        let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
        db.execute(
            &format!("DELETE FROM sync_outbox WHERE type = 'item' AND op <> 'delete' AND key IN ({ph})"),
            &params,
        )?;
    }

    for p in &parents {
        index_item(db, p)?;
    }

    let top_level = keys.iter().filter(|k| existing.contains(*k)).count();
    Ok(PendingEraseFiles {
        report_base: EraseReportShell {
            erased: all.len(),
            top_level,
            files_kept,
            missing,
            has_managed,
        },
        own_files,
        managed_linked_files: managed.unwrap_or_default(),
        storage_cfg: storage_cfg.cloned(),
        own_storage_dir: own_storage_dir.map(str::to_owned),
    })
}

pub(crate) fn finalize_erase_files(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    pending: PendingEraseFiles,
) -> EraseReport {
    let mut files_removed = 0usize;
    let mut files_kept = pending.report_base.files_kept;

    if let Some(fs) = fs {
        let mut dirs = HashSet::new();
        for f in &pending.own_files {
            if fs.exists(f) {
                if fs.remove_file(f).is_ok() {
                    files_removed += 1;
                } else {
                    files_kept += 1;
                }
            }
            dirs.insert(path_dirname(f).to_owned());
        }
        if let Some(own_dir) = pending.own_storage_dir.as_deref() {
            for d in dirs {
                if is_inside(&d, own_dir)
                    && let Ok(entries) = fs.read_dir(&d)
                    && entries.is_empty()
                {
                    let _ = fs.remove_file(&d);
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let _ = std::fs::remove_dir(&d);
                    }
                }
            }
        }
    } else {
        // Without a filesystem backend, files on disk are not touched.
    }

    let mut linked_files_removed = None;
    if pending.report_base.has_managed && let Some(fs) = fs {
        if let Some(cfg) = pending.storage_cfg.as_ref()
            && let Some(storage_dir) = cfg.dir.as_deref()
        {
            let still_used: HashSet<String> = db
                .query_rows("SELECT path FROM attachments WHERE path IS NOT NULL", &[])
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| resolve_stored_path(r.get_str("path"), cfg.base_dir.as_deref()))
                .map(|p| p.replace('\\', "/").to_lowercase())
                .collect();

            let mut removed = 0usize;
            let mut seen_files = HashSet::new();
            let mut dirs = HashSet::new();
            for f in &pending.managed_linked_files {
                if !seen_files.insert(f.clone()) {
                    continue;
                }
                let norm = f.replace('\\', "/").to_lowercase();
                if still_used.contains(&norm) || !fs.exists(f) {
                    continue;
                }
                if fs.remove_file(f).is_ok() {
                    removed += 1;
                    dirs.insert(path_dirname(f).to_owned());
                }
            }
            if cfg.prune_empty_dirs {
                for d in dirs {
                    prune_empty_dirs_with_fs(fs, &d, storage_dir);
                }
            }
            linked_files_removed = Some(removed);
            files_kept = files_kept.saturating_sub(removed);
        }
    }

    EraseReport {
        erased: pending.report_base.erased,
        top_level: pending.report_base.top_level,
        files_removed,
        files_kept,
        linked_files_removed,
        missing: pending.report_base.missing,
    }
}

fn prune_empty_dirs_with_fs(fs: &dyn FsBackend, dir: &str, root: &str) {
    let mut cur = dir.to_owned();
    while relative_under(&cur, root).is_some() {
        if !fs.exists(&cur) {
            break;
        }
        let Ok(names) = fs.read_dir(&cur) else {
            break;
        };
        if names
            .iter()
            .any(|n| !JUNK_FILES.contains(&path_basename(n).to_lowercase().as_str()))
        {
            break;
        }
        for n in &names {
            let p = if n.contains('/') || n.contains('\\') {
                n.clone()
            } else {
                path_join(&cur, n)
            };
            let _ = fs.remove_file(&p);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if std::fs::remove_dir(&cur).is_err() {
            break;
        }
        #[cfg(target_arch = "wasm32")]
        if fs.remove_file(&cur).is_err() {
            break;
        }
        let parent = path_dirname(&cur).to_owned();
        if parent == cur {
            break;
        }
        cur = parent;
    }
}

/// Portable `erase_items` over `SqlBackend` + optional `FsBackend` (WASM-safe).
pub fn erase_items_with_fs(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    requested: &[String],
    own_storage_dir: Option<&str>,
    storage_cfg: Option<&EraseStorageConfig>,
) -> CoreResult<EraseReport> {
    let now = default_now_iso();
    let pending = with_tx(db, || {
        erase_items_in_tx(db, requested, own_storage_dir, storage_cfg, &now)
    })?;
    Ok(finalize_erase_files(db, fs, pending))
}

#[cfg(not(target_arch = "wasm32"))]
struct StdFs;

#[cfg(not(target_arch = "wasm32"))]
impl FsBackend for StdFs {
    fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
        std::fs::read(path).map_err(|e| CoreError::Io(e.to_string()))
    }
    fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
        std::fs::write(path, data).map_err(|e| CoreError::Io(e.to_string()))
    }
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    fn remove_file(&self, path: &str) -> CoreResult<()> {
        std::fs::remove_file(path).map_err(|e| CoreError::Io(e.to_string()))
    }
    fn create_dir_all(&self, path: &str) -> CoreResult<()> {
        std::fs::create_dir_all(path).map_err(|e| CoreError::Io(e.to_string()))
    }
    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
        let rd = std::fs::read_dir(path).map_err(|e| CoreError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            out.push(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(out)
    }
    fn file_size(&self, path: &str) -> CoreResult<u64> {
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| CoreError::Io(e.to_string()))
    }
}

/// Native convenience wrapper using `std::fs`.
#[cfg(not(target_arch = "wasm32"))]
pub fn erase_items(
    db: &dyn SqlBackend,
    requested: &[String],
    own_storage_dir: Option<&str>,
) -> CoreResult<EraseReport> {
    let std_fs = StdFs;
    erase_items_with_fs(db, Some(&std_fs), requested, own_storage_dir, None)
}

pub fn trashed_keys(
    db: &dyn SqlBackend,
    older_than_days: Option<f64>,
    library_id: i64,
    now_ms_val: i64,
) -> CoreResult<Vec<String>> {
    let mut params = vec![SqlValue::Integer(library_id)];
    let mut where_sql = "deleted = 1 AND library_id = ?".to_owned();
    if let Some(days) = older_than_days
        && days > 0.0
        && days.is_finite()
    {
        where_sql.push_str(" AND date_modified <= ?");
        let cutoff_ms = now_ms_val - (days * 86_400_000.0) as i64;
        params.push(SqlValue::Text(format_iso_utc(cutoff_ms)));
    }
    let rows = db.query_rows(
        &format!("SELECT key, parent_key FROM items WHERE {where_sql}"),
        &params,
    )?;
    let set: HashSet<String> = rows
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    Ok(rows
        .into_iter()
        .filter(|r| {
            r.get_str("parent_key")
                .is_none_or(|pk| !set.contains(pk))
        })
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

pub fn trash_counts(
    db: &dyn SqlBackend,
    older_than_days: Option<f64>,
    library_id: i64,
    now_ms_val: i64,
) -> CoreResult<TrashCounts> {
    let keys = trashed_keys(db, older_than_days, library_id, now_ms_val)?;
    let total = with_descendants(db, &keys)?.len();
    Ok(TrashCounts {
        items: keys.len(),
        total,
    })
}

// -----------------------------------------------------------------------------
// Attachment file renaming (`core/src/maintenance/rename-files.ts`)
// -----------------------------------------------------------------------------

fn is_reserved_windows_name(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || ((lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.len() == 4
            && matches!(lower.as_bytes()[3], b'1'..=b'9'))
}

/// Make a string safe as a Windows/Unix file name component.
pub fn sanitize_file_name(s: &str, keep_dots: bool) -> String {
    let mut cleaned = String::with_capacity(s.len());
    for c in s.chars() {
        let cp = c as u32;
        if cp <= 0x1F || cp == 0x7F {
            cleaned.push(' ');
        } else if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        } else {
            cleaned.push(c);
        }
    }
    let mut collapsed = String::with_capacity(cleaned.len());
    let mut in_ws = true;
    for c in cleaned.chars() {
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
    let mut out = collapsed.trim().to_owned();
    if !keep_dots {
        out = out.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_owned();
    }
    if is_reserved_windows_name(&out) {
        out = format!("_{out}");
    }
    out
}

fn truncate_name(s: &str, max: usize) -> String {
    let char_len = s.chars().count();
    if char_len <= max {
        return s.to_owned();
    }
    let cut_byte = s
        .char_indices()
        .nth(max)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len());
    let cut = &s[..cut_byte];
    if let Some(sp_byte) = cut.rfind(' ') {
        let sp_chars = cut[..sp_byte].chars().count();
        if sp_chars * 10 > max * 6 {
            return cut[..sp_byte].trim().to_owned();
        }
    }
    cut.trim().to_owned()
}

/// Base file name (no extension) from parent metadata; `None` when there is nothing useful.
pub fn base_name_for(
    creators_summary: Option<&str>,
    year: Option<i64>,
    title: Option<&str>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(cs) = creators_summary
        && !cs.is_empty()
    {
        parts.push(truncate_name(&sanitize_file_name(cs, true), 50));
    }
    if let Some(y) = year
        && y != 0
    {
        parts.push(y.to_string());
    }
    if let Some(t) = title
        && !t.is_empty()
    {
        parts.push(truncate_name(&sanitize_file_name(t, true), 100));
    }
    let joined = parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" - ");
    let name = sanitize_file_name(&joined, false);
    if name.is_empty() { None } else { Some(name) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenameStatus {
    Renamed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameResult {
    pub key: String,
    pub status: RenameStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedRename {
    pub key: String,
    pub from_path: String,
    pub to_path: String,
    pub new_filename: String,
    pub linked: bool,
    pub was_relative: bool,
    pub data_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RenamePlanItem {
    Rename(PlannedRename),
    Skip { key: String, reason: String },
}

#[derive(Debug, Clone, Default)]
pub struct RenameOptions<'a> {
    pub own_storage_dir: Option<&'a str>,
    pub managed_dir: Option<&'a str>,
    pub base_dir: Option<&'a str>,
    pub now_iso: Option<&'a str>,
}

/// Plans attachment file renames without mutating the DB or filesystem (portable & WASM-safe).
pub fn plan_rename_files(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    attachment_keys: &[String],
    opts: &RenameOptions<'_>,
) -> CoreResult<Vec<RenamePlanItem>> {
    let mut seen = HashSet::new();
    let unique: Vec<String> = attachment_keys
        .iter()
        .filter(|k| seen.insert((*k).clone()))
        .cloned()
        .collect();
    let mut out = Vec::with_capacity(unique.len());

    for key in unique {
        let rows = db.query_rows(
            "SELECT a.link_mode, a.path, i.parent_key, i.data FROM attachments a JOIN items i ON i.key = a.item_key WHERE a.item_key = ?",
            &[SqlValue::Text(key.clone())],
        )?;
        let Some(att) = rows.first() else {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "not an attachment".to_owned(),
            });
            continue;
        };
        let lib = library_of_item(db, &key)?.unwrap_or(USER_LIBRARY);
        if let Err(e) = assert_files_writable(db, lib) {
            out.push(RenamePlanItem::Skip {
                key,
                reason: e.to_string(),
            });
            continue;
        }
        let Some(parent_key) = att.get_str("parent_key").map(str::to_owned) else {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "standalone attachment has no parent item".to_owned(),
            });
            continue;
        };
        let link_mode = att.get_str("link_mode").unwrap_or("");
        let linked = link_mode == "linked_file";
        if !linked && !link_mode.starts_with("imported_") {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "linked URL (no file)".to_owned(),
            });
            continue;
        }
        let raw_path = att.get_str("path");
        let was_relative = raw_path.is_some_and(|p| p.starts_with(RELATIVE_PREFIX));
        let current = resolve_stored_path(raw_path, opts.base_dir);
        let Some(current) = current else {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "file is missing".to_owned(),
            });
            continue;
        };
        if let Some(fs) = fs
            && !fs.exists(&current)
        {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "file is missing".to_owned(),
            });
            continue;
        }
        if linked && !opts.managed_dir.is_some_and(|m| is_inside(&current, m)) {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "linked file outside the attachment storage folder (not managed by Zinc)".to_owned(),
            });
            continue;
        }
        if !linked && !opts.own_storage_dir.is_some_and(|o| is_inside(&current, o)) {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "file is not in Zinc's own storage (Zotero-owned files are renamed later via sync)".to_owned(),
            });
            continue;
        }

        let parent_rows = db.query_rows(
            "SELECT creators_summary, year, title FROM items WHERE key = ?",
            &[SqlValue::Text(parent_key)],
        )?;
        let base = parent_rows.first().and_then(|p| {
            base_name_for(
                p.get_str("creators_summary"),
                p.get_i64("year"),
                p.get_str("title"),
            )
        });
        let Some(base) = base else {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "parent item has no creator, year or title".to_owned(),
            });
            continue;
        };
        let ext = path_extname(&current);
        let dir = path_dirname(&current);
        let current_name = path_basename(&current);
        let mut name = format!("{base}{ext}");
        if let Some(fs) = fs
            && name != current_name
        {
            // The file itself under another capitalization does not take the name.
            let taken = |name: &str| {
                let path = path_join(dir, name);
                fs.exists(&path)
                    && !(name.to_lowercase() == current_name.to_lowercase()
                        && same_on_disk(&current, &path))
            };
            let mut n = 2usize;
            while n < 100 && taken(&name) {
                name = format!("{base} ({n}){ext}");
                n += 1;
            }
            if taken(&name) {
                out.push(RenamePlanItem::Skip {
                    key,
                    reason: "target name already exists".to_owned(),
                });
                continue;
            }
        }
        if name == current_name {
            out.push(RenamePlanItem::Skip {
                key,
                reason: "already named from parent metadata".to_owned(),
            });
            continue;
        }
        let target = path_join(dir, &name);
        out.push(RenamePlanItem::Rename(PlannedRename {
            key,
            from_path: current,
            to_path: target,
            new_filename: name,
            linked,
            was_relative,
            data_json: att.get_str("data").unwrap_or("{}").to_owned(),
        }));
    }

    Ok(out)
}

fn apply_rename_db(
    db: &dyn SqlBackend,
    plan: &PlannedRename,
    base_dir: Option<&str>,
    now: &str,
) -> CoreResult<()> {
    let mut data: Map<String, Value> = serde_json::from_str(&plan.data_json)?;
    if plan.linked {
        data.insert("path".to_owned(), Value::String(plan.to_path.clone()));
    }
    data.insert("filename".to_owned(), Value::String(plan.new_filename.clone()));
    let old_title = data.get("title").and_then(Value::as_str).unwrap_or_default();
    let new_title = title_after_rename(old_title, path_basename(&plan.from_path), &plan.new_filename);
    if let Some(title) = &new_title {
        data.insert("title".to_owned(), Value::String(title.clone()));
    }
    data.insert("dateModified".to_owned(), Value::String(now.to_owned()));
    let stored_path = if plan.was_relative {
        to_stored_path(&plan.to_path, base_dir)
    } else {
        plan.to_path.clone()
    };
    let data_out = serde_json::to_string(&Value::Object(data))?;

    with_tx(db, || {
        db.execute(
            "UPDATE attachments SET path = ? WHERE item_key = ?",
            &[SqlValue::Text(stored_path), SqlValue::Text(plan.key.clone())],
        )?;
        db.execute(
            "UPDATE items SET data = ?, title = coalesce(?, title), date_modified = ? WHERE key = ?",
            &[
                SqlValue::Text(data_out),
                new_title.map_or(SqlValue::Null, SqlValue::Text),
                SqlValue::Text(now.to_owned()),
                SqlValue::Text(plan.key.clone()),
            ],
        )?;
        index_item(db, &plan.key)?;
        Ok(())
    })
}

/// Rename attachment files via a portable `FsBackend` (works on both native and wasm32).
pub fn rename_files_with_fs(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    attachment_keys: &[String],
    opts: &RenameOptions<'_>,
) -> CoreResult<Vec<RenameResult>> {
    let plan = plan_rename_files(db, Some(fs), attachment_keys, opts)?;
    let now = opts
        .now_iso
        .map(str::to_owned)
        .unwrap_or_else(default_now_iso);
    let mut out = Vec::with_capacity(plan.len());
    for item in plan {
        match item {
            RenamePlanItem::Skip { key, reason } => out.push(RenameResult {
                key,
                status: RenameStatus::Skipped,
                reason: Some(reason),
                path: None,
            }),
            RenamePlanItem::Rename(p) => {
                // One file under another capitalization: copying it onto itself and then
                // removing the old name would delete it.
                #[cfg(not(target_arch = "wasm32"))]
                if same_on_disk(&p.from_path, &p.to_path) {
                    out.push(rename_on_disk(db, p, opts.base_dir, &now));
                    continue;
                }
                let bytes = match fs.read_bytes(&p.from_path) {
                    Ok(b) => b,
                    Err(e) => {
                        out.push(RenameResult {
                            key: p.key,
                            status: RenameStatus::Skipped,
                            reason: Some(format!("rename failed: {e}")),
                            path: None,
                        });
                        continue;
                    }
                };
                if let Err(e) = fs
                    .write_bytes(&p.to_path, &bytes)
                    .and_then(|_| fs.remove_file(&p.from_path))
                {
                    let _ = fs.remove_file(&p.to_path);
                    out.push(RenameResult {
                        key: p.key,
                        status: RenameStatus::Skipped,
                        reason: Some(format!("rename failed: {e}")),
                        path: None,
                    });
                    continue;
                }
                if let Err(e) = apply_rename_db(db, &p, opts.base_dir, &now) {
                    if let Ok(b) = fs.read_bytes(&p.to_path) {
                        let _ = fs.write_bytes(&p.from_path, &b);
                        let _ = fs.remove_file(&p.to_path);
                    }
                    out.push(RenameResult {
                        key: p.key,
                        status: RenameStatus::Skipped,
                        reason: Some(format!("could not update the library: {e}")),
                        path: None,
                    });
                    continue;
                }
                out.push(RenameResult {
                    key: p.key,
                    status: RenameStatus::Renamed,
                    reason: None,
                    path: Some(p.to_path),
                });
            }
        }
    }
    Ok(out)
}

/// Renames one planned file where it is and records the new name; renames it back when
/// the library cannot be updated.
#[cfg(not(target_arch = "wasm32"))]
fn rename_on_disk(
    db: &dyn SqlBackend,
    p: PlannedRename,
    base_dir: Option<&str>,
    now: &str,
) -> RenameResult {
    let failure = match rename_file(&p.from_path, &p.to_path) {
        Err(e) => Some(format!("rename failed: {e}")),
        Ok(()) => apply_rename_db(db, &p, base_dir, now).err().map(|e| {
            match rename_file(&p.to_path, &p.from_path) {
                Ok(()) => format!("could not update the library: {e}"),
                Err(back) => format!(
                    "could not update the library: {e}; the file is now at {} ({back})",
                    p.to_path
                ),
            }
        }),
    };
    match failure {
        Some(reason) => RenameResult {
            key: p.key,
            status: RenameStatus::Skipped,
            reason: Some(reason),
            path: None,
        },
        None => RenameResult {
            key: p.key,
            status: RenameStatus::Renamed,
            reason: None,
            path: Some(p.to_path),
        },
    }
}

/// Native convenience wrapper that renames in place.
#[cfg(not(target_arch = "wasm32"))]
pub fn rename_files(
    db: &dyn SqlBackend,
    attachment_keys: &[String],
    own_storage_dir: Option<&str>,
) -> CoreResult<Vec<RenameResult>> {
    let std_fs = StdFs;
    let opts = RenameOptions {
        own_storage_dir,
        ..Default::default()
    };
    let plan = plan_rename_files(db, Some(&std_fs), attachment_keys, &opts)?;
    let now = default_now_iso();
    let mut out = Vec::with_capacity(plan.len());
    for item in plan {
        match item {
            RenamePlanItem::Skip { key, reason } => out.push(RenameResult {
                key,
                status: RenameStatus::Skipped,
                reason: Some(reason),
                path: None,
            }),
            RenamePlanItem::Rename(p) => out.push(rename_on_disk(db, p, opts.base_dir, &now)),
        }
    }
    Ok(out)
}

// -----------------------------------------------------------------------------
// Tests (mirroring `core/test/maintenance/{is-inside,maintenance}.test.ts`)
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", generate_key()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn insert_test_item(
        db: &dyn SqlBackend,
        data: Value,
        parent: Option<&str>,
        deleted: i64,
    ) {
        let mut map = data.as_object().unwrap().clone();
        let key = map["key"].as_str().unwrap().to_owned();
        let item_type = map["itemType"].as_str().unwrap().to_owned();
        let added = map
            .get("dateAdded")
            .and_then(Value::as_str)
            .unwrap_or("2024-01-01T00:00:00Z")
            .to_owned();
        let modified = map
            .get("dateModified")
            .and_then(Value::as_str)
            .unwrap_or(&added)
            .to_owned();
        map.insert("dateAdded".to_owned(), Value::String(added.clone()));
        map.insert("dateModified".to_owned(), Value::String(modified.clone()));
        let cols = derive_columns(&map);
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type),
                parent.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(serde_json::to_string(&Value::Object(map.clone())).unwrap()),
                SqlValue::Text(added),
                SqlValue::Text(modified),
                SqlValue::Integer(deleted),
            ],
        )
        .unwrap();
        if let Some(tags) = map.get("tags").and_then(Value::as_array) {
            for t in tags {
                let tag = t.get("tag").and_then(Value::as_str).unwrap();
                db.execute(
                    "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                    &[SqlValue::Text(key.clone()), SqlValue::Text(tag.to_owned())],
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn a_tag_change_is_taken_back_and_done_again() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, tags) in [("AAAAAAAA", vec!["old", "new"]), ("BBBBBBBB", vec!["old"]), ("CCCCCCCC", vec!["new", "x"])] {
            let tags: Vec<Value> = tags.into_iter().map(|t| json!({ "tag": t })).collect();
            insert_test_item(&db, json!({ "key": key, "itemType": "book", "title": key, "tags": tags }), None, 0);
        }
        // An automatic tag stays automatic.
        db.execute("UPDATE item_tags SET type = 1 WHERE item_key = 'BBBBBBBB'", &[]).unwrap();
        db.execute("UPDATE item_tags SET type = 1 WHERE item_key = 'AAAAAAAA' AND tag = 'new'", &[]).unwrap();
        set_tag_colors(&db, &[("old".into(), "#FF0000".into()), ("x".into(), "#00FF00".into())]).unwrap();
        let state = || {
            let data = db.query_rows("SELECT data FROM items ORDER BY key", &[]).unwrap();
            let in_data: Vec<Value> = data
                .iter()
                .map(|r| serde_json::from_str::<Value>(r.get_str("data").unwrap()).unwrap()["tags"].clone())
                .collect();
            (tag_rows(&db, 1, None).unwrap(), get_tag_colors(&db).unwrap(), in_data)
        };
        finish_tag_items(&db, &["AAAAAAAA".into(), "BBBBBBBB".into(), "CCCCCCCC".into()], "2026-01-01").unwrap();
        let before = state();

        let snapshot = TagSnapshot::take(&db, 1, Some(&["old", "new"])).unwrap();
        rename_tag(&db, "old", "new", 1).unwrap();
        let change = snapshot.change_until_now(&db).unwrap();
        let after = state();
        assert_ne!(before, after);
        assert_eq!(apply_tag_change(&db, &change, true).unwrap(), ["AAAAAAAA", "BBBBBBBB"]);
        assert_eq!(state(), before);
        assert_eq!(apply_tag_change(&db, &change, false).unwrap(), ["AAAAAAAA", "BBBBBBBB"]);
        assert_eq!(state(), after);

        // All automatic tags: a snapshot without names. Only what changed is recorded.
        let snapshot = TagSnapshot::take(&db, 1, None).unwrap();
        delete_automatic_tags(&db, 1).unwrap();
        let change = snapshot.change_until_now(&db).unwrap();
        assert_eq!(change.removed.len(), 1);
        assert_eq!((change.removed[0].item_key.as_str(), change.removed[0].kind), ("BBBBBBBB", 1));
        assert_eq!((change.added.as_slice(), &change.colors), ([].as_slice(), &None));
        apply_tag_change(&db, &change, true).unwrap();
        assert_eq!(state(), after);
    }

    #[test]
    fn taking_back_a_tag_change_keeps_newer_colours_and_skips_erased_items() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for key in ["AAAAAAAA", "BBBBBBBB"] {
            let item = json!({ "key": key, "itemType": "book", "title": key, "tags": [{ "tag": "gone" }] });
            insert_test_item(&db, item, None, 0);
        }
        set_tag_colors(&db, &[("gone".into(), "#FF0000".into())]).unwrap();
        let snapshot = TagSnapshot::take(&db, 1, Some(&["gone"])).unwrap();
        delete_tags(&db, &["gone".into()], 1).unwrap();
        let change = snapshot.change_until_now(&db).unwrap();
        assert!(change.colors.is_some());
        db.execute("DELETE FROM items WHERE key = 'AAAAAAAA'", &[]).unwrap();
        set_tag_colors(&db, &[("other".into(), "#0000FF".into())]).unwrap();

        assert_eq!(apply_tag_change(&db, &change, true).unwrap(), ["BBBBBBBB"]);
        assert_eq!(items_with_tag(&db, "gone", 1, false).unwrap(), ["BBBBBBBB"]);
        assert_eq!(get_tag_colors(&db).unwrap()[0].name, "other");

        // A group that became read-only refuses the change.
        db.execute("INSERT INTO libraries(id, type, group_id, name, editable) VALUES(2, 'group', 7, 'Group', 0)", &[]).unwrap();
        db.execute("UPDATE items SET library_id = 2", &[]).unwrap();
        assert!(apply_tag_change(&db, &change, false).is_err());
        assert_eq!(items_with_tag(&db, "gone", 2, false).unwrap(), ["BBBBBBBB"]);
    }

    fn insert_test_attachment(
        db: &dyn SqlBackend,
        key: &str,
        parent: &str,
        content_type: &str,
        path: Option<&str>,
    ) {
        insert_test_item(
            db,
            json!({
                "key": key,
                "itemType": "attachment",
                "title": format!("att {key}"),
                "contentType": content_type,
                "linkMode": "imported_file",
                "parentItem": parent,
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            Some(parent),
            0,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', ?, ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(content_type.to_owned()),
                path.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
            ],
        )
        .unwrap();
    }

    struct Fixture {
        db: RusqliteBackend,
        dir: TempDir,
        pdf_path: PathBuf,
    }

    fn build_fixture() -> Fixture {
        let dir = TempDir::new("zn-maint");
        let pdf_path = dir.path().join("paper.pdf");
        fs::write(&pdf_path, b"pdf").unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        insert_test_item(
            &db,
            json!({
                "key": "AAAAAAA1",
                "itemType": "journalArticle",
                "title": "Deep learning for radiology",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" }
                ],
                "date": "2020-05-01",
                "abstractNote": "We study neural networks applied to chest imaging.",
                "publicationTitle": "Journal of Medical AI",
                "tags": [{ "tag": "ml" }, { "tag": "imaging" }],
                "collections": ["COLLAAA1"],
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_test_item(
            &db,
            json!({
                "key": "NOTE0001",
                "itemType": "note",
                "note": "<p>Great <b>transformer</b> paper &amp; notes</p>",
                "parentItem": "AAAAAAA1"
            }),
            Some("AAAAAAA1"),
            0,
        );
        insert_test_attachment(&db, "ATT00001", "AAAAAAA1", "text/html", None);
        insert_test_attachment(
            &db,
            "ATT00002",
            "AAAAAAA1",
            "application/pdf",
            Some(&pdf_path.to_string_lossy()),
        );
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00002', 'convolutional segmentation', 'zotero-cache', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();

        insert_test_item(
            &db,
            json!({
                "key": "BBBBBBB2",
                "itemType": "book",
                "title": "Surgical anatomy",
                "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
                "date": "2018",
                "tags": [{ "tag": "imaging" }],
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_test_item(
            &db,
            json!({
                "key": "CCCCCCC3",
                "itemType": "journalArticle",
                "title": "Trashed article about zebras",
                "dateAdded": "2024-01-15T00:00:00Z"
            }),
            None,
            1,
        );
        insert_test_item(
            &db,
            json!({
                "key": "DDDDDDD4",
                "itemType": "journalArticle",
                "title": "Zebra genetics",
                "creators": [
                    { "creatorType": "author", "lastName": "Lee" },
                    { "creatorType": "author", "lastName": "Kim" },
                    { "creatorType": "author", "lastName": "Park" }
                ],
                "date": "March 2022",
                "dateAdded": "2024-04-01T00:00:00Z"
            }),
            None,
            0,
        );
        let missing_epub = dir.path().join("missing.epub");
        insert_test_attachment(
            &db,
            "ATT00003",
            "DDDDDDD4",
            "application/epub+zip",
            Some(&missing_epub.to_string_lossy()),
        );

        db.execute("INSERT INTO collections(key, name) VALUES('COLLAAA1', 'Radiology')", &[])
            .unwrap();
        db.execute(
            "INSERT INTO collection_items VALUES('COLLAAA1', 'AAAAAAA1')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES('ANNO0001', 'ATT00002', '{\"id\":\"ANNO0001\"}', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();

        for k in ["AAAAAAA1", "BBBBBBB2", "CCCCCCC3", "DDDDDDD4"] {
            index_item(&db, k).unwrap();
        }
        db.execute("DELETE FROM sync_outbox", &[]).unwrap();

        Fixture { db, dir, pdf_path }
    }

    fn row_tags(db: &dyn SqlBackend, key: &str) -> Vec<String> {
        db.query_rows(
            "SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()
        .into_iter()
        .map(|r| r.get_str("tag").unwrap().to_owned())
        .collect()
    }

    fn data_tags(db: &dyn SqlBackend, key: &str) -> Vec<String> {
        let s = db
            .query_rows("SELECT data FROM items WHERE key = ?", &[SqlValue::Text(key.to_owned())])
            .unwrap()[0]
            .get_str("data")
            .unwrap()
            .to_owned();
        let v: Value = serde_json::from_str(&s).unwrap();
        let mut out: Vec<String> = v["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["tag"].as_str().unwrap().to_owned())
            .collect();
        out.sort();
        out
    }

    fn has_outbox(db: &dyn SqlBackend, kind: &str, key: &str, op: &str) -> bool {
        !db.query_rows(
            "SELECT 1 FROM sync_outbox WHERE type = ? AND key = ? AND op = ?",
            &[
                SqlValue::Text(kind.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(op.to_owned()),
            ],
        )
        .unwrap()
        .is_empty()
    }

    #[test]
    fn is_inside_matches_ts_tests() {
        let root = TempDir::new("zn-inside");
        let storage = root.path().join("storage");
        let s = storage.to_string_lossy().into_owned();
        let r = root.path().to_string_lossy().into_owned();

        assert!(is_inside(&storage.join("KEY00001").join("paper.pdf").to_string_lossy(), &s));
        assert!(is_inside(&storage.join("KEY00001").join("..notes.pdf").to_string_lossy(), &s));
        assert!(is_inside(&storage.join("..top.pdf").to_string_lossy(), &s));
        assert!(is_inside(&storage.join("a..").join("x.pdf").to_string_lossy(), &s));

        assert!(!is_inside(&root.path().join("outside.pdf").to_string_lossy(), &s));
        assert!(!is_inside(&storage.join("..").join("outside.pdf").to_string_lossy(), &s));
        assert!(!is_inside(&root.path().join("storage2").join("y.pdf").to_string_lossy(), &s));
        assert!(!is_inside(&storage.join("KEY00001").join("..").join("..").join("..").join("outside.pdf").to_string_lossy(), &s));
        assert!(!is_inside(&r, &s));
        assert!(!is_inside(&s, &s));
    }

    #[test]
    fn erase_cascades_updates_search_and_removes_own_files() {
        let fx = build_fixture();
        let storage = fx.dir.path().join("storage");
        let own_dir = storage.join("ATT00002");
        fs::create_dir_all(&own_dir).unwrap();
        let own = own_dir.join("paper.pdf");
        fs::write(&own, b"pdf").unwrap();
        fx.db
            .execute(
                "UPDATE attachments SET path = ? WHERE item_key = 'ATT00002'",
                &[SqlValue::Text(own.to_string_lossy().into_owned())],
            )
            .unwrap();
        let outside = fx.dir.path().join("outside.pdf");
        fs::write(&outside, b"x").unwrap();
        fx.db
            .execute(
                "UPDATE attachments SET path = ? WHERE item_key = 'ATT00001'",
                &[SqlValue::Text(outside.to_string_lossy().into_owned())],
            )
            .unwrap();
        fx.db.execute("DELETE FROM sync_outbox", &[]).unwrap();

        let r = erase_items(
            &fx.db,
            &["AAAAAAA1".to_owned()],
            Some(&storage.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(r.erased, 4);
        assert_eq!(r.top_level, 1);
        assert_eq!(r.files_removed, 1);
        assert_eq!(r.files_kept, 1);
        assert!(!own.exists());
        assert!(!own_dir.exists());
        assert!(outside.exists());
        assert!(fx.pdf_path.exists());

        for k in ["AAAAAAA1", "NOTE0001", "ATT00001", "ATT00002"] {
            assert!(fx
                .db
                .query_rows("SELECT 1 FROM items WHERE key = ?", &[SqlValue::Text(k.to_owned())])
                .unwrap()
                .is_empty());
            assert!(has_outbox(&fx.db, "item", k, "delete"));
            assert!(fx
                .db
                .query_rows(
                    "SELECT 1 FROM sync_outbox WHERE type = 'item' AND key = ? AND op <> 'delete'",
                    &[SqlValue::Text(k.to_owned())]
                )
                .unwrap()
                .is_empty());
        }
        assert!(has_outbox(&fx.db, "annotation", "ANNO0001", "delete"));
        assert!(fx.db.query_rows("SELECT 1 FROM annotations", &[]).unwrap().is_empty());
        assert!(fx.db.query_rows("SELECT 1 FROM fulltext", &[]).unwrap().is_empty());
        assert!(fx.db.query_rows("SELECT 1 FROM collection_items", &[]).unwrap().is_empty());
        assert_eq!(
            fx.db
                .query_rows("SELECT count(*) AS n FROM search WHERE search MATCH 'radiology'", &[])
                .unwrap()[0]
                .get_i64("n"),
            Some(0)
        );
        assert!(!fx
            .db
            .query_rows("SELECT 1 FROM items WHERE key = 'BBBBBBB2'", &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn erase_child_note_reindexes_parent_and_missing_keys() {
        let fx = build_fixture();
        assert_eq!(
            fx.db
                .query_rows("SELECT count(*) AS n FROM search WHERE search MATCH 'transformer'", &[])
                .unwrap()[0]
                .get_i64("n"),
            Some(1)
        );
        erase_items(&fx.db, &["NOTE0001".to_owned()], None).unwrap();
        assert!(!fx
            .db
            .query_rows("SELECT 1 FROM items WHERE key = 'AAAAAAA1'", &[])
            .unwrap()
            .is_empty());
        assert_eq!(
            fx.db
                .query_rows("SELECT count(*) AS n FROM search WHERE search MATCH 'transformer'", &[])
                .unwrap()[0]
                .get_i64("n"),
            Some(0)
        );
        assert!(has_outbox(&fx.db, "item", "NOTE0001", "delete"));

        let r = erase_items(&fx.db, &["NOPE0000".to_owned()], None).unwrap();
        assert_eq!(r.erased, 0);
        assert_eq!(r.missing, vec!["NOPE0000".to_owned()]);
    }

    #[test]
    fn empty_trash_respects_older_than_days() {
        let fx = build_fixture();
        let now = now_ms();
        assert_eq!(
            trash_counts(&fx.db, None, USER_LIBRARY, now).unwrap(),
            TrashCounts { items: 1, total: 1 }
        );
        fx.db
            .execute(
                "UPDATE items SET date_modified = ? WHERE key = 'CCCCCCC3'",
                &[SqlValue::Text(format_iso_utc(now))],
            )
            .unwrap();
        let keys_old = trashed_keys(&fx.db, Some(30.0), USER_LIBRARY, now).unwrap();
        assert!(keys_old.is_empty());

        let keys_all = trashed_keys(&fx.db, None, USER_LIBRARY, now).unwrap();
        let r = erase_items(&fx.db, &keys_all, None).unwrap();
        assert_eq!(r.erased, 1);
        assert!(fx
            .db
            .query_rows("SELECT 1 FROM items WHERE key = 'CCCCCCC3'", &[])
            .unwrap()
            .is_empty());
        assert!(has_outbox(&fx.db, "item", "CCCCCCC3", "delete"));
    }

    #[test]
    fn tags_rename_merge_delete_automatic_and_prune() {
        let fx = build_fixture();
        set_tag_colors(
            &fx.db,
            &[
                ("ml".into(), "#FF6666".into()),
                ("other".into(), "#00AA00".into()),
            ],
        )
        .unwrap();
        let r = rename_tag(&fx.db, "ml", "machine learning", USER_LIBRARY).unwrap();
        assert_eq!(
            r,
            TagRenameReport {
                items: 1,
                merged: false
            }
        );
        assert_eq!(row_tags(&fx.db, "AAAAAAA1"), vec!["imaging", "machine learning"]);
        assert_eq!(data_tags(&fx.db, "AAAAAAA1"), vec!["imaging", "machine learning"]);
        assert!(has_outbox(&fx.db, "item", "AAAAAAA1", "upsert"));
        let colors = get_tag_colors(&fx.db).unwrap();
        assert_eq!(
            colors,
            vec![
                TagColor {
                    name: "machine learning".into(),
                    color: "#FF6666".into(),
                    position: 0
                },
                TagColor {
                    name: "other".into(),
                    color: "#00AA00".into(),
                    position: 1
                },
            ]
        );
        assert_eq!(
            fx.db
                .query_rows(
                    "SELECT count(*) AS n FROM search WHERE search MATCH 'tags:\"machine learning\"'",
                    &[]
                )
                .unwrap()[0]
                .get_i64("n"),
            Some(1)
        );

        // Merge onto existing tag
        set_tag_colors(
            &fx.db,
            &[
                ("machine learning".into(), "#FF6666".into()),
                ("imaging".into(), "#0000FF".into()),
                ("stale".into(), "#123456".into()),
            ],
        )
        .unwrap();
        let mr = rename_tag(&fx.db, "machine learning", "imaging", USER_LIBRARY).unwrap();
        assert!(mr.merged);
        assert_eq!(row_tags(&fx.db, "AAAAAAA1"), vec!["imaging"]);
        assert_eq!(data_tags(&fx.db, "AAAAAAA1"), vec!["imaging"]);

        // Prune unused color "stale"
        let pr = prune_unused_tag_colors(&fx.db).unwrap();
        assert_eq!(pr.colors_removed, 1);
        assert_eq!(
            get_tag_colors(&fx.db).unwrap(),
            vec![TagColor {
                name: "imaging".into(),
                color: "#0000FF".into(),
                position: 0
            }]
        );

        // Delete tag
        let dr = delete_tags(&fx.db, &["imaging".into()], USER_LIBRARY).unwrap();
        assert_eq!(dr, TagDeleteReport { tags: 1, items: 2 });
        assert!(row_tags(&fx.db, "AAAAAAA1").is_empty());
        assert!(data_tags(&fx.db, "BBBBBBB2").is_empty());
        assert!(get_tag_colors(&fx.db).unwrap().is_empty());

        // Automatic tags
        fx.db
            .execute(
                "INSERT INTO item_tags(item_key, tag, type) VALUES('AAAAAAA1', 'manual', 0), ('BBBBBBB2', 'auto1', 1), ('BBBBBBB2', 'manual', 1), ('DDDDDDD4', 'auto1', 1)",
                &[],
            )
            .unwrap();
        let autos = automatic_tags(&fx.db, USER_LIBRARY).unwrap();
        assert_eq!(
            autos,
            vec![
                TagCount {
                    tag: "auto1".into(),
                    count: 2
                },
                TagCount {
                    tag: "manual".into(),
                    count: 1
                },
            ]
        );
        let dar = delete_automatic_tags(&fx.db, USER_LIBRARY).unwrap();
        assert_eq!(dar, TagDeleteReport { tags: 2, items: 2 });
        assert_eq!(row_tags(&fx.db, "AAAAAAA1"), vec!["manual"]);
        assert!(row_tags(&fx.db, "BBBBBBB2").is_empty());
        assert!(row_tags(&fx.db, "DDDDDDD4").is_empty());
    }

    #[test]
    fn sanitize_and_base_name_and_rename_files() {
        assert_eq!(sanitize_file_name("A: B/C\\D*E?\"F<G>H|I", false), "A BCDEFGHI");
        assert_eq!(sanitize_file_name("  ..trailing dots.. ", false), "trailing dots");
        assert_eq!(sanitize_file_name("CON", false), "_CON");
        assert_eq!(sanitize_file_name("tab\there\nnewline", false), "tab here newline");
        let repeated = "word ".repeat(60);
        let long = base_name_for(Some("Smith et al."), Some(2020), Some(&repeated)).unwrap();
        assert!(long.starts_with("Smith et al. - 2020 - word"));
        assert!(long.len() <= "Smith et al. - 2020 - ".len() + 100);
        assert_eq!(base_name_for(None, None, None), None);
        assert_eq!(
            base_name_for(Some("Lee"), None, Some("Zebra: genetics?")).as_deref(),
            Some("Lee - Zebra genetics")
        );

        let fx = build_fixture();
        let storage = fx.dir.path().join("storage");
        let att_dir = storage.join("ATT00002");
        fs::create_dir_all(&att_dir).unwrap();
        let own = att_dir.join("download.pdf");
        fs::write(&own, b"pdf").unwrap();
        fx.db
            .execute(
                "UPDATE attachments SET path = ? WHERE item_key = 'ATT00002'",
                &[SqlValue::Text(own.to_string_lossy().into_owned())],
            )
            .unwrap();
        fx.db
            .execute(
                "UPDATE items SET title = 'download.pdf', data = json_set(data, '$.title', 'download.pdf') WHERE key = 'ATT00002'",
                &[],
            )
            .unwrap();
        fx.db.execute("DELETE FROM sync_outbox", &[]).unwrap();

        let keys = vec![
            "ATT00002".into(),
            "ATT00001".into(),
            "ATT00003".into(),
            "NOTE0001".into(),
            "AAAAAAA1".into(),
        ];
        let results = rename_files(&fx.db, &keys, Some(&storage.to_string_lossy())).unwrap();
        let by: HashMap<String, RenameResult> =
            results.into_iter().map(|r| (r.key.clone(), r)).collect();
        let expected = att_dir.join("Smith and Jones - 2020 - Deep learning for radiology.pdf");
        assert_eq!(by["ATT00002"].status, RenameStatus::Renamed);
        assert_eq!(
            by["ATT00002"].path.as_deref(),
            Some(expected.to_string_lossy().as_ref())
        );
        assert!(expected.exists());
        assert!(!own.exists());
        let sql = "SELECT title, json_extract(data, '$.title') AS data_title FROM items WHERE key = 'ATT00002'";
        let titles = fx.db.query_rows(sql, &[]).unwrap();
        let name = expected.file_name().and_then(|n| n.to_str());
        assert_eq!((titles[0].get_str("title"), titles[0].get_str("data_title")), (name, name));
        assert!(has_outbox(&fx.db, "item", "ATT00002", "upsert"));
        for k in ["ATT00001", "ATT00003", "NOTE0001", "AAAAAAA1"] {
            assert_eq!(by[k].status, RenameStatus::Skipped);
            assert!(by[k].reason.is_some());
        }
        // Running again: already named
        let again = rename_files(&fx.db, &["ATT00002".into()], Some(&storage.to_string_lossy())).unwrap();
        assert_eq!(again[0].status, RenameStatus::Skipped);
        assert_eq!(
            again[0].reason.as_deref(),
            Some("already named from parent metadata")
        );
    }

    #[test]
    fn a_capitalization_only_rename_changes_the_name_and_keeps_the_file() {
        const WANTED: &str = "Smith and Jones - 2020 - Deep learning for radiology.pdf";
        let fx = build_fixture();
        let storage = fx.dir.path().join("storage");
        let att_dir = storage.join("ATT00002");
        fs::create_dir_all(&att_dir).unwrap();
        let storage = storage.to_string_lossy().into_owned();
        let lower = att_dir.join(WANTED.to_lowercase());
        let keys = ["ATT00002".to_owned()];
        let opts = RenameOptions {
            own_storage_dir: Some(&storage),
            ..Default::default()
        };

        // Both appliers: in place, and the portable one that copies and removes.
        for portable in [false, true] {
            let _ = fs::remove_file(att_dir.join(WANTED));
            fs::write(&lower, b"only copy").unwrap();
            fx.db
                .execute(
                    "UPDATE attachments SET path = ? WHERE item_key = 'ATT00002'",
                    &[SqlValue::Text(lower.to_string_lossy().into_owned())],
                )
                .unwrap();

            let results = if portable {
                rename_files_with_fs(&fx.db, &StdFs, &keys, &opts)
            } else {
                rename_files(&fx.db, &keys, Some(&storage))
            }
            .unwrap();

            assert_eq!(results[0].status, RenameStatus::Renamed, "{:?}", results[0].reason);
            let names: Vec<String> = fs::read_dir(&att_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, [WANTED]);
            assert_eq!(fs::read(att_dir.join(WANTED)).unwrap(), b"only copy");
        }
    }

    #[test]
    fn tag_rename_merge_covers_items_that_already_have_both_tags() {
        let fx = build_fixture();
        set_tag_colors(
            &fx.db,
            &[
                ("ml".into(), "#FF6666".into()),
                ("imaging".into(), "#0000FF".into()),
            ],
        )
        .unwrap();
        // AAAAAAA1 has both "ml" and "imaging"; BBBBBBB2 only has "imaging".
        let r = rename_tag(&fx.db, "ml", "imaging", USER_LIBRARY).unwrap();
        assert!(r.merged);
        assert_eq!(row_tags(&fx.db, "AAAAAAA1"), vec!["imaging"]);
        assert_eq!(data_tags(&fx.db, "AAAAAAA1"), vec!["imaging"]);
        assert_eq!(row_tags(&fx.db, "BBBBBBB2"), vec!["imaging"]);
        // the target's own colour wins, the old colour is dropped
        assert_eq!(
            get_tag_colors(&fx.db).unwrap(),
            vec![TagColor {
                name: "imaging".into(),
                color: "#0000FF".into(),
                position: 0
            }]
        );
    }

    #[test]
    fn tag_rename_rejects_a_blank_name_and_allows_a_case_only_change() {
        let fx = build_fixture();
        let err = rename_tag(&fx.db, "ml", "  ", USER_LIBRARY).unwrap_err();
        assert!(matches!(err, CoreError::Http { status: 400, .. }), "{err}");
        let err = rename_tag(&fx.db, "", "x", USER_LIBRARY).unwrap_err();
        assert!(matches!(err, CoreError::Http { status: 400, .. }), "{err}");
        // nothing changed
        assert_eq!(row_tags(&fx.db, "AAAAAAA1"), vec!["imaging", "ml"]);

        rename_tag(&fx.db, "ml", "ML", USER_LIBRARY).unwrap();
        assert_eq!(row_tags(&fx.db, "AAAAAAA1"), vec!["ML", "imaging"]);
        assert_eq!(data_tags(&fx.db, "AAAAAAA1"), vec!["ML", "imaging"]);
    }

    #[test]
    fn rename_files_never_touches_files_outside_zincs_own_storage() {
        let fx = build_fixture();
        let storage = fx.dir.path().join("storage");
        // ATT00002 points at paper.pdf in the temp folder, outside the storage folder.
        let results = rename_files(
            &fx.db,
            &["ATT00002".into()],
            Some(&storage.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, RenameStatus::Skipped);
        assert!(
            results[0]
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("own storage")),
            "{:?}",
            results[0].reason
        );
        assert!(fx.pdf_path.exists(), "the file stays where it was");
        assert!(!has_outbox(&fx.db, "item", "ATT00002", "upsert"));
    }
}
