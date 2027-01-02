//! Zotero Web API v3 sync, attachment files on zotero.org or a WebDAV server, and direct Zotero `zotero.sqlite` importer.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlRow;
use zn_base::traits::{HttpBackend, SqlBackend, SqlValue};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail, patch_item};
use zn_db::db::libraries::{USER_LIBRARY, library_of_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{FilesConfig, NativeFs, own_storage_dir, read_config, zotero_base_pref};
use zn_db::files::storage::now_iso_utc;
#[cfg(not(target_arch = "wasm32"))]
use zn_search::search::fts::rebuild_search_index;
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::import::zotero::import_zotero_with_fs;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::library_copies::copy_before_sync;
use zn_sync::websync::client::{SyncObserver, SyncStep, ZoteroWebClient, is_precondition_failed};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::keystore::{KeyStore, MemoryKeyStore};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::library::{LibraryRef, group_ref, user_ref, web_versions};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::pull::{PullContext, PullResult, pull_once};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::push::{PushContext, pending_count, push_once};
use zn_sync::websync::state::FilesMode;
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::state::{get_state, set_state};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::webdav::{WebDavStorage, plain_message};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::webdav_files::WebDavFiles;
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::websync::service::{
    FileDirection, FileJob, FileRedirect, FilesContext, WebSyncOptions, WebSyncService,
    direction_stopped_message, download_missing, reconcile_files_directions,
    upload_missing_with_report,
};

#[cfg(not(target_arch = "wasm32"))]
use zn_http_fetch::http_client::UreqHttpBackend;

#[cfg(not(target_arch = "wasm32"))]
mod attachment_sync;

#[cfg(not(target_arch = "wasm32"))]
use attachment_sync::{AttachmentSync, ConnectionGuard, FileCounts};

/// Credentials, sync settings and optional WebDAV server for Zotero Cloud / WebDAV sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroSyncConfig {
    pub api_key: String,
    pub user_id: String,
    pub username: String,
    /// Send changes made here to zotero.org. Off: nothing is sent, attachment files included.
    #[serde(default = "default_push")]
    pub push: bool,
    /// What happens to attachment files.
    #[serde(default = "default_files")]
    pub files: FilesMode,
    /// Set: the files of My Library are kept on this WebDAV server instead of zotero.org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_pass: Option<String>,
}

fn default_push() -> bool {
    true
}

fn default_files() -> FilesMode {
    FilesMode::Download
}

impl Default for ZoteroSyncConfig {
    /// The defaults of Settings > Sync: changes are sent, files are only downloaded.
    fn default() -> Self {
        Self {
            api_key: String::new(),
            user_id: String::new(),
            username: String::new(),
            push: default_push(),
            files: default_files(),
            webdav_url: None,
            webdav_user: None,
            webdav_pass: None,
        }
    }
}

/// Summary returned by [`sync_library_once`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncSummary {
    pub pulled: usize,
    pub pushed: usize,
    pub version: i64,
    pub message: String,
}

/// Detailed summary returned by [`run_full_zotero_sync`], covering metadata pull/push,
/// attachment file reconciliation (download/upload), detected sync conflicts, and library version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullSyncSummary {
    pub pulled_items: usize,
    pub pushed_items: usize,
    pub files_downloaded: usize,
    pub files_uploaded: usize,
    /// Failed per-file operations, counted separately from errors that stopped a whole step.
    #[serde(default)]
    pub files_failed: usize,
    /// Errors that prevented an attachment sync step from completing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_errors: Vec<String>,
    /// How many of `files_failed` are too large to be downloaded.
    #[serde(default)]
    pub files_too_large: usize,
    /// Why the WebDAV server could not be used; no attachment file was synced then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_error: Option<String>,
    /// The group libraries that could not be synced, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_errors: Vec<String>,
    /// The person joined or left a group, or a group has another name or other rights now.
    #[serde(default)]
    pub groups_changed: bool,
    /// Local metadata writes zotero.org rejected one by one; they stay queued for the next sync.
    #[serde(default)]
    pub rejected_writes: usize,
    /// The first rejection zotero.org reported, when any write was rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_write_error: Option<String>,
    pub conflicts: Vec<SyncConflict>,
    pub library_version: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

impl FullSyncSummary {
    /// Whether the sync moved anything the library shows. Items deleted on zotero.org are not
    /// counted here; [`SyncStep::LibrarySaved`] reports them.
    pub fn changed_library(&self) -> bool {
        self.pulled_items > 0
            || self.pushed_items > 0
            || self.files_downloaded > 0
            || !self.conflicts.is_empty()
            || self.groups_changed
    }
}

/// Summary returned by [`import_zotero_sqlite`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub items: usize,
    pub collections: usize,
    pub tags: usize,
    pub attachments: usize,
    pub annotations: usize,
    pub fulltext: usize,
    pub trashed: usize,
    pub message: String,
}

/// Interactive sync conflict detected between a local item and a remote Zotero server revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConflict {
    pub id: String,
    pub item_key: String,
    /// The library of the item, which may be deleted in Zinc by now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_id: Option<i64>,
    pub title: String,
    pub local_modified: String,
    pub remote_modified: String,
    pub diff_summary: String,
}

/// User resolution strategy for a [`SyncConflict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictResolution {
    KeepLocal,
    KeepRemote,
    KeepBoth,
}

/// Result returned after applying [`resolve_conflict`] to a Zinc library database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConflictResolutionOutcome {
    pub conflict_id: String,
    pub item_key: String,
    pub resolution: ConflictResolution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_copy_key: Option<String>,
    pub message: String,
}

/// Compares local and remote item payloads for `item_key` and returns a [`SyncConflict`] when
/// meaningful metadata fields diverge.
pub fn detect_sync_conflict(
    item_key: &str,
    local_data: &Map<String, Value>,
    remote_data: &Map<String, Value>,
) -> Option<SyncConflict> {
    const IGNORED_FIELDS: &[&str] = &["key", "version", "dateModified", "dateAdded"];
    let mut keys: Vec<&str> = local_data
        .keys()
        .chain(remote_data.keys())
        .map(String::as_str)
        .filter(|k| !IGNORED_FIELDS.contains(k))
        .collect();
    keys.sort_unstable();
    keys.dedup();

    let mut diffs = Vec::new();
    for field in keys {
        let lval = local_data.get(field);
        let rval = remote_data.get(field);
        if lval != rval {
            diffs.push(format!(
                "{field}: local={} vs remote={}",
                summarize_field_value(lval),
                summarize_field_value(rval)
            ));
        }
    }

    if diffs.is_empty() {
        return None;
    }

    let title = local_data
        .get("title")
        .or_else(|| remote_data.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .to_owned();
    let local_modified = local_data
        .get("dateModified")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let remote_modified = remote_data
        .get("dateModified")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    Some(SyncConflict {
        id: format!("conflict:{item_key}"),
        item_key: item_key.to_owned(),
        library_id: None,
        title,
        local_modified,
        remote_modified,
        diff_summary: diffs.join("; "),
    })
}

fn summarize_field_value(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "<empty>".to_owned(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.len() > 40 {
                format!("\"{}…\"", trimmed.chars().take(39).collect::<String>())
            } else {
                format!("\"{trimmed}\"")
            }
        }
        Some(other) => {
            let s = other.to_string();
            if s.len() > 40 {
                format!("{}…", s.chars().take(39).collect::<String>())
            } else {
                s
            }
        }
    }
}

/// The two versions of the latest conflict about `key`, as the sync stored them.
struct StoredConflict {
    local: Map<String, Value>,
    remote: Map<String, Value>,
    /// The sync put the remote version into the library.
    used_remote: bool,
}

fn stored_conflict(db: &dyn SqlBackend, key: &str) -> Option<StoredConflict> {
    let rows = db
        .query_rows(
            "SELECT local, remote, resolved FROM sync_conflicts WHERE type = 'item' AND key = ? ORDER BY id DESC LIMIT 1",
            &[SqlValue::Text(key.to_owned())],
        )
        .ok()?;
    let row = rows.first()?;
    let version = |side| serde_json::from_str(row.get_str(side)?).ok();
    Some(StoredConflict {
        local: version("local")?,
        remote: version("remote")?,
        used_remote: row.get_str("resolved") == Some("remote"),
    })
}

/// The fields in which `wanted` differs from `other`. Everything else was merged by the sync, and
/// may have been edited since.
fn differing_fields(wanted: &Map<String, Value>, other: &Map<String, Value>) -> Map<String, Value> {
    const BOOKKEEPING: &[&str] = &["key", "version", "dateModified", "dateAdded"];
    wanted
        .iter()
        .filter(|(field, value)| {
            !BOOKKEEPING.contains(&field.as_str()) && other.get(*field) != Some(*value)
        })
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect()
}

/// The choice is saved by now, so an item that cannot be indexed is no reason to fail.
fn index_for_search(db: &dyn SqlBackend, key: &str) {
    if let Err(err) = zn_search::search::fts::index_item(db, key) {
        log::warn!("zn-services: could not index item {key}: {err}");
    }
}

/// Applies the user's chosen [`ConflictResolution`] for `conflict` against `db`.
///
/// The sync has already put the newer value of each field in conflict into the library.
/// - `KeepLocal` and `KeepRemote` put the values of that side there.
/// - `KeepBoth` leaves the item as it is and adds a second one with the other side's values.
///
/// `remote_data` replaces the remote version that the sync stored.
pub fn resolve_conflict(
    db: &dyn SqlBackend,
    conflict: &SyncConflict,
    resolution: ConflictResolution,
    remote_data: Option<&Map<String, Value>>,
) -> Result<SyncConflictResolutionOutcome> {
    let library = conflict
        .library_id
        .or_else(|| library_of_item(db, &conflict.item_key).ok().flatten())
        .unwrap_or(USER_LIBRARY);
    let existing = get_item_detail(db, &conflict.item_key)
        .map_err(|e| anyhow::anyhow!("failed loading item {}: {e}", conflict.item_key))?;
    let stored = match remote_data {
        Some(_) => None,
        None => stored_conflict(db, &conflict.item_key),
    };
    if let (Some(stored), Some(_)) = (&stored, &existing)
        && resolution != ConflictResolution::KeepBoth
    {
        let (fields, message) = if resolution == ConflictResolution::KeepLocal {
            (differing_fields(&stored.local, &stored.remote), "Kept local version of")
        } else {
            (differing_fields(&stored.remote, &stored.local), "Applied remote version of")
        };
        if stored.used_remote == (resolution == ConflictResolution::KeepLocal) {
            patch_item(db, &conflict.item_key, &fields)
                .map_err(|e| anyhow::anyhow!("failed applying the chosen version: {e}"))?;
            index_for_search(db, &conflict.item_key);
        }
        return Ok(SyncConflictResolutionOutcome {
            conflict_id: conflict.id.clone(),
            item_key: conflict.item_key.clone(),
            resolution,
            created_copy_key: None,
            message: format!("{message} '{}'", conflict.title),
        });
    }
    let other_side = stored.map(|s| if s.used_remote { s.local } else { s.remote });
    let remote_data = remote_data.or(other_side.as_ref());

    match resolution {
        ConflictResolution::KeepLocal => {
            if existing.is_some() {
                let now = now_iso_utc();
                db.execute(
                    "UPDATE items SET date_modified = ?, data = json_set(data, '$.dateModified', ?) WHERE key = ?",
                    &[
                        SqlValue::Text(now.clone()),
                        SqlValue::Text(now),
                        SqlValue::Text(conflict.item_key.clone()),
                    ],
                )
                .map_err(|e| anyhow::anyhow!("failed marking local item kept: {e}"))?;
            }
            Ok(SyncConflictResolutionOutcome {
                conflict_id: conflict.id.clone(),
                item_key: conflict.item_key.clone(),
                resolution,
                created_copy_key: None,
                message: format!("Kept local version of '{}'", conflict.title),
            })
        }
        ConflictResolution::KeepRemote => {
            if let Some(remote) = remote_data {
                if existing.is_some() {
                    let mut patch = Map::new();
                    for (k, v) in remote {
                        if matches!(k.as_str(), "key" | "version" | "dateAdded") {
                            continue;
                        }
                        patch.insert(k.clone(), v.clone());
                    }
                    if !patch.is_empty() {
                        patch_item(db, &conflict.item_key, &patch).map_err(|e| {
                            anyhow::anyhow!("failed applying remote conflict fields: {e}")
                        })?;
                    }
                } else {
                    let mut insert_map = remote.clone();
                    insert_map
                        .entry("itemType".to_owned())
                        .or_insert_with(|| Value::String("journalArticle".to_owned()));
                    create_item(
                        db,
                        &insert_map,
                        Some(library),
                        CreateItemOptions {
                            key: Some(conflict.item_key.clone()),
                            now_iso: None,
                        },
                    )
                    .map_err(|e| anyhow::anyhow!("failed inserting remote item: {e}"))?;
                }
                index_for_search(db, &conflict.item_key);
            }
            Ok(SyncConflictResolutionOutcome {
                conflict_id: conflict.id.clone(),
                item_key: conflict.item_key.clone(),
                resolution,
                created_copy_key: None,
                message: format!("Applied remote version of '{}'", conflict.title),
            })
        }
        ConflictResolution::KeepBoth => {
            let mut copy_map = if let Some(remote) = remote_data {
                remote.clone()
            } else if let Some(det) = existing.as_ref() {
                det.data.clone()
            } else {
                let mut m = Map::new();
                m.insert("itemType".to_owned(), Value::String("document".to_owned()));
                m.insert("title".to_owned(), Value::String(conflict.title.clone()));
                m
            };
            copy_map.remove("key");
            copy_map.remove("version");
            copy_map
                .entry("itemType".to_owned())
                .or_insert_with(|| Value::String("document".to_owned()));

            let local_title = existing
                .as_ref()
                .and_then(|d| d.data.get("title"))
                .and_then(Value::as_str)
                .unwrap_or(&conflict.title);
            let copy_title = copy_map
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&conflict.title)
                .to_owned();
            if copy_title == local_title {
                copy_map.insert(
                    "title".to_owned(),
                    Value::String(format!("{copy_title} (Conflict Copy)")),
                );
            }

            let created = create_item(
                db,
                &copy_map,
                Some(library),
                CreateItemOptions::default(),
            )
            .map_err(|e| anyhow::anyhow!("failed creating conflict copy item: {e}"))?;
            let copy_key = created
                .data
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(key) = &copy_key {
                index_for_search(db, key);
            }

            Ok(SyncConflictResolutionOutcome {
                conflict_id: conflict.id.clone(),
                item_key: conflict.item_key.clone(),
                resolution,
                created_copy_key: copy_key.clone(),
                message: format!(
                    "Kept both versions of '{}' (created copy {})",
                    conflict.title,
                    copy_key.as_deref().unwrap_or("unknown")
                ),
            })
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native_impl {
    use super::*;
    use zn_db::db::libraries::list_libraries;

/// Perform one full two-way Zotero Web API v3 + attachment file sync cycle (validate key,
/// pull remote changes, push local changes with 412 conflict retry, upload/reconcile/download
/// attachments, and return newly recorded conflicts).
pub fn run_full_zotero_sync(db_path: &str, cfg: &ZoteroSyncConfig) -> Result<FullSyncSummary> {
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        bail!("Zotero API key is required for sync");
    }

    let db = RusqliteBackend::open_library(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open Zinc library at {db_path}: {e}"))?;
    let http = UreqHttpBackend::zotero_api();
    run_full_zotero_sync_with_http(&db, Some(db_path), cfg, &http)
}

/// Core implementation of [`run_full_zotero_sync`] parameterized over an open [`SqlBackend`]
/// and [`HttpBackend`] so both production (`UreqHttpBackend`) and offline tests use the exact same
/// `zn-sync` two-way sync pipeline.
pub fn run_full_zotero_sync_with_http(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    cfg: &ZoteroSyncConfig,
    http: &dyn HttpBackend,
) -> Result<FullSyncSummary> {
    run_full_zotero_sync_with_progress(db, db_path, cfg, http, None)
}

/// What a sync uses for every library.
struct SyncRun<'a> {
    db: &'a dyn SqlBackend,
    http: &'a dyn HttpBackend,
    client: &'a ZoteroWebClient,
    user_id: i64,
    data_dir: &'a str,
    storage_dir: &'a str,
    own_storage: Option<String>,
    files_config: FilesConfig,
    zotero_base: Option<String>,
}

/// What a sync moved between a library and zotero.org, attachment files not included.
#[derive(Default)]
struct Entries {
    pulled: usize,
    pushed: usize,
    /// Changes that zotero.org did not accept.
    rejected: usize,
    first_write_error: Option<String>,
    library_version: i64,
}

impl Entries {
    /// Counts what another library moved. The version stays the one of the first library.
    fn add(&mut self, other: Entries) {
        self.pulled += other.pulled;
        self.pushed += other.pushed;
        self.rejected += other.rejected;
        self.first_write_error = self.first_write_error.take().or(other.first_write_error);
    }

    fn received(&mut self, pull: &PullResult) {
        self.pulled += pull.applied;
        self.library_version = self.library_version.max(pull.library_version);
    }
}

impl SyncRun<'_> {
    fn pull(&self, library: &LibraryRef) -> CoreResult<PullResult> {
        pull_once(&PullContext {
            db: self.db,
            fs: &NativeFs,
            http: self.http,
            client: self.client,
            user_id: self.user_id,
            ref_lib: Some(library.clone()),
            data_dir: self.data_dir,
            files_config: Some(&self.files_config),
            zotero_base: self.zotero_base.as_deref(),
            now_iso: None,
        })
    }

    fn push_context(&self, library: &LibraryRef) -> PushContext<'_> {
        PushContext {
            db: self.db,
            fs: &NativeFs,
            http: self.http,
            client: self.client,
            user_id: self.user_id,
            ref_lib: Some(library.clone()),
            data_dir: self.data_dir,
            own_storage_dir: self.own_storage.as_deref(),
            files_config: Some(&self.files_config),
            zotero_base: self.zotero_base.as_deref(),
            now_iso: None,
        }
    }

    fn library_version(&self, library: &LibraryRef) -> i64 {
        web_versions(self.db, library.id).map_or(0, |versions| versions.pull.max(versions.write))
    }

    /// Gets the changes of `library` from zotero.org, then sends the ones made here if `send` is set.
    fn sync_entries(&self, library: &LibraryRef, send: bool) -> Result<Entries> {
        let mut entries = Entries::default();
        let pulled = self.pull(library).context("Zotero Web API pull failed")?;
        entries.received(&pulled);
        if !send || pending_count(self.db, library.id).unwrap_or(0) == 0 {
            return Ok(entries);
        }
        let push = self.push_context(library);
        let pushed = match push_once(&push) {
            Ok(pushed) => pushed,
            Err(e) if is_precondition_failed(&e) => {
                // Server advanced concurrently: pull latest then retry push once.
                let pulled = self
                    .pull(library)
                    .context("Zotero Web API re-pull after 412 failed")?;
                entries.received(&pulled);
                push_once(&push).context("Zotero Web API push retry failed")?
            }
            Err(e) => return Err(e).context("Zotero Web API push failed"),
        };
        entries.pushed = pushed.pushed;
        entries.rejected = pushed.failed;
        entries.first_write_error = pushed.error;
        if pushed.conflicted
            && let Ok(pulled) = self.pull(library)
        {
            entries.received(&pulled);
        }
        entries.library_version = entries.library_version.max(self.library_version(library));
        Ok(entries)
    }

    /// Uploads, replaces and downloads the attachment files of `library`, stopping uploads and
    /// downloads independently if the server stops answering.
    fn sync_files(
        &self,
        library: &LibraryRef,
        webdav: Option<&WebDavFiles<'_>>,
        upload: bool,
        download: bool,
        attachments: &mut AttachmentSync,
    ) -> SyncFilesOutcome {
        let service = if webdav.is_some() {
            "the WebDAV server"
        } else {
            "zotero.org"
        };
        let mut upload_stopped = None;
        if upload {
            let upload_conn = ConnectionGuard::new(self.http);
            let upload_lost = || upload_conn.is_lost();
            let files = FilesContext {
                db: self.db,
                fs: &NativeFs,
                http: &upload_conn,
                client: self.client,
                user_id: self.user_id,
                ref_lib: Some(library.clone()),
                storage_dir: self.storage_dir,
                file_redirect: FileRedirect::Manual,
                should_stop: Some(&upload_lost),
                webdav,
            };
            attachments.record(
                "Upload missing attachments",
                upload_missing_with_report(&files).map(|report| {
                    upload_stopped = report.stopped_reason.or_else(|| {
                        upload_conn
                            .is_lost()
                            .then(|| direction_stopped_message(service, FileDirection::Upload))
                    });
                    FileCounts {
                        uploaded: report.uploaded,
                        failed: report.failed,
                        ..Default::default()
                    }
                }),
            );
        }
        let mut too_large = 0;
        let mut download_stopped = None;
        {
            let reconcile_conn = ConnectionGuard::new(self.http);
            let files = FilesContext {
                db: self.db,
                fs: &NativeFs,
                http: &reconcile_conn,
                client: self.client,
                user_id: self.user_id,
                ref_lib: Some(library.clone()),
                storage_dir: self.storage_dir,
                file_redirect: FileRedirect::Manual,
                should_stop: None,
                webdav,
            };
            let allow_upload = upload && upload_stopped.is_none();
            if allow_upload || download {
                attachments.record(
                    "Reconcile attachments",
                    reconcile_files_directions(&files, allow_upload, download).map(|result| {
                        too_large += result.too_large;
                        if upload_stopped.is_none() {
                            upload_stopped = result.upload_stopped;
                        }
                        download_stopped = result.download_stopped;
                        FileCounts {
                            downloaded: result.downloaded,
                            uploaded: result.uploaded,
                            failed: result.failed,
                        }
                    }),
                );
            }
        }
        let mut job = FileJob::default();
        if download && download_stopped.is_none() {
            let download_conn = ConnectionGuard::new(self.http);
            let download_lost = || download_conn.is_lost();
            let files = FilesContext {
                db: self.db,
                fs: &NativeFs,
                http: &download_conn,
                client: self.client,
                user_id: self.user_id,
                ref_lib: Some(library.clone()),
                storage_dir: self.storage_dir,
                file_redirect: FileRedirect::Manual,
                should_stop: Some(&download_lost),
                webdav,
            };
            attachments.record(
                "Download missing attachments",
                download_missing(&files, &mut job).map(|()| {
                    download_stopped = job.stopped_reason.clone().or_else(|| {
                        download_conn
                            .is_lost()
                            .then(|| direction_stopped_message(service, FileDirection::Download))
                    });
                    FileCounts {
                        downloaded: job.done,
                        failed: job.failed,
                        ..Default::default()
                    }
                }),
            );
        }
        SyncFilesOutcome {
            too_large: too_large + job.too_large,
            upload_stopped,
            download_stopped,
        }
    }
}

struct SyncFilesOutcome {
    too_large: usize,
    upload_stopped: Option<String>,
    download_stopped: Option<String>,
}

fn format_stopped_reason(
    service: &str,
    upload_stopped: Option<String>,
    download_stopped: Option<String>,
) -> Option<String> {
    match (upload_stopped, download_stopped) {
        (Some(_), Some(_)) => Some(format!(
            "{service} stopped answering, so the remaining files were left for the next sync"
        )),
        (Some(msg), None) | (None, Some(msg)) => Some(msg),
        (None, None) => None,
    }
}

/// [`run_full_zotero_sync_with_http`] that tells `observer` how far it is.
pub fn run_full_zotero_sync_with_progress(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    cfg: &ZoteroSyncConfig,
    http: &dyn HttpBackend,
    observer: Option<SyncObserver>,
) -> Result<FullSyncSummary> {
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        bail!("Zotero API key is required for sync");
    }

    let mut last_conflict = max_conflict_id(db);
    let mut conflicts = Vec::new();
    let mut add_conflicts = |library: i64| {
        conflicts.extend(load_sync_conflicts_since(db, last_conflict, library));
        last_conflict = max_conflict_id(db);
    };

    let ks: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new(Some(api_key.to_owned())));
    let mut svc = WebSyncService::new(
        db,
        WebSyncOptions {
            key_store: Some(ks),
            ..Default::default()
        },
    );
    if let Some(observer) = &observer {
        svc.client.set_observer(Arc::clone(observer));
    }

    let status = svc
        .set_key(db, http, api_key)
        .map_err(|e| anyhow::anyhow!("Zotero API key verification failed: {e}"))?;

    let uid = status
        .account
        .user_id
        .or_else(|| cfg.user_id.trim().parse::<i64>().ok())
        .context("unable to determine Zotero userID from API key or config")?;

    if let Some(path) = db_path {
        copy_before_sync(db, path, || {
            if let Some(observer) = &observer {
                observer(SyncStep::BackingUp);
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    queue_for_account(db, uid)?;

    // Linked files below the base folder have a path on zotero.org that works on every computer.
    let run = SyncRun {
        db,
        http,
        client: &svc.client,
        user_id: uid,
        data_dir: svc.data_dir(),
        storage_dir: svc.storage_dir(),
        own_storage: own_storage_dir(db_path),
        files_config: db_path.map_or_else(FilesConfig::default, |path| read_config(Some(path))),
        zotero_base: zotero_base_pref(None),
    };
    let my_library = user_ref(uid);

    // 1. Pull remote metadata updates, and push local changes when the settings and the API key allow it.
    let can_write = cfg.push && status.account.can_write.unwrap_or(false);
    let mut entries = run.sync_entries(&my_library, can_write)?;
    add_conflicts(USER_LIBRARY);

    // The entries of the groups come before all files, which can take hours. A group that fails stops
    // neither the other groups nor My Library.
    let mut group_errors = Vec::new();
    let mut groups = Vec::new();
    let groups_before = list_libraries(db, true).ok();
    match svc.discover_groups(db, http).and_then(|()| svc.group_libraries(db)) {
        Ok(found) => {
            for group in found {
                let Some(group_id) = group.group_id else { continue };
                let library = group_ref(group.id, group_id);
                let result = run.sync_entries(&library, cfg.push && group.editable);
                add_conflicts(group.id);
                match result {
                    Ok(synced) => {
                        entries.add(synced);
                        groups.push((group, library));
                    }
                    Err(e) => {
                        let error = e.downcast_ref::<CoreError>();
                        let reason = error.map_or_else(|| format!("{e:#}"), plain_message);
                        group_errors.push(format!("{}: {reason}", group.name));
                        // Without a connection, the other groups would fail too.
                        if matches!(error, Some(CoreError::Io(_))) {
                            break;
                        }
                    }
                }
            }
        }
        Err(e) => group_errors.push(format!("the list of your groups: {}", plain_message(&e))),
    }
    let groups_changed = list_libraries(db, true).ok() != groups_before;

    // 2. Reconcile attachment files (upload new files, reconcile modified files, download missing),
    //    as far as the attachment files setting allows.
    let mut attachments = AttachmentSync::default();
    let mut files_too_large = 0;
    // An empty address is an unfinished setup: reported below, never a reason to use zotero.org.
    let webdav_address = cfg.webdav_url.as_deref();
    // File access of the API key is about zotero.org's own file storage.
    let files_access = webdav_address.is_some() || status.account.files_access.unwrap_or(false);
    let can_upload = can_write && cfg.files == FilesMode::Sync;
    let mut webdav_error = None;
    let mut webdav_storage = None;
    let mut webdav_files = None;
    if let Some(address) = webdav_address.filter(|_| cfg.files != FilesMode::Off) {
        let user = cfg.webdav_user.as_deref().unwrap_or_default();
        let opened = if address.trim().is_empty() {
            Err(CoreError::InvalidInput(
                "enter the address of your WebDAV server in Settings, under Sync".to_owned(),
            ))
        } else {
            cfg.webdav_pass
                .as_deref()
                .ok_or_else(|| {
                    CoreError::InvalidInput(
                        "enter the password of your WebDAV server in Settings, under Sync"
                            .to_owned(),
                    )
                })
                .and_then(|password| WebDavStorage::new(address, user, password))
                .and_then(|storage| WebDavFiles::open(http, webdav_storage.insert(storage)))
        };
        match opened {
            Ok(files) => webdav_files = Some(files),
            Err(e) => webdav_error = Some(plain_message(&e)),
        }
    }
    let mut zotero_uploads_stopped = false;
    let mut zotero_downloads_stopped = false;
    if files_access && cfg.files != FilesMode::Off && webdav_error.is_none() {
        let outcome =
            run.sync_files(&my_library, webdav_files.as_ref(), can_upload, true, &mut attachments);
        add_conflicts(USER_LIBRARY);
        files_too_large = outcome.too_large;
        let service = if webdav_files.is_some() {
            "the WebDAV server"
        } else {
            "zotero.org"
        };
        if webdav_files.is_none() {
            zotero_uploads_stopped = outcome.upload_stopped.is_some();
            zotero_downloads_stopped = outcome.download_stopped.is_some();
        }
        if let Some(reason) =
            format_stopped_reason(service, outcome.upload_stopped, outcome.download_stopped)
        {
            if webdav_files.is_some() {
                webdav_error = Some(reason);
            } else {
                attachments.phase_errors.push(reason);
            }
        }
    }

    // The files of groups are always on zotero.org.
    if cfg.files != FilesMode::Off {
        let mut group_uploads_stopped = zotero_uploads_stopped;
        let mut group_downloads_stopped = zotero_downloads_stopped;
        for (group, library) in &groups {
            let uploads_possible =
                cfg.push && cfg.files == FilesMode::Sync && !group_uploads_stopped;
            if group_downloads_stopped && !uploads_possible {
                break;
            }
            let upload = uploads_possible && group.files_editable;
            let download = !group_downloads_stopped;
            if !download && !upload {
                continue;
            }
            let mut files = AttachmentSync::default();
            let outcome = run.sync_files(library, None, upload, download, &mut files);
            add_conflicts(group.id);
            files_too_large += outcome.too_large;
            attachments.add(files, &group.name);
            group_uploads_stopped |= outcome.upload_stopped.is_some();
            group_downloads_stopped |= outcome.download_stopped.is_some();
            if let Some(reason) = format_stopped_reason(
                "zotero.org",
                outcome.upload_stopped,
                outcome.download_stopped,
            ) {
                attachments
                    .phase_errors
                    .push(format!("group libraries on zotero.org: {reason}"));
                let still_uploads_possible =
                    cfg.push && cfg.files == FilesMode::Sync && !group_uploads_stopped;
                if group_downloads_stopped && !still_uploads_possible {
                    break;
                }
            }
        }
    }

    // Other computers learn about files on a WebDAV server from the items' new MD5 and time, which
    // zotero.org would have recorded itself. Unsent ones stay queued for the next sync.
    if webdav_files.is_some() && can_upload && pending_count(db, USER_LIBRARY).unwrap_or(0) > 0 {
        let sent = push_once(&run.push_context(&my_library)).or_else(|e| {
            if !is_precondition_failed(&e) {
                return Err(e);
            }
            entries.received(&run.pull(&my_library)?);
            push_once(&run.push_context(&my_library))
        });
        if let Err(e) = sent {
            attachments.phase_errors.push(format!("Report uploaded files to zotero.org: {e}"));
        }
        entries.library_version = entries.library_version.max(run.library_version(&my_library));
    }

    let webdav_note = webdav_error
        .as_ref()
        .map(|e| format!("; not all attachment files were synced: {e}"))
        .unwrap_or_default();
    let group_note = if group_errors.is_empty() {
        String::new()
    } else {
        format!("; not all group libraries were synced: {}", group_errors.join("; "))
    };

    let Entries { pulled: pulled_items, pushed: pushed_items, rejected: rejected_writes, first_write_error, library_version } =
        entries;

    // 3. Collect any conflicts recorded into `sync_conflicts` during this cycle.
    add_conflicts(USER_LIBRARY);

    let who = status
        .account
        .username
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let u = cfg.username.trim();
            if u.is_empty() { None } else { Some(u) }
        })
        .unwrap_or("zotero");

    let mut file_note = attachments.message_suffix();
    if files_too_large > 0 {
        file_note.push_str(&format!(" ({files_too_large} larger than 1 GB)"));
    }
    let conflict_note = if conflicts.is_empty() {
        String::new()
    } else {
        format!(", {} conflict(s)", conflicts.len())
    };
    let rejected_note = if rejected_writes == 0 {
        String::new()
    } else {
        let detail = first_write_error
            .clone()
            .unwrap_or_else(|| format!("{rejected_writes} change(s) not accepted by zotero.org"));
        format!("; {detail} (kept queued for the next sync)")
    };
    let verb = if rejected_writes == 0 {
        "Synced"
    } else {
        "Partially synced"
    };
    let message = format!(
        "{verb} @{who} (v{library_version}): pulled {pulled_items} item(s), pushed {pushed_items} item(s){file_note}{conflict_note}{rejected_note}{webdav_note}{group_note}"
    );

    Ok(FullSyncSummary {
        pulled_items,
        pushed_items,
        files_downloaded: attachments.counts.downloaded,
        files_uploaded: attachments.counts.uploaded,
        files_failed: attachments.counts.failed,
        attachment_errors: attachments.phase_errors,
        files_too_large,
        rejected_writes,
        first_write_error,
        webdav_error,
        group_errors,
        groups_changed,
        conflicts,
        library_version,
        message,
    })
}

/// The number of the newest conflict that a sync recorded, 0 for none.
pub fn max_conflict_id(db: &dyn SqlBackend) -> i64 {
    db.query_rows("SELECT COALESCE(MAX(id), 0) AS max_id FROM sync_conflicts", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_i64("max_id")))
        .unwrap_or(0)
}

pub fn load_sync_conflicts_since(db: &dyn SqlBackend, after_id: i64, library: i64) -> Vec<SyncConflict> {
    let Ok(rows) = db.query_rows(
        "SELECT id, type, key, local, remote, resolved, at FROM sync_conflicts WHERE id > ? ORDER BY id ASC",
        &[SqlValue::Integer(after_id)],
    ) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let Some(key) = r.get_str("key").map(str::to_owned) else {
            continue;
        };
        let local_val: Option<Value> = r
            .get_str("local")
            .and_then(|s| serde_json::from_str(s).ok());
        let remote_val: Option<Value> = r
            .get_str("remote")
            .and_then(|s| serde_json::from_str(s).ok());

        let item_library = library_of_item(db, &key).ok().flatten().unwrap_or(library);

        if let (Some(Value::Object(lmap)), Some(Value::Object(rmap))) = (&local_val, &remote_val) {
            if let Some(conflict) = detect_sync_conflict(&key, lmap, rmap) {
                out.push(SyncConflict { library_id: Some(item_library), ..conflict });
                continue;
            }
        }

        let title = local_val
            .as_ref()
            .and_then(|v| v.get("title").and_then(Value::as_str))
            .or_else(|| {
                remote_val
                    .as_ref()
                    .and_then(|v| v.get("title").and_then(Value::as_str))
            })
            .unwrap_or(&key)
            .to_owned();
        let local_modified = local_val
            .as_ref()
            .and_then(|v| v.get("dateModified").and_then(Value::as_str))
            .unwrap_or_default()
            .to_owned();
        let remote_modified = remote_val
            .as_ref()
            .and_then(|v| v.get("dateModified").and_then(Value::as_str))
            .unwrap_or_default()
            .to_owned();
        let note = remote_val
            .as_ref()
            .and_then(|v| v.get("note").and_then(Value::as_str))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let resolved = r.get_str("resolved").unwrap_or("remote");
                format!("Sync conflict on {key} (auto-resolved to {resolved})")
            });

        out.push(SyncConflict {
            id: format!("conflict:{key}"),
            item_key: key,
            library_id: Some(item_library),
            title,
            local_modified,
            remote_modified,
            diff_summary: note,
        });
    }
    out
}

/// Perform one Zotero Web API v3 sync cycle (validate key, pull remote updates, push pending local
/// changes if writable, and reconcile attachment files).
pub fn sync_library_once(db_path: &str, cfg: &ZoteroSyncConfig) -> Result<SyncSummary> {
    let full = run_full_zotero_sync(db_path, cfg)?;
    Ok(SyncSummary {
        pulled: full.pulled_items,
        pushed: full.pushed_items,
        version: full.library_version,
        message: full.message,
    })
}

/// Directly import items, collections, tags, attachments, annotations, and cached full text
/// from an existing Zotero `zotero.sqlite` database into an open Zinc [`RusqliteBackend`].
///
/// Safe to invoke on either an empty Zinc library or one that already contains items: rows are
/// staged through `zn_sync::import::zotero::import_zotero_with_fs` into an isolated in-memory
/// database and merged non-destructively into `dst_db` without altering `dst_db`'s schema version.
pub fn import_zotero_sqlite(
    src_sqlite: &Path,
    dst_db: &dyn SqlBackend,
) -> Result<ImportSummary> {
    if !src_sqlite.exists() {
        bail!("Zotero SQLite file not found: {}", src_sqlite.display());
    }

    let zotero_dir = src_sqlite
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let storage_dir = src_sqlite
        .parent()
        .map(|p| p.join("storage").to_string_lossy().into_owned())
        .unwrap_or_else(|| "storage".to_owned());

    // Open source read-only; if Zotero currently holds a write lock, snapshot to a temp file first.
    let mut temp_copy: Option<std::path::PathBuf> = None;
    let src_path_str = src_sqlite.to_string_lossy().into_owned();
    let src_db = match RusqliteBackend::open_readonly(&src_path_str) {
        Ok(db) => db,
        Err(_) => {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let tmp = std::env::temp_dir()
                .join(format!("zn-zotero-import-{}-{nanos}.sqlite", std::process::id()));
            std::fs::copy(src_sqlite, &tmp)
                .with_context(|| format!("failed to copy locked zotero.sqlite from {}", src_sqlite.display()))?;
            let db = RusqliteBackend::open_readonly(&tmp.to_string_lossy())
                .map_err(|e| anyhow::anyhow!("failed to open copied zotero.sqlite: {e}"))?;
            temp_copy = Some(tmp);
            db
        }
    };

    let staging = RusqliteBackend::open_in_memory()
        .map_err(|e| anyhow::anyhow!("failed to open staging SQLite DB: {e}"))?;

    let report = import_zotero_with_fs(
        &src_db,
        &staging,
        &NativeFs,
        &storage_dir,
        None,
        None,
        true,
        &now_iso_utc(),
    );

    let settled = SettledKeys::read(&src_db);
    drop(src_db);
    if let Some(tmp) = temp_copy {
        let _ = std::fs::remove_file(tmp);
    }

    let report = report.map_err(|e| {
        anyhow::anyhow!(
            "Zotero SQLite import from {} failed: {e}",
            if zotero_dir.is_empty() {
                src_path_str.as_str()
            } else {
                zotero_dir.as_str()
            }
        )
    })?;

    let settled = settled.context("failed to read what Zotero has synced")?;
    merge_staged_into_target(&staging, dst_db, &settled)?;
    rebuild_search_index(dst_db)
        .map_err(|e| anyhow::anyhow!("failed rebuilding FTS search index after import: {e}"))?;

    let message = format!(
        "Imported {} items, {} collections, {} tags, {} attachments, {} annotations from {}",
        report.counts.items,
        report.counts.collections,
        report.counts.item_tags,
        report.counts.attachments,
        report.counts.annotations,
        src_sqlite.display()
    );

    Ok(ImportSummary {
        items: report.counts.items,
        collections: report.counts.collections,
        tags: report.counts.item_tags,
        attachments: report.counts.attachments,
        annotations: report.counts.annotations,
        fulltext: report.counts.fulltext,
        trashed: report.counts.trashed,
        message,
    })
}

/// The name in `sync_state` for imported objects that wait for the first sync: a map from Zotero's
/// account to its [`Settled`] objects.
const IMPORT_SETTLED: &str = "import_settled";

/// Objects that are the same on zotero.org, in the account Zotero syncs with.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Settled {
    pub(super) items: Vec<String>,
    pub(super) collections: Vec<String>,
}

/// What Zotero has nothing to send to zotero.org for.
struct SettledKeys {
    /// The zotero.org account Zotero syncs with, and what has not changed since the last sync.
    synced: Option<(i64, Settled)>,
    /// Annotations that are stored in the PDF itself. They belong on no account.
    external: Vec<String>,
}

fn sql_err(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{e}")
}

fn column_keys(rows: &[SqlRow]) -> Vec<String> {
    rows.iter().filter_map(|r| r.get_str("key").map(str::to_owned)).collect()
}

impl SettledKeys {
    /// A database without these columns or without an account gives no synced objects, and
    /// everything imported from it is queued.
    fn read(zotero: &dyn SqlBackend) -> Result<Self> {
        let has = |table: &str, column: &str| -> Result<bool> {
            let sql = "SELECT 1 FROM pragma_table_info(?) WHERE name = ?";
            let args = [table, column].map(|s| SqlValue::Text(s.to_owned()));
            Ok(!zotero.query_rows(sql, &args).map_err(sql_err)?.is_empty())
        };
        let first = |sql: &str, column: &str| -> Result<Option<i64>> {
            let rows = zotero.query_rows(sql, &[]).map_err(sql_err)?;
            Ok(rows.first().and_then(|r| {
                r.get_i64(column).or_else(|| r.get_str(column).and_then(|s| s.parse().ok()))
            }))
        };
        // Only the user's own library is imported, and keys are unique only within a library.
        let library = first(
            "SELECT libraryID FROM libraries WHERE type = 'user' ORDER BY libraryID LIMIT 1",
            "libraryID",
        )?;
        let keys = |sql: &str| -> Result<Vec<String>> {
            let args = [library.map_or(SqlValue::Null, SqlValue::Integer)];
            Ok(column_keys(&zotero.query_rows(sql, &args).map_err(sql_err)?))
        };

        let account = if has("settings", "setting")? {
            first("SELECT value FROM settings WHERE setting = 'account' AND key = 'userID'", "value")?
        } else {
            None
        };
        let synced = match account {
            Some(user) if has("items", "synced")? && has("collections", "synced")? => {
                let of = |table: &str| {
                    keys(&format!(
                        "SELECT key FROM {table} WHERE synced = 1 AND version > 0 AND libraryID = ?"
                    ))
                };
                Some((user, Settled { items: of("items")?, collections: of("collections")? }))
            }
            _ => None,
        };
        let external = if has("itemAnnotations", "isExternal")? {
            keys(
                "SELECT key FROM items JOIN itemAnnotations USING (itemID)
                 WHERE isExternal = 1 AND libraryID = ?",
            )?
        } else {
            Vec::new()
        };
        Ok(Self { synced, external })
    }

    /// Leaves out what `dst` holds already: it can have changes of its own waiting to be sent.
    fn retain_new(&self, dst: &dyn SqlBackend) -> Result<Self> {
        let new = |keys: &[String], sql: &str| -> Result<Vec<String>> {
            let rows = dst.query_rows(sql, &[]).map_err(sql_err)?;
            let here: std::collections::HashSet<&str> =
                rows.iter().filter_map(|r| r.get_str("key")).collect();
            Ok(keys.iter().filter(|k| !here.contains(k.as_str())).cloned().collect())
        };
        let new_items = |keys: &[String]| {
            new(
                keys,
                "SELECT key FROM items
                 UNION SELECT key FROM annotations
                 UNION SELECT key FROM sync_outbox WHERE type IN ('item', 'annotation') AND op = 'delete'",
            )
        };
        let synced = match &self.synced {
            Some((user, settled)) => Some((
                *user,
                Settled {
                    items: new_items(&settled.items)?,
                    collections: new(
                        &settled.collections,
                        "SELECT key FROM collections
                         UNION SELECT key FROM sync_outbox WHERE type = 'collection' AND op = 'delete'",
                    )?,
                },
            )),
            None => None,
        };
        Ok(Self { synced, external: new_items(&self.external)? })
    }

    /// Takes these objects out of the queue. Synced ones stay in it if this library is linked to
    /// another account than Zotero, and are remembered if it is not linked yet.
    fn leave_out(&self, dst: &dyn SqlBackend) -> Result<()> {
        remove_from_queue(dst, &Settled { items: self.external.clone(), ..Default::default() })?;
        let Some((user, settled)) = &self.synced else {
            return Ok(());
        };
        let linked = get_state(dst, "web_bound_user_id").map_err(sql_err)?;
        if linked.as_ref().is_some_and(|linked| *linked != user.to_string()) {
            return Ok(());
        }
        remove_from_queue(dst, settled)?;
        if linked.is_none() {
            let mut waiting = import_settled(dst)?;
            let entry = waiting.entry(*user).or_default();
            extend_unique(&mut entry.items, &settled.items);
            extend_unique(&mut entry.collections, &settled.collections);
            let json = serde_json::to_string(&waiting)?;
            set_state(dst, IMPORT_SETTLED, Some(&json)).map_err(sql_err)?;
        }
        Ok(())
    }
}

fn extend_unique(target: &mut Vec<String>, keys: &[String]) {
    let mut seen: std::collections::HashSet<String> = target.iter().cloned().collect();
    for key in keys {
        if seen.insert(key.clone()) {
            target.push(key.clone());
        }
    }
}

fn remove_from_queue(dst: &dyn SqlBackend, settled: &Settled) -> Result<()> {
    for (keys, sql) in [
        (
            &settled.items,
            "DELETE FROM sync_outbox WHERE type IN ('item', 'annotation') AND key = ? AND op = 'upsert'",
        ),
        (
            &settled.collections,
            "DELETE FROM sync_outbox WHERE type = 'collection' AND key = ? AND op = 'upsert'",
        ),
    ] {
        for key in keys {
            dst.execute(sql, &[SqlValue::Text(key.clone())]).map_err(sql_err)?;
        }
    }
    Ok(())
}

pub(super) fn import_settled(db: &dyn SqlBackend) -> Result<BTreeMap<i64, Settled>> {
    match get_state(db, IMPORT_SETTLED).map_err(sql_err)? {
        Some(json) => Ok(serde_json::from_str(&json)?),
        None => Ok(BTreeMap::new()),
    }
}

/// At the first sync after an import: queues what Zotero had synced with another account than
/// `user`, because this account does not have it.
pub(super) fn queue_for_account(db: &dyn SqlBackend, user: i64) -> Result<()> {
    let waiting = import_settled(db)?;
    if waiting.is_empty() {
        return Ok(());
    }
    db.begin_transaction().map_err(sql_err)?;
    let queued: Result<()> = (|| {
        for settled in waiting.iter().filter(|(account, _)| **account != user).map(|(_, s)| s) {
            for (keys, kind, table, library) in [
                (&settled.items, "item", "items", "library_id"),
                (&settled.items, "annotation", "annotations", "1"),
                (&settled.collections, "collection", "collections", "library_id"),
            ] {
                let sql = format!(
                    "INSERT INTO sync_outbox(type, key, op, library_id)
                     SELECT '{kind}', key, 'upsert', {library} FROM {table} WHERE key = ?
                     ON CONFLICT(type, key, op) DO NOTHING"
                );
                for key in keys {
                    db.execute(&sql, &[SqlValue::Text(key.clone())]).map_err(sql_err)?;
                }
            }
        }
        set_state(db, IMPORT_SETTLED, None).map_err(sql_err)
    })();
    match queued {
        Ok(()) => db.commit().map_err(sql_err),
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

fn merge_staged_into_target(
    staging: &dyn SqlBackend,
    dst: &dyn SqlBackend,
    settled: &SettledKeys,
) -> Result<()> {
    dst.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON;")
        .map_err(|e| anyhow::anyhow!("failed to start merge transaction: {e}"))?;

    let res: Result<()> = (|| {
        let settled = settled.retain_new(dst)?;

        // 1. Collections
        for r in staging
            .query_rows("SELECT key, name, parent_key, version FROM collections", &[])
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO collections(key, name, parent_key, version) VALUES(?, ?, ?, ?)",
                &[
                    r.get("key").cloned().unwrap_or(SqlValue::Null),
                    r.get("name").cloned().unwrap_or(SqlValue::Null),
                    r.get("parent_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("version").cloned().unwrap_or(SqlValue::Integer(0)),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // 2. Items
        for r in staging
            .query_rows(
                "SELECT key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, version FROM items",
                &[],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, version)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    r.get("key").cloned().unwrap_or(SqlValue::Null),
                    r.get("item_type").cloned().unwrap_or(SqlValue::Null),
                    r.get("parent_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("title").cloned().unwrap_or(SqlValue::Null),
                    r.get("creators_summary").cloned().unwrap_or(SqlValue::Null),
                    r.get("year").cloned().unwrap_or(SqlValue::Null),
                    r.get("publication").cloned().unwrap_or(SqlValue::Null),
                    r.get("data").cloned().unwrap_or(SqlValue::Null),
                    r.get("date_added").cloned().unwrap_or(SqlValue::Null),
                    r.get("date_modified").cloned().unwrap_or(SqlValue::Null),
                    r.get("deleted").cloned().unwrap_or(SqlValue::Integer(0)),
                    r.get("version").cloned().unwrap_or(SqlValue::Integer(0)),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // 3. Collection items
        for r in staging
            .query_rows("SELECT collection_key, item_key FROM collection_items", &[])
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[
                    r.get("collection_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("item_key").cloned().unwrap_or(SqlValue::Null),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // 4. Item tags
        for r in staging
            .query_rows("SELECT item_key, tag, type FROM item_tags", &[])
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                &[
                    r.get("item_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("tag").cloned().unwrap_or(SqlValue::Null),
                    r.get("type").cloned().unwrap_or(SqlValue::Integer(0)),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // 5. Attachments
        for r in staging
            .query_rows(
                "SELECT item_key, link_mode, content_type, path, url FROM attachments",
                &[],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, ?)",
                &[
                    r.get("item_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("link_mode").cloned().unwrap_or(SqlValue::Null),
                    r.get("content_type").cloned().unwrap_or(SqlValue::Null),
                    r.get("path").cloned().unwrap_or(SqlValue::Null),
                    r.get("url").cloned().unwrap_or(SqlValue::Null),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // 6. Annotations
        for r in staging
            .query_rows(
                "SELECT key, attachment_key, data, date_modified FROM annotations",
                &[],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO annotations(key, attachment_key, data, date_modified)
                 VALUES(?, ?, ?, ?)",
                &[
                    r.get("key").cloned().unwrap_or(SqlValue::Null),
                    r.get("attachment_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("data").cloned().unwrap_or(SqlValue::Null),
                    r.get("date_modified").cloned().unwrap_or(SqlValue::Null),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // 7. Fulltext cache
        for r in staging
            .query_rows(
                "SELECT attachment_key, content, source, indexed_at FROM fulltext",
                &[],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            dst.execute(
                "INSERT OR IGNORE INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, ?, ?)",
                &[
                    r.get("attachment_key").cloned().unwrap_or(SqlValue::Null),
                    r.get("content").cloned().unwrap_or(SqlValue::Null),
                    r.get("source").cloned().unwrap_or(SqlValue::Null),
                    r.get("indexed_at").cloned().unwrap_or(SqlValue::Null),
                ],
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        settled.leave_out(dst)
    })();

    match res {
        Ok(()) => {
            dst.commit().map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(())
        }
        Err(e) => {
            let _ = dst.rollback();
            Err(e)
        }
    }
}
} // mod native_impl

#[cfg(not(target_arch = "wasm32"))]
pub use native_impl::{
    load_sync_conflicts_since, max_conflict_id,
    import_zotero_sqlite, run_full_zotero_sync, run_full_zotero_sync_with_http,
    run_full_zotero_sync_with_progress, sync_library_once,
};

#[cfg(target_arch = "wasm32")]
pub fn run_full_zotero_sync(_db_path: &str, _cfg: &ZoteroSyncConfig) -> Result<FullSyncSummary> {
    bail!("Zotero cloud sync from a file path is not available in browser WASM builds")
}

#[cfg(target_arch = "wasm32")]
pub fn run_full_zotero_sync_with_http(
    _db: &dyn SqlBackend,
    _db_path: Option<&str>,
    _cfg: &ZoteroSyncConfig,
    _http: &dyn HttpBackend,
) -> Result<FullSyncSummary> {
    bail!("Full Zotero attachment sync is not available in browser WASM builds")
}

#[cfg(target_arch = "wasm32")]
pub fn sync_library_once(_db_path: &str, _cfg: &ZoteroSyncConfig) -> Result<SyncSummary> {
    bail!("Zotero cloud sync is not available in browser WASM builds")
}

#[cfg(target_arch = "wasm32")]
pub fn import_zotero_sqlite(_src_sqlite: &Path, _dst_db: &dyn SqlBackend) -> Result<ImportSummary> {
    bail!("Importing a local zotero.sqlite file is not available in browser WASM builds")
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use serde_json::json;
    use zn_base::traits::HttpRequest;

    const ZOTERO_LIBRARY: &str = r#"
        CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT);
        CREATE TABLE feeds (libraryID INTEGER PRIMARY KEY);
        CREATE TABLE itemTypesCombined (itemTypeID INT PRIMARY KEY, typeName TEXT);
        CREATE TABLE fieldsCombined (fieldID INT PRIMARY KEY, fieldName TEXT);
        CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
        CREATE TABLE charsets (charsetID INTEGER PRIMARY KEY, charset TEXT);
        CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, dateAdded TEXT, dateModified TEXT, libraryID INT, key TEXT, version INT, synced INT);
        CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value UNIQUE);
        CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
        CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
        CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
        CREATE TABLE tags (tagID INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE itemTags (itemID INT, tagID INT, type INT);
        CREATE TABLE collections (collectionID INTEGER PRIMARY KEY, collectionName TEXT, parentCollectionID INT, libraryID INT, key TEXT, version INT, synced INT);
        CREATE TABLE collectionItems (collectionID INT, itemID INT);
        CREATE TABLE relationPredicates (predicateID INTEGER PRIMARY KEY, predicate TEXT);
        CREATE TABLE itemRelations (itemID INT, predicateID INT, object TEXT);
        CREATE TABLE itemNotes (itemID INTEGER PRIMARY KEY, parentItemID INT, note TEXT, title TEXT);
        CREATE TABLE itemAttachments (itemID INTEGER PRIMARY KEY, parentItemID INT, linkMode INT, contentType TEXT, charsetID INT, path TEXT, storageModTime INT, storageHash TEXT);
        CREATE TABLE itemAnnotations (itemID INTEGER PRIMARY KEY, parentItemID INT, type INT, authorName TEXT, text TEXT, comment TEXT, color TEXT, pageLabel TEXT, sortIndex TEXT, position TEXT, isExternal INT);
        CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
        CREATE TABLE publicationsItems (itemID INTEGER PRIMARY KEY);
        CREATE TABLE syncedSettings (setting TEXT, libraryID INT, value, version INT, synced INT);
        CREATE TABLE settings (setting TEXT, key TEXT, value, PRIMARY KEY (setting, key));
        INSERT INTO settings VALUES ('account','userID',42),('account','username','ada');
        INSERT INTO libraries VALUES (1,'user'),(2,'group');
        INSERT INTO itemTypesCombined VALUES (1,'annotation'),(3,'attachment'),(22,'journalArticle');
        INSERT INTO fieldsCombined VALUES (1,'title');
        INSERT INTO items VALUES
            (1,22,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'SYNCED22',7,1),
            (2,3,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'FILE2345',7,1),
            (3,22,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'EDITED22',7,0),
            (4,22,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'NEWPAPER',0,0),
            (5,1,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'INPDF234',0,0),
            (6,22,'2020-01-02 03:04:05','2021-01-02 03:04:05',1,'MINE2345',7,1),
            (7,22,'2020-01-02 03:04:05','2021-01-02 03:04:05',2,'NEWPAPER',9,1);
        INSERT INTO itemDataValues VALUES (1,'A paper');
        INSERT INTO itemData VALUES (1,1,1),(3,1,1),(4,1,1),(6,1,1);
        INSERT INTO tags VALUES (1,'physics');
        INSERT INTO itemTags VALUES (1,1,0);
        INSERT INTO collections VALUES (1,'Old',NULL,1,'OLDCOLL2',7,1),(2,'Nested',1,1,'NESTED22',7,1),(3,'New',NULL,1,'NEWCOLL2',0,0);
        INSERT INTO collectionItems VALUES (2,1);
        INSERT INTO itemAttachments VALUES (2,1,0,'application/pdf',NULL,'storage:paper.pdf',1700000000000,'0123456789abcdef0123456789abcdef');
        INSERT INTO itemAnnotations VALUES (5,2,1,'','words','','#ffd400','1','00000|000000|00000','{"pageIndex":0,"rects":[[1,2,3,4]]}',1);
    "#;

    fn queued(db: &dyn SqlBackend) -> Vec<String> {
        let rows = db.query_rows("SELECT DISTINCT key FROM sync_outbox ORDER BY key", &[]).unwrap();
        rows.iter().filter_map(|r| r.get_str("key").map(str::to_owned)).collect()
    }

    #[test]
    fn import_queues_only_what_zotero_org_does_not_have() {
        use super::native_impl::{import_settled, queue_for_account};
        use zn_base::error::CoreResult;
        use zn_base::traits::{HttpRequest, HttpResponse};

        struct ZoteroOrg;
        impl HttpBackend for ZoteroOrg {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                let body = if req.url.ends_with("/keys/current") {
                    json!({ "userID": 42, "username": "ada", "access": {
                        "user": { "library": true, "write": true, "files": true } } })
                } else if req.url.contains("collectionKey=") {
                    json!([{ "key": "NESTED22", "version": 7, "data": { "key": "NESTED22",
                        "version": 7, "name": "Nested", "parentCollection": "OLDCOLL2" } }])
                } else if req.url.contains("/collections") {
                    json!({ "NESTED22": 7 })
                } else if req.url.contains("format=versions") {
                    json!({ "SYNCED22": 7, "FILE2345": 7 })
                } else {
                    // zotero.org also lists the empty fields.
                    json!([
                        { "key": "SYNCED22", "version": 7, "data": { "key": "SYNCED22", "version": 7,
                            "itemType": "journalArticle", "title": "A paper", "volume": "",
                            "tags": [{ "tag": "physics" }], "collections": ["NESTED22"],
                            "dateModified": "2021-01-02T03:04:05Z" } },
                        { "key": "FILE2345", "version": 7, "data": { "key": "FILE2345", "version": 7,
                            "itemType": "attachment", "parentItem": "SYNCED22",
                            "linkMode": "imported_file", "title": "", "filename": "paper.pdf",
                            "contentType": "application/pdf", "charset": "", "note": "",
                            "md5": "0123456789abcdef0123456789abcdef", "mtime": 1_700_000_000_000_i64,
                            "dateModified": "2021-01-02T03:04:05Z" } },
                    ])
                };
                Ok(HttpResponse {
                    status: 200,
                    headers: [("Last-Modified-Version".to_owned(), "7".to_owned())].into(),
                    body: body.to_string().into_bytes(),
                })
            }
        }

        let dir = std::env::temp_dir().join(format!("zn-import-queue-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("storage/FILE2345")).unwrap();
        std::fs::write(dir.join("storage/FILE2345/paper.pdf"), b"%PDF").unwrap();
        let zotero = dir.join("zotero.sqlite");
        RusqliteBackend::open_file(&zotero.to_string_lossy())
            .unwrap()
            .execute_batch(ZOTERO_LIBRARY)
            .unwrap();

        // Another account has none of this.
        let everything = [
            "EDITED22", "FILE2345", "MINE2345", "NESTED22", "NEWCOLL2", "NEWPAPER", "OLDCOLL2",
            "SYNCED22",
        ];
        let other = RusqliteBackend::open_library(":memory:").unwrap();
        import_zotero_sqlite(&zotero, &other).unwrap();
        assert_eq!(queued(&other), ["EDITED22", "NEWCOLL2", "NEWPAPER"]);
        queue_for_account(&other, 7).unwrap();
        assert_eq!(queued(&other), everything);
        assert!(import_settled(&other).unwrap().is_empty());

        // The same when the library was linked to the other account before the import.
        let linked = RusqliteBackend::open_library(":memory:").unwrap();
        set_state(&linked, "web_bound_user_id", Some("7")).unwrap();
        import_zotero_sqlite(&zotero, &linked).unwrap();
        assert_eq!(queued(&linked), everything);

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        // Edited in Zinc and not sent yet.
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('MINE2345', 'journalArticle', 'Mine', '{}', '2021-01-02T03:04:05Z', '2021-01-02T03:04:05Z')",
            &[],
        )
        .unwrap();
        import_zotero_sqlite(&zotero, &db).unwrap();
        let waiting = ["EDITED22", "MINE2345", "NEWCOLL2", "NEWPAPER"];
        assert_eq!(queued(&db), waiting);

        let file_path = || {
            db.query_rows("SELECT path FROM attachments WHERE item_key = 'FILE2345'", &[]).unwrap()[0]
                .get_str("path")
                .map(str::to_owned)
        };
        let path = file_path();
        let cfg = ZoteroSyncConfig {
            api_key: "key".to_owned(),
            push: false,
            files: FilesMode::Off,
            ..Default::default()
        };
        let summary = run_full_zotero_sync_with_http(&db, None, &cfg, &ZoteroOrg).unwrap();
        assert!(summary.conflicts.is_empty(), "{:?}", summary.conflicts);
        assert_eq!(queued(&db), waiting);
        assert!(import_settled(&db).unwrap().is_empty());
        assert_eq!(file_path(), path, "the attachment still points to Zotero's file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The sync puts the newer side into the library, so either button may have to change it back.
    #[test]
    fn choosing_a_side_puts_its_values_into_the_library() {
        use ConflictResolution::{KeepBoth, KeepLocal, KeepRemote};
        for used in ["local", "remote"] {
            for (choice, title) in [(KeepLocal, "Mine"), (KeepRemote, "Theirs"), (KeepBoth, "")] {
                let db = RusqliteBackend::open_library(":memory:").unwrap();
                let version = |title: &str| json!({ "itemType": "book", "title": title, "publisher": "Both" });
                let here = if used == "local" { "Mine" } else { "Theirs" };
                let options = CreateItemOptions { key: Some("ITEM0001".to_owned()), now_iso: None };
                create_item(&db, version(here).as_object().unwrap(), Some(USER_LIBRARY), options).unwrap();
                rebuild_search_index(&db).unwrap();
                let text = |v: Value| SqlValue::Text(v.to_string());
                db.execute(
                    "INSERT INTO sync_conflicts(type, key, local, remote, resolved) VALUES('item', 'ITEM0001', ?, ?, ?)",
                    &[text(version("Mine")), text(version("Theirs")), SqlValue::Text(used.to_owned())],
                )
                .unwrap();
                // Edited after the sync: only the field in conflict may change.
                db.execute("UPDATE items SET data = json_set(data, '$.publisher', 'Later')", &[]).unwrap();
                let (mine, theirs) = (version("Mine"), version("Theirs"));
                let conflict = detect_sync_conflict("ITEM0001", mine.as_object().unwrap(), theirs.as_object().unwrap()).unwrap();
                resolve_conflict(&db, &conflict, choice, None).unwrap();
                let titles: Vec<String> = db
                    .query_rows("SELECT title || '/' || json_extract(data, '$.publisher') AS t FROM items ORDER BY 1", &[])
                    .unwrap()
                    .iter()
                    .map(|r| r.get_str("t").unwrap().to_owned())
                    .collect();
                let expected = match (choice, used) {
                    (KeepBoth, "local") => vec!["Mine/Later".to_owned(), "Theirs/Both".to_owned()],
                    (KeepBoth, _) => vec!["Mine/Both".to_owned(), "Theirs/Later".to_owned()],
                    _ => vec![format!("{title}/Later")],
                };
                assert_eq!(titles, expected, "{choice:?} after {used}");
                let hits = |word: &str| {
                    zn_search::search::fts::search_items(&db, word, Default::default()).unwrap().total
                };
                let shown = |title: &str| titles.iter().any(|t| t.starts_with(title)) as i64;
                assert_eq!((hits("mine"), hits("theirs")), (shown("Mine"), shown("Theirs")), "{choice:?} after {used}");
            }
        }
    }

    #[test]
    fn the_copy_of_an_item_in_a_group_stays_in_the_group() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute("INSERT INTO libraries(id, type, group_id, name, editable) VALUES(2, 'group', 10, 'Lab', 1)", &[]).unwrap();
        let version = |title: &str| json!({ "itemType": "book", "title": title });
        let options = CreateItemOptions { key: Some("ITEM0001".to_owned()), now_iso: None };
        let (mine, theirs) = (version("Mine"), version("Theirs"));
        create_item(&db, mine.as_object().unwrap(), Some(2), options).unwrap();
        let conflict =
            detect_sync_conflict("ITEM0001", mine.as_object().unwrap(), theirs.as_object().unwrap()).unwrap();
        resolve_conflict(&db, &conflict, ConflictResolution::KeepBoth, theirs.as_object()).unwrap();
        let rows = db.query_rows("SELECT count(*) AS n FROM items WHERE library_id = 2", &[]).unwrap();
        assert_eq!(rows[0].get_i64("n"), Some(2));
    }

    #[test]
    fn sync_conflict_detection_and_resolution_modes() {
        let db = RusqliteBackend::open_library(":memory:").expect("open memory DB");

        let local_val = json!({
            "itemType": "journalArticle",
            "title": "Local Paper Title",
            "date": "2025",
            "DOI": "10.1000/local.1",
            "dateModified": "2026-01-02T10:00:00Z"
        });
        let local_map = local_val.as_object().unwrap().clone();
        create_item(
            &db,
            &local_map,
            Some(USER_LIBRARY),
            CreateItemOptions {
                key: Some("CONF0001".to_owned()),
                now_iso: Some("2026-01-02T10:00:00Z".to_owned()),
            },
        )
        .expect("create local item");

        // Identical payload produces no conflict.
        assert!(detect_sync_conflict("CONF0001", &local_map, &local_map).is_none());

        let remote_val = json!({
            "itemType": "journalArticle",
            "title": "Remote Revised Title",
            "date": "2026",
            "DOI": "10.1000/local.1",
            "dateModified": "2026-01-03T12:30:00Z"
        });
        let remote_map = remote_val.as_object().unwrap().clone();

        let conflict = detect_sync_conflict("CONF0001", &local_map, &remote_map)
            .expect("diverging local/remote should produce SyncConflict");
        assert_eq!(conflict.item_key, "CONF0001");
        assert_eq!(conflict.local_modified, "2026-01-02T10:00:00Z");
        assert_eq!(conflict.remote_modified, "2026-01-03T12:30:00Z");
        assert!(conflict.diff_summary.contains("title"));
        assert!(conflict.diff_summary.contains("date"));

        // 1. KeepLocal preserves local title.
        let keep_local = resolve_conflict(&db, &conflict, ConflictResolution::KeepLocal, Some(&remote_map))
            .expect("KeepLocal should succeed");
        assert_eq!(keep_local.created_copy_key, None);
        let det1 = get_item_detail(&db, "CONF0001").unwrap().unwrap();
        assert_eq!(det1.data["title"], "Local Paper Title");

        // 2. KeepBoth preserves local item AND creates a second item with the remote title.
        let keep_both = resolve_conflict(&db, &conflict, ConflictResolution::KeepBoth, Some(&remote_map))
            .expect("KeepBoth should succeed");
        let copy_key = keep_both
            .created_copy_key
            .expect("KeepBoth must create a duplicate copy key");
        assert_ne!(copy_key, "CONF0001");
        let det_orig = get_item_detail(&db, "CONF0001").unwrap().unwrap();
        let det_copy = get_item_detail(&db, &copy_key).unwrap().unwrap();
        assert_eq!(det_orig.data["title"], "Local Paper Title");
        assert_eq!(det_copy.data["title"], "Remote Revised Title");

        // 3. KeepRemote overwrites local item with remote fields.
        let keep_remote = resolve_conflict(&db, &conflict, ConflictResolution::KeepRemote, Some(&remote_map))
            .expect("KeepRemote should succeed");
        assert_eq!(keep_remote.created_copy_key, None);
        let det_after = get_item_detail(&db, "CONF0001").unwrap().unwrap();
        assert_eq!(det_after.data["title"], "Remote Revised Title");
        assert_eq!(det_after.data["date"], "2026");
    }

    #[test]
    fn full_zotero_sync_pulls_pushes_and_surfaces_conflicts() {
        use std::sync::Mutex;
        use zn_base::error::CoreResult;
        use zn_base::traits::HttpResponse;

        struct MockZoteroHttp {
            pushed_payloads: Mutex<Vec<String>>,
        }

        impl HttpBackend for MockZoteroHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                if req.url.ends_with("/keys/current") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::to_vec(&json!({
                            "userID": 42,
                            "username": "ada",
                            "access": {
                                "user": { "library": true, "write": true, "files": false },
                                "groups": {}
                            }
                        }))
                        .unwrap(),
                    });
                }

                let mut ver_headers = BTreeMap::new();
                ver_headers.insert("Last-Modified-Version".to_owned(), "10".to_owned());

                if req.method == "GET" && req.url.contains("/collections") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: ver_headers,
                        body: b"{}".to_vec(),
                    });
                }

                if req.method == "GET" && req.url.contains("/items") && req.url.contains("format=versions") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: ver_headers,
                        body: br#"{"REM00001":10,"CON00001":10}"#.to_vec(),
                    });
                }

                if req.method == "GET" && req.url.contains("itemKey=") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: ver_headers,
                        body: serde_json::to_vec(&json!([
                            {
                                "key": "REM00001",
                                "version": 10,
                                "data": {
                                    "key": "REM00001",
                                    "version": 10,
                                    "itemType": "journalArticle",
                                    "title": "Pulled From Zotero Cloud",
                                    "date": "2026",
                                    "dateModified": "2026-05-01T10:00:00Z"
                                }
                            },
                            {
                                "key": "CON00001",
                                "version": 10,
                                "data": {
                                    "key": "CON00001",
                                    "version": 10,
                                    "itemType": "book",
                                    "title": "Remote Conflicting Title",
                                    "date": "2026",
                                    "dateModified": "2026-05-01T12:00:00Z"
                                }
                            }
                        ]))
                        .unwrap(),
                    });
                }

                if req.method == "POST" && req.url.contains("/items") {
                    let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[])).into_owned();
                    self.pushed_payloads.lock().unwrap().push(body_str.clone());
                    let arr: Vec<Value> = serde_json::from_str(&body_str).unwrap_or_default();
                    let mut successful = Map::new();
                    for (idx, item) in arr.iter().enumerate() {
                        if let Some(k) = item.get("key").and_then(Value::as_str) {
                            successful.insert(
                                idx.to_string(),
                                json!({ "key": k, "version": 11, "data": item }),
                            );
                        }
                    }
                    let mut h = BTreeMap::new();
                    h.insert("Last-Modified-Version".to_owned(), "11".to_owned());
                    return Ok(HttpResponse {
                        status: 200,
                        headers: h,
                        body: serde_json::to_vec(&json!({
                            "successful": successful,
                            "unchanged": {},
                            "failed": {}
                        }))
                        .unwrap(),
                    });
                }

                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                })
            }
        }

        let db = RusqliteBackend::open_library(":memory:").expect("open memory DB");

        // Seed a local item that will conflict with remote CON00001 (local edit in outbox + sync_base).
        let conflict_local = json!({
            "itemType": "book",
            "title": "Local Conflicting Title",
            "date": "2025",
            "dateModified": "2026-05-01T11:00:00Z"
        });
        create_item(
            &db,
            conflict_local.as_object().unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions {
                key: Some("CON00001".to_owned()),
                now_iso: Some("2026-05-01T11:00:00Z".to_owned()),
            },
        )
        .expect("create local conflicting item");
        db.execute(
            "INSERT OR REPLACE INTO sync_base(type, key, date_modified) VALUES('item', 'CON00001', '2026-04-01T00:00:00Z')",
            &[],
        )
        .unwrap();

        // Seed a brand-new local item that should be pushed to Zotero Cloud.
        let local_new = json!({
            "itemType": "journalArticle",
            "title": "Locally Authored Paper",
            "date": "2026"
        });
        create_item(
            &db,
            local_new.as_object().unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions {
                key: Some("LOC00001".to_owned()),
                now_iso: Some("2026-05-01T09:00:00Z".to_owned()),
            },
        )
        .expect("create local new item");

        let http = MockZoteroHttp {
            pushed_payloads: Mutex::new(Vec::new()),
        };
        let cfg = ZoteroSyncConfig {
            api_key: "test-api-key".to_owned(),
            user_id: "42".to_owned(),
            username: "ada".to_owned(),
            files: FilesMode::Sync,
            ..Default::default()
        };

        let mgr = crate::ServicesManager::new();
        let summary = mgr
            .sync_zotero_with_http(&db, None, &cfg, &http)
            .expect("full zotero sync should succeed");

        assert!(summary.pulled_items >= 1, "expected pulled items: {summary:?}");
        assert_eq!(summary.pushed_items, 1, "expected 1 pushed item: {summary:?}");
        assert!(summary.library_version >= 11, "expected version >= 11: {summary:?}");
        assert_eq!(summary.conflicts.len(), 1, "expected 1 conflict: {summary:?}");
        assert_eq!(summary.conflicts[0].item_key, "CON00001");
        assert!(summary.conflicts[0].diff_summary.contains("title"));

        // Verify ServicesManager recorded the conflict in its interactive conflict queue.
        let queued = mgr.sync_conflicts();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].item_key, "CON00001");

        // Verify pulled remote item exists locally.
        let pulled = get_item_detail(&db, "REM00001").unwrap().expect("REM00001 pulled");
        assert_eq!(pulled.data["title"], "Pulled From Zotero Cloud");

        // Verify local item payload was pushed.
        let pushed = http.pushed_payloads.lock().unwrap();
        assert!(
            pushed.iter().any(|p| p.contains("LOC00001")),
            "expected LOC00001 in pushed payloads: {pushed:?}"
        );
    }

    struct AttachmentTestHttp;

    impl HttpBackend for AttachmentTestHttp {
        fn send(
            &self,
            req: HttpRequest,
        ) -> zn_base::error::CoreResult<zn_base::traits::HttpResponse> {
            use zn_base::traits::HttpResponse;

            let mut headers = BTreeMap::new();
            headers.insert("Last-Modified-Version".to_owned(), "10".to_owned());
            let (status, body) = if req.url.ends_with("/keys/current") {
                (
                    200,
                    json!({
                        "userID": 42,
                        "access": { "user": { "library": true, "write": true, "files": true } }
                    }),
                )
            } else if req.url.ends_with("/UPLOADOK/file") && req.method == "POST" {
                (200, json!({ "exists": 1 }))
            } else if req.url.ends_with("/file") {
                (403, json!({}))
            } else if req.url.contains("itemKey=") {
                (
                    200,
                    json!([{
                        "key": "REM00001",
                        "version": 10,
                        "data": {
                            "itemType": "book",
                            "title": "Pulled metadata",
                            "dateModified": "2026-05-01T10:00:00Z"
                        }
                    }]),
                )
            } else if req.url.contains("/items?") && req.url.contains("format=versions") {
                (200, json!({ "REM00001": 10 }))
            } else if req.url.contains("/collections?") || req.url.contains("/groups?") {
                (200, json!({}))
            } else {
                panic!("unexpected request: {} {}", req.method, req.url);
            };
            Ok(HttpResponse {
                status,
                headers,
                body: serde_json::to_vec(&body).unwrap(),
            })
        }
    }

    fn sync_attachments_for_test(db: &dyn SqlBackend) -> FullSyncSummary {
        let cfg = ZoteroSyncConfig {
            api_key: "test-api-key".to_owned(),
            files: FilesMode::Sync,
            ..Default::default()
        };
        let summary = crate::ServicesManager::new()
            .sync_zotero_with_http(db, None, &cfg, &AttachmentTestHttp)
            .expect("attachment failures must not invalidate successful metadata sync");
        assert_eq!(summary.pulled_items, 1);
        assert_eq!(summary.library_version, 10);
        let rows = db
            .query_rows("SELECT title FROM items WHERE key = 'REM00001'", &[])
            .unwrap();
        assert_eq!(rows[0].get_str("title"), Some("Pulled metadata"));
        summary
    }

    #[test]
    fn full_zotero_sync_reports_attachment_step_errors_without_transfers() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        // Make attachment enumeration fail without blocking a regular metadata item.
        db.execute(
            "ALTER TABLE attachments RENAME COLUMN content_type TO unavailable_content_type",
            &[],
        )
        .unwrap();

        let summary = sync_attachments_for_test(&db);
        assert_eq!(summary.files_uploaded, 0);
        assert_eq!(summary.files_downloaded, 0);
        assert_eq!(summary.files_failed, 0);
        assert_eq!(summary.attachment_errors.len(), 3);
        for (report, step) in summary.attachment_errors.iter().zip([
            "Upload missing attachments: ",
            "Reconcile attachments: ",
            "Download missing attachments: ",
        ]) {
            assert!(report.starts_with(step), "{report}");
        }
        assert!(summary.message.contains("3 attachment sync steps failed"));
    }

    #[test]
    fn full_zotero_sync_reports_attachment_file_failures_with_partial_success() {
        use std::time::{SystemTime, UNIX_EPOCH};
        use zn_sync::websync::state::set_state;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zn-sync-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(dir);
        let db_path = dir.0.join("fixture.sqlite");
        let db = RusqliteBackend::open_library(db_path.to_str().unwrap()).unwrap();
        let path = dir.0.join("fixture.pdf");
        std::fs::write(&path, b"abc").unwrap();
        let path = path.to_str().unwrap();

        db.execute("INSERT INTO sync_flags(name) VALUES('suppress')", &[])
            .unwrap();
        for (key, local_path, md5) in [
            ("UPLOADOK", Some(path), None),
            ("UPLOADNO", Some(path), None),
            ("CONFILE1", Some(path), Some("remote-md5")),
            ("DOWNFAIL", None, Some("remote-md5")),
        ] {
            let data = json!({
                "itemType": "attachment",
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "filename": "fixture.pdf",
                "md5": md5,
            });
            create_item(
                &db,
                data.as_object().unwrap(),
                Some(USER_LIBRARY),
                CreateItemOptions {
                    key: Some(key.to_owned()),
                    ..Default::default()
                },
            )
            .unwrap();
            if let Some(path) = local_path {
                db.execute(
                    "UPDATE attachments SET path = ? WHERE item_key = ?",
                    &[
                        SqlValue::Text(path.to_owned()),
                        SqlValue::Text(key.to_owned()),
                    ],
                )
                .unwrap();
            }
        }
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])
            .unwrap();
        db.execute(
            "INSERT INTO websync_versions(type, key, version) VALUES
                ('item', 'UPLOADOK', 1), ('item', 'UPLOADNO', 1)",
            &[],
        )
        .unwrap();
        // The local copy still matches its base, so reconciliation attempts a download.
        set_state(
            &db,
            "web_file_md5:CONFILE1",
            Some(r#"{"md5":"900150983cd24fb0d6963f7d28e17f72","mtime":0,"size":3}"#),
        )
        .unwrap();

        let summary = sync_attachments_for_test(&db);
        assert_eq!(summary.files_uploaded, 1);
        assert_eq!(summary.files_downloaded, 0);
        assert_eq!(summary.files_failed, 3);
        assert!(summary.attachment_errors.is_empty());
        assert!(
            summary
                .message
                .contains("files ↓0/↑1, 3 attachment file operations failed")
        );
    }

    #[test]
    fn full_zotero_sync_reports_rejected_metadata_writes_as_partial_success() {
        use zn_base::error::CoreResult;
        use zn_base::traits::HttpResponse;

        struct RejectingHttp;

        impl HttpBackend for RejectingHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".to_owned(), "10".to_owned());
                let body = if req.url.ends_with("/keys/current") {
                    json!({
                        "userID": 42,
                        "access": { "user": { "library": true, "write": true, "files": false } }
                    })
                } else if req.method == "POST" && req.url.contains("/items") {
                    // HTTP 200, yet zotero.org refused the one item in the batch.
                    json!({
                        "successful": {},
                        "unchanged": {},
                        "failed": { "0": { "code": 400, "message": "Invalid value for field 'title'" } }
                    })
                } else if req.url.contains("format=versions") {
                    json!({})
                } else {
                    panic!("unexpected request: {} {}", req.method, req.url);
                };
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: serde_json::to_vec(&body).unwrap(),
                })
            }
        }

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Refused" })
                .as_object()
                .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions {
                key: Some("REJECT01".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
        let cfg = ZoteroSyncConfig {
            api_key: "test-api-key".to_owned(),
            user_id: "42".to_owned(),
            username: "ada".to_owned(),
            files: FilesMode::Sync,
            ..Default::default()
        };

        let summary = crate::ServicesManager::new()
            .sync_zotero_with_http(&db, None, &cfg, &RejectingHttp)
            .expect("a per-item rejection must not fail the whole sync");

        assert_eq!(summary.pushed_items, 0);
        assert_eq!(summary.rejected_writes, 1);
        let first = summary.first_write_error.as_deref().expect("first rejection kept");
        assert!(first.contains("REJECT01") && first.contains("Invalid value"), "{first}");
        assert!(summary.message.starts_with("Partially synced"), "{}", summary.message);
        assert!(summary.message.contains("REJECT01"), "{}", summary.message);
        assert_eq!(pending_count(&db, USER_LIBRARY).unwrap(), 1, "rejected edit stays queued");

        // Older stored summaries lack the new fields and must still load.
        let old: FullSyncSummary = serde_json::from_value(json!({
            "pulledItems": 1, "pushedItems": 2, "filesDownloaded": 0, "filesUploaded": 0,
            "conflicts": [], "libraryVersion": 3
        }))
        .unwrap();
        assert_eq!(old.rejected_writes, 0);
        assert_eq!(old.first_write_error, None);
    }

    #[test]
    fn reimport_after_deleting_synced_item_preserves_pending_delete_and_dedups_settled() {
        use super::native_impl::import_settled;

        let dir = std::env::temp_dir().join(format!("zn-reimport-del-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zotero = dir.join("zotero.sqlite");
        RusqliteBackend::open_file(&zotero.to_string_lossy())
            .unwrap()
            .execute_batch(ZOTERO_LIBRARY)
            .unwrap();

        let pending_ops = |db: &dyn SqlBackend| -> Vec<(String, String, String)> {
            db.query_rows(
                "SELECT type, key, op FROM sync_outbox ORDER BY type, key, op",
                &[],
            )
            .unwrap()
            .into_iter()
            .map(|r| {
                (
                    r.get_str("type").unwrap().to_owned(),
                    r.get_str("key").unwrap().to_owned(),
                    r.get_str("op").unwrap().to_owned(),
                )
            })
            .collect()
        };

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        import_zotero_sqlite(&zotero, &db).unwrap();
        let first_settled = import_settled(&db).unwrap();
        assert_eq!(first_settled.len(), 1);

        // Delete a synced item and a synced collection locally.
        db.execute("DELETE FROM items WHERE key = 'MINE2345'", &[])
            .unwrap();
        db.execute("DELETE FROM collections WHERE key = 'NESTED22'", &[])
            .unwrap();
        let ops_before = pending_ops(&db);
        assert!(ops_before.contains(&(
            "item".to_owned(),
            "MINE2345".to_owned(),
            "delete".to_owned()
        )));
        assert!(ops_before.contains(&(
            "collection".to_owned(),
            "NESTED22".to_owned(),
            "delete".to_owned()
        )));

        // Re-import: pending delete rows must survive and import_settled must stay duplicate-free.
        import_zotero_sqlite(&zotero, &db).unwrap();
        let ops_after = pending_ops(&db);
        assert!(ops_after.contains(&(
            "item".to_owned(),
            "MINE2345".to_owned(),
            "delete".to_owned()
        )));
        assert!(ops_after.contains(&(
            "collection".to_owned(),
            "NESTED22".to_owned(),
            "delete".to_owned()
        )));

        // Import a third time to ensure settled lists never accumulate duplicates.
        import_zotero_sqlite(&zotero, &db).unwrap();
        let settled = import_settled(&db).unwrap();
        let entry = settled.get(&42).expect("account 42 settled entry");
        let unique_items: std::collections::HashSet<_> = entry.items.iter().collect();
        let unique_colls: std::collections::HashSet<_> = entry.collections.iter().collect();
        assert_eq!(entry.items.len(), unique_items.len());
        assert_eq!(entry.collections.len(), unique_colls.len());

        // Same preservation when the library is already linked to account 42.
        let linked = RusqliteBackend::open_library(":memory:").unwrap();
        set_state(&linked, "web_bound_user_id", Some("42")).unwrap();
        import_zotero_sqlite(&zotero, &linked).unwrap();
        linked
            .execute("DELETE FROM items WHERE key = 'MINE2345'", &[])
            .unwrap();
        linked
            .execute("DELETE FROM collections WHERE key = 'NESTED22'", &[])
            .unwrap();
        import_zotero_sqlite(&zotero, &linked).unwrap();
        let linked_ops = pending_ops(&linked);
        assert!(linked_ops.contains(&(
            "item".to_owned(),
            "MINE2345".to_owned(),
            "delete".to_owned()
        )));
        assert!(linked_ops.contains(&(
            "collection".to_owned(),
            "NESTED22".to_owned(),
            "delete".to_owned()
        )));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_webdav_url_asks_for_address_before_password() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let cfg = ZoteroSyncConfig {
            api_key: "test-api-key".to_owned(),
            files: FilesMode::Sync,
            webdav_url: Some("   ".to_owned()),
            webdav_pass: None,
            ..Default::default()
        };
        let summary = crate::ServicesManager::new()
            .sync_zotero_with_http(&db, None, &cfg, &AttachmentTestHttp)
            .expect("empty WebDAV URL should report webdav_error without failing metadata sync");
        let err = summary
            .webdav_error
            .as_deref()
            .expect("webdav_error should be set");
        assert!(err.contains("address"), "{err}");
        assert!(!err.contains("password"), "{err}");
    }

    #[test]
    fn full_zotero_sync_stops_failing_uploads_without_blocking_downloads_and_names_service() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zn_base::error::{CoreError, CoreResult};
        use zn_base::traits::{HttpRequest, HttpResponse};
        use zn_sync::import::resolve_files::md5_bytes;

        struct UploadDownDownloadUpHttp {
            upload_attempts: AtomicUsize,
        }
        impl HttpBackend for UploadDownDownloadUpHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                let mut headers = BTreeMap::new();
                headers.insert("Last-Modified-Version".to_owned(), "10".to_owned());
                if req.url.ends_with("/keys/current") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: serde_json::to_vec(&json!({
                            "userID": 42,
                            "username": "ada",
                            "access": { "user": { "library": true, "write": true, "files": true } }
                        }))
                        .unwrap(),
                    });
                }
                if req.url.contains("format=versions") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: b"{}".to_vec(),
                    });
                }
                if req.method == "POST" && req.url.ends_with("/file") {
                    self.upload_attempts.fetch_add(1, Ordering::Relaxed);
                    return Err(CoreError::Io("upload endpoint unreachable".to_owned()));
                }
                if req.method == "GET" && req.url.ends_with("/DOWN0001/file") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: b"downloaded-ok".to_vec(),
                    });
                }
                panic!("unexpected request: {} {}", req.method, req.url);
            }
        }

        let dir = std::env::temp_dir().join(format!("zn-dir-sep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.sqlite");
        let db = RusqliteBackend::open_library(db_path.to_str().unwrap()).unwrap();
        let local_file = dir.join("paper.txt");
        std::fs::write(&local_file, b"local").unwrap();

        db.execute("INSERT INTO sync_flags(name) VALUES('suppress')", &[])
            .unwrap();
        for i in 1..=5 {
            let key = format!("UPFAIL0{i}");
            let data = json!({
                "itemType": "attachment",
                "linkMode": "imported_file",
                "contentType": "text/plain",
                "filename": "paper.txt",
            });
            create_item(
                &db,
                data.as_object().unwrap(),
                Some(USER_LIBRARY),
                CreateItemOptions {
                    key: Some(key.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[
                    SqlValue::Text(local_file.to_string_lossy().into_owned()),
                    SqlValue::Text(key.clone()),
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO websync_versions(type, key, version) VALUES('item', ?, 1)",
                &[SqlValue::Text(key)],
            )
            .unwrap();
        }
        let dl_data = json!({
            "itemType": "attachment",
            "linkMode": "imported_file",
            "contentType": "text/plain",
            "filename": "remote.txt",
            "md5": md5_bytes(b"downloaded-ok"),
        });
        create_item(
            &db,
            dl_data.as_object().unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions {
                key: Some("DOWN0001".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])
            .unwrap();

        let http = UploadDownDownloadUpHttp {
            upload_attempts: AtomicUsize::new(0),
        };
        let cfg = ZoteroSyncConfig {
            api_key: "test-api-key".to_owned(),
            files: FilesMode::Sync,
            ..Default::default()
        };
        let summary = crate::ServicesManager::new()
            .sync_zotero_with_http(&db, None, &cfg, &http)
            .expect("sync finishes even when uploads stop");

        assert_eq!(http.upload_attempts.load(Ordering::Relaxed), 3);
        assert_eq!(summary.files_uploaded, 0);
        assert_eq!(summary.files_downloaded, 1);
        assert_eq!(summary.files_failed, 3);
        assert!(
            summary
                .attachment_errors
                .iter()
                .any(|e| e.contains("zotero.org") && e.contains("uploading")),
            "{:?}",
            summary.attachment_errors
        );
        if let Ok(rows) = db.query_rows(
            "SELECT path FROM attachments WHERE item_key = 'DOWN0001'",
            &[],
        ) && let Some(path) = rows.first().and_then(|r| r.get_str("path"))
            && let Some(parent) = std::path::Path::new(path).parent()
        {
            let _ = std::fs::remove_dir_all(parent);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
