//! Pull side: apply changes read from Zotero into the Zinc database inside one transaction
//! and kept out of the queue for Zotero (`core/src/sync/apply.ts`).

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::{derive_columns, in_tx};
use zn_base::annotation::{is_pdf_mark, store_tags};
use zn_base::error::CoreResult;
use zn_db::files::storage::{
    FilesConfig, relative_under, stored_form_for_new_link,
};
use zn_search::search::repair::IndexLater;
#[cfg(not(target_arch = "wasm32"))]
use crate::sync::build::main_db_file;
use crate::sync::protocol::{EntityType, ZoteroChanges, ZoteroDelete, ZoteroJson, ZoteroUpsert};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::util::platform_dirs::join_path;
use crate::sync::link::{complete, followed_version, from_zotero, preview, set_quiet, shares_account};
use crate::websync::merge::same_version;
use crate::websync::pull::{self, Decision, FOR_LOCAL_ZOTERO, FOR_ZOTERO_ORG, local_version, settle};
use crate::websync::state::set_state;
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

/// True when `p` is a safe absolute path to an existing file inside another Zotero
/// storage folder for this exact attachment key (`.../storage/<key>/<filename>`).
fn is_existing_storage_file(key: &str, p: &str, fs: &dyn FsBackend) -> bool {
    if !is_abs_path(p) || p.contains('\0') || !valid_key(key) || p.ends_with(['/', '\\']) {
        return false;
    }
    let mut rev = p.rsplit(['/', '\\']);
    let Some(file_seg) = rev.next().filter(|s| !s.is_empty()) else {
        return false;
    };
    let mut non_empty = rev.filter(|s| !s.is_empty());
    let Some(key_seg) = non_empty.next() else {
        return false;
    };
    let Some(storage_seg) = non_empty.next() else {
        return false;
    };
    let storage_ok = if cfg!(windows) {
        storage_seg.eq_ignore_ascii_case("storage")
    } else {
        storage_seg == "storage"
    };
    let key_ok = if cfg!(windows) {
        key_seg.eq_ignore_ascii_case(key)
    } else {
        key_seg == key
    };
    if !storage_ok
        || !key_ok
        || file_seg == "."
        || file_seg == ".."
        || non_empty.any(|seg| seg == "." || seg == "..")
    {
        return false;
    }
    fs.exists(p)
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
        && !fs.is_some_and(|f| is_existing_storage_file(key, ex, f))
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

/// In `sync_state`: the next read of Zotero has to look at everything.
pub(crate) const READ_ALL: &str = "zotero_read_all";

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
    batch_parent: HashMap<String, Option<String>>,
    /// The version of zotero.org that this library has, when it syncs with it.
    followed: Option<i64>,
    /// Zotero syncs with the same account.
    shared: bool,
    /// Objects left out because zotero.org no longer has them, or has not sent them here yet.
    gone: HashSet<String>,
    /// The collections that Zotero deleted.
    erased: HashSet<String>,
    /// Changes that could not be saved here.
    unsaved: HashSet<(EntityType, String)>,
    /// What Zotero last got from or sent to zotero.org, for objects with changes it has not sent.
    cached: HashMap<(EntityType, &'a str), &'a ZoteroJson>,
}

/// Runs one change of `object` in its own savepoint. When it fails it is undone, and read again next time.
///
/// Fails itself when the savepoint is gone: SQLite can undo the whole transaction, on a full disk for
/// example, and what follows would then be saved one by one, as edits made here.
fn safely(
    c: &mut Ctx<'_>,
    object: (EntityType, &str),
    f: impl FnOnce(&mut Ctx<'_>) -> CoreResult<()>,
) -> CoreResult<()> {
    c.db.execute_batch("SAVEPOINT apply_one")?;
    if f(c).is_err() {
        c.db.execute_batch("ROLLBACK TO SAVEPOINT apply_one")?;
        c.report.skipped += 1;
        c.unsaved.insert((object.0, object.1.to_owned()));
    }
    c.db.execute_batch("RELEASE SAVEPOINT apply_one")?;
    set_quiet(c.db, "suppress", false)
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

fn break_collection_loops_for<'a>(
    c: &Ctx<'_>,
    keys: impl IntoIterator<Item = &'a str>,
) -> CoreResult<()> {
    let db = c.db;
    if !c.shared {
        // With a shared account, zotero.org hears of this.
        FOR_LOCAL_ZOTERO.take_out_of_deleted(db)?;
    }
    db.execute(
        "UPDATE collections SET parent_key = NULL WHERE parent_key IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM collections p WHERE p.key = collections.parent_key AND p.library_id = collections.library_id)",
        &[],
    )?;
    for start in keys {
        let mut seen: HashSet<String> = HashSet::new();
        let mut cur = Some(start.to_owned());
        while let Some(k) = cur {
            if !seen.insert(k.clone()) {
                db.execute(
                    "UPDATE collections SET parent_key = NULL WHERE key = ?",
                    &[SqlValue::Text(start.to_owned())],
                )?;
                break;
            }
            cur = db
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
        "INSERT OR REPLACE INTO zotero_base(type, key, date_modified) VALUES(?, ?, ?)",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(dm.to_owned()),
        ],
    )?;
    Ok(())
}

pub(crate) fn has_outbox(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM zotero_outbox WHERE type = ? AND key = ? LIMIT 1",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(!rows.is_empty())
}

fn clear_outbox(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<()> {
    db.execute(
        "DELETE FROM zotero_outbox WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(())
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
                "SELECT max(at) AS at FROM zotero_outbox WHERE type = 'collection' AND key = ?",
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

pub(crate) fn web_type(entity_type: EntityType) -> pull::EntityType {
    match entity_type {
        EntityType::Item => pull::EntityType::Item,
        EntityType::Collection => pull::EntityType::Collection,
        EntityType::Annotation => pull::EntityType::Annotation,
    }
}

fn decide(
    c: &mut Ctx<'_>,
    entity_type: EntityType,
    key: &str,
    data: &ZoteroJson,
    remote_ms: i64,
) -> CoreResult<Decision> {
    let kind = web_type(entity_type);
    if c.shared {
        return Ok(preview(c.db, kind, key, data, c.cached.get(&(entity_type, key)).copied())?.unwrap_or(Decision::Skip));
    }
    let conflicts = &mut c.report.conflicts;
    let decision = settle(&FOR_LOCAL_ZOTERO, c.db, c.now, kind, key, data, remote_ms, conflicts)?;
    if matches!(decision, Decision::Apply)
        && local_version(c.db, kind, key)?.is_some_and(|ours| same_version(&ours, data))
    {
        // Only the date or the version is new, which is nothing to tell zotero.org.
        set_quiet(c.db, "suppress", true)?;
    }
    Ok(decision)
}

/// Zotero still has an object that is not here, and that zotero.org had: it was deleted there.
/// Zotero will learn that from its own sync, and must not bring the object back.
fn deleted_on_server(c: &mut Ctx<'_>, entity_type: EntityType, key: &str, data: &ZoteroJson) -> CoreResult<bool> {
    let version = data.get("version").and_then(Value::as_i64).unwrap_or(0);
    if version <= 0
        || c.shared
        || c.followed.is_none_or(|followed| version > followed)
        || has_outbox(c.db, entity_type, key)?
        || local_version(c.db, web_type(entity_type), key)?.is_some()
    {
        return Ok(false);
    }
    c.report.skipped += 1;
    c.gone.insert(key.to_owned());
    Ok(true)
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
    if collides(c, "collections", key)? || deleted_on_server(c, EntityType::Collection, key, data)? {
        return Ok(());
    }
    // Zinc has no trash for collections.
    let mut data = data.clone();
    data.remove("deleted");
    let data = &data;
    let remote_ms = ms(Some(dm));
    let deleted_here = FOR_LOCAL_ZOTERO.deleted_here(c.db, pull::EntityType::Collection, key)?;
    let merged;
    let data = match decide(c, EntityType::Collection, key, data, remote_ms)? {
        Decision::Apply => {
            if deleted_here {
                // Its papers did not change in Zotero: only a full read shows which they are.
                FOR_LOCAL_ZOTERO.collection_is_back(c.db, key)?;
                FOR_ZOTERO_ORG.collection_is_back(c.db, key)?;
                pull::note_folder_back(c.db, key)?;
                set_state(c.db, READ_ALL, Some("1"))?;
            }
            data
        }
        Decision::ApplyMerged(m) => {
            merged = m;
            &merged
        }
        Decision::Skip => {
            c.report.skipped += 1;
            set_base(c.db, EntityType::Collection, key, if dm.is_empty() { c.now } else { dm })?;
            return Ok(());
        }
    };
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
    // A parent that is not here is dealt with once the collections are in.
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
    if collides(c, "items", key)? || deleted_on_server(c, EntityType::Item, key, data)? {
        return Ok(());
    }
    let ours = local_version(c.db, pull::EntityType::Item, key)?;
    let data = &complete(data, ours.as_ref());
    let parent = data
        .get("parentItem")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(p) = &parent {
        // Parents come first, but one can have been left out.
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
            if c.shared {
                // Both come from zotero.org.
                c.gone.insert(key.to_owned());
            }
            return Ok(());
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
            && ours.as_ref().is_some_and(|ours| same_version(ours, data))
        {
            set_base(c.db, EntityType::Item, key, dm_or_mod)?;
            c.report.skipped += 1;
            return Ok(());
        }
    }

    let merged;
    let (data, parent, modified) = match decide(c, EntityType::Item, key, data, remote_ms)? {
        Decision::Apply => (data, parent, modified.clone()),
        Decision::ApplyMerged(m) => {
            merged = m;
            let text = |field: &str| {
                let value = merged.get(field).and_then(Value::as_str);
                value.filter(|s| !s.is_empty()).map(str::to_owned)
            };
            // Another parent that was chosen here was checked when it was chosen.
            let parent = text("parentItem");
            (&merged, parent, text("dateModified").unwrap_or_else(|| modified.clone()))
        }
        Decision::Skip => {
            c.report.skipped += 1;
            set_base(c.db, EntityType::Item, key, dm_or_mod)?;
            return Ok(());
        }
    };

    let mut item_data: ZoteroJson = data.clone();
    item_data.remove("synced");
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
    if deleted_on_server(c, EntityType::Annotation, key, data)? {
        return Ok(());
    }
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

    let decision = if is_pdf_mark(data) {
        // The file says what it is, whatever waits here, and zotero.org does not get it.
        set_quiet(c.db, "suppress", true)?;
        FOR_LOCAL_ZOTERO.clear(c.db, pull::EntityType::Annotation, key)?;
        FOR_ZOTERO_ORG.clear(c.db, pull::EntityType::Annotation, key)?;
        Decision::Apply
    } else {
        decide(c, EntityType::Annotation, key, data, ms(Some(dm_or_mod)))?
    };
    let (mut ann, modified) =
        match decision {
            Decision::Apply => (data.clone(), modified.clone()),
            Decision::ApplyMerged(m) => {
                let modified = m.get("dateModified").and_then(Value::as_str).unwrap_or(&modified);
                let modified = modified.to_owned();
                (m, modified)
            }
            Decision::Skip => {
                c.report.skipped += 1;
                set_base(c.db, EntityType::Annotation, key, dm_or_mod)?;
                return Ok(());
            }
        };

    store_tags(&mut ann);
    ann.remove("parentItem");
    ann.remove("version");
    ann.remove("synced");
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
    FOR_LOCAL_ZOTERO.is_new_there(c.db, pull::EntityType::Item, key)?;
    c.db.execute(
        "INSERT INTO zotero_outbox(type, key, op, library_id) VALUES('item', ?, 'upsert', ?) ON CONFLICT(type, key, op) DO NOTHING",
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
            FOR_LOCAL_ZOTERO.is_new_there(c.db, web_type(entity_type), key)?;
            return Ok(());
        }
        clear_outbox(c.db, entity_type, key)?;
    }

    c.db.execute(
        "DELETE FROM zotero_base WHERE type = ? AND key = ?",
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
            pull::keep_subcollections(c.db, key, |k| {
                c.erased.contains(k) && !has_outbox(c.db, EntityType::Collection, k).unwrap_or(true)
            })?;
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

/// Maximum objects applied per SQLite write transaction so large initial pulls
/// release the writer lock frequently and keep the UI responsive.
const APPLY_BATCH_SIZE: usize = 200;

fn run_apply_chunk(
    ctx: &mut Ctx<'_>,
    f: impl FnOnce(&mut Ctx<'_>) -> CoreResult<()>,
) -> CoreResult<()> {
    in_tx(ctx.db, || {
        ctx.db.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        from_zotero(ctx.db, || f(ctx))
    })
}

/// Orders collection upserts parent-before-child so chunked transactions commit without
/// dangling `parent_key` foreign keys. Any nodes participating in a batch-internal cycle
/// (and their descendants) are returned in the second vector to be applied together with
/// `break_collection_loops_for`.
fn order_collection_upserts<'a>(
    colls: Vec<&'a ZoteroUpsert>,
    batch_collections: &HashSet<String>,
) -> (Vec<&'a ZoteroUpsert>, Vec<&'a ZoteroUpsert>) {
    let mut children_of: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut ready: VecDeque<usize> = VecDeque::new();
    for (idx, u) in colls.iter().enumerate() {
        let parent = u
            .data
            .get("parentCollection")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != u.key.as_str() && batch_collections.contains(*s));
        match parent {
            None => ready.push_back(idx),
            Some(p) => children_of.entry(p).or_default().push(idx),
        }
    }
    let mut visited = vec![false; colls.len()];
    let mut ordered = Vec::with_capacity(colls.len());
    while let Some(idx) = ready.pop_front() {
        if visited[idx] {
            continue;
        }
        visited[idx] = true;
        ordered.push(colls[idx]);
        if let Some(kids) = children_of.remove(colls[idx].key.as_str()) {
            for kid in kids {
                if !visited[kid] {
                    ready.push_back(kid);
                }
            }
        }
    }
    let mut cyclic = Vec::new();
    for (idx, u) in colls.into_iter().enumerate() {
        if !visited[idx] {
            cyclic.push(u);
        }
    }
    (ordered, cyclic)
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

    let mut coll_upserts = Vec::new();
    let mut top_item_upserts = Vec::new();
    let mut child_item_upserts = Vec::new();
    let mut ann_upserts = Vec::new();
    for &u in &upserts {
        match u.entity_type {
            EntityType::Collection => coll_upserts.push(u),
            EntityType::Item => {
                let has_parent = u
                    .data
                    .get("parentItem")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if has_parent {
                    child_item_upserts.push(u);
                } else {
                    top_item_upserts.push(u);
                }
            }
            EntityType::Annotation => ann_upserts.push(u),
        }
    }
    let (ordered_colls, cyclic_colls) = order_collection_upserts(coll_upserts, &batch_collections);

    let mut ann_deletes = Vec::new();
    let mut item_deletes = Vec::new();
    let mut coll_deletes = Vec::new();
    for &d in &deletes {
        match d.entity_type {
            EntityType::Annotation => ann_deletes.push(d),
            EntityType::Item => item_deletes.push(d),
            EntityType::Collection => coll_deletes.push(d),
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
        batch_parent,
        followed: followed_version(db)?,
        shared: shares_account(db)?,
        gone: HashSet::new(),
        unsaved: HashSet::new(),
        erased: coll_deletes.iter().map(|d| d.key.clone()).collect(),
        cached: upserts.iter().filter_map(|u| Some(((u.entity_type, u.key.as_str()), u.cached.as_ref()?))).collect(),
    };

    if !ctx.erased.is_empty() {
        run_apply_chunk(&mut ctx, |c| FOR_LOCAL_ZOTERO.keep_members(c.db, &c.erased))?;
    }
    let total_ops = upserts.len() + deletes.len();
    let later = if total_ops > 0 { Some(in_tx(db, || IndexLater::note(db))?) } else { None };
    if total_ops <= APPLY_BATCH_SIZE {
        if total_ops > 0 {
            run_apply_chunk(&mut ctx, |c| {
                for u in &ordered_colls {
                    safely(c, (u.entity_type, &u.key), |c| {
                        upsert_collection(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
                for u in &cyclic_colls {
                    safely(c, (u.entity_type, &u.key), |c| {
                        upsert_collection(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
                break_collection_loops_for(
                    c,
                    ordered_colls
                        .iter()
                        .chain(cyclic_colls.iter())
                        .map(|u| u.key.as_str()),
                )?;
                for u in &top_item_upserts {
                    safely(c, (u.entity_type, &u.key), |c| upsert_item(c, &u.key, &u.data, &u.date_modified))?;
                }
                for u in &child_item_upserts {
                    safely(c, (u.entity_type, &u.key), |c| upsert_item(c, &u.key, &u.data, &u.date_modified))?;
                }
                c.db.execute(
                    "DELETE FROM items WHERE parent_key IS NOT NULL AND parent_key NOT IN (SELECT key FROM items)",
                    &[],
                )?;
                let batch_items_json =
                    serde_json::to_string(&c.batch_items.iter().collect::<Vec<_>>())?;
                c.db.execute(
                    "DELETE FROM items WHERE key IN (SELECT value FROM json_each(?)) AND parent_key IN (SELECT key FROM items WHERE parent_key IS NOT NULL)",
                    &[SqlValue::Text(batch_items_json)],
                )?;
                for u in &ann_upserts {
                    safely(c, (u.entity_type, &u.key), |c| {
                        upsert_annotation(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
                for delete_group in [&ann_deletes, &item_deletes, &coll_deletes] {
                    for d in delete_group {
                        safely(c, (d.entity_type, &d.key), |c| delete_remote(c, d.entity_type, &d.key))?;
                    }
                }
                Ok(())
            })?;
        }
    } else {
        for chunk in ordered_colls.chunks(APPLY_BATCH_SIZE) {
            run_apply_chunk(&mut ctx, |c| {
                for u in chunk {
                    safely(c, (u.entity_type, &u.key), |c| {
                        upsert_collection(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
                break_collection_loops_for(c, chunk.iter().map(|u| u.key.as_str()))
            })?;
        }
        if !cyclic_colls.is_empty() {
            run_apply_chunk(&mut ctx, |c| {
                for u in &cyclic_colls {
                    safely(c, (u.entity_type, &u.key), |c| {
                        upsert_collection(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
                break_collection_loops_for(c, cyclic_colls.iter().map(|u| u.key.as_str()))
            })?;
        }

        for chunk in top_item_upserts.chunks(APPLY_BATCH_SIZE) {
            run_apply_chunk(&mut ctx, |c| {
                for u in chunk {
                    safely(c, (u.entity_type, &u.key), |c| upsert_item(c, &u.key, &u.data, &u.date_modified))?;
                }
                Ok(())
            })?;
        }
        for chunk in child_item_upserts.chunks(APPLY_BATCH_SIZE) {
            run_apply_chunk(&mut ctx, |c| {
                for u in chunk {
                    safely(c, (u.entity_type, &u.key), |c| upsert_item(c, &u.key, &u.data, &u.date_modified))?;
                }
                c.db.execute(
                    "DELETE FROM items WHERE parent_key IS NOT NULL AND parent_key NOT IN (SELECT key FROM items)",
                    &[],
                )?;
                let chunk_keys: Vec<&str> = chunk
                    .iter()
                    .filter(|u| c.batch_items.contains(&u.key))
                    .map(|u| u.key.as_str())
                    .collect();
                if !chunk_keys.is_empty() {
                    let chunk_keys_json = serde_json::to_string(&chunk_keys)?;
                    c.db.execute(
                        "DELETE FROM items WHERE key IN (SELECT value FROM json_each(?)) AND parent_key IN (SELECT key FROM items WHERE parent_key IS NOT NULL)",
                        &[SqlValue::Text(chunk_keys_json)],
                    )?;
                }
                Ok(())
            })?;
        }

        for chunk in ann_upserts.chunks(APPLY_BATCH_SIZE) {
            run_apply_chunk(&mut ctx, |c| {
                for u in chunk {
                    safely(c, (u.entity_type, &u.key), |c| {
                        upsert_annotation(c, &u.key, &u.data, &u.date_modified)
                    })?;
                }
                Ok(())
            })?;
        }

        for delete_group in [&ann_deletes, &item_deletes, &coll_deletes] {
            for chunk in delete_group.chunks(APPLY_BATCH_SIZE) {
                run_apply_chunk(&mut ctx, |c| {
                    for d in chunk {
                        safely(c, (d.entity_type, &d.key), |c| delete_remote(c, d.entity_type, &d.key))?;
                    }
                    Ok(())
                })?;
            }
        }
    }

    let mut erased: HashSet<(EntityType, &str)> = HashSet::new();
    for d in &deletes {
        erased.insert((d.entity_type, d.key.as_str()));
    }
    let mut failed: Vec<FailedObject> = Vec::new();
    for (entity_type, key) in std::mem::take(&mut ctx.unsaved) {
        failed.push(FailedObject { entity_type, key });
    }
    let unsaved: HashSet<(EntityType, String)> =
        failed.iter().map(|f| (f.entity_type, f.key.clone())).collect();
    for u in &upserts {
        if unsaved.contains(&(u.entity_type, u.key.clone())) {
            continue;
        }
        let parent = u.data.get("parentItem").and_then(Value::as_str).unwrap_or("");
        if erased.contains(&(u.entity_type, u.key.as_str()))
            || ctx.gone.contains(&u.key)
            || (ctx.shared && u.data.get("version").and_then(Value::as_i64).unwrap_or(0) > 0)
            || ctx.gone.contains(parent)
        {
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
        for chunk in ctx.unindex.chunks(APPLY_BATCH_SIZE) {
            in_tx(ctx.db, || {
                for r in chunk {
                    ctx.db.execute(
                        "DELETE FROM search WHERE rowid = ?",
                        &[SqlValue::Integer(*r)],
                    )?;
                }
                Ok(())
            })?;
        }
    }
    if let Some(later) = later {
        let keys: Vec<&str> = ctx.reindex.iter().map(String::as_str).collect();
        // The changes are saved, so the sync goes on. The next start of Zinc checks the index.
        if let Err(err) = later.index(ctx.db, &keys) {
            eprintln!("zn-sync: could not index what was synced: {err}");
        }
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use zn_db::db::libraries::{GroupInfo, upsert_group_library};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;
    use zn_search::search::fts::{SearchOpts, search_items};

    use super::*;

    const T1: &str = "2026-06-01T10:00:00Z";
    const T2: &str = "2026-06-02T10:00:00Z";
    const T3: &str = "2026-06-03T10:00:00Z";
    const T5: &str = "2026-06-05T10:00:00Z";
    const NOW: &str = "2026-06-10T00:00:00Z";

    static SEQ: AtomicU64 = AtomicU64::new(1);

    /// A throwaway Zotero data folder with an empty `storage/`.
    struct Zdir(PathBuf);

    impl Zdir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("zn-apply-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("storage")).unwrap();
            Self(dir)
        }

        fn path(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }

        /// Writes a file below the folder and returns its full path.
        fn write(&self, rel: &str, bytes: &[u8]) -> String {
            let file = self.0.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, bytes).unwrap();
            file.to_string_lossy().into_owned()
        }
    }

    impl Drop for Zdir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn library() -> RusqliteBackend {
        crate::sync::link::linked_library(":memory:")
    }

    fn group(db: &dyn SqlBackend, group_id: i64) -> i64 {
        upsert_group_library(
            db,
            &GroupInfo {
                group_id,
                name: format!("Group {group_id}"),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap()
        .id
    }

    fn obj(v: Value) -> ZoteroJson {
        v.as_object().cloned().unwrap()
    }

    fn up(entity_type: EntityType, key: &str, mut data: Value, dm: &str) -> ZoteroUpsert {
        data.as_object_mut()
            .unwrap()
            .insert("key".to_owned(), json!(key));
        ZoteroUpsert {
            entity_type,
            key: key.to_owned(),
            data: obj(data),
            date_modified: dm.to_owned(),
            cached: None,
        }
    }

    fn up_item(key: &str, mut data: Value, dm: &str) -> ZoteroUpsert {
        let map = data.as_object_mut().unwrap();
        if !map.contains_key("dateModified") {
            map.insert("dateModified".to_owned(), json!(dm));
        }
        up(EntityType::Item, key, data, dm)
    }

    fn up_coll(key: &str, name: &str, parent: Option<&str>, dm: &str) -> ZoteroUpsert {
        up(
            EntityType::Collection,
            key,
            json!({ "name": name, "parentCollection": parent.map(|p| json!(p)).unwrap_or(json!(false)) }),
            dm,
        )
    }

    fn up_annotation(key: &str, attachment: &str, comment: &str, dm: &str) -> ZoteroUpsert {
        up(
            EntityType::Annotation,
            key,
            json!({
                "parentItem": attachment,
                "type": "highlight",
                "text": "quoted text",
                "comment": comment,
                "color": "#ffd400",
                "pageLabel": "3",
                "sortIndex": "00002|000100|00000",
                "position": { "pageIndex": 2, "rects": [[1, 2, 3, 4]] },
                "tags": [],
                "dateModified": dm,
            }),
            dm,
        )
    }

    fn del(entity_type: EntityType, key: &str) -> ZoteroDelete {
        ZoteroDelete {
            entity_type,
            key: key.to_owned(),
        }
    }

    fn apply_in(
        db: &dyn SqlBackend,
        dir: &Zdir,
        library_id: i64,
        upserts: Vec<ZoteroUpsert>,
        deletes: Vec<ZoteroDelete>,
    ) -> CoreResult<ApplyReport> {
        apply_changes_with(
            db,
            &RemoteChanges { upserts, deletes },
            &dir.path(),
            library_id,
            Some(&NativeFs),
            &FilesConfig::default(),
            None,
            NOW,
        )
    }

    fn apply_ok(db: &dyn SqlBackend, dir: &Zdir, upserts: Vec<ZoteroUpsert>, deletes: Vec<ZoteroDelete>) -> ApplyReport {
        apply_in(db, dir, 1, upserts, deletes).unwrap()
    }

    fn count(db: &dyn SqlBackend, sql: &str) -> i64 {
        db.query_rows(sql, &[]).unwrap()[0].get_i64("n").unwrap()
    }

    fn text(db: &dyn SqlBackend, sql: &str) -> Option<String> {
        db.query_rows(sql, &[])
            .unwrap()
            .first()
            .and_then(|r| r.at(0))
            .and_then(SqlValue::as_str)
            .map(str::to_owned)
    }

    fn int(db: &dyn SqlBackend, sql: &str) -> Option<i64> {
        db.query_rows(sql, &[])
            .unwrap()
            .first()
            .and_then(|r| r.at(0))
            .and_then(SqlValue::as_i64)
    }

    fn item_json(db: &dyn SqlBackend, key: &str) -> Value {
        let raw = text(db, &format!("SELECT data FROM items WHERE key = '{key}'")).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn outbox(db: &dyn SqlBackend) -> Vec<String> {
        db.query_rows("SELECT type, key, op FROM zotero_outbox ORDER BY seq", &[])
            .unwrap()
            .into_iter()
            .map(|r| {
                format!(
                    "{}:{}:{}",
                    r.get_str("type").unwrap(),
                    r.get_str("key").unwrap(),
                    r.get_str("op").unwrap()
                )
            })
            .collect()
    }

    /// One local edit of a title, the way the app makes it (triggers queue it for pushing).
    fn edit_title(db: &dyn SqlBackend, key: &str, title: &str, dm: &str) {
        db.execute(
            "UPDATE items SET title = ?, data = json_set(data, '$.title', ?), date_modified = ? WHERE key = ?",
            &[
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(dm.to_owned()),
                SqlValue::Text(key.to_owned()),
            ],
        )
        .unwrap();
    }

    fn plain_article(key: &str, title: &str, dm: &str) -> ZoteroUpsert {
        up_item(
            key,
            json!({ "itemType": "journalArticle", "title": title }),
            dm,
        )
    }

    /// Every change kind in one batch; returns (stored pdf path, linked pdf path).
    fn seed_every_kind(db: &dyn SqlBackend, z: &Zdir) -> (String, String) {
        let pdf = z.write("storage/ATT00001/paper.pdf", b"%PDF-1.4 stored");
        let linked = z.write("linked/notes.pdf", b"%PDF-1.4 linked");
        let report = apply_ok(
            db,
            z,
            vec![
                up_coll("COLLPAR1", "Parent", None, T1),
                up_coll("COLLCHD1", "Child", Some("COLLPAR1"), T1),
                up_item(
                    "ITEM0001",
                    json!({
                        "itemType": "journalArticle",
                        "title": "Remote paper",
                        "date": "2021-03-04",
                        "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                        "tags": [{ "tag": "red" }, { "tag": "auto", "type": 1 }],
                        "collections": ["COLLCHD1"],
                        "relations": { "dc:relation": "http://zotero.org/users/1/items/ITEM0002" },
                        "publicationTitle": "J Test",
                        "version": 7
                    }),
                    T1,
                ),
                up_item("ITEM0002", json!({ "itemType": "book", "title": "A book" }), T1),
                up_item(
                    "NOTE0001",
                    json!({ "itemType": "note", "parentItem": "ITEM0001", "note": "<p>remote note</p>" }),
                    T1,
                ),
                up_item(
                    "ATT00001",
                    json!({
                        "itemType": "attachment", "parentItem": "ITEM0001", "linkMode": "imported_file",
                        "contentType": "application/pdf", "filename": "paper.pdf", "title": "paper.pdf"
                    }),
                    T1,
                ),
                up_item(
                    "LINK0001",
                    json!({
                        "itemType": "attachment", "parentItem": "ITEM0001", "linkMode": "linked_file",
                        "contentType": "application/pdf", "path": linked, "title": "notes.pdf"
                    }),
                    T1,
                ),
                up_item(
                    "URL00001",
                    json!({
                        "itemType": "attachment", "parentItem": "ITEM0001", "linkMode": "linked_url",
                        "url": "https://example.org/x", "title": "A page"
                    }),
                    T1,
                ),
                up_annotation("ANNO0001", "ATT00001", "first comment", T1),
            ],
            vec![],
        );
        assert_eq!(report.applied, 9, "{report:?}");
        assert_eq!(report.skipped, 0);
        assert_eq!(report.conflicts, 0);
        assert!(report.failed.is_none());
        (pdf, linked)
    }

    #[test]
    fn every_change_kind_is_applied_and_recorded_without_queueing_a_push() {
        let db = library();
        let z = Zdir::new();
        let (_pdf, linked) = seed_every_kind(&db, &z);

        let item = item_json(&db, "ITEM0001");
        assert_eq!(item["title"], "Remote paper");
        assert_eq!(item["collections"], json!(["COLLCHD1"]));
        assert_eq!(
            item["relations"]["dc:relation"],
            "http://zotero.org/users/1/items/ITEM0002"
        );
        assert_eq!(
            text(&db, "SELECT creators_summary FROM items WHERE key = 'ITEM0001'").as_deref(),
            Some("Smith")
        );
        assert_eq!(int(&db, "SELECT year FROM items WHERE key = 'ITEM0001'"), Some(2021));
        assert_eq!(int(&db, "SELECT version FROM items WHERE key = 'ITEM0001'"), Some(7));
        assert_eq!(
            text(&db, "SELECT item_type FROM items WHERE key = 'ITEM0002'").as_deref(),
            Some("book")
        );

        // tags keep their type, collections their nesting, children their parent
        assert_eq!(
            int(&db, "SELECT type FROM item_tags WHERE item_key = 'ITEM0001' AND tag = 'red'"),
            Some(0)
        );
        assert_eq!(
            int(&db, "SELECT type FROM item_tags WHERE item_key = 'ITEM0001' AND tag = 'auto'"),
            Some(1)
        );
        assert_eq!(
            count(&db, "SELECT count(*) AS n FROM collection_items WHERE collection_key = 'COLLCHD1' AND item_key = 'ITEM0001'"),
            1
        );
        assert_eq!(
            text(&db, "SELECT parent_key FROM collections WHERE key = 'COLLCHD1'").as_deref(),
            Some("COLLPAR1")
        );
        assert_eq!(
            text(&db, "SELECT parent_key FROM items WHERE key = 'NOTE0001'").as_deref(),
            Some("ITEM0001")
        );
        assert_eq!(
            text(&db, "SELECT title FROM items WHERE key = 'NOTE0001'").as_deref(),
            Some("remote note")
        );

        // attachments: stored file path, linked file path, linked URL (no path)
        assert_eq!(
            text(&db, "SELECT path FROM attachments WHERE item_key = 'ATT00001'"),
            Some(join_path(&z.path(), &["storage", "ATT00001", "paper.pdf"]))
        );
        assert_eq!(
            text(&db, "SELECT link_mode FROM attachments WHERE item_key = 'ATT00001'").as_deref(),
            Some("imported_file")
        );
        assert_eq!(
            text(&db, "SELECT content_type FROM attachments WHERE item_key = 'ATT00001'").as_deref(),
            Some("application/pdf")
        );
        assert_eq!(
            text(&db, "SELECT path FROM attachments WHERE item_key = 'LINK0001'"),
            Some(linked)
        );
        assert_eq!(
            text(&db, "SELECT link_mode FROM attachments WHERE item_key = 'LINK0001'").as_deref(),
            Some("linked_file")
        );
        assert_eq!(text(&db, "SELECT path FROM attachments WHERE item_key = 'URL00001'"), None);
        assert_eq!(
            text(&db, "SELECT url FROM attachments WHERE item_key = 'URL00001'").as_deref(),
            Some("https://example.org/x")
        );

        // annotation sits under its attachment, in the reader's shape
        assert_eq!(
            text(&db, "SELECT attachment_key FROM annotations WHERE key = 'ANNO0001'").as_deref(),
            Some("ATT00001")
        );
        assert_eq!(
            text(&db, "SELECT json_extract(data, '$.comment') FROM annotations WHERE key = 'ANNO0001'").as_deref(),
            Some("first comment")
        );
        assert_eq!(
            text(&db, "SELECT json_extract(data, '$.id') FROM annotations WHERE key = 'ANNO0001'").as_deref(),
            Some("ANNO0001")
        );

        // what Zotero last said is remembered, nothing is queued, and the trigger switch is off again
        assert_eq!(
            text(&db, "SELECT date_modified FROM zotero_base WHERE type = 'item' AND key = 'ITEM0001'").as_deref(),
            Some(T1)
        );
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base"), 9);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_outbox"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_flags"), 0);
    }

    #[test]
    fn zotero_updates_trash_restore_and_deletes_reach_the_library() {
        let db = library();
        let z = Zdir::new();
        let (_pdf, linked) = seed_every_kind(&db, &z);

        // an edit: new title, other tags, no collections; one item goes to the trash
        apply_ok(
            &db,
            &z,
            vec![
                up_item(
                    "ITEM0001",
                    json!({
                        "itemType": "journalArticle",
                        "title": "Remote paper, second edition",
                        "date": "2022",
                        "tags": [{ "tag": "blue" }],
                        "collections": [],
                        "version": 8
                    }),
                    T2,
                ),
                up_item(
                    "ITEM0002",
                    json!({ "itemType": "book", "title": "A book", "deleted": 1 }),
                    T2,
                ),
            ],
            vec![],
        );
        assert_eq!(
            text(&db, "SELECT title FROM items WHERE key = 'ITEM0001'").as_deref(),
            Some("Remote paper, second edition")
        );
        assert_eq!(int(&db, "SELECT year FROM items WHERE key = 'ITEM0001'"), Some(2022));
        assert_eq!(
            count(&db, "SELECT count(*) AS n FROM item_tags WHERE item_key = 'ITEM0001' AND tag IN ('red', 'auto')"),
            0
        );
        assert_eq!(
            count(&db, "SELECT count(*) AS n FROM item_tags WHERE item_key = 'ITEM0001' AND tag = 'blue'"),
            1
        );
        assert_eq!(
            count(&db, "SELECT count(*) AS n FROM collection_items WHERE item_key = 'ITEM0001'"),
            0
        );
        assert_eq!(item_json(&db, "ITEM0001")["collections"], json!([]));
        assert_eq!(int(&db, "SELECT deleted FROM items WHERE key = 'ITEM0002'"), Some(1));

        // restored in Zotero: the item comes back out of the trash
        apply_ok(
            &db,
            &z,
            vec![up_item("ITEM0002", json!({ "itemType": "book", "title": "A book" }), T3)],
            vec![],
        );
        assert_eq!(int(&db, "SELECT deleted FROM items WHERE key = 'ITEM0002'"), Some(0));

        // erased in Zotero: annotation, note, linked attachment and a collection
        let report = apply_ok(
            &db,
            &z,
            vec![],
            vec![
                del(EntityType::Annotation, "ANNO0001"),
                del(EntityType::Item, "NOTE0001"),
                del(EntityType::Item, "LINK0001"),
                del(EntityType::Collection, "COLLCHD1"),
            ],
        );
        assert_eq!(report.deleted, 4, "{report:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM annotations"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('NOTE0001', 'LINK0001')"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM attachments WHERE item_key = 'LINK0001'"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM collections WHERE key = 'COLLCHD1'"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base WHERE key IN ('ANNO0001', 'NOTE0001', 'LINK0001', 'COLLCHD1')"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_outbox"), 0);
        // the erased attachment was only linked: its file is still where it was
        assert!(std::path::Path::new(&linked).exists());
        // everything else is untouched
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('ITEM0001', 'ITEM0002', 'ATT00001', 'URL00001')"), 4);
    }

    #[test]
    fn search_index_follows_applied_and_erased_items() {
        let db = library();
        let z = Zdir::new();
        apply_ok(&db, &z, vec![plain_article("ZEBRA001", "Zebra migration routes", T1)], vec![]);
        let hits = search_items(&db, "zebra", SearchOpts::default()).unwrap();
        assert_eq!(hits.hits.len(), 1);
        assert_eq!(hits.hits[0].key, "ZEBRA001");

        apply_ok(&db, &z, vec![], vec![del(EntityType::Item, "ZEBRA001")]);
        let hits = search_items(&db, "zebra", SearchOpts::default()).unwrap();
        assert!(hits.hits.is_empty());
    }

    #[test]
    fn invalid_keys_and_orphans_are_reported_as_not_stored_and_stored_later() {
        let db = library();
        let z = Zdir::new();
        let report = apply_ok(
            &db,
            &z,
            vec![
                plain_article("../evil01", "Path trick", T1),
                up_item(
                    "ORPHAN01",
                    json!({ "itemType": "note", "parentItem": "LATER001", "note": "<p>child first</p>" }),
                    T1,
                ),
            ],
            vec![],
        );
        assert_eq!(report.skipped, 2, "{report:?}");
        assert_eq!(report.conflicts, 0);
        let failed = report.failed.clone().expect("the orphan is reported");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].key, "ORPHAN01");
        assert_eq!(failed[0].entity_type, EntityType::Item);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 0);

        // the parent arrives (the child is sent again): both are stored and nothing is left over
        let report = apply_ok(
            &db,
            &z,
            vec![
                plain_article("LATER001", "Parent", T2),
                up_item(
                    "ORPHAN01",
                    json!({ "itemType": "note", "parentItem": "LATER001", "note": "<p>child first</p>" }),
                    T2,
                ),
            ],
            vec![],
        );
        assert!(report.failed.is_none(), "{report:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('LATER001', 'ORPHAN01')"), 2);
    }

    #[test]
    fn attachment_paths_follow_the_storage_folder_and_refuse_tricks() {
        let db = library();
        let z = Zdir::new();
        z.write("storage/ATTA0001/a.pdf", b"a");
        z.write("storage/ATTD0001/d.pdf", b"d");
        let attach = |key: &str, extra: Value, dm: &str| {
            let mut data = json!({
                "itemType": "attachment", "parentItem": "PARENT01", "contentType": "application/pdf", "title": key
            });
            for (k, v) in extra.as_object().unwrap() {
                data.as_object_mut().unwrap().insert(k.clone(), v.clone());
            }
            up_item(key, data, dm)
        };
        apply_ok(
            &db,
            &z,
            vec![
                plain_article("PARENT01", "Parent", T1),
                attach("ATTA0001", json!({ "linkMode": "imported_file", "filename": "a.pdf" }), T1),
                attach("ATTB0001", json!({ "linkMode": "imported_file", "filename": "missing.pdf" }), T1),
                attach("ATTC0001", json!({ "linkMode": "imported_file", "filename": "../evil.pdf" }), T1),
                attach("ATTD0001", json!({ "linkMode": "imported_file", "path": "storage:d.pdf" }), T1),
                attach("ATTE0001", json!({ "linkMode": "linked_file", "path": "attachments:rel/x.pdf" }), T1),
            ],
            vec![],
        );
        let path_of = |key: &str| text(&db, &format!("SELECT path FROM attachments WHERE item_key = '{key}'"));
        assert_eq!(path_of("ATTA0001"), Some(join_path(&z.path(), &["storage", "ATTA0001", "a.pdf"])));
        assert_eq!(path_of("ATTB0001"), None, "no file in storage yet");
        assert_eq!(path_of("ATTC0001"), None, "a file name with a folder part is ignored");
        assert_eq!(path_of("ATTD0001"), Some(join_path(&z.path(), &["storage", "ATTD0001", "d.pdf"])));
        assert_eq!(path_of("ATTE0001"), None, "a relative linked path cannot be resolved here");

        // the file shows up later (a later edit of the attachment in Zotero): the path is filled in
        z.write("storage/ATTB0001/missing.pdf", b"b");
        apply_ok(
            &db,
            &z,
            vec![attach("ATTB0001", json!({ "linkMode": "imported_file", "filename": "missing.pdf", "title": "later" }), T2)],
            vec![],
        );
        assert_eq!(path_of("ATTB0001"), Some(join_path(&z.path(), &["storage", "ATTB0001", "missing.pdf"])));
    }

    #[test]
    fn preserves_existing_external_zotero_storage_attachment_path() {
        let db = library();
        let zotero_dir = Zdir::new();
        let zinc_dir = Zdir::new();
        let _ = zotero_dir.write("storage/SNAP0001/snapshot.html", b"<html>snap</html>");
        let expected_snap = join_path(&zotero_dir.path(), &["storage", "SNAP0001", "snapshot.html"]);
        let outside_path = zotero_dir.write("outside/secret.html", b"<html>nope</html>");

        apply_ok(
            &db,
            &zotero_dir,
            vec![
                plain_article("PARENT01", "Parent", T1),
                up_item(
                    "SNAP0001",
                    json!({
                        "itemType": "attachment",
                        "parentItem": "PARENT01",
                        "linkMode": "imported_url",
                        "contentType": "text/html",
                        "filename": "snapshot.html",
                        "title": "Snapshot"
                    }),
                    T1,
                ),
            ],
            vec![],
        );
        let path_of = |key: &str| text(&db, &format!("SELECT path FROM attachments WHERE item_key = '{key}'"));
        assert_eq!(path_of("SNAP0001"), Some(expected_snap.clone()));

        // Metadata update applied against Zinc's separate data_dir preserves the existing Zotero storage file
        apply_ok(
            &db,
            &zinc_dir,
            vec![up_item(
                "SNAP0001",
                json!({
                    "itemType": "attachment",
                    "parentItem": "PARENT01",
                    "linkMode": "imported_url",
                    "contentType": "text/html",
                    "filename": "snapshot.html",
                    "title": "Snapshot Renamed"
                }),
                T2,
            )],
            vec![],
        );
        assert_eq!(path_of("SNAP0001"), Some(expected_snap));

        // Non-storage paths are still cleared when linkMode is imported_url
        db.execute(
            "UPDATE attachments SET path = ? WHERE item_key = 'SNAP0001'",
            &[SqlValue::Text(outside_path)],
        )
        .unwrap();
        apply_ok(
            &db,
            &zinc_dir,
            vec![up_item(
                "SNAP0001",
                json!({
                    "itemType": "attachment",
                    "parentItem": "PARENT01",
                    "linkMode": "imported_url",
                    "contentType": "text/html",
                    "filename": "snapshot.html",
                    "title": "Snapshot Renamed Again"
                }),
                T3,
            )],
            vec![],
        );
        assert_eq!(path_of("SNAP0001"), None);
    }

    #[test]
    fn erasing_in_zotero_never_removes_files() {
        let db = library();
        let z = Zdir::new();
        let (pdf, linked) = seed_every_kind(&db, &z);
        apply_ok(
            &db,
            &z,
            vec![],
            vec![del(EntityType::Item, "ATT00001"), del(EntityType::Item, "LINK0001")],
        );
        assert_eq!(count(&db, "SELECT count(*) AS n FROM attachments"), 1, "only the web link is left");
        assert!(std::path::Path::new(&pdf).exists(), "Zotero's own storage is left alone");
        assert!(std::path::Path::new(&linked).exists(), "a linked file is never deleted");
    }

    #[test]
    fn a_group_batch_cannot_touch_my_library_objects() {
        let db = library();
        let z = Zdir::new();
        let g = group(&db, 7);
        apply_ok(
            &db,
            &z,
            vec![
                up_coll("MLCOLL01", "Mine", None, T1),
                plain_article("PARENT01", "Mine", T1),
                up_item(
                    "CHILD001",
                    json!({ "itemType": "note", "parentItem": "PARENT01", "note": "<p>mine</p>" }),
                    T1,
                ),
                up_item(
                    "ATT00001",
                    json!({ "itemType": "attachment", "parentItem": "PARENT01", "linkMode": "linked_url", "url": "https://example.org", "title": "x" }),
                    T1,
                ),
                up_annotation("ANNO0001", "ATT00001", "mine", T1),
            ],
            vec![],
        );

        let report = apply_in(
            &db,
            &z,
            g,
            vec![
                // same key as My Library's note: skipped and counted, never overwritten
                up_item(
                    "CHILD001",
                    json!({ "itemType": "note", "parentItem": "PARENT01", "note": "<p>group</p>" }),
                    T2,
                ),
                // a child of a parent that only My Library has
                up_item(
                    "GNOTE001",
                    json!({ "itemType": "note", "parentItem": "PARENT01", "note": "<p>injected</p>" }),
                    T2,
                ),
                // a sub-collection that names a My Library collection as its parent
                up_coll("GCOLL001", "Group sub", Some("MLCOLL01"), T2),
            ],
            vec![
                del(EntityType::Item, "PARENT01"),
                del(EntityType::Item, "CHILD001"),
                del(EntityType::Annotation, "ANNO0001"),
                del(EntityType::Collection, "MLCOLL01"),
            ],
        )
        .unwrap();

        assert_eq!(report.collisions, Some(1), "{report:?}");
        assert_eq!(report.deleted, 0, "a group's deletions leave My Library alone");
        assert_eq!(
            text(&db, "SELECT json_extract(data, '$.note') FROM items WHERE key = 'CHILD001'").as_deref(),
            Some("<p>mine</p>")
        );
        assert_eq!(
            text(&db, "SELECT parent_key FROM items WHERE key = 'CHILD001'").as_deref(),
            Some("PARENT01")
        );
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('PARENT01', 'ATT00001')"), 2);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM annotations WHERE key = 'ANNO0001'"), 1);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM collections WHERE key = 'MLCOLL01'"), 1);
        assert_eq!(
            count(&db, "SELECT count(*) AS n FROM items WHERE key = 'GNOTE001'"),
            0,
            "a group child cannot attach itself to a My Library parent"
        );
        assert_eq!(
            report.failed.as_ref().map(|f| f.iter().map(|x| x.key.clone()).collect::<Vec<_>>()),
            Some(vec!["GNOTE001".to_owned()]),
            "the refused child is reported as not stored, not as a conflict"
        );
        assert_eq!(report.conflicts, 0);
        assert_eq!(
            text(&db, "SELECT parent_key FROM collections WHERE key = 'GCOLL001'"),
            None,
            "a group collection cannot sit below a My Library collection"
        );
        assert_eq!(int(&db, "SELECT library_id FROM collections WHERE key = 'GCOLL001'"), Some(g));
    }

    #[test]
    fn an_ordinary_group_batch_applies_into_the_group() {
        let db = library();
        let z = Zdir::new();
        let g = group(&db, 9);
        let report = apply_in(
            &db,
            &z,
            g,
            vec![
                up_coll("GCOLLP01", "Top", None, T1),
                up_coll("GCOLLC01", "Sub", Some("GCOLLP01"), T1),
                up_item(
                    "GPARENT1",
                    json!({ "itemType": "journalArticle", "title": "Group paper", "collections": ["GCOLLC01"] }),
                    T1,
                ),
                up_item(
                    "GCHILD01",
                    json!({ "itemType": "note", "parentItem": "GPARENT1", "note": "<p>group note</p>" }),
                    T1,
                ),
            ],
            vec![],
        )
        .unwrap();
        assert_eq!(report.applied, 4, "{report:?}");
        assert_eq!(report.collisions, None);
        for table in ["items", "collections"] {
            assert_eq!(
                count(&db, &format!("SELECT count(*) AS n FROM {table} WHERE library_id <> {g}")),
                0,
                "{table}"
            );
        }
        assert_eq!(int(&db, "SELECT library_id FROM items WHERE key = 'GCHILD01'"), Some(g));
        assert_eq!(
            text(&db, "SELECT parent_key FROM collections WHERE key = 'GCOLLC01'").as_deref(),
            Some("GCOLLP01")
        );
        assert_eq!(count(&db, "SELECT count(*) AS n FROM collection_items WHERE collection_key = 'GCOLLC01'"), 1);
        // My Library sees none of it
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE library_id = 1"), 0);
    }

    #[test]
    fn a_newer_zotero_edit_wins_and_the_local_version_is_kept_as_a_conflict() {
        let db = library();
        let z = Zdir::new();
        apply_ok(&db, &z, vec![plain_article("ITEM0001", "Base", T1)], vec![]);

        edit_title(&db, "ITEM0001", "Local edit", T2);
        assert_eq!(outbox(&db), vec!["item:ITEM0001:upsert".to_owned()]);
        let report = apply_ok(&db, &z, vec![plain_article("ITEM0001", "Zotero edit", T3)], vec![]);

        assert_eq!(report.conflicts, 1, "{report:?}");
        assert_eq!(
            text(&db, "SELECT title FROM items WHERE key = 'ITEM0001'").as_deref(),
            Some("Zotero edit")
        );
        assert!(outbox(&db).is_empty(), "the lost edit is not pushed back");
        assert_eq!(text(&db, "SELECT resolved FROM sync_conflicts").as_deref(), Some("remote"));
        assert_eq!(
            text(&db, "SELECT json_extract(local, '$.title') FROM sync_conflicts").as_deref(),
            Some("Local edit")
        );
        assert_eq!(
            text(&db, "SELECT json_extract(remote, '$.title') FROM sync_conflicts").as_deref(),
            Some("Zotero edit")
        );
    }

    #[test]
    fn a_newer_local_edit_wins_stays_queued_and_is_not_reported_twice() {
        let db = library();
        let z = Zdir::new();
        apply_ok(&db, &z, vec![plain_article("ITEM0001", "Base", T1)], vec![]);

        edit_title(&db, "ITEM0001", "Local edit", T5);
        let report = apply_ok(&db, &z, vec![plain_article("ITEM0001", "Zotero edit", T3)], vec![]);
        assert_eq!(report.conflicts, 1, "{report:?}");
        assert_eq!(text(&db, "SELECT resolved FROM sync_conflicts").as_deref(), Some("local"));
        assert_eq!(
            text(&db, "SELECT title FROM items WHERE key = 'ITEM0001'").as_deref(),
            Some("Local edit")
        );
        assert_eq!(outbox(&db), vec!["item:ITEM0001:upsert".to_owned()], "still waiting to be written");
        assert_eq!(
            text(&db, "SELECT date_modified FROM zotero_base WHERE key = 'ITEM0001'").as_deref(),
            Some(T3),
            "the next write is checked against what Zotero holds now"
        );

        // the same Zotero state is read again: no second conflict
        let report = apply_ok(&db, &z, vec![plain_article("ITEM0001", "Zotero edit", T3)], vec![]);
        assert_eq!(report.conflicts, 0, "{report:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_conflicts"), 1);
        assert_eq!(outbox(&db), vec!["item:ITEM0001:upsert".to_owned()]);
    }

    #[test]
    fn a_local_edit_without_a_zotero_change_is_no_conflict() {
        let db = library();
        let z = Zdir::new();
        apply_ok(&db, &z, vec![plain_article("ITEM0001", "Base", T1)], vec![]);
        edit_title(&db, "ITEM0001", "Local edit", T2);

        let report = apply_ok(&db, &z, vec![plain_article("ITEM0001", "Base", T1)], vec![]);
        assert_eq!(report.conflicts, 0, "{report:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_conflicts"), 0);
        assert_eq!(
            text(&db, "SELECT title FROM items WHERE key = 'ITEM0001'").as_deref(),
            Some("Local edit")
        );
        assert_eq!(outbox(&db), vec!["item:ITEM0001:upsert".to_owned()]);
    }

    #[test]
    fn erased_in_zotero_but_edited_here_keeps_the_local_item() {
        let db = library();
        let z = Zdir::new();
        apply_ok(&db, &z, vec![plain_article("ITEM0001", "Base", T1)], vec![]);
        edit_title(&db, "ITEM0001", "Local edit", T2);

        let report = apply_ok(&db, &z, vec![], vec![del(EntityType::Item, "ITEM0001")]);
        assert_eq!(report.conflicts, 1, "{report:?}");
        assert_eq!(report.deleted, 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key = 'ITEM0001'"), 1);
        assert_eq!(text(&db, "SELECT resolved FROM sync_conflicts").as_deref(), Some("local"));
        assert_eq!(text(&db, "SELECT remote FROM sync_conflicts"), None);
        assert_eq!(
            count(&db, "SELECT count(*) AS n FROM zotero_base WHERE key = 'ITEM0001'"),
            0,
            "no baseline: the next push creates the item in Zotero again"
        );
        assert_eq!(outbox(&db), vec!["item:ITEM0001:upsert".to_owned()]);
    }

    #[test]
    fn a_parent_erased_in_zotero_stays_while_a_child_has_unsent_changes() {
        let db = library();
        let z = Zdir::new();
        apply_ok(
            &db,
            &z,
            vec![
                plain_article("PARENT01", "Parent", T1),
                up_item("NOTE0001", json!({ "itemType": "note", "parentItem": "PARENT01", "note": "<p>old</p>" }), T1),
            ],
            vec![],
        );
        db.execute(
            "UPDATE items SET title = 'edited', data = json_set(data, '$.note', '<p>edited</p>'), date_modified = ? WHERE key = 'NOTE0001'",
            &[SqlValue::Text(T5.to_owned())],
        )
        .unwrap();

        let report = apply_ok(&db, &z, vec![], vec![del(EntityType::Item, "PARENT01")]);
        assert_eq!(report.conflicts, 1, "{report:?}");
        assert_eq!(report.deleted, 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('PARENT01', 'NOTE0001')"), 2);
        assert_eq!(text(&db, "SELECT resolved FROM sync_conflicts").as_deref(), Some("local"));
        assert_eq!(
            text(&db, "SELECT json_extract(local, '$.pendingChildren[0]') FROM sync_conflicts").as_deref(),
            Some("NOTE0001")
        );
        let queue = outbox(&db);
        assert!(queue.contains(&"item:PARENT01:upsert".to_owned()), "{queue:?}");
        assert!(queue.contains(&"item:NOTE0001:upsert".to_owned()), "{queue:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base WHERE key = 'PARENT01'"), 0);
    }

    #[test]
    fn without_unsent_changes_in_the_tree_the_erase_goes_through() {
        let db = library();
        let z = Zdir::new();
        apply_ok(
            &db,
            &z,
            vec![
                plain_article("PARENT01", "Parent", T1),
                up_item("NOTE0001", json!({ "itemType": "note", "parentItem": "PARENT01", "note": "<p>old</p>" }), T1),
            ],
            vec![],
        );
        let report = apply_ok(&db, &z, vec![], vec![del(EntityType::Item, "PARENT01")]);
        assert_eq!(report.deleted, 1, "{report:?}");
        assert_eq!(report.conflicts, 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 0, "the note goes with its parent");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_conflicts"), 0);
    }

    #[test]
    fn an_annotation_with_unsent_changes_keeps_its_attachment_and_parent() {
        let db = library();
        let z = Zdir::new();
        apply_ok(
            &db,
            &z,
            vec![
                plain_article("PARENT01", "Parent", T1),
                up_item(
                    "ATT00001",
                    json!({ "itemType": "attachment", "parentItem": "PARENT01", "linkMode": "linked_url", "url": "https://example.org", "title": "x" }),
                    T1,
                ),
                up_annotation("ANNO0001", "ATT00001", "theirs", T1),
            ],
            vec![],
        );
        db.execute(
            "UPDATE annotations SET data = json_set(data, '$.comment', 'mine'), date_modified = ? WHERE key = 'ANNO0001'",
            &[SqlValue::Text(T5.to_owned())],
        )
        .unwrap();

        let report = apply_ok(&db, &z, vec![], vec![del(EntityType::Item, "PARENT01")]);
        assert_eq!(report.conflicts, 1, "{report:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('PARENT01', 'ATT00001')"), 2);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM annotations WHERE key = 'ANNO0001'"), 1);
        assert_eq!(
            text(&db, "SELECT json_extract(local, '$.pendingChildren[0]') FROM sync_conflicts").as_deref(),
            Some("ANNO0001")
        );
    }

    #[test]
    fn annotation_deletes_respect_unsent_edits_and_arrive_as_item_deletes_too() {
        let db = library();
        let z = Zdir::new();
        apply_ok(
            &db,
            &z,
            vec![
                plain_article("PARENT01", "Parent", T1),
                up_item(
                    "ATT00001",
                    json!({ "itemType": "attachment", "parentItem": "PARENT01", "linkMode": "linked_url", "url": "https://example.org", "title": "x" }),
                    T1,
                ),
                up_annotation("ANNO0001", "ATT00001", "one", T1),
                up_annotation("ANNO0002", "ATT00001", "two", T1),
                up_annotation("ANNO0003", "ATT00001", "three", T1),
            ],
            vec![],
        );
        // an unsent edit of the second annotation
        db.execute(
            "UPDATE annotations SET data = json_set(data, '$.comment', 'mine'), date_modified = ? WHERE key = 'ANNO0002'",
            &[SqlValue::Text(T5.to_owned())],
        )
        .unwrap();

        let report = apply_ok(
            &db,
            &z,
            vec![],
            vec![
                del(EntityType::Annotation, "ANNO0001"),
                del(EntityType::Annotation, "ANNO0002"),
                // the reader cannot tell an annotation from an item in Zotero's delete log
                del(EntityType::Item, "ANNO0003"),
            ],
        );
        assert_eq!(report.deleted, 2, "{report:?}");
        assert_eq!(report.conflicts, 1);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM annotations WHERE key IN ('ANNO0001', 'ANNO0003')"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM annotations WHERE key = 'ANNO0002'"), 1, "the unsent edit is kept");
        assert_eq!(text(&db, "SELECT resolved FROM sync_conflicts").as_deref(), Some("local"));
        assert_eq!(outbox(&db), vec!["annotation:ANNO0002:upsert".to_owned()]);

        // erasing the attachment takes its remaining annotations with it
        db.execute("DELETE FROM zotero_outbox", &[]).unwrap();
        db.execute("DELETE FROM zotero_base WHERE key = 'ANNO0002'", &[]).unwrap();
        apply_ok(&db, &z, vec![], vec![del(EntityType::Item, "ATT00001")]);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM annotations"), 0);
    }

    #[test]
    fn a_failing_batch_rolls_back_whole_and_leaves_the_library_usable() {
        let db = library();
        let z = Zdir::new();
        // A note that lost its paper is cleaned up in every batch; that clean-up fails.
        db.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO items(key, item_type, parent_key, data, date_added, date_modified)
                VALUES('OLDORPHN', 'note', 'GONE0001', '{}', '2026', '2026');
             PRAGMA foreign_keys = ON;
             DELETE FROM sync_outbox; DELETE FROM zotero_outbox;
             CREATE TRIGGER fail_orphan_cleanup BEFORE DELETE ON items WHEN OLD.key = 'OLDORPHN'
             BEGIN SELECT RAISE(ABORT, 'clean-up refused'); END;",
        )
        .unwrap();
        let batch = || {
            vec![
                plain_article("GOOD0001", "Fine", T1),
                plain_article("PARENT01", "Parent", T1),
                up_item(
                    "ORPHANKY",
                    json!({ "itemType": "note", "parentItem": "PARENT01", "note": "<p>x</p>" }),
                    T1,
                ),
            ]
        };

        let result = apply_in(&db, &z, 1, batch(), vec![]);
        assert!(result.is_err(), "{result:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 1, "nothing of the batch stays");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_flags"), 0, "triggers are switched on again");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_outbox"), 0);

        // the same batch goes through once the cause is gone
        db.execute_batch("DROP TRIGGER fail_orphan_cleanup;")
            .unwrap();
        let report = apply_ok(&db, &z, batch(), vec![]);
        assert_eq!(report.applied, 3, "{report:?}");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 3);

        // a local edit made after that is queued again: the suppress switch did not stick
        db.execute_batch("DELETE FROM sync_outbox; DELETE FROM zotero_outbox;").unwrap();
        edit_title(&db, "GOOD0001", "Edited", T5);
        assert_eq!(outbox(&db), vec!["item:GOOD0001:upsert".to_owned()]);
    }

    #[test]
    fn large_batch_applies_across_multiple_chunks_preserving_relations() {
        let db = library();
        let z = Zdir::new();
        let mut upserts = Vec::new();
        // Child collection appears before its parent to verify topological ordering across chunks.
        upserts.push(up_coll("COLLCHD1", "Child", Some("COLLPAR1"), T1));
        upserts.push(up_coll("COLLPAR1", "Parent", None, T1));
        // Cyclic collections must still be broken cleanly without failing FK constraints.
        upserts.push(up_coll("COLLCYC1", "Cycle A", Some("COLLCYC2"), T1));
        upserts.push(up_coll("COLLCYC2", "Cycle B", Some("COLLCYC1"), T1));
        // 250 parent items + 250 child notes (500 items total > APPLY_BATCH_SIZE), children first.
        for i in 0..250usize {
            let parent_key = format!("PAR{i:05}");
            let child_key = format!("CHD{i:05}");
            upserts.push(up_item(
                &child_key,
                json!({ "itemType": "note", "parentItem": parent_key, "note": format!("<p>note {i}</p>") }),
                T1,
            ));
        }
        for i in 0..250usize {
            let parent_key = format!("PAR{i:05}");
            upserts.push(up_item(
                &parent_key,
                json!({
                    "itemType": "journalArticle",
                    "title": format!("Paper {i}"),
                    "collections": ["COLLCHD1"]
                }),
                T1,
            ));
        }

        let report = apply_ok(&db, &z, upserts, vec![]);
        assert_eq!(report.applied, 504, "{report:?}");
        assert_eq!(report.skipped, 0);
        assert!(report.failed.is_none());
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 500);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM collections"), 4);
        assert_eq!(
            text(&db, "SELECT parent_key FROM collections WHERE key = 'COLLCHD1'").as_deref(),
            Some("COLLPAR1")
        );
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_flags"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_outbox"), 0);
        let hits = search_items(&db, "Paper 249", SearchOpts::default()).unwrap();
        assert!(hits.hits.iter().any(|h| h.key == "PAR00249"));
    }
}
