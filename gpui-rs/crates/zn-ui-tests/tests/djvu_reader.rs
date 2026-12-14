//! Headless end-to-end test of the DjVu sample extension in the real app.
//!
//! Over a throwaway library: install the built plugin from its folder the way Settings does,
//! attach `plugin-api/samples/djvu-reader/tests/fixtures/sample.djvu` (three pages made by that
//! sample's `make_sample` example) to an item, open it in a reader tab, and use the reader on it:
//! outline, words, a highlight saved to the library and shown again on reopening, and a PDF-only
//! action that is refused with a plain message. `data/library.sqlite` is never touched.
//!
//! Skipped when the plugin is not built: `cargo build --release --target wasm32-wasip2` in
//! `plugin-api/samples/djvu-reader` (or point `ZINC_DJVU_PLUGIN_WASM` at a built `.wasm`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_reader::{ReaderView, RightPanelAction};
use zn_ui_state::{AttachmentKind, classify_attachment, reader_type_label};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture, ZnTestHarness, seed_keys};

const PARENT: &str = seed_keys::ITEM_LANCET;
const ATT: &str = "ATTDJVU1";
const PLUGIN_ID: &str = "djvu-reader@zinc.example";

/// The sample's folder, its built component and its test document, if the plugin is built.
fn built_plugin() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugin-api/samples/djvu-reader");
    let wasm = std::env::var_os("ZINC_DJVU_PLUGIN_WASM")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/wasm32-wasip2/release/zinc_djvu_reader.wasm"));
    let sample = root.join("tests/fixtures/sample.djvu");
    (wasm.is_file() && sample.is_file()).then_some((root, wasm, sample))
}

fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

fn seed_djvu_attachment(fixture: &TempLibraryFixture, path: &str) {
    let db = fixture.open_db().expect("open temp library");
    let now = "2026-01-01T00:00:00Z";
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, 'sample.djvu', '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(ATT),
            text(PARENT),
            text(&format!(
                "{{\"key\":\"{ATT}\",\"itemType\":\"attachment\",\"linkMode\":\"linked_file\",\"title\":\"sample.djvu\",\"contentType\":\"image/vnd.djvu\",\"filename\":\"sample.djvu\",\"parentItem\":\"{PARENT}\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'linked_file', 'image/vnd.djvu', ?, NULL)",
        &[text(ATT), text(path)],
    )
    .expect("insert attachment row");
}

fn plugin_enabled(cx: &mut TestAppContext, harness: &ZnTestHarness) -> bool {
    cx.read(|cx| {
        harness.state.read(cx).plugins.plugins.iter().any(|p| p.id == PLUGIN_ID && p.enabled)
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
    panic!("the DjVu document should finish loading");
}

#[gpui::test]
fn djvu_attachment_opens_in_the_reader_once_the_extension_is_installed(cx: &mut TestAppContext) {
    let Some((root, wasm, sample)) = built_plugin() else {
        eprintln!("skipped: the DjVu sample plugin is not built");
        return;
    };
    let fixture = TempLibraryFixture::seeded("djvu-reader").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    // The package as a user would get it: the manifest and the component, in a folder.
    let package = fixture.dir.join("djvu-reader-package");
    fs::create_dir_all(&package).unwrap();
    fs::copy(root.join("manifest.json"), package.join("manifest.json")).unwrap();
    fs::copy(&wasm, package.join("plugin.wasm")).unwrap();

    let files = fixture.dir.join("linked-files");
    fs::create_dir_all(&files).unwrap();
    let file = files.join("sample.djvu");
    fs::copy(&sample, &file).unwrap();
    let file = file.to_string_lossy().into_owned();
    seed_djvu_attachment(&fixture, &file);

    cx.executor().allow_parking();
    let harness = cx
        .update(|cx| ZnTestHarness::from_fixture(&fixture, cx))
        .expect("harness mounts");

    // Without the extension, a DjVu file goes to the computer's default app.
    assert_eq!(classify_attachment("image/vnd.djvu", Some(&file)), AttachmentKind::External);

    let installed = harness
        .state
        .update(cx, |s, cx| s.install_plugin_from_path(&package, cx));
    assert_eq!(installed.as_deref(), Ok("DjVu Reader"));
    // A fresh install starts on. Run from the repository, Zinc also lists the samples, this one
    // included and off by default, and an install keeps a listed plugin's on/off setting: switch it
    // on as the user would in Settings.
    if !plugin_enabled(cx, &harness) {
        harness.state.update(cx, |s, cx| s.toggle_plugin_enabled(PLUGIN_ID, cx));
    }
    assert!(plugin_enabled(cx, &harness));
    assert_eq!(classify_attachment("image/vnd.djvu", Some(&file)), AttachmentKind::Pdf);
    assert_eq!(classify_attachment("application/octet-stream", Some(&file)), AttachmentKind::Pdf);
    assert_eq!(reader_type_label("image/vnd.djvu", Some(&file)), "DjVu");

    // Opening the attachment makes a reader tab, as for a PDF.
    harness
        .state
        .update(cx, |s, cx| s.open_attachment_tab(ATT, "sample.djvu", PARENT, cx));
    let tab = cx.read(|cx| {
        harness
            .state
            .read(cx)
            .reader_tabs
            .iter()
            .find(|t| t.id.contains(ATT) || t.file_path.as_deref() == Some(file.as_str()))
            .cloned()
    });
    let tab = tab.expect("a reader tab for the DjVu attachment");
    assert_eq!(tab.file_path.as_deref(), Some(file.as_str()));

    let reader = cx.update(|cx| harness.mount_reader(ATT, "sample.djvu", Some(file.clone()), cx));
    wait_until_ready(cx, &reader);

    let outline = cx.read(|cx| reader.read(cx).outline_entries_for_test());
    let titles: Vec<(&str, usize)> = outline.iter().map(|(t, p, _)| (t.as_str(), *p)).collect();
    assert_eq!(titles, vec![("Introduction", 0), ("Chapter two", 1), ("Section 2.1", 2)]);
    let words = cx.read(|cx| reader.read(cx).page_words_for_test(0));
    assert_eq!(
        words.iter().take(3).map(|w| w.text.as_str()).collect::<Vec<_>>(),
        vec!["Zinc", "DjVu", "sample"]
    );

    // A highlight is kept in the library, like one on a PDF.
    let id = reader.update(cx, |v, cx| v.add_annotation_for_test(1, "quokka", "seen twice", cx));
    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    let stored = cx.read(|cx| harness.state.read(cx).reader_annotations(ATT)).unwrap_or_default();
    assert_eq!(stored.len(), 1, "the highlight should be saved: {stored:?}");

    // Opening the file again shows it.
    let again = cx.update(|cx| harness.mount_reader(ATT, "sample.djvu", Some(file.clone()), cx));
    wait_until_ready(cx, &again);
    let shown = cx.read(|cx| again.read(cx).annotations_for_test());
    assert!(shown.iter().any(|a| a.page_index == 1 && a.comment == "seen twice"), "{id}: {shown:?}");

    // Writing pages into the file is for PDFs only; the reader says so instead of failing.
    again.update(cx, |v, cx| v.right_panel_action_for_test(RightPanelAction::ExtractCurrentPage, cx));
    let toasts: Vec<String> =
        cx.read(|cx| harness.state.read(cx).toasts.iter().map(|t| t.title.clone()).collect());
    assert!(
        toasts.iter().any(|t| t == "Extracting a page works only with PDF files"),
        "{toasts:?}"
    );

    // Switched off, the extension no longer opens DjVu files: they go to the default app again.
    harness.state.update(cx, |s, cx| s.toggle_plugin_enabled(PLUGIN_ID, cx));
    assert!(!plugin_enabled(cx, &harness));
    assert_eq!(classify_attachment("image/vnd.djvu", Some(&file)), AttachmentKind::External);
}
