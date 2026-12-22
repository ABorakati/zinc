//! Headless end-to-end test of a `document-format` WASM plugin in the real app.
//!
//! Over a throwaway library: installs a deterministic, format-agnostic mock `document-format`
//! plugin package (`.znmock` / `ZNMOCK\0`) the way Settings does, attaches a mock document to an
//! item, opens it in a reader tab, and exercises page rendering, outline, words, saved highlights,
//! PDF-only action refusal, immediate session release on tab close, and clean disable/fallback.
//! Runs unconditionally in CI with zero silent skips; `data/library.sqlite` is never touched.

use std::fs;
use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_reader::{
    PageAppearance, ReaderView, RightPanelAction, pdf_engine::rasterize_page_bgra, plugin_pages,
};
use zn_ui_state::{AttachmentKind, classify_attachment, reader_type_label};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_tests::ZnTestHarness;
use zn_wasm_runtime::document_format::mock_component::{
    MOCK_FORMAT_LABEL, MOCK_MIME, MOCK_PLUGIN_ID, MOCK_PLUGIN_NAME,
    build_mock_document_format_component, mock_document_bytes, mock_manifest,
};

const PARENT: &str = seed_keys::ITEM_LANCET;
const ATT: &str = "ATTMOCK1";

fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

fn seed_mock_attachment(fixture: &TempLibraryFixture, path: &str) {
    let db = fixture.open_db().expect("open temp library");
    let now = "2026-01-01T00:00:00Z";
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, 'sample.znmock', '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(ATT),
            text(PARENT),
            text(&format!(
                "{{\"key\":\"{ATT}\",\"itemType\":\"attachment\",\"linkMode\":\"linked_file\",\"title\":\"sample.znmock\",\"contentType\":\"{MOCK_MIME}\",\"filename\":\"sample.znmock\",\"parentItem\":\"{PARENT}\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'linked_file', ?, ?, NULL)",
        &[text(ATT), text(MOCK_MIME), text(path)],
    )
    .expect("insert attachment row");
}

fn plugin_enabled(cx: &mut TestAppContext, harness: &ZnTestHarness) -> bool {
    cx.read(|cx| {
        harness
            .state
            .read(cx)
            .plugins
            .plugins
            .iter()
            .any(|p| p.id == MOCK_PLUGIN_ID && p.enabled)
    })
}

fn wait_until_ready(cx: &mut TestAppContext, reader: &Entity<ReaderView>) {
    // The first open compiles the plugin; give it time.
    for _ in 0..600 {
        cx.run_until_parked();
        if cx.read(|cx| reader.read(cx).is_ready_for_test()) {
            return;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the mock document-format document should finish loading");
}

#[gpui::test]
fn document_format_plugin_opens_renders_and_releases_on_tab_close(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("document-format-plugin").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    // Package folder as a user would install it: manifest.json + plugin.wasm.
    let package = fixture.dir.join("mock-format-package");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("manifest.json"),
        serde_json::to_string_pretty(&mock_manifest()).unwrap(),
    )
    .unwrap();
    fs::write(
        package.join("plugin.wasm"),
        build_mock_document_format_component().expect("encode mock component"),
    )
    .unwrap();

    let files = fixture.dir.join("linked-files");
    fs::create_dir_all(&files).unwrap();
    let file = files.join("sample.znmock");
    fs::write(&file, mock_document_bytes(3)).unwrap();
    let file = file.to_string_lossy().into_owned();
    seed_mock_attachment(&fixture, &file);

    cx.executor().allow_parking();
    let harness = cx
        .update(|cx| ZnTestHarness::from_fixture(&fixture, cx))
        .expect("harness mounts");

    // Without the extension, the mock format goes to the computer's default app.
    assert_eq!(
        classify_attachment(MOCK_MIME, Some(&file)),
        AttachmentKind::External
    );

    let installed = harness
        .state
        .update(cx, |s, cx| s.install_plugin_from_path(&package, cx));
    assert_eq!(installed.as_deref(), Ok(MOCK_PLUGIN_NAME));
    if !plugin_enabled(cx, &harness) {
        harness
            .state
            .update(cx, |s, cx| s.toggle_plugin_enabled(MOCK_PLUGIN_ID, cx));
    }
    assert!(plugin_enabled(cx, &harness));
    assert_eq!(
        classify_attachment(MOCK_MIME, Some(&file)),
        AttachmentKind::Pdf
    );
    assert_eq!(
        classify_attachment("application/octet-stream", Some(&file)),
        AttachmentKind::Pdf
    );
    assert_eq!(reader_type_label(MOCK_MIME, Some(&file)), MOCK_FORMAT_LABEL);

    // Opening the attachment makes a reader tab, as for a PDF.
    harness.state.update(cx, |s, cx| {
        s.open_attachment_tab(ATT, "sample.znmock", PARENT, cx)
    });
    let tab = cx.read(|cx| {
        harness
            .state
            .read(cx)
            .reader_tabs
            .iter()
            .find(|t| t.id.contains(ATT) || t.file_path.as_deref() == Some(file.as_str()))
            .cloned()
    });
    let tab = tab.expect("a reader tab for the mock-format attachment");
    assert_eq!(tab.file_path.as_deref(), Some(file.as_str()));

    let reader = cx.update(|cx| harness.mount_reader(ATT, "sample.znmock", Some(file.clone()), cx));
    wait_until_ready(cx, &reader);

    assert_eq!(cx.read(|cx| reader.read(cx).page_count_for_test()), 3);

    // Verify page rendering through the plugin and that the session is live.
    let doc_bytes = cx
        .read(|cx| reader.read(cx).document_bytes_for_test())
        .expect("loaded document bytes");
    assert!(plugin_pages::opened_session(&doc_bytes).is_some());
    let (w, h, bgra) = rasterize_page_bgra(&doc_bytes, 0, 0.5, 0, PageAppearance::Normal)
        .expect("plugin renders page 0");
    assert_eq!((w, h), (306, 396));
    assert_eq!(bgra.len(), 306 * 396 * 4);
    assert!(
        bgra.iter().any(|&b| b < 255),
        "rendered page should contain ink pixels"
    );

    let outline = cx.read(|cx| reader.read(cx).outline_entries_for_test());
    let titles: Vec<(&str, usize)> = outline.iter().map(|(t, p, _)| (t.as_str(), *p)).collect();
    assert_eq!(
        titles,
        vec![("Introduction", 0), ("Chapter two", 1), ("Section 2.1", 2)]
    );
    let words = cx.read(|cx| reader.read(cx).page_words_for_test(0));
    assert_eq!(
        words
            .iter()
            .take(3)
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>(),
        vec!["Zinc", "Mock", "sample"]
    );

    // A highlight is kept in the library, like one on a PDF.
    let id = reader.update(cx, |v, cx| {
        v.add_annotation_for_test(1, "quokka", "seen twice", cx)
    });
    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    let stored = cx
        .read(|cx| harness.state.read(cx).reader_annotations(ATT))
        .unwrap_or_default();
    assert_eq!(stored.len(), 1, "the highlight should be saved: {stored:?}");

    // Closing the first reader releases its Wasmtime plugin session immediately.
    drop(reader);
    cx.update(|_| {});
    cx.run_until_parked();
    assert!(
        plugin_pages::opened_session(&doc_bytes).is_none(),
        "closing the reader tab must release its cached plugin session immediately"
    );

    // Opening the file again shows the saved highlight.
    let again = cx.update(|cx| harness.mount_reader(ATT, "sample.znmock", Some(file.clone()), cx));
    wait_until_ready(cx, &again);
    let again_bytes = cx
        .read(|cx| again.read(cx).document_bytes_for_test())
        .expect("reopened document bytes");
    let shown = cx.read(|cx| again.read(cx).annotations_for_test());
    assert!(
        shown
            .iter()
            .any(|a| a.page_index == 1 && a.comment == "seen twice"),
        "{id}: {shown:?}"
    );

    // Writing pages into the file is for PDFs only; the reader says so instead of failing.
    again.update(cx, |v, cx| {
        v.right_panel_action_for_test(RightPanelAction::ExtractCurrentPage, cx)
    });
    let toasts: Vec<String> = cx.read(|cx| {
        harness
            .state
            .read(cx)
            .toasts
            .iter()
            .map(|t| t.title.clone())
            .collect()
    });
    assert!(
        toasts
            .iter()
            .any(|t| t == "Extracting a page works only with PDF files"),
        "{toasts:?}"
    );

    // Close the second tab and confirm its session is released too.
    drop(again);
    harness
        .state
        .update(cx, |s, cx| s.close_reader_tab(ATT, cx));
    cx.update(|_| {});
    cx.run_until_parked();
    assert!(
        plugin_pages::opened_session(&again_bytes).is_none(),
        "reopened reader session must be released on tab close"
    );

    // Switched off, the extension no longer opens the format: it goes to the default app again.
    harness
        .state
        .update(cx, |s, cx| s.toggle_plugin_enabled(MOCK_PLUGIN_ID, cx));
    assert!(!plugin_enabled(cx, &harness));
    assert_eq!(
        classify_attachment(MOCK_MIME, Some(&file)),
        AttachmentKind::External
    );
}
