//! ZoteroWriter: writes zotero-next changes straight into a CLOSED Zotero library
//! (`zotero.sqlite + storage/`), mimicking what Zotero's own Item/Collection/Annotation
//! `save()` and `erase()` do (`core/src/zotero-db/writer.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use zn_base::annotation::{is_pdf_mark, tag_name};
use zn_base::error::{CoreError, CoreResult};
use crate::sync::protocol::{
    BASELINE_CHANGED, EntityType, WriteOp, ZoteroJson, ZoteroWrite, ZoteroWriteResult,
};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::types::Creator;
use zn_base::util::platform_dirs::join_path;
use crate::zotero_db::load::{LoadedAttachmentRow, LoadedItem, Lookups, load_items, load_lookups, user_library_id};
use crate::zotero_db::names::{
    DEFAULT_ANNOTATION_COLOR, LINK_MODES, annotation_type_id, clean_note, date_for_api,
    date_to_multipart, from_relative_attachment_path, iso_to_sql, normalize_for_search_storage,
    note_to_title, to_relative_attachment_path, valid_file_name, wrap_note,
};

const SYNC_OBJECT_COLLECTION: i64 = 1;
const SYNC_OBJECT_ITEM: i64 = 3;

fn is_reader_content_type(ct: Option<&str>) -> bool {
    matches!(
        ct,
        Some("application/pdf" | "application/epub+zip" | "text/html")
    )
}

fn is_non_field_key(k: &str) -> bool {
    matches!(
        k,
        "key"
            | "version"
            | "itemType"
            | "parentItem"
            | "collections"
            | "tags"
            | "creators"
            | "relations"
            | "dateAdded"
            | "dateModified"
            | "deleted"
            | "inPublications"
            | "note"
            | "md5"
            | "mtime"
            | "linkMode"
            | "contentType"
            | "charset"
            | "filename"
            | "path"
            | "extra"
            | "lastRead"
    )
}

#[derive(Debug)]
pub enum WriteErr {
    Soft(String),
    Fatal(CoreError),
}

impl From<CoreError> for WriteErr {
    fn from(e: CoreError) -> Self {
        Self::Fatal(e)
    }
}

pub trait FileOps {
    fn stage_copy(&mut self, key: &str, src: &str, filename: &str) -> Result<(), WriteErr>;
    fn stage_mark(&self) -> usize;
    fn drop_staged(&mut self, mark: usize);
    /// Moves the files staged since `mark` into their storage folders, keeping any file they replace
    /// until the transaction ends.
    fn place_staged(&mut self, mark: usize) -> Result<(), WriteErr>;
    /// Discards the replaced files once the transaction is committed.
    fn commit_staged(&mut self);
    fn queue_remove_dir(&mut self, dir: String);
    fn after_commit_mark(&self) -> usize;
    fn drop_after_commit(&mut self, mark: usize);
    fn run_after_commit(&mut self);
    fn rollback_files(&mut self);
}

#[derive(Default)]
pub struct NoopFileOps;

impl FileOps for NoopFileOps {
    fn stage_copy(&mut self, _key: &str, _src: &str, _filename: &str) -> Result<(), WriteErr> {
        Ok(())
    }
    fn stage_mark(&self) -> usize {
        0
    }
    fn drop_staged(&mut self, _mark: usize) {}
    fn place_staged(&mut self, _mark: usize) -> Result<(), WriteErr> {
        Ok(())
    }
    fn commit_staged(&mut self) {}
    fn queue_remove_dir(&mut self, _dir: String) {}
    fn after_commit_mark(&self) -> usize {
        0
    }
    fn drop_after_commit(&mut self, _mark: usize) {}
    fn run_after_commit(&mut self) {}
    fn rollback_files(&mut self) {}
}

fn val_to_opt_string(v: Option<&Value>) -> Option<String> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        Some(Value::Array(_) | Value::Object(_)) => Some(v.unwrap().to_string()),
    }
}

fn is_truthy_not_str_zero(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty() && s != "0",
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn check_baseline(w: &ZoteroWrite, cur_date_modified: Option<&str>) -> Result<(), WriteErr> {
    let (Some(baseline), Some(cur)) = (w.baseline.as_deref(), cur_date_modified) else {
        return Ok(());
    };
    if let Some(base) = iso_to_sql(Some(baseline))
        && cur > base.as_str()
    {
        return Err(WriteErr::Soft(format!(
            "{BASELINE_CHANGED} ({}); not overwritten",
            w.key
        )));
    }
    Ok(())
}

fn write_rank(w: &ZoteroWrite) -> u8 {
    match w.op {
        WriteOp::Erase => 6,
        WriteOp::Trash | WriteOp::Restore => 5,
        WriteOp::Upsert => match w.entity_type {
            EntityType::Collection => 0,
            EntityType::Annotation => 4,
            EntityType::Item => {
                let has_parent = w
                    .data
                    .as_ref()
                    .and_then(|d| d.get("parentItem"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if has_parent { 3 } else { 1 }
            }
        },
    }
}

fn to_iso_or_none(sql: Option<String>) -> Option<String> {
    sql.filter(|s| !s.is_empty())
        .map(|s| format!("{}Z", s.replace(' ', "T")))
}

struct AttState {
    link_mode: i64,
    content_type: Option<String>,
    charset_id: Option<i64>,
    path: Option<String>,
}

struct Session<'a> {
    db: &'a dyn SqlBackend,
    lk: &'a Lookups,
    lib: i64,
    data_dir: &'a str,
    base_attach: Option<&'a str>,
    ft: bool,
    now: &'a str,
    current_year: i32,
    files: &'a mut dyn FileOps,
    user_uri_base: Option<String>,
    has_pubs_table: Option<bool>,
}

impl<'a> Session<'a> {
    fn get(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Option<SqlRow>> {
        Ok(self.db.query_rows(sql, params)?.into_iter().next())
    }

    fn all(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        self.db.query_rows(sql, params)
    }

    fn run(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        self.db.execute(sql, params)
    }

    fn ft_run(&self, sql: &str, params: &[SqlValue]) {
        if !self.ft {
            return;
        }
        let _ = self.db.execute(sql, params);
    }

    fn bump_library(&self) -> CoreResult<i64> {
        let row = self.get(
            "UPDATE libraries SET clientVersion = clientVersion + 1 WHERE libraryID = ? RETURNING clientVersion",
            &[SqlValue::Integer(self.lib)],
        )?;
        Ok(row
            .and_then(|r| r.get_i64("clientVersion"))
            .unwrap_or(0))
    }

    fn bump(&self, table: &str, id_col: &str, id: i64) -> CoreResult<()> {
        let v = self.bump_library()?;
        self.run(
            &format!("UPDATE {table} SET clientVersion = ? WHERE {id_col} = ?"),
            &[SqlValue::Integer(v), SqlValue::Integer(id)],
        )?;
        Ok(())
    }

    fn find_item(&self, key: &str) -> CoreResult<Option<(i64, i64)>> {
        let row = self.get(
            "SELECT itemID, itemTypeID FROM items WHERE libraryID = ? AND key = ?",
            &[SqlValue::Integer(self.lib), SqlValue::Text(key.to_owned())],
        )?;
        Ok(row.and_then(|r| Some((r.get_i64("itemID")?, r.get_i64("itemTypeID")?))))
    }

    fn find_collection(&self, key: &str) -> CoreResult<Option<(i64, String, Option<i64>)>> {
        let row = self.get(
            "SELECT collectionID, collectionName, parentCollectionID FROM collections WHERE libraryID = ? AND key = ?",
            &[SqlValue::Integer(self.lib), SqlValue::Text(key.to_owned())],
        )?;
        Ok(row.and_then(|r| {
            Some((
                r.get_i64("collectionID")?,
                r.get_str("collectionName").unwrap_or("").to_owned(),
                r.get_i64("parentCollectionID"),
            ))
        }))
    }

    fn value_id(&self, value: &str) -> CoreResult<i64> {
        if let Some(r) = self.get(
            "SELECT valueID FROM itemDataValues WHERE value = ?",
            &[SqlValue::Text(value.to_owned())],
        )? && let Some(id) = r.get_i64("valueID")
        {
            return Ok(id);
        }
        let norm = normalize_for_search_storage(Some(value))
            .map(SqlValue::Text)
            .unwrap_or(SqlValue::Null);
        self.run(
            "INSERT INTO itemDataValues (value, valueNormalized) VALUES (?, ?)",
            &[SqlValue::Text(value.to_owned()), norm],
        )?;
        self.db.last_insert_rowid()
    }

    fn tag_id(&self, name: &str) -> CoreResult<i64> {
        if let Some(r) = self.get(
            "SELECT tagID FROM tags WHERE name = ?",
            &[SqlValue::Text(name.to_owned())],
        )? && let Some(id) = r.get_i64("tagID")
        {
            return Ok(id);
        }
        let norm = normalize_for_search_storage(Some(name))
            .map(SqlValue::Text)
            .unwrap_or(SqlValue::Null);
        self.run(
            "INSERT INTO tags (name, nameNormalized) VALUES (?, ?)",
            &[SqlValue::Text(name.to_owned()), norm],
        )?;
        self.db.last_insert_rowid()
    }

    fn creator_id(&self, first_name: &str, last_name: &str, field_mode: i64) -> CoreResult<i64> {
        if let Some(r) = self.get(
            "SELECT creatorID FROM creators WHERE firstName = ? AND lastName = ? AND fieldMode = ?",
            &[
                SqlValue::Text(first_name.to_owned()),
                SqlValue::Text(last_name.to_owned()),
                SqlValue::Integer(field_mode),
            ],
        )? && let Some(id) = r.get_i64("creatorID")
        {
            return Ok(id);
        }
        let fn_norm = normalize_for_search_storage(Some(first_name))
            .map(SqlValue::Text)
            .unwrap_or(SqlValue::Null);
        let ln_norm = normalize_for_search_storage(Some(last_name))
            .map(SqlValue::Text)
            .unwrap_or(SqlValue::Null);
        self.run(
            "INSERT INTO creators (firstName, lastName, fieldMode, firstNameNormalized, lastNameNormalized) VALUES (?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(first_name.to_owned()),
                SqlValue::Text(last_name.to_owned()),
                SqlValue::Integer(field_mode),
                fn_norm,
                ln_norm,
            ],
        )?;
        self.db.last_insert_rowid()
    }

    fn predicate_id(&self, predicate: &str) -> CoreResult<i64> {
        if let Some(r) = self.get(
            "SELECT predicateID FROM relationPredicates WHERE predicate = ?",
            &[SqlValue::Text(predicate.to_owned())],
        )? && let Some(id) = r.get_i64("predicateID")
        {
            return Ok(id);
        }
        self.run(
            "INSERT INTO relationPredicates (predicate) VALUES (?)",
            &[SqlValue::Text(predicate.to_owned())],
        )?;
        self.db.last_insert_rowid()
    }

    fn purge_tag(&self, tag_id: i64) -> CoreResult<()> {
        self.run(
            "DELETE FROM tags WHERE tagID = ? AND NOT EXISTS (SELECT 1 FROM itemTags WHERE tagID = ?)",
            &[SqlValue::Integer(tag_id), SqlValue::Integer(tag_id)],
        )?;
        Ok(())
    }

    fn purge_creator(&self, creator_id: i64) -> CoreResult<()> {
        self.run(
            "DELETE FROM creators WHERE creatorID = ? AND NOT EXISTS (SELECT 1 FROM itemCreators WHERE creatorID = ?)",
            &[SqlValue::Integer(creator_id), SqlValue::Integer(creator_id)],
        )?;
        Ok(())
    }

    fn item_uri(&mut self, key: &str) -> CoreResult<String> {
        if self.user_uri_base.is_none() {
            let uid = self.get(
                "SELECT value FROM settings WHERE setting = 'account' AND key = 'userID'",
                &[],
            )?;
            let uid_str = uid
                .and_then(|r| r.get("value").and_then(sql_val_opt_str))
                .filter(|s| !s.is_empty());
            let base = if let Some(u) = uid_str {
                format!("http://zotero.org/users/{u}")
            } else {
                let local = self.get(
                    "SELECT value FROM settings WHERE setting = 'account' AND key = 'localUserKey'",
                    &[],
                )?;
                let lstr = local
                    .and_then(|r| r.get("value").and_then(sql_val_opt_str))
                    .unwrap_or_default();
                format!("http://zotero.org/users/local/{lstr}")
            };
            self.user_uri_base = Some(base);
        }
        Ok(format!("{}/items/{key}", self.user_uri_base.as_deref().unwrap_or("")))
    }

    fn norm_tags(&self, raw: Option<&Value>) -> Vec<(String, i64)> {
        let Some(Value::Array(arr)) = raw else {
            return Vec::new();
        };
        let mut order: Vec<(String, i64)> = Vec::new();
        let mut idx_map: HashMap<String, usize> = HashMap::new();
        for t in arr {
            let (name_opt, ty) = match t {
                Value::String(s) => (Some(s.as_str()), 0),
                Value::Object(obj) => {
                    let name = obj
                        .get("tag")
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str);
                    let ty = obj.get("type").and_then(Value::as_i64).unwrap_or(0);
                    (name, ty)
                }
                _ => (None, 0),
            };
            let Some(name) = name_opt else {
                continue;
            };
            let trimmed = name.trim().to_owned();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(&idx) = idx_map.get(&trimmed) {
                order[idx].1 = ty;
            } else {
                idx_map.insert(trimmed.clone(), order.len());
                order.push((trimmed, ty));
            }
        }
        order
    }

    fn write_tags(
        &self,
        item_id: i64,
        now_tags: &[(String, i64)],
        old_tags: &[(String, i64)],
    ) -> CoreResult<bool> {
        let old_set: HashSet<(&str, i64)> = old_tags.iter().map(|(s, t)| (s.as_str(), *t)).collect();
        let new_set: HashSet<(&str, i64)> = now_tags.iter().map(|(s, t)| (s.as_str(), *t)).collect();

        let to_add: Vec<&(String, i64)> = now_tags
            .iter()
            .filter(|(s, t)| !old_set.contains(&(s.as_str(), *t)))
            .collect();
        let to_remove: Vec<&(String, i64)> = old_tags
            .iter()
            .filter(|(s, t)| !new_set.contains(&(s.as_str(), *t)))
            .collect();

        for (tag, ty) in &to_add {
            let tid = self.tag_id(tag)?;
            self.run(
                "INSERT OR REPLACE INTO itemTags (itemID, tagID, type) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(item_id),
                    SqlValue::Integer(tid),
                    SqlValue::Integer(*ty),
                ],
            )?;
        }
        for (tag, ty) in &to_remove {
            let Some(tg) = self.get(
                "SELECT tagID FROM tags WHERE name = ?",
                &[SqlValue::Text(tag.clone())],
            )?
            else {
                continue;
            };
            let Some(tid) = tg.get_i64("tagID") else {
                continue;
            };
            self.run(
                "DELETE FROM itemTags WHERE itemID = ? AND tagID = ? AND type = ?",
                &[
                    SqlValue::Integer(item_id),
                    SqlValue::Integer(tid),
                    SqlValue::Integer(*ty),
                ],
            )?;
            self.purge_tag(tid)?;
        }
        Ok(!to_add.is_empty() || !to_remove.is_empty())
    }

    fn norm_fields(
        &self,
        data: &ZoteroJson,
        type_name: &str,
    ) -> Result<BTreeMap<String, String>, WriteErr> {
        let mut out = BTreeMap::new();
        if type_name == "note" {
            return Ok(out);
        }
        let type_id = self
            .lk
            .type_id
            .get(type_name)
            .copied()
            .ok_or_else(|| WriteErr::Soft(format!("unknown itemType '{type_name}'")))?;
        let valid = self.lk.valid_fields.get(&type_id);
        let mut extra_lines: Vec<String> = Vec::new();
        let mut direct_fields: HashSet<String> = HashSet::new();

        for (k, v) in data {
            if is_non_field_key(k) || v.is_null() || v.is_object() || v.is_array() {
                continue;
            }
            let Some(raw) = val_to_opt_string(Some(v)) else {
                continue;
            };
            let value = raw.trim().to_owned();
            if value.is_empty() {
                continue;
            }
            let Some(&fid) = self.lk.field_id.get(k.as_str()) else {
                extra_lines.push(format!("{k}: {value}"));
                continue;
            };
            let is_direct = valid.is_some_and(|s| s.contains(&fid));
            let target = if is_direct {
                fid
            } else {
                let mut mapped = self.lk.base_mapped.get(&(type_id, fid)).copied();
                if mapped.is_none()
                    && let Some(&base) = self.lk.base_of_field.get(&fid)
                {
                    mapped = if valid.is_some_and(|s| s.contains(&base)) {
                        Some(base)
                    } else {
                        self.lk.base_mapped.get(&(type_id, base)).copied()
                    };
                }
                let Some(m) = mapped else {
                    extra_lines.push(format!("{k}: {value}"));
                    continue;
                };
                m
            };
            let Some(name) = self.lk.field_name.get(&target) else {
                continue;
            };
            if !is_direct && direct_fields.contains(name.as_str()) {
                continue;
            }
            if is_direct {
                direct_fields.insert(name.clone());
            }
            let stored_val = if name == "accessDate" {
                iso_to_sql(Some(&value)).unwrap_or(value)
            } else {
                value
            };
            out.insert(name.clone(), stored_val);
        }

        let mut extra = data
            .get("extra")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        if !extra_lines.is_empty() {
            let joined = extra_lines.join("\n");
            if extra.is_empty() {
                extra = joined;
            } else {
                extra = format!("{extra}\n{joined}");
            }
        }
        if !extra.is_empty() {
            out.insert("extra".to_owned(), extra);
        }
        Ok(out)
    }

    fn norm_creators(&self, data: &ZoteroJson, type_name: &str) -> Vec<Creator> {
        if matches!(type_name, "note" | "attachment" | "annotation") {
            return Vec::new();
        }
        let Some(&type_id) = self.lk.type_id.get(type_name) else {
            return Vec::new();
        };
        let valid = self.lk.valid_creator_types.get(&type_id);
        let primary = self.lk.primary_creator_type.get(&type_id).copied().unwrap_or(1);
        let Some(Value::Array(arr)) = data.get("creators") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in arr {
            let Some(c) = item.as_object() else {
                continue;
            };
            let ct_in = val_to_opt_string(c.get("creatorType")).unwrap_or_default();
            let mut ct_id = self.lk.creator_type_id.get(&ct_in).copied();
            if ct_id.is_none() || valid.is_some_and(|v| !v.contains(&ct_id.unwrap())) {
                ct_id = Some(primary);
            }
            let creator_type = self
                .lk
                .creator_type_name
                .get(&ct_id.unwrap())
                .cloned()
                .unwrap_or_else(|| "author".to_owned());
            if let Some(name) = c.get("name").and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                out.push(Creator {
                    creator_type,
                    first_name: None,
                    last_name: None,
                    name: Some(name.trim().to_owned()),
                });
            } else {
                let first_name = val_to_opt_string(c.get("firstName"))
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let last_name = val_to_opt_string(c.get("lastName"))
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if first_name.is_empty() && last_name.is_empty() {
                    continue;
                }
                out.push(Creator {
                    creator_type,
                    first_name: Some(first_name),
                    last_name: Some(last_name),
                    name: None,
                });
            }
        }
        out
    }

    fn write_creators(
        &self,
        item_id: i64,
        now_creators: &[Creator],
        old_creators: &[Creator],
    ) -> CoreResult<bool> {
        if now_creators == old_creators {
            return Ok(false);
        }
        let old_ids: Vec<i64> = self
            .all(
                "SELECT creatorID FROM itemCreators WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?
            .into_iter()
            .filter_map(|r| r.get_i64("creatorID"))
            .collect();

        for (i, c) in now_creators.iter().enumerate() {
            if old_creators.get(i) == Some(c) {
                continue;
            }
            let (first_name, last_name, field_mode) = match &c.name {
                Some(n) => ("", n.as_str(), 1i64),
                None => (
                    c.first_name.as_deref().unwrap_or(""),
                    c.last_name.as_deref().unwrap_or(""),
                    0i64,
                ),
            };
            let cid = self.creator_id(first_name, last_name, field_mode)?;
            let ctid = self
                .lk
                .creator_type_id
                .get(&c.creator_type)
                .copied()
                .unwrap_or(1);
            self.run(
                "INSERT OR REPLACE INTO itemCreators (itemID, creatorID, creatorTypeID, orderIndex) VALUES (?, ?, ?, ?)",
                &[
                    SqlValue::Integer(item_id),
                    SqlValue::Integer(cid),
                    SqlValue::Integer(ctid),
                    SqlValue::Integer(i as i64),
                ],
            )?;
        }
        self.run(
            "DELETE FROM itemCreators WHERE itemID = ? AND orderIndex >= ?",
            &[
                SqlValue::Integer(item_id),
                SqlValue::Integer(now_creators.len() as i64),
            ],
        )?;
        let uniq: HashSet<i64> = old_ids.into_iter().collect();
        for id in uniq {
            self.purge_creator(id)?;
        }
        Ok(true)
    }

    fn attachment_path_for(
        &self,
        key: &str,
        att: Option<&AttState>,
        row: Option<&LoadedAttachmentRow>,
    ) -> Option<String> {
        let lm = att
            .map(|a| a.link_mode)
            .or_else(|| row.and_then(|r| r.link_mode))?;
        let path = att
            .and_then(|a| a.path.as_deref())
            .or_else(|| row.and_then(|r| r.path.as_deref()))?;
        if lm == 3 {
            return None;
        }
        if lm == 2 {
            return from_relative_attachment_path(path, self.base_attach);
        }
        if !super::is_safe_item_key(key) {
            return None;
        }
        path.strip_prefix("storage:")
            .filter(|rel| super::is_safe_relative_path(rel))
            .map(|rel| join_path(self.data_dir, &["storage", key, rel]))
    }

    fn set_deleted(&self, item_id: i64, deleted: bool) -> CoreResult<()> {
        if deleted {
            self.run(
                "INSERT OR IGNORE INTO deletedItems (itemID, dateDeleted) VALUES (?, ?)",
                &[SqlValue::Integer(item_id), SqlValue::Text(self.now.to_owned())],
            )?;
        } else {
            self.run(
                "DELETE FROM deletedItems WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?;
        }
        Ok(())
    }

    fn set_in_publications(&mut self, item_id: i64, on: bool) -> CoreResult<()> {
        if self.has_pubs_table.is_none() {
            let exists = self
                .get(
                    "SELECT 1 AS x FROM sqlite_master WHERE type = 'table' AND name = 'publicationsItems'",
                    &[],
                )?
                .is_some();
            self.has_pubs_table = Some(exists);
        }
        if self.has_pubs_table != Some(true) {
            return Ok(());
        }
        if on {
            self.run(
                "INSERT OR IGNORE INTO publicationsItems (itemID) VALUES (?)",
                &[SqlValue::Integer(item_id)],
            )?;
        } else {
            self.run(
                "DELETE FROM publicationsItems WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?;
        }
        Ok(())
    }

    fn upsert_item(
        &mut self,
        w: &ZoteroWrite,
    ) -> Result<(bool, Option<String>, String), WriteErr> {
        let data = w
            .data
            .as_ref()
            .ok_or_else(|| WriteErr::Soft("upsert without data".to_owned()))?;
        let existing_row = self.find_item(&w.key)?;
        let cur: Option<LoadedItem> = match existing_row {
            Some((id, _)) => load_items(self.db, self.lk, &[id])?.remove(&id),
            None => None,
        };
        if let Some(c) = &cur
            && (c.annotation.is_some() || c.type_name == "annotation")
        {
            return Err(WriteErr::Soft(format!(
                "{} is an annotation, not an item",
                w.key
            )));
        }

        let type_name = val_to_opt_string(data.get("itemType"))
            .or_else(|| cur.as_ref().map(|c| c.type_name.clone()))
            .unwrap_or_default();
        if type_name.is_empty() {
            return Err(WriteErr::Soft("itemType missing".to_owned()));
        }
        if type_name == "annotation" {
            return Err(WriteErr::Soft(
                "annotations must use type 'annotation'".to_owned(),
            ));
        }
        let type_id = self
            .lk
            .type_id
            .get(&type_name)
            .copied()
            .ok_or_else(|| WriteErr::Soft(format!("unknown itemType '{type_name}'")))?;

        let is_note = type_name == "note";
        let is_att = type_name == "attachment";
        let is_child = is_note || is_att;
        let cur_is_note = cur.as_ref().is_some_and(|c| c.type_name == "note");
        let cur_is_att = cur.as_ref().is_some_and(|c| c.type_name == "attachment");
        if let Some(c) = &cur
            && c.type_name != type_name
            && (is_note || is_att || cur_is_note || cur_is_att)
        {
            return Err(WriteErr::Soft(format!(
                "changing itemType ({} -> {type_name}) is not supported",
                c.type_name
            )));
        }

        let parent_key = data
            .get("parentItem")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut parent_id: Option<i64> = None;
        if let Some(pk) = &parent_key {
            if !is_child {
                return Err(WriteErr::Soft(
                    "regular items cannot have a parent".to_owned(),
                ));
            }
            if pk == &w.key {
                return Err(WriteErr::Soft(
                    "item cannot be its own parent".to_owned(),
                ));
            }
            let Some((pid, _)) = self.find_item(pk)? else {
                return Err(WriteErr::Soft(format!("parent item {pk} not found")));
            };
            parent_id = Some(pid);
        }

        let fields_in = self.norm_fields(data, &type_name)?;
        let creators_in = self.norm_creators(data, &type_name);
        let tags_in = self.norm_tags(data.get("tags"));

        let mut rel_in: Vec<(String, String)> = Vec::new();
        if let Some(Value::Object(rels)) = data.get("relations") {
            for (pred, obj) in rels {
                match obj {
                    Value::String(s) if !s.is_empty() => rel_in.push((pred.clone(), s.clone())),
                    Value::Array(arr) => {
                        for x in arr {
                            if let Some(s) = x.as_str()
                                && !s.is_empty()
                            {
                                rel_in.push((pred.clone(), s.to_owned()));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        rel_in.sort_by(|a, b| format!("{}{}", a.0, a.1).cmp(&format!("{}{}", b.0, b.1)));

        let mut collection_ids_in: Vec<i64> = Vec::new();
        if (!is_child || parent_id.is_none())
            && let Some(Value::Array(arr)) = data.get("collections")
        {
            let mut seen_keys = HashSet::new();
            for v in arr {
                if let Some(k) = v.as_str()
                    && seen_keys.insert(k)
                    && let Some((cid, _, _)) = self.find_collection(k)?
                {
                    collection_ids_in.push(cid);
                }
            }
        }
        collection_ids_in.sort_unstable();
        collection_ids_in.dedup();

        let empty_wrapped = wrap_note("");
        let mut note_in: Option<String> = if is_note
            || (is_att && data.get("note").and_then(Value::as_str).is_some())
        {
            let raw_note = val_to_opt_string(data.get("note")).unwrap_or_default();
            Some(wrap_note(&clean_note(&raw_note)))
        } else {
            None
        };
        if is_att && note_in.as_deref() == Some(empty_wrapped.as_str()) {
            note_in = None;
        }

        let mut att: Option<AttState> = None;
        let mut file_filename: Option<String> = None;
        if is_att {
            let cur_att = cur.as_ref().and_then(|c| c.att_row.as_ref());
            let lm_name = if let Some(v) = data.get("linkMode") {
                val_to_opt_string(Some(v)).unwrap_or_default()
            } else if let Some(ca) = cur_att {
                LINK_MODES
                    .get(ca.link_mode.unwrap_or(0) as usize)
                    .copied()
                    .unwrap_or("imported_file")
                    .to_owned()
            } else {
                "imported_file".to_owned()
            };
            let Some(link_mode_idx) = LINK_MODES.iter().position(|&m| m == lm_name) else {
                return Err(WriteErr::Soft(format!("unknown linkMode '{lm_name}'")));
            };
            let link_mode = link_mode_idx as i64;

            let content_type = if let Some(v) = data.get("contentType") {
                val_to_opt_string(Some(v)).filter(|s| !s.is_empty())
            } else {
                cur_att.and_then(|ca| ca.content_type.clone())
            };

            let charset_id = match data.get("charset") {
                Some(v) => {
                    let cs = val_to_opt_string(Some(v))
                        .unwrap_or_default()
                        .to_lowercase();
                    if cs.is_empty() {
                        None
                    } else {
                        self.lk.charset_id.get(&cs).copied()
                    }
                }
                None => cur_att.and_then(|ca| ca.charset_id),
            };

            let mut path = cur_att.and_then(|ca| ca.path.clone());
            if link_mode == 3 {
                path = None;
            } else if link_mode == 2 {
                if let Some(p) = val_to_opt_string(data.get("path")).filter(|s| !s.is_empty()) {
                    path = Some(to_relative_attachment_path(&p, self.base_attach));
                } else if path.is_none() {
                    return Err(WriteErr::Soft(
                        "linked_file attachment needs a path".to_owned(),
                    ));
                }
            } else {
                let fn_opt = if let Some(f) = &w.file {
                    Some(valid_file_name(&f.filename))
                } else if let Some(fname) = data.get("filename").and_then(Value::as_str)
                    && !fname.is_empty()
                {
                    Some(valid_file_name(fname))
                } else {
                    None
                };
                if let Some(f) = fn_opt {
                    path = Some(format!("storage:{f}"));
                }
            }
            att = Some(AttState {
                link_mode,
                content_type,
                charset_id,
                path,
            });
            if let Some(f) = &w.file
                && link_mode <= 1
            {
                file_filename = Some(valid_file_name(&f.filename));
            }
        }

        // ---- diff against current ----
        let now = self.now.to_owned();
        let incoming_dm = iso_to_sql(val_to_opt_string(data.get("dateModified")).as_deref());
        let mut flag_item_type = false;
        let mut flag_fields = false;
        let mut flag_creators = false;
        let mut flag_tags = false;
        let mut flag_collections = false;
        let mut flag_relations = false;
        let mut flag_note = false;
        let mut flag_parent = false;
        let mut flag_attachment = false;
        let mut new_date_added: Option<String> = None;
        let flag_file = file_filename.is_some();

        let changed_any = if let Some(c) = &cur {
            flag_item_type = c.type_name != type_name;
            let cur_fields = c.input.as_ref().map(|i| &i.fields);
            let mut all_keys: HashSet<&str> = fields_in.keys().map(String::as_str).collect();
            if let Some(cf) = cur_fields {
                for k in cf.keys() {
                    all_keys.insert(k.as_str());
                }
            }
            for k in all_keys {
                let a = cur_fields.and_then(|cf| cf.get(k));
                let b = fields_in.get(k);
                let is_date = self.lk.is_date_field(k);
                let eq = match (a, b) {
                    (Some(av), Some(bv)) if is_date => {
                        av == bv
                            || date_for_api(av) == *bv
                            || av.as_str() == zn_base::date::strip_verified_multipart_prefix(bv)
                    }
                    (Some(av), Some(bv)) => av == bv,
                    (None, None) => true,
                    _ => false,
                };
                if !eq {
                    flag_fields = true;
                    break;
                }
            }

            let cur_creators: &[Creator] = c
                .input
                .as_ref()
                .map(|i| i.creators.as_slice())
                .unwrap_or(&[]);
            flag_creators = creators_in.as_slice() != cur_creators;

            let tk = |list: &[(String, i64)]| -> Vec<String> {
                let mut v: Vec<String> = list.iter().map(|(s, t)| format!("{t}:{s}")).collect();
                v.sort();
                v
            };
            let cur_tags: &[(String, i64)] = c
                .input
                .as_ref()
                .map(|i| i.tags.as_slice())
                .unwrap_or(&[]);
            flag_tags = tk(&tags_in) != tk(cur_tags);

            if !is_child || c.parent_id.is_none() {
                let mut cur_coll: Vec<i64> = self
                    .all(
                        "SELECT collectionID FROM collectionItems WHERE itemID = ?",
                        &[SqlValue::Integer(c.item_id)],
                    )?
                    .into_iter()
                    .filter_map(|r| r.get_i64("collectionID"))
                    .collect();
                cur_coll.sort_unstable();
                flag_collections = cur_coll != collection_ids_in;
            }

            let mut cur_rel: Vec<(String, String)> = Vec::new();
            if let Some(inp) = &c.input {
                for (p, objs) in &inp.relations {
                    for o in objs {
                        cur_rel.push((p.clone(), o.clone()));
                    }
                }
            }
            cur_rel.sort_by(|a, b| format!("{}{}", a.0, a.1).cmp(&format!("{}{}", b.0, b.1)));
            flag_relations = rel_in != cur_rel;

            if let Some(ni) = &note_in {
                let cur_note = c
                    .input
                    .as_ref()
                    .and_then(|i| i.note_text.as_deref())
                    .unwrap_or("");
                flag_note = cur_note != ni.as_str();
            }
            if is_child {
                flag_parent = c.parent_id != parent_id;
            }
            if let Some(a) = &att {
                let r = c.att_row.as_ref();
                flag_attachment = r.and_then(|x| x.link_mode) != Some(a.link_mode)
                    || r.and_then(|x| x.content_type.as_deref()) != a.content_type.as_deref()
                    || r.and_then(|x| x.charset_id) != a.charset_id
                    || r.and_then(|x| x.path.as_deref()) != a.path.as_deref()
                    || flag_parent;
            }
            new_date_added = iso_to_sql(data.get("dateAdded").and_then(Value::as_str)).filter(|added| *added != c.date_added);
            flag_item_type
                || new_date_added.is_some()
                || flag_fields
                || flag_creators
                || flag_tags
                || flag_collections
                || flag_relations
                || flag_note
                || flag_parent
                || flag_attachment
                || flag_file
        } else {
            true
        };

        let want_deleted = data.get("deleted").map(is_truthy_not_str_zero);
        let del_change = cur
            .as_ref()
            .is_some_and(|c| want_deleted.is_some_and(|wd| wd != c.deleted));
        let want_pub = data.get("inPublications") == Some(&Value::Bool(true));
        let pub_change = match &cur {
            Some(c) => want_pub != c.input.as_ref().is_some_and(|i| i.in_publications),
            None => want_pub,
        };

        let file_path = self.attachment_path_for(
            &w.key,
            att.as_ref(),
            cur.as_ref().and_then(|c| c.att_row.as_ref()),
        );
        if let Some(c) = &cur
            && !changed_any
            && !del_change
            && !pub_change
        {
            return Ok((false, file_path, c.date_modified.clone()));
        }

        // ---- write ----
        check_baseline(w, cur.as_ref().map(|c| c.date_modified.as_str()))?;
        let item_id: i64;
        let dm: String;
        let mut removed_creator_ids: Vec<i64> = Vec::new();

        if let Some(c) = &cur {
            item_id = c.item_id;
            dm = match &incoming_dm {
                Some(idm) if idm != &c.date_modified => idm.clone(),
                _ => now.clone(),
            };
            if flag_item_type {
                for r in self.all(
                    "SELECT fieldID FROM itemData WHERE itemID = ?",
                    &[SqlValue::Integer(item_id)],
                )? {
                    let Some(fid) = r.get_i64("fieldID") else {
                        continue;
                    };
                    let keep = self
                        .lk
                        .field_name
                        .get(&fid)
                        .is_some_and(|n| fields_in.contains_key(n));
                    if !keep {
                        self.run(
                            "DELETE FROM itemData WHERE itemID = ? AND fieldID = ?",
                            &[SqlValue::Integer(item_id), SqlValue::Integer(fid)],
                        )?;
                    }
                }
                if let Some(valid_creators) = self.lk.valid_creator_types.get(&type_id) {
                    for r in self.all(
                        "SELECT creatorID, creatorTypeID, orderIndex FROM itemCreators WHERE itemID = ?",
                        &[SqlValue::Integer(item_id)],
                    )? {
                        if let (Some(cid), Some(ctid), Some(oi)) = (
                            r.get_i64("creatorID"),
                            r.get_i64("creatorTypeID"),
                            r.get_i64("orderIndex"),
                        ) && !valid_creators.contains(&ctid)
                        {
                            self.run(
                                "DELETE FROM itemCreators WHERE itemID = ? AND orderIndex = ?",
                                &[SqlValue::Integer(item_id), SqlValue::Integer(oi)],
                            )?;
                            removed_creator_ids.push(cid);
                        }
                    }
                }
                self.run(
                    "UPDATE items SET itemTypeID = ?, dateModified = ?, clientDateModified = ?, synced = 0 WHERE itemID = ?",
                    &[
                        SqlValue::Integer(type_id),
                        SqlValue::Text(dm.clone()),
                        SqlValue::Text(now.clone()),
                        SqlValue::Integer(item_id),
                    ],
                )?;
            } else {
                self.run(
                    "UPDATE items SET dateModified = ?, clientDateModified = ?, synced = 0 WHERE itemID = ?",
                    &[
                        SqlValue::Text(dm.clone()),
                        SqlValue::Text(now.clone()),
                        SqlValue::Integer(item_id),
                    ],
                )?;
            }
            if let Some(added) = new_date_added {
                self.run(
                    "UPDATE items SET dateAdded = ? WHERE itemID = ?",
                    &[SqlValue::Text(added), SqlValue::Integer(item_id)],
                )?;
            }
        } else {
            dm = incoming_dm.unwrap_or_else(|| now.clone());
            let added = iso_to_sql(val_to_opt_string(data.get("dateAdded")).as_deref())
                .unwrap_or_else(|| now.clone());
            self.run(
                "INSERT INTO items (itemTypeID, dateAdded, dateModified, clientDateModified, libraryID, key, version, synced) VALUES (?, ?, ?, ?, ?, ?, 0, 0)",
                &[
                    SqlValue::Integer(type_id),
                    SqlValue::Text(added),
                    SqlValue::Text(dm.clone()),
                    SqlValue::Text(now.clone()),
                    SqlValue::Integer(self.lib),
                    SqlValue::Text(w.key.clone()),
                ],
            )?;
            item_id = self.db.last_insert_rowid()?;
        }

        // itemData
        if cur.is_none() || flag_fields || flag_item_type {
            let cur_fields = cur.as_ref().and_then(|c| c.input.as_ref()).map(|i| &i.fields);
            for (k, v) in &fields_in {
                let is_date = self.lk.is_date_field(k);
                let stored = if is_date {
                    date_to_multipart(v, self.current_year)
                } else {
                    v.clone()
                };
                if let Some(cf) = cur_fields
                    && let Some(existing_val) = cf.get(k)
                    && (existing_val == &stored
                        || (is_date
                            && (existing_val == v
                                || date_for_api(existing_val) == *v
                                || existing_val.as_str()
                                    == zn_base::date::strip_verified_multipart_prefix(v))))
                {
                    continue;
                }
                if let Some(&fid) = self.lk.field_id.get(k.as_str()) {
                    let vid = self.value_id(&stored)?;
                    self.run(
                        "REPLACE INTO itemData VALUES (?, ?, ?)",
                        &[
                            SqlValue::Integer(item_id),
                            SqlValue::Integer(fid),
                            SqlValue::Integer(vid),
                        ],
                    )?;
                }
            }
            if !flag_item_type && let Some(cf) = cur_fields {
                for k in cf.keys() {
                    if !fields_in.contains_key(k)
                        && let Some(&fid) = self.lk.field_id.get(k.as_str())
                    {
                        self.run(
                            "DELETE FROM itemData WHERE itemID = ? AND fieldID = ?",
                            &[SqlValue::Integer(item_id), SqlValue::Integer(fid)],
                        )?;
                    }
                }
            }
        }

        if cur.is_none() || flag_creators || !removed_creator_ids.is_empty() {
            let old_creators: &[Creator] = cur
                .as_ref()
                .and_then(|c| c.input.as_ref())
                .map(|i| i.creators.as_slice())
                .unwrap_or(&[]);
            self.write_creators(item_id, &creators_in, old_creators)?;
            let uniq: HashSet<i64> = removed_creator_ids.into_iter().collect();
            for id in uniq {
                self.purge_creator(id)?;
            }
        }

        if let Some(c) = &cur
            && is_child
            && flag_parent
            && c.parent_id.is_none()
            && parent_id.is_some()
        {
            self.run(
                "DELETE FROM collectionItems WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?;
        }

        let pid_sql = parent_id.map(SqlValue::Integer).unwrap_or(SqlValue::Null);

        if is_note && (cur.is_none() || flag_note || flag_parent) {
            let text = note_in.clone().unwrap_or_else(|| wrap_note(""));
            let raw_note = val_to_opt_string(data.get("note")).unwrap_or_default();
            let title = note_to_title(&clean_note(&raw_note));
            if cur.is_some() {
                self.run(
                    "UPDATE itemNotes SET parentItemID = ?, note = ?, title = ? WHERE itemID = ?",
                    &[
                        pid_sql.clone(),
                        SqlValue::Text(text),
                        SqlValue::Text(title),
                        SqlValue::Integer(item_id),
                    ],
                )?;
            } else {
                self.run(
                    "INSERT INTO itemNotes (itemID, parentItemID, note, title) VALUES (?, ?, ?, ?)",
                    &[
                        SqlValue::Integer(item_id),
                        pid_sql.clone(),
                        SqlValue::Text(text),
                        SqlValue::Text(title),
                    ],
                )?;
            }
            self.ft_run(
                "REPLACE INTO ftindex.fulltextNoteIndexState (itemID, version) VALUES (?, 0)",
                &[SqlValue::Integer(item_id)],
            );
        }

        if is_att && let Some(a) = &att {
            if let (Some(fname), Some(wf)) = (&file_filename, &w.file) {
                self.files.stage_copy(&w.key, &wf.path, fname)?;
            }
            let exists = cur.as_ref().and_then(|c| c.att_row.as_ref()).is_some();
            let ct_sql = a
                .content_type
                .as_deref()
                .map(|s| SqlValue::Text(s.to_owned()))
                .unwrap_or(SqlValue::Null);
            let cs_sql = a.charset_id.map(SqlValue::Integer).unwrap_or(SqlValue::Null);
            let p_sql = a
                .path
                .as_deref()
                .map(|s| SqlValue::Text(s.to_owned()))
                .unwrap_or(SqlValue::Null);

            if !exists {
                self.run(
                    "INSERT INTO itemAttachments (itemID, parentItemID, linkMode, contentType, charsetID, path, syncState, storageModTime, storageHash, lastProcessedModificationTime, lastRead) VALUES (?, ?, ?, ?, ?, ?, 0, NULL, NULL, NULL, NULL)",
                    &[
                        SqlValue::Integer(item_id),
                        pid_sql,
                        SqlValue::Integer(a.link_mode),
                        ct_sql,
                        cs_sql,
                        p_sql,
                    ],
                )?;
            } else if flag_attachment || file_filename.is_some() {
                let sync_clause = if file_filename.is_some() {
                    ", syncState = 0"
                } else {
                    ""
                };
                self.run(
                    &format!(
                        "UPDATE itemAttachments SET parentItemID = ?, linkMode = ?, contentType = ?, charsetID = ?, path = ?{sync_clause} WHERE itemID = ?"
                    ),
                    &[
                        pid_sql,
                        SqlValue::Integer(a.link_mode),
                        ct_sql,
                        cs_sql,
                        p_sql,
                        SqlValue::Integer(item_id),
                    ],
                )?;
            }

            if let Some(ni) = &note_in
                && (cur.is_none() || flag_note)
            {
                let raw_note = val_to_opt_string(data.get("note")).unwrap_or_default();
                let title = note_to_title(&clean_note(&raw_note));
                if self
                    .get(
                        "SELECT 1 AS x FROM itemNotes WHERE itemID = ?",
                        &[SqlValue::Integer(item_id)],
                    )?
                    .is_some()
                {
                    self.run(
                        "UPDATE itemNotes SET note = ?, title = ? WHERE itemID = ?",
                        &[
                            SqlValue::Text(ni.clone()),
                            SqlValue::Text(title),
                            SqlValue::Integer(item_id),
                        ],
                    )?;
                } else {
                    self.run(
                        "INSERT INTO itemNotes (itemID, parentItemID, note, title) VALUES (?, NULL, ?, ?)",
                        &[
                            SqlValue::Integer(item_id),
                            SqlValue::Text(ni.clone()),
                            SqlValue::Text(title),
                        ],
                    )?;
                }
                self.ft_run(
                    "REPLACE INTO ftindex.fulltextNoteIndexState (itemID, version) VALUES (?, 0)",
                    &[SqlValue::Integer(item_id)],
                );
            }
        }

        // collections
        if (!is_child || parent_id.is_none()) && (cur.is_none() || flag_collections) {
            let old_c: Vec<i64> = if cur.is_some() {
                self.all(
                    "SELECT collectionID FROM collectionItems WHERE itemID = ?",
                    &[SqlValue::Integer(item_id)],
                )?
                .into_iter()
                .filter_map(|r| r.get_i64("collectionID"))
                .collect()
            } else {
                Vec::new()
            };
            let old_set: HashSet<i64> = old_c.iter().copied().collect();
            let new_set: HashSet<i64> = collection_ids_in.iter().copied().collect();
            for c in &old_c {
                if !new_set.contains(c) {
                    self.run(
                        "DELETE FROM collectionItems WHERE collectionID = ? AND itemID = ?",
                        &[SqlValue::Integer(*c), SqlValue::Integer(item_id)],
                    )?;
                }
            }
            for c in &collection_ids_in {
                if old_set.contains(c) {
                    continue;
                }
                let o = self
                    .get(
                        "SELECT IFNULL(MAX(orderIndex) + 1, 0) AS o FROM collectionItems WHERE collectionID = ?",
                        &[SqlValue::Integer(*c)],
                    )?
                    .and_then(|r| r.get_i64("o"))
                    .unwrap_or(0);
                self.run(
                    "INSERT OR IGNORE INTO collectionItems (collectionID, itemID, orderIndex) VALUES (?, ?, ?)",
                    &[
                        SqlValue::Integer(*c),
                        SqlValue::Integer(item_id),
                        SqlValue::Integer(o),
                    ],
                )?;
            }
        }

        if cur.is_none() || flag_tags {
            let old_tags: &[(String, i64)] = cur
                .as_ref()
                .and_then(|c| c.input.as_ref())
                .map(|i| i.tags.as_slice())
                .unwrap_or(&[]);
            self.write_tags(item_id, &tags_in, old_tags)?;
        }

        if cur.is_none() || flag_relations {
            self.run(
                "DELETE FROM itemRelations WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?;
            for (p, o) in &rel_in {
                let pid = self.predicate_id(p)?;
                self.run(
                    "INSERT OR IGNORE INTO itemRelations (itemID, predicateID, object) VALUES (?, ?, ?)",
                    &[
                        SqlValue::Integer(item_id),
                        SqlValue::Integer(pid),
                        SqlValue::Text(o.clone()),
                    ],
                )?;
            }
        }

        if let Some(wd) = want_deleted {
            let need = match &cur {
                None => wd,
                Some(c) => wd != c.deleted,
            };
            if need {
                self.set_deleted(item_id, wd)?;
            }
        }
        if pub_change {
            self.set_in_publications(item_id, want_pub)?;
        }

        self.bump("items", "itemID", item_id)?;
        Ok((true, file_path, dm))
    }

    fn trash_item(&self, key: &str, restore: bool) -> Result<(bool, String), WriteErr> {
        let Some((item_id, _)) = self.find_item(key)? else {
            return Err(WriteErr::Soft(format!("item {key} not found")));
        };
        let trashed = self
            .get(
                "SELECT 1 AS x FROM deletedItems WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?
            .is_some();
        if trashed == !restore {
            let dm = self
                .get(
                    "SELECT dateModified FROM items WHERE itemID = ?",
                    &[SqlValue::Integer(item_id)],
                )?
                .and_then(|r| r.get_str("dateModified").map(str::to_owned))
                .unwrap_or_else(|| self.now.to_owned());
            return Ok((false, dm));
        }
        self.set_deleted(item_id, !restore)?;
        self.run(
            "UPDATE items SET dateModified = ?, clientDateModified = ?, synced = 0 WHERE itemID = ?",
            &[
                SqlValue::Text(self.now.to_owned()),
                SqlValue::Text(self.now.to_owned()),
                SqlValue::Integer(item_id),
            ],
        )?;
        self.bump("items", "itemID", item_id)?;
        Ok((true, self.now.to_owned()))
    }

    fn erase_item(&mut self, key: &str) -> Result<bool, WriteErr> {
        let Some((item_id, _)) = self.find_item(key)? else {
            return Ok(false);
        };
        self.erase_item_by_id(item_id, key)?;
        self.bump_library()?;
        Ok(true)
    }

    fn erase_item_by_id(&mut self, item_id: i64, key: &str) -> CoreResult<()> {
        let type_id = self
            .get(
                "SELECT itemTypeID FROM items WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?
            .and_then(|r| r.get_i64("itemTypeID"))
            .unwrap_or(0);
        let type_name = self
            .lk
            .type_name
            .get(&type_id)
            .map(String::as_str)
            .unwrap_or("");

        let kids = self.all(
            "SELECT itemID FROM itemNotes WHERE parentItemID = ?1
             UNION SELECT itemID FROM itemAttachments WHERE parentItemID = ?1
             UNION SELECT itemID FROM itemAnnotations WHERE parentItemID = ?1",
            &[SqlValue::Integer(item_id)],
        )?;
        for k in kids {
            if let Some(kid_id) = k.get_i64("itemID")
                && let Some(kr) = self.get(
                    "SELECT key FROM items WHERE itemID = ?",
                    &[SqlValue::Integer(kid_id)],
                )?
                && let Some(kkey) = kr.get_str("key")
            {
                let kkey_owned = kkey.to_owned();
                self.erase_item_by_id(kid_id, &kkey_owned)?;
            }
        }

        if super::is_safe_item_key(key)
            && let Some(att) = self.get(
                "SELECT linkMode FROM itemAttachments WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?
            && matches!(att.get_i64("linkMode"), Some(0 | 1))
        {
            self.files
                .queue_remove_dir(join_path(self.data_dir, &["storage", key]));
        }

        if let Some(dc) = self.get(
            "SELECT predicateID FROM relationPredicates WHERE predicate = 'dc:relation'",
            &[],
        )? && let Some(dc_pid) = dc.get_i64("predicateID")
        {
            let uri = self.item_uri(key)?;
            for rel in self.all(
                "SELECT itemID FROM itemRelations WHERE predicateID = ? AND object = ?",
                &[SqlValue::Integer(dc_pid), SqlValue::Text(uri.clone())],
            )? {
                if let Some(rel_item_id) = rel.get_i64("itemID") {
                    self.run(
                        "DELETE FROM itemRelations WHERE itemID = ? AND predicateID = ? AND object = ?",
                        &[
                            SqlValue::Integer(rel_item_id),
                            SqlValue::Integer(dc_pid),
                            SqlValue::Text(uri.clone()),
                        ],
                    )?;
                    self.run(
                        "UPDATE items SET synced = 0, clientDateModified = ? WHERE itemID = ?",
                        &[
                            SqlValue::Text(self.now.to_owned()),
                            SqlValue::Integer(rel_item_id),
                        ],
                    )?;
                    self.bump("items", "itemID", rel_item_id)?;
                }
            }
        }

        let tag_ids: Vec<i64> = self
            .all(
                "SELECT tagID FROM itemTags WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?
            .into_iter()
            .filter_map(|r| r.get_i64("tagID"))
            .collect();
        let creator_ids: HashSet<i64> = self
            .all(
                "SELECT creatorID FROM itemCreators WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            )?
            .into_iter()
            .filter_map(|r| r.get_i64("creatorID"))
            .collect();

        if type_name == "note" || type_name == "attachment" {
            self.ft_run(
                "DELETE FROM ftindex.fulltextNotes WHERE rowid = ?",
                &[SqlValue::Integer(item_id)],
            );
            self.ft_run(
                "DELETE FROM ftindex.fulltextNotesCJK WHERE rowid = ?",
                &[SqlValue::Integer(item_id)],
            );
            self.ft_run(
                "DELETE FROM ftindex.noteText WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            );
            self.ft_run(
                "DELETE FROM ftindex.fulltextNoteIndexState WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            );
        }
        if type_name == "attachment" {
            self.ft_run(
                "DELETE FROM ftindex.fulltextContent WHERE rowid = ?",
                &[SqlValue::Integer(item_id)],
            );
            self.ft_run(
                "DELETE FROM ftindex.fulltextContentCJK WHERE rowid = ?",
                &[SqlValue::Integer(item_id)],
            );
            self.ft_run(
                "DELETE FROM ftindex.fulltextIndexState WHERE itemID = ?",
                &[SqlValue::Integer(item_id)],
            );
        }

        self.run(
            "REPLACE INTO syncDeleteLog (syncObjectTypeID, libraryID, key, dateDeleted) VALUES (?, ?, ?, ?)",
            &[
                SqlValue::Integer(SYNC_OBJECT_ITEM),
                SqlValue::Integer(self.lib),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(self.now.to_owned()),
            ],
        )?;
        self.run(
            "DELETE FROM items WHERE itemID = ?",
            &[SqlValue::Integer(item_id)],
        )?;
        for t in tag_ids {
            self.purge_tag(t)?;
        }
        for c in creator_ids {
            self.purge_creator(c)?;
        }
        Ok(())
    }

    fn upsert_annotation(&mut self, w: &ZoteroWrite) -> Result<(bool, String), WriteErr> {
        let data = w
            .data
            .as_ref()
            .ok_or_else(|| WriteErr::Soft("upsert without data".to_owned()))?;
        let existing_row = self.find_item(&w.key)?;
        let cur: Option<LoadedItem> = match existing_row {
            Some((id, _)) => load_items(self.db, self.lk, &[id])?.remove(&id),
            None => None,
        };
        if let Some(c) = &cur
            && c.annotation.is_none()
        {
            return Err(WriteErr::Soft(format!("{} is not an annotation", w.key)));
        }

        let parent_key = data
            .get("parentItem")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                cur.as_ref()
                    .and_then(|c| c.annotation.as_ref())
                    .and_then(|a| a.parent_key.clone())
            })
            .ok_or_else(|| {
                WriteErr::Soft("annotation needs parentItem (attachment key)".to_owned())
            })?;

        let parent = self
            .get(
                "SELECT i.itemID, a.linkMode, a.contentType FROM items i JOIN itemAttachments a ON a.itemID = i.itemID WHERE i.libraryID = ? AND i.key = ?",
                &[
                    SqlValue::Integer(self.lib),
                    SqlValue::Text(parent_key.clone()),
                ],
            )?
            .ok_or_else(|| {
                WriteErr::Soft(format!("annotation parent {parent_key} is not an attachment"))
            })?;
        let parent_item_id = parent
            .get_i64("itemID")
            .ok_or_else(|| WriteErr::Soft("annotation parent missing itemID".to_owned()))?;
        if parent.get_i64("linkMode") == Some(3)
            || !is_reader_content_type(parent.get_str("contentType"))
        {
            return Err(WriteErr::Soft(
                "annotation parent must be a PDF, EPUB or HTML snapshot file attachment".to_owned(),
            ));
        }

        let type_name = val_to_opt_string(data.get("type")).unwrap_or_default();
        let type_int = annotation_type_id(&type_name)
            .ok_or_else(|| WriteErr::Soft(format!("invalid annotation type '{type_name}'")))?;

        let pos_val: Value = match data.get("position") {
            Some(Value::String(s)) => serde_json::from_str(s)
                .map_err(|_| WriteErr::Soft("annotation position is not valid JSON".to_owned()))?,
            Some(v) if !v.is_null() => v.clone(),
            _ => {
                return Err(WriteErr::Soft(
                    "annotation position missing or too large".to_owned(),
                ));
            }
        };
        let position = serde_json::to_string(&pos_val)
            .map_err(|_| WriteErr::Soft("annotation position is not valid JSON".to_owned()))?;
        if position.len() > 65000 {
            return Err(WriteErr::Soft(
                "annotation position missing or too large".to_owned(),
            ));
        }
        let sort_index = val_to_opt_string(data.get("sortIndex"))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WriteErr::Soft("annotation sortIndex missing".to_owned()))?;

        let author_name = val_to_opt_string(data.get("authorName")).filter(|s| !s.is_empty());
        let text = val_to_opt_string(data.get("text")).filter(|s| !s.is_empty());
        let comment = val_to_opt_string(data.get("comment")).filter(|s| !s.is_empty());
        let color = val_to_opt_string(data.get("color"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_ANNOTATION_COLOR.to_owned());
        let page_label = val_to_opt_string(data.get("pageLabel")).filter(|s| !s.is_empty());

        let mut tags_in = self.norm_tags(data.get("tags"));
        let here = cur.as_ref().and_then(|c| c.annotation.as_ref()).map(|a| &a.input);
        // An automatic tag can be stored here without its type, which older versions did not keep.
        let untyped = |name: &str| {
            let tags = data.get("tags").and_then(Value::as_array).into_iter().flatten();
            tags.filter(|tag| tag_name(tag).is_some_and(|n| n.trim() == name)).all(|tag| tag.get("type").is_none())
        };
        for (name, kind) in &mut tags_in {
            if let Some((_, had)) = here.and_then(|a| a.tags.iter().find(|(had, _)| had == name))
                && untyped(name)
            {
                *kind = *had;
            }
        }
        // As in Zotero, this never changes once the annotation exists.
        let is_external = here.map_or_else(|| is_pdf_mark(data), |a| a.is_external);
        let incoming_dm = iso_to_sql(val_to_opt_string(data.get("dateModified")).as_deref());

        if let Some(c) = &cur
            && let Some(a) = &c.annotation
        {
            let cur_pos: Value = serde_json::from_str(&a.input.position).unwrap_or(Value::Null);
            let tk = |list: &[(String, i64)]| -> Vec<String> {
                let mut v: Vec<String> = list.iter().map(|(s, t)| format!("{t}:{s}")).collect();
                v.sort();
                v
            };
            let del_same = data
                .get("deleted")
                .is_none_or(|d| is_truthy_not_str_zero(d) == c.deleted);
            let same = a.parent_id == parent_item_id
                && a.input.annotation_type == type_int
                && a.input.author_name.as_deref().filter(|s| !s.is_empty())
                    == author_name.as_deref()
                && a.input.text.as_deref().filter(|s| !s.is_empty()) == text.as_deref()
                && a.input.comment.as_deref().filter(|s| !s.is_empty()) == comment.as_deref()
                && a.input
                    .color
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_ANNOTATION_COLOR)
                    == color.as_str()
                && a.input.page_label.as_deref().filter(|s| !s.is_empty()) == page_label.as_deref()
                && a.input.sort_index == sort_index
                && cur_pos == pos_val
                && tk(&a.input.tags) == tk(&tags_in)
                && del_same;
            if same {
                return Ok((false, c.date_modified.clone()));
            }
        }

        check_baseline(w, cur.as_ref().map(|c| c.date_modified.as_str()))?;
        let item_id: i64;
        let dm: String;
        if let Some(c) = &cur {
            item_id = c.item_id;
            dm = match &incoming_dm {
                Some(idm) if idm != &c.date_modified => idm.clone(),
                _ => self.now.to_owned(),
            };
            self.run(
                "UPDATE items SET dateModified = ?, clientDateModified = ?, synced = 0 WHERE itemID = ?",
                &[
                    SqlValue::Text(dm.clone()),
                    SqlValue::Text(self.now.to_owned()),
                    SqlValue::Integer(item_id),
                ],
            )?;
        } else {
            dm = incoming_dm.unwrap_or_else(|| self.now.to_owned());
            let ann_type_id = self
                .lk
                .type_id
                .get("annotation")
                .copied()
                .ok_or_else(|| WriteErr::Soft("annotation itemType missing".to_owned()))?;
            let added = iso_to_sql(val_to_opt_string(data.get("dateAdded")).as_deref())
                .unwrap_or_else(|| self.now.to_owned());
            self.run(
                "INSERT INTO items (itemTypeID, dateAdded, dateModified, clientDateModified, libraryID, key, version, synced) VALUES (?, ?, ?, ?, ?, ?, 0, 0)",
                &[
                    SqlValue::Integer(ann_type_id),
                    SqlValue::Text(added),
                    SqlValue::Text(dm.clone()),
                    SqlValue::Text(self.now.to_owned()),
                    SqlValue::Integer(self.lib),
                    SqlValue::Text(w.key.clone()),
                ],
            )?;
            item_id = self.db.last_insert_rowid()?;
        }

        let opt_sql = |o: Option<&String>| -> SqlValue {
            o.map(|s| SqlValue::Text(s.clone())).unwrap_or(SqlValue::Null)
        };
        let norm_sql = |o: Option<&String>| -> SqlValue {
            normalize_for_search_storage(o.map(String::as_str))
                .map(SqlValue::Text)
                .unwrap_or(SqlValue::Null)
        };
        self.run(
            "REPLACE INTO itemAnnotations (itemID, parentItemID, type, authorName, text, textNormalized, comment, commentNormalized, color, pageLabel, sortIndex, position, isExternal) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Integer(item_id),
                SqlValue::Integer(parent_item_id),
                SqlValue::Integer(type_int),
                opt_sql(author_name.as_ref()),
                opt_sql(text.as_ref()),
                norm_sql(text.as_ref()),
                opt_sql(comment.as_ref()),
                norm_sql(comment.as_ref()),
                SqlValue::Text(color),
                opt_sql(page_label.as_ref()),
                SqlValue::Text(sort_index),
                SqlValue::Text(position),
                SqlValue::Integer(i64::from(is_external)),
            ],
        )?;

        let old_tags: &[(String, i64)] = cur
            .as_ref()
            .and_then(|c| c.annotation.as_ref())
            .map(|a| a.input.tags.as_slice())
            .unwrap_or(&[]);
        self.write_tags(item_id, &tags_in, old_tags)?;
        if let Some(d) = data.get("deleted") {
            self.set_deleted(item_id, is_truthy_not_str_zero(d))?;
        }
        self.bump("items", "itemID", item_id)?;
        Ok((true, dm))
    }

    fn descendants(&self, collection_id: i64) -> CoreResult<Vec<i64>> {
        let mut out = Vec::new();
        let mut stack = vec![collection_id];
        while let Some(id) = stack.pop() {
            for r in self.all(
                "SELECT collectionID FROM collections WHERE parentCollectionID = ?",
                &[SqlValue::Integer(id)],
            )? {
                if let Some(cid) = r.get_i64("collectionID") {
                    out.push(cid);
                    stack.push(cid);
                }
            }
        }
        Ok(out)
    }

    fn set_collection_deleted(&self, id: i64, deleted: bool) -> CoreResult<()> {
        if deleted {
            let mut ids = vec![id];
            ids.extend(self.descendants(id)?);
            for c in ids {
                self.run(
                    "INSERT OR IGNORE INTO deletedCollections (collectionID, dateDeleted) VALUES (?, ?)",
                    &[SqlValue::Integer(c), SqlValue::Text(self.now.to_owned())],
                )?;
                self.run(
                    "UPDATE collections SET synced = 0, clientDateModified = ? WHERE collectionID = ?",
                    &[SqlValue::Text(self.now.to_owned()), SqlValue::Integer(c)],
                )?;
            }
        } else {
            self.run(
                "DELETE FROM deletedCollections WHERE collectionID = ?",
                &[SqlValue::Integer(id)],
            )?;
            self.run(
                "UPDATE collections SET synced = 0, clientDateModified = ? WHERE collectionID = ?",
                &[SqlValue::Text(self.now.to_owned()), SqlValue::Integer(id)],
            )?;
        }
        Ok(())
    }

    fn upsert_collection(&self, w: &ZoteroWrite) -> Result<(bool, String), WriteErr> {
        let data = w
            .data
            .as_ref()
            .ok_or_else(|| WriteErr::Soft("upsert without data".to_owned()))?;
        let cur = self.find_collection(&w.key)?;
        let name = val_to_opt_string(data.get("name"))
            .or_else(|| cur.as_ref().map(|c| c.1.clone()))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WriteErr::Soft("collection name missing".to_owned()))?;

        let mut parent_id: Option<i64> = None;
        if let Some(Value::String(pk)) = data.get("parentCollection")
            && !pk.is_empty()
        {
            let Some((pid, _, _)) = self.find_collection(pk)? else {
                return Err(WriteErr::Soft(format!("parent collection {pk} not found")));
            };
            if let Some((cur_id, _, _)) = &cur
                && (pid == *cur_id || self.descendants(*cur_id)?.contains(&pid))
            {
                return Err(WriteErr::Soft(
                    "collection cannot be moved into itself or a descendant".to_owned(),
                ));
            }
            parent_id = Some(pid);
        }

        let want_deleted = data.get("deleted").map(is_truthy_not_str_zero);
        let pid_sql = parent_id.map(SqlValue::Integer).unwrap_or(SqlValue::Null);

        let mut changed = false;
        let id: i64;
        if let Some((cur_id, cur_name, cur_pid)) = &cur {
            id = *cur_id;
            if cur_name != &name || *cur_pid != parent_id {
                self.run(
                    "UPDATE collections SET collectionName = ?, parentCollectionID = ?, clientDateModified = ?, synced = 0 WHERE collectionID = ?",
                    &[
                        SqlValue::Text(name),
                        pid_sql,
                        SqlValue::Text(self.now.to_owned()),
                        SqlValue::Integer(id),
                    ],
                )?;
                changed = true;
            }
        } else {
            self.run(
                "INSERT INTO collections (collectionName, parentCollectionID, clientDateModified, libraryID, key, version, synced) VALUES (?, ?, ?, ?, ?, 0, 0)",
                &[
                    SqlValue::Text(name),
                    pid_sql,
                    SqlValue::Text(self.now.to_owned()),
                    SqlValue::Integer(self.lib),
                    SqlValue::Text(w.key.clone()),
                ],
            )?;
            id = self.db.last_insert_rowid()?;
            changed = true;
        }

        if let Some(wd) = want_deleted {
            let trashed = self
                .get(
                    "SELECT 1 AS x FROM deletedCollections WHERE collectionID = ?",
                    &[SqlValue::Integer(id)],
                )?
                .is_some();
            if wd != trashed {
                self.set_collection_deleted(id, wd)?;
                changed = true;
            }
        }

        if changed {
            self.bump("collections", "collectionID", id)?;
        }
        let dm = self
            .get(
                "SELECT clientDateModified FROM collections WHERE collectionID = ?",
                &[SqlValue::Integer(id)],
            )?
            .and_then(|r| r.get_str("clientDateModified").map(str::to_owned))
            .unwrap_or_else(|| self.now.to_owned());
        Ok((changed, dm))
    }

    fn trash_collection(&self, key: &str, restore: bool) -> Result<(bool, String), WriteErr> {
        let Some((id, _, _)) = self.find_collection(key)? else {
            return Err(WriteErr::Soft(format!("collection {key} not found")));
        };
        let trashed = self
            .get(
                "SELECT 1 AS x FROM deletedCollections WHERE collectionID = ?",
                &[SqlValue::Integer(id)],
            )?
            .is_some();
        if trashed == !restore {
            return Ok((false, self.now.to_owned()));
        }
        self.set_collection_deleted(id, !restore)?;
        self.bump("collections", "collectionID", id)?;
        Ok((true, self.now.to_owned()))
    }

    fn erase_collection(&self, key: &str) -> Result<bool, WriteErr> {
        let Some((id, _, _)) = self.find_collection(key)? else {
            return Ok(false);
        };
        let mut all = self.descendants(id)?;
        all.reverse();
        all.push(id);
        for cid in all {
            let ck = self
                .get(
                    "SELECT key FROM collections WHERE collectionID = ?",
                    &[SqlValue::Integer(cid)],
                )?
                .and_then(|r| r.get_str("key").map(str::to_owned));
            self.run(
                "DELETE FROM collectionItems WHERE collectionID = ?",
                &[SqlValue::Integer(cid)],
            )?;
            self.run(
                "UPDATE collections SET parentCollectionID = NULL WHERE parentCollectionID = ?",
                &[SqlValue::Integer(cid)],
            )?;
            self.run(
                "DELETE FROM collections WHERE collectionID = ?",
                &[SqlValue::Integer(cid)],
            )?;
            if let Some(ckey) = ck {
                self.run(
                    "REPLACE INTO syncDeleteLog (syncObjectTypeID, libraryID, key, dateDeleted) VALUES (?, ?, ?, ?)",
                    &[
                        SqlValue::Integer(SYNC_OBJECT_COLLECTION),
                        SqlValue::Integer(self.lib),
                        SqlValue::Text(ckey),
                        SqlValue::Text(self.now.to_owned()),
                    ],
                )?;
            }
        }
        self.bump_library()?;
        Ok(true)
    }

    fn apply_one(&mut self, w: &ZoteroWrite) -> Result<ZoteroWriteResult, WriteErr> {
        if w.key.is_empty() {
            return Err(WriteErr::Soft("write without key".to_owned()));
        }
        match w.op {
            WriteOp::Erase => {
                let changed = if w.entity_type == EntityType::Collection {
                    self.erase_collection(&w.key)?
                } else {
                    self.erase_item(&w.key)?
                };
                Ok(ZoteroWriteResult {
                    key: w.key.clone(),
                    ok: true,
                    error: None,
                    path: None,
                    changed: Some(changed),
                    date_modified: None,
                })
            }
            WriteOp::Trash | WriteOp::Restore => {
                let restore = w.op == WriteOp::Restore;
                let (changed, dm) = if w.entity_type == EntityType::Collection {
                    self.trash_collection(&w.key, restore)?
                } else {
                    self.trash_item(&w.key, restore)?
                };
                Ok(ZoteroWriteResult {
                    key: w.key.clone(),
                    ok: true,
                    error: None,
                    path: None,
                    changed: Some(changed),
                    date_modified: to_iso_or_none(Some(dm)),
                })
            }
            WriteOp::Upsert => match w.entity_type {
                EntityType::Collection => {
                    let (changed, dm) = self.upsert_collection(w)?;
                    Ok(ZoteroWriteResult {
                        key: w.key.clone(),
                        ok: true,
                        error: None,
                        path: None,
                        changed: Some(changed),
                        date_modified: to_iso_or_none(Some(dm)),
                    })
                }
                EntityType::Annotation => {
                    let (changed, dm) = self.upsert_annotation(w)?;
                    Ok(ZoteroWriteResult {
                        key: w.key.clone(),
                        ok: true,
                        error: None,
                        path: None,
                        changed: Some(changed),
                        date_modified: to_iso_or_none(Some(dm)),
                    })
                }
                EntityType::Item => {
                    let (changed, path, dm) = self.upsert_item(w)?;
                    Ok(ZoteroWriteResult {
                        key: w.key.clone(),
                        ok: true,
                        error: None,
                        path,
                        changed: Some(changed),
                        date_modified: to_iso_or_none(Some(dm)),
                    })
                }
            },
        }
    }
}

fn sql_val_opt_str(v: &SqlValue) -> Option<String> {
    match v {
        SqlValue::Null => None,
        SqlValue::Text(s) => Some(s.clone()),
        SqlValue::Integer(i) => Some(i.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        SqlValue::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
    }
}

/// Core portable write-session runner over an already-started transaction on `SqlBackend`.
pub fn apply_writes_in_open_tx(
    db: &dyn SqlBackend,
    writes: &[ZoteroWrite],
    data_dir: &str,
    library_id: Option<i64>,
    base_attach: Option<&str>,
    ft: bool,
    now_sql: &str,
    current_year: i32,
    files: &mut dyn FileOps,
) -> CoreResult<Vec<ZoteroWriteResult>> {
    let lk = load_lookups(db)?;
    let lib = user_library_id(db, library_id)?;
    let mut session = Session {
        db,
        lk: &lk,
        lib,
        data_dir,
        base_attach,
        ft,
        now: now_sql,
        current_year,
        files,
        user_uri_base: None,
        has_pubs_table: None,
    };

    let mut results: Vec<Option<ZoteroWriteResult>> = vec![None; writes.len()];
    let mut order: Vec<usize> = (0..writes.len()).collect();
    order.sort_by(|&a, &b| {
        write_rank(&writes[a])
            .cmp(&write_rank(&writes[b]))
            .then_with(|| a.cmp(&b))
    });

    for i in order {
        let w = &writes[i];
        db.execute_batch("SAVEPOINT w")?;
        let mark = session.files.stage_mark();
        let commit_mark = session.files.after_commit_mark();
        // Before RELEASE: a file that cannot be put in place takes its database rows back with it.
        let outcome = match session.apply_one(w) {
            Ok(res) => session.files.place_staged(mark).map(|()| res),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(res) => {
                db.execute_batch("RELEASE w")?;
                results[i] = Some(res);
            }
            Err(WriteErr::Soft(msg)) => {
                db.execute_batch("ROLLBACK TO w")?;
                session.files.drop_staged(mark);
                session.files.drop_after_commit(commit_mark);
                db.execute_batch("RELEASE w")?;
                results[i] = Some(ZoteroWriteResult {
                    key: w.key.clone(),
                    ok: false,
                    error: Some(msg),
                    path: None,
                    changed: None,
                    date_modified: None,
                });
            }
            Err(WriteErr::Fatal(err)) => {
                return Err(err);
            }
        }
    }

    // Integrity gate before COMMIT
    let ic = db.query_rows("PRAGMA main.integrity_check", &[])?;
    let ic_ok = ic.len() == 1
        && ic[0]
            .at(0)
            .and_then(SqlValue::as_str)
            == Some("ok");
    if !ic_ok {
        return Err(CoreError::Sql(format!(
            "integrity_check failed: {:?}",
            ic.first()
        )));
    }
    let fk = db.query_rows("PRAGMA foreign_key_check", &[])?;
    if !fk.is_empty() {
        return Err(CoreError::Sql(format!(
            "foreign_key_check failed: {} violation(s)",
            fk.len()
        )));
    }

    Ok(results.into_iter().flatten().collect())
}

#[cfg(not(target_arch = "wasm32"))]
pub use native_writer::ZoteroDbWriter;

#[cfg(not(target_arch = "wasm32"))]
mod native_writer {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use rusqlite::{
        Connection, OpenFlags, ToSql, params_from_iter,
        types::{Assign, ValueRef},
    };

    use super::*;
    use zn_db::db::keys::format_iso_utc;
    use crate::sync::protocol::{ZoteroApplyOutput, ZoteroWriter, zotero_locked_error};
    use zn_base::date::current_utc_year;
    use crate::zotero_db::names::{
        ZoteroDbOptions, find_base_attachment_path, find_zotero_data_dir, is_busy_error,
        is_busy_error_msg, is_zotero_process_running, probe_writable, sql_now,
    };

    struct ConnBackend {
        conn: Connection,
    }

    struct SqlValueRef<'a>(&'a SqlValue);

    impl ToSql for SqlValueRef<'_> {
        fn to_sql(&self, a: Assign<'_>) -> rusqlite::Result<()> {
            let vr = match self.0 {
                SqlValue::Null => ValueRef::Null,
                SqlValue::Integer(i) => ValueRef::Integer(*i),
                SqlValue::Real(f) => ValueRef::Real(*f),
                SqlValue::Text(s) => ValueRef::Text(s.as_bytes()),
                SqlValue::Blob(b) => ValueRef::Blob(b.as_slice()),
            };
            vr.to_sql(a)
        }
    }

    fn from_rusq(v: ValueRef<'_>) -> SqlValue {
        match v {
            ValueRef::Null => SqlValue::Null,
            ValueRef::Integer(i) => SqlValue::Integer(i),
            ValueRef::Real(f) => SqlValue::Real(f),
            ValueRef::Text(b) => SqlValue::Text(String::from_utf8_lossy(b).into_owned()),
            ValueRef::Blob(b) => SqlValue::Blob(b.to_vec()),
        }
    }

    impl SqlBackend for ConnBackend {
        fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
            let mut stmt = self
                .conn
                .prepare(sql)
                .map_err(|e| CoreError::Sql(e.to_string()))?;
            let names: Arc<[String]> = stmt
                .column_names()
                .into_iter()
                .map(str::to_owned)
                .collect();
            let col_count = names.len();
            let rows = stmt
                .query_map(params_from_iter(params.iter().map(SqlValueRef)), |row| {
                    let mut values = Vec::with_capacity(col_count);
                    for i in 0..col_count {
                        values.push(from_rusq(row.get_ref(i)?));
                    }
                    Ok(SqlRow::new(Arc::clone(&names), values))
                })
                .map_err(|e| CoreError::Sql(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| CoreError::Sql(e.to_string()))?);
            }
            Ok(out)
        }

        fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
            self.conn
                .execute(sql, params_from_iter(params.iter().map(SqlValueRef)))
                .map_err(|e| CoreError::Sql(e.to_string()))
        }

        fn execute_batch(&self, sql: &str) -> CoreResult<()> {
            self.conn
                .execute_batch(sql)
                .map_err(|e| CoreError::Sql(e.to_string()))
        }

        fn last_insert_rowid(&self) -> CoreResult<i64> {
            Ok(self.conn.last_insert_rowid())
        }
    }

    struct FileUndo {
        dir: String,
        created_dir: bool,
        file: String,
        had_file: bool,
    }

    struct StagedFile {
        stage: String,
        dest: String,
    }

    struct PlacedFile {
        dest: String,
        /// Where the file that was at `dest` waits until the transaction ends.
        replaced: Option<String>,
    }

    /// Moves `stage` to `dest` and returns where an existing `dest` file went.
    fn place_file(stage: &str, dest: &str) -> std::io::Result<Option<String>> {
        let replaced = if Path::new(dest).is_file() {
            let aside = format!("{dest}.zn-old");
            std::fs::rename(dest, &aside)?;
            Some(aside)
        } else {
            None
        };
        if let Err(e) = std::fs::rename(stage, dest) {
            if let Some(aside) = &replaced {
                let _ = std::fs::rename(aside, dest);
            }
            return Err(e);
        }
        Ok(replaced)
    }

    struct NativeFileOps {
        data_dir: String,
        file_undo: Vec<FileUndo>,
        staged: Vec<StagedFile>,
        placed: Vec<PlacedFile>,
        after_commit: Vec<String>,
    }

    impl NativeFileOps {
        fn new(data_dir: String) -> Self {
            Self {
                data_dir,
                file_undo: Vec::new(),
                staged: Vec::new(),
                placed: Vec::new(),
                after_commit: Vec::new(),
            }
        }
    }

    impl FileOps for NativeFileOps {
        fn stage_copy(&mut self, key: &str, src: &str, filename: &str) -> Result<(), WriteErr> {
            if !Path::new(src).exists() {
                return Err(WriteErr::Soft(format!("attachment file not found: {src}")));
            }
            if !super::super::is_safe_item_key(key) || !super::super::is_safe_relative_path(filename) {
                return Err(WriteErr::Soft(format!("unsafe attachment path: {key}/{filename}")));
            }
            let dir =join_path(&self.data_dir, &["storage", key]);
            let dest = join_path(&dir, &[filename]);
            let stage = format!("{dest}.zn-stage");
            self.file_undo.push(FileUndo {
                dir: dir.clone(),
                created_dir: !Path::new(&dir).exists(),
                file: stage.clone(),
                had_file: false,
            });
            std::fs::create_dir_all(&dir).map_err(|e| WriteErr::Fatal(CoreError::Io(e.to_string())))?;
            std::fs::copy(src, &stage).map_err(|e| WriteErr::Fatal(CoreError::Io(e.to_string())))?;
            self.staged.push(StagedFile { stage, dest });
            Ok(())
        }

        fn stage_mark(&self) -> usize {
            self.staged.len()
        }

        fn drop_staged(&mut self, mark: usize) {
            for s in self.staged.drain(mark..) {
                let _ = std::fs::remove_file(&s.stage);
            }
        }

        fn place_staged(&mut self, mark: usize) -> Result<(), WriteErr> {
            for s in self.staged.drain(mark..) {
                match place_file(&s.stage, &s.dest) {
                    Ok(replaced) => self.placed.push(PlacedFile {
                        dest: s.dest,
                        replaced,
                    }),
                    Err(e) => {
                        let _ = std::fs::remove_file(&s.stage);
                        return Err(WriteErr::Soft(format!(
                            "could not put the attachment file in place: {}: {e}",
                            s.dest
                        )));
                    }
                }
            }
            Ok(())
        }

        fn commit_staged(&mut self) {
            for p in self.placed.drain(..) {
                if let Some(aside) = p.replaced {
                    let _ = std::fs::remove_file(aside);
                }
            }
        }

        fn queue_remove_dir(&mut self, dir: String) {
            self.after_commit.push(dir);
        }

        fn after_commit_mark(&self) -> usize {
            self.after_commit.len()
        }

        fn drop_after_commit(&mut self, mark: usize) {
            self.after_commit.truncate(mark);
        }

        fn run_after_commit(&mut self) {
            for dir in self.after_commit.drain(..) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }

        fn rollback_files(&mut self) {
            for p in self.placed.drain(..).rev() {
                let _ = std::fs::remove_file(&p.dest);
                if let Some(aside) = p.replaced {
                    let _ = std::fs::rename(aside, &p.dest);
                }
            }
            for s in self.staged.drain(..) {
                let _ = std::fs::remove_file(&s.stage);
            }
            for u in self.file_undo.drain(..).rev() {
                if u.created_dir {
                    let _ = std::fs::remove_dir_all(&u.dir);
                } else if !u.had_file {
                    let _ = std::fs::remove_file(&u.file);
                }
            }
        }
    }

    /// The first backup of each of the last this many days of writing is kept besides the newest
    /// ones: writes can be minutes apart, so the newest alone leave no copy from before a bad one.
    const DAILY_BACKUPS: usize = 5;

    pub struct ZoteroDbWriter {
        pub data_dir: String,
        pub db_path: String,
        base_attach: Option<String>,
        opts: ZoteroDbOptions,
    }

    /// Zotero raises this number when a program that does not know the new format would damage it, and
    /// then refuses to open the library in older versions of itself (`_maxCompatibility` in its schema.js).
    /// Raise it only after checking the writer against that Zotero.
    const KNOWN_COMPATIBILITY: i64 = 9;

    fn check_format(conn: &Connection) -> CoreResult<()> {
        let found = conn.query_row("SELECT version FROM version WHERE schema = 'compatibility'", [], |r| r.get::<_, i64>(0));
        let why = match found {
            Ok(n) if n <= KNOWN_COMPATIBILITY => return Ok(()),
            Ok(n) => format!("Zotero's library has a newer format ({n}) than this version of Zinc knows"),
            Err(e) if is_busy_error_msg(&e.to_string()) => return Err(zotero_locked_error()),
            Err(_) => "Zinc cannot tell which format Zotero's library has".to_owned(),
        };
        Err(CoreError::Unsupported(format!(
            "{why}, so it did not write into it. Update Zinc, then press Sync now."
        )))
    }

    impl ZoteroDbWriter {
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

        fn backup(&self, conn: &Connection) -> CoreResult<String> {
            let dir = join_path(&self.data_dir, &["zotero-next-backups"]);
            std::fs::create_dir_all(&dir).map_err(|e| CoreError::Io(e.to_string()))?;
            let dur = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let iso = format_iso_utc(dur.as_secs() as i64);
            let millis = dur.subsec_millis();
            let stamp = format!("{}-{millis:03}Z", iso.trim_end_matches('Z').replace(':', "-"));
            let path = join_path(&dir, &[&format!("zotero-{stamp}.sqlite")]);
            // Only a finished copy gets the name of a backup: half a one would look like the newest,
            // and push out a good one below.
            let partial = join_path(&dir, &[&format!("unfinished-{}", std::process::id())]);
            let clean_up = || {
                for suffix in ["", "-journal"] {
                    let _ = std::fs::remove_file(format!("{partial}{suffix}"));
                }
            };
            clean_up();
            // Left by a program that was stopped. A file that another one is writing is newer.
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok());
                if entry.file_name().to_string_lossy().starts_with("unfinished-")
                    && old.is_some_and(|age| age.as_secs() > 3600)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            let escaped = partial.replace('\'', "''");
            conn.execute_batch(&format!("VACUUM INTO '{escaped}'"))
                .map_err(|e| {
                    clean_up();
                    let msg = e.to_string();
                    if is_busy_error_msg(&msg) {
                        zotero_locked_error()
                    } else {
                        CoreError::Sql(msg)
                    }
                })?;
            zn_db::library_copies::finish_copy(Path::new(&partial), Path::new(&path))
                .map_err(|e| CoreError::Io(e.to_string()))?;

            let keep = self.opts.keep_backups.unwrap_or(5);
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let mut backups: Vec<String> = entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if name.starts_with("zotero-") && name.ends_with(".sqlite") {
                            Some(name)
                        } else {
                            None
                        }
                    })
                    .collect();
                backups.sort(); // the names carry the UTC time: oldest first
                // "zotero-YYYY-MM-DD" says which day a backup is from
                let firsts: Vec<usize> = (0..backups.len())
                    .filter(|&i| i == 0 || backups[i].get(..17) != backups[i - 1].get(..17))
                    .collect();
                let daily = &firsts[firsts.len().saturating_sub(DAILY_BACKUPS)..];
                let older = backups.len().saturating_sub(keep);
                for (i, old) in backups.iter().enumerate().take(older) {
                    if !daily.contains(&i) {
                        let _ = std::fs::remove_file(join_path(&dir, &[old]));
                    }
                }
            }
            Ok(path)
        }
    }

    impl ZoteroWriter for ZoteroDbWriter {
        fn can_write(&self) -> CoreResult<bool> {
            if !Path::new(&self.db_path).exists() {
                return Ok(false);
            }
            if self.running() {
                return Ok(false);
            }
            Ok(probe_writable(&self.db_path))
        }

        fn apply(&self, writes: &[ZoteroWrite]) -> CoreResult<ZoteroApplyOutput> {
            if writes.is_empty() {
                return Ok(ZoteroApplyOutput {
                    backup_path: String::new(),
                    results: Vec::new(),
                });
            }
            if self.running() {
                return Err(zotero_locked_error());
            }
            if !Path::new(&self.db_path).exists() {
                return Err(CoreError::Io(format!(
                    "zotero.sqlite not found in {}",
                    self.data_dir
                )));
            }

            let conn = Connection::open_with_flags(&self.db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                .map_err(|e| {
                    let msg = e.to_string();
                    if is_busy_error_msg(&msg) {
                        zotero_locked_error()
                    } else {
                        CoreError::Sql(msg)
                    }
                })?;

            let setup = conn
                .execute_batch("PRAGMA busy_timeout = 500; PRAGMA foreign_keys = ON;")
                .and_then(|_| {
                    conn.query_row("SELECT 1 FROM libraries LIMIT 1", [], |_| Ok(()))
                });
            if let Err(e) = setup {
                let msg = e.to_string();
                if is_busy_error_msg(&msg) {
                    return Err(zotero_locked_error());
                }
                return Err(CoreError::Sql(msg));
            }

            check_format(&conn)?;
            let backup_path = self.backup(&conn)?;

            let ft_path = join_path(&self.data_dir, &["fulltext.sqlite"]);
            let ft = if Path::new(&ft_path).exists() {
                let esc = ft_path.replace('\'', "''");
                conn.execute_batch(&format!("ATTACH DATABASE '{esc}' AS ftindex"))
                    .is_ok()
            } else {
                false
            };

            if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
                let msg = e.to_string();
                if is_busy_error_msg(&msg) {
                    return Err(zotero_locked_error());
                }
                return Err(CoreError::Sql(msg));
            }

            if self.running() {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(zotero_locked_error());
            }
            // Again, because Zotero may have run and upgraded its library during the backup.
            check_format(&conn)?;

            let backend = ConnBackend { conn };
            let mut files = NativeFileOps::new(self.data_dir.clone());
            let now = sql_now();
            let year = current_utc_year();

            let res = apply_writes_in_open_tx(
                &backend,
                writes,
                &self.data_dir,
                self.opts.library_id,
                self.base_attach.as_deref(),
                ft,
                &now,
                year,
                &mut files,
            );

            match res {
                Ok(results) => {
                    if let Err(e) = backend.execute_batch("COMMIT") {
                        let _ = backend.execute_batch("ROLLBACK");
                        files.rollback_files();
                        if is_busy_error(&e) {
                            return Err(zotero_locked_error());
                        }
                        return Err(e);
                    }
                    files.commit_staged();
                    files.run_after_commit();
                    let _ = backend.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
                    Ok(ZoteroApplyOutput {
                        backup_path,
                        results,
                    })
                }
                Err(e) => {
                    let _ = backend.execute_batch("ROLLBACK");
                    files.rollback_files();
                    if is_busy_error(&e) {
                        return Err(zotero_locked_error());
                    }
                    Err(e)
                }
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use rusqlite::{Connection, OpenFlags};
    use serde_json::json;

    use super::*;
    use crate::sync::protocol::{ZoteroReader, ZoteroWriteFile, ZoteroWriter, is_zotero_locked_error};
    use crate::zotero_db::names::ZoteroDbOptions;
    use crate::zotero_db::reader::{KnownKeys, ZoteroDbReader};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    const SCHEMA_JSON: &str = include_str!("../../../zn-base/schema/schema.json");

    fn no_running() -> bool {
        false
    }

    fn yes_running() -> bool {
        true
    }

    fn minimal_zotero_db_template() -> &'static [u8] {
        use std::sync::OnceLock;
        static TEMPLATE: OnceLock<Vec<u8>> = OnceLock::new();
        TEMPLATE.get_or_init(|| {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = std::env::temp_dir()
                .join(format!("zn-zotero-rs-template-{}-{seq}.sqlite", std::process::id()));
            let _ = std::fs::remove_file(&tmp);
            {
                let conn = Connection::open(&tmp).unwrap();
                // Single transaction + synchronous=OFF while building the immutable seed template
                // avoids ~1,100 per-INSERT NTFS journal fsyncs (~165s/test on Windows CI).
                conn.execute_batch(
                    "PRAGMA synchronous = OFF;
                    PRAGMA journal_mode = MEMORY;
                    PRAGMA foreign_keys = ON;
                    BEGIN;
                    CREATE TABLE libraries (
                        libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL, editable INT DEFAULT 1,
                        filesEditable INT DEFAULT 1, version INT DEFAULT 0, storageVersion INT DEFAULT 0,
                        lastSync INT DEFAULT 0, archived INT DEFAULT 0, clientVersion INT DEFAULT 0
                    );
                    CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
                    INSERT INTO version VALUES ('userdata', 131), ('compatibility', 9);
                    CREATE TABLE itemTypesCombined (itemTypeID INTEGER PRIMARY KEY, typeName TEXT NOT NULL UNIQUE, display INT DEFAULT 2, custom INT DEFAULT 0);
                    CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT NOT NULL UNIQUE, label TEXT, custom INT DEFAULT 0);
                    CREATE TABLE itemTypeFieldsCombined (itemTypeID INT NOT NULL, fieldID INT NOT NULL, hide INT DEFAULT 0, orderIndex INT DEFAULT 0, PRIMARY KEY (itemTypeID, fieldID));
                    CREATE TABLE baseFieldMappingsCombined (itemTypeID INT NOT NULL, baseFieldID INT NOT NULL, fieldID INT NOT NULL, PRIMARY KEY (itemTypeID, baseFieldID, fieldID));
                    CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT NOT NULL UNIQUE);
                    CREATE TABLE itemTypeCreatorTypes (itemTypeID INT NOT NULL, creatorTypeID INT NOT NULL, primaryField INT DEFAULT 0, PRIMARY KEY (itemTypeID, creatorTypeID));
                    CREATE TABLE charsets (charsetID INTEGER PRIMARY KEY, charset TEXT NOT NULL UNIQUE);
                    CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value, PRIMARY KEY (setting, key));
                    CREATE TABLE items (
                        itemID INTEGER PRIMARY KEY AUTOINCREMENT, itemTypeID INT NOT NULL REFERENCES itemTypesCombined(itemTypeID),
                        dateAdded TEXT NOT NULL, dateModified TEXT NOT NULL, clientDateModified TEXT NOT NULL,
                        libraryID INT NOT NULL REFERENCES libraries(libraryID), key TEXT NOT NULL,
                        version INT NOT NULL DEFAULT 0, synced INT NOT NULL DEFAULT 0, clientVersion INT NOT NULL DEFAULT 0,
                        UNIQUE (libraryID, key)
                    );
                    CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, dateDeleted TEXT NOT NULL);
                    CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY AUTOINCREMENT, value UNIQUE, valueNormalized TEXT);
                    CREATE TABLE itemData (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, fieldID INT NOT NULL REFERENCES fieldsCombined(fieldID), valueID INT NOT NULL REFERENCES itemDataValues(valueID), PRIMARY KEY (itemID, fieldID));
                    CREATE TABLE creators (creatorID INTEGER PRIMARY KEY AUTOINCREMENT, firstName TEXT NOT NULL, lastName TEXT NOT NULL, fieldMode INT NOT NULL DEFAULT 0, firstNameNormalized TEXT, lastNameNormalized TEXT);
                    CREATE TABLE itemCreators (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, creatorID INT NOT NULL REFERENCES creators(creatorID) ON DELETE CASCADE, creatorTypeID INT NOT NULL DEFAULT 1 REFERENCES creatorTypes(creatorTypeID), orderIndex INT NOT NULL DEFAULT 0, PRIMARY KEY (itemID, creatorID, creatorTypeID, orderIndex), UNIQUE (itemID, orderIndex));
                    CREATE TABLE tags (tagID INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, nameNormalized TEXT);
                    CREATE TABLE itemTags (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, tagID INT NOT NULL REFERENCES tags(tagID) ON DELETE CASCADE, type INT NOT NULL DEFAULT 0, PRIMARY KEY (itemID, tagID));
                    CREATE TABLE collections (collectionID INTEGER PRIMARY KEY AUTOINCREMENT, collectionName TEXT NOT NULL, parentCollectionID INT REFERENCES collections(collectionID), clientDateModified TEXT NOT NULL, libraryID INT NOT NULL REFERENCES libraries(libraryID), key TEXT NOT NULL, version INT NOT NULL DEFAULT 0, synced INT NOT NULL DEFAULT 0, clientVersion INT NOT NULL DEFAULT 0, UNIQUE (libraryID, key));
                    CREATE TABLE deletedCollections (collectionID INTEGER PRIMARY KEY REFERENCES collections(collectionID) ON DELETE CASCADE, dateDeleted TEXT NOT NULL);
                    CREATE TABLE collectionItems (collectionID INT NOT NULL REFERENCES collections(collectionID) ON DELETE CASCADE, itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, orderIndex INT NOT NULL DEFAULT 0, PRIMARY KEY (collectionID, itemID));
                    CREATE TABLE relationPredicates (predicateID INTEGER PRIMARY KEY AUTOINCREMENT, predicate TEXT UNIQUE);
                    CREATE TABLE itemRelations (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, predicateID INT NOT NULL REFERENCES relationPredicates(predicateID), object TEXT NOT NULL, PRIMARY KEY (itemID, predicateID, object));
                    CREATE TABLE publicationsItems (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE);
                    CREATE TABLE itemNotes (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, parentItemID INT REFERENCES items(itemID) ON DELETE CASCADE, note TEXT, title TEXT);
                    CREATE TABLE itemAttachments (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, parentItemID INT REFERENCES items(itemID) ON DELETE CASCADE, linkMode INT, contentType TEXT, charsetID INT REFERENCES charsets(charsetID), path TEXT, syncState INT, storageModTime INT, storageHash TEXT, lastProcessedModificationTime INT, lastRead TEXT);
                    CREATE TABLE itemAnnotations (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, parentItemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, type INT, authorName TEXT, text TEXT, textNormalized TEXT, comment TEXT, commentNormalized TEXT, color TEXT, pageLabel TEXT, sortIndex TEXT, position TEXT, isExternal INT);
                    CREATE TABLE syncDeleteLog (syncObjectTypeID INT NOT NULL, libraryID INT NOT NULL, key TEXT NOT NULL, dateDeleted TEXT NOT NULL, PRIMARY KEY (syncObjectTypeID, libraryID, key));

                    CREATE TRIGGER trg_itemData_valid_field BEFORE INSERT ON itemData
                    WHEN NOT EXISTS (SELECT 1 FROM items i JOIN itemTypeFieldsCombined f ON f.itemTypeID = i.itemTypeID WHERE i.itemID = NEW.itemID AND f.fieldID = NEW.fieldID)
                    BEGIN SELECT RAISE(ABORT, 'itemData fieldID is invalid for item itemTypeID'); END;

                    CREATE TRIGGER trg_itemCreators_valid_type BEFORE INSERT ON itemCreators
                    WHEN NOT EXISTS (SELECT 1 FROM items i JOIN itemTypeCreatorTypes c ON c.itemTypeID = i.itemTypeID WHERE i.itemID = NEW.itemID AND c.creatorTypeID = NEW.creatorTypeID)
                    BEGIN SELECT RAISE(ABORT, 'itemCreators creatorTypeID is invalid for item itemTypeID'); END;

                    CREATE TRIGGER trg_items_type_change_fields BEFORE UPDATE OF itemTypeID ON items
                    WHEN EXISTS (SELECT 1 FROM itemData d WHERE d.itemID = NEW.itemID AND d.fieldID NOT IN (SELECT fieldID FROM itemTypeFieldsCombined WHERE itemTypeID = NEW.itemTypeID))
                    BEGIN SELECT RAISE(ABORT, 'stale itemData fieldID invalid for new itemTypeID'); END;

                    CREATE TRIGGER trg_items_type_change_creators BEFORE UPDATE OF itemTypeID ON items
                    WHEN EXISTS (SELECT 1 FROM itemCreators c WHERE c.itemID = NEW.itemID AND c.creatorTypeID NOT IN (SELECT creatorTypeID FROM itemTypeCreatorTypes WHERE itemTypeID = NEW.itemTypeID))
                    BEGIN SELECT RAISE(ABORT, 'stale itemCreators creatorTypeID invalid for new itemTypeID'); END;
                    "
                ).unwrap();

                conn.execute("INSERT INTO libraries (libraryID, type, clientVersion) VALUES (1, 'user', 100)", []).unwrap();
                conn.execute("INSERT INTO charsets (charsetID, charset) VALUES (1, 'utf-8')", []).unwrap();
                conn.execute("INSERT INTO settings (setting, key, value) VALUES ('account', 'userID', '12345')", []).unwrap();

                let schema: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
                let mut field_ids: HashMap<String, i64> = HashMap::new();
                let mut ct_ids: HashMap<String, i64> = HashMap::new();

                let ensure_ct = |conn: &Connection, ct_ids: &mut HashMap<String, i64>, name: &str| -> i64 {
                    if let Some(&id) = ct_ids.get(name) {
                        return id;
                    }
                    let id = (ct_ids.len() + 1) as i64;
                    ct_ids.insert(name.to_owned(), id);
                    conn.execute("INSERT INTO creatorTypes (creatorTypeID, creatorType) VALUES (?, ?)", (id, name)).unwrap();
                    id
                };
                let ensure_field = |conn: &Connection, field_ids: &mut HashMap<String, i64>, name: &str| -> i64 {
                    if let Some(&id) = field_ids.get(name) {
                        return id;
                    }
                    let id = (field_ids.len() + 1) as i64;
                    field_ids.insert(name.to_owned(), id);
                    conn.execute("INSERT INTO fieldsCombined (fieldID, fieldName) VALUES (?, ?)", (id, name)).unwrap();
                    id
                };

                ensure_ct(&conn, &mut ct_ids, "author");
                for (idx, t) in schema["itemTypes"].as_array().unwrap().iter().enumerate() {
                    let tid = (idx + 1) as i64;
                    let tname = t["itemType"].as_str().unwrap();
                    conn.execute("INSERT INTO itemTypesCombined (itemTypeID, typeName) VALUES (?, ?)", (tid, tname)).unwrap();
                    for (fidx, f) in t["fields"].as_array().unwrap().iter().enumerate() {
                        let fname = f["field"].as_str().unwrap();
                        let fid = ensure_field(&conn, &mut field_ids, fname);
                        conn.execute(
                            "INSERT INTO itemTypeFieldsCombined (itemTypeID, fieldID, orderIndex) VALUES (?, ?, ?)",
                            (tid, fid, fidx as i64),
                        ).unwrap();
                        if let Some(bf) = f.get("baseField").and_then(Value::as_str) {
                            let bfid = ensure_field(&conn, &mut field_ids, bf);
                            conn.execute(
                                "INSERT INTO baseFieldMappingsCombined (itemTypeID, baseFieldID, fieldID) VALUES (?, ?, ?)",
                                (tid, bfid, fid),
                            ).unwrap();
                        }
                    }
                    for c in t["creatorTypes"].as_array().unwrap() {
                        let cname = c["creatorType"].as_str().unwrap();
                        let ctid = ensure_ct(&conn, &mut ct_ids, cname);
                        let primary = i64::from(c.get("primary").and_then(Value::as_bool).unwrap_or(false));
                        conn.execute(
                            "INSERT INTO itemTypeCreatorTypes (itemTypeID, creatorTypeID, primaryField) VALUES (?, ?, ?)",
                            (tid, ctid, primary),
                        ).unwrap();
                    }
                }
                conn.execute_batch("COMMIT; PRAGMA journal_mode = DELETE;").unwrap();
            }
            let bytes = std::fs::read(&tmp).unwrap();
            let _ = std::fs::remove_file(&tmp);
            bytes
        })
    }

    fn create_minimal_zotero_dir() -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-zotero-rs-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("storage")).unwrap();
        std::fs::write(dir.join("zotero.sqlite"), minimal_zotero_db_template()).unwrap();
        dir
    }

    fn obj(v: Value) -> ZoteroJson {
        v.as_object().unwrap().clone()
    }

    fn opts(dir: &Path) -> ZoteroDbOptions {
        ZoteroDbOptions {
            data_dir: Some(dir.to_string_lossy().into_owned()),
            is_running: Some(no_running),
            keep_backups: Some(2),
            base_attachment_path: Some(None),
            ..Default::default()
        }
    }

    /// Zotero's copy of what zotero.org has shows which changes were made in Zotero.
    #[test]
    fn an_unsent_item_comes_with_its_last_synced_version() {
        let dir = create_minimal_zotero_dir();
        let write = ZoteroWrite {
            entity_type: EntityType::Item,
            op: WriteOp::Upsert,
            key: "ITEM0001".into(),
            data: Some(obj(json!({ "itemType": "journalArticle", "title": "New" }))),
            file: None,
            baseline: None,
        };
        ZoteroDbWriter::new(opts(&dir)).apply(&[write]).unwrap();
        let conn = Connection::open(dir.join("zotero.sqlite")).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE IF NOT EXISTS syncCache (libraryID INT NOT NULL, key TEXT NOT NULL, syncObjectTypeID INT NOT NULL,
                 version INT NOT NULL, data TEXT, PRIMARY KEY (libraryID, key, syncObjectTypeID, version));
               INSERT INTO syncCache SELECT libraryID, key, 3, 4, '{"data":{"title":"Older"}}' FROM items;
               INSERT INTO syncCache SELECT libraryID, key, 3, 5, '{"key":"ITEM0001","data":{"title":"Old"}}' FROM items;"#,
        )
        .unwrap();
        let cached = |version: i64, synced: i64| {
            conn.execute("UPDATE items SET version = ?1, synced = ?2", [version, synced]).unwrap();
            let changes = ZoteroDbReader::new(opts(&dir)).changes_since(None).unwrap();
            changes.upserts[0].cached.as_ref().map(|c| c["title"].clone())
        };
        assert_eq!(cached(5, 0), Some(json!("Old")));
        assert_eq!(cached(6, 0), None, "no copy of that version");
        assert_eq!(cached(5, 1), None, "nothing to tell apart");
    }

    #[test]
    fn writer_reader_roundtrip_items_collections_notes_attachments_annotations_erase() {
        let dir = create_minimal_zotero_dir();
        let writer = ZoteroDbWriter::new(opts(&dir));
        let reader = ZoteroDbReader::new(opts(&dir));
        assert!(writer.can_write().unwrap());

        let pdf_src = dir.join("src.pdf");
        std::fs::write(&pdf_src, b"%PDF-1.4\n%%EOF\n").unwrap();

        let out = writer
            .apply(&[
                ZoteroWrite {
                    entity_type: EntityType::Collection,
                    op: WriteOp::Upsert,
                    key: "COLLA001".into(),
                    data: Some(obj(json!({ "name": "Parent", "parentCollection": false }))),
                    file: None,
                    baseline: None,
                },
                ZoteroWrite {
                    entity_type: EntityType::Collection,
                    op: WriteOp::Upsert,
                    key: "COLLB001".into(),
                    data: Some(obj(json!({ "name": "Child", "parentCollection": "COLLA001" }))),
                    file: None,
                    baseline: None,
                },
                ZoteroWrite {
                    entity_type: EntityType::Item,
                    op: WriteOp::Upsert,
                    key: "ART00001".into(),
                    data: Some(obj(json!({
                        "itemType": "journalArticle",
                        "title": "ZN test article",
                        "date": "2024-04-16",
                        "publicationTitle": "Journal of Tests",
                        "creators": [
                            { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                            { "creatorType": "editor", "name": "Editorial Group" }
                        ],
                        "tags": [{ "tag": "zn-alpha" }, { "tag": "zn-auto", "type": 1 }],
                        "collections": ["COLLA001", "COLLB001"],
                        "inPublications": true,
                        "relations": {}
                    }))),
                    file: None,
                    baseline: None,
                },
                ZoteroWrite {
                    entity_type: EntityType::Item,
                    op: WriteOp::Upsert,
                    key: "NOTE0001".into(),
                    data: Some(obj(json!({
                        "itemType": "note",
                        "parentItem": "ART00001",
                        "note": "<p>Hello &amp; welcome</p>",
                        "tags": [{ "tag": "zn-note" }]
                    }))),
                    file: None,
                    baseline: None,
                },
                ZoteroWrite {
                    entity_type: EntityType::Item,
                    op: WriteOp::Upsert,
                    key: "ATT00001".into(),
                    data: Some(obj(json!({
                        "itemType": "attachment",
                        "parentItem": "ART00001",
                        "linkMode": "imported_file",
                        "title": "src.pdf",
                        "contentType": "application/pdf",
                        "tags": []
                    }))),
                    file: Some(ZoteroWriteFile {
                        path: pdf_src.to_string_lossy().into_owned(),
                        filename: "src.pdf".into(),
                        content_type: "application/pdf".into(),
                    }),
                    baseline: None,
                },
                ZoteroWrite {
                    entity_type: EntityType::Annotation,
                    op: WriteOp::Upsert,
                    key: "ANN00001".into(),
                    data: Some(obj(json!({
                        "parentItem": "ATT00001",
                        "type": "highlight",
                        "color": "#ff6666",
                        "sortIndex": "00000|000010|00020",
                        "position": { "pageIndex": 0, "rects": [[1, 2, 3, 4.5]] },
                        "text": "highlighted text",
                        "comment": "a comment",
                        "pageLabel": "7",
                        "tags": [{ "name": "zn-ann" }]
                    }))),
                    file: None,
                    baseline: None,
                },
            ])
            .unwrap();

        assert!(out.results.iter().all(|r| r.ok));
        assert!(Path::new(&out.backup_path).exists());
        assert!(dir.join("storage").join("ATT00001").join("src.pdf").exists());

        // Re-applying identical article is a no-op
        let noop = writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Item,
                op: WriteOp::Upsert,
                key: "ART00001".into(),
                data: Some(obj(json!({
                    "itemType": "journalArticle",
                    "title": "ZN test article",
                    "date": "2024-04-16",
                    "publicationTitle": "Journal of Tests",
                    "creators": [
                        { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                        { "creatorType": "editor", "name": "Editorial Group" }
                    ],
                    "tags": [{ "tag": "zn-alpha" }, { "tag": "zn-auto", "type": 1 }],
                    "collections": ["COLLA001", "COLLB001"],
                    "inPublications": true,
                    "relations": {}
                }))),
                file: None,
                baseline: None,
            }])
            .unwrap();
        assert_eq!(noop.results[0].changed, Some(false));

        let ch = reader.changes_since(None).unwrap();
        let art = ch.upserts.iter().find(|u| u.key == "ART00001").unwrap();
        assert_eq!(art.data["title"], "ZN test article");
        assert_eq!(art.data["inPublications"], true);
        let ann = ch.upserts.iter().find(|u| u.key == "ANN00001").unwrap();
        assert_eq!(ann.data["parentItem"], "ATT00001");
        assert_eq!(ann.data["type"], "highlight");

        // Erase article cascades to note, attachment (and storage dir), annotation, and logs deletes
        let known = KnownKeys {
            item: ["ART00001", "NOTE0001", "ATT00001"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            collection: ["COLLA001", "COLLB001"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            annotation: ["ANN00001"].into_iter().map(str::to_owned).collect(),
        ..Default::default()
    };
        writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Item,
                op: WriteOp::Erase,
                key: "ART00001".into(),
                data: None,
                file: None,
                baseline: None,
            }])
            .unwrap();
        assert!(!dir.join("storage").join("ATT00001").exists());
        let missing = reader
            .changes_since_with_known(None, Some(&known))
            .unwrap()
            .missing
            .expect("Zotero is closed, so its database was read directly");
        assert!(missing.iter().any(|d| d.entity_type == EntityType::Annotation && d.key == "ANN00001"));
        assert!(missing.iter().any(|d| d.entity_type == EntityType::Item && d.key == "ART00001"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_in_an_unknown_format_is_not_written() {
        let write = [ZoteroWrite {
            entity_type: EntityType::Collection,
            op: WriteOp::Upsert,
            key: "COLLA001".into(),
            data: Some(obj(json!({ "name": "New", "parentCollection": false }))),
            file: None,
            baseline: None,
        }];
        for (change, says) in [
            ("UPDATE version SET version = 10 WHERE schema = 'compatibility'", "newer format (10)"),
            ("DELETE FROM version WHERE schema = 'compatibility'", "cannot tell"),
            ("DROP TABLE version", "cannot tell"),
        ] {
            let dir = create_minimal_zotero_dir();
            let file = dir.join("zotero.sqlite");
            Connection::open(&file).unwrap().execute_batch(change).unwrap();
            let before = std::fs::read(&file).unwrap();
            let refused = ZoteroDbWriter::new(opts(&dir)).apply(&write).unwrap_err().to_string();
            assert!(refused.contains(says), "{change}: {refused}");
            assert_eq!(std::fs::read(&file).unwrap(), before, "{change}");
            assert!(!dir.join("zotero-next-backups").exists(), "no copy for a write that cannot happen");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn itemtype_change_remaps_base_fields_and_creators_with_triggers() {
        let dir = create_minimal_zotero_dir();
        let writer = ZoteroDbWriter::new(opts(&dir));
        let key = "PUX4PUM5";

        writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Item,
                op: WriteOp::Upsert,
                key: key.into(),
                data: Some(obj(json!({
                    "itemType": "blogPost",
                    "title": "Triggers",
                    "blogTitle": "Eng Blog",
                    "ISSN": "1234-5678",
                    "creators": [
                        { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                        { "creatorType": "commenter", "firstName": "Grace", "lastName": "Hopper" }
                    ]
                }))),
                file: None,
                baseline: None,
            }])
            .unwrap();

        let res = writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Item,
                op: WriteOp::Upsert,
                key: key.into(),
                data: Some(obj(json!({
                    "itemType": "webpage",
                    "title": "Triggers",
                    "blogTitle": "Eng Blog",
                    "creators": [
                        { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                        { "creatorType": "commenter", "firstName": "Grace", "lastName": "Hopper" }
                    ]
                }))),
                file: None,
                baseline: None,
            }])
            .unwrap();
        assert!(res.results[0].ok);
        assert_eq!(res.results[0].changed, Some(true));

        let reader = ZoteroDbReader::new(opts(&dir));
        let ch = reader.changes_since(None).unwrap();
        let item = ch.upserts.iter().find(|u| u.key == key).unwrap();
        assert_eq!(item.data["itemType"], "webpage");
        assert_eq!(item.data["websiteTitle"], "Eng Blog");
        assert!(item.data.get("blogTitle").is_none());
        assert_eq!(item.data["creators"][1]["creatorType"], "author");

        // Structural change rejected softly
        let bad = writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Item,
                op: WriteOp::Upsert,
                key: key.into(),
                data: Some(obj(json!({ "itemType": "note", "note": "<p>no</p>" }))),
                file: None,
                baseline: None,
            }])
            .unwrap();
        assert!(!bad.results[0].ok);
        assert_eq!(
            bad.results[0].error.as_deref(),
            Some("changing itemType (webpage -> note) is not supported")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cannot_be_put_in_place_fails_its_write() {
        let dir = create_minimal_zotero_dir();
        let writer = ZoteroDbWriter::new(opts(&dir));
        let source = dir.join("incoming.pdf");
        std::fs::write(&source, b"%PDF").unwrap();
        // a folder sits where the attachment file has to go
        let slot = dir.join("storage").join("ATT00001");
        std::fs::create_dir_all(slot.join("paper.pdf")).unwrap();

        let out = writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Item,
                op: WriteOp::Upsert,
                key: "ATT00001".into(),
                data: Some(obj(json!({ "itemType": "attachment", "linkMode": "imported_file" }))),
                file: Some(ZoteroWriteFile {
                    path: source.to_string_lossy().into_owned(),
                    filename: "paper.pdf".into(),
                    content_type: "application/pdf".into(),
                }),
                baseline: None,
            }])
            .unwrap();
        assert!(!out.results[0].ok, "{:?}", out.results[0]);
        assert!(!slot.join("paper.pdf.zn-stage").exists());
        let written = ZoteroDbReader::new(opts(&dir)).changes_since(None).unwrap();
        assert!(written.upserts.iter().all(|u| u.key != "ATT00001"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backups_keep_the_first_of_each_recent_day() {
        let dir = create_minimal_zotero_dir();
        let backups = dir.join("zotero-next-backups");
        std::fs::create_dir_all(&backups).unwrap();
        let name = |day: u32, hour: u32| format!("zotero-2020-01-0{day}T{hour:02}-00-00-000Z.sqlite");
        for day in 1..=8 {
            std::fs::write(backups.join(name(day, 0)), b"").unwrap();
        }
        std::fs::write(backups.join(name(8, 1)), b"").unwrap();

        let out = ZoteroDbWriter::new(opts(&dir)) // keep_backups: Some(2)
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Collection,
                op: WriteOp::Upsert,
                key: "BACKUP01".into(),
                data: Some(obj(json!({ "name": "c" }))),
                file: None,
                baseline: None,
            }])
            .unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&backups)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let new = Path::new(&out.backup_path).file_name().unwrap().to_string_lossy().into_owned();
        // the last five days with a backup (01-05..01-08 and today), plus the two newest
        assert_eq!(left, [name(5, 0), name(6, 0), name(7, 0), name(8, 0), name(8, 1), new]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn running_zotero_or_lock_blocks_writes_and_reader_uses_snapshot() {
        let dir = create_minimal_zotero_dir();
        let writer = ZoteroDbWriter::new(opts(&dir));
        writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Collection,
                op: WriteOp::Upsert,
                key: "SNAPCOLL".into(),
                data: Some(obj(json!({ "name": "Visible" }))),
                file: None,
                baseline: None,
            }])
            .unwrap();

        let running_writer = ZoteroDbWriter::new(ZoteroDbOptions {
            data_dir: Some(dir.to_string_lossy().into_owned()),
            is_running: Some(yes_running),
            ..Default::default()
        });
        assert!(!running_writer.can_write().unwrap());
        let err = running_writer
            .apply(&[ZoteroWrite {
                entity_type: EntityType::Collection,
                op: WriteOp::Upsert,
                key: "X1".into(),
                data: Some(obj(json!({ "name": "Nope" }))),
                file: None,
                baseline: None,
            }])
            .unwrap_err();
        assert!(is_zotero_locked_error(&err));

        // Exclusive lock held on zotero.sqlite -> writer returns locked, reader falls back to snapshot
        let other = Connection::open_with_flags(
            dir.join("zotero.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(!writer.can_write().unwrap());

        let snap_reader = ZoteroDbReader::new(opts(&dir));
        let ch = snap_reader.changes_since(None).unwrap();
        assert!(ch.upserts.iter().any(|u| u.key == "SNAPCOLL"));

        other.execute_batch("ROLLBACK").unwrap();
        drop(other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    include!("writer_parity_tests.rs");
}
