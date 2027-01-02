//! The zotero.org sync service (`core/src/websync/service.ts`) and attachment file sync (`core/src/websync/files.ts`).
//!
//! Serialises pull, push, and file operations over `&dyn SqlBackend`, `&dyn FsBackend`, and `&dyn HttpBackend`
//! so the full sync engine runs identically on native targets and `wasm32-unknown-unknown`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::{format_iso_utc, in_tx, resolve_now_iso};
use zn_db::db::libraries::{
    GroupInfo, GroupOwner, Library, USER_LIBRARY, get_library, get_library_owner, list_libraries,
    mark_groups_removed, set_library_owner, upsert_group_library,
};
use zn_base::error::{CoreError, CoreResult};
use zn_db::files::replace::is_whole_pdf;
use zn_db::files::storage::{
    FilesConfig, config_file_for, db_file_of, join_rel, path_basename, path_dirname, path_extname,
    read_config_from_str,
};
use crate::import::resolve_files::md5_bytes;
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend, SqlValue};
use crate::websync::client::{
    SyncStep,
    ClientOptions, RequestInitEx, STORAGE_QUOTA_ERROR_CODE, ZoteroWebClient, api_base,
    default_now_ms, default_sleep_ms, failure, form_urlencode, format_storage_quota_message,
    header_ci, is_ok_status, is_precondition_failed, is_storage_quota_error,
    is_storage_quota_status_or_body, resolve_url,
};
use crate::websync::keystore::{KeyStore, get_default_key_store};
use crate::sync::link::is_linked;
use crate::websync::library::{LibraryRef, group_ref, user_ref, web_versions};
use crate::websync::pull::{PullContext, pull_once};
use crate::websync::push::{PushContext, PushResult, pending_count, push_once};
use crate::websync::state::{
    FilesMode, STORAGE_QUOTA_STATE_KEY, SyncModeName, files_mode, get_state, set_state, sync_mode,
};
use crate::websync::webdav_files::{WebDavFiles, download_from_webdav, upload_to_webdav};
use crate::websync::zip::{entry_target, is_zip, read_zip};

pub const BROWSER_DB_FILE: &str = "/opfs/zinc/library.sqlite";
pub const BROWSER_DATA_DIR: &str = "/opfs/zinc";
pub const OPAQUE_REDIRECT_MESSAGE: &str = "the browser hid the file redirect (opaqueredirect): set the sync option fileRedirect to \"follow\" and install the declarativeNetRequest rule that removes Zotero-API-Key for hosts other than api.zotero.org";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileRedirect {
    #[default]
    Manual,
    Follow,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileJob {
    pub done: usize,
    pub total: usize,
    pub failed: usize,
    /// How many of the failed files are too large to be downloaded.
    #[serde(default)]
    pub too_large: usize,
    pub bytes: u64,
    pub running: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotCheck {
    pub imported: usize,
    pub missing_locally: usize,
    pub on_server: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesCheckSample {
    pub key: String,
    pub title: String,
    pub on_server: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesCheck {
    pub imported: usize,
    pub missing_locally: usize,
    pub snapshots: SnapshotCheck,
    pub on_server: usize,
    pub not_on_server: usize,
    pub unknown: usize,
    pub sample: Vec<FilesCheckSample>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileResult {
    pub downloaded: usize,
    pub uploaded: usize,
    pub conflicts: usize,
    pub failed: usize,
    /// How many of the failed files are too large to be downloaded.
    #[serde(default)]
    pub too_large: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_quota_exceeded: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedAttachment {
    pub key: String,
    pub title: String,
    pub path: Option<String>,
    pub filename: String,
    pub md5: Option<String>,
    /// Modification time of the synced file, in milliseconds.
    pub mtime: Option<i64>,
    pub link_mode: String,
    pub snapshot: bool,
}

pub struct FilesContext<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub http: &'a dyn HttpBackend,
    pub client: &'a ZoteroWebClient,
    pub user_id: i64,
    pub ref_lib: Option<LibraryRef>,
    pub storage_dir: &'a str,
    pub file_redirect: FileRedirect,
    pub should_stop: Option<&'a dyn Fn() -> bool>,
    /// Keeps the files on a WebDAV server instead of zotero.org. Only for My Library: files of
    /// group libraries are always on zotero.org.
    pub webdav: Option<&'a WebDavFiles<'a>>,
}

fn ref_of(ctx: &FilesContext<'_>) -> LibraryRef {
    ctx.ref_lib
        .clone()
        .unwrap_or_else(|| user_ref(ctx.user_id))
}

fn safe_name(name: &str, fallback: &str) -> String {
    let normalized = name.replace('\\', "/");
    let base = path_basename(&normalized);
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        match ch {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\u{0000}'..='\u{001f}' => cleaned.push('_'),
            _ => cleaned.push(ch),
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn imported_attachments(
    db: &dyn SqlBackend,
    library_id: i64,
) -> CoreResult<Vec<ImportedAttachment>> {
    let rows = db.query_rows(
        "SELECT a.item_key AS key, a.link_mode, a.content_type, a.path, i.title, i.data
         FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE a.link_mode IN ('imported_file', 'imported_url') AND i.library_id = ? ORDER BY a.item_key",
        &[SqlValue::Integer(library_id)],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let key = r.get_str("key").unwrap_or("").to_owned();
        let link_mode = r.get_str("link_mode").unwrap_or("").to_owned();
        let ct = r.get_str("content_type").unwrap_or("");
        let ct_lower = ct.to_ascii_lowercase();
        let snapshot = link_mode == "imported_url"
            && (ct_lower.starts_with("text/html") || ct_lower.starts_with("application/xhtml"));
        let path = r.get_str("path").map(str::to_owned);
        let title_col = r.get_str("title").unwrap_or("");
        let data: Map<String, Value> = r
            .get_str("data")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let raw_filename = data
            .get("filename")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| path.as_deref().map(|p| path_basename(p).to_owned()))
            .unwrap_or_else(|| title_col.to_owned());
        let filename = safe_name(&raw_filename, &key);
        let md5 = data
            .get("md5")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        out.push(ImportedAttachment {
            key: key.clone(),
            title: if title_col.is_empty() {
                key
            } else {
                title_col.to_owned()
            },
            path,
            filename,
            md5,
            mtime: data.get("mtime").and_then(Value::as_i64),
            link_mode,
            snapshot,
        });
    }
    Ok(out)
}

pub fn missing_locally(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    library_id: i64,
) -> CoreResult<Vec<ImportedAttachment>> {
    let all = imported_attachments(db, library_id)?;
    Ok(all
        .into_iter()
        .filter(|a| match a.path.as_deref() {
            None => true,
            Some(p) => !fs.exists(p),
        })
        .collect())
}

fn on_server(ctx: &FilesContext<'_>, key: &str) -> Option<bool> {
    let prefix = ref_of(ctx).prefix;
    let res = ctx
        .client
        .request(
            ctx.http,
            "GET",
            &format!("{prefix}/items/{key}/file"),
            RequestInitEx::default(),
        )
        .ok()?;
    if res.status == 0 || matches!(res.status, 200 | 301 | 302 | 303 | 307) {
        Some(true)
    } else if res.status == 404 {
        Some(false)
    } else {
        None
    }
}

pub fn check_files(ctx: &FilesContext<'_>) -> CoreResult<FilesCheck> {
    let lib_id = ref_of(ctx).id;
    let all = imported_attachments(ctx.db, lib_id)?;
    let imported = all.len();
    let missing = missing_locally(ctx.db, ctx.fs, lib_id)?;
    let mut out = FilesCheck {
        imported,
        missing_locally: missing.len(),
        snapshots: SnapshotCheck {
            imported: all.iter().filter(|a| a.snapshot).count(),
            missing_locally: missing.iter().filter(|a| a.snapshot).count(),
            on_server: 0,
        },
        ..Default::default()
    };
    for a in &missing {
        let s = on_server(ctx, &a.key);
        if s == Some(true) && a.snapshot {
            out.snapshots.on_server += 1;
        }
        match s {
            Some(true) => out.on_server += 1,
            Some(false) => out.not_on_server += 1,
            None => out.unknown += 1,
        }
        if out.sample.len() < 20 {
            out.sample.push(FilesCheckSample {
                key: a.key.clone(),
                title: a.title.clone(),
                on_server: s,
            });
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FileBase {
    md5: String,
    mtime: i64,
    size: u64,
}

pub(super) fn base_name(key: &str) -> String {
    format!("web_file_md5:{key}")
}

fn get_file_base(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<FileBase>> {
    let Some(raw) = get_state(db, &base_name(key))? else {
        return Ok(None);
    };
    let Ok(v) = serde_json::from_str::<FileBase>(&raw) else {
        return Ok(None);
    };
    if v.md5.is_empty() {
        return Ok(None);
    }
    Ok(Some(v))
}

pub(super) fn file_mtime_ms(path: &str) -> Option<i64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::time::UNIX_EPOCH;
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?;
        let d = modified.duration_since(UNIX_EPOCH).ok()?;
        Some(d.as_millis() as i64)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        None
    }
}

pub(super) fn set_file_base(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    key: &str,
    path: &str,
    md5: &str,
) -> CoreResult<()> {
    let mtime = file_mtime_ms(path).unwrap_or(0);
    let size = fs.file_size(path).unwrap_or(0);
    record_file_base(db, key, md5, mtime, size)
}

/// Records the file both sides agree on, as it was when it was read.
pub(super) fn record_file_base(
    db: &dyn SqlBackend,
    key: &str,
    md5: &str,
    mtime: i64,
    size: u64,
) -> CoreResult<()> {
    let fb = FileBase {
        md5: md5.to_ascii_lowercase(),
        mtime,
        size,
    };
    let json = serde_json::to_string(&fb)?;
    set_state(db, &base_name(key), Some(&json))
}

pub(super) fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn put_file(fs: &dyn FsBackend, path: &str, data: &[u8]) -> CoreResult<()> {
    let dir = path_dirname(path);
    if !dir.is_empty() {
        fs.create_dir_all(&dir)?;
    }
    fs.write_bytes(path, data)
}

const DAMAGED_PDF: &str = "the new file is a damaged PDF; the one here was kept";

/// A PDF that can be read is not replaced by one that cannot, even when that is what was uploaded.
pub(super) fn keep_whole_pdf(ctx: &FilesContext<'_>, a: &ImportedAttachment, new: &[u8]) -> CoreResult<()> {
    if !path_extname(&a.filename).eq_ignore_ascii_case(".pdf") || is_whole_pdf(new) {
        return Ok(());
    }
    let here = a.path.as_deref().filter(|p| ctx.fs.exists(p)).map(|p| ctx.fs.read_bytes(p)).transpose()?;
    if here.is_some_and(|old| is_whole_pdf(&old)) {
        return Err(CoreError::InvalidInput(DAMAGED_PDF.to_owned()));
    }
    Ok(())
}

pub fn download_one(
    ctx: &FilesContext<'_>,
    a: &ImportedAttachment,
    conflict_copy: Option<&str>,
) -> CoreResult<u64> {
    if let Some(webdav) = ctx.webdav {
        return download_from_webdav(ctx, webdav, a, conflict_copy);
    }
    let prefix = ref_of(ctx).prefix;
    let req_path = format!("{prefix}/items/{}/file", a.key);
    let res = ctx
        .client
        .request(ctx.http, "GET", &req_path, RequestInitEx::default())?;

    let bytes = if res.status == 0 {
        return Err(CoreError::Io(OPAQUE_REDIRECT_MESSAGE.to_owned()));
    } else if (300..400).contains(&res.status) {
        let loc = header_ci(&res.headers, "location")
            .ok_or_else(|| CoreError::Io("redirect without a location".to_owned()))?;
        let base_req_url = format!("{}{}", ctx.client.base(), req_path);
        let target_url = resolve_url(&base_req_url, loc);
        let file_res =
            ctx.client
                .external(ctx.http, "GET", &target_url, BTreeMap::new(), None)?;
        if !is_ok_status(file_res.status) {
            return Err(CoreError::Io(format!(
                "file download answered {}",
                file_res.status
            )));
        }
        file_res.body
    } else if is_ok_status(res.status) {
        res.body
    } else {
        return Err(failure(&res));
    };

    let dir = join_rel(ctx.storage_dir, &a.key);
    let target = conflict_copy
        .map(str::to_owned)
        .unwrap_or_else(|| join_rel(&dir, &a.filename));

    if a.snapshot && is_zip(&bytes) {
        let entries = read_zip(&bytes)?;
        let filtered: Vec<_> = entries
            .into_iter()
            .filter(|e| !e.name.starts_with(".zotero-"))
            .collect();
        for e in &filtered {
            if let Some(file) = entry_target(&dir, &e.name) {
                let _ = put_file(ctx.fs, &file, &e.data);
            }
        }
        if !ctx.fs.exists(&target) {
            let alt = filtered
                .iter()
                .find(|e| percent_decode_lossy(&e.name) == a.filename)
                .ok_or_else(|| {
                    CoreError::Io("the snapshot archive does not contain its main file".to_owned())
                })?;
            put_file(ctx.fs, &target, &alt.data)?;
        }
    } else {
        let md5 = md5_bytes(&bytes);
        if let Some(ref expected) = a.md5 {
            if md5 != expected.to_ascii_lowercase() {
                return Err(CoreError::Io(
                    "downloaded file does not match its checksum".to_owned(),
                ));
            }
        }
        if conflict_copy.is_none() {
            keep_whole_pdf(ctx, a, &bytes)?;
        }
        put_file(ctx.fs, &target, &bytes)?;
        if conflict_copy.is_none() && !a.snapshot {
            set_file_base(ctx.db, ctx.fs, &a.key, &target, &md5)?;
        }
    }

    if conflict_copy.is_some() {
        return Ok(bytes.len() as u64);
    }

    without_outbox(ctx.db, || set_attachment_path(ctx.db, &a.key, &target))?;
    Ok(bytes.len() as u64)
}

pub(super) fn set_attachment_path(db: &dyn SqlBackend, key: &str, path: &str) -> CoreResult<()> {
    db.execute(
        "UPDATE attachments SET path = ? WHERE item_key = ?",
        &[SqlValue::Text(path.to_owned()), SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

/// Records which file (MD5 and modification time) the item stands for.
pub(super) fn set_item_file(
    db: &dyn SqlBackend,
    key: &str,
    md5: &str,
    mtime: i64,
) -> CoreResult<()> {
    db.execute(
        "UPDATE items SET data = json_set(data, '$.md5', ?, '$.mtime', ?) WHERE key = ?",
        &[
            SqlValue::Text(md5.to_owned()),
            SqlValue::Integer(mtime),
            SqlValue::Text(key.to_owned()),
        ],
    )?;
    Ok(())
}

/// Unlinks the library from its zotero.org account, so that another one can be used. Nothing in the
/// library is deleted. What is known about the old account must not be believed about the new one.
pub fn forget_account(db: &dyn SqlBackend) -> CoreResult<()> {
    in_tx(db, || {
        db.execute_batch(
            "DELETE FROM websync_versions; DELETE FROM sync_base; DELETE FROM sync_pristine; DELETE FROM sync_sent;
             UPDATE libraries SET web_version = 0, web_write_version = 0, group_version = 0;
             DELETE FROM sync_state WHERE name LIKE 'web!_%!_lib%' ESCAPE '!' OR name LIKE 'web!_file!_md5:%' ESCAPE '!'
                OR name LIKE 'web!_link!_path:%' ESCAPE '!';",
        )?;
        if is_linked(db)? {
            db.execute("DELETE FROM zotero_shown", &[])?;
        }
        for name in [
            "web_bound_user_id",
            "web_user_id",
            "web_username",
            "web_can_write",
            "web_files_access",
            "web_groups_access",
            "web_error",
            STORAGE_QUOTA_STATE_KEY,
            "web_library_version",
            "web_write_version",
            "web_retry",
            "web_last_pull_at",
            "web_last_push_at",
        ] {
            set_state(db, name, None)?;
        }
        Ok(())
    })
}

/// Runs `write` in a transaction whose changes are not queued for zotero.org.
pub(super) fn without_outbox(
    db: &dyn SqlBackend,
    write: impl FnOnce() -> CoreResult<()>,
) -> CoreResult<()> {
    db.begin_transaction()?;
    let written = (|| {
        db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        write()?;
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;
        Ok(())
    })();
    match written {
        Ok(()) => db.commit(),
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

pub fn download_missing(ctx: &FilesContext<'_>, job: &mut FileJob) -> CoreResult<()> {
    let mut todo = missing_locally(ctx.db, ctx.fs, ref_of(ctx).id)?;
    if ctx.webdav.is_none() {
        // zotero.org gives the MD5 of every file it has. Without one, nobody has uploaded the file.
        todo.retain(|a| a.md5.is_some());
    }
    job.total = todo.len();
    job.done = 0;
    job.failed = 0;
    job.too_large = 0;
    job.bytes = 0;
    job.running = true;
    let total = todo.len();
    for (done, a) in todo.iter().enumerate() {
        if ctx.should_stop.is_some_and(|f| f()) {
            break;
        }
        ctx.client.report(SyncStep::DownloadingFiles { done, total });
        match download_one(ctx, a, None) {
            Ok(n) => {
                job.bytes += n;
                job.done += 1;
            }
            Err(e) => {
                job.failed += 1;
                job.too_large += usize::from(matches!(e, CoreError::Unsupported(_)));
                let part = format!(
                    "{}.part",
                    join_rel(&join_rel(ctx.storage_dir, &a.key), &a.filename)
                );
                let _ = ctx.fs.remove_file(&part);
            }
        }
    }
    job.running = false;
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadAuthResp {
    exists: Option<i64>,
    url: Option<String>,
    content_type: Option<String>,
    prefix: Option<String>,
    suffix: Option<String>,
    upload_key: Option<String>,
}

fn upload_file(
    ctx: &FilesContext<'_>,
    a: &ImportedAttachment,
    replaces: Option<&str>,
) -> CoreResult<()> {
    if let Some(webdav) = ctx.webdav {
        return upload_to_webdav(ctx, webdav, a, replaces);
    }
    let path = a
        .path
        .as_deref()
        .ok_or_else(|| CoreError::InvalidInput("missing attachment path".to_owned()))?;
    let bytes = ctx.fs.read_bytes(path)?;
    let md5 = md5_bytes(&bytes);
    let mtime = file_mtime_ms(path).unwrap_or_else(|| ctx.client.now_ms());
    let prefix = ref_of(ctx).prefix;

    let mut cond_headers = BTreeMap::new();
    cond_headers.insert(
        "Content-Type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    );
    match replaces {
        Some(r) => {
            cond_headers.insert("If-Match".to_owned(), r.to_owned());
        }
        None => {
            cond_headers.insert("If-None-Match".to_owned(), "*".to_owned());
        }
    }

    let size_s = bytes.len().to_string();
    let mtime_s = mtime.to_string();
    let form_body = form_urlencode(&[
        ("md5", &md5),
        ("filename", path_basename(path)),
        ("filesize", &size_s),
        ("mtime", &mtime_s),
    ]);
    let auth = ctx.client.request(
        ctx.http,
        "POST",
        &format!("{prefix}/items/{}/file", a.key),
        RequestInitEx {
            headers: cond_headers.clone(),
            body: Some(form_body),
            ..Default::default()
        },
    )?;
    if !is_ok_status(auth.status) {
        return Err(failure(&auth));
    }
    let j: UploadAuthResp = serde_json::from_slice(&auth.body)?;
    if j.exists.unwrap_or(0) == 0 {
        let upload_url = j
            .url
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CoreError::Io("unexpected upload authorization".to_owned()))?;
        let upload_key = j
            .upload_key
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CoreError::Io("unexpected upload authorization".to_owned()))?;

        let pre = j.prefix.as_deref().unwrap_or("").as_bytes();
        let suf = j.suffix.as_deref().unwrap_or("").as_bytes();
        let mut payload = Vec::with_capacity(pre.len() + bytes.len() + suf.len());
        payload.extend_from_slice(pre);
        payload.extend_from_slice(&bytes);
        payload.extend_from_slice(suf);

        let mut ext_headers = BTreeMap::new();
        ext_headers.insert(
            "Content-Type".to_owned(),
            j.content_type
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
        );
        let put = ctx
            .client
            .external(ctx.http, "POST", &upload_url, ext_headers, Some(payload))?;
        if !is_ok_status(put.status) {
            if is_storage_quota_status_or_body(put.status, &put.body) {
                let lossy = String::from_utf8_lossy(&put.body);
                let text = lossy.trim();
                return Err(CoreError::http_code(
                    put.status,
                    STORAGE_QUOTA_ERROR_CODE,
                    format_storage_quota_message((!text.is_empty()).then_some(text)),
                ));
            }
            return Err(CoreError::Io(format!(
                "file upload answered {}",
                put.status
            )));
        }

        let reg_body = form_urlencode(&[("upload", &upload_key)]);
        let reg = ctx.client.request(
            ctx.http,
            "POST",
            &format!("{prefix}/items/{}/file", a.key),
            RequestInitEx {
                headers: cond_headers,
                body: Some(reg_body),
                ..Default::default()
            },
        )?;
        if !is_ok_status(reg.status) && reg.status != 204 {
            return Err(failure(&reg));
        }
    }

    set_file_base(ctx.db, ctx.fs, &a.key, path, &md5)?;
    without_outbox(ctx.db, || set_item_file(ctx.db, &a.key, &md5, mtime))
}

/// Files saved from web pages are only uploaded to a WebDAV server, where every attachment is an
/// archive that can hold a page and its images.
fn uploadable(ctx: &FilesContext<'_>, a: &ImportedAttachment) -> bool {
    ctx.webdav.is_some() || a.link_mode == "imported_file"
}

pub fn upload_missing(ctx: &FilesContext<'_>) -> CoreResult<(usize, usize)> {
    let rows = ctx
        .db
        .query_rows("SELECT key FROM websync_versions WHERE type = 'item'", &[])?;
    let on_server_items: HashSet<String> = rows
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    let todo: Vec<ImportedAttachment> = imported_attachments(ctx.db, ref_of(ctx).id)?
        .into_iter()
        .filter(|a| {
            uploadable(ctx, a)
                && a.md5.is_none()
                && a.path.as_deref().is_some_and(|p| ctx.fs.exists(p))
                && on_server_items.contains(&a.key)
        })
        .collect();
    let mut uploaded = 0;
    let mut failed = 0;
    let total = todo.len();
    for (done, a) in todo.iter().enumerate() {
        if ctx.should_stop.is_some_and(|f| f()) {
            break;
        }
        ctx.client.report(SyncStep::UploadingFiles { done, total });
        match upload_file(ctx, a, None) {
            Ok(()) => uploaded += 1,
            Err(err) => {
                failed += 1;
                if is_storage_quota_error(&err) {
                    let msg = match err {
                        CoreError::Http { message, .. } => message,
                        other => format_storage_quota_message(Some(&other.to_string())),
                    };
                    let _ = set_state(ctx.db, STORAGE_QUOTA_STATE_KEY, Some(&msg));
                }
            }
        }
    }
    Ok((uploaded, failed))
}

fn conflict_once(
    db: &dyn SqlBackend,
    key: &str,
    local_md5: &str,
    remote_md5: &str,
    note: Option<&str>,
    conflict_copy: Option<&str>,
) -> CoreResult<bool> {
    let pattern = format!("%\"fileMd5\":\"{remote_md5}\"%");
    let dup = db.query_rows(
        "SELECT 1 FROM sync_conflicts WHERE type = 'item' AND key = ? AND remote LIKE ? LIMIT 1",
        &[SqlValue::Text(key.to_owned()), SqlValue::Text(pattern)],
    )?;
    if !dup.is_empty() {
        return Ok(false);
    }
    let mut local_obj = Map::new();
    local_obj.insert(
        "title".to_owned(),
        Value::String("attachment file".to_owned()),
    );
    local_obj.insert("fileMd5".to_owned(), Value::String(local_md5.to_owned()));
    let mut remote_obj = Map::new();
    remote_obj.insert(
        "title".to_owned(),
        Value::String("attachment file".to_owned()),
    );
    remote_obj.insert("fileMd5".to_owned(), Value::String(remote_md5.to_owned()));
    if let Some(n) = note {
        remote_obj.insert("note".to_owned(), Value::String(n.to_owned()));
    }
    if let Some(c) = conflict_copy {
        remote_obj.insert("conflictCopy".to_owned(), Value::String(c.to_owned()));
    }
    db.execute(
        "INSERT INTO sync_conflicts(type, key, local, remote, resolved) VALUES('item', ?, ?, ?, 'local')",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(serde_json::to_string(&Value::Object(local_obj))?),
            SqlValue::Text(serde_json::to_string(&Value::Object(remote_obj))?),
        ],
    )?;
    Ok(true)
}

pub fn reconcile_files(ctx: &FilesContext<'_>, upload: bool) -> CoreResult<ReconcileResult> {
    ctx.client.report(SyncStep::CheckingFiles);
    let mut out = ReconcileResult::default();
    let todo: Vec<ImportedAttachment> = imported_attachments(ctx.db, ref_of(ctx).id)?
        .into_iter()
        .filter(|a| {
            uploadable(ctx, a)
                && a.md5.is_some()
                && a.path.as_deref().is_some_and(|p| ctx.fs.exists(p))
        })
        .collect();

    for a in &todo {
        if ctx.should_stop.is_some_and(|f| f()) {
            break;
        }
        let res: CoreResult<()> = (|| {
            let path = a.path.as_deref().unwrap();
            let remote = a.md5.as_deref().unwrap().to_ascii_lowercase();
            // Synced before, but not to this server: the person switched to WebDAV.
            let not_on_webdav = upload && ctx.webdav.is_some_and(|w| !w.has(&a.key));
            // Snapshots are uploaded once and not compared again.
            if a.snapshot {
                if not_on_webdav && md5_bytes(&ctx.fs.read_bytes(path)?) == remote {
                    upload_file(ctx, a, Some(&remote))?;
                    out.uploaded += 1;
                }
                return Ok(());
            }
            let base = get_file_base(ctx.db, &a.key)?;
            let mtime = file_mtime_ms(path).unwrap_or(0);
            let size = ctx.fs.file_size(path).unwrap_or(0);
            // The cached (size, mtime) only vouches for the file when the remote is also unchanged:
            // a same-size edit inside one mtime tick must never let a remote copy replace it.
            let local = if let Some(ref b) = base
                && mtime > 0
                && b.mtime == mtime
                && b.size == size
                && remote == b.md5
            {
                b.md5.clone()
            } else {
                let bytes = ctx.fs.read_bytes(path)?;
                let h = md5_bytes(&bytes);
                if let Some(ref b) = base
                    && h == b.md5
                {
                    set_file_base(ctx.db, ctx.fs, &a.key, path, &h)?;
                }
                h
            };

            if local == remote {
                if base.as_ref().is_none_or(|b| b.md5 != local) {
                    set_file_base(ctx.db, ctx.fs, &a.key, path, &local)?;
                }
                if not_on_webdav {
                    upload_file(ctx, a, Some(&remote))?;
                    out.uploaded += 1;
                }
                return Ok(());
            }

            let Some(ref b) = base else {
                if conflict_once(
                    ctx.db,
                    &a.key,
                    &local,
                    &remote,
                    Some(if ctx.webdav.is_some() {
                        "the file here differs from the synced one; neither was replaced"
                    } else {
                        "the file here differs from the one on zotero.org; neither was replaced"
                    }),
                    None,
                )? {
                    out.conflicts += 1;
                }
                return Ok(());
            };

            let local_changed = local != b.md5;
            let remote_changed = remote != b.md5;
            if remote_changed && !local_changed {
                let refused = format!("web_file_damaged:{}", a.key);
                if get_state(ctx.db, &refused)?.as_deref() == Some(remote.as_str()) {
                    return Ok(());
                }
                match download_one(ctx, a, None) {
                    Err(CoreError::InvalidInput(why)) if why == DAMAGED_PDF => {
                        if conflict_once(ctx.db, &a.key, &local, &remote, Some(&why), None)? {
                            out.conflicts += 1;
                        }
                        // Not fetched again at every sync.
                        set_state(ctx.db, &refused, Some(&remote))?;
                    }
                    done => {
                        done?;
                        out.downloaded += 1;
                    }
                }
            } else if local_changed && !remote_changed {
                if upload {
                    upload_file(ctx, a, Some(&remote))?;
                    out.uploaded += 1;
                }
            } else {
                let ext = path_extname(path);
                let base_name_str = path_basename(path);
                let stem = base_name_str.strip_suffix(ext).unwrap_or(base_name_str);
                let short_remote: String = remote.chars().take(8).collect();
                let copy_name = format!("{stem}.conflict-{short_remote}{ext}");
                let dir = path_dirname(path);
                let copy = if dir.is_empty() {
                    copy_name
                } else {
                    join_rel(&dir, &copy_name)
                };
                if !ctx.fs.exists(&copy) {
                    download_one(ctx, a, Some(&copy))?;
                }
                if conflict_once(ctx.db, &a.key, &local, &remote, None, Some(&copy))? {
                    out.conflicts += 1;
                }
            }
            Ok(())
        })();
        if let Err(err) = res {
            out.failed += 1;
            out.too_large += usize::from(matches!(err, CoreError::Unsupported(_)));
            if is_storage_quota_error(&err) {
                let msg = match err {
                    CoreError::Http { message, .. } => message,
                    other => format_storage_quota_message(Some(&other.to_string())),
                };
                let _ = set_state(ctx.db, STORAGE_QUOTA_STATE_KEY, Some(&msg));
                if out.storage_quota_exceeded.is_none() {
                    out.storage_quota_exceeded = Some(msg);
                }
            }
            let part = format!(
                "{}.part",
                join_rel(&join_rel(ctx.storage_dir, &a.key), &a.filename)
            );
            let _ = ctx.fs.remove_file(&part);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- service

pub fn resolve_data_dir(db: &dyn SqlBackend, override_dir: Option<&str>) -> String {
    if let Some(d) = override_dir.filter(|s| !s.is_empty()) {
        return d.to_owned();
    }
    if let Ok(rows) = db.query_rows("PRAGMA database_list", &[]) {
        for r in rows {
            if r.get_str("name") == Some("main") {
                if let Some(file) = r.get_str("file").filter(|s| !s.is_empty()) {
                    if file == BROWSER_DB_FILE {
                        return BROWSER_DATA_DIR.to_owned();
                    }
                    let dir = path_dirname(file);
                    if !dir.is_empty() {
                        return dir;
                    }
                }
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| BROWSER_DATA_DIR.to_owned())
    }
    #[cfg(target_arch = "wasm32")]
    {
        BROWSER_DATA_DIR.to_owned()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub key_set: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_write: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_access: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupStatus {
    pub library_id: i64,
    pub group_id: i64,
    pub name: String,
    pub editable: bool,
    pub files_editable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_version: Option<i64>,
    pub pending: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_pull_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSyncStatus {
    pub mode: SyncModeName,
    pub account: AccountStatus,
    pub push: bool,
    pub files: FilesMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_version: Option<i64>,
    pub pending: i64,
    pub conflicts: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_pull_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_push_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_quota_exceeded: Option<String>,
    pub busy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_job: Option<FileJob>,
    pub groups: Vec<GroupStatus>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KeyGroupPerm {
    #[serde(default)]
    pub library: Option<bool>,
    #[serde(default)]
    pub write: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KeyAccess {
    #[serde(default)]
    pub all: Option<KeyGroupPerm>,
    #[serde(flatten)]
    pub groups: HashMap<String, KeyGroupPerm>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRecord {
    pub id: i64,
    pub name: Option<String>,
    pub owner: Option<i64>,
    pub admins: Option<Vec<i64>>,
    pub members: Option<Vec<i64>>,
    pub library_editing: Option<String>,
    pub file_editing: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupPerms {
    pub editable: bool,
    pub files_editable: bool,
}

pub fn group_permissions(
    rec: &GroupRecord,
    user_id: i64,
    access: Option<&KeyAccess>,
    key_files: bool,
) -> GroupPerms {
    let key_write = access
        .and_then(|a| {
            a.groups
                .get(&rec.id.to_string())
                .and_then(|g| g.write)
                .or_else(|| a.all.as_ref().and_then(|al| al.write))
        })
        .unwrap_or(false);
    let owner = rec.owner == Some(user_id);
    let admin = owner || rec.admins.as_ref().is_some_and(|a| a.contains(&user_id));
    let member = admin
        || rec
            .members
            .as_ref()
            .is_none_or(|m| m.contains(&user_id));
    let editable =
        key_write && (admin || (rec.library_editing.as_deref() == Some("members") && member));
    let file_rule = match rec.file_editing.as_deref() {
        Some("members") => member,
        Some("admins") => admin,
        _ => false,
    };
    GroupPerms {
        editable,
        files_editable: editable && file_rule && key_files,
    }
}

pub struct WebSyncOptions {
    pub key_store: Option<Arc<dyn KeyStore>>,
    pub api_base: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    pub sleep: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    pub now: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
    pub poll_ms: u64,
    pub initial_sync: bool,
    pub file_redirect: FileRedirect,
    pub data_dir: Option<String>,
    pub zotero_base: Option<String>,
}

impl Default for WebSyncOptions {
    fn default() -> Self {
        Self {
            key_store: None,
            api_base: None,
            sleep: None,
            now: None,
            poll_ms: 60_000,
            initial_sync: true,
            file_redirect: FileRedirect::Manual,
            data_dir: None,
            zotero_base: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeysCurrentResp {
    #[serde(rename = "userID")]
    user_id: Option<i64>,
    username: Option<String>,
    access: Option<KeysCurrentAccess>,
}

#[derive(Debug, Default, Deserialize)]
struct KeysCurrentAccess {
    user: Option<UserAccess>,
    groups: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
struct UserAccess {
    write: Option<bool>,
    files: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct GroupMeta {
    #[serde(default)]
    owner: Option<Value>,
    #[serde(default, alias = "owner_name", rename = "ownerName")]
    owner_name: Option<String>,
    #[serde(default)]
    username: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct GroupListEntry {
    id: Option<i64>,
    version: Option<i64>,
    data: Option<GroupRecordWithVersion>,
    #[serde(default)]
    meta: Option<GroupMeta>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupRecordWithVersion {
    pub id: Option<i64>,
    pub name: Option<String>,
    pub owner: Option<i64>,
    #[serde(default, alias = "owner_name")]
    pub owner_name: Option<String>,
    pub admins: Option<Vec<i64>>,
    pub members: Option<Vec<i64>>,
    pub library_editing: Option<String>,
    pub file_editing: Option<String>,
    pub version: Option<i64>,
}

fn non_empty_owned(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned)
}

fn parse_group_owner(
    data: Option<&GroupRecordWithVersion>,
    meta: Option<&GroupMeta>,
) -> Option<GroupOwner> {
    let mut owner_id = data.and_then(|d| d.owner).filter(|&id| id > 0);
    let mut owner_name = non_empty_owned(data.and_then(|d| d.owner_name.as_deref()));

    if let Some(m) = meta {
        if owner_name.is_none() {
            owner_name = non_empty_owned(m.owner_name.as_deref())
                .or_else(|| non_empty_owned(m.username.as_deref()));
        }
        if let Some(ref raw_owner) = m.owner {
            match raw_owner {
                Value::String(s) if owner_name.is_none() => {
                    owner_name = non_empty_owned(Some(s));
                }
                Value::Number(n) if owner_id.is_none() => {
                    owner_id = n.as_i64().filter(|&id| id > 0);
                }
                Value::Object(map) => {
                    if owner_id.is_none() {
                        owner_id = map.get("id").and_then(Value::as_i64).filter(|&id| id > 0);
                    }
                    if owner_name.is_none() {
                        owner_name = non_empty_owned(
                            map.get("username")
                                .or_else(|| map.get("name"))
                                .and_then(Value::as_str),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    owner_id.map(|id| GroupOwner {
        owner_id: id,
        owner_name,
    })
}

/// Parses group owner metadata (`data.owner` plus optional `data.ownerName` / `meta.owner`) from a Zotero group JSON object.
pub fn parse_group_owner_json(val: &Value) -> Option<GroupOwner> {
    let entry: GroupListEntry = serde_json::from_value(val.clone()).ok()?;
    parse_group_owner(entry.data.as_ref(), entry.meta.as_ref())
}

fn format_iso_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let rem_ms = ms.rem_euclid(1000);
    let base = format_iso_utc(secs);
    // base is "YYYY-MM-DDTHH:MM:SSZ" -> replace trailing Z with .mmmZ
    format!("{}.{:03}Z", &base[..base.len() - 1], rem_ms)
}

pub struct WebSyncService {
    pub client: ZoteroWebClient,
    key_store: Arc<dyn KeyStore>,
    active: AtomicUsize,
    stopped: AtomicBool,
    abort_files: AtomicBool,
    job: Mutex<Option<FileJob>>,
    data_dir: String,
    storage_dir: String,
    file_redirect: FileRedirect,
    zotero_base: Option<String>,
}

impl WebSyncService {
    pub fn new(db: &dyn SqlBackend, opts: WebSyncOptions) -> Self {
        let key_store = opts.key_store.unwrap_or_else(get_default_key_store);
        let ks_for_client = Arc::clone(&key_store);
        let client = ZoteroWebClient::new(ClientOptions {
            base: opts.api_base.unwrap_or_else(|| Arc::new(api_base)),
            get_key: Arc::new(move || ks_for_client.get()),
            concurrency: 4,
            sleep: opts.sleep.unwrap_or_else(|| Arc::new(default_sleep_ms)),
            now: opts.now.unwrap_or_else(|| Arc::new(default_now_ms)),
        });
        let data_dir = resolve_data_dir(db, opts.data_dir.as_deref());
        let storage_dir = join_rel(&data_dir, "storage");
        Self {
            client,
            key_store,
            active: AtomicUsize::new(0),
            stopped: AtomicBool::new(true),
            abort_files: AtomicBool::new(false),
            job: Mutex::new(None),
            data_dir,
            storage_dir,
            file_redirect: opts.file_redirect,
            zotero_base: opts.zotero_base,
        }
    }

    pub fn data_dir(&self) -> &str {
        &self.data_dir
    }

    pub fn storage_dir(&self) -> &str {
        &self.storage_dir
    }

    pub fn running(&self) -> bool {
        !self.stopped.load(Ordering::Relaxed)
    }

    pub fn start(&self) {
        self.stopped.store(false, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.abort_files.store(true, Ordering::Relaxed);
    }

    fn push_enabled(&self, db: &dyn SqlBackend) -> CoreResult<bool> {
        Ok(get_state(db, "web_push")?.as_deref() == Some("1"))
    }

    fn num(&self, db: &dyn SqlBackend, name: &str) -> CoreResult<Option<i64>> {
        let Some(v) = get_state(db, name)? else {
            return Ok(None);
        };
        if v.is_empty() {
            return Ok(None);
        }
        Ok(v.parse::<i64>().ok())
    }

    fn user_id(&self, db: &dyn SqlBackend) -> CoreResult<i64> {
        self.num(db, "web_user_id")?
            .ok_or_else(|| CoreError::http(401, "no zotero.org account is connected"))
    }

    fn can_write(&self, db: &dyn SqlBackend) -> CoreResult<bool> {
        Ok(get_state(db, "web_can_write")?.as_deref() == Some("1"))
    }

    fn state_name(&self, name: &str, library_id: i64) -> String {
        if library_id == USER_LIBRARY {
            name.to_owned()
        } else {
            format!("{name}_lib{library_id}")
        }
    }

    /// The groups that this library knows, without the ones the account has left.
    pub fn group_libraries(&self, db: &dyn SqlBackend) -> CoreResult<Vec<Library>> {
        Ok(list_libraries(db, false)?
            .into_iter()
            .filter(|l| l.library_type == zn_db::db::libraries::LibraryType::Group)
            .collect())
    }

    fn load_files_config(&self, db: &dyn SqlBackend, fs: &dyn FsBackend) -> FilesConfig {
        let mut db_file: Option<String> = None;
        if let Ok(rows) = db.query_rows("PRAGMA database_list", &[]) {
            for r in rows {
                if r.get_str("name") == Some("main") {
                    if let Some(f) = r.get_str("file") {
                        db_file = db_file_of(Some(f)).map(str::to_owned);
                    }
                }
            }
        }
        if let Some(f) = db_file {
            let cfg_path = config_file_for(&f);
            if let Ok(txt) = fs.read_to_string(&cfg_path) {
                return read_config_from_str(&txt);
            }
        }
        FilesConfig::default()
    }

    fn own_storage_dir(&self, db: &dyn SqlBackend) -> Option<String> {
        if let Ok(rows) = db.query_rows("PRAGMA database_list", &[]) {
            for r in rows {
                if r.get_str("name") == Some("main") {
                    if let Some(f) = r.get_str("file") {
                        return zn_db::files::storage::own_storage_dir(Some(f));
                    }
                }
            }
        }
        None
    }

    fn now_stamp(&self, db: &dyn SqlBackend) -> String {
        if self.client.now_ms() > 0 {
            format_iso_ms(self.client.now_ms())
        } else {
            resolve_now_iso(db, None)
        }
    }

    /// Validate an API key with `/keys/current` and keep it in the key store.
    pub fn set_key(
        &self,
        db: &dyn SqlBackend,
        http: &dyn HttpBackend,
        api_key: &str,
    ) -> CoreResult<WebSyncStatus> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err(CoreError::http(400, "the API key is empty"));
        }
        let res = self
            .client
            .request(
                http,
                "GET",
                "/keys/current",
                RequestInitEx {
                    key: Some(key.to_owned()),
                    ..Default::default()
                },
            )
            .map_err(|e| CoreError::http(400, format!("could not reach zotero.org: {e}")))?;

        if !is_ok_status(res.status) {
            let msg = if matches!(res.status, 401 | 403 | 404) {
                "zotero.org rejected that API key".to_owned()
            } else {
                format!("zotero.org answered {}", res.status)
            };
            return Err(CoreError::http(400, msg));
        }

        let info: KeysCurrentResp = serde_json::from_slice(&res.body)
            .map_err(|e| CoreError::http(400, format!("could not reach zotero.org: {e}")))?;
        let Some(uid) = info.user_id.filter(|&id| id > 0) else {
            return Err(CoreError::http(400, "that API key has no user library"));
        };

        let bound = self
            .num(db, "web_bound_user_id")?
            .or(self.num(db, "web_user_id")?);
        if let Some(b) = bound
            && b != uid
        {
            return Err(CoreError::http(
                409,
                format!(
                    "this library is linked to zotero.org user {b}, and that API key belongs to user {uid}. Reset the account link first (nothing in the library is deleted)."
                ),
            ));
        }

        let prev_user = self.num(db, "web_user_id")?;
        let prev_files = get_state(db, "web_files_access")?;
        let prev_groups: Option<Value> = get_state(db, "web_groups_access")?
            .and_then(|s| serde_json::from_str(&s).ok());
        let user_access = info.access.as_ref().and_then(|a| a.user.as_ref());
        let can_write = user_access.and_then(|u| u.write).unwrap_or(false);
        let files_access = user_access.and_then(|u| u.files).unwrap_or(false);
        let files_flag = if files_access { "1" } else { "0" };
        let next_groups = info
            .access
            .as_ref()
            .and_then(|a| a.groups.as_ref())
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let groups_json = serde_json::to_string(&next_groups).unwrap_or_else(|_| "{}".to_owned());

        self.key_store.set(key)?;
        // Before the new access is saved: a stop in between then resets the groups again next time.
        if prev_user != Some(uid)
            || prev_files.as_deref() != Some(files_flag)
            || prev_groups.as_ref() != Some(&next_groups)
        {
            db.execute("UPDATE libraries SET group_version = 0 WHERE type = 'group'", &[])?;
        }
        set_state(db, "web_bound_user_id", Some(&uid.to_string()))?;
        set_state(db, "web_user_id", Some(&uid.to_string()))?;
        set_state(db, "web_username", info.username.as_deref())?;
        set_state(db, "web_can_write", Some(if can_write { "1" } else { "0" }))?;
        set_state(db, "web_files_access", Some(files_flag))?;
        set_state(db, "web_groups_access", Some(&groups_json))?;
        set_state(db, "web_error", None)?;
        self.status(db)
    }

    pub fn reset_account(&self, db: &dyn SqlBackend) -> CoreResult<WebSyncStatus> {
        self.abort_files.store(true, Ordering::Relaxed);
        forget_account(db)?;
        self.key_store.delete()?;
        self.abort_files.store(false, Ordering::Relaxed);
        self.status(db)
    }

    pub fn clear_key(&self, db: &dyn SqlBackend) -> CoreResult<WebSyncStatus> {
        self.key_store.delete()?;
        for n in [
            "web_user_id",
            "web_username",
            "web_can_write",
            "web_files_access",
            "web_groups_access",
            "web_error",
            STORAGE_QUOTA_STATE_KEY,
        ] {
            set_state(db, n, None)?;
        }
        self.status(db)
    }

    pub fn set_options(
        &self,
        db: &dyn SqlBackend,
        push: Option<bool>,
        files: Option<FilesMode>,
    ) -> CoreResult<WebSyncStatus> {
        if let Some(p) = push {
            set_state(db, "web_push", Some(if p { "1" } else { "0" }))?;
        }
        if let Some(f) = files {
            set_state(db, "files", Some(f.as_str()))?;
        }
        self.status(db)
    }

    fn access_groups(&self, db: &dyn SqlBackend) -> Option<KeyAccess> {
        let raw = get_state(db, "web_groups_access").ok().flatten()?;
        serde_json::from_str(&raw).ok()
    }

    /// Asks zotero.org for the groups of the account, and notes their names and what the account may change.
    pub fn discover_groups(&self, db: &dyn SqlBackend, http: &dyn HttpBackend) -> CoreResult<()> {
        let uid = self.user_id(db)?;
        let mut q = BTreeMap::new();
        q.insert("format".to_owned(), "versions".to_owned());
        let vres = self.client.request(
            http,
            "GET",
            &format!("/users/{uid}/groups"),
            RequestInitEx {
                query: q,
                ..Default::default()
            },
        )?;
        if !is_ok_status(vres.status) {
            return Err(failure(&vres));
        }
        let versions: HashMap<String, i64> = serde_json::from_slice(&vres.body)?;
        let mut present: Vec<i64> = versions
            .keys()
            .filter_map(|k| k.parse::<i64>().ok())
            .filter(|&id| id > 0)
            .collect();
        present.sort_unstable();

        let known_rows = db.query_rows(
            "SELECT group_id AS id, group_version AS version, removed FROM libraries WHERE type = 'group'",
            &[],
        )?;
        let mut known: HashMap<i64, (i64, i64)> = HashMap::new();
        for r in known_rows {
            if let Some(id) = r.get_i64("id") {
                known.insert(
                    id,
                    (
                        r.get_i64("version").unwrap_or(0),
                        r.get_i64("removed").unwrap_or(0),
                    ),
                );
            }
        }
        let stale = present.iter().any(|id| {
            let rv = versions.get(&id.to_string()).copied().unwrap_or(0);
            match known.get(id) {
                None => true,
                Some(&(ver, rem)) => rem == 1 || ver < rv,
            }
        });

        if stale {
            let files_access = get_state(db, "web_files_access")?.as_deref() == Some("1");
            let access = self.access_groups(db);
            let mut start = 0usize;
            loop {
                let mut q_page = BTreeMap::new();
                q_page.insert("limit".to_owned(), "100".to_owned());
                q_page.insert("start".to_owned(), start.to_string());
                let res = self.client.request(
                    http,
                    "GET",
                    &format!("/users/{uid}/groups"),
                    RequestInitEx {
                        query: q_page,
                        ..Default::default()
                    },
                )?;
                if !is_ok_status(res.status) {
                    return Err(failure(&res));
                }
                let page: Vec<GroupListEntry> = serde_json::from_slice(&res.body)?;
                let len = page.len();
                for g in page {
                    let owner = parse_group_owner(g.data.as_ref(), g.meta.as_ref());
                    let Some(rec) = g.data else {
                        continue;
                    };
                    let id = rec.id.or(g.id).unwrap_or(0);
                    if !present.contains(&id) {
                        continue;
                    }
                    let grecord = GroupRecord {
                        id,
                        name: rec.name.clone(),
                        owner: rec.owner,
                        admins: rec.admins,
                        members: rec.members,
                        library_editing: rec.library_editing,
                        file_editing: rec.file_editing,
                    };
                    let perm = group_permissions(&grecord, uid, access.as_ref(), files_access);
                    let ver = g
                        .version
                        .or(rec.version)
                        .or_else(|| versions.get(&id.to_string()).copied())
                        .unwrap_or(0);
                    let lib = upsert_group_library(
                        db,
                        &GroupInfo {
                            group_id: id,
                            name: rec
                                .name
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| format!("Group {id}")),
                            editable: perm.editable,
                            files_editable: perm.files_editable,
                            version: ver,
                        },
                    )?;
                    if let Some(owner) = owner {
                        set_library_owner(db, lib.id, &owner)?;
                    }
                }
                if len < 100 {
                    break;
                }
                start += 100;
            }
        }
        mark_groups_removed(db, &present)?;
        Ok(())
    }

    fn pull_library(
        &self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        http: &dyn HttpBackend,
        ref_lib: LibraryRef,
        cfg: &FilesConfig,
    ) -> CoreResult<()> {
        let uid = self.user_id(db)?;
        pull_once(&PullContext {
            db,
            fs,
            http,
            client: &self.client,
            user_id: uid,
            ref_lib: Some(ref_lib),
            data_dir: &self.data_dir,
            files_config: Some(cfg),
            zotero_base: self.zotero_base.as_deref(),
            now_iso: None,
        })?;
        Ok(())
    }

    fn push_library(
        &self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        http: &dyn HttpBackend,
        ref_lib: LibraryRef,
        cfg: &FilesConfig,
        own_storage: Option<&str>,
    ) -> CoreResult<PushResult> {
        let uid = self.user_id(db)?;
        let ctx = PushContext {
            db,
            fs,
            http,
            client: &self.client,
            user_id: uid,
            ref_lib: Some(ref_lib.clone()),
            data_dir: &self.data_dir,
            own_storage_dir: own_storage,
            files_config: Some(cfg),
            zotero_base: self.zotero_base.as_deref(),
            now_iso: None,
        };
        let r = match push_once(&ctx) {
            Ok(res) => res,
            Err(e) if is_precondition_failed(&e) => {
                self.pull_library(db, fs, http, ref_lib.clone(), cfg)?;
                push_once(&ctx)?
            }
            Err(e) => return Err(e),
        };
        if r.conflicted {
            self.pull_library(db, fs, http, ref_lib, cfg)?;
        }
        Ok(r)
    }

    pub fn pull(&self, db: &dyn SqlBackend, fs: &dyn FsBackend, http: &dyn HttpBackend) {
        self.active.fetch_add(1, Ordering::Relaxed);
        let cfg = self.load_files_config(db, fs);
        let discover_err = match self.discover_groups(db, http) {
            Ok(()) => None,
            Err(e) => Some(e.to_string()),
        };
        if let Ok(uid) = self.user_id(db) {
            match self.pull_library(db, fs, http, user_ref(uid), &cfg) {
                Ok(()) => {
                    let _ = set_state(db, "web_last_pull_at", Some(&self.now_stamp(db)));
                    let _ = set_state(db, "web_error", discover_err.as_deref());
                }
                Err(e) => {
                    let _ = set_state(db, "web_error", Some(&e.to_string()));
                }
            }
            if let Ok(groups) = self.group_libraries(db) {
                for g in groups {
                    let Some(gid) = g.group_id else {
                        continue;
                    };
                    match self.pull_library(db, fs, http, group_ref(g.id, gid), &cfg) {
                        Ok(()) => {
                            let _ = set_state(
                                db,
                                &self.state_name("web_last_pull_at", g.id),
                                Some(&self.now_stamp(db)),
                            );
                            let _ = set_state(db, &self.state_name("web_error", g.id), None);
                        }
                        Err(e) => {
                            let _ = set_state(
                                db,
                                &self.state_name("web_error", g.id),
                                Some(&e.to_string()),
                            );
                        }
                    }
                }
            }
        } else if let Some(err) = discover_err {
            let _ = set_state(db, "web_error", Some(&err));
        }
        self.active.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn push(&self, db: &dyn SqlBackend, fs: &dyn FsBackend, http: &dyn HttpBackend) {
        self.active.fetch_add(1, Ordering::Relaxed);
        let enabled = self.push_enabled(db).unwrap_or(false);
        if enabled {
            let cfg = self.load_files_config(db, fs);
            let own_storage = self.own_storage_dir(db);
            if pending_count(db, USER_LIBRARY).unwrap_or(0) > 0 {
                if !self.can_write(db).unwrap_or(false) {
                    let _ = set_state(
                        db,
                        "web_error",
                        Some("the API key is read-only: allow write access to push"),
                    );
                } else if let Ok(uid) = self.user_id(db) {
                    match self.push_library(
                        db,
                        fs,
                        http,
                        user_ref(uid),
                        &cfg,
                        own_storage.as_deref(),
                    ) {
                        Ok(r) => {
                            let _ = set_state(db, "web_last_push_at", Some(&self.now_stamp(db)));
                            let _ = set_state(db, "web_error", r.error.as_deref());
                            if let Some(ref msg) = r.storage_quota_exceeded {
                                let _ = set_state(db, STORAGE_QUOTA_STATE_KEY, Some(msg));
                            }
                        }
                        Err(e) => {
                            if is_storage_quota_error(&e) {
                                let msg = match &e {
                                    CoreError::Http { message, .. } => message.clone(),
                                    other => format_storage_quota_message(Some(&other.to_string())),
                                };
                                let _ = set_state(db, STORAGE_QUOTA_STATE_KEY, Some(&msg));
                            }
                            let _ = set_state(db, "web_error", Some(&e.to_string()));
                        }
                    }
                }
            }

            if let Ok(groups) = self.group_libraries(db) {
                for g in groups {
                    if !g.editable || pending_count(db, g.id).unwrap_or(0) == 0 {
                        continue;
                    }
                    let Some(gid) = g.group_id else {
                        continue;
                    };
                    match self.push_library(
                        db,
                        fs,
                        http,
                        group_ref(g.id, gid),
                        &cfg,
                        own_storage.as_deref(),
                    ) {
                        Ok(r) => {
                            let _ = set_state(
                                db,
                                &self.state_name("web_last_push_at", g.id),
                                Some(&self.now_stamp(db)),
                            );
                            let _ =
                                set_state(db, &self.state_name("web_error", g.id), r.error.as_deref());
                            if let Some(ref msg) = r.storage_quota_exceeded {
                                let _ = set_state(db, STORAGE_QUOTA_STATE_KEY, Some(msg));
                            }
                        }
                        Err(e) => {
                            if is_storage_quota_error(&e) {
                                let msg = match &e {
                                    CoreError::Http { message, .. } => message.clone(),
                                    other => format_storage_quota_message(Some(&other.to_string())),
                                };
                                let _ = set_state(db, STORAGE_QUOTA_STATE_KEY, Some(&msg));
                            }
                            let _ = set_state(
                                db,
                                &self.state_name("web_error", g.id),
                                Some(&e.to_string()),
                            );
                        }
                    }
                }
            }
        }
        self.active.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn files(&self, db: &dyn SqlBackend, fs: &dyn FsBackend, http: &dyn HttpBackend) {
        self.active.fetch_add(1, Ordering::Relaxed);
        let mode = files_mode(db).unwrap_or(FilesMode::Off);
        if mode != FilesMode::Off
            && let Ok(uid) = self.user_id(db)
        {
            let files_access =
                get_state(db, "web_files_access").ok().flatten().as_deref() == Some("1");
            let can_write = self.can_write(db).unwrap_or(false);
            let upload = mode == FilesMode::Sync && files_access;

            if upload && can_write {
                let ctx = FilesContext {
                    db,
                    fs,
                    http,
                    client: &self.client,
                    user_id: uid,
                    ref_lib: None,
                    storage_dir: &self.storage_dir,
                    file_redirect: self.file_redirect,
                    should_stop: None,
                    webdav: None,
                };
                if let Err(e) = upload_missing(&ctx) {
                    let _ = set_state(db, "web_error", Some(&e.to_string()));
                }
            }
            if upload {
                if let Ok(groups) = self.group_libraries(db) {
                    for g in groups {
                        if !g.files_editable {
                            continue;
                        }
                        let Some(gid) = g.group_id else {
                            continue;
                        };
                        let ctx = FilesContext {
                            db,
                            fs,
                            http,
                            client: &self.client,
                            user_id: uid,
                            ref_lib: Some(group_ref(g.id, gid)),
                            storage_dir: &self.storage_dir,
                            file_redirect: self.file_redirect,
                            should_stop: None,
                            webdav: None,
                        };
                        if let Err(e) = upload_missing(&ctx) {
                            let _ = set_state(
                                db,
                                &self.state_name("web_error", g.id),
                                Some(&e.to_string()),
                            );
                        }
                    }
                }
            }

            // Reconcile changed files
            let base_ctx = FilesContext {
                db,
                fs,
                http,
                client: &self.client,
                user_id: uid,
                ref_lib: None,
                storage_dir: &self.storage_dir,
                file_redirect: self.file_redirect,
                should_stop: None,
                webdav: None,
            };
            if let Err(e) = reconcile_files(&base_ctx, upload && can_write) {
                let _ = set_state(db, "web_error", Some(&e.to_string()));
            }
            if let Ok(groups) = self.group_libraries(db) {
                for g in groups {
                    let Some(gid) = g.group_id else {
                        continue;
                    };
                    let gctx = FilesContext {
                        db,
                        fs,
                        http,
                        client: &self.client,
                        user_id: uid,
                        ref_lib: Some(group_ref(g.id, gid)),
                        storage_dir: &self.storage_dir,
                        file_redirect: self.file_redirect,
                        should_stop: None,
                        webdav: None,
                    };
                    if let Err(e) = reconcile_files(&gctx, upload && g.files_editable) {
                        let _ = set_state(
                            db,
                            &self.state_name("web_error", g.id),
                            Some(&e.to_string()),
                        );
                    }
                }
            }
            self.run_download_job(db, fs, http);
        }
        self.active.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn sync_now(
        &self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        http: &dyn HttpBackend,
    ) -> CoreResult<WebSyncStatus> {
        let _ = set_state(db, STORAGE_QUOTA_STATE_KEY, None);
        self.pull(db, fs, http);
        self.push(db, fs, http);
        self.files(db, fs, http);
        self.status(db)
    }

    pub fn check_files(
        &self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        http: &dyn HttpBackend,
        library_id: i64,
    ) -> CoreResult<FilesCheck> {
        let uid = self.user_id(db)?;
        let ref_lib = if library_id == USER_LIBRARY {
            None
        } else {
            let lib = get_library(db, library_id)?
                .filter(|l| !l.removed && l.group_id.is_some())
                .ok_or_else(|| CoreError::http(404, "library not found"))?;
            Some(group_ref(lib.id, lib.group_id.unwrap()))
        };
        check_files(&FilesContext {
            db,
            fs,
            http,
            client: &self.client,
            user_id: uid,
            ref_lib,
            storage_dir: &self.storage_dir,
            file_redirect: self.file_redirect,
            should_stop: None,
            webdav: None,
        })
    }

    fn run_download_job(&self, db: &dyn SqlBackend, fs: &dyn FsBackend, http: &dyn HttpBackend) {
        self.abort_files.store(false, Ordering::Relaxed);
        let Ok(uid) = self.user_id(db) else {
            return;
        };
        let mut job = FileJob {
            done: 0,
            total: 0,
            failed: 0,
            too_large: 0,
            bytes: 0,
            running: true,
        };
        let stop_check = || self.abort_files.load(Ordering::Relaxed);
        let ctx = FilesContext {
            db,
            fs,
            http,
            client: &self.client,
            user_id: uid,
            ref_lib: None,
            storage_dir: &self.storage_dir,
            file_redirect: self.file_redirect,
            should_stop: Some(&stop_check),
            webdav: None,
        };
        if let Err(e) = download_missing(&ctx, &mut job) {
            let _ = set_state(db, "web_error", Some(&e.to_string()));
        }
        if let Ok(groups) = self.group_libraries(db) {
            for g in groups {
                if self.abort_files.load(Ordering::Relaxed) {
                    break;
                }
                let Some(gid) = g.group_id else {
                    continue;
                };
                let mut sub = FileJob::default();
                let gctx = FilesContext {
                    db,
                    fs,
                    http,
                    client: &self.client,
                    user_id: uid,
                    ref_lib: Some(group_ref(g.id, gid)),
                    storage_dir: &self.storage_dir,
                    file_redirect: self.file_redirect,
                    should_stop: Some(&stop_check),
                    webdav: None,
                };
                if let Err(e) = download_missing(&gctx, &mut sub) {
                    let _ = set_state(db, &self.state_name("web_error", g.id), Some(&e.to_string()));
                }
                job.total += sub.total;
                job.done += sub.done;
                job.failed += sub.failed;
                job.too_large += sub.too_large;
                job.bytes += sub.bytes;
            }
        }
        job.running = false;
        *self.job.lock().unwrap_or_else(|e| e.into_inner()) = Some(job);
    }

    pub fn download_missing(
        &self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        http: &dyn HttpBackend,
    ) -> CoreResult<WebSyncStatus> {
        self.run_download_job(db, fs, http);
        self.status(db)
    }

    pub fn status(&self, db: &dyn SqlBackend) -> CoreResult<WebSyncStatus> {
        let key_set = self.key_store.get()?.is_some_and(|s| !s.is_empty());
        let user_id = self.num(db, "web_user_id")?;
        let mut account = AccountStatus {
            key_set,
            ..Default::default()
        };
        if key_set && let Some(uid) = user_id {
            account.user_id = Some(uid);
            account.username = get_state(db, "web_username")?.filter(|s| !s.is_empty());
            account.can_write = Some(self.can_write(db)?);
            account.files_access = Some(get_state(db, "web_files_access")?.as_deref() == Some("1"));
        }
        let conflict_rows = db.query_rows("SELECT count(*) AS n FROM sync_conflicts", &[])?;
        let conflicts = conflict_rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0);
        let paused = self.client.paused_until();
        let backoff_until = if paused > self.client.now_ms() {
            Some(format_iso_ms(paused))
        } else {
            None
        };
        let file_job = self.job.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut groups = Vec::new();
        if key_set {
            for g in self.group_libraries(db)? {
                let Some(gid) = g.group_id else {
                    continue;
                };
                let gv = web_versions(db, g.id)?.pull;
                let owner = get_library_owner(db, g.id)?;
                groups.push(GroupStatus {
                    library_id: g.id,
                    group_id: gid,
                    name: g.name,
                    editable: g.editable,
                    files_editable: g.files_editable,
                    library_version: if gv > 0 { Some(gv) } else { None },
                    pending: pending_count(db, g.id)?,
                    last_pull_at: get_state(db, &self.state_name("web_last_pull_at", g.id))?
                        .filter(|s| !s.is_empty()),
                    last_error: get_state(db, &self.state_name("web_error", g.id))?
                        .filter(|s| !s.is_empty()),
                    owner_id: owner.as_ref().map(|o| o.owner_id),
                    owner_name: owner.and_then(|o| o.owner_name),
                });
            }
        }

        Ok(WebSyncStatus {
            mode: sync_mode(db)?,
            account,
            push: self.push_enabled(db)?,
            files: files_mode(db)?,
            library_version: self.num(db, "web_library_version")?,
            pending: pending_count(db, USER_LIBRARY)?,
            conflicts,
            last_pull_at: get_state(db, "web_last_pull_at")?.filter(|s| !s.is_empty()),
            last_push_at: get_state(db, "web_last_push_at")?.filter(|s| !s.is_empty()),
            last_error: get_state(db, "web_error")?.filter(|s| !s.is_empty()),
            storage_quota_exceeded: get_state(db, STORAGE_QUOTA_STATE_KEY)?
                .filter(|s| !s.is_empty()),
            busy: self.active.load(Ordering::Relaxed) > 0,
            backoff_until,
            file_job,
            groups,
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;
    use zn_base::traits::{HttpRequest, HttpResponse};
    use crate::websync::keystore::MemoryKeyStore;
    use crate::websync::zip::{ZipWriteEntry, write_zip};
    use serde_json::json;

    #[test]
    fn group_permissions_parity() {
        let rec = |lib_ed: &str, file_ed: &str| GroupRecord {
            id: 5,
            name: Some("G".into()),
            owner: Some(1),
            admins: Some(vec![2]),
            members: Some(vec![3]),
            library_editing: Some(lib_ed.into()),
            file_editing: Some(file_ed.into()),
        };
        let all = KeyAccess {
            all: Some(KeyGroupPerm {
                library: Some(true),
                write: Some(true),
            }),
            groups: HashMap::new(),
        };
        assert!(group_permissions(&rec("members", "members"), 1, Some(&all), true).editable);
        assert!(group_permissions(&rec("admins", "members"), 2, Some(&all), true).editable);
        assert!(group_permissions(&rec("members", "members"), 3, Some(&all), true).editable);
        assert!(!group_permissions(&rec("admins", "members"), 3, Some(&all), true).editable);
        assert!(!group_permissions(&rec("members", "members"), 99, Some(&all), true).editable);
        assert!(!group_permissions(&rec("members", "none"), 1, Some(&all), true).files_editable);
        assert!(!group_permissions(&rec("members", "admins"), 3, Some(&all), true).files_editable);
        assert!(group_permissions(&rec("members", "admins"), 2, Some(&all), true).files_editable);
        assert!(!group_permissions(&rec("members", "members"), 3, Some(&all), false).files_editable);
    }

    #[test]
    fn resolve_data_dir_browser_and_memory() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert_eq!(resolve_data_dir(&db, Some("/x/y")), "/x/y");
        assert!(!resolve_data_dir(&db, None).is_empty());
    }

    #[test]
    fn a_download_job_counts_files_that_are_too_large_in_all_libraries() {
        struct TooLarge;
        impl HttpBackend for TooLarge {
            fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
                Err(CoreError::Unsupported("the file is larger than 1024 MB".to_owned()))
            }
        }
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO libraries(id, type, group_id, name) VALUES(2, 'group', 100, 'Lab')",
            &[],
        )
        .unwrap();
        for (key, library) in [("USERFILE", 1), ("GROUPFI2", 2), ("GROUPFI3", 2)] {
            let data = json!({"itemType": "attachment", "linkMode": "imported_file", "filename": "a.pdf", "md5": "remote-md5"});
            zn_db::db::items::create_item(
                &db,
                data.as_object().unwrap(),
                Some(library),
                zn_db::db::items::CreateItemOptions { key: Some(key.into()), ..Default::default() },
            )
            .unwrap();
        }
        set_state(&db, "web_user_id", Some("42")).unwrap();
        let key = Arc::new(MemoryKeyStore::new(Some("k".to_owned())));
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions { key_store: Some(key), ..Default::default() },
        );
        svc.run_download_job(&db, &NativeFs, &TooLarge);
        let job = svc.job.lock().unwrap().clone().unwrap();
        assert_eq!((job.total, job.failed, job.too_large), (3, 3, 3));
    }

    #[test]
    fn set_key_resets_group_version_only_when_access_changes() {
        use std::sync::atomic::AtomicBool;
        struct KeyHttp {
            write: AtomicBool,
            full_fetches: AtomicUsize,
        }
        impl HttpBackend for KeyHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                if req.url.ends_with("/keys/current") {
                    let w = self.write.load(Ordering::Relaxed);
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({
                            "userID": 42,
                            "username": "tester",
                            "access": {"user": {"library": true, "write": w, "files": true}, "groups": {"all": {"library": true, "write": w}}}
                        }))
                        .unwrap(),
                    });
                }
                if req.url.contains("/groups?format=versions") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({"100": 5})).unwrap(),
                    });
                }
                if req.url.contains("/groups?") {
                    self.full_fetches.fetch_add(1, Ordering::Relaxed);
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!([{"id": 100, "version": 5, "data": {"id": 100, "version": 5, "name": "Lab", "owner": 42, "libraryEditing": "members", "fileEditing": "members"}}])).unwrap(),
                    });
                }
                panic!("unexpected request: {}", req.url);
            }
        }
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let svc = WebSyncService::new(&db, WebSyncOptions { key_store: Some(ks), ..Default::default() });
        let http = KeyHttp { write: AtomicBool::new(true), full_fetches: AtomicUsize::new(0) };

        svc.set_key(&db, &http, "k1").unwrap();
        svc.discover_groups(&db, &http).unwrap();
        assert_eq!(http.full_fetches.load(Ordering::Relaxed), 1);

        svc.set_key(&db, &http, "k1").unwrap();
        svc.discover_groups(&db, &http).unwrap();
        assert_eq!(http.full_fetches.load(Ordering::Relaxed), 1);

        http.write.store(false, Ordering::Relaxed);
        svc.set_key(&db, &http, "k1").unwrap();
        svc.discover_groups(&db, &http).unwrap();
        assert_eq!(http.full_fetches.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn snapshot_zip_download_and_reconcile() {
        let tmp = std::env::temp_dir().join(format!("zn-websync-svc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));

        let zip_bytes = write_zip(&[
            ZipWriteEntry {
                name: "index.html",
                data: b"<html>one</html>",
                deflate: true,
            },
            ZipWriteEntry {
                name: "images/a.png",
                data: b"png",
                deflate: false,
            },
            ZipWriteEntry {
                name: "../evil.txt",
                data: b"escape",
                deflate: false,
            },
            ZipWriteEntry {
                name: ".zotero-ft-cache",
                data: b"cache",
                deflate: false,
            },
        ])
        .unwrap();

        struct SnapHttp(Vec<u8>);
        impl HttpBackend for SnapHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                if req.url.ends_with("/keys/current") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({
                            "userID": 42,
                            "username": "tester",
                            "access": {"user": {"library": true, "write": true, "files": true}, "groups": {"all": {"library": true, "write": true}}}
                        }))
                        .unwrap(),
                    });
                }
                if req.url.ends_with("/groups?format=versions") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "2".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: b"{}".to_vec(),
                    });
                }
                if req.url.contains("/collections") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "2".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: if req.url.contains("format=versions") {
                            b"{}".to_vec()
                        } else {
                            b"[]".to_vec()
                        },
                    });
                }
                if req.url.contains("/items") && req.url.contains("format=versions") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "2".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: br#"{"PARENT01":1,"SNAP0001":2}"#.to_vec(),
                    });
                }
                if req.url.contains("/items?includeTrashed=1&itemKey=") || req.url.contains("itemKey=") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "2".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: serde_json::to_vec(&json!([
                            {"key": "PARENT01", "version": 1, "data": {"key": "PARENT01", "version": 1, "itemType": "journalArticle", "title": "P"}},
                            {"key": "SNAP0001", "version": 2, "data": {"key": "SNAP0001", "version": 2, "itemType": "attachment", "parentItem": "PARENT01", "linkMode": "imported_url", "contentType": "text/html", "filename": "index.html", "md5": md5_bytes(b"<html>one</html>")}}
                        ]))
                        .unwrap(),
                    });
                }
                if req.url.ends_with("/SNAP0001/file") {
                    let mut h = BTreeMap::new();
                    h.insert("Location".into(), "https://cdn.example/blob/SNAP0001".into());
                    return Ok(HttpResponse {
                        status: 302,
                        headers: h,
                        body: Vec::new(),
                    });
                }
                if req.url == "https://cdn.example/blob/SNAP0001" {
                    assert!(!req.headers.contains_key("Zotero-API-Key"));
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: self.0.clone(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                })
            }
        }

        let http = SnapHttp(zip_bytes);
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(ks),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        svc.set_key(&db, &http, "secret").unwrap();
        svc.set_options(&db, None, Some(FilesMode::Download)).unwrap();
        let st = svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(st.library_version, Some(2));
        assert_eq!(st.file_job.as_ref().map(|j| (j.done, j.failed)), Some((1, 0)));
        assert_eq!(
            std::fs::read_to_string(tmp.join("storage/SNAP0001/index.html")).unwrap(),
            "<html>one</html>"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("storage/SNAP0001/images/a.png")).unwrap(),
            "png"
        );
        assert!(!tmp.join("storage/evil.txt").exists());
        assert!(!tmp.join("storage/SNAP0001/.zotero-ft-cache").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    struct MockServerState {
        version: i64,
        objects: HashMap<String, (i64, Map<String, Value>)>,
        deleted: Vec<(String, String, i64)>,
        files: HashMap<String, Vec<u8>>,
        uploads: HashMap<String, Vec<u8>>,
        can_write: bool,
        user_id: i64,
        groups: HashMap<i64, MockGroupState>,
        log: Vec<(String, String)>,
        opaque_redirect: bool,
    }

    struct MockGroupState {
        version: i64,
        record_version: i64,
        name: String,
        owner: i64,
        library_editing: String,
        file_editing: String,
        objects: HashMap<String, (i64, Map<String, Value>)>,
        deleted: Vec<(String, String, i64)>,
        files: HashMap<String, Vec<u8>>,
    }

    impl MockServerState {
        fn new() -> Self {
            Self {
                version: 1,
                objects: HashMap::new(),
                deleted: Vec::new(),
                files: HashMap::new(),
                uploads: HashMap::new(),
                can_write: true,
                user_id: 42,
                groups: HashMap::new(),
                log: Vec::new(),
                opaque_redirect: false,
            }
        }

        fn put_user(&mut self, kind: &str, key: &str, mut fields: Map<String, Value>) -> i64 {
            self.version += 1;
            let v = self.version;
            fields.insert("key".into(), json!(key));
            fields.insert("version".into(), json!(v));
            if kind == "item" {
                fields.entry("itemType").or_insert_with(|| json!("journalArticle"));
                fields.entry("title").or_insert_with(|| json!(key));
                fields.entry("dateAdded").or_insert_with(|| json!("2026-01-01T00:00:00Z"));
                fields.entry("dateModified").or_insert_with(|| json!("2026-06-01T10:00:00Z"));
                fields.entry("tags").or_insert_with(|| json!([]));
                fields.entry("collections").or_insert_with(|| json!([]));
                fields.entry("relations").or_insert_with(|| json!({}));
            } else {
                fields.entry("name").or_insert_with(|| json!(key));
                fields.entry("parentCollection").or_insert_with(|| json!(false));
                fields.entry("relations").or_insert_with(|| json!({}));
            }
            self.objects.insert(format!("{kind}:{key}"), (v, fields));
            v
        }
    }

    struct FullMockHttp {
        state: Mutex<MockServerState>,
    }

    impl FullMockHttp {
        fn new() -> Self {
            Self {
                state: Mutex::new(MockServerState::new()),
            }
        }

        fn parse_url(url: &str) -> (&str, HashMap<String, String>) {
            let (path_part, q_part) = match url.split_once('?') {
                Some((p, q)) => (p, q),
                None => (url, ""),
            };
            let path = path_part
                .strip_prefix("https://api.zotero.org")
                .or_else(|| path_part.strip_prefix("https://files.example"))
                .unwrap_or(path_part);
            let mut query = HashMap::new();
            for pair in q_part.split('&').filter(|s| !s.is_empty()) {
                if let Some((k, v)) = pair.split_once('=') {
                    query.insert(k.to_owned(), crate::websync::service::percent_decode_lossy(v));
                }
            }
            (path, query)
        }
    }

    impl HttpBackend for FullMockHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            let mut st = self.state.lock().unwrap();
            let (path, query) = Self::parse_url(&req.url);
            let path = path.to_owned();
            st.log.push((req.method.clone(), path.clone()));

            if let Some(blob_key) = path.strip_prefix("/blob/") {
                if req.headers.contains_key("Zotero-API-Key") {
                    return Ok(HttpResponse {
                        status: 400,
                        headers: BTreeMap::new(),
                        body: b"key leaked".to_vec(),
                    });
                }
                let data = st
                    .files
                    .get(blob_key)
                    .cloned()
                    .or_else(|| st.groups.values().find_map(|g| g.files.get(blob_key).cloned()));
                return Ok(match data {
                    Some(b) => HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: b,
                    },
                    None => HttpResponse {
                        status: 404,
                        headers: BTreeMap::new(),
                        body: b"gone".to_vec(),
                    },
                });
            }

            if let Some(up_key) = path.strip_prefix("/upload/") {
                if req.headers.contains_key("Zotero-API-Key") {
                    return Ok(HttpResponse {
                        status: 400,
                        headers: BTreeMap::new(),
                        body: b"key leaked".to_vec(),
                    });
                }
                st.uploads
                    .insert(up_key.to_owned(), req.body.unwrap_or_default());
                return Ok(HttpResponse {
                    status: 201,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                });
            }

            if path == "/keys/current" {
                return Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::to_vec(&json!({
                        "userID": st.user_id,
                        "username": "tester",
                        "access": {
                            "user": {"library": true, "files": true, "write": st.can_write},
                            "groups": {"all": {"library": true, "write": st.can_write}}
                        }
                    }))
                    .unwrap(),
                });
            }

            if path == format!("/users/{}/groups", st.user_id) {
                let mut h = BTreeMap::new();
                h.insert("Last-Modified-Version".into(), st.version.to_string());
                if query.get("format").map(String::as_str) == Some("versions") {
                    let mut map = Map::new();
                    for g in st.groups.values() {
                        map.insert(g.version.to_string(), json!(g.record_version));
                    }
                    let mut vmap = Map::new();
                    for (&gid, g) in &st.groups {
                        vmap.insert(gid.to_string(), json!(g.record_version));
                    }
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: serde_json::to_vec(&Value::Object(vmap)).unwrap(),
                    });
                }
                let list: Vec<Value> = st
                    .groups
                    .iter()
                    .map(|(&gid, g)| {
                        json!({
                            "id": gid,
                            "version": g.record_version,
                            "data": {
                                "id": gid,
                                "name": g.name,
                                "owner": g.owner,
                                "libraryEditing": g.library_editing,
                                "fileEditing": g.file_editing,
                                "admins": [],
                                "members": [st.user_id],
                                "version": g.record_version
                            }
                        })
                    })
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    headers: h,
                    body: serde_json::to_vec(&list).unwrap(),
                });
            }

            // Route /users/<id>/{items,collections,deleted} or /groups/<gid>/{...}
            let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
            let (gid_opt, kind, file_key) = match segs.as_slice() {
                ["users", _, k] => (None, *k, None),
                ["users", _, "items", fk, "file"] => (None, "items", Some(*fk)),
                ["groups", gid, k] => (gid.parse::<i64>().ok(), *k, None),
                ["groups", gid, "items", fk, "file"] => (gid.parse::<i64>().ok(), "items", Some(*fk)),
                _ => {
                    return Ok(HttpResponse {
                        status: 404,
                        headers: BTreeMap::new(),
                        body: b"not found".to_vec(),
                    });
                }
            };

            // File endpoint
            if let Some(fk) = file_key {
                let (lib_v, has_file, file_bytes) = if let Some(gid) = gid_opt {
                    let g = st.groups.get(&gid).unwrap();
                    (g.version, g.files.contains_key(fk), g.files.get(fk).cloned())
                } else {
                    (st.version, st.files.contains_key(fk), st.files.get(fk).cloned())
                };
                if req.method == "GET" {
                    if !has_file {
                        return Ok(HttpResponse {
                            status: 404,
                            headers: BTreeMap::new(),
                            body: b"no file".to_vec(),
                        });
                    }
                    if st.opaque_redirect {
                        return Ok(HttpResponse {
                            status: 0,
                            headers: BTreeMap::new(),
                            body: Vec::new(),
                        });
                    }
                    let mut h = BTreeMap::new();
                    h.insert("Location".into(), format!("https://files.example/blob/{fk}"));
                    return Ok(HttpResponse {
                        status: 302,
                        headers: h,
                        body: Vec::new(),
                    });
                }
                let body_s = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[]));
                if body_s.contains("upload=") {
                    let bytes = st.uploads.get(fk).cloned().unwrap();
                    let hash = md5_bytes(&bytes);
                    if let Some(gid) = gid_opt {
                        let g = st.groups.get_mut(&gid).unwrap();
                        g.files.insert(fk.to_owned(), bytes);
                        g.version += 1;
                        let nv = g.version;
                        if let Some(obj) = g.objects.get_mut(&format!("item:{fk}")) {
                            obj.0 = nv;
                            obj.1.insert("version".into(), json!(nv));
                            obj.1.insert("md5".into(), json!(hash));
                        }
                        let mut h = BTreeMap::new();
                        h.insert("Last-Modified-Version".into(), nv.to_string());
                        return Ok(HttpResponse { status: 204, headers: h, body: Vec::new() });
                    } else {
                        st.files.insert(fk.to_owned(), bytes);
                        st.version += 1;
                        let nv = st.version;
                        if let Some(obj) = st.objects.get_mut(&format!("item:{fk}")) {
                            obj.0 = nv;
                            obj.1.insert("version".into(), json!(nv));
                            obj.1.insert("md5".into(), json!(hash));
                        }
                        let mut h = BTreeMap::new();
                        h.insert("Last-Modified-Version".into(), nv.to_string());
                        return Ok(HttpResponse { status: 204, headers: h, body: Vec::new() });
                    }
                }
                let existing_match = file_bytes
                    .as_ref()
                    .is_some_and(|b| body_s.contains(&format!("md5={}", md5_bytes(b))));
                let mut h = BTreeMap::new();
                h.insert("Last-Modified-Version".into(), lib_v.to_string());
                if existing_match {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: serde_json::to_vec(&json!({"exists": 1})).unwrap(),
                    });
                }
                return Ok(HttpResponse {
                    status: 200,
                    headers: h,
                    body: serde_json::to_vec(&json!({
                        "url": format!("https://files.example/upload/{fk}"),
                        "contentType": "application/octet-stream",
                        "prefix": "",
                        "suffix": "",
                        "uploadKey": format!("UP-{fk}")
                    }))
                    .unwrap(),
                });
            }

            let (lib_v, objects, deleted) = if let Some(gid) = gid_opt {
                let Some(g) = st.groups.get(&gid) else {
                    return Ok(HttpResponse { status: 404, headers: BTreeMap::new(), body: Vec::new() });
                };
                (g.version, g.objects.clone(), g.deleted.clone())
            } else {
                (st.version, st.objects.clone(), st.deleted.clone())
            };

            let mut headers = BTreeMap::new();
            headers.insert("Last-Modified-Version".into(), lib_v.to_string());

            if kind == "deleted" {
                let since: i64 = query.get("since").and_then(|s| s.parse().ok()).unwrap_or(0);
                let colls: Vec<&str> = deleted
                    .iter()
                    .filter(|(t, _, v)| *v > since && t == "collection")
                    .map(|(_, k, _)| k.as_str())
                    .collect();
                let items: Vec<&str> = deleted
                    .iter()
                    .filter(|(t, _, v)| *v > since && t == "item")
                    .map(|(_, k, _)| k.as_str())
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&json!({"collections": colls, "items": items})).unwrap(),
                });
            }

            let obj_type = if kind == "items" { "item" } else { "collection" };
            if req.method == "GET" {
                let since: i64 = query.get("since").and_then(|s| s.parse().ok()).unwrap_or(0);
                if query.get("format").map(String::as_str) == Some("versions") {
                    let mut map = Map::new();
                    for (k_full, (v, data)) in &objects {
                        if let Some(key) = k_full.strip_prefix(&format!("{obj_type}:")) {
                            let is_del = data.get("deleted").and_then(Value::as_i64).unwrap_or(0) != 0;
                            if *v > since && (obj_type != "item" || !is_del || query.get("includeTrashed").map(String::as_str) == Some("1")) {
                                map.insert(key.to_owned(), json!(*v));
                            }
                        }
                    }
                    return Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: serde_json::to_vec(&Value::Object(map)).unwrap(),
                    });
                }
                let wanted: HashSet<String> = query
                    .get("itemKey")
                    .or_else(|| query.get("collectionKey"))
                    .map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_owned).collect())
                    .unwrap_or_default();
                let arr: Vec<Value> = objects
                    .iter()
                    .filter_map(|(k_full, (v, data))| {
                        let key = k_full.strip_prefix(&format!("{obj_type}:"))?;
                        if wanted.contains(key) {
                            Some(json!({"key": key, "version": *v, "data": data}))
                        } else {
                            None
                        }
                    })
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&arr).unwrap(),
                });
            }

            // Writes (POST / DELETE)
            let if_unmod: i64 = header_ci(&req.headers, "if-unmodified-since-version")
                .and_then(|s| s.parse().ok())
                .unwrap_or(-1);
            if if_unmod != lib_v {
                return Ok(HttpResponse {
                    status: 412,
                    headers,
                    body: b"Library has been modified".to_vec(),
                });
            }

            if req.method == "DELETE" {
                let keys: Vec<String> = query
                    .get("itemKey")
                    .or_else(|| query.get("collectionKey"))
                    .map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_owned).collect())
                    .unwrap_or_default();
                let nv = if let Some(gid) = gid_opt {
                    let g = st.groups.get_mut(&gid).unwrap();
                    g.version += 1;
                    for k in &keys {
                        if g.objects.remove(&format!("{obj_type}:{k}")).is_some() {
                            g.deleted.push((obj_type.to_owned(), k.clone(), g.version));
                        }
                    }
                    g.version
                } else {
                    st.version += 1;
                    let nv = st.version;
                    for k in &keys {
                        if st.objects.remove(&format!("{obj_type}:{k}")).is_some() {
                            st.deleted.push((obj_type.to_owned(), k.clone(), nv));
                        }
                    }
                    nv
                };
                headers.insert("Last-Modified-Version".into(), nv.to_string());
                return Ok(HttpResponse {
                    status: 204,
                    headers,
                    body: Vec::new(),
                });
            }

            if req.method == "POST" {
                let objs: Vec<Map<String, Value>> =
                    serde_json::from_slice(req.body.as_deref().unwrap_or(b"[]")).unwrap();
                let nv = lib_v + 1;
                let mut succ = Map::new();
                let mut failed = Map::new();
                let mut wrote = false;
                for (i, o) in objs.into_iter().enumerate() {
                    let key = o.get("key").and_then(Value::as_str).unwrap_or("").to_owned();
                    let sent_v = o.get("version").and_then(Value::as_i64).unwrap_or(0);
                    let id = format!("{obj_type}:{key}");
                    let ex_v = if let Some(gid) = gid_opt {
                        st.groups.get(&gid).unwrap().objects.get(&id).map(|x| x.0)
                    } else {
                        st.objects.get(&id).map(|x| x.0)
                    };
                    if let Some(ev) = ex_v
                        && ev != sent_v
                    {
                        failed.insert(
                            i.to_string(),
                            json!({"key": key, "code": 412, "message": "modified"}),
                        );
                        continue;
                    }
                    // As zotero.org does it: a tag has nothing but these two.
                    let tags = o.get("tags").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object);
                    if let Some(bad) = tags.flat_map(Map::keys).find(|name| *name != "tag" && *name != "type") {
                        let message = format!("Invalid tag property '{bad}'");
                        failed.insert(i.to_string(), json!({"key": key, "code": 400, "message": message}));
                        continue;
                    }
                    wrote = true;
                    // A field that is left out stays as it is.
                    let there = if let Some(gid) = gid_opt {
                        st.groups.get(&gid).unwrap().objects.get(&id).cloned()
                    } else {
                        st.objects.get(&id).cloned()
                    };
                    let mut saved = there.map_or_else(Map::new, |x| x.1);
                    saved.extend(o);
                    saved.insert("version".into(), json!(nv));
                    if let Some(gid) = gid_opt {
                        st.groups.get_mut(&gid).unwrap().objects.insert(id, (nv, saved.clone()));
                    } else {
                        st.objects.insert(id, (nv, saved.clone()));
                    }
                    succ.insert(i.to_string(), json!({"key": key, "version": nv, "data": saved}));
                }
                if wrote {
                    if let Some(gid) = gid_opt {
                        st.groups.get_mut(&gid).unwrap().version = nv;
                    } else {
                        st.version = nv;
                    }
                    headers.insert("Last-Modified-Version".into(), nv.to_string());
                }
                return Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&json!({"successful": succ, "unchanged": {}, "failed": failed})).unwrap(),
                });
            }

            Ok(HttpResponse {
                status: 405,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    #[test]
    fn full_pull_push_groups_conflicts_and_account_reset() {
        let tmp = std::env::temp_dir().join(format!("zn-websync-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let http = FullMockHttp::new();
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(ks),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );

        // Seed matching item + local-only item + group with colliding key
        {
            let mut st = http.state.lock().unwrap();
            let mut f = Map::new();
            f.insert("title".into(), json!("Matched"));
            st.put_user("item", "SAME0001", f);
            let mut f2 = Map::new();
            f2.insert("title".into(), json!("RemoteOnly"));
            st.put_user("item", "REM00001", f2);

            let mut g = MockGroupState {
                version: 1,
                record_version: 1,
                name: "Lab".into(),
                owner: 42,
                library_editing: "members".into(),
                file_editing: "members".into(),
                objects: HashMap::new(),
                deleted: Vec::new(),
                files: HashMap::new(),
            };
            let mut gf = Map::new();
            gf.insert("key".into(), json!("SAME0001"));
            gf.insert("version".into(), json!(2));
            gf.insert("itemType".into(), json!("journalArticle"));
            gf.insert("title".into(), json!("Group collision"));
            g.objects.insert("item:SAME0001".into(), (2, gf));
            let mut gf2 = Map::new();
            gf2.insert("key".into(), json!("GRP00001"));
            gf2.insert("version".into(), json!(3));
            gf2.insert("itemType".into(), json!("journalArticle"));
            gf2.insert("title".into(), json!("Group item"));
            g.objects.insert("item:GRP00001".into(), (3, gf2));
            g.version = 3;
            st.groups.insert(100, g);
        }

        // Local matching item + local-only item
        let mut local_m = Map::new();
        local_m.insert("key".into(), json!("SAME0001"));
        local_m.insert("itemType".into(), json!("journalArticle"));
        local_m.insert("title".into(), json!("Matched"));
        local_m.insert("dateAdded".into(), json!("2026-01-01T00:00:00Z"));
        local_m.insert("dateModified".into(), json!("2026-06-01T10:00:00Z"));
        local_m.insert("tags".into(), json!([]));
        local_m.insert("collections".into(), json!([]));
        local_m.insert("relations".into(), json!({}));
        zn_db::db::items::create_item(
            &db,
            &local_m,
            None,
            zn_db::db::items::CreateItemOptions {
                key: Some("SAME0001".into()),
                now_iso: Some("2026-01-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        let mut local_only = Map::new();
        local_only.insert("key".into(), json!("LOC00001"));
        local_only.insert("itemType".into(), json!("journalArticle"));
        local_only.insert("title".into(), json!("LocalOnly"));
        zn_db::db::items::create_item(
            &db,
            &local_only,
            None,
            zn_db::db::items::CreateItemOptions {
                key: Some("LOC00001".into()),
                ..Default::default()
            },
        )
        .unwrap();

        svc.set_key(&db, &http, "k").unwrap();
        svc.pull(&db, &NativeFs, &http);
        let st1 = svc.status(&db).unwrap();
        assert_eq!(st1.last_error, None);
        assert_eq!(st1.conflicts, 0);
        // SAME0001 left outbox because it matched; LOC00001 stayed pending
        assert_eq!(st1.pending, 1);
        assert_eq!(st1.groups.len(), 1);
        assert_eq!(st1.groups[0].name, "Lab");

        // Verify collision was skipped (My Library's SAME0001 kept, group's GRP00001 imported)
        let same_row = db
            .query_rows("SELECT title, library_id FROM items WHERE key = 'SAME0001'", &[])
            .unwrap();
        assert_eq!(same_row[0].get_str("title"), Some("Matched"));
        assert_eq!(same_row[0].get_i64("library_id"), Some(1));

        // Account binding: another user ID -> 409
        http.state.lock().unwrap().user_id = 99;
        let err = svc.set_key(&db, &http, "other-k").unwrap_err();
        assert!(matches!(err, CoreError::Http { status: 409, .. }));

        // reset_account clears versions and binding, keeps items
        let reset_st = svc.reset_account(&db).unwrap();
        assert!(!reset_st.account.key_set);
        assert_eq!(reset_st.library_version, None);
        assert_eq!(
            db.query_rows("SELECT count(*) AS n FROM websync_versions", &[]).unwrap()[0].get_i64("n"),
            Some(0)
        );
        assert!(
            db.query_rows("SELECT count(*) AS n FROM items", &[]).unwrap()[0]
                .get_i64("n")
                .unwrap()
                >= 3
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reconcile_both_sides_changed_creates_conflict_copy_and_browser_opaque_redirect() {
        let tmp = std::env::temp_dir().join(format!("zn-websync-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("storage/ATT00001")).unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let http = FullMockHttp::new();
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(ks),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );

        let v1 = b"v1";
        {
            let mut st = http.state.lock().unwrap();
            let mut pf = Map::new();
            pf.insert("title".into(), json!("P"));
            st.put_user("item", "PARENT01", pf);
            let mut af = Map::new();
            af.insert("itemType".into(), json!("attachment"));
            af.insert("parentItem".into(), json!("PARENT01"));
            af.insert("linkMode".into(), json!("imported_file"));
            af.insert("contentType".into(), json!("text/plain"));
            af.insert("filename".into(), json!("one.txt"));
            af.insert("md5".into(), json!(md5_bytes(v1)));
            st.put_user("item", "ATT00001", af);
            st.files.insert("ATT00001".into(), v1.to_vec());
        }
        std::fs::write(tmp.join("storage/ATT00001/one.txt"), v1).unwrap();

        svc.set_key(&db, &http, "k").unwrap();
        svc.set_options(&db, None, Some(FilesMode::Sync)).unwrap();
        svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(svc.status(&db).unwrap().conflicts, 0);

        // Modify both locally and remotely
        std::fs::write(tmp.join("storage/ATT00001/one.txt"), b"local edit").unwrap();
        {
            let mut st = http.state.lock().unwrap();
            let srv = b"server edit";
            let mut af = Map::new();
            af.insert("itemType".into(), json!("attachment"));
            af.insert("parentItem".into(), json!("PARENT01"));
            af.insert("linkMode".into(), json!("imported_file"));
            af.insert("contentType".into(), json!("text/plain"));
            af.insert("filename".into(), json!("one.txt"));
            af.insert("md5".into(), json!(md5_bytes(srv)));
            st.put_user("item", "ATT00001", af);
            st.files.insert("ATT00001".into(), srv.to_vec());
        }

        svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.join("storage/ATT00001/one.txt")).unwrap(),
            "local edit"
        );
        let conflict_files: Vec<_> = std::fs::read_dir(tmp.join("storage/ATT00001"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".conflict-"))
            .collect();
        assert_eq!(conflict_files.len(), 1);
        assert_eq!(
            std::fs::read_to_string(conflict_files[0].path()).unwrap(),
            "server edit"
        );
        assert_eq!(svc.status(&db).unwrap().conflicts, 1);

        // Second sync does not create duplicate conflict
        svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(svc.status(&db).unwrap().conflicts, 1);

        // Browser opaque redirect check
        http.state.lock().unwrap().opaque_redirect = true;
        db.execute("UPDATE attachments SET path = NULL WHERE item_key = 'ATT00001'", &[])
            .unwrap();
        let chk = svc.check_files(&db, &NativeFs, &http, USER_LIBRARY).unwrap();
        assert_eq!(chk.on_server, 1);
        let att = imported_attachments(&db, USER_LIBRARY).unwrap().pop().unwrap();
        let err = download_one(
            &FilesContext {
                db: &db,
                fs: &NativeFs,
                http: &http,
                client: &svc.client,
                user_id: 42,
                ref_lib: None,
                storage_dir: svc.storage_dir(),
                file_redirect: FileRedirect::Manual,
                should_stop: None,
                webdav: None,
            },
            &att,
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains(OPAQUE_REDIRECT_MESSAGE));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remote_update_never_overwrites_same_size_same_mtime_local_edit() {
        let tmp = std::env::temp_dir().join(format!("zn-websync-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("storage/ATT00001")).unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let http = FullMockHttp::new();
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(ks),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        let attachment = |md5: &str| {
            let mut af = Map::new();
            af.insert("itemType".into(), json!("attachment"));
            af.insert("parentItem".into(), json!("PARENT01"));
            af.insert("linkMode".into(), json!("imported_file"));
            af.insert("contentType".into(), json!("text/plain"));
            af.insert("filename".into(), json!("one.txt"));
            af.insert("md5".into(), json!(md5));
            af
        };

        let synced = b"aaaa";
        {
            let mut st = http.state.lock().unwrap();
            let mut pf = Map::new();
            pf.insert("title".into(), json!("P"));
            st.put_user("item", "PARENT01", pf);
            st.put_user("item", "ATT00001", attachment(&md5_bytes(synced)));
            st.files.insert("ATT00001".into(), synced.to_vec());
        }
        let file = tmp.join("storage/ATT00001/one.txt");
        std::fs::write(&file, synced).unwrap();

        svc.set_key(&db, &http, "k").unwrap();
        svc.set_options(&db, None, Some(FilesMode::Sync)).unwrap();
        svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(svc.status(&db).unwrap().conflicts, 0);

        // Edit locally with the same length and put the old mtime back, so the cached
        // (size, mtime) still describes the file Zinc last synced.
        let synced_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, b"bbbb").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(synced_mtime)
            .unwrap();

        let srv = b"server edit";
        {
            let mut st = http.state.lock().unwrap();
            st.put_user("item", "ATT00001", attachment(&md5_bytes(srv)));
            st.files.insert("ATT00001".into(), srv.to_vec());
        }
        svc.sync_now(&db, &NativeFs, &http).unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "bbbb");
        let copies: Vec<_> = std::fs::read_dir(tmp.join("storage/ATT00001"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".conflict-"))
            .collect();
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read_to_string(copies[0].path()).unwrap(), "server edit");
        assert_eq!(svc.status(&db).unwrap().conflicts, 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn group_owner_json_parsing_and_discovery_persistence() {
        assert_eq!(
            parse_group_owner_json(&json!({
                "id": 100,
                "version": 1,
                "data": {"id": 100, "name": "Lab", "owner": 42}
            })),
            Some(GroupOwner {
                owner_id: 42,
                owner_name: None,
            })
        );
        assert_eq!(
            parse_group_owner_json(&json!({
                "id": 101,
                "data": {"id": 101, "owner": 42},
                "meta": {"owner": "alice"}
            })),
            Some(GroupOwner {
                owner_id: 42,
                owner_name: Some("alice".into()),
            })
        );
        assert_eq!(
            parse_group_owner_json(&json!({
                "id": 102,
                "data": {"id": 102},
                "meta": {"owner": {"id": 77, "username": "carol"}}
            })),
            Some(GroupOwner {
                owner_id: 77,
                owner_name: Some("carol".into()),
            })
        );
        assert_eq!(
            parse_group_owner_json(&json!({
                "id": 103,
                "data": {"id": 103, "owner": 12, "ownerName": "dave"}
            })),
            Some(GroupOwner {
                owner_id: 12,
                owner_name: Some("dave".into()),
            })
        );
        assert_eq!(
            parse_group_owner_json(&json!({"id": 104, "data": {"id": 104}})),
            None
        );

        struct OwnerHttp {
            group_version: Mutex<i64>,
            owner_name: Mutex<String>,
        }
        impl HttpBackend for OwnerHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                if req.url.ends_with("/keys/current") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({
                            "userID": 42,
                            "username": "tester",
                            "access": {"user": {"library": true, "write": true, "files": true}, "groups": {"all": {"library": true, "write": true}}}
                        }))
                        .unwrap(),
                    });
                }
                if req.url.contains("/groups?format=versions") {
                    let gv = *self.group_version.lock().unwrap();
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({"555": gv})).unwrap(),
                    });
                }
                if req.url.contains("/groups?") {
                    let gv = *self.group_version.lock().unwrap();
                    let name = self.owner_name.lock().unwrap().clone();
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!([{
                            "id": 555,
                            "version": gv,
                            "data": {"id": 555, "name": "Owners Lab", "owner": 77, "libraryEditing": "members", "fileEditing": "members", "version": gv},
                            "meta": {"owner": name}
                        }]))
                        .unwrap(),
                    });
                }
                let mut h = BTreeMap::new();
                h.insert("Last-Modified-Version".into(), "1".into());
                Ok(HttpResponse {
                    status: 200,
                    headers: h,
                    body: if req.url.contains("format=versions") {
                        b"{}".to_vec()
                    } else if req.url.contains("/deleted") {
                        br#"{"collections":[],"items":[]}"#.to_vec()
                    } else {
                        b"[]".to_vec()
                    },
                })
            }
        }

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let http = OwnerHttp {
            group_version: Mutex::new(1),
            owner_name: Mutex::new("alice".into()),
        };
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(ks),
                ..Default::default()
            },
        );
        svc.set_key(&db, &http, "k").unwrap();
        svc.pull(&db, &NativeFs, &http);

        let st = svc.status(&db).unwrap();
        assert_eq!(st.groups.len(), 1);
        assert_eq!(st.groups[0].owner_id, Some(77));
        assert_eq!(st.groups[0].owner_name.as_deref(), Some("alice"));
        assert_eq!(
            get_library_owner(&db, st.groups[0].library_id).unwrap(),
            Some(GroupOwner {
                owner_id: 77,
                owner_name: Some("alice".into()),
            })
        );

        *http.group_version.lock().unwrap() = 2;
        *http.owner_name.lock().unwrap() = "alice-renamed".into();
        svc.pull(&db, &NativeFs, &http);
        let st2 = svc.status(&db).unwrap();
        assert_eq!(st2.groups[0].owner_name.as_deref(), Some("alice-renamed"));
    }

    #[test]
    fn upload_413_sets_storage_quota_exceeded_without_breaking_metadata_sync() {
        let tmp = std::env::temp_dir().join(format!("zn-websync-quota-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("storage/ATT00001")).unwrap();
        std::fs::write(tmp.join("storage/ATT00001/paper.pdf"), b"%PDF-1.4 fake").unwrap();

        struct QuotaHttp {
            quota_status: Mutex<Option<(u16, String)>>,
            pushed_titles: Mutex<Vec<String>>,
            ext_upload_413: Mutex<bool>,
        }
        impl HttpBackend for QuotaHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                if req.url.ends_with("/keys/current") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({
                            "userID": 42,
                            "username": "tester",
                            "access": {"user": {"library": true, "write": true, "files": true}, "groups": {"all": {"library": true, "write": true}}}
                        }))
                        .unwrap(),
                    });
                }
                if req.url.contains("/groups") || req.url.contains("/collections") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "3".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: if req.url.contains("format=versions") {
                            b"{}".to_vec()
                        } else {
                            b"[]".to_vec()
                        },
                    });
                }
                if req.url.contains("/deleted") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "3".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: br#"{"collections":[],"items":[]}"#.to_vec(),
                    });
                }
                if req.method == "POST" && req.url.ends_with("/items/ATT00001/file") {
                    if let Some((status, msg)) = self.quota_status.lock().unwrap().clone() {
                        return Ok(HttpResponse {
                            status,
                            headers: BTreeMap::new(),
                            body: msg.into_bytes(),
                        });
                    }
                    if *self.ext_upload_413.lock().unwrap() {
                        return Ok(HttpResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::to_vec(&json!({
                                "url": "https://files.example/upload/ATT00001",
                                "contentType": "application/octet-stream",
                                "prefix": "",
                                "suffix": "",
                                "uploadKey": "UP1"
                            }))
                            .unwrap(),
                        });
                    }
                    let body_s = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[]));
                    if body_s.contains("upload=") {
                        let mut h = BTreeMap::new();
                        h.insert("Last-Modified-Version".into(), "5".into());
                        return Ok(HttpResponse {
                            status: 204,
                            headers: h,
                            body: Vec::new(),
                        });
                    }
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({"exists": 1})).unwrap(),
                    });
                }
                if req.url == "https://files.example/upload/ATT00001" {
                    return Ok(HttpResponse {
                        status: 413,
                        headers: BTreeMap::new(),
                        body: b"Request Entity Too Large".to_vec(),
                    });
                }
                if req.method == "GET" && req.url.contains("/items") && req.url.contains("format=versions") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "3".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: br#"{"PARENT01":2,"ATT00001":3}"#.to_vec(),
                    });
                }
                if req.method == "GET" && req.url.contains("itemKey=") {
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "3".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: serde_json::to_vec(&json!([
                            {"key": "PARENT01", "version": 2, "data": {"key": "PARENT01", "version": 2, "itemType": "journalArticle", "title": "Remote Parent"}},
                            {"key": "ATT00001", "version": 3, "data": {"key": "ATT00001", "version": 3, "itemType": "attachment", "parentItem": "PARENT01", "linkMode": "imported_file", "contentType": "application/pdf", "filename": "paper.pdf"}}
                        ]))
                        .unwrap(),
                    });
                }
                if req.method == "POST" && req.url.ends_with("/items") {
                    let objs: Vec<Value> = serde_json::from_slice(req.body.as_deref().unwrap()).unwrap();
                    let mut succ = Map::new();
                    for (i, o) in objs.iter().enumerate() {
                        if let Some(t) = o.get("title").and_then(Value::as_str) {
                            self.pushed_titles.lock().unwrap().push(t.to_owned());
                        }
                        succ.insert(i.to_string(), json!({"key": o["key"], "version": 4, "data": o}));
                    }
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".into(), "4".into());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: serde_json::to_vec(&json!({"successful": succ, "unchanged": {}, "failed": {}})).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                })
            }
        }

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let http = QuotaHttp {
            quota_status: Mutex::new(Some((413, "File storage quota exceeded".into()))),
            pushed_titles: Mutex::new(Vec::new()),
            ext_upload_413: Mutex::new(false),
        };
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(ks),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );

        let mut local = Map::new();
        local.insert("itemType".into(), json!("journalArticle"));
        local.insert("title".into(), json!("Local Push OK"));
        zn_db::db::items::create_item(&db, &local, None, Default::default()).unwrap();

        svc.set_key(&db, &http, "k").unwrap();
        svc.set_options(&db, Some(true), Some(FilesMode::Sync)).unwrap();

        // 413 on upload auth: metadata pull + push still succeed, quota warning populated.
        let st = svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(st.last_error, None);
        assert_eq!(*http.pushed_titles.lock().unwrap(), vec!["Local Push OK"]);
        let quota_msg = st
            .storage_quota_exceeded
            .as_deref()
            .expect("413 must populate storage_quota_exceeded");
        assert!(quota_msg.contains(crate::websync::client::STORAGE_SETTINGS_URL));
        let st_json = serde_json::to_value(&st).unwrap();
        assert_eq!(st_json["storageQuotaExceeded"], json!(quota_msg));

        // Non-413 response with quota-exceeded message body is also detected.
        *http.quota_status.lock().unwrap() = Some((403, "Storage quota exceeded".into()));
        let st_body = svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert!(
            st_body
                .storage_quota_exceeded
                .as_deref()
                .is_some_and(|m| m.contains(crate::websync::client::STORAGE_SETTINGS_URL))
        );

        // External upload returning 413 in reconcile_files populates ReconcileResult + status.
        *http.quota_status.lock().unwrap() = None;
        *http.ext_upload_413.lock().unwrap() = true;
        db.execute(
            "UPDATE items SET data = json_set(data, '$.md5', '00000000000000000000000000000000') WHERE key = 'ATT00001'",
            &[],
        )
        .unwrap();
        set_state(
            &db,
            "web_file_md5:ATT00001",
            Some(r#"{"md5":"00000000000000000000000000000000","mtime":1,"size":1}"#),
        )
        .unwrap();
        set_state(&db, STORAGE_QUOTA_STATE_KEY, None).unwrap();
        let rec = reconcile_files(
            &FilesContext {
                db: &db,
                fs: &NativeFs,
                http: &http,
                client: &svc.client,
                user_id: 42,
                ref_lib: None,
                storage_dir: svc.storage_dir(),
                file_redirect: FileRedirect::Manual,
                should_stop: None,
                webdav: None,
            },
            true,
        )
        .unwrap();
        assert_eq!(rec.failed, 1);
        assert!(
            rec.storage_quota_exceeded
                .as_deref()
                .is_some_and(|m| m.contains(crate::websync::client::STORAGE_SETTINGS_URL))
        );
        assert!(
            svc.status(&db)
                .unwrap()
                .storage_quota_exceeded
                .is_some()
        );

        // Once server stops returning 413, next sync_now clears storage_quota_exceeded.
        *http.ext_upload_413.lock().unwrap() = false;
        let st_ok = svc.sync_now(&db, &NativeFs, &http).unwrap();
        assert_eq!(st_ok.storage_quota_exceeded, None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reconcile_files_counts_too_large_errors() {
        struct TooLarge;
        impl HttpBackend for TooLarge {
            fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
                Err(CoreError::Unsupported(
                    "the file is larger than 1024 MB".to_owned(),
                ))
            }
        }
        let tmp =
            std::env::temp_dir().join(format!("zn-websync-rec-large-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let att_dir = tmp.join("storage/LARGE001");
        std::fs::create_dir_all(&att_dir).unwrap();
        let local_path = att_dir.join("paper.pdf");
        std::fs::write(&local_path, b"old").unwrap();
        let local_md5 = md5_bytes(b"old");

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let data = json!({
            "itemType": "attachment",
            "linkMode": "imported_file",
            "contentType": "application/pdf",
            "filename": "paper.pdf",
            "md5": "00000000000000000000000000000000",
        });
        zn_db::db::items::create_item(
            &db,
            data.as_object().unwrap(),
            Some(USER_LIBRARY),
            zn_db::db::items::CreateItemOptions {
                key: Some("LARGE001".into()),
                ..Default::default()
            },
        )
        .unwrap();
        db.execute(
            "UPDATE attachments SET path = ? WHERE item_key = 'LARGE001'",
            &[SqlValue::Text(local_path.to_string_lossy().into_owned())],
        )
        .unwrap();
        record_file_base(&db, "LARGE001", &local_md5, 0, 3).unwrap();

        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(Arc::new(MemoryKeyStore::new(Some("k".to_owned())))),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        let rec = reconcile_files(
            &FilesContext {
                db: &db,
                fs: &NativeFs,
                http: &TooLarge,
                client: &svc.client,
                user_id: 42,
                ref_lib: None,
                storage_dir: svc.storage_dir(),
                file_redirect: FileRedirect::Manual,
                should_stop: None,
                webdav: None,
            },
            true,
        )
        .unwrap();
        assert_eq!((rec.failed, rec.too_large), (1, 1));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Further web-sync service tests (a shared mock server, request spy and rig).
    include!("service_more_tests.rs");
}
