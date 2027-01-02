//! Pull from zotero.org (`core/src/websync/pull.ts`) and local change application (`core/src/sync/apply.ts`).
//!
//! All state transitions run over `&dyn SqlBackend`, `&dyn FsBackend`, and `&dyn HttpBackend`
//! so the full pull engine compiles cleanly on both native and `wasm32-unknown-unknown`.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::{derive_columns, in_tx, resolve_now_iso};
use zn_base::annotation::{is_pdf_mark, store_tags};
use zn_base::error::{CoreError, CoreResult};
use zn_db::db::attachments::RELATIVE_PREFIX;
use zn_db::migrations::{ANNOTATION_VERSION_SQL, COLLECTION_VERSION_SQL, ITEM_VERSION_SQL};
use zn_db::files::storage::{
    FilesConfig, effective_base_dir, join_rel, relative_under_platform,
    resolve_stored_path_with_base, stored_form_for_new_link,
};
use zn_search::search::repair::IndexLater;
use zn_base::traits::{FsBackend, HttpBackend, HttpResponse, SqlBackend, SqlValue};
use crate::websync::client::{
    SyncStep,
    RequestInitEx, ZoteroWebClient, failure, is_ok_status, library_version, parse_iso_ms,
};
use crate::websync::convert::annotation_from_remote;
use crate::websync::library::{LibraryRef, set_web_versions, user_ref, web_versions};
use crate::sync::link::{forget_in_zotero, is_linked, set_quiet, set_sets_on_server, shares_account};
use zn_db::migrations::QUIET_ZOTERO;
use crate::websync::service::without_outbox;
use crate::websync::merge::{MergeKind, Side, base_after, reconcile, same_version};
use crate::websync::state::{LINK_PATH_PREFIX, ZOTERO_LOCAL_SOURCE_KEY, get_state, set_state};
use zn_db::db::libraries::USER_LIBRARY;

/// Objects per request, as in Zotero.
const BATCH: usize = 100;
const MAX_RESTARTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntityType {
    Item,
    Collection,
    Annotation,
}

impl EntityType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Item => "item",
            Self::Collection => "collection",
            Self::Annotation => "annotation",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "item" => Some(Self::Item),
            "collection" => Some(Self::Collection),
            "annotation" => Some(Self::Annotation),
            _ => None,
        }
    }

    pub fn table_name(self) -> &'static str {
        match self {
            Self::Item => "items",
            Self::Collection => "collections",
            Self::Annotation => "annotations",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteUpsert {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub key: String,
    pub data: Map<String, Value>,
    pub date_modified: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteDelete {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteChanges {
    pub upserts: Vec<RemoteUpsert>,
    pub deletes: Vec<RemoteDelete>,
    /// The papers in each collection that was deleted here and comes back.
    #[serde(default)]
    pub members: BTreeMap<String, Vec<String>>,
    /// Collections that went with the one they were in. zotero.org names only that one.
    #[serde(default)]
    pub unlisted: Vec<String>,
    /// The versions to record for `upserts` that are applied.
    #[serde(skip)]
    pub versions: Vec<VersionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedEntity {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyReport {
    pub applied: usize,
    pub skipped: usize,
    pub conflicts: usize,
    pub deleted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collisions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<Vec<FailedEntity>>,
    /// Remote deletions that could not be applied; the pull version must not pass them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undeleted: Vec<FailedEntity>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullResult {
    pub applied: usize,
    pub skipped: usize,
    pub conflicts: usize,
    pub deleted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collisions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<Vec<FailedEntity>>,
    pub library_version: i64,
    pub fetched: usize,
}

#[derive(Debug, Clone)]
pub struct VersionRecord {
    pub entity_type: EntityType,
    pub key: String,
    pub version: i64,
}

#[derive(Debug, Clone)]
pub struct KeyRecord {
    pub entity_type: EntityType,
    pub key: String,
}

pub struct PullContext<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub http: &'a dyn HttpBackend,
    pub client: &'a ZoteroWebClient,
    pub user_id: i64,
    pub ref_lib: Option<LibraryRef>,
    pub data_dir: &'a str,
    pub files_config: Option<&'a FilesConfig>,
    pub zotero_base: Option<&'a str>,
    pub now_iso: Option<&'a str>,
}

/// Milliseconds for Zotero's `"YYYY-MM-DD HH:MM:SS"` (UTC) and ISO timestamps; `0` when unparseable.
pub fn ms(s: Option<&str>) -> i64 {
    s.and_then(parse_iso_ms).unwrap_or(0)
}

fn is_abs_path(raw: &str) -> bool {
    let b = raw.as_bytes();
    raw.starts_with('/')
        || raw.starts_with("\\\\")
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'))
}

fn in_storage(data_dir: &str, p: &str) -> bool {
    let storage = join_rel(data_dir, "storage");
    relative_under_platform(p, &storage, cfg!(windows), None).is_some()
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

/// The folder that zotero.org's `attachments:` paths are relative to, as this computer knows it:
/// Zotero's linked-attachment base directory, else the one chosen in Zinc.
pub(crate) fn link_sync_base(cfg: &FilesConfig, zotero_base: Option<&str>) -> Option<String> {
    zotero_base
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| effective_base_dir(cfg, zotero_base))
}

/// True when the part after `attachments:` cannot name anything outside the base folder.
fn stays_in_base(rel: &str) -> bool {
    let drive = matches!(rel.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    !rel.is_empty()
        && !rel.starts_with(['/', '\\'])
        && !drive
        && !rel.contains('\0')
        && !rel.split(['/', '\\']).any(|seg| seg == "..")
}

/// The path to store for a linked file after a pull: `remote` is zotero.org's, `existing` ours.
fn linked_file_path(
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    fs: &dyn FsBackend,
    remote: &str,
    existing: Option<&str>,
) -> Option<String> {
    let kept = || existing.map(str::to_owned);
    let here = effective_base_dir(cfg, zotero_base);
    if let Some(rel) = remote.strip_prefix(RELATIVE_PREFIX) {
        if !stays_in_base(rel) {
            return kept();
        }
        let base = link_sync_base(cfg, zotero_base);
        // Without any base folder the remote path cannot be opened here: a path that leads to
        // a file stays.
        if base.is_none()
            && existing
                .and_then(|old| resolve_stored_path_with_base(Some(old), None))
                .is_some_and(|file| fs.exists(&file))
        {
            return kept();
        }
        // Kept as sent when it resolves against the same folder here, or against none yet.
        if base == here {
            return Some(remote.to_owned());
        }
        return resolve_stored_path_with_base(Some(remote), base.as_deref())
            .map(|abs| stored_form_for_new_link(cfg, zotero_base, &abs))
            .or_else(kept);
    }
    if !is_abs_path(remote) {
        return kept();
    }
    let stored = stored_form_for_new_link(cfg, zotero_base, remote);
    if let Some(old) = existing.filter(|old| *old != stored) {
        // The disk is asked only when the two differ: another computer's path must not replace
        // one that leads to a file here.
        let old_file = resolve_stored_path_with_base(Some(old), here.as_deref());
        if old_file.as_deref() != Some(remote)
            && !fs.exists(remote)
            && old_file.is_some_and(|f| fs.exists(&f))
        {
            return kept();
        }
    }
    Some(stored)
}

/// The path to store for an attachment that is not a linked file.
fn attachment_path(
    data_dir: &str,
    fs: &dyn FsBackend,
    key: &str,
    data: &Map<String, Value>,
    existing: Option<&str>,
) -> Option<String> {
    if data.get("linkMode").and_then(Value::as_str) == Some("linked_url") {
        return None;
    }
    let raw = data.get("path").and_then(Value::as_str).unwrap_or("");
    let mut kept = existing.map(str::to_owned);
    if let Some(ref e) = kept {
        if !in_storage(data_dir, e) && !is_existing_storage_file(key, e, fs) {
            kept = None;
        }
    }
    let mut filename = data
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if filename.is_empty() {
        if let Some(stripped) = raw.strip_prefix("storage:") {
            filename = stripped.to_owned();
        }
    }
    if !filename.is_empty()
        && filename != "."
        && filename != ".."
        && !filename.contains(['\\', '/', '\0'])
    {
        let candidate = join_rel(&join_rel(&join_rel(data_dir, "storage"), key), &filename);
        if fs.exists(&candidate) {
            return Some(candidate);
        }
    }
    kept
}

fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 64
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

struct ApplyCtx<'a> {
    db: &'a dyn SqlBackend,
    fs: &'a dyn FsBackend,
    library_id: i64,
    data_dir: &'a str,
    files_config: FilesConfig,
    zotero_base: Option<&'a str>,
    now: String,
    report: ApplyReport,
    reindex: HashSet<String>,
    unindex: Vec<i64>,
    batch_items: HashSet<String>,
    batch_collections: HashSet<String>,
    batch_parent: HashMap<String, Option<String>>,
    /// Upserts that were not applied because a prerequisite is missing or the write was
    /// rolled back. They stay on the retry queue and their versions are not recorded.
    deferred: HashSet<(EntityType, String)>,
    /// The collections that the other side deleted.
    erased: HashSet<String>,
    /// Zotero on this computer has a queue of its own.
    linked: bool,
}

/// Runs one change in its own savepoint; `false` when it was rolled back.
///
/// Fails when the savepoint is gone. SQLite can undo the whole transaction by itself, on a full disk
/// for example, and what follows would then be saved one by one, as edits made here.
fn safely<F>(c: &mut ApplyCtx<'_>, id: Option<(EntityType, &str)>, f: F) -> CoreResult<bool>
where
    F: FnOnce(&mut ApplyCtx<'_>) -> CoreResult<()>,
{
    c.db.execute_batch("SAVEPOINT ws_apply_sp")?;
    let applied = f(c).is_ok();
    if !applied {
        c.db.execute_batch("ROLLBACK TO SAVEPOINT ws_apply_sp")?;
        c.report.skipped += 1;
        if let Some((entity_type, key)) = id {
            c.deferred.insert((entity_type, key.to_owned()));
        }
    }
    c.db.execute_batch("RELEASE SAVEPOINT ws_apply_sp")?;
    if c.linked {
        set_quiet(c.db, QUIET_ZOTERO, false)?;
    }
    Ok(applied)
}

fn collides(c: &mut ApplyCtx<'_>, table: &str, key: &str) -> CoreResult<bool> {
    let sql = format!("SELECT library_id AS lib FROM {table} WHERE key = ?");
    let rows = c.db.query_rows(&sql, &[SqlValue::Text(key.to_owned())])?;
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
    let sql = format!("SELECT library_id AS lib FROM {table} WHERE key = ?");
    let rows = db.query_rows(&sql, &[SqlValue::Text(key.to_owned())])?;
    Ok(rows
        .first()
        .and_then(|r| r.get_i64("lib"))
        .is_some_and(|lib| lib != library_id))
}

fn break_collection_loops(c: &mut ApplyCtx<'_>) -> CoreResult<()> {
    FOR_ZOTERO_ORG.take_out_of_deleted(c.db)?;
    c.db.execute(
        "UPDATE collections SET parent_key = NULL WHERE parent_key IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM collections p WHERE p.key = collections.parent_key AND p.library_id = collections.library_id)",
        &[],
    )?;
    for start in &c.batch_collections {
        let mut seen = HashSet::new();
        let mut cur: Option<String> = Some(start.clone());
        while let Some(ref k) = cur {
            if !seen.insert(k.clone()) {
                c.db.execute(
                    "UPDATE collections SET parent_key = NULL WHERE key = ?",
                    &[SqlValue::Text(start.clone())],
                )?;
                break;
            }
            let rows = c.db.query_rows(
                "SELECT parent_key FROM collections WHERE key = ?",
                &[SqlValue::Text(k.clone())],
            )?;
            cur = rows
                .first()
                .and_then(|r| r.get_str("parent_key"))
                .map(str::to_owned);
        }
    }
    Ok(())
}

fn set_base(db: &dyn SqlBackend, entity_type: EntityType, key: &str, dm: &str) -> CoreResult<()> {
    FOR_ZOTERO_ORG.set_base(db, entity_type, key, dm)
}

pub(super) fn has_outbox(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
    FOR_ZOTERO_ORG.has(db, entity_type, key)
}

fn clear_outbox(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<()> {
    FOR_ZOTERO_ORG.clear(db, entity_type, key)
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

/// The object as it is here, in the shape of [`ITEM_VERSION_SQL`] and its siblings.
pub(crate) fn local_version(
    db: &dyn SqlBackend,
    entity_type: EntityType,
    key: &str,
) -> CoreResult<Option<Map<String, Value>>> {
    let sql = match entity_type {
        EntityType::Item => ITEM_VERSION_SQL,
        EntityType::Annotation => ANNOTATION_VERSION_SQL,
        EntityType::Collection => COLLECTION_VERSION_SQL,
    };
    first_json(db, &sql.replace("?key", "?"), &[SqlValue::Text(key.to_owned())])
}

fn first_json(
    db: &dyn SqlBackend,
    sql: &str,
    params: &[SqlValue],
) -> CoreResult<Option<Map<String, Value>>> {
    let rows = db.query_rows(sql, params)?;
    let Some(json) = rows.first().and_then(|r| r.get_str("json")) else {
        return Ok(None);
    };
    Ok(serde_json::from_str(json)?)
}

/// Where a linked file was moved to here, when zotero.org has not been told yet. The path is not in
/// the item's data.
fn unsent_link_path(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT path FROM attachments WHERE item_key = ?1 AND link_mode = 'linked_file' AND path <> ''
         AND path IS NOT (SELECT value FROM sync_state WHERE name = ?2)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(format!("{LINK_PATH_PREFIX}{key}")),
        ],
    )?;
    Ok(rows.first().and_then(|r| r.get_str("path")).map(str::to_owned))
}

/// When the object was last changed here.
fn local_ms(
    queue: &Queue,
    db: &dyn SqlBackend,
    entity_type: EntityType,
    key: &str,
    local: &Map<String, Value>,
) -> CoreResult<i64> {
    let table = match entity_type {
        EntityType::Item => "items",
        EntityType::Annotation => "annotations",
        EntityType::Collection => return queue.changed_at(db, entity_type, key),
    };
    let sql = format!("SELECT date_modified AS at FROM {table} WHERE key = ?");
    let rows = db.query_rows(&sql, &[SqlValue::Text(key.to_owned())])?;
    let at = rows.first().and_then(|r| r.get_str("at"));
    Ok(ms(at.or_else(|| local.get("dateModified").and_then(Value::as_str))))
}

/// The unsent changes for one side, the dates it had at the last sync, the versions it had before
/// the unsent changes, and the versions on their way there.
pub(crate) struct Queue {
    outbox: &'static str,
    base: &'static str,
    pristine: &'static str,
    sent: &'static str,
}

pub(crate) const FOR_ZOTERO_ORG: Queue = Queue {
    outbox: "sync_outbox",
    base: "sync_base",
    pristine: "sync_pristine",
    sent: "sync_sent",
};
pub(crate) const FOR_LOCAL_ZOTERO: Queue = Queue {
    outbox: "zotero_outbox",
    base: "zotero_base",
    pristine: "zotero_pristine",
    sent: "zotero_sent",
};

/// The item without this collection.
fn outside(item: &Map<String, Value>, collection: &str) -> Map<String, Value> {
    let mut item = item.clone();
    if let Some(Value::Array(list)) = item.get_mut("collections") {
        list.retain(|c| c.as_str() != Some(collection));
    }
    item
}

/// A row of a table of versions that are on their way.
pub(crate) struct SentNote {
    id: i64,
    pub(crate) entity_type: EntityType,
    pub(crate) key: String,
}

pub(crate) fn object(entity_type: EntityType, key: &str) -> [SqlValue; 2] {
    [SqlValue::Text(entity_type.as_str().to_owned()), SqlValue::Text(key.to_owned())]
}

impl Queue {
    pub(crate) fn has(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
        let sql = format!("SELECT 1 FROM {} WHERE type = ? AND key = ? LIMIT 1", self.outbox);
        Ok(!db.query_rows(&sql, &object(entity_type, key))?.is_empty())
    }

    pub(crate) fn clear(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<()> {
        let sql = format!("DELETE FROM {} WHERE type = ? AND key = ?", self.outbox);
        db.execute(&sql, &object(entity_type, key))?;
        Ok(())
    }

    /// When the last of the waiting changes was made.
    fn changed_at(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<i64> {
        let sql = format!("SELECT max(at) AS at FROM {} WHERE type = ? AND key = ?", self.outbox);
        let rows = db.query_rows(&sql, &object(entity_type, key))?;
        Ok(ms(rows.first().and_then(|r| r.get_str("at"))))
    }

    fn base_ms(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<i64> {
        let sql = format!("SELECT date_modified FROM {} WHERE type = ? AND key = ?", self.base);
        let rows = db.query_rows(&sql, &object(entity_type, key))?;
        Ok(ms(rows.first().and_then(|r| r.get_str("date_modified"))))
    }

    /// The other side deleted the object, and it stays here: it is a new object there.
    pub(crate) fn is_new_there(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<()> {
        for table in [self.base, self.pristine, self.sent] {
            db.execute(&format!("DELETE FROM {table} WHERE type = ? AND key = ?"), &object(entity_type, key))?;
        }
        Ok(())
    }

    /// Whether the object was deleted here, which the other side has yet to hear.
    pub(crate) fn deleted_here(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
        Ok(self.has(db, entity_type, key)? && local_version(db, entity_type, key)?.is_none())
    }

    /// A collection that was deleted here is back. That it lost its papers is no change of ours any more.
    pub(crate) fn collection_is_back(&self, db: &dyn SqlBackend, collection: &str) -> CoreResult<()> {
        let sql = format!("SELECT key FROM {} WHERE type = 'item' AND instr(data, ?)", self.pristine);
        let items = db.query_rows(&sql, &[SqlValue::Text(format!("\"{collection}\""))])?;
        for key in items.iter().filter_map(|row| row.get_str("key")) {
            self.rewrite(db, EntityType::Item, key, |data| outside(data, collection))?;
        }
        Ok(())
    }

    fn set_base(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str, date: &str) -> CoreResult<()> {
        let [kind, key] = object(entity_type, key);
        let sql = format!("INSERT OR REPLACE INTO {}(type, key, date_modified) VALUES(?, ?, ?)", self.base);
        db.execute(&sql, &[kind, key, SqlValue::Text(date.to_owned())])?;
        Ok(())
    }

    /// The version the other side had when the first unsent change was made. `None` for a new
    /// object, and for a change from before Zinc stored this.
    pub(crate) fn pristine(
        &self,
        db: &dyn SqlBackend,
        entity_type: EntityType,
        key: &str,
    ) -> CoreResult<Option<Map<String, Value>>> {
        // An edit that changed nothing, such as adding a tag twice, stores a version without a queue
        // entry, and nobody keeps that one up to date.
        let sql = format!(
            "SELECT data AS json FROM {} WHERE type = ?1 AND key = ?2
             AND EXISTS (SELECT 1 FROM {} WHERE type = ?1 AND key = ?2)",
            self.pristine, self.outbox
        );
        first_json(db, &sql, &object(entity_type, key))
    }

    /// The versions that were sent and may have arrived, oldest first.
    pub(crate) fn sent(&self, db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<Vec<Map<String, Value>>> {
        let sql = format!("SELECT data FROM {} WHERE type = ? AND key = ? ORDER BY id", self.sent);
        let rows = db.query_rows(&sql, &object(entity_type, key))?;
        rows.iter().filter_map(|r| r.get_str("data")).map(|data| Ok(serde_json::from_str(data)?)).collect()
    }

    /// Notes what is about to be sent. Nothing may be sent before this is saved: when Zinc then
    /// never hears that it arrived, an edit that is undone here would look like no change at all.
    ///
    /// Returns the notes that are new, for [`Self::forget_sent`].
    pub(crate) fn note_sent<'a>(
        &self,
        db: &dyn SqlBackend,
        versions: impl IntoIterator<Item = (EntityType, &'a str, &'a Map<String, Value>)>,
    ) -> CoreResult<Vec<SentNote>> {
        let sql = format!("INSERT OR IGNORE INTO {}(type, key, data) VALUES(?, ?, ?)", self.sent);
        in_tx(db, || {
            let mut new = Vec::new();
            for (entity_type, key, data) in versions {
                let [kind, id] = object(entity_type, key);
                if db.execute(&sql, &[kind, id, SqlValue::Text(serde_json::to_string(data)?)])? > 0 {
                    new.push(SentNote { id: db.last_insert_rowid()?, entity_type, key: key.to_owned() });
                }
            }
            Ok(new)
        })
    }

    /// The other side refused these for certain. A note that stayed would make the same change by
    /// someone else look like ours. Notes of earlier attempts stay: nobody knows what became of those.
    pub(crate) fn forget_sent<'a>(
        &self,
        db: &dyn SqlBackend,
        refused: impl IntoIterator<Item = &'a SentNote>,
    ) -> CoreResult<()> {
        let sql = format!("DELETE FROM {} WHERE id = ?", self.sent);
        in_tx(db, || {
            for note in refused {
                db.execute(&sql, &[SqlValue::Integer(note.id)])?;
            }
            Ok(())
        })
    }

    /// Rewrites what the other side had, and what was sent to it, with `change`.
    pub(crate) fn rewrite(
        &self,
        db: &dyn SqlBackend,
        entity_type: EntityType,
        key: &str,
        change: impl Fn(&Map<String, Value>) -> Map<String, Value>,
    ) -> CoreResult<()> {
        for table in [self.pristine, self.sent] {
            let id = if table == self.sent { "id" } else { "0 AS id" };
            let sql = format!("SELECT {id}, data FROM {table} WHERE type = ? AND key = ? ORDER BY 1");
            for row in db.query_rows(&sql, &object(entity_type, key))? {
                let old = row.get_str("data").unwrap_or("{}");
                let new = SqlValue::Text(serde_json::to_string(&change(&serde_json::from_str(old)?))?);
                let [kind, key] = object(entity_type, key);
                db.execute(
                    &format!("UPDATE OR IGNORE {table} SET data = ? WHERE type = ? AND key = ? AND data = ?"),
                    &[new, kind, key, SqlValue::Text(old.to_owned())],
                )?;
            }
        }
        Ok(())
    }

    /// The other side has `data`, which is not what is here.
    pub(crate) fn remember(
        &self,
        db: &dyn SqlBackend,
        entity_type: EntityType,
        key: &str,
        data: &Map<String, Value>,
    ) -> CoreResult<()> {
        let sql = format!(
            "INSERT INTO {}(type, key, op, library_id) VALUES(?1, ?2, 'upsert', coalesce(
                (SELECT library_id FROM items WHERE key = ?2 AND ?1 = 'item'),
                (SELECT library_id FROM collections WHERE key = ?2 AND ?1 = 'collection'), 1))
             ON CONFLICT(type, key, op) DO NOTHING",
            self.outbox
        );
        db.execute(&sql, &object(entity_type, key))?;
        self.set_pristine(db, entity_type, key, data)
    }

    /// zotero.org has `child` in the folder `parent`, which is deleted here. Makes sure that it hears
    /// that `child` is not in there any more.
    pub(crate) fn is_in_there(&self, db: &dyn SqlBackend, child: &str, parent: &str) -> CoreResult<()> {
        let inside = |data: &Map<String, Value>| {
            let mut data = data.clone();
            data.insert("parentCollection".to_owned(), Value::String(parent.to_owned()));
            data
        };
        if self.pristine(db, EntityType::Collection, child)?.is_some() {
            self.rewrite(db, EntityType::Collection, child, inside)
        } else if let Some(ours) = local_version(db, EntityType::Collection, child)? {
            self.remember(db, EntityType::Collection, child, &inside(&ours))
        } else {
            Ok(())
        }
    }

    /// The other side lost this collection without saying so. It is sent again, with its papers.
    pub(crate) fn send_again(&self, db: &dyn SqlBackend, collection: &str) -> CoreResult<()> {
        let Some(ours) = local_version(db, EntityType::Collection, collection)? else { return Ok(()) };
        self.remember(db, EntityType::Collection, collection, &ours)?;
        self.is_new_there(db, EntityType::Collection, collection)?;
        db.execute(
            "DELETE FROM websync_versions WHERE type = 'collection' AND key = ?",
            &[SqlValue::Text(collection.to_owned())],
        )?;
        self.send_members(db, collection)
    }

    /// Collections that the other side has in one that was deleted here. That one is about to be deleted
    /// there too, with everything that is still in it, so the other side has to hear that these are not.
    pub(crate) fn take_out_of_deleted(&self, db: &dyn SqlBackend) -> CoreResult<()> {
        let lost = db.query_rows(
            "SELECT key, parent_key FROM collections
             WHERE parent_key IS NOT NULL AND parent_key NOT IN (SELECT key FROM collections)",
            &[],
        )?;
        for row in &lost {
            let (Some(key), Some(parent)) = (row.get_str("key"), row.get_str("parent_key")) else { continue };
            if self.has(db, EntityType::Collection, parent)?
                && !self.has(db, EntityType::Collection, key)?
                && let Some(theirs) = local_version(db, EntityType::Collection, key)?
            {
                self.remember(db, EntityType::Collection, key, &theirs)?;
            }
        }
        Ok(())
    }

    /// The other side deleted these collections and took the papers out of them. The ones that were
    /// changed here stay, and the other side has to hear of their papers again. Do this before its
    /// papers are applied: they no longer list the collection.
    pub(crate) fn keep_members<'k>(&self, db: &dyn SqlBackend, erased: impl IntoIterator<Item = &'k String>) -> CoreResult<()> {
        for key in erased {
            if self.has(db, EntityType::Collection, key)? {
                self.send_members(db, key)?;
            }
        }
        Ok(())
    }

    fn send_members(&self, db: &dyn SqlBackend, collection: &str) -> CoreResult<()> {
        let members = db.query_rows(
            "SELECT item_key FROM collection_items WHERE collection_key = ?",
            &[SqlValue::Text(collection.to_owned())],
        )?;
        for key in members.iter().filter_map(|row| row.get_str("item_key")) {
            if self.has(db, EntityType::Item, key)? {
                self.rewrite(db, EntityType::Item, key, |data| outside(data, collection))?;
            } else if let Some(item) = local_version(db, EntityType::Item, key)? {
                self.remember(db, EntityType::Item, key, &outside(&item, collection))?;
            }
        }
        Ok(())
    }

    /// The other side now has `data`, and the object here still has unsent changes. Whatever was sent
    /// before is in it, or never arrived.
    pub(crate) fn set_pristine(
        &self,
        db: &dyn SqlBackend,
        entity_type: EntityType,
        key: &str,
        data: &Map<String, Value>,
    ) -> CoreResult<()> {
        let [kind, key] = object(entity_type, key);
        let sql = format!("INSERT OR REPLACE INTO {}(type, key, data) VALUES(?, ?, ?)", self.pristine);
        db.execute(&sql, &[kind.clone(), key.clone(), SqlValue::Text(serde_json::to_string(data)?)])?;
        db.execute(&format!("DELETE FROM {} WHERE type = ? AND key = ?", self.sent), &[kind, key])?;
        Ok(())
    }
}

pub(crate) enum Decision {
    /// Nothing is waiting to be sent: take the other side's version.
    Apply,
    /// Take this combination of both versions.
    ApplyMerged(Map<String, Value>),
    /// Our version stays: it has everything, or it was deleted here after the change on zotero.org.
    Skip,
}

/// What to do with the other side's version `data` of an object that may have unsent changes here.
///
/// As in Zotero, changes to different fields are combined, and only a field that both sides changed
/// is a conflict. Until the person decides, the newer value of such a field is used.
///
/// Both routes use this: zotero.org, and Zotero on this computer. `conflicts` counts what was
/// recorded for the person.
pub(crate) fn settle(
    queue: &Queue,
    db: &dyn SqlBackend,
    now: &str,
    entity_type: EntityType,
    key: &str,
    data: &Map<String, Value>,
    remote_ms: i64,
    conflicts: &mut usize,
) -> CoreResult<Decision> {
    if !queue.has(db, entity_type, key)? {
        return Ok(Decision::Apply);
    }
    let Some(local) = local_version(db, entity_type, key)? else {
        let remote_val = Value::Object(data.clone());
        let outbox_ms = queue.changed_at(db, entity_type, key)?;
        *conflicts += 1;
        // Dates have whole seconds. In the same second, the deletion is the later of the two.
        if outbox_ms >= remote_ms {
            record_conflict(db, entity_type, key, None, Some(&remote_val), "local")?;
            queue.set_base(db, entity_type, key, now)?;
            return Ok(Decision::Skip);
        }
        record_conflict(db, entity_type, key, None, Some(&remote_val), "remote")?;
        queue.clear(db, entity_type, key)?;
        return Ok(Decision::Apply);
    };

    let sent = queue.sent(db, entity_type, key)?;
    let base = match base_after(queue.pristine(db, entity_type, key)?, &sent, data) {
        Some(base) => Some(base),
        None => {
            let base = queue.base_ms(db, entity_type, key)?;
            // An unsent change from before Zinc stored the last synced version. Zotero changes the
            // date with every field, so only what it files without a new date can differ there.
            (entity_type != EntityType::Collection && base > 0 && remote_ms <= base).then(|| {
                let mut base = data.clone();
                for set in ["tags", "collections", "relations", "deleted"] {
                    base.remove(set);
                }
                base
            })
        }
    };
    let prefer = if remote_ms > local_ms(queue, db, entity_type, key, &local)? {
        Side::Remote
    } else {
        Side::Local
    };
    let kind = match entity_type {
        EntityType::Collection => MergeKind::Collection,
        EntityType::Item | EntityType::Annotation => MergeKind::Item,
    };
    let mut merge = reconcile(kind, base.as_ref(), &local, data, prefer);
    if !merge.conflicts.is_empty() {
        // A side that cleared the field says so, for the window that shows the two versions.
        for side in [&mut merge.local, &mut merge.remote] {
            for field in &merge.conflicts {
                side.entry(field.clone()).or_insert_with(|| Value::String(String::new()));
            }
        }
        *conflicts += 1;
        let resolved = match prefer {
            Side::Local => "local",
            Side::Remote => "remote",
        };
        let (local, remote) = (Value::Object(merge.local), Value::Object(merge.remote));
        record_conflict(db, entity_type, key, Some(&local), Some(&remote), resolved)?;
    }
    let unsent = merge.local_changed
        || (entity_type == EntityType::Item && unsent_link_path(db, key)?.is_some());
    if unsent {
        queue.set_pristine(db, entity_type, key, data)?;
    } else {
        queue.clear(db, entity_type, key)?;
    }
    if same_version(&merge.merged, &local) {
        queue.set_base(db, entity_type, key, data.get("dateModified").and_then(Value::as_str).unwrap_or(now))?;
        return Ok(Decision::Skip);
    }
    Ok(Decision::ApplyMerged(merge.merged))
}

fn decide(
    c: &mut ApplyCtx<'_>,
    entity_type: EntityType,
    key: &str,
    data: &Map<String, Value>,
    remote_ms: i64,
) -> CoreResult<Decision> {
    if c.linked {
        set_sets_on_server(c.db, entity_type, key, None)?;
    }
    let decision = settle(&FOR_ZOTERO_ORG, c.db, &c.now, entity_type, key, data, remote_ms, &mut c.report.conflicts)?;
    if c.linked
        && matches!(decision, Decision::Apply)
        && local_version(c.db, entity_type, key)?.is_some_and(|ours| same_version(&ours, data))
    {
        // Only the date or the version is new, which is nothing to tell Zotero on this computer.
        set_quiet(c.db, QUIET_ZOTERO, true)?;
    }
    Ok(decision)
}

fn refresh_collections_json(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let keys: Vec<String> = rows
        .iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();
    let json = serde_json::to_string(&keys)?;
    db.execute(
        "UPDATE items SET data = json_set(data, '$.collections', json(?)) WHERE key = ?",
        &[SqlValue::Text(json), SqlValue::Text(item_key.to_owned())],
    )?;
    Ok(())
}

fn upsert_collection(
    c: &mut ApplyCtx<'_>,
    key: &str,
    data: &Map<String, Value>,
    dm: &str,
) -> CoreResult<()> {
    if collides(c, "collections", key)? {
        return Ok(());
    }
    let merged;
    let data = match decide(c, EntityType::Collection, key, data, ms(Some(dm)))? {
        Decision::Apply => data,
        Decision::ApplyMerged(m) => {
            merged = m;
            &merged
        }
        Decision::Skip => {
            c.report.skipped += 1;
            return Ok(());
        }
    };
    let name = data.get("name").and_then(Value::as_str).unwrap_or("");
    let mut parent = data
        .get("parentCollection")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    // A parent that is not here is dealt with once all collections are in.
    parent.take_if(|p| p == key);
    let version = data.get("version").and_then(Value::as_i64).unwrap_or(0);
    c.db.execute(
        "INSERT INTO collections(key, name, parent_key, version, library_id) VALUES(?, ?, ?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET name = excluded.name, parent_key = excluded.parent_key, version = excluded.version",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(name.to_owned()),
            parent.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Integer(version),
            SqlValue::Integer(c.library_id),
        ],
    )?;
    let base_dm = if dm.is_empty() { c.now.as_str() } else { dm };
    set_base(c.db, EntityType::Collection, key, base_dm)?;
    c.report.applied += 1;
    Ok(())
}

fn value_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn value_as_i64_js(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Bool(true)) => 1,
        _ => 0,
    }
}

fn local_in_publications(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT json_extract(data, '$.inPublications') AS p FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Ok(false);
    };
    Ok(match r.get("p") {
        Some(SqlValue::Integer(i)) => *i != 0,
        Some(SqlValue::Real(f)) => *f != 0.0,
        Some(SqlValue::Text(s)) => !s.is_empty() && s != "0" && s != "false",
        _ => false,
    })
}

fn upsert_item(
    c: &mut ApplyCtx<'_>,
    key: &str,
    data: &Map<String, Value>,
    dm: &str,
) -> CoreResult<()> {
    if collides(c, "items", key)? {
        return Ok(());
    }
    let parent = data
        .get("parentItem")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref p) = parent {
        if !c.batch_items.contains(p) {
            let rows = c.db.query_rows(
                "SELECT 1 FROM items WHERE key = ? AND library_id = ?",
                &[SqlValue::Text(p.clone()), SqlValue::Integer(c.library_id)],
            )?;
            if rows.is_empty() {
                c.report.skipped += 1;
                c.deferred.insert((EntityType::Item, key.to_owned()));
                return Ok(());
            }
        }
        let parents_parent = if let Some(pp) = c.batch_parent.get(p) {
            pp.clone()
        } else {
            let rows = c.db.query_rows(
                "SELECT parent_key FROM items WHERE key = ?",
                &[SqlValue::Text(p.clone())],
            )?;
            rows.first()
                .and_then(|r| r.get_str("parent_key"))
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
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
            // Not here, so it must be asked for again.
            c.deferred.insert((EntityType::Item, key.to_owned()));
            return Ok(());
        }
    }

    let modified = data
        .get("dateModified")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| if dm.is_empty() { None } else { Some(dm) })
        .unwrap_or(&c.now)
        .to_owned();
    let dm_or_mod = if dm.is_empty() {
        modified.clone()
    } else {
        dm.to_owned()
    };
    let remote_ms = ms(Some(dm_or_mod.as_str()));
    let version = value_as_i64_js(data.get("version"));

    // Its collection comes again with the next sync, and the item with it: without it now, the item
    // would never be put into that collection.
    let collections = data.get("collections").and_then(Value::as_array);
    let unsaved = |k: &Value| k.as_str().is_some_and(|k| c.deferred.contains(&(EntityType::Collection, k.to_owned())));
    if collections.is_some_and(|list| list.iter().any(unsaved)) {
        return Err(CoreError::InvalidInput(format!("a collection of {key} is not here yet")));
    }

    let existing_rows = c.db.query_rows(
        "SELECT date_modified, version FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    if let Some(ex) = existing_rows.first() {
        let ex_dm = ex.get_str("date_modified");
        let ex_ver = ex.get_i64("version").unwrap_or(0);
        if !has_outbox(c.db, EntityType::Item, key)?
            && ms(ex_dm) == ms(Some(&modified))
            && ex_ver == version
            && value_truthy(data.get("inPublications")) == local_in_publications(c.db, key)?
            // A change of Zotero shown here early has the date and version of its item too.
            && local_version(c.db, EntityType::Item, key)?.is_some_and(|ours| same_version(&ours, data))
        {
            set_base(c.db, EntityType::Item, key, &dm_or_mod)?;
            c.report.skipped += 1;
            return Ok(());
        }
    }

    let merged;
    let data = match decide(c, EntityType::Item, key, data, remote_ms)? {
        Decision::Apply => data,
        Decision::ApplyMerged(m) => {
            merged = m;
            &merged
        }
        Decision::Skip => {
            c.report.skipped += 1;
            return Ok(());
        }
    };

    // The parent and the date of a merged version can be ours.
    let text = |field: &str| {
        let value = data.get(field).and_then(Value::as_str);
        value.filter(|s| !s.is_empty()).map(str::to_owned)
    };
    let parent = text("parentItem");
    let modified = text("dateModified").unwrap_or(modified);

    let mut item_data = data.clone();
    item_data.insert("key".to_owned(), Value::String(key.to_owned()));
    let empty_fields: Vec<String> = item_data
        .iter()
        .filter(|(f, v)| v.as_str() == Some("") && *f != "title" && *f != "itemType")
        .map(|(f, _)| f.clone())
        .collect();
    for f in empty_fields {
        item_data.remove(&f);
    }
    if let Some(ref p) = parent {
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
    let cols = derive_columns(&item_data);
    let deleted = i64::from(value_truthy(item_data.get("deleted")));
    let added = data
        .get("dateAdded")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&c.now)
        .to_owned();
    item_data.insert("dateModified".to_owned(), Value::String(modified.clone()));

    let encoded = serde_json::to_string(&item_data)?;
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
            parent.clone().map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(cols.title),
            SqlValue::Text(cols.creators_summary),
            cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(encoded),
            SqlValue::Text(added),
            SqlValue::Text(modified),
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
            let (tag_str, tag_type) = match t {
                Value::String(s) => (s.as_str(), 0i64),
                Value::Object(obj) => (
                    obj.get("tag").and_then(Value::as_str).unwrap_or(""),
                    value_as_i64_js(obj.get("type")),
                ),
                _ => ("", 0),
            };
            if !tag_str.is_empty() {
                c.db.execute(
                    "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                    &[
                        SqlValue::Text(key.to_owned()),
                        SqlValue::Text(tag_str.to_owned()),
                        SqlValue::Integer(tag_type),
                    ],
                )?;
            }
        }
    }

    // collection membership (top-level items only)
    c.db.execute(
        "DELETE FROM collection_items WHERE item_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    if parent.is_none() {
        if let Some(Value::Array(colls)) = data.get("collections") {
            for ck in colls {
                if let Some(ck_str) = ck.as_str() {
                    c.db.execute(
                        "INSERT OR IGNORE INTO collection_items(collection_key, item_key) SELECT key, ? FROM collections WHERE key = ? AND library_id = ?",
                        &[
                            SqlValue::Text(key.to_owned()),
                            SqlValue::Text(ck_str.to_owned()),
                            SqlValue::Integer(c.library_id),
                        ],
                    )?;
                }
            }
            refresh_collections_json(c.db, key)?;
        }
    }

    // attachment row
    if item_type == "attachment" {
        let old_rows = c.db.query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        let old_path = old_rows.first().and_then(|r| r.get_str("path"));
        let link_mode = item_data
            .get("linkMode")
            .and_then(Value::as_str)
            .unwrap_or("imported_file");
        let unsent_path = if link_mode == "linked_file" && has_outbox(c.db, EntityType::Item, key)? {
            unsent_link_path(c.db, key)?
        } else {
            None
        };
        let agrees = unsent_path.is_none();
        let path = if unsent_path.is_some() {
            unsent_path
        } else if link_mode == "linked_file" {
            let remote = item_data.get("path").and_then(Value::as_str).unwrap_or("");
            linked_file_path(&c.files_config, c.zotero_base, c.fs, remote, old_path)
        } else {
            attachment_path(c.data_dir, c.fs, key, &item_data, old_path)
        };
        if link_mode == "linked_file" && agrees {
            // What is stored here now agrees with zotero.org; a push leaves it out until it changes.
            set_state(c.db, &format!("{LINK_PATH_PREFIX}{key}"), path.as_deref())?;
        }
        let content_type = item_data
            .get("contentType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let url = item_data
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        c.db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, ?)
             ON CONFLICT(item_key) DO UPDATE SET link_mode = excluded.link_mode, content_type = excluded.content_type,
                path = excluded.path, url = excluded.url",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(link_mode.to_owned()),
                content_type.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
                path.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                url.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
            ],
        )?;
    } else {
        c.db.execute(
            "DELETE FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
    }

    set_base(c.db, EntityType::Item, key, &dm_or_mod)?;
    c.reindex.insert(parent.unwrap_or_else(|| key.to_owned()));
    c.report.applied += 1;
    Ok(())
}

fn upsert_annotation(
    c: &mut ApplyCtx<'_>,
    key: &str,
    data: &Map<String, Value>,
    dm: &str,
) -> CoreResult<()> {
    let att = data.get("parentItem").and_then(Value::as_str).unwrap_or("");
    if att.is_empty()
        || c.db
            .query_rows(
                "SELECT 1 FROM items WHERE key = ? AND library_id = ?",
                &[SqlValue::Text(att.to_owned()), SqlValue::Integer(c.library_id)],
            )?
            .is_empty()
    {
        c.report.skipped += 1;
        c.deferred.insert((EntityType::Annotation, key.to_owned()));
        return Ok(());
    }
    if local_version(c.db, EntityType::Annotation, key)?.is_some_and(|ours| is_pdf_mark(&ours)) {
        // Zotero on this computer says what is in the PDF.
        c.report.skipped += 1;
        return Ok(());
    }
    if !c
        .db
        .query_rows(
            "SELECT 1 FROM annotations a JOIN items i ON i.key = a.attachment_key WHERE a.key = ? AND i.library_id <> ?",
            &[SqlValue::Text(key.to_owned()), SqlValue::Integer(c.library_id)],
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
        .or_else(|| if dm.is_empty() { None } else { Some(dm) })
        .unwrap_or(&c.now)
        .to_owned();
    let dm_or_mod = if dm.is_empty() {
        modified.clone()
    } else {
        dm.to_owned()
    };
    let mut ann = match decide(c, EntityType::Annotation, key, data, ms(Some(dm_or_mod.as_str())))? {
        Decision::Apply => data.clone(),
        Decision::ApplyMerged(m) => m,
        Decision::Skip => {
            c.report.skipped += 1;
            return Ok(());
        }
    };
    store_tags(&mut ann);
    ann.remove("parentItem");
    ann.insert("id".to_owned(), Value::String(key.to_owned()));
    ann.insert("dateModified".to_owned(), Value::String(modified.clone()));
    let encoded = serde_json::to_string(&ann)?;
    c.db.execute(
        "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET attachment_key = excluded.attachment_key, data = excluded.data, date_modified = excluded.date_modified",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(att.to_owned()),
            SqlValue::Text(encoded),
            SqlValue::Text(modified),
        ],
    )?;
    set_base(c.db, EntityType::Annotation, key, &dm_or_mod)?;
    c.report.applied += 1;
    Ok(())
}

fn deletion_blocked_by_children(c: &mut ApplyCtx<'_>, key: &str) -> CoreResult<bool> {
    if c.db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ? AND library_id = ?",
            &[SqlValue::Text(key.to_owned()), SqlValue::Integer(c.library_id)],
        )?
        .is_empty()
    {
        return Ok(false);
    }
    let kid_rows = c.db.query_rows(
        "SELECT key FROM items WHERE parent_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let kids: Vec<String> = kid_rows
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    let mut pending_kids = Vec::new();
    for k in &kids {
        if has_outbox(c.db, EntityType::Item, k)? {
            pending_kids.push(k.clone());
        }
    }
    let mut owners = Vec::with_capacity(1 + kids.len());
    owners.push(key.to_owned());
    owners.extend(kids);
    let owners_json = serde_json::to_string(&owners)?;
    let ann_rows = c.db.query_rows(
        "SELECT key FROM annotations WHERE attachment_key IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(owners_json)],
    )?;
    let mut pending_anns = Vec::new();
    for r in &ann_rows {
        if let Some(ak) = r.get_str("key") {
            if has_outbox(c.db, EntityType::Annotation, ak)? {
                pending_anns.push(ak.to_owned());
            }
        }
    }
    if pending_kids.is_empty() && pending_anns.is_empty() {
        return Ok(false);
    }
    let mut local_obj = local_version(c.db, EntityType::Item, key)?.unwrap_or_default();
    let mut pending_all = pending_kids;
    pending_all.extend(pending_anns);
    local_obj.insert(
        "pendingChildren".to_owned(),
        Value::Array(pending_all.into_iter().map(Value::String).collect()),
    );
    record_conflict(
        c.db,
        EntityType::Item,
        key,
        Some(&Value::Object(local_obj)),
        None,
        "local",
    )?;
    c.report.conflicts += 1;
    FOR_ZOTERO_ORG.is_new_there(c.db, EntityType::Item, key)?;
    c.db.execute(
        "INSERT INTO sync_outbox(type, key, op, library_id) VALUES('item', ?, 'upsert', ?) ON CONFLICT(type, key, op) DO NOTHING",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(c.library_id)],
    )?;
    Ok(true)
}

fn delete_remote(
    c: &mut ApplyCtx<'_>,
    mut entity_type: EntityType,
    key: &str,
) -> CoreResult<()> {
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
        let sql = format!(
            "SELECT 1 FROM {} WHERE key = ? AND library_id <> ?",
            entity_type.table_name()
        );
        if !c
            .db
            .query_rows(&sql, &[SqlValue::Text(key.to_owned()), SqlValue::Integer(c.library_id)])?
            .is_empty()
        {
            return Ok(());
        }
    } else if c
        .db
        .query_rows(
            "SELECT 1 FROM annotations a JOIN items i ON i.key = a.attachment_key WHERE a.key = ? AND i.library_id = ?",
            &[SqlValue::Text(key.to_owned()), SqlValue::Integer(c.library_id)],
        )?
        .is_empty()
    {
        return Ok(());
    }

    if entity_type == EntityType::Item && deletion_blocked_by_children(c, key)? {
        return Ok(());
    }
    if has_outbox(c.db, entity_type, key)? {
        if let Some(local) = local_version(c.db, entity_type, key)? {
            record_conflict(c.db, entity_type, key, Some(&Value::Object(local)), None, "local")?;
            c.report.conflicts += 1;
            FOR_ZOTERO_ORG.is_new_there(c.db, entity_type, key)?;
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
            if let Some(p) = parent_key {
                c.reindex.insert(p);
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
            let affected = c.db.query_rows(
                "WITH RECURSIVE d(key) AS (SELECT ? UNION ALL SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key)
                 SELECT DISTINCT ci.item_key FROM collection_items ci JOIN d ON d.key = ci.collection_key",
                &[SqlValue::Text(key.to_owned())],
            )?;
            keep_subcollections(c.db, key, |k| c.erased.contains(k) && !has_outbox(c.db, EntityType::Collection, k).unwrap_or(true))?;
            let changes = c.db.execute(
                "DELETE FROM collections WHERE key = ? AND library_id = ?",
                &[SqlValue::Text(key.to_owned()), SqlValue::Integer(c.library_id)],
            )?;
            if changes == 0 {
                return Ok(());
            }
            for r in affected {
                if let Some(ik) = r.get_str("item_key") {
                    refresh_collections_json(c.db, ik)?;
                }
            }
            c.report.deleted += 1;
        }
    }
    Ok(())
}

/// Deleting a collection deletes what is in it. Takes out the subcollections that stay: those that the
/// other side did not delete, because they were made or moved here since, and those changed here.
pub(crate) fn keep_subcollections(db: &dyn SqlBackend, key: &str, goes: impl Fn(&str) -> bool) -> CoreResult<()> {
    let below = db.query_rows(
        "WITH RECURSIVE d(key, parent) AS (SELECT key, parent_key FROM collections WHERE parent_key = ?
            UNION SELECT c.key, c.parent_key FROM collections c JOIN d ON c.parent_key = d.key)
         SELECT key, parent FROM d",
        &[SqlValue::Text(key.to_owned())],
    )?;
    for row in &below {
        let (Some(child), Some(parent)) = (row.get_str("key"), row.get_str("parent")) else { continue };
        if !goes(child) && (parent == key || goes(parent)) {
            db.execute("UPDATE collections SET parent_key = NULL WHERE key = ?", &[SqlValue::Text(child.to_owned())])?;
        }
    }
    Ok(())
}

/// Applies changes read from zotero.org (or local Zotero) to one library (default: `1`).
#[allow(clippy::too_many_arguments)]
pub fn apply_changes(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    changes: &RemoteChanges,
    data_dir: &str,
    library_id: i64,
    files_config: Option<&FilesConfig>,
    zotero_base: Option<&str>,
    now_override: Option<&str>,
) -> CoreResult<ApplyReport> {
    let mut report = ApplyReport::default();
    let upserts: Vec<&RemoteUpsert> = changes
        .upserts
        .iter()
        .filter(|u| valid_key(&u.key))
        .collect();
    let deletes: Vec<&RemoteDelete> = changes
        .deletes
        .iter()
        .filter(|d| valid_key(&d.key))
        .collect();
    report.skipped += changes.upserts.len() - upserts.len();

    let mut batch_items = HashSet::new();
    let mut batch_collections = HashSet::new();
    let mut batch_parent = HashMap::new();
    for u in &upserts {
        match u.entity_type {
            EntityType::Item => {
                if !in_other_library(db, "items", &u.key, library_id)? {
                    batch_items.insert(u.key.clone());
                    let p = u
                        .data
                        .get("parentItem")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    batch_parent.insert(u.key.clone(), p);
                }
            }
            EntityType::Collection => {
                if !in_other_library(db, "collections", &u.key, library_id)? {
                    batch_collections.insert(u.key.clone());
                }
            }
            EntityType::Annotation => {}
        }
    }

    let now = resolve_now_iso(db, now_override);
    let mut c = ApplyCtx {
        db,
        fs,
        library_id,
        data_dir,
        files_config: files_config.cloned().unwrap_or_default(),
        zotero_base,
        now,
        report,
        reindex: HashSet::new(),
        unindex: Vec::new(),
        batch_items,
        batch_collections,
        batch_parent,
        deferred: HashSet::new(),
        erased: deletes.iter().filter(|d| d.entity_type == EntityType::Collection).map(|d| d.key.clone()).collect(),
        linked: library_id == USER_LIBRARY && is_linked(db)?,
    };

    db.begin_transaction()?;
    let tx_res: CoreResult<Option<IndexLater>> = (|| {
        db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        db.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let inner_res: CoreResult<()> = (|| {
            FOR_ZOTERO_ORG.keep_members(db, &c.erased)?;
            for key in &changes.unlisted {
                FOR_ZOTERO_ORG.send_again(db, key)?;
            }
            for u in &upserts {
                if u.entity_type == EntityType::Collection {
                    let id = Some((u.entity_type, u.key.as_str()));
                    safely(&mut c, id, |ctx| upsert_collection(ctx, &u.key, &u.data, &u.date_modified))?;
                }
            }
            break_collection_loops(&mut c)?;
            for u in &upserts {
                if u.entity_type == EntityType::Item {
                    let id = Some((u.entity_type, u.key.as_str()));
                    safely(&mut c, id, |ctx| upsert_item(ctx, &u.key, &u.data, &u.date_modified))?;
                }
            }
            for (collection, items) in &changes.members {
                let added = db.query_rows(
                    "SELECT i.key FROM items i JOIN collections c ON c.key = ?1 AND c.library_id = i.library_id
                     WHERE i.key IN (SELECT value FROM json_each(?2)) AND i.library_id = ?3 AND i.parent_key IS NULL",
                    &[
                        SqlValue::Text(collection.clone()),
                        SqlValue::Text(serde_json::to_string(items)?),
                        SqlValue::Integer(library_id),
                    ],
                )?;
                for key in added.iter().filter_map(|row| row.get_str("key")) {
                    db.execute(
                        "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                        &[SqlValue::Text(collection.clone()), SqlValue::Text(key.to_owned())],
                    )?;
                    refresh_collections_json(db, key)?;
                }
            }
            db.execute(
                "DELETE FROM items WHERE parent_key IS NOT NULL AND parent_key NOT IN (SELECT key FROM items)",
                &[],
            )?;
            let batch_items_json =
                serde_json::to_string(&c.batch_items.iter().collect::<Vec<_>>())?;
            db.execute(
                "DELETE FROM items WHERE key IN (SELECT value FROM json_each(?)) AND parent_key IN (SELECT key FROM items WHERE parent_key IS NOT NULL)",
                &[SqlValue::Text(batch_items_json)],
            )?;
            for u in &upserts {
                if u.entity_type == EntityType::Annotation {
                    let id = Some((u.entity_type, u.key.as_str()));
                    safely(&mut c, id, |ctx| upsert_annotation(ctx, &u.key, &u.data, &u.date_modified))?;
                }
            }
            for kind in [EntityType::Annotation, EntityType::Item, EntityType::Collection] {
                for d in deletes.iter().filter(|d| d.entity_type == kind) {
                    if !safely(&mut c, None, |ctx| delete_remote(ctx, d.entity_type, &d.key))? {
                        c.report.undeleted.push(FailedEntity {
                            entity_type: d.entity_type,
                            key: d.key.clone(),
                        });
                    }
                }
            }
            Ok(())
        })();
        // A flag that stays would keep every later edit from being queued: rather undo it all.
        inner_res?;
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;

        // Report unapplied objects for retry
        let erased: HashSet<(EntityType, &str)> = deletes
            .iter()
            .map(|d| (d.entity_type, d.key.as_str()))
            .collect();
        let mut failed = Vec::new();
        for u in &upserts {
            if erased.contains(&(u.entity_type, u.key.as_str())) {
                continue;
            }
            // A deferred write stays queued even when an older local copy exists: the remote
            // version was not applied, so it must be fetched again once its prerequisite arrives.
            let deferred = c.deferred.contains(&(u.entity_type, u.key.clone()));
            if !deferred {
                let sql = format!("SELECT 1 FROM {} WHERE key = ?", u.entity_type.table_name());
                if !db
                    .query_rows(&sql, &[SqlValue::Text(u.key.clone())])?
                    .is_empty()
                {
                    continue;
                }
                if has_outbox(db, u.entity_type, &u.key)? {
                    continue;
                }
            }
            failed.push(FailedEntity {
                entity_type: u.entity_type,
                key: u.key.clone(),
            });
        }
        if !failed.is_empty() {
            c.report.failed = Some(failed);
        }

        // Saved together with the changes: a version that is recorded says that its change is here.
        let failed: HashSet<(EntityType, &str)> = c.report.failed.iter().flatten()
            .map(|f| (f.entity_type, f.key.as_str()))
            .collect();
        for v in &changes.versions {
            if failed.contains(&(v.entity_type, v.key.as_str())) {
                continue;
            }
            let here = match library_of(db, v.entity_type, &v.key)? {
                Some(library) => library == library_id,
                // Deleted here, which zotero.org has yet to hear.
                None => has_outbox(db, v.entity_type, &v.key)?,
            };
            if here {
                write_version(db, v)?;
            }
        }

        for rowid in &c.unindex {
            db.execute("DELETE FROM search WHERE rowid = ?", &[SqlValue::Integer(*rowid)])?;
        }
        if c.reindex.is_empty() { Ok(None) } else { IndexLater::note(db).map(Some) }
    })();
    let later = match tx_res {
        Ok(later) => {
            db.commit()?;
            later
        }
        Err(e) => {
            let _ = db.rollback();
            return Err(e);
        }
    };
    if let Some(later) = later {
        let keys: Vec<&str> = c.reindex.iter().map(String::as_str).collect();
        // The changes are saved, so the sync goes on. The next start of Zinc checks the index.
        if let Err(err) = later.index(db, &keys) {
            eprintln!("zn-sync: could not index what was synced: {err}");
        }
    }

    Ok(c.report)
}

// ---------------------------------------------------------------- websync pull

/// In `sync_state`: collections deleted here that Zotero on this computer brought back. Their papers
/// have to be asked from zotero.org too.
const FOLDERS_BACK: &str = "web_folders_back";

fn folders_back(db: &dyn SqlBackend) -> CoreResult<Vec<String>> {
    let list = get_state(db, FOLDERS_BACK)?;
    Ok(list.and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_default())
}

pub(crate) fn note_folder_back(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    let mut list = folders_back(db)?;
    list.push(key.to_owned());
    set_state(db, FOLDERS_BACK, Some(&serde_json::to_string(&list)?))
}

fn retry_name(library_id: i64) -> String {
    if library_id == 1 {
        "web_retry".to_owned()
    } else {
        format!("web_retry_lib{library_id}")
    }
}

pub fn retry_keys(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<FailedEntity>> {
    let raw = get_state(db, &retry_name(library_id))?.unwrap_or_else(|| "[]".to_owned());
    let Ok(list) = serde_json::from_str::<Vec<FailedEntity>>(&raw) else {
        return Ok(Vec::new());
    };
    Ok(list)
}

fn set_retry(db: &dyn SqlBackend, library_id: i64, list: &[FailedEntity]) -> CoreResult<()> {
    if list.is_empty() {
        set_state(db, &retry_name(library_id), None)
    } else {
        let json = serde_json::to_string(list)?;
        set_state(db, &retry_name(library_id), Some(&json))
    }
}

fn library_of(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<Option<i64>> {
    let rows = match entity_type {
        EntityType::Annotation => db.query_rows(
            "SELECT i.library_id AS lib FROM annotations a JOIN items i ON i.key = a.attachment_key WHERE a.key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?,
        EntityType::Item => db.query_rows(
            "SELECT library_id AS lib FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?,
        EntityType::Collection => db.query_rows(
            "SELECT library_id AS lib FROM collections WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?,
    };
    Ok(rows.first().and_then(|r| r.get_i64("lib")))
}

pub fn known_versions(
    db: &dyn SqlBackend,
    entity_type: EntityType,
) -> CoreResult<HashMap<String, i64>> {
    let rows = db.query_rows(
        "SELECT key, version FROM websync_versions WHERE type = ?",
        &[SqlValue::Text(entity_type.as_str().to_owned())],
    )?;
    let mut map = HashMap::with_capacity(rows.len());
    for r in rows {
        if let (Some(k), Some(v)) = (r.get_str("key"), r.get_i64("version")) {
            map.insert(k.to_owned(), v);
        }
    }
    Ok(map)
}

pub(crate) fn write_version(db: &dyn SqlBackend, record: &VersionRecord) -> CoreResult<()> {
    db.execute(
        "INSERT INTO websync_versions(type, key, version) VALUES(?, ?, ?) ON CONFLICT(type, key) DO UPDATE SET version = excluded.version",
        &[
            SqlValue::Text(record.entity_type.as_str().to_owned()),
            SqlValue::Text(record.key.clone()),
            SqlValue::Integer(record.version),
        ],
    )?;
    Ok(())
}

pub fn forget_versions(db: &dyn SqlBackend, rows: &[KeyRecord]) -> CoreResult<()> {
    if rows.is_empty() {
        return Ok(());
    }
    db.begin_transaction()?;
    let res: CoreResult<()> = (|| {
        for r in rows {
            db.execute(
                "DELETE FROM websync_versions WHERE type = ? AND key = ?",
                &[
                    SqlValue::Text(r.entity_type.as_str().to_owned()),
                    SqlValue::Text(r.key.clone()),
                ],
            )?;
        }
        Ok(())
    })();
    match res {
        Ok(()) => db.commit(),
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

enum PullAttempt {
    Done(PullResult),
    VersionChanged,
}

fn get_json<T: serde::de::DeserializeOwned>(
    ctx: &PullContext<'_>,
    path: &str,
    query: BTreeMap<String, String>,
    expected_lib_v: Option<i64>,
) -> CoreResult<Result<(T, i64), ()>> {
    let res = ctx.client.request(
        ctx.http,
        "GET",
        path,
        RequestInitEx {
            query,
            ..Default::default()
        },
    )?;
    read_json(&res, expected_lib_v)
}

/// The body and the library version of an answer, or `Err` when that is not the expected version.
fn read_json<T: serde::de::DeserializeOwned>(
    res: &HttpResponse,
    expected_lib_v: Option<i64>,
) -> CoreResult<Result<(T, i64), ()>> {
    if !is_ok_status(res.status) {
        return Err(failure(res));
    }
    let version = library_version(res).unwrap_or(0);
    if expected_lib_v.is_some_and(|expected| version != expected) {
        return Ok(Err(()));
    }
    Ok(Ok((serde_json::from_slice(&res.body)?, version)))
}

/// Fetches the objects with these keys, several requests at a time. `on_objects` gets the objects
/// of each request with the number of keys that were asked for. Returns `false` when the library
/// changed meanwhile.
fn fetch_objects(
    ctx: &PullContext<'_>,
    path: &str,
    key_param: &str,
    keys: &[String],
    lib_v: i64,
    mut on_objects: impl FnMut(Vec<RemoteEnvelope>, usize),
) -> CoreResult<bool> {
    for group in keys.chunks(BATCH * ctx.client.concurrency()) {
        let queries = group
            .chunks(BATCH)
            .map(|batch| {
                let mut q = BTreeMap::from([(key_param.to_owned(), batch.join(","))]);
                if key_param == "itemKey" {
                    q.insert("includeTrashed".to_owned(), "1".to_owned());
                }
                q
            })
            .collect();
        for (batch, res) in group.chunks(BATCH).zip(ctx.client.get_all(ctx.http, path, queries)?) {
            let Ok((objects, _)) = read_json(&res, Some(lib_v))? else {
                return Ok(false);
            };
            on_objects(objects, batch.len());
        }
    }
    Ok(true)
}

#[derive(Debug, Default, Deserialize)]
struct DeletedResp {
    #[serde(default)]
    items: Vec<String>,
    #[serde(default)]
    collections: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RemoteEnvelope {
    key: Option<String>,
    version: Option<i64>,
    #[serde(default)]
    data: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum VersionsWire {
    Map(BTreeMap<String, i64>),
    Empty([(); 0]),
}

/// Parse a Zotero `format=versions` JSON response. Zotero's PHP API encodes an empty associative
/// array as `[]` instead of `{}`; accept `[]` as an empty map while rejecting non-empty arrays.
fn parse_versions_map(body: &str) -> Result<BTreeMap<String, i64>, serde_json::Error> {
    match serde_json::from_str::<VersionsWire>(body)? {
        VersionsWire::Map(map) => Ok(map),
        VersionsWire::Empty([]) => Ok(BTreeMap::new()),
    }
}

fn get_versions_map(
    ctx: &PullContext<'_>,
    path: &str,
    query: BTreeMap<String, String>,
    expected_lib_v: Option<i64>,
) -> CoreResult<Result<(BTreeMap<String, i64>, i64), ()>> {
    let res = ctx.client.request(
        ctx.http,
        "GET",
        path,
        RequestInitEx {
            query,
            ..Default::default()
        },
    )?;
    if !is_ok_status(res.status) {
        return Err(failure(&res));
    }
    let version = library_version(&res).unwrap_or(0);
    if let Some(expected) = expected_lib_v
        && version != expected
    {
        return Ok(Err(()));
    }
    let body = std::str::from_utf8(&res.body)
        .map_err(|e| CoreError::Io(format!("invalid UTF-8 in versions response: {e}")))?;
    let parsed = parse_versions_map(body)?;
    Ok(Ok((parsed, version)))
}

fn attempt(ctx: &PullContext<'_>) -> CoreResult<PullAttempt> {
    let db = ctx.db;
    let ref_lib = ctx
        .ref_lib
        .clone()
        .unwrap_or_else(|| user_ref(ctx.user_id));
    let since = web_versions(db, ref_lib.id)?.pull;
    let u = &ref_lib.prefix;

    let mut q_items = BTreeMap::new();
    q_items.insert("since".to_owned(), since.to_string());
    q_items.insert("format".to_owned(), "versions".to_owned());
    q_items.insert("includeTrashed".to_owned(), "1".to_owned());
    let (iv_map, lib_v) = match get_versions_map(ctx, &format!("{u}/items"), q_items, None)? {
        Ok(v) => v,
        Err(()) => return Ok(PullAttempt::VersionChanged),
    };

    let mut q_colls = BTreeMap::new();
    q_colls.insert("since".to_owned(), since.to_string());
    q_colls.insert("format".to_owned(), "versions".to_owned());
    let (cv_map, _) =
        match get_versions_map(ctx, &format!("{u}/collections"), q_colls, Some(lib_v))? {
            Ok(v) => v,
            Err(()) => return Ok(PullAttempt::VersionChanged),
        };

    let deleted = if since > 0 {
        let mut q_del = BTreeMap::new();
        q_del.insert("since".to_owned(), since.to_string());
        match get_json::<DeletedResp>(ctx, &format!("{u}/deleted"), q_del, Some(lib_v))? {
            Ok((d, _)) => d,
            Err(()) => return Ok(PullAttempt::VersionChanged),
        }
    } else {
        DeletedResp::default()
    };

    let known_items = known_versions(db, EntityType::Item)?;
    let known_ann = known_versions(db, EntityType::Annotation)?;
    let known_coll = known_versions(db, EntityType::Collection)?;
    let retry = retry_keys(db, ref_lib.id)?;

    let mut item_keys_set = HashSet::new();
    let mut item_keys = Vec::new();
    for (k, v) in &iv_map {
        let known = known_items.get(k).or_else(|| known_ann.get(k)).copied().unwrap_or(-1);
        if known < *v && item_keys_set.insert(k.clone()) {
            item_keys.push(k.clone());
        }
    }
    let mut coll_keys_set = HashSet::new();
    let mut coll_keys = Vec::new();
    for (k, v) in &cv_map {
        let known = known_coll.get(k).copied().unwrap_or(-1);
        if known < *v && coll_keys_set.insert(k.clone()) {
            coll_keys.push(k.clone());
        }
    }
    for r in retry {
        if r.entity_type == EntityType::Collection {
            if coll_keys_set.insert(r.key.clone()) {
                coll_keys.push(r.key);
            }
        } else if item_keys_set.insert(r.key.clone()) {
            item_keys.push(r.key);
        }
    }

    // What is in a deleted folder here can be elsewhere on zotero.org, or gone with the folder.
    let mut inside = Vec::new();
    for folder in &deleted.collections {
        let below = db.query_rows(
            "WITH RECURSIVE d(key) AS (SELECT key FROM collections WHERE parent_key = ?1 AND library_id = ?2
                UNION SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key)
             SELECT key FROM d",
            &[SqlValue::Text(folder.clone()), SqlValue::Integer(ref_lib.id)],
        )?;
        for key in below.iter().filter_map(|row| row.get_str("key")) {
            if !deleted.collections.iter().any(|k| k == key) && coll_keys_set.insert(key.to_owned()) {
                coll_keys.push(key.to_owned());
                inside.push(key.to_owned());
            }
        }
    }

    let now = resolve_now_iso(db, ctx.now_iso);
    let mut changes = RemoteChanges::default();

    let total = item_keys.len() + coll_keys.len();
    let mut done = 0;
    let mut received = |n: usize| {
        done += n;
        if total > 0 {
            ctx.client.report(SyncStep::ReceivingLibrary { done, total });
        }
    };
    received(0);

    let complete = fetch_objects(ctx, &format!("{u}/items"), "itemKey", &item_keys, lib_v, |objs, asked| {
        for o in objs {
            let version = o
                .version
                .or_else(|| o.data.get("version").and_then(Value::as_i64))
                .unwrap_or(0);
            let key = o
                .data
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(o.key)
                .unwrap_or_default();
            let mut data = o.data;
            data.insert("key".to_owned(), Value::String(key.clone()));
            data.insert("version".to_owned(), Value::Number(version.into()));
            let is_ann = data.get("itemType").and_then(Value::as_str) == Some("annotation");
            let entity_type = if is_ann {
                EntityType::Annotation
            } else {
                EntityType::Item
            };
            let date_modified = data
                .get("dateModified")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| now.clone());
            let final_data = if is_ann {
                annotation_from_remote(&data)
            } else {
                data
            };
            changes.upserts.push(RemoteUpsert {
                entity_type,
                key: key.clone(),
                data: final_data,
                date_modified,
            });
            changes.versions.push(VersionRecord {
                entity_type,
                key,
                version,
            });
        }
        received(asked);
    })?;
    if !complete {
        return Ok(PullAttempt::VersionChanged);
    }

    let complete = fetch_objects(ctx, &format!("{u}/collections"), "collectionKey", &coll_keys, lib_v, |objs, asked| {
        for o in objs {
            let version = o
                .version
                .or_else(|| o.data.get("version").and_then(Value::as_i64))
                .unwrap_or(0);
            let key = o
                .data
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(o.key)
                .unwrap_or_default();
            let mut coll = Map::new();
            coll.insert("key".to_owned(), Value::String(key.clone()));
            coll.insert(
                "name".to_owned(),
                o.data.get("name").cloned().unwrap_or(Value::Null),
            );
            let parent_val = match o.data.get("parentCollection") {
                Some(v) if value_truthy(Some(v)) => v.clone(),
                _ => Value::Bool(false),
            };
            coll.insert("parentCollection".to_owned(), parent_val);
            coll.insert("version".to_owned(), Value::Number(version.into()));
            changes.upserts.push(RemoteUpsert {
                entity_type: EntityType::Collection,
                key: key.clone(),
                data: coll,
                date_modified: now.clone(),
            });
            changes.versions.push(VersionRecord {
                entity_type: EntityType::Collection,
                key,
                version,
            });
        }
        received(asked);
    })?;
    if !complete {
        return Ok(PullAttempt::VersionChanged);
    }

    inside.retain(|key| !changes.upserts.iter().any(|u| u.entity_type == EntityType::Collection && u.key == *key));
    changes.unlisted = inside;

    // zotero.org has the papers of a collection that comes back, and does not send them by itself.
    let mut back = folders_back(db)?;
    for key in &coll_keys {
        if !back.contains(key) && FOR_ZOTERO_ORG.deleted_here(db, EntityType::Collection, key)? {
            back.push(key.clone());
        }
    }
    for key in &back {
        let query = BTreeMap::from([
            ("format".to_owned(), "keys".to_owned()),
            ("includeTrashed".to_owned(), "1".to_owned()),
        ]);
        let path = format!("{u}/collections/{key}/items/top");
        let res = ctx.client.request(ctx.http, "GET", &path, RequestInitEx { query, ..Default::default() })?;
        if res.status == 404 {
            continue;
        }
        if !is_ok_status(res.status) {
            return Err(failure(&res));
        }
        if library_version(&res) != Some(lib_v) {
            return Ok(PullAttempt::VersionChanged);
        }
        let items = String::from_utf8_lossy(&res.body).split_whitespace().map(str::to_owned).collect();
        changes.members.insert(key.clone(), items);
    }

    let mut gone = Vec::new();
    for key in deleted.items {
        let is_ann = library_of(db, EntityType::Annotation, &key)? == Some(ref_lib.id);
        let entity_type = if is_ann {
            EntityType::Annotation
        } else {
            EntityType::Item
        };
        gone.push(KeyRecord { entity_type, key });
    }
    for key in deleted.collections {
        gone.push(KeyRecord {
            entity_type: EntityType::Collection,
            key,
        });
    }
    if ref_lib.id == USER_LIBRARY && is_linked(db)? && shares_account(db)? {
        // Zotero on this computer deletes them too. What is kept here is new to it again.
        for g in &gone {
            forget_in_zotero(db, g.entity_type.as_str(), &g.key)?;
        }
        for key in &changes.unlisted {
            forget_in_zotero(db, EntityType::Collection.as_str(), key)?;
        }
    }
    for g in &gone {
        changes.deletes.push(RemoteDelete {
            entity_type: g.entity_type,
            key: g.key.clone(),
        });
    }

    let has_changes = !changes.upserts.is_empty() || !changes.deletes.is_empty();
    if has_changes {
        ctx.client.report(SyncStep::SavingLibrary { total: changes.versions.len() });
    }
    let report = apply_changes(
        db,
        ctx.fs,
        &changes,
        ctx.data_dir,
        ref_lib.id,
        ctx.files_config,
        ctx.zotero_base,
        ctx.now_iso,
    )?;

    if ref_lib.id == USER_LIBRARY {
        set_state(db, FOLDERS_BACK, None)?;
    }
    let mut to_forget = Vec::new();
    for g in &gone {
        let lib = library_of(db, g.entity_type, &g.key)?;
        if (lib.is_none() || lib == Some(ref_lib.id))
            && !report.undeleted.iter().any(|f| f.key == g.key)
        {
            to_forget.push(g.clone());
        }
    }
    forget_versions(db, &to_forget)?;
    // An attachment that is kept here is new to zotero.org, and so is its file.
    without_outbox(db, || {
        for g in to_forget.iter().filter(|g| g.entity_type == EntityType::Item) {
            db.execute(
                "UPDATE items SET data = json_remove(data, '$.md5', '$.mtime') WHERE key = ? AND item_type = 'attachment'",
                &[SqlValue::Text(g.key.clone())],
            )?;
            set_state(db, &format!("web_file_md5:{}", g.key), None)?;
        }
        Ok(())
    })?;

    set_retry(db, ref_lib.id, report.failed.as_deref().unwrap_or(&[]))?;
    // `/deleted` lists only what was erased after `since`: keep it where it was until every
    // deletion has been applied, so the next pull is told about the rest again.
    let pulled = report.undeleted.is_empty().then_some(lib_v);
    set_web_versions(db, ref_lib.id, pulled, Some(lib_v))?;
    if has_changes {
        ctx.client.report(SyncStep::LibrarySaved);
    }

    Ok(PullAttempt::Done(PullResult {
        applied: report.applied,
        skipped: report.skipped,
        conflicts: report.conflicts,
        deleted: report.deleted,
        collisions: report.collisions,
        failed: report.failed,
        library_version: lib_v,
        fetched: changes.versions.len(),
    }))
}

/// One full pull. Restarts from the old version when the library changes under it.
pub fn pull_once(ctx: &PullContext<'_>) -> CoreResult<PullResult> {
    if ctx.ref_lib.as_ref().is_none_or(|r| r.id == USER_LIBRARY) && !is_linked(ctx.db)? {
        // My Library now holds objects that Zotero on this computer may never have had.
        set_state(ctx.db, ZOTERO_LOCAL_SOURCE_KEY, None)?;
    }
    // Libraries synced before paths were recorded: a synced item with nothing queued is as it was.
    ctx.db.execute(
        "INSERT OR IGNORE INTO sync_state(name, value)
         SELECT ?1 || a.item_key, a.path FROM attachments a
         JOIN websync_versions v ON v.type = 'item' AND v.key = a.item_key
         WHERE a.link_mode = 'linked_file' AND a.path <> ''
           AND NOT EXISTS (SELECT 1 FROM sync_outbox o WHERE o.type = 'item' AND o.key = a.item_key)",
        &[SqlValue::Text(LINK_PATH_PREFIX.to_owned())],
    )?;
    for _ in 0..MAX_RESTARTS {
        match attempt(ctx)? {
            PullAttempt::Done(res) => return Ok(res),
            PullAttempt::VersionChanged => continue,
        }
    }
    // Not `Io`: the connection is fine, so the other libraries can still sync.
    Err(CoreError::http(
        409,
        "the library on zotero.org kept changing during the pull; will retry",
    ))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;
    use zn_base::traits::{HttpRequest, HttpResponse};
    use crate::websync::client::ClientOptions;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    struct TestHttp {
        handler: Box<dyn Fn(&HttpRequest) -> HttpResponse + Send + Sync>,
    }

    impl HttpBackend for TestHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            Ok((self.handler)(&req))
        }
    }

    #[test]
    fn ms_reads_both_date_forms() {
        assert_eq!(ms(Some("2026-06-01T10:00:00Z")), 1_780_308_000_000);
        assert_eq!(ms(Some("2026-06-01 10:00:00")), 1_780_308_000_000);
        assert_eq!(ms(Some("invalid")), 0);
        assert_eq!(ms(None), 0);
    }

    /// Passes everything on to the library, records the transactions and what they put into the
    /// index, and can refuse the latter.
    struct Watched<'a> {
        db: &'a RusqliteBackend,
        log: std::cell::RefCell<String>,
        no_index: bool,
    }

    impl SqlBackend for Watched<'_> {
        fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<zn_base::traits::SqlRow>> {
            self.db.query_rows(sql, params)
        }
        fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
            if sql.starts_with("INSERT INTO search(") {
                if self.no_index {
                    return Err(CoreError::Sql("stopped".into()));
                }
                self.log.borrow_mut().push('i');
            }
            self.db.execute(sql, params)
        }
        fn execute_batch(&self, sql: &str) -> CoreResult<()> {
            if sql == "COMMIT" {
                self.log.borrow_mut().push(' ');
            }
            self.db.execute_batch(sql)
        }
        fn last_insert_rowid(&self) -> CoreResult<i64> {
            self.db.last_insert_rowid()
        }
    }

    fn watch(db: &RusqliteBackend, no_index: bool) -> Watched<'_> {
        Watched { db, log: Default::default(), no_index }
    }

    /// `items` as (key, parent or "", title or note) arrive from zotero.org at `version`.
    fn pull_items(db: &dyn SqlBackend, version: i64, items: &[(&str, &str, &str)]) {
        let date = format!("2026-06-{version:02}T10:00:00Z");
        let upserts = items
            .iter()
            .map(|(key, parent, text)| {
                let data = if parent.is_empty() {
                    json!({ "key": key, "version": version, "itemType": "book", "title": text })
                } else {
                    json!({ "key": key, "version": version, "itemType": "note", "parentItem": parent, "note": text })
                };
                RemoteUpsert {
                    entity_type: EntityType::Item,
                    key: (*key).into(),
                    data: data.as_object().unwrap().clone(),
                    date_modified: date.clone(),
                }
            })
            .collect();
        let changes = RemoteChanges { upserts, ..Default::default() };
        let report = apply_changes(db, &NativeFs, &changes, "/tmp", 1, None, None, None).unwrap();
        assert_eq!(report.applied, items.len());
    }

    fn found(db: &RusqliteBackend, word: &str) -> Vec<String> {
        let hits = zn_search::search::fts::search_items(db, word, Default::default()).unwrap().hits;
        hits.into_iter().map(|hit| hit.key).collect()
    }

    #[test]
    fn papers_from_zotero_org_are_found_past_a_broken_one() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        pull_items(&db, 1, &[("ITEM0001", "", "quokka"), ("ITEM0002", "", "wombat"), ("NOTE0001", "ITEM0002", "<p>numbat</p>")]);
        assert_eq!(found(&db, "quokka"), ["ITEM0001"]);
        assert_eq!(found(&db, "numbat"), ["ITEM0002"], "a note is found with its paper");

        db.execute("UPDATE items SET data = 'broken' WHERE key = 'ITEM0002'", &[]).unwrap();
        pull_items(&db, 2, &[("NOTE0002", "ITEM0002", "<p>dunnart</p>"), ("ITEM0001", "", "bilby"), ("ITEM0003", "", "potoroo")]);
        assert_eq!(found(&db, "bilby"), ["ITEM0001"]);
        assert_eq!(found(&db, "potoroo"), ["ITEM0003"]);
        assert!(found(&db, "quokka").is_empty(), "the old title is gone");
    }

    #[test]
    fn a_sync_stopped_before_indexing_is_finished_by_the_check_at_the_next_start() {
        use zn_search::search::repair::{Repair, is_done, repair};
        struct Start;
        impl Repair for Start {
            type Writing = ();
            fn begin_write(&self) {}
            fn pause(&self, _: std::time::Duration) -> bool {
                true
            }
        }
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        repair(&db, &Start).unwrap();
        assert!(is_done(&db).unwrap());
        pull_items(&watch(&db, true), 1, &[("ITEM0001", "", "quokka")]);
        assert_eq!(db.query_rows("SELECT key FROM items", &[]).unwrap().len(), 1, "the sync itself is saved");
        assert!(found(&db, "quokka").is_empty());
        // The next sync does not hide that something is left to do.
        pull_items(&db, 2, &[("ITEM0002", "", "wombat")]);
        assert_eq!(found(&db, "wombat"), ["ITEM0002"]);
        assert!(!is_done(&db).unwrap());
        assert!(repair(&db, &Start).unwrap().finished);
        assert_eq!(found(&db, "quokka"), ["ITEM0001"]);
        assert!(is_done(&db).unwrap());
    }

    #[test]
    fn a_large_sync_indexes_in_short_transactions_after_its_changes_are_saved() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let keys: Vec<String> = (0..90).map(|i| format!("ITEM{i:04}")).collect();
        let items: Vec<_> = keys.iter().map(|key| (key.as_str(), "", "quokka")).collect();
        let watched = watch(&db, false);
        pull_items(&watched, 1, &items);
        let log = watched.log.take();
        let transactions: Vec<usize> = log.trim_end().split(' ').map(str::len).collect();
        assert_eq!(transactions[0], 0, "nothing is indexed while the changes are saved: {log}");
        assert_eq!(transactions.iter().sum::<usize>(), 90);
        assert!(transactions.iter().all(|items| *items <= 20), "{log}");
        // What did not change for the index is not written again.
        let watched = watch(&db, false);
        pull_items(&watched, 2, &items);
        assert!(!watched.log.take().contains('i'));
    }

    /// A library with ITEM0001 as zotero.org has it at version 1, then changed here by `edits`.
    fn edited_library(edits: &[&str]) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute("INSERT INTO collections(key, name) VALUES('COLL0001', 'One')", &[]).unwrap();
        assert_eq!(pull_item(&db, 1, "2026-06-01T10:00:00Z", json!({})), 0);
        db.execute("DELETE FROM sync_outbox", &[]).unwrap();
        for edit in edits {
            assert!(db.execute(edit, &[]).unwrap() > 0, "{edit}");
        }
        assert!(has_outbox(&db, EntityType::Item, "ITEM0001").unwrap());
        db
    }

    /// zotero.org's version of ITEM0001 arrives with `changes`. Returns the number of conflicts.
    fn pull_item(db: &RusqliteBackend, version: i64, date: &str, changes: Value) -> usize {
        let mut data = json!({
            "key": "ITEM0001", "version": version, "itemType": "book", "title": "Server",
            "publisher": "Old", "tags": [{ "tag": "a" }], "collections": [], "dateModified": date
        });
        for (field, value) in changes.as_object().unwrap() {
            data[field] = value.clone();
        }
        let changes = RemoteChanges {
            upserts: vec![RemoteUpsert {
                entity_type: EntityType::Item,
                key: "ITEM0001".into(),
                data: data.as_object().unwrap().clone(),
                date_modified: date.into(),
            }],
            deletes: vec![],
            ..Default::default()
        };
        let report = apply_changes(db, &NativeFs, &changes, "/tmp", 1, None, None, None).unwrap();
        let row = VersionRecord { entity_type: EntityType::Item, key: "ITEM0001".into(), version };
        write_version(db, &row).unwrap();
        report.conflicts
    }

    const TITLE_EDIT: &str = "UPDATE items SET data = json_set(data, '$.title', 'Here'),
        date_modified = '2026-06-02T10:00:00Z' WHERE key = 'ITEM0001'";

    /// Zotero does not change "date modified" when it files an item in a collection or trashes it.
    #[test]
    fn changes_on_both_sides_are_combined() {
        let db = edited_library(&[TITLE_EDIT, "INSERT INTO item_tags(item_key, tag) VALUES('ITEM0001', 'mine')"]);
        let theirs = json!({
            "collections": ["COLL0001"], "deleted": 1, "publisher": "New",
            "tags": [{ "tag": "a" }, { "tag": "theirs" }]
        });
        assert_eq!(pull_item(&db, 2, "2026-06-01T10:00:00Z", theirs), 0);
        let here = local_version(&db, EntityType::Item, "ITEM0001").unwrap().unwrap();
        assert_eq!(here["title"], "Here");
        assert_eq!(here["publisher"], "New");
        assert_eq!(here["collections"], json!(["COLL0001"]));
        assert_eq!(here["deleted"], 1);
        let mut tags: Vec<_> = here["tags"].as_array().unwrap().iter().map(|t| t["tag"].as_str().unwrap()).collect();
        tags.sort_unstable();
        assert_eq!(tags, ["a", "mine", "theirs"]);
        assert!(has_outbox(&db, EntityType::Item, "ITEM0001").unwrap(), "our part is still sent");
        // What zotero.org has now is what the next change is compared with.
        let base = FOR_ZOTERO_ORG.pristine(&db, EntityType::Item, "ITEM0001").unwrap().unwrap();
        assert_eq!(base["title"], "Server");
        assert_eq!(base["publisher"], "New");
    }

    #[test]
    fn only_a_field_changed_on_both_sides_is_a_conflict() {
        for (date, title, resolved) in [
            ("2026-06-01T12:00:00Z", "Here", "local"),
            ("2026-06-03T10:00:00Z", "There", "remote"),
        ] {
            let db = edited_library(&[TITLE_EDIT]);
            assert_eq!(pull_item(&db, 2, date, json!({ "title": "There", "publisher": "New" })), 1);
            let here = local_version(&db, EntityType::Item, "ITEM0001").unwrap().unwrap();
            assert_eq!(here["title"], title);
            assert_eq!(here["publisher"], "New", "the other fields are combined");
            let rows = db.query_rows("SELECT local, remote, resolved FROM sync_conflicts", &[]).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get_str("resolved"), Some(resolved));
            for (side, title) in [("local", "Here"), ("remote", "There")] {
                let version: Value = serde_json::from_str(rows[0].get_str(side).unwrap()).unwrap();
                assert_eq!(version["title"], title);
                assert_eq!(version["publisher"], "New");
            }
            assert_eq!(has_outbox(&db, EntityType::Item, "ITEM0001").unwrap(), resolved == "local");
        }
    }

    /// Changes from before Zinc stored the last synced version have nothing to compare with.
    #[test]
    fn an_old_unsent_change_keeps_what_was_filed_on_the_server() {
        let db = edited_library(&[TITLE_EDIT]);
        db.execute("DELETE FROM sync_pristine", &[]).unwrap();
        assert_eq!(pull_item(&db, 2, "2026-06-01T10:00:00Z", json!({ "collections": ["COLL0001"] })), 0);
        let here = local_version(&db, EntityType::Item, "ITEM0001").unwrap().unwrap();
        assert_eq!((&here["title"], &here["collections"]), (&json!("Here"), &json!(["COLL0001"])));
    }

    #[test]
    fn the_last_synced_version_is_kept_only_while_a_change_waits() {
        let db = edited_library(&[TITLE_EDIT, "UPDATE items SET data = json_set(data, '$.publisher', 'Mine')"]);
        let base = FOR_ZOTERO_ORG.pristine(&db, EntityType::Item, "ITEM0001").unwrap().unwrap();
        assert_eq!((&base["title"], &base["publisher"]), (&json!("Server"), &json!("Old")));
        db.execute("DELETE FROM sync_outbox", &[]).unwrap();
        assert!(FOR_ZOTERO_ORG.pristine(&db, EntityType::Item, "ITEM0001").unwrap().is_none());
        // An item that zotero.org does not have is never compared.
        db.execute("DELETE FROM websync_versions", &[]).unwrap();
        db.execute(TITLE_EDIT, &[]).unwrap();
        assert!(FOR_ZOTERO_ORG.pristine(&db, EntityType::Item, "ITEM0001").unwrap().is_none());
    }

    #[test]
    fn pull_restarts_on_version_change_and_retries_orphans() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let step = Arc::new(Mutex::new(0usize));
        let step_c = Arc::clone(&step);

        let http = TestHttp {
            handler: Box::new(move |req| {
                let mut s = step_c.lock().unwrap();
                *s += 1;
                let mut headers = BTreeMap::new();
                if req.url.contains("/collections") {
                    let v = if *s <= 3 { "2" } else { "3" };
                    headers.insert("Last-Modified-Version".into(), v.into());
                    return HttpResponse {
                        status: 200,
                        headers,
                        body: b"{}".to_vec(),
                    };
                }
                if req.url.contains("format=versions") {
                    let v = if *s <= 3 { "2" } else { "3" };
                    headers.insert("Last-Modified-Version".into(), v.into());
                    let body = if *s <= 3 {
                        br#"{"ORPHAN01":2}"#.to_vec()
                    } else {
                        br#"{"ORPHAN01":2,"PARENT01":3}"#.to_vec()
                    };
                    return HttpResponse {
                        status: 200,
                        headers,
                        body,
                    };
                }
                // item fetch
                if *s == 3 {
                    // version bumped mid-pull!
                    headers.insert("Last-Modified-Version".into(), "3".into());
                    return HttpResponse {
                        status: 200,
                        headers,
                        body: b"[]".to_vec(),
                    };
                }
                headers.insert("Last-Modified-Version".into(), "3".into());
                HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&json!([
                        {"key": "ORPHAN01", "version": 2, "data": {"key": "ORPHAN01", "version": 2, "itemType": "note", "parentItem": "MISSING1", "note": "<p>x</p>"}},
                        {"key": "PARENT01", "version": 3, "data": {"key": "PARENT01", "version": 3, "itemType": "journalArticle", "title": "Parent"}}
                    ]))
                    .unwrap(),
                }
            }),
        };

        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        let res = pull_once(&ctx).unwrap();
        assert_eq!(res.library_version, 3);
        assert_eq!(res.applied, 1);
        // ORPHAN01 failed because MISSING1 is not in DB; must be in retry list and NOT in websync_versions
        let retry = retry_keys(&db, 1).unwrap();
        assert_eq!(
            retry,
            vec![FailedEntity {
                entity_type: EntityType::Item,
                key: "ORPHAN01".into()
            }]
        );
        let known = known_versions(&db, EntityType::Item).unwrap();
        assert!(known.contains_key("PARENT01"));
        assert!(!known.contains_key("ORPHAN01"));
    }

    #[test]
    fn progress_counts_items_and_collections_and_a_pull_that_only_deletes_is_reported() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let steps = Arc::new(Mutex::new(Vec::new()));
        let steps_c = Arc::clone(&steps);
        client.set_observer(Arc::new(move |step| steps_c.lock().unwrap().push(step)));
        let version = Arc::new(Mutex::new(1u8));
        let version_c = Arc::clone(&version);
        let http = TestHttp {
            handler: Box::new(move |req| {
                let v = *version_c.lock().unwrap();
                let listing = req.url.contains("format=versions");
                let body = if req.url.contains("/deleted") {
                    let items = if v == 2 { vec!["ITEM0001"] } else { Vec::new() };
                    json!({"collections": [], "items": items})
                } else if listing && v > 1 {
                    json!({})
                } else if req.url.contains("/collections") {
                    if listing {
                        json!({"COLL0001": 1})
                    } else {
                        json!([{"key": "COLL0001", "version": 1, "data": {
                            "key": "COLL0001", "version": 1, "name": "C", "parentCollection": false
                        }}])
                    }
                } else if listing {
                    json!({"ITEM0001": 1})
                } else {
                    json!([{"key": "ITEM0001", "version": 1, "data": {
                        "key": "ITEM0001", "version": 1, "itemType": "book", "title": "A"
                    }}])
                };
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::from([("Last-Modified-Version".into(), v.to_string())]),
                    body: serde_json::to_vec(&body).unwrap(),
                }
            }),
        };
        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };

        pull_once(&ctx).unwrap();
        assert_eq!(
            *steps.lock().unwrap(),
            [
                SyncStep::ReceivingLibrary { done: 0, total: 2 },
                SyncStep::ReceivingLibrary { done: 1, total: 2 },
                SyncStep::ReceivingLibrary { done: 2, total: 2 },
                SyncStep::SavingLibrary { total: 2 },
                SyncStep::LibrarySaved,
            ]
        );

        // Nothing to receive, one item to delete.
        steps.lock().unwrap().clear();
        *version.lock().unwrap() = 2;
        pull_once(&ctx).unwrap();
        assert_eq!(
            *steps.lock().unwrap(),
            [SyncStep::SavingLibrary { total: 0 }, SyncStep::LibrarySaved]
        );
    }

    #[test]
    fn existing_item_reparented_to_missing_parent_is_retried_not_lost() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let steps = Arc::new(Mutex::new(Vec::new()));
        let steps_c = Arc::clone(&steps);
        client.set_observer(Arc::new(move |step| steps_c.lock().unwrap().push(step)));
        let stage = Arc::new(Mutex::new(1u8));
        let stage_c = Arc::clone(&stage);

        let note = |version: i64, parent: &str, modified: &str| {
            json!({"key": "NOTE0001", "version": version, "data": {
                "key": "NOTE0001", "version": version, "itemType": "note",
                "parentItem": parent, "note": "<p>x</p>", "dateModified": modified
            }})
        };
        let http = TestHttp {
            handler: Box::new(move |req| {
                let st = *stage_c.lock().unwrap();
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), st.to_string());
                let body = if req.url.contains("/deleted") || req.url.contains("/collections") {
                    json!({})
                } else if req.url.contains("format=versions") {
                    match st {
                        1 => json!({"PARENTA1": 1, "NOTE0001": 1}),
                        2 => json!({"NOTE0001": 2}),
                        _ => json!({"PARENTB1": 3}),
                    }
                } else {
                    let all = match st {
                        1 => vec![
                            json!({"key": "PARENTA1", "version": 1, "data": {"key": "PARENTA1", "version": 1, "itemType": "journalArticle", "title": "A"}}),
                            note(1, "PARENTA1", "2026-01-01T00:00:00Z"),
                        ],
                        2 => vec![note(2, "PARENTB1", "2026-02-01T00:00:00Z")],
                        _ => vec![
                            json!({"key": "PARENTB1", "version": 3, "data": {"key": "PARENTB1", "version": 3, "itemType": "journalArticle", "title": "B"}}),
                            note(2, "PARENTB1", "2026-02-01T00:00:00Z"),
                        ],
                    };
                    // Only the keys the client asked for come back.
                    let asked: Vec<Value> = all
                        .into_iter()
                        .filter(|o| req.url.contains(o["key"].as_str().unwrap()))
                        .collect();
                    Value::Array(asked)
                };
                HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&body).unwrap(),
                }
            }),
        };
        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        let parent_of = |key: &str| -> Option<String> {
            db.query_rows(
                "SELECT parent_key FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .unwrap()
            .first()
            .and_then(|r| r.get_str("parent_key"))
            .map(str::to_owned)
        };

        pull_once(&ctx).unwrap();
        assert_eq!(parent_of("NOTE0001").as_deref(), Some("PARENTA1"));
        assert_eq!(
            *steps.lock().unwrap(),
            [
                SyncStep::ReceivingLibrary { done: 0, total: 2 },
                SyncStep::ReceivingLibrary { done: 2, total: 2 },
                SyncStep::SavingLibrary { total: 2 },
                SyncStep::LibrarySaved,
            ]
        );

        // The note moves under a parent that has not arrived yet.
        *stage.lock().unwrap() = 2;
        pull_once(&ctx).unwrap();
        assert_eq!(parent_of("NOTE0001").as_deref(), Some("PARENTA1"));
        assert_eq!(
            retry_keys(&db, 1).unwrap(),
            vec![FailedEntity {
                entity_type: EntityType::Item,
                key: "NOTE0001".into()
            }]
        );
        assert_eq!(known_versions(&db, EntityType::Item).unwrap().get("NOTE0001"), Some(&1));

        // The parent arrives: the version list no longer names the note, only the retry queue does.
        *stage.lock().unwrap() = 3;
        pull_once(&ctx).unwrap();
        assert_eq!(parent_of("NOTE0001").as_deref(), Some("PARENTB1"));
        assert!(retry_keys(&db, 1).unwrap().is_empty());
        assert_eq!(known_versions(&db, EntityType::Item).unwrap().get("NOTE0001"), Some(&2));
    }

    #[test]
    fn a_remote_deletion_that_fails_is_listed_again_by_the_next_pull() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO items(key, library_id, item_type, title, data, date_added, date_modified) \
             VALUES('GONE0001', 1, 'journalArticle', 'Gone', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        db.execute("DELETE FROM sync_outbox", &[]).unwrap();
        db.execute_batch(
            "CREATE TRIGGER no_delete BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'busy'); END;",
        )
        .unwrap();
        set_web_versions(&db, 1, Some(3), Some(3)).unwrap();

        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(|req| {
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), "7".into());
                let body = if req.url.contains("/deleted") {
                    br#"{"items":["GONE0001"],"collections":[]}"#.to_vec()
                } else {
                    b"[]".to_vec()
                };
                HttpResponse {
                    status: 200,
                    headers,
                    body,
                }
            }),
        };
        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        pull_once(&ctx).unwrap();
        assert_eq!(web_versions(&db, 1).unwrap().pull, 3);

        db.execute_batch("DROP TRIGGER no_delete").unwrap();
        assert_eq!(pull_once(&ctx).unwrap().deleted, 1);
        assert_eq!(web_versions(&db, 1).unwrap().pull, 7);
    }

    #[test]
    fn a_remote_linked_path_replaces_ours_only_when_it_can_name_a_file() {
        let dir = std::env::temp_dir().join(format!("zn-websync-linked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"%PDF").unwrap();
            path.to_string_lossy().into_owned()
        };
        let here = file("here.pdf");
        let also_here = file("also.pdf");
        let elsewhere = dir.join("gone").join("other.pdf").to_string_lossy().into_owned();
        let cfg = FilesConfig::default();
        let pulled = |base: Option<&str>, remote: &str, ours: Option<&str>| {
            linked_file_path(&cfg, base, &NativeFs, remote, ours)
        };

        assert_eq!(pulled(None, &elsewhere, Some(&here)), Some(here.clone()));
        assert_eq!(pulled(None, &also_here, Some(&here)), Some(also_here.clone()));
        assert_eq!(pulled(None, &elsewhere, None), Some(elsewhere.clone()));
        // without a base folder a relative path only stands in for one that leads nowhere
        let relative = "attachments:x.pdf";
        assert_eq!(pulled(None, relative, Some(&here)), Some(here.clone()));
        assert_eq!(pulled(None, relative, Some(&elsewhere)), Some(relative.to_owned()));
        assert_eq!(pulled(None, relative, None), Some(relative.to_owned()));
        for bad in [
            "attachments:",
            "attachments:../x.pdf",
            "attachments:a/../../x.pdf",
            "attachments:/x.pdf",
            "attachments:C:/x.pdf",
            r"attachments:\\host\share\x.pdf",
        ] {
            assert_eq!(pulled(Some("/base"), bad, Some(&here)), Some(here.clone()), "{bad}");
            assert_eq!(pulled(None, bad, None), None, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_versions_map_accepts_empty_array_and_rejects_non_empty_array() {
        assert!(parse_versions_map("{}").unwrap().is_empty());
        assert!(parse_versions_map("[]").unwrap().is_empty());

        let populated = parse_versions_map(r#"{"ABC": 42}"#).unwrap();
        assert_eq!(populated.len(), 1);
        assert_eq!(populated.get("ABC"), Some(&42));

        assert!(parse_versions_map("[1]").is_err());
    }

    #[test]
    fn pull_once_accepts_empty_array_from_versions_endpoints() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(|_req| {
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), "7".into());
                HttpResponse {
                    status: 200,
                    headers,
                    body: b"[]".to_vec(),
                }
            }),
        };
        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        let res = pull_once(&ctx).unwrap();
        assert_eq!(res.library_version, 7);
        assert_eq!(res.applied, 0);
        assert_eq!(res.fetched, 0);
    }

    #[test]
    fn preserves_existing_zotero_storage_path_across_metadata_pull() {
        let base = std::env::temp_dir().join(format!(
            "zn-websync-zotero-storage-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let zotero_dir = base.join("zotero");
        let zinc_dir = base.join("zinc");
        let snap_dir = zotero_dir.join("storage").join("SNAP0001");
        let other_dir = zotero_dir.join("storage").join("OTHER001");
        let outside_dir = zotero_dir.join("outside");
        std::fs::create_dir_all(&snap_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::create_dir_all(zinc_dir.join("storage")).unwrap();

        let zotero_snap = snap_dir.join("snapshot.html");
        std::fs::write(&zotero_snap, b"<html>snapshot</html>").unwrap();
        let wrong_key_file = other_dir.join("snapshot.html");
        std::fs::write(&wrong_key_file, b"<html>other</html>").unwrap();
        let outside_file = outside_dir.join("snapshot.html");
        std::fs::write(&outside_file, b"<html>outside</html>").unwrap();

        let zotero_snap_str = zotero_snap.to_string_lossy().into_owned();
        let wrong_key_str = wrong_key_file.to_string_lossy().into_owned();
        let outside_str = outside_file.to_string_lossy().into_owned();
        let missing_str = snap_dir.join("missing.html").to_string_lossy().into_owned();
        let zinc_dir_str = zinc_dir.to_string_lossy().into_owned();

        let meta: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "attachment",
            "linkMode": "imported_url",
            "contentType": "text/html",
            "filename": "snapshot.html",
            "title": "Updated Snapshot Title"
        }))
        .unwrap();

        // 1. Existing Zotero storage/<key>/<file> path on disk is preserved when Zinc's data_dir differs
        assert_eq!(
            attachment_path(&zinc_dir_str, &NativeFs, "SNAP0001", &meta, Some(&zotero_snap_str)),
            Some(zotero_snap_str.clone())
        );
        // 2. Outside non-storage paths, wrong-key storage paths, and missing files are still rejected
        assert_eq!(
            attachment_path(&zinc_dir_str, &NativeFs, "SNAP0001", &meta, Some(&outside_str)),
            None
        );
        assert_eq!(
            attachment_path(&zinc_dir_str, &NativeFs, "SNAP0001", &meta, Some(&wrong_key_str)),
            None
        );
        assert_eq!(
            attachment_path(&zinc_dir_str, &NativeFs, "SNAP0001", &meta, Some(&missing_str)),
            None
        );

        // 3. End-to-end pull_once preserves the Zotero storage path in SQLite
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO items(key, library_id, item_type, title, data, date_added, date_modified) \
             VALUES('PARENT01', 1, 'journalArticle', 'Parent', '{\"key\":\"PARENT01\",\"itemType\":\"journalArticle\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items(key, library_id, item_type, parent_key, title, data, date_added, date_modified) \
             VALUES('SNAP0001', 1, 'attachment', 'PARENT01', 'Snapshot', '{\"key\":\"SNAP0001\",\"itemType\":\"attachment\",\"linkMode\":\"imported_url\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) \
             VALUES('SNAP0001', 'imported_url', 'text/html', ?, 'https://example.org')",
            &[SqlValue::Text(zotero_snap_str.clone())],
        )
        .unwrap();

        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(|req| {
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), "4".into());
                if req.url.contains("format=versions") && req.url.contains("/items") {
                    return HttpResponse {
                        status: 200,
                        headers,
                        body: br#"{"SNAP0001":4}"#.to_vec(),
                    };
                }
                if req.url.contains("/items") && req.url.contains("itemKey=SNAP0001") {
                    return HttpResponse {
                        status: 200,
                        headers,
                        body: serde_json::to_vec(&json!([{
                            "key": "SNAP0001",
                            "version": 4,
                            "data": {
                                "key": "SNAP0001",
                                "version": 4,
                                "itemType": "attachment",
                                "parentItem": "PARENT01",
                                "linkMode": "imported_url",
                                "contentType": "text/html",
                                "filename": "snapshot.html",
                                "title": "Updated Snapshot Title",
                                "url": "https://example.org"
                            }
                        }]))
                        .unwrap(),
                    };
                }
                HttpResponse {
                    status: 200,
                    headers,
                    body: b"[]".to_vec(),
                }
            }),
        };
        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: &zinc_dir_str,
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        let res = pull_once(&ctx).unwrap();
        assert_eq!(res.applied, 1);
        let rows = db
            .query_rows(
                "SELECT path FROM attachments WHERE item_key = 'SNAP0001'",
                &[],
            )
            .unwrap();
        assert_eq!(rows[0].get_str("path"), Some(zotero_snap_str.as_str()));

        let _ = std::fs::remove_dir_all(&base);
    }
}
