//! Data-safety tests for the managed attachment folder, ported from `core/test/files`
//! (`files.test.ts` / `storage.test.ts`): which files are deleted together with their item, how
//! stored paths convert, and that a copy which does not match the original is never kept.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zn_base::error::CoreResult;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

use super::storage::{
    copy_verified_with, delete_managed_files_with, is_same_dir_entry, managed_linked_files,
    plan_relocate, resolve_stored_path, resolve_stored_path_with_base, run_move,
    stored_form_for_new_link, to_stored_path, to_stored_path_with_base, FilesConfig, MoveHooks,
    MoveItem, MovePlan, MoveTarget, NativeFs, RelocateOptions, StorageConfig, RELATIVE_PREFIX,
};
use super::zotmoov::{plan_rename_with, run_rename};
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

fn folder_names(dir: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn attachment_path(db: &dyn SqlBackend, key: &str) -> String {
    let rows = db
        .query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    rows[0].get_str("path").unwrap().to_owned()
}

/// A junction on Windows (needs no special rights), a symbolic link elsewhere.
fn link_folder(target: &str, link: &str) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let done = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", link, target])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }
}

#[test]
fn a_capitalization_only_rename_keeps_the_file_and_changes_its_name_on_disk() {
    let tmp = TempDir::new("zn-case-rename");
    let from = tmp.write("files/paper.pdf", b"only copy");
    let db = library();
    add_linked(&db, "ATTCASE2", &from);

    let (_, report) =
        run_rename(&db, None, None, &["ATTCASE2".to_owned()], Some("Paper")).unwrap();

    assert_eq!(report.moved, 1, "{:?}", report.failed);
    assert_eq!(folder_names(&tmp.join("files")), ["Paper.pdf"]);
    assert_eq!(std::fs::read(tmp.join("files/Paper.pdf")).unwrap(), b"only copy");
    assert!(attachment_path(&db, "ATTCASE2").ends_with("Paper.pdf"));
}

#[test]
fn refuse_existing_rejects_same_content_files_and_links_without_touching_them() {
    let make_plan = |key: &str, from: &str, to: &str| MovePlan {
        target: MoveTarget {
            dir: Path::new(to).parent().unwrap().to_string_lossy().into_owned(),
            subfolder: String::new(),
            linked: true,
        },
        items: vec![MoveItem {
            key: key.to_owned(),
            kind: "linked".to_owned(),
            from_mode: "linked_file".to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
            size: 9,
            becomes_linked: false,
            copy_only: false,
            to_own: false,
            title: None,
            tag: None,
        }],
        count: 1,
        total_bytes: 9,
        skipped: Vec::new(),
        online_only: 0,
        sample: Vec::new(),
    };
    let hooks = || MoveHooks {
        refuse_existing: true,
        ..Default::default()
    };

    // Identical-content file already at target (simulates the TOCTOU race).
    {
        let tmp = TempDir::new("zn-refuse-same-bytes");
        let from = tmp.write("old.pdf", b"same-data");
        let taken = tmp.write("Taken.pdf", b"same-data");
        let db = library();
        add_linked(&db, "ATTSAME1", &from);
        let report = run_move(&db, None, None, &make_plan("ATTSAME1", &from, &taken), hooks()).unwrap();
        assert_eq!(report.moved, 0);
        assert!(report.failed[0].error.starts_with("HTTP 409:"), "{:?}", report.failed);
        assert_eq!(std::fs::read(&from).unwrap(), b"same-data");
        assert_eq!(std::fs::read(&taken).unwrap(), b"same-data");
        assert_eq!(attachment_path(&db, "ATTSAME1"), from);
    }

    // Hardlink already at target pointing to source.
    {
        let tmp = TempDir::new("zn-refuse-hardlink");
        let from = tmp.write("old.pdf", b"same-data");
        let taken = tmp.join("Taken.pdf");
        std::fs::hard_link(&from, &taken).unwrap();
        assert!(!is_same_dir_entry(&from, &taken));
        let db = library();
        add_linked(&db, "ATTHARD1", &from);
        let report = run_move(&db, None, None, &make_plan("ATTHARD1", &from, &taken), hooks()).unwrap();
        assert_eq!(report.moved, 0);
        assert!(report.failed[0].error.starts_with("HTTP 409:"), "{:?}", report.failed);
        assert!(Path::new(&from).exists() && Path::new(&taken).exists());
        assert_eq!(attachment_path(&db, "ATTHARD1"), from);
    }

    #[cfg(unix)]
    {
        // Symlink target pointing to source.
        let tmp = TempDir::new("zn-refuse-symlink");
        let from = tmp.write("old.pdf", b"same-data");
        let taken = tmp.join("Taken.pdf");
        std::os::unix::fs::symlink(&from, &taken).unwrap();
        assert!(!is_same_dir_entry(&from, &taken));
        let db = library();
        add_linked(&db, "ATTSYM01", &from);
        let report = run_move(&db, None, None, &make_plan("ATTSYM01", &from, &taken), hooks()).unwrap();
        assert_eq!(report.moved, 0);
        assert!(report.failed[0].error.starts_with("HTTP 409:"), "{:?}", report.failed);
        assert!(std::fs::symlink_metadata(&taken).unwrap().file_type().is_symlink());
        assert!(!std::fs::symlink_metadata(&from).unwrap().file_type().is_symlink());
        assert_eq!(attachment_path(&db, "ATTSYM01"), from);

        // Two symlinks pointing to the same real file.
        let tmp2 = TempDir::new("zn-refuse-two-symlinks");
        let real = tmp2.write("real.pdf", b"same-data");
        let link_a = tmp2.join("a.pdf");
        let link_b = tmp2.join("b.pdf");
        std::os::unix::fs::symlink(&real, &link_a).unwrap();
        std::os::unix::fs::symlink(&real, &link_b).unwrap();
        assert!(!is_same_dir_entry(&link_a, &link_b));
        let db2 = library();
        add_linked(&db2, "ATTSYM02", &link_a);
        let report = run_move(&db2, None, None, &make_plan("ATTSYM02", &link_a, &link_b), hooks()).unwrap();
        assert_eq!(report.moved, 0);
        assert!(report.failed[0].error.starts_with("HTTP 409:"), "{:?}", report.failed);
        assert!(std::fs::symlink_metadata(&link_a).unwrap().file_type().is_symlink());
        assert!(std::fs::symlink_metadata(&link_b).unwrap().file_type().is_symlink());
        assert_eq!(attachment_path(&db2, "ATTSYM02"), link_a);
    }

    // Capitalization-only rename still works.
    {
        let tmp = TempDir::new("zn-refuse-case-only");
        let from = tmp.write("paper.pdf", b"only copy");
        let to = tmp.join("Paper.pdf");
        let db = library();
        add_linked(&db, "ATTCASE3", &from);
        let report = run_move(&db, None, None, &make_plan("ATTCASE3", &from, &to), hooks()).unwrap();
        assert_eq!(report.moved, 1, "{:?}", report.failed);
        assert_eq!(folder_names(&tmp.0.to_string_lossy()), ["Paper.pdf"]);
        assert_eq!(std::fs::read(&to).unwrap(), b"only copy");
        assert_eq!(attachment_path(&db, "ATTCASE3"), to);
    }
}

#[test]
fn moving_into_a_linked_folder_that_points_back_keeps_the_file() {
    let tmp = TempDir::new("zn-link-back");
    let from = tmp.write("real/paper.pdf", b"only copy");
    let alias = tmp.join("alias");
    link_folder(&tmp.join("real"), &alias);
    let db = library();
    add_linked(&db, "ATTLINK1", &from);
    let cfg = config(&alias, None, None);

    let plan = plan_relocate(
        &db,
        &cfg,
        None,
        None,
        &RelocateOptions::default(),
        &|p| Path::new(p).exists(),
        &|_| false,
        &|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
    )
    .unwrap();
    assert_eq!(plan.count, 0);
    assert_eq!(plan.skipped[0].reason, "already in the right folder");

    // A plan that names the same file by its other path must not delete it either.
    let to = Path::new(&alias).join("paper.pdf").to_string_lossy().into_owned();
    let plan = MovePlan {
        target: MoveTarget {
            dir: alias.clone(),
            subfolder: String::new(),
            linked: true,
        },
        items: vec![MoveItem {
            key: "ATTLINK1".to_owned(),
            kind: "linked".to_owned(),
            from_mode: "linked_file".to_owned(),
            from: from.clone(),
            to: to.clone(),
            size: 9,
            becomes_linked: false,
            copy_only: false,
            to_own: false,
            title: None,
            tag: None,
        }],
        count: 1,
        total_bytes: 9,
        skipped: Vec::new(),
        online_only: 0,
        sample: Vec::new(),
    };
    let report = run_move(&db, None, None, &plan, MoveHooks::default()).unwrap();

    assert_eq!(report.moved, 1, "{:?}", report.failed);
    assert_eq!(folder_names(&tmp.join("real")), ["paper.pdf"]);
    assert_eq!(std::fs::read(&from).unwrap(), b"only copy");
    assert_eq!(attachment_path(&db, "ATTLINK1"), to);
}

#[test]
fn attachments_reaching_one_file_through_a_linked_folder_are_not_moved_or_renamed() {
    let tmp = TempDir::new("zn-shared-link");
    let real = tmp.write("real/paper.pdf", b"only copy");
    link_folder(&tmp.join("real"), &tmp.join("alias"));
    let alias = tmp.join("alias/paper.pdf");
    let db = library();
    add_linked(&db, "ATTREAL1", &real);
    add_linked(&db, "ATTALIA1", &alias);
    let exists = |p: &str| Path::new(p).exists();
    let size = |p: &str| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);

    let rename = plan_rename_with(
        &db,
        &FilesConfig::default(),
        None,
        None,
        &["ATTREAL1".to_owned()],
        Some("Renamed"),
        &exists,
        &size,
    )
    .unwrap();
    let relocate = plan_relocate(
        &db,
        &config(&tmp.join("elsewhere"), None, None),
        None,
        None,
        &RelocateOptions {
            keys: Some(vec!["ATTREAL1".to_owned()]),
            ..Default::default()
        },
        &exists,
        &|_| false,
        &size,
    )
    .unwrap();

    for plan in [rename, relocate] {
        assert_eq!(plan.count, 0);
        assert_eq!(plan.skipped[0].reason, "the same file is used by another attachment");
    }
}

/// Restoring it from the Trash must find its file.
#[test]
fn a_file_that_an_attachment_in_the_trash_also_uses_is_not_moved_or_renamed() {
    let tmp = TempDir::new("zn-shared-trash");
    let file = tmp.write("paper.pdf", b"only copy");
    let db = library();
    add_linked(&db, "ATTLIVE1", &file);
    add_linked(&db, "ATTGONE1", &file);
    db.execute("UPDATE items SET deleted = 1 WHERE key = 'ATTGONE1'", &[]).unwrap();
    let exists = |p: &str| Path::new(p).exists();
    let size = |p: &str| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let rename = |key: &str| {
        let keys = [key.to_owned()];
        plan_rename_with(&db, &FilesConfig::default(), None, None, &keys, Some("Renamed"), &exists, &size)
    };
    let relocate = plan_relocate(
        &db,
        &config(&tmp.join("elsewhere"), None, None),
        None,
        None,
        &RelocateOptions::default(),
        &exists,
        &|_| false,
        &size,
    );

    for plan in [rename("ATTLIVE1").unwrap(), relocate.unwrap()] {
        assert_eq!(plan.count, 0);
        assert_eq!(plan.skipped.len(), 1, "the one in the Trash is not listed");
        assert_eq!(plan.skipped[0].reason, "the same file is used by another attachment");
    }

    db.execute("DELETE FROM items WHERE key = 'ATTGONE1'", &[]).unwrap();
    assert_eq!(rename("ATTLIVE1").unwrap().count, 1);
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

#[test]
fn a_verified_copy_streams_without_buffering_the_whole_file() {
    struct StreamingOnlyFs;
    impl FsBackend for StreamingOnlyFs {
        fn read_bytes(&self, _path: &str) -> CoreResult<Vec<u8>> {
            panic!("copy_verified_with must not read the whole file into memory");
        }
        fn write_bytes(&self, _path: &str, _data: &[u8]) -> CoreResult<()> {
            panic!("copy_verified_with must not write the whole file from memory");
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
        fn copy_file_verified(&self, from: &str, to: &str) -> Option<CoreResult<()>> {
            NativeFs.copy_file_verified(from, to)
        }
    }

    let tmp = TempDir::new("zn-streaming-copy");
    let data: Vec<u8> = (0u8..=255).cycle().take(200 * 1024).collect();
    let from = tmp.write("src/big.bin", &data);
    let dst = tmp.join("dst/big.bin");
    std::fs::create_dir_all(tmp.0.join("dst")).unwrap();
    copy_verified_with(&StreamingOnlyFs, &from, &dst).unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), data);
    assert!(!Path::new(&format!("{dst}.zn-part")).exists());
}
