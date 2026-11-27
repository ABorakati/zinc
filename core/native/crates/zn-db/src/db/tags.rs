//! Tag listing, tag colors, and item tag mutations (`core/src/db.ts`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::keys::{in_tx, resolve_now_iso};
use crate::db::libraries::assert_item_writable;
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
    in_tx(db, || {
        for raw in tags {
            let tag = raw.trim();
            if !tag.is_empty() {
                db.execute(
                    "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                    &[SqlValue::Text(item_key.to_owned()), SqlValue::Text(tag.to_owned())],
                )?;
            }
        }
        sync_data_tags(db, item_key, &now)
    })
}

pub fn add_tags(db: &dyn SqlBackend, item_key: &str, tags: &[String]) -> CoreResult<()> {
    add_tags_at(db, item_key, tags, None)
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
    in_tx(db, || {
        for tag in tags {
            db.execute(
                "DELETE FROM item_tags WHERE item_key = ? AND tag = ?",
                &[SqlValue::Text(item_key.to_owned()), SqlValue::Text(tag.clone())],
            )?;
        }
        sync_data_tags(db, item_key, &now)
    })
}

pub fn remove_tags(db: &dyn SqlBackend, item_key: &str, tags: &[String]) -> CoreResult<()> {
    remove_tags_at(db, item_key, tags, None)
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

pub fn get_tag_colors(db: &dyn SqlBackend) -> CoreResult<Vec<TagColor>> {
    let rows = db.query_rows("SELECT value FROM meta WHERE name = 'tagColors'", &[])?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("value")) else {
        return Ok(Vec::new());
    };
    match serde_json::from_str::<Vec<TagColor>>(raw) {
        Ok(list) => Ok(list),
        Err(_) => Ok(Vec::new()),
    }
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

pub fn set_tag_colors(db: &dyn SqlBackend, input: &Value) -> CoreResult<Vec<TagColor>> {
    let colors = normalize_tag_colors(input)?;
    let encoded = serde_json::to_string(&colors)?;
    db.execute(
        "INSERT INTO meta(name, value) VALUES('tagColors', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(encoded)],
    )?;
    Ok(colors)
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
}
