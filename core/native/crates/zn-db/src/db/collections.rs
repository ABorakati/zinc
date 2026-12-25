//! Collection CRUD, hierarchy, and item membership (`core/src/db.ts`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::keys::{generate_key, in_tx, is_valid_key, resolve_now_iso};
use crate::db::libraries::{assert_writable, library_of_collection, library_of_item, USER_LIBRARY};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub key: String,
    pub name: String,
    pub parent_key: Option<String>,
    pub item_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_id: Option<i64>,
}

const COLLECTION_SQL: &str = "SELECT c.key, c.name, c.parent_key, c.library_id,
    COALESCE(cnt.n, 0) AS item_count
    FROM collections c
    LEFT JOIN (
        SELECT ci.collection_key, COUNT(*) AS n
        FROM collection_items ci
        JOIN items i ON i.key = ci.item_key
        WHERE i.deleted = 0 AND i.parent_key IS NULL AND i.library_id = ?1
        GROUP BY ci.collection_key
    ) cnt ON cnt.collection_key = c.key";

fn row_to_collection(r: &SqlRow) -> CoreResult<Collection> {
    let key = r
        .get_str("key")
        .ok_or_else(|| CoreError::Sql("collections row missing key".into()))?
        .to_owned();
    let name = r.get_str("name").unwrap_or("").to_owned();
    let parent_key = r.get_str("parent_key").map(str::to_owned);
    let item_count = r.get_i64("item_count").unwrap_or(0);
    let lib = r.get_i64("library_id").unwrap_or(USER_LIBRARY);
    Ok(Collection {
        key,
        name,
        parent_key,
        item_count,
        library_id: if lib != USER_LIBRARY { Some(lib) } else { None },
    })
}

pub fn list_collections(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<Collection>> {
    let sql =
        format!("{COLLECTION_SQL} WHERE c.library_id = ?1 ORDER BY c.name COLLATE NOCASE, c.key");
    let rows = db.query_rows(&sql, &[SqlValue::Integer(library_id)])?;
    rows.iter().map(row_to_collection).collect()
}

/// Fast collection hierarchy fetch without per-collection item-count joins, used on first paint
/// so collection folders appear in <1 ms while exact item counts hydrate off the UI thread.
pub fn list_collections_without_counts(
    db: &dyn SqlBackend,
    library_id: i64,
) -> CoreResult<Vec<Collection>> {
    const SQL: &str = "SELECT c.key, c.name, c.parent_key, c.library_id, 0 AS item_count \
        FROM collections c WHERE c.library_id = ? ORDER BY c.name COLLATE NOCASE, c.key";
    let rows = db.query_rows(SQL, &[SqlValue::Integer(library_id)])?;
    rows.iter().map(row_to_collection).collect()
}

pub fn get_collection(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<Collection>> {
    const SQL: &str = "SELECT c.key, c.name, c.parent_key, c.library_id, \
        COALESCE(cnt.n, 0) AS item_count \
        FROM collections c \
        LEFT JOIN ( \
            SELECT ci.collection_key, COUNT(*) AS n \
            FROM collection_items ci \
            JOIN items i ON i.key = ci.item_key \
            WHERE ci.collection_key = ?1 AND i.deleted = 0 AND i.parent_key IS NULL \
            GROUP BY ci.collection_key \
        ) cnt ON cnt.collection_key = c.key \
        WHERE c.key = ?1";
    let rows = db.query_rows(SQL, &[SqlValue::Text(key.to_owned())])?;
    rows.first().map(row_to_collection).transpose()
}

pub fn collection_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM collections WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

fn item_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

#[derive(Debug, Clone, Default)]
pub struct CreateCollectionOptions {
    pub key: Option<String>,
}

pub fn create_collection(
    db: &dyn SqlBackend,
    name: &str,
    parent_key: Option<&str>,
    library_id: Option<i64>,
    opts: CreateCollectionOptions,
) -> CoreResult<Collection> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CoreError::http(400, "name is required"));
    }
    let parent_key = parent_key.filter(|s| !s.is_empty());
    if let Some(pk) = parent_key {
        if !collection_exists(db, pk)? {
            return Err(CoreError::http(404, "parent collection not found"));
        }
    }
    // A sub-collection lives in its parent's library.
    let lib = if let Some(pk) = parent_key {
        library_of_collection(db, pk)?
            .ok_or_else(|| CoreError::http(404, "parent collection not found"))?
    } else {
        library_id.unwrap_or(USER_LIBRARY)
    };
    if parent_key.is_some() && library_id.is_some_and(|l| l != lib) {
        return Err(CoreError::http(400, "the parent collection is in another library"));
    }
    assert_writable(db, lib)?;

    let mut key = if let Some(ref custom) = opts.key {
        if !is_valid_key(custom) {
            return Err(CoreError::http(400, "key must be 8 letters or digits"));
        }
        if collection_exists(db, custom)? {
            return Err(CoreError::http(409, format!("collection key already used: {custom}")));
        }
        custom.clone()
    } else {
        generate_key()
    };
    while opts.key.is_none() && collection_exists(db, &key)? {
        key = generate_key();
    }

    let parent_val = match parent_key {
        Some(pk) => SqlValue::Text(pk.to_owned()),
        None => SqlValue::Null,
    };
    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(name.to_owned()),
            parent_val,
            SqlValue::Integer(lib),
        ],
    )?;
    get_collection(db, &key)?.ok_or_else(|| CoreError::Sql("created collection missing".into()))
}

fn descendant_keys(db: &dyn SqlBackend, key: &str) -> CoreResult<Vec<String>> {
    let rows = db.query_rows(
        "WITH RECURSIVE d(key) AS (
            SELECT ? UNION ALL SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key
        ) SELECT key FROM d",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCollectionPatch {
    pub name: Option<String>,
    /// `None` = omitted, `Some(None)` = clear parent, `Some(Some(k))` = set parent.
    pub parent_key: Option<Option<String>>,
}

pub fn update_collection(
    db: &dyn SqlBackend,
    key: &str,
    patch: UpdateCollectionPatch,
) -> CoreResult<Collection> {
    if !collection_exists(db, key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, key)?
        .ok_or_else(|| CoreError::http(404, "collection not found"))?;
    assert_writable(db, lib)?;

    in_tx(db, || {
        if let Some(ref raw_name) = patch.name {
            let name = raw_name.trim();
            if name.is_empty() {
                return Err(CoreError::http(400, "name must not be empty"));
            }
            db.execute(
                "UPDATE collections SET name = ? WHERE key = ?",
                &[SqlValue::Text(name.to_owned()), SqlValue::Text(key.to_owned())],
            )?;
        }
        if let Some(ref pk_opt) = patch.parent_key {
            let parent = pk_opt.as_deref().filter(|s| !s.is_empty());
            if let Some(p) = parent {
                if !collection_exists(db, p)? {
                    return Err(CoreError::http(404, "parent collection not found"));
                }
                if library_of_collection(db, p)? != Some(lib) {
                    return Err(CoreError::http(400, "a collection cannot move to another library"));
                }
                if descendant_keys(db, key)?.iter().any(|d| d == p) {
                    return Err(CoreError::http(400, "cannot move a collection into itself"));
                }
            }
            let pval = match parent {
                Some(p) => SqlValue::Text(p.to_owned()),
                None => SqlValue::Null,
            };
            db.execute(
                "UPDATE collections SET parent_key = ? WHERE key = ?",
                &[pval, SqlValue::Text(key.to_owned())],
            )?;
        }
        Ok(())
    })?;

    get_collection(db, key)?.ok_or_else(|| CoreError::Sql("updated collection missing".into()))
}

/// JSON-body wrapper validating `name` and `parentKey` types exactly as `core/src/db.ts`.
pub fn update_collection_value(db: &dyn SqlBackend, key: &str, body: &Value) -> CoreResult<Collection> {
    let Some(obj) = body.as_object() else {
        return Err(CoreError::http(400, "body must be an object"));
    };
    let name = match obj.get("name") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(CoreError::http(400, "name must be a string")),
    };
    let parent_key = match obj.get("parentKey") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => return Err(CoreError::http(400, "parentKey must be a string or null")),
    };
    update_collection(db, key, UpdateCollectionPatch { name, parent_key })
}

fn sync_data_collections(db: &dyn SqlBackend, item_key: &str, now: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let keys: Vec<&str> = rows.iter().filter_map(|r| r.get_str("collection_key")).collect();
    let json_cols = serde_json::to_string(&keys)?;
    db.execute(
        "UPDATE items SET data = json_set(data, '$.collections', json(?), '$.dateModified', ?), date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(json_cols),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(item_key.to_owned()),
        ],
    )?;
    Ok(())
}

pub fn delete_collection_at(db: &dyn SqlBackend, key: &str, now_iso: Option<&str>) -> CoreResult<()> {
    if !collection_exists(db, key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, key)?
        .ok_or_else(|| CoreError::http(404, "collection not found"))?;
    assert_writable(db, lib)?;
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || {
        let keys = descendant_keys(db, key)?;
        let mut item_keys = HashSet::new();
        for ck in &keys {
            let rows = db.query_rows(
                "SELECT item_key FROM collection_items WHERE collection_key = ?",
                &[SqlValue::Text(ck.clone())],
            )?;
            for r in rows {
                if let Some(ik) = r.get_str("item_key") {
                    item_keys.insert(ik.to_owned());
                }
            }
        }
        for ck in &keys {
            db.execute(
                "DELETE FROM collection_items WHERE collection_key = ?",
                &[SqlValue::Text(ck.clone())],
            )?;
        }
        db.execute(
            "DELETE FROM collections WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        for ik in &item_keys {
            sync_data_collections(db, ik, &now)?;
        }
        Ok(())
    })
}

pub fn delete_collection(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    delete_collection_at(db, key, None)
}

pub fn add_items_to_collection_at(
    db: &dyn SqlBackend,
    collection_key: &str,
    item_keys: &[String],
    now_iso: Option<&str>,
) -> CoreResult<()> {
    if !collection_exists(db, collection_key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, collection_key)?
        .ok_or_else(|| CoreError::http(404, "collection not found"))?;
    assert_writable(db, lib)?;
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || {
        for k in item_keys {
            if !item_exists(db, k)? {
                return Err(CoreError::http(404, format!("item not found: {k}")));
            }
            if library_of_item(db, k)? != Some(lib) {
                return Err(CoreError::http(
                    400,
                    format!("item {k} is in another library than the collection"),
                ));
            }
            db.execute(
                "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[SqlValue::Text(collection_key.to_owned()), SqlValue::Text(k.clone())],
            )?;
            sync_data_collections(db, k, &now)?;
        }
        Ok(())
    })
}

pub fn add_items_to_collection(
    db: &dyn SqlBackend,
    collection_key: &str,
    item_keys: &[String],
) -> CoreResult<()> {
    add_items_to_collection_at(db, collection_key, item_keys, None)
}

pub fn remove_items_from_collection_at(
    db: &dyn SqlBackend,
    collection_key: &str,
    item_keys: &[String],
    now_iso: Option<&str>,
) -> CoreResult<()> {
    if !collection_exists(db, collection_key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, collection_key)?
        .ok_or_else(|| CoreError::http(404, "collection not found"))?;
    assert_writable(db, lib)?;
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || {
        for k in item_keys {
            db.execute(
                "DELETE FROM collection_items WHERE collection_key = ? AND item_key = ?",
                &[SqlValue::Text(collection_key.to_owned()), SqlValue::Text(k.clone())],
            )?;
            if item_exists(db, k)? {
                sync_data_collections(db, k, &now)?;
            }
        }
        Ok(())
    })
}

pub fn remove_items_from_collection(
    db: &dyn SqlBackend,
    collection_key: &str,
    item_keys: &[String],
) -> CoreResult<()> {
    remove_items_from_collection_at(db, collection_key, item_keys, None)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::libraries::{upsert_group_library, GroupInfo};
    use crate::db::rusqlite_backend::RusqliteBackend;

    fn open_mem() -> RusqliteBackend {
        RusqliteBackend::open_library(":memory:").unwrap()
    }

    fn http_status<T>(res: CoreResult<T>) -> Option<u16> {
        match res {
            Err(CoreError::Http { status, .. }) => Some(status),
            _ => None,
        }
    }

    #[test]
    fn update_collection_is_atomic_on_refused_move() {
        let db = open_mem();
        let c = create_collection(&db, "Original", None, None, Default::default()).unwrap();
        assert_eq!(
            http_status(update_collection(
                &db,
                &c.key,
                UpdateCollectionPatch {
                    name: Some("Renamed".into()),
                    parent_key: Some(Some("NOPE0000".into())),
                }
            )),
            Some(404)
        );
        assert_eq!(
            http_status(update_collection(
                &db,
                &c.key,
                UpdateCollectionPatch {
                    name: Some("Renamed".into()),
                    parent_key: Some(Some(c.key.clone())),
                }
            )),
            Some(400)
        );
        let kept = get_collection(&db, &c.key).unwrap().unwrap();
        assert_eq!(kept.name, "Original");
        assert_eq!(kept.parent_key, None);

        let parent = create_collection(&db, "Parent", None, None, Default::default()).unwrap();
        let updated = update_collection(
            &db,
            &c.key,
            UpdateCollectionPatch {
                name: Some("Renamed".into()),
                parent_key: Some(Some(parent.key.clone())),
            },
        )
        .unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.parent_key.as_deref(), Some(parent.key.as_str()));
    }

    #[test]
    fn cross_library_and_delete_cascade() {
        let db = open_mem();
        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Group".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let mine = create_collection(&db, "Mine", None, None, Default::default()).unwrap();
        let theirs = create_collection(&db, "Theirs", None, Some(g.id), Default::default()).unwrap();
        assert_eq!(theirs.library_id, Some(g.id));

        assert_eq!(
            http_status(update_collection(
                &db,
                &mine.key,
                UpdateCollectionPatch {
                    name: None,
                    parent_key: Some(Some(theirs.key.clone())),
                }
            )),
            Some(400)
        );
        assert_eq!(
            http_status(create_collection(&db, "sub", Some(&mine.key), Some(g.id), Default::default())),
            Some(400)
        );
        let sub = create_collection(&db, "sub", Some(&theirs.key), None, Default::default()).unwrap();
        assert_eq!(sub.library_id, Some(g.id));

        // Delete parent cascades to sub
        delete_collection(&db, &theirs.key).unwrap();
        assert!(!collection_exists(&db, &theirs.key).unwrap());
        assert!(!collection_exists(&db, &sub.key).unwrap());
    }

    #[test]
    fn list_collections_without_counts_preserves_order_hierarchy_and_zero_counts() {
        let db = open_mem();
        let parent = create_collection(&db, "Beta", None, None, Default::default()).unwrap();
        let child =
            create_collection(&db, "Alpha", Some(&parent.key), None, Default::default()).unwrap();
        let input = serde_json::json!({ "itemType": "book", "title": "T" });
        let item = crate::db::items::create_item(
            &db,
            input.as_object().unwrap(),
            None,
            Default::default(),
        )
        .unwrap()
        .data["key"]
            .as_str()
            .unwrap()
            .to_owned();
        add_items_to_collection(&db, &parent.key, &[item]).unwrap();

        let full = list_collections(&db, USER_LIBRARY).unwrap();
        let fast = list_collections_without_counts(&db, USER_LIBRARY).unwrap();
        assert_eq!(fast.len(), full.len());
        assert_eq!(fast[0].key, child.key);
        assert_eq!(fast[0].parent_key.as_deref(), Some(parent.key.as_str()));
        assert_eq!(fast[0].item_count, 0);
        assert_eq!(fast[1].key, parent.key);
        assert_eq!(fast[1].item_count, 0);
        assert_eq!(full[1].item_count, 1);
    }
}
