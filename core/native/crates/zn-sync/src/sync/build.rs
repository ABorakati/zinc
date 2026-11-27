//! Push side: turn `sync_outbox` into `ZoteroWrite[]` from the current Zinc database state
//! (`core/src/sync/build.ts`).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use zn_db::db::keys::in_tx;
use zn_base::error::CoreResult;
use zn_db::files::storage::{FilesConfig, path_basename, relative_under, resolve_stored_path};
use crate::sync::protocol::{
    BASELINE_CHANGED, EntityType, WriteOp, ZoteroJson, ZoteroWrite, ZoteroWriteFile,
    ZoteroWriteResult,
};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::util::platform_dirs::join_path;

#[derive(Debug, Clone)]
pub struct Group {
    pub entity_type: EntityType,
    pub key: String,
    pub max_seq: i64,
    pub ops: HashSet<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PushPlan {
    pub writes: Vec<ZoteroWrite>,
    pub groups: Vec<Group>,
    pub dropped: Vec<Group>,
    pub base: HashMap<(EntityType, String), String>,
    pub base_remove: HashSet<(EntityType, String)>,
    pub files: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushFailure {
    pub key: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Completion {
    pub done: usize,
    pub failed: Vec<PushFailure>,
}

/// The queued changes of one library (`1` = My Library by default).
pub fn read_groups(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<Group>> {
    let rows = db.query_rows(
        "SELECT seq, type, key, op FROM sync_outbox WHERE library_id = ? ORDER BY seq",
        &[SqlValue::Integer(library_id)],
    )?;
    let mut groups: Vec<Group> = Vec::new();
    let mut index: HashMap<(EntityType, String), usize> = HashMap::new();
    for r in rows {
        let Some(seq) = r.get_i64("seq") else {
            continue;
        };
        let Some(et) = r.get_str("type").and_then(EntityType::parse) else {
            continue;
        };
        let Some(key) = r.get_str("key") else {
            continue;
        };
        let Some(op) = r.get_str("op") else {
            continue;
        };
        let id = (et, key.to_owned());
        if let Some(&idx) = index.get(&id) {
            let g = &mut groups[idx];
            if seq > g.max_seq {
                g.max_seq = seq;
            }
            g.ops.insert(op.to_owned());
        } else {
            index.insert(id, groups.len());
            let mut ops = HashSet::new();
            ops.insert(op.to_owned());
            groups.push(Group {
                entity_type: et,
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

#[cfg(not(target_arch = "wasm32"))]
fn real_path_str(p: &str) -> String {
    use std::path::{Path, PathBuf};
    let abs = {
        let path = Path::new(p);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        }
    };
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut at = abs.clone();
    loop {
        if let Ok(canon) = std::fs::canonicalize(&at) {
            let mut out = canon;
            for seg in rest.into_iter().rev() {
                out.push(seg);
            }
            return out.to_string_lossy().into_owned();
        }
        let Some(name) = at.file_name().map(|s| s.to_os_string()) else {
            return abs.to_string_lossy().into_owned();
        };
        rest.push(name);
        if !at.pop() {
            return abs.to_string_lossy().into_owned();
        }
    }
}

/// True when `file` lies strictly inside `dir` (resolving symlinks on native platforms).
pub fn is_inside(file: &str, dir: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let rf = real_path_str(file);
        let rd = real_path_str(dir);
        relative_under(&rf, &rd).is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        relative_under(file, dir).is_some()
    }
}

fn depth(db: &dyn SqlBackend, table: &str, key: &str) -> i64 {
    let mut d = 0i64;
    let mut cur = Some(key.to_owned());
    for _ in 0..64 {
        let Some(k) = cur.take() else {
            break;
        };
        let sql = format!("SELECT parent_key FROM {table} WHERE key = ?");
        let next = db
            .query_rows(&sql, &[SqlValue::Text(k)])
            .ok()
            .and_then(|rows| rows.into_iter().next())
            .and_then(|r| r.get_str("parent_key").map(str::to_owned))
            .filter(|s| !s.is_empty());
        if next.is_some() {
            d += 1;
        }
        cur = next;
    }
    d
}

fn has_base(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sync_base WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(!rows.is_empty())
}

fn base_of(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<Option<String>> {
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

pub(crate) fn main_db_file(db: &dyn SqlBackend) -> Option<String> {
    db.query_rows("PRAGMA database_list", &[])
        .ok()?
        .into_iter()
        .find(|r| r.get_str("name") == Some("main"))
        .and_then(|r| r.get_str("file").map(str::to_owned))
        .filter(|s| !s.is_empty())
}

pub fn build_push_with(
    db: &dyn SqlBackend,
    data_dir: &str,
    library_id: i64,
    fs: Option<&dyn FsBackend>,
    files_cfg: &FilesConfig,
    zotero_base: Option<&str>,
    now: &str,
) -> CoreResult<PushPlan> {
    let mut plan = PushPlan::default();
    let storage_dir = join_path(data_dir, &["storage"]);

    struct UpsertBatch {
        rank: u8,
        sort: i64,
        writes: Vec<ZoteroWrite>,
    }
    struct EraseBatch {
        rank: u8,
        write: ZoteroWrite,
    }
    let mut upserts: Vec<UpsertBatch> = Vec::new();
    let mut erases: Vec<EraseBatch> = Vec::new();

    for g in read_groups(db, library_id)? {
        let id = (g.entity_type, g.key.clone());
        match g.entity_type {
            EntityType::Item => {
                let rows = db.query_rows(
                    "SELECT key, parent_key, item_type, data, date_modified, deleted FROM items WHERE key = ?",
                    &[SqlValue::Text(g.key.clone())],
                )?;
                let Some(row) = rows.first() else {
                    if !has_base(db, EntityType::Item, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(EraseBatch {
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
                let parent_key = row.get_str("parent_key").map(str::to_owned);
                let item_type = row.get_str("item_type").unwrap_or("").to_owned();
                let date_modified = row.get_str("date_modified").unwrap_or("").to_owned();
                let deleted = row.get_i64("deleted").unwrap_or(0) != 0;
                let data_str = row.get_str("data").unwrap_or("{}");
                let mut data: ZoteroJson = serde_json::from_str(data_str)?;

                data.insert("key".to_owned(), Value::String(key.clone()));
                data.insert(
                    "dateModified".to_owned(),
                    Value::String(date_modified.clone()),
                );

                let tag_rows = db.query_rows(
                    "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
                    &[SqlValue::Text(key.clone())],
                )?;
                let tags: Vec<Value> = tag_rows
                    .iter()
                    .filter_map(|t| {
                        let tag = t.get_str("tag")?;
                        let ty = t.get_i64("type").unwrap_or(0);
                        let mut m = Map::new();
                        m.insert("tag".to_owned(), Value::String(tag.to_owned()));
                        if ty != 0 {
                            m.insert("type".to_owned(), Value::from(ty));
                        }
                        Some(Value::Object(m))
                    })
                    .collect();
                data.insert("tags".to_owned(), Value::Array(tags));

                if let Some(pk) = &parent_key {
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
                        .filter_map(|c| c.get_str("collection_key").map(|s| Value::String(s.to_owned())))
                        .collect();
                    data.insert("collections".to_owned(), Value::Array(colls));
                }

                if deleted {
                    data.insert("deleted".to_owned(), Value::from(1));
                } else {
                    data.remove("deleted");
                }

                let baseline = base_of(db, EntityType::Item, &key)?;
                let mut file_for_write: Option<ZoteroWriteFile> = None;

                if item_type == "attachment" {
                    let att_rows = db.query_rows(
                        "SELECT link_mode, content_type, path FROM attachments WHERE item_key = ?",
                        &[SqlValue::Text(key.clone())],
                    )?;
                    if let Some(att) = att_rows.first() {
                        let link_mode = att.get_str("link_mode").unwrap_or("");
                        let content_type = att.get_str("content_type");
                        let att_path = att.get_str("path");
                        if link_mode == "linked_file"
                            && let Some(p) = att_path
                            && let Some(resolved) =
                                resolve_stored_path(files_cfg, zotero_base, Some(p))
                        {
                            data.insert("path".to_owned(), Value::String(resolved));
                        }
                        if link_mode.starts_with("imported_")
                            && let Some(p) = att_path
                            && fs.is_some_and(|f| f.exists(p))
                            && !is_inside(p, &storage_dir)
                        {
                            let filename = path_basename(p).to_owned();
                            data.insert("filename".to_owned(), Value::String(filename.clone()));
                            let ct = content_type
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    data.get("contentType")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                })
                                .unwrap_or("application/octet-stream")
                                .to_owned();
                            file_for_write = Some(ZoteroWriteFile {
                                path: p.to_owned(),
                                filename,
                                content_type: ct,
                            });
                            plan.files.insert(key.clone(), p.to_owned());
                        }
                    }
                }

                let mut writes = vec![ZoteroWrite {
                    entity_type: EntityType::Item,
                    op: WriteOp::Upsert,
                    key: key.clone(),
                    data: Some(data),
                    file: file_for_write,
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
                upserts.push(UpsertBatch {
                    rank: 1,
                    sort: depth(db, "items", &key),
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
                    if !has_base(db, EntityType::Collection, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(EraseBatch {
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
                    Some(pk) => Value::String(pk.to_owned()),
                    None => Value::Bool(false),
                };
                let mut data = Map::new();
                data.insert("key".to_owned(), Value::String(key.clone()));
                data.insert("name".to_owned(), Value::String(name));
                data.insert("parentCollection".to_owned(), parent_val);
                data.insert("relations".to_owned(), Value::Object(Map::new()));
                upserts.push(UpsertBatch {
                    rank: 0,
                    sort: depth(db, "collections", &key),
                    writes: vec![ZoteroWrite {
                        entity_type: EntityType::Collection,
                        op: WriteOp::Upsert,
                        key,
                        data: Some(data),
                        file: None,
                        baseline: None,
                    }],
                });
                plan.base.insert(id, now.to_owned());
                plan.groups.push(g);
            }
            EntityType::Annotation => {
                let rows = db.query_rows(
                    "SELECT key, attachment_key, data, date_modified FROM annotations WHERE key = ?",
                    &[SqlValue::Text(g.key.clone())],
                )?;
                let Some(row) = rows.first() else {
                    if !has_base(db, EntityType::Annotation, &g.key)? {
                        plan.dropped.push(g);
                    } else {
                        erases.push(EraseBatch {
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
                let date_modified = row.get_str("date_modified").unwrap_or("").to_owned();
                let mut data: ZoteroJson = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
                data.insert("key".to_owned(), Value::String(key.clone()));
                data.insert("parentItem".to_owned(), Value::String(attachment_key));
                let ann_base = base_of(db, EntityType::Annotation, &key)?;
                upserts.push(UpsertBatch {
                    rank: 2,
                    sort: 0,
                    writes: vec![ZoteroWrite {
                        entity_type: EntityType::Annotation,
                        op: WriteOp::Upsert,
                        key,
                        data: Some(data),
                        file: None,
                        baseline: ann_base,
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

pub fn build_push(db: &dyn SqlBackend, data_dir: &str, library_id: i64) -> CoreResult<PushPlan> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use zn_db::db::keys::now_iso;
        use zn_db::files::storage::{NativeFs, read_config, zotero_base_pref};
        let db_file = main_db_file(db);
        let cfg = read_config(db_file.as_deref());
        let zbase = zotero_base_pref(None);
        let now = now_iso();
        build_push_with(
            db,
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
        build_push_with(
            db,
            data_dir,
            library_id,
            None,
            &FilesConfig::default(),
            None,
            &now,
        )
    }
}

pub fn complete_push(
    db: &dyn SqlBackend,
    plan: &PushPlan,
    results: &[ZoteroWriteResult],
    own_storage_dir: Option<&str>,
) -> CoreResult<Completion> {
    let mut failed_keys: HashMap<String, String> = HashMap::new();
    let mut path_by_key: HashMap<String, String> = HashMap::new();
    for r in results {
        if !r.ok {
            failed_keys.insert(
                r.key.clone(),
                r.error.clone().unwrap_or_else(|| "write failed".to_owned()),
            );
        } else if let Some(p) = &r.path {
            path_by_key.insert(r.key.clone(), p.clone());
        }
    }

    let mut out = Completion::default();
    let mut handoffs: Vec<(String, String)> = Vec::new();

    in_tx(db, || {
        db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        let res = (|| -> CoreResult<()> {
            for g in &plan.groups {
                if let Some(err) = failed_keys.get(&g.key) {
                    out.failed.push(PushFailure {
                        key: g.key.clone(),
                        error: err.clone(),
                    });
                    if err.starts_with(BASELINE_CHANGED) {
                        let table = match g.entity_type {
                            EntityType::Item => Some("items"),
                            EntityType::Annotation => Some("annotations"),
                            EntityType::Collection => None,
                        };
                        let local_data = match table {
                            Some(t) => db
                                .query_rows(
                                    &format!("SELECT data FROM {t} WHERE key = ?"),
                                    &[SqlValue::Text(g.key.clone())],
                                )?
                                .first()
                                .and_then(|r| r.get_str("data").map(str::to_owned)),
                            None => None,
                        };
                        let remote_note = json!({
                            "note": "Zotero changed this after the last sync; the local change was not written"
                        })
                        .to_string();
                        db.execute(
                            "INSERT INTO sync_conflicts(type, key, local, remote, resolved) VALUES(?, ?, ?, ?, 'remote')",
                            &[
                                SqlValue::Text(g.entity_type.as_str().to_owned()),
                                SqlValue::Text(g.key.clone()),
                                local_data.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                                SqlValue::Text(remote_note),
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
                let id = (g.entity_type, g.key.clone());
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
                if let (Some(new_path), Some(old_path)) =
                    (path_by_key.get(&g.key), plan.files.get(&g.key))
                {
                    db.execute(
                        "UPDATE attachments SET path = ? WHERE item_key = ?",
                        &[
                            SqlValue::Text(new_path.clone()),
                            SqlValue::Text(g.key.clone()),
                        ],
                    )?;
                    handoffs.push((g.key.clone(), old_path.clone()));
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
        res
    })?;

    #[cfg(not(target_arch = "wasm32"))]
    if let Some(own) = own_storage_dir {
        use std::path::Path;
        for (key, old_path) in handoffs {
            let Some(new_path) = path_by_key.get(&key) else {
                continue;
            };
            if real_path_str(new_path) == real_path_str(&old_path) || !is_inside(&old_path, own) {
                continue;
            }
            let _ = std::fs::remove_file(&old_path);
            if let Some(parent) = Path::new(&old_path).parent() {
                let p_str = parent.to_string_lossy();
                if is_inside(&p_str, own) {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (own_storage_dir, handoffs);

    Ok(out)
}
