//! Standalone `.bib` library mode and bidirectional Better BibTeX auto-export sync.
//!
//! Keeps an in-memory SQLite library backed by a single `.bib` file on disk (zero changes to
//! `library.sqlite`), or watches bidirectional linked `.bib` auto-exports in normal SQLite mode.
//! All work runs inline on the throttled 1 s poll with zero extra threads and zero disk I/O when
//! neither a standalone `.bib` session nor a bidirectional auto-export is active.

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::Context;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::libraries::USER_LIBRARY;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_services::bbt_service::{self, AutoExportOptions, AutoExportScheduler};
#[cfg(not(target_arch = "wasm32"))]
use zn_services::live_bib_service::{self, LiveBibSession, LiveBibSyncOutcome};

#[cfg(not(target_arch = "wasm32"))]
use crate::demo::seed_demo_library;
#[cfg(not(target_arch = "wasm32"))]
use crate::types::{ActiveTab, LibraryView};
use crate::types::{StandaloneBibStatus, ToastKind};

use super::AppState;

/// Minimum interval between disk checks for live `.bib` sync (never runs on every frame).
#[cfg(not(target_arch = "wasm32"))]
const LIVE_BIB_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct SavedMainLibrary {
    db_path: String,
    is_demo: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct ResetFlagGuard(Arc<AtomicBool>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ResetFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Live `.bib` session & bidirectional auto-export poll state owned by [`AppState`].
#[derive(Default)]
pub struct LiveBibAppState {
    #[cfg(not(target_arch = "wasm32"))]
    session: Option<LiveBibSession>,
    #[cfg(not(target_arch = "wasm32"))]
    saved_library: Option<SavedMainLibrary>,
    #[cfg(not(target_arch = "wasm32"))]
    last_status: String,
    #[cfg(not(target_arch = "wasm32"))]
    dirty: bool,
    #[cfg(not(target_arch = "wasm32"))]
    last_poll: Option<Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    bidirectional_scheduler: Arc<Mutex<AutoExportScheduler>>,
    #[cfg(not(target_arch = "wasm32"))]
    cached_has_bidirectional: Option<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    poll_in_flight: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) pending_open_bib_picker: bool,
    #[cfg(not(target_arch = "wasm32"))]
    recovery_notice_checked: bool,
}

/// Where a copy written at quit is noted, for the next start to report.
#[cfg(not(target_arch = "wasm32"))]
fn recovery_notice_path() -> Option<std::path::PathBuf> {
    super::prefs_path().map(|prefs| prefs.with_file_name("bib-recovery.txt"))
}

#[cfg(not(target_arch = "wasm32"))]
fn note_recovery_copy(notice: &Path, copy: &Path) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(dir) = notice.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(notice)?;
    writeln!(file, "{}", copy.display())
}

/// The message about the copies noted since the last start; the note is then gone.
#[cfg(not(target_arch = "wasm32"))]
fn take_recovery_notice(notice: &Path) -> Option<String> {
    let noted = std::fs::read_to_string(notice).ok()?;
    if let Err(err) = std::fs::remove_file(notice) {
        eprintln!("Warning: could not remove {}: {err}", notice.display());
    }
    let copies = noted
        .lines()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    (!copies.is_empty()).then(|| {
        zn_i18n::tf(
            zn_i18n::MsgId::StateLiveBibUnsavedCopies,
            &[("copies", zn_i18n::Arg::Ltr(&copies))],
        )
    })
}

#[cfg(not(target_arch = "wasm32"))]
impl LiveBibAppState {
    pub(crate) fn mark_dirty(&mut self) {
        if self.session.is_some() {
            self.dirty = true;
            self.last_status = zn_i18n::t(zn_i18n::MsgId::StateLiveBibUnsaved).to_string();
        }
    }

    /// Whether a standalone `.bib` session is open and needs frequent polling.
    /// Bidirectional auto-exports are checked on the regular idle poll and wake the window on change.
    pub(crate) fn is_active(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn invalidate_bidirectional_cache(&mut self) {
        self.cached_has_bidirectional = None;
    }

    fn reset_session_ui(&mut self) {
        self.last_status.clear();
        self.dirty = false;
        self.last_poll = None;
        self.cached_has_bidirectional = None;
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn has_any_bidirectional_auto_export(db: &dyn SqlBackend) -> bool {
    let Ok(rows) = db.query_rows("SELECT options FROM bbt_autoexport", &[]) else {
        return false;
    };
    rows.iter().any(|row| {
        row.get_str("options").is_some_and(|raw| {
            serde_json::from_str::<AutoExportOptions>(raw).is_ok_and(|opts| opts.bidirectional)
        })
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn file_name_for_path(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

impl AppState {
    /// Open a standalone `.bib` file directly into an isolated in-memory library (used by CLI
    /// startup `zinc-gpui refs.bib` and tests; never touches `library.sqlite`).
    pub fn open_bib_file_sync(path: &Path) -> anyhow::Result<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (bib_db, session) = live_bib_service::open_standalone_bib(path)
                .map_err(|e| anyhow::anyhow!("failed to open {}: {e}", path.display()))?;
            let attachments_base_dir = path.parent().map(|p| p.to_string_lossy().into_owned());
            let mut state = Self::build_from_backend(
                Box::new(bib_db),
                ":memory:".to_owned(),
                attachments_base_dir,
                false,
                false,
                true,
            )?;
            state.live_bib.session = Some(session);
            state.live_bib.last_status =
                zn_i18n::t(zn_i18n::MsgId::StateLiveBibLiveTwoWay).to_string();
            state.live_bib.dirty = false;
            state.live_bib.last_poll = Some(Instant::now());
            Ok(state)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = path;
            Err(anyhow::anyhow!(
                "Opening standalone .bib files requires the desktop app"
            ))
        }
    }

    /// Switch the running window into standalone `.bib` mode backed by `path`, remembering the
    /// current SQLite library so [`Self::close_bib_file`] can return to it cleanly.
    pub fn open_bib_file(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(mut existing) = self.live_bib.session.take() {
                let save_res = live_bib_service::save_live_bib_now(&*self.db, &mut existing, true);
                if let Err(err) = save_res {
                    self.live_bib.session = Some(existing);
                    let msg = format!("Could not save current .bib file before switching: {err}");
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastSaveBibErr).to_string(),
                        Some(msg.clone()),
                        ToastKind::Error,
                        cx,
                    );
                    return Err(msg);
                }
            }

            let (bib_db, session) = match live_bib_service::open_standalone_bib(path) {
                Ok(pair) => pair,
                Err(err) => {
                    let msg = err.to_string();
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::AppDesktopOpenBibErr).to_string(),
                        Some(msg.clone()),
                        ToastKind::Error,
                        cx,
                    );
                    return Err(msg);
                }
            };

            if self.live_bib.saved_library.is_none() {
                self.live_bib.saved_library = Some(SavedMainLibrary {
                    db_path: self.db_path.clone(),
                    is_demo: self.is_demo,
                });
            }

            self.db = Box::new(bib_db);
            self.db_path = ":memory:".to_owned();
            self.attachments_base_dir = path.parent().map(|p| p.to_string_lossy().into_owned());
            self.is_demo = false;
            self.bbt = Default::default();
            self.reset_view_for_library_swap();

            let file_name = file_name_for_path(&session.bib_path);
            self.live_bib.session = Some(session);
            self.live_bib.last_status =
                zn_i18n::t(zn_i18n::MsgId::StateLiveBibLiveTwoWay).to_string();
            self.live_bib.dirty = false;
            self.live_bib.last_poll = Some(Instant::now());

            self.reload_all_sync();
            self.select_first_item_after_swap();
            self.sync_services_selection();

            let count = self.items.len();
            self.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastOpenedFile, &[("name", zn_i18n::Arg::Ltr(&file_name))]),
                Some(zn_i18n::tp(
                    zn_i18n::MsgId::ToastLoadedBibEntries,
                    count as i64,
                    &[("count", zn_i18n::Arg::Int(count as i64))],
                )),
                ToastKind::Success,
                cx,
            );
            cx.notify();
            Ok(())
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, cx);
            Err("Opening standalone .bib files requires the desktop app".to_owned())
        }
    }

    /// Flush any pending `.bib` edits to disk and return to the saved main SQLite library.
    pub fn close_bib_file(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(mut session) = self.live_bib.session.take() else {
                return Ok(());
            };
            if let Err(err) = live_bib_service::save_live_bib_now(&*self.db, &mut session, true) {
                self.live_bib.session = Some(session);
                let msg = format!("Could not save .bib file before returning: {err}");
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastSaveBibErr).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                return Err(msg);
            }

            let reopened = self.reopen_main_library(self.live_bib.saved_library.as_ref());
            let (db, db_path, attachments_base_dir, is_demo) = match reopened {
                Ok(v) => v,
                Err(msg) => {
                    self.live_bib.session = Some(session);
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastReturnToLibErr).to_string(),
                        Some(msg.clone()),
                        ToastKind::Error,
                        cx,
                    );
                    return Err(msg);
                }
            };
            self.live_bib.saved_library = None;

            self.db = db;
            self.db_path = db_path;
            self.attachments_base_dir = attachments_base_dir;
            self.is_demo = is_demo;
            self.bbt = Default::default();
            self.live_bib.reset_session_ui();
            self.reset_view_for_library_swap();

            if !self.is_demo && !self.db_path.trim().is_empty() && self.db_path != ":memory:" {
                self.services.start_db_watcher(&self.db_path);
            }
            self.reload_all_sync();
            self.select_first_item_after_swap();
            self.sync_services_selection();

            cx.notify();
            Ok(())
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
            Err("Opening standalone .bib files requires the desktop app".to_owned())
        }
    }

    /// Read-only status snapshot for the standalone `.bib` banner, or `None` in normal SQLite mode.
    pub fn standalone_bib_status(&self) -> Option<StandaloneBibStatus> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let session = self.live_bib.session.as_ref()?;
            let path = session.bib_path.display().to_string();
            let file_name = file_name_for_path(&session.bib_path);
            let last_status = if self.live_bib.last_status.is_empty() {
                zn_i18n::t(zn_i18n::MsgId::StateLiveBibLiveTwoWay).to_string()
            } else {
                self.live_bib.last_status.clone()
            };
            Some(StandaloneBibStatus {
                path,
                file_name,
                last_status,
                dirty: self.live_bib.dirty,
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Whether the app is currently viewing a standalone `.bib` file instead of `library.sqlite`.
    pub fn is_standalone_bib(&self) -> bool {
        self.standalone_bib_status().is_some()
    }

    /// Immediately write the active standalone `.bib` session to disk, preserving formatting,
    /// header comments, `@preamble`, and custom fields.
    pub fn save_standalone_bib_now(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(mut session) = self.live_bib.session.take() else {
                return;
            };
            let res = live_bib_service::save_live_bib_now(&*self.db, &mut session, true);
            self.live_bib.session = Some(session);
            match res {
                Ok(written) => {
                    self.live_bib.dirty = false;
                    self.live_bib.last_status = format!("Saved ({written} entries)");
                    self.live_bib.last_poll = Some(Instant::now());
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastSavedBib).to_string(),
                        Some(zn_i18n::tf(zn_i18n::MsgId::ToastSavedBibEntries, &[("count", zn_i18n::Arg::Int(written as i64))])),
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(err) => {
                    let msg = err.to_string();
                    self.live_bib.last_status = format!("Save failed: {msg}");
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastSaveBibErr).to_string(), Some(msg), ToastKind::Error, cx);
                }
            }
            cx.notify();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
        }
    }

    /// Flush standalone `.bib` changes silently during app shutdown so no edits are lost.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn flush_standalone_bib_on_quit(&mut self) {
        if let Some(mut session) = self.live_bib.session.take() {
            if let Err(err) = live_bib_service::save_live_bib_now(&*self.db, &mut session, true) {
                // The file cannot take the changes now: keep them beside it.
                match live_bib_service::save_recovery_copy(&*self.db, &session) {
                    Ok(copy) => {
                        eprintln!(
                            "Warning: {err}. Unsaved changes are in {}",
                            copy.display()
                        );
                        if let Some(notice) = recovery_notice_path()
                            && let Err(note_err) = note_recovery_copy(&notice, &copy)
                        {
                            eprintln!("Warning: could not note the copy: {note_err}");
                        }
                    }
                    Err(copy_err) => eprintln!(
                        "Warning: {err}. Unsaved changes could not be kept: {copy_err}"
                    ),
                }
            }
            self.live_bib.session = Some(session);
            self.live_bib.dirty = false;
        }
    }

    /// Consume a pending request from `MenuAction::OpenBibFile` to open the native `.bib` picker.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn take_pending_open_bib_picker(&mut self) -> bool {
        std::mem::take(&mut self.live_bib.pending_open_bib_picker)
    }

    /// Enable or disable two-way sync on an existing Better BibTeX automatic export.
    pub fn toggle_auto_export_bidirectional(
        &mut self,
        id: i64,
        bidirectional: bool,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match bbt_service::set_auto_export_bidirectional(&*self.db, id, bidirectional) {
                Ok(true) => {
                    self.live_bib.invalidate_bidirectional_cache();
                    self.services.acknowledge_db_self_write();
                    self.toast(
                        if bidirectional {
                            zn_i18n::t(zn_i18n::MsgId::ToastTwoWaySyncEnabled).to_string()
                        } else {
                            zn_i18n::t(zn_i18n::MsgId::ToastTwoWaySyncDisabled).to_string()
                        },
                        Some(if bidirectional {
                            zn_i18n::t(zn_i18n::MsgId::ToastTwoWaySyncEnabledDesc).to_string().to_owned()
                        } else {
                            zn_i18n::t(zn_i18n::MsgId::ToastTwoWaySyncDisabledDesc).to_string().to_owned()
                        }),
                        ToastKind::Info,
                        cx,
                    );
                    cx.notify();
                }
                Ok(false) => {
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastAutoExportNotFound).to_string(), None, ToastKind::Error, cx);
                }
                Err(err) => {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastUpdateTwoWaySyncErr).to_string(),
                        Some(err.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (id, bidirectional);
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastTwoWaySyncDesktopOnly).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Add an automatic export and optionally enable two-way sync on it in one step.
    pub fn bbt_add_auto_export_with_bidirectional(
        &mut self,
        path: &str,
        format: &str,
        collection_key: Option<String>,
        on_idle: bool,
        bidirectional: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let options = AutoExportOptions {
                bidirectional,
                ..Default::default()
            };
            self.add_auto_export_with(path, format, collection_key, on_idle, options, cx)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = bidirectional;
            self.bbt_add_auto_export(path, format, collection_key, on_idle, cx)
        }
    }

    /// Run live `.bib` sync (standalone file OR bidirectional auto-exports) if at least 1 s has
    /// elapsed since the previous check. Returns `true` when UI state changed synchronously.
    ///
    /// For file-backed desktop SQLite libraries, checks a cached flag first (zero SQLite work when
    /// no bidirectional auto-exports exist) and dispatches any SQLite + disk polling off the UI
    /// thread so the 1 s timer never blocks scrolling.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_live_bib_if_due(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::replace(&mut self.live_bib.recovery_notice_checked, true)
            && let Some(message) = recovery_notice_path().and_then(|p| take_recovery_notice(&p))
        {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastUnsavedBibKept).to_string(),
                Some(message),
                ToastKind::Error,
                cx,
            );
        }
        let now = Instant::now();
        if let Some(last) = self.live_bib.last_poll
            && now.duration_since(last) < LIVE_BIB_POLL_INTERVAL
        {
            return false;
        }
        self.live_bib.last_poll = Some(now);

        let local_sync_busy = {
            let status = self.zotero_local_view().status;
            status.busy || status.state == super::zotero_local_sync::ZoteroLocalState::Starting
        };
        if self.web_sync.is_running() || local_sync_busy || self.bbt_refreshing_keys() {
            return false;
        }

        // Standalone `.bib` sessions use an in-memory DB; poll directly.
        if self.live_bib.session.is_some() {
            return self.poll_live_bib_now(cx);
        }

        // Fast zero-SQLite steady-state guard when we already know no bidirectional auto-export exists.
        if self.live_bib.cached_has_bidirectional == Some(false) {
            return false;
        }

        if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
            return self.poll_live_bib_now(cx);
        }

        if self
            .live_bib
            .poll_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        let db_path = self.db_path.clone();
        let scheduler = Arc::clone(&self.live_bib.bidirectional_scheduler);
        let in_flight_guard = ResetFlagGuard(Arc::clone(&self.live_bib.poll_in_flight));
        let db_guard = self.services.begin_db_self_write();

        let known = self.live_bib.cached_has_bidirectional == Some(true);
        let job = cx.background_executor().spawn(async move {
            let _in_flight_guard = in_flight_guard;
            let _db_guard = db_guard;
            // The library is only opened when a file changed. Not looked up by the window: a
            // `.bib` file on a network drive can take seconds to answer.
            if known
                && scheduler
                    .lock()
                    .is_ok_and(|sched| sched.bidirectional_files_unchanged())
            {
                return None;
            }
            let Ok(db) = super::bbt_app::open_bbt_worker_db(&db_path) else {
                return None;
            };
            let has_bidir = has_any_bidirectional_auto_export(&db);
            if !has_bidir {
                drop(db);
                return Some((db_path, false, None, Vec::new()));
            }
            let outcomes = scheduler
                .lock()
                .ok()
                .and_then(|mut sched| sched.poll_bidirectional_imports(&db).ok())
                .unwrap_or_default();
            drop(db);

            let mut reloaded_any = false;
            let mut total_added = 0usize;
            let mut total_updated = 0usize;
            let mut total_removed = 0usize;
            let mut total_kept = 0usize;
            let mut paused = Vec::new();
            for (_id, outcome) in outcomes {
                match outcome {
                    LiveBibSyncOutcome::ReloadedFromDisk {
                        added,
                        updated,
                        removed,
                        kept,
                    } => {
                        reloaded_any = true;
                        total_added += added;
                        total_updated += updated;
                        total_removed += removed;
                        total_kept += kept;
                    }
                    LiveBibSyncOutcome::Paused { path } => paused.push(path),
                    _ => {}
                }
            }
            let summary =
                reloaded_any.then_some((total_added, total_updated, total_removed, total_kept));
            Some((db_path, true, summary, paused))
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Some((db_path, has_bidir, summary, paused)) = job.await else {
                return;
            };
            let _ = this.update(cx, |st, cx| {
                if st.db_path != db_path || st.is_standalone_bib() {
                    return;
                }
                st.live_bib.cached_has_bidirectional = Some(has_bidir);
                if !paused.is_empty() {
                    st.window_news.raise();
                    st.services.acknowledge_db_self_write();
                    for path in &paused {
                        st.toast_bib_paused(path, cx);
                    }
                    cx.notify();
                }
                if let Some((total_added, total_updated, total_removed, total_kept)) = summary {
                    st.window_news.raise();
                    st.services.acknowledge_db_self_write();
                    st.reload_all_async(cx);
                    st.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastSyncedLinkedBib).to_string(),
                        Some(zn_i18n::tf(
                                zn_i18n::MsgId::ToastReloadedFromDisk,
                                &[
                                    ("added", zn_i18n::Arg::Int(total_added as i64)),
                                    ("updated", zn_i18n::Arg::Int(total_updated as i64)),
                                    ("removed", zn_i18n::Arg::Int(total_removed as i64)),
                                ],
                            )),
                        ToastKind::Info,
                        cx,
                    );
                    st.toast_kept_bib_entries(total_kept, cx);
                }
            });
        })
        .detach();

        false
    }

    /// Immediately run one live `.bib` sync pass (unthrottled; used by tests and by the 1 s poll).
    pub fn poll_live_bib_now(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let local_sync_busy = {
                let status = self.zotero_local_view().status;
                status.busy || status.state == super::zotero_local_sync::ZoteroLocalState::Starting
            };
            if self.web_sync.is_running() || local_sync_busy || self.bbt_refreshing_keys() {
                return false;
            }

            if let Some(mut session) = self.live_bib.session.take() {
                let outcome = live_bib_service::poll_live_bib_sync(&*self.db, &mut session, true);
                self.live_bib.session = Some(session);
                return match outcome {
                    Ok(LiveBibSyncOutcome::Unchanged) => {
                        let paused = zn_i18n::t(zn_i18n::MsgId::StateLiveBibPausedBanner);
                        if self.live_bib.last_status != paused.as_str() {
                            return false;
                        }
                        self.live_bib.last_status =
                            zn_i18n::t(zn_i18n::MsgId::StateLiveBibLiveTwoWay).to_string();
                        cx.notify();
                        true
                    }
                    Ok(LiveBibSyncOutcome::Paused { .. }) => {
                        let paused = zn_i18n::t(zn_i18n::MsgId::StateLiveBibPausedBanner);
                        if self.live_bib.last_status == paused.as_str() {
                            return false;
                        }
                        self.live_bib.last_status = paused.to_string();
                        cx.notify();
                        true
                    }
                    Ok(LiveBibSyncOutcome::ReloadedFromDisk {
                        added,
                        updated,
                        removed,
                        kept,
                    }) => {
                        self.reload_items_sync();
                        self.load_selected_detail_sync();
                        self.live_bib.dirty = false;
                        self.live_bib.last_status =
                            format!("Reloaded from disk (+{added} ~{updated} -{removed})");
                        self.toast_kept_bib_entries(kept, cx);
                        cx.notify();
                        true
                    }
                    Ok(LiveBibSyncOutcome::SavedToDisk { written }) => {
                        self.live_bib.dirty = false;
                        self.live_bib.last_status = format!("Saved ({written} entries)");
                        cx.notify();
                        true
                    }
                    Err(err) => {
                        self.live_bib.last_status = format!("Sync error: {err}");
                        cx.notify();
                        true
                    }
                };
            }

            // Normal SQLite library mode: fast guard so zero work is done when no bidirectional
            // auto-exports exist.
            let has_bidir = has_any_bidirectional_auto_export(&*self.db);
            self.live_bib.cached_has_bidirectional = Some(has_bidir);
            if !has_bidir {
                return false;
            }

            let results = self
                .live_bib
                .bidirectional_scheduler
                .lock()
                .ok()
                .map(|mut sched| sched.poll_bidirectional_imports(&*self.db));

            let Some(Ok(outcomes)) = results else {
                return false;
            };
            let mut reloaded_any = false;
            let mut total_added = 0usize;
            let mut total_updated = 0usize;
            let mut total_removed = 0usize;
            let mut total_kept = 0usize;
            for (_id, outcome) in outcomes {
                match outcome {
                    LiveBibSyncOutcome::ReloadedFromDisk {
                        added,
                        updated,
                        removed,
                        kept,
                    } => {
                        reloaded_any = true;
                        total_added += added;
                        total_updated += updated;
                        total_removed += removed;
                        total_kept += kept;
                    }
                    LiveBibSyncOutcome::Paused { path } => {
                        self.services.acknowledge_db_self_write();
                        self.toast_bib_paused(&path, cx);
                    }
                    _ => {}
                }
            }
            if reloaded_any {
                self.services.acknowledge_db_self_write();
                self.reload_items_sync();
                self.load_selected_detail_sync();
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastSyncedLinkedBib).to_string(),
                    Some(zn_i18n::tf(
                        zn_i18n::MsgId::ToastReloadedFromDisk,
                        &[
                            ("added", zn_i18n::Arg::Int(total_added as i64)),
                            ("updated", zn_i18n::Arg::Int(total_updated as i64)),
                            ("removed", zn_i18n::Arg::Int(total_removed as i64)),
                        ],
                    )),
                    ToastKind::Info,
                    cx,
                );
                self.toast_kept_bib_entries(total_kept, cx);
                return true;
            }
            false
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
            false
        }
    }

    /// Tell the user that a linked `.bib` export stopped, and why.
    #[cfg(not(target_arch = "wasm32"))]
    fn toast_bib_paused(&mut self, path: &Path, cx: &mut Context<Self>) {
        let file = file_name_for_path(path);
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastTwoWaySyncPaused).to_string(),
            Some(zn_i18n::tf(
                zn_i18n::MsgId::StateLiveBibUnfinishedEntry,
                &[("file", zn_i18n::Arg::Ltr(&file))],
            )),
            ToastKind::Info,
            cx,
        );
    }

    /// Tell the user that a mass removal in a `.bib` file deleted nothing.
    #[cfg(not(target_arch = "wasm32"))]
    fn toast_kept_bib_entries(&mut self, kept: usize, cx: &mut Context<Self>) {
        if kept == 0 {
            return;
        }
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastRemovedEntriesKept).to_string(),
            Some(format!(
                "{kept} entries disappeared from the .bib file at once, so their items were \
                 kept. Delete them in Zinc if you meant to remove them; otherwise they return \
                 to the file at the next change."
            )),
            ToastKind::Info,
            cx,
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn reset_view_for_library_swap(&mut self) {
        self.library_id = USER_LIBRARY;
        self.view = LibraryView::MyLibrary;
        self.active_tab = ActiveTab::Library;
        self.open_dialog = None;
        self.tag_filter.clear();
        self.filter_query.clear();
        self.active_advanced_search = None;
        self.selected_keys.clear();
        self.primary_selected = None;
        self.focus_index = 0;
        self.selected_detail = None;
        self.expanded_items.clear();
        self.item_children.clear();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn select_first_item_after_swap(&mut self) {
        if let Some(first) = self.items.first().map(|i| i.key.clone()) {
            self.selected_keys = vec![first.clone()];
            self.primary_selected = Some(first);
            self.focus_index = 0;
            self.load_selected_detail_sync();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn reopen_main_library(
        &self,
        saved: Option<&SavedMainLibrary>,
    ) -> Result<(Box<dyn SqlBackend>, String, Option<String>, bool), String> {
        if let Some(saved) = saved {
            if saved.is_demo {
                let db = RusqliteBackend::open_library(":memory:")
                    .map_err(|e| format!("Could not reopen demo library: {e}"))?;
                let sample_pdf = super::find_sample_pdf();
                seed_demo_library(&db, sample_pdf.as_deref());
                return Ok((Box::new(db), ":memory:".to_owned(), None, true));
            }
            if saved.db_path.trim().is_empty() || saved.db_path == ":memory:" {
                let db = RusqliteBackend::open_library(":memory:")
                    .map_err(|e| format!("Could not reopen in-memory library: {e}"))?;
                return Ok((Box::new(db), ":memory:".to_owned(), None, false));
            }
            let db = RusqliteBackend::open_library(&saved.db_path)
                .map_err(|e| format!("Could not reopen {}: {e}", saved.db_path))?;
            return Ok((
                Box::new(db),
                saved.db_path.clone(),
                super::linked_files_base_dir(&saved.db_path),
                false,
            ));
        }

        if let Some(p) = super::default_user_db_path().filter(|p| p.exists()) {
            let path = p.to_string_lossy().into_owned();
            let base = super::linked_files_base_dir(&path);
            super::library_backup::backup_once(&path)
                .map_err(|e| format!("Could not back up library before opening: {e}"))?;
            let db = RusqliteBackend::open_library(&path)
                .map_err(|e| format!("Could not open {path}: {e}"))?;
            Ok((Box::new(db), path, base, false))
        } else {
            let db = RusqliteBackend::open_library(":memory:")
                .map_err(|e| format!("Could not open demo library: {e}"))?;
            let sample_pdf = super::find_sample_pdf();
            seed_demo_library(&db, sample_pdf.as_deref());
            Ok((Box::new(db), ":memory:".to_owned(), None, true))
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn a_copy_written_at_quit_is_reported_once_at_the_next_start() {
        let dir = std::env::temp_dir().join(format!("zn-bib-notice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let notice = dir.join("bib-recovery.txt");
        assert_eq!(take_recovery_notice(&notice), None);

        for copy in ["refs (Zinc copy).bib", "thesis (Zinc copy).bib"] {
            note_recovery_copy(&notice, &dir.join(copy)).expect("note");
        }
        let message = take_recovery_notice(&notice).expect("message");
        assert!(message.contains("refs (Zinc copy).bib"), "{message}");
        assert!(message.contains("thesis (Zinc copy).bib"), "{message}");
        assert!(message.contains("delete the copy"), "{message}");
        assert_eq!(take_recovery_notice(&notice), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
