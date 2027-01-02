//! Tag listing, tag colors, and item tag mutations (`core/src/db.ts`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::db::keys::{in_tx, resolve_now_iso};
use crate::db::libraries::{assert_item_writable, assert_writable, USER_LIBRARY};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagCount {
    pub tag: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagColor {
    pub name: String,
    pub color: String,
    pub position: usize,
}

fn item_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

fn sync_data_tags(db: &dyn SqlBackend, item_key: &str, now: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let arr: Vec<Value> = rows
        .into_iter()
        .filter_map(|r| {
            let tag = r.get_str("tag")?.to_owned();
            let ty = r.get_i64("type").unwrap_or(0);
            if ty != 0 {
                Some(json!({ "tag": tag, "type": ty }))
            } else {
                Some(json!({ "tag": tag }))
            }
        })
        .collect();
    let json_tags = serde_json::to_string(&arr)?;
    db.execute(
        "UPDATE items SET data = json_set(data, '$.tags', json(?), '$.dateModified', ?), date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(json_tags),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(item_key.to_owned()),
        ],
    )?;
    Ok(())
}

const KEY_CHUNK_SIZE: usize = 500;

fn add_tags_inner(
    db: &dyn SqlBackend,
    item_key: &str,
    tags: &[String],
    now: &str,
) -> CoreResult<()> {
    for raw in tags {
        let tag = raw.trim();
        if !tag.is_empty() {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                &[SqlValue::Text(item_key.to_owned()), SqlValue::Text(tag.to_owned())],
            )?;
        }
    }
    sync_data_tags(db, item_key, now)
}

fn remove_tags_inner(
    db: &dyn SqlBackend,
    item_key: &str,
    tags: &[String],
    now: &str,
) -> CoreResult<()> {
    for tag in tags {
        db.execute(
            "DELETE FROM item_tags WHERE item_key = ? AND tag = ?",
            &[SqlValue::Text(item_key.to_owned()), SqlValue::Text(tag.clone())],
        )?;
    }
    sync_data_tags(db, item_key, now)
}

/// Returns existing keys from `item_keys` (deduplicated, in input order) where the presence
/// of `tag` differs from `want_present`. Refuses read-only libraries once per library id.
fn collect_tag_targets(
    db: &dyn SqlBackend,
    item_keys: &[String],
    tag: &str,
    want_present: bool,
) -> CoreResult<Vec<String>> {
    let mut seen = HashSet::with_capacity(item_keys.len());
    let mut unique_keys = Vec::with_capacity(item_keys.len());
    for k in item_keys {
        if seen.insert(k.as_str()) {
            unique_keys.push(k.as_str());
        }
    }
    if unique_keys.is_empty() {
        return Ok(Vec::new());
    }

    let mut checked_libs = BTreeSet::new();
    let mut state_by_key = HashMap::with_capacity(unique_keys.len());
    for chunk in unique_keys.chunks(KEY_CHUNK_SIZE) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT i.key, i.library_id,
                    EXISTS(SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag = ?) AS has_tag
             FROM items i
             WHERE i.key IN ({placeholders})"
        );
        let mut params = Vec::with_capacity(chunk.len() + 1);
        params.push(SqlValue::Text(tag.to_owned()));
        for &k in chunk {
            params.push(SqlValue::Text(k.to_owned()));
        }
        let rows = db.query_rows(&sql, &params)?;
        for r in rows {
            let Some(k) = r.get_str("key") else {
                continue;
            };
            checked_libs.insert(r.get_i64("library_id").unwrap_or(USER_LIBRARY));
            let has_tag = r.get_i64("has_tag").unwrap_or(0) != 0;
            state_by_key.insert(k.to_owned(), has_tag);
        }
    }

    for lib_id in checked_libs {
        assert_writable(db, lib_id)?;
    }

    let mut changed = Vec::new();
    for k in unique_keys {
        if let Some(&has_tag) = state_by_key.get(k) {
            if has_tag != want_present {
                changed.push(k.to_owned());
            }
        }
    }
    Ok(changed)
}

pub fn add_tags_at(
    db: &dyn SqlBackend,
    item_key: &str,
    tags: &[String],
    now_iso: Option<&str>,
) -> CoreResult<()> {
    if !item_exists(db, item_key)? {
        return Err(CoreError::http(404, "item not found"));
    }
    assert_item_writable(db, item_key)?;
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || add_tags_inner(db, item_key, tags, &now))
}

pub fn add_tags(db: &dyn SqlBackend, item_key: &str, tags: &[String]) -> CoreResult<()> {
    add_tags_at(db, item_key, tags, None)
}

/// Adds `tag` to all existing items in `item_keys` that lack it, in a single transaction.
/// Returns the keys that changed (deduplicated, in input order). Missing keys are skipped,
/// items that already have `tag` are untouched (including `dateModified`), and read-only
/// libraries are refused once per library id.
pub fn add_tag_to_items_at(
    db: &dyn SqlBackend,
    item_keys: &[String],
    tag: &str,
    now_iso: Option<&str>,
) -> CoreResult<Vec<String>> {
    let tag = tag.trim();
    if tag.is_empty() || item_keys.is_empty() {
        return Ok(Vec::new());
    }
    let now = resolve_now_iso(db, now_iso);
    let tag_slice = [tag.to_owned()];
    in_tx(db, || {
        let changed = collect_tag_targets(db, item_keys, tag, true)?;
        for key in &changed {
            add_tags_inner(db, key, &tag_slice, &now)?;
        }
        Ok(changed)
    })
}

pub fn add_tag_to_items(
    db: &dyn SqlBackend,
    item_keys: &[String],
    tag: &str,
) -> CoreResult<Vec<String>> {
    add_tag_to_items_at(db, item_keys, tag, None)
}

pub fn remove_tags_at(
    db: &dyn SqlBackend,
    item_key: &str,
    tags: &[String],
    now_iso: Option<&str>,
) -> CoreResult<()> {
    if !item_exists(db, item_key)? {
        return Err(CoreError::http(404, "item not found"));
    }
    assert_item_writable(db, item_key)?;
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || remove_tags_inner(db, item_key, tags, &now))
}

pub fn remove_tags(db: &dyn SqlBackend, item_key: &str, tags: &[String]) -> CoreResult<()> {
    remove_tags_at(db, item_key, tags, None)
}

/// Removes `tag` from all existing items in `item_keys` that have it, in a single transaction.
/// Returns the keys that changed (deduplicated, in input order). Missing keys are skipped,
/// items that lack `tag` are untouched (including `dateModified`), and read-only libraries
/// are refused once per library id.
pub fn remove_tag_from_items_at(
    db: &dyn SqlBackend,
    item_keys: &[String],
    tag: &str,
    now_iso: Option<&str>,
) -> CoreResult<Vec<String>> {
    if item_keys.is_empty() {
        return Ok(Vec::new());
    }
    let now = resolve_now_iso(db, now_iso);
    let tag_slice = [tag.to_owned()];
    in_tx(db, || {
        let changed = collect_tag_targets(db, item_keys, tag, false)?;
        for key in &changed {
            remove_tags_inner(db, key, &tag_slice, &now)?;
        }
        Ok(changed)
    })
}

pub fn remove_tag_from_items(
    db: &dyn SqlBackend,
    item_keys: &[String],
    tag: &str,
) -> CoreResult<Vec<String>> {
    remove_tag_from_items_at(db, item_keys, tag, None)
}

pub fn list_tags(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<TagCount>> {
    let rows = db.query_rows(
        "SELECT t.tag, count(*) AS count FROM item_tags t JOIN items i ON i.key = t.item_key
         WHERE i.deleted = 0 AND i.library_id = ? GROUP BY t.tag ORDER BY t.tag COLLATE NOCASE",
        &[SqlValue::Integer(library_id)],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(TagCount {
                tag: r.get_str("tag")?.to_owned(),
                count: r.get_i64("count").unwrap_or(0),
            })
        })
        .collect())
}

// ---------------------------------------------------------------- tag colours

/// `meta.name` key storing coloured tags for `library_id`.
/// My Library keeps the legacy `"tagColors"` key; group libraries are isolated per library id.
pub fn tag_colors_meta_key(library_id: i64) -> String {
    if library_id == USER_LIBRARY {
        "tagColors".to_owned()
    } else {
        format!("tagColors:{library_id}")
    }
}

pub fn get_tag_colors_for(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<TagColor>> {
    let key = tag_colors_meta_key(library_id);
    let rows = db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        &[SqlValue::Text(key)],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("value")) else {
        return Ok(Vec::new());
    };
    match serde_json::from_str::<Vec<TagColor>>(raw) {
        Ok(list) => Ok(list),
        Err(_) => Ok(Vec::new()),
    }
}

pub fn get_tag_colors(db: &dyn SqlBackend) -> CoreResult<Vec<TagColor>> {
    get_tag_colors_for(db, USER_LIBRARY)
}

fn is_hex_color(s: &str) -> bool {
    s.starts_with('#')
        && (s.len() == 4 || s.len() == 7)
        && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Validates and normalises tag colors (hex colours, unique names, positions renumbered 0..n-1).
pub fn normalize_tag_colors(input: &Value) -> CoreResult<Vec<TagColor>> {
    let Some(arr) = input.as_array() else {
        return Err(CoreError::http(400, "body must be an array of {name, color}"));
    };
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for e in arr {
        let Some(obj) = e.as_object() else {
            return Err(CoreError::http(400, "invalid tag colour entry"));
        };
        let Some(name_raw) = obj.get("name").and_then(Value::as_str) else {
            return Err(CoreError::http(400, "tag colour name is required"));
        };
        let name = name_raw.trim();
        if name.is_empty() {
            return Err(CoreError::http(400, "tag colour name is required"));
        }
        let color = obj.get("color").and_then(Value::as_str).unwrap_or("");
        if !is_hex_color(color) {
            return Err(CoreError::http(
                400,
                format!("invalid colour for \"{name_raw}\": expected hex like #FF6666"),
            ));
        }
        if !seen.insert(name.to_owned()) {
            return Err(CoreError::http(400, format!("duplicate tag colour name: {name}")));
        }
        out.push(TagColor {
            name: name.to_owned(),
            color: color.to_owned(),
            position: out.len(),
        });
    }
    Ok(out)
}

fn api_version_meta_key(library_id: i64) -> String {
    format!("zotero_api_version:{library_id}")
}

fn settings_meta_key(library_id: i64) -> String {
    format!("zotero_synced_settings_meta:{library_id}")
}

fn deleted_settings_meta_key(library_id: i64) -> String {
    format!("zotero_deleted_settings:{library_id}")
}

fn tag_colors_api_value(colors: &[TagColor]) -> Value {
    Value::Array(
        colors
            .iter()
            .map(|c| json!({ "name": c.name, "color": c.color }))
            .collect(),
    )
}

fn current_library_api_version(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let meta_key = api_version_meta_key(library_id);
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

fn bump_library_api_version(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let next = current_library_api_version(db, library_id)? + 1;
    let meta_key = api_version_meta_key(library_id);
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(meta_key), SqlValue::Text(next.to_string())],
    )?;
    Ok(next)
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

fn save_tracked_settings_meta(
    db: &dyn SqlBackend,
    library_id: i64,
    meta: &Map<String, Value>,
) -> CoreResult<()> {
    let key = settings_meta_key(library_id);
    let encoded = serde_json::to_string(meta)?;
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(key), SqlValue::Text(encoded)],
    )?;
    Ok(())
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

fn save_deleted_settings(
    db: &dyn SqlBackend,
    library_id: i64,
    deleted: &BTreeMap<String, i64>,
) -> CoreResult<()> {
    let key = deleted_settings_meta_key(library_id);
    let encoded = serde_json::to_string(deleted)?;
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(key), SqlValue::Text(encoded)],
    )?;
    Ok(())
}

/// Writes `tagColors` and updates local-API version/deletion tracking inside an existing
/// transaction. Returns `(colors, library_api_version)`.
pub fn write_tag_colors_in_tx(
    db: &dyn SqlBackend,
    library_id: i64,
    input: &Value,
) -> CoreResult<(Vec<TagColor>, i64)> {
    assert_writable(db, library_id)?;
    let colors = normalize_tag_colors(input)?;
    if colors.is_empty() {
        let (_, ver) = clear_tag_colors_in_tx(db, library_id)?;
        return Ok((colors, ver));
    }

    let existing_colors = get_tag_colors_for(db, library_id)?;
    let existing_val = (!existing_colors.is_empty()).then(|| tag_colors_api_value(&existing_colors));
    let api_val = tag_colors_api_value(&colors);
    let mut tracked = load_tracked_settings_meta(db, library_id)?;
    let mut deleted = load_deleted_settings(db, library_id)?;
    let prev = tracked.get("tagColors").and_then(|entry| {
        let val = entry.get("value")?.clone();
        let ver = entry.get("version").and_then(Value::as_i64)?;
        Some((val, ver))
    });

    let encoded = serde_json::to_string(&colors)?;
    let key = tag_colors_meta_key(library_id);
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(key), SqlValue::Text(encoded)],
    )?;

    let had_deleted = deleted.remove("tagColors").is_some();
    let ver = match prev {
        Some((prev_val, _))
            if prev_val == api_val
                && existing_val.as_ref() == Some(&api_val)
                && !had_deleted =>
        {
            current_library_api_version(db, library_id)?
        }
        _ => {
            let ver = bump_library_api_version(db, library_id)?;
            tracked.insert(
                "tagColors".to_owned(),
                json!({ "value": api_val, "version": ver }),
            );
            save_tracked_settings_meta(db, library_id, &tracked)?;
            if had_deleted {
                save_deleted_settings(db, library_id, &deleted)?;
            }
            ver
        }
    };
    Ok((colors, ver))
}

pub fn set_tag_colors_for(
    db: &dyn SqlBackend,
    library_id: i64,
    input: &Value,
) -> CoreResult<Vec<TagColor>> {
    let (colors, _) = in_tx(db, || write_tag_colors_in_tx(db, library_id, input))?;
    Ok(colors)
}

pub fn set_tag_colors(db: &dyn SqlBackend, input: &Value) -> CoreResult<Vec<TagColor>> {
    set_tag_colors_for(db, USER_LIBRARY, input)
}

/// Removes `tagColors` and records the deletion inside an existing transaction.
/// Returns `(had_stored_colors, library_api_version)`.
pub fn clear_tag_colors_in_tx(db: &dyn SqlBackend, library_id: i64) -> CoreResult<(bool, i64)> {
    assert_writable(db, library_id)?;
    let had_non_empty = !get_tag_colors_for(db, library_id)?.is_empty();
    let key = tag_colors_meta_key(library_id);
    let deleted_rows = db.execute("DELETE FROM meta WHERE name = ?", &[SqlValue::Text(key)])?;
    let mut tracked = load_tracked_settings_meta(db, library_id)?;
    let had_tracked = tracked.remove("tagColors").is_some();

    if had_non_empty || had_tracked {
        let ver = bump_library_api_version(db, library_id)?;
        save_tracked_settings_meta(db, library_id, &tracked)?;
        let mut deleted = load_deleted_settings(db, library_id)?;
        deleted.insert("tagColors".to_owned(), ver);
        save_deleted_settings(db, library_id, &deleted)?;
        Ok((deleted_rows > 0 || had_non_empty, ver))
    } else {
        Ok((deleted_rows > 0, current_library_api_version(db, library_id)?))
    }
}

/// Removes the stored tag colours for `library_id`. Returns `true` if any colours were stored.
pub fn clear_tag_colors_for(db: &dyn SqlBackend, library_id: i64) -> CoreResult<bool> {
    let (cleared, _) = in_tx(db, || clear_tag_colors_in_tx(db, library_id))?;
    Ok(cleared)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;

    fn http_status<T>(res: CoreResult<T>) -> Option<u16> {
        match res {
            Err(CoreError::Http { status, .. }) => Some(status),
            _ => None,
        }
    }

    #[test]
    fn tag_colors_lifecycle_and_validation() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(get_tag_colors(&db).unwrap().is_empty());

        let put = set_tag_colors(
            &db,
            &json!([
                { "name": "ml", "color": "#FF6666", "position": 7 },
                { "name": "imaging", "color": "#2ea8e5" }
            ]),
        )
        .unwrap();
        assert_eq!(
            put,
            vec![
                TagColor {
                    name: "ml".into(),
                    color: "#FF6666".into(),
                    position: 0
                },
                TagColor {
                    name: "imaging".into(),
                    color: "#2ea8e5".into(),
                    position: 1
                },
            ]
        );
        assert_eq!(get_tag_colors(&db).unwrap(), put);

        assert_eq!(http_status(set_tag_colors(&db, &json!([{ "name": "a", "color": "red" }]))), Some(400));
        assert_eq!(http_status(set_tag_colors(&db, &json!([{ "name": "a", "color": "#12345" }]))), Some(400));
        assert_eq!(
            http_status(set_tag_colors(
                &db,
                &json!([{ "name": "a", "color": "#fff" }, { "name": "a", "color": "#000000" }])
            )),
            Some(400)
        );
        assert_eq!(http_status(set_tag_colors(&db, &json!([{ "name": " ", "color": "#fff" }]))), Some(400));
        assert_eq!(http_status(set_tag_colors(&db, &json!({ "name": "a", "color": "#fff" }))), Some(400));

        // Failed puts leave stored value untouched
        assert_eq!(get_tag_colors(&db).unwrap(), put);

        assert!(set_tag_colors(&db, &json!([])).unwrap().is_empty());
        assert!(get_tag_colors(&db).unwrap().is_empty());
    }

    #[test]
    fn tag_colors_per_library_isolation_clear_and_read_only_guard() {
        use crate::db::libraries::{upsert_group_library, GroupInfo};

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let rw = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 101,
                name: "Writable Group".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let ro = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 102,
                name: "Read-Only Group".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();

        set_tag_colors(&db, &json!([{ "name": "personal", "color": "#ff0000" }])).unwrap();
        set_tag_colors_for(&db, rw.id, &json!([{ "name": "shared", "color": "#00ff00" }])).unwrap();

        assert_eq!(get_tag_colors(&db).unwrap().len(), 1);
        assert_eq!(get_tag_colors(&db).unwrap()[0].name, "personal");
        assert_eq!(get_tag_colors_for(&db, rw.id).unwrap().len(), 1);
        assert_eq!(get_tag_colors_for(&db, rw.id).unwrap()[0].name, "shared");
        assert!(get_tag_colors_for(&db, ro.id).unwrap().is_empty());

        assert_eq!(
            http_status(set_tag_colors_for(
                &db,
                ro.id,
                &json!([{ "name": "nope", "color": "#111111" }])
            )),
            Some(403)
        );
        assert_eq!(http_status(clear_tag_colors_for(&db, ro.id)), Some(403));

        assert!(clear_tag_colors_for(&db, rw.id).unwrap());
        assert!(!clear_tag_colors_for(&db, rw.id).unwrap());
        assert!(get_tag_colors_for(&db, rw.id).unwrap().is_empty());
        assert_eq!(get_tag_colors(&db).unwrap().len(), 1);
    }

    #[test]
    fn add_remove_and_list_tags() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('ITEM0001', 'journalArticle', 'T', '{\"key\":\"ITEM0001\",\"itemType\":\"journalArticle\"}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        add_tags(&db, "ITEM0001", &[" ml ".into(), "".into(), "imaging".into(), "ml".into()]).unwrap();
        assert_eq!(
            list_tags(&db, 1).unwrap(),
            vec![
                TagCount { tag: "imaging".into(), count: 1 },
                TagCount { tag: "ml".into(), count: 1 },
            ]
        );
        remove_tags(&db, "ITEM0001", &["ml".into()]).unwrap();
        assert_eq!(
            list_tags(&db, 1).unwrap(),
            vec![TagCount { tag: "imaging".into(), count: 1 }]
        );
        assert_eq!(http_status(add_tags(&db, "MISSING1", &["x".into()])), Some(404));
    }

    struct CountingBackend<'a> {
        inner: &'a RusqliteBackend,
        begins: std::cell::Cell<usize>,
        commits: std::cell::Cell<usize>,
        rollbacks: std::cell::Cell<usize>,
        library_queries: std::cell::Cell<usize>,
        fail_after_executes: Option<usize>,
        executes: std::cell::Cell<usize>,
    }

    impl<'a> CountingBackend<'a> {
        fn new(inner: &'a RusqliteBackend) -> Self {
            Self {
                inner,
                begins: std::cell::Cell::new(0),
                commits: std::cell::Cell::new(0),
                rollbacks: std::cell::Cell::new(0),
                library_queries: std::cell::Cell::new(0),
                fail_after_executes: None,
                executes: std::cell::Cell::new(0),
            }
        }
    }

    impl SqlBackend for CountingBackend<'_> {
        fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<zn_base::traits::SqlRow>> {
            if sql.contains("FROM libraries") {
                self.library_queries.set(self.library_queries.get() + 1);
            }
            self.inner.query_rows(sql, params)
        }

        fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
            let n = self.executes.get() + 1;
            self.executes.set(n);
            if let Some(limit) = self.fail_after_executes
                && n > limit
            {
                return Err(CoreError::Sql("injected write failure".into()));
            }
            self.inner.execute(sql, params)
        }

        fn execute_batch(&self, sql: &str) -> CoreResult<()> {
            self.inner.execute_batch(sql)
        }

        fn last_insert_rowid(&self) -> CoreResult<i64> {
            self.inner.last_insert_rowid()
        }

        fn begin_transaction(&self) -> CoreResult<()> {
            self.begins.set(self.begins.get() + 1);
            self.inner.begin_transaction()
        }

        fn commit(&self) -> CoreResult<()> {
            self.commits.set(self.commits.get() + 1);
            self.inner.commit()
        }

        fn rollback(&self) -> CoreResult<()> {
            self.rollbacks.set(self.rollbacks.get() + 1);
            self.inner.rollback()
        }
    }

    fn insert_test_item(db: &RusqliteBackend, key: &str, library_id: i64, modified: &str) {
        let data = json!({
            "key": key,
            "itemType": "journalArticle",
            "title": key,
            "tags": [],
            "dateModified": modified
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES(?, 'journalArticle', ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(data.to_string()),
                SqlValue::Text(modified.to_owned()),
                SqlValue::Text(modified.to_owned()),
                SqlValue::Integer(library_id),
            ],
        )
        .unwrap();
    }

    fn item_data_and_modified(db: &RusqliteBackend, key: &str) -> (Value, String) {
        let rows = db
            .query_rows(
                "SELECT data, date_modified FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .unwrap();
        let data: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
        let modified = rows[0].get_str("date_modified").unwrap().to_owned();
        (data, modified)
    }

    #[test]
    fn bulk_add_and_remove_tag_single_tx_preserves_untouched_and_types() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let old_ts = "2024-01-01T00:00:00Z";
        let new_ts = "2025-02-02T12:00:00Z";
        let later_ts = "2025-03-03T12:00:00Z";

        insert_test_item(&db, "ITEM0001", 1, old_ts);
        insert_test_item(&db, "ITEM0002", 1, old_ts);
        insert_test_item(&db, "ITEM0003", 1, old_ts);

        // ITEM0001 has an automatic tag ("auto", type 1) and manual tag ("alpha", type 0).
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES('ITEM0001', 'auto', 1), ('ITEM0001', 'alpha', 0)",
            &[],
        )
        .unwrap();
        // ITEM0002 already has "Starred" (type 1 automatic).
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES('ITEM0002', 'Starred', 1)",
            &[],
        )
        .unwrap();
        sync_data_tags(&db, "ITEM0001", old_ts).unwrap();
        sync_data_tags(&db, "ITEM0002", old_ts).unwrap();

        let keys = vec![
            "ITEM0001".to_owned(),
            "MISSING1".to_owned(),
            "ITEM0002".to_owned(),
            "ITEM0001".to_owned(),
            "ITEM0003".to_owned(),
        ];

        let counted = CountingBackend::new(&db);
        let added = add_tag_to_items_at(&counted, &keys, " Starred ", Some(new_ts)).unwrap();
        assert_eq!(added, vec!["ITEM0001", "ITEM0003"]);
        assert_eq!(counted.begins.get(), 1);
        assert_eq!(counted.commits.get(), 1);
        assert_eq!(counted.rollbacks.get(), 0);

        // ITEM0001 keeps existing tag types and alphabetical order.
        let (d1, m1) = item_data_and_modified(&db, "ITEM0001");
        assert_eq!(m1, new_ts);
        assert_eq!(d1["dateModified"], new_ts);
        assert_eq!(
            d1["tags"],
            json!([
                { "tag": "Starred" },
                { "tag": "alpha" },
                { "tag": "auto", "type": 1 }
            ])
        );
        // ITEM0002 already had the tag: completely untouched including dateModified and type.
        let (d2, m2) = item_data_and_modified(&db, "ITEM0002");
        assert_eq!(m2, old_ts);
        assert_eq!(d2["dateModified"], old_ts);
        assert_eq!(d2["tags"], json!([{ "tag": "Starred", "type": 1 }]));

        let (d3, m3) = item_data_and_modified(&db, "ITEM0003");
        assert_eq!(m3, new_ts);
        assert_eq!(d3["tags"], json!([{ "tag": "Starred" }]));

        // Blank tag is a no-op.
        assert!(add_tag_to_items_at(&db, &keys, "   ", Some(later_ts)).unwrap().is_empty());

        // Bulk remove: ITEM0001 and ITEM0002 have it, ITEM0004 lacks it.
        insert_test_item(&db, "ITEM0004", 1, old_ts);
        let rm_keys = vec![
            "ITEM0004".to_owned(),
            "MISSING2".to_owned(),
            "ITEM0002".to_owned(),
            "ITEM0001".to_owned(),
            "ITEM0002".to_owned(),
        ];
        let counted_rm = CountingBackend::new(&db);
        let removed = remove_tag_from_items_at(&counted_rm, &rm_keys, "Starred", Some(later_ts)).unwrap();
        assert_eq!(removed, vec!["ITEM0002", "ITEM0001"]);
        assert_eq!(counted_rm.begins.get(), 1);
        assert_eq!(counted_rm.commits.get(), 1);
        assert_eq!(counted_rm.rollbacks.get(), 0);

        let (d1_after, _) = item_data_and_modified(&db, "ITEM0001");
        assert_eq!(
            d1_after["tags"],
            json!([{ "tag": "alpha" }, { "tag": "auto", "type": 1 }])
        );
        let (d4, m4) = item_data_and_modified(&db, "ITEM0004");
        assert_eq!(m4, old_ts);
        assert_eq!(d4["dateModified"], old_ts);
    }

    #[test]
    fn bulk_tag_chunking_over_parameter_limit_and_single_tx() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut keys = Vec::with_capacity(1100);
        in_tx(&db, || {
            for i in 0..1100 {
                let k = format!("CH{i:06}");
                insert_test_item(&db, &k, 1, "2024-01-01T00:00:00Z");
                keys.push(k);
            }
            Ok(())
        })
        .unwrap();

        let counted = CountingBackend::new(&db);
        let added = add_tag_to_items_at(&counted, &keys, "bulk", Some("2025-01-01T00:00:00Z")).unwrap();
        assert_eq!(added.len(), 1100);
        assert_eq!(counted.begins.get(), 1);
        assert_eq!(counted.commits.get(), 1);
        assert_eq!(counted.rollbacks.get(), 0);

        let counted_rm = CountingBackend::new(&db);
        let removed = remove_tag_from_items_at(&counted_rm, &keys, "bulk", Some("2025-01-02T00:00:00Z")).unwrap();
        assert_eq!(removed.len(), 1100);
        assert_eq!(counted_rm.begins.get(), 1);
        assert_eq!(counted_rm.commits.get(), 1);
        assert_eq!(counted_rm.rollbacks.get(), 0);
    }

    #[test]
    fn bulk_tag_checks_read_only_library_once_and_rolls_back_on_error() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ro = crate::db::libraries::upsert_group_library(
            &db,
            &crate::db::libraries::GroupInfo {
                group_id: 777,
                name: "ReadOnly Group".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();
        insert_test_item(&db, "RO000001", ro.id, "2024-01-01T00:00:00Z");
        insert_test_item(&db, "RO000002", ro.id, "2024-01-01T00:00:00Z");
        insert_test_item(&db, "RO000003", ro.id, "2024-01-01T00:00:00Z");
        let ro_keys = vec!["RO000001".into(), "RO000002".into(), "RO000003".into()];

        let counted_ro = CountingBackend::new(&db);
        assert_eq!(http_status(add_tag_to_items(&counted_ro, &ro_keys, "x")), Some(403));
        assert_eq!(counted_ro.library_queries.get(), 1);
        assert_eq!(counted_ro.commits.get(), 0);
        assert_eq!(counted_ro.rollbacks.get(), 1);

        let counted_ro_rm = CountingBackend::new(&db);
        assert_eq!(http_status(remove_tag_from_items(&counted_ro_rm, &ro_keys, "x")), Some(403));
        assert_eq!(counted_ro_rm.library_queries.get(), 1);
        assert_eq!(counted_ro_rm.commits.get(), 0);
        assert_eq!(counted_ro_rm.rollbacks.get(), 1);

        // Error mid-batch rolls back earlier inserts and dateModified updates.
        insert_test_item(&db, "TX000001", 1, "2024-01-01T00:00:00Z");
        insert_test_item(&db, "TX000002", 1, "2024-01-01T00:00:00Z");
        let mut failing = CountingBackend::new(&db);
        failing.fail_after_executes = Some(2); // First item succeeds, second fails on INSERT.
        assert!(
            add_tag_to_items_at(
                &failing,
                &["TX000001".into(), "TX000002".into()],
                "atomic",
                Some("2025-05-05T00:00:00Z"),
            )
            .is_err()
        );
        assert_eq!(failing.begins.get(), 1);
        assert_eq!(failing.commits.get(), 0);
        assert_eq!(failing.rollbacks.get(), 1);
        let (d1, m1) = item_data_and_modified(&db, "TX000001");
        assert_eq!(m1, "2024-01-01T00:00:00Z");
        assert_eq!(d1["tags"], json!([]));
        assert!(list_tags(&db, 1).unwrap().is_empty());
    }
}
