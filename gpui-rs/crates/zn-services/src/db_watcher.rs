//! Lightweight background file watcher detecting external writes to Zinc's `library.sqlite`
//! (and its `-wal` journal) while ignoring Zinc's own acknowledged writes.

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::OsString;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::SystemTime;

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
struct DbStamp {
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
fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = OsString::from(db_path.as_os_str());
    os.push("-wal");
    PathBuf::from(os)
}

#[cfg(not(target_arch = "wasm32"))]
fn snapshot_db(db_path: &Path, wal_path: &Path) -> DbStamp {
    DbStamp {
        main: read_file_stamp(db_path),
        wal: read_file_stamp(wal_path),
    }
}

/// Polls a SQLite database file and its `-wal` companion on a lightweight daemon thread.
///
/// Call [`Self::acknowledge_self_write`] immediately after Zinc performs its own write so that
/// self-modifications are ignored, and poll [`Self::take_changed`] from the UI loop to reload
/// when another process modifies the database.
#[cfg(not(target_arch = "wasm32"))]
pub struct DbChangeWatcher {
    db_path: PathBuf,
    wal_path: PathBuf,
    last_stamp: Arc<Mutex<DbStamp>>,
    changed: Arc<AtomicBool>,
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
        let wal_path = wal_path_for(&db_path);
        let initial = snapshot_db(&db_path, &wal_path);
        let last_stamp = Arc::new(Mutex::new(initial));
        let changed = Arc::new(AtomicBool::new(false));
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));

        let db_bg = db_path.clone();
        let wal_bg = wal_path.clone();
        let stamp_bg = Arc::clone(&last_stamp);
        let changed_bg = Arc::clone(&changed);
        let stop_bg = Arc::clone(&stop_signal);

        let thread = thread::Builder::new()
            .name("zn-db-watcher".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*stop_bg;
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

                    let current = snapshot_db(&db_bg, &wal_bg);
                    if let Ok(mut last) = stamp_bg.lock() {
                        if *last != current {
                            *last = current;
                            changed_bg.store(true, Ordering::Release);
                        }
                    }
                }
            })
            .ok();

        Self {
            db_path,
            wal_path,
            last_stamp,
            changed,
            stop_signal,
            thread,
        }
    }

    /// Path to the watched SQLite database file.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Returns `true` if an external process modified the database since the last call,
    /// resetting the dirty flag.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// Records Zinc's own write so the watcher treats the current file state as already known.
    pub fn acknowledge_self_write(&self) {
        let current = snapshot_db(&self.db_path, &self.wal_path);
        if let Ok(mut last) = self.last_stamp.lock() {
            *last = current;
        }
        self.changed.store(false, Ordering::Release);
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

    /// Always returns `false` on `wasm32`.
    pub fn take_changed(&self) -> bool {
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
}
