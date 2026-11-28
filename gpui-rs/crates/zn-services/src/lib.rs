//! In-process background services for Zinc's native GPUI app.
//!
//! Wires Zinc's core Rust crates (`zn-db`, `zn-search`, `zn-ops`, `zn-io`, `zn-bbt`, `zn-zport`,
//! `zn-sync`, `zn-connector`, `zn-mcp`, `zn-core`) into ergonomic services:
//! - Local HTTP server (`connector_server`): Zotero Browser Connector, Better BibTeX JSON-RPC,
//!   MCP (`/mcp`), library listing (`/api/items`), and UI reveal triggers (`/api/ui/reveal`).
//! - Zotero Web API v3 sync & direct `zotero.sqlite` importer (`sync_service`).
//! - Open-access PDF resolver & landing-page scraper (`fulltext_finder`).
//! - Duplicate detection & merging (`duplicates_service`).

pub mod connector_server;
pub mod db_watcher;
pub mod duplicates_service;
pub mod fulltext_finder;
pub mod http_client;
pub mod integrations;
pub mod oauth_and_mendeley;
pub mod sync_service;
pub mod updater;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_bbt::export_bibtex::{BbtExportItem, BibOptions};
use zn_bbt::types::BbtExportFormat;
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::resolve_stored_path_with_base;
use zn_zport::bbt_rpc::export_better_format;

pub use connector_server::{
    ConnectorEvent, ConnectorServerConfig, ConnectorServerHandle, DEFAULT_CONNECTOR_PORT,
    RevealRequest,
};
pub use db_watcher::{DEFAULT_POLL_INTERVAL, DbChangeWatcher};
pub use duplicates_service::{
    DuplicateSetSummary, detect_duplicate_sets, mark_set_not_duplicates, merge_duplicate_set,
};
pub use fulltext_finder::{
    FullTextJobProgress, FullTextMatch, extract_pdf_from_html, find_open_access_pdf,
    find_open_access_pdf_with, run_fulltext_batch_with,
};
pub use http_client::UreqHttpBackend;
pub use integrations::{
    CONNECTOR_EXTENSION_ID, ChromeIntegrationStatus, IntegrationsStatus, WordIntegrationStatus,
    handle_integrations_api, integrations_status, integrations_status_for_repo,
};
pub use oauth_and_mendeley::{
    MendeleyImportReport, OAuthCallbackHandle, OAuthCallbackPayload, ZoteroOAuthConfig,
    build_zotero_authorize_url, build_zotero_authorize_url_with_config,
    detect_default_mendeley_databases, import_mendeley_sqlite, start_local_oauth_callback_listener,
};
pub use sync_service::{
    ConflictResolution, FullSyncSummary, ImportSummary, SyncConflict,
    SyncConflictResolutionOutcome, SyncSummary, ZoteroSyncConfig, detect_sync_conflict,
    import_zotero_sqlite, resolve_conflict, run_full_zotero_sync, run_full_zotero_sync_with_http,
    sync_library_once,
};
pub use updater::{
    MAX_INSTALLER_BYTES, MAX_MANIFEST_BYTES, ParsedVersion, PreIdent, Sha256, SignatureVerifier,
    StructuralEd25519Verifier, UpdateCheckOutcome, UpdateError, UpdateManifest, assert_secure_url,
    canonical_json_bytes, canonical_manifest_bytes, check_for_update, compare_versions,
    configured_feed_url, configured_public_key, current_platform, decode_base64,
    default_updates_dir, display_version, download_verified_update, feed_url_for_platform,
    is_newer, manifest_platform, meets_min_version, parse_version, sha256_hex,
    validate_manifest_shape, verify_manifest, verify_manifest_with,
};

/// Unified service events drained by the GPUI event loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServiceEvent {
    /// Items were saved into the library via the local Zotero Connector HTTP endpoint.
    ItemsSaved {
        keys: Vec<String>,
        titles: Vec<String>,
        raw_items: Vec<Value>,
    },
    /// An external client (Word, Obsidian, browser) asked GPUI to reveal/open an item.
    Reveal(RevealRequest),
}

impl From<ConnectorEvent> for ServiceEvent {
    fn from(ev: ConnectorEvent) -> Self {
        match ev {
            ConnectorEvent::ItemsSaved {
                keys,
                titles,
                raw_items,
            } => Self::ItemsSaved {
                keys,
                titles,
                raw_items,
            },
            ConnectorEvent::Reveal(req) => Self::Reveal(req),
        }
    }
}

/// Snapshot of background service runtime status for settings/status bar UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicesStatus {
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    pub pending_events: usize,
}

/// Top-level coordinator owning Zinc's optional background local HTTP server,
/// full-text batch worker state, sync conflict queue, and external DB file watcher.
#[derive(Default)]
pub struct ServicesManager {
    connector: Option<ConnectorServerHandle>,
    db_path: Option<String>,
    fulltext_progress: Arc<Mutex<FullTextJobProgress>>,
    sync_conflicts: Arc<Mutex<Vec<SyncConflict>>>,
    db_watcher: Option<DbChangeWatcher>,
}

impl ServicesManager {
    /// Create an idle `ServicesManager` (call [`Self::start_connector`] or [`Self::start_default`]
    /// to launch the local HTTP server).
    pub fn new() -> Self {
        Self::default()
    }

    /// Start (or restart) the local Connector / BBT / MCP HTTP server with explicit config.
    pub fn start_connector(&mut self, cfg: ConnectorServerConfig) -> Result<u16> {
        self.stop_connector();
        self.db_path = cfg.db_path.clone();
        if let Some(ref p) = cfg.db_path {
            let trimmed = p.trim();
            if !trimmed.is_empty() && trimmed != ":memory:" {
                self.start_db_watcher(PathBuf::from(trimmed));
            }
        }
        let handle = ConnectorServerHandle::start(cfg)?;
        let port = handle.port();
        self.connector = Some(handle);
        Ok(port)
    }

    /// Start the local HTTP server on port `23119` (auto-falling back to an ephemeral port if busy).
    pub fn start_default(&mut self, db_path: Option<String>) -> Result<u16> {
        self.start_connector(ConnectorServerConfig {
            port: DEFAULT_CONNECTOR_PORT,
            fallback_ephemeral: true,
            db_path,
        })
    }

    /// Stop the local HTTP server if running.
    pub fn stop_connector(&mut self) {
        if let Some(mut handle) = self.connector.take() {
            handle.stop();
        }
    }

    /// Start watching an on-disk SQLite library file (and its `-wal` companion) for external edits.
    pub fn start_db_watcher(&mut self, db_path: impl Into<PathBuf>) {
        self.stop_db_watcher();
        self.db_watcher = Some(DbChangeWatcher::start(db_path.into()));
    }

    /// Stop the external SQLite database file watcher if running.
    pub fn stop_db_watcher(&mut self) {
        if let Some(mut watcher) = self.db_watcher.take() {
            watcher.stop();
        }
    }

    /// Returns `true` if another process modified the watched SQLite database since the last check.
    pub fn external_db_changed(&self) -> bool {
        self.db_watcher
            .as_ref()
            .is_some_and(DbChangeWatcher::take_changed)
    }

    /// Records Zinc's own SQLite write so the file watcher does not emit a false external-change alert.
    pub fn acknowledge_db_self_write(&self) {
        if let Some(ref watcher) = self.db_watcher {
            watcher.acknowledge_self_write();
        }
    }

    /// Snapshot of the current background Find-Full-Text batch job progress.
    pub fn fulltext_progress(&self) -> FullTextJobProgress {
        self.fulltext_progress
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Launches a background thread resolving open-access PDFs for `(item_key, title, doi, url)`
    /// entries while updating [`Self::fulltext_progress`].
    pub fn start_fulltext_batch(
        &self,
        items: Vec<(String, String, Option<String>, Option<String>)>,
    ) {
        let total = items.len();
        if let Ok(mut guard) = self.fulltext_progress.lock() {
            *guard = FullTextJobProgress {
                active: total > 0,
                total,
                completed: 0,
                found: 0,
                failed: 0,
                current_title: String::new(),
            };
        }
        if total == 0 {
            return;
        }
        let progress = Arc::clone(&self.fulltext_progress);
        let _ = thread::Builder::new()
            .name("zn-fulltext-batch".to_owned())
            .spawn(move || {
                let http = UreqHttpBackend::web();
                let _ = run_fulltext_batch_with(&http, items, &progress);
            });
    }

    /// Returns pending interactive sync conflicts awaiting user resolution.
    pub fn sync_conflicts(&self) -> Vec<SyncConflict> {
        self.sync_conflicts
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Records a detected sync conflict (replacing any prior entry with the same ID).
    pub fn push_sync_conflict(&self, conflict: SyncConflict) {
        if let Ok(mut guard) = self.sync_conflicts.lock() {
            guard.retain(|c| c.id != conflict.id);
            guard.push(conflict);
        }
    }

    /// Runs a full two-way Zotero Cloud + attachment sync cycle against this manager's
    /// configured library database, pushing any detected conflicts into [`Self::sync_conflicts`].
    pub fn sync_zotero(&self, cfg: &ZoteroSyncConfig) -> Result<FullSyncSummary> {
        let db_path = self
            .db_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or(":memory:");
        self.sync_zotero_at(db_path, cfg)
    }

    /// Runs a full two-way Zotero Cloud + attachment sync cycle against an explicit `db_path`,
    /// pushing any detected conflicts into [`Self::sync_conflicts`].
    pub fn sync_zotero_at(&self, db_path: &str, cfg: &ZoteroSyncConfig) -> Result<FullSyncSummary> {
        let summary = run_full_zotero_sync(db_path, cfg)?;
        for conflict in &summary.conflicts {
            self.push_sync_conflict(conflict.clone());
        }
        self.acknowledge_db_self_write();
        Ok(summary)
    }

    /// Runs a full two-way Zotero sync cycle against an open [`RusqliteBackend`] with a custom
    /// [`zn_base::traits::HttpBackend`], pushing any detected conflicts into
    /// [`Self::sync_conflicts`].
    pub fn sync_zotero_with_http(
        &self,
        db: &RusqliteBackend,
        db_path: Option<&str>,
        cfg: &ZoteroSyncConfig,
        http: &dyn zn_base::traits::HttpBackend,
    ) -> Result<FullSyncSummary> {
        let summary = run_full_zotero_sync_with_http(db, db_path, cfg, http)?;
        for conflict in &summary.conflicts {
            self.push_sync_conflict(conflict.clone());
        }
        self.acknowledge_db_self_write();
        Ok(summary)
    }

    /// Resolves and removes a pending sync conflict by `conflict_id`.
    ///
    /// When `db` is provided, applies the chosen [`ConflictResolution`] directly to the library
    /// database via [`resolve_conflict`].
    pub fn resolve_sync_conflict(
        &self,
        conflict_id: &str,
        resolution: ConflictResolution,
        db: Option<&RusqliteBackend>,
        remote_data: Option<&serde_json::Map<String, Value>>,
    ) -> std::result::Result<SyncConflictResolutionOutcome, String> {
        let conflict = {
            let mut guard = self
                .sync_conflicts
                .lock()
                .map_err(|_| "sync conflicts lock poisoned".to_owned())?;
            let pos = guard
                .iter()
                .position(|c| c.id == conflict_id || c.item_key == conflict_id)
                .ok_or_else(|| format!("unknown sync conflict: {conflict_id}"))?;
            guard.remove(pos)
        };

        if let Some(target_db) = db {
            resolve_conflict(target_db, &conflict, resolution, remote_data)
                .map_err(|e| e.to_string())
        } else {
            Ok(SyncConflictResolutionOutcome {
                conflict_id: conflict.id,
                item_key: conflict.item_key,
                resolution,
                created_copy_key: None,
                message: format!("Resolved conflict for '{}' ({resolution:?})", conflict.title),
            })
        }
    }

    /// Bound local HTTP port, if the server is running.
    pub fn connector_port(&self) -> Option<u16> {
        self.connector.as_ref().map(ConnectorServerHandle::port)
    }

    /// Bound local HTTP base URL (e.g. `http://127.0.0.1:23119`), if running.
    pub fn connector_base_url(&self) -> Option<String> {
        self.connector.as_ref().map(ConnectorServerHandle::base_url)
    }

    /// Drain all queued service events for the GPUI window to process.
    pub fn drain_events(&self) -> Vec<ServiceEvent> {
        match &self.connector {
            Some(handle) => handle
                .drain_events()
                .into_iter()
                .map(ServiceEvent::from)
                .collect(),
            None => Vec::new(),
        }
    }

    /// Current status snapshot for the UI.
    pub fn status(&self) -> ServicesStatus {
        match &self.connector {
            Some(handle) => ServicesStatus {
                running: handle.is_running(),
                port: Some(handle.port()),
                base_url: Some(handle.base_url()),
                db_path: handle
                    .db_path()
                    .map(str::to_owned)
                    .or_else(|| self.db_path.clone()),
                pending_events: handle.pending_events(),
            },
            None => ServicesStatus {
                running: false,
                port: None,
                base_url: None,
                db_path: self.db_path.clone(),
                pending_events: 0,
            },
        }
    }
}

/// Export selected items (or the full user library when `item_keys` is `None`) using Better BibTeX
/// (`zn-zport::bbt_rpc::export_better_format` + `zn-bbt`).
pub fn export_bibtex_bbt(
    db: &dyn SqlBackend,
    item_keys: Option<&[String]>,
    format: BbtExportFormat,
) -> Result<String> {
    let keys: Vec<String> = if let Some(req_keys) = item_keys {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for k in req_keys {
            if !seen.insert(k.clone()) {
                continue;
            }
            let rows = db
                .query_rows(
                    "SELECT key, parent_key FROM items WHERE key = ? AND item_type NOT IN ('note','attachment','annotation')",
                    &[SqlValue::Text(k.clone())],
                )
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if let Some(r) = rows.first()
                && r.get_str("parent_key").is_none_or(str::is_empty)
            {
                out.push(k.clone());
            }
        }
        out
    } else {
        db.query_rows(
            "SELECT key FROM items WHERE deleted = 0 AND parent_key IS NULL AND library_id = ?
               AND item_type NOT IN ('note','attachment','annotation')
             ORDER BY date_added, key",
            &[SqlValue::Integer(USER_LIBRARY)],
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect()
    };

    if keys.is_empty() {
        return Ok(String::new());
    }

    let keys_json = serde_json::to_string(&keys)?;
    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db
        .query_rows(
            "SELECT item_key, tag FROM item_tags WHERE item_key IN (SELECT value FROM json_each(?)) ORDER BY item_key, tag COLLATE NOCASE",
            &[SqlValue::Text(keys_json.clone())],
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
    {
        if let (Some(ik), Some(t)) = (r.get_str("item_key"), r.get_str("tag")) {
            tags_by_item.entry(ik.to_owned()).or_default().push(t.to_owned());
        }
    }

    let mut files_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db
        .query_rows(
            "SELECT i.parent_key AS parent_key, a.link_mode, a.path
             FROM attachments a JOIN items i ON i.key = a.item_key
             WHERE i.parent_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0
             ORDER BY i.parent_key, i.date_added, i.key",
            &[SqlValue::Text(keys_json)],
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
    {
        if let (Some(pk), Some(raw_path)) = (r.get_str("parent_key"), r.get_str("path"))
            && r.get_str("link_mode") != Some("linked_url")
        {
            let resolved = resolve_stored_path_with_base(Some(raw_path), None)
                .unwrap_or_else(|| raw_path.to_owned());
            files_by_item.entry(pk.to_owned()).or_default().push(resolved);
        }
    }

    let mut export_items = Vec::with_capacity(keys.len());
    for key in keys {
        let rows = db
            .query_rows("SELECT data FROM items WHERE key = ?", &[SqlValue::Text(key.clone())])
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let Some(row) = rows.first() else {
            continue;
        };
        let data: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
        export_items.push(BbtExportItem {
            data,
            tags: tags_by_item.remove(&key).unwrap_or_default(),
            note_html: None,
            files: files_by_item.remove(&key),
        });
    }

    export_better_format(db, format, &export_items, &BibOptions::default())
        .map_err(|e| anyhow::anyhow!("Better BibTeX export failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn connector_server_ping_mcp_save_reveal_and_bbt() {
        let mut mgr = ServicesManager::new();
        let port = mgr
            .start_connector(ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: true,
                db_path: None,
            })
            .expect("connector server should bind ephemeral port");
        assert!(port > 0);
        let base = mgr.connector_base_url().expect("base url");
        assert!(mgr.status().running);

        // 1. GET /connector/ping
        let ping_body = ureq::get(&format!("{base}/connector/ping"))
            .call()
            .expect("GET /connector/ping")
            .body_mut()
            .read_to_string()
            .expect("ping body");
        let ping_json: Value = serde_json::from_str(&ping_body).expect("ping json");
        assert_eq!(ping_json["zinc"], true);
        assert_eq!(ping_json["gpui"], true);
        assert_eq!(ping_json["version"], "0.1.0");

        // 2. POST /mcp tools/list
        let mcp_payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list"
        });
        let mcp_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .send(mcp_payload.to_string())
            .expect("POST /mcp")
            .body_mut()
            .read_to_string()
            .expect("mcp body");
        let mcp_json: Value = serde_json::from_str(&mcp_body).expect("mcp json");
        let tools = mcp_json["result"]["tools"].as_array().expect("tools array");
        assert!(!tools.is_empty(), "MCP tools/list should expose built-in tools");

        // 3. POST /connector/saveItems + GET /api/items
        let save_payload = json!({
            "items": [{
                "itemType": "journalArticle",
                "title": "GPUI Native Reference Management",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
                "date": "2026",
                "DOI": "10.1000/zinc.gpui.1"
            }]
        });
        let save_body = ureq::post(&format!("{base}/connector/saveItems"))
            .header("Content-Type", "application/json")
            .send(save_payload.to_string())
            .expect("POST /connector/saveItems")
            .body_mut()
            .read_to_string()
            .expect("save body");
        let save_json: Value = serde_json::from_str(&save_body).expect("save json");
        assert_eq!(save_json["count"], 1);
        let saved_key = save_json["saved"][0].as_str().expect("saved key").to_owned();

        let items_body = ureq::get(&format!("{base}/api/items?q=GPUI&limit=10"))
            .call()
            .expect("GET /api/items")
            .body_mut()
            .read_to_string()
            .expect("items body");
        let items_json: Value = serde_json::from_str(&items_body).expect("items json");
        assert_eq!(items_json["total"], 1);

        // 4. POST /api/ui/reveal + drain_events
        let reveal_payload = json!({ "itemKey": saved_key, "openAttachment": "primary" });
        let _ = ureq::post(&format!("{base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .send(reveal_payload.to_string())
            .expect("POST /api/ui/reveal");

        let events = mgr.drain_events();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], ServiceEvent::ItemsSaved { .. }));
        assert!(matches!(
            &events[1],
            ServiceEvent::Reveal(RevealRequest { item_key, open_attachment })
                if item_key == &saved_key && open_attachment.as_deref() == Some("primary")
        ));

        // 5. POST /api/bbt/rpc (item.search)
        let bbt_payload = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "item.search",
            "params": ["GPUI"]
        });
        let bbt_body = ureq::post(&format!("{base}/api/bbt/rpc"))
            .header("Content-Type", "application/json")
            .send(bbt_payload.to_string())
            .expect("POST /api/bbt/rpc")
            .body_mut()
            .read_to_string()
            .expect("bbt body");
        let bbt_json: Value = serde_json::from_str(&bbt_body).expect("bbt json");
        assert_eq!(bbt_json["id"], 7);
        assert!(bbt_json["result"].is_array());

        mgr.stop_connector();
        assert!(!mgr.status().running);
    }

    #[test]
    fn duplicate_detection_and_bbt_export_work_on_memory_db() {
        let db = RusqliteBackend::open_library(":memory:").expect("open memory library");

        let make_article = |key: &str, title: &str, doi: &str| {
            let obj = json!({
                "itemType": "journalArticle",
                "title": title,
                "creators": [{ "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }],
                "date": "1952",
                "publicationTitle": "ACM National Meeting",
                "DOI": doi
            });
            create_item(
                &db,
                obj.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.to_owned()),
                    now_iso: Some("2026-01-01T00:00:00Z".to_owned()),
                },
            )
            .expect("create item")
        };

        make_article("DUP00001", "The Education of a Computer", "10.1145/609784.609818");
        make_article("DUP00002", "The Education of a Computer", "10.1145/609784.609818");

        let sets = detect_duplicate_sets(&db, None).expect("detect duplicates");
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].reason, "doi");
        assert_eq!(sets[0].keys.len(), 2);
        assert_eq!(sets[0].title, "The Education of a Computer");

        let bib = export_bibtex_bbt(
            &db,
            Some(&["DUP00001".to_owned()]),
            BbtExportFormat::BetterBibtex,
        )
        .expect("BBT BibTeX export");
        assert!(bib.contains("@article{"));
        let unbraced = bib.replace(['{', '}'], "");
        assert!(unbraced.contains("Education of a Computer"), "unexpected bib:\n{bib}");
        assert!(bib.contains("10.1145/609784.609818"));
    }

    #[test]
    fn fulltext_html_scraper_finds_citation_pdf_meta() {
        let html = r#"<!doctype html><html><head>
            <meta name="citation_title" content="Sample Paper">
            <meta name="citation_pdf_url" content="/articles/sample-2026.pdf">
        </head><body><a href="/articles/sample-2026.pdf">Download PDF</a></body></html>"#;
        let matched = extract_pdf_from_html(html, "https://journal.example.org/articles/sample");
        assert_eq!(
            matched.pdf_url.as_deref(),
            Some("https://journal.example.org/articles/sample-2026.pdf")
        );
        assert_eq!(matched.source, "citation_pdf_url");
    }

    #[test]
    fn connector_server_integrations_cors_and_cite_endpoints() {
        let mut mgr = ServicesManager::new();
        let port = mgr
            .start_connector(ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: true,
                db_path: None,
            })
            .expect("connector server should bind ephemeral port");
        assert!(port > 0);
        let base = mgr.connector_base_url().expect("base url");

        // 1. GET /api/integrations -> valid IntegrationsStatus JSON
        let integ_body = ureq::get(&format!("{base}/api/integrations"))
            .header("Origin", "https://localhost:44321")
            .call()
            .expect("GET /api/integrations")
            .body_mut()
            .read_to_string()
            .expect("integrations body");
        let integ: IntegrationsStatus =
            serde_json::from_str(&integ_body).expect("valid IntegrationsStatus JSON");
        assert!(!integ.chrome.extension_dir.is_empty());

        // 2. OPTIONS /api/cite/format -> CORS preflight headers
        let preflight = ureq::http::Request::builder()
            .method("OPTIONS")
            .uri(format!("{base}/api/cite/format"))
            .header("Origin", "https://localhost:44321")
            .header("Access-Control-Request-Method", "POST")
            .header(
                "Access-Control-Request-Headers",
                "Content-Type, X-Zotero-Connector-API-Version",
            )
            .header("Access-Control-Request-Private-Network", "true")
            .body(())
            .expect("build OPTIONS request");
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();
        let preflight_resp = agent.run(preflight).expect("OPTIONS /api/cite/format");
        assert_eq!(preflight_resp.status().as_u16(), 204);
        assert_eq!(
            preflight_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://localhost:44321")
        );
        let allow_methods = preflight_resp
            .headers()
            .get("access-control-allow-methods")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(allow_methods.contains("GET") && allow_methods.contains("POST") && allow_methods.contains("OPTIONS"));
        let allow_headers = preflight_resp
            .headers()
            .get("access-control-allow-headers")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(allow_headers.contains("Content-Type"));
        assert!(allow_headers.contains("X-Zotero-Connector-API-Version"));
        assert_eq!(
            preflight_resp
                .headers()
                .get("access-control-allow-private-network")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );

        // 3. GET /api/cite/styles -> 35+ CSL styles
        let styles_resp = ureq::get(&format!("{base}/api/cite/styles"))
            .header("Origin", "https://localhost:44321")
            .call()
            .expect("GET /api/cite/styles");
        assert_eq!(
            styles_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://localhost:44321")
        );
        let styles_body = styles_resp
            .into_body()
            .read_to_string()
            .expect("styles body");
        let styles_json: Vec<Value> = serde_json::from_str(&styles_body).expect("styles array");
        assert!(
            styles_json.len() >= 35,
            "expected at least 35 CSL styles, got {}",
            styles_json.len()
        );
        assert!(styles_json.iter().any(|s| s["id"] == "apa"));
        assert!(styles_json.iter().any(|s| s["id"] == "vancouver"));

        // 4. Save an item, search via /api/cite/search, and format via POST /api/cite/format
        let save_payload = json!({
            "items": [{
                "itemType": "journalArticle",
                "title": "Enhanced Recovery After Surgery in Liver Transplantation",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
                ],
                "publicationTitle": "New England Journal of Medicine",
                "volume": "382",
                "issue": "5",
                "pages": "123-130",
                "date": "2020-03-15",
                "DOI": "10.1000/xyz123"
            }]
        });
        let save_body = ureq::post(&format!("{base}/connector/saveItems"))
            .header("Content-Type", "application/json")
            .send(save_payload.to_string())
            .expect("POST /connector/saveItems")
            .body_mut()
            .read_to_string()
            .expect("save body");
        let save_json: Value = serde_json::from_str(&save_body).expect("save json");
        let saved_key = save_json["saved"][0].as_str().expect("saved key").to_owned();

        let search_body = ureq::get(&format!("{base}/api/cite/search?q=Liver"))
            .call()
            .expect("GET /api/cite/search")
            .body_mut()
            .read_to_string()
            .expect("search body");
        let search_json: Value = serde_json::from_str(&search_body).expect("search json");
        assert_eq!(search_json["total"], 1);
        assert_eq!(search_json["items"][0]["key"], saved_key);

        let format_payload = json!({
            "itemKeys": [saved_key],
            "style": "apa",
            "engine": "citeproc-js",
            "format": "text"
        });
        let format_body = ureq::post(&format!("{base}/api/cite/format"))
            .header("Content-Type", "application/json")
            .header("Origin", "https://localhost:44321")
            .send(format_payload.to_string())
            .expect("POST /api/cite/format")
            .body_mut()
            .read_to_string()
            .expect("format body");
        let format_json: Value = serde_json::from_str(&format_body).expect("format json");
        let citation = format_json["citation"].as_str().unwrap_or("");
        let bibliography = format_json["bibliography"].as_str().unwrap_or("");
        assert!(
            citation.contains("Smith") && citation.contains("2020"),
            "unexpected citation: {citation}"
        );
        assert!(
            bibliography.contains("Smith") && bibliography.contains("Liver"),
            "unexpected bibliography: {bibliography}"
        );

        mgr.stop_connector();
    }
}
