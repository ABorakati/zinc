//! A file that says "Zinc's program files are being replaced".
//!
//! On Windows the updater stops every program in Zinc's folder and then renames the folder, which
//! fails while one runs from it. A word processor or browser asking for the citation engine at
//! that moment would start one there. So the app leaves this file before it starts the updater;
//! the engine does not run, and the Word add-in (`word/addin/ZincProcess.cs`) starts nothing,
//! while it is there. The updated app removes it. So does the old one if the update fails, since
//! the updater starts it again.

use std::path::{Path, PathBuf};
use std::time::Duration;

use zn_base::util::library_location::settings_dir;
use zn_base::util::platform_dirs::DirInput;

/// The Word add-in has the same name and limit.
const FILE: &str = "updating";
/// An update that ended without starting Zinc must not stop citing for good.
const LIMIT: Duration = Duration::from_secs(5 * 60);

fn dir() -> PathBuf {
    PathBuf::from(settings_dir(&DirInput::default()))
}

/// Starts the updater with `start`, marked as running from before it begins. Not marked where a
/// running program does not get in the updater's way.
pub fn while_updating<T, E>(start: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    if cfg!(windows) {
        while_updating_in(&dir(), start)
    } else {
        start()
    }
}

fn while_updating_in<T, E>(dir: &Path, start: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    if let Err(err) = std::fs::write(dir.join(FILE), "") {
        log::warn!("zn-services: could not mark the update as running: {err}");
    }
    let started = start();
    if started.is_err() {
        clear_in(dir);
    }
    started
}

/// Whether an update is replacing Zinc's files now.
pub fn is_updating() -> bool {
    is_updating_in(&dir())
}

fn is_updating_in(dir: &Path) -> bool {
    let Ok(marked) = std::fs::metadata(dir.join(FILE)).and_then(|file| file.modified()) else {
        return false;
    };
    // A clock that was set back makes the file look newer than now.
    let age = marked.elapsed().unwrap_or_else(|err| err.duration());
    age < LIMIT
}

/// The update is over.
pub fn clear() {
    clear_in(&dir());
}

fn clear_in(dir: &Path) {
    if let Err(err) = std::fs::remove_file(dir.join(FILE))
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("zn-services: could not remove the update marker: {err}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn an_update_is_marked_until_it_is_over_fails_to_start_or_takes_too_long() {
        let dir = std::env::temp_dir().join(format!("zn-update-marker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        assert!(!is_updating_in(&dir));

        while_updating_in(&dir, || {
            assert!(is_updating_in(&dir), "marked before the updater starts");
            Ok::<_, ()>(())
        })
        .expect("started");
        assert!(is_updating_in(&dir), "the updater still runs");
        clear_in(&dir);
        assert!(!is_updating_in(&dir));

        while_updating_in(&dir, || Err::<(), _>("no updater")).expect_err("not started");
        assert!(!is_updating_in(&dir), "Zinc keeps running, and so may its engine");

        while_updating_in(&dir, || Ok::<_, ()>(())).expect("started");
        let set_age = |age: Duration| {
            std::fs::File::options()
                .write(true)
                .open(dir.join(FILE))
                .and_then(|file| file.set_modified(SystemTime::now() - age))
                .expect("set time");
        };
        set_age(LIMIT - Duration::from_secs(30));
        assert!(is_updating_in(&dir));
        set_age(LIMIT + Duration::from_secs(30));
        assert!(!is_updating_in(&dir), "an update that broke off is forgotten");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
