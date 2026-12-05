//! Data-safety tests for the managed attachment folder, ported from `core/test/files`
//! (`files.test.ts` / `storage.test.ts`): which files are deleted together with their item, how
//! stored paths convert, and that a copy which does not match the original is never kept.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zn_base::error::CoreResult;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

use super::storage::{
    copy_verified_with, delete_managed_files_with, managed_linked_files, resolve_stored_path,
    resolve_stored_path_with_base, stored_form_for_new_link, to_stored_path,
    to_stored_path_with_base, FilesConfig, NativeFs, StorageConfig, RELATIVE_PREFIX,
};
use crate::db::rusqlite_backend::RusqliteBackend;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn join(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().into_owned()
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> String {
        let file = self.0.join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        file.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn library() -> RusqliteBackend {
    RusqliteBackend::open_library(":memory:").unwrap()
}

fn add_linked(db: &dyn SqlBackend, key: &str, path: &str) {
    db.execute(
        "INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES(?, 'attachment', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(
                serde_json::json!({ "key": key, "itemType": "attachment", "linkMode": "linked_file" })
                    .to_string(),
            ),
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
        &[SqlValue::Text(key.to_owned()), SqlValue::Text(path.to_owned())],
    )
    .unwrap();
}

fn config(dir: &str, delete_files: Option<bool>, prune: Option<bool>) -> FilesConfig {
    FilesConfig {
        storage: Some(StorageConfig {
            dir: Some(dir.to_owned()),
            delete_files,
            prune_empty_dirs: prune,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn delete(db: &dyn SqlBackend, cfg: &FilesConfig, files: &[String]) -> (usize, usize) {
    let r = delete_managed_files_with(
        db,
        cfg,
        None,
        files,
        &NativeFs,
        &|p| Path::new(p).is_file(),
        &|d| std::fs::remove_dir(d).map_err(|e| zn_base::error::CoreError::Io(e.to_string())),
    )
    .unwrap();
    (r.removed, r.kept)
}

// ---------------------------------------------------------------------------------------------
// Deleting linked files together with their item
// ---------------------------------------------------------------------------------------------

#[test]
fn linked_files_are_only_listed_for_deletion_when_the_setting_is_on_and_they_are_inside_the_folder()
{
    let tmp = TempDir::new("zn-managed-list");
    let storage = tmp.join("Managed");
    let inside = tmp.write("Managed/Smith/2020/paper.pdf", b"inside");
    let outside = tmp.write("Elsewhere/other.pdf", b"outside");
    let db = library();
    add_linked(&db, "ATTIN001", &inside);
    add_linked(&db, "ATTOUT01", &outside);
    let keys = vec!["ATTIN001".to_owned(), "ATTOUT01".to_owned()];

    // Off by default.
    let off = config(&storage, None, None);
    assert_eq!(managed_linked_files(&db, &off, None, &keys).unwrap(), None);
    let explicit_off = config(&storage, Some(false), None);
    assert_eq!(
        managed_linked_files(&db, &explicit_off, None, &keys).unwrap(),
        None
    );
    // No folder configured: nothing is managed.
    let no_dir = FilesConfig {
        storage: Some(StorageConfig {
            delete_files: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        managed_linked_files(&db, &no_dir, None, &keys).unwrap(),
        None
    );

    // On: only the file inside the managed folder is listed.
    let on = config(&storage, Some(true), None);
    let listed = managed_linked_files(&db, &on, None, &keys)
        .unwrap()
        .unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(
        listed[0]
            .replace('\\', "/")
            .ends_with("Managed/Smith/2020/paper.pdf"),
        "{listed:?}"
    );
    assert_eq!(managed_linked_files(&db, &on, None, &[]).unwrap(), None);
}

#[test]
fn deleting_removes_the_file_and_the_folders_it_empties_and_keeps_everything_else() {
    let tmp = TempDir::new("zn-managed-delete");
    let storage = tmp.join("Managed");
    let gone = tmp.write("Managed/Smith/2020/paper.pdf", b"delete me");
    let sibling = tmp.write("Managed/Smith/other.pdf", b"keep me");
    let db = library();
    let cfg = config(&storage, Some(true), None);

    assert_eq!(delete(&db, &cfg, std::slice::from_ref(&gone)), (1, 0));
    assert!(!Path::new(&gone).exists());
    assert!(
        !Path::new(&tmp.join("Managed/Smith/2020")).exists(),
        "the folder the file emptied was kept"
    );
    assert!(
        Path::new(&sibling).exists(),
        "another file in the parent folder was removed"
    );
    assert!(
        Path::new(&storage).exists(),
        "the managed folder itself was removed"
    );

    // Deleting the last file prunes up to, but never including, the managed folder.
    assert_eq!(delete(&db, &cfg, std::slice::from_ref(&sibling)), (1, 0));
    assert!(!Path::new(&tmp.join("Managed/Smith")).exists());
    assert!(
        Path::new(&storage).exists(),
        "the managed folder itself was removed"
    );
}

#[test]
fn a_file_another_attachment_still_points_at_is_kept() {
    let tmp = TempDir::new("zn-managed-shared");
    let storage = tmp.join("Managed");
    let shared = tmp.write("Managed/Shared/two.pdf", b"shared");
    let db = library();
    add_linked(&db, "ATTSHR01", &shared);
    let cfg = config(&storage, Some(true), None);

    assert_eq!(delete(&db, &cfg, std::slice::from_ref(&shared)), (0, 1));
    assert!(
        Path::new(&shared).exists(),
        "a file that is still in use was deleted"
    );
}

#[test]
fn without_a_managed_folder_nothing_is_deleted() {
    let tmp = TempDir::new("zn-managed-none");
    let file = tmp.write("Anywhere/x.pdf", b"x");
    let db = library();
    let cfg = FilesConfig::default();
    assert_eq!(delete(&db, &cfg, std::slice::from_ref(&file)), (0, 1));
    assert!(Path::new(&file).exists());
}

#[test]
fn empty_folders_are_kept_when_pruning_is_off_and_a_file_that_is_gone_counts_as_kept() {
    let tmp = TempDir::new("zn-managed-noprune");
    let storage = tmp.join("Managed");
    let file = tmp.write("Managed/A/b/one.pdf", b"x");
    let db = library();
    let cfg = config(&storage, Some(true), Some(false));
    let missing = tmp.join("Managed/A/b/missing.pdf");
    assert_eq!(delete(&db, &cfg, &[file.clone(), missing]), (1, 1));
    assert!(!Path::new(&file).exists());
    assert!(
        Path::new(&tmp.join("Managed/A/b")).exists(),
        "an empty folder was pruned although pruning is off"
    );
}

// ---------------------------------------------------------------------------------------------
// Stored path forms (Zotero's `attachments:` paths)
// ---------------------------------------------------------------------------------------------

#[test]
fn stored_paths_resolve_against_the_base_folder_and_never_leave_it() {
    let base = "/data/Papers";
    // Absolute paths pass through; an empty value is no path.
    assert_eq!(
        resolve_stored_path_with_base(Some("/other/x.pdf"), Some(base)).as_deref(),
        Some("/other/x.pdf")
    );
    assert_eq!(resolve_stored_path_with_base(Some(""), Some(base)), None);
    assert_eq!(resolve_stored_path_with_base(None, Some(base)), None);
    // A relative path needs a base folder.
    assert_eq!(
        resolve_stored_path_with_base(Some("attachments:a/b.pdf"), None),
        None
    );
    assert_eq!(
        resolve_stored_path_with_base(Some("attachments:a/b.pdf"), Some("")),
        None
    );
    let ok = resolve_stored_path_with_base(Some("attachments:a/b.pdf"), Some(base)).unwrap();
    assert!(ok.replace('\\', "/").ends_with("Papers/a/b.pdf"), "{ok}");
    // Climbing out of the base folder is refused.
    for bad in [
        "attachments:../x.pdf",
        "attachments:a/../../x.pdf",
        "attachments:..\\x.pdf",
    ] {
        assert_eq!(
            resolve_stored_path_with_base(Some(bad), Some(base)),
            None,
            "{bad}"
        );
    }
}

#[test]
fn absolute_paths_become_relative_only_inside_the_base_folder() {
    let tmp = TempDir::new("zn-stored-form");
    let base = tmp.join("Papers");
    let inside = tmp.join("Papers/sub/a.pdf");
    let outside = tmp.join("Elsewhere/a.pdf");

    let rel = to_stored_path_with_base(&inside, Some(&base));
    assert_eq!(rel, format!("{RELATIVE_PREFIX}sub/a.pdf"));
    assert_eq!(to_stored_path_with_base(&outside, Some(&base)), outside);
    // No base folder: the path stays as it is. Already relative: unchanged.
    assert_eq!(to_stored_path_with_base(&inside, None), inside);
    assert_eq!(to_stored_path_with_base(&inside, Some("")), inside);
    assert_eq!(
        to_stored_path_with_base("attachments:sub/a.pdf", Some(&base)),
        "attachments:sub/a.pdf"
    );
    // The relative form resolves back to the file it came from.
    let back = resolve_stored_path_with_base(Some(&rel), Some(&base)).unwrap();
    assert_eq!(back.replace('\\', "/"), inside.replace('\\', "/"));
}

#[test]
fn the_base_folder_setting_decides_how_paths_are_stored_and_read() {
    let tmp = TempDir::new("zn-base-modes");
    let zotero_base = tmp.join("ZoteroBase");
    let custom = tmp.join("CustomBase");
    let file_in_zotero = tmp.join("ZoteroBase/p/a.pdf");
    let file_in_custom = tmp.join("CustomBase/p/a.pdf");

    // Follows Zotero's setting by default.
    let follow = FilesConfig::default();
    assert_eq!(
        to_stored_path(&follow, Some(&zotero_base), &file_in_zotero),
        format!("{RELATIVE_PREFIX}p/a.pdf")
    );
    assert!(
        resolve_stored_path(&follow, Some(&zotero_base), Some("attachments:p/a.pdf")).is_some()
    );
    // Following Zotero with no Zotero base: a relative path cannot be resolved.
    assert_eq!(
        resolve_stored_path(&follow, None, Some("attachments:p/a.pdf")),
        None
    );

    // A custom folder wins over Zotero's.
    let custom_cfg = FilesConfig {
        base_dir: Some(Some(custom.clone())),
        ..Default::default()
    };
    assert_eq!(
        to_stored_path(&custom_cfg, Some(&zotero_base), &file_in_custom),
        format!("{RELATIVE_PREFIX}p/a.pdf")
    );
    assert_eq!(
        to_stored_path(&custom_cfg, Some(&zotero_base), &file_in_zotero),
        file_in_zotero,
        "a path outside the custom folder must stay absolute"
    );

    // "No base folder": paths stay absolute and relative ones cannot be read.
    let none_cfg = FilesConfig {
        base_dir: Some(None),
        ..Default::default()
    };
    assert_eq!(
        to_stored_path(&none_cfg, Some(&zotero_base), &file_in_zotero),
        file_in_zotero
    );
    assert_eq!(
        resolve_stored_path(&none_cfg, Some(&zotero_base), Some("attachments:p/a.pdf")),
        None
    );
}

#[test]
fn a_new_linked_file_is_stored_relative_only_when_the_setting_asks_for_it() {
    let tmp = TempDir::new("zn-new-link");
    let base = tmp.join("Papers");
    let file = tmp.join("Papers/a.pdf");
    let absolute = FilesConfig {
        base_dir: Some(Some(base.clone())),
        store_relative: None,
        ..Default::default()
    };
    assert_eq!(stored_form_for_new_link(&absolute, None, &file), file);
    let relative = FilesConfig {
        base_dir: Some(Some(base)),
        store_relative: Some(true),
        ..Default::default()
    };
    assert_eq!(
        stored_form_for_new_link(&relative, None, &file),
        format!("{RELATIVE_PREFIX}a.pdf")
    );
}

// ---------------------------------------------------------------------------------------------
// Verified copies
// ---------------------------------------------------------------------------------------------

/// A file system that damages one byte of everything written (a failing disk).
struct DamagingFs;

impl FsBackend for DamagingFs {
    fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
        NativeFs.read_bytes(path)
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
        let mut damaged = data.to_vec();
        if let Some(b) = damaged.first_mut() {
            *b ^= 0xff;
        }
        NativeFs.write_bytes(path, &damaged)
    }

    fn exists(&self, path: &str) -> bool {
        NativeFs.exists(path)
    }

    fn remove_file(&self, path: &str) -> CoreResult<()> {
        NativeFs.remove_file(path)
    }

    fn create_dir_all(&self, path: &str) -> CoreResult<()> {
        NativeFs.create_dir_all(path)
    }

    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
        NativeFs.read_dir(path)
    }

    fn file_size(&self, path: &str) -> CoreResult<u64> {
        NativeFs.file_size(path)
    }
}

#[test]
fn a_verified_copy_keeps_the_bytes_and_a_copy_that_does_not_match_is_removed() {
    let tmp = TempDir::new("zn-verified-copy");
    let from = tmp.write("src/a.pdf", b"%PDF-1.4 original bytes");
    let good = tmp.join("dst/good.pdf");
    std::fs::create_dir_all(tmp.0.join("dst")).unwrap();
    copy_verified_with(&NativeFs, &from, &good).unwrap();
    assert_eq!(std::fs::read(&good).unwrap(), b"%PDF-1.4 original bytes");

    let bad = tmp.join("dst/bad.pdf");
    let err = copy_verified_with(&DamagingFs, &from, &bad).unwrap_err();
    assert!(err.to_string().contains("did not match"), "{err}");
    assert!(!Path::new(&bad).exists(), "a damaged copy was kept");
    assert_eq!(
        std::fs::read(&from).unwrap(),
        b"%PDF-1.4 original bytes",
        "the original changed"
    );
}
