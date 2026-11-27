//! Pull side: apply changes read from Zotero into the Zinc database inside one transaction
//! with the `'suppress'` flag set so triggers stay quiet (`core/src/sync/apply.ts`).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::{derive_columns, in_tx};
use zn_base::error::CoreResult;
use zn_db::files::storage::{
    FilesConfig, relative_under, stored_form_for_new_link,
};
use zn_search::search::fts::index_item;
#[cfg(not(target_arch = "wasm32"))]
use crate::sync::build::main_db_file;
use crate::sync::protocol::{EntityType, ZoteroChanges, ZoteroDelete, ZoteroJson, ZoteroUpsert};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::util::platform_dirs::join_path;
use crate::zotero_db::names::parse_iso_ms;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteChanges {
    pub upserts: Vec<ZoteroUpsert>,
    pub deletes: Vec<ZoteroDelete>,
}

impl From<ZoteroChanges> for RemoteChanges {
    fn from(c: ZoteroChanges) -> Self {
        Self {
            upserts: c.upserts,
            deletes: c.deletes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedObject {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub applied: usize,
    pub skipped: usize,
    pub conflicts: usize,
    pub deleted: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collisions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<Vec<FailedObject>>,
}

/// Milliseconds for Zotero's `"YYYY-MM-DD HH:MM:SS"` (UTC) and ISO timestamps; `0` when unparseable.
pub fn ms(s: Option<&str>) -> i64 {
    let Some(raw) = s.filter(|x| !x.is_empty()) else {
        return 0;
    };
    parse_iso_ms(raw).unwrap_or(0)
}

fn stable_json(v: &Value) -> String {
    match v {
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(stable_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let ks = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_owned());
                    let vs = stable_json(&map[k]);
                    format!("{ks}:{vs}")
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_owned()),
    }
}

fn is_ignored_bookkeeping(k: &str) -> bool {
    matches!(
        k,
        "dateModified" | "version" | "key" | "deleted" | "synced"
    )
}

fn strip_for_compare(v: &Value) -> Value {
    let Some(obj) = v.as_object() else {
        return v.clone();
    };
    let mut out = Map::new();
    for (k, x) in obj {
        if is_ignored_bookkeeping(k) {
            continue;
        }
        if (k == "tags" || k == "collections")
            && let Some(arr) = x.as_array()
        {
            let mut strings: Vec<String> = arr.iter().map(stable_json).collect();
            strings.sort();
            out.insert(
                k.clone(),
                Value::Array(strings.into_iter().map(Value::String).collect()),
            );
            continue;
        }
        out.insert(k.clone(), x.clone());
    }
    Value::Object(out)
}

/// True when two versions of an object differ only in bookkeeping fields.
pub fn same_content(a: &Value, b: &Value) -> bool {
    stable_json(&strip_for_compare(a)) == stable_json(&strip_for_compare(b))
}

fn is_abs_path(p: &str) -> bool {
    if p.starts_with('/') || p.starts_with("\\\\") {
        return true;
    }
    let b = p.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'/' || b[2] == b'\\')
}

fn valid_key(k: &str) -> bool {
    (1..=64).contains(&k.len())
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn in_storage(data_dir: &str, p: &str) -> bool {
    let storage = join_path(data_dir, &["storage"]);
    relative_under(p, &storage).is_some()
}

fn attachment_path(
    data_dir: &str,
    key: &str,
    data: &ZoteroJson,
    mut existing: Option<String>,
    fs: Option<&dyn FsBackend>,
) -> Option<String> {
    let link_mode = data.get("linkMode").and_then(Value::as_str).unwrap_or("");
    if link_mode == "linked_url" {
        return None;
    }
    let raw = data.get("path").and_then(Value::as_str).unwrap_or("");
    if link_mode == "linked_file" {
        return if is_abs_path(raw) {
            Some(raw.to_owned())
        } else {
            existing
        };
    }
    if let Some(ex) = &existing
        && !in_storage(data_dir, ex)
    {
        existing = None;
    }
    let mut filename = data.get("filename").and_then(Value::as_str).unwrap_or("");
    if filename.is_empty()
        && let Some(rest) = raw.strip_prefix("storage:")
    {
        filename = rest;
    }
    if !filename.is_empty()
        && filename != "."
        && filename != ".."
        && !filename.contains(['\\', '/', '\0'])
    {
        let candidate = join_path(data_dir, &["storage", key, filename]);
        if fs.is_some_and(|f| f.exists(&candidate)) {
            return Some(candidate);
        }
    }
    existing
}

fn local_in_publications(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT json_extract(data, '$.inPublications') AS p FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().is_some_and(|r| match r.get("p") {
        Some(SqlValue::Null) | None => false,
        Some(SqlValue::Integer(0)) => false,
        Some(SqlValue::Text(s)) if s.is_empty() => false,
        _ => true,
    }))
}

struct Ctx<'a> {
    db: &'a dyn SqlBackend,
    library_id: i64,
    data_dir: &'a str,
    now: &'a str,
    fs: Option<&'a dyn FsBackend>,
    files_cfg: &'a FilesConfig,
    zotero_base: Option<&'a str>,
    report: ApplyReport,
    reindex: HashSet<String>,
    unindex: Vec<i64>,
    batch_items: HashSet<String>,
    batch_collections: HashSet<String>,
    batch_parent: HashMap<String, Option<String>>,
}

fn safely(c: &mut Ctx<'_>, f: impl FnOnce(&mut Ctx<'_>) -> CoreResult<()>) -> CoreResult<()> {
    c.db.execute_batch("SAVEPOINT apply_one")?;
    match f(c) {
        Ok(()) => {
            c.db.execute_batch("RELEASE SAVEPOINT apply_one")?;
        }
        Err(_) => {
            let _ = c.db.execute_batch("ROLLBACK TO SAVEPOINT apply_one");
            let _ = c.db.execute_batch("RELEASE SAVEPOINT apply_one");
            c.report.skipped += 1;
        }
    }
    Ok(())
}

fn collides(c: &mut Ctx<'_>, table: &str, key: &str) -> CoreResult<bool> {
    let rows = c.db.query_rows(
        &format!("SELECT library_id AS lib FROM {table} WHERE key = ?"),
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(lib) = rows.first().and_then(|r| r.get_i64("lib")) else {
        return Ok(false);
    };
    if lib == c.library_id {
        return Ok(false);
    }
    c.report.skipped += 1;
    c.report.collisions = Some(c.report.collisions.unwrap_or(0) + 1);
    Ok(true)
}

fn in_other_library(
    db: &dyn SqlBackend,
    table: &str,
    key: &str,
    library_id: i64,
) -> CoreResult<bool> {
    let rows = db.query_rows(
        &format!("SELECT library_id AS lib FROM {table} WHERE key = ?"),
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows
        .first()
        .and_then(|r| r.get_i64("lib"))
        .is_some_and(|lib| lib != library_id))
}

fn break_collection_loops(c: &Ctx<'_>) -> CoreResult<()> {
    c.db.execute(
        "UPDATE collections SET parent_key = NULL WHERE parent_key IS NOT NULL AND parent_key NOT IN (SELECT key FROM collections)",
        &[],
    )?;
    for start in &c.batch_collections {
        let mut seen: HashSet<String> = HashSet::new();
        let mut cur = Some(start.clone());
        while let Some(k) = cur {
            if !seen.insert(k.clone()) {
                c.db.execute(
                    "UPDATE collections SET parent_key = NULL WHERE key = ?",
                    &[SqlValue::Text(start.clone())],
                )?;
                break;
            }
            cur = c
                .db
                .query_rows(
                    "SELECT parent_key FROM collections WHERE key = ?",
                    &[SqlValue::Text(k)],
                )?
                .first()
                .and_then(|r| r.get_str("parent_key").map(str::to_owned));
        }
    }
    Ok(())
}

fn set_base(db: &dyn SqlBackend, entity_type: EntityType, key: &str, dm: &str) -> CoreResult<()> {
    db.execute(
        "INSERT OR REPLACE INTO sync_base(type, key, date_modified) VALUES(?, ?, ?)",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(dm.to_owned()),
        ],
    )?;
    Ok(())
}

fn has_outbox(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sync_outbox WHERE type = ? AND key = ? LIMIT 1",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(!rows.is_empty())
}

fn clear_outbox(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<()> {
    db.execute(
        "DELETE FROM sync_outbox WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(())
}

fn base_ms(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<i64> {
    let rows = db.query_rows(
        "SELECT date_modified FROM sync_base WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(ms(rows.first().and_then(|r| r.get_str("date_modified"))))
}

fn record_conflict(
    db: &dyn SqlBackend,
    entity_type: EntityType,
    key: &str,
    local: Option<&Value>,
    remote: Option<&Value>,
    resolved: &str,
) -> CoreResult<()> {
    let local_sql = match local {
        Some(v) => SqlValue::Text(serde_json::to_string(v)?),
        None => SqlValue::Null,
    };
    let remote_sql = match remote {
        Some(v) => SqlValue::Text(serde_json::to_string(v)?),
        None => SqlValue::Null,
    };
    db.execute(
        "INSERT INTO sync_conflicts(type, key, local, remote, resolved) VALUES(?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
            local_sql,
            remote_sql,
            SqlValue::Text(resolved.to_owned()),
        ],
    )?;
    Ok(())
}

fn local_snapshot(
    db: &dyn SqlBackend,
    entity_type: EntityType,
    key: &str,
) -> CoreResult<Option<(Value, i64)>> {
    match entity_type {
        EntityType::Item => {
            let rows = db.query_rows(
                "SELECT data, date_modified FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let Some(r) = rows.first() else {
                return Ok(None);
            };
            let json: Value = serde_json::from_str(r.get_str("data").unwrap_or("{}"))?;
            Ok(Some((json, ms(r.get_str("date_modified")))))
        }
        EntityType::Annotation => {
            let rows = db.query_rows(
                "SELECT data, date_modified FROM annotations WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let Some(r) = rows.first() else {
                return Ok(None);
            };
            let json: Value = serde_json::from_str(r.get_str("data").unwrap_or("{}"))?;
            Ok(Some((json, ms(r.get_str("date_modified")))))
        }
        EntityType::Collection => {
            let rows = db.query_rows(
                "SELECT key, name, parent_key FROM collections WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let Some(r) = rows.first() else {
                return Ok(None);
            };
            let at_rows = db.query_rows(
                "SELECT max(at) AS at FROM sync_outbox WHERE type = 'collection' AND key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let at = at_rows.first().and_then(|x| x.get_str("at"));
            let mut m = Map::new();
            m.insert(
                "key".to_owned(),
                Value::String(r.get_str("key").unwrap_or("").to_owned()),
            );
            m.insert(
                "name".to_owned(),
                Value::String(r.get_str("name").unwrap_or("").to_owned()),
            );
            m.insert(
                "parentCollection".to_owned(),
                match r.get_str("parent_key").filter(|s| !s.is_empty()) {
                    Some(pk) => Value::String(pk.to_owned()),
                    None => Value::Bool(false),
                },
            );
            Ok(Some((Value::Object(m), ms(at))))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Apply,
    Skip,
}

fn decide(
    c: &mut Ctx<'_>,
    entity_type: EntityType,
    key: &str,
    data: &ZoteroJson,
    remote_ms: i64,
) -> CoreResult<Decision> {
    if !has_outbox(c.db, entity_type, key)? {
        return Ok(Decision::Apply);
    }
    let base = base_ms(c.db, entity_type, key)?;
    if base > 0 && remote_ms <= base {
        return Ok(Decision::Skip);
    }
    let remote_val = Value::Object(data.clone());
    let Some((local_json, local_ms)) = local_snapshot(c.db, entity_type, key)? else {
        let at_rows = c.db.query_rows(
            "SELECT max(at) AS at FROM sync_outbox WHERE type = ? AND key = ?",
            &[
                SqlValue::Text(entity_type.as_str().to_owned()),
                SqlValue::Text(key.to_owned()),
            ],
        )?;
        let at = at_rows.first().and_then(|r| r.get_str("at"));
        if ms(at) > remote_ms {
            record_conflict(c.db, entity_type, key, None, Some(&remote_val), "local")?;
            c.report.conflicts += 1;
            set_base(c.db, entity_type, key, c.now)?;
            return Ok(Decision::Skip);
        }
        record_conflict(c.db, entity_type, key, None, Some(&remote_val), "remote")?;
        c.report.conflicts += 1;
        clear_outbox(c.db, entity_type, key)?;
        return Ok(Decision::Apply);
    };

    if same_content(&local_json, &remote_val) {
        clear_outbox(c.db, entity_type, key)?;
        return Ok(Decision::Apply);
    }

    c.report.conflicts += 1;
    if remote_ms > local_ms {
        record_conflict(
            c.db,
            entity_type,
            key,
            Some(&local_json),
            Some(&remote_val),
            "remote",
        )?;
        clear_outbox(c.db, entity_type, key)?;
        Ok(Decision::Apply)
    } else {
        record_conflict(
            c.db,
            entity_type,
            key,
            Some(&local_json),
            Some(&remote_val),
            "local",
        )?;
        Ok(Decision::Skip)
    }
}

fn refresh_collections_json(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let keys: Vec<String> = rows
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();
    let json_arr = serde_json::to_string(&keys)?;
    db.execute(
        "UPDATE items SET data = json_set(data, '$.collections', json(?)) WHERE key = ?",
        &[SqlValue::Text(json_arr), SqlValue::Text(item_key.to_owned())],
    )?;
    Ok(())
}

fn upsert_collection(c: &mut Ctx<'_>, key: &str, data: &ZoteroJson, dm: &str) -> CoreResult<()> {
    if collides(c, "collections", key)? {
        return Ok(());
    }
    let remote_ms = ms(Some(dm));
    if decide(c, EntityType::Collection, key, data, remote_ms)? == Decision::Skip {
        c.report.skipped += 1;
        if has_outbox(c.db, EntityType::Collection, key)? {
            let base_dm = if dm.is_empty() { c.now } else { dm };
            set_base(c.db, EntityType::Collection, key, base_dm)?;
        }
        return Ok(());
    }
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut parent = data
        .get("parentCollection")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(p) = &parent
        && p != key
        && !c.batch_collections.contains(p.as_str())
    {
        let exists = !c
            .db
            .query_rows(
                "SELECT 1 FROM collections WHERE key = ? AND library_id = ?",
                &[
                    SqlValue::Text(p.clone()),
                    SqlValue::Integer(c.library_id),
                ],
            )?
            .is_empty();
        if !exists {
            parent = None;
        }
    }
    if parent.as_deref() == Some(key) {
        parent = None;
    }
    let version = data.get("version").and_then(Value::as_i64).unwrap_or(0);
    c.db.execute(
        "INSERT INTO collections(key, name, parent_key, version, library_id) VALUES(?, ?, ?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET name = excluded.name, parent_key = excluded.parent_key, version = excluded.version",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(name),
            parent.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Integer(version),
            SqlValue::Integer(c.library_id),
        ],
    )?;
    let base_dm = if dm.is_empty() { c.now } else { dm };
    set_base(c.db, EntityType::Collection, key, base_dm)?;
    c.report.applied += 1;
    Ok(())
}

fn upsert_item(c: &mut Ctx<'_>, key: &str, data: &ZoteroJson, dm: &str) -> CoreResult<()> {
    if collides(c, "items", key)? {
        return Ok(());
    }
    let parent = data
        .get("parentItem")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(p) = &parent {
        if !c.batch_items.contains(p.as_str()) {
            let exists = !c
                .db
                .query_rows(
                    "SELECT 1 FROM items WHERE key = ? AND library_id = ?",
                    &[
                        SqlValue::Text(p.clone()),
                        SqlValue::Integer(c.library_id),
                    ],
                )?
                .is_empty();
            if !exists {
                c.report.skipped += 1;
                return Ok(());
            }
        }
        let parents_parent = if let Some(bp) = c.batch_parent.get(p.as_str()) {
            bp.clone()
        } else {
            c.db
                .query_rows(
                    "SELECT parent_key FROM items WHERE key = ?",
                    &[SqlValue::Text(p.clone())],
                )?
                .first()
                .and_then(|r| r.get_str("parent_key").map(str::to_owned))
        };
        let has_children = !c
            .db
            .query_rows(
                "SELECT 1 FROM items WHERE parent_key = ? LIMIT 1",
                &[SqlValue::Text(key.to_owned())],
            )?
            .is_empty();
        if p == key || parents_parent.is_some() || has_children {
            c.report.skipped += 1;
            return Ok(());
        }
    }

    let modified = data
        .get("dateModified")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| if dm.is_empty() { None } else { Some(dm.to_owned()) })
        .unwrap_or_else(|| c.now.to_owned());
    let dm_or_mod = if dm.is_empty() { &modified } else { dm };
    let remote_ms = ms(Some(dm_or_mod));

    let existing_rows = c.db.query_rows(
        "SELECT date_modified, version FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    if let Some(existing) = existing_rows.first() {
        let ex_dm = existing.get_str("date_modified");
        let ex_ver = existing.get_i64("version").unwrap_or(0);
        let in_ver = data.get("version").and_then(Value::as_i64).unwrap_or(0);
        let in_pubs = data
            .get("inPublications")
            .is_some_and(|v| match v {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_i64().is_some_and(|i| i != 0),
                Value::String(s) => !s.is_empty() && s != "0",
                _ => false,
            });
        if !has_outbox(c.db, EntityType::Item, key)?
            && ms(ex_dm) == ms(Some(&modified))
            && ex_ver == in_ver
            && in_pubs == local_in_publications(c.db, key)?
        {
            set_base(c.db, EntityType::Item, key, dm_or_mod)?;
            c.report.skipped += 1;
            return Ok(());
        }
    }

    if decide(c, EntityType::Item, key, data, remote_ms)? == Decision::Skip {
        c.report.skipped += 1;
        if has_outbox(c.db, EntityType::Item, key)? {
            set_base(c.db, EntityType::Item, key, dm_or_mod)?;
        }
        return Ok(());
    }

    let mut item_data: ZoteroJson = data.clone();
    item_data.insert("key".to_owned(), Value::String(key.to_owned()));
    item_data.retain(|f, v| !(v.as_str() == Some("") && f != "title" && f != "itemType"));
    if let Some(p) = &parent {
        item_data.insert("parentItem".to_owned(), Value::String(p.clone()));
    } else {
        item_data.remove("parentItem");
    }
    let item_type = item_data
        .get("itemType")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("document")
        .to_owned();
    item_data.insert("itemType".to_owned(), Value::String(item_type.clone()));
    item_data.insert("dateModified".to_owned(), Value::String(modified.clone()));

    let cols = derive_columns(&item_data);
    let deleted = match item_data.get("deleted") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => 0i64,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => 0,
        Some(Value::String(s)) if s.is_empty() || s == "0" => 0,
        _ => 1,
    };
    let added = data
        .get("dateAdded")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(c.now)
        .to_owned();
    let version = data.get("version").and_then(Value::as_i64).unwrap_or(0);
    let data_json = serde_json::to_string(&item_data)?;

    c.db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, version, deleted, library_id)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET item_type = excluded.item_type, parent_key = excluded.parent_key, title = excluded.title,
            creators_summary = excluded.creators_summary, year = excluded.year, publication = excluded.publication,
            data = excluded.data, date_added = excluded.date_added, date_modified = excluded.date_modified,
            version = excluded.version, deleted = excluded.deleted",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(item_type.clone()),
            parent.as_deref().map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
            SqlValue::Text(cols.title),
            SqlValue::Text(cols.creators_summary),
            cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(data_json),
            SqlValue::Text(added),
            SqlValue::Text(modified.clone()),
            SqlValue::Integer(version),
            SqlValue::Integer(deleted),
            SqlValue::Integer(c.library_id),
        ],
    )?;

    // tags
    c.db.execute(
        "DELETE FROM item_tags WHERE item_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    if let Some(Value::Array(tags)) = data.get("tags") {
        for t in tags {
            let (tag_str, ty) = match t {
                Value::String(s) => (s.as_str(), 0i64),
                Value::Object(o) => (
                    o.get("tag").and_then(Value::as_str).unwrap_or(""),
                    o.get("type").and_then(Value::as_i64).unwrap_or(0),
                ),
                _ => ("", 0),
            };
            if !tag_str.is_empty() {
                c.db.execute(
                    "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                    &[
                        SqlValue::Text(key.to_owned()),
                        SqlValue::Text(tag_str.to_owned()),
                        SqlValue::Integer(ty),
                    ],
                )?;
            }
        }
    }

    // collection membership
    c.db.execute(
        "DELETE FROM collection_items WHERE item_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    if parent.is_none()
        && let Some(Value::Array(colls)) = data.get("collections")
    {
        for ck in colls {
            if let Some(s) = ck.as_str() {
                c.db.execute(
                    "INSERT OR IGNORE INTO collection_items(collection_key, item_key) SELECT key, ? FROM collections WHERE key = ? AND library_id = ?",
                    &[
                        SqlValue::Text(key.to_owned()),
                        SqlValue::Text(s.to_owned()),
                        SqlValue::Integer(c.library_id),
                    ],
                )?;
            }
        }
        refresh_collections_json(c.db, key)?;
    }

    // attachment row
    if item_type == "attachment" {
        let old = c
            .db
            .query_rows(
                "SELECT path FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?
            .first()
            .and_then(|r| r.get_str("path").map(str::to_owned));
        let abs = attachment_path(c.data_dir, key, &item_data, old, c.fs);
        let link_mode = item_data
            .get("linkMode")
            .and_then(Value::as_str)
            .unwrap_or("imported_file");
        let stored_path = if link_mode == "linked_file" {
            abs.map(|a| stored_form_for_new_link(c.files_cfg, c.zotero_base, &a))
        } else {
            abs
        };
        let ct_sql = item_data
            .get("contentType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| SqlValue::Text(s.to_owned()))
            .unwrap_or(SqlValue::Null);
        let url_sql = item_data
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| SqlValue::Text(s.to_owned()))
            .unwrap_or(SqlValue::Null);
        c.db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, ?)
             ON CONFLICT(item_key) DO UPDATE SET link_mode = excluded.link_mode, content_type = excluded.content_type,
                path = excluded.path, url = excluded.url",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(link_mode.to_owned()),
                ct_sql,
                stored_path.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                url_sql,
            ],
        )?;
    } else {
        c.db.execute(
            "DELETE FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
    }

    set_base(c.db, EntityType::Item, key, dm_or_mod)?;
    c.reindex.insert(parent.unwrap_or_else(|| key.to_owned()));
    c.report.applied += 1;
    Ok(())
}

fn upsert_annotation(c: &mut Ctx<'_>, key: &str, data: &ZoteroJson, dm: &str) -> CoreResult<()> {
    let att = data.get("parentItem").and_then(Value::as_str).unwrap_or("");
    if att.is_empty()
        || c.db
            .query_rows(
                "SELECT 1 FROM items WHERE key = ? AND library_id = ?",
                &[
                    SqlValue::Text(att.to_owned()),
                    SqlValue::Integer(c.library_id),
                ],
            )?
            .is_empty()
    {
        c.report.skipped += 1;
        return Ok(());
    }
    if !c
        .db
        .query_rows(
            "SELECT 1 FROM annotations a JOIN items i ON i.key = a.attachment_key WHERE a.key = ? AND i.library_id <> ?",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Integer(c.library_id),
            ],
        )?
        .is_empty()
    {
        c.report.skipped += 1;
        c.report.collisions = Some(c.report.collisions.unwrap_or(0) + 1);
        return Ok(());
    }

    let modified = data
        .get("dateModified")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| if dm.is_empty() { None } else { Some(dm.to_owned()) })
        .unwrap_or_else(|| c.now.to_owned());
    let dm_or_mod = if dm.is_empty() { &modified } else { dm };

    if decide(
        c,
        EntityType::Annotation,
        key,
        data,
        ms(Some(dm_or_mod)),
    )? == Decision::Skip
    {
        c.report.skipped += 1;
        if has_outbox(c.db, EntityType::Annotation, key)? {
            set_base(c.db, EntityType::Annotation, key, dm_or_mod)?;
        }
        return Ok(());
    }

    let mut ann = data.clone();
    ann.remove("parentItem");
    ann.insert("id".to_owned(), Value::String(key.to_owned()));
    ann.insert("dateModified".to_owned(), Value::String(modified.clone()));
    let ann_json = serde_json::to_string(&ann)?;

    c.db.execute(
        "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET attachment_key = excluded.attachment_key, data = excluded.data, date_modified = excluded.date_modified",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(att.to_owned()),
            SqlValue::Text(ann_json),
            SqlValue::Text(modified.clone()),
        ],
    )?;
    set_base(c.db, EntityType::Annotation, key, dm_or_mod)?;
    c.report.applied += 1;
    Ok(())
}

fn deletion_blocked_by_children(c: &mut Ctx<'_>, key: &str) -> CoreResult<bool> {
    if c.db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ? AND library_id = ?",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Integer(c.library_id),
            ],
        )?
        .is_empty()
    {
        return Ok(false);
    }
    let kids: Vec<String> = c
        .db
        .query_rows(
            "SELECT key FROM items WHERE parent_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    let mut pending_kids = Vec::new();
    for k in &kids {
        if has_outbox(c.db, EntityType::Item, k)? {
            pending_kids.push(k.clone());
        }
    }
    let mut owners = vec![key.to_owned()];
    owners.extend(kids);
    let owners_json = serde_json::to_string(&owners)?;
    let anns: Vec<String> = c
        .db
        .query_rows(
            "SELECT key FROM annotations WHERE attachment_key IN (SELECT value FROM json_each(?))",
            &[SqlValue::Text(owners_json)],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    let mut pending_anns = Vec::new();
    for a in anns {
        if has_outbox(c.db, EntityType::Annotation, &a)? {
            pending_anns.push(a);
        }
    }
    if pending_kids.is_empty() && pending_anns.is_empty() {
        return Ok(false);
    }

    let local = local_snapshot(c.db, EntityType::Item, key)?;
    let mut conflict_obj = local
        .and_then(|(v, _)| v.as_object().cloned())
        .unwrap_or_default();
    let mut pending_all: Vec<Value> = pending_kids.into_iter().map(Value::String).collect();
    pending_all.extend(pending_anns.into_iter().map(Value::String));
    conflict_obj.insert("pendingChildren".to_owned(), Value::Array(pending_all));
    let conflict_val = Value::Object(conflict_obj);

    record_conflict(
        c.db,
        EntityType::Item,
        key,
        Some(&conflict_val),
        None,
        "local",
    )?;
    c.report.conflicts += 1;
    c.db.execute(
        "DELETE FROM sync_base WHERE type = 'item' AND key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    c.db.execute(
        "INSERT INTO sync_outbox(type, key, op, library_id) VALUES('item', ?, 'upsert', ?) ON CONFLICT(type, key, op) DO NOTHING",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(c.library_id),
        ],
    )?;
    Ok(true)
}

fn delete_remote(c: &mut Ctx<'_>, mut entity_type: EntityType, key: &str) -> CoreResult<()> {
    if entity_type == EntityType::Item
        && c.db
            .query_rows(
                "SELECT 1 FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?
            .is_empty()
        && !c
            .db
            .query_rows(
                "SELECT 1 FROM annotations WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?
            .is_empty()
    {
        entity_type = EntityType::Annotation;
    }

    if entity_type != EntityType::Annotation {
        let table = if entity_type == EntityType::Item {
            "items"
        } else {
            "collections"
        };
        if !c
            .db
            .query_rows(
                &format!("SELECT 1 FROM {table} WHERE key = ? AND library_id <> ?"),
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Integer(c.library_id),
                ],
            )?
            .is_empty()
        {
            return Ok(());
        }
    }

    if entity_type == EntityType::Annotation
        && c.db
            .query_rows(
                "SELECT 1 FROM annotations a JOIN items i ON i.key = a.attachment_key WHERE a.key = ? AND i.library_id = ?",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Integer(c.library_id),
                ],
            )?
            .is_empty()
    {
        return Ok(());
    }

    if entity_type == EntityType::Item && deletion_blocked_by_children(c, key)? {
        return Ok(());
    }

    if has_outbox(c.db, entity_type, key)? {
        if let Some((local_json, _)) = local_snapshot(c.db, entity_type, key)? {
            record_conflict(c.db, entity_type, key, Some(&local_json), None, "local")?;
            c.report.conflicts += 1;
            c.db.execute(
                "DELETE FROM sync_base WHERE type = ? AND key = ?",
                &[
                    SqlValue::Text(entity_type.as_str().to_owned()),
                    SqlValue::Text(key.to_owned()),
                ],
            )?;
            return Ok(());
        }
        clear_outbox(c.db, entity_type, key)?;
    }

    c.db.execute(
        "DELETE FROM sync_base WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;

    match entity_type {
        EntityType::Item => {
            let rows = c.db.query_rows(
                "SELECT rowid, parent_key FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let Some(row) = rows.first() else {
                return Ok(());
            };
            let rowid = row.get_i64("rowid").unwrap_or(0);
            let parent_key = row.get_str("parent_key").map(str::to_owned);
            c.db.execute(
                "DELETE FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            if let Some(pk) = parent_key {
                c.reindex.insert(pk);
            } else {
                c.unindex.push(rowid);
            }
            c.report.deleted += 1;
        }
        EntityType::Annotation => {
            let changes = c.db.execute(
                "DELETE FROM annotations WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?;
            if changes > 0 {
                c.report.deleted += 1;
            }
        }
        EntityType::Collection => {
            let affected: Vec<String> = c
                .db
                .query_rows(
                    "WITH RECURSIVE d(key) AS (SELECT ? UNION ALL SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key)
                     SELECT DISTINCT ci.item_key FROM collection_items ci JOIN d ON d.key = ci.collection_key",
                    &[SqlValue::Text(key.to_owned())],
                )?
                .into_iter()
                .filter_map(|r| r.get_str("item_key").map(str::to_owned))
                .collect();
            let changes = c.db.execute(
                "DELETE FROM collections WHERE key = ? AND library_id = ?",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Integer(c.library_id),
                ],
            )?;
            if changes == 0 {
                return Ok(());
            }
            for item_key in affected {
                refresh_collections_json(c.db, &item_key)?;
            }
            c.report.deleted += 1;
        }
    }
    Ok(())
}

pub fn apply_changes_with(
    db: &dyn SqlBackend,
    changes: &RemoteChanges,
    data_dir: &str,
    library_id: i64,
    fs: Option<&dyn FsBackend>,
    files_cfg: &FilesConfig,
    zotero_base: Option<&str>,
    now: &str,
) -> CoreResult<ApplyReport> {
    let mut report = ApplyReport::default();
    let upserts: Vec<&ZoteroUpsert> = changes
        .upserts
        .iter()
        .filter(|u| valid_key(&u.key))
        .collect();
    let deletes: Vec<&ZoteroDelete> = changes
        .deletes
        .iter()
        .filter(|d| valid_key(&d.key))
        .collect();
    report.skipped += changes.upserts.len() - upserts.len();

    let mut batch_items = HashSet::new();
    let mut batch_collections = HashSet::new();
    let mut batch_parent = HashMap::new();
    for u in &upserts {
        if u.entity_type == EntityType::Item && !in_other_library(db, "items", &u.key, library_id)?
        {
            batch_items.insert(u.key.clone());
            let parent = u
                .data
                .get("parentItem")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            batch_parent.insert(u.key.clone(), parent);
        } else if u.entity_type == EntityType::Collection
            && !in_other_library(db, "collections", &u.key, library_id)?
        {
            batch_collections.insert(u.key.clone());
        }
    }

    let mut ctx = Ctx {
        db,
        library_id,
        data_dir,
        now,
        fs,
        files_cfg,
        zotero_base,
        report,
        reindex: HashSet::new(),
        unindex: Vec::new(),
        batch_items,
        batch_collections,
        batch_parent,
    };

    in_tx(ctx.db, || {
        ctx.db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        ctx.db.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let res = (|| -> CoreResult<()> {
            for u in &upserts {
                if u.entity_type == EntityType::Collection {
                    safely(&mut ctx, |c| {
                        upsert_collection(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
            }
            break_collection_loops(&ctx)?;
            for u in &upserts {
                if u.entity_type == EntityType::Item {
                    safely(&mut ctx, |c| upsert_item(c, &u.key, &u.data, &u.date_modified))?;
                }
            }
            ctx.db.execute(
                "DELETE FROM items WHERE parent_key IS NOT NULL AND parent_key NOT IN (SELECT key FROM items)",
                &[],
            )?;
            let batch_items_json =
                serde_json::to_string(&ctx.batch_items.iter().collect::<Vec<_>>())?;
            ctx.db.execute(
                "DELETE FROM items WHERE key IN (SELECT value FROM json_each(?)) AND parent_key IN (SELECT key FROM items WHERE parent_key IS NOT NULL)",
                &[SqlValue::Text(batch_items_json)],
            )?;
            for u in &upserts {
                if u.entity_type == EntityType::Annotation {
                    safely(&mut ctx, |c| {
                        upsert_annotation(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
            }
            for d in &deletes {
                if d.entity_type == EntityType::Annotation {
                    safely(&mut ctx, |c| delete_remote(c, d.entity_type, &d.key))?;
                }
            }
            for d in &deletes {
                if d.entity_type == EntityType::Item {
                    safely(&mut ctx, |c| delete_remote(c, d.entity_type, &d.key))?;
                }
            }
            for d in &deletes {
                if d.entity_type == EntityType::Collection {
                    safely(&mut ctx, |c| delete_remote(c, d.entity_type, &d.key))?;
                }
            }
            Ok(())
        })();
        let _ = ctx.db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[]);
        res
    })?;

    let mut erased: HashSet<(EntityType, &str)> = HashSet::new();
    for d in &deletes {
        erased.insert((d.entity_type, d.key.as_str()));
    }
    let mut failed: Vec<FailedObject> = Vec::new();
    for u in &upserts {
        if erased.contains(&(u.entity_type, u.key.as_str())) {
            continue;
        }
        let table = match u.entity_type {
            EntityType::Item => "items",
            EntityType::Collection => "collections",
            EntityType::Annotation => "annotations",
        };
        let exists = !ctx
            .db
            .query_rows(
                &format!("SELECT 1 FROM {table} WHERE key = ?"),
                &[SqlValue::Text(u.key.clone())],
            )?
            .is_empty();
        if exists || has_outbox(ctx.db, u.entity_type, &u.key)? {
            continue;
        }
        failed.push(FailedObject {
            entity_type: u.entity_type,
            key: u.key.clone(),
        });
    }
    if !failed.is_empty() {
        ctx.report.failed = Some(failed);
    }

    if !ctx.unindex.is_empty() {
        in_tx(ctx.db, || {
            for r in &ctx.unindex {
                ctx.db.execute(
                    "DELETE FROM search WHERE rowid = ?",
                    &[SqlValue::Integer(*r)],
                )?;
            }
            Ok(())
        })?;
    }
    for k in &ctx.reindex {
        let _ = index_item(ctx.db, k);
    }

    Ok(ctx.report)
}

pub fn apply_changes(
    db: &dyn SqlBackend,
    changes: &RemoteChanges,
    data_dir: &str,
    library_id: i64,
) -> CoreResult<ApplyReport> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use zn_db::db::keys::now_iso;
        use zn_db::files::storage::{NativeFs, read_config, zotero_base_pref};
        let db_file = main_db_file(db);
        let cfg = read_config(db_file.as_deref());
        let zbase = zotero_base_pref(None);
        let now = now_iso();
        apply_changes_with(
            db,
            changes,
            data_dir,
            library_id,
            Some(&NativeFs),
            &cfg,
            zbase.as_deref(),
            &now,
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        use zn_db::db::keys::resolve_now_iso;
        let now = resolve_now_iso(db, None);
        apply_changes_with(
            db,
            changes,
            data_dir,
            library_id,
            None,
            &FilesConfig::default(),
            None,
            &now,
        )
    }
}
