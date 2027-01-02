//! `"Move your browser library into Zinc"`: `importBrowserLibrary`
//! (`connector-host/src/import-browser.ts`).
//!
//! Merges a browser-exported ZIP (`library.sqlite` + `storage/<KEY>/<file>`) into the desktop
//! library database, skipping keys already present in the destination library and validating all
//! entry names against zip-slip / device-name escapes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use zn_core::connector::state::{global_state, is_valid_key_token};
use zn_core::db::rusqlite_backend::RusqliteBackend;
use zn_core::error::CoreError;
use zn_core::files::storage::own_storage_dir;
use zn_core::migrations::SCHEMA_HEAD;
use zn_core::search::fts::index_item;
use zn_core::traits::{SqlBackend, SqlRow, SqlValue};
use zn_core::websync::zip::{entry_target, read_zip_with_limits, ZipFile, ZipLimits};

const LIMITS: ZipLimits = ZipLimits {
    max_entry: 1024 * 1024 * 1024,
    max_total: 3_758_096_384, // 3.5 GiB
    max_entries: 200_000,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    pub message: String,
    pub status: u16,
}

impl ImportError {
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ImportError {}

#[derive(Debug)]
pub enum ImportFailure {
    Import(ImportError),
    Core(CoreError),
}

impl From<ImportError> for ImportFailure {
    fn from(e: ImportError) -> Self {
        Self::Import(e)
    }
}

impl From<CoreError> for ImportFailure {
    fn from(e: CoreError) -> Self {
        Self::Core(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserImportResult {
    pub top_level_items: usize,
    pub items: usize,
    pub notes: usize,
    pub attachments: usize,
    pub annotations: usize,
    pub collections: usize,
    pub tags: usize,
    pub files: usize,
    pub file_bytes: u64,
    pub skipped_items: usize,
    pub skipped_collections: usize,
    pub missing_files: usize,
    pub warnings: Vec<String>,
    pub ms: u64,
}

struct TempSqliteFile {
    path: PathBuf,
}

impl TempSqliteFile {
    fn create(bytes: &[u8]) -> Result<Self, ImportError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "znh-browser-import-{}-{n}-{nanos:x}.sqlite",
            std::process::id()
        ));
        // create_new: never follow/overwrite a pre-planted file or symlink.
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| ImportError::new(e.to_string(), 500))?;
        std::io::Write::write_all(&mut f, bytes).map_err(|e| {
            let _ = fs::remove_file(&path);
            ImportError::new(e.to_string(), 500)
        })?;
        Ok(Self { path })
    }
}

impl Drop for TempSqliteFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn has_table(db: &dyn SqlBackend, table: &str) -> bool {
    db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
        &[SqlValue::Text(table.to_owned())],
    )
    .is_ok_and(|rows| !rows.is_empty())
}

fn table_cols(db: &dyn SqlBackend, table: &str) -> Vec<String> {
    db.query_rows(&format!("PRAGMA table_info(\"{table}\")"), &[])
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| r.get_str("name").map(str::to_owned))
        .collect()
}

fn row_val<'a>(row: &'a SqlRow, col: &str) -> Option<&'a SqlValue> {
    row.get(col)
}

fn row_str<'a>(row: &'a SqlRow, col: &str) -> Option<&'a str> {
    row.get_str(col)
}

fn row_str_or_empty(row: &SqlRow, col: &str) -> String {
    match row_val(row, col) {
        Some(SqlValue::Text(s)) => s.clone(),
        Some(SqlValue::Integer(i)) => i.to_string(),
        Some(SqlValue::Real(f)) => f.to_string(),
        _ => String::new(),
    }
}

fn in_my_library(row: &SqlRow) -> bool {
    match row_val(row, "library_id") {
        None | Some(SqlValue::Null) => true,
        Some(SqlValue::Integer(1)) => true,
        _ => false,
    }
}

fn base_name(p: &str) -> &str {
    p.split(['/', '\\'])
        .rfind(|seg| !seg.is_empty())
        .unwrap_or("")
}

fn insert_row(
    dst: &dyn SqlBackend,
    have: &HashMap<&'static str, Vec<String>>,
    table: &'static str,
    row: &SqlRow,
    overrides: &[(&str, SqlValue)],
) -> Result<bool, CoreError> {
    let Some(dst_cols) = have.get(table) else {
        return Ok(false);
    };
    let mut names = Vec::new();
    let mut params = Vec::new();
    for c in dst_cols {
        if let Some((_, val)) = overrides.iter().find(|(k, _)| k == c) {
            names.push(c.as_str());
            params.push(val.clone());
        } else if let Some(val) = row_val(row, c) {
            names.push(c.as_str());
            params.push(val.clone());
        }
    }
    if names.is_empty() {
        return Ok(false);
    }
    let cols_sql = names
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let qs = vec!["?"; names.len()].join(", ");
    let sql = format!("INSERT OR IGNORE INTO \"{table}\" ({cols_sql}) VALUES ({qs})");
    let changes = dst.execute(&sql, &params)?;
    Ok(changes > 0)
}

struct StorageEntry<'a> {
    rel: &'a str,
    data: &'a [u8],
}

fn storage_entries(files: &[ZipFile]) -> (HashMap<String, Vec<StorageEntry<'_>>>, usize) {
    let mut by_key: HashMap<String, Vec<StorageEntry<'_>>> = HashMap::new();
    let mut ignored = 0usize;
    for f in files {
        if let Some(rest) = f.name.strip_prefix("storage/")
            && let Some((key, rel)) = rest.split_once('/')
            && !rel.is_empty()
            && is_valid_key_token(key)
        {
            by_key
                .entry(key.to_ascii_uppercase())
                .or_default()
                .push(StorageEntry {
                    rel,
                    data: &f.data,
                });
        } else if f.name != "library.sqlite" && f.name != "README.txt" {
            ignored += 1;
        }
    }
    (by_key, ignored)
}

pub fn import_browser_library(
    dst: &RusqliteBackend,
    zip_bytes: &[u8],
) -> Result<BrowserImportResult, ImportFailure> {
    let started = Instant::now();
    let mut files = read_zip_with_limits(zip_bytes, LIMITS).map_err(|e| {
        ImportError::new(format!("That is not a usable Zinc export: {}", e.message), 400)
    })?;

    let lib_idx = files
        .iter()
        .position(|f| f.name == "library.sqlite")
        .ok_or_else(|| {
            ImportError::new(
                "That zip has no library.sqlite: it is not a Zinc library export.",
                400,
            )
        })?;

    let mut lib_bytes = std::mem::take(&mut files[lib_idx].data);
    // WAL-mode serialized DBs (header bytes 18 and 19 == 2) cannot be opened standalone without -wal.
    if lib_bytes.len() > 100 && lib_bytes[18] == 2 && lib_bytes[19] == 2 {
        lib_bytes[18] = 1;
        lib_bytes[19] = 1;
    }

    let tmp_file = TempSqliteFile::create(&lib_bytes)?;
    drop(lib_bytes);

    let src = RusqliteBackend::open_readonly(&tmp_file.path.to_string_lossy())
        .map_err(|_| ImportError::new("library.sqlite in that zip is not a Zinc library.", 400))?;

    if !has_table(&src, "items") || !has_table(&src, "meta") {
        return Err(ImportError::new(
            "library.sqlite in that zip is not a Zinc library.",
            400,
        )
        .into());
    }

    let v: u32 = src
        .query_rows(
            "SELECT value FROM meta WHERE name = 'schema_version'",
            &[],
        )
        .map_err(|_| ImportError::new("library.sqlite in that zip is not a Zinc library.", 400))?
        .first()
        .and_then(|r| r.get_str("value"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    if v > SCHEMA_HEAD {
        return Err(ImportError::new(
            format!(
                "That library was made by a newer Zinc (schema {v}); this one understands up to {SCHEMA_HEAD}. Update Zinc and try again."
            ),
            409,
        )
        .into());
    }

    merge(dst, &src, &files, started)
}

fn merge(
    dst: &RusqliteBackend,
    src: &RusqliteBackend,
    files: &[ZipFile],
    started: Instant,
) -> Result<BrowserImportResult, ImportFailure> {
    let mut warnings = Vec::new();
    let mut have: HashMap<&'static str, Vec<String>> = HashMap::new();
    for &t in &[
        "items",
        "collections",
        "collection_items",
        "item_tags",
        "attachments",
        "annotations",
        "fulltext",
        "view_state",
    ] {
        if has_table(dst, t) && has_table(src, t) {
            have.insert(t, table_cols(dst, t));
        }
    }
    if !have.contains_key("items") {
        return Err(ImportError::new("This library has no items table.", 500).into());
    }
    let dst_has_lib = have["items"].iter().any(|c| c == "library_id");

    let item_in_dst = |key: &str| -> Result<Option<i64>, CoreError> {
        let sql = if dst_has_lib {
            "SELECT library_id AS lib FROM items WHERE key = ?"
        } else {
            "SELECT 1 AS lib FROM items WHERE key = ?"
        };
        let rows = dst.query_rows(sql, &[SqlValue::Text(key.to_owned())])?;
        Ok(rows.first().map(|r| r.get_i64("lib").unwrap_or(1).max(1)))
    };
    let coll_in_dst = |key: &str| -> Result<bool, CoreError> {
        let rows = dst.query_rows(
            "SELECT 1 AS x FROM collections WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        Ok(!rows.is_empty())
    };
    let ann_in_dst = |key: &str| -> Result<bool, CoreError> {
        let rows = dst.query_rows(
            "SELECT 1 AS x FROM annotations WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        Ok(!rows.is_empty())
    };

    // Plan items (parents before children)
    let src_items = src.query_rows(
        "SELECT * FROM items ORDER BY parent_key IS NOT NULL, key",
        &[],
    )?;
    struct FreshItem {
        row: SqlRow,
        lib: i64,
    }
    let mut fresh_order: Vec<String> = Vec::new();
    let mut fresh: HashMap<String, FreshItem> = HashMap::new();
    let mut skipped_items = 0usize;
    let mut orphans = 0usize;

    for r in src_items {
        if !in_my_library(&r) {
            continue;
        }
        let key = row_str_or_empty(&r, "key");
        if !is_valid_key_token(&key) {
            warnings.push("Skipped an item with an unusable key.".to_owned());
            continue;
        }
        let has_parent = row_str(&r, "parent_key").is_some_and(|s| !s.is_empty());
        if item_in_dst(&key)?.is_some() {
            if !has_parent {
                skipped_items += 1;
            }
            continue;
        }
        let mut lib = 1i64;
        if let Some(p) = row_str(&r, "parent_key").filter(|s| !s.is_empty()) {
            if let Some(in_dst_lib) = item_in_dst(p)? {
                lib = in_dst_lib;
            } else if !fresh.contains_key(p) {
                orphans += 1;
                continue;
            }
        }
        fresh_order.push(key.clone());
        fresh.insert(key, FreshItem { row: r, lib });
    }
    if orphans > 0 {
        warnings.push(format!(
            "{orphans} note{} or attachment{} without a parent item {} not moved.",
            if orphans == 1 { "" } else { "s" },
            if orphans == 1 { "" } else { "s" },
            if orphans == 1 { "was" } else { "were" },
        ));
    }

    // Collections: parents first; cycles flattened
    let src_colls = if has_table(src, "collections") {
        src.query_rows("SELECT * FROM collections", &[])?
    } else {
        Vec::new()
    };
    let mut pending_colls: Vec<(String, SqlRow)> = Vec::new();
    let mut skipped_collections = 0usize;
    for c in src_colls {
        if !in_my_library(&c) {
            continue;
        }
        let k = row_str_or_empty(&c, "key");
        if !is_valid_key_token(&k) {
            continue;
        }
        if coll_in_dst(&k)? {
            skipped_collections += 1;
        } else {
            pending_colls.push((k, c));
        }
    }

    let mut new_colls: Vec<(SqlRow, bool)> = Vec::new();
    let mut placed: HashSet<String> = HashSet::new();
    let mut pending_keys: HashSet<String> = pending_colls.iter().map(|(k, _)| k.clone()).collect();
    while !pending_colls.is_empty() {
        let mut progressed = false;
        let mut next_pending = Vec::new();
        for (k, c) in pending_colls {
            let pk = row_str(&c, "parent_key").filter(|s| !s.is_empty());
            let ready = match pk {
                None => true,
                Some(p) => placed.contains(p) || coll_in_dst(p)? || !pending_keys.contains(p),
            };
            if ready {
                placed.insert(k.clone());
                pending_keys.remove(&k);
                new_colls.push((c, false));
                progressed = true;
            } else {
                next_pending.push((k, c));
            }
        }
        pending_colls = next_pending;
        if !progressed {
            for (_, c) in pending_colls {
                new_colls.push((c, true));
            }
            break;
        }
    }
    let coll_keys: HashSet<String> = new_colls
        .iter()
        .map(|(c, _)| row_str_or_empty(c, "key"))
        .collect();

    // Files
    let (by_key, ignored) = storage_entries(files);
    if ignored > 0 {
        warnings.push(format!(
            "{ignored} file{} in the zip {} not attachment files and {} ignored.",
            if ignored == 1 { "" } else { "s" },
            if ignored == 1 { "is" } else { "are" },
            if ignored == 1 { "was" } else { "were" },
        ));
    }

    let db_file = (dst.path() != ":memory:").then(|| dst.path());
    let root = own_storage_dir(db_file).unwrap_or_else(|| "storage".to_owned());
    let mut made: Vec<PathBuf> = Vec::new();
    let mut file_count = 0usize;
    let mut file_bytes = 0u64;
    let mut missing_files = 0usize;

    let attachment_rows: Vec<SqlRow> = if has_table(src, "attachments") {
        src.query_rows("SELECT * FROM attachments", &[])?
            .into_iter()
            .filter(|a| fresh.contains_key(&row_str_or_empty(a, "item_key")))
            .collect()
    } else {
        Vec::new()
    };
    let mut attachment_path: HashMap<String, Option<String>> = HashMap::new();

    let copy_and_merge = (|| -> Result<BrowserImportResult, ImportFailure> {
        for a in &attachment_rows {
            let key = row_str_or_empty(a, "item_key");
            let mode = row_str(a, "link_mode").unwrap_or("");
            if mode != "imported_file" && mode != "imported_url" {
                attachment_path.insert(key, None);
                continue;
            }
            let entries = by_key.get(&key.to_ascii_uppercase());
            let name = base_name(row_str(a, "path").unwrap_or(""));
            let main = entries.and_then(|list| {
                list.iter()
                    .find(|e| e.rel == name)
                    .or_else(|| list.iter().find(|e| e.rel.eq_ignore_ascii_case(name)))
            });
            let (Some(entries), Some(main_entry)) = (entries, main) else {
                missing_files += 1;
                attachment_path.insert(key, None);
                continue;
            };
            if name.is_empty() {
                missing_files += 1;
                attachment_path.insert(key, None);
                continue;
            }

            let folder = Path::new(&root).join(&key);
            let existed = folder.exists();
            // Register before writing so a failed write still rolls the partial folder back.
            if !existed {
                made.push(folder);
            }
            for e in entries {
                let rel_path = format!("{key}/{}", e.rel);
                let Some(target) = entry_target(&root, &rel_path) else {
                    warnings.push(format!("A file with an unsafe name in {key} was not moved."));
                    continue;
                };
                if let Some(parent) = Path::new(&target).parent() {
                    fs::create_dir_all(parent).map_err(|err| CoreError::Io(err.to_string()))?;
                }
                fs::write(&target, e.data).map_err(|err| CoreError::Io(err.to_string()))?;
                file_count += 1;
                file_bytes += e.data.len() as u64;
            }
            let target = entry_target(&root, &format!("{key}/{}", main_entry.rel));
            attachment_path.insert(key, target);
        }

        // Merge in one transaction
        let mut counts_top_level = 0usize;
        let mut counts_notes = 0usize;
        let mut counts_attachments = 0usize;
        let mut counts_annotations = 0usize;
        let mut counts_tags = 0usize;
        let mut counts_collections = 0usize;

        let coll_has_lib = have
            .get("collections")
            .is_some_and(|cols| cols.iter().any(|c| c == "library_id"));

        dst.begin_transaction()?;
        let tx_res = (|| -> Result<(), CoreError> {
            for (c, flatten) in &new_colls {
                let mut overrides = vec![("version", SqlValue::Integer(0))];
                if coll_has_lib {
                    overrides.push(("library_id", SqlValue::Integer(1)));
                }
                if *flatten {
                    overrides.push(("parent_key", SqlValue::Null));
                }
                if insert_row(dst, &have, "collections", c, &overrides)? {
                    counts_collections += 1;
                }
            }

            for k in &fresh_order {
                let item = &fresh[k];
                let mut overrides = vec![("version", SqlValue::Integer(0))];
                if dst_has_lib {
                    overrides.push(("library_id", SqlValue::Integer(item.lib)));
                }
                insert_row(dst, &have, "items", &item.row, &overrides)?;
                if row_str(&item.row, "parent_key").is_none_or(str::is_empty) {
                    counts_top_level += 1;
                }
                if row_str(&item.row, "item_type") == Some("note") {
                    counts_notes += 1;
                }
            }

            if have.contains_key("collection_items") {
                for m in src.query_rows("SELECT * FROM collection_items", &[])? {
                    let ik = row_str_or_empty(&m, "item_key");
                    let ck = row_str_or_empty(&m, "collection_key");
                    if !fresh.contains_key(&ik) || !(coll_keys.contains(&ck) || coll_in_dst(&ck)?) {
                        continue;
                    }
                    insert_row(dst, &have, "collection_items", &m, &[])?;
                }
            }

            if have.contains_key("item_tags") {
                for t in src.query_rows("SELECT * FROM item_tags", &[])? {
                    let ik = row_str_or_empty(&t, "item_key");
                    if fresh.contains_key(&ik) && insert_row(dst, &have, "item_tags", &t, &[])? {
                        counts_tags += 1;
                    }
                }
            }

            for a in &attachment_rows {
                let key = row_str_or_empty(a, "item_key");
                let path_val = match attachment_path.get(&key).and_then(|o| o.as_ref()) {
                    Some(p) => SqlValue::Text(p.clone()),
                    None => SqlValue::Null,
                };
                if insert_row(dst, &have, "attachments", a, &[("path", path_val)])? {
                    counts_attachments += 1;
                }
            }

            if have.contains_key("annotations") {
                for a in src.query_rows("SELECT * FROM annotations", &[])? {
                    let ak = row_str_or_empty(&a, "attachment_key");
                    let k = row_str_or_empty(&a, "key");
                    if !fresh.contains_key(&ak) || ann_in_dst(&k)? {
                        continue;
                    }
                    if insert_row(dst, &have, "annotations", &a, &[])? {
                        counts_annotations += 1;
                    }
                }
            }

            for &t in &["fulltext", "view_state"] {
                if !have.contains_key(t) {
                    continue;
                }
                for f in src.query_rows(&format!("SELECT * FROM {t}"), &[])? {
                    let ak = row_str_or_empty(&f, "attachment_key");
                    if fresh.contains_key(&ak) {
                        insert_row(dst, &have, t, &f, &[])?;
                    }
                }
            }

            Ok(())
        })();

        if let Err(e) = tx_res {
            let _ = dst.rollback();
            return Err(e.into());
        }
        dst.commit()?;
        made.clear();

        // Update search FTS index
        for k in &fresh_order {
            index_item(dst, k)?;
        }

        global_state().bump_rev();

        Ok(BrowserImportResult {
            top_level_items: counts_top_level,
            items: fresh.len(),
            notes: counts_notes,
            attachments: counts_attachments,
            annotations: counts_annotations,
            collections: counts_collections,
            tags: counts_tags,
            files: file_count,
            file_bytes,
            skipped_items,
            skipped_collections,
            missing_files,
            warnings,
            ms: started.elapsed().as_millis() as u64,
        })
    })();

    if copy_and_merge.is_err() {
        for dir in made {
            let _ = fs::remove_dir_all(dir);
        }
    }
    copy_and_merge
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map, Value};
    use zn_core::connector::attachments::{store_web_attachment, StoreOpts};
    use zn_core::db::collections::{create_collection, CreateCollectionOptions};
    use zn_core::db::items::{create_item, CreateItemOptions};
    use zn_core::db::tags::add_tags;
    use zn_core::search::fts::{search_items, SearchOpts};
    use zn_core::websync::zip::{write_zip, ZipWriteEntry};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zn-host-impbrowser-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn build_fixture_zip(tmp: &Path) -> (Vec<u8>, RusqliteBackend, String, String, String, String) {
        let src_path = tmp.join("browser.sqlite");
        let b = RusqliteBackend::open_library(&src_path.to_string_lossy()).unwrap();

        let coll = create_collection(&b, "Reading list", None, None, CreateCollectionOptions::default()).unwrap();
        let sub = create_collection(&b, "Methods", Some(&coll.key), None, CreateCollectionOptions::default()).unwrap();
        let shared = create_collection(&b, "Shared name", None, None, CreateCollectionOptions::default()).unwrap();

        let mut ov_data = Map::new();
        ov_data.insert("itemType".into(), Value::String("book".into()));
        ov_data.insert("title".into(), Value::String("In the browser (overlap)".into()));
        let overlap = create_item(&b, &ov_data, None, CreateItemOptions::default()).unwrap();
        let ov_key = overlap.data["key"].as_str().unwrap().to_owned();

        let mut fr_data = Map::new();
        fr_data.insert("itemType".into(), Value::String("journalArticle".into()));
        fr_data.insert("title".into(), Value::String("Only in the browser: quokka genomics".into()));
        fr_data.insert("collections".into(), json!([coll.key, sub.key, shared.key]));
        let fresh = create_item(&b, &fr_data, None, CreateItemOptions::default()).unwrap();
        let fr_key = fresh.data["key"].as_str().unwrap().to_owned();
        add_tags(&b, &fr_key, &["marsupial".into(), "to-read".into()]).unwrap();

        let pdf_bytes = b"%PDF-1.4\n% browser pdf\n";
        let att_key = store_web_attachment(
            &b,
            Some(&src_path.to_string_lossy()),
            &StoreOpts {
                parent_key: Some(&fr_key),
                library_id: None,
                collection_key: None,
                bytes: pdf_bytes,
                url: "https://example.org/quokka.pdf",
                title: Some("quokka.pdf"),
                content_type: "application/pdf",
                filename: Some("quokka.pdf"),
            },
        )
        .unwrap();

        b.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'document-worker', '2026-01-01T00:00:00Z')",
            &[SqlValue::Text(att_key.clone()), SqlValue::Text("quokka fulltext words".into())],
        ).unwrap();
        b.execute(
            "UPDATE attachments SET path = ? WHERE item_key = ?",
            &[SqlValue::Text(format!("attachments:storage/{att_key}/quokka.pdf")), SqlValue::Text(att_key.clone())],
        ).unwrap();
        b.query_rows("PRAGMA wal_checkpoint(TRUNCATE)", &[]).unwrap();

        let app_path = tmp.join("app.sqlite");
        let app = RusqliteBackend::open_library(&app_path.to_string_lossy()).unwrap();
        let mut ov_app = Map::new();
        ov_app.insert("itemType".into(), Value::String("book".into()));
        ov_app.insert("title".into(), Value::String("In the app (overlap)".into()));
        create_item(&app, &ov_app, None, CreateItemOptions { key: Some(ov_key.clone()), now_iso: None }).unwrap();
        create_collection(&app, "Shared name (app)", None, None, CreateCollectionOptions { key: Some(shared.key.clone()) }).unwrap();

        drop(b);
        let sqlite_bytes = fs::read(&src_path).unwrap();
        let storage_pdf = format!("storage/{att_key}/quokka.pdf");
        let storage_extra = format!("storage/{att_key}/extra/asset.txt");
        let zip = write_zip(&[
            ZipWriteEntry { name: "library.sqlite", data: &sqlite_bytes, deflate: false },
            ZipWriteEntry { name: &storage_pdf, data: pdf_bytes, deflate: false },
            ZipWriteEntry { name: &storage_extra, data: b"a snapshot asset", deflate: false },
            ZipWriteEntry { name: "README.txt", data: b"exported", deflate: false },
        ])
        .unwrap();

        (zip, app, ov_key, fr_key, att_key, sub.key)
    }

    #[test]
    fn merge_skips_overlap_imports_fresh_files_and_indexes_search() {
        let tmp = TempDir::new("merge");
        let (zip, app, ov_key, fr_key, att_key, sub_key) = build_fixture_zip(&tmp.0);

        let r = import_browser_library(&app, &zip).unwrap();
        assert_eq!(r.skipped_items, 1);
        assert_eq!(r.top_level_items, 1);
        assert_eq!(r.items, 2);
        assert_eq!(r.attachments, 1);
        assert_eq!(r.collections, 2);
        assert_eq!(r.skipped_collections, 1);
        assert_eq!(r.tags, 2);
        assert_eq!(r.files, 2);

        let ov_title = app
            .query_rows("SELECT title FROM items WHERE key = ?", &[SqlValue::Text(ov_key)])
            .unwrap()[0]
            .get_str("title")
            .unwrap()
            .to_owned();
        assert_eq!(ov_title, "In the app (overlap)");

        let sub_parent = app
            .query_rows("SELECT parent_key FROM collections WHERE key = ?", &[SqlValue::Text(sub_key)])
            .unwrap()[0]
            .get_str("parent_key")
            .unwrap()
            .to_owned();
        assert!(!sub_parent.is_empty());

        let stored_path = app
            .query_rows("SELECT path FROM attachments WHERE item_key = ?", &[SqlValue::Text(att_key.clone())])
            .unwrap()[0]
            .get_str("path")
            .unwrap()
            .to_owned();
        assert!(Path::new(&stored_path).exists());

        assert!(search_items(&app, "quokka", SearchOpts::default())
            .unwrap()
            .hits
            .iter()
            .any(|h| h.key == fr_key));
        assert!(search_items(&app, "fulltext words", SearchOpts::default())
            .unwrap()
            .hits
            .iter()
            .any(|h| h.key == fr_key));

        // Second merge adds nothing
        let again = import_browser_library(&app, &zip).unwrap();
        assert_eq!(again.items, 0);
        assert_eq!(again.collections, 0);
        assert_eq!(again.files, 0);
        assert_eq!(again.skipped_items, 2);
    }

    #[test]
    fn rejects_invalid_zips_newer_schema_and_rolls_back_folders_on_failure() {
        let tmp = TempDir::new("reject");
        let app_path = tmp.0.join("app.sqlite");
        let app = RusqliteBackend::open_library(&app_path.to_string_lossy()).unwrap();

        assert!(matches!(
            import_browser_library(&app, b"not a zip"),
            Err(ImportFailure::Import(e)) if e.status == 400
        ));

        let no_db = write_zip(&[ZipWriteEntry {
            name: "other.txt",
            data: b"hi",
            deflate: false,
        }])
        .unwrap();
        assert!(matches!(
            import_browser_library(&app, &no_db),
            Err(ImportFailure::Import(e)) if e.status == 400
        ));

        let bad_db = write_zip(&[ZipWriteEntry {
            name: "library.sqlite",
            data: b"not sqlite",
            deflate: false,
        }])
        .unwrap();
        assert!(matches!(
            import_browser_library(&app, &bad_db),
            Err(ImportFailure::Import(e)) if e.status == 400
        ));

        // Newer schema -> 409
        let newer_path = tmp.0.join("newer.sqlite");
        {
            let ndb = RusqliteBackend::open_library(&newer_path.to_string_lossy()).unwrap();
            ndb.execute(
                "UPDATE meta SET value = ? WHERE name = 'schema_version'",
                &[SqlValue::Text((SCHEMA_HEAD + 5).to_string())],
            )
            .unwrap();
        }
        let newer_zip = write_zip(&[ZipWriteEntry {
            name: "library.sqlite",
            data: &fs::read(&newer_path).unwrap(),
            deflate: false,
        }])
        .unwrap();
        assert!(matches!(
            import_browser_library(&app, &newer_zip),
            Err(ImportFailure::Import(e)) if e.status == 409
        ));

        // Rollback cleans up storage folders
        let (zip, _, _, _, att_key, _) = build_fixture_zip(&tmp.0);
        let fail_dir = tmp.0.join("fail_dir");
        fs::create_dir_all(&fail_dir).unwrap();
        let fail_path = fail_dir.join("fail.sqlite");
        let fail_db = RusqliteBackend::open_library(&fail_path.to_string_lossy()).unwrap();
        fail_db
            .execute_batch("CREATE TRIGGER fail_on_tag BEFORE INSERT ON item_tags BEGIN SELECT RAISE(ABORT, 'no tags'); END")
            .unwrap();
        assert!(import_browser_library(&fail_db, &zip).is_err());
        assert!(!fail_dir.join("storage").join(&att_key).exists());
    }
}
