//! Full export: every format, option and scope the old export dialog offered
//! (`core/src/io/export.ts` + `gpui-ui/src/features/io/dialogs.tsx`).
//!
//! The dialog asks for a format (BibTeX, BibLaTeX, Better BibTeX, Better BibLaTeX,
//! Better CSL JSON, Better CSL YAML, RIS, CSL JSON, Zotero RDF, MODS, CSV, plus the
//! Zotero translators for EndNote XML, Refer and TEI), a scope (selected items, a
//! collection with its subcollections, or the whole library), and whether notes and
//! attachment files travel with the items. Zotero RDF writes the attachment files
//! into `files/1`, `files/2`, … next to the `.rdf` file, as Zotero does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_bbt::export_bibtex::{BbtExportItem, BibOptions};
use zn_bbt::types::BbtExportFormat;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::resolve_stored_path_with_base;
use zn_io::export::{
    ExportItemInput, ExportOptionsInput, RdfAttachmentInput, RdfCollectionInput,
    export_items_direct,
};
use zn_wasm_runtime::TranslatorCatalog;
use zn_zport::bbt_rpc::export_better_format;

use super::AppState;
use crate::types::ToastKind;

/// What an export covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportScope {
    /// The picked item keys (top-level items only, as the old app did).
    Selected(Vec<String>),
    /// A collection and every subcollection below it.
    Collection(String),
    /// One library (usually `USER_LIBRARY`).
    Library(i64),
}

/// Everything the export dialog sends to [`AppState::export_full_to_path`].
#[derive(Debug, Clone)]
pub struct ExportFullRequest {
    pub dest_path: PathBuf,
    pub format: String,
    pub scope: ExportScope,
    pub include_notes: bool,
    /// Zotero RDF only: copy attachment files into `files/<n>/`.
    pub include_files: bool,
    /// Better BibTeX / BibLaTeX and translator exports: write ASCII only.
    pub ascii: Option<bool>,
    /// A Zotero export translator id; wins over `format` when set.
    pub translator_id: Option<String>,
}

/// What an export produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportFullResult {
    pub filename: String,
    pub path: PathBuf,
    pub count: usize,
    /// Attachment files copied next to a Zotero RDF export.
    pub files: usize,
}

const REGULAR: &str = "i.item_type NOT IN ('note', 'attachment', 'annotation')";

struct Gathered {
    items: Vec<GatheredItem>,
    collections: Vec<RdfCollectionInput>,
}

struct GatheredItem {
    data: Map<String, Value>,
    tags: Vec<String>,
    auto_tags: Vec<String>,
    notes: Vec<String>,
    note_html: Vec<String>,
    files: Vec<String>,
    links: Vec<String>,
}

struct AttachmentRow {
    link_mode: String,
    path: Option<String>,
    url: Option<String>,
}

impl AppState {
    /// Export `req.scope` to `req.dest_path` in `req.format`.
    ///
    /// Runs on the caller's thread so a test can assert the written file; interactive desktop
    /// callers should prefer [`Self::export_full_to_path_async`].
    pub fn export_full_to_path(&self, req: &ExportFullRequest) -> Result<ExportFullResult, String> {
        export_full_with_db(
            &*self.db,
            self.attachments_base_dir.as_ref(),
            &self.translators,
            req,
        )
    }

    /// Export `req.scope` to `req.dest_path` off the UI thread on file-backed desktop libraries,
    /// falling back to synchronous export for `:memory:` and demo libraries.
    pub fn export_full_to_path_async(&mut self, req: ExportFullRequest, cx: &mut Context<Self>) {
        if self.async_ui_ops_ok() {
            if self.export_in_progress {
                self.toast("Export already in progress", None, ToastKind::Info, cx);
                return;
            }
            self.export_in_progress = true;
            self.open_dialog = None;
            let progress_toast = self.upsert_toast(
                None,
                "Exporting…",
                Some(req.dest_path.display().to_string()),
                ToastKind::Info,
                cx,
            );
            let db_path = self.db_path.clone();
            let attachments_base_dir = self.attachments_base_dir.clone();
            let translators = self.translators.clone();
            let db_guard = self.services.begin_db_self_write();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        let db = RusqliteBackend::open_existing(&db_path)
                            .map_err(|e| format!("Could not open library: {e}"))?;
                        let outcome = export_full_with_db(
                            &db,
                            attachments_base_dir.as_ref(),
                            &translators,
                            &req,
                        );
                        drop(db);
                        outcome
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.export_in_progress = false;
                    match res {
                        Ok(result) => {
                            let description = if result.files > 0 {
                                format!("{} (+{} files)", result.path.display(), result.files)
                            } else {
                                result.path.display().to_string()
                            };
                            st.upsert_toast(
                                Some(progress_toast),
                                format!("Exported {} item(s)", result.count),
                                Some(description),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(error) => {
                            st.upsert_toast(
                                Some(progress_toast),
                                "Export failed",
                                Some(error),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let result = self.export_full_to_path(&req);
        self.open_dialog = None;
        match result {
            Ok(result) => {
                let description = if result.files > 0 {
                    format!("{} (+{} files)", result.path.display(), result.files)
                } else {
                    result.path.display().to_string()
                };
                self.toast(
                    format!("Exported {} item(s)", result.count),
                    Some(description),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(error) => {
                self.toast("Export failed", Some(error), ToastKind::Error, cx);
            }
        }
        cx.notify();
    }
}

fn export_full_with_db(
    db: &dyn SqlBackend,
    attachments_base_dir: Option<&String>,
    translators: &TranslatorCatalog,
    req: &ExportFullRequest,
) -> Result<ExportFullResult, String> {
    let gathered = gather_full_export(db, attachments_base_dir, req)?;
    if gathered.items.is_empty() {
        return Err("No items to export".to_owned());
    }

    if let Some(translator_id) = req.translator_id.as_deref() {
        let values: Vec<Value> = gathered
            .items
            .iter()
            .map(|item| Value::Object(item.data.clone()))
            .collect();
        let mut display_options = Map::new();
        display_options.insert("exportNotes".to_owned(), Value::Bool(req.include_notes));
        if req.include_files {
            display_options.insert("exportFileData".to_owned(), Value::Bool(true));
        }
        if let Some(ascii) = req.ascii {
            display_options.insert(
                "exportCharset".to_owned(),
                Value::String(if ascii { "US-ASCII" } else { "UTF-8" }.to_owned()),
            );
        }
        let out = translators
            .export_with_translator(translator_id, &values, display_options)
            .map_err(|e| format!("Export translator failed: {e}"))?;
        return write_export(&req.dest_path, &out.output, 0, gathered.items.len());
    }

    let format = req.format.as_str();
    let content = if let Some(bbt_format) = BbtExportFormat::from_str_name(format) {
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
        let opts = BibOptions {
            ascii: req.ascii,
            include_notes: Some(req.include_notes),
        };
        export_better_format(db, bbt_format, &items, &opts)
            .map_err(|e| format!("Better BibTeX export failed: {e}"))?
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
                attachments: rdf_attachments(item, index, req),
            })
            .collect();
        let opts = ExportOptionsInput {
            collections: Some(gathered.collections.clone()),
            include_notes: Some(req.include_notes),
        };
        export_items_direct(format, &items, &opts).map_err(|e| format!("Export failed: {e}"))?
    };

    let files = if format == "rdf" && req.include_files {
        copy_rdf_files(&gathered, req)?
    } else {
        0
    };
    write_export(&req.dest_path, &content, files, gathered.items.len())
}

fn gather_full_export(
    db: &dyn SqlBackend,
    attachments_base_dir: Option<&String>,
    req: &ExportFullRequest,
) -> Result<Gathered, String> {
    let keys = select_export_keys(db, &req.scope)?;
    if keys.is_empty() {
        return Ok(Gathered {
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
    if req.include_notes {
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
            data,
            tags: tags_by_item.remove(key).unwrap_or_default(),
            auto_tags: auto_tags_by_item.remove(key).unwrap_or_default(),
            notes,
            note_html,
            files,
            links,
        });
    }

    let collections = if req.format == "rdf" {
        rdf_collections(db, req, &keys)?
    } else {
        Vec::new()
    };

    Ok(Gathered { items, collections })
}

fn select_export_keys(db: &dyn SqlBackend, scope: &ExportScope) -> Result<Vec<String>, String> {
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
        ExportScope::Collection(root) => {
            let subtree = collection_subtree_keys(db, root)?;
            if subtree.is_empty() {
                return Err("Collection not found".to_owned());
            }
            let subtree_json = serde_json::to_string(&subtree)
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
                    &[SqlValue::Text(subtree_json)],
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

fn collection_subtree_keys(db: &dyn SqlBackend, root: &str) -> Result<Vec<String>, String> {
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
    req: &ExportFullRequest,
    item_keys: &[String],
) -> Result<Vec<RdfCollectionInput>, String> {
    let in_scope: HashSet<String> = match &req.scope {
        ExportScope::Collection(root) => collection_subtree_keys(db, root)?.into_iter().collect(),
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

fn resolve_attachment_path(raw: &str, base: Option<&String>) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    if Path::new(raw).is_absolute() {
        return Some(raw.to_owned());
    }

    resolve_stored_path_with_base(Some(raw), base.map(String::as_str))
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
    req: &ExportFullRequest,
) -> Option<Vec<RdfAttachmentInput>> {
    if req.format != "rdf" {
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
    if req.include_files {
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
    if out.is_empty() { None } else { Some(out) }
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_rdf_files(gathered: &Gathered, req: &ExportFullRequest) -> Result<usize, String> {
    let parent = req
        .dest_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut copied = 0;
    for (index, item) in gathered.items.iter().enumerate() {
        for file in &item.files {
            let source = Path::new(file);
            if !source.is_file() {
                continue;
            }
            let Some(name) = source.file_name() else {
                continue;
            };
            let folder = parent.join("files").join((index + 1).to_string());
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("Could not create attachment folder: {e}"))?;
            std::fs::copy(source, folder.join(name))
                .map_err(|e| format!("Could not copy attachment file: {e}"))?;
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(target_arch = "wasm32")]
fn copy_rdf_files(_gathered: &Gathered, _req: &ExportFullRequest) -> Result<usize, String> {
    Err("Attachment files are not available in the browser version".to_owned())
}

#[cfg(target_arch = "wasm32")]
fn write_export(
    _dest_path: &Path,
    _content: &str,
    _files: usize,
    _count: usize,
) -> Result<ExportFullResult, String> {
    Err("Exporting to a file is not available in the browser version".to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_export(
    dest_path: &Path,
    content: &str,
    files: usize,
    count: usize,
) -> Result<ExportFullResult, String> {
    if let Some(parent) = dest_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create the export folder: {e}"))?;
    }
    std::fs::write(dest_path, content)
        .map_err(|e| format!("Could not write the export file: {e}"))?;
    Ok(ExportFullResult {
        filename: dest_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("export")
            .to_owned(),
        path: dest_path.to_path_buf(),
        count,
        files,
    })
}

fn content_type_for(name: &str) -> Option<&'static str> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
