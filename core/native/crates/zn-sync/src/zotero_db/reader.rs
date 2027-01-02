//! ZoteroReader: reads changes out of Zotero's `zotero.sqlite` (directly when Zotero is closed,
//! from a snapshot copy of `db + -wal + -shm` when it is running) (`core/src/zotero-db/reader.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use zn_base::error::CoreResult;
use crate::sync::protocol::{EntityType, ZoteroChanges, ZoteroDelete, ZoteroUpsert};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::platform_dirs::join_path;
use crate::websync::convert::annotation_from_remote;
use crate::zotero_db::load::{LoadedItem, load_items_chunked, load_lookups, user_library_id};
use crate::zotero_db::names::{
    AttachmentInput, ItemInput, build_annotation_data, build_item_data_with_lookups,
    from_relative_attachment_path, iso_to_sql, to_iso,
};

const SYNC_OBJECT_COLLECTION: i64 = 1;
const SYNC_OBJECT_ITEM: i64 = 3;
const LOOKUP_CHUNK: usize = 400;

/// Keys the caller already knows, so erased objects can be found even when `syncDeleteLog` is empty.
/// They are reported in [`ZoteroChanges::missing`].
#[derive(Debug, Clone, Default)]
pub struct KnownKeys {
    pub item: HashSet<String>,
    pub collection: HashSet<String>,
    pub annotation: HashSet<String>,
    /// The caller does not know yet which annotations belong to a PDF file: these are read whatever
    /// their date.
    pub read_pdf_marks: bool,
}

fn max_sql<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a >= b { a } else { b }
}

fn resolve_attachment_path(
    item: &LoadedItem,
    storage_dir: &str,
    base_attach: Option<&str>,
) -> Option<String> {
    let a = item.att_row.as_ref()?;
    let lm = a.link_mode.unwrap_or(0);
    if lm == 3 {
        return None;
    }
    if lm == 2 {
        return a
            .path
            .as_deref()
            .and_then(|p| from_relative_attachment_path(p, base_attach));
    }
    if !super::is_safe_item_key(&item.key) {
        return None;
    }
    let name = a
        .path
        .as_deref()
        .and_then(|p| p.strip_prefix("storage:"))
        .filter(|n| super::is_safe_relative_path(n));
    name.map(|n| join_path(storage_dir, &[&item.key, n]))
}

fn has_sync_cache(db: &dyn SqlBackend, cached: &mut Option<bool>) -> CoreResult<bool> {
    if let Some(exists) = *cached {
        return Ok(exists);
    }
    let exists = !db
        .query_rows(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'syncCache'",
            &[],
        )?
        .is_empty();
    *cached = Some(exists);
    Ok(exists)
}

/// For the given changed, unsynced `ids` (`synced = 0 AND version > 0`), reads the last synced
/// copy from `syncCache` keyed by object key.
fn synced_cache_for_ids(
    db: &dyn SqlBackend,
    lib: i64,
    table: &str,
    id_col: &str,
    kind: i64,
    ids: &[i64],
) -> CoreResult<HashMap<String, Map<String, Value>>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(LOOKUP_CHUNK) {
        let ph = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT o.key, c.data FROM {table} o JOIN syncCache c
             ON c.libraryID = o.libraryID AND c.key = o.key AND c.version = o.version
             AND c.syncObjectTypeID = {kind}
             WHERE o.libraryID = ? AND o.{id_col} IN ({ph}) AND o.synced = 0 AND o.version > 0"
        );
        let mut params = Vec::with_capacity(chunk.len() + 1);
        params.push(SqlValue::Integer(lib));
        params.extend(chunk.iter().map(|&id| SqlValue::Integer(id)));
        for row in db.query_rows(&sql, &params)? {
            let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data")) else {
                continue;
            };
            // A copy that cannot be read is no copy.
            let Ok(Value::Object(mut whole)) = serde_json::from_str(raw) else {
                continue;
            };
            if let Some(Value::Object(data)) = whole.remove("data") {
                out.insert(key.to_owned(), data);
            }
        }
    }
    Ok(out)
}

/// Subset of `keys` that still exist in `{table}` for `lib`.
fn existing_keys_in(
    db: &dyn SqlBackend,
    table: &str,
    lib: i64,
    keys: &[&str],
) -> CoreResult<HashSet<String>> {
    let mut out = HashSet::new();
    for chunk in keys.chunks(LOOKUP_CHUNK) {
        let ph = vec!["?"; chunk.len()].join(",");
        let sql = format!("SELECT key FROM {table} WHERE libraryID = ? AND key IN ({ph})");
        let mut params = Vec::with_capacity(chunk.len() + 1);
        params.push(SqlValue::Integer(lib));
        params.extend(chunk.iter().map(|&k| SqlValue::Text(k.to_owned())));
        for row in db.query_rows(&sql, &params)? {
            if let Some(key) = row.get_str("key") {
                out.insert(key.to_owned());
            }
        }
    }
    Ok(out)
}

/// Portable change-reader operating over any `SqlBackend`.
pub fn read_changes_since(
    db: &dyn SqlBackend,
    data_dir: &str,
    library_id: Option<i64>,
    base_attach: Option<&str>,
    at_iso: &str,
    since: Option<&str>,
    known: Option<&KnownKeys>,
) -> CoreResult<ZoteroChanges> {
    let since_sql = since.and_then(|s| iso_to_sql(Some(s)));
    let lib = user_library_id(db, library_id)?;
    let lk = load_lookups(db)?;
    let storage_dir = join_path(data_dir, &["storage"]);

    // Changed items (any type, incl. annotations)
    let item_rows = match &since_sql {
        Some(s) => db.query_rows(
            "SELECT itemID FROM items WHERE libraryID = ? AND clientDateModified > ?",
            &[SqlValue::Integer(lib), SqlValue::Text(s.clone())],
        )?,
        None => db.query_rows(
            "SELECT itemID FROM items WHERE libraryID = ?",
            &[SqlValue::Integer(lib)],
        )?,
    };
    let mut ids: Vec<i64> = item_rows
        .iter()
        .filter_map(|r| r.get_i64("itemID"))
        .collect();
    if let (Some(s), true) = (&since_sql, known.is_some_and(|k| k.read_pdf_marks)) {
        let rows = db.query_rows(
            "SELECT itemID FROM items JOIN itemAnnotations USING (itemID)
             WHERE isExternal = 1 AND libraryID = ? AND clientDateModified <= ?",
            &[SqlValue::Integer(lib), SqlValue::Text(s.clone())],
        )?;
        ids.extend(rows.iter().filter_map(|r| r.get_i64("itemID")));
    }
    ids.sort_unstable();
    ids.dedup();

    let mut sync_cache_exists: Option<bool> = None;
    let mut upserts: Vec<ZoteroUpsert> = Vec::new();
    load_items_chunked(db, &lk, &ids, |chunk| {
        let unsynced_ids: Vec<i64> = chunk
            .iter()
            .filter(|it| !it.synced && it.version > 0)
            .map(|it| it.item_id)
            .collect();
        let mut cached = if !unsynced_ids.is_empty() && has_sync_cache(db, &mut sync_cache_exists)? {
            synced_cache_for_ids(db, lib, "items", "itemID", SYNC_OBJECT_ITEM, &unsynced_ids)?
        } else {
            HashMap::new()
        };

        for it in &chunk {
            let synced = i64::from(it.synced);
            if it.type_name == "feed" || it.type_name == "feedItem" {
                continue;
            }
            let date_modified = to_iso(Some(max_sql(&it.date_modified, &it.client_date_modified)));
            if let Some(ann) = &it.annotation {
                let Some(mut data) = build_annotation_data(&ann.input) else {
                    continue;
                };
                let Some(pk) = &ann.parent_key else {
                    continue;
                };
                data.insert("parentItem".to_owned(), Value::String(pk.clone()));
                data.insert("version".to_owned(), Value::from(it.version));
                data.insert("synced".to_owned(), Value::from(synced));
                if it.deleted {
                    data.insert("deleted".to_owned(), Value::from(1));
                }
                upserts.push(ZoteroUpsert {
                    entity_type: EntityType::Annotation,
                    key: it.key.clone(),
                    data,
                    date_modified,
                    cached: cached.get(&it.key).map(annotation_from_remote),
                });
                continue;
            }
            let Some(input) = &it.input else {
                continue;
            };
            let resolved_path = resolve_attachment_path(it, &storage_dir, base_attach);
            let item_input = ItemInput {
                attachment: input.attachment.as_ref().map(|att| AttachmentInput {
                    resolved_path: resolved_path.clone(),
                    ..att.clone()
                }),
                ..input.clone()
            };
            let mut data = build_item_data_with_lookups(&item_input, Some(&lk));
            data.insert("synced".to_owned(), Value::from(synced));
            // Reader contract: attachments carry the resolved absolute file path in data.path.
            if input.attachment.is_some()
                && let Some(path) = resolved_path
            {
                data.insert("path".to_owned(), Value::String(path));
            }
            if it.deleted {
                data.insert("deleted".to_owned(), Value::from(1));
            }
            upserts.push(ZoteroUpsert {
                entity_type: EntityType::Item,
                key: it.key.clone(),
                data,
                date_modified,
                cached: cached.remove(&it.key),
            });
        }
        Ok(())
    })?;

    // Changed collections
    let coll_rows = match &since_sql {
        Some(s) => db.query_rows(
            "SELECT collectionID, collectionName, parentCollectionID, key, version, clientDateModified, synced FROM collections WHERE libraryID = ? AND clientDateModified > ?",
            &[SqlValue::Integer(lib), SqlValue::Text(s.clone())],
        )?,
        None => db.query_rows(
            "SELECT collectionID, collectionName, parentCollectionID, key, version, clientDateModified, synced FROM collections WHERE libraryID = ?",
            &[SqlValue::Integer(lib)],
        )?,
    };
    if !coll_rows.is_empty() {
        let mut parent_ids: Vec<i64> = coll_rows
            .iter()
            .filter_map(|c| c.get_i64("parentCollectionID"))
            .collect();
        parent_ids.sort_unstable();
        parent_ids.dedup();
        let mut parent_keys: HashMap<i64, String> = HashMap::new();
        for chunk in parent_ids.chunks(LOOKUP_CHUNK) {
            let ph = vec!["?"; chunk.len()].join(",");
            let mut params = Vec::with_capacity(chunk.len() + 1);
            params.push(SqlValue::Integer(lib));
            params.extend(chunk.iter().map(|&id| SqlValue::Integer(id)));
            for r in db.query_rows(
                &format!(
                    "SELECT collectionID, key FROM collections WHERE libraryID = ? AND collectionID IN ({ph})"
                ),
                &params,
            )? {
                if let (Some(id), Some(k)) = (r.get_i64("collectionID"), r.get_str("key")) {
                    parent_keys.insert(id, k.to_owned());
                }
            }
        }

        let mut coll_ids: Vec<i64> = coll_rows
            .iter()
            .filter_map(|c| c.get_i64("collectionID"))
            .collect();
        coll_ids.sort_unstable();
        coll_ids.dedup();
        let mut trashed: HashSet<i64> = HashSet::new();
        for chunk in coll_ids.chunks(LOOKUP_CHUNK) {
            let ph = vec!["?"; chunk.len()].join(",");
            let params: Vec<SqlValue> = chunk.iter().map(|&id| SqlValue::Integer(id)).collect();
            for r in db.query_rows(
                &format!("SELECT collectionID FROM deletedCollections WHERE collectionID IN ({ph})"),
                &params,
            )? {
                if let Some(id) = r.get_i64("collectionID") {
                    trashed.insert(id);
                }
            }
        }

        let unsynced_colls: Vec<i64> = coll_rows
            .iter()
            .filter(|c| c.get_i64("synced") != Some(1) && c.get_i64("version").unwrap_or(0) > 0)
            .filter_map(|c| c.get_i64("collectionID"))
            .collect();
        let mut coll_cached =
            if !unsynced_colls.is_empty() && has_sync_cache(db, &mut sync_cache_exists)? {
                synced_cache_for_ids(
                    db,
                    lib,
                    "collections",
                    "collectionID",
                    SYNC_OBJECT_COLLECTION,
                    &unsynced_colls,
                )?
            } else {
                HashMap::new()
            };

        for c in coll_rows {
            let Some(cid) = c.get_i64("collectionID") else {
                continue;
            };
            let Some(key) = c.get_str("key") else {
                continue;
            };
            let name = c.get_str("collectionName").unwrap_or("");
            let version = c.get_i64("version").unwrap_or(0);
            let synced = i64::from(c.get_i64("synced") == Some(1));
            let parent_val = c
                .get_i64("parentCollectionID")
                .and_then(|pid| parent_keys.get(&pid))
                .map(|pk| Value::String(pk.clone()))
                .unwrap_or(Value::Bool(false));
            let mut data = Map::new();
            data.insert("key".to_owned(), Value::String(key.to_owned()));
            data.insert("version".to_owned(), Value::from(version));
            data.insert("name".to_owned(), Value::String(name.to_owned()));
            data.insert("synced".to_owned(), Value::from(synced));
            data.insert("parentCollection".to_owned(), parent_val);
            data.insert("relations".to_owned(), Value::Object(Map::new()));
            if trashed.contains(&cid) {
                data.insert("deleted".to_owned(), Value::from(1));
            }
            upserts.push(ZoteroUpsert {
                entity_type: EntityType::Collection,
                key: key.to_owned(),
                data,
                date_modified: to_iso(c.get_str("clientDateModified")),
                cached: coll_cached.remove(key),
            });
        }
    }

    // Deletions: syncDeleteLog, then what else the caller's known-key sets show as gone
    let mut deletes: Vec<ZoteroDelete> = Vec::new();
    let mut missing: Vec<ZoteroDelete> = Vec::new();
    let mut seen: HashSet<(EntityType, String)> = HashSet::new();
    fn push_del(
        seen: &mut HashSet<(EntityType, String)>,
        out: &mut Vec<ZoteroDelete>,
        entity_type: EntityType,
        key: &str,
    ) {
        let pair = (entity_type, key.to_owned());
        if seen.insert(pair) {
            out.push(ZoteroDelete {
                entity_type,
                key: key.to_owned(),
            });
        }
    }

    let log = match &since_sql {
        Some(s) => db
            .query_rows(
                "SELECT syncObjectTypeID, key FROM syncDeleteLog WHERE libraryID = ? AND dateDeleted > ?",
                &[SqlValue::Integer(lib), SqlValue::Text(s.clone())],
            )
            .unwrap_or_default(),
        None => Vec::new(),
    };
    if !log.is_empty() {
        let log_item_keys: Vec<&str> = log
            .iter()
            .filter(|r| r.get_i64("syncObjectTypeID") == Some(SYNC_OBJECT_ITEM))
            .filter_map(|r| r.get_str("key"))
            .collect();
        let log_coll_keys: Vec<&str> = log
            .iter()
            .filter(|r| r.get_i64("syncObjectTypeID") == Some(SYNC_OBJECT_COLLECTION))
            .filter_map(|r| r.get_str("key"))
            .collect();
        let present_items = existing_keys_in(db, "items", lib, &log_item_keys)?;
        let present_colls = existing_keys_in(db, "collections", lib, &log_coll_keys)?;

        for r in &log {
            let Some(obj_type) = r.get_i64("syncObjectTypeID") else {
                continue;
            };
            let Some(key) = r.get_str("key") else {
                continue;
            };
            if obj_type == SYNC_OBJECT_COLLECTION {
                if !present_colls.contains(key) {
                    push_del(&mut seen, &mut deletes, EntityType::Collection, key);
                }
            } else if obj_type == SYNC_OBJECT_ITEM && !present_items.contains(key) {
                let et = if known.is_some_and(|k| k.annotation.contains(key)) {
                    EntityType::Annotation
                } else {
                    EntityType::Item
                };
                push_del(&mut seen, &mut deletes, et, key);
            }
        }
    }

    if let Some(k) = known {
        for (keys, table, entity_type) in [
            (&k.item, "items", EntityType::Item),
            (&k.collection, "collections", EntityType::Collection),
            (&k.annotation, "items", EntityType::Annotation),
        ] {
            let candidates: Vec<&str> = if seen.is_empty() {
                keys.iter().map(String::as_str).collect()
            } else {
                keys.iter()
                    .filter(|key| !seen.contains(&(entity_type, (*key).clone())))
                    .map(String::as_str)
                    .collect()
            };
            if candidates.is_empty() {
                continue;
            }
            let present = existing_keys_in(db, table, lib, &candidates)?;
            for key in candidates {
                if !present.contains(key) {
                    push_del(&mut seen, &mut missing, entity_type, key);
                }
            }
        }
    }

    let account_setting = |key: &str| {
        let sql = "SELECT CAST(value AS TEXT) AS value FROM settings WHERE setting = 'account' AND key = ?";
        let rows = db.query_rows(sql, &[SqlValue::Text(key.to_owned())]).unwrap_or_default();
        rows.first().and_then(|r| r.get_str("value").map(str::to_owned))
    };
    let database = account_setting("localUserKey").unwrap_or_default();
    let account = account_setting("userID").and_then(|id| id.trim().parse().ok());

    Ok(ZoteroChanges {
        at: at_iso.to_owned(),
        upserts,
        deletes,
        missing: known.map(|_| missing),
        database,
        account,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub use native_reader::ZoteroDbReader;

#[cfg(not(target_arch = "wasm32"))]
mod native_reader {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use zn_db::db::keys::format_iso_utc;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use crate::sync::protocol::ZoteroReader;
    use crate::zotero_db::names::{
        ZoteroDbOptions, find_base_attachment_path, find_zotero_data_dir, is_busy_error,
        is_zotero_process_running, snapshot_copy,
    };

    static SNAP_SEQ: AtomicU64 = AtomicU64::new(1);

    pub struct ZoteroDbReader {
        pub data_dir: String,
        pub db_path: String,
        base_attach: Option<String>,
        opts: ZoteroDbOptions,
    }

    impl ZoteroDbReader {
        pub fn new(opts: ZoteroDbOptions) -> Self {
            let data_dir = opts
                .data_dir
                .clone()
                .unwrap_or_else(|| find_zotero_data_dir(opts.profiles_dir.as_deref()));
            let db_path = join_path(&data_dir, &["zotero.sqlite"]);
            let base_attach = match &opts.base_attachment_path {
                Some(explicit) => explicit.clone(),
                None => find_base_attachment_path(opts.profiles_dir.as_deref()),
            };
            Self {
                data_dir,
                db_path,
                base_attach,
                opts,
            }
        }

        fn running(&self) -> bool {
            match self.opts.is_running {
                Some(f) => f(),
                None => is_zotero_process_running(),
            }
        }

        /// Runs `f` on Zotero's database. The flag is false when it was given a copy.
        pub fn with_db<T>(
            &self,
            f: impl FnOnce(&dyn SqlBackend, bool) -> CoreResult<T>,
        ) -> CoreResult<T> {
            struct TempCleanup(Option<PathBuf>);
            impl Drop for TempCleanup {
                fn drop(&mut self) {
                    if let Some(dir) = self.0.take() {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                }
            }

            let mut cleanup = TempCleanup(None);
            let open_copy = |cleanup: &mut TempCleanup| -> CoreResult<RusqliteBackend> {
                let seq = SNAP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp = std::env::temp_dir()
                    .join(format!("zotero-next-snap-{}-{seq}", std::process::id()));
                let tmp_str = tmp.to_string_lossy().into_owned();
                cleanup.0 = Some(tmp);
                let snap = snapshot_copy(&self.db_path, &tmp_str)?;
                RusqliteBackend::open_readonly(&snap)
            };

            let (db, direct) = if self.running() {
                (open_copy(&mut cleanup)?, false)
            } else {
                match RusqliteBackend::open_readonly(&self.db_path) {
                    Ok(ro) => {
                        let probe = ro
                            .execute_batch("PRAGMA busy_timeout = 500")
                            .and_then(|_| ro.query_rows("SELECT 1 FROM libraries LIMIT 1", &[]));
                        match probe {
                            Ok(_) => (ro, true),
                            Err(e) if is_busy_error(&e) => {
                                drop(ro);
                                (open_copy(&mut cleanup)?, false)
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Err(e) if is_busy_error(&e) => (open_copy(&mut cleanup)?, false),
                    Err(e) => return Err(e),
                }
            };

            f(&db, direct)
        }
    }

    impl ZoteroReader for ZoteroDbReader {
        fn changes_since_with_known(
            &self,
            since: Option<&str>,
            known: Option<&KnownKeys>,
        ) -> CoreResult<ZoteroChanges> {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let at = format_iso_utc(secs - 2);
            self.with_db(|db, direct| {
                let mut changes = read_changes_since(
                    db,
                    &self.data_dir,
                    self.opts.library_id,
                    self.base_attach.as_deref(),
                    &at,
                    since,
                    known,
                )?;
                if !direct {
                    changes.missing = None;
                }
                Ok(changes)
            })
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use zn_base::traits::SqlRow;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    struct RecordingSql<'a> {
        inner: &'a RusqliteBackend,
        queries: RefCell<Vec<String>>,
    }

    impl<'a> RecordingSql<'a> {
        fn new(inner: &'a RusqliteBackend) -> Self {
            Self {
                inner,
                queries: RefCell::new(Vec::new()),
            }
        }
    }

    impl SqlBackend for RecordingSql<'_> {
        fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
            self.queries.borrow_mut().push(sql.to_owned());
            self.inner.query_rows(sql, params)
        }
        fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
            self.inner.execute(sql, params)
        }
        fn execute_batch(&self, sql: &str) -> CoreResult<()> {
            self.inner.execute_batch(sql)
        }
        fn last_insert_rowid(&self) -> CoreResult<i64> {
            self.inner.last_insert_rowid()
        }
    }

    fn create_test_zotero_db() -> RusqliteBackend {
        let db = RusqliteBackend::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL);
             INSERT INTO libraries VALUES (1, 'user');
             CREATE TABLE itemTypesCombined (itemTypeID INTEGER PRIMARY KEY, typeName TEXT NOT NULL);
             INSERT INTO itemTypesCombined VALUES (1, 'journalArticle');
             CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT NOT NULL);
             INSERT INTO fieldsCombined VALUES (1, 'title');
             CREATE TABLE itemTypeFieldsCombined (itemTypeID INT, fieldID INT);
             INSERT INTO itemTypeFieldsCombined VALUES (1, 1);
             CREATE TABLE baseFieldMappingsCombined (itemTypeID INT, baseFieldID INT, fieldID INT);
             CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT NOT NULL);
             CREATE TABLE itemTypeCreatorTypes (itemTypeID INT, creatorTypeID INT, primaryField INT);
             CREATE TABLE charsets (charsetID INTEGER PRIMARY KEY, charset TEXT NOT NULL);
             CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value, PRIMARY KEY (setting, key));
             CREATE TABLE items (
                 itemID INTEGER PRIMARY KEY, itemTypeID INT NOT NULL,
                 dateAdded TEXT NOT NULL, dateModified TEXT NOT NULL, clientDateModified TEXT NOT NULL,
                 libraryID INT NOT NULL, key TEXT NOT NULL,
                 version INT NOT NULL DEFAULT 0, synced INT NOT NULL DEFAULT 0, clientVersion INT NOT NULL DEFAULT 0
             );
             CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY, dateDeleted TEXT NOT NULL);
             CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
             CREATE TABLE itemData (itemID INT NOT NULL, fieldID INT NOT NULL, valueID INT NOT NULL);
             CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT DEFAULT 0);
             CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
             CREATE TABLE tags (tagID INTEGER PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE itemTags (itemID INT, tagID INT, type INT DEFAULT 0);
             CREATE TABLE collections (
                 collectionID INTEGER PRIMARY KEY, collectionName TEXT NOT NULL,
                 parentCollectionID INT, clientDateModified TEXT NOT NULL,
                 libraryID INT NOT NULL, key TEXT NOT NULL,
                 version INT NOT NULL DEFAULT 0, synced INT NOT NULL DEFAULT 0
             );
             CREATE TABLE deletedCollections (collectionID INTEGER PRIMARY KEY);
             CREATE TABLE collectionItems (collectionID INT, itemID INT);
             CREATE TABLE relationPredicates (predicateID INTEGER PRIMARY KEY, predicate TEXT);
             CREATE TABLE itemRelations (itemID INT, predicateID INT, object TEXT);
             CREATE TABLE publicationsItems (itemID INTEGER PRIMARY KEY);
             CREATE TABLE itemNotes (itemID INTEGER PRIMARY KEY, parentItemID INT, note TEXT, title TEXT);
             CREATE TABLE itemAttachments (
                 itemID INTEGER PRIMARY KEY, parentItemID INT, linkMode INT, contentType TEXT,
                 charsetID INT, path TEXT, syncState INT, storageModTime INT, storageHash TEXT
             );
             CREATE TABLE itemAnnotations (
                 itemID INTEGER PRIMARY KEY, parentItemID INT, type INT, authorName TEXT,
                 text TEXT, comment TEXT, color TEXT, pageLabel TEXT, sortIndex TEXT, position TEXT, isExternal INT
             );
             CREATE TABLE syncDeleteLog (
                 syncObjectTypeID INT NOT NULL, libraryID INT NOT NULL, key TEXT NOT NULL, dateDeleted TEXT NOT NULL
             );
             CREATE TABLE syncCache (
                 libraryID INT NOT NULL, key TEXT NOT NULL, version INT NOT NULL,
                 syncObjectTypeID INT NOT NULL, data TEXT NOT NULL
             );",
        )
        .unwrap();
        db
    }

    #[test]
    fn incremental_read_restricts_lookups_to_changed_keys_and_preserves_cache_and_deletions() {
        let db = create_test_zotero_db();
        // 10 unchanged synced items + 1 unchanged unsynced item with a syncCache entry.
        for i in 1..=10 {
            db.execute(
                "INSERT INTO items VALUES (?, 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-01-01 00:00:00', 1, ?, 5, 1, 5)",
                &[SqlValue::Integer(i), SqlValue::Text(format!("OLD000{i:02}"))],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO items VALUES (11, 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-01-01 00:00:00', 1, 'OLDUNSYN', 3, 0, 3)",
            &[],
        )
        .unwrap();
        db.execute(
            r#"INSERT INTO syncCache VALUES (1, 'OLDUNSYN', 3, 3, '{"data":{"title":"Old Cached"}}')"#,
            &[],
        )
        .unwrap();

        // 1 changed unsynced item with syncCache entry.
        db.execute(
            "INSERT INTO items VALUES (12, 1, '2026-01-01 00:00:00', '2026-06-02 12:00:00', '2026-06-02 12:00:00', 1, 'CHANGED1', 4, 0, 4)",
            &[],
        )
        .unwrap();
        db.execute("INSERT INTO itemDataValues VALUES (1, 'Updated Title')", &[])
            .unwrap();
        db.execute("INSERT INTO itemData VALUES (12, 1, 1)", &[])
            .unwrap();
        db.execute(
            r#"INSERT INTO syncCache VALUES (1, 'CHANGED1', 4, 3, '{"data":{"title":"Before Local Edit"}}')"#,
            &[],
        )
        .unwrap();

        // Unchanged parent collection + changed child collection with syncCache entry.
        db.execute(
            "INSERT INTO collections VALUES (1, 'Parent', NULL, '2026-01-01 00:00:00', 1, 'COLLPAR1', 2, 1)",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collections VALUES (2, 'Child', 1, '2026-06-02 12:00:00', 1, 'COLLCHD1', 3, 0)",
            &[],
        )
        .unwrap();
        db.execute(
            r#"INSERT INTO syncCache VALUES (1, 'COLLCHD1', 3, 1, '{"data":{"name":"Old Child"}}')"#,
            &[],
        )
        .unwrap();

        // One deletion in syncDeleteLog, and one erasure only detectable via KnownKeys.
        db.execute(
            "INSERT INTO syncDeleteLog VALUES (3, 1, 'DELBYLOG', '2026-06-02 12:00:00')",
            &[],
        )
        .unwrap();

        let mut known = KnownKeys::default();
        known.item.insert("OLD00001".to_owned());
        known.item.insert("ERASED01".to_owned());
        known.collection.insert("COLLPAR1".to_owned());

        let rec = RecordingSql::new(&db);
        let changes = read_changes_since(
            &rec,
            "/tmp/zotero",
            Some(1),
            None,
            "2026-06-02T12:05:00Z",
            Some("2026-06-01T00:00:00Z"),
            Some(&known),
        )
        .unwrap();

        let queries = rec.queries.borrow();
        assert!(
            !queries.iter().any(|q| q.contains("WHERE libraryID = ? AND synced = 1")),
            "must not scan synced IDs of the whole library: {queries:?}"
        );
        assert!(
            !queries
                .iter()
                .any(|q| q == "SELECT key FROM items WHERE libraryID = ?"),
            "must not load every item key in the library: {queries:?}"
        );
        assert!(
            !queries
                .iter()
                .any(|q| q == "SELECT collectionID, key FROM collections WHERE libraryID = ?"),
            "must not load every collection in the library: {queries:?}"
        );
        assert!(
            queries
                .iter()
                .filter(|q| q.contains("JOIN syncCache"))
                .all(|q| q.contains(" IN (")),
            "syncCache lookups must be restricted to changed IDs: {queries:?}"
        );

        let item = changes
            .upserts
            .iter()
            .find(|u| u.entity_type == EntityType::Item && u.key == "CHANGED1")
            .expect("changed item returned");
        assert_eq!(item.data.get("synced").and_then(Value::as_i64), Some(0));
        assert_eq!(
            item.cached
                .as_ref()
                .and_then(|c| c.get("title"))
                .and_then(Value::as_str),
            Some("Before Local Edit")
        );

        let coll = changes
            .upserts
            .iter()
            .find(|u| u.entity_type == EntityType::Collection && u.key == "COLLCHD1")
            .expect("changed collection returned");
        assert_eq!(
            coll.data.get("parentCollection").and_then(Value::as_str),
            Some("COLLPAR1")
        );
        assert_eq!(coll.data.get("synced").and_then(Value::as_i64), Some(0));
        assert_eq!(
            coll.cached
                .as_ref()
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str),
            Some("Old Child")
        );

        assert_eq!(
            changes.deletes,
            vec![ZoteroDelete {
                entity_type: EntityType::Item,
                key: "DELBYLOG".to_owned(),
            }]
        );
        assert_eq!(
            changes.missing,
            Some(vec![ZoteroDelete {
                entity_type: EntityType::Item,
                key: "ERASED01".to_owned(),
            }])
        );
    }

    #[test]
    fn chunked_full_read_loads_multiple_chunks_without_dropping_or_duplicating_items() {
        let db = create_test_zotero_db();
        for i in 1..=450 {
            let synced = i64::from(i % 2 == 0);
            db.execute(
                "INSERT INTO items VALUES (?, 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-01-01 00:00:00', 1, ?, 1, ?, 1)",
                &[
                    SqlValue::Integer(i),
                    SqlValue::Text(format!("IT{i:06}")),
                    SqlValue::Integer(synced),
                ],
            )
            .unwrap();
        }

        let changes = read_changes_since(
            &db,
            "/tmp/zotero",
            Some(1),
            None,
            "2026-06-02T12:05:00Z",
            None,
            None,
        )
        .unwrap();
        assert_eq!(changes.upserts.len(), 450);
        let keys: HashSet<&str> = changes.upserts.iter().map(|u| u.key.as_str()).collect();
        assert_eq!(keys.len(), 450);
        let synced_count = changes
            .upserts
            .iter()
            .filter(|u| u.data.get("synced").and_then(Value::as_i64) == Some(1))
            .count();
        assert_eq!(synced_count, 225);
    }
}
