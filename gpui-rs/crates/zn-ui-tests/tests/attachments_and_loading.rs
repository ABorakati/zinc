//! Regression tests for how attachments open and how big libraries load.
//!
//! * web tabs never use a guessed port (23119 is also Zotero's) and pick up the real one later;
//! * only PDFs, e-books, saved pages and images open inside Zinc, everything else goes to the
//!   computer's default app (observed through a test hook, nothing is really launched);
//! * a missing file is reported, and never replaced by the demo article;
//! * big libraries load progressively and a superseded load is discarded;
//! * month grouping copes with short and non-ASCII dates.
//!
//! Every library is a throwaway temp directory; `data/library.sqlite` is never touched.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, IntoElement as _, TestAppContext, point, px, size};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_state::{ActiveTab, AppState, GroupBy, ToastKind};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_tests::{ZnTestHarness, seed_large_library};
use zn_ui_webview::{
    ImageViewerView, WebTabKind, WebTabView, build_web_tab_url, is_image_tab_content_type,
    is_web_tab_content_type, web_tab_needs_local_server,
};

// ---------------------------------------------------------------------------------------------
// Seeding helpers
// ---------------------------------------------------------------------------------------------

const PARENT_KEY: &str = "PARENT01";

/// A 1x1 transparent PNG.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

const TINY_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"><rect width=\"4\" height=\"4\" fill=\"red\"/></svg>";

fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

fn seed_parent(fixture: &TempLibraryFixture) {
    let db = fixture.open_db().expect("open temp library");
    let now = "2026-01-01T00:00:00Z";
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'document', NULL, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(PARENT_KEY),
            text("A parent item"),
            text(&format!(
                "{{\"key\":\"{PARENT_KEY}\",\"itemType\":\"document\",\"title\":\"A parent item\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert parent item");
}

/// Add an attachment child. `path` is the value of `attachments.path` (`None` = the row has no
/// path, the file then lives in `storage/<key>/<filename>`).
fn seed_attachment(
    fixture: &TempLibraryFixture,
    key: &str,
    link_mode: &str,
    content_type: &str,
    filename: &str,
    path: Option<&str>,
) {
    let db = fixture.open_db().expect("open temp library");
    let now = "2026-01-01T00:00:00Z";
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(key),
            text(PARENT_KEY),
            text(filename),
            text(&format!(
                "{{\"key\":\"{key}\",\"itemType\":\"attachment\",\"linkMode\":\"{link_mode}\",\"title\":\"{filename}\",\"contentType\":\"{content_type}\",\"filename\":\"{filename}\",\"parentItem\":\"{PARENT_KEY}\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, NULL)",
        &[
            text(key),
            text(link_mode),
            text(content_type),
            path.map(text).unwrap_or(SqlValue::Null),
        ],
    )
    .expect("insert attachment row");
}

/// Write a file into the library's own `storage/<key>/` folder.
fn write_stored(fixture: &TempLibraryFixture, key: &str, name: &str, bytes: &[u8]) -> String {
    let dir = fixture.dir.join("storage").join(key);
    fs::create_dir_all(&dir).expect("create storage folder");
    let file = dir.join(name);
    fs::write(&file, bytes).expect("write stored file");
    file.to_string_lossy().into_owned()
}

/// Write a file outside the storage folder (a linked file).
fn write_linked(fixture: &TempLibraryFixture, name: &str, bytes: &[u8]) -> String {
    let dir = fixture.dir.join("linked-files");
    fs::create_dir_all(&dir).expect("create linked folder");
    let file = dir.join(name);
    fs::write(&file, bytes).expect("write linked file");
    file.to_string_lossy().into_owned()
}

type Opened = Arc<Mutex<Vec<PathBuf>>>;

/// Make "open with the default app" observable instead of launching anything.
fn capture_external_opens(h: &ZnTestHarness, cx: &mut App) -> Opened {
    let opened: Opened = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&opened);
    h.state.update(cx, |st, _| {
        st.external_open_hook = Some(Arc::new(move |path: &std::path::Path| {
            sink.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }));
    });
    opened
}

fn open(h: &ZnTestHarness, key: &str, cx: &mut App) {
    h.state.update(cx, |st, cx| st.open_attachment_tab(key, "Title", PARENT_KEY, cx));
}

// ---------------------------------------------------------------------------------------------
// (a) local server port
// ---------------------------------------------------------------------------------------------

#[test]
fn web_tab_addresses_need_a_real_port_and_never_default_to_zoteros() {
    let snapshot = WebTabKind::Snapshot {
        title: "Saved".into(),
        file_path: Some("C:\\Library\\storage\\ABCD1234\\index.html".into()),
        url: None,
    };
    let epub = WebTabKind::Epub {
        title: "Book".into(),
        file_path: "C:\\Library\\storage\\EFGH5678\\book.epub".into(),
    };
    for kind in [&snapshot, &epub] {
        assert!(web_tab_needs_local_server(kind));
        assert_eq!(
            build_web_tab_url(kind, 0),
            None,
            "no address while the local server has no port"
        );
        let url = build_web_tab_url(kind, 41_234).expect("address once a port is known");
        assert!(url.starts_with("http://127.0.0.1:41234/"), "{url}");
        assert!(!url.contains("23119"), "{url}");
    }
    // A saved page that only has a web address does not need the local server.
    let remote = WebTabKind::Snapshot {
        title: "Remote".into(),
        file_path: None,
        url: Some("https://example.org/a".into()),
    };
    assert!(!web_tab_needs_local_server(&remote));
    assert_eq!(build_web_tab_url(&remote, 0).as_deref(), Some("https://example.org/a"));
}

#[gpui::test]
fn opening_a_snapshot_before_services_are_up_waits_and_then_uses_the_bound_port(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("attach-port").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));

    // The local server has not bound a port yet.
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.service_status.connector_port = 0;
            cx.notify();
        })
    });

    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| {
        WebTabView::new(
            "snap-1".into(),
            WebTabKind::Snapshot {
                title: "Saved".into(),
                file_path: Some("C:\\Library\\storage\\ABCD1234\\index.html".into()),
                url: None,
            },
            0,
            st,
            cx,
        )
    });
    assert_eq!(
        view.read_with(vcx, |v, _| v.target_url().map(str::to_owned)),
        None,
        "no address (and certainly not port 23119) before the server is up"
    );

    // The server binds a port that is not Zotero's.
    state.update(vcx, |st, cx| {
        st.service_status.connector_port = 45_678;
        cx.notify();
    });
    vcx.run_until_parked();
    let url = view
        .read_with(vcx, |v, _| v.target_url().map(str::to_owned))
        .expect("address once the port is known");
    assert!(url.starts_with("http://127.0.0.1:45678/reader/snapshot?path="), "{url}");
    assert!(!url.contains("23119"));

    // If the server later moves to another port, the open tab follows it.
    state.update(vcx, |st, cx| {
        st.service_status.connector_port = 45_999;
        cx.notify();
    });
    vcx.run_until_parked();
    let url = view
        .read_with(vcx, |v, _| v.target_url().map(str::to_owned))
        .expect("address");
    assert!(url.starts_with("http://127.0.0.1:45999/"), "{url}");
}

// ---------------------------------------------------------------------------------------------
// (b) files that do not open inside Zinc
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn word_documents_open_with_the_default_app_not_the_pdf_reader(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("attach-docx").expect("fixture");
    seed_parent(&fixture);
    let docx_mime = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    // A stored file (no path in the database) and a linked file outside the library.
    seed_attachment(&fixture, "DOCX0001", "imported_file", docx_mime, "notes.docx", None);
    let stored = write_stored(&fixture, "DOCX0001", "notes.docx", b"PK");
    let linked = write_linked(&fixture, "report.docx", b"PK");
    seed_attachment(&fixture, "DOCX0002", "linked_file", docx_mime, "report.docx", Some(&linked));
    // No content type at all: the extension decides.
    let sheet = write_linked(&fixture, "data.xlsx", b"PK");
    seed_attachment(&fixture, "XLSX0001", "linked_file", "", "data.xlsx", Some(&sheet));

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp library");
        let opened = capture_external_opens(&h, cx);

        for key in ["DOCX0001", "DOCX0002", "XLSX0001"] {
            open(&h, key, cx);
        }
        let st = h.state.read(cx);
        assert!(st.reader_tabs.is_empty(), "no reader tab for Word or Excel files");
        assert_eq!(st.active_tab, ActiveTab::Library);
        let got: Vec<PathBuf> = opened.lock().unwrap().clone();
        assert_eq!(got, vec![PathBuf::from(&stored), PathBuf::from(&linked), PathBuf::from(&sheet)]);
    });
}

#[gpui::test]
fn programs_and_scripts_are_never_launched_and_unknown_images_go_to_the_default_app(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("attach-exe").expect("fixture");
    seed_parent(&fixture);
    let exe = write_linked(&fixture, "setup.exe", b"MZ");
    seed_attachment(&fixture, "EXE00001", "linked_file", "application/x-msdownload", "setup.exe", Some(&exe));
    let heic = write_linked(&fixture, "photo.heic", b"....");
    seed_attachment(&fixture, "HEIC0001", "linked_file", "image/heic", "photo.heic", Some(&heic));

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp library");
        let opened = capture_external_opens(&h, cx);

        open(&h, "EXE00001", cx);
        assert!(opened.lock().unwrap().is_empty(), "a program must not be launched");
        {
            let st = h.state.read(cx);
            assert!(st.reader_tabs.is_empty());
            let toast = st.toasts.last().expect("a message explains why nothing opened");
            assert!(matches!(toast.kind, ToastKind::Error));
        }

        // An image format the viewer cannot decode falls back to the default app.
        open(&h, "HEIC0001", cx);
        assert_eq!(opened.lock().unwrap().clone(), vec![PathBuf::from(&heic)]);
        assert!(h.state.read(cx).reader_tabs.is_empty());
    });
}

// ---------------------------------------------------------------------------------------------
// (b2) images open in the image viewer
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn images_open_in_the_image_viewer_tab(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("attach-image").expect("fixture");
    seed_parent(&fixture);
    seed_attachment(&fixture, "IMGPNG01", "imported_file", "image/png", "figure.png", None);
    let png = write_stored(&fixture, "IMGPNG01", "figure.png", TINY_PNG);
    let svg = write_linked(&fixture, "diagram.svg", TINY_SVG.as_bytes());
    seed_attachment(&fixture, "IMGSVG01", "linked_file", "image/svg+xml", "diagram.svg", Some(&svg));
    // No content type: the extension decides. A damaged file still gets a viewer tab, which
    // shows its "can't be shown" message.
    let broken = write_linked(&fixture, "broken.tiff", b"not an image");
    seed_attachment(&fixture, "IMGBAD01", "linked_file", "", "broken.tiff", Some(&broken));

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp library");
        let opened = capture_external_opens(&h, cx);

        for (key, path, mime) in [
            ("IMGPNG01", &png, "image/png"),
            ("IMGSVG01", &svg, "image/svg+xml"),
            ("IMGBAD01", &broken, "image/tiff"),
        ] {
            open(&h, key, cx);
            let st = h.state.read(cx);
            assert_eq!(st.active_tab, ActiveTab::Reader(key.to_owned()));
            let tab = st.reader_tabs.iter().find(|t| t.id == key).expect("image tab");
            assert_eq!(tab.file_path.as_deref(), Some(path.as_str()));
            assert_eq!(tab.content_type, mime);
            // The app mounts the image viewer, not the PDF reader or a web tab.
            assert!(is_image_tab_content_type(&tab.content_type, tab.file_path.as_deref()));
            assert!(!is_web_tab_content_type(&tab.content_type, tab.file_path.as_deref()));
        }
        assert!(opened.lock().unwrap().is_empty(), "images do not leave the app");
    });
}

#[gpui::test]
fn the_image_viewer_draws_good_and_damaged_images_without_panicking(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("attach-image-draw").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let good = write_linked(&fixture, "ok.png", TINY_PNG);
    let bad = write_linked(&fixture, "bad.png", b"not an image");
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));

    for (id, path) in [("good", good), ("bad", bad)] {
        let st = state.clone();
        let (view, vcx) = cx.add_window_view(move |_, cx| {
            ImageViewerView::new(id.into(), id.into(), Some(path), st, cx)
        });
        for _ in 0..2 {
            let v = view.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(900.), px(700.)), move |_, _| v.into_element());
            vcx.run_until_parked();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// (c) missing files
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn a_missing_file_is_reported_and_never_replaced_by_the_demo_article(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("attach-missing").expect("fixture");
    seed_parent(&fixture);
    let missing = fixture.dir.join("linked-files").join("gone.pdf");
    let missing = missing.to_string_lossy().into_owned();
    seed_attachment(&fixture, "PDFGONE1", "linked_file", "application/pdf", "gone.pdf", Some(&missing));
    // No path and nothing in the storage folder either.
    seed_attachment(&fixture, "PDFGONE2", "imported_file", "application/pdf", "lost.pdf", None);

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp library");
        assert!(!h.state.read(cx).is_demo, "the test library is not the demo library");

        open(&h, "PDFGONE1", cx);
        {
            let st = h.state.read(cx);
            assert!(st.reader_tabs.is_empty(), "no tab (and no demo PDF) for a missing file");
            assert_eq!(st.active_tab, ActiveTab::Library);
            let toast = st.toasts.last().expect("a 'file not found' message");
            assert!(matches!(toast.kind, ToastKind::Error));
            assert!(toast.title.to_ascii_lowercase().contains("not found"), "{}", toast.title);
            let expected = toast.description.clone().unwrap_or_default();
            assert!(expected.contains("gone.pdf"), "message names the expected file: {expected}");
        }

        open(&h, "PDFGONE2", cx);
        let st = h.state.read(cx);
        assert!(st.reader_tabs.is_empty());
        let expected = st.toasts.last().and_then(|t| t.description.clone()).unwrap_or_default();
        assert!(
            expected.contains("storage") && expected.contains("PDFGONE2"),
            "message names the library's storage folder: {expected}"
        );
    });
}

// ---------------------------------------------------------------------------------------------
// (d) progressive loading
// ---------------------------------------------------------------------------------------------

const BIG: usize = 3000;

fn poll(h: &ZnTestHarness, cx: &mut App) {
    h.state.update(cx, |st, cx| st.poll_service_events(cx));
}

fn wait_for_full_load(h: &ZnTestHarness, cx: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        poll(h, cx);
        let (loaded, total) = {
            let st = h.state.read(cx);
            (st.items.len() as i64, st.total_items)
        };
        if total > 0 && loaded == total {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "list never finished loading: {loaded} of {total} items in memory"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Groups the list while none is on screen, as at the start: only then does it come in parts.
fn load_in_parts(st: &mut AppState, group_by: GroupBy, cx: &mut Context<AppState>) {
    st.items.clear();
    st.set_group_by(group_by, cx);
    assert!(st.items.len() < BIG, "the rest is not in the list yet");
}

#[gpui::test]
fn a_big_library_loads_its_first_rows_and_then_only_the_rest(cx: &mut TestAppContext) {
    let fixture = seed_large_library(BIG).expect("seed temp library");
    crate::run_test_app_with_fixture(cx, fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        wait_for_full_load(&h, cx);

        // A new query shows its first rows and groups. The background load adds only the rest.
        h.state.update(cx, |st, cx| load_in_parts(st, GroupBy::ItemType, cx));
        wait_for_full_load(&h, cx);

        let st = h.state.read(cx);
        assert_eq!(st.total_items, BIG as i64);
        assert_eq!(st.items.len(), BIG);
        assert_eq!(st.bg_hydrate_batches, 1, "the first rows were loaded a second time");
        let sum: i64 = st.groups.iter().map(|g| g.count).sum();
        assert_eq!(sum, BIG as i64, "group counts cover the whole library");

        // The two parts join without a double or a gap, in the order of the view.
        let mut keys: Vec<&str> = st.items.iter().map(|i| i.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), BIG);
        assert!(st.items.is_sorted_by_key(|i| &i.item_type));
    });
}

/// Deleting an item for good takes it out of the list at once, without a reload.
#[gpui::test]
fn an_item_removed_while_the_rest_loads_does_not_lose_the_rest(cx: &mut TestAppContext) {
    let fixture = seed_large_library(BIG).expect("seed temp library");
    crate::run_test_app_with_fixture(cx, fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        wait_for_full_load(&h, cx);
        h.state.update(cx, |st, cx| {
            load_in_parts(st, GroupBy::ItemType, cx);
            // Time for the rest to be read. It is only added to the list after this update.
            std::thread::sleep(Duration::from_millis(500));
            let gone = st.items.remove(3).key;
            st.total_items -= 1;
            let conn = zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&st.db_path);
            conn.and_then(|db| {
                db.execute_batch("PRAGMA busy_timeout = 5000")?;
                db.execute("UPDATE items SET deleted = 1 WHERE key = ?", &[text(&gone)])
            })
            .expect("delete the item");
        });
        wait_for_full_load(&h, cx);
        let st = h.state.read(cx);
        assert_eq!(st.items.len(), BIG - 1);
        let sum: i64 = st.groups.iter().map(|g| g.count).sum();
        assert_eq!(sum, (BIG - 1) as i64, "group counts match the remaining items");
    });
}

#[gpui::test]
fn changing_the_grouping_mid_load_discards_the_stale_load(cx: &mut TestAppContext) {
    let fixture = seed_large_library(BIG).expect("seed temp library");
    crate::run_test_app_with_fixture(cx, fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        wait_for_full_load(&h, cx);

        // Start one load, wait deterministically for at least one streamed batch, then switch views.
        h.state.update(cx, |st, cx| load_in_parts(st, GroupBy::ItemType, cx));
        let mid_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            poll(&h, cx);
            let st = h.state.read(cx);
            if st.bg_hydrate_batches >= 1
                || (st.total_items > 0 && st.items.len() as i64 >= st.total_items)
            {
                break;
            }
            assert!(
                Instant::now() < mid_deadline,
                "first streamed batch never arrived for superseded load"
            );
            std::thread::yield_now();
        }
        h.state.update(cx, |st, cx| st.set_group_by(GroupBy::Publication, cx));
        wait_for_full_load(&h, cx);
        // Drain any trailing channel events across a few yields without a blind wall-clock sleep.
        for _ in 0..4 {
            std::thread::yield_now();
            poll(&h, cx);
        }

        let st = h.state.read(cx);
        assert!(st.group_by == GroupBy::Publication);
        assert_eq!(st.total_items, BIG as i64);
        assert_eq!(st.items.len(), BIG, "only the new view's items are shown");
        let mut keys: Vec<&str> = st.items.iter().map(|i| i.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), BIG, "no item appears twice (no stale rows mixed in)");
        let sum: i64 = st.groups.iter().map(|g| g.count).sum();
        assert_eq!(sum, BIG as i64);
        let item_types = ["journalArticle", "conferencePaper", "book", "preprint"];
        assert!(
            st.groups
                .iter()
                .all(|g| g.value.as_deref().is_none_or(|v| !item_types.contains(&v))),
            "groups belong to the new view, not the superseded one"
        );
    });
}

// ---------------------------------------------------------------------------------------------
// (e) month grouping with odd dates
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn month_grouping_copes_with_short_and_non_ascii_dates(cx: &mut TestAppContext) {
    let fixture = seed_large_library(24).expect("seed temp library");
    crate::run_test_app_with_fixture(cx, fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        h.state.update(cx, |st, cx| st.set_group_by(GroupBy::DateAdded, cx));

        let odd = [
            "",
            "2026",
            "2026-1",
            "123456é",
            "ééééééé",
            "２０２６-０１-０１",
            "日本語日本語日本語",
            "2026-0é-01",
            "🙂🙂🙂🙂🙂🙂🙂🙂",
            "2026-02-03T04:05:06Z",
        ];
        h.state.update(cx, |st, _| {
            // Force the "derive groups from the loaded items" path.
            st.groups.clear();
            for (i, it) in st.items.iter_mut().enumerate() {
                it.date_added = odd[i % odd.len()].to_owned();
            }
        });
        let st = h.state.read(cx);
        let groups = zn_ui_list::displayed_groups(st);
        let total: i64 = groups.iter().map(|(_, n)| *n).sum();
        assert_eq!(total, st.items.len() as i64, "every item lands in some group: {groups:?}");
    });
}
