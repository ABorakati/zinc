//! In-process background services for Zinc's native GPUI app.
//!
//! Wires Zinc's core Rust crates (`zn-db`, `zn-search`, `zn-ops`, `zn-io`, `zn-bbt`, `zn-zport`,
//! `zn-sync`, `zn-connector`, `zn-mcp`, `zn-core`) into ergonomic services:
//! - Local HTTP server (`connector_server`): Zotero Browser Connector, Better BibTeX JSON-RPC,
//!   MCP (`/mcp`), library listing (`/api/items`), and UI reveal triggers (`/api/ui/reveal`).
//! - Zotero Web API v3 sync & direct `zotero.sqlite` importer (`sync_service`).
//! - Open-access PDF resolver & landing-page scraper (`fulltext_finder`).
//! - Duplicate detection & merging (`duplicates_service`).

#[cfg(not(target_arch = "wasm32"))]
mod api_routes;
#[cfg(not(target_arch = "wasm32"))]
mod cite_document_api;
#[cfg(not(target_arch = "wasm32"))]
pub mod cite_items;
pub mod cite_watch;
pub mod connector_server;
pub mod bbt_service;
pub mod db_watcher;
pub mod duplicates_service;
pub mod live_bib_service;
#[cfg(not(target_arch = "wasm32"))]
pub mod mcp_add;
#[cfg(not(target_arch = "wasm32"))]
pub mod mcp_ref_updates;
pub mod oauth_and_mendeley;
pub mod on_demand;
#[cfg(not(target_arch = "wasm32"))]
mod search_repair;
pub mod sync_service;
pub mod watched_folder;
pub mod word_processor_server;
// Tests of `zn-engine-ctl` that need the servers here.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod listen_sockets {
    mod drain_tests;
}
#[cfg(all(test, not(target_arch = "wasm32")))]
mod zotero_compat {
    mod server_tests;
}

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_bbt::export_bibtex::{BbtExportItem, BibOptions};
use zn_bbt::types::BbtExportFormat;
use zn_connector::connector::session::SessionManager;
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::files::storage::resolve_stored_path_with_base;
#[cfg(not(target_arch = "wasm32"))]
use zn_engine_ctl::engine_activity::EngineActivity;
#[cfg(not(target_arch = "wasm32"))]
use zn_engine_ctl::listen_sockets::ListenSockets;
use zn_engine_ctl::zotero_compat::{
    ZoteroCompatSettings, ZoteroPortState, classify_port_state, load_zotero_compat_settings,
};
use zn_engine_ctl::{
    DEFAULT_CONNECTOR_PORT, DEFAULT_WORD_PROCESSOR_PORT, PendingIntegrationDialog,
    configured_api_port,
};
use zn_http_fetch::{FullTextJobProgress, fulltext_sources};
#[cfg(not(target_arch = "wasm32"))]
use zn_http_fetch::{UreqHttpBackend, fulltext_finder};
use zn_zport::bbt_rpc::export_better_format;

pub use cite_watch::{
    CiteDocumentUpdate, CiteFolderConfig, CiteFolderStatus, CiteWatchConfig, CiteWatchStatus,
};
#[cfg(not(target_arch = "wasm32"))]
pub use cite_watch::{CiteWatchEngine, CiteWatchService};
pub use connector_server::{
    ClientPairingDecision, ConnectorEvent, ConnectorServerConfig, ConnectorServerHandle,
    ProgramOpenDecision, RevealRequest, UiSelectionSnapshot, UiSelectionState,
};
#[cfg(not(target_arch = "wasm32"))]
pub use db_watcher::DbSelfWriteState;
pub use db_watcher::{DEFAULT_POLL_INTERVAL, DbChangeWatcher, DbSelfWriteGuard};
pub use duplicates_service::{
    DuplicateSetSummary, detect_duplicate_sets, mark_set_not_duplicates, merge_duplicate_set,
};
#[cfg(not(target_arch = "wasm32"))]
pub use live_bib_service::open_standalone_bib;
pub use live_bib_service::{
    LiveBibSession, LiveBibSnapshotMeta, LiveBibSyncOutcome, attach_linked_bib, poll_live_bib_sync,
    save_live_bib_now,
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
#[cfg(not(target_arch = "wasm32"))]
pub use sync_service::{load_sync_conflicts_since, max_conflict_id, run_full_zotero_sync_with_progress};
#[cfg(not(target_arch = "wasm32"))]
pub use zn_sync::websync::client::SyncStep;
pub use watched_folder::{
    DEFAULT_IMPORTED_SUBFOLDER, DEFAULT_SETTLE_DURATION, DEFAULT_WATCH_POLL_INTERVAL,
    ProcessedFileRecord, ProcessedStatus, WatchedFileAction, WatchedFolderCandidate,
    WatchedFolderConfig, WatchedFolderIndex, WatchedFolderService, WatchedFoldersSettings,
    default_watched_extensions, is_ignored_filename, is_supported_watched_file,
};
pub use word_processor_server::{
    WordProcessorServerConfig, WordProcessorServerHandle,
};
#[cfg(not(target_arch = "wasm32"))]
pub use connector_server::PromptWake;

/// Resolve the effective linked-attachment base directory from Zinc's library config and
/// Zotero's preferences. Called lazily by MCP tools that need attachment paths.
#[cfg(not(target_arch = "wasm32"))]
pub fn mcp_effective_base_dir(db_path: Option<&str>, profiles_dir: Option<&str>) -> Option<String> {
    zn_db::files::storage::current_effective_base_dir(db_path, profiles_dir)
}

/// Folders where MCP `pdf_edit` may never create new files (only `in_place: true` may edit
/// an attachment's own file).
#[cfg(not(target_arch = "wasm32"))]
pub fn mcp_forbidden_output_dirs(db_path: Option<&str>, profiles_dir: Option<&str>) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(f) = zn_db::files::storage::db_file_of(db_path) {
        if let Some(parent) = std::path::Path::new(f).parent()
            && !parent.as_os_str().is_empty()
        {
            dirs.push(parent.to_string_lossy().into_owned());
        }
        if let Some(storage) = zn_db::files::storage::own_storage_dir(Some(f)) {
            dirs.push(storage);
        }
        if let Some(zdir) = zn_db::files::storage::configured_zotero_data_dir(f, None) {
            dirs.push(zdir);
        }
    } else if let Ok(v) = std::env::var("ZN_ZOTERO_DIR")
        && !v.is_empty()
    {
        dirs.push(v);
    }
    let z_found = zn_sync::zotero_db::names::find_zotero_data_dir(profiles_dir);
    if !z_found.is_empty() && !dirs.iter().any(|d| d == &z_found) {
        dirs.push(z_found);
    }
    dirs
}

/// Unified service events drained by the GPUI event loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServiceEvent {
    /// Items were saved into the library via the local Zotero Connector HTTP endpoint.
    ItemsSaved {
        keys: Vec<String>,
        titles: Vec<String>,
        raw_items: Vec<Value>,
    },
    /// The browser connector reported a library proxy on a successful save.
    ProxyDetected { scheme: String, host: String },
    /// The browser added to items it had saved: a PDF, a snapshot, tags or a collection.
    SavedItemsUpdated,
    /// An external client (Word, Obsidian, browser) asked GPUI to reveal/open an item.
    Reveal(RevealRequest),
    /// PDF attachments a local API add just stored; the card view renders their page-1 thumbnails.
    PdfThumbPrewarm { att_keys: Vec<String> },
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
            ConnectorEvent::ProxyDetected { scheme, host } => Self::ProxyDetected { scheme, host },
            ConnectorEvent::SavedItemsUpdated => Self::SavedItemsUpdated,
            ConnectorEvent::Reveal(req) => Self::Reveal(req),
            ConnectorEvent::PdfThumbPrewarm { att_keys } => Self::PdfThumbPrewarm { att_keys },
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
    pub api_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    pub pending_events: usize,
    #[serde(default)]
    pub zotero_port_state: ZoteroPortState,
    #[serde(default)]
    pub word_processor_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_processor_port: Option<u16>,
    #[serde(default)]
    pub word_processor_port_state: ZoteroPortState,
    #[serde(default)]
    pub compat_settings: ZoteroCompatSettings,
}

/// The longest an idle engine waits for a citation that began at the last moment. Longer than any
/// single step of one may take (15 minutes for a dialog).
#[cfg(not(target_arch = "wasm32"))]
const LAST_TRANSACTION_LIMIT: Duration = Duration::from_secs(20 * 60);

/// Top-level coordinator owning Zinc's optional background local HTTP servers
/// (`23119` connector + `23120` API), Zotero Word Processor TCP server (`23116`),
/// shared UI selection state, full-text batch worker state,
/// sync conflict queue, and external DB file watcher.
pub struct ServicesManager {
    connector: Option<ConnectorServerHandle>,
    api_server: Option<ConnectorServerHandle>,
    word_processor: Option<WordProcessorServerHandle>,
    compat_settings: ZoteroCompatSettings,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
    db_path: Option<String>,
    fulltext_progress: Arc<Mutex<FullTextJobProgress>>,
    sync_conflicts: Arc<Mutex<Vec<SyncConflict>>>,
    #[cfg(not(target_arch = "wasm32"))]
    db_self_write_state: DbSelfWriteState,
    db_watcher: Option<DbChangeWatcher>,
    watched_folder: Option<WatchedFolderService>,
    #[cfg(not(target_arch = "wasm32"))]
    cite_watch: Option<CiteWatchService>,
    #[cfg(not(target_arch = "wasm32"))]
    search_repair: Option<search_repair::SearchRepair>,
}

/// Where the text of notes from before Zinc changed them is kept: `zotero-next/note-originals` in
/// the user's local data folder.
#[cfg(not(target_arch = "wasm32"))]
fn note_originals_dir() -> PathBuf {
    let data = zn_base::util::platform_dirs::local_data_dir(&Default::default());
    PathBuf::from(data).join("zotero-next").join("note-originals")
}

impl Default for ServicesManager {
    fn default() -> Self {
        Self {
            connector: None,
            api_server: None,
            word_processor: None,
            compat_settings: ZoteroCompatSettings::default(),
            events: Arc::new(Mutex::new(Vec::new())),
            ui_selection: Arc::new(UiSelectionState::new()),
            sessions: Arc::new(SessionManager::new()),
            db_path: None,
            fulltext_progress: Arc::new(Mutex::new(FullTextJobProgress::default())),
            sync_conflicts: Arc::new(Mutex::new(Vec::new())),
            #[cfg(not(target_arch = "wasm32"))]
            db_self_write_state: DbSelfWriteState::new(),
            db_watcher: None,
            watched_folder: None,
            #[cfg(not(target_arch = "wasm32"))]
            cite_watch: None,
            #[cfg(not(target_arch = "wasm32"))]
            search_repair: None,
        }
    }
}

/// Snapshot of shared server handles needed to attempt reclaiming the preferred API port off the
/// UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub struct ApiRebindRequest {
    preferred_api: u16,
    db_path: Option<String>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ApiRebindRequest {
    /// Blocking TCP bind + server startup on the preferred API port; call off the UI thread.
    pub fn try_bind(self) -> Option<ConnectorServerHandle> {
        ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: self.preferred_api,
                fallback_ephemeral: false,
                retry_preferred: false,
                db_path: self.db_path,
            },
            self.events,
            self.ui_selection,
            self.sessions,
        )
        .ok()
    }
}

impl ServicesManager {
    /// Create an idle `ServicesManager` (call [`Self::start_connector`] or [`Self::start_default`]
    /// to launch the local HTTP servers).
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
        let handle = ConnectorServerHandle::start_with_shared(
            cfg,
            Arc::clone(&self.events),
            Arc::clone(&self.ui_selection),
            Arc::clone(&self.sessions),
        )?;
        let port = handle.port();
        self.connector = Some(handle);
        Ok(port)
    }

    /// Start both loopback listeners (`connector_port` + `api_port`, auto-falling back to ephemeral
    /// ports if busy) sharing the exact same SQLite path, event queue, and live `UiSelectionState`.
    pub fn start_dual(
        &mut self,
        connector_port: u16,
        api_port: u16,
        db_path: Option<String>,
    ) -> Result<(u16, u16)> {
        let bound_connector = self.start_connector(ConnectorServerConfig {
            port: connector_port,
            fallback_ephemeral: true,
            retry_preferred: connector_port != 0,
            db_path: db_path.clone(),
        })?;
        let api_handle = ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: api_port,
                fallback_ephemeral: true,
                retry_preferred: false,
                db_path,
            },
            Arc::clone(&self.events),
            Arc::clone(&self.ui_selection),
            Arc::clone(&self.sessions),
        )?;
        let bound_api = api_handle.port();
        self.api_server = Some(api_handle);
        Ok((bound_connector, bound_api))
    }

    /// Key with which AI Chat uses the tools of the local server, see [`UiSelectionState::chat_key`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn chat_key(&self) -> String {
        self.ui_selection.chat_key()
    }

    /// Start the local HTTP & Word Processor servers honouring persisted [`ZoteroCompatSettings`].
    pub fn start_with_compat(
        &mut self,
        db_path: Option<String>,
        settings: ZoteroCompatSettings,
    ) -> Result<u16> {
        self.stop_connector();
        self.compat_settings = settings.clone();
        self.db_path = db_path.clone();
        self.ui_selection
            .set_zotero_local_api_enabled(settings.zotero_local_api_enabled);

        if let Some(ref p) = db_path {
            let trimmed = p.trim();
            if !trimmed.is_empty() && trimmed != ":memory:" {
                self.start_db_watcher(PathBuf::from(trimmed));
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.search_repair = Some(search_repair::SearchRepair::start(
                        trimmed,
                        self.db_self_write_state.clone(),
                    ));
                }
            }
        }

        let preferred_api = configured_api_port();
        let api_handle = ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: preferred_api,
                fallback_ephemeral: true,
                retry_preferred: false,
                db_path: db_path.clone(),
            },
            Arc::clone(&self.events),
            Arc::clone(&self.ui_selection),
            Arc::clone(&self.sessions),
        )?;
        let bound_api = api_handle.port();
        self.api_server = Some(api_handle);

        let bound_connector = if settings.zotero_port_enabled {
            match ConnectorServerHandle::start_with_shared(
                ConnectorServerConfig {
                    port: DEFAULT_CONNECTOR_PORT,
                    fallback_ephemeral: true,
                    retry_preferred: true,
                    db_path: db_path.clone(),
                },
                Arc::clone(&self.events),
                Arc::clone(&self.ui_selection),
                Arc::clone(&self.sessions),
            ) {
                Ok(handle) => {
                    let p = handle.port();
                    self.connector = Some(handle);
                    p
                }
                Err(e) => {
                    log::warn!("zn-services: failed to start Zotero port 23119 listener: {e}");
                    bound_api
                }
            }
        } else {
            bound_api
        };

        if settings.word_processor_port_enabled {
            match WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: DEFAULT_WORD_PROCESSOR_PORT,
                    fallback_ephemeral: true,
                    retry_preferred: true,
                    db_path,
                },
                Arc::clone(&self.ui_selection),
            ) {
                Ok(handle) => {
                    self.word_processor = Some(handle);
                }
                Err(e) => {
                    log::warn!(
                        "zn-services: failed to start Word Processor port 23116 listener: {e}"
                    );
                }
            }
        }

        Ok(bound_connector)
    }

    /// Start the local HTTP & Word Processor servers using the persisted Zotero compatibility settings.
    pub fn start_default(&mut self, db_path: Option<String>) -> Result<u16> {
        let settings = load_zotero_compat_settings();
        self.start_with_compat(db_path, settings)
    }

    /// Apply updated [`ZoteroCompatSettings`] live without restarting the Zinc API server.
    pub fn apply_zotero_compat_settings(&mut self, settings: ZoteroCompatSettings) {
        self.compat_settings = settings.clone();
        self.ui_selection
            .set_zotero_local_api_enabled(settings.zotero_local_api_enabled);

        // Toggle port 23119 connector listener live.
        if settings.zotero_port_enabled {
            if self.connector.is_none() {
                match ConnectorServerHandle::start_with_shared(
                    ConnectorServerConfig {
                        port: DEFAULT_CONNECTOR_PORT,
                        fallback_ephemeral: true,
                        retry_preferred: true,
                        db_path: self.db_path.clone(),
                    },
                    Arc::clone(&self.events),
                    Arc::clone(&self.ui_selection),
                    Arc::clone(&self.sessions),
                ) {
                    Ok(handle) => self.connector = Some(handle),
                    Err(e) => log::warn!("zn-services: failed to start port 23119 listener: {e}"),
                }
            }
        } else if let Some(mut handle) = self.connector.take() {
            handle.stop();
        }

        // Toggle port 23116 word processor listener live.
        if settings.word_processor_port_enabled {
            if self.word_processor.is_none() {
                match WordProcessorServerHandle::start_with_shared(
                    WordProcessorServerConfig {
                        port: DEFAULT_WORD_PROCESSOR_PORT,
                        fallback_ephemeral: true,
                        retry_preferred: true,
                        db_path: self.db_path.clone(),
                    },
                    Arc::clone(&self.ui_selection),
                ) {
                    Ok(handle) => self.word_processor = Some(handle),
                    Err(e) => log::warn!("zn-services: failed to start port 23116 listener: {e}"),
                }
            }
        } else if let Some(mut handle) = self.word_processor.take() {
            handle.stop();
        }
    }

    /// Current persisted/active Zotero compatibility settings.
    pub fn compat_settings(&self) -> &ZoteroCompatSettings {
        &self.compat_settings
    }

    /// Mark whether this server instance is running as the headless `--serve` daemon.
    pub fn set_is_daemon(&self, is_daemon: bool) {
        self.ui_selection.set_is_daemon(is_daemon);
    }

    /// True once a newly launched desktop Zinc instance asked this headless daemon to hand off ports.
    pub fn handoff_requested(&self) -> bool {
        self.ui_selection.handoff_requested()
    }

    /// Consume a pending CLI / IPC request to open the Universal floating citation picker.
    pub fn take_open_cite_picker_requested(&self) -> bool {
        self.ui_selection.take_open_cite_picker_requested()
    }

    /// Consume a request from a second Zinc launch to bring this window to the front.
    pub fn take_show_window_requested(&self) -> bool {
        self.ui_selection.take_show_window_requested()
    }

    /// Consume the `zinc://` links that later starts of Zinc handed over.
    pub fn take_links_to_open(&self) -> Vec<String> {
        self.ui_selection.take_links_to_open()
    }

    /// Returns `true` when an interactive word-processor integration transaction is currently in
    /// progress (or has a pending dialog / parked response command), without advancing
    /// `last_poll_ms` as if a UI had polled.
    pub fn has_active_integration_transaction(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let slot = api_routes::integration::slot_for(&self.ui_selection);
            let now = api_routes::integration::now_ms();
            let mut shared = slot.lock().unwrap_or_else(|e| e.into_inner());
            shared.state.tick_timeouts(now);
            shared.state.in_progress()
                || shared.state.pending_dialog.is_some()
                || shared.parked.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// If `api_server` is running on an ephemeral fallback port (`port != configured_api_port()`),
    /// try to bind `configured_api_port()` and swap out the fallback listener once the preferred
    /// port becomes free (e.g., after a `--serve` daemon finishes its active transaction and exits).
    pub fn rebind_api_port_if_needed(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.rebind_api_port_to(configured_api_port());
        }
    }

    /// Prepares a background rebind request when `api_server` is running on a fallback port so
    /// TCP bind + listener setup can execute off the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prepare_api_port_rebind(&self) -> Option<ApiRebindRequest> {
        let preferred_api = configured_api_port();
        if preferred_api == 0 {
            return None;
        }
        let needs_rebind = self
            .api_server
            .as_ref()
            .is_some_and(|handle| handle.is_running() && handle.port() != preferred_api);
        if !needs_rebind {
            return None;
        }
        Some(ApiRebindRequest {
            preferred_api,
            db_path: self.db_path.clone(),
            events: Arc::clone(&self.events),
            ui_selection: Arc::clone(&self.ui_selection),
            sessions: Arc::clone(&self.sessions),
        })
    }

    /// Installs an API server handle bound off the UI thread and returns the replaced fallback
    /// handle so the caller can stop it off the UI thread as well.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn install_rebound_api_server(
        &mut self,
        new_handle: ConnectorServerHandle,
    ) -> Option<ConnectorServerHandle> {
        let preferred_api = configured_api_port();
        let still_needs_rebind = self
            .api_server
            .as_ref()
            .is_some_and(|handle| handle.is_running() && handle.port() != preferred_api);
        if !still_needs_rebind {
            return Some(new_handle);
        }
        log::info!(
            "zn-services: reclaimed preferred API port {}",
            new_handle.port()
        );
        self.api_server.replace(new_handle)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn rebind_api_port_to(&mut self, preferred_api: u16) {
        if preferred_api == 0 {
            return;
        }
        let needs_rebind = self
            .api_server
            .as_ref()
            .is_some_and(|handle| handle.is_running() && handle.port() != preferred_api);
        if !needs_rebind {
            return;
        }
        if let Ok(new_handle) = ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: preferred_api,
                fallback_ephemeral: false,
                retry_preferred: false,
                db_path: self.db_path.clone(),
            },
            Arc::clone(&self.events),
            Arc::clone(&self.ui_selection),
            Arc::clone(&self.sessions),
        ) {
            log::info!(
                "zn-services: reclaimed preferred API port {}",
                new_handle.port()
            );
            if let Some(mut old_handle) = self.api_server.replace(new_handle) {
                old_handle.stop();
            }
        }
    }

    /// Opens a window for a word processor's dialog when none is showing (headless engine only).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_on_dialog_wake(&self, wake: api_routes::integration::DialogWake) {
        api_routes::integration::set_dialog_wake(&self.ui_selection, wake);
    }

    /// The keys with which other programs change the library over Zotero's local API.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn local_api_keys(&self) -> &zn_engine_ctl::local_api_keys::LocalApiKeys {
        self.ui_selection.local_api_keys()
    }

    /// Opens a window for a question only the person may answer: a program asking for access, or
    /// for opening a file that can run code (headless engine only).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_on_prompt_wake(&self, wake: PromptWake) -> Result<()> {
        self.ui_selection.open_prompt_windows_with(wake)
    }

    /// Bound local Word Processor TCP port (`23116`), if running.
    pub fn word_processor_port(&self) -> Option<u16> {
        self.word_processor
            .as_ref()
            .map(WordProcessorServerHandle::port)
    }

    /// Poll for a pending interactive word-processor dialog (Citation Picker / Document Preferences)
    /// directly in-process, marking the UI as alive for the integration state machine.
    pub fn poll_pending_integration_dialog(&self) -> Option<PendingIntegrationDialog> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let slot = api_routes::integration::slot_for(&self.ui_selection);
            let now = api_routes::integration::now_ms();
            let mut shared = slot.lock().unwrap_or_else(|e| e.into_inner());
            let _ = shared.state.poll_dialogs(now);
            let d = shared.state.pending_dialog.as_ref()?;
            let kind = match d.kind {
                zn_zport::integration::DialogKind::Citation => "citation",
                zn_zport::integration::DialogKind::DocPrefs => "prefs",
                zn_zport::integration::DialogKind::Bibliography => "bibliography",
            };
            Some(PendingIntegrationDialog {
                id: d.id.clone(),
                secret: d.secret.clone(),
                kind: kind.to_owned(),
                payload: d.payload.clone(),
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Answer (or cancel with `None`) a pending interactive word-processor dialog directly in-process.
    pub fn answer_integration_dialog(
        &self,
        id: &str,
        secret: &str,
        result: Option<Value>,
    ) -> std::result::Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let db = match self.db_path.as_deref() {
                Some(p) if !p.trim().is_empty() && p != ":memory:" => {
                    zn_db::db::rusqlite_backend::RusqliteBackend::open_library(p)
                        .map_err(|e| e.to_string())?
                }
                _ => zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:")
                    .map_err(|e| e.to_string())?,
            };
            let http = UreqHttpBackend::web();
            let ctx = api_routes::RouteCtx {
                db: &db,
                db_path: self.db_path.as_deref(),
                ui_selection: &self.ui_selection,
                http: &http,
            };
            let fmt = api_routes::integration::AppFormatter::for_request(&ctx);
            let slot = api_routes::integration::slot_for(&self.ui_selection);
            let now = api_routes::integration::now_ms();
            let mut shared = slot.lock().unwrap_or_else(|e| e.into_inner());
            match shared
                .state
                .answer_dialog(&db, &fmt, id, secret, result, now)
            {
                Ok(next) => {
                    if let Some(cmd) = next {
                        shared.parked = Some(cmd);
                    }
                    slot.notify_all();
                    Ok(())
                }
                Err((_code, body)) => Err(body
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed to answer integration dialog")
                    .to_owned()),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (id, secret, result);
            Err("integration dialogs are not supported on wasm32".to_owned())
        }
    }

    /// Stop all local HTTP and Word Processor servers if running.
    pub fn stop_connector(&mut self) {
        if let Some(mut handle) = self.word_processor.take() {
            handle.stop();
        }
        if let Some(mut handle) = self.api_server.take() {
            handle.stop();
        }
        if let Some(mut handle) = self.connector.take() {
            handle.stop();
        }
    }

    /// What the engine is doing: hold it to keep an on-demand engine from stopping.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn activity(&self) -> &Arc<EngineActivity> {
        self.ui_selection.activity()
    }

    /// Stops every server for good: gives up the ports at once, then finishes the requests that
    /// were already accepted.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn close_ports(&mut self) {
        // Its window could not send an answer any more.
        self.ui_selection.cancel_prompt();
        let word_processor = self.word_processor.take();
        if let Some(handle) = &word_processor {
            handle.begin_drain();
        }
        // The API port last: whoever takes over waits for that one to close.
        let servers = [self.connector.take(), self.api_server.take()];
        for handle in servers.iter().flatten() {
            handle.begin_drain(false);
        }
        if let Some(mut handle) = word_processor {
            // Whoever stops the engine has waited for an open transaction before.
            drop(handle.finish_drain(Duration::from_secs(30)));
        }
        for mut handle in servers.into_iter().flatten() {
            handle.finish_drain();
        }
    }

    /// Stops every server but keeps the ports: requests already accepted are finished, later
    /// clients wait in the returned sockets' queues. Offer those to start serving again, or let
    /// them go when systemd or launchd holds the same sockets and starts the next engine.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn park_ports(&mut self) -> ListenSockets {
        let mut sockets = ListenSockets::default();
        // The word-processor port first: a transaction that began just now needs the HTTP ports
        // for its dialog, so they stay open until it ends.
        if let Some(socket) = self
            .word_processor
            .take()
            .and_then(|mut handle| handle.finish_drain(LAST_TRANSACTION_LIMIT))
        {
            sockets.push(socket);
        }
        let servers = [self.api_server.take(), self.connector.take()];
        for socket in servers
            .iter()
            .flatten()
            .filter_map(|server| server.begin_drain(true))
        {
            sockets.push(socket);
        }
        for mut handle in servers.into_iter().flatten() {
            handle.finish_drain();
        }
        sockets
    }

    /// Update the live UI selection snapshot served by `GET /api/ui/selection` and used by
    /// `/connector/getSelectedCollection` / `/connector/saveItems`.
    pub fn set_ui_selection(
        &self,
        kind: &str,
        key: Option<&str>,
        collection_key: Option<&str>,
        library_id: i64,
    ) {
        self.ui_selection
            .set_from_ui(kind, key, collection_key, library_id);
    }

    /// Snapshot of the current shared UI selection state.
    pub fn ui_selection_snapshot(&self) -> UiSelectionSnapshot {
        self.ui_selection.snapshot()
    }

    /// Start watching an on-disk SQLite library file (and its `-wal` companion) for external edits.
    pub fn start_db_watcher(&mut self, db_path: impl Into<PathBuf>) {
        self.stop_db_watcher();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.db_watcher = Some(DbChangeWatcher::start_with_state(
                db_path.into(),
                DEFAULT_POLL_INTERVAL,
                &self.db_self_write_state,
                Arc::clone(self.activity()),
            ));
            self.ui_selection
                .set_self_writes(self.db_self_write_state.clone());
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.db_watcher = Some(DbChangeWatcher::start(db_path.into()));
        }
    }

    /// Stop the external SQLite database file watcher if running.
    pub fn stop_db_watcher(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.db_self_write_state.bind_watcher(None);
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

    /// Whether another program had a part in the change that [`Self::external_db_changed`] reported, and not only plugins and assistants.
    pub fn db_changed_outside(&self) -> bool {
        self.db_watcher.as_ref().is_some_and(DbChangeWatcher::changed_outside)
    }

    /// Whether a change of the library file waits for [`Self::external_db_changed`]. Work that can wait does so, because
    /// its [`Self::begin_db_self_write`] would hide the change.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn db_change_waits(&self) -> bool {
        self.db_watcher.as_ref().is_some_and(DbChangeWatcher::change_waits)
    }

    /// Records Zinc's own SQLite write so the file watcher does not emit a false external-change alert.
    pub fn acknowledge_db_self_write(&self) {
        if let Some(ref watcher) = self.db_watcher {
            watcher.acknowledge_self_write();
        }
    }

    /// Acquires a thread-safe RAII self-write lease suppressing external DB reload alerts while an
    /// in-process background writer touches SQLite. Dropping the last active guard refreshes the
    /// watcher's baseline stamp.
    pub fn begin_db_self_write(&self) -> DbSelfWriteGuard {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.db_self_write_state.begin()
        }
        #[cfg(target_arch = "wasm32")]
        {
            DbSelfWriteGuard::noop()
        }
    }

    /// Alias for [`Self::begin_db_self_write`].
    pub fn db_self_write_guard(&self) -> DbSelfWriteGuard {
        self.begin_db_self_write()
    }

    /// Returns a shareable handle to this manager's DB self-write lease state so a background
    /// bootstrap `ServicesManager` inherits active leases across fast-boot handoff.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn share_db_self_write_state(&self) -> DbSelfWriteState {
        self.db_self_write_state.clone()
    }

    /// Attaches an existing DB self-write lease state (call before starting `db_watcher`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn attach_db_self_write_state(&mut self, state: DbSelfWriteState) {
        self.db_self_write_state = state;
        self.ui_selection
            .set_self_writes(self.db_self_write_state.clone());
        if let Some(ref watcher) = self.db_watcher {
            self.db_self_write_state
                .bind_watcher(Some(watcher.shared_handle()));
        }
    }

    /// Configure (start, reconfigure, or stop) the watched-folder background monitor live.
    pub fn configure_watched_folders(
        &mut self,
        settings: WatchedFoldersSettings,
        index_path: Option<PathBuf>,
    ) {
        if let Some(ref mut watcher) = self.watched_folder {
            watcher.reconfigure(settings);
        } else if settings.has_active_folders() {
            #[cfg(not(target_arch = "wasm32"))]
            let watcher = WatchedFolderService::start_telling(
                settings,
                index_path,
                Arc::clone(self.activity()),
            );
            #[cfg(target_arch = "wasm32")]
            let watcher = WatchedFolderService::start(settings, index_path);
            self.watched_folder = Some(watcher);
        }
    }

    /// Trigger an immediate scan of all enabled watched folders (`None`) or a specific folder ID.
    pub fn trigger_watched_folder_scan(
        &mut self,
        settings: WatchedFoldersSettings,
        index_path: Option<PathBuf>,
        folder_id: Option<String>,
    ) {
        if let Some(ref mut watcher) = self.watched_folder {
            watcher.reconfigure(settings);
            watcher.trigger_scan_now(folder_id);
        } else if !settings.folders.is_empty() {
            #[cfg(not(target_arch = "wasm32"))]
            let mut watcher = WatchedFolderService::start_telling(
                settings,
                index_path,
                Arc::clone(self.activity()),
            );
            #[cfg(target_arch = "wasm32")]
            let mut watcher = WatchedFolderService::start(settings, index_path);
            watcher.trigger_scan_now(folder_id);
            self.watched_folder = Some(watcher);
        }
    }

    /// Stop the watched-folder background monitor if running.
    pub fn stop_watched_folders(&mut self) {
        if let Some(mut watcher) = self.watched_folder.take() {
            watcher.stop();
        }
    }

    /// Keep the citations of the documents and note folders in `config` current, in the library
    /// this manager serves. Nothing runs while `config` has nothing to watch.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn configure_cite_watch(&mut self, config: CiteWatchConfig) {
        let library = self
            .db_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty() && *path != ":memory:");
        let lock_path = zn_engine_ctl::zotero_compat::settings_file_path().with_file_name("cite-watch.lock");
        let Some(library) = library.filter(|_| config.is_active()) else {
            self.cite_watch = None;
            if library.is_some() {
                cite_watch::tidy_originals(note_originals_dir(), lock_path);
            }
            return;
        };
        if let Some(watch) = &self.cite_watch {
            watch.configure(config);
            return;
        }
        match CiteWatchService::start(
            PathBuf::from(library),
            Arc::clone(self.ui_selection.cite_runtime()),
            lock_path,
            note_originals_dir(),
            config,
        ) {
            Ok(watch) => {
                watch.tell(Arc::clone(self.activity()));
                self.cite_watch = Some(watch);
            }
            Err(err) => log::warn!("zn-services: cannot watch documents: {err}"),
        }
    }

    /// Stop watching documents and note folders, and let another Zinc take over.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn stop_cite_watch(&mut self) {
        self.cite_watch = None;
    }

    /// The document watcher, while something is watched.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cite_watch(&self) -> Option<&CiteWatchService> {
        self.cite_watch.as_ref()
    }

    /// Whether documents or note folders are being watched, so this process is not idle.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn is_watching_documents(&self) -> bool {
        self.cite_watch.is_some()
    }

    /// Returns `true` when the watched-folder background monitor is currently running.
    pub fn watched_folders_running(&self) -> bool {
        self.watched_folder
            .as_ref()
            .is_some_and(WatchedFolderService::is_running)
    }

    /// Drain settled, validated watched-folder files waiting for import.
    pub fn drain_watched_folder_candidates(&self) -> Vec<WatchedFolderCandidate> {
        self.watched_folder
            .as_ref()
            .map(WatchedFolderService::drain_candidates)
            .unwrap_or_default()
    }

    /// Record a watched-folder candidate as processed (`Imported` or `Duplicate`) in the index.
    pub fn mark_watched_file_processed(
        &self,
        candidate: &WatchedFolderCandidate,
        status: ProcessedStatus,
    ) {
        if let Some(ref watcher) = self.watched_folder {
            watcher.mark_processed(candidate, status);
        }
    }

    /// Release an in-flight watched-folder file after an import error so it can be retried.
    pub fn mark_watched_file_failed(&self, path: &std::path::Path) {
        if let Some(ref watcher) = self.watched_folder {
            watcher.mark_failed(path);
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
        self.start_fulltext_batch_configured(items, fulltext_sources::FullTextSettings::default());
    }

    pub fn start_fulltext_batch_configured(
        &self,
        items: Vec<(String, String, Option<String>, Option<String>)>,
        settings: fulltext_sources::FullTextSettings,
    ) {
        let total = items.len();
        #[cfg(not(target_arch = "wasm32"))]
        {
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
                    let http = fulltext_sources::PublicFullTextHttp::new();
                    let _ = fulltext_finder::run_fulltext_batch(items, &progress, |doi, title, url| {
                        Ok(fulltext_finder::download_open_access_pdf_with(&http, &settings, doi, title, url).0)
                    });
                });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (items, settings);
            if let Ok(mut guard) = self.fulltext_progress.lock() {
                *guard = FullTextJobProgress {
                    active: false,
                    total,
                    completed: total,
                    found: 0,
                    failed: total,
                    current_title: String::new(),
                };
            }
        }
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

    /// Runs a full two-way Zotero sync cycle against an open [`SqlBackend`] with a custom
    /// [`zn_base::traits::HttpBackend`], pushing any detected conflicts into
    /// [`Self::sync_conflicts`].
    pub fn sync_zotero_with_http(
        &self,
        db: &dyn SqlBackend,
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
        db: Option<&dyn SqlBackend>,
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
                message: format!(
                    "Resolved conflict for '{}' ({resolution:?})",
                    conflict.title
                ),
            })
        }
    }

    /// Bound local connector HTTP port (`23119`), if running.
    pub fn connector_port(&self) -> Option<u16> {
        self.connector.as_ref().map(ConnectorServerHandle::port)
    }

    /// Bound local API HTTP port (`23120` / `ZN_PORT`), if running.
    pub fn api_port(&self) -> Option<u16> {
        self.api_server.as_ref().map(ConnectorServerHandle::port)
    }

    /// Bound local connector HTTP base URL (e.g. `http://127.0.0.1:23119`), if running.
    pub fn connector_base_url(&self) -> Option<String> {
        self.connector.as_ref().map(ConnectorServerHandle::base_url)
    }

    /// Bound local API HTTP base URL (e.g. `http://127.0.0.1:23120`), if running.
    pub fn api_base_url(&self) -> Option<String> {
        self.api_server
            .as_ref()
            .map(ConnectorServerHandle::base_url)
    }

    /// Drain all queued service events for the GPUI window to process (shared across both ports).
    pub fn drain_events(&self) -> Vec<ServiceEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
            .into_iter()
            .map(ServiceEvent::from)
            .collect()
    }

    /// Current status snapshot for the UI.
    pub fn status(&self) -> ServicesStatus {
        let pending_events = self.events.lock().map(|q| q.len()).unwrap_or(0);
        let api_port = self.api_port();
        let connector_running = self
            .connector
            .as_ref()
            .is_some_and(ConnectorServerHandle::is_running);
        let api_running = self
            .api_server
            .as_ref()
            .is_some_and(ConnectorServerHandle::is_running);
        let connector_port = self.connector.as_ref().map(ConnectorServerHandle::port);
        let zotero_port_state = classify_port_state(
            self.compat_settings.zotero_port_enabled,
            connector_running,
            DEFAULT_CONNECTOR_PORT,
            connector_port,
        );
        let word_processor_running = self
            .word_processor
            .as_ref()
            .is_some_and(WordProcessorServerHandle::is_running);
        let word_processor_port = self
            .word_processor
            .as_ref()
            .map(WordProcessorServerHandle::port);
        let word_processor_port_state = classify_port_state(
            self.compat_settings.word_processor_port_enabled,
            word_processor_running,
            DEFAULT_WORD_PROCESSOR_PORT,
            word_processor_port,
        );

        match &self.connector {
            Some(handle) => ServicesStatus {
                running: connector_running || api_running,
                port: Some(handle.port()),
                api_port,
                base_url: Some(handle.base_url()),
                db_path: handle
                    .db_path()
                    .map(str::to_owned)
                    .or_else(|| self.db_path.clone()),
                pending_events,
                zotero_port_state,
                word_processor_running,
                word_processor_port,
                word_processor_port_state,
                compat_settings: self.compat_settings.clone(),
            },
            None => ServicesStatus {
                running: api_running,
                port: api_port,
                api_port,
                base_url: self.api_base_url(),
                db_path: self.db_path.clone(),
                pending_events,
                zotero_port_state,
                word_processor_running,
                word_processor_port,
                word_processor_port_state,
                compat_settings: self.compat_settings.clone(),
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
            files_by_item
                .entry(pk.to_owned())
                .or_default()
                .push(resolved);
        }
    }

    let mut export_items = Vec::with_capacity(keys.len());
    for key in keys {
        let rows = db
            .query_rows(
                "SELECT data FROM items WHERE key = ?",
                &[SqlValue::Text(key.clone())],
            )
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_engine_ctl::DEFAULT_API_PORT;
    use zn_engine_ctl::integrations::IntegrationsStatus;
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    /// Both local servers format citations with the one engine the app hands over, instead of
    /// each building its own (and its own citeproc worker).
    #[test]
    fn both_servers_share_the_apps_citation_engine() {
        let app_runtime = Arc::new(zn_cite_runtime::CiteRuntime::new());
        let mut mgr = ServicesManager::new();
        assert!(mgr.set_cite_runtime(Arc::clone(&app_runtime)));
        mgr.start_dual(0, 0, None).expect("start both servers");
        let payload = json!({
            "style": "apa",
            "engine": "hayagriva",
            "items": [{
                "id": "ITEM1", "key": "ITEM1", "type": "article-journal",
                "title": "Liver regeneration", "author": [{"family": "Smith", "given": "Ann"}],
                "issued": {"date-parts": [[2020]]}
            }]
        });
        for base in [mgr.connector_base_url(), mgr.api_base_url()] {
            let base = base.expect("server base url");
            let auth = format!("Bearer {}", mgr.access_token());
            let body = ureq::post(&format!("{base}/api/cite/format"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(payload.to_string())
                .expect("POST /api/cite/format")
                .body_mut()
                .read_to_string()
                .expect("format body");
            let v: Value = serde_json::from_str(&body).expect("format json");
            assert!(
                v["citation"].as_str().unwrap_or("").contains("Smith"),
                "{body}"
            );
        }
        assert!(Arc::ptr_eq(mgr.ui_selection.cite_runtime(), &app_runtime));
        assert!(!mgr.set_cite_runtime(Arc::new(zn_cite_runtime::CiteRuntime::new())));
        assert!(Arc::ptr_eq(mgr.ui_selection.cite_runtime(), &app_runtime));
        mgr.stop_connector();
    }

    #[test]
    fn connector_server_ping_mcp_save_reveal_and_bbt() {
        let mut mgr = ServicesManager::new();
        let port = mgr
            .start_connector(ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: true,
                retry_preferred: false,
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

        // 2. POST /mcp tools/list (requires access token)
        let auth = format!("Bearer {}", mgr.access_token());
        let mcp_payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list"
        });
        let mcp_unauth = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .send(mcp_payload.to_string())
            .expect("unauthenticated POST /mcp");
        assert_eq!(mcp_unauth.status().as_u16(), 401);

        let mcp_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(mcp_payload.to_string())
            .expect("POST /mcp")
            .body_mut()
            .read_to_string()
            .expect("mcp body");
        let mcp_json: Value = serde_json::from_str(&mcp_body).expect("mcp json");
        let tools = mcp_json["result"]["tools"].as_array().expect("tools array");
        assert!(
            !tools.is_empty(),
            "MCP tools/list should expose built-in tools"
        );

        // 3. POST /connector/saveItems + GET /api/items
        let save_payload = json!({
            "uri": "https://www-nature-com.ezproxy.example.edu/articles/zinc",
            "proxy": { "scheme": "%h.ezproxy.example.edu/%p" },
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
        let saved_key = save_json["saved"][0]
            .as_str()
            .expect("saved key")
            .to_owned();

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
            .header("Authorization", &auth)
            .send(reveal_payload.to_string())
            .expect("POST /api/ui/reveal");

        let events = mgr.drain_events();
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], ServiceEvent::ItemsSaved { .. }));
        assert!(matches!(
            &events[1],
            ServiceEvent::ProxyDetected { scheme, host }
                if scheme == "%h.ezproxy.example.edu/%p" && host == "www.nature.com"
        ));
        assert!(matches!(
            &events[2],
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
            .header("Authorization", &auth)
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

        make_article(
            "DUP00001",
            "The Education of a Computer",
            "10.1145/609784.609818",
        );
        make_article(
            "DUP00002",
            "The Education of a Computer",
            "10.1145/609784.609818",
        );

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
        assert!(
            unbraced.contains("Education of a Computer"),
            "unexpected bib:\n{bib}"
        );
        assert!(bib.contains("10.1145/609784.609818"));
    }

    #[test]
    fn connector_server_integrations_cors_and_cite_endpoints() {
        let mut mgr = ServicesManager::new();
        let port = mgr
            .start_connector(ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: true,
                retry_preferred: false,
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
            .header("Access-Control-Request-Headers", "Content-Type")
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
        assert!(allow_methods.contains("GET") && allow_methods.contains("POST"));
        assert!(!allow_methods.contains("DELETE"));
        let allow_headers = preflight_resp
            .headers()
            .get("access-control-allow-headers")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(allow_headers.contains("Content-Type"));
        assert!(allow_headers.contains("Authorization"));
        assert!(!allow_headers.contains("X-Zotero-Connector-API-Version"));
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
        let saved_key = save_json["saved"][0]
            .as_str()
            .expect("saved key")
            .to_owned();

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
        let auth = format!("Bearer {}", mgr.access_token());
        let format_body = ureq::post(&format!("{base}/api/cite/format"))
            .header("Content-Type", "application/json")
            .header("Origin", "https://localhost:44321")
            .header("Authorization", &auth)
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

    #[test]
    fn dual_port_shared_state_selection_reveal_and_word_officejs_endpoints() {
        assert_eq!(DEFAULT_CONNECTOR_PORT, 23119);
        assert_eq!(DEFAULT_API_PORT, 23120);

        let tmp_dir =
            std::env::temp_dir().join(format!("zn-services-dual-port-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
        let db_file = tmp_dir.join("library.sqlite");
        let db_path_str = db_file.to_string_lossy().into_owned();

        // Seed temp SQLite DB with two articles, a PDF child attachment, a trashed item,
        // library_key meta, and sync_state web_user_id.
        {
            let db = RusqliteBackend::open_library(&db_path_str).expect("open temp library");
            let _ = db.execute(
                "INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', 'LIBKEY99')",
                &[],
            );
            let _ = db.execute(
                "INSERT OR REPLACE INTO sync_state(name, value) VALUES('web_user_id', '1234567')",
                &[],
            );

            let art1 = json!({
                "itemType": "journalArticle",
                "title": "Outcomes after liver transplantation in the United Kingdom",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Omar", "lastName": "Haddad" }
                ],
                "publicationTitle": "Transplantation",
                "date": "2021-03-04",
                "DOI": "10.1000/tx.2021.001",
                "relations": {
                    "dc:replaces": "http://zotero.org/users/local/LIBKEY99/items/OLDK0001"
                }
            });
            create_item(
                &db,
                art1.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some("AAAA1111".to_owned()),
                    now_iso: Some("2026-03-10T10:00:00Z".to_owned()),
                },
            )
            .expect("create AAAA1111");

            let att1 = json!({
                "itemType": "attachment",
                "parentItem": "AAAA1111",
                "title": "Full Text PDF",
                "contentType": "application/pdf",
                "linkMode": "imported_file",
                "filename": "paper.pdf"
            });
            create_item(
                &db,
                att1.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some("CHLD1111".to_owned()),
                    now_iso: Some("2026-03-10T10:05:00Z".to_owned()),
                },
            )
            .expect("create CHLD1111");

            let art2 = json!({
                "itemType": "journalArticle",
                "title": "Machine perfusion for donor liver preservation",
                "creators": [{ "creatorType": "author", "firstName": "Li", "lastName": "Chen" }],
                "publicationTitle": "Journal of Hepatology",
                "date": "2019",
                "DOI": "10.1000/jh.2019.044"
            });
            create_item(
                &db,
                art2.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some("BBBB2222".to_owned()),
                    now_iso: Some("2026-03-11T10:00:00Z".to_owned()),
                },
            )
            .expect("create BBBB2222");

            let trashed = json!({
                "itemType": "journalArticle",
                "title": "Retracted study in trash",
                "date": "2020"
            });
            create_item(
                &db,
                trashed.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some("TRSH1111".to_owned()),
                    now_iso: Some("2026-03-09T10:00:00Z".to_owned()),
                },
            )
            .expect("create TRSH1111");
            db.execute("UPDATE items SET deleted = 1 WHERE key = 'TRSH1111'", &[])
                .expect("mark TRSH1111 deleted");
        }

        // Start dual listeners on ephemeral ports (0, 0) sharing the temp SQLite file, event queue & UiSelectionState.
        let mut mgr = ServicesManager::new();
        let (conn_port, api_port) = mgr
            .start_dual(0, 0, Some(db_path_str.clone()))
            .expect("start dual servers");
        assert!(conn_port > 0);
        assert!(api_port > 0);
        assert_ne!(conn_port, api_port);

        let st = mgr.status();
        assert!(st.running);
        assert_eq!(st.port, Some(conn_port));
        assert_eq!(st.api_port, Some(api_port));

        let conn_base = mgr.connector_base_url().expect("connector base");
        let api_base = mgr.api_base_url().expect("api base");

        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();

        // 1. Live UI selection synced from ServicesManager -> visible on BOTH ports
        mgr.set_ui_selection("collection", Some("AAAA1111"), Some("COLL0001"), 1);
        for base in [&conn_base, &api_base] {
            let sel_resp = agent
                .get(&format!("{base}/api/ui/selection"))
                .header("Origin", "https://localhost:44321")
                .call()
                .expect("GET /api/ui/selection");
            assert_eq!(sel_resp.status().as_u16(), 200);
            assert_eq!(
                sel_resp
                    .headers()
                    .get("access-control-allow-origin")
                    .and_then(|v| v.to_str().ok()),
                Some("https://localhost:44321")
            );
            let sel: Value =
                serde_json::from_str(&sel_resp.into_body().read_to_string().unwrap()).unwrap();
            assert_eq!(sel["kind"], "collection");
            assert_eq!(sel["key"], "AAAA1111");
            assert_eq!(sel["collectionKey"], "COLL0001");
            assert_eq!(sel["libraryId"], 1);
            assert!(sel["ext"].as_i64().unwrap_or(0) >= 1);
            assert_eq!(sel["revealSeq"], 0);
        }

        // 2. POST /api/ui/selection on api_base updates state visible on conn_base
        let auth = format!("Bearer {}", mgr.access_token());
        let post_sel = agent
            .post(&format!("{api_base}/api/ui/selection"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "kind": "unfiled", "libraryId": 1 }).to_string())
            .expect("POST /api/ui/selection");
        assert_eq!(post_sel.status().as_u16(), 200);
        let sel_after: Value = serde_json::from_str(
            &agent
                .get(&format!("{conn_base}/api/ui/selection"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(sel_after["kind"], "unfiled");

        // 3. POST /api/ui/reveal ({ key, open: true }) on api_base resolves PDF, bumps revealSeq, emits event
        let rev_resp = agent
            .post(&format!("{api_base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "key": "AAAA1111", "open": true }).to_string())
            .expect("POST /api/ui/reveal");
        assert_eq!(rev_resp.status().as_u16(), 200);
        let rev_json: Value =
            serde_json::from_str(&rev_resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(rev_json["ok"], true);
        assert_eq!(rev_json["seq"], 1);
        assert_eq!(rev_json["opened"], "CHLD1111");

        // Reveal on child attachment key resolves parent item and opens that attachment
        let child_rev = agent
            .post(&format!("{api_base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "key": "CHLD1111", "open": true }).to_string())
            .expect("POST /api/ui/reveal child");
        assert_eq!(child_rev.status().as_u16(), 200);
        let child_rev_json: Value =
            serde_json::from_str(&child_rev.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(child_rev_json["ok"], true);
        assert_eq!(child_rev_json["itemKey"], "AAAA1111");
        assert_eq!(child_rev_json["opened"], "CHLD1111");
        assert_eq!(child_rev_json["seq"], 2);

        // Reveal on missing/trashed item returns 404
        let missing_rev = agent
            .post(&format!("{api_base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "key": "ZZZZ9999" }).to_string())
            .expect("POST /api/ui/reveal missing");
        assert_eq!(missing_rev.status().as_u16(), 404);
        let trashed_rev = agent
            .post(&format!("{api_base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "key": "TRSH1111" }).to_string())
            .expect("POST /api/ui/reveal trashed");
        assert_eq!(trashed_rev.status().as_u16(), 404);

        // Selection endpoint now reports revealSeq == 2
        let sel_rev: Value = serde_json::from_str(
            &agent
                .get(&format!("{conn_base}/api/ui/selection"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(sel_rev["revealSeq"], 2);

        let drained = mgr.drain_events();
        assert_eq!(drained.len(), 2);
        assert!(matches!(
            &drained[0],
            ServiceEvent::Reveal(RevealRequest { item_key, open_attachment })
                if item_key == "AAAA1111" && open_attachment.as_deref() == Some("CHLD1111")
        ));
        assert!(matches!(
            &drained[1],
            ServiceEvent::Reveal(RevealRequest { item_key, open_attachment })
                if item_key == "AAAA1111" && open_attachment.as_deref() == Some("CHLD1111")
        ));

        // 4. GET /api/library (?count=0 omits items; default / ?count=1 includes count + version)
        let lib_no_count: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/library?count=0"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(lib_no_count["dbPath"], db_path_str);
        assert_eq!(lib_no_count["libraryKey"], "LIBKEY99");
        assert_eq!(lib_no_count["userId"], "1234567");
        assert!(lib_no_count.get("items").is_none());
        assert_eq!(lib_no_count["version"], env!("CARGO_PKG_VERSION"));

        let lib_with_count: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/library?count=1"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(lib_with_count["items"], 2);

        // 4b. GET /api/libraries returns { libraries: [...] }
        let libs_json: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/libraries"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert!(libs_json["libraries"].is_array());
        assert!(!libs_json["libraries"].as_array().unwrap().is_empty());

        // 5. GET /api/items/index (both ?key= and lightweight full index) + GET /api/items/:key
        let idx_hit: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/items/index?key=AAAA1111"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert!(idx_hit["index"].as_i64().unwrap() >= 0);

        let idx_miss: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/items/index?key=ZZZZ9999"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(idx_miss["index"], -1);

        let idx_list: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/items/index"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(idx_list["total"], 2);
        assert_eq!(idx_list["items"].as_array().unwrap().len(), 2);

        let detail_json: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/items/AAAA1111"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(detail_json["data"]["key"], "AAAA1111");

        // 6. POST /api/items/by-uri resolves merged dc:replaces alias URIs
        let by_uri_json: Value = serde_json::from_str(
            &agent
                .post(&format!("{api_base}/api/items/by-uri"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "uris": [
                            "http://zotero.org/users/1234567/items/OLDK0001",
                            "http://zotero.org/users/1234567/items/UNKNOWN1"
                        ]
                    })
                    .to_string(),
                )
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            by_uri_json["http://zotero.org/users/1234567/items/OLDK0001"],
            "AAAA1111"
        );
        assert!(
            by_uri_json
                .get("http://zotero.org/users/1234567/items/UNKNOWN1")
                .is_none()
        );

        // 7. GET /api/cite/styles/:id (JSON default for Office.js + raw application/xml via Accept)
        let style_json_resp = agent
            .get(&format!("{api_base}/api/cite/styles/vancouver"))
            .call()
            .expect("GET /api/cite/styles/vancouver JSON");
        assert_eq!(style_json_resp.status().as_u16(), 200);
        let style_json: Value =
            serde_json::from_str(&style_json_resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(style_json["id"], "vancouver");
        assert!(style_json["xml"].as_str().unwrap().contains("<style"));

        let style_xml_resp = agent
            .get(&format!("{api_base}/api/cite/styles/apa"))
            .header("Accept", "application/xml")
            .call()
            .expect("GET /api/cite/styles/apa XML");
        assert_eq!(style_xml_resp.status().as_u16(), 200);
        let style_ct = style_xml_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(style_ct.starts_with("application/xml"), "got {style_ct}");
        let style_xml_body = style_xml_resp.into_body().read_to_string().unwrap();
        assert!(style_xml_body.contains("<style"));
        // The official style (with its CC BY-SA attribution), not a stand-in template.
        assert!(style_xml_body.contains("creativecommons.org/licenses/by-sa/3.0"));

        let style_missing = agent
            .get(&format!("{api_base}/api/cite/styles/nonexistent-style-xyz"))
            .call()
            .unwrap();
        assert_eq!(style_missing.status().as_u16(), 404);

        // 8. GET /api/cite/locales/:lang (JSON default + application/xml, official CSL locales)
        let loc_json: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/cite/locales/en-US"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(loc_json["lang"], "en-US");
        assert!(loc_json["xml"].as_str().unwrap().contains("<locale"));

        let loc_xml_resp = agent
            .get(&format!("{api_base}/api/cite/locales/fr-FR"))
            .header("Accept", "application/xml")
            .call()
            .expect("GET /api/cite/locales/fr-FR XML");
        assert_eq!(loc_xml_resp.status().as_u16(), 200);
        let loc_ct = loc_xml_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(loc_ct.starts_with("application/xml"), "got {loc_ct}");
        let loc_xml_body = loc_xml_resp.into_body().read_to_string().unwrap();
        assert!(loc_xml_body.contains("<locale") && loc_xml_body.contains("xml:lang=\"fr-FR\""));

        // 9. POST /api/searches/run evaluates DOI and year conditions against SQLite
        let search_doi: Value = serde_json::from_str(
            &agent
                .post(&format!("{api_base}/api/searches/run"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "conditions": [{ "field": "DOI", "operator": "is", "value": "10.1000/tx.2021.001" }],
                        "options": { "topLevelOnly": true },
                        "fields": ["DOI"],
                        "limit": 20
                    })
                    .to_string(),
                )
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(search_doi["total"], 1);
        assert_eq!(search_doi["items"][0]["key"], "AAAA1111");
        assert_eq!(
            search_doi["items"][0]["fields"]["DOI"],
            "10.1000/tx.2021.001"
        );

        let search_year: Value = serde_json::from_str(
            &agent
                .post(&format!("{api_base}/api/searches/run"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "conditions": [{ "field": "year", "operator": "is", "value": "2019" }],
                        "options": { "topLevelOnly": true },
                        "limit": 20
                    })
                    .to_string(),
                )
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(search_year["total"], 1);
        assert_eq!(search_year["items"][0]["key"], "BBBB2222");

        // 10. GET /api/files/settings & GET /api/websync/status
        let files_settings: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/files/settings"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(files_settings["library"]["dbPath"], db_path_str);
        assert!(files_settings["library"]["sizeBytes"].as_u64().unwrap() > 0);

        let websync_status: Value = serde_json::from_str(
            &agent
                .get(&format!("{api_base}/api/websync/status"))
                .call()
                .unwrap()
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        // Same answer as core/src/websync: local Zotero is the default route, and an account is
        // reported only when a key is stored, which this library does not have.
        assert_eq!(websync_status["mode"], "zotero-local");
        assert_eq!(websync_status["account"]["keySet"], false);
        assert!(websync_status["account"]["userId"].is_null());

        // 11. GET /api/references/lookup validates missing params (400)
        let bad_lookup = agent
            .get(&format!("{api_base}/api/references/lookup"))
            .call()
            .unwrap();
        assert_eq!(bad_lookup.status().as_u16(), 400);

        // 12. OPTIONS preflight on /api/searches/run returns CORS + PNA headers
        let preflight = ureq::http::Request::builder()
            .method("OPTIONS")
            .uri(format!("{api_base}/api/searches/run"))
            .header("Origin", "https://localhost:44321")
            .header("Access-Control-Request-Method", "POST")
            .header("Access-Control-Request-Private-Network", "true")
            .body(())
            .unwrap();
        let pf_resp = agent.run(preflight).expect("OPTIONS /api/searches/run");
        assert_eq!(pf_resp.status().as_u16(), 204);
        assert_eq!(
            pf_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://localhost:44321")
        );
        assert_eq!(
            pf_resp
                .headers()
                .get("access-control-allow-private-network")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );

        mgr.stop_connector();
        assert!(!mgr.status().running);
        assert_eq!(mgr.api_port(), None);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn has_active_integration_transaction_checks_tx_without_bumping_last_poll_ms() {
        let mgr = ServicesManager::new();
        let slot = api_routes::integration::slot_for(&mgr.ui_selection);
        let initial_last_poll = slot.lock().unwrap().state.last_poll_ms;
        assert!(!mgr.has_active_integration_transaction());
        assert_eq!(slot.lock().unwrap().state.last_poll_ms, initial_last_poll);

        {
            let mut shared = slot.lock().unwrap();
            let now = api_routes::integration::now_ms();
            shared
                .state
                .exec_command("addEditCitation", now)
                .expect("start integration transaction");
        }
        assert!(mgr.has_active_integration_transaction());
        assert_eq!(slot.lock().unwrap().state.last_poll_ms, initial_last_poll);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rebind_api_port_claims_preferred_port_once_released() {
        let blocker = std::net::TcpListener::bind("127.0.0.1:0").expect("bind blocker");
        let target_port = blocker.local_addr().expect("local addr").port();

        let mut mgr = ServicesManager::new();
        let (_conn_port, fallback_api_port) = mgr
            .start_dual(0, target_port, None)
            .expect("start dual with blocked api port");
        assert_ne!(fallback_api_port, target_port);

        // Still busy while blocker is alive.
        mgr.rebind_api_port_to(target_port);
        assert_eq!(mgr.api_port(), Some(fallback_api_port));

        // Once released, rebind swaps onto target_port.
        drop(blocker);
        mgr.rebind_api_port_to(target_port);
        assert_eq!(mgr.api_port(), Some(target_port));

        mgr.stop_connector();
    }
}
