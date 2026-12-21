//! Push to zotero.org (`core/src/websync/push.ts`) and outbox coalescing/completion (`core/src/sync/build.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::resolve_now_iso;
use zn_base::error::CoreResult;
use zn_db::files::storage::{
    FilesConfig, join_rel, path_basename, relative_under_platform, resolve_stored_path,
};
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend, SqlValue};
use crate::websync::client::{
    RequestInitEx, ZoteroWebClient, failure, format_storage_quota_message, is_ok_status,
    is_storage_quota_body, library_version,
};
use crate::websync::convert::annotation_to_remote;
use crate::websync::library::{LibraryRef, set_web_versions, user_ref, web_versions};
use crate::websync::pull::{
    EntityType, KeyRecord, VersionRecord, forget_versions, known_versions, record_versions,
};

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
    Ok(groups)
}

pub fn pending_count(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let rows = db.query_rows(
        "SELECT count(*) AS n FROM (SELECT 1 FROM sync_outbox WHERE library_id = ? GROUP BY type, key)",
        &[SqlValue::Integer(library_id)],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0))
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

fn has_sync_base(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sync_base WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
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
    let now = resolve_now_iso(db, now_override);

    struct RankedWrites {
        rank: usize,
        sort: usize,
        writes: Vec<ZoteroWrite>,
    }
    struct RankedErase {
        rank: usize,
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
                    if !has_sync_base(db, EntityType::Item, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(RankedErase {
                            rank: 1,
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
                        if let Some(p) = att_path {
                            if link_mode == "linked_file" {
                                if let Some(resolved) =
                                    resolve_stored_path(&cfg, zotero_base, Some(p))
                                {
                                    data.insert("path".to_owned(), Value::String(resolved));
                                }
                            }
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
                    if !has_sync_base(db, EntityType::Collection, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(RankedErase {
                            rank: 2,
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
                    if !has_sync_base(db, EntityType::Annotation, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(RankedErase {
                            rank: 0,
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
    erases.sort_by(|a, b| a.rank.cmp(&b.rank));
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
        let _ = db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[]);
        inner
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
        body.remove("path");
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
        let _ = db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[]);
        inner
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

/// Push everything queued. Returns `CoreError::Http { status: 412, .. }` when the library moved.
pub fn push_once(ctx: &PushContext<'_>) -> CoreResult<PushResult> {
    let db = ctx.db;
    let ref_lib = ctx
        .ref_lib
        .clone()
        .unwrap_or_else(|| user_ref(ctx.user_id));
    let mut out = PushResult::default();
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

    for w in &plan.writes {
        match w.op {
            WriteOp::Upsert => match w.entity_type {
                EntityType::Collection => coll_up.push(payload_for(w, &coll_versions)),
                EntityType::Annotation => item_up.push(payload_for(w, &ann_versions)),
                EntityType::Item => item_up.push(payload_for(w, &item_versions)),
            },
            WriteOp::Erase => match w.entity_type {
                EntityType::Collection => coll_del.push((w.entity_type, w.key.clone())),
                EntityType::Item | EntityType::Annotation => {
                    item_del.push((w.entity_type, w.key.clone()));
                }
            },
            WriteOp::Trash | WriteOp::Restore => {}
        }
    }

    if coll_up.is_empty() && item_up.is_empty() && item_del.is_empty() && coll_del.is_empty() {
        return Ok(out);
    }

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

            let res = ctx.client.request(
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
                return Err(failure(&res));
            }
            v = library_version(&res).unwrap_or(v);
            set_web_versions(db, ref_lib.id, None, Some(v))?;

            let parsed: WriteResponseBody = serde_json::from_slice(&res.body)?;
            let mut failed_map: HashMap<WriteId, String> = HashMap::new();
            let mut seen: Vec<VersionRecord> = Vec::new();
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
                    // already identical on server: nothing to record
                } else {
                    let err = parsed.failed.get(&idx);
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
            record_versions(db, &seen)?;
            set_server_versions(db, &item_v, &coll_v)?;
            let batch_ids: Vec<WriteId> = batch
                .iter()
                .map(|p| (p.entity_type, p.key.clone()))
                .collect();
            finish(&batch_ids, &failed_map)?;
        }
    }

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
