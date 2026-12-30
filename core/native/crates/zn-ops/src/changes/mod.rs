//! Change log (`core/src/changes/log.ts`) and atomic batch execution (`core/src/changes/batch.ts`).
//! Operates purely over `SqlBackend` (+ optional `FsBackend` for `erase-items`),
//! compiling cleanly for both native and `wasm32-unknown-unknown`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::duplicates::{assert_item_shape, patch_item_in_tx};
use zn_base::error::{CoreError, CoreResult};
use crate::maintenance::{
    EraseStorageConfig, PendingEraseFiles, USER_LIBRARY, assert_item_writable, assert_writable,
    change_related_in_tx, default_now_iso, derive_columns, erase_items_in_tx,
    finalize_erase_files, generate_key, index_item, library_of_collection, library_of_item,
};
use zn_base::schema::{canonical_field, has_item_type};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

const KEEP_LOG_ROWS: i64 = 100_000;
const PRUNE_LOG_AT: i64 = 200_000;

// -----------------------------------------------------------------------------
// Change log (`core/src/changes/log.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRow {
    pub seq: i64,
    pub at: String,
    pub object: String,
    pub kind: String,
    pub key: String,
    pub library: Option<i64>,
    pub origin: String,
    pub silent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePage {
    pub head: i64,
    pub cursor: i64,
    pub reset: bool,
    pub changes: Vec<ChangeRow>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ChangeCtxOptions<'a> {
    pub origin: Option<&'a str>,
    pub silent: bool,
    pub nolog: bool,
}

/// Returns the newest `seq` in `change_log` (0 for an empty log).
pub fn latest_seq(db: &dyn SqlBackend) -> CoreResult<i64> {
    let rows = db.query_rows(
        "SELECT seq FROM sqlite_sequence WHERE name = 'change_log'",
        &[],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("seq")).unwrap_or(0))
}

/// Alias matching `changeHead` in `core/src/changes/log.ts`.
pub fn change_head(db: &dyn SqlBackend) -> CoreResult<i64> {
    latest_seq(db)
}

/// Keeps the log bounded: past `PRUNE_AT` rows the oldest are dropped.
pub fn prune_change_log(db: &dyn SqlBackend) -> CoreResult<()> {
    let head = latest_seq(db)?;
    let rows = db.query_rows("SELECT min(seq) AS m FROM change_log", &[])?;
    let min = rows.first().and_then(|r| r.get_i64("m"));
    if let Some(m) = min
        && head - m > PRUNE_LOG_AT
    {
        db.execute(
            "DELETE FROM change_log WHERE seq <= ?",
            &[SqlValue::Integer(head - KEEP_LOG_ROWS)],
        )?;
    }
    Ok(())
}

/// Reads change log entries with `seq > since`, matching `changesSince` in `core/src/changes/log.ts`.
pub fn read_changes_since(
    db: &dyn SqlBackend,
    since: i64,
    limit: Option<usize>,
    library: Option<i64>,
) -> CoreResult<ChangePage> {
    let head = latest_seq(db)?;
    let limit = match limit {
        Some(l) if l > 0 => l.clamp(1, 5000),
        _ => 1000,
    };
    if since > head {
        return Ok(ChangePage {
            head,
            cursor: head,
            reset: true,
            changes: Vec::new(),
        });
    }
    let min_rows = db.query_rows("SELECT min(seq) AS m FROM change_log", &[])?;
    let min = min_rows.first().and_then(|r| r.get_i64("m"));
    let reset = min.is_some_and(|m| since > 0 && since < m - 1);

    let rows = match library {
        None => db.query_rows(
            "SELECT * FROM change_log WHERE seq > ? ORDER BY seq LIMIT ?",
            &[SqlValue::Integer(since), SqlValue::Integer(limit as i64)],
        )?,
        Some(lib) => db.query_rows(
            "SELECT * FROM change_log WHERE seq > ? AND (library_id = ? OR library_id IS NULL) ORDER BY seq LIMIT ?",
            &[
                SqlValue::Integer(since),
                SqlValue::Integer(lib),
                SqlValue::Integer(limit as i64),
            ],
        )?,
    };

    let changes: Vec<ChangeRow> = rows
        .into_iter()
        .map(|r| ChangeRow {
            seq: r.get_i64("seq").unwrap_or(0),
            at: r.get_str("at").unwrap_or("").to_owned(),
            object: r.get_str("object").unwrap_or("").to_owned(),
            kind: r.get_str("kind").unwrap_or("").to_owned(),
            key: r.get_str("key").unwrap_or("").to_owned(),
            library: r.get_i64("library_id"),
            origin: r.get_str("origin").unwrap_or("unknown").to_owned(),
            silent: r.get_i64("silent").unwrap_or(0) != 0,
        })
        .collect();

    let cursor = if changes.len() == limit {
        changes.last().map(|c| c.seq).unwrap_or(head)
    } else {
        head
    };

    Ok(ChangePage {
        head,
        cursor,
        reset,
        changes,
    })
}

fn is_valid_origin(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b':' | b'@' | b'.' | b'_' | b'+' | b'-')
        })
}

fn sanitize_origin(origin: Option<&str>) -> &str {
    match origin {
        Some(o) if is_valid_origin(o) => o,
        _ => "unknown",
    }
}

fn with_change_ctx_err<T, E>(
    db: &dyn SqlBackend,
    opts: ChangeCtxOptions<'_>,
    f: impl FnOnce() -> Result<T, E>,
) -> Result<T, E>
where
    E: From<CoreError>,
{
    let origin = sanitize_origin(opts.origin);
    db.begin_transaction()?;

    let setup = (|| -> CoreResult<()> {
        db.execute(
            "INSERT OR REPLACE INTO change_ctx(name, value) VALUES('origin', ?)",
            &[SqlValue::Text(origin.to_owned())],
        )?;
        if opts.silent {
            db.execute(
                "INSERT OR REPLACE INTO change_ctx(name, value) VALUES('silent', '1')",
                &[],
            )?;
        }
        if opts.nolog {
            db.execute(
                "INSERT OR REPLACE INTO change_ctx(name, value) VALUES('nolog', '1')",
                &[],
            )?;
        }
        Ok(())
    })();

    if let Err(e) = setup {
        let _ = db.rollback();
        return Err(e.into());
    }

    let res = f();
    let _ = db.execute(
        "DELETE FROM change_ctx WHERE name IN ('origin', 'silent', 'nolog')",
        &[],
    );

    match res {
        Ok(val) => {
            if let Err(e) = db.commit() {
                let _ = db.rollback();
                return Err(e.into());
            }
            Ok(val)
        }
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

/// Runs `f` inside one immediate write transaction where `change_ctx` sets `origin`, `silent`, and/or `nolog`.
pub fn with_change_ctx<T>(
    db: &dyn SqlBackend,
    opts: ChangeCtxOptions<'_>,
    f: impl FnOnce() -> CoreResult<T>,
) -> CoreResult<T> {
    with_change_ctx_err(db, opts, f)
}

/// Convenience helper matching `withOrigin` in `core/src/changes/log.ts`.
pub fn with_origin<T>(
    db: &dyn SqlBackend,
    origin: Option<&str>,
    silent: bool,
    f: impl FnOnce() -> CoreResult<T>,
) -> CoreResult<T> {
    with_change_ctx(
        db,
        ChangeCtxOptions {
            origin,
            silent,
            nolog: false,
        },
        f,
    )
}

/// Runs `f` in a transaction with `change_ctx.nolog = '1'` so triggers do not append to `change_log`.
pub fn with_nolog<T>(db: &dyn SqlBackend, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
    with_change_ctx(
        db,
        ChangeCtxOptions {
            origin: None,
            silent: false,
            nolog: true,
        },
        f,
    )
}

// -----------------------------------------------------------------------------
// Batch engine (`core/src/changes/batch.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct BatchError {
    pub status: u16,
    pub message: String,
    pub index: Option<usize>,
}

impl From<CoreError> for BatchError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::Http {
                status, message, ..
            } => Self {
                status,
                message,
                index: None,
            },
            other => Self {
                status: 500,
                message: other.to_string(),
                index: None,
            },
        }
    }
}

impl BatchError {
    fn with_index(mut self, idx: usize) -> Self {
        if self.index.is_none() {
            self.index = Some(idx);
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchChange {
    pub tag: String,
    #[serde(default)]
    pub val: Value,
}

#[derive(Debug, Clone, Default)]
pub struct BatchOptions {
    pub origin: Option<String>,
    pub skip_notify: bool,
    pub own_storage_dir: Option<String>,
    pub storage_cfg: Option<EraseStorageConfig>,
    pub now_iso: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchResult {
    pub created: Vec<String>,
    pub changed: usize,
}

fn is_valid_key(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn as_string_vec(v: &Value, what: &str) -> CoreResult<Vec<String>> {
    let Some(arr) = v.as_array() else {
        return Err(CoreError::http(400, format!("{what} must be an array of strings")));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(CoreError::http(400, format!("{what} must be an array of strings")));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn item_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    Ok(!db
        .query_rows("SELECT 1 FROM items WHERE key = ?", &[SqlValue::Text(key.to_owned())])?
        .is_empty())
}

fn collection_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    Ok(!db
        .query_rows(
            "SELECT 1 FROM collections WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?
        .is_empty())
}

fn in_trash(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Err(CoreError::http(404, format!("item not found: {key}")));
    };
    Ok(r.get_i64("deleted").unwrap_or(0) == 1)
}

fn tags_of(db: &dyn SqlBackend, key: &str) -> CoreResult<Vec<(String, i64)>> {
    let rows = db.query_rows(
        "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| Some((r.get_str("tag")?.to_owned(), r.get_i64("type").unwrap_or(0))))
        .collect())
}

fn sync_data_collections_in_tx(db: &dyn SqlBackend, item_key: &str, now: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let keys: Vec<Value> = rows
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(|s| Value::String(s.to_owned())))
        .collect();
    let json_arr = serde_json::to_string(&Value::Array(keys))?;
    db.execute(
        "UPDATE items SET data = json_set(data, '$.collections', json(?), '$.dateModified', ?), date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(json_arr),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(item_key.to_owned()),
        ],
    )?;
    Ok(())
}

fn create_item_in_tx(
    db: &dyn SqlBackend,
    input_val: &Value,
    library_id: Option<i64>,
    explicit_key: Option<&str>,
    now: &str,
) -> CoreResult<String> {
    let Some(input) = input_val.as_object() else {
        return Err(CoreError::http(400, "data must be an object"));
    };
    assert_item_shape(input)?;
    let Some(item_type) = input.get("itemType").and_then(Value::as_str).filter(|s| !s.is_empty())
    else {
        return Err(CoreError::http(400, "data.itemType is required"));
    };
    if !has_item_type(item_type) {
        return Err(CoreError::http(400, format!("unknown itemType: {item_type}")));
    }

    let parent: Option<&str> = match input.get("parentItem") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(CoreError::http(400, "parentItem must be a string")),
    };
    if let Some(p_key) = parent {
        let p_rows = db.query_rows(
            "SELECT parent_key FROM items WHERE key = ?",
            &[SqlValue::Text(p_key.to_owned())],
        )?;
        let Some(p_row) = p_rows.first() else {
            return Err(CoreError::http(404, "parent item not found"));
        };
        if p_row.get_str("parent_key").is_some() {
            return Err(CoreError::http(400, "parent item must be a top-level item"));
        }
        if item_type != "note" && item_type != "attachment" {
            return Err(CoreError::http(
                400,
                "only notes and attachments can have a parent",
            ));
        }
    }

    let collections: Vec<String> = if parent.is_some() {
        Vec::new()
    } else if let Some(colls_val) = input.get("collections") {
        let arr = as_string_vec(colls_val, "collections")?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for c in arr {
            if seen.insert(c.clone()) {
                out.push(c);
            }
        }
        out
    } else {
        Vec::new()
    };

    for c in &collections {
        if !collection_exists(db, c)? {
            return Err(CoreError::http(404, format!("collection not found: {c}")));
        }
    }

    let lib = if let Some(p_key) = parent {
        let p_lib = library_of_item(db, p_key)?.unwrap_or(USER_LIBRARY);
        if let Some(req_lib) = library_id
            && req_lib != p_lib
        {
            return Err(CoreError::http(400, "the parent item is in another library"));
        }
        p_lib
    } else if let Some(req_lib) = library_id {
        req_lib
    } else if let Some(first_coll) = collections.first() {
        library_of_collection(db, first_coll)?.unwrap_or(USER_LIBRARY)
    } else {
        USER_LIBRARY
    };

    for c in &collections {
        if library_of_collection(db, c)? != Some(lib) {
            return Err(CoreError::http(
                400,
                format!("collection {c} is in another library than the item"),
            ));
        }
    }
    assert_writable(db, lib)?;

    let mut tags: Vec<(String, i64)> = Vec::new();
    let mut tag_seen = HashSet::new();
    if let Some(tags_val) = input.get("tags") {
        let Some(arr) = tags_val.as_array() else {
            return Err(CoreError::http(400, "tags must be an array"));
        };
        for t in arr {
            let (raw_tag, tag_type) = match t {
                Value::String(s) => (s.as_str(), 0i64),
                Value::Object(o) => (
                    o.get("tag").and_then(Value::as_str).unwrap_or(""),
                    o.get("type").and_then(Value::as_i64).unwrap_or(0),
                ),
                _ => continue,
            };
            let tag = raw_tag.trim();
            if tag.is_empty() || !tag_seen.insert(tag.to_owned()) {
                continue;
            }
            tags.push((tag.to_owned(), tag_type));
        }
    }

    let key = if let Some(ek) = explicit_key {
        if !is_valid_key(ek) {
            return Err(CoreError::http(400, "key must be 8 letters or digits"));
        }
        if item_exists(db, ek)? {
            return Err(CoreError::http(409, format!("item key already used: {ek}")));
        }
        ek.to_owned()
    } else {
        let mut k = generate_key();
        while item_exists(db, &k)? {
            k = generate_key();
        }
        k
    };

    let mut data = Map::new();
    data.insert("key".to_owned(), Value::String(key.clone()));
    for (k, v) in input {
        if matches!(
            k.as_str(),
            "key" | "dateAdded" | "dateModified" | "deleted" | "version" | "tags" | "collections" | "parentItem"
        ) {
            continue;
        }
        data.insert(k.clone(), v.clone());
    }
    data.insert("itemType".to_owned(), Value::String(item_type.to_owned()));
    data.insert("dateAdded".to_owned(), Value::String(now.to_owned()));
    data.insert("dateModified".to_owned(), Value::String(now.to_owned()));
    if let Some(p_key) = parent {
        data.insert("parentItem".to_owned(), Value::String(p_key.to_owned()));
    }
    let tags_json: Vec<Value> = tags
        .iter()
        .map(|(t, tp)| {
            let mut o = Map::new();
            o.insert("tag".to_owned(), Value::String(t.clone()));
            if *tp != 0 {
                o.insert("type".to_owned(), Value::Number((*tp).into()));
            }
            Value::Object(o)
        })
        .collect();
    data.insert("tags".to_owned(), Value::Array(tags_json));
    data.insert(
        "collections".to_owned(),
        Value::Array(collections.iter().cloned().map(Value::String).collect()),
    );
    if !data.get("relations").is_some_and(Value::is_object) {
        data.insert("relations".to_owned(), Value::Object(Map::new()));
    }
    if item_type == "attachment"
        && data
            .get("linkMode")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        data.insert("linkMode".to_owned(), Value::String("linked_url".to_owned()));
    }

    let cols = derive_columns(&data);
    let data_json = serde_json::to_string(&Value::Object(data.clone()))?;

    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(item_type.to_owned()),
            parent
                .map(|s| SqlValue::Text(s.to_owned()))
                .unwrap_or(SqlValue::Null),
            SqlValue::Text(cols.title),
            SqlValue::Text(cols.creators_summary),
            cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(data_json),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(now.to_owned()),
            SqlValue::Integer(lib),
        ],
    )?;

    for (t, tp) in &tags {
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(t.clone()),
                SqlValue::Integer(*tp),
            ],
        )?;
    }
    for c in &collections {
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
            &[SqlValue::Text(c.clone()), SqlValue::Text(key.clone())],
        )?;
    }
    if item_type == "attachment" {
        let link_mode = data
            .get("linkMode")
            .and_then(Value::as_str)
            .unwrap_or("linked_url")
            .to_owned();
        let ct = data
            .get("contentType")
            .and_then(Value::as_str)
            .map(|s| SqlValue::Text(s.to_owned()))
            .unwrap_or(SqlValue::Null);
        let url = data
            .get("url")
            .and_then(Value::as_str)
            .map(|s| SqlValue::Text(s.to_owned()))
            .unwrap_or(SqlValue::Null);
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, NULL, ?)",
            &[SqlValue::Text(key.clone()), SqlValue::Text(link_mode), ct, url],
        )?;
    }

    Ok(key)
}

/// Set when an item was added, to the second, as Zotero stores it.
fn set_date_added_in_tx(db: &dyn SqlBackend, key: &str, added: &Value, now: &str) -> CoreResult<()> {
    let bad = || CoreError::http(400, format!("dateAdded must be a date and time like 2026-01-31T12:00:00Z, not {added}"));
    let raw = added.as_str().ok_or_else(bad)?;
    // A plugin may send a whole item back: its own date stays as it is.
    let same = db.query_rows("SELECT 1 FROM items WHERE key = ?1 AND date_added = ?2", &[
        SqlValue::Text(key.to_owned()),
        SqlValue::Text(raw.to_owned()),
    ])?;
    if !same.is_empty() {
        return Ok(());
    }
    // SQLite takes a time without a time zone for UTC, 30 February for 2 March, and 24:30 for a time: none is accepted here.
    let has_zone = |s: &str| s.ends_with('Z') || matches!(s.as_bytes()[s.len() - 6], b'+' | b'-');
    let text = Some(raw).filter(|s| s.is_ascii() && s.len() >= 20 && has_zone(s)).ok_or_else(bad)?;
    let local = &text[..19];
    let rows = db.query_rows(
        "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', ?1) AS at,
                strftime('%Y-%m-%dT%H:%M:%SZ', ?3, '+1 day') AS latest
         WHERE strftime('%Y-%m-%dT%H:%M:%S', ?2) = ?2",
        &[
            SqlValue::Text(text.to_owned()),
            SqlValue::Text(local.to_owned()),
            SqlValue::Text(now.to_owned()),
        ],
    )?;
    let row = rows.first().ok_or_else(bad)?;
    let at = row.get_str("at").ok_or_else(bad)?;
    if let Some(latest) = row.get_str("latest")
        && at > latest
    {
        return Err(CoreError::http(
            400,
            format!("dateAdded cannot be in the future: {at}"),
        ));
    }
    db.execute(
        "UPDATE items SET date_added = ?1, data = json_set(data, '$.dateAdded', ?1) WHERE key = ?2",
        &[SqlValue::Text(at.to_owned()), SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

fn add_items_to_collection_in_tx(
    db: &dyn SqlBackend,
    collection_key: &str,
    item_keys: &[String],
    now: &str,
) -> CoreResult<()> {
    if !collection_exists(db, collection_key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, collection_key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;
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
        sync_data_collections_in_tx(db, k, now)?;
    }
    Ok(())
}

fn remove_items_from_collection_in_tx(
    db: &dyn SqlBackend,
    collection_key: &str,
    item_keys: &[String],
    now: &str,
) -> CoreResult<()> {
    if !collection_exists(db, collection_key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, collection_key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;
    for k in item_keys {
        db.execute(
            "DELETE FROM collection_items WHERE collection_key = ? AND item_key = ?",
            &[SqlValue::Text(collection_key.to_owned()), SqlValue::Text(k.clone())],
        )?;
        if item_exists(db, k)? {
            sync_data_collections_in_tx(db, k, now)?;
        }
    }
    Ok(())
}

fn collection_descendants(db: &dyn SqlBackend, key: &str) -> CoreResult<Vec<String>> {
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

fn create_collection_in_tx(
    db: &dyn SqlBackend,
    name: &str,
    parent_key: Option<&str>,
    library_id: Option<i64>,
    explicit_key: Option<&str>,
) -> CoreResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CoreError::http(400, "name is required"));
    }
    let parent = parent_key.filter(|s| !s.is_empty());
    if let Some(pk) = parent
        && !collection_exists(db, pk)?
    {
        return Err(CoreError::http(404, "parent collection not found"));
    }
    let lib = if let Some(pk) = parent {
        let p_lib = library_of_collection(db, pk)?.unwrap_or(USER_LIBRARY);
        if let Some(req_lib) = library_id
            && req_lib != p_lib
        {
            return Err(CoreError::http(
                400,
                "the parent collection is in another library",
            ));
        }
        p_lib
    } else {
        library_id.unwrap_or(USER_LIBRARY)
    };
    assert_writable(db, lib)?;

    let key = if let Some(ek) = explicit_key {
        if !is_valid_key(ek) {
            return Err(CoreError::http(400, "key must be 8 letters or digits"));
        }
        if collection_exists(db, ek)? {
            return Err(CoreError::http(
                409,
                format!("collection key already used: {ek}"),
            ));
        }
        ek.to_owned()
    } else {
        let mut k = generate_key();
        while collection_exists(db, &k)? {
            k = generate_key();
        }
        k
    };

    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(name.to_owned()),
            parent
                .map(|s| SqlValue::Text(s.to_owned()))
                .unwrap_or(SqlValue::Null),
            SqlValue::Integer(lib),
        ],
    )?;
    Ok(key)
}

fn update_collection_in_tx(
    db: &dyn SqlBackend,
    key: &str,
    name: Option<&str>,
    parent_key_patch: Option<Option<&str>>,
) -> CoreResult<()> {
    if !collection_exists(db, key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;

    if let Some(raw_name) = name {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::http(400, "name must not be empty"));
        }
        db.execute(
            "UPDATE collections SET name = ? WHERE key = ?",
            &[SqlValue::Text(trimmed.to_owned()), SqlValue::Text(key.to_owned())],
        )?;
    }
    if let Some(parent_opt) = parent_key_patch {
        let parent = parent_opt.filter(|s| !s.is_empty());
        if let Some(pk) = parent {
            if !collection_exists(db, pk)? {
                return Err(CoreError::http(404, "parent collection not found"));
            }
            if library_of_collection(db, pk)? != Some(lib) {
                return Err(CoreError::http(
                    400,
                    "a collection cannot move to another library",
                ));
            }
            if collection_descendants(db, key)?.iter().any(|d| d == pk) {
                return Err(CoreError::http(
                    400,
                    "cannot move a collection into itself",
                ));
            }
        }
        db.execute(
            "UPDATE collections SET parent_key = ? WHERE key = ?",
            &[
                parent
                    .map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(key.to_owned()),
            ],
        )?;
    }
    Ok(())
}

fn delete_collection_in_tx(db: &dyn SqlBackend, key: &str, now: &str) -> CoreResult<()> {
    if !collection_exists(db, key)? {
        return Err(CoreError::http(404, "collection not found"));
    }
    let lib = library_of_collection(db, key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;

    let keys = collection_descendants(db, key)?;
    let mut item_keys = Vec::new();
    let mut seen = HashSet::new();
    for ck in &keys {
        for r in db.query_rows(
            "SELECT item_key FROM collection_items WHERE collection_key = ?",
            &[SqlValue::Text(ck.clone())],
        )? {
            if let Some(ik) = r.get_str("item_key")
                && seen.insert(ik.to_owned())
            {
                item_keys.push(ik.to_owned());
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
        sync_data_collections_in_tx(db, ik, now)?;
    }
    Ok(())
}

// ---- Saved search validation (mirrors `core/src/searches/{compile,store}.ts`) ----

const SEARCH_OPERATORS: &[&str] = &[
    "is",
    "isNot",
    "contains",
    "doesNotContain",
    "beginsWith",
    "isBefore",
    "isAfter",
    "isInTheLast",
];

#[derive(Clone, Copy)]
enum SearchFieldKind {
    Text,
    Creator,
    Year,
    Date,
    Datetime,
    ItemType,
    Tag,
    Collection,
    Note,
    FileType,
    Fulltext,
    Any,
}

fn resolve_search_field(name: &str) -> CoreResult<(SearchFieldKind, String)> {
    let n = name.trim();
    if n.is_empty() {
        return Err(CoreError::http(400, "field is required"));
    }
    match n.to_ascii_lowercase().as_str() {
        "title" => return Ok((SearchFieldKind::Text, "title".to_owned())),
        "creator" => return Ok((SearchFieldKind::Creator, "creator".to_owned())),
        "year" => return Ok((SearchFieldKind::Year, "year".to_owned())),
        "date" => return Ok((SearchFieldKind::Date, "date".to_owned())),
        "dateadded" => return Ok((SearchFieldKind::Datetime, "dateAdded".to_owned())),
        "datemodified" => return Ok((SearchFieldKind::Datetime, "dateModified".to_owned())),
        "itemtype" => return Ok((SearchFieldKind::ItemType, "itemType".to_owned())),
        "tag" => return Ok((SearchFieldKind::Tag, "tag".to_owned())),
        "collection" => return Ok((SearchFieldKind::Collection, "collection".to_owned())),
        "note" => return Ok((SearchFieldKind::Note, "note".to_owned())),
        "attachmentfiletype" => {
            return Ok((SearchFieldKind::FileType, "attachmentFileType".to_owned()));
        }
        "fulltextcontent" => return Ok((SearchFieldKind::Fulltext, "fulltextContent".to_owned())),
        "anyfield" => return Ok((SearchFieldKind::Any, "anyField".to_owned())),
        _ => {}
    }
    let Some(field) = canonical_field(n) else {
        return Err(CoreError::http(400, format!("unknown search field: {n}")));
    };
    let fb = field.as_bytes();
    if fb.is_empty() || !fb[0].is_ascii_alphabetic() || !fb.iter().all(u8::is_ascii_alphanumeric) {
        return Err(CoreError::http(400, format!("unknown search field: {n}")));
    }
    let kind = if field.ends_with("Date")
        || matches!(
            field,
            "accessDate" | "dateDecided" | "dateEnacted" | "filingDate" | "issueDate" | "priorityDate"
        ) {
        SearchFieldKind::Date
    } else {
        SearchFieldKind::Text
    };
    Ok((kind, field.to_owned()))
}

fn operator_allowed(kind: SearchFieldKind, op: &str) -> bool {
    let text = ["is", "isNot", "contains", "doesNotContain", "beginsWith"];
    let date = ["is", "isNot", "isBefore", "isAfter", "isInTheLast"];
    let text_on_date = ["contains", "doesNotContain", "beginsWith"];
    match kind {
        SearchFieldKind::Text
        | SearchFieldKind::Creator
        | SearchFieldKind::Tag
        | SearchFieldKind::Any => text.contains(&op),
        SearchFieldKind::Year => {
            ["is", "isNot", "isBefore", "isAfter", "contains", "beginsWith"].contains(&op)
        }
        SearchFieldKind::Date | SearchFieldKind::Datetime => {
            date.contains(&op) || text_on_date.contains(&op)
        }
        SearchFieldKind::ItemType => ["is", "isNot", "contains", "doesNotContain"].contains(&op),
        SearchFieldKind::Collection | SearchFieldKind::FileType => ["is", "isNot"].contains(&op),
        SearchFieldKind::Note | SearchFieldKind::Fulltext => {
            ["contains", "doesNotContain"].contains(&op)
        }
    }
}

fn validate_date_like(v: &str) -> CoreResult<()> {
    let s = v.trim();
    let b = s.as_bytes();
    if b.len() >= 4 && b[..4].iter().all(u8::is_ascii_digit) {
        return Ok(());
    }
    // Check if there is a 4-digit year token (e.g. "May 2020", "1 May 2020", "May 1, 2020")
    if s.split(|c: char| c.is_whitespace() || c == ',' || c == '.')
        .any(|tok| tok.len() == 4 && tok.bytes().all(|x| x.is_ascii_digit()))
    {
        return Ok(());
    }
    Err(CoreError::http(400, format!("invalid date: {v}")))
}

fn validate_in_the_last(v: &str) -> CoreResult<()> {
    let parts: Vec<&str> = v.split_whitespace().collect();
    if parts.len() == 2
        && (1..=4).contains(&parts[0].len())
        && parts[0].bytes().all(|b| b.is_ascii_digit())
    {
        let unit = parts[1].to_ascii_lowercase();
        let unit = unit.strip_suffix('s').unwrap_or(&unit);
        if matches!(unit, "day" | "week" | "month" | "year") {
            return Ok(());
        }
    }
    Err(CoreError::http(
        400,
        format!("invalid period (expected e.g. \"3 months\"): {v}"),
    ))
}

fn validate_search_definition(conditions_in: &Value, options_in: &Value) -> CoreResult<(Value, Value)> {
    let conds_arr = match conditions_in {
        Value::Null => Vec::new(),
        Value::Array(a) => a.clone(),
        _ => return Err(CoreError::http(400, "conditions must be an array")),
    };
    if conds_arr.len() > 50 {
        return Err(CoreError::http(400, "at most 50 conditions"));
    }

    let mut clean_conds = Vec::new();
    for (idx, c) in conds_arr.iter().enumerate() {
        let Some(obj) = c.as_object() else {
            return Err(CoreError::http(
                400,
                format!("condition {} must be an object", idx + 1),
            ));
        };
        let Some(field) = obj
            .get("field")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return Err(CoreError::http(
                400,
                format!("condition {}: field is required", idx + 1),
            ));
        };
        let Some(operator) = obj.get("operator").and_then(Value::as_str) else {
            return Err(CoreError::http(
                400,
                format!("condition {}: invalid operator", idx + 1),
            ));
        };
        if !SEARCH_OPERATORS.contains(&operator) {
            return Err(CoreError::http(
                400,
                format!("condition {}: invalid operator {operator}", idx + 1),
            ));
        }
        let val_str = match obj.get("value") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_owned(),
            Some(Value::Number(n)) => n.to_string(),
            Some(_) => {
                return Err(CoreError::http(
                    400,
                    format!("condition {}: value must be a string", idx + 1),
                ));
            }
        };
        if val_str.chars().count() > 500 {
            return Err(CoreError::http(
                400,
                format!("condition {}: value too long", idx + 1),
            ));
        }
        let (kind, canon_field) = resolve_search_field(field)?;
        if !operator_allowed(kind, operator) {
            return Err(CoreError::http(
                400,
                format!(
                    "condition {}: operator {operator} is not valid for {canon_field}",
                    idx + 1
                ),
            ));
        }
        if !val_str.is_empty() {
            match kind {
                SearchFieldKind::Year if !matches!(operator, "contains" | "beginsWith") => {
                    let s = val_str.strip_prefix('-').unwrap_or(&val_str);
                    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(CoreError::http(
                            400,
                            format!("year must be a number: {val_str}"),
                        ));
                    }
                }
                SearchFieldKind::Date | SearchFieldKind::Datetime => {
                    if operator == "isInTheLast" {
                        validate_in_the_last(&val_str)?;
                    } else if !matches!(operator, "contains" | "doesNotContain" | "beginsWith") {
                        validate_date_like(&val_str)?;
                    }
                }
                SearchFieldKind::FileType => {
                    let lower = val_str.to_ascii_lowercase();
                    let known = matches!(
                        lower.as_str(),
                        "pdf" | "image" | "snapshot" | "audio" | "video" | "epub" | "document"
                    );
                    let mime = lower.split_once('/').is_some_and(|(a, b)| {
                        !a.is_empty()
                            && !b.is_empty()
                            && a.bytes().all(|x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'+' | b'-'))
                            && b.bytes().all(|x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'+' | b'*' | b'-'))
                    });
                    if !known && !mime {
                        return Err(CoreError::http(
                            400,
                            format!("unknown attachment file type: {val_str}"),
                        ));
                    }
                }
                _ => {}
            }
            let mut m = Map::new();
            m.insert("field".to_owned(), Value::String(canon_field));
            m.insert("operator".to_owned(), Value::String(operator.to_owned()));
            m.insert("value".to_owned(), Value::String(val_str));
            clean_conds.push(Value::Object(m));
        }
    }

    if clean_conds.is_empty() {
        return Err(CoreError::http(
            400,
            "at least one condition with a value is required",
        ));
    }

    let opts_obj = options_in.as_object();
    let match_mode = match opts_obj.and_then(|o| o.get("match")) {
        None | Some(Value::Null) => "all",
        Some(Value::String(s)) if s == "all" || s == "any" => s.as_str(),
        _ => return Err(CoreError::http(400, "options.match must be 'all' or 'any'")),
    };
    let bool_opt = |k: &str| -> bool {
        match opts_obj.and_then(|o| o.get(k)) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64() == Some(1),
            Some(Value::String(s)) => s == "true",
            _ => false,
        }
    };
    let mut clean_opts = Map::new();
    clean_opts.insert("match".to_owned(), Value::String(match_mode.to_owned()));
    clean_opts.insert(
        "includeParentsAndChildren".to_owned(),
        Value::Bool(bool_opt("includeParentsAndChildren")),
    );
    clean_opts.insert(
        "searchSubcollections".to_owned(),
        Value::Bool(bool_opt("searchSubcollections")),
    );
    clean_opts.insert(
        "topLevelOnly".to_owned(),
        Value::Bool(bool_opt("topLevelOnly")),
    );
    clean_opts.insert(
        "includeTrash".to_owned(),
        Value::Bool(bool_opt("includeTrash")),
    );

    Ok((Value::Array(clean_conds), Value::Object(clean_opts)))
}

fn clean_search_name(name: Option<&str>) -> CoreResult<String> {
    let trimmed = name.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Err(CoreError::http(400, "name is required"));
    }
    if trimmed.chars().count() > 200 {
        return Err(CoreError::http(400, "name too long"));
    }
    Ok(trimmed.to_owned())
}

fn saved_search_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    Ok(!db
        .query_rows(
            "SELECT 1 FROM saved_searches WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?
        .is_empty())
}

fn create_saved_search_in_tx(db: &dyn SqlBackend, v: &Value, now: &str) -> CoreResult<String> {
    let name = clean_search_name(v.get("name").and_then(Value::as_str))?;
    let conds_in = v.get("conditions").unwrap_or(&Value::Null);
    let opts_in = v.get("options").unwrap_or(&Value::Null);
    let (clean_conds, clean_opts) = validate_search_definition(conds_in, opts_in)?;

    let key = match v.get("key") {
        None | Some(Value::Null) => {
            let mut k = generate_key();
            while saved_search_exists(db, &k)? {
                k = generate_key();
            }
            k
        }
        Some(Value::String(ek)) => {
            if !is_valid_key(ek) {
                return Err(CoreError::http(400, "key must be 8 letters or digits"));
            }
            if saved_search_exists(db, ek)? {
                return Err(CoreError::http(
                    409,
                    format!("saved search key already used: {ek}"),
                ));
            }
            ek.clone()
        }
        Some(_) => return Err(CoreError::http(400, "key must be 8 letters or digits")),
    };

    db.execute(
        "INSERT INTO saved_searches(key, name, conditions, options, date_modified) VALUES(?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(name),
            SqlValue::Text(serde_json::to_string(&clean_conds)?),
            SqlValue::Text(serde_json::to_string(&clean_opts)?),
            SqlValue::Text(now.to_owned()),
        ],
    )?;
    Ok(key)
}

fn update_saved_search_in_tx(db: &dyn SqlBackend, v: &Value, now: &str) -> CoreResult<()> {
    let Some(key) = v.get("key").and_then(Value::as_str) else {
        return Err(CoreError::http(404, "saved search not found"));
    };
    let rows = db.query_rows(
        "SELECT name, conditions, options FROM saved_searches WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(cur) = rows.first() else {
        return Err(CoreError::http(404, "saved search not found"));
    };
    let name = if let Some(n) = v.get("name").filter(|x| !x.is_null()) {
        clean_search_name(n.as_str())?
    } else {
        cur.get_str("name").unwrap_or("").to_owned()
    };

    let conds_patch = v.get("conditions").filter(|x| !x.is_null());
    let opts_patch = v.get("options").filter(|x| !x.is_null());
    let (conds_json, opts_json) = if conds_patch.is_some() || opts_patch.is_some() {
        let cur_conds: Value =
            serde_json::from_str(cur.get_str("conditions").unwrap_or("[]")).unwrap_or(Value::Array(vec![]));
        let cur_opts: Value =
            serde_json::from_str(cur.get_str("options").unwrap_or("{}")).unwrap_or(Value::Object(Map::new()));
        let (cc, co) = validate_search_definition(
            conds_patch.unwrap_or(&cur_conds),
            opts_patch.unwrap_or(&cur_opts),
        )?;
        (serde_json::to_string(&cc)?, serde_json::to_string(&co)?)
    } else {
        (
            cur.get_str("conditions").unwrap_or("[]").to_owned(),
            cur.get_str("options").unwrap_or("{}").to_owned(),
        )
    };

    db.execute(
        "UPDATE saved_searches SET name = ?, conditions = ?, options = ?, date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(name),
            SqlValue::Text(conds_json),
            SqlValue::Text(opts_json),
            SqlValue::Text(now.to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(())
}

fn erase_saved_search_in_tx(db: &dyn SqlBackend, v: &Value) -> CoreResult<()> {
    let Some(key) = v.as_str() else {
        return Err(CoreError::http(400, "erase-saved-search takes a key"));
    };
    if !saved_search_exists(db, key)? {
        return Err(CoreError::http(404, "saved search not found"));
    }
    db.execute(
        "DELETE FROM saved_searches WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

/// Execute a batch of changes atomically in one transaction with `change_ctx` origin/silent tagging.
pub fn run_batch_with_fs(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    changes: &[BatchChange],
    opts: &BatchOptions,
) -> Result<BatchResult, BatchError> {
    let now = opts
        .now_iso
        .clone()
        .unwrap_or_else(default_now_iso);
    let ctx = ChangeCtxOptions {
        origin: opts.origin.as_deref(),
        silent: opts.skip_notify,
        nolog: false,
    };

    let (result, pending_erases) = with_change_ctx_err(db, ctx, || -> Result<(BatchResult, Vec<PendingEraseFiles>), BatchError> {
        let mut created = Vec::new();
        let mut changed = 0usize;
        let mut touched: Vec<String> = Vec::new();
        let mut touched_set: HashSet<String> = HashSet::new();
        let mut pending_erases = Vec::new();
        let mut mark_touched = |k: String| {
            if touched_set.insert(k.clone()) {
                touched.push(k);
            }
        };

        for (index, c) in changes.iter().enumerate() {
            let v = &c.val;
            let step: CoreResult<()> = (|| {
                match c.tag.as_str() {
                    "create-item" => {
                        let Some(data) = v.get("data").filter(|d| d.is_object()) else {
                            return Err(CoreError::http(400, "create-item needs data"));
                        };
                        let lib = v.get("library").and_then(Value::as_i64);
                        let key = v.get("key").and_then(Value::as_str);
                        let k = create_item_in_tx(db, data, lib, key, &now)?;
                        created.push(k.clone());
                        mark_touched(k);
                        changed += 1;
                    }
                    "update-item" => {
                        let Some(key) = v.get("key").and_then(Value::as_str) else {
                            return Err(CoreError::http(400, "update-item needs key and patch"));
                        };
                        let Some(patch) = v.get("patch").and_then(Value::as_object) else {
                            return Err(CoreError::http(400, "update-item needs key and patch"));
                        };
                        if let Some(exp) = v.get("expectedModified").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            let rows = db.query_rows(
                                "SELECT date_modified FROM items WHERE key = ?",
                                &[SqlValue::Text(key.to_owned())],
                            )?;
                            let Some(r) = rows.first() else {
                                return Err(CoreError::http(404, format!("item not found: {key}")));
                            };
                            if r.get_str("date_modified") != Some(exp) {
                                return Err(CoreError::http(409, format!("item {key} changed since {exp}")));
                            }
                        }
                        patch_item_in_tx(db, key, patch, &now)?;
                        if let Some(added) = patch.get("dateAdded") {
                            set_date_added_in_tx(db, key, added, &now)?;
                        }
                        mark_touched(key.to_owned());
                        changed += 1;
                    }
                    "trash-items" | "restore-items" => {
                        let del_val = if c.tag == "trash-items" { 1 } else { 0 };
                        let mut patch = Map::new();
                        patch.insert("deleted".to_owned(), Value::Number(del_val.into()));
                        for k in as_string_vec(v, &c.tag)? {
                            patch_item_in_tx(db, &k, &patch, &now)?;
                            mark_touched(k);
                            changed += 1;
                        }
                    }
                    "erase-items" => {
                        let keys = as_string_vec(v, &c.tag)?;
                        for k in &keys {
                            assert_item_writable(db, k)?;
                            if !in_trash(db, k)? {
                                return Err(CoreError::http(409, format!("item {k} is not in the trash")));
                            }
                        }
                        let pending = erase_items_in_tx(
                            db,
                            &keys,
                            opts.own_storage_dir.as_deref(),
                            opts.storage_cfg.as_ref(),
                            &now,
                        )?;
                        changed += pending.report_base.top_level;
                        pending_erases.push(pending);
                    }
                    "add-to-collection" | "remove-from-collection" => {
                        let items = as_string_vec(v.get("items").unwrap_or(&Value::Null), "items")?;
                        let coll = v.get("collection").and_then(Value::as_str).unwrap_or("");
                        if c.tag == "add-to-collection" {
                            add_items_to_collection_in_tx(db, coll, &items, &now)?;
                        } else {
                            remove_items_from_collection_in_tx(db, coll, &items, &now)?;
                        }
                        for k in items {
                            mark_touched(k);
                            changed += 1;
                        }
                    }
                    "add-tags" | "remove-tags" => {
                        let items = as_string_vec(v.get("items").unwrap_or(&Value::Null), "items")?;
                        let Some(tags_arr) = v.get("tags").and_then(Value::as_array) else {
                            return Err(CoreError::http(400, "tags must be an array"));
                        };
                        for k in items {
                            let cur = tags_of(db, &k)?;
                            let next: Vec<Value> = if c.tag == "add-tags" {
                                let mut have: HashSet<String> = cur.iter().map(|(t, _)| t.clone()).collect();
                                let mut list: Vec<Value> = cur
                                    .into_iter()
                                    .map(|(t, tp)| {
                                        let mut o = Map::new();
                                        o.insert("tag".to_owned(), Value::String(t));
                                        if tp != 0 {
                                            o.insert("type".to_owned(), Value::Number(tp.into()));
                                        }
                                        Value::Object(o)
                                    })
                                    .collect();
                                for t in tags_arr {
                                    let name = t.get("name").and_then(Value::as_str).unwrap_or("").trim();
                                    if !name.is_empty() && have.insert(name.to_owned()) {
                                        let mut o = Map::new();
                                        o.insert("tag".to_owned(), Value::String(name.to_owned()));
                                        if t.get("kind").and_then(Value::as_str) == Some("automatic") {
                                            o.insert("type".to_owned(), Value::Number(1.into()));
                                        }
                                        list.push(Value::Object(o));
                                    }
                                }
                                list
                            } else {
                                let drop: HashSet<&str> = tags_arr
                                    .iter()
                                    .filter_map(|t| t.get("name").and_then(Value::as_str))
                                    .collect();
                                cur.into_iter()
                                    .filter(|(t, _)| !drop.contains(t.as_str()))
                                    .map(|(t, tp)| {
                                        let mut o = Map::new();
                                        o.insert("tag".to_owned(), Value::String(t));
                                        if tp != 0 {
                                            o.insert("type".to_owned(), Value::Number(tp.into()));
                                        }
                                        Value::Object(o)
                                    })
                                    .collect()
                            };
                            let mut patch = Map::new();
                            patch.insert("tags".to_owned(), Value::Array(next));
                            patch_item_in_tx(db, &k, &patch, &now)?;
                            mark_touched(k);
                            changed += 1;
                        }
                    }
                    "add-related" | "remove-related" => {
                        let (Some(a), Some(b)) = (
                            v.get("a").and_then(Value::as_str),
                            v.get("b").and_then(Value::as_str),
                        ) else {
                            return Err(CoreError::http(400, format!("{} needs a and b", c.tag)));
                        };
                        change_related_in_tx(
                            db,
                            a,
                            &[b.to_owned()],
                            c.tag == "add-related",
                            &now,
                        )?;
                        mark_touched(a.to_owned());
                        mark_touched(b.to_owned());
                        changed += 1;
                    }
                    "add-to-publications" | "remove-from-publications" => {
                        let mut patch = Map::new();
                        patch.insert(
                            "inPublications".to_owned(),
                            Value::Bool(c.tag == "add-to-publications"),
                        );
                        for k in as_string_vec(v, &c.tag)? {
                            patch_item_in_tx(db, &k, &patch, &now)?;
                            changed += 1;
                        }
                    }
                    "create-collection" => {
                        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
                        let parent = v.get("parent").and_then(Value::as_str);
                        let lib = v.get("library").and_then(Value::as_i64);
                        let key = v.get("key").and_then(Value::as_str);
                        let ck = create_collection_in_tx(db, name, parent, lib, key)?;
                        created.push(ck);
                        changed += 1;
                    }
                    "update-collection" => {
                        let Some(key) = v.get("key").and_then(Value::as_str) else {
                            return Err(CoreError::http(400, "update-collection needs key"));
                        };
                        let name = v.get("name").and_then(Value::as_str);
                        let parent_patch = v.as_object().and_then(|o| {
                            if o.contains_key("parentKey") {
                                Some(o.get("parentKey").and_then(Value::as_str))
                            } else {
                                None
                            }
                        });
                        update_collection_in_tx(db, key, name, parent_patch)?;
                        changed += 1;
                    }
                    "erase-collection" => {
                        let Some(key) = v.get("key").and_then(Value::as_str) else {
                            return Err(CoreError::http(400, "erase-collection needs key"));
                        };
                        if v.get("trashItems").and_then(Value::as_bool).unwrap_or(false) {
                            let rows = db.query_rows(
                                "WITH RECURSIVE d(key) AS (SELECT ? UNION ALL SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key)
                                 SELECT DISTINCT ci.item_key AS k FROM collection_items ci JOIN d ON ci.collection_key = d.key
                                 WHERE NOT EXISTS (SELECT 1 FROM collection_items o WHERE o.item_key = ci.item_key AND o.collection_key NOT IN (SELECT key FROM d))",
                                &[SqlValue::Text(key.to_owned())],
                            )?;
                            let mut trash_patch = Map::new();
                            trash_patch.insert("deleted".to_owned(), Value::Number(1.into()));
                            for r in rows {
                                if let Some(ik) = r.get_str("k") {
                                    patch_item_in_tx(db, ik, &trash_patch, &now)?;
                                    mark_touched(ik.to_owned());
                                }
                            }
                        }
                        delete_collection_in_tx(db, key, &now)?;
                        changed += 1;
                    }
                    "create-saved-search" => {
                        let sk = create_saved_search_in_tx(db, v, &now)?;
                        created.push(sk);
                        changed += 1;
                    }
                    "update-saved-search" => {
                        update_saved_search_in_tx(db, v, &now)?;
                        changed += 1;
                    }
                    "erase-saved-search" => {
                        erase_saved_search_in_tx(db, v)?;
                        changed += 1;
                    }
                    other => {
                        return Err(CoreError::http(400, format!("unknown change: {other}")));
                    }
                }
                Ok(())
            })();
            if let Err(e) = step {
                return Err(BatchError::from(e).with_index(index));
            }
        }

        for k in &touched {
            if item_exists(db, k).map_err(BatchError::from)? {
                index_item(db, k).map_err(BatchError::from)?;
            }
        }

        Ok((BatchResult { created, changed }, pending_erases))
    })?;

    for p in pending_erases {
        let _ = finalize_erase_files(db, fs, p);
    }
    Ok(result)
}

pub fn run_batch(
    db: &dyn SqlBackend,
    changes: &[BatchChange],
    opts: &BatchOptions,
) -> Result<BatchResult, BatchError> {
    run_batch_with_fs(db, None, changes, opts)
}

// -----------------------------------------------------------------------------
// Tests (change log, context helpers, pruning, batch ops, rollback)
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;

    #[test]
    fn change_log_origin_silent_nolog_and_paging() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert_eq!(latest_seq(&db).unwrap(), 0);

        // Plain batch with origin and skipNotify
        let res = run_batch(
            &db,
            &[
                BatchChange {
                    tag: "create-collection".into(),
                    val: json!({ "key": "COLL0001", "name": "Test Coll" }),
                },
                BatchChange {
                    tag: "create-item".into(),
                    val: json!({
                        "key": "ITEM0001",
                        "data": {
                            "itemType": "journalArticle",
                            "title": "Batch Paper",
                            "collections": ["COLL0001"],
                            "tags": [{ "tag": "alpha" }]
                        }
                    }),
                },
            ],
            &BatchOptions {
                origin: Some("plugin:test-plugin".into()),
                skip_notify: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.created, vec!["COLL0001", "ITEM0001"]);
        assert_eq!(res.changed, 2);
        assert!(latest_seq(&db).unwrap() >= 3);

        let p1 = read_changes_since(&db, 0, None, None).unwrap();
        assert!(!p1.reset);
        assert!(!p1.changes.is_empty());
        assert!(p1.changes.iter().all(|c| c.origin == "plugin:test-plugin" && !c.silent));
        assert_eq!(p1.cursor, p1.head);

        // Silent context
        with_change_ctx(
            &db,
            ChangeCtxOptions {
                origin: Some("bad origin!"),
                silent: true,
                nolog: false,
            },
            || {
                patch_item_in_tx(
                    &db,
                    "ITEM0001",
                    json!({ "title": "Updated" }).as_object().unwrap(),
                    "2024-02-01T00:00:00Z",
                )
            },
        )
        .unwrap();
        let p2 = read_changes_since(&db, p1.cursor, None, None).unwrap();
        assert_eq!(p2.changes.len(), 1);
        assert_eq!(p2.changes[0].origin, "unknown"); // invalid origin falls back
        assert!(p2.changes[0].silent);
        assert_eq!(p2.changes[0].kind, "modify");

        // nolog context produces zero log rows
        let before_nolog = latest_seq(&db).unwrap();
        with_nolog(&db, || {
            patch_item_in_tx(
                &db,
                "ITEM0001",
                json!({ "volume": "5" }).as_object().unwrap(),
                "2024-03-01T00:00:00Z",
            )
        })
        .unwrap();
        assert_eq!(latest_seq(&db).unwrap(), before_nolog);

        // context table is always clean after transaction
        assert!(db.query_rows("SELECT * FROM change_ctx", &[]).unwrap().is_empty());

        // since > head triggers reset
        let future = read_changes_since(&db, before_nolog + 100, None, None).unwrap();
        assert!(future.reset);
        assert_eq!(future.cursor, before_nolog);
        assert!(future.changes.is_empty());

        // Limit & pagination cursor
        let paged = read_changes_since(&db, 0, Some(1), None).unwrap();
        assert_eq!(paged.changes.len(), 1);
        assert_eq!(paged.cursor, paged.changes[0].seq);
        assert!(!paged.reset);

        // Library filter includes matching library_id and NULL
        let lib_page = read_changes_since(&db, 0, None, Some(1)).unwrap();
        assert!(!lib_page.changes.is_empty());
        let other_lib_page = read_changes_since(&db, 0, None, Some(999)).unwrap();
        assert!(other_lib_page.changes.is_empty());

        // Reset when min(seq) > since + 1 (simulating pruned log)
        db.execute("DELETE FROM change_log WHERE seq <= 2", &[]).unwrap();
        let pruned_page = read_changes_since(&db, 1, None, None).unwrap();
        assert!(pruned_page.reset);
    }

    #[test]
    fn batch_ops_collections_tags_related_trash_erase_and_saved_search() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        let r = run_batch(
            &db,
            &[
                BatchChange {
                    tag: "create-collection".into(),
                    val: json!({ "key": "COLAAAA1", "name": "Root" }),
                },
                BatchChange {
                    tag: "create-collection".into(),
                    val: json!({ "key": "COLBBBB2", "name": "Child", "parent": "COLAAAA1" }),
                },
                BatchChange {
                    tag: "create-item".into(),
                    val: json!({ "key": "ITAAAAA1", "data": { "itemType": "journalArticle", "title": "Paper A" } }),
                },
                BatchChange {
                    tag: "create-item".into(),
                    val: json!({ "key": "ITBBBBB2", "data": { "itemType": "book", "title": "Book B" } }),
                },
                BatchChange {
                    tag: "add-to-collection".into(),
                    val: json!({ "collection": "COLBBBB2", "items": ["ITAAAAA1"] }),
                },
                BatchChange {
                    tag: "add-tags".into(),
                    val: json!({
                        "items": ["ITAAAAA1"],
                        "tags": [{ "name": "manual-tag" }, { "name": "auto-tag", "kind": "automatic" }]
                    }),
                },
                BatchChange {
                    tag: "add-related".into(),
                    val: json!({ "a": "ITAAAAA1", "b": "ITBBBBB2" }),
                },
                BatchChange {
                    tag: "add-to-publications".into(),
                    val: json!(["ITAAAAA1"]),
                },
                BatchChange {
                    tag: "create-saved-search".into(),
                    val: json!({
                        "key": "SRCH0001",
                        "name": "Recent Papers",
                        "conditions": [{ "field": "title", "operator": "contains", "value": "Paper" }],
                        "options": { "match": "all" }
                    }),
                },
                BatchChange {
                    tag: "update-saved-search".into(),
                    val: json!({ "key": "SRCH0001", "name": "Renamed Search" }),
                },
            ],
            &BatchOptions {
                origin: Some("user".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.created, vec!["COLAAAA1", "COLBBBB2", "ITAAAAA1", "ITBBBBB2", "SRCH0001"]);

        // Verify collection, tags, publications, saved search
        let colls = db
            .query_rows(
                "SELECT collection_key FROM collection_items WHERE item_key = 'ITAAAAA1'",
                &[],
            )
            .unwrap();
        assert_eq!(colls.len(), 1);
        assert_eq!(colls[0].get_str("collection_key"), Some("COLBBBB2"));

        let tags = tags_of(&db, "ITAAAAA1").unwrap();
        assert_eq!(tags, vec![("auto-tag".into(), 1), ("manual-tag".into(), 0)]);

        // Erase collection with trashItems=true trashes ITAAAAA1
        run_batch(
            &db,
            &[BatchChange {
                tag: "erase-collection".into(),
                val: json!({ "key": "COLAAAA1", "trashItems": true }),
            }],
            &BatchOptions::default(),
        )
        .unwrap();
        assert!(in_trash(&db, "ITAAAAA1").unwrap());

        // Now erase trashed ITAAAAA1, and also erase saved search
        let r2 = run_batch(
            &db,
            &[
                BatchChange {
                    tag: "erase-items".into(),
                    val: json!(["ITAAAAA1"]),
                },
                BatchChange {
                    tag: "erase-saved-search".into(),
                    val: json!("SRCH0001"),
                },
            ],
            &BatchOptions::default(),
        )
        .unwrap();
        assert_eq!(r2.changed, 2);
        assert!(!item_exists(&db, "ITAAAAA1").unwrap());
        assert!(!saved_search_exists(&db, "SRCH0001").unwrap());
    }

    #[test]
    fn update_item_sets_the_date_added() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let change = |tag: &str, val: Value| BatchChange { tag: tag.into(), val };
        let run = |changes: &[BatchChange]| run_batch(&db, changes, &BatchOptions::default());
        run(&[change("create-item", json!({ "key": "ITEM0001", "data": { "itemType": "book", "title": "A" } }))]).unwrap();
        let update = |added: Value| {
            run(&[change("update-item", json!({ "key": "ITEM0001", "patch": { "title": "B", "dateAdded": added } }))])
        };
        let stored = || {
            let rows = db.query_rows("SELECT title, date_added, json_extract(data, '$.dateAdded') AS json FROM items", &[]).unwrap();
            ["title", "date_added", "json"].map(|c| rows[0].get_str(c).unwrap().to_owned())
        };
        // To the second and in UTC, in both places.
        for (given, kept) in [
            ("2026-01-31T12:00:07Z", "2026-01-31T12:00:07Z"),
            ("2026-01-31T12:00:08.123Z", "2026-01-31T12:00:08Z"),
            ("2026-01-31T12:00:09+01:00", "2026-01-31T11:00:09Z"),
        ] {
            update(json!(given)).unwrap();
            assert_eq!(stored(), ["B", kept, kept]);
        }
        // An item sent back as it was read keeps its date, whatever its form.
        for own in ["2026-01-31T12:00:00.123Z", "2020-05-01T14:22:00"] {
            db.execute("UPDATE items SET date_added = ?1, data = json_set(data, '$.dateAdded', ?1)", &[SqlValue::Text(own.into())]).unwrap();
            update(json!(own)).unwrap();
            assert_eq!(stored(), ["B", own, own]);
        }
        // What is not a date and time fails, and changes nothing.
        let before = stored();
        let not_dates = ["yesterday", "2026-01-31", "2026-13-31T12:00:00Z", "2026-02-30T12:00:00Z", "2026-01-31T12:00:00", "2026-01-31T12:00:00.123", "2026-01-31T24:30:00Z", "2026-01-31T12:00Z", "2026-01-31T12:00+01:00", ""];
        for bad in not_dates.map(Value::from).into_iter().chain([json!(7), Value::Null]) {
            let err = update(bad.clone()).unwrap_err();
            assert!(err.to_string().contains("dateAdded"), "{bad}: {err}");
            assert_eq!(stored(), before);
        }
        // Past, now, and up to one day ahead are accepted; further in the future is refused.
        let opts = BatchOptions { now_iso: Some("2026-06-01T12:00:00Z".into()), ..Default::default() };
        let update_at = |added: Value| {
            run_batch(&db, &[change("update-item", json!({ "key": "ITEM0001", "patch": { "title": "C", "dateAdded": added } }))], &opts)
        };
        for ok in ["2026-06-01T12:00:00Z", "2026-06-02T12:00:00Z"] {
            update_at(json!(ok)).unwrap();
            assert_eq!(stored(), ["C", ok, ok]);
        }
        let before_future = stored();
        for future in ["2026-06-02T12:00:01Z", "2099-01-01T00:00:00Z"] {
            let err = update_at(json!(future)).unwrap_err();
            assert!(err.to_string().contains("future"), "{future}: {err}");
            assert_eq!(stored(), before_future);
        }
        // A non-string is still refused when the stored date is empty.
        db.execute("UPDATE items SET date_added = ''", &[]).unwrap();
        for bad in [json!(7), Value::Null] {
            assert!(update_at(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn batch_failure_rolls_back_all_changes_and_reports_index() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let err = run_batch(
            &db,
            &[
                BatchChange {
                    tag: "create-item".into(),
                    val: json!({ "key": "ROLL0001", "data": { "itemType": "book", "title": "Will Rollback" } }),
                },
                BatchChange {
                    tag: "erase-items".into(),
                    val: json!(["ROLL0001"]), // not in trash -> 409 at index 1
                },
            ],
            &BatchOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.status, 409);
        assert_eq!(err.index, Some(1));
        assert!(!item_exists(&db, "ROLL0001").unwrap());
        assert_eq!(latest_seq(&db).unwrap(), 0);
        assert!(db.query_rows("SELECT * FROM change_ctx", &[]).unwrap().is_empty());
    }
}
