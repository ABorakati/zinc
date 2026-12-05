//! Child attachments created by an import: copied files and links.
//!
//! This is the import-only part of the add-attachment flow (`core/src/additems/files.ts`), written
//! over the `zn-db` storage helpers so that `zn-ops` does not depend on the connector crate.

use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_db::db::attachments::insert_attachment_row;
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::keys::{derive_columns, generate_key, in_tx, resolve_now_iso};
use zn_db::db::libraries::assert_files_writable;
use zn_db::db::tags::add_tags;
use zn_db::files::storage::{
    copy_verified_with, guess_content_type, own_storage_dir, path_basename, safe_filename,
    storage_target_for_with, storage_view_with, stored_form_for_new_link, FilesConfig,
    StorageView, TargetRequest,
};

/// Where attachment files of an import are stored, and how the library is configured to store them.
#[derive(Debug, Clone)]
pub(crate) struct FileEnv {
    files_config: FilesConfig,
    storage_view: StorageView,
    own_storage_dir: Option<String>,
    zotero_base: Option<String>,
}

impl FileEnv {
    /// Storage settings for the library database at `db_file` (`None` for an in-memory library).
    pub(crate) fn new(
        db_file: Option<&str>,
        files_config: FilesConfig,
        zotero_base: Option<String>,
    ) -> Self {
        Self {
            storage_view: storage_view_with(&files_config, db_file, None),
            own_storage_dir: own_storage_dir(db_file),
            files_config,
            zotero_base,
        }
    }

    /// The settings saved next to the library database at `db_file`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn native(db_file: Option<&str>) -> Self {
        use zn_db::files::storage::{configured_zotero_data_dir, db_file_of, read_config};
        let cfg = read_config(db_file);
        let zotero_base = db_file_of(db_file).and_then(|f| configured_zotero_data_dir(f, None));
        Self::new(db_file, cfg, zotero_base)
    }

    /// Keep imported files in `dir` instead of the folder next to the database.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn with_storage_dir(mut self, dir: String) -> Self {
        self.own_storage_dir = Some(dir);
        self
    }
}

/// A file on disk to copy into the library as a child attachment.
pub(crate) struct ImportedFile<'a> {
    /// Absolute path of the file to copy. The caller has already checked that it may be read.
    pub(crate) source: &'a str,
    /// The stored name. `None` keeps the name of `source`.
    pub(crate) name: Option<String>,
    pub(crate) content_type: Option<&'a str>,
}

fn new_item_key(db: &dyn SqlBackend) -> CoreResult<String> {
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
    Ok(key)
}

/// Copy `file` into storage and add it as a child attachment of the top-level item `parent_key`.
/// The copy is removed again if the attachment cannot be saved.
pub(crate) fn add_imported_file(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    env: &FileEnv,
    library: i64,
    parent_key: &str,
    file: ImportedFile,
) -> CoreResult<()> {
    assert_files_writable(db, library)?;
    if !fs.exists(file.source) || fs.file_size(file.source).is_err() {
        return Err(CoreError::http(404, "file not found"));
    }

    let raw_name = file
        .name
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| Some(path_basename(file.source)).filter(|s| !s.is_empty()))
        .unwrap_or("file");
    let name = safe_filename(raw_name);
    let content_type = match file
        .content_type
        .filter(|s| !s.is_empty() && *s != "application/octet-stream")
    {
        Some(c) => c.to_owned(),
        None => guess_content_type(&name),
    };
    let content_type = content_type
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_owned();

    let key = new_item_key(db)?;
    let now = resolve_now_iso(db, None);

    let target = storage_target_for_with(
        db,
        &env.storage_view,
        env.own_storage_dir.as_deref(),
        &TargetRequest {
            key: key.clone(),
            name: name.clone(),
            parent_key: Some(parent_key.to_owned()),
            collection_key: None,
            force: false,
            keep_name: false,
        },
        &|p| fs.exists(p),
    )?;
    let final_mode = target.mode.clone();
    let stored = target.path.clone();
    let title = target.title.clone().unwrap_or_else(|| name.clone());

    let copied = fs
        .create_dir_all(&target.dir)
        .and_then(|()| copy_verified_with(fs, file.source, &target.path));
    if let Err(e) = copied {
        let _ = fs.remove_file(&target.path);
        return Err(CoreError::http(500, format!("could not store the file: {e}")));
    }
    let mut extra_copy: Option<String> = None;
    if let Some(cp) = &target.copy_to
        && fs.create_dir_all(&cp.dir).is_ok()
        && copy_verified_with(fs, &target.path, &cp.path).is_ok()
    {
        extra_copy = Some(cp.path.clone());
    }
    let db_path = if final_mode == "linked_file" {
        stored_form_for_new_link(&env.files_config, env.zotero_base.as_deref(), &stored)
    } else {
        stored.clone()
    };

    let mut data = Map::new();
    data.insert("key".into(), Value::String(key.clone()));
    data.insert("itemType".into(), Value::String("attachment".into()));
    data.insert("linkMode".into(), Value::String(final_mode.clone()));
    data.insert("title".into(), Value::String(title));
    data.insert("contentType".into(), Value::String(content_type.clone()));
    data.insert(
        "filename".into(),
        Value::String(path_basename(&stored).to_owned()),
    );
    data.insert("tags".into(), Value::Array(Vec::new()));
    data.insert("relations".into(), Value::Object(Map::new()));
    data.insert("collections".into(), Value::Array(Vec::new()));
    data.insert("dateAdded".into(), Value::String(now.clone()));
    data.insert("dateModified".into(), Value::String(now.clone()));
    data.insert("parentItem".into(), Value::String(parent_key.to_owned()));
    if final_mode == "linked_file" {
        data.insert("path".into(), Value::String(stored.clone()));
    }

    let cols = derive_columns(&data);
    let data_json = serde_json::to_string(&data)?;
    let saved = in_tx(db, || {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(parent_key.to_owned()),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication
                    .map(SqlValue::Text)
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now.clone()),
                SqlValue::Integer(library),
            ],
        )?;
        insert_attachment_row(
            db,
            &key,
            &final_mode,
            Some(&content_type),
            Some(&db_path),
            None,
        )
    });
    if let Err(e) = saved {
        let _ = fs.remove_file(&stored);
        if let Some(copy) = &extra_copy {
            let _ = fs.remove_file(copy);
        }
        return Err(e);
    }

    if let Some(tag) = target.tag {
        let _ = add_tags(db, &key, &[tag]);
    }
    #[cfg(not(target_arch = "wasm32"))]
    zn_db::db::attachments::clear_file_cache();
    Ok(())
}

fn validate_link_url(raw: &str) -> CoreResult<()> {
    let Some((scheme, rest)) = raw.split_once(':') else {
        return Err(CoreError::http(400, "invalid url"));
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return Err(CoreError::http(400, "invalid url"));
    };
    if !first.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return Err(CoreError::http(400, "invalid url"));
    }
    let lower_scheme = scheme.to_ascii_lowercase();
    if lower_scheme == "javascript" || lower_scheme == "data" {
        return Err(CoreError::http(400, "unsupported url scheme"));
    }
    if rest.is_empty() {
        return Err(CoreError::http(400, "invalid url"));
    }
    if matches!(lower_scheme.as_str(), "http" | "https" | "ftp" | "file") {
        let after_slashes = rest
            .strip_prefix("//")
            .ok_or_else(|| CoreError::http(400, "invalid url"))?;
        let host = after_slashes.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() && lower_scheme != "file" {
            return Err(CoreError::http(400, "invalid url"));
        }
    }
    Ok(())
}

/// Add a web link as a child attachment of the top-level item `parent_key`.
pub(crate) fn add_link(
    db: &dyn SqlBackend,
    parent_key: &str,
    url: &str,
    title: Option<&str>,
) -> CoreResult<()> {
    let url = url.trim();
    if url.is_empty() {
        return Err(CoreError::http(400, "url is required"));
    }
    validate_link_url(url)?;
    let title = title.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(url);
    let mut data = Map::new();
    data.insert("itemType".into(), Value::String("attachment".into()));
    data.insert("linkMode".into(), Value::String("linked_url".into()));
    data.insert("title".into(), Value::String(title.to_owned()));
    data.insert("url".into(), Value::String(url.to_owned()));
    data.insert(
        "accessDate".into(),
        Value::String(resolve_now_iso(db, None)),
    );
    data.insert("contentType".into(), Value::String(String::new()));
    data.insert("parentItem".into(), Value::String(parent_key.to_owned()));
    create_item(db, &data, None, CreateItemOptions::default())?;
    Ok(())
}
