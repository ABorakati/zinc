//! Attachment and library file actions in the desktop app (ZotMoov's behaviour):
//! rename from parent metadata, rename to a typed name, move, copy, convert linked
//! files to stored files, attach the newest file, and the Files & Storage settings.

use gpui::{AppContext as _, TestAppContext};
use std::fs;
use std::path::{Path, PathBuf};
use zn_base::traits::SqlBackend as _;

use zn_base::traits::SqlValue;
use zn_ui_state::{AppState, AttachmentFilesJob, BaseDirMode, StoragePatch};
use zn_test_fixtures::TempLibraryFixture;

const PARENT: &str = "AAAAAAA1";

/// One journal article with an author, a year, and a title.
fn seed_parent(fixture: &TempLibraryFixture) {
    let db = fixture.open_db().expect("open fixture");
    let data = serde_json::json!({
        "key": PARENT,
        "itemType": "journalArticle",
        "title": "Deep learning for radiology",
        "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Smith"}],
        "date": "2020-05-01"
    });
    db.execute(
        "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
         VALUES(?, 'journalArticle', 'Deep learning for radiology', 'Smith', 2020, ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
        &[
            SqlValue::Text(PARENT.to_owned()),
            SqlValue::Text(data.to_string()),
        ],
    )
    .expect("insert parent item");
}

/// One attachment; `library_id` 2 makes it a standalone file of a group library (a child
/// item always takes its parent's library, so the group file has no parent here).
fn seed_attachment(
    fixture: &TempLibraryFixture,
    key: &str,
    link_mode: &str,
    path: &str,
    library_id: i64,
) {
    let db = fixture.open_db().expect("open fixture");
    let data = serde_json::json!({
        "key": key,
        "itemType": "attachment",
        "linkMode": link_mode,
        "title": Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    if library_id != 1 {
        db.execute(
            "INSERT OR IGNORE INTO libraries(id, type, group_id, name) VALUES(?, 'group', 99, 'Lab group')",
            &[SqlValue::Integer(library_id)],
        )
        .expect("insert group library");
    }
    let parent_key = if library_id == 1 {
        SqlValue::Text(PARENT.to_owned())
    } else {
        SqlValue::Null
    };
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
         VALUES(?, 'attachment', ?, 'file', ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z', ?)",
        &[
            SqlValue::Text(key.to_owned()),
            parent_key,
            SqlValue::Text(data.to_string()),
            SqlValue::Integer(library_id),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, ?, 'application/pdf', ?)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(link_mode.to_owned()),
            SqlValue::Text(path.to_owned()),
        ],
    )
    .expect("insert attachment row");
}

fn attachment_path(fixture: &TempLibraryFixture, key: &str) -> (String, String) {
    let db = fixture.open_db().expect("open fixture");
    let rows = db
        .query_rows(
            "SELECT link_mode, path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .expect("read attachment");
    let row = rows.first().expect("attachment row");
    (
        row.get_str("link_mode").unwrap_or("").to_owned(),
        row.get_str("path").unwrap_or("").to_owned(),
    )
}

fn library_file(fixture: &TempLibraryFixture, name: &str) -> String {
    let dir = fixture.dir.join("inbox");
    fs::create_dir_all(&dir).expect("inbox");
    let path = dir.join(name);
    fs::write(&path, b"%PDF-1.4 test").expect("write attachment file");
    path.to_string_lossy().into_owned()
}

/// A stored file where Zinc keeps them: `<library folder>/storage/<key>/<name>`.
fn stored_file(fixture: &TempLibraryFixture, key: &str, name: &str) -> String {
    let dir = fixture.db_path.parent().expect("library folder").join("storage").join(key);
    fs::create_dir_all(&dir).expect("storage folder");
    let path = dir.join(name);
    fs::write(&path, b"%PDF-1.4 test").expect("write attachment file");
    path.to_string_lossy().into_owned()
}

fn temp_path(fixture: &TempLibraryFixture, name: &str) -> PathBuf {
    fixture.dir.join(name)
}

#[test]
fn rename_move_copy_and_convert_change_files_and_the_database() {
    let fixture = TempLibraryFixture::empty("attachment-files").expect("fixture");
    seed_parent(&fixture);
    let original = stored_file(&fixture, "ATT00002", "orig.pdf");
    seed_attachment(&fixture, "ATT00002", "imported_file", &original, 1);
    let db_path = fixture.db_path_str().unwrap().to_owned();

    // Rename from parent metadata: creator, year, and title, same folder.
    let outcome = zn_ui_state::attachment_files_job(
        &db_path,
        AttachmentFilesJob::Rename {
            keys: vec![PARENT.to_owned()],
            new_name: None,
        },
    )
    .expect("rename plan");
    assert_eq!(outcome.done, 1, "{:?}", outcome.skipped);
    let renamed =
        Path::new(&original).with_file_name("Smith - 2020 - Deep learning for radiology.pdf");
    assert!(renamed.exists(), "the file was renamed from the item");
    assert!(!Path::new(&original).exists(), "the old name is gone");
    let (mode, path) = attachment_path(&fixture, "ATT00002");
    assert_eq!(mode, "imported_file", "a stored file stays stored");
    assert_eq!(
        path,
        renamed.to_string_lossy(),
        "the database follows the file"
    );

    // Copy to a folder keeps the original file and the attachment where they are.
    let share = temp_path(&fixture, "share");
    fs::create_dir_all(&share).expect("share folder");
    let outcome = zn_ui_state::attachment_files_job(
        &db_path,
        AttachmentFilesJob::Move {
            keys: vec![PARENT.to_owned()],
            copy: true,
            dir: Some(share.to_string_lossy().into_owned()),
            collection_key: None,
        },
    )
    .expect("copy to folder");
    assert_eq!(outcome.done, 1, "{:?}", outcome.skipped);
    assert!(renamed.exists(), "the original stays after a copy");
    assert!(
        share
            .join("Smith - 2020 - Deep learning for radiology.pdf")
            .exists(),
        "the copy really is in the folder"
    );
    let (_, path) = attachment_path(&fixture, "ATT00002");
    assert_eq!(
        path,
        renamed.to_string_lossy(),
        "a copy leaves the attachment alone"
    );

    // Move to a folder makes it a linked file there, and the original is gone.
    let outcome = zn_ui_state::attachment_files_job(
        &db_path,
        AttachmentFilesJob::Move {
            keys: vec![PARENT.to_owned()],
            copy: false,
            dir: Some(share.to_string_lossy().into_owned()),
            collection_key: None,
        },
    )
    .expect("move to folder");
    assert_eq!(outcome.done, 1, "{:?}", outcome.skipped);
    let (mode, path) = attachment_path(&fixture, "ATT00002");
    assert_eq!(
        mode, "linked_file",
        "a file moved to a custom folder is linked"
    );
    assert_eq!(
        path,
        share
            .join("Smith - 2020 - Deep learning for radiology.pdf")
            .to_string_lossy(),
        "the database points at the moved file"
    );
    assert!(!renamed.exists(), "the original was moved, not copied");

    // Convert linked to stored: back into the library's own storage folder.
    let outcome = zn_ui_state::attachment_files_job(
        &db_path,
        AttachmentFilesJob::ToStored {
            keys: vec![PARENT.to_owned()],
            collection_key: None,
        },
    )
    .expect("convert to stored");
    assert_eq!(outcome.done, 1, "{:?}", outcome.skipped);
    let (mode, path) = attachment_path(&fixture, "ATT00002");
    assert_eq!(
        mode, "imported_file",
        "the linked file became a stored file"
    );
    let stored = PathBuf::from(&path);
    assert!(stored.starts_with(temp_path(&fixture, "storage")), "{path}");
    assert!(
        stored.exists(),
        "the file is in the library's storage folder"
    );
    assert!(
        !share
            .join("Smith - 2020 - Deep learning for radiology.pdf")
            .exists(),
        "the linked original is gone"
    );
}

#[test]
fn skipped_files_are_reported_and_group_library_files_are_left_alone() {
    let fixture = TempLibraryFixture::empty("attachment-files-skip").expect("fixture");
    seed_parent(&fixture);
    let missing = fixture.dir.join("inbox/missing.pdf");
    seed_attachment(
        &fixture,
        "ATT00002",
        "imported_file",
        &missing.to_string_lossy(),
        1,
    );
    let db_path = fixture.db_path_str().unwrap().to_owned();

    let outcome = zn_ui_state::attachment_files_job(
        &db_path,
        AttachmentFilesJob::Rename {
            keys: vec![PARENT.to_owned()],
            new_name: Some("Anything".to_owned()),
        },
    )
    .expect("a missing file is not an error");
    assert_eq!(outcome.done, 0);
    assert!(
        outcome.skipped.iter().any(|r| r == "file is missing"),
        "{:?}",
        outcome.skipped
    );

    // A group library file keeps Zotero's path: the action is refused, not forced.
    assert!(!zn_ui_state::attachment_files_writable(2));
    assert!(zn_ui_state::attachment_files_writable(1));
    let group_file = library_file(&fixture, "group.pdf");
    seed_attachment(&fixture, "ATT00003", "linked_file", &group_file, 2);
    let outcome = zn_ui_state::attachment_files_job(
        &db_path,
        AttachmentFilesJob::Rename {
            keys: vec!["ATT00003".to_owned()],
            new_name: Some("Renamed".to_owned()),
        },
    )
    .expect("group library file is skipped");
    assert_eq!(outcome.done, 0);
    assert!(
        outcome.skipped.iter().any(|r| r.contains("library")),
        "{:?}",
        outcome.skipped
    );
    assert!(Path::new(&group_file).exists());
}

#[gpui::test]
fn files_settings_persist_across_reopen_and_attach_newest_takes_the_newest_file(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("attachment-files-settings").expect("fixture");
    seed_parent(&fixture);
    let downloads = temp_path(&fixture, "downloads");
    fs::create_dir_all(&downloads).expect("downloads folder");
    fs::write(downloads.join("older.pdf"), b"%PDF-1.4 old").expect("older file");
    fs::write(downloads.join("newer.pdf"), b"%PDF-1.4 new file").expect("newer file");
    // Written microseconds apart, the two can share a modified time on a coarse file-system
    // clock: date the older one a minute back so "newest" is unambiguous.
    fs::File::options()
        .write(true)
        .open(downloads.join("older.pdf"))
        .and_then(|f| {
            f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
        })
        .expect("date the older file");
    fs::write(downloads.join("newest.pdf.crdownload"), b"%PDF-1.4 part").expect("partial file");
    let linked = temp_path(&fixture, "Linked Library");
    fs::create_dir_all(&linked).expect("linked folder");
    let linked_text = linked.to_string_lossy().into_owned();
    let downloads_text = downloads.to_string_lossy().into_owned();

    // Save the linked folder, both patterns, and the two switches.
    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let db_path = fixture.db_path_str().unwrap().to_owned();
        let saved_linked = linked_text.clone();
        let app = AppState::open(Some(db_path.clone()), false).expect("open library");
        let state = cx.new(|_| app);
        state.update(cx, |app, cx| {
            app.save_attachment_storage(
                StoragePatch {
                    dir: Some(Some(linked_text.clone())),
                    subfolder: Some("{%c}".to_owned()),
                    file_pattern: Some("{%y} {%a}".to_owned()),
                    agent_folder: Some("AI/{%b}".to_owned()),
                    auto: Some(true),
                    rename: Some(true),
                    attach_dir: Some(Some(downloads_text.clone())),
                    ..Default::default()
                },
                cx,
            );
            app.save_attachment_base_dir(BaseDirMode::Custom, Some(linked_text.clone()), cx);
        });

        // Reopening the library shows the same settings.
        let view = {
            let app = AppState::open(Some(db_path.clone()), false).expect("reopen library");
            let view = app.attachment_storage();
            assert_eq!(view.file_pattern, "{%y} {%a}");
            assert_eq!(view.agent_folder, "AI/{%b}");
            assert_eq!(view.subfolder, "{%c}");
            assert_eq!(view.dir.as_deref(), Some(saved_linked.as_str()));
            assert!(view.auto && view.rename);
            let base = app.attachment_base_dir();
            assert_eq!(base.effective.as_deref(), Some(saved_linked.as_str()));
            assert_eq!(base.mode, BaseDirMode::Custom);
            view
        };
        assert!(view.attach_dir.is_some());

        // Attach newest: the partial download is ignored, the newest real file is added.
        let outcome = zn_ui_state::attachment_files_job(
            &db_path,
            AttachmentFilesJob::AttachNewest {
                parent_keys: vec![PARENT.to_owned()],
            },
        )
        .expect("attach newest file");
        assert_eq!(outcome.done, 1, "{:?}", outcome.failed);
        assert!(
            !downloads.join("newer.pdf").exists(),
            "the original was taken"
        );
        assert!(
            linked.join("2020 Smith.pdf").exists(),
            "the newest file was attached and named from the pattern"
        );
        let db = fixture.open_db().expect("open fixture");
        let rows = db
            .query_rows(
                "SELECT a.path FROM attachments a JOIN items i ON i.key = a.item_key WHERE i.parent_key = ?",
                &[SqlValue::Text(PARENT.to_owned())],
            )
            .expect("read attached file");
        assert_eq!(rows.len(), 1, "the newest file became an attachment");
    });
}

/// Linked files with a relative path are in the folder chosen in Files & Storage, from the start and as soon as the
/// setting changes. The list, "Open" and "Show File" agree about it.
#[gpui::test]
fn linked_files_open_from_the_chosen_base_folder(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("linked-base-dir").expect("fixture");
    seed_parent(&fixture);
    seed_attachment(&fixture, "ATT00001", "linked_file", "attachments:sub/paper.pdf", 1);
    let folder = |name: &str, with_file: bool| {
        let dir = temp_path(&fixture, name);
        fs::create_dir_all(dir.join("sub")).expect("base folder");
        if with_file {
            fs::write(dir.join("sub/paper.pdf"), b"%PDF-1.4 test").expect("linked file");
        }
        dir.to_string_lossy().into_owned()
    };
    let (first, second, empty) = (folder("Base one", true), folder("Base two", true), folder("Empty", false));
    // The folder that the app used before, whatever the setting said.
    fs::create_dir_all(fixture.dir.join("attachments/sub")).expect("old folder");
    fs::write(fixture.dir.join("attachments/sub/paper.pdf"), b"%PDF-1.4 old").expect("old file");

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let db_path = fixture.db_path_str().unwrap().to_owned();
        zn_db::files::storage::set_base_dir(Some(&db_path), None, BaseDirMode::Custom, Some(&first))
            .expect("choose the folder before the library opens");
        let app = AppState::open(Some(db_path), false).expect("open library");
        let state = cx.new(|_| app);

        let file_in = |app: &AppState, base: &str| {
            let path = app.resolve_attachment_path("ATT00001").expect("a path");
            assert!(Path::new(&path).starts_with(base), "{path} is not in {base}");
            Path::new(&path).is_file()
        };
        let found = |app: &AppState| {
            let detail = app.selected_detail.as_ref().expect("the paper is selected");
            detail.children.iter().any(|c| c.key == "ATT00001" && c.has_file)
        };

        state.update(cx, |app, cx| {
            app.primary_selected = Some(PARENT.to_owned());
            app.load_selected_detail_sync();
            assert!(file_in(app, &first));
            assert!(found(app));

            // The folder that stored files go to has its own place in Settings.
            let stored = app.stored_files_dir().expect("a library file");
            assert!(Path::new(&stored).ends_with("storage"), "{stored}");

            let before = app.attachment_files_revision;
            app.save_attachment_base_dir(BaseDirMode::Custom, Some(second.clone()), cx);
            assert!(file_in(app, &second));
            assert!(app.attachment_files_revision > before, "previews look for the file again");

            app.save_attachment_base_dir(BaseDirMode::Custom, Some(empty.clone()), cx);
            assert!(!file_in(app, &empty));
            assert!(!found(app), "a file that is not in the chosen folder counts as missing");

            app.save_attachment_base_dir(BaseDirMode::Custom, Some(first.clone()), cx);
            assert!(found(app));
            app.open_item_best(PARENT, cx);
            assert!(
                matches!(&app.active_tab, zn_ui_state::ActiveTab::Reader(key) if key == "ATT00001"),
                "Open shows the linked PDF, not {:?}",
                app.active_tab
            );

            app.save_attachment_base_dir(BaseDirMode::None, None, cx);
            assert!(!found(app), "without a base folder a relative path leads nowhere");
        });
    });
}
