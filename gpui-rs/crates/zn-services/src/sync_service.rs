//! Zotero Web API v3 sync, optional WebDAV check, and direct Zotero `zotero.sqlite` importer.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zn_base::traits::{HttpBackend, HttpRequest, SqlBackend, SqlValue};
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{FilesConfig, NativeFs, now_iso_utc, own_storage_dir};
use zn_sync::import::zotero::{import_zotero_with_fs, rebuild_search_index};
use zn_sync::websync::keystore::{KeyStore, MemoryKeyStore};
use zn_sync::websync::library::user_ref;
use zn_sync::websync::pull::{PullContext, pull_once};
use zn_sync::websync::push::{PushContext, pending_count, push_once};
use zn_sync::websync::service::{WebSyncOptions, WebSyncService};

use crate::http_client::{UreqHttpBackend, encode_base64};

/// Credentials and optional WebDAV endpoint for Zotero Cloud / WebDAV sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroSyncConfig {
    pub api_key: String,
    pub user_id: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_pass: Option<String>,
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

/// Perform one Zotero Web API v3 sync cycle (validate key, pull remote updates, push pending local
/// changes if writable, and optionally probe WebDAV storage when configured).
pub fn sync_library_once(db_path: &str, cfg: &ZoteroSyncConfig) -> Result<SyncSummary> {
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        bail!("Zotero API key is required for sync");
    }

    let db = RusqliteBackend::open_library(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open Zinc library at {db_path}: {e}"))?;
    let http = UreqHttpBackend::zotero_api();
    let ks: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new(Some(api_key.to_owned())));
    let svc = WebSyncService::new(
        &db,
        WebSyncOptions {
            key_store: Some(ks),
            ..Default::default()
        },
    );

    let status = svc
        .set_key(&db, &http, api_key)
        .map_err(|e| anyhow::anyhow!("Zotero API key verification failed: {e}"))?;

    let uid = status
        .account
        .user_id
        .or_else(|| cfg.user_id.trim().parse::<i64>().ok())
        .context("unable to determine Zotero userID from API key or config")?;

    let files_cfg = FilesConfig::default();
    let pull_res = pull_once(&PullContext {
        db: &db,
        fs: &NativeFs,
        http: &http,
        client: &svc.client,
        user_id: uid,
        ref_lib: Some(user_ref(uid)),
        data_dir: svc.data_dir(),
        files_config: Some(&files_cfg),
        zotero_base: None,
        now_iso: None,
    })
    .map_err(|e| anyhow::anyhow!("Zotero Web API pull failed: {e}"))?;

    let mut pushed = 0usize;
    let can_write = status.account.can_write.unwrap_or(false);
    let pending = pending_count(&db, USER_LIBRARY).unwrap_or(0);
    if can_write && pending > 0 {
        let own_storage = own_storage_dir(Some(db_path));
        let push_res = push_once(&PushContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &svc.client,
            user_id: uid,
            ref_lib: Some(user_ref(uid)),
            data_dir: svc.data_dir(),
            own_storage_dir: own_storage.as_deref(),
            files_config: Some(&files_cfg),
            zotero_base: None,
            now_iso: None,
        })
        .map_err(|e| anyhow::anyhow!("Zotero Web API push failed: {e}"))?;
        pushed = push_res.pushed;
    }

    let webdav_note = match cfg.webdav_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => match verify_webdav_endpoint(&http, url, cfg.webdav_user.as_deref(), cfg.webdav_pass.as_deref()) {
            Ok(code) => format!("; WebDAV reachable (HTTP {code})"),
            Err(e) => format!("; WebDAV check warning: {e}"),
        },
        None => String::new(),
    };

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

    let message = format!(
        "Synced @{who} (v{}): pulled {} item(s), pushed {} item(s){webdav_note}",
        pull_res.library_version, pull_res.applied, pushed
    );

    Ok(SyncSummary {
        pulled: pull_res.applied,
        pushed,
        version: pull_res.library_version,
        message,
    })
}

fn verify_webdav_endpoint(
    http: &dyn HttpBackend,
    url: &str,
    user: Option<&str>,
    pass: Option<&str>,
) -> Result<u16> {
    let mut headers = BTreeMap::new();
    if let Some(u) = user.filter(|s| !s.is_empty()) {
        let cred = format!("{u}:{}", pass.unwrap_or(""));
        headers.insert(
            "Authorization".to_owned(),
            format!("Basic {}", encode_base64(cred.as_bytes())),
        );
    }
    let resp = http
        .send(HttpRequest {
            method: "OPTIONS".to_owned(),
            url: url.to_owned(),
            headers,
            body: None,
            timeout_ms: Some(10_000),
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if (200..400).contains(&resp.status) {
        Ok(resp.status)
    } else {
        bail!("HTTP {}", resp.status)
    }
}

/// Directly import items, collections, tags, attachments, annotations, and cached full text
/// from an existing Zotero `zotero.sqlite` database into an open Zinc [`RusqliteBackend`].
///
/// Safe to invoke on either an empty Zinc library or one that already contains items: rows are
/// staged through `zn_sync::import::zotero::import_zotero_with_fs` into an isolated in-memory
/// database and merged non-destructively into `dst_db` without altering `dst_db`'s schema version.
pub fn import_zotero_sqlite(
    src_sqlite: &Path,
    dst_db: &RusqliteBackend,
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

    merge_staged_into_target(&staging, dst_db)?;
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

fn merge_staged_into_target(staging: &dyn SqlBackend, dst: &dyn SqlBackend) -> Result<()> {
    dst.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON;")
        .map_err(|e| anyhow::anyhow!("failed to start merge transaction: {e}"))?;

    let res: Result<()> = (|| {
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

        Ok(())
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
