//! Better BibTeX in the desktop app: citation keys that stay up to date, pin and unpin,
//! "Copy Citation Key", the settings behind Settings > Better BibTeX and automatic exports.
//!
//! The work is done by `zn_services::bbt_service` on the app's own database connection; this
//! file connects it to the window (toasts, list refresh, clipboard, the 400 ms poll).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
use std::cell::Cell;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{ClipboardItem, Context};
use serde_json::{Map, Value};
use zn_base::error::CoreError;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlBackend;
use zn_db::db::items::ItemDetail;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_services::bbt_service::{
    self, AutoExport, AutoExportOptions, AutoExportStatus, BbtSettings, FormulaPreview,
    NewAutoExport,
};

use crate::types::ToastKind;

use super::AppState;

/// Items given a key per poll while the library is being filled in after opening.
const BACKFILL_CHUNK: usize = 200;

/// The most waiting items whose citation keys the window makes itself while it draws (about
/// 0.3 ms each). More than that, as after opening, importing or syncing a library, is left to the
/// background check, which reports how far it is ([`AppState::library_update`]).
const KEYS_MADE_WHILE_DRAWING: usize = 50;

/// Pause of the background check between two groups of keys, so an edit does not have to wait
/// until all keys are made before it can be saved.
#[cfg(not(target_arch = "wasm32"))]
const KEY_WRITE_PAUSE: Duration = Duration::from_millis(15);

/// Page cache of the background check while it makes many keys. Each key also changes the
/// quick-search index; with the usual 4 MB that index does not fit, and the keys take ten times
/// as long. Freed with the connection when the check ends.
#[cfg(not(target_arch = "wasm32"))]
const MANY_KEYS_CACHE: &str = "PRAGMA cache_size = -32768;";

/// Minimum interval between idle background BBT checks when no auto-exports or auto-pin delay
/// are configured and no items have changed, keeping steady-state scrolling at zero SQLite work.
#[cfg(not(target_arch = "wasm32"))]
const BBT_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(not(target_arch = "wasm32"))]
struct ResetFlagGuard(Arc<AtomicBool>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ResetFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// How far the background check is with a large number of citation keys; `total` is 0 when it is
/// not making any.
#[derive(Default)]
struct KeyWork {
    done: AtomicUsize,
    total: AtomicUsize,
}

/// Ends the reported work however the check ends.
#[cfg(not(target_arch = "wasm32"))]
struct EndKeyWork(Arc<KeyWork>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for EndKeyWork {
    fn drop(&mut self) {
        self.0.total.store(0, Ordering::Release);
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum BbtRefreshMsg {
    Progress(usize, usize),
    Done(Result<usize, String>),
}

#[cfg(not(target_arch = "wasm32"))]
struct BbtRefreshJob {
    generation: u64,
    db_path: String,
    toast_id: u64,
    rx: mpsc::Receiver<BbtRefreshMsg>,
}

/// File size and modification time of the database and its WAL journal, used to skip opening a
/// background SQLite connection when nothing on disk has changed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DbFileStamp {
    main: (bool, u64, Option<std::time::SystemTime>),
    wal: (bool, u64, Option<std::time::SystemTime>),
}

#[cfg(not(target_arch = "wasm32"))]
impl DbFileStamp {
    fn read(db_path: &str) -> Option<Self> {
        let trimmed = db_path.trim();
        if trimmed.is_empty() || trimmed == ":memory:" {
            return None;
        }
        let stamp_one = |path: &std::path::Path| match std::fs::metadata(path) {
            Ok(meta) => (true, meta.len(), meta.modified().ok()),
            Err(_) => (false, 0, None),
        };
        let mut wal = std::ffi::OsString::from(trimmed);
        wal.push("-wal");
        Some(Self {
            main: stamp_one(std::path::Path::new(trimmed)),
            wal: stamp_one(std::path::Path::new(&wal)),
        })
    }
}

/// Decides whether the background BBT check needs to open a SQLite connection right now.
#[cfg(not(target_arch = "wasm32"))]
fn bg_bbt_check_due(
    last_bg_tick: Option<Instant>,
    cached_has_auto_exports: Option<bool>,
    cached_auto_pin_enabled: Option<bool>,
    rev_changed: bool,
    export_due: bool,
    now_elapsed: Duration,
    db_changed: impl FnOnce() -> bool,
) -> (bool, bool) {
    if last_bg_tick.is_none()
        || rev_changed
        || export_due
        || cached_has_auto_exports.is_none()
        || cached_auto_pin_enabled.is_none()
    {
        return (true, false);
    }
    if now_elapsed < BBT_IDLE_POLL_INTERVAL {
        return (false, false);
    }
    // Auto-pin compares `date_modified` against current wall-clock time, so re-check on the
    // idle cadence even if the database file has not changed since the last tick.
    if cached_auto_pin_enabled == Some(true) || db_changed() {
        return (true, false);
    }
    (false, true)
}

/// What the app remembers between polls about Better BibTeX.
#[derive(Default)]
pub struct BbtAppState {
    backfill_done: bool,
    backfill_made: usize,
    key_work: Arc<KeyWork>,
    /// The last background check could not make the waiting keys (the formula does not run, or
    /// the library cannot be opened or written), so the item pane must not promise them.
    keys_stuck: bool,
    /// The item pane shows that a key is still to come, and must be drawn again after the check.
    key_wait_shown: Cell<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    backfill_rx: Option<mpsc::Receiver<usize>>,
    #[cfg(not(target_arch = "wasm32"))]
    backfill_started: bool,
    refreshing_keys: bool,
    refresh_progress: Option<(usize, usize)>,
    #[cfg(not(target_arch = "wasm32"))]
    refresh_generation: u64,
    #[cfg(not(target_arch = "wasm32"))]
    refresh_job: Option<BbtRefreshJob>,
    #[cfg(not(target_arch = "wasm32"))]
    scheduler: Arc<Mutex<bbt_service::AutoExportScheduler>>,
    #[cfg(not(target_arch = "wasm32"))]
    tick_in_flight: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    cached_has_auto_exports: Option<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    cached_auto_pin_enabled: Option<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    last_bg_tick: Option<Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    last_bg_db_stamp: Option<DbFileStamp>,
    #[cfg(not(target_arch = "wasm32"))]
    last_seen_items_revision: u64,
    published_selection: Vec<String>,
    published_style: String,
    #[cfg(not(target_arch = "wasm32"))]
    reported_errors: HashMap<i64, String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl BbtAppState {
    /// Whether keys are being made or refreshed for the whole library.
    pub(crate) fn makes_keys(&self) -> bool {
        self.refreshing_keys || self.backfill_rx.is_some()
    }

    pub(crate) fn invalidate_caches(&mut self) {
        self.cached_has_auto_exports = None;
        self.cached_auto_pin_enabled = None;
        self.last_bg_tick = None;
        self.last_bg_db_stamp = None;
    }
}

fn message_of(e: &CoreError) -> String {
    match e {
        CoreError::Http { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// Opens an already-migrated library database for a short-lived background BBT worker.
///
/// Skips schema migration checks (already run by the main UI connection) and disables
/// SQLite's 256 MiB per-connection mmap / 64 MiB page cache so startup backfill does not
/// double-map `library.sqlite` and spike process `VmHWM`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn open_bbt_worker_db(path: &str) -> Result<RusqliteBackend, CoreError> {
    let db = if path == ":memory:" {
        RusqliteBackend::open_in_memory()?
    } else {
        RusqliteBackend::open_file(path)?
    };
    db.execute_batch(
        "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA cache_size = -4096; PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 0;",
    )?;
    Ok(db)
}

impl AppState {
    /// Called with every service poll (about 2 to 3 times a second): brings the citation keys of
    /// new and changed items up to date, fills in keys for the rest of the library after
    /// opening (in small steps), tells the local server what is selected, and runs automatic
    /// exports that are due.
    pub fn bbt_tick(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        #[cfg(target_arch = "wasm32")]
        let now_ms = 0u64;
        self.bbt_tick_impl(now_ms, true, cx);
    }

    /// [`Self::bbt_tick`] with the time given in milliseconds (tests use it).
    pub fn bbt_tick_at(&mut self, now_ms: u64, cx: &mut Context<Self>) {
        self.bbt_tick_impl(now_ms, false, cx);
    }

    fn bbt_tick_impl(&mut self, now_ms: u64, allow_bg: bool, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.bbt.refreshing_keys {
            self.poll_bbt_refresh_keys(cx);
        }
        // Never touch SQLite on the UI thread while a background sync or bulk key refresh
        // holds the write lock; otherwise this 400 ms timer stalls the UI for busy_timeout.
        if self.syncing_library() || self.bbt.refreshing_keys {
            return;
        }

        if self.bbt.published_selection != self.selected_keys
            || self.bbt.published_style != self.cite_style
        {
            self.services
                .set_bbt_hints(&self.selected_keys, &self.cite_style);
            self.bbt.published_selection = self.selected_keys.clone();
            self.bbt.published_style = self.cite_style.clone();
        }
        if let Some(text) = self.services.take_bbt_clipboard() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }

        let use_bg = allow_bg && self.keys_made_in_background();

        #[cfg(not(target_arch = "wasm32"))]
        if use_bg {
            // The jobs below would pass a change by another program off as Zinc's own, so they wait until it is
            // reported. Only the first one does not: it covers what Zinc wrote while it opened the library.
            let hides_change = self.bbt.last_bg_tick.is_some() && self.services.db_change_waits();
            if !self.bbt.backfill_done {
                if let Some(rx) = self.bbt.backfill_rx.as_ref() {
                    match rx.try_recv() {
                        Ok(made) => {
                            self.bbt.backfill_rx = None;
                            self.bbt.backfill_made += made;
                            self.bbt.backfill_done = true;
                            if self.bbt.backfill_made > 0 {
                                self.services.acknowledge_db_self_write();
                                self.item_pane_changed();
                                if self.visible_columns.iter().any(|c| c == "citationKey")
                                    || self.show_card_citekey
                                {
                                    self.reload_all_async(cx);
                                }
                                cx.notify();
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            self.bbt.backfill_rx = None;
                            self.bbt.backfill_done = true;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                } else if !self.bbt.backfill_started
                    && !hides_change
                    // After the first check below: both would make the same keys side by side.
                    && self.bbt.last_bg_tick.is_some()
                    && !self.bbt.tick_in_flight.load(Ordering::Acquire)
                {
                    self.bbt.backfill_started = true;
                    let db_path = self.db_path.clone();
                    let db_guard = self.services.begin_db_self_write();
                    let (tx, rx) = mpsc::channel();
                    let spawned = std::thread::Builder::new()
                        .name("zn-bbt-backfill".into())
                        .spawn(move || {
                            let _db_guard = db_guard;
                            let Ok(db) = open_bbt_worker_db(&db_path) else {
                                let _ = tx.send(0);
                                return;
                            };
                            let mut total_made = 0usize;
                            loop {
                                match bbt_service::backfill_keys_step(&db, BACKFILL_CHUNK) {
                                    Ok(step) => {
                                        total_made += step.made;
                                        if step.done {
                                            break;
                                        }
                                        // Yield briefly between chunks so WAL writes do not starve UI queries.
                                        std::thread::sleep(Duration::from_millis(15));
                                    }
                                    Err(_) => break,
                                }
                            }
                            drop(db);
                            let _ = tx.send(total_made);
                        });
                    if spawned.is_ok() {
                        self.bbt.backfill_rx = Some(rx);
                    } else {
                        self.bbt.backfill_done = true;
                    }
                }
            }

            // Skip opening a background SQLite connection while nothing changed and no scheduled
            // auto-export deadline or auto-pin check is due.
            let cur_rev = self.list_rows_revision();
            let rev_changed = cur_rev != self.bbt.last_seen_items_revision;
            let export_due = self.bbt.cached_has_auto_exports == Some(true)
                && self
                    .bbt
                    .scheduler
                    .lock()
                    .ok()
                    .and_then(|sched| sched.next_due_ms())
                    .is_some_and(|due_ms| now_ms >= due_ms);
            let now_elapsed = self
                .bbt
                .last_bg_tick
                .map(|last| last.elapsed())
                .unwrap_or(Duration::MAX);
            let prev_stamp = self.bbt.last_bg_db_stamp;
            let db_path_for_stamp = &self.db_path;
            let (due, reset_idle_clock) = bg_bbt_check_due(
                self.bbt.last_bg_tick,
                self.bbt.cached_has_auto_exports,
                self.bbt.cached_auto_pin_enabled,
                rev_changed,
                export_due,
                now_elapsed,
                || match (prev_stamp, DbFileStamp::read(db_path_for_stamp)) {
                    (Some(prev), Some(cur)) => prev != cur,
                    _ => true,
                },
            );
            if reset_idle_clock {
                self.bbt.last_bg_tick = Some(Instant::now());
            }
            if due
                && !hides_change
                && self
                    .bbt
                    .tick_in_flight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                self.bbt.last_bg_tick = Some(Instant::now());
                self.bbt.last_seen_items_revision = cur_rev;
                let db_path = self.db_path.clone();
                let base_dir = self.attachment_base_dir().effective;
                let scheduler = Arc::clone(&self.bbt.scheduler);
                let in_flight_guard = ResetFlagGuard(Arc::clone(&self.bbt.tick_in_flight));
                let db_guard = self.services.begin_db_self_write();

                let key_work = Arc::clone(&self.bbt.key_work);
                let open = cx.background_executor().spawn(async move {
                    let stamp = DbFileStamp::read(&db_path);
                    let db = open_bbt_worker_db(&db_path).ok()?;
                    let waiting = bbt_service::keys_waiting(&db, usize::MAX >> 1);
                    if waiting > KEYS_MADE_WHILE_DRAWING {
                        let _ = db.execute_batch(MANY_KEYS_CACHE);
                    }
                    Some((db, db_path, waiting, stamp))
                });
                let work = EndKeyWork(Arc::clone(&key_work));
                let make_keys = move |db: RusqliteBackend, db_path: String| {
                    let _in_flight_guard = in_flight_guard;
                    let _db_guard = db_guard;
                    let mut left = false;
                    let flushed = bbt_service::flush_keys_with_progress(&db, |done, total| {
                        left = done < total;
                        work.0.done.store(done, Ordering::Release);
                        if done > 0 && left {
                            std::thread::sleep(KEY_WRITE_PAUSE);
                        }
                    });
                    let keys_stuck = left || flushed.is_err();
                    let mut keys_changed = flushed.is_ok_and(|n| n > 0);
                    drop(work);
                    let auto_pin_enabled = bbt_service::settings_of(&db).auto_pin_delay > 0.0;
                    if auto_pin_enabled {
                        match bbt_service::auto_pin_due(&db) {
                            Ok(n) => keys_changed |= n > 0,
                            Err(err) => {
                                eprintln!(
                                    "Warning: could not automatically pin citation keys: {err}"
                                );
                            }
                        }
                    }
                    let has_auto_exports = db
                        .query_rows("SELECT 1 FROM bbt_autoexport LIMIT 1", &[])
                        .map(|r| !r.is_empty())
                        .unwrap_or(false);
                    let ran = if has_auto_exports {
                        let base = move || base_dir.clone();
                        scheduler
                            .lock()
                            .map(|mut sched| sched.tick(&db, now_ms, &base, 1))
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    drop(db);
                    (
                        db_path,
                        keys_changed,
                        keys_stuck,
                        has_auto_exports,
                        auto_pin_enabled,
                        ran,
                    )
                };

                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    let Some((db, db_path, waiting, stamp)) = open.await else {
                        let _ = this.update(cx, |st, cx| st.key_check_ended(true, cx));
                        return;
                    };
                    if waiting > KEYS_MADE_WHILE_DRAWING {
                        key_work.done.store(0, Ordering::Release);
                        key_work.total.store(waiting, Ordering::Release);
                        let _ = this.update(cx, |_, cx| cx.notify());
                    }
                    let (db_path, keys_changed, keys_stuck, has_auto_exports, auto_pin_enabled, ran) =
                        cx.background_executor()
                            .spawn(async move { make_keys(db, db_path) })
                            .await;
                    let _ = this.update(cx, |st, cx| {
                        if st.db_path != db_path {
                            return;
                        }
                        st.key_check_ended(keys_stuck, cx);
                        st.bbt.cached_has_auto_exports = Some(has_auto_exports);
                        st.bbt.cached_auto_pin_enabled = Some(auto_pin_enabled);
                        // Keys that could not be made, for example because the library was busy, are
                        // tried again even when nothing changes.
                        st.bbt.last_bg_db_stamp = stamp.filter(|_| !keys_stuck);
                        if keys_changed {
                            st.services.acknowledge_db_self_write();
                            st.item_pane_changed();
                            if st.visible_columns.iter().any(|c| c == "citationKey")
                                || st.show_card_citekey
                            {
                                st.reload_all_async(cx);
                            }
                            cx.notify();
                        }
                        if !ran.is_empty() {
                            st.services.acknowledge_db_self_write();
                            st.report_auto_export_runs(&ran, cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            return;
        }

        // Synchronous path for `:memory:`, demo, `wasm32`, and deterministic `bbt_tick_at` tests.
        let _ = use_bg;
        let mut keys_changed = false;
        if let Ok(n) = bbt_service::flush_keys(&*self.db)
            && n > 0
        {
            keys_changed = true;
        }
        if !self.bbt.backfill_done {
            match bbt_service::backfill_keys_step(&*self.db, BACKFILL_CHUNK) {
                Ok(step) => {
                    self.bbt.backfill_made += step.made;
                    if step.done {
                        self.bbt.backfill_done = true;
                        // show the new keys in the list once, when all of them exist
                        keys_changed |= self.bbt.backfill_made > 0;
                    }
                }
                // do not retry a failing step on every poll
                Err(_) => self.bbt.backfill_done = true,
            }
        }
        match bbt_service::auto_pin_due(&*self.db) {
            Ok(n) => keys_changed |= n > 0,
            Err(err) => eprintln!("Warning: could not automatically pin citation keys: {err}"),
        }
        if keys_changed {
            self.services.acknowledge_db_self_write();
            self.item_pane_changed();
            if self.visible_columns.iter().any(|c| c == "citationKey") || self.show_card_citekey {
                self.reload_items_sync();
            }
            cx.notify();
        }

        #[cfg(not(target_arch = "wasm32"))]
        self.bbt_run_due_exports(now_ms, cx);
        #[cfg(target_arch = "wasm32")]
        let _ = now_ms;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn bbt_run_due_exports(&mut self, now_ms: u64, cx: &mut Context<Self>) {
        let base_dir = self.attachment_base_dir().effective;
        let base = move || base_dir.clone();
        // one export per poll, so a large library never holds the window for long
        let ran = self
            .bbt
            .scheduler
            .lock()
            .map(|mut sched| sched.tick(&*self.db, now_ms, &base, 1))
            .unwrap_or_default();
        if ran.is_empty() {
            return;
        }
        self.services.acknowledge_db_self_write();
        self.report_auto_export_runs(&ran, cx);
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn report_auto_export_runs(&mut self, ran: &[AutoExport], cx: &mut Context<Self>) {
        for e in ran {
            match (&e.status, &e.error) {
                (AutoExportStatus::Error, Some(msg)) => {
                    if self.bbt.reported_errors.get(&e.id) != Some(msg) {
                        self.bbt.reported_errors.insert(e.id, msg.clone());
                        self.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastAutoExportFailed).to_string(),
                            Some(format!("{}: {msg}", e.path)),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                _ => {
                    self.bbt.reported_errors.remove(&e.id);
                }
            }
        }
    }

    // ----------------------------------------------------------------- keys

    /// `(done, total)` while the background check makes a large number of citation keys.
    pub fn library_update(&self) -> Option<(usize, usize)> {
        let total = self.bbt.key_work.total.load(Ordering::Acquire);
        let done = self.bbt.key_work.done.load(Ordering::Acquire);
        (total > 0).then(|| (done.min(total), total))
    }

    /// Whether a sync is writing to the library. The background check waits for its end.
    fn syncing_library(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let local_sync_busy = {
            let status = self.zotero_local_view().status;
            status.busy || status.state == super::zotero_local_sync::ZoteroLocalState::Starting
        };
        #[cfg(target_arch = "wasm32")]
        let local_sync_busy = false;
        self.web_sync.is_running() || local_sync_busy
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn key_check_ended(&mut self, stuck: bool, cx: &mut Context<Self>) {
        self.bbt.keys_stuck = stuck;
        // Whoever made the keys: the server or another window may have been first.
        if self.bbt.key_wait_shown.take() {
            self.item_pane_changed();
            cx.notify();
        }
    }

    /// Whether [`Self::bbt_tick`] makes the keys of this library away from the window.
    fn keys_made_in_background(&self) -> bool {
        !cfg!(target_arch = "wasm32")
            && !self.is_demo
            && !self.db_path.trim().is_empty()
            && self.db_path != ":memory:"
    }

    /// Whether so many keys wait that drawing must leave them to the background check.
    fn keys_left_to_background(&self) -> bool {
        self.keys_made_in_background()
            && (self.library_update().is_some()
                || bbt_service::keys_waiting(&*self.db, KEYS_MADE_WHILE_DRAWING + 1)
                    > KEYS_MADE_WHILE_DRAWING)
    }

    /// What to show in place of the citation key of `det` while the background check still has
    /// to make it; `None` when there is a key to show.
    pub fn bbt_key_wait(&self, det: &ItemDetail) -> Option<&'static str> {
        let text = |field: &str| det.data.get(field).and_then(Value::as_str).unwrap_or("");
        let waits = !self.bbt.keys_stuck
            && !matches!(text("itemType"), "note" | "attachment" | "annotation")
            && text("parentItem").is_empty()
            && self.keys_left_to_background()
            && bbt_service::stored_key_info(&*self.db, text("key")).is_none();
        if !waits {
            return None;
        }
        self.bbt.key_wait_shown.set(true);
        Some(if self.syncing_library() {
            "Created after the sync"
        } else {
            "Being created…"
        })
    }

    /// Say that an action needs a citation key that is still being made.
    pub fn explain_key_wait(&mut self, cx: &mut Context<Self>) {
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastStillCreatingCitekeys).to_string(),
            Some(
                if self.syncing_library() {
                    zn_i18n::t(zn_i18n::MsgId::ToastTryAgainAfterSync).to_string()
                } else {
                    zn_i18n::t(zn_i18n::MsgId::ToastTryAgainFewSeconds).to_string()
                }
                .to_owned(),
            ),
            ToastKind::Info,
            cx,
        );
    }

    /// Whether the background check is making many keys right now, and the person was told so: an
    /// action that also needs keys would make all of them in the window, or undo each other.
    fn told_to_wait_for_keys(&mut self, cx: &mut Context<Self>) -> bool {
        let busy = self.library_update().is_some();
        if busy {
            self.explain_key_wait(cx);
        }
        busy
    }

    /// Key and pin state of one item. Brings the item's key up to date first (a key edit shows
    /// at once), unless many keys wait for the background check: then it is the key stored so
    /// far. `None` for notes, attachments and annotations.
    pub fn bbt_key_info(&self, item_key: &str) -> Option<(String, bool)> {
        if self.keys_left_to_background() {
            return bbt_service::stored_key_info(&*self.db, item_key).map(|i| (i.key, i.pinned));
        }
        // This also updates the keys of other items that wait, such as the one just moved to the Trash.
        let keys = || {
            let waiting = bbt_service::keys_waiting(&*self.db, KEYS_MADE_WHILE_DRAWING + 1);
            (waiting, bbt_service::stored_key_info(&*self.db, item_key).is_some())
        };
        let before = keys();
        let info = bbt_service::key_info(&*self.db, item_key).ok().flatten();
        if keys() != before {
            self.services.acknowledge_db_self_write();
        }
        info.map(|i| (i.key, i.pinned))
    }

    /// Whether the item's citation key is pinned.
    pub fn bbt_is_pinned(&self, item_key: &str) -> bool {
        self.bbt_key_info(item_key).is_some_and(|(_, pinned)| pinned)
    }

    /// The citation key of `det`: the stored key (pinned or generated by the formula in the
    /// settings), else one made from the default formula. Empty while the key is still being made.
    pub fn bbt_citekey(&self, det: &ItemDetail) -> String {
        let item_key = det.data.get("key").and_then(Value::as_str).unwrap_or("");
        match self.bbt_key_info(item_key) {
            Some((key, _)) => key,
            None if self.bbt_key_wait(det).is_some() => String::new(),
            None => self
                .cite_runtime
                .generate_citekey(&Value::Object(det.data.clone())),
        }
    }

    fn bbt_after_key_edit(&mut self, label: zn_i18n::MsgId, cx: &mut Context<Self>) {
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(label, &[]);
        self.reload_items_sync();
        self.load_selected_detail_sync();
        cx.notify();
    }

    fn bbt_report(&mut self, what: &str, e: &CoreError, cx: &mut Context<Self>) {
        self.toast(what, Some(message_of(e)), ToastKind::Error, cx);
    }

    /// Pin the item's citation key (to `value` when given, else the current key).
    pub fn bbt_pin_citekey(&mut self, item_key: &str, value: Option<&str>, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) || self.told_to_wait_for_keys(cx) {
            return;
        }
        match bbt_service::pin_key(&*self.db, item_key, value) {
            Ok(_) => {
                self.bbt_after_key_edit(zn_i18n::MsgId::ItemMenuPinCitekey, cx);
                cx.notify();
            }
            Err(e) => self.bbt_report("Could not pin the citation key", &e, cx),
        }
    }

    /// Unpin the item's citation key; a new key is made from the formula.
    pub fn bbt_unpin_citekey(&mut self, item_key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) || self.told_to_wait_for_keys(cx) {
            return;
        }
        match bbt_service::unpin_key(&*self.db, item_key) {
            Ok(_) => {
                self.bbt_after_key_edit(zn_i18n::MsgId::ItemMenuPinCitekey, cx);
                cx.notify();
            }
            Err(e) => self.bbt_report("Could not unpin the citation key", &e, cx),
        }
    }

    /// The Pin button: pins an unpinned key, unpins a pinned one.
    pub fn bbt_toggle_citekey_pin(&mut self, item_key: &str, cx: &mut Context<Self>) {
        if self.bbt_is_pinned(item_key) {
            self.bbt_unpin_citekey(item_key, cx);
        } else {
            self.bbt_pin_citekey(item_key, None, cx);
        }
    }

    /// Whether a background "Refresh all citation keys" job is currently running.
    pub fn bbt_refreshing_keys(&self) -> bool {
        self.bbt.refreshing_keys
    }

    /// Current `(done, total)` progress of the active citation-key refresh, if any.
    pub fn bbt_refresh_progress(&self) -> Option<(usize, usize)> {
        self.bbt.refresh_progress
    }

    /// Make the keys of these items again from the formula (pinned keys stay).
    pub fn bbt_refresh_citekeys(&mut self, item_keys: Option<Vec<String>>, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        if self.bbt.refreshing_keys || self.told_to_wait_for_keys(cx) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if item_keys.is_none()
            && !self.is_demo
            && !self.db_path.trim().is_empty()
            && self.db_path != ":memory:"
            && std::path::Path::new(&self.db_path).is_file()
        {
            self.start_bbt_refresh_keys_bg(cx);
            return;
        }
        match bbt_service::refresh_citation_keys(&*self.db, item_keys.as_deref()) {
            Ok(n) => {
                self.bbt_after_key_edit(zn_i18n::MsgId::ItemMenuRefreshCitekey, cx);
                self.toast(
                    if item_keys.is_some() {
                        zn_i18n::t(zn_i18n::MsgId::ToastRefreshedCitekey).to_string().to_owned()
                    } else if n == 0 {
                        zn_i18n::t(zn_i18n::MsgId::ToastAllCitekeysUpToDate).to_string().to_owned()
                    } else {
                        zn_i18n::tp(
                        zn_i18n::MsgId::ToastRegeneratedCitekeys,
                        n as i64,
                        &[("count", zn_i18n::Arg::Int(n as i64))],
                    )
                    },
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => self.bbt_report("Could not refresh the citation keys", &e, cx),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_bbt_refresh_keys_bg(&mut self, cx: &mut Context<Self>) {
        const POLL_INTERVAL: Duration = Duration::from_millis(100);

        let db_path = self.db_path.clone();
        let worker_path = db_path.clone();
        let db_guard = self.services.begin_db_self_write();
        let (tx, rx) = mpsc::channel::<BbtRefreshMsg>();
        if let Err(err) = std::thread::Builder::new()
            .name("zinc-bbt-refresh".to_owned())
            .spawn(move || {
                let _db_guard = db_guard;
                let outcome = (|| -> Result<usize, String> {
                    let db = open_bbt_worker_db(&worker_path).map_err(|e| message_of(&e))?;
                    let res = bbt_service::refresh_citation_keys_with_progress(&db, None, |done, total| {
                        let _ = tx.send(BbtRefreshMsg::Progress(done, total));
                    })
                    .map_err(|e| message_of(&e));
                    drop(db);
                    res
                })();
                let _ = tx.send(BbtRefreshMsg::Done(outcome));
            })
        {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastRefreshCitekeysErr).to_string(),
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }

        self.bbt.refresh_generation += 1;
        let generation = self.bbt.refresh_generation;
        self.bbt.refreshing_keys = true;
        self.bbt.refresh_progress = None;
        let toast_id = self.upsert_toast(
            None,
            "Refreshing citation keys\u{2026}",
            None,
            ToastKind::Info,
            cx,
        );
        self.bbt.refresh_job = Some(BbtRefreshJob {
            generation,
            db_path,
            toast_id,
            rx,
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                let keep_going = this
                    .update(cx, |st, cx| st.poll_bbt_refresh_keys(cx))
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        })
        .detach();
    }

    /// Drains any pending progress or completion messages from an active background
    /// citation-key refresh. Returns `true` while the refresh is still running.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_bbt_refresh_keys(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(job) = self.bbt.refresh_job.as_ref() else {
            return false;
        };
        let mut latest: Option<(usize, usize)> = None;
        let mut done: Option<Result<usize, String>> = None;
        loop {
            match job.rx.try_recv() {
                Ok(BbtRefreshMsg::Progress(d, t)) => latest = Some((d, t)),
                Ok(BbtRefreshMsg::Done(res)) => {
                    done = Some(res);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = Some(Err("Citation key refresh stopped unexpectedly".to_owned()));
                    break;
                }
            }
        }
        if let Some(result) = done {
            if let Some(job) = self.bbt.refresh_job.take() {
                self.finish_bbt_refresh_keys_bg(
                    job.generation,
                    job.db_path,
                    job.toast_id,
                    result,
                    cx,
                );
            }
            return false;
        }
        if let Some((d, t)) = latest {
            let generation = job.generation;
            let toast_id = job.toast_id;
            self.apply_bbt_refresh_progress(generation, toast_id, d, t, cx);
        }
        self.bbt.refreshing_keys
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn apply_bbt_refresh_progress(
        &mut self,
        generation: u64,
        toast_id: u64,
        done: usize,
        total: usize,
        cx: &mut Context<Self>,
    ) {
        if generation != self.bbt.refresh_generation || !self.bbt.refreshing_keys {
            return;
        }
        self.bbt.refresh_progress = Some((done, total));
        let title = if total > 0 {
            format!(
                "Refreshing citation keys ({} / {})\u{2026}",
                zn_ui_theme::format_number(done as i64),
                zn_ui_theme::format_number(total as i64),
            )
        } else {
            "Refreshing citation keys\u{2026}".to_owned()
        };
        self.upsert_toast(Some(toast_id), title, None, ToastKind::Info, cx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_bbt_refresh_keys_bg(
        &mut self,
        generation: u64,
        db_path: String,
        toast_id: u64,
        result: Result<usize, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.bbt.refresh_generation {
            return;
        }
        self.bbt.refreshing_keys = false;
        self.bbt.refresh_progress = None;
        self.dismiss_notification(toast_id, cx);
        let same_library = self.db_path == db_path;
        match result {
            Ok(n) => {
                if same_library {
                    self.bbt_after_key_edit(zn_i18n::MsgId::ItemMenuRefreshCitekey, cx);
                }
                self.toast(
                    if n == 0 {
                        zn_i18n::t(zn_i18n::MsgId::ToastAllCitekeysUpToDate).to_string().to_owned()
                    } else {
                        zn_i18n::tp(
                    zn_i18n::MsgId::ToastRefreshedCitekeys,
                    n as i64,
                    &[("count", zn_i18n::Arg::Text(&zn_ui_theme::format_number(n as i64)))],
                )
                    },
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(msg) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastRefreshCitekeysErr).to_string(),
                    Some(msg),
                    ToastKind::Error,
                    cx,
                );
                cx.notify();
            }
        }
    }

    /// How many generated keys are out of date with the formula in the settings.
    pub fn bbt_stale_keys(&self) -> i64 {
        bbt_service::stale_key_count(&*self.db).unwrap_or(0)
    }

    // ----------------------------------------------------------- Copy Citation Key

    /// The text Copy Citation Key gives for these items, from the Quick Copy settings.
    pub fn bbt_copy_text(&self, item_keys: &[String]) -> Result<String, String> {
        bbt_service::quick_copy_with_settings(&*self.db, item_keys).map_err(|e| message_of(&e))
    }

    /// Put the Quick Copy text of these items (`\cite{key}`, `[@key]`, ...) on the clipboard.
    pub fn copy_citation_keys(&mut self, item_keys: &[String], cx: &mut Context<Self>) {
        if item_keys.is_empty() || self.told_to_wait_for_keys(cx) {
            return;
        }
        match self.bbt_copy_text(item_keys) {
            Ok(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                self.services.acknowledge_db_self_write();
            }
            Err(msg) => {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastCopyCitekeyErr).to_string(), Some(msg), ToastKind::Error, cx);
            }
        }
    }

    // ------------------------------------------------------------------ settings

    pub fn bbt_settings(&self) -> BbtSettings {
        bbt_service::settings_of(&*self.db)
    }

    /// Save some settings (camelCase names as in the settings JSON). A new formula or key option
    /// leaves existing generated keys as they are until they are refreshed.
    pub fn bbt_save_settings(
        &mut self,
        patch: Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Result<BbtSettings, String> {
        match bbt_service::set_bbt_settings(&*self.db, &patch) {
            Ok(s) => {
                #[cfg(not(target_arch = "wasm32"))]
                self.bbt.invalidate_caches();
                self.services.acknowledge_db_self_write();
                cx.notify();
                Ok(s)
            }
            Err(e) => {
                let msg = message_of(&e);
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastCouldNotSave).to_string(), Some(msg.clone()), ToastKind::Error, cx);
                Err(msg)
            }
        }
    }

    /// Save one text setting (`citekeyFormat`, `skipWords`, `postfix`, ...).
    pub fn bbt_set_text(&mut self, name: &str, value: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let mut patch = Map::new();
        patch.insert(name.to_owned(), Value::String(value.to_owned()));
        self.bbt_save_settings(patch, cx).map(|_| ())
    }

    /// Save one on/off setting (`citekeyFold`, `exportNotes`, ...).
    pub fn bbt_set_flag(&mut self, name: &str, on: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let mut patch = Map::new();
        patch.insert(name.to_owned(), Value::Bool(on));
        self.bbt_save_settings(patch, cx).map(|_| ())
    }

    /// Save one number setting (`autoExportDelay`, `autoExportIdle`).
    pub fn bbt_set_number(&mut self, name: &str, n: f64, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(num) = serde_json::Number::from_f64(n) else {
            return Err("Enter a number".to_owned());
        };
        let mut patch = Map::new();
        patch.insert(name.to_owned(), Value::Number(num));
        self.bbt_save_settings(patch, cx).map(|_| ())
    }

    /// What `formula` would give the selected item (a sample article when none is selected).
    pub fn bbt_formula_preview(&self, formula: &str) -> FormulaPreview {
        bbt_service::preview_formula(&*self.db, formula, self.primary_selected.as_deref())
            .unwrap_or_else(|e| FormulaPreview {
                ok: false,
                error: Some(message_of(&e)),
                ..Default::default()
            })
    }

    // ------------------------------------------------------------ automatic exports

    pub fn bbt_auto_exports(&self) -> Vec<AutoExport> {
        bbt_service::list_auto_exports(&*self.db).unwrap_or_default()
    }

    /// Add an automatic export of the whole library (or one collection) and write it once now.
    pub fn bbt_add_auto_export(
        &mut self,
        path: &str,
        format: &str,
        collection_key: Option<String>,
        on_idle: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.add_auto_export_with(
            path,
            format,
            collection_key,
            on_idle,
            AutoExportOptions::default(),
            cx,
        )
    }

    /// The options apply from the first write on: a two-way export must never start with a
    /// one-way one, which would replace the file.
    pub(super) fn add_auto_export_with(
        &mut self,
        path: &str,
        format: &str,
        collection_key: Option<String>,
        on_idle: bool,
        options: AutoExportOptions,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        let base = self.attachment_base_dir().effective;
        #[cfg(target_arch = "wasm32")]
        let base: Option<String> = None;
        let new = NewAutoExport {
            path: path.to_owned(),
            format: format.to_owned(),
            collection_key,
            trigger: Some(if on_idle { "idle" } else { "change" }.to_owned()),
            options,
        };
        match bbt_service::add_auto_export(&*self.db, new, base.as_deref()) {
            Ok(created) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if let Ok(mut sched) = self.bbt.scheduler.lock() {
                        sched.note_ran(&*self.db, created.id);
                    }
                    self.bbt.invalidate_caches();
                    self.live_bib.invalidate_bidirectional_cache();
                }
                self.services.acknowledge_db_self_write();
                if created.status == AutoExportStatus::Error {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastAutoExportFirstFailed).to_string(),
                        created.error.clone(),
                        ToastKind::Error,
                        cx,
                    );
                }
                cx.notify();
                Ok(())
            }
            Err(e) => {
                let msg = message_of(&e);
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastAddAutoExportErr).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(msg)
            }
        }
    }

    pub fn bbt_remove_auto_export(&mut self, id: i64, cx: &mut Context<Self>) {
        match bbt_service::remove_auto_export(&*self.db, id) {
            Ok(_) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.bbt.invalidate_caches();
                    self.live_bib.invalidate_bidirectional_cache();
                }
                self.services.acknowledge_db_self_write();
                cx.notify();
            }
            Err(e) => self.bbt_report("Could not remove the automatic export", &e, cx),
        }
    }

    /// "Export now": write the file at once, whatever the schedule says.
    pub fn bbt_run_auto_export(&mut self, id: i64, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        let base = self.attachment_base_dir().effective;
        #[cfg(target_arch = "wasm32")]
        let base: Option<String> = None;
        match bbt_service::run_auto_export(&*self.db, id, base.as_deref()) {
            Ok(out) => {
                #[cfg(not(target_arch = "wasm32"))]
                if let Ok(mut sched) = self.bbt.scheduler.lock() {
                    sched.note_ran(&*self.db, id);
                }
                self.services.acknowledge_db_self_write();
                if out.status == AutoExportStatus::Error {
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastExportFailed).to_string(), out.error.clone(), ToastKind::Error, cx);
                }
                cx.notify();
            }
            Err(e) => self.bbt_report("Export failed", &e, cx),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_base::traits::SqlValue;

    #[test]
    fn open_bbt_worker_db_disables_mmap_and_skips_migrations() {
        let dir = std::env::temp_dir().join(format!(
            "zinc-bbt-worker-db-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let db_file = dir.join("empty.sqlite");
        let _ = std::fs::remove_file(&db_file);
        let db_path = db_file.to_string_lossy().into_owned();

        let db = open_bbt_worker_db(&db_path).expect("open worker db");

        let mmap = db
            .query_rows("PRAGMA mmap_size;", &[])
            .expect("query mmap_size");
        assert_eq!(mmap[0].get("mmap_size"), Some(&SqlValue::Integer(0)));

        let cache = db
            .query_rows("PRAGMA cache_size;", &[])
            .expect("query cache_size");
        assert_eq!(cache[0].get("cache_size"), Some(&SqlValue::Integer(-4096)));

        let fk = db
            .query_rows("PRAGMA foreign_keys;", &[])
            .expect("query foreign_keys");
        assert_eq!(fk[0].get("foreign_keys"), Some(&SqlValue::Integer(1)));

        let tables = db
            .query_rows(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'items';",
                &[],
            )
            .expect("query sqlite_master");
        assert!(
            tables.is_empty(),
            "worker db should not run schema migrations"
        );

        drop(db);
        let _ = std::fs::remove_file(&db_file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn bg_bbt_check_skips_opening_sqlite_when_idle_and_unchanged() {
        let now = Some(Instant::now());
        // First run or unknown cache state always runs.
        assert_eq!(
            bg_bbt_check_due(None, None, None, false, false, Duration::ZERO, || false),
            (true, false)
        );
        // Before idle interval: skips even with auto-export configured when nothing is due.
        assert_eq!(
            bg_bbt_check_due(
                now,
                Some(true),
                Some(false),
                false,
                false,
                Duration::from_millis(400),
                || panic!("should not stat before idle interval"),
            ),
            (false, false)
        );
        // Due export or list revision change runs immediately.
        assert_eq!(
            bg_bbt_check_due(
                now,
                Some(true),
                Some(false),
                false,
                true,
                Duration::from_millis(400),
                || false,
            ),
            (true, false)
        );
        assert_eq!(
            bg_bbt_check_due(
                now,
                Some(false),
                Some(false),
                true,
                false,
                Duration::from_millis(400),
                || false,
            ),
            (true, false)
        );
        // Past idle interval with unchanged DB file and no auto-pin: resets idle clock, skips DB.
        assert_eq!(
            bg_bbt_check_due(
                now,
                Some(true),
                Some(false),
                false,
                false,
                BBT_IDLE_POLL_INTERVAL,
                || false,
            ),
            (false, true)
        );
        // Changed DB file or enabled auto-pin runs after idle interval.
        assert_eq!(
            bg_bbt_check_due(
                now,
                Some(false),
                Some(false),
                false,
                false,
                BBT_IDLE_POLL_INTERVAL,
                || true,
            ),
            (true, false)
        );
        assert_eq!(
            bg_bbt_check_due(
                now,
                Some(false),
                Some(true),
                false,
                false,
                BBT_IDLE_POLL_INTERVAL,
                || false,
            ),
            (true, false)
        );
    }

    #[gpui::test]
    fn the_key_of_a_deleted_item_is_not_removed_by_another_program(cx: &mut gpui::TestAppContext) {
        let fixture = zn_test_fixtures::TempLibraryFixture::empty("deleted-key").unwrap();
        let path = fixture.db_path_str().unwrap().to_owned();
        let db = fixture.open_db().unwrap();
        for key in ["ITEMAAA1", "ITEMAAA2"] {
            let insert = "INSERT INTO items(key, item_type, title, year, data, date_added, date_modified)
                          VALUES(?, 'book', 'Quiet rooms', 2020, '{\"itemType\":\"book\",\"title\":\"Quiet rooms\"}', '', '')";
            db.execute(insert, &[SqlValue::Text(key.to_owned())]).unwrap();
        }
        bbt_service::backfill_keys_step(&db, 10).unwrap();
        drop(db);
        cx.executor().allow_parking();
        let state = cx.update(|cx| gpui::AppContext::new(cx, |_| AppState::open(Some(path.clone()), false).unwrap()));
        state.update(cx, |st, cx| {
            st.services.start_db_watcher(&path);
            st.set_items_deleted(&["ITEMAAA1".to_owned()], true, cx);
            assert_eq!(bbt_service::keys_waiting(&*st.db, 10), 1, "the key of the deleted item");
            assert!(st.bbt_key_info("ITEMAAA2").is_some());
            assert_eq!(bbt_service::keys_waiting(&*st.db, 10), 0);
            assert!(!st.services.db_change_waits(), "Zinc's own change");
        });
    }
}
