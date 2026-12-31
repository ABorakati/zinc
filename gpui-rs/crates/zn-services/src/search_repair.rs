//! Runs the one check of a library's full-text index ([`zn_search::search::repair`]) in the
//! background of the app and of the engine.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use zn_base::error::CoreResult;
use zn_base::traits::SqlBackend as _;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::search::repair::{Repair, Repaired, is_done, repair};

use crate::db_watcher::{DbSelfWriteGuard, DbSelfWriteState};

/// Leaves the start of the app alone.
const START_AFTER: Duration = Duration::from_secs(5);
/// How long a change of another program may wait to be shown before the check writes anyway. Only
/// the window shows them.
const CHANGE_WAITS: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    changed: Condvar,
}

impl Stop {
    /// Waits. `false` once stopped.
    fn wait(&self, time: Duration) -> bool {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let (stopped, _) = self
            .changed
            .wait_timeout_while(stopped, time, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        !*stopped
    }
}

struct Library {
    stop: Arc<Stop>,
    self_writes: DbSelfWriteState,
}

impl Repair for Library {
    type Writing = DbSelfWriteGuard;

    fn begin_write(&self) -> DbSelfWriteGuard {
        let until = Instant::now() + CHANGE_WAITS;
        while self.self_writes.change_waits()
            && Instant::now() < until
            && self.stop.wait(Duration::from_millis(100))
        {}
        self.self_writes.begin()
    }

    fn pause(&self, time: Duration) -> bool {
        self.stop.wait(time)
    }
}

/// The running check of one library. Dropping it stops the check at its next pause; the next start
/// goes on from there.
pub(crate) struct SearchRepair(Arc<Stop>);

impl SearchRepair {
    pub(crate) fn start(db_path: &str, self_writes: DbSelfWriteState) -> Self {
        Self::start_after(START_AFTER, db_path, self_writes)
    }

    fn start_after(delay: Duration, db_path: &str, self_writes: DbSelfWriteState) -> Self {
        let stop = Arc::<Stop>::default();
        let library = Library { stop: Arc::clone(&stop), self_writes };
        let db_path = db_path.to_owned();
        let spawned = thread::Builder::new().name("zn-search-repair".to_owned()).spawn(move || {
            if !library.stop.wait(delay) {
                return;
            }
            let started = Instant::now();
            match run(&db_path, &library) {
                Ok(Repaired { items: 0, .. }) => {}
                Ok(done) => log::info!(
                    "zn-services: put {} items into the full-text index in {:?}",
                    done.items,
                    started.elapsed()
                ),
                // The next start tries again.
                Err(err) => log::warn!("zn-services: could not check the full-text index: {err}"),
            }
        });
        if let Err(err) = spawned {
            log::warn!("zn-services: could not check the full-text index: {err}");
        }
        Self(stop)
    }
}

impl Drop for SearchRepair {
    fn drop(&mut self) {
        *self.0.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.0.changed.notify_all();
    }
}

fn run(db_path: &str, library: &Library) -> CoreResult<Repaired> {
    if is_done(&RusqliteBackend::open_readonly(db_path)?)? {
        return Ok(Repaired::default());
    }
    let db = RusqliteBackend::open_existing(db_path)?;
    // It reads everything once, so a large cache would only take memory.
    db.execute_batch("PRAGMA cache_size = -8192; PRAGMA mmap_size = 0;")?;
    repair(&db, library)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_search::search::fts::{SearchOpts, search_items};

    #[test]
    fn a_library_is_repaired_in_the_background_and_its_window_does_not_reload() {
        let dir = std::env::temp_dir().join(format!("zn-search-repair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.sqlite");
        let path_text = path.to_str().unwrap();
        let db = RusqliteBackend::open_library(path_text).unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('ITEM0001', 'book', 'quokka', '{}', '2026', '2026')",
            &[],
        )
        .unwrap();
        let mut services = crate::ServicesManager::new();
        services.start_db_watcher(&path);
        let running = SearchRepair::start_after(Duration::ZERO, path_text, services.share_db_self_write_state());
        let until = Instant::now() + Duration::from_secs(20);
        while !is_done(&db).unwrap() {
            assert!(Instant::now() < until, "the check did not end");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(search_items(&db, "quokka", SearchOpts::default()).unwrap().total, 1);
        thread::sleep(crate::db_watcher::DEFAULT_POLL_INTERVAL + Duration::from_millis(300));
        assert!(!services.external_db_changed(), "Zinc's own write");
        drop((running, services, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
