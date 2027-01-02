//! ZoteroReader: reads changes out of Zotero's `zotero.sqlite` (directly when Zotero is closed,
//! from a snapshot copy of `db + -wal + -shm` when it is running) (`core/src/zotero-db/reader.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use zn_base::error::CoreResult;
use crate::sync::protocol::{EntityType, ZoteroChanges, ZoteroDelete, ZoteroUpsert};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::platform_dirs::join_path;
use crate::websync::convert::annotation_from_remote;
use crate::zotero_db::load::{LoadedItem, load_items, load_lookups, user_library_id};
use crate::zotero_db::names::{
    AttachmentInput, ItemInput, build_annotation_data, build_item_data_with_lookups,
    from_relative_attachment_path, iso_to_sql, to_iso,
};

const SYNC_OBJECT_COLLECTION: i64 = 1;
const SYNC_OBJECT_ITEM: i64 = 3;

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

/// The objects with changes that Zotero has not sent, as zotero.org had them, by (is a collection, key).
/// Zotero keeps these to combine changes, as Zinc does.
fn last_synced_versions(db: &dyn SqlBackend, lib: i64) -> CoreResult<HashMap<(bool, String), Map<String, Value>>> {
    let mut out = HashMap::new();
    if db.query_rows("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'syncCache'", &[])?.is_empty() {
        return Ok(out);
    }
    for (table, kind) in [("items", SYNC_OBJECT_ITEM), ("collections", SYNC_OBJECT_COLLECTION)] {
        let sql = format!(
            "SELECT o.key, c.data FROM {table} o JOIN syncCache c
             ON c.libraryID = o.libraryID AND c.key = o.key AND c.version = o.version
             AND c.syncObjectTypeID = {kind}
             WHERE o.libraryID = ? AND o.synced = 0 AND o.version > 0"
        );
        for row in db.query_rows(&sql, &[SqlValue::Integer(lib)])? {
            let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data")) else { continue };
            // A copy that cannot be read is no copy.
            let Ok(Value::Object(mut whole)) = serde_json::from_str(raw) else { continue };
            if let Some(Value::Object(data)) = whole.remove("data") {
                out.insert((kind == SYNC_OBJECT_COLLECTION, key.to_owned()), data);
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
    let loaded = load_items(db, &lk, &ids)?;

    // What Zotero has nothing to tell zotero.org about.
    let synced_ids = |table: &str, id: &str| -> CoreResult<HashSet<i64>> {
        let sql = format!("SELECT {id} AS id FROM {table} WHERE libraryID = ? AND synced = 1");
        let rows = db.query_rows(&sql, &[SqlValue::Integer(lib)])?;
        Ok(rows.iter().filter_map(|r| r.get_i64("id")).collect())
    };
    let synced_items = synced_ids("items", "itemID")?;
    let cached = last_synced_versions(db, lib)?;

    let mut upserts: Vec<ZoteroUpsert> = Vec::new();
    for (id, it) in &loaded {
        let synced = i64::from(synced_items.contains(id));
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
                cached: cached.get(&(false, it.key.clone())).map(annotation_from_remote),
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
            cached: cached.get(&(false, it.key.clone())).cloned(),
        });
    }

    // Changed collections
    let coll_rows = match &since_sql {
        Some(s) => db.query_rows(
            "SELECT collectionID, collectionName, parentCollectionID, key, version, clientDateModified FROM collections WHERE libraryID = ? AND clientDateModified > ?",
            &[SqlValue::Integer(lib), SqlValue::Text(s.clone())],
        )?,
        None => db.query_rows(
            "SELECT collectionID, collectionName, parentCollectionID, key, version, clientDateModified FROM collections WHERE libraryID = ?",
            &[SqlValue::Integer(lib)],
        )?,
    };
    if !coll_rows.is_empty() {
        let all_coll: HashMap<i64, String> = db
            .query_rows(
                "SELECT collectionID, key FROM collections WHERE libraryID = ?",
                &[SqlValue::Integer(lib)],
            )?
            .into_iter()
            .filter_map(|r| Some((r.get_i64("collectionID")?, r.get_str("key")?.to_owned())))
            .collect();
        let trashed: HashSet<i64> = db
            .query_rows("SELECT collectionID FROM deletedCollections", &[])?
            .into_iter()
            .filter_map(|r| r.get_i64("collectionID"))
            .collect();
        let synced_colls = synced_ids("collections", "collectionID")?;
        for c in coll_rows {
            let Some(cid) = c.get_i64("collectionID") else {
                continue;
            };
            let Some(key) = c.get_str("key") else {
                continue;
            };
            let name = c.get_str("collectionName").unwrap_or("");
            let version = c.get_i64("version").unwrap_or(0);
            let parent_val = c
                .get_i64("parentCollectionID")
                .and_then(|pid| all_coll.get(&pid))
                .map(|pk| Value::String(pk.clone()))
                .unwrap_or(Value::Bool(false));
            let mut data = Map::new();
            data.insert("key".to_owned(), Value::String(key.to_owned()));
            data.insert("version".to_owned(), Value::from(version));
            data.insert("name".to_owned(), Value::String(name.to_owned()));
            data.insert("synced".to_owned(), Value::from(i64::from(synced_colls.contains(&cid))));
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
                cached: cached.get(&(true, key.to_owned())).cloned(),
            });
        }
    }

    // Deletions: syncDeleteLog, then what else the caller's known-key sets show as gone
    let mut deletes: Vec<ZoteroDelete> = Vec::new();
    let mut missing: Vec<ZoteroDelete> = Vec::new();
    let mut seen: HashSet<(EntityType, String)> = HashSet::new();
    let mut push_del = |out: &mut Vec<ZoteroDelete>, entity_type: EntityType, key: &str| {
        let pair = (entity_type, key.to_owned());
        if seen.insert(pair) {
            out.push(ZoteroDelete {
                entity_type,
                key: key.to_owned(),
            });
        }
    };

    let log = match &since_sql {
        Some(s) => db
            .query_rows(
                "SELECT syncObjectTypeID, key FROM syncDeleteLog WHERE libraryID = ? AND dateDeleted > ?",
                &[SqlValue::Integer(lib), SqlValue::Text(s.clone())],
            )
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let existing_items: HashSet<String> = db
        .query_rows(
            "SELECT key FROM items WHERE libraryID = ?",
            &[SqlValue::Integer(lib)],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    let existing_colls: HashSet<String> = db
        .query_rows(
            "SELECT key FROM collections WHERE libraryID = ?",
            &[SqlValue::Integer(lib)],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();

    for r in log {
        let Some(obj_type) = r.get_i64("syncObjectTypeID") else {
            continue;
        };
        let Some(key) = r.get_str("key") else {
            continue;
        };
        if obj_type == SYNC_OBJECT_COLLECTION {
            if !existing_colls.contains(key) {
                push_del(&mut deletes, EntityType::Collection, key);
            }
        } else if obj_type == SYNC_OBJECT_ITEM && !existing_items.contains(key) {
            let et = if known.is_some_and(|k| k.annotation.contains(key)) {
                EntityType::Annotation
            } else {
                EntityType::Item
            };
            push_del(&mut deletes, et, key);
        }
    }

    if let Some(k) = known {
        for key in &k.item {
            if !existing_items.contains(key) {
                push_del(&mut missing, EntityType::Item, key);
            }
        }
        for key in &k.collection {
            if !existing_colls.contains(key) {
                push_del(&mut missing, EntityType::Collection, key);
            }
        }
        for key in &k.annotation {
            if !existing_items.contains(key) {
                push_del(&mut missing, EntityType::Annotation, key);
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
