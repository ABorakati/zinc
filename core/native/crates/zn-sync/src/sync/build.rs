//! Push side: turn `zotero_outbox` into `ZoteroWrite[]` from the current Zinc database state
//! (`core/src/sync/build.ts`).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::in_tx;
use zn_base::error::CoreResult;
use zn_db::files::storage::{FilesConfig, path_basename, relative_under, resolve_stored_path};
use crate::sync::apply::{has_outbox, web_type};
use crate::sync::link::{from_zotero, is_linked};
use crate::websync::merge::same_version;
use crate::websync::pull::{FOR_LOCAL_ZOTERO, SentNote};
use crate::sync::protocol::{
    EntityType, WriteOp, ZoteroJson, ZoteroWrite, ZoteroWriteFile,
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
        "SELECT seq, type, key, op FROM zotero_outbox WHERE library_id = ? ORDER BY seq",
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

/// Changes that wait for Zotero on this computer.
pub fn pending_count(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    if !is_linked(db)? {
        return Ok(0);
    }
    let rows = db.query_rows(
        "SELECT count(*) AS n FROM (SELECT 1 FROM zotero_outbox WHERE library_id = ? GROUP BY type, key)",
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
        "SELECT 1 FROM zotero_base WHERE type = ? AND key = ?",
        &[
            SqlValue::Text(entity_type.as_str().to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(!rows.is_empty())
}

fn base_of(db: &dyn SqlBackend, entity_type: EntityType, key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT date_modified FROM zotero_base WHERE type = ? AND key = ?",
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

/// Notes what is about to be written into Zotero, in case Zinc stops before it knows that it was.
pub(crate) fn note_writes(db: &dyn SqlBackend, plan: &PushPlan) -> CoreResult<Vec<SentNote>> {
    let upserts = plan.writes.iter().filter(|w| w.op == WriteOp::Upsert);
    let versions = upserts.filter_map(|w| Some((web_type(w.entity_type), w.key.as_str(), w.data.as_ref()?)));
    FOR_LOCAL_ZOTERO.note_sent(db, versions)
}

/// Whether `write` has nothing that Zotero did not have at the last sync.
fn zotero_has(db: &dyn SqlBackend, write: &ZoteroWrite) -> CoreResult<bool> {
    let Some(data) = &write.data else {
        return Ok(false);
    };
    let kind = web_type(write.entity_type);
    let Some(theirs) = FOR_LOCAL_ZOTERO.pristine(db, kind, &write.key)? else {
        return Ok(false);
    };
    if !FOR_LOCAL_ZOTERO.sent(db, kind, &write.key)?.is_empty() {
        return Ok(false);
    }
    // The version from before a linked file was moved does not say where it was.
    let is_link = data.get("linkMode").and_then(Value::as_str) == Some("linked_file");
    Ok(same_version(&theirs, data) && !is_link)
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

    // A change that came back, or was undone, is no change any more.
    let mut told = HashSet::new();
    for u in &upserts {
        let w = &u.writes[0];
        if w.file.is_none() && zotero_has(db, w)? {
            told.insert((w.entity_type, w.key.clone()));
        }
    }
    upserts.retain(|u| !told.contains(&(u.writes[0].entity_type, u.writes[0].key.clone())));
    let (dropped, groups) = plan.groups.into_iter().partition(|g| told.contains(&(g.entity_type, g.key.clone())));
    plan.groups = groups;
    let dropped: Vec<Group> = dropped;
    plan.dropped.extend(dropped);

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
    // The dateModified Zotero now holds for each written object. It can differ from the one Zinc sent:
    // when the two are equal to the second, the writer stamps the current time instead.
    let mut written_dm: HashMap<String, String> = HashMap::new();
    for r in results {
        if !r.ok {
            failed_keys.insert(
                r.key.clone(),
                r.error.clone().unwrap_or_else(|| "write failed".to_owned()),
            );
            continue;
        }
        if let Some(p) = &r.path {
            path_by_key.insert(r.key.clone(), p.clone());
        }
        if let Some(dm) = &r.date_modified {
            // the last write of a key (e.g. a trash after its upsert) is what Zotero holds
            written_dm.insert(r.key.clone(), dm.clone());
        }
    }

    let mut out = Completion::default();
    let mut handoffs: Vec<(String, String)> = Vec::new();

    in_tx(db, || {
        from_zotero(db, || {
            for g in &plan.groups {
                if let Some(err) = failed_keys.get(&g.key) {
                    out.failed.push(PushFailure {
                        key: g.key.clone(),
                        error: err.clone(),
                    });
                    // Refused because Zotero changed it since the last read: the next read brings
                    // that change in and combines the two, so there is nothing to ask yet.
                    continue;
                }

                db.execute(
                    "DELETE FROM zotero_outbox WHERE type = ? AND key = ? AND seq <= ?",
                    &[
                        SqlValue::Text(g.entity_type.as_str().to_owned()),
                        SqlValue::Text(g.key.clone()),
                        SqlValue::Integer(g.max_seq),
                    ],
                )?;
                let id = (g.entity_type, g.key.clone());
                if let Some(planned) = plan.base.get(&id) {
                    // The baseline must be what Zotero holds; otherwise the next write of this object
                    // sees a "newer" Zotero copy and is refused as changed in Zotero, every time.
                    let dm = written_dm.get(&g.key).unwrap_or(planned);
                    db.execute(
                        "INSERT OR REPLACE INTO zotero_base(type, key, date_modified) VALUES(?, ?, ?)",
                        &[
                            SqlValue::Text(g.entity_type.as_str().to_owned()),
                            SqlValue::Text(g.key.clone()),
                            SqlValue::Text(dm.clone()),
                        ],
                    )?;
                }
                if plan.base_remove.contains(&id) {
                    db.execute(
                        "DELETE FROM zotero_base WHERE type = ? AND key = ?",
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
                // What was changed here during the write is compared with what Zotero has now.
                let written = plan.writes.iter().rev().find(|w| {
                    w.op == WriteOp::Upsert && w.entity_type == g.entity_type && w.key == g.key
                });
                if let Some(data) = written.and_then(|w| w.data.as_ref())
                    && has_outbox(db, g.entity_type, &g.key)?
                {
                    FOR_LOCAL_ZOTERO.set_pristine(db, web_type(g.entity_type), &g.key, data)?;
                }
                out.done += 1;
            }
            for g in &plan.dropped {
                db.execute(
                    "DELETE FROM zotero_outbox WHERE type = ? AND key = ? AND seq <= ?",
                    &[
                        SqlValue::Text(g.entity_type.as_str().to_owned()),
                        SqlValue::Text(g.key.clone()),
                        SqlValue::Integer(g.max_seq),
                    ],
                )?;
            }
            Ok(())
        })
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
            if !same_file(Path::new(new_path), Path::new(&old_path)) {
                // It was changed here since Zotero got it. This one stays in use, and is handed over next.
                db.execute(
                    "UPDATE attachments SET path = ? WHERE item_key = ?",
                    &[SqlValue::Text(old_path), SqlValue::Text(key)],
                )?;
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

/// Whether both files can be read and have the same content.
#[cfg(not(target_arch = "wasm32"))]
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    use std::io::BufRead;
    let open = |path| std::fs::File::open(path).map(|f| std::io::BufReader::with_capacity(1 << 16, f));
    let (Ok(mut a), Ok(mut b)) = (open(a), open(b)) else { return false };
    loop {
        let (Ok(x), Ok(y)) = (a.fill_buf(), b.fill_buf()) else { return false };
        let n = x.len().min(y.len());
        if n == 0 {
            return x.len() == y.len();
        }
        if x[..n] != y[..n] {
            return false;
        }
        a.consume(n);
        b.consume(n);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use zn_db::db::libraries::{GroupInfo, assert_writable, upsert_group_library};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;

    use super::*;
    use crate::sync::protocol::BASELINE_CHANGED;

    const T1: &str = "2026-06-01T10:00:00Z";
    const T2: &str = "2026-06-02T10:00:00Z";
    const NOW: &str = "2026-06-10T00:00:00Z";

    static SEQ: AtomicU64 = AtomicU64::new(1);

    /// A throwaway Zotero data folder (with `storage/`) that also holds Zinc's own folders for the test.
    struct Zdir(PathBuf);

    impl Zdir {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("zn-build-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("storage")).unwrap();
            Self(dir)
        }

        fn path(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }

        fn at(&self, rel: &str) -> String {
            self.0.join(rel).to_string_lossy().into_owned()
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

    fn group(db: &dyn SqlBackend, group_id: i64, editable: bool) -> i64 {
        upsert_group_library(
            db,
            &GroupInfo {
                group_id,
                name: format!("Group {group_id}"),
                editable,
                files_editable: editable,
                version: 1,
            },
        )
        .unwrap()
        .id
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

    fn insert_item(
        db: &dyn SqlBackend,
        key: &str,
        item_type: &str,
        parent: Option<&str>,
        extra: Value,
        deleted: bool,
        library_id: i64,
    ) {
        let mut data = extra;
        data["key"] = json!(key);
        data["itemType"] = json!(item_type);
        data["dateAdded"] = json!(T1);
        data["dateModified"] = json!(T1);
        let title = data["title"].as_str().unwrap_or("").to_owned();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(item_type.to_owned()),
                parent.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Text(title),
                SqlValue::Text(data.to_string()),
                SqlValue::Text(T1.to_owned()),
                SqlValue::Text(T1.to_owned()),
                SqlValue::Integer(i64::from(deleted)),
                SqlValue::Integer(library_id),
            ],
        )
        .unwrap();
    }

    fn article(db: &dyn SqlBackend, key: &str, title: &str) {
        insert_item(db, key, "journalArticle", None, json!({ "title": title }), false, 1);
    }

    fn insert_attachment(db: &dyn SqlBackend, key: &str, parent: &str, link_mode: &str, path: &str) {
        insert_item(
            db,
            key,
            "attachment",
            Some(parent),
            json!({ "linkMode": link_mode, "contentType": "application/pdf", "title": path_basename(path) }),
            false,
            1,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, ?, 'application/pdf', ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(link_mode.to_owned()),
                SqlValue::Text(path.to_owned()),
            ],
        )
        .unwrap();
    }

    fn insert_collection(db: &dyn SqlBackend, key: &str, name: &str, parent: Option<&str>, library_id: i64) {
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(name.to_owned()),
                parent.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Integer(library_id),
            ],
        )
        .unwrap();
    }

    fn set_base_row(db: &dyn SqlBackend, kind: &str, key: &str, dm: &str) {
        db.execute(
            "INSERT OR REPLACE INTO zotero_base(type, key, date_modified) VALUES(?, ?, ?)",
            &[
                SqlValue::Text(kind.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(dm.to_owned()),
            ],
        )
        .unwrap();
    }

    fn build(db: &dyn SqlBackend, z: &Zdir, library_id: i64) -> PushPlan {
        build_push_with(
            db,
            &z.path(),
            library_id,
            Some(&NativeFs),
            &FilesConfig::default(),
            None,
            NOW,
        )
        .unwrap()
    }

    fn write_of<'a>(plan: &'a PushPlan, key: &str, op: WriteOp) -> &'a ZoteroWrite {
        plan.writes
            .iter()
            .find(|w| w.key == key && w.op == op)
            .unwrap_or_else(|| panic!("no {op:?} write for {key} in {:?}", plan.writes))
    }

    fn position(plan: &PushPlan, key: &str) -> usize {
        plan.writes.iter().position(|w| w.key == key).unwrap()
    }

    fn ok_result(key: &str, path: Option<String>) -> ZoteroWriteResult {
        ZoteroWriteResult {
            key: key.to_owned(),
            ok: true,
            error: None,
            path,
            changed: Some(true),
            date_modified: None,
        }
    }

    fn failed_result(key: &str, error: &str) -> ZoteroWriteResult {
        ZoteroWriteResult {
            key: key.to_owned(),
            ok: false,
            error: Some(error.to_owned()),
            path: None,
            changed: None,
            date_modified: None,
        }
    }

    #[test]
    fn every_change_kind_becomes_a_write_in_dependency_order() {
        let db = library();
        let z = Zdir::new();
        let inbox_pdf = z.write("inbox/paper.pdf", b"%PDF-1.4 imported");
        let linked_pdf = z.write("linked/notes.pdf", b"%PDF-1.4 linked");

        insert_collection(&db, "COLLTOP1", "Top", None, 1);
        insert_collection(&db, "COLLSUB1", "Sub", Some("COLLTOP1"), 1);
        article(&db, "PAPER001", "A paper");
        db.execute("INSERT INTO item_tags(item_key, tag, type) VALUES('PAPER001', 'red', 0)", &[]).unwrap();
        db.execute("INSERT INTO item_tags(item_key, tag, type) VALUES('PAPER001', 'auto', 1)", &[]).unwrap();
        db.execute("INSERT INTO collection_items(collection_key, item_key) VALUES('COLLSUB1', 'PAPER001')", &[]).unwrap();
        insert_item(&db, "NOTE0001", "note", Some("PAPER001"), json!({ "note": "<p>n</p>" }), false, 1);
        insert_attachment(&db, "ATTIMP01", "PAPER001", "imported_file", &inbox_pdf);
        insert_attachment(&db, "ATTLNK01", "PAPER001", "linked_file", &linked_pdf);
        db.execute(
            "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES('ANNO0001', 'ATTIMP01', '{\"id\":\"ANNO0001\",\"type\":\"highlight\",\"comment\":\"c\"}', ?)",
            &[SqlValue::Text(T1.to_owned())],
        )
        .unwrap();
        // trashed here, restored here, erased here (Zotero knows it), created and erased before any push
        insert_item(&db, "TRASHED1", "journalArticle", None, json!({ "title": "Trashed" }), true, 1);
        insert_item(&db, "RESTOR01", "journalArticle", None, json!({ "title": "Restored" }), true, 1);
        db.execute("DELETE FROM zotero_outbox WHERE key = 'RESTOR01'", &[]).unwrap();
        db.execute("UPDATE items SET deleted = 0 WHERE key = 'RESTOR01'", &[]).unwrap();
        set_base_row(&db, "item", "ERASED01", T1);
        set_base_row(&db, "collection", "COLLGONE", T1);
        for (kind, key) in [("item", "ERASED01"), ("collection", "COLLGONE"), ("item", "NEVER001")] {
            db.execute(
                "INSERT INTO zotero_outbox(type, key, op, library_id) VALUES(?, ?, 'delete', 1)",
                &[SqlValue::Text(kind.to_owned()), SqlValue::Text(key.to_owned())],
            )
            .unwrap();
        }

        let plan = build(&db, &z, 1);

        // order: collections (parent first), items (parents before children), annotations, then erases
        assert!(position(&plan, "COLLTOP1") < position(&plan, "COLLSUB1"));
        assert!(position(&plan, "COLLSUB1") < position(&plan, "PAPER001"));
        assert!(position(&plan, "PAPER001") < position(&plan, "NOTE0001"));
        assert!(position(&plan, "PAPER001") < position(&plan, "ATTIMP01"));
        assert!(position(&plan, "ATTIMP01") < position(&plan, "ANNO0001"));
        assert!(position(&plan, "ANNO0001") < position(&plan, "ERASED01"));
        assert!(position(&plan, "ERASED01") < position(&plan, "COLLGONE"));

        // collections
        let top = write_of(&plan, "COLLTOP1", WriteOp::Upsert);
        assert_eq!(top.entity_type, EntityType::Collection);
        assert_eq!(top.data.as_ref().unwrap()["name"], "Top");
        assert_eq!(top.data.as_ref().unwrap()["parentCollection"], json!(false));
        let sub = write_of(&plan, "COLLSUB1", WriteOp::Upsert);
        assert_eq!(sub.data.as_ref().unwrap()["parentCollection"], "COLLTOP1");

        // an item carries its tags (type only when not manual) and its collections, but no parent
        let paper = write_of(&plan, "PAPER001", WriteOp::Upsert).data.clone().unwrap();
        assert_eq!(paper["tags"], json!([{ "tag": "auto", "type": 1 }, { "tag": "red" }]));
        assert_eq!(paper["collections"], json!(["COLLSUB1"]));
        assert!(paper.get("parentItem").is_none());
        assert_eq!(paper["key"], "PAPER001");
        assert_eq!(paper["dateModified"], T1);
        assert!(write_of(&plan, "PAPER001", WriteOp::Upsert).baseline.is_none(), "never synced: no baseline");

        // a child names its parent and leaves collections to the parent
        let note = write_of(&plan, "NOTE0001", WriteOp::Upsert).data.clone().unwrap();
        assert_eq!(note["parentItem"], "PAPER001");
        assert!(note.get("collections").is_none());

        // an imported file outside Zotero's storage is handed over; a linked file only gives its path
        let imported = write_of(&plan, "ATTIMP01", WriteOp::Upsert);
        let file = imported.file.as_ref().expect("the file travels with the write");
        assert_eq!(file.path, inbox_pdf);
        assert_eq!(file.filename, "paper.pdf");
        assert_eq!(file.content_type, "application/pdf");
        assert_eq!(imported.data.as_ref().unwrap()["filename"], "paper.pdf");
        assert_eq!(plan.files.get("ATTIMP01"), Some(&inbox_pdf));
        let linked = write_of(&plan, "ATTLNK01", WriteOp::Upsert);
        assert!(linked.file.is_none());
        assert_eq!(linked.data.as_ref().unwrap()["path"], linked_pdf);

        // annotation names its attachment as parent
        let anno = write_of(&plan, "ANNO0001", WriteOp::Upsert);
        assert_eq!(anno.entity_type, EntityType::Annotation);
        assert_eq!(anno.data.as_ref().unwrap()["parentItem"], "ATTIMP01");

        // trash and restore travel as their own writes next to the upsert
        assert_eq!(write_of(&plan, "TRASHED1", WriteOp::Upsert).data.as_ref().unwrap()["deleted"], 1);
        write_of(&plan, "TRASHED1", WriteOp::Trash);
        assert!(write_of(&plan, "RESTOR01", WriteOp::Upsert).data.as_ref().unwrap().get("deleted").is_none());
        write_of(&plan, "RESTOR01", WriteOp::Restore);

        // erases carry nothing but the key; an object Zotero never saw is dropped without a write
        let erased = write_of(&plan, "ERASED01", WriteOp::Erase);
        assert!(erased.data.is_none() && erased.file.is_none());
        assert_eq!(write_of(&plan, "COLLGONE", WriteOp::Erase).entity_type, EntityType::Collection);
        assert!(plan.writes.iter().all(|w| w.key != "NEVER001"));
        assert_eq!(plan.dropped.len(), 1);
        assert_eq!(plan.dropped[0].key, "NEVER001");
        assert!(plan.base_remove.contains(&(EntityType::Item, "ERASED01".to_owned())));
        assert!(plan.base_remove.contains(&(EntityType::Collection, "COLLGONE".to_owned())));

        // what to remember about Zotero after the write: the item's own time, the push time for collections
        assert_eq!(plan.base.get(&(EntityType::Item, "PAPER001".to_owned())).map(String::as_str), Some(T1));
        assert_eq!(plan.base.get(&(EntityType::Collection, "COLLTOP1".to_owned())).map(String::as_str), Some(NOW));

        // the queue is counted per object, not per change
        assert_eq!(
            pending_count(&db, 1).unwrap(),
            plan.groups.len() as i64 + plan.dropped.len() as i64
        );
    }

    #[test]
    fn an_empty_queue_builds_nothing() {
        let db = library();
        let z = Zdir::new();
        let plan = build(&db, &z, 1);
        assert!(plan.writes.is_empty() && plan.groups.is_empty() && plan.dropped.is_empty());
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
        // completing an empty plan is fine and changes nothing
        let done = complete_push(&db, &plan, &[], None).unwrap();
        assert_eq!(done.done, 0);
        assert!(done.failed.is_empty());
    }

    #[test]
    fn an_object_created_and_erased_before_the_first_push_is_dropped_from_the_queue() {
        let db = library();
        let z = Zdir::new();
        article(&db, "FLEETING", "Gone again");
        db.execute("DELETE FROM items WHERE key = 'FLEETING'", &[]).unwrap();
        assert_eq!(pending_count(&db, 1).unwrap(), 1);

        let plan = build(&db, &z, 1);
        assert!(plan.writes.is_empty());
        assert_eq!(plan.dropped.len(), 1);
        complete_push(&db, &plan, &[], None).unwrap();
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
    }

    #[test]
    fn writes_carry_zotero_baseline_and_completion_moves_it_forward() {
        let db = library();
        let z = Zdir::new();
        article(&db, "PAPER001", "Synced before");
        set_base_row(&db, "item", "PAPER001", T1);

        let plan = build(&db, &z, 1);
        assert_eq!(write_of(&plan, "PAPER001", WriteOp::Upsert).baseline.as_deref(), Some(T1));
        db.execute("UPDATE items SET data = json_set(data, '$.title', 'New'), date_modified = ? WHERE key = 'PAPER001'", &[SqlValue::Text(T2.to_owned())]).unwrap();
        // completion records the time the item had when the plan was built
        complete_push(&db, &plan, &[ok_result("PAPER001", None)], None).unwrap();
        assert_eq!(text(&db, "SELECT date_modified FROM zotero_base WHERE key = 'PAPER001'").as_deref(), Some(T1));
        assert_eq!(pending_count(&db, 1).unwrap(), 1, "the edit made after the plan stays queued");

        let plan = build(&db, &z, 1);
        assert_eq!(write_of(&plan, "PAPER001", WriteOp::Upsert).baseline.as_deref(), Some(T1));
        assert_eq!(plan.base.get(&(EntityType::Item, "PAPER001".to_owned())).map(String::as_str), Some(T2));
    }

    #[test]
    fn completion_records_the_date_zotero_actually_holds() {
        // Zotero's writer stamps its own time when the sent dateModified equals the one it has (to the
        // second). The baseline must follow Zotero, or every later write of the item is refused as
        // "changed in Zotero since the last sync".
        let db = library();
        let z = Zdir::new();
        article(&db, "PAPER001", "Edited here");
        let plan = build(&db, &z, 1);
        let mut written = ok_result("PAPER001", None);
        written.date_modified = Some(T2.to_owned());
        complete_push(&db, &plan, &[written], None).unwrap();
        assert_eq!(text(&db, "SELECT date_modified FROM zotero_base WHERE key = 'PAPER001'").as_deref(), Some(T2));

        // the next edit's write carries that date as its baseline
        db.execute("UPDATE items SET data = json_set(data, '$.title', 'Edited again') WHERE key = 'PAPER001'", &[]).unwrap();
        let plan = build(&db, &z, 1);
        assert_eq!(write_of(&plan, "PAPER001", WriteOp::Upsert).baseline.as_deref(), Some(T2));
    }

    #[test]
    fn edits_made_while_a_push_is_in_flight_are_not_lost() {
        let db = library();
        let z = Zdir::new();
        article(&db, "PAPER001", "First");
        let plan = build(&db, &z, 1);
        // another edit arrives before the writer is done
        db.execute("UPDATE items SET title = 'Second' WHERE key = 'PAPER001'", &[]).unwrap();
        let done = complete_push(&db, &plan, &[ok_result("PAPER001", None)], None).unwrap();
        assert_eq!(done.done, 1);
        assert_eq!(pending_count(&db, 1).unwrap(), 1);
    }

    #[test]
    fn completion_hands_files_over_and_removes_only_zinc_own_copies() {
        let db = library();
        let z = Zdir::new();
        let own = z.at("own-storage");
        let mine = z.write("own-storage/ATTIMP01/paper.pdf", b"%PDF mine");
        let outside = z.write("inbox/keep.pdf", b"%PDF inbox");
        article(&db, "PAPER001", "A paper");
        insert_attachment(&db, "ATTIMP01", "PAPER001", "imported_file", &mine);
        insert_attachment(&db, "ATTOUT01", "PAPER001", "imported_file", &outside);

        let plan = build(&db, &z, 1);
        assert_eq!(plan.files.len(), 2);

        // Zotero's writer copies both files into its storage and reports where they went
        let new_mine = z.write("storage/ATTIMP01/paper.pdf", b"%PDF mine");
        let new_outside = z.write("storage/ATTOUT01/keep.pdf", b"%PDF inbox");
        let results = vec![
            ok_result("PAPER001", None),
            ok_result("ATTIMP01", Some(new_mine.clone())),
            ok_result("ATTOUT01", Some(new_outside.clone())),
        ];
        let done = complete_push(&db, &plan, &results, Some(own.as_str())).unwrap();
        assert_eq!(done.done, 3);
        assert!(done.failed.is_empty());
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
        assert_eq!(text(&db, "SELECT path FROM attachments WHERE item_key = 'ATTIMP01'"), Some(new_mine));
        assert_eq!(text(&db, "SELECT path FROM attachments WHERE item_key = 'ATTOUT01'"), Some(new_outside));
        assert!(!Path::new(&mine).exists(), "Zinc's own copy goes once Zotero has the file");
        assert!(!Path::new(&own).join("ATTIMP01").exists(), "its emptied folder goes too");
        assert!(Path::new(&outside).exists(), "a file outside Zinc's own folder is never removed");

        // the attachments now sit in Zotero's storage: a later push carries no file
        db.execute("UPDATE items SET data = json_set(data, '$.title', 'Renamed') WHERE key = 'ATTIMP01'", &[]).unwrap();
        let later = build(&db, &z, 1);
        assert!(later.files.is_empty());
        assert!(write_of(&later, "ATTIMP01", WriteOp::Upsert).file.is_none());
    }

    /// The PDF is saved again after Zotero got its copy, before Zinc removes its own.
    #[test]
    fn a_file_that_changed_during_the_hand_over_is_kept_and_handed_over_again() {
        let db = library();
        let z = Zdir::new();
        let own = z.at("own-storage");
        let mine = z.write("own-storage/ATTIMP01/paper.pdf", b"%PDF first");
        article(&db, "PAPER001", "A paper");
        insert_attachment(&db, "ATTIMP01", "PAPER001", "imported_file", &mine);
        let plan = build(&db, &z, 1);
        let theirs = z.write("storage/ATTIMP01/paper.pdf", b"%PDF first");
        z.write("own-storage/ATTIMP01/paper.pdf", b"%PDF later");
        let results = vec![ok_result("PAPER001", None), ok_result("ATTIMP01", Some(theirs))];
        complete_push(&db, &plan, &results, Some(own.as_str())).unwrap();
        assert_eq!(std::fs::read(&mine).unwrap(), b"%PDF later");
        assert_eq!(text(&db, "SELECT path FROM attachments WHERE item_key = 'ATTIMP01'"), Some(mine));
        assert_eq!(build(&db, &z, 1).files.len(), 1);
    }

    #[test]
    fn a_failed_push_keeps_zinc_own_file_copy() {
        let db = library();
        let z = Zdir::new();
        let own = z.at("own-storage");
        let mine = z.write("own-storage/ATTIMP01/paper.pdf", b"%PDF mine");
        article(&db, "PAPER001", "A paper");
        insert_attachment(&db, "ATTIMP01", "PAPER001", "imported_file", &mine);
        let plan = build(&db, &z, 1);
        let results = vec![ok_result("PAPER001", None), failed_result("ATTIMP01", "disk full")];
        let done = complete_push(&db, &plan, &results, Some(own.as_str())).unwrap();
        assert_eq!(done.failed.len(), 1);
        assert!(Path::new(&mine).exists());
        assert_eq!(text(&db, "SELECT path FROM attachments WHERE item_key = 'ATTIMP01'"), Some(mine));
        assert_eq!(pending_count(&db, 1).unwrap(), 1, "the attachment is still queued");
    }

    #[test]
    fn failed_writes_stay_queued() {
        let db = library();
        let z = Zdir::new();
        article(&db, "GOODKEY1", "Good");
        article(&db, "DISKFULL", "Disk full");
        article(&db, "CHANGED1", "Changed in Zotero");
        insert_collection(&db, "COLLCHG1", "Changed collection", None, 1);
        set_base_row(&db, "item", "CHANGED1", T1);
        set_base_row(&db, "collection", "COLLCHG1", T1);
        let plan = build(&db, &z, 1);

        let results = vec![
            ok_result("GOODKEY1", None),
            failed_result("DISKFULL", "constraint failed"),
            failed_result("CHANGED1", &format!("{BASELINE_CHANGED} (CHANGED1); not overwritten")),
            failed_result("COLLCHG1", &format!("{BASELINE_CHANGED} (COLLCHG1); not overwritten")),
        ];
        let done = complete_push(&db, &plan, &results, None).unwrap();
        assert_eq!(done.done, 1);
        assert_eq!(done.failed.len(), 3);
        assert_eq!(done.failed[0].key, "DISKFULL");
        assert_eq!(done.failed[0].error, "constraint failed");
        assert_eq!(pending_count(&db, 1).unwrap(), 3, "only the written object leaves the queue");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_outbox WHERE key = 'GOODKEY1'"), 0);

        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_conflicts"), 0, "the next read combines both edits");
        // the baseline of a refused write is not moved
        assert_eq!(text(&db, "SELECT date_modified FROM zotero_base WHERE key = 'CHANGED1'").as_deref(), Some(T1));
    }

    #[test]
    fn a_failure_inside_completion_rolls_everything_back() {
        let db = library();
        let z = Zdir::new();
        article(&db, "GOODKEY1", "Good");
        article(&db, "BOOMKEY1", "Boom");
        let plan = build(&db, &z, 1);
        db.execute_batch(
            "CREATE TRIGGER boom BEFORE INSERT ON zotero_base WHEN NEW.key = 'BOOMKEY1'
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
        let results = vec![ok_result("GOODKEY1", None), ok_result("BOOMKEY1", None)];

        let failed = complete_push(&db, &plan, &results, None);
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(pending_count(&db, 1).unwrap(), 2, "the first object's clean-up is undone too");
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base"), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_flags"), 0, "triggers work again");

        db.execute_batch("DROP TRIGGER boom").unwrap();
        let done = complete_push(&db, &plan, &results, None).unwrap();
        assert_eq!(done.done, 2);
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base WHERE key IN ('GOODKEY1', 'BOOMKEY1')"), 2);
    }

    #[test]
    fn groups_stay_apart_and_read_only_groups_are_never_pushed_to_zotero() {
        let db = library();
        let z = Zdir::new();
        let read_only = group(&db, 5, false);
        let editable = group(&db, 6, true);

        article(&db, "MYITEM01", "Mine");
        insert_item(&db, "ROITEM01", "journalArticle", None, json!({ "title": "Read-only group" }), false, read_only);
        insert_collection(&db, "ROCOLL01", "Read-only collection", None, read_only);
        insert_item(&db, "RWITEM01", "journalArticle", None, json!({ "title": "Editable group" }), false, editable);

        assert_eq!(pending_count(&db, 1).unwrap(), 1);
        assert_eq!(pending_count(&db, read_only).unwrap(), 2);
        assert_eq!(pending_count(&db, editable).unwrap(), 1);
        assert_eq!(read_groups(&db, 1).unwrap().len(), 1);
        assert_eq!(read_groups(&db, read_only).unwrap().len(), 2);

        // edits to a read-only group are refused where they are made...
        assert!(assert_writable(&db, read_only).is_err());
        assert!(assert_writable(&db, editable).is_ok());
        assert!(assert_writable(&db, 1).is_ok());

        // ...and nothing of any group goes into the local Zotero library
        let plan = build(&db, &z, 1);
        let keys: Vec<&str> = plan.writes.iter().map(|w| w.key.as_str()).collect();
        assert_eq!(keys, vec!["MYITEM01"]);
        assert!(plan.dropped.is_empty());
        complete_push(&db, &plan, &[ok_result("MYITEM01", None)], None).unwrap();
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
        assert_eq!(pending_count(&db, read_only).unwrap(), 2, "the group's queue is untouched");
        assert_eq!(pending_count(&db, editable).unwrap(), 1);
    }

    #[test]
    fn erasing_a_linked_attachment_writes_an_erase_and_never_touches_the_file() {
        let db = library();
        let z = Zdir::new();
        let own = z.at("own-storage");
        std::fs::create_dir_all(&own).unwrap();
        let linked = z.write("linked/notes.pdf", b"%PDF-1.4 linked");
        article(&db, "PAPER001", "A paper");
        insert_attachment(&db, "ATTLNK01", "PAPER001", "linked_file", &linked);
        set_base_row(&db, "item", "ATTLNK01", T1);
        db.execute("DELETE FROM zotero_outbox", &[]).unwrap();
        db.execute("DELETE FROM items WHERE key = 'ATTLNK01'", &[]).unwrap();

        let plan = build(&db, &z, 1);
        let erase = write_of(&plan, "ATTLNK01", WriteOp::Erase);
        assert!(erase.data.is_none() && erase.file.is_none());
        assert!(plan.files.is_empty());
        complete_push(&db, &plan, &[ok_result("ATTLNK01", None)], Some(own.as_str())).unwrap();
        assert_eq!(count(&db, "SELECT count(*) AS n FROM zotero_base WHERE key = 'ATTLNK01'"), 0);
        assert_eq!(pending_count(&db, 1).unwrap(), 0);
        assert!(Path::new(&linked).exists(), "the linked file stays where the user keeps it");
    }

    #[test]
    fn is_inside_means_strictly_inside_after_resolving_the_path() {
        let z = Zdir::new();
        z.write("storage/KEY00001/a.pdf", b"a");
        z.write("storage2/x.pdf", b"x");
        z.write("outside.pdf", b"o");
        let storage = z.at("storage");

        assert!(is_inside(&z.at("storage/KEY00001/a.pdf"), &storage));
        assert!(is_inside(&z.at("storage/not-made-yet/b.pdf"), &storage), "a file that does not exist yet is judged by its folder");
        assert!(!is_inside(&storage, &storage), "the folder itself is not inside it");
        assert!(!is_inside(&z.at("storage2/x.pdf"), &storage), "a sibling that shares the name prefix");
        assert!(!is_inside(&z.at("outside.pdf"), &storage));
        assert!(!is_inside(&z.at("storage/../outside.pdf"), &storage), "`..` is resolved");
        assert!(!is_inside(&z.at("storage/../nothing-here.pdf"), &storage), "also when the file is missing");
        assert!(is_inside(&z.at("storage/../storage/KEY00001/a.pdf"), &storage));
    }

    #[cfg(unix)]
    #[test]
    fn is_inside_follows_links_out_of_the_folder() {
        let z = Zdir::new();
        z.write("elsewhere/f.pdf", b"f");
        let storage = z.at("storage");
        std::os::unix::fs::symlink(z.at("elsewhere"), z.at("storage/escape")).unwrap();
        assert!(!is_inside(&z.at("storage/escape/f.pdf"), &storage));
    }
}
