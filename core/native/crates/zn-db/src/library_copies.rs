//! Copies of the library file: the ones Zinc makes before a sync, and going back to any copy.
//!
//! Going back happens when Zinc starts, before it opens the library. The library of that moment is
//! set aside, not overwritten, and the copy stays where it is.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};

use crate::db::rusqlite_backend::RusqliteBackend;
use crate::library_backup::{Content, write_backup};
use crate::migrations::{SCHEMA_HEAD, backup_stem, disk::missing_room, read_schema_version, utc_stamp_now};

/// How long a copy made before a sync is recent enough, and how many are kept. As in Zotero.
const SYNC_COPY_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const KEEP_SYNC_COPIES: usize = 2;

/// In the library's `meta` table, when the person makes their own backups of it.
const NO_SYNC_COPIES: &str = "no_backup_before_sync";

/// In the library's `meta` table, when the copies before a sync leave out what Zinc can make again.
const SYNC_COPIES_WITHOUT_CACHE_DATA: &str = "backup_before_sync_without_cache_data";

/// Beside the library: the name of the copy to go back to at the next start.
const REQUEST: &str = ".library.restore";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyKind {
    /// Made when Zinc first opened a library of an older app.
    FirstOpen,
    BeforeUpgrade,
    BeforeSync,
    /// The library that a restore replaced.
    BeforeRestore,
}

impl CopyKind {
    fn infix(self) -> &'static str {
        match self {
            Self::FirstOpen => ".backup-gpui-",
            Self::BeforeUpgrade => ".backup-v",
            Self::BeforeSync => ".backup-sync-",
            Self::BeforeRestore => ".before-restore-",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryCopy {
    pub path: PathBuf,
    pub kind: CopyKind,
    pub made: SystemTime,
    pub bytes: u64,
}

fn folder(library: &str) -> &Path {
    match Path::new(library).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// `path` with `suffix` after its whole name.
pub(crate) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The copies beside the library, the newest first.
pub fn list_copies(library: &str) -> Vec<LibraryCopy> {
    let stem = backup_stem(library);
    let mut copies: Vec<LibraryCopy> = std::fs::read_dir(folder(library))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(&stem)?.strip_suffix(".sqlite")?;
            let kind = [
                CopyKind::FirstOpen,
                CopyKind::BeforeSync,
                CopyKind::BeforeRestore,
                CopyKind::BeforeUpgrade,
            ]
            .into_iter()
            .find(|kind| rest.starts_with(kind.infix()))?;
            let meta = entry.metadata().ok()?;
            Some(LibraryCopy {
                path: entry.path(),
                kind,
                made: meta.modified().ok()?,
                bytes: meta.len(),
            })
        })
        .collect();
    copies.sort_by_key(|copy| std::cmp::Reverse(copy.made));
    copies
}

/// Gives a copy its final name once all of it is on the disk. Without this, a power cut could leave a
/// file that has the name of a backup and not its content.
pub fn finish_copy(partial: &Path, copy: &Path) -> std::io::Result<()> {
    std::fs::File::options().write(true).open(partial)?.sync_all()?;
    std::fs::rename(partial, copy)
}

fn is_set(db: &dyn SqlBackend, name: &str) -> CoreResult<bool> {
    let rows = db.query_rows("SELECT 1 FROM meta WHERE name = ?", &[SqlValue::Text(name.to_owned())])?;
    Ok(!rows.is_empty())
}

fn set(db: &dyn SqlBackend, name: &str, on: bool) -> CoreResult<()> {
    let sql = if on {
        "INSERT OR REPLACE INTO meta(name, value) VALUES(?, '1')"
    } else {
        "DELETE FROM meta WHERE name = ?"
    };
    db.execute(sql, &[SqlValue::Text(name.to_owned())]).map(|_| ())
}

/// Whether the library is copied before a sync. It is, unless the person turned this off.
pub fn copies_before_sync(db: &dyn SqlBackend) -> CoreResult<bool> {
    Ok(!is_set(db, NO_SYNC_COPIES)?)
}

pub fn set_copies_before_sync(db: &dyn SqlBackend, on: bool) -> CoreResult<()> {
    set(db, NO_SYNC_COPIES, !on)
}

/// Whether the copies before a sync leave out what Zinc can make again.
pub fn sync_copies_exclude_cache_data(db: &dyn SqlBackend) -> CoreResult<bool> {
    is_set(db, SYNC_COPIES_WITHOUT_CACHE_DATA)
}

pub fn set_sync_copies_exclude_cache_data(db: &dyn SqlBackend, on: bool) -> CoreResult<()> {
    set(db, SYNC_COPIES_WITHOUT_CACHE_DATA, on)
}

/// Deletes the copies made before a sync. Those from an upgrade or a restore stay. One that cannot be
/// deleted does not keep the others.
pub fn delete_sync_copies(library: &str) -> CoreResult<()> {
    let mut result = Ok(());
    for copy in list_copies(library).into_iter().filter(|copy| copy.kind == CopyKind::BeforeSync) {
        if let Err(e) = std::fs::remove_file(&copy.path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            result = Err(CoreError::Io(format!("{} could not be deleted: {e}", copy.path.display())));
        }
    }
    result
}

/// Copies the library before a sync with zotero.org changes it: always before the first sync, then
/// once a day, unless the person turned this off. An error means that there is no copy, and the
/// sync must not start. `making` is called when a copy is made.
pub fn copy_before_sync(
    db: &dyn SqlBackend,
    library: &str,
    making: impl FnOnce(),
) -> CoreResult<Option<PathBuf>> {
    let empty = db.query_rows("SELECT 1 FROM items UNION ALL SELECT 1 FROM collections LIMIT 1", &[])?.is_empty();
    if !Path::new(library).is_file() || empty || !copies_before_sync(db)? {
        return Ok(None);
    }
    let made_by_sync = |copy: &LibraryCopy| copy.kind == CopyKind::BeforeSync;
    let recent = list_copies(library).into_iter().find(made_by_sync).is_some_and(|newest| {
        newest.made.elapsed().is_ok_and(|age| age < SYNC_COPY_EVERY)
    });
    if recent {
        return Ok(None);
    }

    let refused = |why: String| {
        CoreError::Io(format!(
            "Zinc did not sync, because it could not back up your library first: {why}. Nothing was changed."
        ))
    };
    let content =
        if sync_copies_exclude_cache_data(db)? { Content::WithoutCacheData } else { Content::Everything };
    // Without the cache data, the copy is a small part of the library.
    if content == Content::Everything
        && let Some((need, free)) = missing_room(db, library)?
    {
        return Err(refused(format!("this needs {need} MB free on its disk, and {free} MB are free")));
    }
    making();
    let name = format!("{}{}{}.sqlite", backup_stem(library), CopyKind::BeforeSync.infix(), utc_stamp_now());
    let out = folder(library).join(name);
    write_backup(library, &out, content).map_err(|e| refused(e.to_string()))?;
    for old in list_copies(library).into_iter().filter(made_by_sync).skip(KEEP_SYNC_COPIES) {
        let _ = std::fs::remove_file(old.path);
    }
    Ok(Some(out))
}

/// A restore was stopped halfway, and the library may not be in its place.
pub fn is_half_restored(library: &str) -> bool {
    Swap::file(library).is_file()
}

/// Finishes a restore that was stopped halfway. Everything that opens a library does this first: it
/// would find no library, or make an empty one.
pub fn finish_restore(library: &str) -> CoreResult<Option<PathBuf>> {
    let Some(swap) = Swap::unfinished(library) else { return Ok(None) };
    swap.finish(library).map_err(|e| CoreError::Io(format!("the restore could not be finished: {e}")))?;
    Ok(Some(folder(library).join(swap.copy)))
}

/// Asks for `copy` to become the library when Zinc starts next. Fails when it is not usable.
pub fn ask_restore(library: &str, copy: &Path) -> CoreResult<()> {
    check(copy)?;
    let name = copy.file_name().unwrap_or_default().to_string_lossy();
    std::fs::write(folder(library).join(REQUEST), name.as_bytes())
        .map_err(|e| CoreError::Io(format!("the choice could not be saved: {e}")))
}

pub fn restore_is_asked(library: &str) -> bool {
    folder(library).join(REQUEST).is_file() || is_half_restored(library)
}

/// A complete library that this version of Zinc can open.
fn check(copy: &Path) -> CoreResult<()> {
    let damaged = |why: String| CoreError::Io(format!("the copy {} cannot be used: {why}", copy.display()));
    let db = RusqliteBackend::open_readonly(&copy.to_string_lossy()).map_err(|e| damaged(e.to_string()))?;
    let version = read_schema_version(&db).map_err(|e| damaged(e.to_string()))?;
    if version > SCHEMA_HEAD {
        return Err(damaged("a newer version of Zinc made it".to_owned()));
    }
    let rows = db.query_rows("PRAGMA quick_check(1)", &[]).map_err(|e| damaged(e.to_string()))?;
    let result = rows.first().and_then(|r| r.at(0)).and_then(|v| match v {
        SqlValue::Text(text) => Some(text.as_str()),
        _ => None,
    });
    if result != Some("ok") {
        return Err(damaged("it is damaged".to_owned()));
    }
    db.query_rows("SELECT 1 FROM items LIMIT 1", &[]).map_err(|e| damaged(e.to_string()))?;
    Ok(())
}

/// Goes back to the copy that was asked for. Call it before the library is opened. `Ok(None)`:
/// nothing was asked. `Err`: the library is as it was. The request is used up either way.
pub fn restore_if_asked(library: &str) -> CoreResult<Option<PathBuf>> {
    if let Some(copy) = finish_restore(library)? {
        return Ok(Some(copy));
    }
    let request = folder(library).join(REQUEST);
    let Ok(name) = std::fs::read_to_string(&request) else {
        return Ok(None);
    };
    std::fs::remove_file(&request)
        .map_err(|e| CoreError::Io(format!("the request to restore a copy could not be removed: {e}")))?;
    let name = name.trim();
    let copy = list_copies(library)
        .into_iter()
        .find(|copy| copy.path.file_name().is_some_and(|n| n.to_string_lossy() == name))
        .ok_or_else(|| CoreError::Io(format!("the copy {name} is not there any more")))?
        .path;
    check(&copy)?;
    restore(library, &copy)?;
    Ok(Some(copy))
}

/// In a restored library. The next sync would repeat what the person goes back from, so they start it
/// themselves.
pub(crate) fn pause_sync(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute("INSERT OR REPLACE INTO sync_state(name, value) VALUES('mode', 'off')", &[])?;
    db.execute("DELETE FROM sync_state WHERE name = 'zotero_local_on'", &[])?;
    Ok(())
}

fn restore(library: &str, copy: &Path) -> CoreResult<()> {
    let failed = |what: &str, e: &dyn std::fmt::Display| CoreError::Io(format!("{what}: {e}"));
    // An old plan would put a copy in place that is not finished yet.
    if is_half_restored(library) {
        std::fs::remove_file(Swap::file(library)).map_err(|e| failed("an earlier restore is in the way", &e))?;
    }
    // Prepare everything beside the library, so the swap itself is only renames.
    let incoming = beside(Path::new(library), ".restoring");
    // The choices about the copies before a sync are those of today, not the ones in the copy. A
    // damaged library cannot tell them.
    let choices = RusqliteBackend::open_readonly(library)
        .and_then(|db| Ok((copies_before_sync(&db)?, sync_copies_exclude_cache_data(&db)?)))
        .ok();
    let prepared = (|| {
        std::fs::copy(copy, &incoming).map_err(|e| failed("the copy could not be read", &e))?;
        let db = RusqliteBackend::open_file(&incoming.to_string_lossy())?;
        pause_sync(&db)?;
        if let Some((on, without_cache_data)) = choices {
            set_copies_before_sync(&db, on)?;
            set_sync_copies_exclude_cache_data(&db, without_cache_data)?;
        }
        db.execute_batch("PRAGMA journal_mode = DELETE")
    })();
    let clean_up = |e: CoreError| {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(beside(&incoming, suffix));
        }
        e
    };
    prepared.map_err(clean_up)?;

    // Fold the log into the library. SQLite refuses this while another program has the library
    // open, also on systems that would let its file be renamed. Only damage is no obstacle: it is a
    // reason to be here, and the log is set aside together with the library.
    const IN_USE: &str = "another program is using the library (close Word, your browser and AI assistants, then try again)";
    if Path::new(library).is_file()
        && let Ok(db) = RusqliteBackend::open_file(library)
    {
        let _ = db.execute_batch("PRAGMA busy_timeout = 5000");
        if let Err(e) = db.execute_batch("PRAGMA journal_mode = DELETE")
            && !["malformed", "not a database", "corrupt"].iter().any(|damage| e.to_string().contains(damage))
        {
            return Err(clean_up(failed(IN_USE, &e)));
        }
    }
    let name = format!("{}{}{}.sqlite", backup_stem(library), CopyKind::BeforeRestore.infix(), utc_stamp_now());
    // From here on a start that finds this file finishes the swap, wherever this one stopped.
    let plan = Swap { aside: name, copy: copy.file_name().unwrap_or_default().to_string_lossy().into_owned() };
    plan.save(library).map_err(|e| clean_up(failed("the restore could not be prepared", &e)))?;
    plan.finish(library).map_err(|e| {
        if plan.undo(library) {
            clean_up(failed(IN_USE, &e))
        } else {
            // The plan stays, so the next start finishes this.
            failed("the restore will be finished when Zinc starts next", &e)
        }
    })
}

/// A library that is being exchanged for a copy. The copy waits as `<library>.restoring`.
struct Swap {
    /// The name that the old library gets.
    aside: String,
    /// The copy that was asked for.
    copy: String,
}

/// The log goes first: a library without its log is still complete when it was folded in, and a
/// log without its library is found again by its name.
const PARTS: [&str; 3] = ["-shm", "-wal", ""];

impl Swap {
    fn file(library: &str) -> PathBuf {
        beside(Path::new(library), ".swap")
    }

    fn save(&self, library: &str) -> std::io::Result<()> {
        let file = Self::file(library);
        let partial = beside(&file, ".partial");
        std::fs::File::options().write(true).open(beside(Path::new(library), ".restoring"))?.sync_all()?;
        std::fs::write(&partial, format!("{}\n{}", self.aside, self.copy))?;
        finish_copy(&partial, &file)
    }

    fn unfinished(library: &str) -> Option<Self> {
        let text = std::fs::read_to_string(Self::file(library)).ok()?;
        let (aside, copy) = text.split_once('\n')?;
        Some(Self { aside: aside.to_owned(), copy: copy.to_owned() })
    }

    /// Every step can be repeated: what was moved is not there to be moved again.
    fn finish(&self, library: &str) -> std::io::Result<()> {
        let incoming = beside(Path::new(library), ".restoring");
        // Without it the copy is in place already.
        if incoming.exists() {
            let aside = folder(library).join(&self.aside);
            for part in PARTS {
                let from = beside(Path::new(library), part);
                if from.exists() {
                    step();
                    let mut to = beside(&aside, part);
                    if to.exists() {
                        // The old library is there already. This one was made since, by another program.
                        to = beside(&to, &format!(".made-{}", utc_stamp_now()));
                    }
                    std::fs::rename(&from, to)?;
                }
            }
            step();
            std::fs::rename(&incoming, library)?;
        }
        step();
        // The copy is in place, so this is no failure: a later start removes the plan.
        let _ = std::fs::remove_file(Self::file(library));
        Ok(())
    }

    /// Whether the old library is back.
    fn undo(&self, library: &str) -> bool {
        let aside = folder(library).join(&self.aside);
        let back = PARTS.iter().all(|part| {
            let (from, to) = (beside(&aside, part), beside(Path::new(library), part));
            !from.exists() || (!to.exists() && std::fs::rename(from, to).is_ok())
        });
        back && std::fs::remove_file(Self::file(library)).is_ok()
    }
}

/// Where a test can stop a restore.
#[cfg(not(test))]
fn step() {}
#[cfg(test)]
use tests::step;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::disk::pretend::FREE_BYTES;

    std::thread_local! {
        static STOP_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    /// Zinc is gone at the chosen step.
    pub(super) fn step() {
        if let Some(left) = STOP_AT.get() {
            STOP_AT.set(left.checked_sub(1));
            assert!(left > 0, "stopped");
        }
    }

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-copies-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn library(&self) -> String {
            self.0.join("library.sqlite").to_str().unwrap().to_owned()
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn add(db: &RusqliteBackend, key: &str) {
        db.execute(
            "INSERT INTO items(key, item_type, data, date_added, date_modified) VALUES(?, 'book', '{}', '2026', '2026')",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    }

    fn keys(path: &str) -> Vec<String> {
        let db = RusqliteBackend::open_file(path).unwrap();
        let rows = db.query_rows("SELECT key FROM items ORDER BY key", &[]).unwrap();
        rows.iter().map(|r| r.get_str("key").unwrap().to_owned()).collect()
    }

    #[test]
    fn a_sync_starts_with_a_copy_once_a_day_and_not_without_one() {
        let home = Home::new("sync");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        let sync = || copy_before_sync(&db, &library, || {});

        assert!(sync().unwrap().is_none(), "an empty library has nothing to lose");
        add(&db, "ITEM0001");
        FREE_BYTES.set(Some(0));
        let error = sync().unwrap_err().to_string();
        assert!(error.contains("did not sync") && error.contains("0 MB are free"), "{error}");
        assert!(list_copies(&library).is_empty());
        FREE_BYTES.set(None);

        let first = sync().unwrap().expect("the first sync makes a copy");
        add(&db, "ITEM0002");
        assert_eq!(keys(first.to_str().unwrap()), ["ITEM0001"]);
        assert!(sync().unwrap().is_none(), "the copy of today is recent enough");

        let day = Duration::from_secs(25 * 60 * 60);
        for age in (1..=3).rev() {
            for copy in list_copies(&library) {
                let file = std::fs::File::options().write(true).open(copy.path).unwrap();
                file.set_modified(copy.made - day).unwrap();
            }
            assert!(sync().unwrap().is_some(), "{age}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(list_copies(&library).len(), KEEP_SYNC_COPIES);
        assert!(!first.exists());
    }

    #[test]
    fn no_copy_is_made_when_the_person_makes_their_own() {
        let home = Home::new("own-backups");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        add(&db, "ITEM0001");
        let sync = || copy_before_sync(&db, &library, || {}).unwrap();
        let of_an_upgrade = folder(&library).join("library.backup-v1-to-v2-20260101-000000-000.sqlite");
        std::fs::write(&of_an_upgrade, "x").unwrap();
        assert!(copies_before_sync(&db).unwrap());
        let copy = sync().unwrap();

        set_copies_before_sync(&db, false).unwrap();
        assert!(!copies_before_sync(&db).unwrap());
        assert!(copy.exists(), "turning it off deletes nothing");
        // A folder cannot be deleted like a file. Zinc says so, and deletes the others.
        let stuck = beside(&copy.with_extension(""), "-stuck.sqlite");
        std::fs::create_dir(&stuck).unwrap();
        let error = delete_sync_copies(&library).unwrap_err().to_string();
        assert!(error.contains("-stuck.sqlite could not be deleted"), "{error}");
        assert!(!copy.exists() && of_an_upgrade.exists());
        std::fs::remove_dir(&stuck).unwrap();
        delete_sync_copies(&library).unwrap();
        // Also with no room on the disk, which otherwise keeps a sync from starting.
        FREE_BYTES.set(Some(0));
        assert!(sync().is_none());
        FREE_BYTES.set(None);

        set_copies_before_sync(&db, true).unwrap();
        assert!(sync().is_some());
    }

    #[test]
    fn a_copy_without_cache_data_is_restored_as_a_library() {
        let home = Home::new("without-cache");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        add(&db, "ITEM0001");
        assert!(!sync_copies_exclude_cache_data(&db).unwrap());
        set_sync_copies_exclude_cache_data(&db, true).unwrap();
        // It needs little room, so the size of the library does not matter.
        FREE_BYTES.set(Some(0));
        let copy = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
        FREE_BYTES.set(None);
        drop(db);

        ask_restore(&library, &copy).unwrap();
        assert_eq!(restore_if_asked(&library).unwrap(), Some(copy));
        let db = RusqliteBackend::open_library(&library).unwrap();
        assert!(crate::library_backup::has_files_to_read(&db).unwrap());
        assert!(sync_copies_exclude_cache_data(&db).unwrap(), "the choice is part of the library");
        assert_eq!(keys(&library), ["ITEM0001"]);
    }

    #[test]
    fn going_back_to_a_copy_keeps_both_libraries_and_pauses_sync() {
        let home = Home::new("restore");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        add(&db, "ITEM0001");
        db.execute("INSERT INTO sync_state(name, value) VALUES('mode', 'zotero-org'), ('web_library_version', '7')", &[])
            .unwrap();
        let copy = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
        db.execute("DELETE FROM items", &[]).unwrap();
        add(&db, "ITEM0002");
        drop(db);

        assert!(restore_if_asked(&library).unwrap().is_none(), "nobody asked");
        ask_restore(&library, &copy).unwrap();
        assert!(restore_is_asked(&library));
        assert_eq!(restore_if_asked(&library).unwrap(), Some(copy.clone()));
        assert!(!restore_is_asked(&library));
        assert_eq!(keys(&library), ["ITEM0001"]);
        assert!(copy.exists());
        let db = RusqliteBackend::open_library(&library).unwrap();
        let mode = db.query_rows("SELECT value FROM sync_state WHERE name = 'mode'", &[]).unwrap();
        assert_eq!(mode[0].get_str("value"), Some("off"));
        drop(db);

        // The library that was replaced is itself a copy to go back to.
        let aside = list_copies(&library).into_iter().find(|c| c.kind == CopyKind::BeforeRestore).unwrap();
        assert_eq!(keys(aside.path.to_str().unwrap()), ["ITEM0002"]);
        ask_restore(&library, &aside.path).unwrap();
        restore_if_asked(&library).unwrap();
        assert_eq!(keys(&library), ["ITEM0002"]);
    }

    #[test]
    fn going_back_to_a_copy_keeps_the_choice_about_backups() {
        let home = Home::new("restore-choice");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        add(&db, "ITEM0001");
        let made_while_on = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
        set_copies_before_sync(&db, false).unwrap();
        set_sync_copies_exclude_cache_data(&db, true).unwrap();
        drop(db);
        let go_back = |copy: &Path| {
            ask_restore(&library, copy).unwrap();
            restore_if_asked(&library).unwrap();
            RusqliteBackend::open_library(&library).unwrap()
        };
        let db = go_back(&made_while_on);
        assert!(!copies_before_sync(&db).unwrap() && sync_copies_exclude_cache_data(&db).unwrap());

        set_copies_before_sync(&db, true).unwrap();
        drop(db);
        // The library that the first restore replaced was made while the backups were off.
        let made_while_off = list_copies(&library).into_iter().find(|c| c.kind == CopyKind::BeforeRestore).unwrap();
        assert!(copies_before_sync(&go_back(&made_while_off.path)).unwrap());
    }

    #[test]
    fn a_restore_that_was_stopped_is_finished_at_the_next_start() {
        let mut stops = 0;
        for at in 0.. {
            let home = Home::new(&format!("stopped-{at}"));
            let library = home.library();
            let db = RusqliteBackend::open_library(&library).unwrap();
            add(&db, "OLDPAPER");
            let copy = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
            add(&db, "NEWPAPER");
            drop(db);
            ask_restore(&library, &copy).unwrap();
            STOP_AT.set(Some(at));
            let stopped = std::panic::catch_unwind(|| restore_if_asked(&library)).is_err();
            STOP_AT.set(None);
            if stopped {
                stops += 1;
                if at % 2 == 0 {
                    assert!(restore_is_asked(&library), "the next start knows, stopped at {at}");
                    assert_eq!(restore_if_asked(&library).unwrap(), Some(copy));
                } else {
                    // Another program opens the library first, or a library beside it.
                    RusqliteBackend::open_library(home.0.join("other.sqlite").to_str().unwrap()).unwrap();
                    RusqliteBackend::open_library(&library).unwrap();
                }
            }
            assert_eq!(keys(&library), ["OLDPAPER"], "stopped at {at}");
            assert_eq!(restore_if_asked(&library).unwrap(), None);
            let old = list_copies(&library).into_iter().find(|c| c.kind == CopyKind::BeforeRestore).unwrap();
            assert_eq!(keys(old.path.to_str().unwrap()), ["NEWPAPER", "OLDPAPER"]);
            if !stopped {
                break;
            }
        }
        assert!(stops >= 3, "{stops}");
    }

    #[test]
    fn a_copy_that_cannot_be_used_changes_nothing() {
        let home = Home::new("bad");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        add(&db, "ITEM0001");
        let copy = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
        drop(db);
        let bytes = std::fs::read(&copy).unwrap();
        std::fs::write(&copy, &bytes[..bytes.len() / 2]).unwrap();
        assert!(ask_restore(&library, &copy).is_err());

        // Damaged or deleted after it was chosen.
        for damage in [true, false] {
            std::fs::write(&copy, &bytes).unwrap();
            ask_restore(&library, &copy).unwrap();
            if damage {
                std::fs::write(&copy, &bytes[..bytes.len() / 2]).unwrap();
            } else {
                std::fs::remove_file(&copy).unwrap();
            }
            let before = home.files();
            assert!(restore_if_asked(&library).is_err());
            let after: Vec<_> = before.into_iter().filter(|name| name != REQUEST).collect();
            assert_eq!(home.files(), after);
            assert_eq!(keys(&library), ["ITEM0001"]);
        }
    }

    #[test]
    fn a_library_in_use_stays_as_it_is() {
        let home = Home::new("busy");
        let library = home.library();
        let db = RusqliteBackend::open_library(&library).unwrap();
        add(&db, "ITEM0001");
        let copy = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
        add(&db, "ITEM0002");
        ask_restore(&library, &copy).unwrap();
        let error = restore_if_asked(&library).unwrap_err().to_string();
        assert!(error.contains("another program is using the library"), "{error}");
        assert_eq!(list_copies(&library).len(), 1);
        add(&db, "ITEM0003");
        drop(db);
        assert_eq!(keys(&library), ["ITEM0001", "ITEM0002", "ITEM0003"]);
    }
}
