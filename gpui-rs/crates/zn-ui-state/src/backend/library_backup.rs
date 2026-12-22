//! One backup before this app first writes to an existing library (`gpui-ui/src/packaged.ts`
//! `backupOnce`), beside the per-upgrade backups the migrations already keep.
//!
//! The backup is a `VACUUM INTO` copy made next to the library, named
//! `library.backup-gpui-<YYYYMMDD-HHMM>.sqlite` (the old app's `toISOString`, cut at the
//! minute). It is made once per folder: when any such file is already there, the library is
//! not copied again, so every later start only opens it. A library file that does not exist
//! yet has nothing to copy (it is created and migrated), and an in-memory library is skipped.
//! The copy is written under a `.partial` name and renamed when complete, so a copy cut short
//! by killing the app is never taken for a backup.
//!
//! Opening stops when the copy cannot be made: a failed backup never costs the person their
//! library, and `open_internal` returns the error instead of opening the file for writing.

use std::path::{Path, PathBuf};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::rusqlite_backend::RusqliteBackend;

/// First part of a backup's file name; the rest is `<stamp>.sqlite`.
pub const BACKUP_PREFIX: &str = "library.backup-gpui-";

/// Tiny hidden marker recording the confirmed backup filename so repeat launches skip `read_dir`.
const BACKUP_MARKER: &str = ".library.backup-gpui";

/// Added to a backup's name while it is being written.
const PARTIAL_SUFFIX: &str = ".partial";

/// The backup file name for a fixed stamp.
pub fn backup_file_name(stamp: &str) -> String {
    format!("{BACKUP_PREFIX}{stamp}.sqlite")
}

/// Is `name` a first-write backup (`library.backup-gpui-*.sqlite`, any case)?
fn is_backup_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let prefix = BACKUP_PREFIX.as_bytes();
    let suffix = b".sqlite";
    bytes.len() >= prefix.len() + suffix.len()
        && bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
        && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// The folder the library file lives in (`"."` for a bare file name).
fn library_dir(db_path: &str) -> &Path {
    match Path::new(db_path).parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn read_backup_marker(dir: &Path) -> Option<PathBuf> {
    let marker = dir.join(BACKUP_MARKER);
    let raw = std::fs::read_to_string(marker).ok()?;
    let name = raw.trim();
    if !is_backup_name(name) {
        return None;
    }
    let path = dir.join(name);
    path.is_file().then_some(path)
}

fn write_backup_marker(dir: &Path, backup_path: &Path) {
    if let Some(name) = backup_path.file_name().and_then(|n| n.to_str()) {
        if is_backup_name(name) {
            let _ = std::fs::write(dir.join(BACKUP_MARKER), name);
        }
    }
}

/// Delete the half-written copies an interrupted backup left behind.
fn remove_partial_backups(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(PARTIAL_SUFFIX))
            .is_some_and(is_backup_name);
        if stale {
            // One that cannot be deleted makes the `VACUUM INTO` below fail if the names meet.
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Every first-write backup beside the library, by name; the app makes at most one.
pub fn backups_in(db_path: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(library_dir(db_path))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(is_backup_name)
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// The backup already made for this library, if any.
pub fn existing_backup(db_path: &str) -> Option<PathBuf> {
    let dir = library_dir(db_path);
    if let Some(marked) = read_backup_marker(dir) {
        return Some(marked);
    }
    let mut best: Option<PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_backup_name)
            {
                if best.as_ref().is_none_or(|cur| path < *cur) {
                    best = Some(path);
                }
            }
        }
    }
    if let Some(ref found) = best {
        write_backup_marker(dir, found);
    }
    best
}

/// The short UTC stamp of a backup's name: `YYYYMMDD-HHMM` (the old app took
/// `toISOString()` and cut it at the minute).
pub fn utc_stamp_now() -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    stamp_from_iso(&zn_ops::maintenance::format_iso_utc(now_ms))
}

/// `2024-12-03T12:00:00Z` -> `20241203-1200`.
fn stamp_from_iso(iso: &str) -> String {
    let digits: String = iso.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 12 {
        return digits;
    }
    format!("{}-{}", &digits[0..8], &digits[8..12])
}

/// Is there a file at `db_path` to copy (a missing or in-memory library has nothing)?
fn has_library_file(db_path: &str) -> bool {
    !db_path.trim().is_empty() && db_path != ":memory:" && Path::new(db_path).is_file()
}

/// Returns `true` when `db_path` is an existing library file on disk that does not yet have a
/// first-write backup beside it.
pub fn needs_backup(db_path: &str) -> bool {
    has_library_file(db_path) && existing_backup(db_path).is_none()
}

/// Make the one backup beside `db_path`, or return the backup already there.
///
/// `Ok(None)` means there was nothing to copy (an in-memory or not-yet-created library).
/// `Err` means the copy could not be made, and the library must not be opened for writing.
pub fn backup_once(db_path: &str) -> CoreResult<Option<PathBuf>> {
    backup_once_inner(db_path, utc_stamp_now)
}

/// `backup_once` with a fixed stamp, so a test can name the copy it expects.
pub fn backup_once_with(db_path: &str, stamp: &str) -> CoreResult<Option<PathBuf>> {
    backup_once_inner(db_path, || stamp.to_owned())
}

fn backup_once_inner(db_path: &str, make_stamp: impl FnOnce() -> String) -> CoreResult<Option<PathBuf>> {
    if !has_library_file(db_path) {
        return Ok(None);
    }
    if let Some(existing) = existing_backup(db_path) {
        return Ok(Some(existing));
    }
    let stamp = make_stamp();
    let dir = library_dir(db_path);
    let out = dir.join(backup_file_name(&stamp));
    let partial = dir.join(format!("{}{PARTIAL_SUFFIX}", backup_file_name(&stamp)));
    remove_partial_backups(dir);
    let failed = |e: &dyn std::fmt::Display| {
        CoreError::Io(format!(
            "could not back up the library before opening it: {e}. The library was not opened."
        ))
    };
    let src = RusqliteBackend::open_readonly(db_path).map_err(|e| failed(&e))?;
    let copied = src.execute(
        "VACUUM INTO ?",
        &[SqlValue::Text(partial.to_string_lossy().into_owned())],
    );
    drop(src);
    let renamed = match copied {
        Ok(_) => std::fs::rename(&partial, &out).map_err(|e| failed(&e)),
        Err(e) => Err(failed(&e)),
    };
    if let Err(e) = renamed {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    write_backup_marker(dir, &out);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "zn-library-backup-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn library(dir: &Path) -> String {
        let path = dir.join("library.sqlite");
        let db = RusqliteBackend::open_library(path.to_str().unwrap()).unwrap();
        drop(db);
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_new_library_has_nothing_to_back_up() {
        let tmp = TempDir::new("new");
        let missing = tmp.0.join("library.sqlite");
        assert_eq!(backup_once(missing.to_str().unwrap()).unwrap(), None);
        assert_eq!(backup_once(":memory:").unwrap(), None);
        assert!(backups_in(missing.to_str().unwrap()).is_empty());
    }

    #[test]
    fn the_stamp_is_the_iso_time_cut_at_the_minute() {
        assert_eq!(stamp_from_iso("2024-12-03T12:34:56Z"), "20241203-1234");
        assert_eq!(
            backup_file_name("20241203-1234"),
            "library.backup-gpui-20241203-1234.sqlite"
        );
    }

    #[test]
    fn one_backup_is_made_and_later_opens_reuse_it() {
        let tmp = TempDir::new("once");
        let db = library(&tmp.0);
        let out = backup_once_with(&db, "20241203-1200").unwrap().unwrap();
        assert_eq!(
            out.file_name().and_then(|n| n.to_str()),
            Some("library.backup-gpui-20241203-1200.sqlite")
        );
        assert!(out.is_file());
        // A second attempt (another stamp included) finds the first backup and skips.
        let again = backup_once_with(&db, "20250101-0900").unwrap().unwrap();
        assert_eq!(again, out);
        assert_eq!(backups_in(&db).len(), 1);
        // The copy is a working library of its own.
        let copy = RusqliteBackend::open_existing(out.to_str().unwrap()).unwrap();
        assert!(
            !copy
                .query_rows(
                    "SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = 'items'",
                    &[],
                )
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_half_written_copy_is_never_taken_for_a_backup() {
        let tmp = TempDir::new("partial");
        let db = library(&tmp.0);
        // What a process killed during `VACUUM INTO` leaves behind.
        let stale = tmp
            .0
            .join("library.backup-gpui-20240101-0000.sqlite.partial");
        std::fs::write(&stale, b"half a database").unwrap();
        assert_eq!(existing_backup(&db), None);
        let out = backup_once_with(&db, "20241203-1200").unwrap().unwrap();
        assert!(!stale.exists(), "the stale copy is removed");
        assert_eq!(backups_in(&db), vec![out]);
        assert!(
            !tmp.0
                .join("library.backup-gpui-20241203-1200.sqlite.partial")
                .exists()
        );
    }

    #[test]
    fn a_failed_backup_returns_an_error_and_leaves_nothing_behind() {
        let tmp = TempDir::new("failed");
        let db = tmp.0.join("library.sqlite");
        std::fs::write(&db, b"this is not a SQLite database").unwrap();
        let db = db.to_string_lossy().into_owned();
        let err = backup_once_with(&db, "20241203-1200").unwrap_err();
        assert!(
            err.to_string().contains("could not back up the library"),
            "unexpected error: {err}"
        );
        assert!(backups_in(&db).is_empty());
    }
}
