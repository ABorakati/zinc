//! Regression tests for "Open snapshot" (saved web pages).
//!
//! The Open snapshot button, the double-click on a row, the context menu and the item pane's
//! attachment list all end in `AppState::open_attachment_tab`. A saved page whose database row
//! has no file path (its file sits in the library's own `storage/<key>/` folder) used to open
//! nothing useful: the tab was pointed at the wrong file, so the page never showed.

use std::fs;

use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_state::ActiveTab;
use zn_ui_tests::{TempLibraryFixture, ZnTestHarness, run_headless_gpui_with_fixture};
use zn_ui_webview::{WebTabKind, build_web_tab_url, is_web_tab_content_type};

const PARENT_KEY: &str = "PARENT01";
const SNAP_KEY: &str = "SNAP0001";
const SNAP_HTML: &str =
    "<html><head><title>Saved page</title></head><body><p>Hello snapshot</p></body></html>";

/// Insert a webpage item with one HTML snapshot attachment. `stored_path` is the value of
/// `attachments.path` (`None` = the row has no path, as for pages saved by other tools).
fn seed_snapshot(fixture: &TempLibraryFixture, stored_path: Option<&str>) {
    let db = fixture.open_db().expect("open temp library");
    let now = "2026-01-01T00:00:00Z";
    let text = |s: &str| SqlValue::Text(s.to_owned());

    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'webpage', NULL, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(PARENT_KEY),
            text("A saved web page"),
            text(&format!(
                "{{\"key\":\"{PARENT_KEY}\",\"itemType\":\"webpage\",\"title\":\"A saved web page\",\"url\":\"https://example.org/page\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert parent item");

    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(SNAP_KEY),
            text(PARENT_KEY),
            text("Snapshot"),
            text(&format!(
                "{{\"key\":\"{SNAP_KEY}\",\"itemType\":\"attachment\",\"linkMode\":\"imported_url\",\"title\":\"Snapshot\",\"contentType\":\"text/html\",\"filename\":\"index.html\",\"parentItem\":\"{PARENT_KEY}\",\"url\":\"https://example.org/page\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert attachment item");

    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'imported_url', 'text/html', ?, ?)",
        &[
            text(SNAP_KEY),
            stored_path.map(text).unwrap_or(SqlValue::Null),
            text("https://example.org/page"),
        ],
    )
    .expect("insert attachment row");
}

fn write_stored_snapshot(fixture: &TempLibraryFixture) -> String {
    let dir = fixture.dir.join("storage").join(SNAP_KEY);
    fs::create_dir_all(&dir).expect("create storage folder");
    let file = dir.join("index.html");
    fs::write(&file, SNAP_HTML).expect("write snapshot file");
    file.to_string_lossy().into_owned()
}

fn assert_snapshot_tab(expected_path: &str, cx: &mut gpui::App, h: &ZnTestHarness) {
    let st = h.state.read(cx);
    assert_eq!(
        st.active_tab,
        ActiveTab::Reader(SNAP_KEY.to_owned()),
        "Open snapshot should switch to the snapshot tab"
    );
    assert_eq!(st.reader_tabs.len(), 1);
    let tab = &st.reader_tabs[0];
    assert_eq!(tab.id, SNAP_KEY);
    assert_eq!(tab.item_key, PARENT_KEY);
    assert_eq!(
        tab.file_path.as_deref(),
        Some(expected_path),
        "the snapshot tab must point at the saved page file"
    );
    assert!(
        tab.content_type.to_ascii_lowercase().contains("html"),
        "unexpected content type {:?}",
        tab.content_type
    );
    // The app mounts a web tab (not the PDF reader) for this tab...
    assert!(is_web_tab_content_type(&tab.content_type, tab.file_path.as_deref()));
    // ...which loads the saved file through the local reader endpoint.
    let url = build_web_tab_url(
        &WebTabKind::Snapshot {
            title: tab.title.clone(),
            file_path: tab.file_path.clone(),
            url: None,
        },
        23119,
    )
    .expect("snapshot URL");
    assert!(url.starts_with("http://127.0.0.1:23119/reader/snapshot?path="));
    assert!(url.contains("index.html"));
}

/// The saved page has no path in the database; its file is in `storage/<key>/index.html`.
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads")]
#[test]
fn open_snapshot_finds_page_stored_in_library_storage_folder() {
    let fixture = TempLibraryFixture::empty("open-snapshot-storage").expect("fixture");
    seed_snapshot(&fixture, None);
    let expected = write_stored_snapshot(&fixture);

    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp library");
        // Same call the Open snapshot button, row double-click and attachment list make.
        h.state.update(cx, |st, cx| {
            st.open_attachment_tab(SNAP_KEY, "A saved web page", PARENT_KEY, cx);
        });
        assert_snapshot_tab(&expected, cx, &h);
    });
}

/// The row records the file's full path: it must be used as is.
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads")]
#[test]
fn open_snapshot_uses_recorded_path() {
    let fixture = TempLibraryFixture::empty("open-snapshot-path").expect("fixture");
    let expected = write_stored_snapshot(&fixture);
    seed_snapshot(&fixture, Some(&expected));

    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp library");
        h.state.update(cx, |st, cx| {
            st.open_attachment_tab(SNAP_KEY, "A saved web page", PARENT_KEY, cx);
        });
        assert_snapshot_tab(&expected, cx, &h);

        // Opening again just switches back to the same tab.
        h.state.update(cx, |st, cx| {
            st.close_reader_tab(SNAP_KEY, cx);
            st.open_attachment_tab(SNAP_KEY, "A saved web page", PARENT_KEY, cx);
        });
        assert_snapshot_tab(&expected, cx, &h);
    });
}
