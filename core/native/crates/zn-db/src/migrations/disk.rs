//! Whether the disk can hold what an upgrade writes.

use std::path::Path;

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};

/// Stops an upgrade before it writes anything when the disk of the library cannot hold it.
///
/// An upgrade writes a backup, at most as large as the library, and then a log of every page it
/// changes. A quarter more than the library covers both for a step that changes part of it (from
/// schema 8 to 9 a 540 MB library needed 1.01 times its size). A step that builds large new
/// indexes can need more (from schema 6: 1.52 times); it then fails and is rolled back.
pub(super) fn room_to_upgrade(db: &dyn SqlBackend, path: &str) -> CoreResult<()> {
    match missing_room(db, path)? {
        Some((need, free)) => Err(CoreError::Io(format!(
            "The library was not upgraded: the upgrade needs {need} MB free on the disk that holds the library, for a backup of it and for the upgrade itself, and {free} MB are free. The library has not been changed. Free some space and start Zinc again."
        ))),
        None => Ok(()),
    }
}

/// The megabytes needed for a copy of the library and a quarter more, and those that are free,
/// when that is too little.
pub(crate) fn missing_room(db: &dyn SqlBackend, path: &str) -> CoreResult<Option<(u64, u64)>> {
    let pragma = |name: &str| -> CoreResult<u64> {
        let rows = db.query_rows(&format!("PRAGMA {name}"), &[])?;
        let n = rows
            .first()
            .and_then(|r| r.at(0))
            .and_then(SqlValue::as_i64)
            .unwrap_or(0);
        Ok(u64::try_from(n).unwrap_or(0))
    };
    let size = pragma("page_count")?.saturating_mul(pragma("page_size")?);
    let need = size.saturating_add(size / 4);
    let folder = match Path::new(path).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    Ok(free_bytes(folder)
        .filter(|free| *free < need)
        .map(|free| (need.div_ceil(1_000_000), free / 1_000_000)))
}

/// Lets a test say how much room there is, on its own thread.
#[cfg(test)]
pub(crate) mod pretend {
    use std::cell::Cell;

    thread_local! {
        pub static FREE_BYTES: Cell<Option<u64>> = const { Cell::new(None) };
    }
}

/// Bytes this user can still write on the volume of `dir`; `None` when the system does not say.
fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = pretend::FREE_BYTES.get() {
        return Some(free);
    }
    volume_free_bytes(dir)
}

#[cfg(windows)]
fn volume_free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call, `available` is a valid `u64`, and
    // the two other outputs may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(available)
}

#[cfg(unix)]
fn volume_free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `dir` is NUL-terminated and `stat` has room for the whole structure.
    if unsafe { libc::statvfs(dir.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` returned 0, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(
        clippy::unnecessary_cast,
        reason = "the field types differ between Unix systems"
    )]
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(test)]
mod tests {
    use super::super::{MigrateOptions, migrate, run_migration};
    use super::pretend::FREE_BYTES;
    use crate::db::rusqlite_backend::RusqliteBackend;
    use zn_base::traits::SqlBackend;

    #[test]
    fn too_little_disk_stops_an_upgrade_before_it_writes_and_says_how_much_is_needed() {
        let dir = std::env::temp_dir().join(format!("zn-upgrade-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("library.sqlite");
        let path = file.to_str().unwrap();
        let db = RusqliteBackend::open_file(path).unwrap();
        for id in 1..=8 {
            run_migration(id, &db).unwrap();
        }
        db.execute_batch("INSERT INTO meta(name, value) VALUES('schema_version', '8')")
            .unwrap();
        drop(db);
        let before = std::fs::read(&file).unwrap();

        FREE_BYTES.set(Some(0));
        let db = RusqliteBackend::open_file(path).unwrap();
        let err = migrate(&db, path, MigrateOptions::default())
            .unwrap_err()
            .to_string();
        let needed = format!("needs {} MB", (before.len() * 5 / 4).div_ceil(1_000_000));
        assert!(err.contains(&needed), "{err}");
        assert!(err.contains("has not been changed"), "{err}");
        drop(db);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "nothing else was written"
        );

        FREE_BYTES.set(None);
        let db = RusqliteBackend::open_file(path).unwrap();
        let done = migrate(&db, path, MigrateOptions::default()).unwrap();
        assert!(done.backup.is_some());
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
