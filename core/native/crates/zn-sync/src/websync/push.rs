//! Push to zotero.org (`core/src/websync/push.ts`) and outbox coalescing/completion (`core/src/sync/build.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::{in_tx, resolve_now_iso};
use zn_base::annotation::{is_pdf_mark, tags_for_web};
use zn_base::error::CoreResult;
use zn_db::files::storage::{
    FilesConfig, join_rel, path_basename, relative_under_platform, resolve_stored_path,
    to_stored_path_with_base,
};
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend, SqlValue};
use crate::websync::client::{
    RequestInitEx, ZoteroWebClient, failure, format_storage_quota_message, is_ok_status,
    is_storage_quota_body, library_version,
};
use crate::websync::convert::annotation_to_remote;
use crate::websync::library::{LibraryRef, set_web_versions, user_ref, web_versions};
use crate::sync::link::{is_linked, set_quiet, set_sets_on_server, sets_on_server, shares_account, zotero_creates};
use zn_db::migrations::QUIET_ZOTERO;
use crate::websync::pull::{
    EntityType, KeyRecord, SentNote, VersionRecord, forget_versions, known_versions, link_sync_base,
    write_version, FOR_ZOTERO_ORG,
};
use crate::websync::merge::{SETS, patch, set_to_send};
use crate::websync::state::{LINK_PATH_PREFIX, ZOTERO_LOCAL_SOURCE_KEY, set_state};
use zn_db::db::libraries::USER_LIBRARY;

const BATCH: usize = 50;
pub const BASELINE_CHANGED: &str = "changed in Zotero since the last sync";

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn generate_write_token() -> String {
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    let ptr = (&TOKEN_SEQ as *const AtomicU64) as u64;
    #[cfg(not(target_arch = "wasm32"))]
    let time_bits = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ ((std::process::id() as u64) << 32);
    #[cfg(target_arch = "wasm32")]
    let time_bits = 0x243f_6a88_85a3_08d3u64;

    let mut a = seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ time_bits;
    let mut b = ptr.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ seq.rotate_left(19);
    a ^= a >> 30;
    a = a.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    a ^= a >> 27;
    b ^= b >> 30;
    b = b.wrapping_mul(0x94D0_49BB_1331_11EB);
    b ^= b >> 31;
    format!("{a:016x}{b:016x}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOp {
    Upsert,
    Trash,
    Restore,
    Erase,
}

#[derive(Debug, Clone)]
pub struct WriteFileRef {
    pub path: String,
    pub filename: String,
    pub content_type: String,
}

#[derive(Debug, Clone)]
pub struct ZoteroWrite {
    pub entity_type: EntityType,
    pub op: WriteOp,
    pub key: String,
    pub data: Option<Map<String, Value>>,
    pub file: Option<WriteFileRef>,
    pub baseline: Option<String>,
}

/// A write completion is identified by entity type and key: collections and items
/// draw their 8-character keys from separate spaces, so a key alone can collide.
type WriteId = (EntityType, String);

#[derive(Debug, Clone)]
pub struct ZoteroWriteResult {
    pub entity_type: EntityType,
    pub key: String,
    pub ok: bool,
    pub error: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OutboxGroup {
    pub entity_type: EntityType,
    pub key: String,
    pub max_seq: i64,
    pub ops: HashSet<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PushPlan {
    pub writes: Vec<ZoteroWrite>,
    pub groups: Vec<OutboxGroup>,
    pub dropped: Vec<OutboxGroup>,
    pub base: HashMap<String, String>,
    pub base_remove: HashSet<String>,
    pub files: HashMap<String, String>,
    /// Stored paths of the linked files this push was built from, by item key.
    pub links: HashMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct PushCompletion {
    pub done: usize,
    pub failed: Vec<PushFailedEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushFailedEntry {
    pub key: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushResult {
    pub pushed: usize,
    pub failed: usize,
    pub conflicted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_quota_exceeded: Option<String>,
}

pub struct PushContext<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub http: &'a dyn HttpBackend,
    pub client: &'a ZoteroWebClient,
    pub user_id: i64,
    pub ref_lib: Option<LibraryRef>,
    pub data_dir: &'a str,
    pub own_storage_dir: Option<&'a str>,
    pub files_config: Option<&'a FilesConfig>,
    pub zotero_base: Option<&'a str>,
    pub now_iso: Option<&'a str>,
}

/// What this library sends to zotero.org, without changes of objects that Zotero on this computer
/// has yet to create there.
pub fn read_groups(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<OutboxGroup>> {
    let rows = db.query_rows(
        "SELECT seq, type, key, op FROM sync_outbox WHERE library_id = ? ORDER BY seq",
        &[SqlValue::Integer(library_id)],
    )?;
    let mut groups: Vec<OutboxGroup> = Vec::new();
    let mut index: HashMap<(EntityType, String), usize> = HashMap::new();
    for r in rows {
        let Some(ty) = r.get_str("type").and_then(EntityType::from_str_opt) else {
            continue;
        };
        let Some(key) = r.get_str("key") else {
            continue;
        };
        let seq = r.get_i64("seq").unwrap_or(0);
        let op = r.get_str("op").unwrap_or("").to_owned();
        let id = (ty, key.to_owned());
        if let Some(&idx) = index.get(&id) {
            let g = &mut groups[idx];
            if seq > g.max_seq {
                g.max_seq = seq;
            }
            g.ops.insert(op);
        } else {
            let mut ops = HashSet::new();
            ops.insert(op);
            let idx = groups.len();
            index.insert(id, idx);
            groups.push(OutboxGroup {
                entity_type: ty,
                key: key.to_owned(),
                max_seq: seq,
                ops,
            });
        }
    }
    if library_id == USER_LIBRARY && is_linked(db)? && shares_account(db)? {
        let mut ours = Vec::with_capacity(groups.len());
        for g in groups {
            if !zotero_creates(db, g.entity_type.as_str(), &g.key)? {
                ours.push(g);
            }
        }
        return Ok(ours);
    }
    Ok(groups)
}

pub fn pending_count(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    Ok(i64::try_from(read_groups(db, library_id)?.len()).unwrap_or(i64::MAX))
}

pub fn is_inside(file: &str, dir: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let resolved_file = resolve_real_native(file);
        let resolved_dir = resolve_real_native(dir);
        relative_under_platform(&resolved_file, &resolved_dir, cfg!(windows), None).is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        relative_under_platform(file, dir, false, None).is_some()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_real_native(p: &str) -> String {
    use std::path::PathBuf;
    let abs = {
        let path = std::path::Path::new(p);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        }
    };
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.as_path();
    loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut out = canon;
            for seg in rest.into_iter().rev() {
                out.push(seg);
            }
            return out.to_string_lossy().into_owned();
        }
        let Some(parent) = cur.parent() else {
            return abs.to_string_lossy().into_owned();
        };
        if let Some(name) = cur.file_name() {
            rest.push(name.to_os_string());
        }
        cur = parent;
    }
}

fn depth(db: &dyn SqlBackend, table: &str, key: &str) -> CoreResult<usize> {
    let mut d = 0usize;
    let mut cur: Option<String> = Some(key.to_owned());
    for _ in 0..64 {
        let Some(k) = cur else {
            break;
        };
        let sql = format!("SELECT parent_key FROM {table} WHERE key = ?");
        let rows = db.query_rows(&sql, &[SqlValue::Text(k)])?;
        cur = rows
            .first()
            .and_then(|r| r.get_str("parent_key"))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cur.is_some() {
            d += 1;
        }
    }
    Ok(d)
}

/// Whether zotero.org has the object, or may have it: Zinc can stop after sending it, before it knows
/// or has noted that it arrived.
fn may_be_there(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sync_base WHERE type = ?1 AND key = ?2
         UNION ALL SELECT 1 FROM websync_versions WHERE type = ?1 AND key = ?2
         UNION ALL SELECT 1 FROM sync_sent WHERE type = ?1 AND key = ?2",
        &[SqlValue::Text(entity_type.as_str().to_owned()), SqlValue::Text(key.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

fn sync_base_dm(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT date_modified FROM sync_base WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(rows
        .first()
        .and_then(|r| r.get_str("date_modified"))
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

/// True when zotero.org has the item and its linked file was stored here as `path` when the two
/// last agreed.
fn link_is_unchanged(db: &dyn SqlBackend, key: &str, path: &str) -> CoreResult<bool> {
    Ok(!db
        .query_rows(
            "SELECT 1 FROM sync_state s JOIN websync_versions v ON v.type = 'item' AND v.key = ?1
             WHERE s.name = ?2 AND s.value = ?3",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(format!("{LINK_PATH_PREFIX}{key}")),
                SqlValue::Text(path.to_owned()),
            ],
        )?
        .is_empty())
}

pub fn build_push(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    data_dir: &str,
    library_id: i64,
    files_config: Option<&FilesConfig>,
    zotero_base: Option<&str>,
    now_override: Option<&str>,
) -> CoreResult<PushPlan> {
    let mut plan = PushPlan::default();
    let storage_dir = join_rel(data_dir, "storage");
    let cfg = files_config.cloned().unwrap_or_default();
    let link_base = link_sync_base(&cfg, zotero_base);
    let now = resolve_now_iso(db, now_override);

    struct RankedWrites {
        rank: usize,
        sort: usize,
        writes: Vec<ZoteroWrite>,
    }
    struct RankedErase {
        rank: usize,
        /// SQLite notes what was in a deleted folder or paper before the folder or paper itself.
        seq: i64,
        write: ZoteroWrite,
    }
    let mut upserts: Vec<RankedWrites> = Vec::new();
    let mut erases: Vec<RankedErase> = Vec::new();

    for g in read_groups(db, library_id)? {
        let id = format!("{}:{}", g.entity_type.as_str(), g.key);
        match g.entity_type {
            EntityType::Item => {
                let rows = db.query_rows(
                    "SELECT key, parent_key, item_type, data, date_modified, deleted FROM items WHERE key = ?",
                    &[SqlValue::Text(g.key.clone())],
                )?;
                let Some(row) = rows.first() else {
                    if !may_be_there(db, EntityType::Item, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(RankedErase {
                            rank: 1,
                            seq: g.max_seq,
                            write: ZoteroWrite {
                                entity_type: EntityType::Item,
                                op: WriteOp::Erase,
                                key: g.key.clone(),
                                data: None,
                                file: None,
                                baseline: None,
                            },
                        });
                        plan.base_remove.insert(id);
                        plan.groups.push(g);
                    }
                    continue;
                };
                let key = row.get_str("key").unwrap_or(&g.key).to_owned();
                let parent_key = row
                    .get_str("parent_key")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let item_type = row.get_str("item_type").unwrap_or("document").to_owned();
                let date_modified = row.get_str("date_modified").unwrap_or(&now).to_owned();
                let deleted = row.get_i64("deleted").unwrap_or(0) != 0;

                let mut data: Map<String, Value> =
                    serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
                data.insert("key".to_owned(), Value::String(key.clone()));
                data.insert("dateModified".to_owned(), Value::String(date_modified.clone()));

                let tag_rows = db.query_rows(
                    "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
                    &[SqlValue::Text(key.clone())],
                )?;
                let tags_arr: Vec<Value> = tag_rows
                    .iter()
                    .filter_map(|tr| {
                        let tag = tr.get_str("tag")?;
                        let ty = tr.get_i64("type").unwrap_or(0);
                        let mut m = Map::new();
                        m.insert("tag".to_owned(), Value::String(tag.to_owned()));
                        if ty != 0 {
                            m.insert("type".to_owned(), Value::Number(ty.into()));
                        }
                        Some(Value::Object(m))
                    })
                    .collect();
                data.insert("tags".to_owned(), Value::Array(tags_arr));

                if let Some(ref pk) = parent_key {
                    data.insert("parentItem".to_owned(), Value::String(pk.clone()));
                    data.remove("collections");
                } else {
                    data.remove("parentItem");
                    let coll_rows = db.query_rows(
                        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
                        &[SqlValue::Text(key.clone())],
                    )?;
                    let colls: Vec<Value> = coll_rows
                        .iter()
                        .filter_map(|cr| cr.get_str("collection_key").map(|s| Value::String(s.to_owned())))
                        .collect();
                    data.insert("collections".to_owned(), Value::Array(colls));
                }

                if deleted {
                    data.insert("deleted".to_owned(), Value::Number(1.into()));
                } else {
                    data.remove("deleted");
                }

                let mut file_ref = None;
                if item_type == "attachment" {
                    let att_rows = db.query_rows(
                        "SELECT link_mode, content_type, path FROM attachments WHERE item_key = ?",
                        &[SqlValue::Text(key.clone())],
                    )?;
                    if let Some(att) = att_rows.first() {
                        let link_mode = att.get_str("link_mode").unwrap_or("");
                        let ct = att.get_str("content_type");
                        let att_path = att.get_str("path");
                        if link_mode == "linked_file" {
                            // zotero.org keeps what a POST leaves out. A path that did not change
                            // here is left out, so another computer's stays as it is.
                            let mut send = None;
                            if let Some(raw) = att_path.filter(|p| !p.is_empty()) {
                                plan.links.insert(key.clone(), raw.to_owned());
                                if !link_is_unchanged(db, &key, raw)? {
                                    // Zotero's own form: `attachments:` below the base directory,
                                    // else the full path. A relative path this computer cannot
                                    // resolve is already in that form.
                                    send = Some(
                                        resolve_stored_path(&cfg, zotero_base, Some(raw))
                                            .map_or_else(
                                                || raw.to_owned(),
                                                |abs| {
                                                    to_stored_path_with_base(
                                                        &abs,
                                                        link_base.as_deref(),
                                                    )
                                                },
                                            ),
                                    );
                                }
                            }
                            match send {
                                Some(path) => data.insert("path".to_owned(), Value::String(path)),
                                None => data.remove("path"),
                            };
                        }
                        if let Some(p) = att_path {
                            if link_mode.starts_with("imported_")
                                && fs.exists(p)
                                && !is_inside(p, &storage_dir)
                            {
                                let filename = path_basename(p).to_owned();
                                data.insert("filename".to_owned(), Value::String(filename.clone()));
                                let fallback_ct = data
                                    .get("contentType")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty());
                                let content_type = ct
                                    .filter(|s| !s.is_empty())
                                    .or(fallback_ct)
                                    .unwrap_or("application/octet-stream")
                                    .to_owned();
                                file_ref = Some(WriteFileRef {
                                    path: p.to_owned(),
                                    filename,
                                    content_type,
                                });
                                plan.files.insert(key.clone(), p.to_owned());
                            }
                        }
                    }
                }

                let baseline = sync_base_dm(db, EntityType::Item, &key)?;
                let mut writes = vec![ZoteroWrite {
                    entity_type: EntityType::Item,
                    op: WriteOp::Upsert,
                    key: key.clone(),
                    data: Some(data),
                    file: file_ref,
                    baseline,
                }];
                if deleted {
                    writes.push(ZoteroWrite {
                        entity_type: EntityType::Item,
                        op: WriteOp::Trash,
                        key: key.clone(),
                        data: None,
                        file: None,
                        baseline: None,
                    });
                } else if g.ops.contains("restore") {
                    writes.push(ZoteroWrite {
                        entity_type: EntityType::Item,
                        op: WriteOp::Restore,
                        key: key.clone(),
                        data: None,
                        file: None,
                        baseline: None,
                    });
                }

                let sort = depth(db, "items", &key)?;
                upserts.push(RankedWrites {
                    rank: 1,
                    sort,
                    writes,
                });
                plan.base.insert(id, date_modified);
                plan.groups.push(g);
            }
            EntityType::Collection => {
                let rows = db.query_rows(
                    "SELECT key, name, parent_key FROM collections WHERE key = ?",
                    &[SqlValue::Text(g.key.clone())],
                )?;
                let Some(row) = rows.first() else {
                    if !may_be_there(db, EntityType::Collection, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(RankedErase {
                            rank: 2,
                            seq: g.max_seq,
                            write: ZoteroWrite {
                                entity_type: EntityType::Collection,
                                op: WriteOp::Erase,
                                key: g.key.clone(),
                                data: None,
                                file: None,
                                baseline: None,
                            },
                        });
                        plan.base_remove.insert(id);
                        plan.groups.push(g);
                    }
                    continue;
                };
                let key = row.get_str("key").unwrap_or(&g.key).to_owned();
                let name = row.get_str("name").unwrap_or("").to_owned();
                let parent_val = match row.get_str("parent_key").filter(|s| !s.is_empty()) {
                    Some(p) => Value::String(p.to_owned()),
                    None => Value::Bool(false),
                };
                let mut data = Map::new();
                data.insert("key".to_owned(), Value::String(key.clone()));
                data.insert("name".to_owned(), Value::String(name));
                data.insert("parentCollection".to_owned(), parent_val);
                data.insert("relations".to_owned(), Value::Object(Map::new()));

                let sort = depth(db, "collections", &key)?;
                upserts.push(RankedWrites {
                    rank: 0,
                    sort,
                    writes: vec![ZoteroWrite {
                        entity_type: EntityType::Collection,
                        op: WriteOp::Upsert,
                        key: key.clone(),
                        data: Some(data),
                        file: None,
                        baseline: None,
                    }],
                });
                plan.base.insert(id, now.clone());
                plan.groups.push(g);
            }
            EntityType::Annotation => {
                let rows = db.query_rows(
                    "SELECT key, attachment_key, data, date_modified FROM annotations WHERE key = ?",
                    &[SqlValue::Text(g.key.clone())],
                )?;
                let Some(row) = rows.first() else {
                    if !may_be_there(db, EntityType::Annotation, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(RankedErase {
                            rank: 0,
                            seq: g.max_seq,
                            write: ZoteroWrite {
                                entity_type: EntityType::Annotation,
                                op: WriteOp::Erase,
                                key: g.key.clone(),
                                data: None,
                                file: None,
                                baseline: None,
                            },
                        });
                        plan.base_remove.insert(id);
                        plan.groups.push(g);
                    }
                    continue;
                };
                let key = row.get_str("key").unwrap_or(&g.key).to_owned();
                let attachment_key = row.get_str("attachment_key").unwrap_or("").to_owned();
                let date_modified = row.get_str("date_modified").unwrap_or(&now).to_owned();
                let mut data: Map<String, Value> =
                    serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
                if is_pdf_mark(&data) {
                    plan.dropped.push(g);
                    continue;
                }
                data.insert("key".to_owned(), Value::String(key.clone()));
                data.insert("parentItem".to_owned(), Value::String(attachment_key));
                let baseline = sync_base_dm(db, EntityType::Annotation, &key)?;
                upserts.push(RankedWrites {
                    rank: 2,
                    sort: 0,
                    writes: vec![ZoteroWrite {
                        entity_type: EntityType::Annotation,
                        op: WriteOp::Upsert,
                        key,
                        data: Some(data),
                        file: None,
                        baseline,
                    }],
                });
                plan.base.insert(id, date_modified);
                plan.groups.push(g);
            }
        }
    }

    upserts.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.sort.cmp(&b.sort)));
    // zotero.org deletes what is in a folder without saying so, unless it was named before.
    erases.sort_by_key(|e| (e.rank, e.seq));
    for u in upserts {
        plan.writes.extend(u.writes);
    }
    for e in erases {
        plan.writes.push(e.write);
    }
    Ok(plan)
}

pub fn complete_push(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    plan: &PushPlan,
    results: &[ZoteroWriteResult],
    own_storage_dir: Option<&str>,
) -> CoreResult<PushCompletion> {
    // Collections and items share the 8-character key space, so a completion is
    // identified by `(entity_type, key)`, never by key alone.
    let mut failed_keys: HashMap<(EntityType, &str), String> = HashMap::new();
    let mut path_by_key: HashMap<(EntityType, &str), &str> = HashMap::new();
    for r in results {
        if !r.ok {
            failed_keys.insert(
                (r.entity_type, r.key.as_str()),
                r.error
                    .clone()
                    .unwrap_or_else(|| "write failed".to_owned()),
            );
        } else if let Some(p) = &r.path {
            path_by_key.insert((r.entity_type, r.key.as_str()), p.as_str());
        }
    }

    let mut out = PushCompletion::default();
    let mut handoffs: Vec<(EntityType, String, String)> = Vec::new();

    db.begin_transaction()?;
    let tx_res: CoreResult<()> = (|| {
        db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        let inner: CoreResult<()> = (|| {
            for g in &plan.groups {
                if let Some(err) = failed_keys.get(&(g.entity_type, g.key.as_str())) {
                    out.failed.push(PushFailedEntry {
                        key: g.key.clone(),
                        error: err.clone(),
                    });
                    if err.starts_with(BASELINE_CHANGED) {
                        let local_data = match g.entity_type {
                            EntityType::Item => db
                                .query_rows(
                                    "SELECT data FROM items WHERE key = ?",
                                    &[SqlValue::Text(g.key.clone())],
                                )?
                                .first()
                                .and_then(|r| r.get_str("data"))
                                .map(str::to_owned),
                            EntityType::Annotation => db
                                .query_rows(
                                    "SELECT data FROM annotations WHERE key = ?",
                                    &[SqlValue::Text(g.key.clone())],
                                )?
                                .first()
                                .and_then(|r| r.get_str("data"))
                                .map(str::to_owned),
                            EntityType::Collection => None,
                        };
                        db.execute(
                            "INSERT INTO sync_conflicts(type, key, local, remote, resolved) VALUES(?, ?, ?, ?, 'remote')",
                            &[
                                SqlValue::Text(g.entity_type.as_str().to_owned()),
                                SqlValue::Text(g.key.clone()),
                                local_data.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                                SqlValue::Text(
                                    r#"{"note":"Zotero changed this after the last sync; the local change was not written"}"#
                                        .to_owned(),
                                ),
                            ],
                        )?;
                    }
                    continue;
                }

                db.execute(
                    "DELETE FROM sync_outbox WHERE type = ? AND key = ? AND seq <= ?",
                    &[
                        SqlValue::Text(g.entity_type.as_str().to_owned()),
                        SqlValue::Text(g.key.clone()),
                        SqlValue::Integer(g.max_seq),
                    ],
                )?;
                let id = format!("{}:{}", g.entity_type.as_str(), g.key);
                if let Some(dm) = plan.base.get(&id) {
                    db.execute(
                        "INSERT OR REPLACE INTO sync_base(type, key, date_modified) VALUES(?, ?, ?)",
                        &[
                            SqlValue::Text(g.entity_type.as_str().to_owned()),
                            SqlValue::Text(g.key.clone()),
                            SqlValue::Text(dm.clone()),
                        ],
                    )?;
                }
                if plan.base_remove.contains(&id) {
                    db.execute(
                        "DELETE FROM sync_base WHERE type = ? AND key = ?",
                        &[
                            SqlValue::Text(g.entity_type.as_str().to_owned()),
                            SqlValue::Text(g.key.clone()),
                        ],
                    )?;
                }
                if let (Some(&new_path), Some(old_path)) = (
                    path_by_key.get(&(g.entity_type, g.key.as_str())),
                    plan.files.get(&g.key),
                ) {
                    db.execute(
                        "UPDATE attachments SET path = ? WHERE item_key = ?",
                        &[
                            SqlValue::Text(new_path.to_owned()),
                            SqlValue::Text(g.key.clone()),
                        ],
                    )?;
                    handoffs.push((g.entity_type, g.key.clone(), old_path.clone()));
                }
                if g.entity_type == EntityType::Item
                    && let Some(path) = plan.links.get(&g.key)
                {
                    set_state(db, &format!("{LINK_PATH_PREFIX}{}", g.key), Some(path))?;
                }
                out.done += 1;
            }
            for g in &plan.dropped {
                db.execute(
                    "DELETE FROM sync_outbox WHERE type = ? AND key = ? AND seq <= ?",
                    &[
                        SqlValue::Text(g.entity_type.as_str().to_owned()),
                        SqlValue::Text(g.key.clone()),
                        SqlValue::Integer(g.max_seq),
                    ],
                )?;
            }
            Ok(())
        })();
        inner?;
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;
        Ok(())
    })();

    match tx_res {
        Ok(()) => db.commit()?,
        Err(e) => {
            let _ = db.rollback();
            return Err(e);
        }
    }

    if let Some(own) = own_storage_dir {
        for (entity_type, key, old_path) in handoffs {
            let Some(&new_path) = path_by_key.get(&(entity_type, key.as_str())) else {
                continue;
            };
            if new_path == old_path || !is_inside(&old_path, own) {
                continue;
            }
            let _ = fs.remove_file(&old_path);
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(parent) = std::path::Path::new(&old_path).parent() {
                let p_str = parent.to_string_lossy();
                if is_inside(&p_str, own) {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
    }

    Ok(out)
}

struct Payload {
    entity_type: EntityType,
    key: String,
    body: Map<String, Value>,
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

fn payload_for(w: &ZoteroWrite, versions: &HashMap<String, i64>) -> Payload {
    let known = versions.get(&w.key).copied().unwrap_or(0);
    let data = w.data.as_ref();
    if w.entity_type == EntityType::Annotation {
        let empty = Map::new();
        let src = data.unwrap_or(&empty);
        let parent = src
            .get("parentItem")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut body = annotation_to_remote(src, &w.key, parent);
        body.insert("version".to_owned(), Value::Number(known.into()));
        if known > 0 {
            // The library does not keep these, so it cannot say that there are none.
            body.remove("relations");
        }
        return Payload {
            entity_type: EntityType::Annotation,
            key: w.key.clone(),
            body,
        };
    }

    let mut body = data.cloned().unwrap_or_default();
    body.insert("key".to_owned(), Value::String(w.key.clone()));
    body.insert("version".to_owned(), Value::Number(known.into()));
    if w.entity_type == EntityType::Item {
        let del = i64::from(value_truthy(body.get("deleted")));
        body.insert("deleted".to_owned(), Value::Number(del.into()));
        // zotero.org keeps a path for linked files only; stored files are named by `filename`.
        if body.get("linkMode").and_then(Value::as_str) != Some("linked_file") {
            body.remove("path");
        }
        if known == 0 {
            body.remove("md5");
            body.remove("mtime");
        }
    }
    Payload {
        entity_type: w.entity_type,
        key: w.key.clone(),
        body,
    }
}

/// Leaves only what changed since zotero.org had `base`, so a sync does not undo what another
/// program changes there in the meantime. A field that was emptied here is sent as empty.
fn changes_since(
    base: Map<String, Value>,
    w: &ZoteroWrite,
    full: Map<String, Value>,
) -> Map<String, Value> {
    let base = if w.entity_type == EntityType::Annotation {
        let parent = base.get("parentItem").and_then(Value::as_str).unwrap_or("");
        annotation_to_remote(&base, &w.key, parent)
    } else {
        base
    };
    let mut body = patch(&base, &full);
    // `payload_for` leaves these out on purpose, which does not mean that they were emptied.
    for kept in ["path", "filename", "contentType", "charset", "linkMode", "itemType"] {
        if !full.contains_key(kept) {
            body.remove(kept);
        }
    }
    // Present only when the linked file was moved here.
    if let Some(path) = full.get("path") {
        body.insert("path".to_owned(), path.clone());
    }
    body
}

fn sub_plan(plan: &PushPlan, ids: &HashSet<(EntityType, &str)>) -> PushPlan {
    PushPlan {
        writes: Vec::new(),
        groups: plan
            .groups
            .iter()
            .filter(|g| ids.contains(&(g.entity_type, g.key.as_str())))
            .cloned()
            .collect(),
        dropped: Vec::new(),
        base: plan.base.clone(),
        base_remove: plan.base_remove.clone(),
        files: plan.files.clone(),
        links: plan.links.clone(),
    }
}

fn set_server_versions(
    db: &dyn SqlBackend,
    items: &HashMap<String, i64>,
    collections: &HashMap<String, i64>,
) -> CoreResult<()> {
    if items.is_empty() && collections.is_empty() {
        return Ok(());
    }
    db.begin_transaction()?;
    let res: CoreResult<()> = (|| {
        db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        // A version is nothing to tell Zotero on this computer.
        set_quiet(db, QUIET_ZOTERO, true)?;
        let inner: CoreResult<()> = (|| {
            for (k, v) in items {
                db.execute(
                    "UPDATE items SET version = ? WHERE key = ?",
                    &[SqlValue::Integer(*v), SqlValue::Text(k.clone())],
                )?;
            }
            for (k, v) in collections {
                db.execute(
                    "UPDATE collections SET version = ? WHERE key = ?",
                    &[SqlValue::Integer(*v), SqlValue::Text(k.clone())],
                )?;
            }
            Ok(())
        })();
        inner?;
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;
        set_quiet(db, QUIET_ZOTERO, false)
    })();
    match res {
        Ok(()) => db.commit(),
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct WriteResponseBody {
    #[serde(default)]
    successful: HashMap<String, WriteSuccessObj>,
    #[serde(default)]
    unchanged: HashMap<String, Value>,
    #[serde(default)]
    failed: HashMap<String, WriteFailObj>,
}

#[derive(Debug, Default, Deserialize)]
struct WriteSuccessObj {
    version: Option<i64>,
    #[serde(default)]
    data: Option<WriteSuccessData>,
}

#[derive(Debug, Default, Deserialize)]
struct WriteSuccessData {
    version: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct WriteFailObj {
    code: Option<i64>,
    message: Option<String>,
}

/// zotero.org took what was sent. In one step, because Zinc can stop between any two: a version that
/// is recorded without what it holds would make a later change by someone else look like ours.
fn note_accepted(
    db: &dyn SqlBackend,
    plan: &PushPlan,
    sets: &HashMap<WriteId, Map<String, Value>>,
    seen: &[VersionRecord],
    unchanged: &[WriteId],
) -> CoreResult<()> {
    let accepted: HashSet<(EntityType, &str)> = seen
        .iter()
        .map(|v| (v.entity_type, v.key.as_str()))
        .chain(unchanged.iter().map(|(kind, key)| (*kind, key.as_str())))
        .collect();
    in_tx(db, || {
        for version in seen {
            write_version(db, version)?;
        }
        for w in plan.writes.iter().filter(|w| matches!(w.op, WriteOp::Upsert)) {
            if !accepted.contains(&(w.entity_type, w.key.as_str())) {
                continue;
            }
            if let Some(data) = &w.data {
                FOR_ZOTERO_ORG.set_pristine(db, w.entity_type, &w.key, data)?;
            }
            if let Some(sets) = sets.get(&(w.entity_type, w.key.clone())) {
                set_sets_on_server(db, w.entity_type, &w.key, Some(sets))?;
            }
        }
        Ok(())
    })
}

/// What zotero.org has in the folders that are about to be deleted there, as (folder, what is in it).
/// It deletes that too, without saying so, so what stays here has to be moved out before.
fn folders_there(ctx: &PushContext<'_>, library: &LibraryRef) -> CoreResult<Vec<(String, String)>> {
    let db = ctx.db;
    let mut found = Vec::new();
    for g in read_groups(db, library.id)? {
        if g.entity_type != EntityType::Collection
            || !FOR_ZOTERO_ORG.deleted_here(db, EntityType::Collection, &g.key)?
            || !may_be_there(db, EntityType::Collection, &g.key)?
        {
            continue;
        }
        let query = BTreeMap::from([("format".to_owned(), "keys".to_owned())]);
        let path = format!("{}/collections/{}/collections", library.prefix, g.key);
        let res = ctx.client.request(ctx.http, "GET", &path, RequestInitEx { query, ..Default::default() })?;
        if res.status == 404 {
            continue;
        }
        if !is_ok_status(res.status) {
            return Err(failure(&res));
        }
        for child in String::from_utf8_lossy(&res.body).split_whitespace() {
            in_tx(db, || FOR_ZOTERO_ORG.is_in_there(db, child, &g.key))?;
            found.push((g.key.clone(), child.to_owned()));
        }
    }
    Ok(found)
}

/// Push everything queued. Returns `CoreError::Http { status: 412, .. }` when the library moved.
pub fn push_once(ctx: &PushContext<'_>) -> CoreResult<PushResult> {
    let db = ctx.db;
    let ref_lib = ctx
        .ref_lib
        .clone()
        .unwrap_or_else(|| user_ref(ctx.user_id));
    if ref_lib.id == USER_LIBRARY && !is_linked(db)? {
        // A push records baselines for objects that Zotero on this computer may never have had.
        set_state(db, ZOTERO_LOCAL_SOURCE_KEY, None)?;
    }
    let mut out = PushResult::default();
    let folders = folders_there(ctx, &ref_lib)?;
    let plan = build_push(
        db,
        ctx.fs,
        ctx.data_dir,
        ref_lib.id,
        ctx.files_config,
        ctx.zotero_base,
        ctx.now_iso,
    )?;

    // Drop items/collections created and erased before ever reaching zotero.org
    let dropped_only = PushPlan {
        dropped: plan.dropped.clone(),
        ..Default::default()
    };
    complete_push(db, ctx.fs, &dropped_only, &[], None)?;

    let item_versions = known_versions(db, EntityType::Item)?;
    let ann_versions = known_versions(db, EntityType::Annotation)?;
    let coll_versions = known_versions(db, EntityType::Collection)?;

    let mut coll_up: Vec<Payload> = Vec::new();
    let mut item_up: Vec<Payload> = Vec::new();
    let mut item_del: Vec<WriteId> = Vec::new();
    let mut coll_del: Vec<WriteId> = Vec::new();
    let mut nothing_new: Vec<WriteId> = Vec::new();
    let linked = ref_lib.id == USER_LIBRARY && is_linked(db)?;
    let mut sets_sent: HashMap<WriteId, Map<String, Value>> = HashMap::new();

    for w in &plan.writes {
        match w.op {
            WriteOp::Upsert => {
                let (versions, list) = match w.entity_type {
                    EntityType::Collection => (&coll_versions, &mut coll_up),
                    EntityType::Annotation => (&ann_versions, &mut item_up),
                    EntityType::Item => (&item_versions, &mut item_up),
                };
                let mut payload = payload_for(w, versions);
                if versions.contains_key(&w.key)
                    && let Some(base) = FOR_ZOTERO_ORG.pristine(db, w.entity_type, &w.key)?
                {
                    let there = if linked { sets_on_server(db, w.entity_type, &w.key)? } else { None };
                    let sets = there.map(|mut there| {
                        for field in SETS {
                            let ours = payload.body.get(field);
                            let mut value = set_to_send(field, base.get(field), ours, there.get(field));
                            if w.entity_type == EntityType::Annotation && field == "tags" {
                                value = tags_for_web(Some(&value));
                            }
                            there.insert(field.to_owned(), value);
                        }
                        there
                    });
                    // A version that was sent may have arrived, so what differs from it counts too.
                    let sent = FOR_ZOTERO_ORG.sent(db, w.entity_type, &w.key)?;
                    let full = payload.body.clone();
                    payload.body = changes_since(base, w, payload.body);
                    for sent in sent {
                        for (field, value) in changes_since(sent, w, full.clone()) {
                            payload.body.entry(field).or_insert(value);
                        }
                    }
                    if let Some(sets) = sets {
                        for field in SETS {
                            if let Some(value) = payload.body.get_mut(field) {
                                value.clone_from(&sets[field]);
                            }
                        }
                        sets_sent.insert((w.entity_type, w.key.clone()), sets);
                    }
                    // A change that came back from zotero.org, or was undone, is no change any more.
                    let bookkeeping = ["key", "version", "dateModified"];
                    if payload.body.keys().all(|field| bookkeeping.contains(&field.as_str())) {
                        nothing_new.push((w.entity_type, w.key.clone()));
                        continue;
                    }
                }
                list.push(payload);
            }
            WriteOp::Erase => match w.entity_type {
                EntityType::Collection => coll_del.push((w.entity_type, w.key.clone())),
                EntityType::Item | EntityType::Annotation => {
                    item_del.push((w.entity_type, w.key.clone()));
                }
            },
            WriteOp::Trash | WriteOp::Restore => {}
        }
    }

    if !nothing_new.is_empty() {
        let ids = nothing_new.iter().map(|(kind, key)| (*kind, key.as_str())).collect();
        complete_push(db, ctx.fs, &sub_plan(&plan, &ids), &[], ctx.own_storage_dir)?;
    }
    if coll_up.is_empty() && item_up.is_empty() && item_del.is_empty() && coll_del.is_empty() {
        return Ok(out);
    }

    let mut lost: Vec<String> = Vec::new();
    let mut moved_out: HashSet<String> = HashSet::new();
    let mut v = web_versions(db, ref_lib.id)?.write;
    let u = &ref_lib.prefix;

    let mut finish = |ids: &[WriteId], failed: &HashMap<WriteId, String>| -> CoreResult<()> {
        let id_set: HashSet<(EntityType, &str)> =
            ids.iter().map(|(ty, k)| (*ty, k.as_str())).collect();
        let results: Vec<ZoteroWriteResult> = ids
            .iter()
            .map(|id| match failed.get(id) {
                Some(err) => ZoteroWriteResult {
                    entity_type: id.0,
                    key: id.1.clone(),
                    ok: false,
                    error: Some(err.clone()),
                    path: None,
                },
                None => ZoteroWriteResult {
                    entity_type: id.0,
                    key: id.1.clone(),
                    ok: true,
                    error: None,
                    path: None,
                },
            })
            .collect();
        let done = complete_push(
            db,
            ctx.fs,
            &sub_plan(&plan, &id_set),
            &results,
            ctx.own_storage_dir,
        )?;
        out.pushed += done.done;
        out.failed += done.failed.len();
        if !done.failed.is_empty() && out.error.is_none() {
            out.error = Some(format!(
                "{} change(s) not accepted by zotero.org; {}: {}",
                done.failed.len(),
                done.failed[0].key,
                done.failed[0].error
            ));
        }
        Ok(())
    };

    for (endpoint, list) in [("collections", &coll_up), ("items", &item_up)] {
        for batch in list.chunks(BATCH) {
            let mut headers = BTreeMap::new();
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
            headers.insert("If-Unmodified-Since-Version".to_owned(), v.to_string());
            headers.insert("Zotero-Write-Token".to_owned(), generate_write_token());
            let body_vals: Vec<Value> = batch
                .iter()
                .map(|p| Value::Object(p.body.clone()))
                .collect();
            let body = serde_json::to_vec(&body_vals)?;
            let ids: HashSet<(EntityType, &str)> = batch.iter().map(|p| (p.entity_type, p.key.as_str())).collect();
            let sending = plan.writes.iter().filter(|w| {
                matches!(w.op, WriteOp::Upsert) && ids.contains(&(w.entity_type, w.key.as_str()))
            });
            let notes = FOR_ZOTERO_ORG.note_sent(
                db,
                sending.filter_map(|w| Some((w.entity_type, w.key.as_str(), w.data.as_ref()?))),
            )?;

            let (res, clear) = ctx.client.request_clear(
                ctx.http,
                "POST",
                &format!("{u}/{endpoint}"),
                RequestInitEx {
                    headers,
                    body: Some(body),
                    ..Default::default()
                },
            )?;
            if !is_ok_status(res.status) {
                if clear && (400..500).contains(&res.status) {
                    FOR_ZOTERO_ORG.forget_sent(db, &notes)?;
                }
                return Err(failure(&res));
            }
            v = library_version(&res).unwrap_or(v);

            let parsed: WriteResponseBody = serde_json::from_slice(&res.body)?;
            let mut failed_map: HashMap<WriteId, String> = HashMap::new();
            let mut seen: Vec<VersionRecord> = Vec::new();
            let mut unchanged: Vec<WriteId> = Vec::new();
            let mut item_v: HashMap<String, i64> = HashMap::new();
            let mut coll_v: HashMap<String, i64> = HashMap::new();

            for (i, p) in batch.iter().enumerate() {
                let idx = i.to_string();
                if let Some(ok) = parsed.successful.get(&idx) {
                    let ver = ok
                        .version
                        .or_else(|| ok.data.as_ref().and_then(|d| d.version))
                        .unwrap_or(v);
                    seen.push(VersionRecord {
                        entity_type: p.entity_type,
                        key: p.key.clone(),
                        version: ver,
                    });
                    if p.entity_type == EntityType::Collection {
                        coll_v.insert(p.key.clone(), ver);
                    } else {
                        item_v.insert(p.key.clone(), ver);
                    }
                } else if parsed.unchanged.contains_key(&idx) {
                    unchanged.push((p.entity_type, p.key.clone()));
                } else {
                    let err = parsed.failed.get(&idx);
                    if p.entity_type == EntityType::Collection && err.and_then(|e| e.code) == Some(404) {
                        lost.push(p.key.clone());
                    }
                    if err.and_then(|e| e.code) == Some(412) {
                        out.conflicted = true;
                    }
                    let msg = err
                        .and_then(|e| e.message.clone())
                        .unwrap_or_else(|| match err.and_then(|e| e.code) {
                            Some(code) => format!("write failed ({code})"),
                            None => "write failed".to_owned(),
                        });
                    if (err.and_then(|e| e.code) == Some(413)
                        || err.and_then(|e| e.code) == Some(507)
                        || is_storage_quota_body(msg.as_bytes()))
                        && out.storage_quota_exceeded.is_none()
                    {
                        out.storage_quota_exceeded = Some(format_storage_quota_message(Some(&msg)));
                    }
                    failed_map.insert((p.entity_type, p.key.clone()), msg);
                }
            }
            // First of all: until this is saved, Zinc does not know that its edits arrived.
            note_accepted(db, &plan, &sets_sent, &seen, &unchanged)?;
            // An object that the answer does not mention may have arrived all the same.
            let refused: HashSet<WriteId> = batch
                .iter()
                .enumerate()
                .filter(|(i, _)| parsed.failed.contains_key(&i.to_string()))
                .map(|(_, p)| (p.entity_type, p.key.clone()))
                .collect();
            let refused = |note: &&SentNote| refused.contains(&(note.entity_type, note.key.clone()));
            FOR_ZOTERO_ORG.forget_sent(db, notes.iter().filter(refused))?;
            set_web_versions(db, ref_lib.id, None, Some(v))?;
            set_server_versions(db, &item_v, &coll_v)?;
            let batch_ids: Vec<WriteId> = batch
                .iter()
                .map(|p| (p.entity_type, p.key.clone()))
                .collect();
            finish(&batch_ids, &failed_map)?;
            let sent = batch_ids.iter().filter(|id| id.0 == EntityType::Collection && !failed_map.contains_key(*id));
            moved_out.extend(sent.map(|id| id.1.clone()));
        }
        // zotero.org deleted these with the folder they were in, and named only that one. They are new
        // to it now. Their papers wait: it does not put a paper into a folder that it does not have.
        if !lost.is_empty() {
            in_tx(db, || lost.iter().try_for_each(|key| FOR_ZOTERO_ORG.send_again(db, key)))?;
            out.conflicted = true;
            return Ok(out);
        }
    }

    // A folder that stays is still in there when it could not be moved out: the deletion has to wait.
    // So has that of the folder around it, and so on.
    loop {
        let erased: HashSet<String> = coll_del.iter().map(|d| d.1.clone()).collect();
        coll_del.retain(|(_, folder)| {
            folders.iter().filter(|(parent, _)| parent == folder).all(|(_, child)| moved_out.contains(child) || erased.contains(child))
        });
        if coll_del.len() == erased.len() {
            break;
        }
    }
    inner_folders_first(ctx, u, &mut coll_del)?;
    for (kind, keys) in [("items", &item_del), ("collections", &coll_del)] {
        for batch in keys.chunks(BATCH) {
            let mut query = BTreeMap::new();
            let qkey = if kind == "items" {
                "itemKey"
            } else {
                "collectionKey"
            };
            let batch_keys: Vec<&str> = batch.iter().map(|(_, k)| k.as_str()).collect();
            query.insert(qkey.to_owned(), batch_keys.join(","));
            let mut headers = BTreeMap::new();
            headers.insert("If-Unmodified-Since-Version".to_owned(), v.to_string());

            let res = ctx.client.request(
                ctx.http,
                "DELETE",
                &format!("{u}/{kind}"),
                RequestInitEx {
                    query,
                    headers,
                    ..Default::default()
                },
            )?;
            if !is_ok_status(res.status) && res.status != 404 {
                return Err(failure(&res));
            }
            v = library_version(&res).unwrap_or(v);
            set_web_versions(db, ref_lib.id, None, Some(v))?;

            let mut forget = Vec::new();
            if kind == "collections" {
                for (_, key) in batch {
                    forget.push(KeyRecord {
                        entity_type: EntityType::Collection,
                        key: key.clone(),
                    });
                }
            } else {
                for (_, key) in batch {
                    forget.push(KeyRecord {
                        entity_type: EntityType::Item,
                        key: key.clone(),
                    });
                    forget.push(KeyRecord {
                        entity_type: EntityType::Annotation,
                        key: key.clone(),
                    });
                }
            }
            forget_versions(db, &forget)?;
            finish(batch, &HashMap::new())?;
        }
    }

    Ok(out)
}

/// zotero.org deletes what is in a folder without telling anyone, unless it was named before. Someone can
/// have moved one of these folders into another one there, so the order here is not enough.
fn inner_folders_first(ctx: &PushContext<'_>, prefix: &str, folders: &mut [WriteId]) -> CoreResult<()> {
    if folders.len() < 2 {
        return Ok(());
    }
    let mut parents: HashMap<String, String> = HashMap::new();
    for batch in folders.chunks(BATCH) {
        let keys: Vec<&str> = batch.iter().map(|(_, k)| k.as_str()).collect();
        let query = BTreeMap::from([("collectionKey".to_owned(), keys.join(","))]);
        let path = format!("{prefix}/collections");
        let res = ctx.client.request(ctx.http, "GET", &path, RequestInitEx { query, ..Default::default() })?;
        if !is_ok_status(res.status) {
            return Err(failure(&res));
        }
        let found: Vec<Value> = serde_json::from_slice(&res.body)?;
        parents.extend(found.iter().filter_map(|folder| {
            let parent = folder["data"]["parentCollection"].as_str()?;
            Some((folder["key"].as_str()?.to_owned(), parent.to_owned()))
        }));
    }
    let depth = |key: &str| {
        std::iter::successors(parents.get(key), |parent| parents.get(*parent)).take(folders.len()).count()
    };
    let depths: HashMap<String, usize> = folders.iter().map(|(_, key)| (key.clone(), depth(key))).collect();
    folders.sort_by_key(|(_, key)| std::cmp::Reverse(depths[key]));
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::create_collection;
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;
    use zn_base::traits::{HttpRequest, HttpResponse};
    use crate::websync::client::{ClientOptions, is_precondition_failed};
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
    fn linked_file_paths_reach_the_payload_in_zotero_form() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, path) in [
            ("LINKBASE", "/papers/moved/a.pdf"),
            ("LINKAWAY", "/elsewhere/b.pdf"),
        ] {
            let data = json!({ "itemType": "attachment", "linkMode": "linked_file", "title": key });
            create_item(
                &db,
                data.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
                &[SqlValue::Text(key.into()), SqlValue::Text(path.into())],
            )
            .unwrap();
        }

        let plan =
            build_push(&db, &NativeFs, "/tmp", 1, None, Some("/papers"), None).unwrap();
        let sent = |key: &str| {
            let write = plan
                .writes
                .iter()
                .find(|w| w.key == key && w.op == WriteOp::Upsert)
                .unwrap();
            payload_for(write, &HashMap::new()).body.get("path").cloned()
        };
        assert_eq!(sent("LINKBASE"), Some(json!("attachments:moved/a.pdf")));
        assert_eq!(sent("LINKAWAY"), Some(json!("/elsewhere/b.pdf")));
    }

    const LINK_KEY: &str = "LINKMOVE";

    /// A library holding one linked attachment at `path`, with nothing queued for upload.
    fn linked_library(path: Option<&str>) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        if let Some(path) = path {
            let data = json!({ "itemType": "attachment", "linkMode": "linked_file", "title": "x" });
            create_item(
                &db,
                data.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(LINK_KEY.into()),
                    ..Default::default()
                },
            )
            .unwrap();
            link(&db, path);
            db.execute("DELETE FROM sync_outbox", &[]).unwrap();
        }
        db
    }

    fn link(db: &RusqliteBackend, path: &str) {
        db.execute(
            "INSERT OR REPLACE INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
            &[SqlValue::Text(LINK_KEY.into()), SqlValue::Text(path.into())],
        )
        .unwrap();
    }

    /// Queues the item and returns the plan with what would be posted for it.
    fn link_push(db: &RusqliteBackend, base: Option<&str>) -> (PushPlan, Map<String, Value>) {
        db.execute(
            "INSERT OR IGNORE INTO sync_outbox(type, key, op, library_id) VALUES('item', ?, 'upsert', 1)",
            &[SqlValue::Text(LINK_KEY.into())],
        )
        .unwrap();
        let plan = build_push(db, &NativeFs, "/tmp", 1, None, base, None).unwrap();
        let write = plan
            .writes
            .iter()
            .find(|w| w.key == LINK_KEY && w.op == WriteOp::Upsert)
            .unwrap();
        let body = payload_for(write, &HashMap::new()).body;
        (plan, body)
    }

    fn record_link_version(db: &RusqliteBackend, version: i64) {
        let row = VersionRecord {
            entity_type: EntityType::Item,
            key: LINK_KEY.into(),
            version,
        };
        write_version(db, &row).unwrap();
    }

    /// Pushes the item as accepted by zotero.org and returns what it was sent.
    fn link_publish(db: &RusqliteBackend, base: Option<&str>, version: i64) -> Map<String, Value> {
        let (plan, body) = link_push(db, base);
        let ok = ZoteroWriteResult {
            entity_type: EntityType::Item,
            key: LINK_KEY.into(),
            ok: true,
            error: None,
            path: None,
        };
        complete_push(db, &NativeFs, &plan, &[ok], None).unwrap();
        record_link_version(db, version);
        body
    }

    /// Pulls zotero.org's `data` into `db` and returns the path it then stores.
    fn link_pull(
        db: &RusqliteBackend,
        base: Option<&str>,
        data: &Map<String, Value>,
        version: i64,
    ) -> Option<String> {
        let mut data = data.clone();
        data.insert("version".into(), json!(version));
        let changes = crate::websync::pull::RemoteChanges {
            upserts: vec![crate::websync::pull::RemoteUpsert {
                entity_type: EntityType::Item,
                key: LINK_KEY.into(),
                data,
                date_modified: "2026-06-01T10:00:00Z".into(),
            }],
            deletes: vec![],
            ..Default::default()
        };
        crate::websync::pull::apply_changes(db, &NativeFs, &changes, "/tmp", 1, None, base, None)
            .unwrap();
        record_link_version(db, version);
        let rows = db
            .query_rows(
                "SELECT path FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(LINK_KEY.into())],
            )
            .unwrap();
        rows[0].get_str("path").map(str::to_owned)
    }

    #[test]
    fn a_linked_file_follows_between_libraries_with_different_base_folders() {
        let a = linked_library(Some("/a/papers/x.pdf"));
        let (b, no_base) = (linked_library(None), linked_library(None));

        let sent = link_publish(&a, Some("/a/papers"), 1);
        assert_eq!(sent["path"], "attachments:x.pdf");
        assert_eq!(link_pull(&b, Some("/b/library"), &sent, 1).as_deref(), Some("attachments:x.pdf"));

        link(&a, "/a/papers/moved/x.pdf");
        let moved = link_publish(&a, Some("/a/papers"), 2);
        let followed = Some("attachments:moved/x.pdf");
        assert_eq!(link_pull(&b, Some("/b/library"), &moved, 2).as_deref(), followed);
        assert_eq!(link_pull(&no_base, None, &moved, 2).as_deref(), followed);

        for (db, base) in [(&a, Some("/a/papers")), (&b, Some("/b/library")), (&no_base, None)] {
            assert_eq!(link_push(db, base).1.get("path"), None);
        }
    }

    #[test]
    fn a_title_edit_leaves_the_path_of_every_computer_alone() {
        use zn_db::db::items::patch_item_value;
        let file = std::env::temp_dir().join(format!("zn-websync-own-link-{}.pdf", std::process::id()));
        std::fs::write(&file, b"%PDF").unwrap();
        let b_path = file.to_string_lossy().into_owned();
        let a_path = "/computer-a/papers/x.pdf";

        let a = linked_library(Some(a_path));
        let mut remote = link_publish(&a, None, 1);
        assert_eq!(remote["path"], a_path);

        // the other computer already links its own copy of the file
        let b = linked_library(Some(&b_path));
        assert_eq!(link_pull(&b, None, &remote, 1), Some(b_path.clone()));

        patch_item_value(&b, LINK_KEY, &json!({ "title": "Edited on B" })).unwrap();
        let sent = link_publish(&b, None, 2);
        assert_eq!(sent["title"], "Edited on B");
        assert_eq!(sent.get("path"), None);
        remote.extend(sent); // zotero.org keeps the fields a POST leaves out
        assert_eq!(remote["path"], a_path);

        assert_eq!(link_pull(&a, None, &remote, 2).as_deref(), Some(a_path));
        assert_eq!(link_pull(&b, None, &remote, 3), Some(b_path));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn batches_of_50_and_sequential_versions() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        set_web_versions(&db, 1, Some(1), Some(1)).unwrap();

        let _c = create_collection(&db, "Fresh", None, None, Default::default()).unwrap();
        for i in 0..120 {
            let mut m = Map::new();
            m.insert("itemType".into(), json!("journalArticle"));
            m.insert("title".into(), json!(format!("Paper {i}")));
            create_item(&db, &m, None, CreateItemOptions::default()).unwrap();
        }
        assert_eq!(pending_count(&db, 1).unwrap(), 121);

        let calls = Arc::new(Mutex::new(Vec::<(String, String, usize)>::new()));
        let calls_c = Arc::clone(&calls);
        let ver = Arc::new(Mutex::new(1i64));
        let ver_c = Arc::clone(&ver);

        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(move |req| {
                let objs: Vec<Value> = serde_json::from_slice(req.body.as_deref().unwrap()).unwrap();
                let if_unmod = req
                    .headers
                    .get("If-Unmodified-Since-Version")
                    .cloned()
                    .unwrap_or_default();
                let kind = req.url.split('/').next_back().unwrap().to_owned();
                calls_c.lock().unwrap().push((kind, if_unmod, objs.len()));

                let mut v = ver_c.lock().unwrap();
                *v += 1;
                let nv = *v;
                let mut succ = Map::new();
                for (i, o) in objs.iter().enumerate() {
                    succ.insert(
                        i.to_string(),
                        json!({"key": o["key"], "version": nv, "data": o}),
                    );
                }
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), nv.to_string());
                HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&json!({"successful": succ, "unchanged": {}, "failed": {}})).unwrap(),
                }
            }),
        };

        let ctx = PushContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            own_storage_dir: None,
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };

        let res = push_once(&ctx).unwrap();
        assert_eq!(res.pushed, 121);
        assert_eq!(res.failed, 0);
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                ("collections".into(), "1".into(), 1),
                ("items".into(), "2".into(), 50),
                ("items".into(), "3".into(), 50),
                ("items".into(), "4".into(), 20),
            ]
        );
    }

    #[test]
    fn push_returns_412_on_stale_library_version() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut m = Map::new();
        m.insert("itemType".into(), json!("journalArticle"));
        m.insert("title".into(), json!("Mine"));
        create_item(&db, &m, None, CreateItemOptions::default()).unwrap();

        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(|_| HttpResponse {
                status: 412,
                headers: BTreeMap::new(),
                body: b"precondition failed".to_vec(),
            }),
        };
        let ctx = PushContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            own_storage_dir: None,
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        let err = push_once(&ctx).unwrap_err();
        assert!(is_precondition_failed(&err));
    }

    #[test]
    fn collection_upload_does_not_clear_pending_item_sharing_its_key() {
        use zn_db::db::collections::CreateCollectionOptions;
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        set_web_versions(&db, 1, Some(1), Some(1)).unwrap();

        create_collection(
            &db,
            "Shared",
            None,
            None,
            CreateCollectionOptions {
                key: Some("SAMEKEY1".into()),
            },
        )
        .unwrap();
        let mut m = Map::new();
        m.insert("itemType".into(), json!("journalArticle"));
        m.insert("title".into(), json!("Same key"));
        create_item(
            &db,
            &m,
            None,
            CreateItemOptions {
                key: Some("SAMEKEY1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pending_count(&db, 1).unwrap(), 2);

        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(|req| {
                let kind = req.url.split('/').next_back().unwrap().to_owned();
                let body = if kind == "collections" {
                    json!({
                        "successful": {"0": {"key": "SAMEKEY1", "version": 2, "data": {"version": 2}}},
                        "unchanged": {},
                        "failed": {}
                    })
                } else {
                    json!({
                        "successful": {},
                        "unchanged": {},
                        "failed": {"0": {"code": 400, "message": "rejected"}}
                    })
                };
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), "2".to_owned());
                HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&body).unwrap(),
                }
            }),
        };
        let ctx = PushContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            own_storage_dir: None,
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };

        let res = push_once(&ctx).unwrap();
        assert_eq!(res.pushed, 1);
        assert_eq!(res.failed, 1);
        let groups = read_groups(&db, 1).unwrap();
        assert_eq!(groups.len(), 1, "only the rejected item stays queued: {groups:?}");
        assert_eq!(groups[0].entity_type, EntityType::Item);
        assert_eq!(groups[0].key, "SAMEKEY1");
    }

    #[test]
    fn push_surfaces_storage_quota_exceeded_from_failed_entry() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        set_web_versions(&db, 1, Some(1), Some(1)).unwrap();
        let mut m = Map::new();
        m.insert("itemType".into(), json!("journalArticle"));
        m.insert("title".into(), json!("Quota item"));
        create_item(&db, &m, None, CreateItemOptions::default()).unwrap();

        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let http = TestHttp {
            handler: Box::new(|_| {
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".into(), "2".to_owned());
                HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&json!({
                        "successful": {},
                        "unchanged": {},
                        "failed": {"0": {"code": 413, "message": "Storage quota exceeded"}}
                    }))
                    .unwrap(),
                }
            }),
        };
        let ctx = PushContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            own_storage_dir: None,
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };

        let res = push_once(&ctx).unwrap();
        assert_eq!(res.failed, 1);
        let quota = res.storage_quota_exceeded.expect("quota error populated");
        assert!(quota.contains(crate::websync::client::STORAGE_SETTINGS_URL));
    }
}
