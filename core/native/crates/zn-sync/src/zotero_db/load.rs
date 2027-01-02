//! Reads Zotero's lookup tables and bulk-loads items (any type) into the shared mapping shapes,
//! plus factory helpers (`core/src/zotero-db/load.ts` and `core/src/zotero-db/index.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::types::Creator;
use crate::zotero_db::names::{
    AnnotationInput, AttachmentInput, ItemInput, to_iso,
};

#[derive(Debug, Clone, Default)]
pub struct Lookups {
    pub type_name: HashMap<i64, String>,
    pub type_id: HashMap<String, i64>,
    pub field_name: HashMap<i64, String>,
    pub field_id: HashMap<String, i64>,
    pub valid_fields: HashMap<i64, HashSet<i64>>,
    pub base_mapped: HashMap<(i64, i64), i64>,
    pub base_of_field: HashMap<i64, i64>,
    pub creator_type_name: HashMap<i64, String>,
    pub creator_type_id: HashMap<String, i64>,
    pub valid_creator_types: HashMap<i64, HashSet<i64>>,
    pub primary_creator_type: HashMap<i64, i64>,
    pub charset_name: HashMap<i64, String>,
    pub charset_id: HashMap<String, i64>,
}

impl Lookups {
    /// True for bibliographic date fields stored in Zotero's multipart format
    /// (`date`, `filingDate`, `originalDate`, and any type-specific alias mapped to them).
    pub fn is_date_field(&self, field_name: &str) -> bool {
        if zn_base::schema::is_date_field(field_name) {
            return true;
        }
        self.field_id
            .get(field_name)
            .and_then(|fid| self.base_of_field.get(fid))
            .and_then(|bfid| self.field_name.get(bfid))
            .is_some_and(|base| zn_base::schema::is_date_field(base))
    }
}

fn try_all(db: &dyn SqlBackend, sql: &str) -> Vec<SqlRow> {
    db.query_rows(sql, &[]).unwrap_or_default()
}

pub fn load_lookups(db: &dyn SqlBackend) -> CoreResult<Lookups> {
    let mut lk = Lookups::default();

    for r in db.query_rows("SELECT itemTypeID, typeName FROM itemTypesCombined", &[])? {
        if let (Some(id), Some(name)) = (r.get_i64("itemTypeID"), r.get_str("typeName")) {
            lk.type_name.insert(id, name.to_owned());
            lk.type_id.insert(name.to_owned(), id);
        }
    }
    for r in db.query_rows("SELECT fieldID, fieldName FROM fieldsCombined", &[])? {
        if let (Some(id), Some(name)) = (r.get_i64("fieldID"), r.get_str("fieldName")) {
            lk.field_name.insert(id, name.to_owned());
            lk.field_id.insert(name.to_owned(), id);
        }
    }
    for r in db.query_rows("SELECT itemTypeID, fieldID FROM itemTypeFieldsCombined", &[])? {
        if let (Some(tid), Some(fid)) = (r.get_i64("itemTypeID"), r.get_i64("fieldID")) {
            lk.valid_fields.entry(tid).or_default().insert(fid);
        }
    }
    for r in db.query_rows(
        "SELECT itemTypeID, baseFieldID, fieldID FROM baseFieldMappingsCombined",
        &[],
    )? {
        if let (Some(tid), Some(bfid), Some(fid)) = (
            r.get_i64("itemTypeID"),
            r.get_i64("baseFieldID"),
            r.get_i64("fieldID"),
        ) {
            lk.base_mapped.insert((tid, bfid), fid);
            lk.base_of_field.insert(fid, bfid);
        }
    }
    for r in db.query_rows("SELECT creatorTypeID, creatorType FROM creatorTypes", &[])? {
        if let (Some(id), Some(name)) = (r.get_i64("creatorTypeID"), r.get_str("creatorType")) {
            lk.creator_type_name.insert(id, name.to_owned());
            lk.creator_type_id.insert(name.to_owned(), id);
        }
    }
    for r in try_all(
        db,
        "SELECT itemTypeID, creatorTypeID, primaryField FROM itemTypeCreatorTypes",
    ) {
        if let (Some(tid), Some(ctid)) = (r.get_i64("itemTypeID"), r.get_i64("creatorTypeID")) {
            lk.valid_creator_types.entry(tid).or_default().insert(ctid);
            if r.get_i64("primaryField").is_some_and(|p| p != 0) {
                lk.primary_creator_type.insert(tid, ctid);
            }
        }
    }
    for r in try_all(db, "SELECT charsetID, charset FROM charsets") {
        if let (Some(id), Some(cs)) = (r.get_i64("charsetID"), r.get_str("charset")) {
            lk.charset_name.insert(id, cs.to_owned());
            lk.charset_id.insert(cs.to_lowercase(), id);
        }
    }

    Ok(lk)
}

pub fn user_library_id(db: &dyn SqlBackend, wanted: Option<i64>) -> CoreResult<i64> {
    if let Some(id) = wanted {
        return Ok(id);
    }
    let rows = db.query_rows(
        "SELECT libraryID FROM libraries WHERE type = 'user' ORDER BY libraryID LIMIT 1",
        &[],
    )?;
    rows.first()
        .and_then(|r| r.get_i64("libraryID"))
        .ok_or_else(|| CoreError::InvalidInput("no user library in zotero.sqlite".to_owned()))
}

#[derive(Debug, Clone)]
pub struct LoadedAttachmentRow {
    pub item_id: i64,
    pub parent_item_id: Option<i64>,
    pub link_mode: Option<i64>,
    pub content_type: Option<String>,
    pub charset_id: Option<i64>,
    pub path: Option<String>,
    pub sync_state: Option<i64>,
    pub storage_mod_time: Option<i64>,
    pub storage_hash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoadedAnnotation {
    pub input: AnnotationInput,
    pub parent_id: i64,
    pub parent_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoadedItem {
    pub item_id: i64,
    pub key: String,
    pub type_name: String,
    pub version: i64,
    pub synced: bool,
    pub client_version: i64,
    pub date_added: String,
    pub date_modified: String,
    pub client_date_modified: String,
    pub deleted: bool,
    pub parent_id: Option<i64>,
    pub parent_key: Option<String>,
    pub input: Option<ItemInput>,
    pub annotation: Option<LoadedAnnotation>,
    pub att_row: Option<LoadedAttachmentRow>,
}

const CHUNK: usize = 400;

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

fn sql_val_to_string(v: &SqlValue) -> Option<String> {
    match v {
        SqlValue::Null => None,
        SqlValue::Integer(i) => Some(i.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        SqlValue::Text(s) => Some(s.clone()),
        SqlValue::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
    }
}

fn group_rows(rows: Vec<SqlRow>, key: &str) -> HashMap<i64, Vec<SqlRow>> {
    let mut m: HashMap<i64, Vec<SqlRow>> = HashMap::new();
    for r in rows {
        if let Some(id) = r.get_i64(key) {
            m.entry(id).or_default().push(r);
        }
    }
    m
}

/// Loads `ids` in chunks of 400 and hands each chunk to `on_chunk`, so callers can process a
/// large library without holding every chunk's loaded items in memory at once.
pub fn load_items_chunked(
    db: &dyn SqlBackend,
    lk: &Lookups,
    ids: &[i64],
    mut on_chunk: impl FnMut(Vec<LoadedItem>) -> CoreResult<()>,
) -> CoreResult<()> {
    for chunk in ids.chunks(CHUNK) {
        let loaded = load_chunk(db, lk, chunk)?;
        on_chunk(loaded)?;
    }
    Ok(())
}

/// Bulk-load the given items (by `itemID`). Feed items are returned like any other.
pub fn load_items(
    db: &dyn SqlBackend,
    lk: &Lookups,
    ids: &[i64],
) -> CoreResult<HashMap<i64, LoadedItem>> {
    let mut out = HashMap::with_capacity(ids.len());
    load_items_chunked(db, lk, ids, |chunk| {
        for item in chunk {
            out.insert(item.item_id, item);
        }
        Ok(())
    })?;
    Ok(out)
}

fn load_chunk(
    db: &dyn SqlBackend,
    lk: &Lookups,
    ids: &[i64],
) -> CoreResult<Vec<LoadedItem>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ph = placeholders(ids.len());
    let params: Vec<SqlValue> = ids.iter().map(|&id| SqlValue::Integer(id)).collect();
    let q = |sql: &str| -> CoreResult<Vec<SqlRow>> {
        db.query_rows(&sql.replace("{IDS}", &ph), &params)
    };

    let base = q(
        "SELECT itemID, itemTypeID, dateAdded, dateModified, clientDateModified, key, version, synced, clientVersion FROM items WHERE itemID IN ({IDS})",
    )?;
    let deleted: HashSet<i64> = q("SELECT itemID FROM deletedItems WHERE itemID IN ({IDS})")?
        .into_iter()
        .filter_map(|r| r.get_i64("itemID"))
        .collect();
    let fields = group_rows(
        q("SELECT d.itemID, d.fieldID, v.value FROM itemData d JOIN itemDataValues v ON v.valueID = d.valueID WHERE d.itemID IN ({IDS})")?,
        "itemID",
    );
    let creators = group_rows(
        q(
            "SELECT ic.itemID, ic.creatorTypeID, c.firstName, c.lastName, c.fieldMode
             FROM itemCreators ic JOIN creators c ON c.creatorID = ic.creatorID
             WHERE ic.itemID IN ({IDS}) ORDER BY ic.itemID, ic.orderIndex",
        )?,
        "itemID",
    );
    let tags = group_rows(
        q(
            "SELECT it.itemID, t.name, it.type FROM itemTags it JOIN tags t ON t.tagID = it.tagID WHERE it.itemID IN ({IDS}) ORDER BY it.itemID, t.name",
        )?,
        "itemID",
    );
    let colls = group_rows(
        q(
            "SELECT ci.itemID, c.key FROM collectionItems ci JOIN collections c ON c.collectionID = ci.collectionID WHERE ci.itemID IN ({IDS})",
        )?,
        "itemID",
    );
    let rels = group_rows(
        q(
            "SELECT ir.itemID, rp.predicate, ir.object FROM itemRelations ir JOIN relationPredicates rp ON rp.predicateID = ir.predicateID WHERE ir.itemID IN ({IDS}) ORDER BY ir.itemID, rp.predicate, ir.object",
        )?,
        "itemID",
    );
    let pubs: HashSet<i64> = db
        .query_rows(
            &"SELECT itemID FROM publicationsItems WHERE itemID IN ({IDS})".replace("{IDS}", &ph),
            &params,
        )
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| r.get_i64("itemID"))
        .collect();

    let notes: HashMap<i64, SqlRow> =
        q("SELECT itemID, parentItemID, note, title FROM itemNotes WHERE itemID IN ({IDS})")?
            .into_iter()
            .filter_map(|r| r.get_i64("itemID").map(|id| (id, r)))
            .collect();
    let atts: HashMap<i64, LoadedAttachmentRow> = q(
        "SELECT itemID, parentItemID, linkMode, contentType, charsetID, path, syncState, storageModTime, storageHash FROM itemAttachments WHERE itemID IN ({IDS})",
    )?
    .into_iter()
    .filter_map(|r| {
        let id = r.get_i64("itemID")?;
        Some((
            id,
            LoadedAttachmentRow {
                item_id: id,
                parent_item_id: r.get_i64("parentItemID"),
                link_mode: r.get_i64("linkMode"),
                content_type: r.get_str("contentType").map(str::to_owned),
                charset_id: r.get_i64("charsetID"),
                path: r.get_str("path").map(str::to_owned),
                sync_state: r.get_i64("syncState"),
                storage_mod_time: r.get_i64("storageModTime"),
                storage_hash: r.get_str("storageHash").map(str::to_owned),
            },
        ))
    })
    .collect();
    let anns: HashMap<i64, SqlRow> = q(
        "SELECT itemID, parentItemID, type, authorName, text, comment, color, pageLabel, sortIndex, position, isExternal FROM itemAnnotations WHERE itemID IN ({IDS})",
    )?
    .into_iter()
    .filter_map(|r| r.get_i64("itemID").map(|id| (id, r)))
    .collect();

    let mut parent_ids: HashSet<i64> = HashSet::new();
    for r in notes.values() {
        if let Some(pid) = r.get_i64("parentItemID") {
            parent_ids.insert(pid);
        }
    }
    for r in atts.values() {
        if let Some(pid) = r.parent_item_id {
            parent_ids.insert(pid);
        }
    }
    for r in anns.values() {
        if let Some(pid) = r.get_i64("parentItemID") {
            parent_ids.insert(pid);
        }
    }

    let mut parent_key_map: HashMap<i64, String> = HashMap::new();
    if !parent_ids.is_empty() {
        let pids: Vec<i64> = parent_ids.into_iter().collect();
        for part in pids.chunks(CHUNK) {
            let pph = placeholders(part.len());
            let pparams: Vec<SqlValue> = part.iter().map(|&id| SqlValue::Integer(id)).collect();
            for r in db.query_rows(
                &format!("SELECT itemID, key FROM items WHERE itemID IN ({pph})"),
                &pparams,
            )? {
                if let (Some(id), Some(k)) = (r.get_i64("itemID"), r.get_str("key")) {
                    parent_key_map.insert(id, k.to_owned());
                }
            }
        }
    }

    let mut out = Vec::with_capacity(base.len());
    for r in base {
        let Some(item_id) = r.get_i64("itemID") else {
            continue;
        };
        let item_type_id = r.get_i64("itemTypeID").unwrap_or(0);
        let type_name = lk
            .type_name
            .get(&item_type_id)
            .cloned()
            .unwrap_or_else(|| format!("type{item_type_id}"));
        let key = r.get_str("key").unwrap_or("").to_owned();
        let version = r.get_i64("version").unwrap_or(0);
        let synced = r.get_i64("synced") == Some(1);
        let client_version = r.get_i64("clientVersion").unwrap_or(0);
        let date_added = r.get_str("dateAdded").unwrap_or("").to_owned();
        let date_modified = r.get_str("dateModified").unwrap_or("").to_owned();
        let client_date_modified = r.get_str("clientDateModified").unwrap_or("").to_owned();

        let n = notes.get(&item_id);
        let a = atts.get(&item_id);
        let an = anns.get(&item_id);
        let parent_id = n
            .and_then(|row| row.get_i64("parentItemID"))
            .or_else(|| a.and_then(|row| row.parent_item_id))
            .or_else(|| an.and_then(|row| row.get_i64("parentItemID")));
        let p_key = parent_id.and_then(|pid| parent_key_map.get(&pid).cloned());

        let tag_list: Vec<(String, i64)> = tags
            .get(&item_id)
            .map(|rows| {
                rows.iter()
                    .filter_map(|t| {
                        Some((
                            t.get_str("name")?.to_owned(),
                            t.get_i64("type").unwrap_or(0),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();

        if let Some(an_row) = an {
            let ann = LoadedAnnotation {
                input: AnnotationInput {
                    key: key.clone(),
                    annotation_type: an_row.get_i64("type").unwrap_or(0),
                    author_name: an_row.get_str("authorName").map(str::to_owned),
                    text: an_row.get_str("text").map(str::to_owned),
                    comment: an_row.get_str("comment").map(str::to_owned),
                    color: an_row.get_str("color").map(str::to_owned),
                    page_label: an_row.get_str("pageLabel").map(str::to_owned),
                    sort_index: an_row.get_str("sortIndex").unwrap_or("").to_owned(),
                    position: an_row.get_str("position").unwrap_or("").to_owned(),
                    tags: tag_list,
                    date_modified: to_iso(Some(&date_modified)),
                    is_external: an_row.get_i64("isExternal") == Some(1),
                },
                parent_id: an_row.get_i64("parentItemID").unwrap_or(0),
                parent_key: p_key.clone(),
            };
            out.push(LoadedItem {
                item_id,
                key,
                type_name,
                version,
                synced,
                client_version,
                date_added,
                date_modified,
                client_date_modified,
                deleted: deleted.contains(&item_id),
                parent_id,
                parent_key: p_key,
                input: None,
                annotation: Some(ann),
                att_row: None,
            });
            continue;
        }

        let mut field_map = BTreeMap::new();
        if let Some(frows) = fields.get(&item_id) {
            for d in frows {
                let Some(fid) = d.get_i64("fieldID") else {
                    continue;
                };
                let Some(fname) = lk.field_name.get(&fid) else {
                    continue;
                };
                let Some(val) = d.get("value").and_then(sql_val_to_string) else {
                    continue;
                };
                if val.is_empty() {
                    continue;
                }
                field_map.insert(fname.clone(), val);
            }
        }

        let creator_list: Vec<Creator> = creators
            .get(&item_id)
            .map(|crows| {
                crows
                    .iter()
                    .map(|c| {
                        let ctid = c.get_i64("creatorTypeID").unwrap_or(1);
                        let creator_type = lk
                            .creator_type_name
                            .get(&ctid)
                            .cloned()
                            .unwrap_or_else(|| "author".to_owned());
                        let field_mode = c.get_i64("fieldMode").unwrap_or(0);
                        if field_mode == 1 {
                            Creator {
                                creator_type,
                                first_name: None,
                                last_name: None,
                                name: Some(c.get_str("lastName").unwrap_or("").to_owned()),
                            }
                        } else {
                            Creator {
                                creator_type,
                                first_name: Some(c.get_str("firstName").unwrap_or("").to_owned()),
                                last_name: Some(c.get_str("lastName").unwrap_or("").to_owned()),
                                name: None,
                            }
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut relations: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(rrows) = rels.get(&item_id) {
            for rel in rrows {
                if let (Some(pred), Some(obj)) = (rel.get_str("predicate"), rel.get_str("object")) {
                    relations
                        .entry(pred.to_owned())
                        .or_default()
                        .push(obj.to_owned());
                }
            }
        }

        let collections: Vec<String> = colls
            .get(&item_id)
            .map(|crows| {
                crows
                    .iter()
                    .filter_map(|c| c.get_str("key").map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        let att_input = a.map(|att| AttachmentInput {
            link_mode: att.link_mode.unwrap_or(0),
            content_type: att.content_type.clone(),
            charset: att
                .charset_id
                .and_then(|cid| lk.charset_name.get(&cid).cloned())
                .unwrap_or_default(),
            raw_path: att.path.clone(),
            storage_hash: att.storage_hash.clone(),
            storage_mod_time: att.storage_mod_time,
            filename: None,
            resolved_path: None,
        });

        let input = ItemInput {
            key: key.clone(),
            version,
            item_type: type_name.clone(),
            parent_key: p_key.clone(),
            fields: field_map,
            creators: creator_list,
            tags: tag_list,
            collections,
            relations,
            date_added: to_iso(Some(&date_added)),
            date_modified: to_iso(Some(&date_modified)),
            note_text: n.and_then(|row| row.get_str("note").map(str::to_owned)),
            in_publications: pubs.contains(&item_id),
            attachment: att_input,
        };

        out.push(LoadedItem {
            item_id,
            key,
            type_name,
            version,
            synced,
            client_version,
            date_added,
            date_modified,
            client_date_modified,
            deleted: deleted.contains(&item_id),
            parent_id,
            parent_key: p_key,
            input: Some(input),
            annotation: None,
            att_row: a.cloned(),
        });
    }

    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// index.ts factories (native)
// ---------------------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub fn create_zotero_reader(
    data_dir: Option<&str>,
    mut opts: crate::zotero_db::names::ZoteroDbOptions,
) -> crate::zotero_db::reader::ZoteroDbReader {
    if let Some(d) = data_dir.filter(|s| !s.is_empty()) {
        opts.data_dir = Some(d.to_owned());
    }
    crate::zotero_db::reader::ZoteroDbReader::new(opts)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn create_zotero_writer(
    data_dir: Option<&str>,
    mut opts: crate::zotero_db::names::ZoteroDbOptions,
) -> crate::zotero_db::writer::ZoteroDbWriter {
    if let Some(d) = data_dir.filter(|s| !s.is_empty()) {
        opts.data_dir = Some(d.to_owned());
    }
    crate::zotero_db::writer::ZoteroDbWriter::new(opts)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn create_zotero_backends(
    data_dir: Option<&str>,
    opts: crate::zotero_db::names::ZoteroDbOptions,
) -> (
    crate::zotero_db::reader::ZoteroDbReader,
    crate::zotero_db::writer::ZoteroDbWriter,
) {
    (
        create_zotero_reader(data_dir, opts.clone()),
        create_zotero_writer(data_dir, opts),
    )
}
