//! First run and the backup before the first write (`gpui-ui/src/firstrun/`,
//! `gpui-ui/src/packaged.ts` `backupOnce`).
//!
//! No library is configured in the app folder these tests create: `ZN_CONFIG_DIR` and
//! `ZN_DATA_DIR` point inside the fixture (`EnvIsolationGuard`), so `fresh_library_path`
//! writes the test's own library and never the person's.

use gpui::{AppContext as _, TestAppContext};
use std::fs;
use std::path::PathBuf;

use zn_base::traits::SqlBackend;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_ui_state::backend::{first_run, library_backup};
use zn_ui_state::{ActiveDialog, AppState};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn db_path(fixture: &TempLibraryFixture) -> String {
    fixture.db_path.to_string_lossy().into_owned()
}

#[test]
fn one_backup_is_made_on_the_first_open_and_reused_afterwards() {
    let fixture = TempLibraryFixture::empty("first-run-backup-once").expect("fixture");
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    let path = db_path(&fixture);
    assert!(
        library_backup::backups_in(&path).is_empty(),
        "a fixture that was never opened through AppState has no backup yet"
    );

    let first = AppState::open_fast(Some(path.clone()), false).expect("first open");
    drop(first);
    let after_first = library_backup::backups_in(&path);
    assert_eq!(after_first.len(), 1, "one backup before the first write");
    let name = after_first[0]
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    assert!(
        name.starts_with("library.backup-gpui-") && name.ends_with(".sqlite"),
        "unexpected backup name {name}"
    );
    assert!(after_first[0].is_file());

    let second = AppState::open_fast(Some(path.clone()), false).expect("second open");
    drop(second);
    assert_eq!(
        library_backup::backups_in(&path),
        after_first,
        "later opens reuse the one backup"
    );
}

#[test]
fn opening_is_refused_when_the_backup_cannot_be_made() {
    let fixture = TempLibraryFixture::empty("first-run-backup-refused").expect("fixture");
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    // A file that is not a SQLite database: the copy before the first write cannot be made.
    fs::write(&fixture.db_path, b"this is not a SQLite database").expect("write the file");
    let path = db_path(&fixture);
    let err = AppState::open_fast(Some(path.clone()), false)
        .err()
        .expect("opening must stop when the backup fails");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("could not back up the library"),
        "unexpected error: {msg}"
    );
    assert!(
        !library_backup::backups_in(&path)
            .iter()
            .any(|backup| fs::metadata(backup).map(|m| m.len() > 0).unwrap_or(false)),
        "a failed backup leaves no file behind"
    );
}

#[test]
fn the_first_run_page_shows_only_when_no_library_is_configured() {
    assert!(
        first_run::needed(None, false),
        "no library configured shows the first-run page"
    );
    assert!(
        first_run::needed(Some("   "), false),
        "a blank library path is no library"
    );
    assert!(
        !first_run::needed(Some("C:\\libraries\\library.sqlite"), false),
        "a configured library opens directly"
    );
    assert!(
        !first_run::needed(None, true),
        "--demo still opens the sample library"
    );
}

#[gpui::test]
fn choosing_create_makes_and_opens_a_library(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("first-run-create").expect("fixture");
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let appdata = fixture.appdata_dir.clone();
        let state = cx.new(|_| {
            AppState::open_fast(Some(":memory:".to_owned()), false).expect("empty session")
        });
        let (created, opened, is_demo, dialog) = state.update(cx, |st, cx| {
            st.open_dialog = Some(ActiveDialog::FirstRun);
            let created = st.create_first_run_library(cx).expect("create the library");
            (
                created,
                st.db_path.clone(),
                st.is_demo,
                st.open_dialog.clone(),
            )
        });
        assert_ne!(created, ":memory:", "create makes a library file");
        assert_eq!(opened, created, "the new library is open");
        assert!(!is_demo, "the new library is not the demo");
        assert!(
            dialog.is_none(),
            "the first-run page closes once a library opens"
        );
        let created_path = PathBuf::from(&created);
        assert!(created_path.is_file(), "the library file is created");
        let db =
            RusqliteBackend::open_readonly(created_path.to_str().expect("non-UTF8 library path"))
                .expect("open the new library read-only");
        assert!(
            !db.query_rows(
                "SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = 'items'",
                &[],
            )
            .expect("read the schema")
            .is_empty(),
            "the new library has the full schema"
        );
        // The choice is saved for the next start, and the page does not show again.
        let setting = appdata.join("zotero-next-gpui").join("library.json");
        let text = fs::read_to_string(&setting).expect("read the saved library setting");
        let saved = zn_base::util::library_location::parse_library_setting(&text)
            .expect("the setting names a library");
        assert_eq!(PathBuf::from(saved), created_path);
        assert!(!first_run::needed(Some(&created), false));
    });
}

/// Whoever opens a library they already had used Zinc before, so their AI apps stay connected.
#[gpui::test]
fn other_ai_apps_start_off_with_a_new_library_and_on_with_an_existing_one(
    cx: &mut TestAppContext,
) {
    use zn_engine_ctl::ai_apps;
    let fixture = TempLibraryFixture::empty("first-run-ai-apps").expect("fixture");
    let source = db_path(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, move |_fixture, cx| {
        let file = ai_apps::settings_file_path();
        for existing in [false, true] {
            let _ = fs::remove_file(&file);
            ai_apps::first_start(&file, || false).expect("a computer without Zinc");
            let state = cx.new(|_| {
                AppState::open_fast(Some(":memory:".to_owned()), false).expect("empty session")
            });
            state.update(cx, |st, cx| {
                assert!(!st.other_ai_apps, "off while the first-run page is open");
                if existing {
                    st.open_first_run_library(&source, cx).expect("open");
                } else {
                    st.create_first_run_library(cx).expect("create");
                }
                assert_eq!(st.other_ai_apps, existing);
            });
            assert_eq!(ai_apps::allowed(), existing, "saved for the next start");
        }
    });
}

#[gpui::test]
fn choosing_open_opens_the_picked_library_and_refuses_zotero_s_own_database(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("first-run-open").expect("fixture");
    let source = db_path(&fixture);
    let zdir = fixture.dir.join("zotero-data");
    crate::run_test_app_with_fixture(cx, fixture, move |_fixture, cx| {
        let state = cx.new(|_| {
            AppState::open_fast(Some(":memory:".to_owned()), false).expect("empty session")
        });
        let (opened, db_path, is_demo, dialog) = state.update(cx, |st, cx| {
            st.open_dialog = Some(ActiveDialog::FirstRun);
            let opened = st
                .open_first_run_library(&source, cx)
                .expect("open the picked library");
            (
                opened,
                st.db_path.clone(),
                st.is_demo,
                st.open_dialog.clone(),
            )
        });
        assert_eq!(opened, source);
        assert_eq!(db_path, source);
        assert!(!is_demo);
        assert!(dialog.is_none(), "the first-run page closes");

        // Zotero's own database is not a Zinc library: it is refused with the import hint.
        fs::create_dir_all(&zdir).expect("create the Zotero folder");
        let zpath = zdir.join("zotero.sqlite");
        {
            let db = RusqliteBackend::open_file(zpath.to_str().expect("non-UTF8 path"))
                .expect("create the Zotero-shaped database");
            db.execute_batch(
                "CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY);
                 CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY);",
            )
            .expect("Zotero tables");
        }
        let info = first_run::inspect_library_file(zpath.to_str().expect("non-UTF8 path"));
        assert_eq!(info.kind, first_run::LibraryFileKind::Zotero);
        assert!(
            info.problem
                .unwrap_or_default()
                .contains("Import from Zotero"),
            "the reason points at the import"
        );
    });
}
