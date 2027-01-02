//! Files the extension uploads (or that we fetch for it): stored as `imported_url` attachments (`core/src/connector/attachments.ts`).

use serde_json::{json, Map, Value};

use zn_db::db::attachments::insert_attachment_row;
use zn_db::db::collections::collection_exists;
use zn_db::db::keys::{derive_columns, generate_key, in_tx, resolve_now_iso};
use zn_db::db::libraries::{assert_writable, library_of_collection, library_of_item, USER_LIBRARY};
use zn_base::error::{CoreError, CoreResult};
use zn_db::files::storage::{
    assert_files_writable, guess_content_type, own_storage_dir, path_basename, path_extname,
    safe_filename, storage_target_for_with, storage_view_with, stored_form_for_new_link,
    FilesConfig, StorageView, TargetRequest,
};
use zn_io::dangerous::neutralise_executable_name;
use zn_search::search::fts::index_item;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::util::netguard::ParsedUrl;

fn ext_for_content_type(ct: &str) -> Option<&'static str> {
    match ct {
        "application/pdf" => Some(".pdf"),
        "application/epub+zip" => Some(".epub"),
        "text/html" => Some(".html"),
        "application/xhtml+xml" => Some(".xhtml"),
        "text/plain" => Some(".txt"),
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/gif" => Some(".gif"),
        "image/svg+xml" => Some(".svg"),
        "application/zip" => Some(".zip"),
        "application/json" => Some(".json"),
        "video/mp4" => Some(".mp4"),
        "audio/mpeg" => Some(".mp3"),
        _ => None,
    }
}

fn decode_uri_component(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn url_name(url: &str) -> String {
    let Ok(parsed) = ParsedUrl::parse(url) else {
        return String::new();
    };
    let last = parsed
        .path
        .split('/')
        .rfind(|seg| !seg.is_empty())
        .unwrap_or("");
    decode_uri_component(last).unwrap_or_default()
}

fn extract_four_digit_year(date: &str) -> Option<&str> {
    let bytes = date.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_digit = i + 4 < bytes.len() && bytes[i + 4].is_ascii_digit();
            if !prev_digit && !next_digit {
                return std::str::from_utf8(&bytes[i..i + 4]).ok();
            }
        }
        i += 1;
    }
    None
}

/// Zotero's default attachment base name: `"Smith - 2020 - Title"`, `"Smith and Jones - ..."`, `"Smith et al. - ..."`.
pub fn zotero_base_name(data: &Map<String, Value>) -> String {
    let all_creators: Vec<&Map<String, Value>> = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let authors: Vec<&Map<String, Value>> = all_creators
        .iter()
        .copied()
        .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .collect();
    let list: &[&Map<String, Value>] = if !authors.is_empty() {
        &authors
    } else if !all_creators.is_empty() {
        &all_creators[..1]
    } else {
        &[]
    };
    let last_of = |c: &Map<String, Value>| -> String {
        let ln = c
            .get("lastName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let nm = c
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        ln.or(nm).unwrap_or("").trim().to_owned()
    };
    let who = match list.len() {
        0 => String::new(),
        1 => last_of(list[0]),
        2 => format!("{} and {}", last_of(list[0]), last_of(list[1])),
        _ => format!("{} et al.", last_of(list[0])),
    };
    let year = data
        .get("date")
        .and_then(Value::as_str)
        .and_then(extract_four_digit_year)
        .unwrap_or("")
        .to_owned();
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .map(|s| s.trim().chars().take(100).collect::<String>())
        .unwrap_or_default();

    [who, year, title]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" - ")
}

fn trailing_short_ext(s: &str) -> Option<usize> {
    let dot = s.rfind('.')?;
    let ext = &s[dot + 1..];
    if (1..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(dot)
    } else {
        None
    }
}

/// File name for a downloaded attachment: `"Author - Year - Title.pdf"` under a parent, else from the title / URL.
pub fn attachment_file_name(
    parent: Option<&Map<String, Value>>,
    title: Option<&str>,
    url: Option<&str>,
    content_type: &str,
) -> String {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let from_url = url.map(url_name).unwrap_or_default();
    let url_ext = path_extname(&from_url);
    let mut ext = ext_for_content_type(&ct).unwrap_or(url_ext);
    if (ct == "application/octet-stream" || ct.is_empty()) && !url_ext.is_empty() {
        ext = url_ext;
    }

    let mut base = parent.map(zotero_base_name).unwrap_or_default();
    if base.is_empty() {
        let t = title.unwrap_or("").trim();
        if !t.is_empty() {
            base = t.to_owned();
        } else {
            let stripped = match trailing_short_ext(&from_url) {
                Some(dot) => &from_url[..dot],
                None => &from_url,
            };
            base = if stripped.is_empty() {
                "file".to_owned()
            } else {
                stripped.to_owned()
            };
        }
    }
    if let Some(dot) = trailing_short_ext(&base) {
        if base[dot..].eq_ignore_ascii_case(ext) {
            base.truncate(dot);
        }
    }
    let combined = format!("{base}{ext}");
    neutralise_executable_name(&safe_filename(&combined))
}

#[derive(Debug, Clone)]
pub struct StoreOpts<'a> {
    pub parent_key: Option<&'a str>,
    /// Where a file without a parent goes. `None`: the library of the collection, or My Library.
    pub library_id: Option<i64>,
    pub collection_key: Option<&'a str>,
    pub bytes: &'a [u8],
    pub url: &'a str,
    pub title: Option<&'a str>,
    pub content_type: &'a str,
    pub filename: Option<&'a str>,
}

pub(super) fn resolve_storage_context(
    db_file: Option<&str>,
    files_cfg: Option<&FilesConfig>,
    storage_cfg: Option<&StorageView>,
) -> (FilesConfig, StorageView) {
    if let (Some(f), Some(s)) = (files_cfg, storage_cfg) {
        return (f.clone(), s.clone());
    }
    #[cfg(not(target_arch = "wasm32"))]
    let cfg = files_cfg
        .cloned()
        .unwrap_or_else(|| zn_db::files::storage::read_config(db_file));
    #[cfg(target_arch = "wasm32")]
    let cfg = files_cfg.cloned().unwrap_or_default();

    let s = storage_cfg
        .cloned()
        .unwrap_or_else(|| storage_view_with(&cfg, db_file, None));
    (cfg, s)
}

fn cleanup_stored_files(fs: &dyn FsBackend, path: &str, custom: bool, dir: &str, extra_copy: Option<&str>) {
    let _ = fs.remove_file(path);
    if let Some(copy_path) = extra_copy {
        let _ = fs.remove_file(copy_path);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !custom {
        let _ = std::fs::remove_dir_all(dir);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (custom, dir);
}

/// Portable `storeWebAttachment` over `SqlBackend` + `FsBackend` (works on both native and wasm32).
pub fn store_web_attachment_with(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    db_file: Option<&str>,
    files_cfg: Option<&FilesConfig>,
    storage_cfg: Option<&StorageView>,
    zotero_base: Option<&str>,
    opts: &StoreOpts<'_>,
    now_iso_override: Option<&str>,
) -> CoreResult<String> {
    if opts.bytes.is_empty() {
        return Err(CoreError::http(400, "empty attachment"));
    }

    let parent_key = opts.parent_key.filter(|s| !s.is_empty());
    let mut parent_data: Option<Map<String, Value>> = None;
    if let Some(pk) = parent_key {
        let rows = db.query_rows(
            "SELECT parent_key, item_type, data FROM items WHERE key = ?",
            &[SqlValue::Text(pk.to_owned())],
        )?;
        let Some(row) = rows.first() else {
            return Err(CoreError::http(404, "parent item not found"));
        };
        let p_parent = row.get_str("parent_key").unwrap_or("");
        let p_type = row.get_str("item_type").unwrap_or("");
        if !p_parent.is_empty() || p_type == "attachment" || p_type == "note" {
            return Err(CoreError::http(
                400,
                "parent item must be a regular top-level item",
            ));
        }
        let raw_json = row.get_str("data").unwrap_or("{}");
        parent_data = Some(serde_json::from_str(raw_json)?);
    }

    let collection_key = if parent_key.is_some() {
        None
    } else {
        opts.collection_key.filter(|s| !s.is_empty())
    };
    if let Some(ck) = collection_key {
        if !collection_exists(db, ck)? {
            return Err(CoreError::http(404, format!("collection not found: {ck}")));
        }
    }

    let lib = if let Some(pk) = parent_key {
        library_of_item(db, pk)?.unwrap_or(USER_LIBRARY)
    } else if let Some(ck) = collection_key {
        library_of_collection(db, ck)?.unwrap_or(USER_LIBRARY)
    } else {
        opts.library_id.unwrap_or(USER_LIBRARY)
    };
    assert_writable(db, lib)?;
    assert_files_writable(db, lib)?;

    let fallback_name = opts
        .filename
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| url_name(opts.url));
    let guessed_ct = guess_content_type(&fallback_name);
    let raw_ct = if !opts.content_type.is_empty() {
        opts.content_type
    } else {
        guessed_ct.as_str()
    };
    let initial_ct = raw_ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    let initial_ct = if initial_ct.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        initial_ct
    };

    let name = neutralise_executable_name(&match opts.filename.filter(|s| !s.is_empty()) {
        Some(f) => safe_filename(f),
        None => attachment_file_name(
            parent_data.as_ref(),
            opts.title,
            Some(opts.url),
            &initial_ct,
        ),
    });

    let content_type = if !initial_ct.is_empty() && initial_ct != "application/octet-stream" {
        initial_ct
    } else {
        guess_content_type(&name)
    };

    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }

    let (f_cfg, mut s_view) = resolve_storage_context(db_file, files_cfg, storage_cfg);
    if lib != USER_LIBRARY {
        // Groups have no linked files.
        s_view.dir = None;
    }
    let own_dir = own_storage_dir(db_file);
    let target = storage_target_for_with(
        db,
        &s_view,
        own_dir.as_deref(),
        &TargetRequest {
            key: key.clone(),
            name: name.clone(),
            parent_key: parent_key.map(str::to_owned),
            collection_key: collection_key.map(str::to_owned),
            force: false,
            keep_name: false,
        },
        &|p| fs.exists(p),
    )?;

    if let Err(e) = (|| -> CoreResult<()> {
        fs.create_dir_all(&target.dir)?;
        fs.write_bytes(&target.path, opts.bytes)?;
        let sz = fs.file_size(&target.path)?;
        if sz != opts.bytes.len() as u64 {
            return Err(CoreError::Io(
                "the stored file is not the size it should be".into(),
            ));
        }
        Ok(())
    })() {
        cleanup_stored_files(fs, &target.path, target.custom, &target.dir, None);
        return Err(CoreError::http(500, format!("could not store the file: {e}")));
    }

    let mut extra_copy: Option<String> = None;
    if let Some(ref ct) = target.copy_to {
        if fs.create_dir_all(&ct.dir).is_ok() && fs.write_bytes(&ct.path, opts.bytes).is_ok() {
            extra_copy = Some(ct.path.clone());
        }
    }

    let managed = target.mode == "linked_file";
    let link_mode = if managed { "linked_file" } else { "imported_url" };
    let db_path = if managed {
        stored_form_for_new_link(&f_cfg, zotero_base, &target.path)
    } else {
        target.path.clone()
    };
    let file_name = path_basename(&target.path).to_owned();

    let add_file_title = target.title.as_deref().unwrap_or(&name);
    let title = if managed && !add_file_title.is_empty() && add_file_title != name {
        add_file_title.to_owned()
    } else {
        opts.title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if !add_file_title.is_empty() {
                    add_file_title.to_owned()
                } else {
                    name.clone()
                }
            })
    };

    let now = resolve_now_iso(db, now_iso_override);
    let mut tags_vec: Vec<(String, i64)> = Vec::new();
    let mut tags_json: Vec<Value> = Vec::new();
    if let Some(ref t) = target.tag {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            tags_vec.push((trimmed.to_owned(), 0));
            tags_json.push(json!({ "tag": trimmed }));
        }
    }

    let mut data = Map::new();
    data.insert("key".into(), Value::String(key.clone()));
    data.insert("itemType".into(), Value::String("attachment".into()));
    data.insert("linkMode".into(), Value::String(link_mode.into()));
    data.insert("title".into(), Value::String(title));
    data.insert("contentType".into(), Value::String(content_type.clone()));
    data.insert("filename".into(), Value::String(file_name));
    data.insert("url".into(), Value::String(opts.url.to_owned()));
    data.insert("accessDate".into(), Value::String(now.clone()));
    if content_type == "text/html" || content_type == "application/xhtml+xml" {
        data.insert("charset".into(), Value::String("utf-8".into()));
    }
    if let Some(pk) = parent_key {
        data.insert("parentItem".into(), Value::String(pk.to_owned()));
    }
    if managed {
        data.insert("path".into(), Value::String(target.path.clone()));
    }
    data.insert("tags".into(), Value::Array(tags_json));
    data.insert("relations".into(), Value::Object(Map::new()));
    data.insert(
        "collections".into(),
        Value::Array(
            collection_key
                .map(|c| vec![Value::String(c.to_owned())])
                .unwrap_or_default(),
        ),
    );
    data.insert("dateAdded".into(), Value::String(now.clone()));
    data.insert("dateModified".into(), Value::String(now.clone()));

    let cols = derive_columns(&data);
    let data_json = serde_json::to_string(&data)?;

    let sql_res = in_tx(db, || {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(key.clone()),
                parent_key
                    .map(|p| SqlValue::Text(p.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication
                    .map(SqlValue::Text)
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now.clone()),
                SqlValue::Integer(lib),
            ],
        )?;
        insert_attachment_row(
            db,
            &key,
            link_mode,
            Some(&content_type),
            Some(&db_path),
            Some(opts.url),
        )?;
        if let Some(ck) = collection_key {
            db.execute(
                "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[SqlValue::Text(ck.to_owned()), SqlValue::Text(key.clone())],
            )?;
        }
        for (t, ty) in &tags_vec {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                &[
                    SqlValue::Text(key.clone()),
                    SqlValue::Text(t.clone()),
                    SqlValue::Integer(*ty),
                ],
            )?;
        }
        Ok(())
    });

    if let Err(e) = sql_res {
        cleanup_stored_files(
            fs,
            &target.path,
            target.custom,
            &target.dir,
            extra_copy.as_deref(),
        );
        return Err(e);
    }

    #[cfg(not(target_arch = "wasm32"))]
    zn_db::db::attachments::clear_file_cache();

    index_item(db, &key)?;
    if let Some(pk) = parent_key {
        index_item(db, pk)?;
    }

    Ok(key)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn store_web_attachment(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    opts: &StoreOpts<'_>,
) -> CoreResult<String> {
    store_web_attachment_with(
        db,
        &zn_db::files::storage::NativeFs,
        db_file,
        None,
        None,
        None,
        opts,
        None,
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::items::{create_item, get_item_detail, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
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

    #[test]
    fn zotero_naming_and_executable_neutralisation() {
        let parent: Map<String, Value> = serde_json::from_value(json!({
            "creators": [
                { "firstName": "Jane", "lastName": "Smith", "creatorType": "author" },
                { "firstName": "Raj", "lastName": "Patel", "creatorType": "author" }
            ],
            "date": "2023-11-02",
            "title": "Outcomes after liver transplantation"
        }))
        .unwrap();
        assert_eq!(
            zotero_base_name(&parent),
            "Smith and Patel - 2023 - Outcomes after liver transplantation"
        );
        assert_eq!(
            attachment_file_name(
                Some(&parent),
                Some("Full Text PDF"),
                Some("https://www.bmj.com/x.pdf"),
                "application/pdf"
            ),
            "Smith and Patel - 2023 - Outcomes after liver transplantation.pdf"
        );
        assert_eq!(
            attachment_file_name(
                None,
                None,
                Some("https://example.org/setup.exe"),
                "application/octet-stream"
            ),
            "setup.exe.txt"
        );
    }

    #[test]
    fn stores_imported_url_attachment_and_cleans_up_on_sql_error() {
        let dir = TempDir::new("zn-conn-att");
        let db_path = dir.0.join("lib.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();

        let parent_input: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "journalArticle",
            "title": "Outcomes after liver transplantation",
            "creators": [
                { "firstName": "Jane", "lastName": "Smith", "creatorType": "author" },
                { "firstName": "Raj", "lastName": "Patel", "creatorType": "author" }
            ],
            "date": "2023-11-02"
        }))
        .unwrap();
        let parent = create_item(&db, &parent_input, None, CreateItemOptions::default()).unwrap();
        let parent_key = parent.data.get("key").and_then(Value::as_str).unwrap();

        let pdf = b"%PDF-1.4\n% test\n%%EOF\n";
        let att_key = store_web_attachment(
            &db,
            Some(&db_str),
            &StoreOpts {
                parent_key: Some(parent_key),
                library_id: None,
                collection_key: None,
                bytes: pdf,
                url: "https://www.bmj.com/x.pdf",
                title: Some("Full Text PDF"),
                content_type: "application/pdf",
                filename: None,
            },
        )
        .unwrap();

        let att = get_item_detail(&db, &att_key).unwrap().unwrap();
        assert_eq!(
            att.data.get("linkMode").and_then(Value::as_str),
            Some("imported_url")
        );
        assert_eq!(
            att.data.get("filename").and_then(Value::as_str),
            Some("Smith and Patel - 2023 - Outcomes after liver transplantation.pdf")
        );
        let stored_file = dir
            .0
            .join("storage")
            .join(&att_key)
            .join("Smith and Patel - 2023 - Outcomes after liver transplantation.pdf");
        assert!(stored_file.exists());
        assert_eq!(std::fs::read(&stored_file).unwrap(), pdf);
    }
}
