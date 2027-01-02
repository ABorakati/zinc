//! Zotero cloud sync that runs off the UI thread.
//!
//! "Sync now" runs one two-way sync cycle (`zn_services::run_full_zotero_sync_with_progress`: check the
//! API key, pull, push, attachment files) on its own thread with its own
//! connection to the library file. The UI thread only starts the job, shows progress and applies the
//! result, so a slow network never blocks painting.
//!
//! Progress comes from the HTTP layer: every request the sync engine makes is classified (account
//! check, receiving, sending, files, WebDAV) and reported, so the label follows what is really
//! happening. The sync engine adds how many items or files are done. A cancel flag is checked before each request, so "Stop" takes effect at the next one.
//!
//! The API key is not stored here. The caller passes a [`ZoteroSyncConfig`] (see
//! [`AppState::web_sync_config`]) when it calls [`AppState::start_web_sync`].
//!
//! Wiring (one place in `backend.rs`): `mod web_sync;`, a `pub web_sync: web_sync::WebSyncTracker`
//! field initialised with `Default::default()`, and `pub use web_sync::{..}` for the public types.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::Context;
use zn_base::traits::HttpBackend;
use zn_services::{FullSyncSummary, ZoteroSyncConfig};

use crate::types::{SyncActivity, SyncActivityState, SyncPartner, SyncState, ToastKind};

use super::AppState;
use super::sync_account::{SyncFileStorage, SyncFilesMode};

#[cfg(not(target_arch = "wasm32"))]
mod automatic;

/// Stand-in for the network while syncing (tests only).
pub type WebSyncHttpHook = Arc<dyn HttpBackend + Send + Sync>;

/// What the sync is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSyncPhase {
    Starting,
    CheckingAccount,
    /// Pulling changes from zotero.org.
    Receiving,
    /// Pushing local changes to zotero.org.
    Sending,
    Files,
    /// Listing the files a WebDAV server holds.
    CheckingStorage,
}

impl WebSyncPhase {
    pub fn label_tr(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::Starting => MsgId::StateWebSyncStarting,
            Self::CheckingAccount => MsgId::StateWebSyncCheckingAccount,
            Self::Receiving => MsgId::StateWebSyncReceiving,
            Self::Sending => MsgId::StateWebSyncSending,
            Self::Files => MsgId::StateWebSyncFiles,
            Self::CheckingStorage => MsgId::StateWebSyncCheckingStorage,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting sync…",
            Self::CheckingAccount => "Checking your Zotero account…",
            Self::Receiving => "Getting changes from Zotero…",
            Self::Sending => "Sending your changes to Zotero…",
            Self::Files => "Syncing attachment files…",
            Self::CheckingStorage => "Checking your WebDAV server…",
        }
    }
}

/// A progress report from the running sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSyncProgress {
    pub phase: WebSyncPhase,
    /// Requests made to Zotero so far in this sync.
    pub requests: u32,
    /// Plain-language line to show: the phase label, how much is done, or a note that Zotero asked
    /// us to wait.
    pub label: String,
    /// How much of the current phase is done, when the sync knows.
    pub percent: Option<u8>,
    /// Zotero asked us to wait.
    pub waiting: bool,
}

impl WebSyncProgress {
    #[cfg(not(target_arch = "wasm32"))]
    fn new(phase: WebSyncPhase, requests: u32) -> Self {
        Self {
            phase,
            requests,
            label: phase.label_tr().to_string(),
            percent: None,
            waiting: false,
        }
    }

    /// The same report with the counts of `step`, unless `step` belongs to another phase.
    #[cfg(not(target_arch = "wasm32"))]
    fn with_step(mut self, step: zn_services::SyncStep) -> Self {
        use zn_services::SyncStep;
        use zn_ui_theme::primitives::format_number;

        if self.waiting {
            return self;
        }
        if matches!(step, SyncStep::BackingUp) {
            self.label = zn_i18n::t(zn_i18n::MsgId::StateUpgradeBackingUp).to_string();
            self.percent = None;
            return self;
        }
        // Emitted before the first file HTTP request, so the phase may still be Receiving/Sending.
        if matches!(step, SyncStep::CheckingFiles) {
            self.phase = WebSyncPhase::Files;
            self.label = zn_i18n::t(zn_i18n::MsgId::StateWebSyncLookingFiles).to_string();
            self.percent = None;
            return self;
        }
        let count = |n: usize| format_number(i64::try_from(n).unwrap_or(i64::MAX));
        let (phase, text, counts) = match step {
            SyncStep::ReceivingLibrary { done, total } => (
                WebSyncPhase::Receiving,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncGettingLibrary),
                Some((done, total)),
            ),
            SyncStep::DownloadingFiles { done, total } => (
                WebSyncPhase::Files,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncDownloadingFiles),
                Some((done, total)),
            ),
            SyncStep::UploadingFiles { done, total } => (
                WebSyncPhase::Files,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncUploadingFiles),
                Some((done, total)),
            ),
            SyncStep::SavingLibrary { .. } => (
                WebSyncPhase::Receiving,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncSavingSent),
                None,
            ),
            SyncStep::BackingUp | SyncStep::CheckingFiles | SyncStep::LibrarySaved => return self,
        };
        if self.phase != phase {
            return self;
        }
        match counts {
            Some((done, total)) => {
                let done_s = count(done);
                let total_s = count(total);
                self.label = zn_i18n::tf(
                    zn_i18n::MsgId::StateWebSyncStepProgress,
                    &[
                        ("label", zn_i18n::Arg::Text(text.as_str())),
                        ("done", zn_i18n::Arg::Ltr(&done_s)),
                        ("total", zn_i18n::Arg::Ltr(&total_s)),
                    ],
                );
                self.percent = done
                    .min(total)
                    .saturating_mul(100)
                    .checked_div(total)
                    .and_then(|p| u8::try_from(p.min(100)).ok());
            }
            None => {
                self.label = text.to_string();
                self.percent = None;
            }
        }
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSyncErrorKind {
    /// No API key was given.
    NotSignedIn,
    /// This session cannot sync (temporary library, browser build).
    Unavailable,
    /// The library's sync setting is "off".
    TurnedOff,
    KeyRejected,
    Offline,
    Cancelled,
    Failed,
}

/// Why a sync did not finish. `message` is a short plain-language line, `detail` the explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSyncError {
    pub kind: WebSyncErrorKind,
    pub message: String,
    pub detail: Option<String>,
}

impl WebSyncError {
    fn new(kind: WebSyncErrorKind, message: &str, detail: Option<&str>) -> Self {
        Self {
            kind,
            message: message.to_owned(),
            detail: detail.map(str::to_owned),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn failed(message: &str, detail: impl std::fmt::Display) -> Self {
        Self::new(WebSyncErrorKind::Failed, message, Some(&detail.to_string()))
    }

    /// Problems found before any network call. They are not sync failures, so the sync status
    /// stays as it was.
    pub fn is_precondition(&self) -> bool {
        matches!(
            self.kind,
            WebSyncErrorKind::NotSignedIn
                | WebSyncErrorKind::Unavailable
                | WebSyncErrorKind::TurnedOff
        )
    }
}

impl std::fmt::Display for WebSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "{}. {detail}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// Sync state kept next to the rest of [`AppState`]: whether a sync runs, its progress, and how the
/// last one ended. Add one field of this type to `AppState`.
#[derive(Default)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct WebSyncTracker {
    running: bool,
    /// Goes up with every start, so a result from an older sync is never applied.
    generation: u64,
    progress: Option<WebSyncProgress>,
    /// The library had no items when this sync started, and none have been saved since.
    library_was_empty: bool,
    /// Path of the library currently being synced, cleared when sync finishes.
    sync_db_path: Option<String>,
    last_summary: Option<FullSyncSummary>,
    last_error: Option<WebSyncError>,
    /// Why the last sync did not finish or left something out. The next one clears it.
    pub(super) problem: Option<String>,
    /// UTC time (ISO 8601) the last successful sync finished.
    last_finished_at: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    /// The sync status before this sync started, restored if the sync is stopped.
    status_before: Option<SyncState>,
    /// The latest sync was started by Zinc itself, so its result is shown without a toast.
    automatic: bool,
    #[cfg(not(target_arch = "wasm32"))]
    schedule: automatic::Schedule,
    #[cfg(not(target_arch = "wasm32"))]
    live: Option<automatic::Live>,
    /// The conflicts of the sync before the last quit were looked for.
    #[cfg(not(target_arch = "wasm32"))]
    looked_for_conflicts: bool,
    /// The number of the newest conflict when this sync started.
    newest_conflict_before: i64,
    /// Replaces the network (tests only).
    #[doc(hidden)]
    pub http_hook: Option<WebSyncHttpHook>,
}

impl WebSyncTracker {
    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn progress(&self) -> Option<&WebSyncProgress> {
        self.progress.as_ref()
    }

    /// What an empty library says while its first sync fetches the items. They are saved together at
    /// the end, so the list stays empty until then.
    pub fn first_items_message(&self) -> Option<String> {
        let progress = self.progress.as_ref()?;
        let stopping = self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
        if !self.library_was_empty || stopping || progress.phase != WebSyncPhase::Receiving {
            return None;
        }
        let line = progress.label.trim_end_matches('…');
        let saving_sent = zn_i18n::t(zn_i18n::MsgId::StateWebSyncSavingSent);
        if line == "Saving what Zotero sent" || line == saving_sent.as_str().trim_end_matches('…') {
            Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncSavingAppear).to_string())
        } else {
            Some(zn_i18n::tf(
                zn_i18n::MsgId::StateWebSyncFirstArriving,
                &[("line", zn_i18n::Arg::Text(line))],
            ))
        }
    }

    pub fn last_summary(&self) -> Option<&FullSyncSummary> {
        self.last_summary.as_ref()
    }

    pub fn last_error(&self) -> Option<&WebSyncError> {
        self.last_error.as_ref()
    }

    pub fn last_finished_at(&self) -> Option<&str> {
        self.last_finished_at.as_deref()
    }

    /// Plan automatic syncs from now on, as if Zinc had just started.
    pub(super) fn restart_schedule(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.schedule.reset();
    }
}

/// Checks that cost nothing and need no network.
fn precheck(config: &ZoteroSyncConfig, db_path: &str, is_demo: bool) -> Result<(), WebSyncError> {
    if cfg!(target_arch = "wasm32") {
        return Err(WebSyncError::new(
            WebSyncErrorKind::Unavailable,
            zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrBrowserUnavailable).as_str(),
            None,
        ));
    }
    if config.api_key.trim().is_empty() {
        return Err(WebSyncError::new(
            WebSyncErrorKind::NotSignedIn,
            zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrSignInFirst).as_str(),
            Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrSignInDetail).as_str()),
        ));
    }
    let path = db_path.trim();
    if is_demo || path.is_empty() || path == ":memory:" {
        return Err(WebSyncError::new(
            WebSyncErrorKind::Unavailable,
            zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrNeedsSavedLib).as_str(),
            Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrTempLibDetail).as_str()),
        ));
    }
    if !std::path::Path::new(path).is_file() {
        return Err(WebSyncError::new(
            WebSyncErrorKind::Unavailable,
            zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrLibMissing).as_str(),
            Some(path),
        ));
    }
    Ok(())
}

impl AppState {
    /// Settings for a sync, built from the linked account, its sync settings and the WebDAV server.
    pub fn web_sync_config(&self, api_key: impl Into<String>) -> ZoteroSyncConfig {
        let account = self.zotero_sync_account();
        let settings = account.settings;
        let webdav = settings.file_storage == SyncFileStorage::WebDav;
        // A password that cannot be read is reported by the sync as missing.
        let webdav_pass = (webdav && settings.files != SyncFilesMode::Off)
            .then(|| self.zotero_sync.webdav_password().ok().flatten())
            .flatten();
        ZoteroSyncConfig {
            api_key: api_key.into(),
            user_id: account.user_id.to_string(),
            username: account.username,
            push: settings.push,
            files: settings.files.into(),
            webdav_url: webdav.then_some(settings.webdav_url),
            webdav_user: webdav.then_some(settings.webdav_user),
            webdav_pass,
        }
    }

    /// Start one sync in the background. Returns `false` (after a toast) when it did not start:
    /// one is already running, there is no API key, the library is not a saved file, or the
    /// library's sync setting is off.
    ///
    /// While it runs, `sync_status` is `Syncing` and `web_sync.progress()` follows the work. When
    /// it ends, `sync_status` is `Synced` (with a plain-language summary) or `Error`, new
    /// conflicts are queued in `sync_conflicts`, and the lists reload.
    pub fn start_web_sync(&mut self, config: ZoteroSyncConfig, cx: &mut Context<Self>) -> bool {
        if self.web_sync.running {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastSyncAlreadyRunning).to_string(), None, ToastKind::Info, cx);
            return false;
        }
        if let Err(error) = precheck(&config, &self.db_path, self.is_demo) {
            self.report_web_sync_problem(error, cx);
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use zn_sync::websync::state::{SyncModeName, get_state, set_sync_mode};

            // Recover signed-in users whose library sync mode was left at "off" (e.g. after
            // turning local Zotero sync off) or never initialized yet.
            let stored_mode = get_state(&*self.db, "mode").ok().flatten();
            if matches!(stored_mode.as_deref(), None | Some("off")) {
                let _ = set_sync_mode(&*self.db, SyncModeName::ZoteroOrg);
            }
        }
        self.web_sync.restart_schedule();
        self.begin_web_sync(config, false, cx)
    }

    /// "Sync now" for zotero.org. The first time in a library it asks first: see
    /// [`Self::first_sync_warning`].
    pub(super) fn sync_with_zotero_org(&mut self, cx: &mut Context<Self>) {
        let config = self.web_sync_config(self.zotero_api_key().unwrap_or_default());
        let can_start = !self.web_sync.running && precheck(&config, &self.db_path, self.is_demo).is_ok();
        if can_start && self.asks_before_first_sync(SyncPartner::ZoteroOrg, cx) {
            return;
        }
        self.start_web_sync(config, cx);
    }

    /// Shows the warning unless it was accepted in this library before.
    pub(super) fn asks_before_first_sync(&mut self, partner: SyncPartner, cx: &mut Context<Self>) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.first_sync_is_accepted(partner) {
            self.open_dialog = Some(crate::types::ActiveDialog::ConfirmFirstSync(partner));
            cx.notify();
            return true;
        }
        let _ = (partner, cx);
        false
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn first_sync_is_accepted(&self, partner: SyncPartner) -> bool {
        matches!(zn_sync::websync::state::get_state(&*self.db, first_sync_key(partner)), Ok(Some(_)))
    }

    /// What the person is told before a library's first sync with `partner`.
    pub fn first_sync_warning(&self, partner: SyncPartner) -> String {
        #[cfg(not(target_arch = "wasm32"))]
        let folder = Some(self.zotero_local_view())
            .filter(|v| v.folder_found && !v.data_dir.is_empty())
            .map(|v| v.data_dir);
        #[cfg(target_arch = "wasm32")]
        let folder: Option<String> = None;
        let backup = match folder.as_deref() {
            Some(dir) => zn_i18n::tf(
                zn_i18n::MsgId::DialogFirstSyncBackupWithDir,
                &[("folder", zn_i18n::Arg::Ltr(dir))],
            ),
            None => zn_i18n::t(zn_i18n::MsgId::DialogFirstSyncBackupNoDir).to_string(),
        };
        #[cfg(not(target_arch = "wasm32"))]
        let copies = self.backs_up_before_sync();
        #[cfg(target_arch = "wasm32")]
        let copies = true;
        let copy = zn_i18n::t(match partner {
            _ if !copies => zn_i18n::MsgId::DialogFirstSyncNoCopy,
            SyncPartner::ZoteroOrg => zn_i18n::MsgId::DialogFirstSyncZoteroOrgCopy,
            SyncPartner::LocalZotero => zn_i18n::MsgId::DialogFirstSyncLocalZoteroCopy,
        });
        match partner {
            SyncPartner::ZoteroOrg => {
                let waiting = self
                    .db
                    .query_rows("SELECT count(DISTINCT type || key) AS n FROM sync_outbox
                          WHERE library_id IN (SELECT id FROM libraries WHERE editable = 1 AND removed = 0)", &[])
                    .ok()
                    .and_then(|rows| rows.first()?.get_i64("n"))
                    .unwrap_or(0);
                if !self.zotero_sync_account().settings.push {
                    zn_i18n::tf(
                        zn_i18n::MsgId::DialogFirstSyncZoteroOrgNoPush,
                        &[("copy", zn_i18n::Arg::Text(&copy)), ("backup", zn_i18n::Arg::Text(&backup))],
                    )
                } else if waiting <= 0 {
                    zn_i18n::tf(
                        zn_i18n::MsgId::DialogFirstSyncZoteroOrgPush,
                        &[("copy", zn_i18n::Arg::Text(&copy)), ("backup", zn_i18n::Arg::Text(&backup))],
                    )
                } else {
                    zn_i18n::tp(
                        zn_i18n::MsgId::DialogFirstSyncZoteroOrgPushWaiting,
                        waiting,
                        &[
                            ("count", zn_i18n::Arg::Int(waiting)),
                            ("copy", zn_i18n::Arg::Text(&copy)),
                            ("backup", zn_i18n::Arg::Text(&backup)),
                        ],
                    )
                }
            }
            SyncPartner::LocalZotero => zn_i18n::tf(
                zn_i18n::MsgId::DialogFirstSyncLocalZoteroBody,
                &[("copy", zn_i18n::Arg::Text(&copy)), ("backup", zn_i18n::Arg::Text(&backup))],
            ),
        }
    }

    /// The person read the warning and goes on.
    pub fn accept_first_sync(&mut self, partner: SyncPartner, cx: &mut Context<Self>) {
        self.open_dialog = None;
        #[cfg(target_arch = "wasm32")]
        let _ = partner;
        #[cfg(not(target_arch = "wasm32"))]
        {
            use zn_sync::websync::state::{SyncModeName, set_state, set_sync_mode};

            let saved = set_state(&*self.db, first_sync_key(partner), Some("1")).and_then(|()| match partner {
                SyncPartner::ZoteroOrg => set_sync_mode(&*self.db, SyncModeName::ZoteroOrg),
                // Allowed long ago, perhaps: what waits since then must not be written unseen.
                SyncPartner::LocalZotero => set_state(&*self.db, "enabled", None),
            });
            if let Err(e) = saved {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastStartSyncErr).to_string(), Some(e.to_string()), ToastKind::Error, cx);
                return;
            }
            match partner {
                SyncPartner::ZoteroOrg => self.sync_with_zotero_org(cx),
                SyncPartner::LocalZotero => self.set_zotero_local_sync(true, cx),
            }
        }
        cx.notify();
    }

    /// What an empty library says while its first sync fetches the items, scoped to the library
    /// currently being synced.
    pub fn first_items_message(&self) -> Option<String> {
        if self.web_sync.sync_db_path.as_deref() != Some(self.db_path.as_str()) {
            return None;
        }
        self.web_sync.first_items_message()
    }

    /// The syncs that work right now or have a problem: with zotero.org, and with Zotero on this
    /// computer.
    pub fn sync_activities(&self) -> impl Iterator<Item = SyncActivity> + use<> {
        let web = &self.web_sync;
        let org = if web.running {
            let percent = web.progress.as_ref().and_then(|p| p.percent);
            let step = web.progress.as_ref().map(|p| p.label.clone());
            Some((SyncActivityState::Running { percent }, step))
        } else {
            web.problem.as_ref().map(|problem| {
                let offline = web.last_error.as_ref().is_some_and(|e| e.kind == WebSyncErrorKind::Offline);
                let state = if offline { SyncActivityState::Offline } else { SyncActivityState::Failed };
                (state, Some(problem.clone()))
            })
        };
        let org = org.map(|(state, detail)| SyncActivity { partner: SyncPartner::ZoteroOrg, state, detail });
        #[cfg(not(target_arch = "wasm32"))]
        let local = self.zotero_local_activity();
        #[cfg(target_arch = "wasm32")]
        let local = None;
        org.into_iter().chain(local)
    }

    /// Ask the running sync to stop at its next request. Changes already applied stay.
    pub fn cancel_web_sync(&mut self, cx: &mut Context<Self>) {
        let Some(cancel) = self.web_sync.cancel.as_ref() else {
            return;
        };
        cancel.store(true, Ordering::Relaxed);
        if let Some(progress) = self.web_sync.progress.as_mut() {
            progress.label = zn_i18n::t(zn_i18n::MsgId::StateWebSyncStopping).to_string();
            progress.percent = None;
        }
        cx.notify();
    }

    /// Record a storage-quota error message (e.g. HTTP 413 during file sync) for banner display.
    pub fn sync_storage_quota_from_status(
        &mut self,
        status: &zn_sync::websync::service::WebSyncStatus,
        cx: &mut Context<Self>,
    ) {
        self.set_storage_quota_exceeded(status.storage_quota_exceeded.clone(), cx);
    }

    fn report_web_sync_problem(&mut self, error: WebSyncError, cx: &mut Context<Self>) {
        let kind = if error.is_precondition() || error.kind == WebSyncErrorKind::Cancelled {
            ToastKind::Info
        } else {
            ToastKind::Error
        };
        self.toast(error.message.clone(), error.detail.clone(), kind, cx);
        self.web_sync.last_error = Some(error);
    }

    #[cfg(target_arch = "wasm32")]
    fn begin_web_sync(
        &mut self,
        _config: ZoteroSyncConfig,
        _automatic: bool,
        _cx: &mut Context<Self>,
    ) -> bool {
        false
    }
}

/// `sync_state` key: the warning before the first sync was accepted.
#[cfg(not(target_arch = "wasm32"))]
fn first_sync_key(partner: SyncPartner) -> &'static str {
    match partner {
        SyncPartner::ZoteroOrg => "first_sync_accepted:zotero_org",
        SyncPartner::LocalZotero => "first_sync_accepted:local_zotero",
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::atomic::AtomicU32;
    use std::sync::{Mutex, MutexGuard, mpsc};
    use std::time::Duration;

    use gpui::{AsyncApp, Context, WeakEntity};
    use zn_base::error::{CoreError, CoreResult};
    use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::now_iso_utc;
    use zn_services::{
        DbSelfWriteGuard,
        FullSyncSummary,
        ZoteroSyncConfig,
        SyncStep,
        run_full_zotero_sync_with_progress,
    };
    use zn_http_fetch::UreqHttpBackend;
    use zn_sync::websync::client::{default_now_ms, requested_wait_ms};

    use super::{
        Arc, AtomicBool, Ordering, WebSyncError, WebSyncErrorKind, WebSyncHttpHook, WebSyncPhase,
        WebSyncProgress,
    };
    use crate::types::{SyncState, ToastKind};

    use super::super::AppState;
    use super::super::zotero_local_sync::wait_for_turn;
    use super::automatic::Ending;

    /// How often the UI thread looks for news from the sync thread.
    const POLL_INTERVAL: Duration = Duration::from_millis(150);
    #[cfg(test)]
    const WAITING_LABEL: &str = "Zotero asked us to wait a moment…";

    fn state_value(db: &dyn SqlBackend, name: &str) -> Option<String> {
        let rows = db
            .query_rows(
                "SELECT value FROM sync_state WHERE name = ?",
                &[SqlValue::Text(name.to_owned())],
            )
            .ok()?;
        rows.first()?.get_str("value").map(str::to_owned)
    }

    struct Job {
        config: ZoteroSyncConfig,
        db_path: String,
        cancel: Arc<AtomicBool>,
    }

    enum Msg {
        Progress(WebSyncProgress),
        Step(SyncStep),
        /// zotero.org asked for no requests during this time.
        ServerWait(Duration),
        Done(Result<FullSyncSummary, WebSyncError>),
    }

    /// Record a step report without letting `LibrarySaved` overwrite the previous step label.
    fn record_step(step: &mut Option<SyncStep>, report: SyncStep) -> bool {
        if report == SyncStep::LibrarySaved {
            true
        } else {
            *step = Some(report);
            false
        }
    }

    /// What the HTTP layer has seen, used to word the error when a sync fails.
    #[derive(Default)]
    struct Seen {
        phase: Option<WebSyncPhase>,
        waiting: bool,
        account_status: Option<u16>,
        /// The latest request failed before any answer (no network, DNS, timeout).
        transport_failed: bool,
    }

    /// Wraps the real HTTP backend: reports progress, honours cancel, and records what happened.
    struct ProgressHttp<'a> {
        inner: &'a (dyn HttpBackend + Sync),
        tx: &'a mpsc::Sender<Msg>,
        cancel: &'a AtomicBool,
        requests: AtomicU32,
        seen: Mutex<Seen>,
    }

    impl<'a> ProgressHttp<'a> {
        fn new(
            inner: &'a (dyn HttpBackend + Sync),
            tx: &'a mpsc::Sender<Msg>,
            cancel: &'a AtomicBool,
        ) -> Self {
            Self {
                inner,
                tx,
                cancel,
                requests: AtomicU32::new(0),
                seen: Mutex::new(Seen::default()),
            }
        }

        fn seen(&self) -> MutexGuard<'_, Seen> {
            self.seen.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Send a report when the phase changes, when Zotero asks us to wait, and every few requests.
        fn announce(&self, phase: WebSyncPhase, waiting: bool) {
            let requests = self.requests.load(Ordering::Relaxed);
            let mut seen = self.seen();
            let changed = seen.phase != Some(phase) || seen.waiting != waiting;
            if !changed && requests % 8 != 0 {
                return;
            }
            seen.phase = Some(phase);
            seen.waiting = waiting;
            drop(seen);
            let mut progress = WebSyncProgress::new(phase, requests);
            if waiting {
                progress.label = zn_i18n::t(zn_i18n::MsgId::StateWebSyncWaitMoment).to_string();
                progress.waiting = true;
            }
            let _ = self.tx.send(Msg::Progress(progress));
        }

        fn explain(&self, error: &anyhow::Error) -> WebSyncError {
            if self.cancel.load(Ordering::Relaxed) {
                return WebSyncError::new(
                    WebSyncErrorKind::Cancelled,
                    zn_i18n::t(zn_i18n::MsgId::StateWebSyncStopped).as_str(),
                    None,
                );
            }
            let seen = self.seen();
            if seen.transport_failed {
                return WebSyncError::new(
                    WebSyncErrorKind::Offline,
                    zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrOffline).as_str(),
                    Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrOfflineDetail).as_str()),
                );
            }
            if matches!(seen.account_status, Some(401 | 403 | 404)) {
                return WebSyncError::new(
                    WebSyncErrorKind::KeyRejected,
                    zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrKeyRejected).as_str(),
                    Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrKeyRejectedDetail).as_str()),
                );
            }
            WebSyncError::failed(
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrDidNotFinish).as_str(),
                format!("{error:#}"),
            )
        }
        fn run_tracked(
            &self,
            method: &str,
            url: &str,
            call: impl FnOnce() -> CoreResult<HttpResponse>,
        ) -> CoreResult<HttpResponse> {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(CoreError::Io("sync was stopped".to_owned()));
            }
            let phase = classify_request(method, url);
            let to_zotero = url.starts_with(&zn_sync::websync::client::api_base());
            self.requests.fetch_add(1, Ordering::Relaxed);
            self.announce(phase, false);

            let result = call();
            if to_zotero
                && let Ok(resp) = &result
                && let Some(ms) = requested_wait_ms(resp, default_now_ms())
                && let Ok(ms) = u64::try_from(ms)
            {
                let _ = self.tx.send(Msg::ServerWait(Duration::from_millis(ms)));
            }

            let waiting = {
                let mut seen = self.seen();
                match (&result, phase) {
                    // The sync itself reports a WebDAV server that does not answer.
                    (_, WebSyncPhase::CheckingStorage) => false,
                    (Ok(resp), _) => {
                        seen.transport_failed = false;
                        if phase == WebSyncPhase::CheckingAccount {
                            seen.account_status = Some(resp.status);
                        }
                        matches!(resp.status, 429 | 503)
                    }
                    (Err(CoreError::Unsupported(_)), _) => false,
                    (Err(_), _) => {
                        seen.transport_failed = true;
                        false
                    }
                }
            };
            if waiting {
                self.announce(phase, true);
            }
            result
        }
    }

    impl HttpBackend for ProgressHttp<'_> {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            let method = req.method.clone();
            let url = req.url.clone();
            self.run_tracked(&method, &url, || self.inner.send(req))
        }

        fn send_stream(
            &self,
            req: HttpRequest,
            body: &mut dyn std::io::Read,
            content_length: u64,
        ) -> CoreResult<HttpResponse> {
            let method = req.method.clone();
            let url = req.url.clone();
            self.run_tracked(&method, &url, || {
                self.inner.send_stream(req, body, content_length)
            })
        }

        fn receive_stream(
            &self,
            req: HttpRequest,
            sink: &mut dyn std::io::Write,
        ) -> CoreResult<HttpResponse> {
            let method = req.method.clone();
            let url = req.url.clone();
            self.run_tracked(&method, &url, || self.inner.receive_stream(req, sink))
        }

        fn send_all(&self, reqs: Vec<HttpRequest>) -> Vec<CoreResult<HttpResponse>> {
            zn_http_fetch::http_client::send_at_once(self, reqs)
        }
    }

    /// The part of a URL after the host, without query or fragment.
    /// Which phase a request belongs to: account check, library data by method, attachment files
    /// (the `/file` endpoints and every other server), or the list of the files a WebDAV server holds.
    pub(super) fn classify_request(method: &str, url: &str) -> WebSyncPhase {
        if method.eq_ignore_ascii_case("PROPFIND") && url.ends_with('/') {
            return WebSyncPhase::CheckingStorage;
        }
        // A folder on another server can have any name, such as `users`.
        let Some(path) = url.strip_prefix(&zn_sync::websync::client::api_base()).filter(|rest| rest.starts_with('/')) else {
            return WebSyncPhase::Files;
        };
        let path = path.split(['?', '#']).next().unwrap_or("");
        let mut segments = path.split('/').filter(|s| !s.is_empty());
        match segments.next() {
            Some("keys") => WebSyncPhase::CheckingAccount,
            Some("users" | "groups") => {
                if segments.any(|s| s == "file") {
                    WebSyncPhase::Files
                } else if method.eq_ignore_ascii_case("GET") {
                    WebSyncPhase::Receiving
                } else {
                    WebSyncPhase::Sending
                }
            }
            _ => WebSyncPhase::Files,
        }
    }

    /// A finished sync in plain words, e.g. "Received 3 changes, sent 1 change".
    pub(super) fn describe_summary(summary: &FullSyncSummary) -> String {
        use zn_i18n::{Arg, MsgId};
        let mut parts = Vec::new();
        if summary.pulled_items > 0 {
            let n = summary.pulled_items as i64;
            parts.push(zn_i18n::tp(
                MsgId::StateWebSyncSummaryReceived,
                n,
                &[("count", Arg::Int(n))],
            ));
        }
        if summary.pushed_items > 0 {
            let n = summary.pushed_items as i64;
            parts.push(zn_i18n::tp(
                MsgId::StateWebSyncSummarySent,
                n,
                &[("count", Arg::Int(n))],
            ));
        }
        if summary.files_downloaded > 0 {
            let n = summary.files_downloaded as i64;
            parts.push(zn_i18n::tp(
                MsgId::StateWebSyncSummaryDownloaded,
                n,
                &[("count", Arg::Int(n))],
            ));
        }
        if summary.files_uploaded > 0 {
            let n = summary.files_uploaded as i64;
            parts.push(zn_i18n::tp(
                MsgId::StateWebSyncSummaryUploaded,
                n,
                &[("count", Arg::Int(n))],
            ));
        }
        if summary.files_failed > 0 {
            let n = summary.files_failed as i64;
            parts.push(zn_i18n::tp(
                MsgId::StateWebSyncSummaryFilesFailed,
                n,
                &[("count", Arg::Int(n))],
            ));
        }
        if summary.files_too_large > 0 {
            let n = summary.files_too_large as i64;
            parts.push(zn_i18n::tp(
                MsgId::StateWebSyncSummaryFilesTooLarge,
                n,
                &[("count", Arg::Int(n))],
            ));
        }
        if !summary.attachment_errors.is_empty() {
            parts.push(zn_i18n::t(MsgId::StateWebSyncSummaryAttachUnfinished).to_string());
        }
        let mut text = if parts.is_empty() {
            zn_i18n::t(MsgId::StateWebSyncUpToDate).to_string()
        } else {
            let joined = parts.join(", ");
            let mut chars = joined.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        };
        if !summary.conflicts.is_empty() {
            let n = summary.conflicts.len() as i64;
            text = zn_i18n::tp(
                MsgId::StateWebSyncSummaryConflicts,
                n,
                &[("base", Arg::Text(&text)), ("count", Arg::Int(n))],
            );
        }
        text
    }

    /// The title and the reasons, when My Library was synced but something else was not.
    fn what_was_not_synced(summary: &FullSyncSummary) -> Option<(String, String)> {
        use zn_i18n::{Arg, MsgId};
        let file_err = match (&summary.webdav_error, summary.attachment_errors.is_empty()) {
            (Some(w), true) => Some(w.clone()),
            (None, false) => Some(summary.attachment_errors.join("; ")),
            (Some(w), false) => Some(format!("{w}; {}", summary.attachment_errors.join("; "))),
            (None, true) => None,
        };
        let files = file_err.as_deref().map(|e| {
            zn_i18n::tf(
                MsgId::StateWebSyncMissingFilesPrefix,
                &[("err", Arg::Text(e))],
            )
        });
        let groups = (!summary.group_errors.is_empty()).then(|| {
            let joined = summary.group_errors.join("; ");
            zn_i18n::tf(
                MsgId::StateWebSyncMissingGroupsPrefix,
                &[("err", Arg::Text(&joined))],
            )
        });
        match (files, groups) {
            (Some(files), Some(groups)) => Some((
                zn_i18n::t(MsgId::StateWebSyncPartialBothTitle).to_string(),
                format!("{files} {groups}"),
            )),
            (Some(files), None) => Some((
                zn_i18n::t(MsgId::StateWebSyncPartialFilesTitle).to_string(),
                files,
            )),
            (None, Some(groups)) => Some((
                zn_i18n::t(MsgId::StateWebSyncPartialGroupsTitle).to_string(),
                groups,
            )),
            (None, None) => None,
        }
    }

    /// One sync cycle on an open library. Blocking.
    fn run_sync(
        job: &Job,
        db: &dyn SqlBackend,
        http: &(dyn HttpBackend + Sync),
        tx: &mpsc::Sender<Msg>,
    ) -> Result<FullSyncSummary, WebSyncError> {
        if state_value(db, "mode").as_deref() == Some("off") {
            return Err(WebSyncError::new(
                WebSyncErrorKind::TurnedOff,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrTurnedOff).as_str(),
                Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrTurnedOffDetail).as_str()),
            ));
        }
        let tracked = ProgressHttp::new(http, tx, &job.cancel);
        let steps = tx.clone();
        let stopped = || job.cancel.load(Ordering::Relaxed);
        let Some(turn) = wait_for_turn(stopped) else {
            return Err(WebSyncError::new(
                WebSyncErrorKind::Cancelled,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncStopped).as_str(),
                None,
            ));
        };
        let turn = Arc::new(turn);
        let held = Arc::clone(&turn);
        let observer = Arc::new(move |step| {
            // Files can take hours, and nothing else in this sync touches My Library after them.
            if matches!(step, SyncStep::CheckingFiles | SyncStep::DownloadingFiles { .. } | SyncStep::UploadingFiles { .. }) {
                held.give_up();
            }
            let _ = steps.send(Msg::Step(step));
        });
        match run_full_zotero_sync_with_progress(
            db,
            Some(job.db_path.as_str()),
            &job.config,
            &tracked,
            Some(observer),
        ) {
            // Stopped runs end "successfully" when only file requests were left, so check the flag.
            Ok(_) if job.cancel.load(Ordering::Relaxed) => Err(WebSyncError::new(
                WebSyncErrorKind::Cancelled,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncStopped).as_str(),
                None,
            )),
            Ok(summary) => Ok(summary),
            Err(error) => Err(tracked.explain(&error)),
        }
    }

    /// Open the library on this thread and run the sync with the real (or test) network.
    fn execute(
        job: &Job,
        hook: Option<&(dyn HttpBackend + Send + Sync)>,
        tx: &mpsc::Sender<Msg>,
    ) -> Result<FullSyncSummary, WebSyncError> {
        let _ = tx.send(Msg::Progress(WebSyncProgress::new(WebSyncPhase::Starting, 0)));
        let db = RusqliteBackend::open_existing(&job.db_path).map_err(|e| {
            WebSyncError::failed(
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrOpenLib).as_str(),
                e,
            )
        })?;
        // What is noted as sent must still be there after a power cut.
        let _ = db.execute_batch("PRAGMA synchronous = FULL");
        let ureq;
        let http: &(dyn HttpBackend + Sync) = match hook {
            Some(hook) => hook,
            None => {
                ureq = UreqHttpBackend::zotero_api();
                &ureq
            }
        };
        run_sync(job, &db, http, tx)
    }

    fn spawn(
        job: Job,
        hook: Option<WebSyncHttpHook>,
        db_guard: DbSelfWriteGuard,
    ) -> Result<mpsc::Receiver<Msg>, WebSyncError> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("zinc-web-sync".to_owned())
            .spawn(move || {
                let _db_guard = db_guard;
                let outcome = execute(&job, hook.as_deref(), &tx);
                let _ = tx.send(Msg::Done(outcome));
            })
            .map_err(|e| {
                WebSyncError::failed(
                    zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrStartSync).as_str(),
                    e,
                )
            })?;
        Ok(rx)
    }

    impl AppState {
        pub(super) fn begin_web_sync(
            &mut self,
            config: ZoteroSyncConfig,
            automatic: bool,
            cx: &mut Context<Self>,
        ) -> bool {
            let cancel = Arc::new(AtomicBool::new(false));
            let job = Job {
                config,
                db_path: self.db_path.clone(),
                cancel: Arc::clone(&cancel),
            };
            let db_path = job.db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let rx = match spawn(job, self.web_sync.http_hook.clone(), db_guard) {
                Ok(rx) => rx,
                Err(error) if automatic => {
                    self.web_sync.last_error = Some(error);
                    return false;
                }
                Err(error) => {
                    self.report_web_sync_problem(error, cx);
                    return false;
                }
            };

            self.note_sync_start();
            self.web_sync.automatic = automatic;
            self.web_sync.generation += 1;
            let generation = self.web_sync.generation;
            self.web_sync.running = true;
            self.web_sync.newest_conflict_before = zn_services::max_conflict_id(&*self.db);
            self.web_sync.progress = Some(WebSyncProgress::new(WebSyncPhase::Starting, 0));
            self.web_sync.sync_db_path = Some(db_path.clone());
            self.web_sync.library_was_empty = self
                .db
                .query_rows("SELECT 1 FROM items LIMIT 1", &[])
                .is_ok_and(|rows| rows.is_empty());
            self.web_sync.last_error = None;
            self.web_sync.problem = None;
            self.web_sync.cancel = Some(cancel);
            self.web_sync.status_before =
                Some(std::mem::replace(&mut self.sync_status, SyncState::Syncing));
            cx.notify();

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut progress = WebSyncProgress::new(WebSyncPhase::Starting, 0);
                let mut step = None;
                loop {
                    let mut news = false;
                    let mut library_saved = false;
                    let mut done = None;
                    loop {
                        match rx.try_recv() {
                            Ok(Msg::Progress(report)) => {
                                progress = report;
                                news = true;
                            }
                            Ok(Msg::Step(report)) => {
                                library_saved |= record_step(&mut step, report);
                                news = true;
                            }
                            Ok(Msg::ServerWait(wait)) => {
                                let _ = this.update(cx, |st, cx| {
                                    let now = cx.background_executor().now();
                                    st.web_sync.schedule.wait_for_server(wait, now);
                                });
                            }
                            Ok(Msg::Done(result)) => {
                                done = Some(result);
                                break;
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                done = Some(Err(WebSyncError::failed(
                                    zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrUnexpected).as_str(),
                                    zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrThreadEnded),
                                )));
                                break;
                            }
                        }
                    }
                    if let Some(result) = done {
                        let _ = this.update(cx, |st, cx| {
                            st.finish_web_sync(generation, db_path, result, cx)
                        });
                        return;
                    }
                    if news {
                        let report = match step {
                            Some(step) => progress.clone().with_step(step),
                            None => progress.clone(),
                        };
                        let updated = this.update(cx, |st, cx| {
                            st.apply_web_sync_progress(generation, report, cx);
                            if library_saved {
                                st.show_saved_library(generation, &db_path, cx);
                            }
                        });
                        if updated.is_err() {
                            return;
                        }
                    }
                    cx.background_executor().timer(POLL_INTERVAL).await;
                }
            })
            .detach();
            true
        }

        fn apply_web_sync_progress(
            &mut self,
            generation: u64,
            progress: WebSyncProgress,
            cx: &mut Context<Self>,
        ) {
            if generation != self.web_sync.generation || !self.web_sync.running {
                return;
            }
            // A stop request keeps its "Stopping sync…" line until the sync ends.
            let stopping = self
                .web_sync
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed));
            self.web_sync.progress = Some(if stopping {
                WebSyncProgress {
                    label: zn_ui_theme::tr(zn_i18n::MsgId::StateStoppingSync).to_string(),
                    percent: None,
                    ..progress
                }
            } else {
                progress
            });
            cx.notify();
        }

        /// Shows the received items while the attachment files are still on their way, which can
        /// take hours.
        fn show_saved_library(&mut self, generation: u64, db_path: &str, cx: &mut Context<Self>) {
            if generation == self.web_sync.generation && self.db_path == db_path {
                self.web_sync.library_was_empty = false;
                self.reload_all_async(cx);
            }
        }

        fn finish_web_sync(
            &mut self,
            generation: u64,
            db_path: String,
            result: Result<FullSyncSummary, WebSyncError>,
            cx: &mut Context<Self>,
        ) {
            if generation != self.web_sync.generation {
                return;
            }
            let status_before = self.web_sync.status_before.take();
            self.web_sync.running = false;
            self.web_sync.progress = None;
            self.web_sync.cancel = None;
            self.web_sync.sync_db_path = None;
            self.web_sync.library_was_empty = false;
            // The person may have opened another library while this one synced.
            let same_library = self.db_path == db_path;
            let automatic = self.web_sync.automatic;
            let ending = result.as_ref().map_or_else(|e| Ending::from(e.kind), |_| Ending::Synced);
            self.plan_next_sync(ending, cx);

            match result {
                Ok(summary) => {
                    let text = describe_summary(&summary);
                    let has_conflicts = !summary.conflicts.is_empty();
                    self.web_sync.last_error = None;
                    self.web_sync.last_finished_at = Some(now_iso_utc());
                    if same_library {
                        for conflict in &summary.conflicts {
                            self.services.push_sync_conflict(conflict.clone());
                        }
                        self.sync_conflicts = self.services.sync_conflicts();
                        if let Some(name) = state_value(&*self.db, "web_username")
                            .filter(|name| !name.trim().is_empty())
                        {
                            self.service_status.zotero_username = Some(name);
                        }
                        let quota_msg =
                            state_value(&*self.db, zn_sync::websync::state::STORAGE_QUOTA_STATE_KEY)
                                .filter(|msg| !msg.trim().is_empty());
                        if self.storage_quota_exceeded != quota_msg {
                            self.storage_quota_exceeded = quota_msg;
                        }
                        self.services.acknowledge_db_self_write();
                        // Most automatic syncs change nothing, and then the list is left alone.
                        if !automatic || summary.changed_library() {
                            self.reload_all_async(cx);
                        }
                        self.sync_status = SyncState::Synced(text.clone());
                    } else {
                        self.sync_status = status_before.unwrap_or(SyncState::Idle);
                    }
                    let missing = what_was_not_synced(&summary);
                    let incomplete = missing.is_some();
                    self.web_sync.last_summary = Some(summary);
                    let (title, details) = match missing {
                        Some((title, why)) => (title, format!("{text}. {why}")),
                        None => (
                            zn_i18n::t(zn_i18n::MsgId::StateWebSyncLibrarySynced).to_string(),
                            text,
                        ),
                    };
                    if same_library {
                        self.show_zotero_local_problem();
                    }
                    if automatic && same_library && incomplete {
                        let problem = format!("{title}. {details}");
                        self.web_sync.problem = Some(problem.clone());
                        self.sync_status = SyncState::Error(problem);
                    }
                    // New conflicts wait for the person's decision, so they are always announced.
                    if automatic && !has_conflicts {
                        cx.notify();
                        return;
                    }
                    self.toast(
                        title,
                        Some(details),
                        if incomplete {
                            ToastKind::Error
                        } else if has_conflicts {
                            ToastKind::Info
                        } else {
                            ToastKind::Success
                        },
                        cx,
                    );
                }
                Err(error) if error.kind == WebSyncErrorKind::Cancelled => {
                    self.sync_status = status_before.unwrap_or(SyncState::Idle);
                    if same_library {
                        // Changes applied before the stop are already in the library.
                        self.services.acknowledge_db_self_write();
                        self.reload_all_async(cx);
                    }
                    self.report_web_sync_problem(error, cx);
                }
                Err(error) if error.is_precondition() => {
                    self.sync_status = status_before.unwrap_or(SyncState::Idle);
                    self.report_web_sync_problem(error, cx);
                }
                Err(mut error) if automatic => {
                    if error.kind == WebSyncErrorKind::Offline {
                        error.detail = Some("Zinc will try again by itself.".to_owned());
                    }
                    self.web_sync.problem = Some(error.to_string());
                    self.sync_status = SyncState::Error(error.to_string());
                    self.web_sync.last_error = Some(error);
                }
                Err(error) => {
                    self.web_sync.problem = Some(error.to_string());
                    self.sync_status = SyncState::Error(error.to_string());
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastSyncZoteroErr).to_string(),
                        Some(error.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                    self.web_sync.last_error = Some(error);
                }
            }
            cx.notify();
        }
    }

    #[cfg(test)]
    mod tests {
        use std::collections::BTreeMap;
        use std::sync::atomic::AtomicUsize;

        use zn_services::SyncConflict;

        use super::*;
        use crate::backend::web_sync::precheck;

        struct FakeHttp {
            calls: AtomicUsize,
            handler: Box<dyn Fn(&HttpRequest) -> CoreResult<HttpResponse> + Send + Sync>,
        }

        impl FakeHttp {
            fn new(
                handler: impl Fn(&HttpRequest) -> CoreResult<HttpResponse> + Send + Sync + 'static,
            ) -> Self {
                Self {
                    calls: AtomicUsize::new(0),
                    handler: Box::new(handler),
                }
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::Relaxed)
            }
        }

        impl HttpBackend for FakeHttp {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                (self.handler)(&req)
            }
        }

        fn reply(status: u16, body: &str) -> CoreResult<HttpResponse> {
            let mut headers = BTreeMap::new();
            headers.insert("Last-Modified-Version".to_owned(), "10".to_owned());
            Ok(HttpResponse {
                status,
                headers,
                body: body.as_bytes().to_vec(),
            })
        }

        fn job() -> Job {
            Job {
                config: ZoteroSyncConfig {
                    api_key: "test-key".to_owned(),
                    ..Default::default()
                },
                db_path: ":memory:".to_owned(),
                cancel: Arc::new(AtomicBool::new(false)),
            }
        }

        fn phases(rx: &mpsc::Receiver<Msg>) -> Vec<WebSyncPhase> {
            rx.try_iter()
                .filter_map(|msg| match msg {
                    Msg::Progress(p) => Some(p.phase),
                    Msg::Step(_) | Msg::ServerWait(_) | Msg::Done(_) => None,
                })
                .collect()
        }

        #[test]
        fn requests_map_to_the_phase_a_person_would_name() {
            let api = "https://api.zotero.org";
            let cases = [
                ("GET", format!("{api}/keys/current"), WebSyncPhase::CheckingAccount),
                ("GET", format!("{api}/users/42/items?since=3&format=versions"), WebSyncPhase::Receiving),
                ("POST", format!("{api}/users/42/items"), WebSyncPhase::Sending),
                ("DELETE", format!("{api}/groups/7/items?itemKey=A"), WebSyncPhase::Sending),
                ("GET", format!("{api}/users/42/items/ABCD1234/file"), WebSyncPhase::Files),
                ("POST", format!("{api}/users/42/items/ABCD1234/file"), WebSyncPhase::Files),
                ("POST", "https://files.example.com/upload".to_owned(), WebSyncPhase::Files),
                ("PROPFIND", "https://dav.example.com/zotero/".to_owned(), WebSyncPhase::CheckingStorage),
                ("PROPFIND", "https://dav.example.com/zotero/A.zip".to_owned(), WebSyncPhase::Files),
                ("GET", "https://dav.example.com/users/ada/zotero/A.zip".to_owned(), WebSyncPhase::Files),
                ("PUT", "https://dav.example.com/groups/zotero/A.zip".to_owned(), WebSyncPhase::Files),
            ];
            for (method, url, want) in cases {
                assert_eq!(classify_request(method, &url), want, "{method} {url}");
            }
        }

        #[test]
        fn summary_uses_plain_words_and_counts() {
            let mut summary = FullSyncSummary::default();
            assert_eq!(describe_summary(&summary), "Your library is up to date");

            summary.pulled_items = 3;
            summary.pushed_items = 1;
            summary.files_downloaded = 2;
            assert_eq!(
                describe_summary(&summary),
                "Received 3 changes, sent 1 change, downloaded 2 files"
            );

            summary.conflicts.push(SyncConflict {
                id: "conflict:A".to_owned(),
                item_key: "A".to_owned(),
                library_id: None,
                title: "A".to_owned(),
                local_modified: String::new(),
                remote_modified: String::new(),
                diff_summary: String::new(),
            });
            assert!(describe_summary(&summary).ends_with(". 1 conflict needs your review"));
        }

        #[test]
        fn a_group_that_failed_is_named_with_the_reason() {
            let mut summary = FullSyncSummary::default();
            assert_eq!(what_was_not_synced(&summary), None);
            summary.group_errors = vec!["Lab: no access".to_owned(), "Club: no answer".to_owned()];
            let (title, why) = what_was_not_synced(&summary).unwrap();
            assert_eq!(title, "Library synced, but not all group libraries");
            assert_eq!(why, "Group libraries: Lab: no access; Club: no answer.");
        }

        #[test]
        fn a_stopped_zotero_file_direction_names_zotero_org_in_the_partial_notice() {
            let mut summary = FullSyncSummary::default();
            summary.attachment_errors = vec![
                "uploading to zotero.org stopped because zotero.org stopped answering, so the remaining uploads were left for the next sync"
                    .to_owned(),
            ];
            let (title, why) = what_was_not_synced(&summary).unwrap();
            assert_eq!(title, "Library synced, but not all attachment files");
            assert!(why.contains("zotero.org"), "{why}");
            assert!(why.contains("uploading"), "{why}");
        }

        #[test]
        fn precheck_stops_a_missing_key_and_a_temporary_library_before_any_work() {
            let signed_in = ZoteroSyncConfig {
                api_key: "key".to_owned(),
                ..Default::default()
            };
            let no_key = ZoteroSyncConfig {
                api_key: "   ".to_owned(),
                ..Default::default()
            };
            let err = precheck(&no_key, "C:/lib/library.sqlite", false).unwrap_err();
            assert_eq!(err.kind, WebSyncErrorKind::NotSignedIn);
            assert!(err.is_precondition());

            let err = precheck(&signed_in, ":memory:", false).unwrap_err();
            assert_eq!(err.kind, WebSyncErrorKind::Unavailable);

            let err = precheck(&signed_in, "C:/definitely/missing/library.sqlite", false)
                .unwrap_err();
            assert_eq!(err.kind, WebSyncErrorKind::Unavailable);
        }

        #[test]
        fn rejected_key_is_named_and_stops_after_the_account_check() {
            let db = RusqliteBackend::open_library(":memory:").expect("open library");
            let http = FakeHttp::new(|_| reply(401, "Forbidden"));
            let (tx, rx) = mpsc::channel();

            let err = run_sync(&job(), &db, &http, &tx).expect_err("a rejected key fails");

            assert_eq!(err.kind, WebSyncErrorKind::KeyRejected);
            assert!(!err.is_precondition());
            assert_eq!(http.calls(), 1, "nothing else is requested after the key check");
            assert_eq!(phases(&rx), vec![WebSyncPhase::CheckingAccount]);
        }

        #[test]
        fn counts_are_shown_only_for_the_phase_they_belong_to() {
            let receiving = SyncStep::ReceivingLibrary { done: 4_500, total: 20_273 };
            let report = WebSyncProgress::new(WebSyncPhase::Receiving, 90).with_step(receiving);
            assert_eq!(report.label, "Getting your library from Zotero: 4,500 of 20,273");
            assert_eq!(report.percent, Some(22));

            let files = WebSyncProgress::new(WebSyncPhase::Files, 500);
            assert_eq!(files.clone().with_step(receiving), files, "an old step changes nothing");

            let waiting = WebSyncProgress {
                label: WAITING_LABEL.to_owned(),
                waiting: true,
                ..WebSyncProgress::new(WebSyncPhase::Receiving, 90)
            };
            assert_eq!(waiting.clone().with_step(receiving), waiting);

            let none = SyncStep::DownloadingFiles { done: 0, total: 0 };
            assert_eq!(files.clone().with_step(none).percent, None);
            let checking = files.with_step(SyncStep::CheckingFiles);
            assert_eq!(checking.label, "Looking for changed attachment files…");
            assert_eq!(checking.percent, None);

            // CheckingFiles is emitted before the first file HTTP request, so it must show even
            // when the current HTTP phase is still Receiving or Sending (unless waiting).
            for phase in [WebSyncPhase::Receiving, WebSyncPhase::Sending] {
                let mut report = WebSyncProgress::new(phase, 12);
                report.percent = Some(80);
                let checking = report.with_step(SyncStep::CheckingFiles);
                assert_eq!(checking.phase, WebSyncPhase::Files);
                assert_eq!(checking.label, "Looking for changed attachment files…");
                assert_eq!(checking.percent, None);
            }
            assert_eq!(waiting.clone().with_step(SyncStep::CheckingFiles), waiting);

            // Defensive percent clamp when done exceeds total.
            let over = WebSyncProgress::new(WebSyncPhase::Receiving, 5)
                .with_step(SyncStep::ReceivingLibrary { done: 15, total: 10 });
            assert_eq!(over.percent, Some(100));
        }

        #[test]
        fn library_saved_does_not_overwrite_previous_step_label() {
            let mut step = None;
            assert!(!record_step(&mut step, SyncStep::SavingLibrary { total: 5 }));
            assert!(record_step(&mut step, SyncStep::LibrarySaved));
            assert_eq!(step, Some(SyncStep::SavingLibrary { total: 5 }));

            let progress = WebSyncProgress::new(WebSyncPhase::Receiving, 10);
            let shown = progress.with_step(step.expect("step kept"));
            assert_eq!(shown.label, "Saving what Zotero sent…");
            assert_eq!(shown.percent, None);
        }

        #[test]
        fn unsupported_error_does_not_mark_transport_failed() {
            let http = FakeHttp::new(|_| Err(CoreError::Unsupported("too large".to_owned())));
            let (tx, _rx) = mpsc::channel();
            let cancel = AtomicBool::new(false);
            let tracked = ProgressHttp::new(&http, &tx, &cancel);
            let req = HttpRequest {
                method: "GET".to_owned(),
                url: "https://api.zotero.org/users/42/items/ABCD1234/file".to_owned(),
                headers: BTreeMap::new(),
                body: None,
                timeout_ms: None,
            };
            let _ = tracked.send(req);
            assert!(
                !tracked.seen().transport_failed,
                "CoreError::Unsupported must not be reported as offline"
            );
            let explained = tracked.explain(&anyhow::anyhow!("the file is larger than 1024 MB"));
            assert_eq!(explained.kind, WebSyncErrorKind::Failed);
        }

        #[gpui::test]
        fn stop_clears_percent_and_first_items_message_respects_db_path_and_saving_copy(
            cx: &mut gpui::TestAppContext,
        ) {
            use gpui::AppContext as _;

            let state = cx.update(|cx| {
                cx.new(|_| AppState::open(None, true).expect("open the demo library"))
            });
            state.update(cx, |st, cx| {
                let db_path = st.db_path.clone();
                st.web_sync.running = true;
                st.web_sync.cancel = Some(Arc::new(AtomicBool::new(false)));
                st.web_sync.sync_db_path = Some(db_path);
                st.web_sync.library_was_empty = true;
                st.web_sync.progress = Some(
                    WebSyncProgress::new(WebSyncPhase::Receiving, 10)
                        .with_step(SyncStep::SavingLibrary { total: 4 }),
                );
                assert_eq!(
                    st.first_items_message().as_deref(),
                    Some("Saving what Zotero sent. Your items will appear here in a moment.")
                );

                // Guard against stale message from a different library path.
                st.web_sync.sync_db_path = Some("/other/library.sqlite".to_owned());
                assert_eq!(st.first_items_message(), None);

                // Stop clears percent on both cancel_web_sync and apply_web_sync_progress.
                let mut progress = WebSyncProgress::new(WebSyncPhase::Receiving, 10);
                progress.percent = Some(22);
                st.web_sync.progress = Some(progress.clone());
                st.cancel_web_sync(cx);
                let after_cancel = st.web_sync.progress().expect("progress kept while stopping");
                assert_eq!(after_cancel.label, "Stopping sync…");
                assert_eq!(after_cancel.percent, None);

                st.apply_web_sync_progress(st.web_sync.generation, progress, cx);
                let after_apply = st.web_sync.progress().expect("progress kept while stopping");
                assert_eq!(after_apply.label, "Stopping sync…");
                assert_eq!(after_apply.percent, None);
            });
        }

        #[test]
        fn lost_connection_is_reported_as_offline() {
            let db = RusqliteBackend::open_library(":memory:").expect("open library");
            let http = FakeHttp::new(|_| Err(CoreError::Io("dns error".to_owned())));
            let (tx, _rx) = mpsc::channel();

            let err = run_sync(&job(), &db, &http, &tx).expect_err("no network fails");

            assert_eq!(err.kind, WebSyncErrorKind::Offline);
        }

        #[test]
        fn library_set_to_off_makes_no_requests() {
            let db = RusqliteBackend::open_library(":memory:").expect("open library");
            db.execute(
                "INSERT OR REPLACE INTO sync_state(name, value) VALUES('mode', 'off')",
                &[],
            )
            .expect("turn sync off");
            let http = FakeHttp::new(|_| reply(200, "{}"));
            let (tx, _rx) = mpsc::channel();

            let err = run_sync(&job(), &db, &http, &tx).expect_err("sync is off");

            assert_eq!(err.kind, WebSyncErrorKind::TurnedOff);
            assert_eq!(http.calls(), 0);
        }

        #[test]
        fn stop_request_ends_the_sync_before_the_next_request() {
            let db = RusqliteBackend::open_library(":memory:").expect("open library");
            let http = FakeHttp::new(|_| reply(200, "{}"));
            let (tx, _rx) = mpsc::channel();
            let job = job();
            job.cancel.store(true, Ordering::Relaxed);

            let err = run_sync(&job, &db, &http, &tx).expect_err("a stopped sync fails");

            assert_eq!(err.kind, WebSyncErrorKind::Cancelled);
            assert_eq!(http.calls(), 0);
        }

        #[test]
        fn empty_remote_library_syncs_and_reports_the_phases_it_went_through() {
            let db = RusqliteBackend::open_library(":memory:").expect("open library");
            let http = FakeHttp::new(|req| {
                if req.url.ends_with("/keys/current") {
                    return reply(
                        200,
                        r#"{"userID":42,"username":"ada","access":{"user":{"library":true,"write":false,"files":false},"groups":{}}}"#,
                    );
                }
                if req.method == "GET"
                    && (req.url.contains("/collections")
                        || (req.url.contains("/items") && req.url.contains("format=versions")))
                {
                    return reply(200, "{}");
                }
                reply(404, "")
            });
            let (tx, rx) = mpsc::channel();

            let summary = run_sync(&job(), &db, &http, &tx).expect("the sync finishes");

            assert_eq!(summary.pulled_items, 0);
            assert_eq!(summary.pushed_items, 0);
            assert_eq!(summary.webdav_error, None);
            assert_eq!(describe_summary(&summary), "Your library is up to date");
            let seen = phases(&rx);
            assert_eq!(seen.first(), Some(&WebSyncPhase::CheckingAccount));
            assert!(seen.contains(&WebSyncPhase::Receiving), "phases: {seen:?}");
            assert_eq!(
                state_value(&db, "web_username").as_deref(),
                Some("ada"),
                "the account name is kept for the Settings page"
            );
        }
    }
}
