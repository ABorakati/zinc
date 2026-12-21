//! Zotero 7/10 SQLite library importer (`core/src/import/zotero.ts` & `zotero-db/mapping.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};
use zn_search::extract::html::strip_html;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{
    find_base_attachment_path, now_iso_utc, path_dirname, resolve_path_native,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::import::resolve_files::{NativeFileResolver, default_search_roots};
use crate::import::resolve_files::{
    FileIndex, FileSpec, resolve_attachment_file_with, zotero_raw_path_filename,
};
use zn_db::migrations::SCHEMA_SQL;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::types::Creator;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::{DirInput, zotero_profiles_dir};
use zn_base::util::platform_dirs::join_path;
use zn_base::util::venue::venue_of;

pub const LINK_MODES: [&str; 4] = [
    "imported_file",
    "imported_url",
    "linked_file",
    "linked_url",
];

pub fn annotation_type_name(id: i64) -> String {
    match id {
        1 => "highlight".to_owned(),
        2 => "note".to_owned(),
        3 => "image".to_owned(),
        4 => "ink".to_owned(),
        5 => "underline".to_owned(),
        6 => "text".to_owned(),
        other => format!("type{other}"),
    }
}

pub fn to_iso(s: Option<&str>) -> String {
    match s.filter(|x| !x.is_empty()) {
        Some(v) => format!("{}Z", v.replace(' ', "T")),
        None => "1970-01-01T00:00:00Z".to_owned(),
    }
}

pub fn date_for_api(v: &str) -> String {
    let b = v.as_bytes();
    if b.len() >= 11
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b' '
    {
        v[11..].to_owned()
    } else {
        v.to_owned()
    }
}

pub fn parse_year(raw: Option<&str>) -> Option<i64> {
    let raw = raw.filter(|s| !s.is_empty())?;
    let b = raw.as_bytes();
    if b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && &raw[0..4] != "0000"
    {
        return raw[0..4].parse().ok();
    }
    let api = date_for_api(raw);
    let ab = api.as_bytes();
    let mut i = 0;
    while i < ab.len() {
        if ab[i].is_ascii_digit() && (i == 0 || !ab[i - 1].is_ascii_digit()) {
            let mut d = 0;
            while i + d < ab.len() && ab[i + d].is_ascii_digit() {
                d += 1;
            }
            if d == 4 {
                return api[i..i + 4].parse().ok();
            }
            i += d;
        } else {
            i += 1;
        }
    }
    None
}

pub fn creators_summary(creators: &[Creator]) -> String {
    let authors: Vec<&Creator> = creators
        .iter()
        .filter(|c| c.creator_type == "author")
        .collect();
    let pool: Vec<&Creator> = if authors.is_empty() {
        creators.iter().take(1).collect()
    } else {
        authors
    };
    let names: Vec<&str> = pool
        .into_iter()
        .filter_map(|c| {
            c.last_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| c.name.as_deref().filter(|s| !s.is_empty()))
        })
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].to_owned(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagColor {
    pub name: String,
    pub color: String,
    pub position: usize,
}

pub fn read_zotero_tag_colors(
    src: &dyn SqlBackend,
    library_id: Option<i64>,
) -> Vec<TagColor> {
    let lib = match library_id {
        Some(id) => id,
        None => src
            .query_rows(
                "SELECT libraryID FROM libraries WHERE type = 'user' ORDER BY libraryID LIMIT 1",
                &[],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("libraryID")))
            .unwrap_or(1),
    };
    let Ok(rows) = src.query_rows(
        "SELECT value FROM syncedSettings WHERE setting = 'tagColors' AND libraryID = ?",
        &[SqlValue::Integer(lib)],
    ) else {
        return Vec::new();
    };
    let Some(val_str) = rows.first().and_then(|r| r.get_str("value")) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(val_str) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for e in arr {
        let Some(obj) = e.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(color) = obj.get("color").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(name.to_owned()) {
            continue;
        }
        out.push(TagColor {
            name: name.to_owned(),
            color: color.to_owned(),
            position: out.len(),
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    pub zotero_dir: String,
    pub target_db_path: String,
    pub replace: bool,
    pub base_attachment_path: Option<String>,
    /// `None` = default search roots, `Some(vec)` = explicit roots (empty = disabled).
    pub search_roots: Option<Vec<String>>,
    pub disable_fallback_search: bool,
    pub fuzzy_match: Option<bool>,
    pub profiles_dir: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCounts {
    pub items: usize,
    pub items_by_type: BTreeMap<String, usize>,
    pub trashed: usize,
    pub collections: usize,
    pub collection_items: usize,
    pub item_tags: usize,
    pub attachments: usize,
    pub annotations: usize,
    pub fulltext: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingFileCounts {
    pub imported: usize,
    pub linked_file: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupLibraryCount {
    #[serde(rename = "libraryID")]
    pub library_id: i64,
    pub items: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub snapshot_method: String,
    #[serde(rename = "libraryID")]
    pub library_id: i64,
    pub base_attachment_path: Option<String>,
    pub counts: ImportCounts,
    pub missing_files: MissingFileCounts,
    pub recovered_files: BTreeMap<String, usize>,
    pub attachments_by_link_mode: BTreeMap<String, usize>,
    pub skipped: BTreeMap<String, usize>,
    pub group_libraries: Vec<GroupLibraryCount>,
    pub duration_ms: u64,
}

fn sql_val_string(v: &SqlValue) -> String {
    match v {
        SqlValue::Null => String::new(),
        SqlValue::Integer(i) => i.to_string(),
        SqlValue::Real(f) => f.to_string(),
        SqlValue::Text(s) => s.clone(),
        SqlValue::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

struct AttachmentInput<'a> {
    link_mode: i64,
    content_type: Option<&'a str>,
    charset: &'a str,
    raw_path: Option<&'a str>,
    storage_hash: Option<&'a str>,
    storage_mod_time: Option<i64>,
    filename: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn build_item_data(
    key: &str,
    version: i64,
    item_type: &str,
    parent_key: Option<&str>,
    fields: &BTreeMap<String, String>,
    creators: &[Creator],
    tags: &[(String, i64)],
    collections: &[String],
    relations: &BTreeMap<String, Vec<String>>,
    date_added: &str,
    date_modified: &str,
    note_text: &str,
    in_publications: bool,
    attachment: Option<AttachmentInput<'_>>,
) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("key".to_owned(), Value::String(key.to_owned()));
    data.insert("version".to_owned(), Value::from(version));
    data.insert("itemType".to_owned(), Value::String(item_type.to_owned()));
    if let Some(pk) = parent_key {
        data.insert("parentItem".to_owned(), Value::String(pk.to_owned()));
    }

    if let Some(a) = attachment {
        let link_mode = LINK_MODES
            .get(a.link_mode as usize)
            .copied()
            .unwrap_or("imported_file");
        data.insert("linkMode".to_owned(), Value::String(link_mode.to_owned()));
        if let Some(t) = fields.get("title") {
            data.insert("title".to_owned(), Value::String(t.clone()));
        }
        if let Some(ad) = fields.get("accessDate").filter(|s| !s.is_empty()) {
            data.insert("accessDate".to_owned(), Value::String(ad.clone()));
        }
        if let Some(u) = fields.get("url").filter(|s| !s.is_empty()) {
            data.insert("url".to_owned(), Value::String(u.clone()));
        }
        if let Some(n) = fields.get("note").filter(|s| !s.is_empty()) {
            data.insert("note".to_owned(), Value::String(n.clone()));
        }
        data.insert(
            "contentType".to_owned(),
            Value::String(a.content_type.unwrap_or("").to_owned()),
        );
        data.insert("charset".to_owned(), Value::String(a.charset.to_owned()));
        let derived_fn = if link_mode == "linked_url" {
            None
        } else {
            a.filename
                .map(str::to_owned)
                .or_else(|| zotero_raw_path_filename(a.raw_path))
        };
        if let Some(fname) = derived_fn.filter(|s| !s.is_empty()) {
            data.insert("filename".to_owned(), Value::String(fname));
        }
        if let Some(md5) = a.storage_hash.filter(|s| !s.is_empty()) {
            data.insert("md5".to_owned(), Value::String(md5.to_owned()));
        }
        if let Some(mt) = a.storage_mod_time.filter(|&m| m != 0) {
            data.insert("mtime".to_owned(), Value::from(mt));
        }
        if link_mode == "linked_file"
            && let Some(p) = a.raw_path.filter(|s| !s.is_empty())
        {
            data.insert("path".to_owned(), Value::String(p.to_owned()));
        }
        if let Some(ex) = fields.get("extra").filter(|s| !s.is_empty()) {
            data.insert("extra".to_owned(), Value::String(ex.clone()));
        }
    } else if item_type == "note" {
        data.insert("note".to_owned(), Value::String(note_text.to_owned()));
    } else {
        for (k, v) in fields {
            let val = if k == "date" {
                date_for_api(v)
            } else {
                v.clone()
            };
            data.insert(k.clone(), Value::String(val));
        }
        let cvals: Vec<Value> = creators
            .iter()
            .filter_map(|c| serde_json::to_value(c).ok())
            .collect();
        data.insert("creators".to_owned(), Value::Array(cvals));
    }

    let tvals: Vec<Value> = tags
        .iter()
        .map(|(tag, ty)| {
            let mut m = Map::new();
            m.insert("tag".to_owned(), Value::String(tag.clone()));
            if *ty != 0 {
                m.insert("type".to_owned(), Value::from(*ty));
            }
            Value::Object(m)
        })
        .collect();
    data.insert("tags".to_owned(), Value::Array(tvals));

    if parent_key.is_none() {
        let mut sorted = collections.to_vec();
        sorted.sort();
        data.insert(
            "collections".to_owned(),
            Value::Array(sorted.into_iter().map(Value::String).collect()),
        );
    }
    if in_publications {
        data.insert("inPublications".to_owned(), Value::Bool(true));
    }

    let mut rel_map = Map::new();
    for (pred, objs) in relations {
        if objs.len() == 1 {
            rel_map.insert(pred.clone(), Value::String(objs[0].clone()));
        } else if objs.len() > 1 {
            rel_map.insert(
                pred.clone(),
                Value::Array(objs.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    data.insert("relations".to_owned(), Value::Object(rel_map));
    data.insert("dateAdded".to_owned(), Value::String(date_added.to_owned()));
    data.insert(
        "dateModified".to_owned(),
        Value::String(date_modified.to_owned()),
    );
    data
}

pub fn rebuild_search_index(db: &dyn SqlBackend) -> CoreResult<()> {
    let has_quick = !db
        .query_rows(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_search'",
            &[],
        )?
        .is_empty();
    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows("SELECT item_key, tag FROM item_tags", &[])? {
        if let (Some(k), Some(t)) = (r.get_str("item_key"), r.get_str("tag")) {
            tags_by_item.entry(k.to_owned()).or_default().push(t.to_owned());
        }
    }
    let mut notes_by_parent: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows(
        "SELECT parent_key, data FROM items WHERE parent_key IS NOT NULL AND item_type = 'note' AND deleted = 0",
        &[],
    )? {
        if let Some(pk) = r.get_str("parent_key") {
            let nd: Value = r
                .get_str("data")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            let txt = match nd.get("note") {
                Some(Value::String(s)) => strip_html(s),
                _ => String::new(),
            };
            if !txt.is_empty() {
                notes_by_parent.entry(pk.to_owned()).or_default().push(txt);
            }
        }
    }
    let mut ft_by_parent: HashMap<String, String> = HashMap::new();
    for r in db.query_rows(
        "SELECT a.parent_key, group_concat(f.content, ' ') AS t
         FROM items a JOIN fulltext f ON f.attachment_key = a.key
         WHERE a.parent_key IS NOT NULL AND a.deleted = 0
         GROUP BY a.parent_key",
        &[],
    )? {
        if let (Some(pk), Some(t)) = (r.get_str("parent_key"), r.get_str("t")) {
            ft_by_parent.insert(pk.to_owned(), t.to_owned());
        }
    }

    let rows = db.query_rows(
        "SELECT rowid, key, title, publication, data FROM items
         WHERE parent_key IS NULL AND item_type NOT IN ('attachment', 'note', 'annotation')",
        &[],
    )?;

    db.execute_batch("BEGIN")?;
    let res: CoreResult<()> = (|| {
        if has_quick {
            zn_db::migrations::rebuild_quick_index(db)?;
        }
        db.execute("DELETE FROM search", &[])?;
        for r in rows {
            let rowid = r.get_i64("rowid").unwrap_or(0);
            let key = r.get_str("key").unwrap_or("");
            let title = r.get_str("title").unwrap_or("");
            let publication = r.get_str("publication").unwrap_or("");
            let data: Value = r
                .get_str("data")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            let s_val = |v: Option<&Value>| -> String {
                match v {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => String::new(),
                }
            };
            let creators = data
                .get("creators")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let obj = c.as_object()?;
                            let name = s_val(obj.get("name"));
                            if !name.is_empty() {
                                return Some(name);
                            }
                            let fnm = s_val(obj.get("firstName"));
                            let lnm = s_val(obj.get("lastName"));
                            let combined = [fnm, lnm]
                                .into_iter()
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join(" ");
                            if combined.is_empty() {
                                None
                            } else {
                                Some(combined)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();

            let tags = tags_by_item
                .get(key)
                .map(|v| v.join(" "))
                .unwrap_or_default();
            let notes = notes_by_parent
                .get(key)
                .map(|v| v.join(" "))
                .unwrap_or_default();
            let fulltext = ft_by_parent.get(key).cloned().unwrap_or_default();
            let abstract_note = s_val(data.get("abstractNote"));

            db.execute(
                "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext) VALUES(?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    SqlValue::Integer(rowid),
                    SqlValue::Text(title.to_owned()),
                    SqlValue::Text(creators),
                    SqlValue::Text(abstract_note),
                    SqlValue::Text(publication.to_owned()),
                    SqlValue::Text(tags),
                    SqlValue::Text(notes),
                    SqlValue::Text(fulltext),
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

struct SrcItem {
    item_id: i64,
    item_type: String,
    key: String,
    date_added: String,
    date_modified: String,
    version: i64,
}

struct SrcNote {
    parent_item_id: Option<i64>,
    note: String,
    title: String,
}

struct SrcAttachment {
    parent_item_id: Option<i64>,
    link_mode: i64,
    content_type: Option<String>,
    charset_id: Option<i64>,
    path: Option<String>,
    storage_mod_time: Option<i64>,
    storage_hash: Option<String>,
}

/// Portable Zotero SQLite import core operating over `SqlBackend` + callbacks.
#[allow(clippy::too_many_arguments)]
pub fn import_zotero_backends(
    src: &dyn SqlBackend,
    out: &dyn SqlBackend,
    storage_dir: &str,
    base_attach: Option<&str>,
    snapshot_method: &str,
    fuzzy: bool,
    storage_dirs: &HashSet<String>,
    resolve_file: &mut dyn FnMut(&FileSpec, Option<&str>) -> Option<(String, &'static str)>,
    read_ft_cache: &dyn Fn(&str) -> CoreResult<Option<String>>,
    now_iso: &str,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<ImportReport> {
    let progress = |p: ImportProgress| {
        if let Some(cb) = on_progress {
            cb(&p);
        }
    };

    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut skip = |reason: &str| {
        *skipped.entry(reason.to_owned()).or_insert(0) += 1;
    };

    let lib_rows = src.query_rows(
        "SELECT libraryID FROM libraries WHERE type = 'user' ORDER BY libraryID LIMIT 1",
        &[],
    )?;
    let Some(library_id) = lib_rows.first().and_then(|r| r.get_i64("libraryID")) else {
        return Err(CoreError::InvalidInput(
            "no user library in zotero.sqlite".to_owned(),
        ));
    };

    let mut group_libraries = Vec::new();
    for g in src.query_rows("SELECT libraryID FROM libraries WHERE type = 'group'", &[])? {
        if let Some(gid) = g.get_i64("libraryID") {
            let cnt = src
                .query_rows(
                    "SELECT COUNT(*) AS c FROM items WHERE libraryID = ?",
                    &[SqlValue::Integer(gid)],
                )?
                .first()
                .and_then(|r| r.get_i64("c"))
                .unwrap_or(0);
            group_libraries.push(GroupLibraryCount {
                library_id: gid,
                items: cnt,
            });
        }
    }

    let mut type_name = HashMap::new();
    for r in src.query_rows(
        "SELECT itemTypeID, typeName FROM itemTypesCombined",
        &[],
    )? {
        if let (Some(id), Some(name)) = (r.get_i64("itemTypeID"), r.get_str("typeName")) {
            type_name.insert(id, name.to_owned());
        }
    }
    let mut field_name = HashMap::new();
    for r in src.query_rows("SELECT fieldID, fieldName FROM fieldsCombined", &[])? {
        if let (Some(id), Some(name)) = (r.get_i64("fieldID"), r.get_str("fieldName")) {
            field_name.insert(id, name.to_owned());
        }
    }
    let mut creator_type_name = HashMap::new();
    for r in src.query_rows("SELECT creatorTypeID, creatorType FROM creatorTypes", &[])? {
        if let (Some(id), Some(name)) = (r.get_i64("creatorTypeID"), r.get_str("creatorType")) {
            creator_type_name.insert(id, name.to_owned());
        }
    }
    let mut charsets = HashMap::new();
    if let Ok(rows) = src.query_rows("SELECT charsetID, charset FROM charsets", &[]) {
        for r in rows {
            if let (Some(id), Some(name)) = (r.get_i64("charsetID"), r.get_str("charset")) {
                charsets.insert(id, name.to_owned());
            }
        }
    }

    progress(ImportProgress {
        phase: "read".to_owned(),
        done: None,
        total: None,
        message: Some("reading items".to_owned()),
    });

    let mut trashed = HashSet::new();
    for r in src.query_rows("SELECT itemID FROM deletedItems", &[])? {
        if let Some(id) = r.get_i64("itemID") {
            trashed.insert(id);
        }
    }

    let mut items: Vec<SrcItem> = Vec::new();
    let mut item_ids: HashSet<i64> = HashSet::new();
    let mut key_of: HashMap<i64, String> = HashMap::new();
    let mut annotation_rows: HashMap<i64, SrcItem> = HashMap::new();

    for r in src.query_rows(
        "SELECT itemID, itemTypeID, dateAdded, dateModified, key, version FROM items WHERE libraryID = ?",
        &[SqlValue::Integer(library_id)],
    )? {
        let item_id = r.get_i64("itemID").unwrap_or(0);
        let type_id = r.get_i64("itemTypeID").unwrap_or(0);
        let itype = type_name
            .get(&type_id)
            .cloned()
            .unwrap_or_else(|| format!("type{type_id}"));
        let key = r.get_str("key").unwrap_or("").to_owned();
        let it = SrcItem {
            item_id,
            item_type: itype.clone(),
            key: key.clone(),
            date_added: to_iso(r.get_str("dateAdded")),
            date_modified: to_iso(r.get_str("dateModified")),
            version: r.get_i64("version").unwrap_or(0),
        };
        if itype == "annotation" {
            annotation_rows.insert(item_id, it);
            continue;
        }
        if itype == "feed" || itype == "feedItem" {
            skip("feed item");
            continue;
        }
        item_ids.insert(item_id);
        key_of.insert(item_id, key);
        items.push(it);
    }

    let mut fields: HashMap<i64, BTreeMap<String, String>> = HashMap::new();
    for r in src.query_rows(
        "SELECT d.itemID, d.fieldID, v.value FROM itemData d JOIN itemDataValues v ON v.valueID = d.valueID",
        &[],
    )? {
        let item_id = r.get_i64("itemID").unwrap_or(0);
        if !item_ids.contains(&item_id) {
            continue;
        }
        let field_id = r.get_i64("fieldID").unwrap_or(0);
        let Some(fname) = field_name.get(&field_id) else {
            continue;
        };
        let Some(val) = r.get("value") else {
            continue;
        };
        if matches!(val, SqlValue::Null) {
            continue;
        }
        let s = sql_val_string(val);
        if s.is_empty() {
            continue;
        }
        fields
            .entry(item_id)
            .or_default()
            .insert(fname.clone(), s);
    }

    let mut creators: HashMap<i64, Vec<Creator>> = HashMap::new();
    for r in src.query_rows(
        "SELECT ic.itemID, ic.creatorTypeID, c.firstName, c.lastName, c.fieldMode
         FROM itemCreators ic JOIN creators c ON c.creatorID = ic.creatorID
         ORDER BY ic.itemID, ic.orderIndex",
        &[],
    )? {
        let item_id = r.get_i64("itemID").unwrap_or(0);
        if !item_ids.contains(&item_id) {
            continue;
        }
        let ctype_id = r.get_i64("creatorTypeID").unwrap_or(0);
        let creator_type = creator_type_name
            .get(&ctype_id)
            .cloned()
            .unwrap_or_else(|| "author".to_owned());
        let field_mode = r.get_i64("fieldMode").unwrap_or(0);
        let c = if field_mode == 1 {
            Creator {
                creator_type,
                first_name: None,
                last_name: None,
                name: Some(r.get_str("lastName").unwrap_or("").to_owned()),
            }
        } else {
            Creator {
                creator_type,
                first_name: Some(r.get_str("firstName").unwrap_or("").to_owned()),
                last_name: Some(r.get_str("lastName").unwrap_or("").to_owned()),
                name: None,
            }
        };
        creators.entry(item_id).or_default().push(c);
    }

    let mut tags: HashMap<i64, Vec<(String, i64)>> = HashMap::new();
    for r in src.query_rows(
        "SELECT it.itemID, t.name, it.type FROM itemTags it JOIN tags t ON t.tagID = it.tagID ORDER BY it.itemID, t.name",
        &[],
    )? {
        let item_id = r.get_i64("itemID").unwrap_or(0);
        let tname = r.get_str("name").unwrap_or("").to_owned();
        let tty = r.get_i64("type").unwrap_or(0);
        tags.entry(item_id).or_default().push((tname, tty));
    }

    let coll_rows = src.query_rows(
        "SELECT collectionID, collectionName, parentCollectionID, key, version FROM collections WHERE libraryID = ? ORDER BY collectionID",
        &[SqlValue::Integer(library_id)],
    )?;
    let mut coll_key: HashMap<i64, String> = HashMap::new();
    for c in &coll_rows {
        if let (Some(id), Some(k)) = (c.get_i64("collectionID"), c.get_str("key")) {
            coll_key.insert(id, k.to_owned());
        }
    }
    let mut item_collections: HashMap<i64, Vec<String>> = HashMap::new();
    let mut collection_item_pairs: Vec<(String, i64)> = Vec::new();
    for r in src.query_rows("SELECT collectionID, itemID FROM collectionItems", &[])? {
        let cid = r.get_i64("collectionID").unwrap_or(0);
        let iid = r.get_i64("itemID").unwrap_or(0);
        if let Some(ck) = coll_key.get(&cid)
            && item_ids.contains(&iid)
        {
            collection_item_pairs.push((ck.clone(), iid));
            item_collections.entry(iid).or_default().push(ck.clone());
        }
    }

    let mut relations: HashMap<i64, BTreeMap<String, Vec<String>>> = HashMap::new();
    for r in src.query_rows(
        "SELECT ir.itemID, rp.predicate, ir.object FROM itemRelations ir JOIN relationPredicates rp ON rp.predicateID = ir.predicateID ORDER BY ir.itemID, rp.predicate, ir.object",
        &[],
    )? {
        let iid = r.get_i64("itemID").unwrap_or(0);
        if !item_ids.contains(&iid) {
            continue;
        }
        let pred = r.get_str("predicate").unwrap_or("").to_owned();
        let obj = r.get_str("object").unwrap_or("").to_owned();
        relations.entry(iid).or_default().entry(pred).or_default().push(obj);
    }

    let mut pubs = HashSet::new();
    for r in src.query_rows("SELECT itemID FROM publicationsItems", &[])? {
        if let Some(iid) = r.get_i64("itemID") {
            pubs.insert(iid);
        }
    }

    let mut notes: HashMap<i64, SrcNote> = HashMap::new();
    for r in src.query_rows("SELECT itemID, parentItemID, note, title FROM itemNotes", &[])? {
        let iid = r.get_i64("itemID").unwrap_or(0);
        if item_ids.contains(&iid) {
            notes.insert(
                iid,
                SrcNote {
                    parent_item_id: r.get_i64("parentItemID"),
                    note: r.get_str("note").unwrap_or("").to_owned(),
                    title: r.get_str("title").unwrap_or("").to_owned(),
                },
            );
        }
    }

    let mut atts: HashMap<i64, SrcAttachment> = HashMap::new();
    for r in src.query_rows(
        "SELECT itemID, parentItemID, linkMode, contentType, charsetID, path, storageModTime, storageHash FROM itemAttachments",
        &[],
    )? {
        let iid = r.get_i64("itemID").unwrap_or(0);
        if item_ids.contains(&iid) {
            atts.insert(
                iid,
                SrcAttachment {
                    parent_item_id: r.get_i64("parentItemID"),
                    link_mode: r.get_i64("linkMode").unwrap_or(0),
                    content_type: r.get_str("contentType").map(str::to_owned),
                    charset_id: r.get_i64("charsetID"),
                    path: r.get_str("path").map(str::to_owned),
                    storage_mod_time: r.get_i64("storageModTime"),
                    storage_hash: r.get_str("storageHash").map(str::to_owned),
                },
            );
        }
    }

    progress(ImportProgress {
        phase: "write".to_owned(),
        done: None,
        total: None,
        message: Some("creating target database".to_owned()),
    });

    let schema_clean: String = SCHEMA_SQL
        .lines()
        .filter(|l| !l.starts_with("PRAGMA "))
        .collect::<Vec<_>>()
        .join("\n");
    // Set synchronous = OFF and wrap DDL in one transaction before running SCHEMA_SQL so
    // building the throwaway `.importing` DB doesn't pay ~25 separate fsyncs on Windows NTFS.
    out.execute_batch("PRAGMA synchronous = OFF;")?;
    out.execute_batch(&format!("BEGIN;\n{schema_clean}\nCOMMIT;"))?;
    out.execute_batch("PRAGMA foreign_keys = ON;")?;
    out.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON;")?;

    let mut counts = ImportCounts {
        collections: coll_rows.len(),
        ..Default::default()
    };
    let mut missing = MissingFileCounts::default();
    let mut attachments_by_link_mode: BTreeMap<String, usize> = BTreeMap::new();
    let mut recovered: BTreeMap<String, usize> = BTreeMap::new();
    let mut imported_keys = HashSet::new();
    let mut attachment_keys: Vec<String> = Vec::new();

    for c in &coll_rows {
        let ck = c.get_str("key").unwrap_or("");
        let cname = c.get_str("collectionName").unwrap_or("");
        let parent_id = c.get_i64("parentCollectionID");
        let parent_key = parent_id.and_then(|id| coll_key.get(&id)).cloned();
        let ver = c.get_i64("version").unwrap_or(0);
        out.execute(
            "INSERT INTO collections (key, name, parent_key, version) VALUES (?, ?, ?, ?)",
            &[
                SqlValue::Text(ck.to_owned()),
                SqlValue::Text(cname.to_owned()),
                parent_key.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Integer(ver),
            ],
        )?;
    }

    let total = items.len();
    for (idx, it) in items.iter().enumerate() {
        let done = idx + 1;
        if done % 500 == 0 {
            progress(ImportProgress {
                phase: "items".to_owned(),
                done: Some(done),
                total: Some(total),
                message: None,
            });
        }
        let empty_fields = BTreeMap::new();
        let f = fields.get(&it.item_id).unwrap_or(&empty_fields);
        let n = notes.get(&it.item_id);
        let a = atts.get(&it.item_id);
        let parent_id = n
            .and_then(|x| x.parent_item_id)
            .or_else(|| a.and_then(|x| x.parent_item_id));
        let mut parent_key: Option<String> = None;
        if let Some(pid) = parent_id {
            let Some(pk) = key_of.get(&pid) else {
                skip("child of missing parent");
                continue;
            };
            parent_key = Some(pk.clone());
        }

        let cl = creators.get(&it.item_id).map(Vec::as_slice).unwrap_or(&[]);
        let tl = tags.get(&it.item_id).map(Vec::as_slice).unwrap_or(&[]);

        let mut att_row: Option<(String, Option<String>, Option<String>, Option<String>)> = None;
        let mut att_filename_owned: Option<String> = None;
        let mut att_charset_owned = String::new();

        if let Some(att) = a {
            let link_mode = LINK_MODES
                .get(att.link_mode as usize)
                .copied()
                .unwrap_or("imported_file");
            let pf = parent_id.and_then(|pid| fields.get(&pid));
            let parent_title = pf.and_then(|m| m.get("title")).cloned();
            let parent_author = parent_id
                .and_then(|pid| creators.get(&pid))
                .map(|cs| creators_summary(cs));

            let (resolved_path, fname_opt, is_missing) =
                if link_mode == "linked_url" || att.path.is_none() {
                    (None, None, false)
                } else {
                    let filename = zotero_raw_path_filename(att.path.as_deref());
                    let spec = FileSpec {
                        key: it.key.clone(),
                        filename: filename.clone(),
                        md5: att.storage_hash.clone(),
                        parent_title,
                        parent_author,
                    };
                    if let Some((path, how)) = resolve_file(&spec, att.path.as_deref()) {
                        if how != "canonical" {
                            *recovered.entry(how.to_owned()).or_insert(0) += 1;
                        }
                        (Some(path), filename, false)
                    } else {
                        (None, filename, true)
                    }
                };

            if is_missing {
                missing.total += 1;
                if link_mode == "linked_file" {
                    missing.linked_file += 1;
                } else {
                    missing.imported += 1;
                }
            }
            att_filename_owned = fname_opt;
            if let Some(cid) = att.charset_id
                && let Some(cs) = charsets.get(&cid)
            {
                att_charset_owned = cs.clone();
            }
            att_row = Some((
                link_mode.to_owned(),
                att.content_type.clone(),
                resolved_path,
                f.get("url").cloned(),
            ));
            *attachments_by_link_mode
                .entry(link_mode.to_owned())
                .or_insert(0) += 1;
        }

        let att_input = a.map(|att| AttachmentInput {
            link_mode: att.link_mode,
            content_type: att.content_type.as_deref(),
            charset: &att_charset_owned,
            raw_path: att.path.as_deref(),
            storage_hash: att.storage_hash.as_deref(),
            storage_mod_time: att.storage_mod_time,
            filename: att_filename_owned.as_deref(),
        });

        let empty_colls = Vec::new();
        let empty_rels = BTreeMap::new();
        let data = build_item_data(
            &it.key,
            it.version,
            &it.item_type,
            parent_key.as_deref(),
            f,
            cl,
            tl,
            item_collections.get(&it.item_id).unwrap_or(&empty_colls),
            relations.get(&it.item_id).unwrap_or(&empty_rels),
            &it.date_added,
            &it.date_modified,
            n.map(|x| x.note.as_str()).unwrap_or(""),
            pubs.contains(&it.item_id),
            att_input,
        );

        let title = if it.item_type == "note" {
            n.map(|x| x.title.clone()).unwrap_or_default()
        } else {
            f.get("title").cloned().unwrap_or_default()
        };
        let publication = venue_of(&Map::from_iter(f.iter().map(|(k, v)| (k.clone(), Value::String(v.clone())))), Some(&it.item_type));
        let deleted = if trashed.contains(&it.item_id) { 1 } else { 0 };
        let year = parse_year(f.get("date").map(String::as_str));

        out.execute(
            "INSERT INTO items (key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, version, deleted)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(it.key.clone()),
                SqlValue::Text(it.item_type.clone()),
                parent_key.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(title),
                SqlValue::Text(creators_summary(cl)),
                year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(Value::Object(data).to_string()),
                SqlValue::Text(it.date_added.clone()),
                SqlValue::Text(it.date_modified.clone()),
                SqlValue::Integer(it.version),
                SqlValue::Integer(deleted),
            ],
        )?;
        imported_keys.insert(it.key.clone());
        counts.items += 1;
        *counts.items_by_type.entry(it.item_type.clone()).or_insert(0) += 1;
        if deleted != 0 {
            counts.trashed += 1;
        }
        for (t, ty) in tl {
            out.execute(
                "INSERT OR IGNORE INTO item_tags (item_key, tag, type) VALUES (?, ?, ?)",
                &[
                    SqlValue::Text(it.key.clone()),
                    SqlValue::Text(t.clone()),
                    SqlValue::Integer(*ty),
                ],
            )?;
            counts.item_tags += 1;
        }
        if let Some((lm, ct, path, url)) = att_row {
            out.execute(
                "INSERT INTO attachments (item_key, link_mode, content_type, path, url) VALUES (?, ?, ?, ?, ?)",
                &[
                    SqlValue::Text(it.key.clone()),
                    SqlValue::Text(lm),
                    ct.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                    path.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                    url.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                ],
            )?;
            counts.attachments += 1;
            attachment_keys.push(it.key.clone());
        }
    }

    for (ck, iid) in collection_item_pairs {
        if let Some(ik) = key_of.get(&iid)
            && imported_keys.contains(ik)
        {
            out.execute(
                "INSERT OR IGNORE INTO collection_items (collection_key, item_key) VALUES (?, ?)",
                &[SqlValue::Text(ck), SqlValue::Text(ik.clone())],
            )?;
            counts.collection_items += 1;
        }
    }

    progress(ImportProgress {
        phase: "annotations".to_owned(),
        done: None,
        total: None,
        message: None,
    });
    for r in src.query_rows(
        "SELECT itemID, parentItemID, type, authorName, text, comment, color, pageLabel, sortIndex, position FROM itemAnnotations",
        &[],
    )? {
        let iid = r.get_i64("itemID").unwrap_or(0);
        let Some(row) = annotation_rows.get(&iid) else {
            continue;
        };
        let parent_id = r.get_i64("parentItemID").unwrap_or(0);
        let Some(parent) = key_of.get(&parent_id).filter(|pk| imported_keys.contains(*pk)) else {
            skip("annotation without attachment");
            continue;
        };
        let pos_str = r.get_str("position").unwrap_or("");
        let Ok(position) = serde_json::from_str::<Value>(pos_str) else {
            skip("annotation bad position");
            continue;
        };
        let mut ann = Map::new();
        ann.insert("id".to_owned(), Value::String(row.key.clone()));
        ann.insert(
            "type".to_owned(),
            Value::String(annotation_type_name(r.get_i64("type").unwrap_or(0))),
        );
        if let Some(color) = r.get_str("color") {
            ann.insert("color".to_owned(), Value::String(color.to_owned()));
        }
        if let Some(si) = r.get_str("sortIndex") {
            ann.insert("sortIndex".to_owned(), Value::String(si.to_owned()));
        }
        ann.insert("position".to_owned(), position);
        if let Some(text) = r.get_str("text") {
            ann.insert("text".to_owned(), Value::String(text.to_owned()));
        }
        if let Some(comment) = r.get_str("comment") {
            ann.insert("comment".to_owned(), Value::String(comment.to_owned()));
        }
        let ann_tags: Vec<Value> = tags
            .get(&iid)
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .map(|(t, _)| {
                let mut m = Map::new();
                m.insert("name".to_owned(), Value::String(t.clone()));
                Value::Object(m)
            })
            .collect();
        ann.insert("tags".to_owned(), Value::Array(ann_tags));
        if let Some(pl) = r.get_str("pageLabel") {
            ann.insert("pageLabel".to_owned(), Value::String(pl.to_owned()));
        }
        ann.insert(
            "dateModified".to_owned(),
            Value::String(row.date_modified.clone()),
        );
        if let Some(an) = r.get_str("authorName") {
            ann.insert("authorName".to_owned(), Value::String(an.to_owned()));
        }

        out.execute(
            "INSERT OR REPLACE INTO annotations (key, attachment_key, data, date_modified) VALUES (?, ?, ?, ?)",
            &[
                SqlValue::Text(row.key.clone()),
                SqlValue::Text(parent.clone()),
                SqlValue::Text(Value::Object(ann).to_string()),
                SqlValue::Text(row.date_modified.clone()),
            ],
        )?;
        counts.annotations += 1;
    }

    progress(ImportProgress {
        phase: "fulltext".to_owned(),
        done: None,
        total: Some(attachment_keys.len()),
        message: None,
    });
    for key in &attachment_keys {
        if !storage_dirs.contains(key) {
            continue;
        }
        let ft_path = join_path(storage_dir, &[key, ".zotero-ft-cache"]);
        let text = match read_ft_cache(&ft_path) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(_) => {
                skip("fulltext unreadable");
                continue;
            }
        };
        if text.trim().is_empty() {
            skip("fulltext empty");
            continue;
        }
        out.execute(
            "INSERT OR REPLACE INTO fulltext (attachment_key, content, source, indexed_at) VALUES (?, ?, 'zotero-cache', ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(text),
                SqlValue::Text(now_iso.to_owned()),
            ],
        )?;
        counts.fulltext += 1;
    }

    let tag_colors = read_zotero_tag_colors(src, Some(library_id));
    if !tag_colors.is_empty() {
        out.execute(
            "INSERT OR REPLACE INTO meta (name, value) VALUES ('tagColors', ?)",
            &[SqlValue::Text(serde_json::to_string(&tag_colors)?)],
        )?;
    }
    out.execute(
        "INSERT OR REPLACE INTO meta (name, value) VALUES ('schema_version', '1')",
        &[],
    )?;
    out.execute(
        "INSERT OR REPLACE INTO meta (name, value) VALUES ('zotero_import_at', ?)",
        &[SqlValue::Text(now_iso.to_owned())],
    )?;
    out.commit()?;

    let fk = out.query_rows("PRAGMA foreign_key_check", &[])?;
    if !fk.is_empty() {
        skip(&format!("foreign key violations ({})", fk.len()));
    }
    rebuild_search_index(out)?;
    let integrity = out.query_rows("PRAGMA integrity_check", &[])?;
    if integrity.len() != 1 || integrity[0].get_str("integrity_check") != Some("ok") {
        return Err(CoreError::Sql(
            "the imported database failed its integrity check; the existing library was not touched"
                .to_owned(),
        ));
    }

    let _ = fuzzy;
    Ok(ImportReport {
        snapshot_method: snapshot_method.to_owned(),
        library_id,
        base_attachment_path: base_attach.map(str::to_owned),
        counts,
        missing_files: missing,
        recovered_files: recovered,
        attachments_by_link_mode,
        skipped,
        group_libraries,
        duration_ms: 0,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn snapshot_zotero_db(zotero_dir: &str, work_dir: &Path) -> CoreResult<(String, &'static str)> {
    let src = join_path(zotero_dir, &["zotero.sqlite"]);
    if !Path::new(&src).exists() {
        return Err(CoreError::Io(format!(
            "zotero.sqlite not found in {zotero_dir}"
        )));
    }
    let vac = work_dir.join("snapshot.sqlite");
    let vac_str = vac.to_string_lossy().into_owned();
    if let Ok(ro) = zn_db::db::rusqlite_backend::RusqliteBackend::open_readonly(&src) {
        if ro
            .execute("VACUUM INTO ?", &[SqlValue::Text(vac_str.clone())])
            .is_ok()
        {
            return Ok((vac_str, "vacuum"));
        }
        let _ = std::fs::remove_file(&vac);
    }
    let copy_dir = work_dir.join("copy");
    std::fs::create_dir_all(&copy_dir).map_err(|e| CoreError::Io(e.to_string()))?;
    for ext in ["", "-wal", "-shm"] {
        let from = format!("{src}{ext}");
        if Path::new(&from).exists() {
            let to = copy_dir.join(format!("zotero.sqlite{ext}"));
            std::fs::copy(&from, &to).map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }
    Ok((
        copy_dir
            .join("zotero.sqlite")
            .to_string_lossy()
            .into_owned(),
        "copy",
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn swap_into_place(building: &str, target: &str) -> CoreResult<()> {
    for ext in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{building}{ext}"));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let aside = format!("{target}.replaced-{}-{nanos}", std::process::id());
    let had = Path::new(target).exists();
    if had {
        for ext in ["", "-wal", "-shm", "-journal"] {
            let p = format!("{target}{ext}");
            if Path::new(&p).exists() {
                std::fs::rename(&p, format!("{aside}{ext}"))
                    .map_err(|e| CoreError::Io(e.to_string()))?;
            }
        }
    }
    if let Err(e) = std::fs::rename(building, target) {
        if had {
            for ext in ["", "-wal", "-shm", "-journal"] {
                let ap = format!("{aside}{ext}");
                if Path::new(&ap).exists() {
                    let _ = std::fs::rename(&ap, format!("{target}{ext}"));
                }
            }
        }
        return Err(CoreError::Io(e.to_string()));
    }
    if had {
        for ext in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{aside}{ext}"));
        }
    }
    Ok(())
}

/// Native import into a fresh `out` database: resolves files on disk (canonical location, storage-folder rename, then a
/// lazily built fallback index over `search_roots`, `None` = no fallback) and reads the cached full text from `storage/`.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn import_zotero_native(
    src: &dyn SqlBackend,
    out: &dyn SqlBackend,
    zotero_dir: &str,
    base_attach: Option<&str>,
    snapshot_method: &str,
    fuzzy: bool,
    search_roots: Option<Vec<String>>,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<ImportReport> {
    let storage_dir = join_path(zotero_dir, &["storage"]);
    let storage_dirs: HashSet<String> = std::fs::read_dir(&storage_dir)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();

    let mut resolver = NativeFileResolver::new(&storage_dir, base_attach, fuzzy, search_roots);
    let mut resolve_file = |spec: &FileSpec, raw_path: Option<&str>| -> Option<(String, &'static str)> {
        resolver
            .resolve(spec, raw_path, &|| {
                if let Some(cb) = on_progress {
                    cb(&ImportProgress {
                        phase: "files".to_owned(),
                        done: None,
                        total: None,
                        message: Some("indexing fallback file locations".to_owned()),
                    });
                }
            })
            .map(|m| (m.path, m.how.as_str()))
    };
    let read_ft_cache = |ft_path: &str| -> CoreResult<Option<String>> {
        if !Path::new(ft_path).exists() {
            return Ok(None);
        }
        let s = std::fs::read_to_string(ft_path).map_err(|e| CoreError::Io(e.to_string()))?;
        Ok(Some(s))
    };

    let report = import_zotero_backends(
        src,
        out,
        &storage_dir,
        base_attach,
        snapshot_method,
        fuzzy,
        &storage_dirs,
        &mut resolve_file,
        &read_ft_cache,
        &now_iso_utc(),
        on_progress,
    )?;
    if Path::new(&join_path(zotero_dir, &["embeddings.sqlite"])).exists() {
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: "embeddings".to_owned(),
                done: None,
                total: None,
                message: Some("importing Zotero semantic embeddings".to_owned()),
            });
        }
        // Non-fatal: never fail a Zotero library import if embeddings.sqlite is unreadable.
        let _ = crate::import::zotero_embeddings::import_zotero_embeddings_if_present(
            out,
            zotero_dir,
            src,
        );
    }
    Ok(report)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn import_zotero(
    opts: &ImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<ImportReport> {
    let started = std::time::Instant::now();
    let zotero_dir = resolve_path_native(&opts.zotero_dir);
    let target = resolve_path_native(&opts.target_db_path);

    if Path::new(&target).exists() && !opts.replace {
        return Err(CoreError::InvalidInput(format!(
            "{target} already exists; pass replace: true to overwrite"
        )));
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let building = format!("{target}.importing-{pid}-{nanos}");
    let target_parent = path_dirname(&target);
    if !target_parent.is_empty() {
        std::fs::create_dir_all(&target_parent).map_err(|e| CoreError::Io(e.to_string()))?;
    }

    let profiles_dir = opts
        .profiles_dir
        .clone()
        .unwrap_or_else(|| zotero_profiles_dir(&DirInput::default()));
    let base_attach = opts
        .base_attachment_path
        .clone()
        .or_else(|| find_base_attachment_path(Some(&profiles_dir)));

    let work_dir = std::env::temp_dir().join(format!("zotero-next-import-{pid}-{nanos}"));
    std::fs::create_dir_all(&work_dir).map_err(|e| CoreError::Io(e.to_string()))?;

    let fuzzy = opts.fuzzy_match.unwrap_or(true);

    let res = (|| -> CoreResult<ImportReport> {
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: "snapshot".to_owned(),
                done: None,
                total: None,
                message: Some("snapshotting zotero.sqlite".to_owned()),
            });
        }
        let (snap_path, snap_method) = snapshot_zotero_db(&zotero_dir, &work_dir)?;
        let src = zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&snap_path)?;
        let out = zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&building)?;

        let roots = if opts.disable_fallback_search {
            None
        } else {
            Some(opts.search_roots.clone().unwrap_or_else(|| {
                default_search_roots(Some(&zotero_dir), base_attach.as_deref(), None)
            }))
        };
        let mut report = import_zotero_native(
            &src,
            &out,
            &zotero_dir,
            base_attach.as_deref(),
            snap_method,
            fuzzy,
            roots,
            on_progress,
        )?;
        out.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA wal_checkpoint(TRUNCATE)")?;
        drop(out);
        drop(src);
        swap_into_place(&building, &target)?;
        report.duration_ms = started.elapsed().as_millis() as u64;
        Ok(report)
    })();

    if res.is_err() {
        for ext in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{building}{ext}"));
        }
    }
    let _ = std::fs::remove_dir_all(&work_dir);
    res
}

/// Portable variant of `import_zotero` over `FsBackend` + `SqlBackend` (no disk/process calls).
#[allow(clippy::too_many_arguments)]
pub fn import_zotero_with_fs(
    src: &dyn SqlBackend,
    out: &dyn SqlBackend,
    fs: &dyn FsBackend,
    storage_dir: &str,
    base_attach: Option<&str>,
    file_index: Option<&FileIndex>,
    fuzzy: bool,
    now_iso: &str,
) -> CoreResult<ImportReport> {
    let storage_dirs: HashSet<String> = fs
        .read_dir(storage_dir)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut resolve_file = |spec: &FileSpec, raw_path: Option<&str>| -> Option<(String, &'static str)> {
        resolve_attachment_file_with(
            spec,
            raw_path,
            storage_dir,
            base_attach,
            fuzzy,
            &|p| fs.exists(p),
            &|d| fs.read_dir(d).ok(),
            file_index,
            &|p| fs.file_size(p).ok(),
            &|p| fs.read_bytes(p).ok().map(|b| crate::import::resolve_files::md5_bytes(&b)),
            &|p| p.to_owned(),
        )
        .map(|m| (m.path, m.how.as_str()))
    };
    let read_ft_cache = |ft_path: &str| -> CoreResult<Option<String>> {
        if !fs.exists(ft_path) {
            return Ok(None);
        }
        let s = fs.read_to_string(ft_path)?;
        Ok(Some(s))
    };
    import_zotero_backends(
        src,
        out,
        storage_dir,
        base_attach,
        "copy",
        fuzzy,
        &storage_dirs,
        &mut resolve_file,
        &read_ft_cache,
        now_iso,
        None,
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) struct TempDir(pub(crate) PathBuf);
    impl TempDir {
        pub(crate) fn new(prefix: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn build_zotero_fixture(root: &Path) -> (String, String, String) {
        let zdir = root.join("Zotero");
        let base = root.join("linked");
        std::fs::create_dir_all(zdir.join("storage").join("ATT00001")).unwrap();
        std::fs::create_dir_all(zdir.join("storage").join("ATT00002")).unwrap();
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(zdir.join("storage").join("ATT00001").join("paper.pdf"), b"%PDF").unwrap();
        std::fs::write(
            zdir.join("storage").join("ATT00001").join(".zotero-ft-cache"),
            b"hello full text",
        )
        .unwrap();
        std::fs::write(base.join("linked.pdf"), b"%PDF").unwrap();

        let zdb = RusqliteBackend::open_file(&zdir.join("zotero.sqlite").to_string_lossy()).unwrap();
        zdb.execute_batch(
            "PRAGMA synchronous = OFF;
             BEGIN;
             CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT);
             CREATE TABLE feeds (libraryID INTEGER PRIMARY KEY);
             CREATE TABLE itemTypesCombined (itemTypeID INT PRIMARY KEY, typeName TEXT);
             CREATE TABLE fieldsCombined (fieldID INT PRIMARY KEY, fieldName TEXT);
             CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
             CREATE TABLE charsets (charsetID INTEGER PRIMARY KEY, charset TEXT);
             CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, dateAdded TEXT, dateModified TEXT, libraryID INT, key TEXT, version INT);
             CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value UNIQUE);
             CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
             CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
             CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
             CREATE TABLE tags (tagID INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE itemTags (itemID INT, tagID INT, type INT);
             CREATE TABLE collections (collectionID INTEGER PRIMARY KEY, collectionName TEXT, parentCollectionID INT, libraryID INT, key TEXT, version INT);
             CREATE TABLE collectionItems (collectionID INT, itemID INT);
             CREATE TABLE relationPredicates (predicateID INTEGER PRIMARY KEY, predicate TEXT);
             CREATE TABLE itemRelations (itemID INT, predicateID INT, object TEXT);
             CREATE TABLE itemNotes (itemID INTEGER PRIMARY KEY, parentItemID INT, note TEXT, title TEXT);
             CREATE TABLE itemAttachments (itemID INTEGER PRIMARY KEY, parentItemID INT, linkMode INT, contentType TEXT, charsetID INT, path TEXT, storageModTime INT, storageHash TEXT);
             CREATE TABLE itemAnnotations (itemID INTEGER PRIMARY KEY, parentItemID INT, type INT, authorName TEXT, text TEXT, comment TEXT, color TEXT, pageLabel TEXT, sortIndex TEXT, position TEXT);
             CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
             CREATE TABLE publicationsItems (itemID INTEGER PRIMARY KEY);
             CREATE TABLE syncedSettings (setting TEXT, libraryID INT, value, version INT, synced INT);
             INSERT INTO syncedSettings VALUES
              ('tagColors',1,'[{\"name\":\"ml\",\"color\":\"#FF6666\"},{\"name\":\"Starred\",\"color\":\"#FFD400\"},{\"name\":\"ml\",\"color\":\"#000000\"}]',1,1),
              ('tagColors',2,'[{\"name\":\"group\",\"color\":\"#111111\"}]',1,1),
              ('lastPageIndex_u_X',1,'3',1,1);
             INSERT INTO libraries VALUES (1,'user'),(2,'group');
             INSERT INTO itemTypesCombined VALUES (1,'annotation'),(3,'attachment'),(22,'journalArticle'),(28,'note'),(8,'bookSection');
             INSERT INTO fieldsCombined VALUES (1,'title'),(2,'date'),(3,'publicationTitle'),(4,'url'),(5,'bookTitle');
             INSERT INTO creatorTypes VALUES (1,'author'),(2,'editor');
             INSERT INTO charsets VALUES (1,'utf-8');
             INSERT INTO items VALUES
              (1,22,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'ITEM0001',100),
              (2,3,'2020-01-02 03:04:06','2020-01-02 03:04:06',1,'ATT00001',101),
              (3,3,'2020-01-02 03:04:07','2020-01-02 03:04:07',1,'ATT00002',102),
              (4,28,'2020-01-02 03:04:08','2020-01-02 03:04:08',1,'NOTE0001',103),
              (5,1,'2020-01-02 03:04:09','2020-01-02 03:04:09',1,'ANNOT001',104),
              (6,8,'2020-02-02 03:04:09','2020-02-02 03:04:09',1,'ITEM0002',105),
              (7,3,'2020-02-02 03:04:09','2020-02-02 03:04:09',1,'LINK0001',106),
              (8,22,'2020-03-02 03:04:09','2020-03-02 03:04:09',2,'GROUP001',107);
             INSERT INTO itemDataValues VALUES (1,'Deep learning in surgery'),(2,'2019-05-00 May 2019'),(3,'J Surg'),(4,'https://example.org/x'),(5,'Some Book'),(6,'A chapter'),(7,'paper');
             INSERT INTO itemData VALUES (1,1,1),(1,2,2),(1,3,3),(1,4,4),(6,1,6),(6,5,5),(2,1,7);
             INSERT INTO creators VALUES (1,'Ada','Smith',0),(2,'Bo','Jones',0),(3,NULL,'WHO',1),(4,'Ed','Editor',0);
             INSERT INTO itemCreators VALUES (1,1,1,0),(1,2,1,1),(1,4,2,2),(6,3,1,0),(6,1,1,1),(6,2,1,2);
             INSERT INTO tags VALUES (1,'ml'),(2,'auto'),(3,'hl');
             INSERT INTO itemTags VALUES (1,1,0),(1,2,1),(5,3,0);
             INSERT INTO collections VALUES (1,'Parent',NULL,1,'COLL0001',5),(2,'Child',1,1,'COLL0002',6);
             INSERT INTO collectionItems VALUES (2,1),(1,1);
             INSERT INTO relationPredicates VALUES (1,'dc:relation');
             INSERT INTO itemRelations VALUES (1,1,'http://zotero.org/users/1/items/AAAAAAAA'),(1,1,'http://zotero.org/users/1/items/BBBBBBBB');
             INSERT INTO itemNotes VALUES (4,1,'<div>My note</div>','My note');
             INSERT INTO itemAttachments VALUES
              (2,1,0,'application/pdf',1,'storage:paper.pdf',1700000000000,'abc123'),
              (3,1,1,'text/html',NULL,'storage:gone.html',NULL,NULL),
              (7,1,2,'application/pdf',NULL,'attachments:linked.pdf',NULL,NULL);
             INSERT INTO itemAnnotations VALUES (5,2,1,NULL,'highlighted','my comment','#ffd400','3','00000|000001|00002','{\"pageIndex\":2,\"rects\":[[1,2,3,4]]}');
             INSERT INTO deletedItems VALUES (6);
             INSERT INTO publicationsItems VALUES (1);
             COMMIT;",
        )
        .unwrap();
        let target = root.join("out").join("library.sqlite");
        (
            zdir.to_string_lossy().into_owned(),
            base.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        )
    }

    #[test]
    fn mapping_helpers_parity() {
        assert_eq!(date_for_api("2019-05-00 May 2019"), "May 2019");
        assert_eq!(parse_year(Some("2019-05-00 May 2019")), Some(2019));
        assert_eq!(parse_year(Some("0000-00-00 circa 1850")), Some(1850));
        assert_eq!(parse_year(None), None);
        let a = |n: &str| Creator {
            creator_type: "author".into(),
            first_name: None,
            last_name: Some(n.into()),
            name: None,
        };
        assert_eq!(creators_summary(&[a("Smith")]), "Smith");
        assert_eq!(creators_summary(&[a("Smith"), a("Jones")]), "Smith and Jones");
        assert_eq!(creators_summary(&[a("A"), a("B"), a("C")]), "A et al.");
        assert_eq!(
            creators_summary(&[Creator {
                creator_type: "editor".into(),
                first_name: None,
                last_name: Some("Ed".into()),
                name: None
            }]),
            "Ed"
        );
        assert_eq!(creators_summary(&[]), "");
    }

    #[test]
    fn import_zotero_full_roundtrip_and_replace() {
        let tmp = TempDir::new("zn-zimp");
        let (zdir, base, target) = build_zotero_fixture(&tmp.0);

        let report = import_zotero(
            &ImportOptions {
                zotero_dir: zdir.clone(),
                target_db_path: target.clone(),
                base_attachment_path: Some(base.clone()),
                search_roots: Some(vec![base.clone()]),
                ..Default::default()
            },
            None,
        )
        .unwrap();

        assert_eq!(report.counts.items, 6);
        assert_eq!(report.counts.collections, 2);
        assert_eq!(report.counts.annotations, 1);
        assert_eq!(report.counts.fulltext, 1);
        assert_eq!(report.counts.trashed, 1);
        assert_eq!(report.missing_files.total, 1);
        assert_eq!(
            report.group_libraries,
            vec![GroupLibraryCount {
                library_id: 2,
                items: 1
            }]
        );

        let db = RusqliteBackend::open_file(&target).unwrap();
        let row = &db
            .query_rows("SELECT * FROM items WHERE key = 'ITEM0001'", &[])
            .unwrap()[0];
        let data: Value = serde_json::from_str(row.get_str("data").unwrap()).unwrap();
        assert_eq!(data["title"], "Deep learning in surgery");
        assert_eq!(data["date"], "May 2019");
        assert_eq!(data["publicationTitle"], "J Surg");
        assert_eq!(data["inPublications"], true);
        assert_eq!(data["collections"], serde_json::json!(["COLL0001", "COLL0002"]));
        assert_eq!(row.get_str("creators_summary"), Some("Smith and Jones"));
        assert_eq!(row.get_i64("year"), Some(2019));
        assert_eq!(row.get_str("publication"), Some("J Surg"));

        let att1 = &db
            .query_rows("SELECT * FROM attachments WHERE item_key = 'ATT00001'", &[])
            .unwrap()[0];
        assert_eq!(att1.get_str("link_mode"), Some("imported_file"));
        assert_eq!(
            att1.get_str("path").unwrap(),
            join_path(&zdir, &["storage", "ATT00001", "paper.pdf"])
        );
        let att2 = &db
            .query_rows("SELECT * FROM attachments WHERE item_key = 'ATT00002'", &[])
            .unwrap()[0];
        assert_eq!(att2.get("path"), Some(&SqlValue::Null));

        let search_hits = db
            .query_rows(
                "SELECT count(*) AS c FROM search WHERE search MATCH 'hello'",
                &[],
            )
            .unwrap()[0]
            .get_i64("c")
            .unwrap();
        assert!(search_hits > 0);

        let tag_colors_raw = db
            .query_rows("SELECT value FROM meta WHERE name = 'tagColors'", &[])
            .unwrap()[0]
            .get_str("value")
            .unwrap()
            .to_owned();
        let tag_colors: Vec<TagColor> = serde_json::from_str(&tag_colors_raw).unwrap();
        assert_eq!(
            tag_colors,
            vec![
                TagColor {
                    name: "ml".into(),
                    color: "#FF6666".into(),
                    position: 0
                },
                TagColor {
                    name: "Starred".into(),
                    color: "#FFD400".into(),
                    position: 1
                }
            ]
        );
        drop(db);

        // Refuses overwrite without replace
        assert!(
            import_zotero(
                &ImportOptions {
                    zotero_dir: zdir.clone(),
                    target_db_path: target.clone(),
                    base_attachment_path: Some(base.clone()),
                    disable_fallback_search: true,
                    ..Default::default()
                },
                None
            )
            .is_err()
        );

        // Bad source with replace: true leaves existing library untouched
        let before = std::fs::read(&target).unwrap();
        let empty = tmp.0.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(
            import_zotero(
                &ImportOptions {
                    zotero_dir: empty.to_string_lossy().into_owned(),
                    target_db_path: target.clone(),
                    replace: true,
                    disable_fallback_search: true,
                    ..Default::default()
                },
                None
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&target).unwrap(), before);

        // Good replace succeeds and leaves no stray files
        let again = import_zotero(
            &ImportOptions {
                zotero_dir: zdir,
                target_db_path: target,
                replace: true,
                base_attachment_path: Some(base.clone()),
                search_roots: Some(vec![base]),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(again.counts.items, 6);
        let stray: Vec<String> = std::fs::read_dir(tmp.0.join("out"))
            .unwrap()
            .filter_map(|e| {
                let n = e.ok()?.file_name().to_string_lossy().into_owned();
                if n.contains("importing") || n.contains("replaced") {
                    Some(n)
                } else {
                    None
                }
            })
            .collect();
        assert!(stray.is_empty());
    }

    include!("zotero_parity_tests.rs");
}
