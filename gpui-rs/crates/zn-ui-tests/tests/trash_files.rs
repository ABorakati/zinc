//! Permanent deletion: Empty Trash and Delete Permanently remove the files the erased items
//! own, and nothing else. Taking items out of a collection keeps them in the library.


use std::fs;

use serde_json::json;
use zn_base::error::CoreError;
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_db::db::collections::{
    CreateCollectionOptions, add_items_to_collection, create_collection,
    remove_items_from_collection,
};
use zn_db::files::storage::{StoragePatch, set_storage};
use zn_ui_state::{TrashConfirm, erase_items_with_storage, trash_counts_now};
use zn_ui_tests::{TempLibraryFixture, ZnTestHarness, run_headless_gpui_with_fixture};

const PARENT: &str = "TRASHP01";

fn seed_parent(fixture: &TempLibraryFixture, key: &str, library_id: i64, deleted: i64) {
    let db = fixture.open_db().expect("open fixture");
    let data = json!({
        "key": key,
        "itemType": "journalArticle",
        "title": "A paper that will be deleted",
        "creators": [{"creatorType": "author", "lastName": "Smith"}],
        "date": "2020-05-01"
    });
    db.execute(
        "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified, library_id, deleted)
         VALUES(?, 'journalArticle', 'A paper that will be deleted', 'Smith', 2020, ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z', ?, ?)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(data.to_string()),
            SqlValue::Integer(library_id),
            SqlValue::Integer(deleted),
        ],
    )
    .expect("insert parent item");
}

fn seed_attachment(
    fixture: &TempLibraryFixture,
    key: &str,
    parent_key: &str,
    link_mode: &str,
    path: &str,
    library_id: i64,
) {
    let db = fixture.open_db().expect("open fixture");
    let data = json!({
        "key": key,
        "itemType": "attachment",
        "linkMode": link_mode,
        "title": "file.pdf"
    });
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id, deleted)
         VALUES(?, 'attachment', ?, 'file', ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z', ?, 1)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(parent_key.to_owned()),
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

/// A file inside the library's own `storage/<key>/` folder, as an import leaves it.
fn stored_file(fixture: &TempLibraryFixture, key: &str, name: &str) -> (String, String) {
    let dir = fixture.dir.join("storage").join(key);
    fs::create_dir_all(&dir).expect("storage folder");
    let path = dir.join(name);
    fs::write(&path, b"%PDF-1.4 test").expect("write stored file");
    (
        path.to_string_lossy().into_owned(),
        dir.to_string_lossy().into_owned(),
    )
}

fn outside_file(fixture: &TempLibraryFixture, name: &str) -> String {
    let dir = fixture.dir.join("My Papers");
    fs::create_dir_all(&dir).expect("linked folder");
    let path = dir.join(name);
    fs::write(&path, b"%PDF-1.4 test").expect("write linked file");
    path.to_string_lossy().into_owned()
}

fn http_status<T>(res: zn_base::error::CoreResult<T>) -> Option<u16> {
    match res {
        Err(CoreError::Http { status, .. }) => Some(status),
        _ => None,
    }
}

#[test]
fn erasing_an_item_removes_its_stored_file_and_the_empty_folder() {
    let fixture = TempLibraryFixture::empty("trash-stored").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 1);
    let (file, folder) = stored_file(&fixture, "ATT00001", "paper.pdf");
    seed_attachment(&fixture, "ATT00001", PARENT, "imported_file", &file, 1);
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let db = fixture.open_db().expect("open fixture");

    let report = erase_items_with_storage(&db, &[PARENT.to_owned()], &db_path).expect("erase");
    assert_eq!(report.erased, 2, "the parent and its attachment go");
    assert_eq!(report.top_level, 1);
    assert_eq!(report.files_removed, 1);
    assert!(report.missing.is_empty());
    assert!(
        !std::path::Path::new(&file).exists(),
        "the stored file goes"
    );
    assert!(
        !std::path::Path::new(&folder).exists(),
        "the now empty storage folder goes too"
    );
    let left = db
        .query_rows(
            "SELECT key FROM items WHERE key = ?",
            &[SqlValue::Text(PARENT.into())],
        )
        .expect("count items");
    assert!(left.is_empty(), "the row is gone");
}

#[test]
fn erasing_an_item_leaves_a_linked_file_outside_the_storage_folder() {
    let fixture = TempLibraryFixture::empty("trash-linked-outside").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 1);
    let linked = outside_file(&fixture, "own-paper.pdf");
    seed_attachment(&fixture, "ATT00002", PARENT, "linked_file", &linked, 1);
    let db_path = fixture.db_path_str().unwrap().to_owned();
    // The user asked for linked files in the storage folder to go with their items; this one is
    // outside that folder, so it stays.
    set_storage(
        Some(&db_path),
        &StoragePatch {
            dir: Some(Some(
                fixture.dir.join("storage").to_string_lossy().into_owned(),
            )),
            delete_files: Some(true),
            ..Default::default()
        },
    )
    .expect("save storage settings");
    let db = fixture.open_db().expect("open fixture");

    let report = erase_items_with_storage(&db, &[PARENT.to_owned()], &db_path).expect("erase");
    assert_eq!(report.erased, 2);
    assert_eq!(report.files_removed, 0);
    assert_eq!(report.files_kept, 1, "the linked file is counted as kept");
    assert!(
        std::path::Path::new(&linked).exists(),
        "a linked file outside the storage folder stays on disk"
    );
}

#[test]
fn erasing_an_item_removes_a_linked_file_inside_the_storage_folder_when_the_setting_is_on() {
    let fixture = TempLibraryFixture::empty("trash-linked-inside").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 1);
    // A linked file that lives in the storage folder anyway, as ZotMoov's move makes it.
    let dir = fixture.dir.join("storage").join("ATT00003");
    fs::create_dir_all(&dir).expect("storage folder");
    let file = dir.join("moved.pdf");
    fs::write(&file, b"%PDF-1.4 test").expect("write linked file");
    let file = file.to_string_lossy().into_owned();
    seed_attachment(&fixture, "ATT00003", PARENT, "linked_file", &file, 1);
    let db_path = fixture.db_path_str().unwrap().to_owned();
    set_storage(
        Some(&db_path),
        &StoragePatch {
            dir: Some(Some(
                fixture.dir.join("storage").to_string_lossy().into_owned(),
            )),
            delete_files: Some(true),
            ..Default::default()
        },
    )
    .expect("save storage settings");
    let db = fixture.open_db().expect("open fixture");

    let report = erase_items_with_storage(&db, &[PARENT.to_owned()], &db_path).expect("erase");
    assert_eq!(report.erased, 2);
    assert_eq!(report.linked_files_removed, Some(1));
    assert!(
        !std::path::Path::new(&file).exists(),
        "the linked file goes"
    );
}

#[test]
fn erasing_a_parent_removes_the_files_of_its_child_attachments() {
    let fixture = TempLibraryFixture::empty("trash-children").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 1);
    let mut files = Vec::new();
    for (i, key) in ["ATT10001", "ATT10002"].into_iter().enumerate() {
        let (file, _) = stored_file(&fixture, key, &format!("child-{i}.pdf"));
        seed_attachment(&fixture, key, PARENT, "imported_file", &file, 1);
        files.push(file);
    }
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let db = fixture.open_db().expect("open fixture");

    // Only the parent is picked; its children go with it.
    let report = erase_items_with_storage(&db, &[PARENT.to_owned()], &db_path).expect("erase");
    assert_eq!(report.erased, 3);
    assert_eq!(report.top_level, 1);
    assert_eq!(report.files_removed, 2);
    for file in &files {
        assert!(!std::path::Path::new(file).exists(), "{file} goes");
    }
}

#[test]
fn a_read_only_library_refuses_to_erase_and_keeps_the_file() {
    let fixture = TempLibraryFixture::empty("trash-read-only").expect("fixture");
    {
        let db = fixture.open_db().expect("open fixture");
        db.execute(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable, removed)
             VALUES(2, 'group', 4242, 'Shared group', 0, 0, 0)",
            &[],
        )
        .expect("insert read-only library");
    }
    seed_parent(&fixture, "TRASHP02", 2, 1);
    let (file, _) = stored_file(&fixture, "ATT20001", "paper.pdf");
    seed_attachment(&fixture, "ATT20001", "TRASHP02", "imported_file", &file, 2);
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let db = fixture.open_db().expect("open fixture");

    let res = erase_items_with_storage(&db, &["TRASHP02".to_owned()], &db_path);
    assert_eq!(http_status(res), Some(403), "a read-only library refuses");
    assert!(std::path::Path::new(&file).exists(), "the file stays");
    let left = db
        .query_rows("SELECT key FROM items WHERE key = 'TRASHP02'", &[])
        .expect("count items");
    assert_eq!(left.len(), 1, "the item stays");
}

#[test]
fn remove_from_collection_keeps_the_item_in_the_library() {
    let fixture = TempLibraryFixture::empty("trash-remove-collection").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 0);
    {
        let db = fixture.open_db().expect("open fixture");
        let coll = create_collection(
            &db,
            "To Read",
            None,
            Some(1),
            CreateCollectionOptions::default(),
        )
        .expect("collection");
        add_items_to_collection(&db, &coll.key, &[PARENT.to_owned()]).expect("add to collection");
        remove_items_from_collection(&db, &coll.key, &[PARENT.to_owned()]).expect("remove");
        let member = db
            .query_rows(
                "SELECT item_key FROM collection_items WHERE collection_key = ?",
                &[SqlValue::Text(coll.key)],
            )
            .expect("membership");
        assert!(member.is_empty(), "the item left the collection");
        let item = db
            .query_rows(
                "SELECT deleted FROM items WHERE key = ?",
                &[SqlValue::Text(PARENT.into())],
            )
            .expect("item row");
        assert_eq!(item.len(), 1, "the item stays in the library");
    }
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn confirming_delete_permanently_erases_and_clears_the_selection() {
    let fixture = TempLibraryFixture::empty("trash-confirm").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 1);
    let (file, _) = stored_file(&fixture, "ATT30001", "paper.pdf");
    seed_attachment(&fixture, "ATT30001", PARENT, "imported_file", &file, 1);

    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        h.state.update(cx, |st, cx| {
            st.set_view(zn_ui_state::LibraryView::Trash, cx)
        });
        assert_eq!(h.state.read(cx).items.len(), 1, "one trashed item");

        let counts = {
            let db = fixture.open_db().expect("open fixture for counts");
            trash_counts_now(&db, 1).expect("counts")
        };
        assert_eq!(counts.items, 1);
        assert_eq!(counts.total, 2, "the attachment counts as a record");

        // "Delete Permanently" asks first, with the counts it will delete.
        let keys = vec![PARENT.to_owned()];
        h.state
            .update(cx, |st, cx| st.confirm_delete_permanently(&keys, cx));
        let dialog = h.state.read(cx).open_dialog.clone().expect("a dialog");
        let zn_ui_state::ActiveDialog::TrashConfirm(TrashConfirm::DeletePermanently {
            items,
            total,
            ..
        }) = dialog
        else {
            panic!("the dialog asks about deleting permanently");
        };
        assert_eq!(items, 1);
        assert_eq!(total, 2);

        h.state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.confirm_trash_action(
                &TrashConfirm::DeletePermanently {
                    keys: keys.clone(),
                    items: 1,
                    total: 2,
                },
                cx,
            );
        });
        assert!(h.state.read(cx).items.is_empty(), "the Trash is empty");
        assert!(h.state.read(cx).primary_selected.is_none());
        assert!(
            !std::path::Path::new(&file).exists(),
            "the stored file goes"
        );
    });
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn removing_items_from_a_collection_through_the_app_keeps_them() {
    let fixture = TempLibraryFixture::empty("trash-app-remove-collection").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 0);
    let coll_key = {
        let db = fixture.open_db().expect("open fixture");
        let coll = create_collection(
            &db,
            "Reading List",
            None,
            Some(1),
            CreateCollectionOptions::default(),
        )
        .expect("collection");
        add_items_to_collection(&db, &coll.key, &[PARENT.to_owned()]).expect("add to collection");
        coll.key
    };

    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let view = zn_ui_state::LibraryView::Collection(coll_key.clone());
        h.state.update(cx, |st, cx| st.set_view(view.clone(), cx));
        assert_eq!(h.state.read(cx).items.len(), 1, "the collection shows it");

        let keys = vec![PARENT.to_owned()];
        h.state.update(cx, |st, cx| {
            st.remove_items_from_collection(&coll_key, &keys, cx)
        });
        assert_eq!(h.state.read(cx).view, view, "the view stays");
        assert!(h.state.read(cx).items.is_empty(), "the collection is empty");

        // The item is still in the library, deleted only from the collection.
        h.state.update(cx, |st, cx| {
            st.set_view(zn_ui_state::LibraryView::MyLibrary, cx)
        });
        let st = h.state.read(cx);
        assert!(
            st.items.iter().any(|i| i.key == PARENT),
            "the item stays in My Library"
        );
    });
}

#[test]
fn descendant_count_covers_child_attachments_and_notes() {
    let fixture = TempLibraryFixture::empty("trash-descendants").expect("fixture");
    seed_parent(&fixture, PARENT, 1, 1);
    let (file, _) = stored_file(&fixture, "ATT40001", "paper.pdf");
    seed_attachment(&fixture, "ATT40001", PARENT, "imported_file", &file, 1);
    let db = fixture.open_db().expect("open fixture");
    let db: &dyn zn_base::traits::SqlBackend = &db;
    assert_eq!(
        zn_ui_state::descendants_count(db, &[PARENT.to_owned()]),
        2
    );
}
