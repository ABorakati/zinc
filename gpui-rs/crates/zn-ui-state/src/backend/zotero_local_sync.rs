//! Two-way sync with the Zotero desktop app's library on this computer (`zotero.sqlite` and its
//! `storage/` folder). No Zotero add-on and no account are involved. It runs beside the sync with
//! zotero.org (`web_sync`); the two take turns. When Zotero uses the same zotero.org account, nothing
//! is written into its database: it gets Zinc's edits from zotero.org.
//!
//! What the person gets:
//! - Reading is the whole point of the switch: Zotero's changes appear in Zinc. While Zotero is open,
//!   Zinc reads from a copy of its database, so Zotero is never disturbed.
//! - Writing into Zotero is a second, separate switch (off by default). Edits made in Zinc are written
//!   into `zotero.sqlite` only while Zotero is closed, after a backup of the database, in one
//!   transaction that is rolled back if anything fails (the sync then pauses until "Sync now").
//! - Changes made on both sides since the last sync are combined field by field. For a field that both
//!   changed, the newer value is kept and the other is recorded in the conflict list.
//!
//! The engine (reading, applying, queueing, writing, conflicts) lives in `zn-sync`
//! (`core/native/crates/zn-sync/src/sync`); this module runs it. One background thread owns its own
//! connection to the library and does the work: a read when the app starts, one every 30 seconds, one
//! two seconds after `zotero.sqlite` changes, a write two seconds after an edit is queued, and a write
//! when Zotero closes. "Sync now" is a command to the same thread, so the screen never waits on the
//! database or on Zotero's files.
//!
//! The settings are kept in the library file itself (`sync_state`) and in the Files & Storage settings
//! file next to it (`zotero_data_dir`), so they survive a restart and travel with the library.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use gpui::{AsyncApp, Context, WeakEntity};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::wake_signal::WakeSignal;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{
    DataDirInfo, FilesConfigPatch, LocateOptions, LocateResult, NativeFs, inspect_data_dir,
    locate_zotero, read_config, update_config,
};
use zn_db::library_copies::copy_before_sync;
use zn_sync::sync::api::{SyncConflict, SyncOptions, SyncService, SyncStatusEx};
use zn_sync::sync::build::pending_count;
use zn_sync::sync::link::shares_account;
use zn_sync::sync::protocol::ZoteroAppState;
use zn_sync::websync::state::{SyncModeName, get_state, set_state, set_sync_mode, sync_mode};
use zn_sync::zotero_db::load::create_zotero_backends;
use zn_sync::zotero_db::names::{ZoteroDbOptions, find_zotero_data_dir, is_zotero_process_running};

use crate::types::{SyncPartner, SyncState, ToastKind};

use super::AppState;

/// `sync_state` row: the person turned "Sync with Zotero on this computer" on for this library.
const KEY_ON: &str = "zotero_local_on";
/// A read of Zotero's library at least this often (skipped while its files have not changed).
const POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Wait this long after Zotero's files or the queue of local edits change, so a burst is one run.
const CHANGE_DEBOUNCE: Duration = Duration::from_secs(2);
/// How often the background thread looks for commands and changes when no debounce deadline is sooner.
const LOOP_TICK: Duration = Duration::from_secs(2);
/// A write that keeps failing quietly (Zotero open, locked file) is tried again this often.
const PUSH_RETRY: Duration = Duration::from_secs(300);
/// Newest backups of `zotero.sqlite` kept next to it (`zotero-next-backups`), besides the first one
/// of each recent day that the writer keeps; each is as big as the library.
const KEEP_BACKUPS: usize = 2;

// ------------------------------------------------------------------------------------ view types

/// What the settings page and the sync indicator say about the Zotero library on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoteroLocalState {
    /// Syncing with Zotero on this computer is switched off.
    Off,
    /// Switched on; the first read has not finished yet.
    Starting,
    /// Zotero is closed: Zinc can read and (if allowed) write.
    Closed,
    /// Zotero is open: Zinc reads a copy and waits to write.
    Running,
    /// The Zotero data folder has no `zotero.sqlite`.
    Missing,
    /// The last read failed.
    Error,
}

/// Counts and times for the status row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroLocalStatus {
    pub state: ZoteroLocalState,
    /// Edits made here are written into Zotero (needs Zotero closed).
    pub write_enabled: bool,
    pub data_dir: String,
    /// Objects changed here that wait to be written into Zotero.
    pub pending: i64,
    /// Changes made on both sides; one version was kept, the other is listed.
    pub conflicts: i64,
    pub last_read_at: Option<String>,
    pub last_written_at: Option<String>,
    pub last_backup: Option<String>,
    pub last_error: Option<String>,
    /// A read or write is running right now.
    pub busy: bool,
    /// How many reads brought changes in so far (the lists reload when this goes up).
    pub changes_brought_in: u64,
    /// Zotero uses the same zotero.org account as this library, and gets the edits made here there.
    pub same_account: bool,
}

impl ZoteroLocalStatus {
    /// The status while syncing is off.
    pub fn off(data_dir: &str) -> Self {
        Self {
            state: ZoteroLocalState::Off,
            write_enabled: false,
            data_dir: data_dir.to_owned(),
            pending: 0,
            conflicts: 0,
            last_read_at: None,
            last_written_at: None,
            last_backup: None,
            last_error: None,
            busy: false,
            changes_brought_in: 0,
            same_account: false,
        }
    }

    fn starting(data_dir: &str) -> Self {
        Self {
            state: ZoteroLocalState::Starting,
            ..Self::off(data_dir)
        }
    }

    fn from_engine(ex: &SyncStatusEx) -> Self {
        let state = match ex.zotero {
            ZoteroAppState::Closed => ZoteroLocalState::Closed,
            ZoteroAppState::Running => ZoteroLocalState::Running,
            ZoteroAppState::Missing => ZoteroLocalState::Missing,
            ZoteroAppState::Error => ZoteroLocalState::Error,
        };
        Self {
            same_account: false,
            state,
            write_enabled: ex.enabled,
            data_dir: ex.data_dir.clone(),
            pending: ex.pending,
            conflicts: ex.conflicts,
            last_read_at: ex.last_pull_at.clone(),
            last_written_at: ex.last_push_at.clone(),
            last_backup: ex.last_backup.clone(),
            last_error: ex.last_error.clone(),
            busy: false,
            changes_brought_in: ex.change_count,
        }
    }
}

/// One conflict: both sides changed the same object since the last sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroLocalConflict {
    pub id: i64,
    /// `item`, `collection` or `annotation`.
    pub kind: String,
    pub key: String,
    /// Title, name or the start of the text, whichever the object has.
    pub title: String,
    /// True when Zotero's version was kept (it was newer), false when the version made here was kept.
    pub kept_zotero: bool,
    pub at: String,
}

impl From<SyncConflict> for ZoteroLocalConflict {
    fn from(c: SyncConflict) -> Self {
        Self {
            id: c.id,
            kind: c.entity_type,
            key: c.key,
            title: c.title,
            kept_zotero: c.resolved == "remote",
            at: c.at,
        }
    }
}

/// Where the folder in use came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoteroFolderSource {
    /// Set outside the app (`ZN_ZOTERO_DIR`); it wins over the choice made in Settings.
    Environment,
    /// Chosen in Settings.
    Chosen,
    /// Found from Zotero's own settings (or Zotero's usual folder).
    Automatic,
}

/// The answer to "is this a Zotero data folder?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroFolderCheck {
    pub dir: String,
    pub has_database: bool,
    pub readable: bool,
    /// One plain sentence: what is there, or why it cannot be used.
    pub summary: String,
    /// "12 attachments, 4 collections, 180 MB, has a storage folder" when readable.
    pub details: Option<String>,
}

/// One Zotero data folder found by "Find Zotero".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroFolderCandidate {
    pub dir: String,
    pub summary: String,
    pub has_database: bool,
    /// The folder Zotero itself uses.
    pub recommended: bool,
    pub in_use: bool,
}

/// Result of "Find Zotero".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroLocated {
    pub running: bool,
    pub installed_exe: Option<String>,
    pub base_attachment_path: Option<String>,
    pub candidates: Vec<ZoteroFolderCandidate>,
}

/// Everything the settings rows draw, copied out of the app state in one go.
#[derive(Debug, Clone, PartialEq)]
pub struct ZoteroLocalView {
    /// False for the demo and in-memory libraries: there is no library file to sync into.
    pub supported: bool,
    /// "Sync with Zotero on this computer" is on.
    pub on: bool,
    pub status: ZoteroLocalStatus,
    pub conflicts: Vec<ZoteroLocalConflict>,
    pub data_dir: String,
    pub folder_source: ZoteroFolderSource,
    /// `zotero.sqlite` exists in the folder in use.
    pub folder_found: bool,
    pub finding: bool,
    pub located: Option<ZoteroLocated>,
    pub checked: Option<ZoteroFolderCheck>,
}

// ----------------------------------------------------------------------------- folder helpers

/// The Zotero data folder in use and where it came from: `ZN_ZOTERO_DIR`, else the folder chosen in
/// Settings, else the one Zotero's own settings name (Zotero's usual folder when it names none).
pub fn zotero_local_dir_in_use(db_file: Option<&str>) -> (String, ZoteroFolderSource) {
    if let Ok(dir) = std::env::var("ZN_ZOTERO_DIR")
        && !dir.trim().is_empty()
    {
        return (dir, ZoteroFolderSource::Environment);
    }
    if let Some(dir) = read_config(db_file)
        .zotero_data_dir
        .filter(|d| !d.trim().is_empty())
    {
        return (dir, ZoteroFolderSource::Chosen);
    }
    (find_zotero_data_dir(None), ZoteroFolderSource::Automatic)
}

fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| p.replace('\\', "/").trim_end_matches('/').to_lowercase();
    norm(a) == norm(b)
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn plural(n: i64, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// "2026-10-30T11:15:00Z" as "2026-10-30 11:15".
fn short_time(iso: &str) -> String {
    iso.get(..16).unwrap_or(iso).replace('T', " ")
}

/// "Zotero library: 12,419 items, last modified …" or why the folder cannot be read.
pub fn describe_data_dir(info: &DataDirInfo) -> String {
    if !info.has_database {
        return zn_i18n::t(zn_i18n::MsgId::StateZoteroLocalNoDb).to_string();
    }
    let modified = info
        .last_modified
        .as_deref()
        .map(short_time)
        .unwrap_or_else(|| "unknown".to_owned());
    if !info.readable {
        let size = info.size_bytes.map(human_bytes).unwrap_or_default();
        return zn_i18n::tf(
            zn_i18n::MsgId::StateZoteroLocalFound,
            &[
                ("size", zn_i18n::Arg::Text(&size)),
                (
                    "storage",
                    zn_i18n::Arg::Text(info.error.as_deref().unwrap_or("It could not be read.")),
                ),
            ],
        )
        .trim()
        .to_owned();
    }
    format!(
        "Zotero library: {}, last modified {modified}",
        plural(info.item_count.unwrap_or(0), "item")
    )
}

fn check_from(info: &DataDirInfo) -> ZoteroFolderCheck {
    let details = info.readable.then(|| {
        format!(
            "{}, {}, {}, {}",
            plural(info.attachment_count.unwrap_or(0), "attachment"),
            plural(info.collection_count.unwrap_or(0), "collection"),
            info.size_bytes.map(human_bytes).unwrap_or_default(),
            if info.has_storage_folder {
                zn_i18n::t(zn_i18n::MsgId::StateZoteroLocalHasStorage).to_string()
            } else {
                zn_i18n::t(zn_i18n::MsgId::StateZoteroLocalNoStorage).to_string()
            }
        )
    });
    ZoteroFolderCheck {
        dir: info.dir.clone(),
        has_database: info.has_database,
        readable: info.readable,
        summary: describe_data_dir(info),
        details,
    }
}

fn located_from(found: LocateResult, in_use: &str) -> ZoteroLocated {
    let recommended = found.recommended.clone();
    let candidates = found
        .candidates
        .iter()
        .map(|c| ZoteroFolderCandidate {
            dir: c.info.dir.clone(),
            summary: describe_data_dir(&c.info),
            has_database: c.info.has_database,
            recommended: recommended.as_deref() == Some(c.info.dir.as_str()),
            in_use: same_path(&c.info.dir, in_use),
        })
        .collect();
    ZoteroLocated {
        running: found.running,
        installed_exe: found.installed_exe,
        base_attachment_path: found.base_attachment_path,
        candidates,
    }
}

/// "Find Zotero" without the screen: looks in Zotero's own settings and the usual places. A folder
/// chosen before (`configured`) is always listed, so the person sees it next to the others.
pub fn locate_zotero_folders(
    configured: Option<String>,
    in_use: &str,
    running: Option<fn() -> bool>,
) -> ZoteroLocated {
    locate_zotero_folders_under(configured, in_use, running, None, None)
}

/// [`locate_zotero_folders`] looking under another home folder and Zotero profiles folder instead of
/// the real ones (the environment and the usual install places are then left out too).
pub fn locate_zotero_folders_under(
    configured: Option<String>,
    in_use: &str,
    running: Option<fn() -> bool>,
    home: Option<String>,
    profiles_dir: Option<String>,
) -> ZoteroLocated {
    let isolated = home.is_some() || profiles_dir.is_some();
    let found = locate_zotero(
        &LocateOptions {
            configured,
            profiles_dir,
            home,
            env: isolated.then(BTreeMap::new),
            exe_candidates: isolated.then(Vec::new),
        },
        run_probe(running),
    );
    located_from(found, in_use)
}

/// "Validate" without the screen: what is in this folder.
pub fn check_zotero_folder(dir: &str) -> ZoteroFolderCheck {
    check_from(&inspect_data_dir(dir.trim()))
}

/// Plain wording for the errors people actually meet.
fn friendly_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.contains("locked") || lower.contains("busy") {
        zn_i18n::t(zn_i18n::MsgId::StateZoteroLocalLocked).to_string()
    } else {
        raw.strip_prefix("unsupported: ").unwrap_or(raw).to_owned()
    }
}

// ----------------------------------------------------------------------------- the engine runner

#[derive(Default)]
struct Snapshot {
    status: Option<ZoteroLocalStatus>,
    conflicts: Vec<ZoteroLocalConflict>,
    /// Goes up with every change of the snapshot, so the screen knows to look.
    revision: u64,
    busy: bool,
    /// Something outside the engine's own bookkeeping went wrong in the last run.
    op_error: Option<String>,
    /// The thread could not start or has stopped.
    fatal: Option<String>,
}

#[derive(Clone)]
struct SnapshotCopy {
    status: Option<ZoteroLocalStatus>,
    conflicts: Vec<ZoteroLocalConflict>,
    revision: u64,
    busy: bool,
    op_error: Option<String>,
    fatal: Option<String>,
}

struct Shared {
    snap: Mutex<Snapshot>,
    stopped: AtomicBool,
    news: Arc<WakeSignal>,
}

impl Shared {
    fn new(news: Arc<WakeSignal>) -> Self {
        Self {
            snap: Mutex::new(Snapshot::default()),
            stopped: AtomicBool::new(false),
            news,
        }
    }

    fn tell(&self) {
        self.news.raise();
    }

    fn lock(&self) -> MutexGuard<'_, Snapshot> {
        self.snap.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn copy(&self) -> SnapshotCopy {
        let s = self.lock();
        SnapshotCopy {
            status: s.status.clone(),
            conflicts: s.conflicts.clone(),
            revision: s.revision,
            busy: s.busy,
            op_error: s.op_error.clone(),
            fatal: s.fatal.clone(),
        }
    }

    fn set_busy(&self, busy: bool) {
        {
            let mut s = self.lock();
            s.busy = busy;
            s.revision += 1;
        }
        self.tell();
    }

    fn note_error(&self, error: Option<String>) {
        {
            let mut s = self.lock();
            s.op_error = error;
            s.revision += 1;
        }
        self.tell();
    }

    fn fail(&self, message: String) {
        {
            let mut s = self.lock();
            s.fatal = Some(message);
            s.busy = false;
            s.revision += 1;
        }
        self.tell();
    }

    /// Store what the engine reports now.
    fn publish(&self, svc: &SyncService, db: &dyn SqlBackend, busy: bool) {
        let status = svc.status(db).ok().map(|ex| ZoteroLocalStatus {
            same_account: shares_account(db).unwrap_or(false),
            ..ZoteroLocalStatus::from_engine(&ex)
        });
        let conflicts = svc
            .conflicts(db)
            .map(|v| v.into_iter().map(ZoteroLocalConflict::from).collect())
            .unwrap_or_default();
        {
            let mut s = self.lock();
            if let Some(mut st) = status {
                st.busy = busy;
                s.status = Some(st);
            }
            s.conflicts = conflicts;
            s.busy = busy;
            s.revision += 1;
        }
        self.tell();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified_ns: u128,
    /// SQLite header's file change counter (bytes 24..28) when present, so two rapid commits
    /// within the same filesystem mtime tick and page count still produce a distinct stamp.
    change_counter: Option<u32>,
}

fn sqlite_change_counter(path: &Path) -> Option<u32> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 28];
    file.read_exact(&mut header).ok()?;
    if &header[..16] != b"SQLite format 3\0" {
        return None;
    }
    Some(u32::from_be_bytes([
        header[24], header[25], header[26], header[27],
    ]))
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    let modified_ns = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(Stamp {
        len: meta.len(),
        modified_ns,
        change_counter: sqlite_change_counter(path),
    })
}

/// `zotero.sqlite` and its write-ahead log: Zotero keeps new changes in the log while it runs.
fn zotero_stamps(dir: &str) -> (Option<Stamp>, Option<Stamp>) {
    let base = Path::new(dir);
    (
        stamp(&base.join("zotero.sqlite")),
        stamp(&base.join("zotero.sqlite-wal")),
    )
}

/// Metadata-only stamp for a WAL journal (avoids opening and reading 28 bytes looking for a
/// SQLite database header that WAL files do not have).
fn wal_stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    let modified_ns = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(Stamp {
        len: meta.len(),
        modified_ns,
        change_counter: None,
    })
}

/// Zinc's own library file and its write-ahead log, used to avoid querying `zotero_outbox` while idle.
fn local_db_stamps(db_path: &str) -> Option<(Option<Stamp>, Option<Stamp>)> {
    let trimmed = db_path.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return None;
    }
    let mut wal = std::ffi::OsString::from(trimmed);
    wal.push("-wal");
    Some((stamp(Path::new(trimmed)), wal_stamp(Path::new(&wal))))
}

/// How long the background worker should sleep before the next tick or armed debounce deadline.
fn next_wait_timeout(
    now: Instant,
    pull_due: Option<Instant>,
    push_due: Option<Instant>,
    next_poll: Instant,
) -> Duration {
    [pull_due, push_due, Some(next_poll)]
        .into_iter()
        .flatten()
        .min()
        .map(|deadline| deadline.saturating_duration_since(now).min(LOOP_TICK))
        .unwrap_or(LOOP_TICK)
}

/// Newest entry and number of entries that wait for Zotero: changes when something is edited or sent.
fn outbox_stamp(db: &dyn SqlBackend) -> (i64, i64) {
    if shares_account(db).unwrap_or(false) {
        return (0, 0);
    }
    db.query_rows(
        "SELECT coalesce(max(seq), 0) AS s, count(*) AS n FROM zotero_outbox WHERE library_id = 1",
        &[],
    )
    .ok()
    .and_then(|rows| {
        rows.first()
            .map(|r| (r.get_i64("s").unwrap_or(0), r.get_i64("n").unwrap_or(0)))
    })
    .unwrap_or((0, 0))
}

/// The syncs with Zotero on this computer and with zotero.org take turns: each decides what to send
/// from what it finds in the library, which the other must not change meanwhile.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// The turn of one sync, until it is dropped or given up.
pub(super) struct Turn(AtomicBool);

impl Turn {
    pub(super) fn give_up(&self) {
        if self.0.swap(false, Ordering::AcqRel) {
            TAKEN.store(false, Ordering::Release);
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.give_up();
    }
}

/// Waits for the turn; `None` when `stopped` says so first.
pub(super) fn wait_for_turn(stopped: impl Fn() -> bool) -> Option<Turn> {
    while TAKEN.swap(true, Ordering::AcqRel) {
        if stopped() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(Turn(AtomicBool::new(true)))
}

fn run_probe(probe: Option<fn() -> bool>) -> bool {
    match probe {
        Some(f) => f(),
        None => is_zotero_process_running(),
    }
}

fn build_service(db: &dyn SqlBackend, data_dir: &str, probe: Option<fn() -> bool>) -> SyncService {
    let opts = ZoteroDbOptions {
        data_dir: Some(data_dir.to_owned()),
        is_running: probe,
        keep_backups: Some(KEEP_BACKUPS),
        ..Default::default()
    };
    let (reader, writer) = create_zotero_backends(Some(data_dir), opts);
    let is_running: Option<Box<dyn Fn() -> bool>> =
        probe.map(|f| Box::new(f) as Box<dyn Fn() -> bool>);
    SyncService::new(
        db,
        SyncOptions::new(data_dir),
        Box::new(reader),
        Box::new(writer),
        is_running,
        Some(Box::new(NativeFs)),
        None,
    )
}

/// True when the last read left nothing behind: no error and no object waiting for its parent.
fn last_read_was_clean(db: &dyn SqlBackend) -> bool {
    matches!(get_state(db, "pull_error"), Ok(None))
        && matches!(get_state(db, "pull_incomplete"), Ok(None))
}

enum Command {
    SyncNow,
    SetWrite(bool),
    Refresh,
    Stop,
}

#[derive(Clone)]
struct WorkerConfig {
    db_path: String,
    data_dir: String,
    probe: Option<fn() -> bool>,
    news: Arc<WakeSignal>,
}

/// The background thread that keeps the library and Zotero in step.
struct Worker {
    tx: mpsc::Sender<Command>,
    shared: Arc<Shared>,
}

impl Worker {
    fn start(cfg: WorkerConfig) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::new(Arc::clone(&cfg.news)));
        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("zn-zotero-local-sync".to_owned())
            .spawn(move || run_worker(cfg, rx, thread_shared))
            .map_err(|e| format!("Could not start syncing with Zotero: {e}"))?;
        Ok(Self { tx, shared })
    }

    fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        let _ = self.tx.send(Command::Stop);
    }
}

fn run_worker(cfg: WorkerConfig, rx: mpsc::Receiver<Command>, shared: Arc<Shared>) {
    let db = match RusqliteBackend::open_existing(&cfg.db_path) {
        Ok(db) => db,
        Err(e) => {
            shared.fail(format!("Could not open the library to sync it: {e}"));
            return;
        }
    };
    // What is noted as sent must still be there after a power cut.
    let _ = db.execute_batch("PRAGMA synchronous = FULL");
    let turn = || wait_for_turn(|| shared.stopped.load(Ordering::Acquire));
    let Some(first) = turn() else { return };
    let svc = build_service(&db, &cfg.data_dir, cfg.probe);
    drop(first);
    // Nothing from Zotero is put into a library that has no recent backup, unless the person makes
    // their own.
    let back_up = || copy_before_sync(&db, &cfg.db_path, || {});
    let zotero_db = Path::new(&cfg.data_dir).join("zotero.sqlite");

    let mut seen_files = zotero_stamps(&cfg.data_dir);
    let mut seen_local_files = local_db_stamps(&cfg.db_path);
    let mut seen_outbox = outbox_stamp(&db);
    let mut pulled_files: Option<(Option<Stamp>, Option<Stamp>)> = None;
    let mut pull_due = Some(Instant::now()); // reading right away is "sync on start"
    let mut push_due: Option<Instant> = None;
    let mut next_poll = Instant::now() + POLL_INTERVAL;
    let mut last_running: Option<bool> = None;
    let mut last_push_try = Instant::now();
    shared.publish(&svc, &db, false);

    loop {
        let wait = next_wait_timeout(Instant::now(), pull_due, push_due, next_poll);
        match rx.recv_timeout(wait) {
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Command::Refresh) => {
                shared.publish(&svc, &db, false);
                continue;
            }
            Ok(Command::SyncNow) => {
                shared.set_busy(true);
                let Some(_turn) = turn() else { break };
                let result = back_up().and_then(|_| svc.sync_now(&db)).map(|_| ());
                let running = run_probe(cfg.probe);
                let files = zotero_stamps(&cfg.data_dir);
                // Before the query, so that an edit made in between is found on the next tick.
                seen_local_files = local_db_stamps(&cfg.db_path);
                let outbox = outbox_stamp(&db);
                // Capture post-sync stamps BEFORE publishing idle status so an edit or Zotero
                // write triggered immediately after the caller observes completion is never
                // swallowed into `seen_outbox` / `seen_files`.
                pulled_files = last_read_was_clean(&db).then_some(files);
                seen_files = files;
                seen_outbox = outbox;
                pull_due = None;
                push_due = (result.is_ok()
                    && !running
                    && svc.enabled(&db).unwrap_or(false)
                    && outbox.1 > 0)
                    .then(|| Instant::now() + CHANGE_DEBOUNCE);
                last_push_try = Instant::now();
                next_poll = Instant::now() + POLL_INTERVAL;
                shared.note_error(result.err().map(|e| friendly_error(&e.to_string())));
                shared.publish(&svc, &db, false);
                continue;
            }
            Ok(Command::SetWrite(on)) => {
                shared.set_busy(true);
                let Some(_turn) = turn() else { break };
                let result = back_up().and_then(|_| svc.set_enabled(&db, on)).map(|_| ());
                let running = run_probe(cfg.probe);
                if on {
                    let files = zotero_stamps(&cfg.data_dir);
                    seen_local_files = local_db_stamps(&cfg.db_path);
                    let outbox = outbox_stamp(&db);
                    pulled_files = last_read_was_clean(&db).then_some(files);
                    seen_files = files;
                    seen_outbox = outbox;
                    pull_due = None;
                    push_due = (result.is_ok() && !running && outbox.1 > 0)
                        .then(|| Instant::now() + CHANGE_DEBOUNCE);
                    last_push_try = Instant::now();
                } else {
                    push_due = None;
                }
                shared.note_error(result.err().map(|e| friendly_error(&e.to_string())));
                shared.publish(&svc, &db, false);
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        let files = zotero_stamps(&cfg.data_dir);
        if files != seen_files {
            seen_files = files;
            pull_due = Some(now + CHANGE_DEBOUNCE);
        }
        let poll_due = now >= next_poll;
        let local_files = local_db_stamps(&cfg.db_path);
        let local_changed = match (&local_files, &seen_local_files) {
            (Some(cur), Some(prev)) => cur != prev,
            _ => true,
        };
        if poll_due || local_changed {
            seen_local_files = local_files;
            let outbox = outbox_stamp(&db);
            if outbox != seen_outbox {
                seen_outbox = outbox;
                push_due = Some(now + CHANGE_DEBOUNCE);
                // the "waiting to be written" count follows edits at once
                shared.publish(&svc, &db, false);
            }
        }

        let pulling = poll_due || pull_due.is_some_and(|t| now >= t);
        let pushing = push_due.is_some_and(|t| now >= t);
        if !(pulling || pushing) {
            continue;
        }
        if pulling {
            pull_due = None;
        }
        if pushing {
            push_due = None;
        }
        if poll_due {
            next_poll = now + POLL_INTERVAL;
        }
        if !zotero_db.exists() {
            // nothing to read; the status row says "Zotero not found"
            shared.publish(&svc, &db, false);
            continue;
        }

        let Some(_turn) = turn() else { break };
        shared.set_busy(true);
        let files_before = zotero_stamps(&cfg.data_dir);
        let mut pushed = false;
        let mut running_now = false;
        let result = (|| -> CoreResult<()> {
            let running = run_probe(cfg.probe);
            running_now = running;
            // Zotero closing is a reason to read its database itself (the copy read while it ran
            // cannot tell what was erased) and to try writing again; so is an edit and the timer.
            let closed_now = last_running == Some(true) && !running;
            last_running = Some(running);
            if closed_now || (pulling && pulled_files != Some(files_before)) {
                back_up()?;
                svc.pull(&db)?;
                pulled_files = last_read_was_clean(&db).then_some(files_before);
            }
            let try_push = pushing
                || closed_now
                || (poll_due && last_push_try.elapsed() >= PUSH_RETRY);
            if try_push && !running && svc.enabled(&db)? && !shares_account(&db)? && pending_count(&db, 1)? > 0 {
                last_push_try = Instant::now();
                back_up()?;
                svc.push(&db)?;
                pushed = true;
            }
            Ok(())
        })();
        if pushed {
            let files_after = zotero_stamps(&cfg.data_dir);
            seen_files = files_after;
            if pull_due.is_none() && pulled_files == Some(files_before) {
                pulled_files = Some(files_after);
            }
            seen_local_files = local_db_stamps(&cfg.db_path);
            let outbox_after = outbox_stamp(&db);
            seen_outbox = outbox_after;
            if result.is_ok() && !running_now && outbox_after.1 > 0 && push_due.is_none() {
                push_due = Some(Instant::now() + CHANGE_DEBOUNCE);
            }
        } else if pulling {
            seen_files = files_before;
        }
        shared.note_error(result.err().map(|e| friendly_error(&e.to_string())));
        shared.publish(&svc, &db, false);
    }
    shared.stopped.store(true, Ordering::Release);
}

// ------------------------------------------------------------------------------- app-state side

/// The screen-side half: what the settings page shows and what is waiting on a background job.
pub(crate) struct LocalSyncUi {
    worker: Option<Worker>,
    on: bool,
    pub(super) data_dir: String,
    folder_source: ZoteroFolderSource,
    folder_found: bool,
    status: ZoteroLocalStatus,
    conflicts: Vec<ZoteroLocalConflict>,
    revision: u64,
    seen_changes: u64,
    seen_written_at: Option<String>,
    error_shown: Option<String>,
    /// The person pressed "Sync now" and wants to hear how it went.
    awaiting_manual: bool,
    located: Option<ZoteroLocated>,
    finding: bool,
    checked: Option<ZoteroFolderCheck>,
    running_probe: Option<fn() -> bool>,
}

impl Default for LocalSyncUi {
    fn default() -> Self {
        Self {
            worker: None,
            on: false,
            data_dir: String::new(),
            folder_source: ZoteroFolderSource::Automatic,
            folder_found: false,
            status: ZoteroLocalStatus::off(""),
            conflicts: Vec::new(),
            revision: 0,
            seen_changes: 0,
            seen_written_at: None,
            error_shown: None,
            awaiting_manual: false,
            located: None,
            finding: false,
            checked: None,
            running_probe: None,
        }
    }
}

impl LocalSyncUi {
    pub(crate) fn is_active(&self) -> bool {
        let Some(worker) = self.worker.as_ref() else {
            return false;
        };
        let s = worker.shared.lock();
        s.busy || s.revision != self.revision
    }
}

/// What the person asked a job to do (used by the app's own thread and by tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoteroLocalJob {
    /// Read Zotero's changes, then write ours if writing is on and Zotero is closed.
    SyncNow,
    /// Turn writing into Zotero on or off (turning it on also syncs once).
    SetWrite(bool),
    /// Only report where things stand.
    Status,
}

/// The state after a [`ZoteroLocalJob`].
#[derive(Debug, Clone, PartialEq)]
pub struct ZoteroLocalReport {
    pub status: ZoteroLocalStatus,
    pub conflicts: Vec<ZoteroLocalConflict>,
}

impl AppState {
    /// Library file to sync into; `None` for the demo and in-memory libraries.
    fn zotero_local_db_file(&self) -> Option<&str> {
        Some(self.db_path.as_str())
            .filter(|p| !self.is_demo && !p.is_empty() && *p != ":memory:")
    }

    /// Everything the Settings > Sync rows draw about Zotero on this computer.
    pub fn zotero_local_view(&self) -> ZoteroLocalView {
        let ui = &self.zotero_local;
        let mut status = ui.status.clone();
        if !ui.on {
            status = ZoteroLocalStatus::off(&ui.data_dir);
        }
        ZoteroLocalView {
            supported: self.zotero_local_db_file().is_some(),
            on: ui.on,
            status,
            conflicts: ui.conflicts.clone(),
            data_dir: ui.data_dir.clone(),
            folder_source: ui.folder_source,
            folder_found: ui.folder_found,
            finding: ui.finding,
            located: ui.located.clone(),
            checked: ui.checked.clone(),
        }
    }

    /// The Zotero stand-in for tests: tells the sync whether Zotero is open without looking at the
    /// computer's processes.
    #[doc(hidden)]
    pub fn set_zotero_running_probe(&mut self, probe: fn() -> bool) {
        self.zotero_local.running_probe = Some(probe);
    }

    pub(super) fn refresh_zotero_local_dir(&mut self) {
        let (dir, source) = zotero_local_dir_in_use(self.zotero_local_db_file());
        self.zotero_local.folder_found = Path::new(&dir).join("zotero.sqlite").exists();
        self.zotero_local.data_dir = dir;
        self.zotero_local.folder_source = source;
    }

    /// Whether "Sync with Zotero on this computer" is currently turned on.
    pub(super) fn zotero_local_is_on(&self) -> bool {
        self.zotero_local.on
    }

    fn start_zotero_local_worker(&mut self) {
        self.stop_zotero_local_worker();
        let cfg = WorkerConfig {
            db_path: self.db_path.clone(),
            data_dir: self.zotero_local.data_dir.clone(),
            probe: self.zotero_local.running_probe,
            news: Arc::clone(&self.window_news),
        };
        match Worker::start(cfg) {
            Ok(worker) => {
                self.zotero_local.worker = Some(worker);
                self.zotero_local.status = ZoteroLocalStatus::starting(&self.zotero_local.data_dir);
                self.zotero_local.revision = 0;
                self.zotero_local.seen_changes = 0;
                self.zotero_local.seen_written_at = None;
                self.sync_status = SyncState::Syncing;
            }
            Err(message) => {
                let mut status = ZoteroLocalStatus::off(&self.zotero_local.data_dir);
                status.state = ZoteroLocalState::Error;
                status.last_error = Some(message.clone());
                self.zotero_local.status = status;
                self.sync_status = SyncState::Error(message);
            }
        }
    }

    fn stop_zotero_local_worker(&mut self) {
        // Dropping the worker tells its thread to finish the run it is in and leave.
        self.zotero_local.worker = None;
    }

    /// Start syncing when the library opens, if the person turned it on before.
    pub(super) fn start_zotero_local_sync_on_open(&mut self) {
        if !self.fast_boot {
            self.refresh_zotero_local_dir();
        }
        if self.zotero_local_db_file().is_none() {
            return;
        }
        if std::env::var("ZN_SYNC").ok().as_deref() == Some("0") {
            return;
        }
        let switched_on = matches!(get_state(&*self.db, KEY_ON), Ok(Some(v)) if v == "1");
        let sync_is_off = matches!(sync_mode(&*self.db), Ok(SyncModeName::Off));
        self.zotero_local.on = switched_on && !sync_is_off;
        if self.zotero_local.on {
            if self.fast_boot {
                self.refresh_zotero_local_dir();
            }
            self.start_zotero_local_worker();
        }
    }

    /// The switch "Sync with Zotero on this computer". The first time in a library it asks first.
    pub fn switch_zotero_local_sync(&mut self, on: bool, cx: &mut Context<Self>) {
        let can_start = on && !self.zotero_local.on && self.zotero_local_db_file().is_some();
        if !can_start || !self.asks_before_first_sync(SyncPartner::LocalZotero, cx) {
            self.set_zotero_local_sync(on, cx);
        }
    }

    /// "Sync with Zotero on this computer": on starts reading Zotero's library at once and keeps
    /// reading; off stops. A sync with zotero.org goes on beside it.
    pub fn set_zotero_local_sync(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.zotero_local_db_file().is_none() {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastOpenSavedLibSyncZotero).to_string(),
                Some(zn_i18n::t(zn_i18n::MsgId::ToastDemoNoSyncFile).to_string().to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }
        if on == self.zotero_local.on {
            return;
        }
        let previous_route = sync_mode(&*self.db).ok();
        let saved = if on {
            set_state(&*self.db, KEY_ON, Some("1")).and_then(|_| match previous_route {
                Some(SyncModeName::ZoteroOrg) => Ok(()),
                _ => set_sync_mode(&*self.db, SyncModeName::ZoteroLocal),
            })
        } else {
            set_state(&*self.db, KEY_ON, None).and_then(|_| {
                if matches!(previous_route, Some(SyncModeName::ZoteroLocal)) {
                    set_sync_mode(&*self.db, SyncModeName::Off)
                } else {
                    Ok(())
                }
            })
        };
        if let Err(e) = saved {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastChangeZoteroSyncErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.zotero_local.on = on;
        if on {
            self.refresh_zotero_local_dir();
            self.start_zotero_local_worker();
            let mut note = "Changes you make in Zotero appear here.".to_owned();
            if matches!(previous_route, Some(SyncModeName::ZoteroOrg)) {
                note.push_str(" Syncing with zotero.org goes on as well.");
            }
            if !self.zotero_local.folder_found {
                note = "Zinc could not find Zotero's library. Choose the Zotero data folder below."
                    .to_owned();
            }
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSyncingZoteroLocal).to_string(),
                Some(note),
                ToastKind::Info,
                cx,
            );
        } else {
            self.stop_zotero_local_worker();
            self.zotero_local.status = ZoteroLocalStatus::off(&self.zotero_local.data_dir);
            self.zotero_local.conflicts.clear();
            self.zotero_local.awaiting_manual = false;
            self.zotero_local.error_shown = None;
            if !self.web_sync.is_running() {
                self.sync_status = SyncState::Idle;
            }
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastStoppedZoteroLocal).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
        cx.notify();
    }

    /// Writing into Zotero's database on or off. Needs "Sync with Zotero on this computer".
    pub fn set_zotero_local_write(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(worker) = self.zotero_local.worker.as_ref() else {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastTurnOnZoteroSyncFirst).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
            return;
        };
        worker.send(Command::SetWrite(on));
        self.zotero_local.status.write_enabled = on;
        self.zotero_local.awaiting_manual = false;
        self.sync_status = SyncState::Syncing;
        cx.notify();
    }

    /// Read Zotero now and write waiting changes. Returns false when syncing with Zotero on this
    /// computer is off (the caller then does whatever "Sync now" did before).
    pub fn zotero_local_sync_now(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(worker) = self.zotero_local.worker.as_ref() else {
            return false;
        };
        worker.send(Command::SyncNow);
        self.zotero_local.awaiting_manual = true;
        self.sync_status = SyncState::Syncing;
        cx.notify();
        true
    }

    /// Forget one conflict (or all of them) once the person has looked at it.
    pub fn zotero_local_dismiss_conflict(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        let done = match id {
            Some(id) => self.db.execute(
                "DELETE FROM sync_conflicts WHERE id = ?",
                &[SqlValue::Integer(id)],
            ),
            None => self.db.execute("DELETE FROM sync_conflicts", &[]),
        };
        if let Err(e) = done {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastDismissConflictErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        match id {
            Some(id) => self.zotero_local.conflicts.retain(|c| c.id != id),
            None => self.zotero_local.conflicts.clear(),
        }
        self.zotero_local.status.conflicts = self.zotero_local.conflicts.len() as i64;
        if let Some(worker) = self.zotero_local.worker.as_ref() {
            worker.send(Command::Refresh);
        }
        cx.notify();
    }

    /// "Find Zotero": look for Zotero's data folders in Zotero's own settings and the usual places.
    pub fn zotero_local_find(&mut self, cx: &mut Context<Self>) {
        if self.zotero_local.finding {
            return;
        }
        self.zotero_local.finding = true;
        cx.notify();
        let configured = self
            .zotero_local_db_file()
            .and_then(|f| read_config(Some(f)).zotero_data_dir);
        let in_use = self.zotero_local.data_dir.clone();
        let probe = self.zotero_local.running_probe;
        let job = cx
            .background_executor()
            .spawn(async move { locate_zotero_folders(configured, &in_use, probe) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let located = job.await;
            let _ = this.update(cx, |state, cx| {
                state.zotero_local.finding = false;
                state.zotero_local.located = Some(located);
                cx.notify();
            });
        })
        .detach();
    }

    /// Look inside a folder and say whether it is a usable Zotero data folder.
    pub fn zotero_local_validate(&mut self, dir: String, cx: &mut Context<Self>) {
        let dir = dir.trim().to_owned();
        if dir.is_empty() {
            return;
        }
        let job = cx
            .background_executor()
            .spawn(async move { check_zotero_folder(&dir) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let check = job.await;
            let _ = this.update(cx, |state, cx| {
                state.zotero_local.checked = Some(check);
                cx.notify();
            });
        })
        .detach();
    }

    /// Hide the result of the last folder check.
    pub fn zotero_local_clear_check(&mut self, cx: &mut Context<Self>) {
        self.zotero_local.checked = None;
        cx.notify();
    }

    /// "Browse…": pick a folder, then check it (the person confirms with "Use this folder").
    pub fn zotero_local_choose_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::StatePromptChooseZoteroFolder)),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let _ = this.update(cx, |state, cx| match chosen {
                Some(dir) => state.zotero_local_validate(dir.to_string_lossy().into_owned(), cx),
                None => {}
            });
        })
        .detach();
    }

    /// Use this folder as the Zotero data folder (`None`: go back to the one Zotero itself uses).
    /// Needs a `zotero.sqlite` in it.
    pub fn zotero_local_use_folder(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        let Some(db_file) = self.zotero_local_db_file().map(str::to_owned) else {
            return;
        };
        let dir = dir.map(|d| d.trim().to_owned()).filter(|d| !d.is_empty());
        if let Some(d) = &dir
            && !Path::new(d).join("zotero.sqlite").exists()
        {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastFolderNoZoteroLib).to_string(),
                Some(zn_i18n::tf(zn_i18n::MsgId::ToastNoZoteroSqliteIn, &[("dir", zn_i18n::Arg::Ltr(&d))])),
                ToastKind::Error,
                cx,
            );
            return;
        }
        let saved = update_config(
            Some(&db_file),
            &FilesConfigPatch {
                zotero_data_dir: Some(dir.clone()),
                ..Default::default()
            },
        );
        if let Err(e) = saved {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSaveZoteroFolderErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.refresh_zotero_local_dir();
        self.zotero_local.checked = None;
        self.zotero_local.located = None;
        if self.zotero_local.on {
            self.start_zotero_local_worker();
        }
        let (title, note) = match (&dir, self.zotero_local.folder_source) {
            (_, ZoteroFolderSource::Environment) => (
                "Zotero data folder saved",
                "A folder set outside the app (ZN_ZOTERO_DIR) is still the one in use.".to_owned(),
            ),
            (Some(d), _) => (
                "Zotero data folder changed",
                format!("Sync now reads from {d}."),
            ),
            (None, _) => (
                "Using the folder Zotero itself uses",
                format!("Sync now reads from {}.", self.zotero_local.data_dir),
            ),
        };
        self.toast(title, Some(note), ToastKind::Success, cx);
        cx.notify();
    }

    /// The one sync status speaks for both syncs. The one with zotero.org sets it when it starts and
    /// ends, so beside it this one only shows problems, and what the person asked for.
    fn show_zotero_local_state(&mut self, state: SyncState, had_problem: bool) {
        if !self.syncs_with_zotero_org() {
            self.sync_status = state;
            return;
        }
        if self.web_sync.is_running() {
            return;
        }
        let asked = self.zotero_local.awaiting_manual || matches!(self.sync_status, SyncState::Syncing);
        self.sync_status = match (state, self.web_sync.last_error()) {
            (SyncState::Error(problem), _) => SyncState::Error(problem),
            (SyncState::Syncing, _) if !asked => return,
            (SyncState::Synced(_), _) if !asked && !had_problem => return,
            (SyncState::Synced(_), Some(problem)) => SyncState::Error(problem.to_string()),
            (state, _) => state,
        };
    }

    /// A sync with zotero.org ended well: a problem with Zotero on this computer still stands.
    pub(super) fn show_zotero_local_problem(&mut self) {
        if self.zotero_local.on
            && let Some(problem) = &self.zotero_local.status.last_error
        {
            self.sync_status = SyncState::Error(problem.clone());
        }
    }

    /// Whether this library follows zotero.org, with or without Zotero on this computer.
    pub(super) fn syncs_with_zotero_org(&self) -> bool {
        matches!(sync_mode(&*self.db), Ok(SyncModeName::ZoteroOrg))
    }

    /// The library syncs with Zotero on this computer only, and a zotero.org account is connected.
    pub fn could_sync_with_zotero_org(&self) -> bool {
        let account = self.zotero_sync_account();
        self.zotero_local.on && account.key_set && account.user_id > 0 && !self.syncs_with_zotero_org()
    }

    /// "Sync with zotero.org too".
    pub fn also_sync_with_zotero_org(&mut self, cx: &mut Context<Self>) {
        if self.asks_before_first_sync(SyncPartner::ZoteroOrg, cx) {
            return;
        }
        if let Err(e) = set_sync_mode(&*self.db, SyncModeName::ZoteroOrg) {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastChangeSyncSettingErr).to_string(), Some(e.to_string()), ToastKind::Error, cx);
            return;
        }
        self.sync_with_zotero_org(cx);
    }

    /// Pick up what the background thread has done. Called from the app's regular poll.
    pub fn poll_zotero_local_sync(&mut self, cx: &mut Context<Self>) {
        let Some(worker) = self.zotero_local.worker.as_ref() else {
            return;
        };
        let snap = worker.shared.copy();
        // The thread writes into the library file; that is not an outside change to reload for.
        if snap.busy || snap.revision != self.zotero_local.revision {
            self.services.acknowledge_db_self_write();
        }
        if snap.revision == self.zotero_local.revision {
            return;
        }
        self.zotero_local.revision = snap.revision;

        if let Some(fatal) = snap.fatal {
            let mut status = ZoteroLocalStatus::off(&self.zotero_local.data_dir);
            status.state = ZoteroLocalState::Error;
            status.last_error = Some(fatal.clone());
            self.zotero_local.status = status;
            self.sync_status = SyncState::Error(fatal.clone());
            if self.zotero_local.error_shown.as_deref() != Some(fatal.as_str()) {
                self.zotero_local.error_shown = Some(fatal.clone());
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastZoteroLocalStopped).to_string(),
                    Some(fatal),
                    ToastKind::Error,
                    cx,
                );
            }
            cx.notify();
            return;
        }

        let mut status = match snap.status {
            Some(s) => s,
            None => self.zotero_local.status.clone(),
        };
        status.busy = snap.busy;
        if status.last_error.is_none() {
            status.last_error = snap.op_error.clone();
        }
        let had_problem = self.zotero_local.status.last_error.is_some();
        let brought_in = status.changes_brought_in > self.zotero_local.seen_changes;
        let wrote = status.last_written_at != self.zotero_local.seen_written_at;
        self.zotero_local.seen_changes = status.changes_brought_in;
        self.zotero_local.seen_written_at = status.last_written_at.clone();
        self.zotero_local.folder_found = status.state != ZoteroLocalState::Missing;
        self.zotero_local.conflicts = snap.conflicts;
        self.zotero_local.status = status.clone();

        if brought_in || wrote {
            self.reload_all_async(cx);
        }

        let shown = if status.busy {
            SyncState::Syncing
        } else if let Some(err) = &status.last_error {
            SyncState::Error(err.clone())
        } else {
            SyncState::Synced(zn_i18n::t(zn_i18n::MsgId::StateZoteroLocalUpToDate).to_string())
        };
        self.show_zotero_local_state(shown, had_problem);

        // Say so once when something goes wrong, and again only when the problem changes.
        match &status.last_error {
            Some(err) if !status.busy => {
                if self.zotero_local.error_shown.as_deref() != Some(err.as_str()) {
                    self.zotero_local.error_shown = Some(err.clone());
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastZoteroLocalProblem).to_string(),
                        Some(err.clone()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
            None if !status.busy => self.zotero_local.error_shown = None,
            _ => {}
        }

        // The answer to "Sync now", or a background sync that brought in / wrote changes.
        if self.zotero_local.awaiting_manual && !status.busy {
            self.zotero_local.awaiting_manual = false;
            if status.last_error.is_none() {
                let (title, note) = match (status.state, status.write_enabled, status.pending) {
                    (ZoteroLocalState::Running, true, n) if n > 0 => (
                        "Zotero library read".to_owned(),
                        Some(format!(
                            "{} wait until you close Zotero.",
                            plural(n, "change")
                        )),
                    ),
                    (_, _, n) if n > 0 && !status.write_enabled => (
                        "Zotero library read".to_owned(),
                        Some(format!(
                            "{} here are not written into Zotero (writing is off).",
                            plural(n, "change")
                        )),
                    ),
                    _ => (
                        zn_i18n::t(zn_i18n::MsgId::StateZoteroLocalUpToDate).to_string(),
                        None,
                    ),
                };
                self.toast(title, note, ToastKind::Success, cx);
            }
        } else if (brought_in || wrote) && !status.busy && status.last_error.is_none() {
            let mut parts = Vec::new();
            if brought_in {
                parts.push("brought in changes from Zotero".to_owned());
            }
            if wrote {
                parts.push("wrote local changes to Zotero".to_owned());
            }
            if status.pending > 0 && status.state == ZoteroLocalState::Running && status.write_enabled
            {
                parts.push(format!(
                    "{} waiting until Zotero closes",
                    plural(status.pending, "change")
                ));
            }
            let detail = if parts.is_empty() {
                "Zotero library is up to date.".to_owned()
            } else {
                let joined = parts.join("; ");
                let mut chars = joined.chars();
                let sentence = chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_default();
                format!("{sentence}.")
            };
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSyncedWithZotero).to_string(),
                Some(detail),
                ToastKind::Success,
                cx,
            );
        }
        cx.notify();
    }

    /// Runs one job against a library file and a Zotero data folder on the calling thread and
    /// reports the result. Used by the app's own thread and by tests.
    pub fn zotero_local_sync_job(
        db_path: &str,
        data_dir: &str,
        job: ZoteroLocalJob,
        running: Option<fn() -> bool>,
    ) -> CoreResult<ZoteroLocalReport> {
        if db_path.is_empty() || db_path == ":memory:" {
            return Err(CoreError::InvalidInput(
                "open a saved library to sync with Zotero".to_owned(),
            ));
        }
        let db = RusqliteBackend::open_existing(db_path)?;
        let svc = build_service(&db, data_dir, running);
        let engine = match job {
            ZoteroLocalJob::SyncNow => svc.sync_now(&db)?,
            ZoteroLocalJob::SetWrite(on) => svc.set_enabled(&db, on)?,
            ZoteroLocalJob::Status => svc.status(&db)?,
        };
        let conflicts = svc
            .conflicts(&db)?
            .into_iter()
            .map(ZoteroLocalConflict::from)
            .collect();
        Ok(ZoteroLocalReport {
            status: ZoteroLocalStatus::from_engine(&engine),
            conflicts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(has_database: bool, readable: bool) -> DataDirInfo {
        DataDirInfo {
            dir: "C:/Users/me/Zotero".to_owned(),
            exists: true,
            database_path: "C:/Users/me/Zotero/zotero.sqlite".to_owned(),
            has_database,
            size_bytes: Some(3 * 1024 * 1024),
            item_count: Some(12),
            collection_count: Some(1),
            attachment_count: Some(4),
            last_modified: Some("2026-10-30T11:15:42Z".to_owned()),
            has_storage_folder: true,
            readable,
            error: None,
        }
    }

    #[test]
    fn folder_descriptions_say_what_is_there_in_plain_words() {
        assert_eq!(
            describe_data_dir(&info(false, false)),
            "No Zotero library (zotero.sqlite) in this folder."
        );
        assert_eq!(
            describe_data_dir(&info(true, true)),
            "Zotero library: 12 items, last modified 2026-10-30 11:15"
        );
        let mut locked = info(true, false);
        locked.error = Some("Zotero has the database locked. Close Zotero to read it.".to_owned());
        assert_eq!(
            describe_data_dir(&locked),
            "zotero.sqlite found (3.0 MB). Zotero has the database locked. Close Zotero to read it."
        );
        let check = check_from(&info(true, true));
        assert_eq!(
            check.details.as_deref(),
            Some("4 attachments, 1 collection, 3.0 MB, has a storage folder")
        );
        assert!(check_from(&info(false, false)).details.is_none());
    }

    #[test]
    fn folders_compare_without_regard_to_slashes_case_or_a_trailing_separator() {
        assert!(same_path("C:\\Users\\Me\\Zotero\\", "c:/users/me/zotero"));
        assert!(!same_path("C:/Users/Me/Zotero", "C:/Users/Me/Zotero2"));
    }

    #[test]
    fn a_locked_database_is_explained_without_jargon() {
        assert!(
            friendly_error("Zotero is running; zotero.sqlite is locked").starts_with("Zotero has its database locked")
        );
        assert_eq!(friendly_error("disk full"), "disk full");
    }

    #[test]
    fn the_status_wording_follows_the_engine() {
        let engine = SyncStatusEx {
            enabled: true,
            zotero: ZoteroAppState::Running,
            data_dir: "D".to_owned(),
            pending: 3,
            last_pull_at: Some("t1".to_owned()),
            last_push_at: None,
            last_backup: None,
            last_error: None,
            conflicts: 2,
            change_count: 5,
            busy: false,
        };
        let status = ZoteroLocalStatus::from_engine(&engine);
        assert_eq!(status.state, ZoteroLocalState::Running);
        assert!(status.write_enabled);
        assert_eq!((status.pending, status.conflicts, status.changes_brought_in), (3, 2, 5));
        assert_eq!(ZoteroLocalStatus::off("D").state, ZoteroLocalState::Off);
    }

    #[test]
    fn sqlite_stamp_tracks_change_counter_across_rapid_same_size_commits() {
        let dir = std::env::temp_dir().join(format!(
            "zn-sqlite-stamp-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("zotero.sqlite");
        let db = RusqliteBackend::open_file(&path.to_string_lossy()).unwrap();
        db.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('aaaa');")
            .unwrap();
        let s1 = stamp(&path).expect("first stamp");
        assert!(s1.change_counter.is_some());
        db.execute_batch("UPDATE t SET v = 'bbbb';").unwrap();
        let s2 = stamp(&path).expect("second stamp");
        assert_ne!(
            s1.change_counter, s2.change_counter,
            "SQLite file change counter must advance even when size and coarse mtime match"
        );
        assert_ne!(s1, s2);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_sync_counts_as_active_only_while_busy_or_unseen_and_raises_news() {
        let news = Arc::new(WakeSignal::default());
        let shared = Arc::new(Shared::new(Arc::clone(&news)));
        let (tx, _rx) = mpsc::channel();
        let mut ui = LocalSyncUi {
            worker: Some(Worker {
                tx,
                shared: Arc::clone(&shared),
            }),
            ..Default::default()
        };
        assert!(
            !ui.is_active(),
            "an idle worker with nothing new does not keep the window awake"
        );

        let seen = news.seen();
        shared.set_busy(true);
        assert_ne!(news.seen(), seen, "starting work wakes the window");
        assert!(ui.is_active());

        ui.revision = shared.copy().revision;
        assert!(
            ui.is_active(),
            "still active while busy even after the revision is seen"
        );

        let seen = news.seen();
        shared.note_error(Some("busy".to_owned()));
        assert_ne!(news.seen(), seen, "noting an error wakes the window");
        let seen = news.seen();
        shared.fail("stopped".to_owned());
        assert_ne!(news.seen(), seen, "a fatal error wakes the window");
        assert!(
            ui.is_active(),
            "unseen revision keeps the worker active until polled"
        );

        ui.revision = shared.copy().revision;
        assert!(
            !ui.is_active(),
            "idle again once busy is false and the revision is seen"
        );
    }

    #[test]
    fn wait_timeout_respects_debounce_and_caps_at_loop_tick() {
        let now = Instant::now();
        let far = now + POLL_INTERVAL;
        assert_eq!(next_wait_timeout(now, None, None, far), LOOP_TICK);
        assert_eq!(
            next_wait_timeout(now, Some(now + Duration::from_millis(250)), None, far),
            Duration::from_millis(250)
        );
        assert_eq!(
            next_wait_timeout(
                now,
                Some(now + Duration::from_millis(900)),
                Some(now + Duration::from_millis(120)),
                far,
            ),
            Duration::from_millis(120)
        );
        assert!(local_db_stamps(":memory:").is_none());
        assert!(local_db_stamps("").is_none());
    }
}
