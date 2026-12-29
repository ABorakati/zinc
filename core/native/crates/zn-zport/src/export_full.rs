//! Shared bibliographic export gathering and formatting across desktop UI and MCP.
//!
//! Pure-Rust and `wasm32-unknown-unknown` compatible: checking whether RDF attachment
//! files exist on disk is gated to non-wasm32 targets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};
use zn_base::error::CoreError;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_bbt::export_bibtex::{BbtExportItem, BibOptions};
use zn_bbt::types::BbtExportFormat;
use zn_db::db::libraries::library_of_collection;
use zn_db::files::storage::resolve_stored_path_with_base;
use zn_io::export::{
    ExportItemInput, ExportOptionsInput, RdfAttachmentInput, RdfCollectionInput,
    export_items_direct,
};

use crate::bbt_rpc::export_better_format;

const REGULAR: &str = "i.item_type NOT IN ('note', 'attachment', 'annotation')";

/// What an export covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportScope {
    /// The picked item keys (top-level items only, as the old app did).
    Selected(Vec<String>),
    /// A collection, optionally including every subcollection below it.
    Collection {
        key: String,
        include_subcollections: bool,
    },
    /// One library (usually `USER_LIBRARY`).
    Library(i64),
}

/// Format-level export options shared by the desktop dialog and MCP `export_items`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportFormatOptions {
    pub include_notes: bool,
    /// Zotero RDF only: emit relative `files/<n>/<name>` entries for existing attachment files.
    pub include_files: bool,
    /// Better BibTeX / BibLaTeX: write ASCII only.
    pub ascii: Option<bool>,
}

/// One gathered top-level item ready for any `zn-io` or Better BibTeX exporter.
#[derive(Debug, Clone)]
pub struct GatheredItem {
    pub key: String,
    pub data: Map<String, Value>,
    pub tags: Vec<String>,
    pub auto_tags: Vec<String>,
    pub notes: Vec<String>,
    pub note_html: Vec<String>,
    pub files: Vec<String>,
    pub links: Vec<String>,
}

/// Gathered items and (for Zotero RDF) collections in scope.
#[derive(Debug, Clone)]
pub struct GatheredExport {
    pub items: Vec<GatheredItem>,
    pub collections: Vec<RdfCollectionInput>,
}

struct AttachmentRow {
    link_mode: String,
    path: Option<String>,
    url: Option<String>,
}

/// Ensure a scope matches `library` when the caller explicitly specifies a library id.
pub fn validate_scope_library(
    db: &dyn SqlBackend,
    scope: &ExportScope,
    library: Option<i64>,
) -> Result<(), CoreError> {
    let Some(lib_id) = library else {
        return Ok(());
    };
    match scope {
        ExportScope::Selected(keys) => {
            for key in keys {
                let rows = db.query_rows(
                    "SELECT library_id FROM items WHERE key = ?",
                    &[SqlValue::Text(key.clone())],
                )?;
                let Some(row) = rows.first() else {
                    return Err(CoreError::http(404, format!("item not found: {key}")));
                };
                if row.get_i64("library_id") != Some(lib_id) {
                    return Err(CoreError::http(
                        404,
                        format!("item {key} not found in library {lib_id}"),
                    ));
                }
            }
            Ok(())
        }
        ExportScope::Collection { key, .. } => {
            let Some(actual) = library_of_collection(db, key)? else {
                return Err(CoreError::http(404, format!("collection not found: {key}")));
            };
            if actual != lib_id {
                return Err(CoreError::http(
                    404,
                    format!("collection {key} not found in library {lib_id}"),
                ));
            }
            Ok(())
        }
        ExportScope::Library(scope_lib) => {
            if *scope_lib != lib_id {
                return Err(CoreError::InvalidInput(
                    "scope library does not match requested library".to_owned(),
                ));
            }
            Ok(())
        }
    }
}

/// Gather items (metadata, tags, notes, attachments) and RDF collections for `scope`.
pub fn gather_full_export(
    db: &dyn SqlBackend,
    attachments_base_dir: Option<&str>,
    format: &str,
    scope: &ExportScope,
    include_notes: bool,
) -> Result<GatheredExport, String> {
    let keys = select_export_keys(db, scope)?;
    if keys.is_empty() {
        return Ok(GatheredExport {
            items: Vec::new(),
            collections: Vec::new(),
        });
    }
    let keys_json =
        serde_json::to_string(&keys).map_err(|e| format!("Could not encode item keys: {e}"))?;

    let mut data_by_item: HashMap<String, Map<String, Value>> = HashMap::with_capacity(keys.len());
    for row in db
        .query_rows(
            "SELECT key, data FROM items WHERE key IN (SELECT value FROM json_each(?))",
            &[SqlValue::Text(keys_json.clone())],
        )
        .map_err(|e| format!("Could not read items: {e}"))?
    {
        if let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data"))
            && let Ok(Value::Object(data)) = serde_json::from_str::<Value>(raw)
        {
            data_by_item.insert(key.to_owned(), data);
        }
    }

    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    let mut auto_tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for row in db
        .query_rows(
            "SELECT item_key, tag, type FROM item_tags
             WHERE item_key IN (SELECT value FROM json_each(?))
             ORDER BY item_key, tag COLLATE NOCASE",
            &[SqlValue::Text(keys_json.clone())],
        )
        .map_err(|e| format!("Could not read tags: {e}"))?
    {
        if let (Some(item_key), Some(tag)) = (row.get_str("item_key"), row.get_str("tag")) {
            tags_by_item
                .entry(item_key.to_owned())
                .or_default()
                .push(tag.to_owned());
            if row.get_i64("type") == Some(1) {
                auto_tags_by_item
                    .entry(item_key.to_owned())
                    .or_default()
                    .push(tag.to_owned());
            }
        }
    }

    let mut notes_by_item: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    if include_notes {
        for row in db
            .query_rows(
                "SELECT parent_key, data FROM items
                 WHERE parent_key IN (SELECT value FROM json_each(?))
                   AND item_type = 'note' AND deleted = 0
                 ORDER BY parent_key, date_added, key",
                &[SqlValue::Text(keys_json.clone())],
            )
            .map_err(|e| format!("Could not read notes: {e}"))?
        {
            if let (Some(parent), Some(raw)) = (row.get_str("parent_key"), row.get_str("data"))
                && let Ok(Value::Object(data)) = serde_json::from_str::<Value>(raw)
            {
                let html = data
                    .get("note")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if html.is_empty() {
                    continue;
                }
                let plain = zn_base::html::strip_html(&html);
                let entry = notes_by_item.entry(parent.to_owned()).or_default();
                entry.1.push(html);
                if !plain.is_empty() {
                    entry.0.push(plain);
                }
            }
        }
    }

    let mut attachments_by_item: HashMap<String, Vec<AttachmentRow>> = HashMap::new();
    for row in db
        .query_rows(
            "SELECT i.parent_key AS parent_key, a.link_mode, a.path, a.url
             FROM attachments a JOIN items i ON i.key = a.item_key
             WHERE i.parent_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0
             ORDER BY i.parent_key, i.date_added, i.key",
            &[SqlValue::Text(keys_json)],
        )
        .map_err(|e| format!("Could not read attachments: {e}"))?
    {
        if let Some(parent) = row.get_str("parent_key") {
            attachments_by_item
                .entry(parent.to_owned())
                .or_default()
                .push(AttachmentRow {
                    link_mode: row.get_str("link_mode").unwrap_or("").to_owned(),
                    path: row.get_str("path").map(str::to_owned),
                    url: row.get_str("url").map(str::to_owned),
                });
        }
    }

    let mut items = Vec::with_capacity(keys.len());
    for key in &keys {
        let Some(data) = data_by_item.remove(key) else {
            continue;
        };
        let rows = attachments_by_item.remove(key).unwrap_or_default();
        let files = rows
            .iter()
            .filter(|a| a.link_mode != "linked_url")
            .filter_map(|a| {
                a.path
                    .as_deref()
                    .and_then(|p| resolve_attachment_path(p, attachments_base_dir))
            })
            .collect();
        let links = rows
            .iter()
            .filter(|a| a.link_mode == "linked_url")
            .filter_map(|a| a.url.clone().filter(|u| !u.is_empty()))
            .collect();
        let (notes, note_html) = notes_by_item.remove(key).unwrap_or_default();
        items.push(GatheredItem {
            key: key.clone(),
            data,
            tags: tags_by_item.remove(key).unwrap_or_default(),
            auto_tags: auto_tags_by_item.remove(key).unwrap_or_default(),
            notes,
            note_html,
            files,
            links,
        });
    }

    let collections = if format == "rdf" {
        rdf_collections(db, scope, &keys)?
    } else {
        Vec::new()
    };

    Ok(GatheredExport { items, collections })
}

/// Format an already-gathered export using the exact Better BibTeX or `zn-io` exporter.
pub fn format_gathered_export(
    db: &dyn SqlBackend,
    format: &str,
    gathered: &GatheredExport,
    opts: &ExportFormatOptions,
) -> Result<String, String> {
    if let Some(bbt_format) = BbtExportFormat::from_str_name(format) {
        let items: Vec<BbtExportItem> = gathered
            .items
            .iter()
            .map(|item| BbtExportItem {
                data: Value::Object(item.data.clone()),
                tags: item.tags.clone(),
                note_html: non_empty(item.note_html.clone()),
                files: non_empty(item.files.clone()),
            })
            .collect();
        let bib_opts = BibOptions {
            ascii: opts.ascii,
            include_notes: Some(opts.include_notes),
        };
        export_better_format(db, bbt_format, &items, &bib_opts)
            .map_err(|e| format!("Better BibTeX export failed: {e}"))
    } else {
        let items: Vec<ExportItemInput> = gathered
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| ExportItemInput {
                data: item.data.clone(),
                tags: item.tags.clone(),
                notes: item.notes.clone(),
                files: item.files.clone(),
                links: item.links.clone(),
                auto_tags: item.auto_tags.clone(),
                note_html: non_empty(item.note_html.clone()),
                attachments: rdf_attachments(item, index, format, opts.include_files),
            })
            .collect();
        let io_opts = ExportOptionsInput {
            collections: Some(gathered.collections.clone()),
            include_notes: Some(opts.include_notes),
        };
        export_items_direct(format, &items, &io_opts).map_err(|e| format!("Export failed: {e}"))
    }
}

/// Take the first `count` items of `gathered` and restrict RDF collection membership to those items
/// so truncated exports stay cleanly cut between entries and remain valid syntax.
pub fn slice_gathered(gathered: &GatheredExport, count: usize) -> GatheredExport {
    let take = count.min(gathered.items.len());
    let items = gathered.items[..take].to_vec();
    let keep_keys: HashSet<&str> = items.iter().map(|i| i.key.as_str()).collect();
    let collections: Vec<RdfCollectionInput> = gathered
        .collections
        .iter()
        .filter_map(|c| {
            let member_keys: Vec<String> = c
                .item_keys
                .iter()
                .filter(|k| keep_keys.contains(k.as_str()))
                .cloned()
                .collect();
            if member_keys.is_empty() {
                None
            } else {
                Some(RdfCollectionInput {
                    key: c.key.clone(),
                    name: c.name.clone(),
                    parent_key: c.parent_key.clone(),
                    item_keys: member_keys,
                })
            }
        })
        .collect();
    let kept_col_keys: HashSet<String> = collections.iter().map(|c| c.key.clone()).collect();
    let collections = collections
        .into_iter()
        .map(|mut c| {
            c.parent_key = c.parent_key.filter(|pk| kept_col_keys.contains(pk));
            c
        })
        .collect();
    GatheredExport { items, collections }
}

/// Gather and format items for `scope` in `format`.
pub fn export_content_with_db(
    db: &dyn SqlBackend,
    attachments_base_dir: Option<&str>,
    format: &str,
    scope: &ExportScope,
    opts: &ExportFormatOptions,
) -> Result<(String, usize), String> {
    let gathered = gather_full_export(db, attachments_base_dir, format, scope, opts.include_notes)?;
    if gathered.items.is_empty() {
        return Err("No items to export".to_owned());
    }
    let count = gathered.items.len();
    let text = format_gathered_export(db, format, &gathered, opts)?;
    Ok((text, count))
}

/// Select the ordered top-level regular item keys covered by `scope`.
pub fn select_export_keys(db: &dyn SqlBackend, scope: &ExportScope) -> Result<Vec<String>, String> {
    match scope {
        ExportScope::Selected(keys) => {
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for key in keys {
                if !seen.insert(key.as_str()) {
                    continue;
                }
                let rows = db
                    .query_rows(
                        &format!("SELECT key, parent_key FROM items i WHERE key = ? AND {REGULAR}"),
                        &[SqlValue::Text(key.clone())],
                    )
                    .map_err(|e| format!("Could not read selected item: {e}"))?;
                if let Some(row) = rows.first()
                    && row.get_str("parent_key").is_none()
                    && let Some(found) = row.get_str("key")
                {
                    out.push(found.to_owned());
                }
            }
            Ok(out)
        }
        ExportScope::Collection {
            key,
            include_subcollections,
        } => {
            let col_keys = if *include_subcollections {
                collection_subtree_keys(db, key)?
            } else {
                let rows = db
                    .query_rows(
                        "SELECT key FROM collections WHERE key = ?",
                        &[SqlValue::Text(key.clone())],
                    )
                    .map_err(|e| format!("Could not read collections: {e}"))?;
                rows.into_iter()
                    .filter_map(|row| row.get_str("key").map(str::to_owned))
                    .collect()
            };
            if col_keys.is_empty() {
                return Err("Collection not found".to_owned());
            }
            let col_keys_json = serde_json::to_string(&col_keys)
                .map_err(|e| format!("Could not encode collection keys: {e}"))?;
            let rows = db
                .query_rows(
                    &format!(
                        "SELECT DISTINCT i.key, i.date_added
                         FROM collection_items ci JOIN items i ON i.key = ci.item_key
                         WHERE ci.collection_key IN (SELECT value FROM json_each(?))
                           AND i.deleted = 0 AND i.parent_key IS NULL AND {REGULAR}
                         ORDER BY i.date_added, i.key"
                    ),
                    &[SqlValue::Text(col_keys_json)],
                )
                .map_err(|e| format!("Could not read collection items: {e}"))?;
            Ok(rows
                .into_iter()
                .filter_map(|row| row.get_str("key").map(str::to_owned))
                .collect())
        }
        ExportScope::Library(library) => {
            let rows = db
                .query_rows(
                    &format!(
                        "SELECT i.key FROM items i
                         WHERE i.deleted = 0 AND i.parent_key IS NULL AND i.library_id = ?
                           AND {REGULAR}
                         ORDER BY i.date_added, i.key"
                    ),
                    &[SqlValue::Integer(*library)],
                )
                .map_err(|e| format!("Could not read library items: {e}"))?;
            Ok(rows
                .into_iter()
                .filter_map(|row| row.get_str("key").map(str::to_owned))
                .collect())
        }
    }
}

/// Return `root` and every descendant collection key beneath it.
pub fn collection_subtree_keys(db: &dyn SqlBackend, root: &str) -> Result<Vec<String>, String> {
    let rows = db
        .query_rows(
            "WITH RECURSIVE c(key) AS (
                SELECT key FROM collections WHERE key = ?1
                UNION SELECT k.key FROM collections k JOIN c ON k.parent_key = c.key
             ) SELECT key FROM c",
            &[SqlValue::Text(root.to_owned())],
        )
        .map_err(|e| format!("Could not read collections: {e}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|row| row.get_str("key").map(str::to_owned))
        .collect())
}

fn rdf_collections(
    db: &dyn SqlBackend,
    scope: &ExportScope,
    item_keys: &[String],
) -> Result<Vec<RdfCollectionInput>, String> {
    let in_scope: HashSet<String> = match scope {
        ExportScope::Collection {
            key,
            include_subcollections,
        } => {
            if *include_subcollections {
                collection_subtree_keys(db, key)?.into_iter().collect()
            } else {
                let mut set = HashSet::new();
                set.insert(key.clone());
                set
            }
        }
        ExportScope::Library(library) => {
            let rows = db
                .query_rows(
                    "SELECT key FROM collections WHERE library_id = ?",
                    &[SqlValue::Integer(*library)],
                )
                .map_err(|e| format!("Could not read collections: {e}"))?;
            rows.into_iter()
                .filter_map(|row| row.get_str("key").map(str::to_owned))
                .collect()
        }
        ExportScope::Selected(_) => return Ok(Vec::new()),
    };
    if in_scope.is_empty() {
        return Ok(Vec::new());
    }

    let item_set: HashSet<&str> = item_keys.iter().map(String::as_str).collect();
    let mut members: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in db
        .query_rows("SELECT collection_key, item_key FROM collection_items", &[])
        .map_err(|e| format!("Could not read collection membership: {e}"))?
    {
        if let (Some(collection), Some(item)) =
            (row.get_str("collection_key"), row.get_str("item_key"))
            && item_set.contains(item)
            && in_scope.contains(collection)
        {
            members
                .entry(collection.to_owned())
                .or_default()
                .push(item.to_owned());
        }
    }

    let mut out = Vec::new();
    for row in db
        .query_rows(
            "SELECT key, name, parent_key, library_id FROM collections",
            &[],
        )
        .map_err(|e| format!("Could not read collections: {e}"))?
    {
        let Some(key) = row.get_str("key") else {
            continue;
        };
        if !in_scope.contains(key) {
            continue;
        }
        let parent_key = row
            .get_str("parent_key")
            .filter(|parent| in_scope.contains(*parent))
            .map(str::to_owned);
        out.push(RdfCollectionInput {
            key: key.to_owned(),
            name: row.get_str("name").unwrap_or("").to_owned(),
            parent_key,
            item_keys: members.remove(key).unwrap_or_default(),
        });
    }
    Ok(out)
}

pub fn resolve_attachment_path(raw: &str, base: Option<&str>) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    if Path::new(raw).is_absolute() {
        return Some(raw.to_owned());
    }
    resolve_stored_path_with_base(Some(raw), base)
}

fn non_empty<T>(values: Vec<T>) -> Option<Vec<T>> {
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn rdf_attachments(
    item: &GatheredItem,
    item_index: usize,
    format: &str,
    include_files: bool,
) -> Option<Vec<RdfAttachmentInput>> {
    if format != "rdf" {
        return None;
    }
    let mut out: Vec<RdfAttachmentInput> = item
        .links
        .iter()
        .map(|url| RdfAttachmentInput {
            url: Some(url.clone()),
            ..Default::default()
        })
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    if include_files {
        let folder = item_index + 1;
        for file in &item.files {
            let path = Path::new(file);
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            out.push(RdfAttachmentInput {
                title: Some(name.to_owned()),
                path: Some(format!("files/{folder}/{name}")),
                content_type: content_type_for(name).map(str::to_owned),
                ..Default::default()
            });
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (item_index, include_files);
    if out.is_empty() { None } else { Some(out) }
}

/// MIME type inferred from an attachment file name extension.
pub fn content_type_for(name: &str) -> Option<&'static str> {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())?;
    Some(match extension.as_str() {
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "html" | "htm" => "text/html",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => return None,
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn rdf_attachment_content_types_follow_the_extension() {
        assert_eq!(content_type_for("paper.pdf"), Some("application/pdf"));
        assert_eq!(content_type_for("notes.HTML"), Some("text/html"));
        assert_eq!(content_type_for("README"), None);
    }

    #[test]
    fn a_library_export_takes_every_item_however_many() {
        let db = RusqliteBackend::open_in_memory().expect("open");
        zn_db::migrations::migrate(&db, ":memory:", Default::default()).expect("schema");
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5001)
             INSERT INTO items(key, item_type, data, date_added, date_modified, library_id)
             SELECT printf('K%07d', i), 'book', '{}', '2026-01-01T00:00:00Z',
                    '2026-01-01T00:00:00Z', 1 FROM n",
        )
        .expect("seed");
        let keys = select_export_keys(&db, &ExportScope::Library(1)).expect("keys");
        assert_eq!(keys.len(), 5001);
    }

    #[test]
    fn relative_attachment_paths_join_the_storage_base() {
        let base = Path::new("attachments").to_string_lossy().into_owned();
        let joined = Path::new(&base).join("paper.pdf");
        assert_eq!(
            resolve_attachment_path("attachments:paper.pdf", Some(&base)),
            Some(joined.to_string_lossy().into_owned())
        );
        let absolute = std::env::current_dir()
            .expect("current dir")
            .join("paper.pdf")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            resolve_attachment_path(&absolute, None),
            Some(absolute.clone())
        );
    }

    #[test]
    fn collection_scope_respects_include_subcollections() {
        let db = RusqliteBackend::open_in_memory().expect("open");
        zn_db::migrations::migrate(&db, ":memory:", Default::default()).expect("schema");
        db.execute_batch(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES
               ('PARENT01', 'Parent', NULL, 1),
               ('CHILD001', 'Child', 'PARENT01', 1);
             INSERT INTO items(key, item_type, data, date_added, date_modified, library_id) VALUES
               ('ITEM0001', 'book', '{\"title\":\"Top\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1),
               ('ITEM0002', 'book', '{\"title\":\"Sub\"}', '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z', 1);
             INSERT INTO collection_items(collection_key, item_key) VALUES
               ('PARENT01', 'ITEM0001'),
               ('CHILD001', 'ITEM0002');",
        )
        .expect("seed");
        let direct = select_export_keys(
            &db,
            &ExportScope::Collection {
                key: "PARENT01".to_owned(),
                include_subcollections: false,
            },
        )
        .expect("direct");
        assert_eq!(direct, vec!["ITEM0001"]);
        let with_sub = select_export_keys(
            &db,
            &ExportScope::Collection {
                key: "PARENT01".to_owned(),
                include_subcollections: true,
            },
        )
        .expect("with_sub");
        assert_eq!(with_sub, vec!["ITEM0001", "ITEM0002"]);
    }
}
