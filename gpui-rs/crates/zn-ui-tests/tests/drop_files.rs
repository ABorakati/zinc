use std::{fs, sync::Arc};

use gpui::{AppContext as _, TestAppContext};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::libraries::{GroupInfo, USER_LIBRARY, upsert_group_library};
use zn_ui_state::{AppState, ToastKind};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf};

struct OfflineMetadata;

impl HttpBackend for OfflineMetadata {
    fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
        Err(CoreError::http(503, "offline test"))
    }
}

#[gpui::test]
fn dropped_pdf_and_text_file_are_stored_in_collection_and_folder_is_skipped(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("drop-files").expect("empty library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");
    let collection = create_collection(&db, "Drop target", None, None, CreateCollectionOptions::default())
        .expect("create collection");
    let pdf = fixture.dir.join("sample.pdf");
    let text = fixture.dir.join("notes.txt");
    let folder = fixture.dir.join("folder");
    fs::copy(find_repo_demo_pdf().expect("repo demo PDF"), &pdf).expect("copy demo PDF");
    fs::write(&text, "Notes from the lab meeting.").expect("write text file");
    fs::create_dir(&folder).expect("create folder to drop");
    fs::write(folder.join("nested.txt"), "Do not import").expect("write nested file");

    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library state");
    app.metadata_http_hook = Some(Arc::new(OfflineMetadata));
    let state = cx.update(|cx| cx.new(|_| app));
    cx.update(|cx| {
        state.update(cx, |app, cx| {
            app.add_dropped_files(vec![pdf.clone(), folder, text.clone()], Some(collection.key.clone()), cx);
        });
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let app = state.read(cx);
        let summary = app.toasts.iter().find(|toast| toast.title == "Added 2 files")
            .expect("import summary");
        assert_eq!(summary.description.as_deref(), Some("Folders are not supported."));
        let progress = &app.pdf_metadata_progress;
        assert_eq!(progress.total, 1, "only the PDF goes to lookup");
        assert_eq!(progress.completed, 1);
        assert_eq!(progress.found, 0);
        assert!(!progress.active);
    });

    let rows = db.query_rows(
        "SELECT i.key, i.item_type, i.parent_key, i.library_id, a.link_mode, a.content_type, a.path,
                json_extract(i.data, '$.filename') AS filename, ci.collection_key
         FROM items i
         LEFT JOIN attachments a ON a.item_key = i.key
         LEFT JOIN collection_items ci ON ci.item_key = i.key
         ORDER BY filename",
        &[],
    ).expect("read imported attachments");
    assert_eq!(rows.len(), 2, "neither the folder nor its contents were added");
    let storage = fixture.dir.join("storage");
    for (row, name, mime, source) in [
        (&rows[0], "notes.txt", "text/plain", text),
        (&rows[1], "sample.pdf", "application/pdf", pdf),
    ] {
        assert_eq!(row.get_str("item_type"), Some("attachment"));
        assert_eq!(row.get_str("parent_key"), None);
        assert_eq!(row.get_i64("library_id"), Some(USER_LIBRARY));
        assert_eq!(row.get_str("collection_key"), Some(collection.key.as_str()));
        assert_eq!(row.get_str("link_mode"), Some("imported_file"));
        assert_eq!(row.get_str("content_type"), Some(mime));
        assert_eq!(row.get_str("filename"), Some(name));
        let expected = storage.join(row.get_str("key").unwrap()).join(name);
        let stored = fs::canonicalize(row.get_str("path").expect("stored path")).expect("resolve stored file");
        assert_eq!(stored, fs::canonicalize(expected).expect("file in library storage"));
        assert_eq!(fs::read(stored).unwrap(), fs::read(source).unwrap());
    }
}

#[gpui::test]
fn dropped_file_is_rejected_in_read_only_group(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("drop-files-read-only").expect("empty library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");
    let group = upsert_group_library(&db, &GroupInfo {
        name: "Read-only group".to_owned(),
        group_id: 42,
        editable: false,
        files_editable: false,
        version: 1,
    }).expect("create read-only group");
    let file = fixture.dir.join("notes.txt");
    fs::write(&file, "Read-only drop").expect("write file to drop");

    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library state");
    app.library_id = group.id;
    let state = cx.update(|cx| cx.new(|_| app));
    cx.update(|cx| {
        state.update(cx, |app, cx| {
            app.add_dropped_files(vec![file], None, cx);
            assert!(app.toasts.iter().any(|toast| {
                toast.kind == ToastKind::Error && toast.title == "This group library is read-only."
            }));
        });
    });
    cx.run_until_parked();

    assert!(db.query_rows("SELECT key FROM items", &[]).unwrap().is_empty());
    let storage = fixture.dir.join("storage");
    assert!(!storage.exists() || fs::read_dir(storage).unwrap().next().is_none());
}
