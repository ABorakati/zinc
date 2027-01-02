//! Versioned SQLite migrations (exact parity with `core/src/migrations/*`).
//! Works over any `SqlBackend` (`RusqliteBackend` on desktop/connector-host and `WasmSqlBackend` on wasm32).

mod annotation_tags;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod disk;
pub mod search_text;

use std::borrow::Cow;

use serde::Serialize;

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::venue::venue_of_value;

pub const SCHEMA_SQL: &str = include_str!("../../schema/schema.sql");
pub const SYNC_SCHEMA_SQL: &str = include_str!("../../schema/sync.sql");
pub const WEBSYNC_SCHEMA_SQL: &str = include_str!("../../schema/websync.sql");
pub const BBT_SCHEMA_SQL: &str = include_str!("../../schema/bbt.sql");
pub const SEARCHES_SCHEMA_SQL: &str = include_str!("../../schema/searches.sql");
pub const DUPLICATES_SCHEMA_SQL: &str = include_str!("../../schema/duplicates.sql");

pub const SCHEMA_HEAD: u32 = 9;

/// In `meta`: how far the full-text index is checked, see `zn_search::search::repair`.
pub const SEARCH_INDEX_CHECKED: &str = "search_index_checked";
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_KEEP_BACKUPS: usize = 3;

#[derive(Debug, Clone, Default)]
pub struct MigrateOptions {
    pub keep_backups: Option<usize>,
    /// Optional fixed UTC stamp `YYYYMMDD-HHMMSS-mmm` for deterministic backup tests.
    pub backup_stamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrateResult {
    pub from: u32,
    pub to: u32,
    pub applied: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}

/// Progress milestones reported by [`migrate_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationProgress {
    BackingUp {
        from: u32,
        to: u32,
    },
    Migrating {
        from: u32,
        to: u32,
        current: u32,
        name: &'static str,
        rows_done: usize,
        rows_total: usize,
    },
    CheckingIntegrity,
    Done,
}

/// Checks read-only whether the library file at `path` requires a schema upgrade to `SCHEMA_HEAD`.
///
/// Returns `Ok(None)` for empty, `:memory:`, or missing paths and when `schema_version >= SCHEMA_HEAD`.
/// Returns `Ok(Some((from, SCHEMA_HEAD)))` when `from < SCHEMA_HEAD`. Never writes to `-wal`.
pub fn needs_upgrade(path: &str) -> CoreResult<Option<(u32, u32)>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let trimmed = path.trim();
        if trimmed.is_empty() || trimmed == ":memory:" || !std::path::Path::new(trimmed).is_file() {
            return Ok(None);
        }
        let db = crate::db::rusqlite_backend::RusqliteBackend::open_readonly(trimmed)?;
        let from = read_schema_version(&db)?;
        if from >= SCHEMA_HEAD {
            Ok(None)
        } else {
            Ok(Some((from, SCHEMA_HEAD)))
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        Ok(None)
    }
}

fn without_pragmas(sql: &str) -> String {
    sql.lines()
        .filter(|line| !line.starts_with("PRAGMA "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads `meta.schema_version` of an open library; 0 when there is none (a new file).
pub fn read_schema_version(db: &dyn SqlBackend) -> CoreResult<u32> {
    let exists = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
        &[],
    )?;
    if exists.is_empty() {
        return Ok(0);
    }
    let rows = db.query_rows("SELECT value FROM meta WHERE name = 'schema_version'", &[])?;
    let Some(row) = rows.first() else {
        return Ok(0);
    };
    let val = row.get_str("value").unwrap_or("");
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CoreError::InvalidInput(format!(
            "The library's schema_version ({:?}) is not a number.",
            val
        )));
    }
    val.parse::<u32>().map_err(|_| {
        CoreError::InvalidInput(format!(
            "The library's schema_version ({:?}) is not a number.",
            val
        ))
    })
}

fn has_data(db: &dyn SqlBackend) -> CoreResult<bool> {
    let tbl = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'items'",
        &[],
    )?;
    if tbl.is_empty() {
        return Ok(false);
    }
    let rows = db.query_rows("SELECT 1 FROM items LIMIT 1", &[])?;
    Ok(!rows.is_empty())
}

fn integrity_problem(db: &dyn SqlBackend) -> CoreResult<Option<String>> {
    let rows = db.query_rows("PRAGMA integrity_check", &[])?;
    if rows.len() == 1 && rows[0].get_str("integrity_check") == Some("ok") {
        return Ok(None);
    }
    let msgs: Vec<String> = rows
        .iter()
        .take(5)
        .map(|r| r.get_str("integrity_check").unwrap_or("unknown").to_owned())
        .collect();
    Ok(Some(format!("integrity_check: {}", msgs.join("; "))))
}

fn fk_violations(db: &dyn SqlBackend) -> CoreResult<usize> {
    Ok(db.query_rows("PRAGMA foreign_key_check", &[])?.len())
}

// ---- Migration 1: baseline --------------------------------------------------

fn up_1_baseline(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute_batch(&without_pragmas(SCHEMA_SQL))?;
    db.execute_batch(SYNC_SCHEMA_SQL)?;
    db.execute_batch(WEBSYNC_SCHEMA_SQL)?;
    db.execute_batch(BBT_SCHEMA_SQL)?;
    for (name, expr) in [
        ("title", "title COLLATE NOCASE"),
        ("creator", "creators_summary COLLATE NOCASE"),
        ("year", "year"),
        ("added", "date_added"),
    ] {
        db.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS items_top_{name} ON items({expr}, key) WHERE parent_key IS NULL AND deleted = 0 AND item_type <> 'annotation'"
        ))?;
    }
    Ok(())
}

// ---- Migration 2: recompute-venues -----------------------------------------

pub fn recompute_venues(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
    let rows = db.query_rows(
        "SELECT key, item_type, publication, data FROM items WHERE item_type NOT IN ('note', 'attachment', 'annotation')",
        &[],
    )?;
    for r in rows {
        let Some(key) = r.get_str("key") else {
            continue;
        };
        let item_type = r.get_str("item_type");
        let existing_pub = r.get_str("publication");
        let Some(data_str) = r.get_str("data") else {
            continue;
        };
        let Ok(data_val) = serde_json::from_str::<serde_json::Value>(data_str) else {
            continue;
        };
        let v = venue_of_value(&data_val, item_type);
        if v.as_deref() != existing_pub {
            let p = match v {
                Some(s) => SqlValue::Text(s),
                None => SqlValue::Null,
            };
            db.execute(
                "UPDATE items SET publication = ? WHERE key = ?",
                &[p, SqlValue::Text(key.to_owned())],
            )?;
        }
    }
    db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;
    Ok(())
}

fn up_2_venues(db: &dyn SqlBackend) -> CoreResult<()> {
    let cur = db.query_rows("SELECT value FROM meta WHERE name = 'venue_version'", &[])?;
    if cur.first().and_then(|r| r.get_str("value")) != Some("2") {
        recompute_venues(db)?;
    }
    db.execute(
        "INSERT INTO meta(name, value) VALUES('venue_version', '2') ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[],
    )?;
    Ok(())
}

// ---- Migration 3: quick-search-trigram -------------------------------------

const QUICK_BLOB: &str = "coalesce(i.title, '') || ' ' || coalesce(i.creators_summary, '') || ' ' || coalesce(CAST(i.year AS TEXT), '') || ' ' || coalesce((SELECT k.key FROM bbt_keys k WHERE k.item_key = i.key), '')";

fn quick_refresh_item(rowid_expr: &str) -> String {
    format!(
        "DELETE FROM quick_search WHERE rowid = {rowid_expr}; INSERT INTO quick_search(rowid, b) SELECT i.rowid, {QUICK_BLOB} FROM items i WHERE i.rowid = {rowid_expr} AND i.parent_key IS NULL;"
    )
}

pub fn rebuild_quick_index(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute("DELETE FROM quick_search", &[])?;
    db.execute(
        &format!("INSERT INTO quick_search(rowid, b) SELECT i.rowid, {QUICK_BLOB} FROM items i WHERE i.parent_key IS NULL"),
        &[],
    )?;
    Ok(())
}

fn up_3_quick_search(db: &dyn SqlBackend) -> CoreResult<()> {
    let item_of_key = |k: &str| format!("(SELECT rowid FROM items WHERE key = {k})");
    let triggers = [
        (
            "quick_search_items_ai",
            format!("AFTER INSERT ON items BEGIN {} END", quick_refresh_item("new.rowid")),
        ),
        (
            "quick_search_items_au",
            format!(
                "AFTER UPDATE OF title, creators_summary, year, parent_key ON items BEGIN {} END",
                quick_refresh_item("new.rowid")
            ),
        ),
        (
            "quick_search_items_ad",
            "AFTER DELETE ON items BEGIN DELETE FROM quick_search WHERE rowid = old.rowid; END".to_owned(),
        ),
        (
            "quick_search_bbt_ai",
            format!(
                "AFTER INSERT ON bbt_keys BEGIN {} END",
                quick_refresh_item(&item_of_key("new.item_key"))
            ),
        ),
        (
            "quick_search_bbt_au",
            format!(
                "AFTER UPDATE OF item_key, key ON bbt_keys BEGIN {} {} END",
                quick_refresh_item(&item_of_key("new.item_key")),
                quick_refresh_item(&item_of_key("old.item_key"))
            ),
        ),
        (
            "quick_search_bbt_ad",
            format!(
                "AFTER DELETE ON bbt_keys BEGIN {} END",
                quick_refresh_item(&item_of_key("old.item_key"))
            ),
        ),
    ];
    for (name, _) in &triggers {
        db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[])?;
    }
    db.execute("DROP TABLE IF EXISTS quick_search", &[])?;
    db.execute("CREATE VIRTUAL TABLE quick_search USING fts5(b, tokenize = 'trigram')", &[])?;
    rebuild_quick_index(db)?;
    for (name, def) in &triggers {
        db.execute_batch(&format!("CREATE TRIGGER {name} {def}"))?;
    }
    Ok(())
}

// ---- Migration 4: group-libraries ------------------------------------------

fn item_lib(row: &str) -> String {
    format!(
        "CASE WHEN {row}.parent_key IS NULL THEN {row}.library_id ELSE coalesce((SELECT p.library_id FROM items p WHERE p.key = {row}.parent_key), {row}.library_id) END"
    )
}

fn of_item(key_expr: &str) -> String {
    format!("coalesce((SELECT i.library_id FROM items i WHERE i.key = {key_expr}), 1)")
}

fn has_column(db: &dyn SqlBackend, table: &str, col: &str) -> CoreResult<bool> {
    let rows = db.query_rows(&format!("PRAGMA table_info({table})"), &[])?;
    Ok(rows.iter().any(|r| r.get_str("name") == Some(col)))
}

/// What puts an object in a queue of unsent changes: name, event, type, key, operation, library.
fn queue_triggers() -> [(&'static str, &'static str, &'static str, &'static str, &'static str, String); 17] {
    let new_item_lib = item_lib("NEW");
    let old_item_lib = item_lib("OLD");
    [
        ("sync_items_ai", "AFTER INSERT ON items", "item", "NEW.key", "'upsert'", new_item_lib.clone()),
        (
            "sync_items_au",
            "AFTER UPDATE ON items",
            "item",
            "NEW.key",
            "CASE WHEN NEW.deleted = 1 AND OLD.deleted = 0 THEN 'trash' WHEN NEW.deleted = 0 AND OLD.deleted = 1 THEN 'restore' ELSE 'upsert' END",
            new_item_lib,
        ),
        ("sync_items_ad", "AFTER DELETE ON items", "item", "OLD.key", "'delete'", old_item_lib),
        ("sync_collections_ai", "AFTER INSERT ON collections", "collection", "NEW.key", "'upsert'", "NEW.library_id".to_owned()),
        ("sync_collections_au", "AFTER UPDATE ON collections", "collection", "NEW.key", "'upsert'", "NEW.library_id".to_owned()),
        ("sync_collections_ad", "AFTER DELETE ON collections", "collection", "OLD.key", "'delete'", "OLD.library_id".to_owned()),
        ("sync_collection_items_ai", "AFTER INSERT ON collection_items", "item", "NEW.item_key", "'upsert'", of_item("NEW.item_key")),
        ("sync_collection_items_ad", "AFTER DELETE ON collection_items", "item", "OLD.item_key", "'upsert'", of_item("OLD.item_key")),
        ("sync_item_tags_ai", "AFTER INSERT ON item_tags", "item", "NEW.item_key", "'upsert'", of_item("NEW.item_key")),
        ("sync_item_tags_au", "AFTER UPDATE ON item_tags", "item", "NEW.item_key", "'upsert'", of_item("NEW.item_key")),
        ("sync_item_tags_ad", "AFTER DELETE ON item_tags", "item", "OLD.item_key", "'upsert'", of_item("OLD.item_key")),
        ("sync_attachments_ai", "AFTER INSERT ON attachments", "item", "NEW.item_key", "'upsert'", of_item("NEW.item_key")),
        ("sync_attachments_au", "AFTER UPDATE ON attachments", "item", "NEW.item_key", "'upsert'", of_item("NEW.item_key")),
        ("sync_attachments_ad", "AFTER DELETE ON attachments", "item", "OLD.item_key", "'upsert'", of_item("OLD.item_key")),
        ("sync_annotations_ai", "AFTER INSERT ON annotations", "annotation", "NEW.key", "'upsert'", of_item("NEW.attachment_key")),
        ("sync_annotations_au", "AFTER UPDATE ON annotations", "annotation", "NEW.key", "'upsert'", of_item("NEW.attachment_key")),
        ("sync_annotations_ad", "AFTER DELETE ON annotations", "annotation", "OLD.key", "'delete'", of_item("OLD.attachment_key")),
    ]
}

fn up_4_libraries(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute(
        "CREATE TABLE IF NOT EXISTS libraries (
            id INTEGER PRIMARY KEY,
            type TEXT NOT NULL CHECK (type IN ('user', 'group')),
            group_id INTEGER UNIQUE,
            name TEXT NOT NULL,
            editable INTEGER NOT NULL DEFAULT 1,
            files_editable INTEGER NOT NULL DEFAULT 1,
            web_version INTEGER NOT NULL DEFAULT 0,
            web_write_version INTEGER NOT NULL DEFAULT 0,
            group_version INTEGER NOT NULL DEFAULT 0,
            removed INTEGER NOT NULL DEFAULT 0,
            sort INTEGER NOT NULL DEFAULT 0,
            added_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
        )",
        &[],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO libraries(id, type, name) VALUES(1, 'user', 'My Library')",
        &[],
    )?;

    for t in ["items", "collections", "sync_outbox"] {
        if !has_column(db, t, "library_id")? {
            db.execute(
                &format!("ALTER TABLE {t} ADD COLUMN library_id INTEGER NOT NULL DEFAULT 1"),
                &[],
            )?;
        }
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS items_by_library ON items(library_id, deleted, parent_key)",
        &[],
    )?;
    db.execute(
        "CREATE INDEX IF NOT EXISTS collections_by_library ON collections(library_id)",
        &[],
    )?;
    db.execute(
        "CREATE INDEX IF NOT EXISTS sync_outbox_library ON sync_outbox(library_id, seq)",
        &[],
    )?;

    for (name, expr) in [
        ("title", "title COLLATE NOCASE"),
        ("creator", "creators_summary COLLATE NOCASE"),
        ("year", "year"),
        ("added", "date_added"),
    ] {
        db.execute(&format!("DROP INDEX IF EXISTS items_top_{name}"), &[])?;
        db.execute(
            &format!(
                "CREATE INDEX items_top_{name} ON items({expr}, key) WHERE parent_key IS NULL AND deleted = 0 AND item_type <> 'annotation' AND library_id = 1"
            ),
            &[],
        )?;
    }

    db.execute("DROP TRIGGER IF EXISTS items_child_library", &[])?;
    db.execute_batch(
        "CREATE TRIGGER items_child_library AFTER INSERT ON items
        WHEN NEW.parent_key IS NOT NULL AND NEW.library_id IS NOT coalesce((SELECT p.library_id FROM items p WHERE p.key = NEW.parent_key), NEW.library_id)
        BEGIN
            UPDATE items SET library_id = (SELECT p.library_id FROM items p WHERE p.key = NEW.parent_key) WHERE key = NEW.key;
        END",
    )?;

    let sync_triggers = queue_triggers();
    for (name, _, _, _, _, _) in &sync_triggers {
        db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[])?;
    }
    for (name, on, kind, key, op, lib) in &sync_triggers {
        db.execute_batch(&format!(
            "CREATE TRIGGER {name} {on}
WHEN NOT EXISTS (SELECT 1 FROM sync_flags WHERE name = 'suppress')
BEGIN
    INSERT INTO sync_outbox(type, key, op, library_id) VALUES('{kind}', {key}, {op}, {lib})
    ON CONFLICT(type, key, op) DO UPDATE SET seq = (SELECT max(seq) + 1 FROM sync_outbox), at = excluded.at, library_id = excluded.library_id;
END"
        ))?;
    }
    Ok(())
}

// ---- Migration 5: change-log -----------------------------------------------

fn up_5_change_log(db: &dyn SqlBackend) -> CoreResult<()> {
    const ORIGIN: &str = "CASE WHEN EXISTS (SELECT 1 FROM sync_flags WHERE name = 'suppress') THEN 'sync' ELSE coalesce((SELECT value FROM change_ctx WHERE name = 'origin'), 'unknown') END";
    const SILENT: &str = "CASE WHEN EXISTS (SELECT 1 FROM change_ctx WHERE name = 'silent') THEN 1 ELSE 0 END";
    const LOGGING: &str = "WHEN NOT EXISTS (SELECT 1 FROM change_ctx WHERE name = 'nolog')";

    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS change_log (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
            object TEXT NOT NULL,
            kind TEXT NOT NULL,
            key TEXT NOT NULL,
            library_id INTEGER,
            origin TEXT NOT NULL DEFAULT 'unknown',
            silent INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS change_ctx (name TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )?;
    db.execute_batch(SEARCHES_SCHEMA_SQL)?;

    let new_item_lib = item_lib("NEW");
    let old_item_lib = item_lib("OLD");
    let triggers: [(&str, &str, &str, &str, &str, String); 22] = [
        ("chg_items_ai", "AFTER INSERT ON items", "item", "'add'", "NEW.key", new_item_lib.clone()),
        (
            "chg_items_au",
            "AFTER UPDATE ON items",
            "item",
            "CASE WHEN NEW.deleted = 1 AND OLD.deleted = 0 THEN 'trash' WHEN NEW.deleted = 0 AND OLD.deleted = 1 THEN 'restore' ELSE 'modify' END",
            "NEW.key",
            new_item_lib,
        ),
        ("chg_items_ad", "AFTER DELETE ON items", "item", "'delete'", "OLD.key", old_item_lib),
        ("chg_coll_ai", "AFTER INSERT ON collections", "collection", "'add'", "NEW.key", "NEW.library_id".to_owned()),
        ("chg_coll_au", "AFTER UPDATE ON collections", "collection", "'modify'", "NEW.key", "NEW.library_id".to_owned()),
        ("chg_coll_ad", "AFTER DELETE ON collections", "collection", "'delete'", "OLD.key", "OLD.library_id".to_owned()),
        ("chg_collitems_ai", "AFTER INSERT ON collection_items", "collection-item", "'add'", "NEW.collection_key || '-' || NEW.item_key", of_item("NEW.item_key")),
        ("chg_collitems_ad", "AFTER DELETE ON collection_items", "collection-item", "'remove'", "OLD.collection_key || '-' || OLD.item_key", of_item("OLD.item_key")),
        ("chg_tags_ai", "AFTER INSERT ON item_tags", "item-tag", "'add'", "NEW.item_key || '-' || NEW.tag", of_item("NEW.item_key")),
        ("chg_tags_au", "AFTER UPDATE ON item_tags", "item-tag", "'modify'", "NEW.item_key || '-' || NEW.tag", of_item("NEW.item_key")),
        ("chg_tags_ad", "AFTER DELETE ON item_tags", "item-tag", "'remove'", "OLD.item_key || '-' || OLD.tag", of_item("OLD.item_key")),
        ("chg_att_ai", "AFTER INSERT ON attachments", "file", "'add'", "NEW.item_key", of_item("NEW.item_key")),
        ("chg_att_au", "AFTER UPDATE ON attachments", "file", "'modify'", "NEW.item_key", of_item("NEW.item_key")),
        ("chg_att_ad", "AFTER DELETE ON attachments", "file", "'delete'", "OLD.item_key", of_item("OLD.item_key")),
        ("chg_search_ai", "AFTER INSERT ON saved_searches", "search", "'add'", "NEW.key", "1".to_owned()),
        ("chg_search_au", "AFTER UPDATE ON saved_searches", "search", "'modify'", "NEW.key", "1".to_owned()),
        ("chg_search_ad", "AFTER DELETE ON saved_searches", "search", "'delete'", "OLD.key", "1".to_owned()),
        ("chg_ann_ai", "AFTER INSERT ON annotations", "annotation", "'add'", "NEW.key", of_item("NEW.attachment_key")),
        ("chg_ann_au", "AFTER UPDATE ON annotations", "annotation", "'modify'", "NEW.key", of_item("NEW.attachment_key")),
        ("chg_ann_ad", "AFTER DELETE ON annotations", "annotation", "'delete'", "OLD.key", of_item("OLD.attachment_key")),
        ("chg_ft_ai", "AFTER INSERT ON fulltext", "item", "'index'", "NEW.attachment_key", of_item("NEW.attachment_key")),
        ("chg_ft_au", "AFTER UPDATE ON fulltext", "item", "'index'", "NEW.attachment_key", of_item("NEW.attachment_key")),
    ];

    for (name, on, object, kind, key, lib) in &triggers {
        db.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS {name} {on}
{LOGGING}
BEGIN
    INSERT INTO change_log(object, kind, key, library_id, origin, silent) VALUES('{object}', {kind}, {key}, {lib}, {ORIGIN}, {SILENT});
END"
        ))?;
    }
    Ok(())
}

// ---- Migration 6: year-added-index -----------------------------------------

fn up_6_year_added_index(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute(
        "CREATE INDEX IF NOT EXISTS items_top_year_added ON items(year, date_added, key) WHERE parent_key IS NULL AND deleted = 0 AND item_type <> 'annotation' AND library_id = 1",
        &[],
    )?;
    Ok(())
}

// ---- Migration 7: quick-search-all-fields ----------------------------------

const QUICK_ALL_BLOB: &str = "CASE WHEN json_valid(i.data) THEN coalesce((SELECT group_concat(j.value, ' ') FROM json_each(i.data) j WHERE j.type = 'text' AND j.key NOT IN ('key', 'itemType', 'parentItem', 'dateAdded', 'dateModified', 'version', 'linkMode', 'contentType', 'md5', 'mtime')), '') || ' ' || coalesce((SELECT group_concat(coalesce(json_extract(c.value, '$.firstName'), '') || ' ' || coalesce(json_extract(c.value, '$.lastName'), '') || ' ' || coalesce(json_extract(c.value, '$.name'), ''), ' ') FROM json_each(i.data, '$.creators') c), '') ELSE coalesce(i.title, '') END";

fn quick_all_refresh_item(rowid_expr: &str) -> String {
    format!(
        "DELETE FROM quick_all WHERE rowid = {rowid_expr}; INSERT INTO quick_all(rowid, b) SELECT i.rowid, {QUICK_ALL_BLOB} FROM items i WHERE i.rowid = {rowid_expr} AND i.parent_key IS NULL;"
    )
}

pub fn rebuild_quick_all(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute("DELETE FROM quick_all", &[])?;
    db.execute(
        &format!("INSERT INTO quick_all(rowid, b) SELECT i.rowid, {QUICK_ALL_BLOB} FROM items i WHERE i.parent_key IS NULL"),
        &[],
    )?;
    Ok(())
}

/// Whether this library has the `quick_all` trigram table (migration 7).
pub fn has_quick_all(db: &dyn SqlBackend) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_all'",
        &[],
    )?;
    Ok(!rows.is_empty())
}

fn quick_all_blob_for(alias: &str) -> String {
    QUICK_ALL_BLOB.replace("i.", &format!("{alias}."))
}

fn quick_all_update_trigger_def() -> String {
    format!(
        "AFTER UPDATE OF data, parent_key ON items WHEN old.parent_key IS NOT new.parent_key OR ({}) IS NOT ({}) BEGIN {} END",
        quick_all_blob_for("old"),
        quick_all_blob_for("new"),
        quick_all_refresh_item("new.rowid"),
    )
}

fn quick_all_update_trigger_sql() -> String {
    format!(
        "CREATE TRIGGER quick_all_items_au {}",
        quick_all_update_trigger_def()
    )
}

fn replace_quick_all_update_trigger(db: &dyn SqlBackend, create_sql: &str) -> CoreResult<()> {
    db.execute_batch("SAVEPOINT quick_all_au;")?;
    let res = (|| {
        db.execute("DROP TRIGGER quick_all_items_au", &[])?;
        db.execute_batch(create_sql)?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            db.execute_batch("RELEASE SAVEPOINT quick_all_au;")?;
            Ok(())
        }
        Err(err) => {
            let _ = db.execute_batch(
                "ROLLBACK TO SAVEPOINT quick_all_au; RELEASE SAVEPOINT quick_all_au;",
            );
            Err(err)
        }
    }
}

/// Upgrades `quick_all_items_au` in place when it differs from the narrowed definition.
/// Reads `sqlite_master` first so a normal open takes no write lock.
fn ensure_quick_all_update_trigger(db: &dyn SqlBackend) {
    let Ok(true) = has_quick_all(db) else {
        return;
    };
    let Ok(rows) = db.query_rows(
        "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'quick_all_items_au'",
        &[],
    ) else {
        return;
    };
    let Some(existing_sql) = rows.first().and_then(|r| r.get_str("sql")) else {
        return;
    };
    let create_sql = quick_all_update_trigger_sql();
    if existing_sql == create_sql {
        return;
    }
    let _ = replace_quick_all_update_trigger(db, &create_sql);
}

fn up_7_quick_all(db: &dyn SqlBackend) -> CoreResult<()> {
    let triggers = [
        (
            "quick_all_items_ai",
            format!(
                "AFTER INSERT ON items BEGIN {} END",
                quick_all_refresh_item("new.rowid")
            ),
        ),
        ("quick_all_items_au", quick_all_update_trigger_def()),
        (
            "quick_all_items_ad",
            "AFTER DELETE ON items BEGIN DELETE FROM quick_all WHERE rowid = old.rowid; END"
                .to_owned(),
        ),
    ];
    for (name, _) in &triggers {
        db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[])?;
    }
    db.execute("DROP TABLE IF EXISTS quick_all", &[])?;
    db.execute(
        "CREATE VIRTUAL TABLE quick_all USING fts5(b, tokenize = 'trigram')",
        &[],
    )?;
    rebuild_quick_all(db)?;
    for (name, def) in &triggers {
        db.execute_batch(&format!("CREATE TRIGGER {name} {def}"))?;
    }
    Ok(())
}

// ---- Migration 8: tag-trigram ------------------------------------------------

// The unique tag map resolves exact strings to FTS rowids without scanning FTS.
const TAG_TRIGRAM_INSERT: &str = "
    INSERT INTO tag_trigram_ids(tag)
      SELECT new.tag WHERE NOT EXISTS (SELECT 1 FROM tag_trigram_ids WHERE tag = new.tag);
    INSERT INTO tag_trigram(rowid, tag)
      SELECT id, tag FROM tag_trigram_ids
      WHERE tag = new.tag AND NOT EXISTS (
        SELECT 1 FROM tag_trigram WHERE rowid = tag_trigram_ids.id
      );";

// The (tag, item_key) index lets each existence check stop at the first remaining use.
const TAG_TRIGRAM_DELETE: &str = "
    DELETE FROM tag_trigram
      WHERE rowid = (SELECT id FROM tag_trigram_ids WHERE tag = old.tag)
        AND NOT EXISTS (SELECT 1 FROM item_tags WHERE tag = old.tag);
    DELETE FROM tag_trigram_ids
      WHERE tag = old.tag AND NOT EXISTS (SELECT 1 FROM item_tags WHERE tag = old.tag);";

/// Rebuilds the tag index and its rowid map inside the caller's transaction.
pub fn rebuild_tag_trigram(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute("DELETE FROM tag_trigram", &[])?;
    db.execute("DELETE FROM tag_trigram_ids", &[])?;
    db.execute(
        "INSERT INTO tag_trigram_ids(tag) SELECT DISTINCT tag FROM item_tags",
        &[],
    )?;
    db.execute(
        "INSERT INTO tag_trigram(rowid, tag) SELECT id, tag FROM tag_trigram_ids",
        &[],
    )?;
    Ok(())
}

/// Whether this library has the `tag_trigram` trigram table (migration 8).
pub fn has_tag_trigram(db: &dyn SqlBackend) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tag_trigram'",
        &[],
    )?;
    Ok(!rows.is_empty())
}

fn up_8_tag_trigram(db: &dyn SqlBackend) -> CoreResult<()> {
    let triggers = [
        (
            "tag_trigram_item_tags_ai",
            format!("AFTER INSERT ON item_tags BEGIN {TAG_TRIGRAM_INSERT} END"),
        ),
        (
            "tag_trigram_item_tags_ad",
            format!("AFTER DELETE ON item_tags BEGIN {TAG_TRIGRAM_DELETE} END"),
        ),
        (
            "tag_trigram_item_tags_au",
            format!(
                "AFTER UPDATE OF tag ON item_tags WHEN old.tag <> new.tag
                 BEGIN {TAG_TRIGRAM_DELETE} {TAG_TRIGRAM_INSERT} END"
            ),
        ),
    ];
    for (name, _) in &triggers {
        db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[])?;
    }
    db.execute("DROP TABLE IF EXISTS tag_trigram", &[])?;
    db.execute("DROP TABLE IF EXISTS tag_trigram_ids", &[])?;
    db.execute(
        "CREATE VIRTUAL TABLE tag_trigram USING fts5(tag, tokenize = 'trigram')",
        &[],
    )?;
    db.execute(
        "CREATE TABLE tag_trigram_ids(id INTEGER PRIMARY KEY, tag TEXT NOT NULL UNIQUE)",
        &[],
    )?;
    rebuild_tag_trigram(db)?;
    for (name, def) in &triggers {
        db.execute_batch(&format!("CREATE TRIGGER {name} {def}"))?;
    }
    Ok(())
}

// ---- Migration 9: cjk-search-index -----------------------------------------

/// Rewrites the `search` rows that hold CJK text with [`search_text::segment_cjk`], so words
/// inside a sentence are found. Scans in 256-row batches by `rowid` to avoid per-row query
/// round-trips while keeping peak memory bounded when `fulltext` columns are large.
fn up_9_cjk_search(
    db: &dyn SqlBackend,
    from: u32,
    on_progress: &mut dyn FnMut(MigrationProgress),
) -> CoreResult<()> {
    const CHUNK_SIZE: i64 = 256;
    const COLUMNS: [&str; 7] = [
        "title",
        "creators",
        "abstract",
        "publication",
        "tags",
        "notes",
        "fulltext",
    ];
    let rows_total = db
        .query_rows("SELECT count(*) AS n FROM search", &[])?
        .first()
        .and_then(|r| r.at(0))
        .and_then(SqlValue::as_i64)
        .unwrap_or(0)
        .max(0) as usize;
    let select = format!(
        "SELECT rowid, {} FROM search WHERE rowid > ? ORDER BY rowid LIMIT {CHUNK_SIZE}",
        COLUMNS.join(", ")
    );
    let update = format!(
        "UPDATE search SET {} = ? WHERE rowid = ?",
        COLUMNS.join(" = ?, ")
    );
    let mut last_rowid = i64::MIN;
    let mut rows_done: usize = 0;

    on_progress(MigrationProgress::Migrating {
        from,
        to: SCHEMA_HEAD,
        current: 9,
        name: migration_name(9),
        rows_done,
        rows_total,
    });

    loop {
        let rows = db.query_rows(&select, &[SqlValue::Integer(last_rowid)])?;
        if rows.is_empty() {
            break;
        }
        let batch_len = rows.len();
        for row in &rows {
            let Some(rowid) = row.at(0).and_then(SqlValue::as_i64) else {
                continue;
            };
            last_rowid = rowid;
            let texts: [Cow<'_, str>; 7] = std::array::from_fn(|i| {
                let raw = row.at(i + 1).and_then(SqlValue::as_str).unwrap_or("");
                search_text::segment_cjk(raw)
            });
            if texts.iter().all(|t| matches!(t, Cow::Borrowed(_))) {
                continue;
            }
            let mut params = Vec::with_capacity(8);
            for t in texts {
                params.push(SqlValue::Text(t.into_owned()));
            }
            params.push(SqlValue::Integer(rowid));
            db.execute(&update, &params)?;
        }
        rows_done = rows_done
            .saturating_add(batch_len)
            .min(rows_total.max(rows_done.saturating_add(batch_len)));
        on_progress(MigrationProgress::Migrating {
            from,
            to: SCHEMA_HEAD,
            current: 9,
            name: migration_name(9),
            rows_done,
            rows_total,
        });
        if (batch_len as i64) < CHUNK_SIZE {
            break;
        }
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn run_migration(id: u32, db: &dyn SqlBackend) -> CoreResult<()> {
    run_migration_with_progress(id, id.saturating_sub(1), db, &mut |_| {})
}

fn run_migration_with_progress(
    id: u32,
    from: u32,
    db: &dyn SqlBackend,
    on_progress: &mut dyn FnMut(MigrationProgress),
) -> CoreResult<()> {
    if id != 9 {
        on_progress(MigrationProgress::Migrating {
            from,
            to: SCHEMA_HEAD,
            current: id,
            name: migration_name(id),
            rows_done: 0,
            rows_total: 0,
        });
    }
    match id {
        1 => up_1_baseline(db),
        2 => up_2_venues(db),
        3 => up_3_quick_search(db),
        4 => up_4_libraries(db),
        5 => up_5_change_log(db),
        6 => up_6_year_added_index(db),
        7 => up_7_quick_all(db),
        8 => up_8_tag_trigram(db),
        9 => up_9_cjk_search(db, from, on_progress),
        _ => Err(CoreError::InvalidInput(format!(
            "unknown migration id {id}"
        ))),
    }
}

fn migration_name(id: u32) -> &'static str {
    match id {
        1 => "baseline",
        2 => "recompute-venues",
        3 => "quick-search-trigram",
        4 => "group-libraries",
        5 => "change-log",
        6 => "year-added-index",
        7 => "quick-search-all-fields",
        8 => "tag-trigram",
        9 => "cjk-search-index",
        _ => "unknown",
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn backup_stem(path: &str) -> String {
    let base = std::path::Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("library");
    let stripped = base
        .strip_suffix(".sqlite3")
        .or_else(|| base.strip_suffix(".sqlite"))
        .or_else(|| base.strip_suffix(".db"))
        .or_else(|| {
            let lower = base.to_ascii_lowercase();
            if lower.ends_with(".sqlite3") {
                Some(&base[..base.len() - 8])
            } else if lower.ends_with(".sqlite") {
                Some(&base[..base.len() - 7])
            } else if lower.ends_with(".db") {
                Some(&base[..base.len() - 3])
            } else {
                None
            }
        })
        .unwrap_or(base);
    let safe: String = stripped
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ' ' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "library".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn utc_stamp_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let ms = dur.subsec_millis();
    // Howard Hinnant civil_from_days
    let days = total_secs.div_euclid(86400);
    let rem = total_secs.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}-{hour:02}{min:02}{sec:02}-{ms:03}")
}

#[cfg(not(target_arch = "wasm32"))]
fn make_backup(db: &dyn SqlBackend, path: &str, from: u32, to: u32, stamp: &str, keep: usize) -> CoreResult<String> {
    let p = std::path::Path::new(path);
    let dir = match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => std::path::Path::new("."),
    };
    let stem = backup_stem(path);
    let prefix = format!("{stem}.backup-v");

    // Delete any stale `<stem>.backup-v*.sqlite.partial` files left behind by interrupted backups.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname.starts_with(&prefix) && fname.ends_with(".sqlite.partial") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    let mut out = dir.join(format!("{stem}.backup-v{from}-to-v{to}-{stamp}.sqlite"));
    let mut n = 2usize;
    while out.exists() {
        out = dir.join(format!("{stem}.backup-v{from}-to-v{to}-{stamp}-{n}.sqlite"));
        n += 1;
    }
    let out_str = out.to_string_lossy().into_owned();
    let mut partial_os = out.as_os_str().to_os_string();
    partial_os.push(".partial");
    let partial = std::path::PathBuf::from(partial_os);
    let partial_str = partial.to_string_lossy().into_owned();
    let _ = std::fs::remove_file(&partial);

    if let Err(e) = db.execute("VACUUM INTO ?", &[SqlValue::Text(partial_str)]) {
        let _ = std::fs::remove_file(&partial);
        return Err(CoreError::Io(format!(
            "The library was not upgraded: the backup before the upgrade (v{from} to v{to}) could not be made at {out_str} ({e}). The library has not been changed."
        )));
    }
    if let Err(e) = crate::library_copies::finish_copy(&partial, &out) {
        let _ = std::fs::remove_file(&partial);
        return Err(CoreError::Io(format!(
            "The library was not upgraded: the backup before the upgrade (v{from} to v{to}) could not be finalized at {out_str} ({e}). The library has not been changed."
        )));
    }

    // Rotate backups matching `<stem>.backup-v<d>-to-v<d>-<stamp>.sqlite` (never `.partial`).
    //
    // One backup per upgrade: the new, complete copy replaces those that earlier, unfinished
    // starts of the same upgrade left, so starting again never pushes out the backup of another
    // upgrade. (Whether the library changed since an older copy cannot be told cheaply.)
    let same_upgrade = format!("{prefix}{from}-to-v{to}-");
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut found: Vec<(String, std::path::PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname.starts_with(&same_upgrade)
                && fname.ends_with(".sqlite")
                && entry.path() != out
            {
                let _ = std::fs::remove_file(entry.path());
                continue;
            }
            if let Some(rest) = fname.strip_prefix(&prefix)
                && let Some(body) = rest.strip_suffix(".sqlite")
                && let Some((_, after_to)) = body.split_once("-to-v")
                && let Some((_, ts)) = after_to.split_once('-')
                && ts.len() >= 19
            {
                found.push((ts.to_owned(), entry.path()));
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, old_path) in found.into_iter().skip(keep.max(1)) {
            let _ = std::fs::remove_file(old_path);
        }
    }
    Ok(out_str)
}

/// Indexes and triggers that need no schema version: they add no data and change no format,
/// so older Zinc builds (and any SQLite) open the file as before and keep the same rows.
/// Checked on every open. Best effort: a read-only or busy file still opens with the old trigger.
fn ensure_indexes(db: &dyn SqlBackend) {
    // (tag, item_key) answers "which items have this tag" without reading `item_tags` rows, as
    // Everything / All Fields search does for every tag matching a term. It serves every
    // lookup the older (tag) index did, so that one goes once this one exists.
    let _ = db.execute_batch(
        "CREATE INDEX IF NOT EXISTS item_tags_tag_key ON item_tags(tag, item_key);
         DROP INDEX IF EXISTS item_tags_tag;",
    );
    ensure_quick_all_update_trigger(db);
    // If this fails, the library is still marked as a backup, and the next start tries again.
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(error) = crate::library_backup::finish_restored_backup(db) {
        eprintln!("The search indexes of the restored library could not be made: {error}");
    }
    let _ = db.execute_batch(&pristine_sql("sync_pristine", "sync_sent", "sync_outbox", "websync_versions", "suppress"));
    // If this fails, the next start tries again.
    if let Err(error) = annotation_tags::mend(db) {
        eprintln!("The tags of annotations could not be checked: {error}");
    }
}

/// The version of an object that zotero.org has, as JSON. `sync_pristine` stores it before the
/// first unsent change, and a sync reads the current version with the same query. `?key` stands
/// for the key.
pub const ITEM_VERSION_SQL: &str = "SELECT json_set(i.data,
    '$.tags', json((SELECT json_group_array(json_object('tag', t.tag, 'type', t.type)) FROM item_tags t WHERE t.item_key = i.key)),
    '$.collections', json((SELECT json_group_array(c.collection_key) FROM collection_items c WHERE c.item_key = i.key)),
    '$.deleted', i.deleted, '$.parentItem', i.parent_key) AS json
    FROM items i WHERE i.key = ?key AND json_valid(i.data)";
pub const ANNOTATION_VERSION_SQL: &str = "SELECT json_set(a.data, '$.parentItem', a.attachment_key) AS json
    FROM annotations a WHERE a.key = ?key AND json_valid(a.data)";
pub const COLLECTION_VERSION_SQL: &str = "SELECT json_object('name', c.name, 'parentCollection', c.parent_key) AS json
    FROM collections c WHERE c.key = ?key";

/// Zotero keeps the last synced version of everything to merge changes made on both sides. Zinc
/// keeps it only while an object has unsent changes: triggers store it before the first one, and
/// drop it when `outbox` has no entry for the object any more.
///
/// `sent` holds every version that was sent to the other side since, because Zinc can stop, or the
/// connection can break, before it hears whether that arrived.
///
/// `known` holds the objects that the other side has, and `quiet` is the flag of its own changes.
fn pristine_sql(pristine: &str, sent: &str, outbox: &str, known: &str, quiet: &str) -> String {
    let mut sql = format!(
        "CREATE TABLE IF NOT EXISTS {pristine} (
            type TEXT NOT NULL, key TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY (type, key)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS {sent} (
            id INTEGER PRIMARY KEY, type TEXT NOT NULL, key TEXT NOT NULL, data TEXT NOT NULL, UNIQUE (type, key, data)
        );
        CREATE TRIGGER IF NOT EXISTS {pristine}_done AFTER DELETE ON {outbox}
        WHEN NOT EXISTS (SELECT 1 FROM {outbox} WHERE type = OLD.type AND key = OLD.key)
        BEGIN
            DELETE FROM {pristine} WHERE type = OLD.type AND key = OLD.key;
            DELETE FROM {sent} WHERE type = OLD.type AND key = OLD.key;
        END;"
    );
    for (name, on, kind, key, version) in [
        ("items_bu", "UPDATE ON items", "item", "OLD.key", ITEM_VERSION_SQL),
        ("collection_items_bi", "INSERT ON collection_items", "item", "NEW.item_key", ITEM_VERSION_SQL),
        ("collection_items_bd", "DELETE ON collection_items", "item", "OLD.item_key", ITEM_VERSION_SQL),
        ("item_tags_bi", "INSERT ON item_tags", "item", "NEW.item_key", ITEM_VERSION_SQL),
        ("item_tags_bu", "UPDATE ON item_tags", "item", "OLD.item_key", ITEM_VERSION_SQL),
        ("item_tags_bd", "DELETE ON item_tags", "item", "OLD.item_key", ITEM_VERSION_SQL),
        ("attachments_bu", "UPDATE ON attachments", "item", "OLD.item_key", ITEM_VERSION_SQL),
        ("annotations_bu", "UPDATE ON annotations", "annotation", "OLD.key", ANNOTATION_VERSION_SQL),
        ("collections_bu", "UPDATE ON collections", "collection", "OLD.key", COLLECTION_VERSION_SQL),
    ] {
        let version = version.replace("?key", key);
        // DELETE and INSERT, not REPLACE: a conflict clause of the statement that fires a trigger
        // overrides the ones inside it.
        sql.push_str(&format!(
            "CREATE TRIGGER IF NOT EXISTS {pristine}_{name} BEFORE {on}
            WHEN NOT EXISTS (SELECT 1 FROM sync_flags WHERE name = '{quiet}')
                AND NOT EXISTS (SELECT 1 FROM {outbox} WHERE type = '{kind}' AND key = {key})
                AND EXISTS (SELECT 1 FROM {known} WHERE type = '{kind}' AND key = {key})
            BEGIN
                DELETE FROM {pristine} WHERE type = '{kind}' AND key = {key};
                INSERT INTO {pristine}(type, key, data) SELECT '{kind}', {key}, json FROM ({version});
            END;"
        ));
    }
    sql
}

/// The flag that keeps the changes read from Zotero on this computer out of the queue for Zotero.
/// They still enter `sync_outbox`, the queue for zotero.org; `suppress` works the other way round.
pub const QUIET_ZOTERO: &str = "suppress_zotero";

/// Adds a queue for Zotero on this computer beside the one for zotero.org, so that each side gets
/// every change that it does not have, whoever made it. Libraries that never sync with Zotero on
/// this computer do without it.
pub fn install_zotero_queue(db: &dyn SqlBackend) -> CoreResult<()> {
    let mut sql = "CREATE TABLE zotero_outbox (
            seq INTEGER PRIMARY KEY, type TEXT NOT NULL, key TEXT NOT NULL, op TEXT NOT NULL,
            at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
            library_id INTEGER NOT NULL DEFAULT 1, UNIQUE (type, key, op)
        );
        CREATE INDEX zotero_outbox_key ON zotero_outbox(type, key);
        CREATE TABLE zotero_base (
            type TEXT NOT NULL, key TEXT NOT NULL, date_modified TEXT NOT NULL, PRIMARY KEY (type, key)
        );
        CREATE TABLE zotero_shown (
            type TEXT NOT NULL, key TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY (type, key)
        );"
        .to_owned();
    for (name, on, kind, key, op, lib) in queue_triggers() {
        let name = name.replacen("sync_", "zotero_", 1);
        sql.push_str(&format!(
            "CREATE TRIGGER {name} {on}
            WHEN NOT EXISTS (SELECT 1 FROM sync_flags WHERE name = '{QUIET_ZOTERO}')
            BEGIN
                INSERT INTO zotero_outbox(type, key, op, library_id) VALUES('{kind}', {key}, {op}, {lib})
                ON CONFLICT(type, key, op) DO UPDATE SET seq = (SELECT max(seq) + 1 FROM zotero_outbox),
                    at = excluded.at, library_id = excluded.library_id;
            END;"
        ));
    }
    sql.push_str(&pristine_sql("zotero_pristine", "zotero_sent", "zotero_outbox", "zotero_base", QUIET_ZOTERO));
    db.execute_batch(&sql)
}

/// Brings the library database to `SCHEMA_HEAD`.
pub fn migrate(db: &dyn SqlBackend, path: &str, opts: MigrateOptions) -> CoreResult<MigrateResult> {
    migrate_with_progress(db, path, opts, &mut |_| {})
}

/// Brings the library database to `SCHEMA_HEAD` while reporting progress milestones.
pub fn migrate_with_progress(
    db: &dyn SqlBackend,
    path: &str,
    opts: MigrateOptions,
    on_progress: &mut dyn FnMut(MigrationProgress),
) -> CoreResult<MigrateResult> {
    db.execute_batch("PRAGMA busy_timeout = 10000")?;
    let from = read_schema_version(db)?;
    if from > SCHEMA_HEAD {
        return Err(CoreError::InvalidInput(format!(
            "This library was opened by a newer version of Zinc (its schema is version {from}; this build understands up to version {SCHEMA_HEAD}). Update Zinc to open it. The library has not been changed."
        )));
    }
    if from == SCHEMA_HEAD {
        ensure_indexes(db);
        on_progress(MigrationProgress::Done);
        return Ok(MigrateResult {
            from,
            to: SCHEMA_HEAD,
            applied: Vec::new(),
            backup: None,
        });
    }

    #[allow(unused_mut, reason = "written on native targets when creating a pre-upgrade backup")]
    let mut backup_path: Option<String> = None;
    #[cfg(not(target_arch = "wasm32"))]
    {
        if (from > 0 || has_data(db)?) && !path.is_empty() && path != ":memory:" && std::path::Path::new(path).exists() {
            disk::room_to_upgrade(db, path)?;
            on_progress(MigrationProgress::BackingUp {
                from,
                to: SCHEMA_HEAD,
            });
            let stamp = opts.backup_stamp.unwrap_or_else(utc_stamp_now);
            let keep = opts.keep_backups.unwrap_or(DEFAULT_KEEP_BACKUPS);
            backup_path = Some(make_backup(db, path, from, SCHEMA_HEAD, &stamp, keep)?);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, opts, has_data(db)?);
    }

    db.execute_batch("PRAGMA journal_mode = WAL")?;
    let fk_was = db
        .query_rows("PRAGMA foreign_keys", &[])?
        .first()
        .and_then(|r| r.get_i64("foreign_keys"))
        .unwrap_or(0)
        != 0;
    db.execute_batch("PRAGMA foreign_keys = OFF")?;

    let mut applied = Vec::new();
    let mut current: Option<u32> = None;
    let res: CoreResult<u32> = (|| {
        db.begin_transaction()?;
        let inner = (|| -> CoreResult<u32> {
            let at = read_schema_version(db)?;
            if at > SCHEMA_HEAD {
                return Err(CoreError::InvalidInput(format!(
                    "This library was opened by a newer version of Zinc (its schema is version {at}; this build understands up to version {SCHEMA_HEAD}). Update Zinc to open it. The library has not been changed."
                )));
            }
            let mut todo: Vec<u32> = ((at + 1)..=SCHEMA_HEAD).collect();
            if !todo.is_empty() && at == 1 {
                todo.insert(0, 1); // baseline has reapply: true
            }
            if todo.is_empty() {
                db.commit()?;
                return Ok(at);
            }
            let fk_before = fk_violations(db)?;
            for id in todo {
                current = Some(id);
                run_migration_with_progress(id, from, db, &mut *on_progress)?;
                db.execute(
                    "INSERT INTO meta(name, value) VALUES('schema_version', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                    &[SqlValue::Text(id.to_string())],
                )?;
                applied.push(id);
            }
            current = None;
            (&mut *on_progress)(MigrationProgress::CheckingIntegrity);
            if let Some(bad) = integrity_problem(db)? {
                return Err(CoreError::Sql(bad));
            }
            let fk_after = fk_violations(db)?;
            if fk_after > fk_before {
                return Err(CoreError::Sql(format!(
                    "foreign_key_check: {} new violation(s)",
                    fk_after - fk_before
                )));
            }
            db.commit()?;
            Ok(SCHEMA_HEAD)
        })();
        if inner.is_err() {
            let _ = db.rollback();
        }
        inner
    })();

    let _ = db.execute_batch(if fk_was {
        "PRAGMA foreign_keys = ON"
    } else {
        "PRAGMA foreign_keys = OFF"
    });

    match res {
        Ok(to) => {
            ensure_indexes(db);
            on_progress(MigrationProgress::Done);
            Ok(MigrateResult {
                from,
                to,
                applied,
                backup: backup_path,
            })
        }
        Err(e) => {
            if e.to_string().contains("newer version of Zinc") {
                return Err(e);
            }
            let where_msg = match current {
                Some(id) => format!("migration {id} \"{}\"", migration_name(id)),
                None => "the checks after the migrations".to_owned(),
            };
            let kept = match &backup_path {
                Some(p) => format!("A backup from before the upgrade is at {p}."),
                None => "The library was empty, so no backup was needed.".to_owned(),
            };
            Err(CoreError::Sql(format!(
                "The library could not be upgraded to version {SCHEMA_HEAD}: {where_msg} failed ({e}). Everything was rolled back, so the library is unchanged. {kept}"
            )))
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn migrates_fresh_in_memory_db_to_head_and_is_idempotent() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        let r1 = migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert_eq!(r1.from, 0);
        assert_eq!(r1.to, SCHEMA_HEAD);
        assert_eq!(r1.applied, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(read_schema_version(&db).unwrap(), SCHEMA_HEAD);

        // Idempotent second run
        let r2 = migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert_eq!(r2.from, SCHEMA_HEAD);
        assert_eq!(r2.to, SCHEMA_HEAD);
        assert!(r2.applied.is_empty());

        // Verify My Library row, FTS5 search, quick_search trigram, change_log exist
        let libs = db.query_rows("SELECT id, type, name FROM libraries", &[]).unwrap();
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].get_str("name"), Some("My Library"));
    }

    fn index_names(db: &dyn SqlBackend) -> Vec<String> {
        db.query_rows(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'item_tags' ORDER BY name",
            &[],
        )
        .unwrap()
        .iter()
        .filter_map(|r| r.get_str("name").map(str::to_owned))
        .collect()
    }

    fn tag_lookup_plan(db: &dyn SqlBackend) -> String {
        db.query_rows(
            "EXPLAIN QUERY PLAN SELECT item_key FROM item_tags WHERE tag IN ('a', 'b')",
            &[],
        )
        .unwrap()
        .iter()
        .filter_map(|r| r.get_str("detail").map(str::to_owned))
        .collect::<Vec<_>>()
        .join(" | ")
    }

    #[test]
    fn tag_lookups_use_the_covering_index_on_new_and_existing_libraries() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert!(index_names(&db).contains(&"item_tags_tag_key".to_owned()));
        assert!(!index_names(&db).contains(&"item_tags_tag".to_owned()));
        assert!(
            tag_lookup_plan(&db).contains("COVERING INDEX item_tags_tag_key"),
            "{}",
            tag_lookup_plan(&db)
        );

        // A library already at the head version, made before the index existed, gets it on
        // the next open without a version change.
        db.execute_batch(
            "DROP INDEX item_tags_tag_key; CREATE INDEX item_tags_tag ON item_tags(tag);",
        )
        .unwrap();
        let r = migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert!(r.applied.is_empty());
        assert_eq!(read_schema_version(&db).unwrap(), SCHEMA_HEAD);
        assert!(index_names(&db).contains(&"item_tags_tag_key".to_owned()));
        assert!(!index_names(&db).contains(&"item_tags_tag".to_owned()));
    }

    #[test]
    fn a_read_only_library_without_the_index_still_opens() {
        let dir = std::env::temp_dir().join(format!("zn-idx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.sqlite");
        let path = path.to_str().unwrap();
        {
            let db = RusqliteBackend::open_file(path).unwrap();
            migrate(&db, path, MigrateOptions::default()).unwrap();
            db.execute_batch(
                "DROP INDEX item_tags_tag_key; CREATE INDEX item_tags_tag ON item_tags(tag);
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .unwrap();
        }
        let ro = RusqliteBackend::open_readonly(path).unwrap();
        let r = migrate(&ro, path, MigrateOptions::default()).unwrap();
        assert_eq!(r.to, SCHEMA_HEAD);
        assert!(index_names(&ro).contains(&"item_tags_tag".to_owned()), "nothing was changed");
        drop(ro);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_library_newer_than_schema_head() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        db.execute(
            "UPDATE meta SET value = ? WHERE name = 'schema_version'",
            &[SqlValue::Text((SCHEMA_HEAD + 1).to_string())],
        )
        .unwrap();
        let err = migrate(&db, ":memory:", MigrateOptions::default()).unwrap_err();
        assert!(err.to_string().contains("newer version of Zinc"));
    }

    fn matches(db: &dyn SqlBackend, term: &str) -> i64 {
        db.query_rows(
            "SELECT count(*) AS n FROM quick_all WHERE quick_all MATCH ?",
            &[SqlValue::Text(format!("\"{term}\""))],
        )
        .unwrap()[0]
            .get_i64("n")
            .unwrap()
    }

    fn insert_top_item(db: &dyn SqlBackend, key: &str, title: &str, data: &str) {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, date_added, date_modified, deleted) \
             VALUES(?, 'journalArticle', NULL, ?, NULL, NULL, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(data.to_owned()),
            ],
        )
        .unwrap();
    }

    #[test]
    fn quick_all_indexes_all_fields_and_triggers_keep_it_current() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert!(has_quick_all(&db).unwrap());

        insert_top_item(
            &db,
            "AAAA1111",
            "Deep learning",
            r#"{"key":"AAAA1111","itemType":"journalArticle","title":"Deep learning","abstractNote":"chest imaging","publisher":"Bench","creators":[{"creatorType":"author","firstName":"Ann","lastName":"Smith"}]}"#,
        );
        assert_eq!(matches(&db, "chest imaging"), 1);
        assert_eq!(matches(&db, "ann smith"), 1);
        assert_eq!(matches(&db, "bench"), 1);

        // Update: the trigger drops the old values and indexes the new ones.
        db.execute(
            "UPDATE items SET data = ? WHERE key = ?",
            &[
                SqlValue::Text(
                    r#"{"key":"AAAA1111","itemType":"journalArticle","title":"Deep learning","abstractNote":"renal imaging","publisher":"Bench","creators":[{"creatorType":"author","firstName":"Bob","lastName":"Jones"}]}"#
                        .to_owned(),
                ),
                SqlValue::Text("AAAA1111".to_owned()),
            ],
        )
        .unwrap();
        assert_eq!(matches(&db, "chest"), 0);
        assert_eq!(matches(&db, "renal"), 1);
        assert_eq!(matches(&db, "bob jones"), 1);

        // Child items stay out of the index.
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted) \
             VALUES('BBBB2222', 'note', 'AAAA1111', 'Note', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[SqlValue::Text(
                r#"{"key":"BBBB2222","itemType":"note","parentItem":"AAAA1111","note":"uniquechild body"}"#
                    .to_owned(),
            )],
        )
        .unwrap();
        assert_eq!(matches(&db, "uniquechild"), 0);

        // Rows whose data is not JSON fall back to the title.
        insert_top_item(&db, "CCCC3333", "Broken row", "not json");
        assert_eq!(matches(&db, "broken row"), 1);

        // Delete: the trigger removes the row from the index.
        db.execute(
            "DELETE FROM items WHERE key = ?",
            &[SqlValue::Text("CCCC3333".to_owned())],
        )
        .unwrap();
        assert_eq!(matches(&db, "broken row"), 0);
    }

    fn quick_all_rows(db: &dyn SqlBackend) -> Vec<(i64, String)> {
        db.query_rows("SELECT rowid, b FROM quick_all ORDER BY rowid", &[])
            .unwrap()
            .into_iter()
            .map(|r| (r.get_i64("rowid").unwrap(), r.get_str("b").unwrap_or("").to_owned()))
            .collect()
    }

    fn total_changes(db: &dyn SqlBackend) -> i64 {
        db.query_rows("SELECT total_changes() AS n", &[]).unwrap()[0]
            .get_i64("n")
            .unwrap()
    }

    #[test]
    fn quick_all_update_trigger_matches_full_rebuild_across_edits() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        insert_top_item(
            &db,
            "PAR11111",
            "Parent",
            r#"{"key":"PAR11111","itemType":"journalArticle","title":"Parent"}"#,
        );
        insert_top_item(
            &db,
            "EDIT1111",
            "Alpha",
            r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha","abstractNote":"oldabs","extra":"oldextra","unusualField":"quark","creators":[{"creatorType":"author","firstName":"Ann","lastName":"Smith"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#,
        );

        let edits: Vec<(&str, &str, Option<&str>)> = vec![
            // Title
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"oldabs","extra":"oldextra","unusualField":"quark","creators":[{"creatorType":"author","firstName":"Ann","lastName":"Smith"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Creator name
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"oldabs","extra":"oldextra","unusualField":"quark","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Abstract
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"newabs","extra":"oldextra","unusualField":"quark","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Unusual text field
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"newabs","extra":"oldextra","unusualField":"boson","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Extra
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"newabs","extra":"newextra","unusualField":"boson","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Field removed
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"newabs","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // parent_key set (removed from quick_all)
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"newabs","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, Some("PAR11111")),
            // parent_key cleared (re-added to quick_all)
            ("Alpha2", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Alpha2","abstractNote":"newabs","creators":[{"creatorType":"author","firstName":"Ada","lastName":"Lovelace"}],"tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Valid -> invalid JSON (falls back to title)
            ("FallbackTitle", "{not-json", None),
            // Invalid -> valid JSON
            ("FallbackTitle", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Recovered","tags":[],"collections":[],"relations":{},"dateModified":"2024-01-01T00:00:00Z","version":1}"#, None),
            // Unindexed changes: tags, collections, relations, dateModified, version
            ("FallbackTitle", r#"{"key":"EDIT1111","itemType":"journalArticle","title":"Recovered","tags":[{"tag":"Starred"}],"collections":["COL1"],"relations":{"dc:relation":["http://zotero.org/users/1/items/PAR11111"]},"dateModified":"2025-05-05T00:00:00Z","version":9}"#, None),
        ];

        for (i, (title, data, parent_key)) in edits.into_iter().enumerate() {
            db.execute(
                "UPDATE items SET title = ?, data = ?, parent_key = ? WHERE key = 'EDIT1111'",
                &[
                    SqlValue::Text(title.to_owned()),
                    SqlValue::Text(data.to_owned()),
                    parent_key.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
                ],
            )
            .unwrap();
            let actual = quick_all_rows(&db);
            rebuild_quick_all(&db).unwrap();
            let expected = quick_all_rows(&db);
            assert_eq!(actual, expected, "mismatch after edit {i}");
        }
    }

    #[test]
    fn quick_all_skips_writes_for_tags_collections_and_date_modified() {
        let old_trigger = format!(
            "CREATE TRIGGER quick_all_items_au AFTER UPDATE OF data, parent_key ON items BEGIN {} END",
            quick_all_refresh_item("new.rowid")
        );
        let run_update = |setup_sql: Option<&str>| -> i64 {
            let db = RusqliteBackend::open_in_memory().unwrap();
            migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
            insert_top_item(
                &db,
                "SKIP1111",
                "Title",
                r#"{"key":"SKIP1111","itemType":"journalArticle","title":"Title","abstractNote":"Body","tags":[],"collections":[],"dateModified":"2024-01-01T00:00:00Z"}"#,
            );
            if let Some(sql) = setup_sql {
                db.execute_batch("DROP TRIGGER quick_all_items_au;").unwrap();
                if !sql.is_empty() {
                    db.execute_batch(sql).unwrap();
                }
            }
            let before = total_changes(&db);
            db.execute(
                "UPDATE items SET data = ?, date_modified = '2025-02-02T00:00:00Z' WHERE key = 'SKIP1111'",
                &[SqlValue::Text(
                    r#"{"key":"SKIP1111","itemType":"journalArticle","title":"Title","abstractNote":"Body","tags":[{"tag":"Starred"}],"collections":["COL00001"],"dateModified":"2025-02-02T00:00:00Z"}"#.to_owned(),
                )],
            )
            .unwrap();
            total_changes(&db) - before
        };

        let no_trigger_changes = run_update(Some(""));
        let new_trigger_changes = run_update(None);
        let old_trigger_changes = run_update(Some(&old_trigger));
        assert_eq!(new_trigger_changes, no_trigger_changes);
        assert!(old_trigger_changes > new_trigger_changes);
    }

    #[test]
    fn ensure_quick_all_trigger_upgrades_idempotently_and_rolls_back_on_error() {
        struct CountingBatchBackend<'a> {
            inner: &'a RusqliteBackend,
            writes: std::cell::Cell<usize>,
            fail_create: bool,
        }
        impl SqlBackend for CountingBatchBackend<'_> {
            fn query_rows(
                &self,
                sql: &str,
                params: &[SqlValue],
            ) -> CoreResult<Vec<zn_base::traits::SqlRow>> {
                self.inner.query_rows(sql, params)
            }
            fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
                self.writes.set(self.writes.get() + 1);
                self.inner.execute(sql, params)
            }
            fn execute_batch(&self, sql: &str) -> CoreResult<()> {
                self.writes.set(self.writes.get() + 1);
                if self.fail_create && sql.starts_with("CREATE TRIGGER quick_all_items_au") {
                    return Err(CoreError::Sql("injected create failure".into()));
                }
                self.inner.execute_batch(sql)
            }
            fn last_insert_rowid(&self) -> CoreResult<i64> {
                self.inner.last_insert_rowid()
            }
        }

        let db = RusqliteBackend::open_in_memory().unwrap();
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        let old_create = format!(
            "CREATE TRIGGER quick_all_items_au AFTER UPDATE OF data, parent_key ON items BEGIN {} END",
            quick_all_refresh_item("new.rowid")
        );
        db.execute_batch(&format!("DROP TRIGGER quick_all_items_au; {old_create}"))
            .unwrap();
        let trigger_sql = || -> Option<String> {
            db.query_rows(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'quick_all_items_au'",
                &[],
            )
            .unwrap()
            .first()
            .and_then(|r| r.get_str("sql").map(str::to_owned))
        };
        assert_eq!(trigger_sql().as_deref(), Some(old_create.as_str()));

        // Failure between DROP and CREATE rolls back and preserves the old trigger.
        let failing = CountingBatchBackend {
            inner: &db,
            writes: std::cell::Cell::new(0),
            fail_create: true,
        };
        ensure_quick_all_update_trigger(&failing);
        assert_eq!(trigger_sql().as_deref(), Some(old_create.as_str()));

        // Reopen via migrate upgrades the trigger to the narrowed definition.
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert_eq!(trigger_sql().as_deref(), Some(quick_all_update_trigger_sql().as_str()));

        // Second open writes nothing.
        let counting = CountingBatchBackend {
            inner: &db,
            writes: std::cell::Cell::new(0),
            fail_create: false,
        };
        ensure_quick_all_update_trigger(&counting);
        assert_eq!(counting.writes.get(), 0);
    }

    fn indexed_tags(db: &dyn SqlBackend) -> Vec<String> {
        db.query_rows("SELECT tag FROM tag_trigram ORDER BY tag", &[])
            .unwrap()
            .into_iter()
            .map(|row| row.get_str("tag").unwrap().to_owned())
            .collect()
    }

    #[test]
    fn tag_trigram_backfills_distinct_tags_and_matches_like() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        for id in 1..=7 {
            run_migration(id, &db).unwrap();
        }
        for key in ["AAAA1111", "BBBB2222", "CCCC3333"] {
            insert_top_item(&db, key, "Article", "{}");
        }
        db.execute_batch(
            "INSERT INTO meta(name, value) VALUES('schema_version', '7');
             INSERT INTO item_tags(item_key, tag) VALUES
                ('AAAA1111', 'Zoology'), ('BBBB2222', 'Zoology'),
                ('BBBB2222', 'zoology'), ('CCCC3333', 'Botany');",
        )
        .unwrap();
        assert!(!has_tag_trigram(&db).unwrap());
        let result = migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert_eq!(result.applied, vec![8, 9]);
        assert!(has_tag_trigram(&db).unwrap());
        assert_eq!(indexed_tags(&db), ["Botany", "Zoology", "zoology"]);

        let keys = |sql, pattern: &str| -> Vec<String> {
            db.query_rows(sql, &[SqlValue::Text(pattern.to_owned())])
                .unwrap()
                .into_iter()
                .map(|row| row.get_str("key").unwrap().to_owned())
                .collect()
        };
        let via_like = keys(
            "SELECT key FROM items WHERE key IN
                (SELECT item_key FROM item_tags WHERE tag LIKE ?) ORDER BY key",
            "%OLO%",
        );
        assert_eq!(via_like, ["AAAA1111", "BBBB2222"]);
        let via_trigram = keys(
            "SELECT key FROM items WHERE key IN
                (SELECT item_key FROM item_tags WHERE tag IN
                    (SELECT tag FROM tag_trigram WHERE tag_trigram MATCH ?)) ORDER BY key",
            "\"OLO\"",
        );
        assert_eq!(via_trigram, via_like);
    }

    #[test]
    fn upgrade_makes_cjk_words_inside_a_sentence_findable_in_an_existing_index() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        for id in 1..=8 {
            run_migration(id, &db).unwrap();
        }
        db.execute_batch(
            "INSERT INTO meta(name, value) VALUES('schema_version', '8');
             INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext)
             VALUES(1, 'Latin title', '', '', '', '', '', '本研究では深層学習を用いた'),
                   (2, 'Plain row', '', '', '', '', 'untouched note', '');",
        )
        .unwrap();
        let found = |db: &dyn SqlBackend, word: &str| -> Vec<i64> {
            db.query_rows(
                "SELECT rowid AS id FROM search WHERE search MATCH ? ORDER BY rowid",
                &[SqlValue::Text(format!(
                    "\"{}\"",
                    search_text::segment_cjk(word)
                ))],
            )
            .unwrap()
            .iter()
            .filter_map(|r| r.get_i64("id"))
            .collect()
        };
        assert!(found(&db, "学習").is_empty());

        let result = migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        assert_eq!(result.applied, vec![9]);
        assert_eq!(found(&db, "学習"), [1]);
        assert_eq!(found(&db, "深層学習"), [1]);
        assert!(found(&db, "学深").is_empty(), "characters must be adjacent");
        assert_eq!(found(&db, "untouched"), [2]);
        assert_eq!(found(&db, "latin"), [1]);
    }

    #[test]
    fn tag_trigram_stays_exact_across_tag_changes_and_rebuild() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        migrate(&db, ":memory:", MigrateOptions::default()).unwrap();
        for key in ["AAAA1111", "BBBB2222"] {
            insert_top_item(&db, key, "Article", "{}");
        }
        db.execute_batch(
            "INSERT INTO item_tags(item_key, tag) VALUES
                ('AAAA1111', 'Shared'), ('BBBB2222', 'Shared'), ('AAAA1111', 'Renamed');",
        )
        .unwrap();
        assert_eq!(indexed_tags(&db), ["Renamed", "Shared"]);

        db.execute_batch("DELETE FROM item_tags WHERE item_key = 'AAAA1111' AND tag = 'Shared'")
            .unwrap();
        assert_eq!(indexed_tags(&db), ["Renamed", "Shared"]);

        db.execute_batch("UPDATE item_tags SET tag = 'Shared' WHERE tag = 'Renamed'")
            .unwrap();
        db.execute_batch("UPDATE item_tags SET tag = tag WHERE tag = 'Shared'")
            .unwrap();
        assert_eq!(indexed_tags(&db), ["Shared"]);

        db.execute_batch("UPDATE item_tags SET tag = 'Solo' WHERE item_key = 'AAAA1111'")
            .unwrap();
        assert_eq!(indexed_tags(&db), ["Shared", "Solo"]);

        db.execute_batch("DELETE FROM tag_trigram; INSERT INTO tag_trigram(tag) VALUES('Orphan');")
            .unwrap();
        rebuild_tag_trigram(&db).unwrap();
        assert_eq!(indexed_tags(&db), ["Shared", "Solo"]);

        db.execute_batch("DELETE FROM item_tags WHERE tag = 'Shared'")
            .unwrap();
        assert_eq!(indexed_tags(&db), ["Solo"]);
    }

    #[test]
    fn starting_the_same_upgrade_again_keeps_the_backups_of_other_upgrades() {
        use zn_base::traits::SqlRow;

        /// Fails where an upgrade records its new version: after the backup, so the start counts.
        struct CutOff<'a>(&'a dyn SqlBackend);
        impl SqlBackend for CutOff<'_> {
            fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
                self.0.query_rows(sql, params)
            }
            fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
                if sql.starts_with("INSERT INTO meta(name, value) VALUES('schema_version'") {
                    return Err(CoreError::Sql("cut off".to_owned()));
                }
                self.0.execute(sql, params)
            }
            fn execute_batch(&self, sql: &str) -> CoreResult<()> {
                self.0.execute_batch(sql)
            }
            fn last_insert_rowid(&self) -> CoreResult<i64> {
                self.0.last_insert_rowid()
            }
        }

        let dir = std::env::temp_dir().join(format!("zn-backup-rotation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.sqlite");
        let path = path.to_str().unwrap();
        let db = RusqliteBackend::open_file(path).unwrap();
        for id in 1..=8 {
            run_migration(id, &db).unwrap();
        }
        db.execute_batch("INSERT INTO meta(name, value) VALUES('schema_version', '8')")
            .unwrap();
        insert_top_item(&db, "BOOK0001", "A book", "{}");
        // An earlier upgrade's backup, older than everything the retries write.
        let older = "library.backup-v7-to-v8-20200101-000000-000.sqlite";
        std::fs::write(dir.join(older), b"older upgrade").unwrap();

        let at = |second: u32| MigrateOptions {
            backup_stamp: Some(format!("20260101-00000{second}-000")),
            ..Default::default()
        };
        for second in 1..=3 {
            migrate(&CutOff(&db), path, at(second)).unwrap_err();
        }
        assert_eq!(read_schema_version(&db).unwrap(), 8);
        migrate(&db, path, at(4)).unwrap();

        let mut backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.contains(".backup-"))
            .collect();
        backups.sort();
        assert_eq!(
            backups,
            [
                older.to_owned(),
                format!("library.backup-v8-to-v{SCHEMA_HEAD}-20260101-000004-000.sqlite"),
            ]
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_upgrade_leaves_library_intact_and_cleans_partial_backup() {
        use std::cell::Cell;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};
        use zn_base::traits::SqlRow;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        struct FailOnSecondSearchUpdate<'a> {
            inner: &'a dyn SqlBackend,
            updates_left: Cell<usize>,
        }
        impl SqlBackend for FailOnSecondSearchUpdate<'_> {
            fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
                self.inner.query_rows(sql, params)
            }
            fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
                if sql.starts_with("UPDATE search SET") {
                    let left = self.updates_left.get();
                    if left == 0 {
                        return Err(CoreError::Sql("simulated crash mid-migration".to_owned()));
                    }
                    self.updates_left.set(left - 1);
                }
                self.inner.execute(sql, params)
            }
            fn execute_batch(&self, sql: &str) -> CoreResult<()> {
                self.inner.execute_batch(sql)
            }
            fn last_insert_rowid(&self) -> CoreResult<i64> {
                self.inner.last_insert_rowid()
            }
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = TempDir(std::env::temp_dir().join(format!(
            "zn-mig-interrupted-{}-{nanos}",
            std::process::id()
        )));
        std::fs::create_dir_all(&dir.0).unwrap();
        let db_path = dir.0.join("study.sqlite");
        let path_str = db_path.to_str().unwrap();

        // 1. Build a real file-backed v8 SQLite library with items, notes, and CJK + English search rows.
        {
            let db = RusqliteBackend::open_file(path_str).unwrap();
            for id in 1..=8 {
                run_migration(id, &db).unwrap();
            }
            db.execute_batch(
                "INSERT INTO meta(name, value) VALUES('schema_version', '8');",
            )
            .unwrap();
            insert_top_item(
                &db,
                "CJK00001",
                "深層学習と医療画像解析",
                r#"{"key":"CJK00001","itemType":"journalArticle","title":"深層学習と医療画像解析"}"#,
            );
            insert_top_item(
                &db,
                "CJK00002",
                "自然语言处理综述",
                r#"{"key":"CJK00002","itemType":"journalArticle","title":"自然语言处理综述"}"#,
            );
            insert_top_item(
                &db,
                "ENG00003",
                "Quiet Paper Reference Management",
                r#"{"key":"ENG00003","itemType":"journalArticle","title":"Quiet Paper Reference Management"}"#,
            );
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted) \
                 VALUES('NOTE0001', 'note', 'CJK00001', 'Reading note', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
                &[SqlValue::Text(
                    r#"{"key":"NOTE0001","itemType":"note","parentItem":"CJK00001","note":"<p>重要な所見</p>"}"#
                        .to_owned(),
                )],
            )
            .unwrap();
            db.execute_batch(
                "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext)
                 VALUES(1, '深層学習と医療画像解析', '', '', '', '', '重要な所見', '本研究では深層学習を用いた'),
                       (2, '自然语言处理综述', '', '', '', '', '', '基于大语言模型的临床研究'),
                       (3, 'Quiet Paper Reference Management', 'Patel', 'fast desktop reader', '', '', 'clean note', 'bibliography engine');",
            )
            .unwrap();
        }

        assert_eq!(needs_upgrade(path_str).unwrap(), Some((8, SCHEMA_HEAD)));
        assert_eq!(needs_upgrade(":memory:").unwrap(), None);
        assert_eq!(needs_upgrade("").unwrap(), None);
        assert_eq!(
            needs_upgrade(dir.0.join("missing.sqlite").to_str().unwrap()).unwrap(),
            None
        );

        // 2. Plant a stale `<stem>.backup-v8-to-v9-*.sqlite.partial` file beside it.
        let stale_partial = dir
            .0
            .join("study.backup-v8-to-v9-20260101-000000-000.sqlite.partial");
        std::fs::write(&stale_partial, b"half written vacuum").unwrap();

        // 3a. Simulate abrupt process kill mid-transaction: open transaction, rewrite a search row
        // and bump meta.schema_version = 9, then drop without committing.
        {
            let db = RusqliteBackend::open_file(path_str).unwrap();
            db.begin_transaction().unwrap();
            db.execute(
                "UPDATE search SET title = 'CORRUPTED' WHERE rowid = 1",
                &[],
            )
            .unwrap();
            db.execute(
                "UPDATE meta SET value = '9' WHERE name = 'schema_version'",
                &[],
            )
            .unwrap();
            // Intentionally drop without commit.
        }

        // 3b. Verify uncommitted changes were rolled back, then simulate a forced error mid-migration
        // inside `migrate(...)` and verify atomic rollback.
        {
            let db = RusqliteBackend::open_file(path_str).unwrap();
            assert_eq!(read_schema_version(&db).unwrap(), 8);
            let failing = FailOnSecondSearchUpdate {
                inner: &db,
                updates_left: Cell::new(1),
            };
            let err = migrate(&failing, ":memory:", MigrateOptions::default()).unwrap_err();
            assert!(
                err.to_string().contains("rolled back"),
                "expected rollback error, got: {err}"
            );
        }

        // 4. Assert schema_version is still 8 and items/notes/search rows are completely intact.
        {
            let db = RusqliteBackend::open_readonly(path_str).unwrap();
            assert_eq!(read_schema_version(&db).unwrap(), 8);
            let item_count = db
                .query_rows("SELECT count(*) AS n FROM items", &[])
                .unwrap()[0]
                .get_i64("n")
                .unwrap();
            assert_eq!(item_count, 4);
            let note_count = db
                .query_rows("SELECT count(*) AS n FROM items WHERE item_type = 'note'", &[])
                .unwrap()[0]
                .get_i64("n")
                .unwrap();
            assert_eq!(note_count, 1);
            let row1_title = db
                .query_rows("SELECT title FROM search WHERE rowid = 1", &[])
                .unwrap()[0]
                .get_str("title")
                .unwrap()
                .to_owned();
            assert_eq!(row1_title, "深層学習と医療画像解析");
        }
        assert!(
            stale_partial.exists(),
            "stale partial file still present before clean migration"
        );

        // 5. Run clean migration to v9 with progress tracking.
        let mut events = Vec::new();
        let result = {
            let db = RusqliteBackend::open_file(path_str).unwrap();
            migrate_with_progress(
                &db,
                path_str,
                MigrateOptions {
                    backup_stamp: Some("20261221-120000-000".to_owned()),
                    ..Default::default()
                },
                &mut |ev| events.push(ev),
            )
            .unwrap()
        };
        assert_eq!(result.from, 8);
        assert_eq!(result.to, SCHEMA_HEAD);
        assert_eq!(result.applied, vec![9]);
        assert!(!stale_partial.exists(), "stale .partial backup must be removed");

        // Verify progress events covered backup, migration, integrity check, and completion.
        assert!(events
            .iter()
            .any(|e| matches!(e, MigrationProgress::BackingUp { from: 8, to: 9 })));
        assert!(events.iter().any(|e| matches!(
            e,
            MigrationProgress::Migrating {
                current: 9,
                rows_done: 3,
                rows_total: 3,
                ..
            }
        )));
        assert!(events
            .iter()
            .any(|e| matches!(e, MigrationProgress::CheckingIntegrity)));
        assert!(events.iter().any(|e| matches!(e, MigrationProgress::Done)));

        // Verify a real non-partial `.backup-v8-to-v9-*.sqlite` exists and passes PRAGMA integrity_check.
        let backup_path = PathBuf::from(result.backup.expect("expected pre-upgrade backup path"));
        assert!(backup_path.is_file());
        let backup_name = backup_path.file_name().unwrap().to_str().unwrap();
        assert!(backup_name.starts_with("study.backup-v8-to-v9-"));
        assert!(backup_name.ends_with(".sqlite"));
        assert!(!backup_name.ends_with(".partial"));
        {
            let backup_db = RusqliteBackend::open_readonly(backup_path.to_str().unwrap()).unwrap();
            assert_eq!(integrity_problem(&backup_db).unwrap(), None);
            assert_eq!(read_schema_version(&backup_db).unwrap(), 8);
        }

        // Verify upgraded library is at v9, needs_upgrade is None, and CJK + English searches succeed.
        assert_eq!(needs_upgrade(path_str).unwrap(), None);
        let db = RusqliteBackend::open_readonly(path_str).unwrap();
        assert_eq!(read_schema_version(&db).unwrap(), SCHEMA_HEAD);
        let search_ids = |term: &str| -> Vec<i64> {
            db.query_rows(
                "SELECT rowid AS id FROM search WHERE search MATCH ? ORDER BY rowid",
                &[SqlValue::Text(format!(
                    "\"{}\"",
                    search_text::segment_cjk(term)
                ))],
            )
            .unwrap()
            .iter()
            .filter_map(|r| r.get_i64("id"))
            .collect()
        };
        assert_eq!(search_ids("深層学習"), vec![1]);
        assert_eq!(search_ids("医療画像"), vec![1]);
        assert_eq!(search_ids("所見"), vec![1]);
        assert_eq!(search_ids("大语言模型"), vec![2]);
        assert_eq!(search_ids("bibliography"), vec![3]);
        assert_eq!(search_ids("Quiet Paper"), vec![3]);
    }
}
