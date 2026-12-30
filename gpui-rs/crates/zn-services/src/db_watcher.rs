//! Lightweight background file watcher detecting external writes to Zinc's `library.sqlite`
//! (and its `-wal` journal) while ignoring Zinc's own acknowledged writes.

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::OsString;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::SystemTime;

#[cfg(not(target_arch = "wasm32"))]
use zn_engine_ctl::engine_activity::EngineActivity;

/// Default polling interval for external SQLite database modifications.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct FileStamp {
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DbStamp {
    main: FileStamp,
    wal: FileStamp,
}

#[cfg(not(target_arch = "wasm32"))]
fn read_file_stamp(path: &Path) -> FileStamp {
    match fs::metadata(path) {
        Ok(meta) => FileStamp {
            exists: true,
            len: meta.len(),
            modified: meta.modified().ok(),
        },
        Err(_) => FileStamp {
            exists: false,
            len: 0,
            modified: None,
        },
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = OsString::from(db_path.as_os_str());
    os.push("-wal");
    PathBuf::from(os)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn snapshot_db(db_path: &Path, wal_path: &Path) -> DbStamp {
    DbStamp {
        main: read_file_stamp(db_path),
        wal: read_file_stamp(wal_path),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct DbWatcherShared {
    db_path: PathBuf,
    wal_path: PathBuf,
    last_stamp: Mutex<DbStamp>,
    changed: AtomicBool,
    /// Another program had a part in the last change that was noticed.
    outside: AtomicBool,
    /// A plugin or an assistant changed the library. Kept apart from `changed`, which Zinc's own writes clear.
    plugin_changed: AtomicBool,
    leases: Arc<AtomicUsize>,
    epoch: Arc<AtomicU64>,
    plugin_writes: Arc<AtomicU64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DbWatcherShared {
    fn change_waits(&self) -> bool {
        if self.leases.load(Ordering::Acquire) > 0 {
            return false;
        }
        self.changed.load(Ordering::Acquire)
            || self
                .last_stamp
                .lock()
                .is_ok_and(|last| *last != snapshot_db(&self.db_path, &self.wal_path))
    }
}

/// Shared in-process self-write lease state that can be held by [`crate::ServicesManager`] even
/// before a [`DbChangeWatcher`] starts (e.g. during fast boot) and bound to the watcher later.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct DbSelfWriteState {
    leases: Arc<AtomicUsize>,
    epoch: Arc<AtomicU64>,
    /// The writes of plugins, see [`Self::plugin_writes`].
    plugin_writes: Arc<AtomicU64>,
    watcher: Arc<Mutex<Option<Arc<DbWatcherShared>>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for DbSelfWriteState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl DbSelfWriteState {
    /// Creates a fresh self-write lease tracker with zero active writers.
    pub fn new() -> Self {
        Self {
            leases: Arc::new(AtomicUsize::new(0)),
            epoch: Arc::new(AtomicU64::new(0)),
            plugin_writes: Arc::default(),
            watcher: Arc::new(Mutex::new(None)),
        }
    }

    /// A plugin writes through its own connection, but it is part of Zinc: the list is loaded again after its
    /// change, and the change does not count as one of another program. The same holds for an assistant that uses
    /// Zinc's MCP server. [`zn_db::db::library_write::LibraryWrite`] counts them.
    pub fn plugin_writes(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.plugin_writes)
    }

    /// Acquires an RAII self-write lease guard that suppresses external-change alerts until dropped.
    pub fn begin(&self) -> DbSelfWriteGuard {
        self.leases.fetch_add(1, Ordering::AcqRel);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        DbSelfWriteGuard {
            inner: Some(DbSelfWriteGuardInner {
                leases: Arc::clone(&self.leases),
                epoch: Arc::clone(&self.epoch),
                shared: None,
                shared_slot: Some(Arc::clone(&self.watcher)),
            }),
        }
    }

    /// See [`DbChangeWatcher::change_waits`].
    pub(crate) fn change_waits(&self) -> bool {
        let watcher = self.watcher.lock().ok().and_then(|slot| slot.clone());
        watcher.is_some_and(|watcher| watcher.change_waits())
    }

    pub(crate) fn bind_watcher(&self, shared: Option<Arc<DbWatcherShared>>) {
        if let Ok(mut slot) = self.watcher.lock() {
            *slot = shared;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct DbSelfWriteGuardInner {
    leases: Arc<AtomicUsize>,
    epoch: Arc<AtomicU64>,
    shared: Option<Arc<DbWatcherShared>>,
    shared_slot: Option<Arc<Mutex<Option<Arc<DbWatcherShared>>>>>,
}

/// RAII lease suppressing [`DbChangeWatcher`] external-change alerts while an in-process
/// background writer modifies SQLite. Dropping the last active guard refreshes the watcher's
/// baseline file stamp so Zinc's own background writes never trigger a false reload.
#[cfg(not(target_arch = "wasm32"))]
pub struct DbSelfWriteGuard {
    inner: Option<DbSelfWriteGuardInner>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DbSelfWriteGuard {
    /// Returns a no-op guard for libraries without a file-backed watcher.
    pub fn noop() -> Self {
        Self { inner: None }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DbSelfWriteGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let shared = inner.shared.or_else(|| {
            inner
                .shared_slot
                .as_ref()
                .and_then(|slot| slot.lock().ok().and_then(|g| g.clone()))
        });
        if let Some(shared) = shared {
            if let Ok(mut last) = shared.last_stamp.lock() {
                let prev = inner.leases.fetch_sub(1, Ordering::AcqRel);
                inner.epoch.fetch_add(1, Ordering::AcqRel);
                if prev == 1 {
                    *last = snapshot_db(&shared.db_path, &shared.wal_path);
                    shared.changed.store(false, Ordering::Release);
                }
            } else {
                inner.leases.fetch_sub(1, Ordering::AcqRel);
                inner.epoch.fetch_add(1, Ordering::AcqRel);
            }
        } else {
            inner.leases.fetch_sub(1, Ordering::AcqRel);
            inner.epoch.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Polls a SQLite database file and its `-wal` companion on a lightweight daemon thread.
///
/// Call [`Self::acknowledge_self_write`] immediately after Zinc performs its own write (or hold a
/// [`DbSelfWriteGuard`] from [`Self::begin_self_write`] across background DB writes) so that
/// self-modifications are ignored, and poll [`Self::take_changed`] from the UI loop to reload
/// when another process modifies the database.
#[cfg(not(target_arch = "wasm32"))]
pub struct DbChangeWatcher {
    shared: Arc<DbWatcherShared>,
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DbChangeWatcher {
    /// Starts watching `db_path` (and `<db_path>-wal`) every 2 seconds.
    pub fn start(db_path: PathBuf) -> Self {
        Self::start_with_interval(db_path, DEFAULT_POLL_INTERVAL)
    }

    /// Starts watching `db_path` (and `<db_path>-wal`) with an explicit polling interval.
    pub fn start_with_interval(db_path: PathBuf, interval: Duration) -> Self {
        Self::start_with_leases(
            db_path,
            interval,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::default(),
            Arc::default(),
        )
    }

    /// Starts watching `db_path` bound to an existing [`DbSelfWriteState`].
    pub(crate) fn start_with_state(
        db_path: PathBuf,
        interval: Duration,
        state: &DbSelfWriteState,
        activity: Arc<EngineActivity>,
    ) -> Self {
        let watcher = Self::start_with_leases(
            db_path,
            interval,
            Arc::clone(&state.leases),
            Arc::clone(&state.epoch),
            Arc::clone(&state.plugin_writes),
            activity,
        );
        state.bind_watcher(Some(Arc::clone(&watcher.shared)));
        watcher
    }

    fn start_with_leases(
        db_path: PathBuf,
        interval: Duration,
        leases: Arc<AtomicUsize>,
        epoch: Arc<AtomicU64>,
        plugin_writes: Arc<AtomicU64>,
        activity: Arc<EngineActivity>,
    ) -> Self {
        let wal_path = wal_path_for(&db_path);
        let initial = snapshot_db(&db_path, &wal_path);
        let shared = Arc::new(DbWatcherShared {
            db_path,
            wal_path,
            last_stamp: Mutex::new(initial),
            changed: AtomicBool::new(false),
            outside: AtomicBool::new(false),
            plugin_changed: AtomicBool::new(false),
            leases,
            epoch,
            plugin_writes,
        });
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));

        let shared_bg = Arc::clone(&shared);
        let stop_bg = Arc::clone(&stop_signal);

        let thread = thread::Builder::new()
            .name("zn-db-watcher".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*stop_bg;
                let mut untold = false;
                let mut plugin_changes_seen = shared_bg.plugin_writes.load(Ordering::Acquire) >> 32;
                loop {
                    let guard = match lock.lock() {
                        Ok(g) => g,
                        Err(_) => break,
                    };
                    if *guard {
                        break;
                    }
                    let (guard, _) = match cvar.wait_timeout(guard, interval) {
                        Ok(res) => res,
                        Err(_) => break,
                    };
                    if *guard {
                        break;
                    }
                    drop(guard);

                    // Not at once: a change can turn out to be Zinc's own a moment later.
                    if std::mem::take(&mut untold) && shared_bg.changed.load(Ordering::Acquire) {
                        activity.tell();
                    }
                    // Read before the file: a change counted here is in the stamp below.
                    let plugin_writes = shared_bg.plugin_writes.load(Ordering::Acquire);
                    let plugin_done = plugin_writes >> 32 != plugin_changes_seen;
                    if plugin_done {
                        plugin_changes_seen = plugin_writes >> 32;
                        shared_bg.plugin_changed.store(true, Ordering::Release);
                        activity.tell();
                    }
                    let epoch_before = shared_bg.epoch.load(Ordering::Acquire);
                    if shared_bg.leases.load(Ordering::Acquire) > 0 {
                        continue;
                    }
                    let current = snapshot_db(&shared_bg.db_path, &shared_bg.wal_path);
                    let writes_after = shared_bg.plugin_writes.load(Ordering::Acquire);
                    let by_plugin = plugin_done
                        || writes_after >> 32 != plugin_changes_seen
                        || plugin_writes as u32 != 0
                        || writes_after as u32 != 0;
                    if let Ok(mut last) = shared_bg.last_stamp.lock() {
                        if shared_bg.leases.load(Ordering::Acquire) > 0
                            || shared_bg.epoch.load(Ordering::Acquire) != epoch_before
                        {
                            continue;
                        }
                        if *last != current {
                            *last = current;
                            // A change that still waits may be from another program.
                            if !by_plugin || !shared_bg.changed.load(Ordering::Acquire) {
                                shared_bg.outside.store(!by_plugin, Ordering::Release);
                            }
                            shared_bg.changed.store(true, Ordering::Release);
                            untold = true;
                        }
                    }
                }
            })
            .ok();

        Self {
            shared,
            stop_signal,
            thread,
        }
    }

    pub(crate) fn shared_handle(&self) -> Arc<DbWatcherShared> {
        Arc::clone(&self.shared)
    }

    /// Path to the watched SQLite database file.
    pub fn db_path(&self) -> &Path {
        &self.shared.db_path
    }

    /// Acquires a thread-safe RAII lease that suppresses external-change alerts while an
    /// in-process background writer touches SQLite.
    pub fn begin_self_write(&self) -> DbSelfWriteGuard {
        self.shared.leases.fetch_add(1, Ordering::AcqRel);
        self.shared.epoch.fetch_add(1, Ordering::AcqRel);
        DbSelfWriteGuard {
            inner: Some(DbSelfWriteGuardInner {
                leases: Arc::clone(&self.shared.leases),
                epoch: Arc::clone(&self.shared.epoch),
                shared: Some(Arc::clone(&self.shared)),
                shared_slot: None,
            }),
        }
    }

    /// Returns `true` if an external process, a plugin or an assistant modified the database since the last call,
    /// resetting the dirty flag.
    pub fn take_changed(&self) -> bool {
        let by_plugin = self.shared.plugin_changed.swap(false, Ordering::AcqRel);
        let changed = self.shared.leases.load(Ordering::Acquire) == 0
            && self.shared.changed.swap(false, Ordering::AcqRel);
        if by_plugin && !changed {
            self.shared.outside.store(false, Ordering::Release);
        }
        by_plugin || changed
    }

    /// Whether another program had a part in the change that [`Self::take_changed`] reported, and not only plugins and assistants.
    pub fn changed_outside(&self) -> bool {
        self.shared.outside.load(Ordering::Acquire)
    }

    /// Whether the file has a change that nobody has reported or acknowledged yet. A lease taken now would hide it.
    pub fn change_waits(&self) -> bool {
        self.shared.change_waits()
    }

    /// Records Zinc's own write so the watcher treats the current file state as already known.
    pub fn acknowledge_self_write(&self) {
        if let Ok(mut last) = self.shared.last_stamp.lock() {
            self.shared.epoch.fetch_add(1, Ordering::AcqRel);
            *last = snapshot_db(&self.shared.db_path, &self.shared.wal_path);
            self.shared.changed.store(false, Ordering::Release);
        } else {
            self.shared.epoch.fetch_add(1, Ordering::AcqRel);
            self.shared.changed.store(false, Ordering::Release);
        }
    }

    /// Stops the background polling thread cleanly.
    pub fn stop(&mut self) {
        let (lock, cvar) = &*self.stop_signal;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DbChangeWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// No-op self-write lease guard on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[derive(Debug, Default)]
pub struct DbSelfWriteGuard;

#[cfg(target_arch = "wasm32")]
impl DbSelfWriteGuard {
    /// Returns a no-op guard on `wasm32`.
    pub fn noop() -> Self {
        Self
    }
}

/// No-op database file watcher on `wasm32` where host filesystem polling threads are unavailable.
#[cfg(target_arch = "wasm32")]
pub struct DbChangeWatcher {
    db_path: PathBuf,
}

#[cfg(target_arch = "wasm32")]
impl DbChangeWatcher {
    /// Starts watching `db_path` (no-op on `wasm32`).
    pub fn start(db_path: PathBuf) -> Self {
        Self::start_with_interval(db_path, DEFAULT_POLL_INTERVAL)
    }

    /// Starts watching `db_path` with an explicit polling interval (no-op on `wasm32`).
    pub fn start_with_interval(db_path: PathBuf, _interval: Duration) -> Self {
        Self { db_path }
    }

    /// Path to the watched SQLite database file.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// No-op self-write guard on `wasm32`.
    pub fn begin_self_write(&self) -> DbSelfWriteGuard {
        DbSelfWriteGuard::noop()
    }

    /// Always returns `false` on `wasm32`.
    pub fn take_changed(&self) -> bool {
        false
    }

    /// Always returns `false` on `wasm32`.
    pub fn changed_outside(&self) -> bool {
        false
    }

    /// No-op on `wasm32`.
    pub fn acknowledge_self_write(&self) {}

    /// No-op on `wasm32`.
    pub fn stop(&mut self) {}
}

#[cfg(target_arch = "wasm32")]
impl Drop for DbChangeWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn db_watcher_detects_external_write_and_ignores_acknowledged_self_write() {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "zn-db-watcher-test-{}-{nanos}.sqlite",
            std::process::id()
        ));
        fs::write(&db_path, b"initial-sqlite-state").expect("seed temp db file");

        let mut watcher =
            DbChangeWatcher::start_with_interval(db_path.clone(), Duration::from_millis(25));
        assert!(!watcher.take_changed(), "fresh watcher should not report change");

        // 1. Self-write acknowledged immediately -> must NOT trigger changed flag.
        fs::write(&db_path, b"self-write-payload-longer").expect("write self update");
        watcher.acknowledge_self_write();
        thread::sleep(Duration::from_millis(90));
        assert!(
            !watcher.take_changed(),
            "acknowledged self-write must be ignored"
        );

        // 2. External write (unacknowledged) -> MUST trigger changed flag.
        thread::sleep(Duration::from_millis(20));
        fs::write(&db_path, b"external-process-modified-database-contents")
            .expect("write external update");
        let mut detected = false;
        for _ in 0..30 {
            if watcher.take_changed() {
                detected = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(detected, "expected watcher to detect unacknowledged external write");
        assert!(
            !watcher.take_changed(),
            "take_changed should reset dirty flag after returning true"
        );

        // 3. External write to companion -wal file -> MUST also trigger changed flag.
        let wal_path = wal_path_for(&db_path);
        fs::write(&wal_path, b"wal-frame-12345").expect("write wal file");
        let mut wal_detected = false;
        for _ in 0..30 {
            if watcher.take_changed() {
                wal_detected = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(wal_detected, "expected watcher to detect -wal modification");

        watcher.stop();
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(&wal_path);
    }

    #[test]
    fn self_write_lease_guards_suppress_watcher_until_last_guard_drops() {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "zn-db-watcher-lease-test-{}-{nanos}.sqlite",
            std::process::id()
        ));
        let wal_path = wal_path_for(&db_path);
        fs::write(&db_path, b"initial-sqlite-state").expect("seed temp db file");

        let mut watcher =
            DbChangeWatcher::start_with_interval(db_path.clone(), Duration::from_millis(20));

        let g1 = watcher.begin_self_write();
        let g2 = watcher.begin_self_write();

        fs::write(&db_path, b"bg-writer-1-payload").expect("write db under lease");
        thread::sleep(Duration::from_millis(70));
        assert!(!watcher.take_changed(), "must suppress change while leases > 0");

        drop(g1);
        fs::write(&wal_path, b"bg-writer-2-wal-frames").expect("write wal under second lease");
        thread::sleep(Duration::from_millis(70));
        assert!(!watcher.take_changed(), "must still suppress while one lease remains");

        // Last guard drops and refreshes the baseline stamp -> still no false change.
        drop(g2);
        thread::sleep(Duration::from_millis(70));
        assert!(
            !watcher.take_changed(),
            "dropping last self-write guard must refresh baseline and suppress reload"
        );

        // Subsequent external write must still be detected normally.
        fs::write(&wal_path, b"external-process-wal-frames-after-lease")
            .expect("write external wal");
        let mut detected = false;
        for _ in 0..30 {
            if watcher.take_changed() {
                detected = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(detected, "external write after lease drop must be detected");

        watcher.stop();
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(&wal_path);
    }

    /// The list is loaded again after a plugin's change, but only another program's change is "outside".
    #[test]
    fn a_change_by_a_plugin_is_not_an_outside_change() {
        let dir = std::env::temp_dir().join(format!("zn-db-watcher-plugin-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("library.sqlite");
        fs::write(&db_path, b"0").expect("seed temp db file");
        let state = DbSelfWriteState::new();
        let tick = Duration::from_millis(25);
        let watcher = DbChangeWatcher::start_with_state(db_path.clone(), tick, &state, Arc::default());
        let writes = state.plugin_writes();
        let mut size = 1;
        let mut write = || {
            size += 1;
            fs::write(&db_path, vec![b'x'; size]).expect("write");
        };
        let noticed = || {
            for _ in 0..200 {
                if watcher.take_changed() {
                    return watcher.changed_outside();
                }
                thread::sleep(tick);
            }
            panic!("the change was not noticed");
        };

        const DONE: u64 = (1 << 32) - 1;
        writes.fetch_add(1, Ordering::AcqRel);
        write();
        assert!(!noticed(), "a plugin that is still writing");
        writes.fetch_add(1, Ordering::AcqRel);
        thread::sleep(tick * 8);
        write();
        assert!(!noticed(), "two plugins that write at the same time");
        writes.fetch_sub(1, Ordering::AcqRel);
        write();
        writes.fetch_add(DONE, Ordering::AcqRel);
        assert!(!noticed(), "and are done");
        thread::sleep(tick * 8);
        watcher.take_changed();

        // Zinc writes while the plugin does, for example the citation key check after a click.
        let own = state.begin();
        writes.fetch_add(1, Ordering::AcqRel);
        write();
        writes.fetch_add(DONE, Ordering::AcqRel);
        drop(own);
        watcher.acknowledge_self_write();
        assert!(!noticed(), "Zinc's own write does not hide a plugin's change");
        thread::sleep(tick * 8);
        assert!(!watcher.take_changed(), "it is reported once");

        // A plugin opens the library but changes nothing.
        writes.fetch_add(1, Ordering::AcqRel);
        writes.fetch_sub(1, Ordering::AcqRel);
        thread::sleep(tick * 8);
        assert!(!watcher.take_changed(), "nothing changed");
        write();
        assert!(noticed(), "another program's change is not hidden by it");

        drop(watcher);
        let _ = fs::remove_dir_all(&dir);
    }
}
