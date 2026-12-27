//! `item_ident`: a normalized side table of every scholarly identifier of a top-level item, so
//! "does this DOI / PMID / arXiv ID / ISBN / URL already exist" is a primary-key lookup instead of
//! a `LIKE` scan over every item's JSON.
//!
//! The table is derived data and self-healing. [`sync_item_ident`] keeps it current:
//!
//! * a missing table (older library, browser snapshot) is created and backfilled in one savepoint;
//! * otherwise the highest `change_log.seq` and a cheap item fingerprint are compared with the
//!   values stored in `meta` (`item_ident_seq`, `item_ident_fp`), and an unchanged library returns
//!   after three small queries;
//! * when the log advanced, only the item keys it names are re-indexed;
//! * a pruned log or a changed fingerprint without log entries triggers a full rebuild.

use serde_json::{Map, Value};

use crate::db::ident_extract::connector_identifiers;
use crate::db::items::{item_arxiv_ids, item_dois, item_pmids, item_text, normalize_lookup_url};
use crate::db::libraries::USER_LIBRARY;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

pub const KIND_DOI: &str = "doi";
pub const KIND_PMID: &str = "pmid";
pub const KIND_PMCID: &str = "pmcid";
pub const KIND_ARXIV: &str = "arxiv";
pub const KIND_ISBN: &str = "isbn";
pub const KIND_URL: &str = "url";

const META_SEQ: &str = "item_ident_seq";
const META_FINGERPRINT: &str = "item_ident_fp";
const BACKFILL_PAGE: i64 = 500;

/// Table and index DDL; idempotent.
pub const ITEM_IDENT_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS item_ident (
    library_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    value TEXT NOT NULL,
    item_key TEXT NOT NULL,
    PRIMARY KEY (library_id, kind, value, item_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_item_ident_key ON item_ident(item_key);
";

/// Create `item_ident` and its index when absent.
pub fn ensure_item_ident_schema(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute_batch(ITEM_IDENT_SCHEMA_SQL)
}

/// Every `(kind, value)` pair under which an item is indexed, sorted and de-duplicated.
///
/// Values come from two normalizers: the one behind `lookup_existing_item` (`item_dois`,
/// `item_pmids`, `item_arxiv_ids`, `normalize_lookup_url`) and the connector's `identifiers_of`
/// (`connector_identifiers`). Callers re-check candidates with their own exact predicate, so the
/// table only has to be a superset of what either side can match.
pub fn item_ident_rows(data: &Map<String, Value>) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    out.extend(item_dois(data).into_iter().map(|v| (KIND_DOI, v)));
    out.extend(item_pmids(data).into_iter().map(|v| (KIND_PMID, v)));
    out.extend(item_arxiv_ids(data).into_iter().map(|v| (KIND_ARXIV, v)));
    out.extend(normalize_lookup_url(item_text(data, "url")).map(|v| (KIND_URL, v)));

    let conn = connector_identifiers(data);
    out.extend(conn.doi.map(|v| (KIND_DOI, v)));
    out.extend(conn.pmid.map(|v| (KIND_PMID, v)));
    out.extend(conn.pmcid.map(|v| (KIND_PMCID, v)));
    out.extend(conn.arxiv.map(|v| (KIND_ARXIV, v)));
    out.extend(conn.isbns.into_iter().map(|v| (KIND_ISBN, v)));

    out.retain(|(_, v)| !v.is_empty());
    out.sort_unstable();
    out.dedup();
    out
}

struct SyncState {
    seq: Option<i64>,
    fingerprint: Option<String>,
    has_table: bool,
    has_log: bool,
}

fn read_state(db: &dyn SqlBackend) -> CoreResult<SyncState> {
    let rows = db.query_rows(
        "SELECT
            (SELECT value FROM meta WHERE name = 'item_ident_seq') AS seq,
            (SELECT value FROM meta WHERE name = 'item_ident_fp') AS fp,
            EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'item_ident') AS has_table,
            EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'change_log') AS has_log",
        &[],
    )?;
    let row = rows.first();
    Ok(SyncState {
        seq: row
            .and_then(|r| r.get_str("seq"))
            .and_then(|s| s.parse::<i64>().ok()),
        fingerprint: row.and_then(|r| r.get_str("fp")).map(str::to_owned),
        has_table: row.and_then(|r| r.get_i64("has_table")) == Some(1),
        has_log: row.and_then(|r| r.get_i64("has_log")) == Some(1),
    })
}

fn max_log_seq(db: &dyn SqlBackend) -> CoreResult<i64> {
    let rows = db.query_rows("SELECT coalesce(max(seq), 0) AS n FROM change_log", &[])?;
    Ok(rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0))
}

/// Cheap signature of the item set that catches writes which bypass `change_log` (`nolog`
/// imports, dropped triggers): the top-level row count, plus the newest `date_modified` when there
/// is no change log to lean on.
fn fingerprint(db: &dyn SqlBackend, has_log: bool) -> CoreResult<String> {
    // Counting `parent_key IS NULL` is answered from the `items_parent` index alone.
    let rows = db.query_rows(
        "SELECT count(*) AS n FROM items WHERE parent_key IS NULL",
        &[],
    )?;
    let n = rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0);
    if has_log {
        return Ok(n.to_string());
    }
    // `date_modified` has no index: this scan only runs for databases without a change log.
    let rows = db.query_rows(
        "SELECT coalesce(max(date_modified), '') AS m FROM items WHERE parent_key IS NULL",
        &[],
    )?;
    let m = rows.first().and_then(|r| r.get_str("m")).unwrap_or("");
    Ok(format!("{n}|{m}"))
}

fn store_state(db: &dyn SqlBackend, seq: i64, fp: &str) -> CoreResult<()> {
    for (name, value) in [
        (META_SEQ, seq.to_string()),
        (META_FINGERPRINT, fp.to_owned()),
    ] {
        db.execute(
            "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            &[SqlValue::Text(name.to_owned()), SqlValue::Text(value)],
        )?;
    }
    Ok(())
}

/// Run `f` in a savepoint so the work nests inside a caller's transaction and rolls back alone.
fn in_savepoint<T>(db: &dyn SqlBackend, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
    db.execute_batch("SAVEPOINT item_ident_sync")?;
    match f() {
        Ok(v) => {
            db.execute_batch("RELEASE item_ident_sync")?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK TO item_ident_sync; RELEASE item_ident_sync");
            Err(e)
        }
    }
}

fn index_row(db: &dyn SqlBackend, row: &SqlRow) -> CoreResult<()> {
    let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data")) else {
        return Ok(());
    };
    let Ok(data) = serde_json::from_str::<Map<String, Value>>(raw) else {
        return Ok(());
    };
    let library_id = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
    for (kind, value) in item_ident_rows(&data) {
        db.execute(
            "INSERT OR IGNORE INTO item_ident(library_id, kind, value, item_key) VALUES (?, ?, ?, ?)",
            &[
                SqlValue::Integer(library_id),
                SqlValue::Text(kind.to_owned()),
                SqlValue::Text(value),
                SqlValue::Text(key.to_owned()),
            ],
        )?;
    }
    Ok(())
}

fn rebuild_all(db: &dyn SqlBackend, seq: i64, fp: &str) -> CoreResult<()> {
    in_savepoint(db, || {
        ensure_item_ident_schema(db)?;
        db.execute("DELETE FROM item_ident", &[])?;
        let mut after = String::new();
        loop {
            let rows = db.query_rows(
                "SELECT key, library_id, data FROM items
                 WHERE parent_key IS NULL AND deleted = 0 AND key > ?
                 ORDER BY key LIMIT ?",
                &[
                    SqlValue::Text(after.clone()),
                    SqlValue::Integer(BACKFILL_PAGE),
                ],
            )?;
            for row in &rows {
                index_row(db, row)?;
            }
            match rows.last().and_then(|r| r.get_str("key")) {
                Some(last) => last.clone_into(&mut after),
                None => break,
            }
        }
        store_state(db, seq, fp)
    })
}

/// Re-index the items named by `change_log` entries after `stored`. Returns `false` when the log
/// has a gap (it was pruned), in which case the caller must rebuild.
fn catch_up(db: &dyn SqlBackend, stored: i64, max_seq: i64, fp: &str) -> CoreResult<bool> {
    let counted = db.query_rows(
        "SELECT count(*) AS n FROM change_log WHERE seq > ?",
        &[SqlValue::Integer(stored)],
    )?;
    let n = counted.first().and_then(|r| r.get_i64("n")).unwrap_or(0);
    if n != max_seq - stored {
        return Ok(false);
    }
    let keys: Vec<String> = db
        .query_rows(
            "SELECT DISTINCT key FROM change_log WHERE seq > ? AND object = 'item'",
            &[SqlValue::Integer(stored)],
        )?
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    in_savepoint(db, || {
        for key in &keys {
            db.execute(
                "DELETE FROM item_ident WHERE item_key = ?",
                &[SqlValue::Text(key.clone())],
            )?;
            let rows = db.query_rows(
                "SELECT key, library_id, data FROM items
                 WHERE key = ? AND parent_key IS NULL AND deleted = 0",
                &[SqlValue::Text(key.clone())],
            )?;
            for row in &rows {
                index_row(db, row)?;
            }
        }
        store_state(db, max_seq, fp)
    })?;
    Ok(true)
}

/// Bring `item_ident` up to date with `items`. Cheap when nothing changed; see the module docs.
///
/// Errors when the database cannot be written (read-only connection) while the index is stale.
pub fn sync_item_ident(db: &dyn SqlBackend) -> CoreResult<()> {
    let state = read_state(db)?;
    let max_seq = if state.has_log { max_log_seq(db)? } else { 0 };
    let fp = fingerprint(db, state.has_log)?;

    let stored = match (&state.seq, &state.fingerprint) {
        (Some(seq), Some(stored_fp)) if state.has_table => Some((*seq, stored_fp.as_str())),
        _ => None,
    };
    match stored {
        Some((seq, stored_fp)) if seq == max_seq && stored_fp == fp => Ok(()),
        Some((seq, _)) if state.has_log && max_seq > seq => {
            if catch_up(db, seq, max_seq, &fp)? {
                Ok(())
            } else {
                rebuild_all(db, max_seq, &fp)
            }
        }
        _ => rebuild_all(db, max_seq, &fp),
    }
}

/// Record the current log position and item fingerprint of `db` as "indexed". Used on a freshly
/// copied snapshot whose `item_ident` rows were copied from an already-synced library.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn record_item_ident_state(db: &dyn SqlBackend) -> CoreResult<()> {
    let has_log = db
        .query_rows(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'change_log') AS n",
            &[],
        )?
        .first()
        .and_then(|r| r.get_i64("n"))
        == Some(1);
    let seq = if has_log { max_log_seq(db)? } else { 0 };
    let fp = fingerprint(db, has_log)?;
    store_state(db, seq, &fp)
}

/// Keys of non-trashed top-level items of `library_id` indexed under any of the `(kind, value)`
/// pairs, oldest row first. Call [`sync_item_ident`] first.
pub fn candidate_item_keys(
    db: &dyn SqlBackend,
    library_id: i64,
    pairs: &[(&str, &str)],
) -> CoreResult<Vec<String>> {
    let mut found: Vec<(i64, String)> = Vec::new();
    for (kind, value) in pairs {
        let rows = db.query_rows(
            "SELECT i.key AS key, i.rowid AS rid
             FROM item_ident n JOIN items i ON i.key = n.item_key
             WHERE n.library_id = ? AND n.kind = ? AND n.value = ?
               AND i.library_id = ? AND i.parent_key IS NULL AND i.deleted = 0",
            &[
                SqlValue::Integer(library_id),
                SqlValue::Text((*kind).to_owned()),
                SqlValue::Text((*value).to_owned()),
                SqlValue::Integer(library_id),
            ],
        )?;
        for row in &rows {
            if let (Some(key), Some(rid)) = (row.get_str("key"), row.get_i64("rid")) {
                found.push((rid, key.to_owned()));
            }
        }
    }
    found.sort_unstable();
    found.dedup_by(|a, b| a.1 == b.1);
    Ok(found.into_iter().map(|(_, key)| key).collect())
}
