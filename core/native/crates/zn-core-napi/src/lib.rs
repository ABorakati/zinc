use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use napi::bindgen_prelude::{Buffer, Error, Result};
#[cfg(feature = "onnx-ort")]
use napi::bindgen_prelude::{AsyncTask, Env, Task};
use napi_derive::napi;
use serde::Deserialize;
use serde_json::{Value, json};
use zn_core::db::items::{ExtraFilter, ListOptions};
use zn_core::db::rusqlite_backend::RusqliteBackend;
use zn_core::error::CoreError;
use zn_core::traits::{SqlBackend, SqlValue};

#[napi(object)]
pub struct SchemaFieldInput {
    pub field: String,
    pub base_field: Option<String>,
}

#[napi(object)]
pub struct SchemaCreatorInput {
    pub creator_type: String,
    pub primary: Option<bool>,
}

#[napi(object)]
pub struct SchemaItemTypeInput {
    pub item_type: String,
    pub fields: Vec<SchemaFieldInput>,
    pub creator_types: Vec<SchemaCreatorInput>,
}

fn map_core_err(err: CoreError) -> Error {
    match err {
        CoreError::Http { status, message, .. } => {
            Error::from_reason(format!("__ZN_HTTP__:{status}:{message}"))
        }
        CoreError::InvalidInput(msg) => Error::from_reason(format!("__ZN_HTTP__:400:{msg}")),
        other => Error::from_reason(other.to_string()),
    }
}

/// Kept for backwards compatibility; `zn-core` embeds `schema.json` directly.
#[napi(catch_unwind)]
pub fn init_schema(_item_types: Vec<SchemaItemTypeInput>) {
    let _ = zn_core::schema::schema_version();
}

#[napi(catch_unwind)]
pub fn get_schema_json() -> Result<String> {
    serde_json::to_string(zn_core::schema::get_schema()).map_err(|e| Error::from_reason(e.to_string()))
}

// ---- Phase 0 & 1: IO importers, exporters, detection ------------------------

#[napi(catch_unwind)]
pub fn parse_endnote_xml_json(xml: String) -> String {
    zn_core::io::endnote::parse_endnote_xml_json(&xml)
}

#[napi(catch_unwind)]
pub fn parse_mods_json(xml: String) -> String {
    zn_core::io::mods::parse_mods_json(&xml)
}

#[napi(catch_unwind)]
pub fn parse_nbib_json(text: String) -> String {
    zn_core::io::pubmed::parse_nbib_json(&text)
}

#[napi(catch_unwind)]
pub fn parse_ris_json(text: String) -> String {
    zn_core::io::ris::parse_ris_json(&text)
}

#[napi(catch_unwind)]
pub fn parse_zotero_rdf_json(xml: String) -> String {
    zn_core::io::rdf::parse_zotero_rdf_json(&xml)
}

#[napi(catch_unwind)]
pub fn parse_bibtex_json(text: String) -> String {
    zn_core::io::bibtex::parse_bibtex_json(&text)
}

#[napi(catch_unwind)]
pub fn parse_csl_json(text: String) -> String {
    zn_core::io::csljson::parse_csl_json(&text)
}

#[napi(catch_unwind)]
pub fn detect_format(text: String) -> Option<String> {
    zn_core::io::detect::detect_format(&text).map(str::to_owned)
}

#[napi(catch_unwind)]
pub fn to_latex(input: String) -> String {
    zn_core::io::export::to_latex(&input)
}

#[napi(catch_unwind)]
pub fn export_items_json(format: String, items_json: String, opts_json: Option<String>) -> Result<String> {
    zn_core::io::export::export_items_json(&format, &items_json, opts_json.as_deref())
        .map_err(|e| Error::from_reason(e.to_string()))
}

// ---- Phase 1: Better BibTeX -------------------------------------------------

#[napi(catch_unwind)]
pub fn bbt_parse_formula_json(source: String) -> String {
    zn_core::bbt::formula::parse_formula_json(&source)
}

#[napi(catch_unwind)]
pub fn bbt_evaluate_formula_json(source: String, item_json: String, settings_json: String) -> String {
    zn_core::bbt::formula::evaluate_formula_json(&source, &item_json, &settings_json)
}

#[napi(catch_unwind)]
pub fn bbt_generate_citekey_json(item_json: String, settings_json: String) -> String {
    zn_core::bbt::formula::generate_citekey_json(&item_json, &settings_json)
}

#[napi(catch_unwind)]
pub fn bbt_export_json(format: String, items_json: String, settings_json: String) -> String {
    zn_core::bbt::export_bibtex::export_bbt_json(&format, &items_json, &settings_json)
}

// ---- Phase 1: References, identifiers, venue, dates, version ----------------

#[napi(catch_unwind)]
pub fn parse_bibliography_json(text: String) -> String {
    zn_core::references::parse::parse_bibliography_json(&text)
}

#[napi(catch_unwind)]
pub fn parse_identifiers_json(text: String) -> String {
    zn_core::additems::identifiers::parse_identifiers_json(&text)
}

#[napi(catch_unwind)]
pub fn venue_of_json(data_json: String, item_type: Option<String>) -> String {
    zn_core::util::venue::venue_of_json(&data_json, item_type.as_deref())
}

#[napi(catch_unwind)]
pub fn preprint_server_json(data_json: String) -> String {
    zn_core::util::venue::preprint_server_json(&data_json)
}

#[napi(catch_unwind)]
pub fn zotero_str_to_multipart(input: String, current_year: i32) -> String {
    zn_core::zotero_db::date::str_to_multipart(&input, current_year)
}

#[napi(catch_unwind)]
pub fn compare_versions(a: String, b: String) -> Result<i32> {
    zn_core::util::version::compare_versions(&a, &b).map_err(|e| Error::from_reason(e.to_string()))
}

// ---- Phase 1: Pure-Rust hayro PDF & HTML text extraction --------------------

#[napi(catch_unwind)]
pub fn extract_pdf_text_json(bytes: Buffer, max_pages: Option<u32>, max_chars: Option<u32>) -> Result<String> {
    zn_core::extract::pdf_hayro::extract_pdf_text_json(
        bytes.as_ref(),
        max_pages.map(|n| n as usize),
        max_chars.map(|n| n as usize),
    )
    .map_err(|e| Error::from_reason(e.to_string()))
}

#[napi(catch_unwind)]
pub fn extract_html_text_json(html: String, max_chars: Option<u32>) -> String {
    zn_core::extract::html::extract_html_text_json(&html, max_chars.map(|n| n as usize))
}

// ---- Phase 2/3: Coarse DB-backed N-API handle (`NativeDb`) ------------------

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListOptsInput {
    library: Option<i64>,
    collection: Option<String>,
    tag: Option<String>,
    q: Option<String>,
    sort: Option<String>,
    dir: Option<String>,
    then: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    search: Option<String>,
    qmode: Option<String>,
    #[serde(default)]
    unfiled: bool,
    #[serde(default)]
    publications: bool,
    #[serde(default)]
    trash: bool,
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default)]
    include: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportDbInput {
    format: String,
    #[serde(default)]
    keys: Option<Vec<String>>,
    #[serde(default)]
    collection_key: Option<String>,
    #[serde(default)]
    library: Option<i64>,
    #[serde(default)]
    include_notes: bool,
}

fn build_list_options(db: &RusqliteBackend, input: ListOptsInput) -> std::result::Result<ListOptions, CoreError> {
    let extra_filter = if let Some(search_key) = input.search.as_deref().filter(|s| !s.is_empty()) {
        let saved = zn_core::searches::store::get_saved_search(db, search_key)?
            .ok_or_else(|| CoreError::http(404, "saved search not found"))?;
        let def = zn_core::searches::types::SearchDefinition {
            conditions: saved.conditions,
            options: saved.options,
        };
        let compiled = zn_core::searches::eval::compile_search_now(db, &def)?;
        Some(ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        })
    } else {
        None
    };

    Ok(ListOptions {
        library: input.library,
        collection: input.collection,
        tag: input.tag,
        tags: None,
        q: input.q,
        sort: input.sort,
        dir: input.dir,
        then: input.then,
        limit: input.limit,
        offset: input.offset,
        unfiled: input.unfiled,
        publications: input.publications,
        trash: input.trash,
        fields: input.fields,
        include: input.include,
        qmode: input.qmode,
        extra_filter,
    })
}

fn collection_subtree_keys(db: &dyn SqlBackend, root: &str) -> std::result::Result<Vec<String>, CoreError> {
    let rows = db.query_rows(
        "WITH RECURSIVE c(key) AS (SELECT key FROM collections WHERE key = ?1
           UNION SELECT k.key FROM collections k JOIN c ON k.parent_key = c.key)
         SELECT key FROM c",
        &[SqlValue::Text(root.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

fn gather_and_export_db(db: &RusqliteBackend, req: &ExportDbInput) -> std::result::Result<Value, CoreError> {
    use zn_core::io::export::{
        ExportItemInput, ExportOptionsInput, RdfAttachmentInput, RdfCollectionInput, export_items_direct,
    };

    const REGULAR: &str = "i.item_type NOT IN ('note', 'attachment', 'annotation')";
    let keys: Vec<String> = if let Some(ref req_keys) = req.keys
        && !req_keys.is_empty()
    {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for k in req_keys {
            if !seen.insert(k.as_str()) {
                continue;
            }
            let rows = db.query_rows(
                &format!("SELECT key, parent_key FROM items i WHERE key = ? AND {REGULAR}"),
                &[SqlValue::Text(k.clone())],
            )?;
            if let Some(r) = rows.first()
                && r.get_str("parent_key").is_none()
                && let Some(key) = r.get_str("key")
            {
                out.push(key.to_owned());
            }
        }
        out
    } else if let Some(ref coll) = req.collection_key {
        let ckeys = collection_subtree_keys(db, coll)?;
        if ckeys.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
        let ckeys_json = serde_json::to_string(&ckeys)?;
        let rows = db.query_rows(
            &format!(
                "SELECT DISTINCT i.key, i.date_added FROM collection_items ci JOIN items i ON i.key = ci.item_key
                 WHERE ci.collection_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0 AND i.parent_key IS NULL AND {REGULAR}
                 ORDER BY i.date_added, i.key"
            ),
            &[SqlValue::Text(ckeys_json)],
        )?;
        rows.into_iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect()
    } else {
        let lib = req.library.unwrap_or(zn_core::db::libraries::USER_LIBRARY);
        let rows = db.query_rows(
            &format!(
                "SELECT i.key FROM items i WHERE i.deleted = 0 AND i.parent_key IS NULL AND i.library_id = ? AND {REGULAR} ORDER BY i.date_added, i.key"
            ),
            &[SqlValue::Integer(lib)],
        )?;
        rows.into_iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect()
    };

    let keys_json = serde_json::to_string(&keys)?;

    // Batch-fetch item JSON blobs in one SQL query (eliminates N per-item round-trips).
    let mut data_by_item: HashMap<String, String> = HashMap::with_capacity(keys.len());
    for r in db.query_rows(
        "SELECT key, data FROM items WHERE key IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if let (Some(k), Some(d)) = (r.get_str("key"), r.get_str("data")) {
            data_by_item.insert(k.to_owned(), d.to_owned());
        }
    }

    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    let mut auto_tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows(
        "SELECT item_key, tag, type FROM item_tags WHERE item_key IN (SELECT value FROM json_each(?)) ORDER BY item_key, tag COLLATE NOCASE",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if let (Some(ik), Some(tag)) = (r.get_str("item_key"), r.get_str("tag")) {
            tags_by_item.entry(ik.to_owned()).or_default().push(tag.to_owned());
            if r.get_i64("type") == Some(1) {
                auto_tags_by_item.entry(ik.to_owned()).or_default().push(tag.to_owned());
            }
        }
    }

    let mut links_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows(
        "SELECT i.parent_key AS parent_key, a.link_mode, a.url FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE i.parent_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0 ORDER BY i.parent_key, i.date_added, i.key",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if r.get_str("link_mode") == Some("linked_url")
            && let (Some(pk), Some(url)) = (r.get_str("parent_key"), r.get_str("url"))
            && !url.is_empty()
        {
            links_by_item.entry(pk.to_owned()).or_default().push(url.to_owned());
        }
    }

    let mut notes_by_item: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    if req.include_notes {
        for nr in db.query_rows(
            "SELECT parent_key, data FROM items WHERE parent_key IN (SELECT value FROM json_each(?)) AND item_type = 'note' AND deleted = 0 ORDER BY parent_key, date_added, key",
            &[SqlValue::Text(keys_json)],
        )? {
            if let (Some(pk), Some(ds)) = (nr.get_str("parent_key"), nr.get_str("data"))
                && let Ok(nv) = serde_json::from_str::<Value>(ds)
                && let Some(raw_note) = nv.get("note").and_then(Value::as_str)
            {
                let entry = notes_by_item.entry(pk.to_owned()).or_default();
                if !raw_note.is_empty() {
                    entry.1.push(raw_note.to_owned());
                }
                let plain = zn_core::extract::html::strip_html(raw_note);
                if !plain.is_empty() {
                    entry.0.push(plain);
                }
            }
        }
    }

    let mut items_in: Vec<ExportItemInput> = Vec::with_capacity(keys.len());
    for key in &keys {
        let Some(data_str) = data_by_item.remove(key) else {
            continue;
        };
        let Value::Object(data) = serde_json::from_str::<Value>(&data_str)? else {
            continue;
        };
        let tags = tags_by_item.remove(key).unwrap_or_default();
        let auto_tags = auto_tags_by_item.remove(key).unwrap_or_default();
        let (notes, note_html) = notes_by_item.remove(key).unwrap_or_default();
        let links = links_by_item.remove(key).unwrap_or_default();
        let attachments = if links.is_empty() {
            None
        } else {
            Some(
                links
                    .iter()
                    .map(|url| RdfAttachmentInput {
                        url: Some(url.clone()),
                        ..Default::default()
                    })
                    .collect(),
            )
        };
        items_in.push(ExportItemInput {
            data,
            tags,
            notes,
            files: Vec::new(),
            links,
            auto_tags,
            note_html: if note_html.is_empty() { None } else { Some(note_html) },
            attachments,
        });
    }

    let mut opts = ExportOptionsInput::default();
    if req.format == "rdf" && req.keys.as_ref().is_none_or(Vec::is_empty) {
        let all_cols = db.query_rows(
            "SELECT key, name, parent_key, library_id FROM collections",
            &[],
        )?;
        let in_scope: HashSet<String> = if let Some(ref coll) = req.collection_key {
            collection_subtree_keys(db, coll)?.into_iter().collect()
        } else {
            let lib = req.library.unwrap_or(zn_core::db::libraries::USER_LIBRARY);
            all_cols
                .iter()
                .filter(|r| r.get_i64("library_id") == Some(lib))
                .filter_map(|r| r.get_str("key").map(str::to_owned))
                .collect()
        };
        let key_set: HashSet<&str> = keys.iter().map(String::as_str).collect();
        let mut members: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in db.query_rows("SELECT collection_key, item_key FROM collection_items", &[])? {
            if let (Some(ck), Some(ik)) = (r.get_str("collection_key"), r.get_str("item_key"))
                && key_set.contains(ik)
            {
                members.entry(ck.to_owned()).or_default().push(ik.to_owned());
            }
        }
        let mut rdf_cols = Vec::new();
        for r in &all_cols {
            let Some(k) = r.get_str("key") else { continue };
            if !in_scope.contains(k) {
                continue;
            }
            let pk = r
                .get_str("parent_key")
                .filter(|p| in_scope.contains(*p))
                .map(str::to_owned);
            rdf_cols.push(RdfCollectionInput {
                key: k.to_owned(),
                name: r.get_str("name").unwrap_or("").to_owned(),
                parent_key: pk,
                item_keys: members.remove(k).unwrap_or_default(),
            });
        }
        opts.collections = Some(rdf_cols);
    }

    let text = export_items_direct(&req.format, &items_in, &opts)?;
    Ok(json!({
        "text": text,
        "count": items_in.len(),
    }))
}

fn fnv1a_base36(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if h == 0 {
        return "0".to_owned();
    }
    let mut buf = [0u8; 16];
    let mut i = buf.len();
    let mut x = h;
    while x > 0 {
        i -= 1;
        buf[i] = DIGITS[(x % 36) as usize];
        x /= 36;
    }
    String::from_utf8_lossy(&buf[i..]).into_owned()
}

fn bbt_data_hash(data: &Value) -> String {
    let Some(map) = data.as_object() else {
        return fnv1a_base36(b"{}");
    };
    let mut stripped = serde_json::Map::with_capacity(map.len());
    for (k, v) in map {
        if matches!(
            k.as_str(),
            "dateModified" | "version" | "tags" | "collections" | "relations" | "deleted" | "inPublications"
        ) {
            continue;
        }
        stripped.insert(k.clone(), v.clone());
    }
    let bytes = serde_json::to_vec(&Value::Object(stripped)).unwrap_or_default();
    fnv1a_base36(&bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BbtBatchMode {
    Backfill,
    Refresh,
    FlushDirty,
}

fn run_bbt_batch_keys(
    db: &RusqliteBackend,
    settings: &zn_core::bbt::types::BbtSettings,
    formula_version: &str,
    mode: BbtBatchMode,
    only_keys: Option<&[String]>,
) -> std::result::Result<u32, CoreError> {
    // Respect read-only connections (PRAGMA query_only = 1).
    if db
        .query_rows("PRAGMA query_only", &[])
        .ok()
        .and_then(|r| r.first().and_then(|x| x.get_i64("query_only")))
        == Some(1)
    {
        return Ok(0);
    }

    if mode == BbtBatchMode::FlushDirty {
        let has_dirty = db
            .query_rows("SELECT 1 AS x FROM bbt_dirty LIMIT 1", &[])?
            .first()
            .is_some();
        if !has_dirty {
            return Ok(0);
        }
    }

    let compiled = zn_core::bbt::formula::compile(&settings.citekey_format)
        .map_err(|e| CoreError::http(400, e.message))?;
    let cfg = zn_core::bbt::formula::formula_config_from_settings(settings);
    let case_insensitive = settings.key_case_insensitive;

    db.begin_transaction()?;
    let res: std::result::Result<u32, CoreError> = (|| {
        if mode == BbtBatchMode::Refresh {
            if let Some(keys) = only_keys {
                let keys_json = serde_json::to_string(keys)?;
                db.execute(
                    "DELETE FROM bbt_keys WHERE pinned = 0 AND item_key IN (SELECT value FROM json_each(?))",
                    &[SqlValue::Text(keys_json)],
                )?;
            } else {
                db.execute("DELETE FROM bbt_keys WHERE pinned = 0", &[])?;
            }
        }

        // Load all active citation keys per library into memory once -> O(1) collision checks.
        // Map: library_id -> (norm_key -> set of item_keys currently holding it) so self-collisions are handled accurately.
        let mut taken_by_lib: HashMap<i64, HashMap<String, HashSet<String>>> = HashMap::new();
        for r in db.query_rows(
            "SELECT k.item_key, k.key, COALESCE(i.library_id, 1) AS library_id FROM bbt_keys k JOIN items i ON i.key = k.item_key WHERE i.deleted = 0",
            &[],
        )? {
            if let (Some(ik), Some(ck)) = (r.get_str("item_key"), r.get_str("key")) {
                let lib = r.get_i64("library_id").unwrap_or(1);
                let norm = if case_insensitive {
                    ck.to_ascii_lowercase()
                } else {
                    ck.to_owned()
                };
                taken_by_lib
                    .entry(lib)
                    .or_default()
                    .entry(norm)
                    .or_default()
                    .insert(ik.to_owned());
            }
        }

        let is_taken = |map: &HashMap<String, HashSet<String>>, cand: &str, self_key: &str| -> bool {
            let norm = if case_insensitive {
                cand.to_ascii_lowercase()
            } else {
                cand.to_owned()
            };
            map.get(&norm)
                .is_some_and(|holders| holders.iter().any(|h| h != self_key))
        };

        const REGULAR: &str = "i.parent_key IS NULL AND i.item_type NOT IN ('note', 'attachment', 'annotation')";
        let rows = match mode {
            BbtBatchMode::FlushDirty => db.query_rows(
                "SELECT d.item_key AS key, i.item_type, i.parent_key, i.deleted, COALESCE(i.library_id, 1) AS library_id, i.data,
                        k.key AS cur_key, k.pinned AS cur_pinned, k.formula AS cur_formula, k.data_hash AS cur_hash
                 FROM bbt_dirty d
                 LEFT JOIN items i ON i.key = d.item_key
                 LEFT JOIN bbt_keys k ON k.item_key = d.item_key
                 ORDER BY i.date_added, i.rowid, d.item_key",
                &[],
            )?,
            BbtBatchMode::Refresh => {
                if let Some(keys) = only_keys {
                    let keys_json = serde_json::to_string(keys)?;
                    db.query_rows(
                        &format!(
                            "SELECT i.key, i.item_type, i.parent_key, i.deleted, COALESCE(i.library_id, 1) AS library_id, i.data
                             FROM items i WHERE i.key IN (SELECT value FROM json_each(?)) AND {REGULAR}
                             ORDER BY i.date_added, i.rowid"
                        ),
                        &[SqlValue::Text(keys_json)],
                    )?
                } else {
                    db.query_rows(
                        &format!(
                            "SELECT i.key, i.item_type, i.parent_key, i.deleted, COALESCE(i.library_id, 1) AS library_id, i.data
                             FROM items i WHERE {REGULAR} ORDER BY i.date_added, i.rowid"
                        ),
                        &[],
                    )?
                }
            }
            BbtBatchMode::Backfill => db.query_rows(
                &format!(
                    "SELECT i.key, i.item_type, i.parent_key, i.deleted, COALESCE(i.library_id, 1) AS library_id, i.data
                     FROM items i LEFT JOIN bbt_keys k ON k.item_key = i.key
                     WHERE k.item_key IS NULL AND {REGULAR}
                     ORDER BY i.date_added, i.rowid"
                ),
                &[],
            )?,
        };

        let mut count: u32 = 0;
        for r in &rows {
            let Some(item_key) = r.get_str("key") else {
                continue;
            };
            let item_type = r.get_str("item_type");
            let parent_key = r.get_str("parent_key");
            let data_str = r.get_str("data");
            let is_non_regular = data_str.is_none()
                || parent_key.is_some()
                || matches!(item_type, Some("note" | "attachment" | "annotation") | None);

            if is_non_regular {
                db.execute("DELETE FROM bbt_keys WHERE item_key = ?", &[SqlValue::Text(item_key.to_owned())])?;
                if mode == BbtBatchMode::FlushDirty {
                    db.execute("DELETE FROM bbt_dirty WHERE item_key = ?", &[SqlValue::Text(item_key.to_owned())])?;
                }
                count += 1;
                continue;
            }

            let deleted = r.get_i64("deleted").unwrap_or(0) != 0;
            let lib = r.get_i64("library_id").unwrap_or(1);
            let data: Value = serde_json::from_str(data_str.unwrap())?;
            let hash = bbt_data_hash(&data);
            let pin = zn_core::bbt::formula::pinned_key_of(&data);

            // Remove previous held key from in-memory index if updating this item.
            if let Some(old_key) = r.get_str("cur_key")
                && let Some(lib_map) = taken_by_lib.get_mut(&lib)
            {
                let old_norm = if case_insensitive {
                    old_key.to_ascii_lowercase()
                } else {
                    old_key.to_owned()
                };
                if let Some(set) = lib_map.get_mut(&old_norm) {
                    set.remove(item_key);
                }
            }

            if !pin.is_empty() {
                if !deleted {
                    let norm = if case_insensitive {
                        pin.to_ascii_lowercase()
                    } else {
                        pin.clone()
                    };
                    taken_by_lib
                        .entry(lib)
                        .or_default()
                        .entry(norm)
                        .or_default()
                        .insert(item_key.to_owned());
                }
                db.execute(
                    "INSERT INTO bbt_keys(item_key, key, pinned, formula, data_hash, updated)
                     VALUES(?1, ?2, 1, '', ?3, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
                     ON CONFLICT(item_key) DO UPDATE SET key = excluded.key, pinned = 1, formula = '',
                       data_hash = excluded.data_hash, updated = excluded.updated",
                    &[
                        SqlValue::Text(item_key.to_owned()),
                        SqlValue::Text(pin),
                        SqlValue::Text(hash),
                    ],
                )?;
                if mode == BbtBatchMode::FlushDirty {
                    db.execute("DELETE FROM bbt_dirty WHERE item_key = ?", &[SqlValue::Text(item_key.to_owned())])?;
                }
                count += 1;
                continue;
            }

            // In FlushDirty mode, preserve unchanged unpinned key unless it now clashes.
            if mode == BbtBatchMode::FlushDirty
                && r.get_i64("cur_pinned") == Some(0)
                && r.get_str("cur_hash") == Some(hash.as_str())
                && r.get_str("cur_formula") == Some(formula_version)
                && let Some(cur_key) = r.get_str("cur_key")
            {
                let lib_map = taken_by_lib.entry(lib).or_default();
                if deleted || !is_taken(lib_map, cur_key, item_key) {
                    if !deleted {
                        let norm = if case_insensitive {
                            cur_key.to_ascii_lowercase()
                        } else {
                            cur_key.to_owned()
                        };
                        lib_map.entry(norm).or_default().insert(item_key.to_owned());
                    }
                    db.execute("DELETE FROM bbt_dirty WHERE item_key = ?", &[SqlValue::Text(item_key.to_owned())])?;
                    count += 1;
                    continue;
                }
            }

            let generated = zn_core::bbt::formula::generate(&compiled, &data, &cfg)
                .map_err(|e| CoreError::http(400, e.message))?;
            let tpl = if zn_core::bbt::formula::valid_postfix(&generated.postfix.template) {
                generated.postfix.template.as_str()
            } else {
                "%(a)s"
            };
            let lib_map = taken_by_lib.entry(lib).or_default();
            let fallback = item_key.to_ascii_lowercase();
            let mark = zn_core::bbt::formula::MARK;
            let stripped: String = generated.text.chars().filter(|&c| c != mark).collect();
            let citekey = if stripped.is_empty() {
                let mut chosen = fallback.clone();
                for i in -1i32..100_000 {
                    let cand = if i < 0 {
                        fallback.clone()
                    } else {
                        format!("{fallback}{}", zn_core::bbt::formula::format_postfix("%(a)s", i as f64))
                    };
                    if !is_taken(lib_map, &cand, item_key) {
                        chosen = cand;
                        break;
                    }
                }
                chosen
            } else {
                let (prefix, suffix) = match generated.text.split_once(mark) {
                    Some((p, s)) => (p, s),
                    None => (generated.text.as_str(), ""),
                };
                let start_i: i64 = if generated.postfix.offset > 0 {
                    generated.postfix.offset as i64 - 1
                } else {
                    -1
                };
                let mut chosen = format!("{prefix}-{item_key}{suffix}");
                for guard in 0..100_000i64 {
                    let i = start_i + guard;
                    let cand = if i < 0 {
                        format!("{prefix}{suffix}")
                    } else {
                        let post = zn_core::bbt::formula::format_postfix(tpl, i as f64);
                        format!("{prefix}{post}{suffix}")
                    };
                    if !is_taken(lib_map, &cand, item_key) {
                        chosen = cand;
                        break;
                    }
                }
                chosen
            };
            if !deleted {
                let norm = if case_insensitive {
                    citekey.to_ascii_lowercase()
                } else {
                    citekey.clone()
                };
                lib_map.entry(norm).or_default().insert(item_key.to_owned());
            }
            db.execute(
                "INSERT INTO bbt_keys(item_key, key, pinned, formula, data_hash, updated)
                 VALUES(?1, ?2, 0, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
                 ON CONFLICT(item_key) DO UPDATE SET key = excluded.key, pinned = 0, formula = excluded.formula,
                   data_hash = excluded.data_hash, updated = excluded.updated",
                &[
                    SqlValue::Text(item_key.to_owned()),
                    SqlValue::Text(citekey),
                    SqlValue::Text(formula_version.to_owned()),
                    SqlValue::Text(hash),
                ],
            )?;
            if mode == BbtBatchMode::FlushDirty {
                db.execute("DELETE FROM bbt_dirty WHERE item_key = ?", &[SqlValue::Text(item_key.to_owned())])?;
            }
            count += 1;
        }
        Ok(count)
    })();
    match res {
        Ok(n) => {
            db.commit()?;
            Ok(n)
        }
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

#[napi]
pub struct NativeDb {
    inner: Mutex<Option<RusqliteBackend>>,
}

impl NativeDb {
    fn with_db<T>(&self, f: impl FnOnce(&RusqliteBackend) -> std::result::Result<T, CoreError>) -> Result<T> {
        // Recover from poisoning: a panic in one call must not fail every later call.
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(db) = guard.as_ref() else {
            return Err(Error::from_reason("NativeDb is closed"));
        };
        f(db).map_err(map_core_err)
    }
}

#[napi]
impl NativeDb {
    #[napi(factory, catch_unwind)]
    pub fn open(path: String) -> Result<Self> {
        let db = RusqliteBackend::open_existing(&path).map_err(map_core_err)?;
        Ok(Self {
            inner: Mutex::new(Some(db)),
        })
    }

    #[napi(catch_unwind)]
    pub fn close(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    #[napi(catch_unwind)]
    pub fn list_items_json(&self, opts_json: String) -> Result<String> {
        let input: ListOptsInput =
            serde_json::from_str(&opts_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| {
            let opts = build_list_options(db, input)?;
            let res = zn_core::db::items::list_items(db, &opts)?;
            serde_json::to_string(&res).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn list_item_groups_json(&self, by: String, dir: Option<String>, opts_json: String) -> Result<String> {
        let input: ListOptsInput =
            serde_json::from_str(&opts_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| {
            let opts = build_list_options(db, input)?;
            let res = zn_core::db::items::list_item_groups(db, &by, dir.as_deref(), &opts)?;
            serde_json::to_string(&res).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn item_index(&self, key: String, opts_json: String) -> Result<i64> {
        let input: ListOptsInput =
            serde_json::from_str(&opts_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| {
            let opts = build_list_options(db, input)?;
            zn_core::db::items::item_index(db, &key, &opts)
        })
    }

    #[napi(catch_unwind)]
    pub fn get_item_detail_json(&self, key: String) -> Result<Option<String>> {
        self.with_db(|db| {
            let Some(detail) = zn_core::db::items::get_item_detail(db, &key)? else {
                return Ok(None);
            };
            serde_json::to_string(&detail).map(Some).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn list_collections_json(&self, library: Option<i64>) -> Result<String> {
        self.with_db(|db| {
            let lib = library.unwrap_or(zn_core::db::libraries::USER_LIBRARY);
            let res = zn_core::db::collections::list_collections(db, lib)?;
            serde_json::to_string(&res).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn list_tags_json(&self, library: Option<i64>) -> Result<String> {
        self.with_db(|db| {
            let lib = library.unwrap_or(zn_core::db::libraries::USER_LIBRARY);
            let res = zn_core::db::tags::list_tags(db, lib)?;
            serde_json::to_string(&res).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn search_json(
        &self,
        query: String,
        limit: Option<i64>,
        offset: Option<i64>,
        library: Option<i64>,
    ) -> Result<String> {
        self.with_db(|db| {
            let res = zn_core::search::fts::search_items(
                db,
                &query,
                zn_core::search::fts::SearchOpts {
                    limit,
                    offset,
                    library,
                },
            )?;
            serde_json::to_string(&res).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn detect_duplicates_json(&self, include_summary: Option<bool>, library: Option<i64>) -> Result<String> {
        self.with_db(|db| {
            db.execute_batch(zn_core::migrations::DUPLICATES_SCHEMA_SQL)?;
            let res = zn_core::duplicates::detect_duplicates(
                db,
                zn_core::duplicates::DetectOptions {
                    include_summary: include_summary.unwrap_or(false),
                    library,
                },
            )?;
            serde_json::to_string(&res).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn export_db_json(&self, req_json: String) -> Result<String> {
        let req: ExportDbInput =
            serde_json::from_str(&req_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| {
            let out = gather_and_export_db(db, &req)?;
            serde_json::to_string(&out).map_err(CoreError::from)
        })
    }

    #[napi(catch_unwind)]
    pub fn flush_dirty_bbt_keys(&self, settings_json: String, formula_version: String) -> Result<u32> {
        let settings: zn_core::bbt::types::BbtSettings =
            serde_json::from_str(&settings_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| run_bbt_batch_keys(db, &settings, &formula_version, BbtBatchMode::FlushDirty, None))
    }

    #[napi(catch_unwind)]
    pub fn backfill_bbt_keys(&self, settings_json: String, formula_version: String) -> Result<u32> {
        let settings: zn_core::bbt::types::BbtSettings =
            serde_json::from_str(&settings_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| run_bbt_batch_keys(db, &settings, &formula_version, BbtBatchMode::Backfill, None))
    }

    #[napi(catch_unwind)]
    pub fn refresh_bbt_keys(
        &self,
        settings_json: String,
        formula_version: String,
        item_keys_json: Option<String>,
    ) -> Result<u32> {
        let settings: zn_core::bbt::types::BbtSettings =
            serde_json::from_str(&settings_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        let only_keys: Option<Vec<String>> = match item_keys_json {
            Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
                Some(serde_json::from_str(&s).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?)
            }
            _ => None,
        };
        self.with_db(|db| run_bbt_batch_keys(db, &settings, &formula_version, BbtBatchMode::Refresh, only_keys.as_deref()))
    }

    #[napi(catch_unwind)]
    pub fn route_api_json(&self, req_json: String) -> Result<Option<String>> {
        let req: zn_core::types::ApiRequest =
            serde_json::from_str(&req_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
        self.with_db(|db| {
            let Some(res) = zn_core::http::route_core_api(db, &req) else {
                return Ok(None);
            };
            serde_json::to_string(&res).map(Some).map_err(CoreError::from)
        })
    }
}

// ---- Native ONNX Runtime (zn-onnx / ort) ------------------------------------

#[cfg(feature = "onnx-ort")]
#[napi(object)]
pub struct OnnxTensorInput {
    pub name: String,
    pub r#type: String,
    pub dims: Vec<i64>,
    pub values: Vec<f64>,
}

#[cfg(feature = "onnx-ort")]
#[napi(object)]
pub struct OnnxTensorOutput {
    pub r#type: String,
    pub dims: Vec<i64>,
    pub values: Vec<f64>,
}

#[cfg(feature = "onnx-ort")]
#[napi(object)]
pub struct OnnxRunOutput {
    pub outputs: HashMap<String, OnnxTensorOutput>,
}

#[cfg(feature = "onnx-ort")]
fn parse_onnx_inputs(inputs: Vec<OnnxTensorInput>) -> Result<Vec<zn_onnx::OnnxInput>> {
    let mut parsed_inputs = Vec::with_capacity(inputs.len());
    for inp in inputs {
        let data = match inp.r#type.as_str() {
            "float32" => zn_onnx::OnnxTensorData::Float32(inp.values.into_iter().map(|v| v as f32).collect()),
            "int64" => zn_onnx::OnnxTensorData::Int64(inp.values.into_iter().map(|v| v as i64).collect()),
            "int32" => zn_onnx::OnnxTensorData::Int32(inp.values.into_iter().map(|v| v as i32).collect()),
            "bool" => zn_onnx::OnnxTensorData::Bool(inp.values.into_iter().map(|v| v != 0.0).collect()),
            other => {
                return Err(Error::from_reason(format!(
                    "__ZN_HTTP__:400:unsupported ONNX input tensor type '{other}'"
                )));
            }
        };
        parsed_inputs.push(zn_onnx::OnnxInput {
            name: inp.name,
            dims: inp.dims,
            data,
        });
    }
    Ok(parsed_inputs)
}

#[cfg(feature = "onnx-ort")]
fn build_onnx_outputs(out_map: HashMap<String, zn_onnx::OnnxOutput>) -> OnnxRunOutput {
    let mut outputs = HashMap::with_capacity(out_map.len());
    for (name, tensor) in out_map {
        let values = match tensor.data {
            zn_onnx::OnnxTensorData::Float32(v) => v.into_iter().map(f64::from).collect(),
            zn_onnx::OnnxTensorData::Int64(v) => v.into_iter().map(|x| x as f64).collect(),
            zn_onnx::OnnxTensorData::Int32(v) => v.into_iter().map(f64::from).collect(),
            zn_onnx::OnnxTensorData::Bool(v) => v.into_iter().map(|b| if b { 1.0 } else { 0.0 }).collect(),
        };
        outputs.insert(
            name,
            OnnxTensorOutput {
                r#type: tensor.dtype.to_owned(),
                dims: tensor.dims,
                values,
            },
        );
    }
    OnnxRunOutput { outputs }
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
pub fn onnx_run(
    model_path: String,
    inputs: Vec<OnnxTensorInput>,
    output_names: Option<Vec<String>>,
    accelerator: Option<String>,
) -> Result<OnnxRunOutput> {
    let parsed_inputs = parse_onnx_inputs(inputs)?;
    let mode = zn_onnx::AcceleratorMode::parse(accelerator.as_deref());
    let out_map = zn_onnx::run_model_with_accelerator(
        std::path::Path::new(&model_path),
        parsed_inputs,
        output_names.as_deref(),
        mode,
    )
    .map_err(map_core_err)?;
    Ok(build_onnx_outputs(out_map))
}

#[cfg(feature = "onnx-ort")]
pub struct OnnxRunTask {
    model_path: String,
    inputs: Vec<zn_onnx::OnnxInput>,
    output_names: Option<Vec<String>>,
    mode: zn_onnx::AcceleratorMode,
}

#[cfg(feature = "onnx-ort")]
#[napi]
impl Task for OnnxRunTask {
    type Output = HashMap<String, zn_onnx::OnnxOutput>;
    type JsValue = OnnxRunOutput;

    fn compute(&mut self) -> Result<Self::Output> {
        let inputs = std::mem::take(&mut self.inputs);
        zn_onnx::run_model_with_accelerator(
            std::path::Path::new(&self.model_path),
            inputs,
            self.output_names.as_deref(),
            self.mode,
        )
        .map_err(map_core_err)
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(build_onnx_outputs(output))
    }
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
pub fn onnx_run_async(
    model_path: String,
    inputs: Vec<OnnxTensorInput>,
    output_names: Option<Vec<String>>,
    accelerator: Option<String>,
) -> Result<AsyncTask<OnnxRunTask>> {
    let parsed_inputs = parse_onnx_inputs(inputs)?;
    let mode = zn_onnx::AcceleratorMode::parse(accelerator.as_deref());
    Ok(AsyncTask::new(OnnxRunTask {
        model_path,
        inputs: parsed_inputs,
        output_names,
        mode,
    }))
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
pub fn onnx_capabilities_json() -> String {
    serde_json::to_string(&zn_onnx::capabilities()).unwrap_or_else(|_| "{}".to_owned())
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
#[allow(clippy::too_many_arguments)]
pub fn onnx_detect_layout_json(
    engine: String,
    model_path: String,
    bgra_pixels: Buffer,
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: Option<f64>,
    accelerator: Option<String>,
) -> Result<String> {
    let mode = zn_onnx::AcceleratorMode::parse(accelerator.as_deref());
    let regions = zn_onnx::vision::detect_layout(
        &engine,
        std::path::Path::new(&model_path),
        bgra_pixels.as_ref(),
        img_w,
        img_h,
        page_w,
        page_h,
        conf_threshold.unwrap_or(0.25) as f32,
        mode,
    )
    .map_err(map_core_err)?;
    serde_json::to_string(&regions).map_err(|e| Error::from_reason(e.to_string()))
}

#[cfg(feature = "onnx-ort")]
pub struct OnnxDetectLayoutTask {
    engine: String,
    model_path: String,
    bgra_pixels: Vec<u8>,
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: f32,
    mode: zn_onnx::AcceleratorMode,
}

#[cfg(feature = "onnx-ort")]
#[napi]
impl Task for OnnxDetectLayoutTask {
    type Output = String;
    type JsValue = String;

    fn compute(&mut self) -> Result<Self::Output> {
        let regions = zn_onnx::vision::detect_layout(
            &self.engine,
            std::path::Path::new(&self.model_path),
            &self.bgra_pixels,
            self.img_w,
            self.img_h,
            self.page_w,
            self.page_h,
            self.conf_threshold,
            self.mode,
        )
        .map_err(map_core_err)?;
        serde_json::to_string(&regions).map_err(|e| Error::from_reason(e.to_string()))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
#[allow(clippy::too_many_arguments)]
pub fn onnx_detect_layout_async(
    engine: String,
    model_path: String,
    bgra_pixels: Buffer,
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: Option<f64>,
    accelerator: Option<String>,
) -> AsyncTask<OnnxDetectLayoutTask> {
    let mode = zn_onnx::AcceleratorMode::parse(accelerator.as_deref());
    AsyncTask::new(OnnxDetectLayoutTask {
        engine,
        model_path,
        bgra_pixels: bgra_pixels.as_ref().to_vec(),
        img_w,
        img_h,
        page_w,
        page_h,
        conf_threshold: conf_threshold.unwrap_or(0.25) as f32,
        mode,
    })
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
pub fn onnx_release_sessions() {
    zn_onnx::release_all_sessions();
}

#[cfg(feature = "onnx-ort")]
#[napi(object)]
pub struct CroppedImageOut {
    pub width: u32,
    pub height: u32,
    pub pixels: Buffer,
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
#[allow(clippy::too_many_arguments)]
pub fn crop_and_trim_bgra(
    bgra_pixels: Buffer,
    img_w: u32,
    img_h: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    trim_white: bool,
    margin: Option<u32>,
) -> Result<CroppedImageOut> {
    let out = zn_onnx::crop::crop_and_trim_bgra(
        bgra_pixels.as_ref(),
        img_w,
        img_h,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        trim_white,
        margin.unwrap_or(zn_onnx::crop::DEFAULT_TRIM_MARGIN),
    )
    .map_err(map_core_err)?;
    Ok(CroppedImageOut {
        width: out.width,
        height: out.height,
        pixels: Buffer::from(out.pixels),
    })
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
#[allow(clippy::too_many_arguments)]
pub fn reconstruct_table_onnx_json(
    model_path: String,
    bgra_pixels: Buffer,
    img_w: u32,
    img_h: u32,
    words_json: String,
    vocab_json: Option<String>,
    accelerator: Option<String>,
) -> Result<String> {
    let words: Vec<zn_onnx::table_formula::TableWord> =
        serde_json::from_str(&words_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
    let vocab: Option<Vec<String>> = match vocab_json {
        Some(ref s) if !s.trim().is_empty() && s.trim() != "null" => {
            Some(serde_json::from_str(s).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?)
        }
        _ => None,
    };
    let mode = zn_onnx::AcceleratorMode::parse(accelerator.as_deref());
    let res = zn_onnx::table_formula::reconstruct_table_onnx(
        std::path::Path::new(&model_path),
        bgra_pixels.as_ref(),
        img_w,
        img_h,
        &words,
        vocab.as_deref(),
        mode,
    )
    .map_err(map_core_err)?;
    serde_json::to_string(&res).map_err(|e| Error::from_reason(e.to_string()))
}

// ---- Pure-Rust PDF Annotations (zn-pdf-annot) -------------------------------

#[napi(catch_unwind)]
pub fn read_pdf_annotations_json(pdf_bytes: Buffer) -> Result<String> {
    zn_core::pdf_annot::read_pdf_annotations_json(pdf_bytes.as_ref()).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn write_pdf_annotations_json(pdf_bytes: Buffer, annotations_json: String) -> Result<Buffer> {
    let out = zn_core::pdf_annot::write_pdf_annotations_json(pdf_bytes.as_ref(), &annotations_json)
        .map_err(map_core_err)?;
    Ok(Buffer::from(out))
}

// ---- Pure-Rust Notes HTML <-> Markdown (zn-notes) ---------------------------

#[napi(catch_unwind)]
pub fn html_to_markdown(html: String) -> String {
    zn_core::notes::html_to_markdown(&html)
}

#[napi(catch_unwind)]
pub fn markdown_to_html(md: String) -> String {
    zn_core::notes::markdown_to_html(&md)
}

#[napi(catch_unwind)]
pub fn batch_html_to_markdown_json(htmls_json: String) -> Result<String> {
    zn_core::notes::batch_html_to_markdown_json(&htmls_json).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn note_plain_text_and_title_json(html: String) -> Result<String> {
    let (plain, title) = zn_core::notes::note_plain_text_and_title(&html);
    serde_json::to_string(&json!({ "text": plain, "title": title })).map_err(|e| Error::from_reason(e.to_string()))
}

#[cfg(feature = "onnx-ort")]
#[napi(catch_unwind)]
pub fn reconstruct_table_geometric_json(words_json: String) -> Result<String> {
    let words: Vec<zn_onnx::table_formula::TableWord> =
        serde_json::from_str(&words_json).map_err(|e| Error::from_reason(format!("__ZN_HTTP__:400:{e}")))?;
    let res = zn_onnx::table_formula::reconstruct_table_geometric(&words);
    serde_json::to_string(&res).map_err(|e| Error::from_reason(e.to_string()))
}

// ---- Plugin supervisor permissions and NDJSON framing (zn-plugin-sup) ---------------------------------------------------
// Not called from TypeScript yet (plugin-host/src still has its own); kept so the Rust port and its tests are not lost.

#[napi(catch_unwind)]
pub fn diff_plugin_permissions_json(req_json: String) -> Result<String> {
    zn_core::plugin_sup::diff_plugin_permissions_json(&req_json).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn check_net_host_allowed(patterns_json: String, url: String) -> Result<bool> {
    zn_core::plugin_sup::check_net_host_allowed(&patterns_json, &url).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn parse_ndjson_frames_count(chunk: Buffer) -> u32 {
    zn_core::plugin_sup::parse_ndjson_frames(chunk.as_ref()).frames.len() as u32
}

// ---- Find Full Text HTML scraper (zn-connector::fulltext::scrape); not called from TypeScript yet ----------------------

#[napi(catch_unwind)]
pub fn extract_pdf_candidates_json(html: String, base_url: String) -> String {
    zn_core::fulltext::scrape::extract_pdf_candidates_json(&html, &base_url)
}

#[napi(catch_unwind)]
pub fn sniff_response_json(bytes: Buffer, content_type: Option<String>) -> String {
    zn_core::fulltext::scrape::sniff_response_json(bytes.as_ref(), content_type.as_deref())
}

// ---- Pure-Rust Hayagriva CSL Citation & Bibliography Engine (zn-cite) -------

#[napi(catch_unwind)]
pub fn hayagriva_format_json(req_json: String) -> Result<String> {
    zn_core::cite::hayagriva_format_json(&req_json).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn hayagriva_preview_json(req_json: String) -> Result<String> {
    zn_core::cite::hayagriva_preview_json(&req_json).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn hayagriva_format_doc_json(req_json: String) -> Result<String> {
    zn_core::cite::hayagriva_format_doc_json(&req_json).map_err(map_core_err)
}

#[napi(catch_unwind)]
pub fn hayagriva_clear_cache() {
    zn_core::cite::hayagriva_clear_cache();
}
