//! `is_inside` (sync/build and websync/push; they gate file deletion and moves): a file counts as
//! inside a folder when it really is, and only then. Port of `core/test/maintenance/is-inside.test.ts`.
//! Temp folders only; every path is under one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zn_sync::sync::build::is_inside as build_inside;
use zn_sync::websync::push::is_inside as push_inside;

static SEQ: AtomicU64 = AtomicU64::new(1);

/// A throwaway folder laid out like the TS test: `storage/` with awkward names, a sibling `storage2/`
/// that shares the prefix, and a file next to both.
struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("zn-inside-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let storage = root.join("storage");
        std::fs::create_dir_all(storage.join("KEY00001")).unwrap();
        std::fs::create_dir_all(root.join("storage2")).unwrap();
        // Windows drops trailing dots from a name, so `a..` can only exist elsewhere. There the
        // `a..` assertion still runs, on a path that does not exist (the missing-file route).
        #[cfg(not(windows))]
        {
            std::fs::create_dir_all(storage.join("a..")).unwrap();
            std::fs::write(storage.join("a..").join("x.pdf"), "x").unwrap();
        }
        std::fs::write(storage.join("KEY00001").join("..notes.pdf"), "x").unwrap();
        std::fs::write(storage.join("..top.pdf"), "x").unwrap();
        std::fs::write(root.join("outside.pdf"), "x").unwrap();
        std::fs::write(root.join("storage2").join("y.pdf"), "x").unwrap();
        Self(root)
    }

    fn storage(&self) -> PathBuf {
        self.0.join("storage")
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // A junction is removed as a link, never followed, so the storage folder is deleted once.
        let _ = std::fs::remove_dir(self.0.join("linked-storage"));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A folder link to `target`: a symlink on Unix, a junction on Windows (needs no rights).
/// `false` when the system refuses, so the caller skips.
fn make_dir_link(link: &Path, target: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &s(link), &s(target)])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
            && link.exists()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (link, target);
        false
    }
}

const IMPLS: [(&str, fn(&str, &str) -> bool); 2] =
    [("sync/build", build_inside), ("websync/push", push_inside)];

#[test]
fn files_really_inside_count_including_names_that_start_or_end_with_two_dots() {
    let r = Root::new();
    let storage = s(&r.storage());
    for (name, inside) in IMPLS {
        let st = r.storage();
        assert!(
            inside(&s(&st.join("KEY00001").join("paper.pdf")), &storage),
            "{name}"
        );
        assert!(
            inside(&s(&st.join("KEY00001").join("..notes.pdf")), &storage),
            "{name}"
        );
        assert!(inside(&s(&st.join("..top.pdf")), &storage), "{name}");
        assert!(
            inside(&s(&st.join("a..").join("x.pdf")), &storage),
            "{name}"
        );
    }
}

#[test]
fn files_outside_never_count() {
    let r = Root::new();
    let storage = s(&r.storage());
    for (name, inside) in IMPLS {
        let st = r.storage();
        assert!(!inside(&s(&r.0.join("outside.pdf")), &storage), "{name}");
        assert!(
            !inside(&s(&st.join("..").join("outside.pdf")), &storage),
            "{name}"
        );
        // a sibling that shares the prefix
        assert!(
            !inside(&s(&r.0.join("storage2").join("y.pdf")), &storage),
            "{name}"
        );
        assert!(
            !inside(
                &s(&st
                    .join("KEY00001")
                    .join("..")
                    .join("..")
                    .join("..")
                    .join("outside.pdf")),
                &storage
            ),
            "{name}: climbing out of the folder"
        );
        assert!(!inside(&s(&r.0), &storage), "{name}: the parent");
        assert!(!inside(&storage, &storage), "{name}: the folder itself");
    }
}

#[test]
fn a_missing_file_under_a_link_to_the_folder_is_inside() {
    let r = Root::new();
    let linked = r.0.join("linked-storage");
    if !make_dir_link(&linked, &r.storage()) {
        eprintln!("skipped: this system refused to create a folder link");
        return;
    }
    let storage = s(&r.storage());
    for (name, inside) in IMPLS {
        assert!(
            inside(
                &s(&linked.join("KEY00001").join("not-there-yet.pdf")),
                &storage
            ),
            "{name}"
        );
        assert!(
            inside(
                &s(&linked.join("NEWKEY99").join("deeper").join("missing.pdf")),
                &storage
            ),
            "{name}: several missing levels"
        );
    }
}

#[test]
fn an_existing_file_under_the_link_is_inside_and_the_links_sibling_is_not() {
    let r = Root::new();
    let linked = r.0.join("linked-storage");
    if !make_dir_link(&linked, &r.storage()) {
        eprintln!("skipped: this system refused to create a folder link");
        return;
    }
    let storage = s(&r.storage());
    for (name, inside) in IMPLS {
        assert!(
            inside(&s(&linked.join("KEY00001").join("..notes.pdf")), &storage),
            "{name}"
        );
        assert!(
            !inside(&s(&r.0.join("storage2").join("missing.pdf")), &storage),
            "{name}"
        );
    }
}
