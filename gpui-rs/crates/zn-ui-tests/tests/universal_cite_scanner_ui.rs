//! Headless GPUI UI harness tests for the Universal Floating Citation Picker
//! ("SmartCite Anywhere"), Document Citation Scanner (RTF / Markdown), and
//! Settings > Citations Universal Citation Picker controls.
//!
//! All tests use isolated throwaway temp libraries (`TempLibraryFixture`) and
//! `EnvIsolationGuard` so `data/library.sqlite` and real user prefs are never touched.

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext as _, ClipboardItem, Entity, IntoElement, Modifiers, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_doc_cite::default_live_cited_output_path;
use zn_engine_ctl::PendingIntegrationDialog;
use zn_sync::websync::zip::{ZipWriteEntry, is_zip, read_zip, write_zip_with_dos_time};
use zn_ui_chrome::{
    EDGE_CITE_HANDLE_H, EDGE_CITE_HANDLE_W, EDGE_CITE_SIDEBAR_W, EdgeCiteHandleView,
    EdgeCiteSidebarView, IntegrationDialogView, OverlayHostView,
};
use zn_ui_settings::SettingsView;
use zn_ui_state::{
    ActiveDialog, AppState, CiteEngine, CitePreviewSample, DocWatchMode, EDGE_CITE_SIDEBAR_MAX_W,
    EDGE_CITE_SIDEBAR_MIN_W, ItemSummary, MenuAction, ScanDocumentKind, UNIVERSAL_CITE_DIALOG_KIND,
    UniversalCiteFormat, default_scanned_output_path,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, read_watched_note};
use zn_ui_theme::bind_text_input_keys;

fn open_seeded_state(
    cx: &mut TestAppContext,
    label: &str,
) -> (Entity<AppState>, TempLibraryFixture, EnvIsolationGuard) {
    let fixture = TempLibraryFixture::seeded(label).expect("seeded temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    (state, fixture, env)
}

/// Run the app's event poll until the background document watcher has reported `done`.
fn wait_for_watch(
    state: &Entity<AppState>,
    vcx: &mut VisualTestContext,
    done: impl Fn(&AppState) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        state.update(vcx, |s, cx| s.poll_service_events(cx));
        if vcx.read(|cx| done(state.read(cx))) {
            return;
        }
        let status = vcx.read(|cx| state.read(cx).cite_watch_status.clone());
        assert!(std::time::Instant::now() < deadline, "still waiting: {status:#?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn draw_view<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    w: f32,
    h: f32,
) {
    let v = view.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(w), px(h)), move |_, _| {
        v.into_element()
    });
    vcx.run_until_parked();
}

fn click_selector<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    selector: &'static str,
    w: f32,
    h: f32,
) {
    draw_view(vcx, view, w, h);
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected element `{selector}` to be rendered"));
    vcx.simulate_click(bounds.center(), Modifiers::default());
    vcx.run_until_parked();
    draw_view(vcx, view, w, h);
}

/// Choose a format in the menu of the Citation Manager's window.
fn pick_format<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    selector: &'static str,
    w: f32,
    h: f32,
) {
    click_selector(vcx, view, "cite-picker-format-dropdown-btn", w, h);
    click_selector(vcx, view, selector, w, h);
}

#[gpui::test]
fn universal_picker_opens_without_lifting_main_window_and_cycles_all_five_formats(
    cx: &mut TestAppContext,
) {
    let (state, fixture, _env) = open_seeded_state(cx, "universal-picker-formats");
    let st = state.clone();
    let (picker, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));

    // Open Universal Floating Citation Picker: must not request main-window lift or open Settings.
    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);

    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(
            !s.pending_window_activate,
            "universal picker must not lift the main library window"
        );
        assert!(!s.settings_open);
        match &s.open_dialog {
            Some(ActiveDialog::IntegrationDialog(dlg)) => {
                assert_eq!(dlg.kind, UNIVERSAL_CITE_DIALOG_KIND);
            }
            other => panic!("expected universal IntegrationDialog, got {other:?}"),
        }
    });

    // The closed menu shows the format; open, it has all of them.
    click_selector(vcx, &picker, "cite-picker-format-dropdown-btn", 580., 560.);
    for sel in [
        "cite-picker-fmt-0",
        "cite-picker-fmt-1",
        "cite-picker-fmt-2",
        "cite-picker-fmt-3",
        "cite-picker-fmt-4",
        "cite-picker-fmt-5",
        "cite-picker-fmt-6",
    ] {
        assert!(vcx.debug_bounds(sel).is_some(), "missing format `{sel}`");
    }
    vcx.simulate_keystrokes("escape");
    draw_view(vcx, &picker, 580., 560.);
    assert!(
        vcx.read(|cx| state.read(cx).open_dialog.is_some()),
        "Escape closes the menu, not the window"
    );

    // Search for Patel's unique citation key (avoiding the unkeyed duplicate ITEM0008).
    vcx.simulate_input("patel2026foundation");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    assert_eq!(vcx.read(|cx| picker.read(cx).cluster_len()), 1);

    // Clear search, search for Smith, and add a second item to form a multi-item cluster.
    let picker_ref = picker.clone();
    vcx.update(|window, cx| {
        let fh = picker_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
    });
    vcx.simulate_keystrokes("cmd-a backspace");
    vcx.simulate_input("smith");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    assert_eq!(vcx.read(|cx| picker.read(cx).cluster_len()), 2);

    // Add a locator ("42") and toggle suppress-author on the active item (Smith).
    vcx.update(|window, cx| {
        let fh = picker_ref.read(cx).locator_focus_handle(cx);
        window.focus(&fh, cx);
    });
    vcx.simulate_input("42");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-suppress-author", 580., 560.);

    // Verify all 6 output modes via pill clicks and live preview output.
    // 0: Plain Text (default)
    pick_format(vcx, &picker, "cite-picker-fmt-0", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::PlainText
    );
    let plain_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("plain preview");
    assert!(plain_preview.contains("Plain text"), "{plain_preview}");

    // 1: Rich Citation (Formatted)
    pick_format(vcx, &picker, "cite-picker-fmt-1", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Formatted
    );
    let formatted_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("formatted preview");
    assert!(formatted_preview.contains("in-text"), "{formatted_preview}");

    // 2: Bibliography
    pick_format(vcx, &picker, "cite-picker-fmt-2", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Bibliography
    );
    let bib_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("bibliography preview");
    assert!(bib_preview.contains("bibliography"), "{bib_preview}");

    // 3: LaTeX
    pick_format(vcx, &picker, "cite-picker-fmt-3", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Latex
    );
    let latex_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("latex preview");
    assert!(
        latex_preview.contains("patel2026foundation")
            && latex_preview.contains("smith2026enhanced")
            && latex_preview.contains("p. 42"),
        "unexpected LaTeX preview: {latex_preview}"
    );

    // 4: Pandoc
    pick_format(vcx, &picker, "cite-picker-fmt-4", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Pandoc
    );
    let pandoc_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("pandoc preview");
    assert_eq!(
        pandoc_preview,
        "[@patel2026foundation; -@smith2026enhanced, p. 42]"
    );

    // 5: Scannable
    pick_format(vcx, &picker, "cite-picker-fmt-5", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Scannable
    );
    let scannable_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("scannable preview");
    assert!(
        scannable_preview.contains("#patel2026foundation")
            && scannable_preview.contains("-Smith")
            && scannable_preview.contains("p. 42")
            && scannable_preview.contains("#smith2026enhanced"),
        "unexpected Scannable preview: {scannable_preview}"
    );

    // Keyboard shortcut switching (`alt-4` -> LaTeX, `tab` -> Pandoc, `alt-6` -> Scannable).
    vcx.update(|window, cx| {
        let fh = picker_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
    });
    vcx.simulate_keystrokes("alt-4");
    draw_view(vcx, &picker, 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Latex
    );
    vcx.simulate_keystrokes("tab");
    draw_view(vcx, &picker, 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Pandoc
    );
    vcx.simulate_keystrokes("alt-6");
    draw_view(vcx, &picker, 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Scannable
    );

    // Verify last-used output format persisted to AppState and survives reopening prefs.
    assert_eq!(
        vcx.read(|cx| state.read(cx).universal_picker_last_format),
        Some(UniversalCiteFormat::Scannable)
    );
    let reopened = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert_eq!(
        reopened.universal_picker_last_format,
        Some(UniversalCiteFormat::Scannable)
    );
    assert_eq!(
        reopened.effective_universal_picker_format(),
        UniversalCiteFormat::Scannable
    );
}

#[gpui::test]
fn universal_picker_copies_plain_and_rich_html_flashes_and_auto_dismisses(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "universal-picker-rich-copy");
    let writes: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let writes_cb = Arc::clone(&writes);
    state.update(cx, |s, _| {
        s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
            writes_cb
                .lock()
                .unwrap()
                .push((plain.to_owned(), html.map(str::to_owned)));
            true
        }));
    });
    let last_write = || writes.lock().unwrap().last().cloned().expect("a clipboard write");

    let st = state.clone();
    let (picker, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));

    // 0. Default Plain Text citation writes plain text only (no rich HTML or #zn-cite anchor).
    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::PlainText
    );
    vcx.simulate_input("patel");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    click_selector(vcx, &picker, "cite-picker-copy-btn", 580., 560.);
    let (default_plain, default_html) = last_write();
    assert!(
        default_plain.contains("Patel") && default_plain.contains("2026"),
        "unexpected default plain citation: {default_plain}"
    );
    assert_eq!(
        default_html, None,
        "default PlainText citation must NOT write rich HTML to the clipboard"
    );
    vcx.executor().advance_clock(Duration::from_millis(400));
    vcx.run_until_parked();

    // 1. Copy Rich Citation (plain + rich HTML).
    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);
    vcx.simulate_input("patel");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    pick_format(vcx, &picker, "cite-picker-fmt-1", 580., 560.);
    click_selector(vcx, &picker, "cite-picker-copy-btn", 580., 560.);

    // Brief confirmation flash appears right after copy.
    assert!(
        vcx.debug_bounds("universal-copied-flash").is_some(),
        "expected copied confirmation flash banner"
    );
    let (rich_plain, rich_html) = last_write();
    assert!(
        rich_plain.contains("Patel") && rich_plain.contains("2026") && !rich_plain.contains('<'),
        "unexpected plain formatted citation: {rich_plain}"
    );
    let rich_html = rich_html.expect("a rich citation is copied with its HTML");
    assert_eq!(rich_html.matches("<a ").count(), 1, "one link per citation: {rich_html}");
    assert!(
        vcx.read_from_clipboard().is_none(),
        "a second, plain-text copy would replace the rich one"
    );

    // After the brief flash window (~320ms), the picker auto-dismisses cleanly.
    vcx.executor().advance_clock(Duration::from_millis(400));
    vcx.run_until_parked();
    assert!(
        vcx.read(|cx| state.read(cx).open_dialog.is_none()),
        "universal picker should dismiss cleanly after copy flash"
    );

    // 2. Copy Bibliography entry (plain + rich HTML with journal italics).
    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);
    vcx.simulate_input("patel");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    pick_format(vcx, &picker, "cite-picker-fmt-2", 580., 560.);
    click_selector(vcx, &picker, "cite-picker-copy-btn", 580., 560.);

    let (bib_plain, bib_html) = last_write();
    assert!(
        bib_plain.contains("Diagnostic accuracy of foundation models"),
        "unexpected bibliography plain text: {bib_plain}"
    );
    let bib_html = bib_html.expect("a bibliography is copied with its HTML");
    assert!(
        bib_html.contains("<i>") || bib_html.contains("Lancet"),
        "expected rich HTML bibliography: {bib_html}"
    );
}

#[gpui::test]
fn picker_starts_with_the_format_of_the_app_and_remembers_another_choice_for_it(
    cx: &mut TestAppContext,
) {
    let (state, fixture, _env) = open_seeded_state(cx, "universal-picker-source-app");
    let front: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let front_cb = Arc::clone(&front);
    state.update(cx, |s, cx| {
        s.set_foreground_app_fn(Arc::new(move || front_cb.lock().unwrap().clone()));
        s.set_universal_picker_last_format(UniversalCiteFormat::PlainText, cx);
    });
    let st = state.clone();
    let (picker, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));

    // Open the picker from `app`, look at the format it starts with, and close it again.
    let mut cite_from = |app: Option<&str>, pick: Option<UniversalCiteFormat>| {
        *front.lock().unwrap() = app.map(str::to_owned);
        state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
        draw_view(vcx, &picker, 580., 560.);
        let format = vcx.read(|cx| picker.read(cx).universal_format());
        if let Some(pick) = pick {
            picker.update(vcx, |view, cx| view.set_universal_format(pick, cx));
        }
        picker.update(vcx, |view, cx| view.close_dialog(cx));
        vcx.run_until_parked();
        format
    };

    use UniversalCiteFormat::{Formatted, Latex, Pandoc, PlainText};
    assert_eq!(cite_from(Some("obsidian"), None), Pandoc);
    assert_eq!(cite_from(Some("texstudio"), None), Latex);
    assert_eq!(cite_from(Some("winword"), None), Formatted);
    assert_eq!(
        cite_from(None, None),
        PlainText,
        "formats chosen by Zinc must not count as the last one the user picked"
    );

    assert_eq!(cite_from(Some("obsidian"), Some(Formatted)), Pandoc);
    assert_eq!(cite_from(Some("obsidian"), None), Formatted);
    assert_eq!(cite_from(Some("texstudio"), None), Latex, "other apps keep their own");
    assert_eq!(cite_from(Some("code"), Some(Latex)), Formatted, "unknown app: last format picked");
    assert_eq!(cite_from(Some("winword"), Some(PlainText)), Formatted);
    assert_eq!(cite_from(Some("code"), None), Latex, "an app Zinc does not know is remembered");

    let reopened = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    let remembered: Vec<_> = reopened
        .universal_picker_app_formats
        .iter()
        .map(|(app, format)| (app.as_str(), *format))
        .collect();
    assert_eq!(
        remembered,
        [("code", Latex), ("obsidian", Formatted), ("winword", PlainText)]
    );
}

#[gpui::test]
fn picker_opened_alone_finds_every_item_gives_it_a_key_and_leaves_the_ports_free(
    cx: &mut TestAppContext,
) {
    let (_state, fixture, _env) = open_seeded_state(cx, "universal-picker-alone");
    let db_path = fixture.db_path_str().unwrap().to_owned();
    // More items than the first page holds, saved without Zinc's window ever giving them keys.
    {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_existing(&db_path)
            .expect("open library");
        for n in 0..90 {
            let item = json!({
                "itemType": "book",
                "title": format!("Filler volume {n}"),
                "creators": [{ "creatorType": "author", "lastName": format!("Filler{n}") }],
                "date": "2025",
            });
            zn_db::db::items::create_item(
                &db,
                item.as_object().unwrap(),
                None,
                Default::default(),
            )
            .expect("create item");
        }
        let last = json!({
            "itemType": "book",
            "title": "Zythology for beginners",
            "creators": [{ "creatorType": "author", "lastName": "Zymurgist" }],
            "date": "1901",
        });
        zn_db::db::items::create_item(&db, last.as_object().unwrap(), None, Default::default())
            .expect("create item");
    }

    let state = cx.new(|_| AppState::open_for_picker(Some(db_path)).expect("open for picker"));
    state.update(cx, |s, cx| {
        s.set_universal_picker_last_format(UniversalCiteFormat::Pandoc, cx);
        s.open_universal_cite_picker(cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while cx.read(|cx| state.read(cx).has_pending_startup_work())
        && std::time::Instant::now() < deadline
    {
        state.update(cx, |s, cx| s.poll_picker(cx));
        std::thread::sleep(Duration::from_millis(10));
    }

    let st = state.clone();
    let (picker, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
    draw_view(vcx, &picker, 580., 560.);
    vcx.simulate_input("zythology");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);

    let copied = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("the oldest item can be found and copied");
    assert!(
        copied.to_lowercase().starts_with("[@zymurgist"),
        "expected a citation key, not Zotero's item key: {copied}"
    );
    vcx.read(|cx| {
        let status = &state.read(cx).service_status;
        assert!(!status.connector_running && !status.word_processor_running);
        assert_eq!(status.api_port, 0, "the engine needs the port the picker would hold");
    });
}

#[gpui::test]
fn universal_picker_renders_embedded_in_overlay_host_and_copies_pandoc(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "universal-picker-overlay");
    let writes: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let writes_cb = Arc::clone(&writes);
    state.update(cx, |s, _| {
        s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
            writes_cb
                .lock()
                .unwrap()
                .push((plain.to_owned(), html.map(str::to_owned)));
            true
        }));
    });

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    // Trigger via MenuAction (Tools > Citation Manager…).
    state.update(vcx, |s, cx| {
        s.run_menu_action(MenuAction::OpenUniversalCitePicker, cx)
    });
    draw_view(vcx, &overlay, 1024., 760.);

    pick_format(vcx, &overlay, "cite-picker-fmt-4", 1024., 760.);
    vcx.simulate_input("patel2026foundation");
    draw_view(vcx, &overlay, 1024., 760.);
    click_selector(vcx, &overlay, "integration-result-0", 1024., 760.);
    click_selector(vcx, &overlay, "cite-picker-copy-btn", 1024., 760.);

    assert_eq!(
        writes.lock().unwrap().last(),
        Some(&("[@patel2026foundation]".to_owned(), None)),
        "a Pandoc citation is copied as plain text only"
    );
}

#[gpui::test]
fn document_scanner_modal_opens_from_menu_previews_and_exports_markdown(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "doc-scanner-md");
    let input_path = fixture.dir.join("manuscript.md");
    let source_md = "\
# Clinical Draft

Radiology foundation models improve calibration [@patel2026foundation, p. 220].
Perioperative recovery pathways reduce stay {Smith, 2026 #smith2026enhanced}.
Unknown marker stays preserved [@missing_citekey_999].

## References

<!-- ZINC_BIBLIOGRAPHY -->
";
    fs::write(&input_path, source_md).expect("write source markdown");

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    // Open via MenuAction::OpenDocumentScanner (Tools / File menu).
    state.update(vcx, |s, cx| {
        s.run_menu_action(MenuAction::OpenDocumentScanner, cx)
    });
    draw_view(vcx, &overlay, 1024., 760.);

    assert!(vcx.read(|cx| matches!(
        state.read(cx).open_dialog,
        Some(ActiveDialog::DocumentScanner)
    )));
    assert!(vcx.debug_bounds("doc-scanner-dialog").is_some());
    assert!(vcx.debug_bounds("doc-scan-path-input").is_some());

    // Paste input file path into the auto-focused path box (safe across Windows/macOS/Linux paths).
    let path_str = input_path.to_string_lossy().into_owned();
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str)));
    vcx.simulate_keystrokes("ctrl-v");
    draw_view(vcx, &overlay, 1024., 760.);

    // Scan preview: verifies matched and unmatched rows render.
    click_selector(vcx, &overlay, "doc-scan-preview", 1024., 760.);
    assert!(
        vcx.debug_bounds("doc-scan-summary").is_some(),
        "expected scan summary line"
    );
    assert!(vcx.debug_bounds("doc-scan-row-0").is_some());
    assert!(vcx.debug_bounds("doc-scan-row-1").is_some());
    assert!(vcx.debug_bounds("doc-scan-row-2").is_some());

    // Verify preview counts via AppState helper as well.
    let preview = vcx.read(|cx| {
        state
            .read(cx)
            .preview_document_scan(source_md, Some(&input_path))
    });
    assert_eq!(preview.total_clusters, 3);
    assert_eq!(preview.matched_clusters, 2);
    assert_eq!(preview.unmatched_markers.len(), 1);
    assert_eq!(preview.unmatched_markers[0].query, "missing_citekey_999");

    // Export formatted document.
    click_selector(vcx, &overlay, "doc-scan-export", 1024., 760.);

    let expected_out = default_scanned_output_path(&input_path);
    assert!(
        expected_out.is_file(),
        "expected formatted output at {}",
        expected_out.display()
    );
    // Original source file must never be overwritten.
    assert_eq!(
        fs::read_to_string(&input_path).expect("read original"),
        source_md
    );

    let exported = fs::read_to_string(&expected_out).expect("read exported md");
    assert!(
        exported.contains("Patel") && exported.contains("220"),
        "expected formatted Patel citation with locator: {exported}"
    );
    assert!(
        exported.contains("Smith"),
        "expected formatted Smith citation: {exported}"
    );
    assert!(
        exported.contains("[@missing_citekey_999]"),
        "unmatched marker must remain untouched: {exported}"
    );
    assert!(
        !exported.contains("<!-- ZINC_BIBLIOGRAPHY -->"),
        "placeholder should be replaced: {exported}"
    );
    assert!(
        exported.contains("Diagnostic accuracy of foundation models")
            && exported.contains("Enhanced recovery after surgery"),
        "expected formatted bibliography entries: {exported}"
    );

    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(s.open_dialog.is_none(), "modal closes after export");
        assert_eq!(
            s.toasts.last().map(|t| t.title.as_str()),
            Some("Document citations formatted")
        );
    });
}

#[gpui::test]
fn document_scanner_modal_exports_rtf_with_italics_and_preserves_source(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "doc-scanner-rtf");
    let input_path = fixture.dir.join("manuscript.rtf");
    let source_rtf = "{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Times New Roman;}}\n\
\\pard Findings \\{Patel, 2026 #patel2026foundation\\} and [@smith2026enhanced].\\par\n}";
    fs::write(&input_path, source_rtf).expect("write source rtf");

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    state.update(vcx, |s, cx| {
        s.run_menu_action(MenuAction::OpenDocumentScanner, cx)
    });
    draw_view(vcx, &overlay, 1024., 760.);

    let path_str = input_path.to_string_lossy().into_owned();
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str)));
    vcx.simulate_keystrokes("ctrl-v");
    draw_view(vcx, &overlay, 1024., 760.);

    // Ensure APA style pill is selected, scan preview, then export.
    click_selector(vcx, &overlay, "doc-scan-style-0", 1024., 760.);
    click_selector(vcx, &overlay, "doc-scan-preview", 1024., 760.);
    assert!(vcx.debug_bounds("doc-scan-row-0").is_some());
    assert!(vcx.debug_bounds("doc-scan-row-1").is_some());
    click_selector(vcx, &overlay, "doc-scan-export", 1024., 760.);

    let expected_out = default_scanned_output_path(&input_path);
    assert!(expected_out.is_file(), "expected exported RTF file");
    assert_eq!(
        fs::read_to_string(&input_path).expect("read original rtf"),
        source_rtf
    );

    let exported = fs::read_to_string(&expected_out).expect("read exported rtf");
    assert!(exported.starts_with("{\\rtf1\\ansi\\deff0{\\fonttbl"));
    assert!(exported.ends_with('}'));
    assert!(
        exported.contains("Patel") && exported.contains("Smith"),
        "expected formatted citations in RTF: {exported}"
    );
    assert!(
        exported.contains("{\\i "),
        "expected rich-text RTF italics in bibliography: {exported}"
    );
    assert!(
        exported.contains("References"),
        "expected appended RTF bibliography heading: {exported}"
    );
}

#[gpui::test]
fn settings_cite_view_renders_and_searches_universal_citation_picker_controls(
    cx: &mut TestAppContext,
) {
    let (state, fixture, _env) = open_seeded_state(cx, "settings-universal-cite");
    let st = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));

    // Open Settings > Citations and verify all Universal Citation Picker controls render.
    state.update(vcx, |s, cx| s.open_settings(Some("cite"), cx));
    draw_view(vcx, &settings, 1280., 2200.);

    for sel in [
        "settings-cite-universal-hotkey-enabled",
        "settings-cite-universal-open-now",
        "settings-cite-universal-hk-preset-0",
        "settings-cite-universal-fmt-0",
        "settings-cite-universal-fmt-4",
        "settings-cite-universal-latex-0",
        "settings-cite-universal-latex-1",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "expected Settings > Citations control `{sel}` to render"
        );
    }

    // Filter to "universal" so all four Universal Citation Picker rows sit cleanly inside
    // the default 1024x768 test window viewport before clicking them.
    state.update(vcx, |s, cx| {
        s.settings_query = "universal".into();
        cx.notify();
    });
    draw_view(vcx, &settings, 1024., 760.);

    // Mutate settings through real UI clicks: default format -> Pandoc, LaTeX -> \parencite,
    // toggle global hotkey off.
    click_selector(vcx, &settings, "settings-cite-universal-fmt-4", 1024., 760.);
    click_selector(
        vcx,
        &settings,
        "settings-cite-universal-latex-1",
        1024.,
        760.,
    );
    click_selector(
        vcx,
        &settings,
        "settings-cite-universal-hotkey-enabled",
        1024.,
        760.,
    );

    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(!s.universal_picker_hotkey_enabled);
        assert_eq!(
            s.universal_picker_default_format,
            UniversalCiteFormat::Pandoc
        );
        assert_eq!(s.universal_picker_latex_command, "\\parencite");
    });

    // Verify all settings survive reopening the library.
    let reopened = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert!(!reopened.universal_picker_hotkey_enabled);
    assert_eq!(
        reopened.universal_picker_default_format,
        UniversalCiteFormat::Pandoc
    );
    assert_eq!(reopened.universal_picker_latex_command, "\\parencite");

    // Verify discoverability via Settings search queries ("universal", "SmartCite", "hotkey").
    for query in ["universal", "SmartCite", "hotkey"] {
        state.update(vcx, |s, cx| {
            s.settings_query = query.to_owned();
            cx.notify();
        });
        draw_view(vcx, &settings, 1024., 760.);
        assert!(
            vcx.debug_bounds("settings-cite-universal-hotkey-enabled")
                .is_some(),
            "Settings search for {query:?} must surface Universal Citation Picker controls"
        );
    }
}

#[gpui::test]
fn universal_picker_pin_keeps_picker_open_after_copy(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "universal-picker-pin");
    let st = state.clone();
    let (picker, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));

    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);

    assert!(!vcx.read(|cx| state.read(cx).universal_picker_pinned));
    assert!(
        vcx.debug_bounds("cite-picker-pin-btn").is_some(),
        "expected pin toggle button in universal picker"
    );
    assert!(
        vcx.debug_bounds("cite-picker-edge-sidebar-btn").is_some(),
        "expected docked edge-sidebar button in universal picker"
    );

    // Pin the universal citation picker and verify preference persistence.
    click_selector(vcx, &picker, "cite-picker-pin-btn", 580., 560.);
    assert!(vcx.read(|cx| state.read(cx).universal_picker_pinned));
    let reopened = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert!(reopened.universal_picker_pinned);

    // Search for Patel, select Pandoc output, and copy while pinned.
    let picker_ref = picker.clone();
    vcx.update(|window, cx| {
        let fh = picker_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
    });
    vcx.simulate_input("patel2026foundation");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    pick_format(vcx, &picker, "cite-picker-fmt-4", 580., 560.);
    click_selector(vcx, &picker, "cite-picker-copy-btn", 580., 560.);

    let copied = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("expected copied citation on clipboard");
    assert_eq!(copied, "[@patel2026foundation]");

    // Advance well past the normal auto-dismiss flash window: pinned picker stays open.
    vcx.executor().advance_clock(Duration::from_millis(800));
    vcx.run_until_parked();
    draw_view(vcx, &picker, 580., 560.);
    vcx.read(|cx| match &state.read(cx).open_dialog {
        Some(ActiveDialog::IntegrationDialog(dlg)) => {
            assert_eq!(dlg.kind, UNIVERSAL_CITE_DIALOG_KIND);
        }
        other => panic!("pinned universal picker must remain open after copy, got {other:?}"),
    });

    // Unpin, ensure a citation is queued, copy again, and verify auto-dismiss resumes.
    click_selector(vcx, &picker, "cite-picker-pin-btn", 580., 560.);
    assert!(!vcx.read(|cx| state.read(cx).universal_picker_pinned));
    if vcx.read(|cx| picker.read(cx).cluster_len()) == 0 {
        vcx.update(|window, cx| {
            let fh = picker_ref.read(cx).input_focus_handle(cx);
            window.focus(&fh, cx);
        });
        vcx.simulate_input("smith");
        draw_view(vcx, &picker, 580., 560.);
        click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    }
    click_selector(vcx, &picker, "cite-picker-copy-btn", 580., 560.);
    vcx.executor().advance_clock(Duration::from_millis(800));
    vcx.run_until_parked();
    assert!(
        vcx.read(|cx| state.read(cx).open_dialog.is_none()),
        "unpinned universal picker must auto-dismiss after copy"
    );

    // Reopen and verify the docked edge-sidebar button enables and expands the edge sidebar.
    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "cite-picker-edge-sidebar-btn", 580., 560.);
    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(s.universal_picker_edge_tab_enabled);
        assert!(s.edge_cite_sidebar_open);
    });
}

#[gpui::test]
fn edge_cite_handle_expands_sidebar_copies_and_respects_pin(cx: &mut TestAppContext) {
    assert!(EDGE_CITE_HANDLE_W > 0.0 && EDGE_CITE_HANDLE_H > 0.0 && EDGE_CITE_SIDEBAR_W > 0.0);

    let (state, fixture, _env) = open_seeded_state(cx, "edge-cite-sidebar");
    state.update(cx, |s, cx| {
        s.set_universal_picker_default_format(UniversalCiteFormat::Pandoc, cx);
        s.set_universal_picker_edge_tab_enabled(true, cx);
    });
    cx.run_until_parked();

    let reopened_enabled = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert!(reopened_enabled.universal_picker_edge_tab_enabled);

    // Verify Settings > Citations exposes the docked edge-tab control.
    {
        let st = state.clone();
        let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
        state.update(vcx, |s, cx| s.open_settings(Some("cite"), cx));
        draw_view(vcx, &settings, 1280., 2400.);
        assert!(
            vcx.debug_bounds("settings-cite-edge-tab").is_some(),
            "expected Settings > Citations edge-tab toggle to render"
        );
    }

    // 1. Clicking the docked right-edge handle expands the sidebar.
    {
        let st = state.clone();
        let (handle_view, vcx) = cx.add_window_view(move |_, cx| EdgeCiteHandleView::new(st, cx));
        assert!(!vcx.read(|cx| state.read(cx).edge_cite_sidebar_open));
        draw_view(vcx, &handle_view, EDGE_CITE_HANDLE_W, EDGE_CITE_HANDLE_H);
        assert!(
            vcx.debug_bounds("edge-cite-handle-tab").is_some(),
            "expected edge handle tab element"
        );
        click_selector(
            vcx,
            &handle_view,
            "edge-cite-handle-tab",
            EDGE_CITE_HANDLE_W,
            EDGE_CITE_HANDLE_H,
        );
        assert!(
            vcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
            "clicking edge handle must expand the citation sidebar"
        );
    }

    // 2. Sidebar searches, copies, respects pin, collapses to handle, and disables cleanly.
    {
        let st = state.clone();
        let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

        for sel in [
            "edge-cite-collapse-btn",
            "edge-cite-pin-btn",
            "edge-cite-disable-btn",
            "edge-cite-copy-btn",
        ] {
            assert!(
                vcx.debug_bounds(sel).is_some(),
                "expected edge sidebar control `{sel}` to render"
            );
        }
        assert_eq!(
            vcx.read(|cx| sidebar.read(cx).format_for_test()),
            UniversalCiteFormat::Pandoc
        );

        let sidebar_ref = sidebar.clone();
        vcx.update(|window, cx| {
            let fh = sidebar_ref.read(cx).input_focus_handle(cx);
            window.focus(&fh, cx);
            sidebar_ref.update(cx, |v, cx| {
                v.set_search_query_for_test("patel2026foundation", window, cx);
            });
        });
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

        // Pin the sidebar, copy the matched citation, and verify it stays expanded.
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-pin-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        assert!(vcx.read(|cx| state.read(cx).universal_picker_pinned));

        click_selector(
            vcx,
            &sidebar,
            "edge-cite-copy-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        let last_copied = vcx
            .read(|cx| {
                sidebar
                    .read(cx)
                    .last_copied_for_test()
                    .map(|s| s.to_string())
            })
            .expect("expected last_copied_for_test after copy");
        assert!(
            last_copied.contains("patel2026foundation") || last_copied.contains("Patel"),
            "unexpected sidebar last_copied output: {last_copied}"
        );
        let clip = vcx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .expect("expected clipboard citation after edge sidebar copy");
        assert!(
            clip.contains("patel2026foundation") || clip.contains("Patel"),
            "unexpected clipboard citation: {clip}"
        );

        vcx.executor().advance_clock(Duration::from_millis(800));
        vcx.run_until_parked();
        assert!(
            vcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
            "pinned edge sidebar must remain open after copy"
        );

        // Collapse returns to the edge handle without disabling the edge tab.
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-collapse-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        vcx.read(|cx| {
            let s = state.read(cx);
            assert!(!s.edge_cite_sidebar_open);
            assert!(s.universal_picker_edge_tab_enabled);
        });

        // Re-expand via toggle, unpin, and disable the edge panel completely.
        state.update(vcx, |s, cx| s.toggle_edge_cite_sidebar(cx));
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
        assert!(vcx.read(|cx| state.read(cx).edge_cite_sidebar_open));

        click_selector(
            vcx,
            &sidebar,
            "edge-cite-pin-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        assert!(!vcx.read(|cx| state.read(cx).universal_picker_pinned));

        click_selector(
            vcx,
            &sidebar,
            "edge-cite-disable-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        vcx.read(|cx| {
            let s = state.read(cx);
            assert!(!s.universal_picker_edge_tab_enabled);
            assert!(!s.edge_cite_sidebar_open);
        });
    }

    let reopened_disabled = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert!(!reopened_disabled.universal_picker_edge_tab_enabled);
}

#[gpui::test]
fn edge_cite_sidebar_collapses_on_click_away_unless_pinned(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "edge-cite-click-away");
    state.update(cx, |s, cx| s.set_edge_cite_sidebar_open(true, cx));
    let st = state.clone();
    let (_sidebar, vcx) = cx.add_window_view(move |window, cx| {
        let mut view = EdgeCiteSidebarView::new(st, cx);
        view.collapse_on_click_away(window, cx);
        view
    });
    let is_open =
        |vcx: &mut gpui::VisualTestContext| vcx.read(|cx| state.read(cx).edge_cite_sidebar_open);

    for (pinned, stays_open) in [(true, true), (false, false)] {
        state.update(vcx, |s, cx| s.set_universal_picker_pinned(pinned, cx));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        assert!(is_open(vcx), "using the sidebar must not close it");
        vcx.deactivate_window();
        vcx.run_until_parked();
        assert_eq!(is_open(vcx), stays_open, "pinned: {pinned}");
    }
}

const VALID_DOS_DATE_1980: u16 = 0x0021;

fn build_test_odt_bytes(content_xml: &str, styles_xml: &str, manifest_xml: &str) -> Vec<u8> {
    write_zip_with_dos_time(
        &[
            ZipWriteEntry {
                name: "mimetype",
                data: b"application/vnd.oasis.opendocument.text",
                deflate: false,
            },
            ZipWriteEntry {
                name: "META-INF/manifest.xml",
                data: manifest_xml.as_bytes(),
                deflate: false,
            },
            ZipWriteEntry {
                name: "styles.xml",
                data: styles_xml.as_bytes(),
                deflate: false,
            },
            ZipWriteEntry {
                name: "content.xml",
                data: content_xml.as_bytes(),
                deflate: false,
            },
        ],
        0,
        VALID_DOS_DATE_1980,
        true,
    )
    .expect("build spec-valid .odt ZIP archive")
}

fn build_test_docx_bytes(
    document_xml: &str,
    styles_xml: &str,
    comments_xml: &str,
    content_types_xml: &str,
    rels_xml: &str,
) -> Vec<u8> {
    write_zip_with_dos_time(
        &[
            ZipWriteEntry {
                name: "[Content_Types].xml",
                data: content_types_xml.as_bytes(),
                deflate: false,
            },
            ZipWriteEntry {
                name: "_rels/.rels",
                data: rels_xml.as_bytes(),
                deflate: false,
            },
            ZipWriteEntry {
                name: "word/styles.xml",
                data: styles_xml.as_bytes(),
                deflate: false,
            },
            ZipWriteEntry {
                name: "word/comments.xml",
                data: comments_xml.as_bytes(),
                deflate: false,
            },
            ZipWriteEntry {
                name: "word/document.xml",
                data: document_xml.as_bytes(),
                deflate: false,
            },
        ],
        0,
        VALID_DOS_DATE_1980,
        true,
    )
    .expect("build spec-valid .docx ZIP archive")
}

fn read_zip_entry_utf8(bytes: &[u8], entry_name: &str) -> String {
    let entries = read_zip(bytes).expect("read ZIP archive entries");
    let found = entries
        .into_iter()
        .find(|entry| entry.name == entry_name)
        .unwrap_or_else(|| panic!("expected ZIP entry `{entry_name}`"));
    String::from_utf8(found.data)
        .unwrap_or_else(|err| panic!("ZIP entry `{entry_name}` must be valid UTF-8: {err}"))
}

fn assert_odt_mimetype_first_uncompressed(bytes: &[u8]) {
    assert!(is_zip(bytes), "expected valid ZIP signature");
    assert!(
        bytes.len() >= 38,
        "ODT archive too short for local file header: {} bytes",
        bytes.len()
    );
    let compression_method = u16::from_le_bytes([bytes[8], bytes[9]]);
    assert_eq!(
        compression_method, 0,
        "ODF spec requires first entry `mimetype` to be stored uncompressed (method 0)"
    );
    let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
    assert_eq!(name_len, "mimetype".len());
    assert_eq!(&bytes[30..30 + name_len], b"mimetype");

    let entries = read_zip(bytes).expect("parse exported .odt ZIP");
    assert_eq!(entries.first().map(|e| e.name.as_str()), Some("mimetype"));
    assert_eq!(
        entries[0].data.as_slice(),
        b"application/vnd.oasis.opendocument.text"
    );
}

#[gpui::test]
fn edge_sidebar_and_picker_refresh_rich_html_for_browser_and_google_docs(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "edge-browser-gdocs-refresh");
    let mock_clipboard: Arc<Mutex<(Option<String>, Option<String>)>> =
        Arc::new(Mutex::new((None, None)));
    let writer_clip = Arc::clone(&mock_clipboard);
    let reader_clip = Arc::clone(&mock_clipboard);

    state.update(cx, |s, cx| {
        s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
            *writer_clip.lock().unwrap() = (Some(plain.to_owned()), html.map(str::to_owned));
            true
        }));
        s.set_rich_clipboard_reader(Arc::new(move || reader_clip.lock().unwrap().clone()));
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    {
        let st = state.clone();
        let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

        // Switch to Rich Citation (rich HTML + plain text) mode via the Format dropdown.
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-format-dropdown-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        click_selector(vcx, &sidebar, "edge-cite-fmt-1", EDGE_CITE_SIDEBAR_W, 720.);
        assert_eq!(
            vcx.read(|cx| sidebar.read(cx).format_for_test()),
            UniversalCiteFormat::Formatted
        );

        // Copy citation 1 (`smith2026enhanced`).
        let sidebar_ref = sidebar.clone();
        vcx.update(|window, cx| {
            let fh = sidebar_ref.read(cx).input_focus_handle(cx);
            window.focus(&fh, cx);
            sidebar_ref.update(cx, |v, cx| {
                v.set_search_query_for_test("smith2026enhanced", window, cx);
            });
        });
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-copy-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        let (p1, h1) = mock_clipboard.lock().unwrap().clone();
        let plain_1 = p1.expect("first copy plain text");
        let html_1 = h1.expect("first copy rich HTML");
        assert!(
            plain_1.contains("Smith") && plain_1.contains("2026"),
            "unexpected first plain citation: {plain_1}"
        );
        assert!(
            !plain_1.contains("#zn-cite:"),
            "plain text must not leak anchor metadata: {plain_1}"
        );
        assert!(
            html_1.contains(r##"<a href="#zn-cite:v1:"##) && html_1.contains("smith2026enhanced"),
            "expected #zn-cite:v1 anchor in first HTML copy: {html_1}"
        );

        // Copy citation 2 (`patel2026foundation`).
        vcx.update(|window, cx| {
            let fh = sidebar_ref.read(cx).input_focus_handle(cx);
            window.focus(&fh, cx);
            sidebar_ref.update(cx, |v, cx| {
                v.set_search_query_for_test("patel2026foundation", window, cx);
            });
        });
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-copy-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        let (p2, h2) = mock_clipboard.lock().unwrap().clone();
        let plain_2 = p2.expect("second copy plain text");
        let html_2 = h2.expect("second copy rich HTML");
        assert!(
            plain_2.contains("Patel") && plain_2.contains("2026"),
            "unexpected second plain citation: {plain_2}"
        );
        assert!(
            !plain_2.contains("#zn-cite:"),
            "plain text must not leak anchor metadata: {plain_2}"
        );
        assert!(
            html_2.contains(r##"<a href="#zn-cite:v1:"##) && html_2.contains("patel2026foundation"),
            "expected #zn-cite:v1 anchor in second HTML copy: {html_2}"
        );

        // Simulate a Google Docs HTML document where Google Docs prepended a full document URL
        // before `#zn-cite:v1:...` AND the user reordered citation 2 (Patel) before citation 1 (Smith).
        let gdocs_cite_2 = html_2.replace(
            r##"href="#zn-cite:v1:"##,
            r#"href="https://docs.google.com/document/d/demo123/edit#zn-cite:v1:"#,
        );
        let gdocs_cite_1 = html_1.replace(
            r##"href="#zn-cite:v1:"##,
            r#"href="https://docs.google.com/document/d/demo123/edit#zn-cite:v1:"#,
        );
        assert!(
            gdocs_cite_2.contains("https://docs.google.com/document/d/demo123/edit#zn-cite:v1:")
        );
        assert!(
            gdocs_cite_1.contains("https://docs.google.com/document/d/demo123/edit#zn-cite:v1:")
        );

        let gdocs_html = format!(
            "<p><b>Radiology calibration:</b> multi-centre accuracy {gdocs_cite_2}.</p>\n\
             <p><b>Surgical pathway:</b> enhanced recovery {gdocs_cite_1}.</p>"
        );
        let gdocs_plain = format!(
            "Radiology calibration: multi-centre accuracy {plain_2}.\n\n\
             Surgical pathway: enhanced recovery {plain_1}."
        );
        *mock_clipboard.lock().unwrap() = (Some(gdocs_plain), Some(gdocs_html));

        // Switch style to Vancouver (numeric citation-sequence: `(1)`, `(2)`) and click Refresh.
        state.update(vcx, |s, cx| {
            s.cite_style = "vancouver".into();
            cx.notify();
        });
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-refresh-clipboard-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );
        vcx.run_until_parked();

        let (refreshed_plain, refreshed_html) = mock_clipboard.lock().unwrap().clone();
        let refreshed_plain = refreshed_plain.expect("refreshed Vancouver plain clipboard");
        let refreshed_html = refreshed_html.expect("refreshed Vancouver HTML clipboard");

        // Vancouver numbers `(1)` before `(2)` matching NEW order (Patel first, Smith second),
        // preserves `#zn-cite:v1:` anchors, and emits the `data-zn-bib="1"` bibliography.
        let html_1_pos = refreshed_html
            .find("(1)")
            .unwrap_or_else(|| panic!("expected Vancouver (1) in HTML: {refreshed_html}"));
        let html_2_pos = refreshed_html
            .find("(2)")
            .unwrap_or_else(|| panic!("expected Vancouver (2) in HTML: {refreshed_html}"));
        assert!(
            html_1_pos < html_2_pos,
            "expected (1) before (2) in HTML: {refreshed_html}"
        );
        let patel_anchor = refreshed_html
            .find("#zn-cite:v1:patel2026foundation")
            .unwrap_or_else(|| panic!("missing Patel anchor in HTML: {refreshed_html}"));
        let smith_anchor = refreshed_html
            .find("#zn-cite:v1:smith2026enhanced")
            .unwrap_or_else(|| panic!("missing Smith anchor in HTML: {refreshed_html}"));
        assert!(
            patel_anchor < smith_anchor,
            "expected Patel anchor before Smith anchor after reorder: {refreshed_html}"
        );
        assert!(
            refreshed_html.contains(r#"data-zn-bib="1""#),
            "expected data-zn-bib wrapper in refreshed HTML: {refreshed_html}"
        );
        let html_bib_pos = refreshed_html
            .find(r#"data-zn-bib="1""#)
            .expect("data-zn-bib position");
        let html_bib = &refreshed_html[html_bib_pos..];
        let bib_patel = html_bib
            .find("Diagnostic accuracy of foundation models")
            .unwrap_or_else(|| panic!("missing Patel entry in Vancouver HTML bib: {html_bib}"));
        let bib_smith = html_bib
            .find("Enhanced recovery after surgery")
            .unwrap_or_else(|| panic!("missing Smith entry in Vancouver HTML bib: {html_bib}"));
        assert!(
            bib_patel < bib_smith,
            "expected Patel before Smith in Vancouver HTML bibliography: {html_bib}"
        );

        // Plain text matches Vancouver `(1)`, `(2)`, references list, and contains zero raw HTML.
        let plain_1_pos = refreshed_plain
            .find("(1)")
            .unwrap_or_else(|| panic!("expected (1) in plain text: {refreshed_plain}"));
        let plain_2_pos = refreshed_plain
            .find("(2)")
            .unwrap_or_else(|| panic!("expected (2) in plain text: {refreshed_plain}"));
        assert!(plain_1_pos < plain_2_pos, "plain: {refreshed_plain}");
        assert!(
            refreshed_plain.contains("--- References ---"),
            "expected plain bibliography header: {refreshed_plain}"
        );
        assert!(
            !refreshed_plain.contains("<a")
                && !refreshed_plain.contains("<div")
                && !refreshed_plain.contains("<p>"),
            "plain text must contain zero raw HTML tags: {refreshed_plain}"
        );
        let gpui_clip = vcx.read_from_clipboard().and_then(|c| c.text());
        assert_ne!(
            gpui_clip,
            Some(refreshed_plain),
            "a second, plain-text copy would replace the refreshed rich text"
        );
    }

    // Also open IntegrationDialogView in Universal mode, verify `cite-picker-refresh-clipboard-btn`
    // renders, switch style to IEEE (`[1]`, `[2]`), and click it to restyle in-place without
    // duplicating the bibliography.
    {
        let st = state.clone();
        let (picker, vcx) =
            cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
        state.update(vcx, |s, cx| {
            s.cite_style = "ieee".into();
            s.open_universal_cite_picker(cx);
        });
        draw_view(vcx, &picker, 640., 560.);

        assert!(
            vcx.debug_bounds("cite-picker-refresh-clipboard-btn")
                .is_some(),
            "expected cite-picker-refresh-clipboard-btn to render in universal picker"
        );
        click_selector(
            vcx,
            &picker,
            "cite-picker-refresh-clipboard-btn",
            640.,
            560.,
        );
        vcx.run_until_parked();

        vcx.read(|cx| {
            assert_eq!(
                state.read(cx).visible_toasts().last().map(|t| t.title.as_str()),
                Some("Clipboard citations refreshed")
            );
        });

        let (ieee_plain, ieee_html) = mock_clipboard.lock().unwrap().clone();
        let ieee_plain = ieee_plain.expect("IEEE plain clipboard after universal picker refresh");
        let ieee_html = ieee_html.expect("IEEE HTML clipboard after universal picker refresh");
        let p1 = ieee_plain
            .find("[1]")
            .unwrap_or_else(|| panic!("expected IEEE [1] in plain text: {ieee_plain}"));
        let p2 = ieee_plain
            .find("[2]")
            .unwrap_or_else(|| panic!("expected IEEE [2] in plain text: {ieee_plain}"));
        assert!(p1 < p2, "expected [1] before [2]: {ieee_plain}");
        assert!(
            ieee_plain.contains("--- References ---")
                && !ieee_plain.contains("<a")
                && !ieee_plain.contains("<div"),
            "unexpected IEEE plain text: {ieee_plain}"
        );
        assert_eq!(
            ieee_html.matches(r#"data-zn-bib="1""#).count(),
            1,
            "refreshing again must replace bibliography without duplicating it: {ieee_html}"
        );
        assert!(
            ieee_html.contains("#zn-cite:v1:patel2026foundation")
                && ieee_html.contains("#zn-cite:v1:smith2026enhanced"),
            "expected preserved #zn-cite:v1 anchors after IEEE refresh: {ieee_html}"
        );
    }
}

#[gpui::test]
fn notepad_plain_text_citation_copy_and_clipboard_refresh(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "notepad-plain-refresh");
    let mock_clipboard: Arc<Mutex<(Option<String>, Option<String>)>> =
        Arc::new(Mutex::new((None, None)));
    let writer_clip = Arc::clone(&mock_clipboard);
    let reader_clip = Arc::clone(&mock_clipboard);

    state.update(cx, |s, cx| {
        s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
            *writer_clip.lock().unwrap() = (Some(plain.to_owned()), html.map(str::to_owned));
            true
        }));
        s.set_rich_clipboard_reader(Arc::new(move || reader_clip.lock().unwrap().clone()));
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

    // 1. Copy Pandoc marker (`[@smith2026enhanced]`) via EdgeCiteSidebarView.
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-format-dropdown-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    click_selector(vcx, &sidebar, "edge-cite-fmt-4", EDGE_CITE_SIDEBAR_W, 720.);
    assert_eq!(
        vcx.read(|cx| sidebar.read(cx).format_for_test()),
        UniversalCiteFormat::Pandoc
    );
    let sidebar_ref = sidebar.clone();
    vcx.update(|window, cx| {
        let fh = sidebar_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("smith2026enhanced", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-copy-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    let pandoc_smith = mock_clipboard
        .lock()
        .unwrap()
        .0
        .clone()
        .expect("copied Pandoc marker");
    assert_eq!(pandoc_smith, "[@smith2026enhanced]");

    // 2. Copy Scannable marker (`{Author, Year #patel2026foundation}`) via EdgeCiteSidebarView.
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-format-dropdown-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    click_selector(vcx, &sidebar, "edge-cite-fmt-5", EDGE_CITE_SIDEBAR_W, 720.);
    assert_eq!(
        vcx.read(|cx| sidebar.read(cx).format_for_test()),
        UniversalCiteFormat::Scannable
    );
    vcx.update(|window, cx| {
        let fh = sidebar_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("patel2026foundation", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-copy-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    let scannable_patel = mock_clipboard
        .lock()
        .unwrap()
        .0
        .clone()
        .expect("copied Scannable marker");
    assert!(
        scannable_patel.starts_with('{')
            && scannable_patel.ends_with('}')
            && scannable_patel.contains("#patel2026foundation"),
        "unexpected Scannable citation: {scannable_patel}"
    );

    // 3. Reorder the two citations inside a plain-text Notepad draft (Patel before Smith)
    //    and store `(Some(notepad_plain), None)` on the clipboard (zero HTML format).
    let notepad_plain = format!(
        "Draft clinical notes in Notepad.\n\n\
         First paragraph cites radiology calibration {scannable_patel}.\n\
         Second paragraph cites surgical pathways {pandoc_smith}."
    );
    *mock_clipboard.lock().unwrap() = (Some(notepad_plain.clone()), None);
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(notepad_plain)));

    state.update(vcx, |s, cx| {
        s.cite_style = "vancouver".into();
        cx.notify();
    });
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-refresh-clipboard-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    vcx.run_until_parked();

    let output_plain = mock_clipboard
        .lock()
        .unwrap()
        .0
        .clone()
        .expect("refreshed Notepad plain clipboard");
    assert!(
        !output_plain.contains("[@smith2026enhanced]")
            && !output_plain.contains("#patel2026foundation"),
        "raw markers should be replaced: {output_plain}"
    );
    let pos_1 = output_plain
        .find("(1)")
        .unwrap_or_else(|| panic!("expected Vancouver (1) in plain output: {output_plain}"));
    let pos_2 = output_plain
        .find("(2)")
        .unwrap_or_else(|| panic!("expected Vancouver (2) in plain output: {output_plain}"));
    assert!(
        pos_1 < pos_2,
        "expected (1) before (2) in document order: {output_plain}"
    );
    let bib_idx = output_plain
        .find("--- References ---")
        .unwrap_or_else(|| panic!("expected plain bibliography separator: {output_plain}"));
    let bib_part = &output_plain[bib_idx..];
    let patel_bib = bib_part
        .find("Diagnostic accuracy of foundation models")
        .unwrap_or_else(|| panic!("expected Patel in plain bibliography: {bib_part}"));
    let smith_bib = bib_part
        .find("Enhanced recovery after surgery")
        .unwrap_or_else(|| panic!("expected Smith in plain bibliography: {bib_part}"));
    assert!(
        patel_bib < smith_bib,
        "expected reordered bibliography (Patel before Smith): {bib_part}"
    );
    assert!(
        !output_plain.contains("<a") && !output_plain.contains("<div"),
        "Notepad plain output must contain zero HTML tags: {output_plain}"
    );
}

#[gpui::test]
fn libreoffice_odt_document_scanner_modal_and_watch_on_save(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "odt-scanner-watch");
    let input_path = fixture.dir.join("libreoffice_draft.odt");

    let manifest_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">"#,
        r#"<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/>"#,
        r#"<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>"#,
        r#"<manifest:file-entry manifest:full-path="styles.xml" manifest:media-type="text/xml"/>"#,
        r#"</manifest:manifest>"#,
    );
    let styles_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!-- ZINC_ODT_STYLES_SENTINEL -->"#,
        r#"<office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"/>"#,
    );
    let content_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0">"#,
        r#"<office:automatic-styles/>"#,
        r#"<office:body><office:text>"#,
        r#"<text:tracked-changes><text:changed-region><text:deletion><text:p>Deleted draft citation [@patel2026foundation].</text:p></text:deletion></text:changed-region></text:tracked-changes>"#,
        r#"<text:p>Perioperative pathways shorten stay [@smith2026enhanced].</text:p>"#,
        r#"</office:text></office:body></office:document-content>"#,
    );
    let initial_odt = build_test_odt_bytes(content_xml, styles_xml, manifest_xml);
    fs::write(&input_path, &initial_odt).expect("write source .odt");

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    // Open DocumentScannerDialog via ActiveDialog::DocumentScanner.
    state.update(vcx, |s, cx| s.open_document_scanner(cx));
    draw_view(vcx, &overlay, 1024., 820.);
    assert!(vcx.read(|cx| matches!(
        state.read(cx).open_dialog,
        Some(ActiveDialog::DocumentScanner)
    )));

    let path_str = input_path.to_string_lossy().into_owned();
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str.clone())));
    vcx.simulate_keystrokes("ctrl-v");
    draw_view(vcx, &overlay, 1024., 820.);

    // Preview detects ODT + 1 matched cluster (tracked deletion ignored).
    click_selector(vcx, &overlay, "doc-scan-preview", 1024., 820.);
    assert!(vcx.debug_bounds("doc-scan-summary").is_some());
    assert!(vcx.debug_bounds("doc-scan-row-0").is_some());
    assert!(
        vcx.debug_bounds("doc-scan-row-1").is_none(),
        "tracked-changes deletion must not appear as a scanned cluster"
    );
    let preview = vcx.read(|cx| {
        state
            .read(cx)
            .preview_document_file(&input_path)
            .expect("preview .odt file")
    });
    assert_eq!(preview.kind, ScanDocumentKind::Odt);
    assert_eq!(preview.total_clusters, 1);
    assert_eq!(preview.matched_clusters, 1);
    assert!(preview.unmatched_markers.is_empty());

    // Export formatted `.odt` copy and verify ZIP structure, preserved parts, and bookmarks.
    click_selector(vcx, &overlay, "doc-scan-export", 1024., 820.);
    let expected_out = default_scanned_output_path(&input_path);
    assert!(
        expected_out.is_file(),
        "expected exported .odt at {}",
        expected_out.display()
    );
    assert_eq!(
        fs::read(&input_path).expect("read original .odt"),
        initial_odt,
        "export must never overwrite the source .odt"
    );

    let exported_bytes = fs::read(&expected_out).expect("read exported .odt");
    assert_odt_mimetype_first_uncompressed(&exported_bytes);
    assert_eq!(
        read_zip_entry_utf8(&exported_bytes, "styles.xml"),
        styles_xml,
        "styles.xml must survive byte-for-byte"
    );
    assert_eq!(
        read_zip_entry_utf8(&exported_bytes, "META-INF/manifest.xml"),
        manifest_xml
    );
    let exported_content = read_zip_entry_utf8(&exported_bytes, "content.xml");
    assert!(
        exported_content.contains("<text:tracked-changes>")
            && exported_content.contains("[@patel2026foundation]"),
        "tracked deletion block must remain untouched: {exported_content}"
    );
    assert!(
        !exported_content.contains("Diagnostic accuracy of foundation models"),
        "deleted citation must not enter bibliography: {exported_content}"
    );
    assert!(
        exported_content
            .contains(r#"text:bookmark-start text:name="zn-cite:1:v1:smith2026enhanced"#),
        "expected zn-cite bookmark wrapping formatted citation: {exported_content}"
    );
    assert!(
        exported_content.contains("Smith") && exported_content.contains("2026"),
        "expected formatted Smith citation: {exported_content}"
    );
    assert!(
        exported_content.contains(r#"<text:section text:name="zn-bibliography">"#)
            && exported_content.contains("Enhanced recovery after surgery"),
        "expected formatted ODT bibliography section: {exported_content}"
    );

    // Reopen scanner modal and enable Watch on Save via `doc-scan-watch-btn`.
    state.update(vcx, |s, cx| s.open_document_scanner(cx));
    draw_view(vcx, &overlay, 1024., 820.);
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str)));
    vcx.simulate_keystrokes("ctrl-v");
    draw_view(vcx, &overlay, 1024., 820.);
    click_selector(vcx, &overlay, "doc-scan-watch-btn", 1024., 820.);

    vcx.read(|cx| {
        let documents = &state.read(cx).watched_documents;
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].source_path, input_path);
        assert_eq!(documents[0].mode, DocWatchMode::LiveCitedCopy);
    });

    // Watch on Save scans once right away.
    wait_for_watch(&state, vcx, |st| {
        st.cite_watch_status
            .documents
            .first()
            .is_some_and(|doc| doc.last_scan_citations == 1)
    });

    // Modify source `.odt` on disk to add a second citation (`[@sobo2025gpu]`).
    let updated_content_xml = content_xml.replace(
        "</office:text>",
        "<text:p>Retained GPU layout pacing [@sobo2025gpu].</text:p></office:text>",
    );
    let updated_odt = build_test_odt_bytes(&updated_content_xml, styles_xml, manifest_xml);
    fs::write(&input_path, &updated_odt).expect("write updated .odt");

    wait_for_watch(&state, vcx, |st| {
        st.cite_watch_status.documents[0].last_scan_citations == 2
    });

    let live_cited_path = default_live_cited_output_path(&input_path);
    let live_bytes = fs::read(&live_cited_path).expect("read live cited .odt");
    assert_odt_mimetype_first_uncompressed(&live_bytes);
    let live_content = read_zip_entry_utf8(&live_bytes, "content.xml");
    assert!(
        live_content.contains("Enhanced recovery after surgery")
            && live_content.contains("Sub-millisecond retained-mode GPU layout"),
        "expected both citations in auto-updated live .odt: {live_content}"
    );
    assert!(
        !live_content.contains("Diagnostic accuracy of foundation models"),
        "tracked deletion must remain excluded after live update: {live_content}"
    );
}

#[gpui::test]
fn note_folder_added_in_the_scanner_is_kept_current_paused_and_restored(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "note-folder");
    let vault = fixture.dir.join("Vault");
    fs::create_dir_all(vault.join(".obsidian")).unwrap();
    let note = vault.join("Note.md");
    let link = "[old](#zn-cite:751766:v1:smith2026enhanced)";
    fs::write(&note, format!("{link} [@sobo2025gpu]\n\n{{{{BIBLIOGRAPHY}}}}\n")).unwrap();

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    state.update(vcx, |s, cx| s.open_document_scanner(cx));
    draw_view(vcx, &overlay, 1024., 820.);
    assert!(vcx.debug_bounds("note-folder-pause-0").is_none(), "off until a folder is added");
    assert!(vcx.read(|cx| !state.read(cx).watches_while_closed()));

    state.update(vcx, |s, cx| s.watch_note_folder(vault.clone(), "apa".into(), cx));
    wait_for_watch(&state, vcx, |_| {
        read_watched_note(&note).contains("Enhanced recovery after surgery")
    });
    let text = read_watched_note(&note);
    assert!(text.starts_with("[(Smith"), "{text}");
    assert!(text.contains("[@sobo2025gpu]"), "{text}");
    wait_for_watch(&state, vcx, |st| {
        st.cite_watch_status.folders.first().is_some_and(|f| f.citing == 1)
    });

    click_selector(vcx, &overlay, "note-folder-pause-0", 1024., 820.);
    assert!(!zn_ui_state::backend::saved_prefs_watch_documents());
    click_selector(vcx, &overlay, "note-folder-pause-0", 1024., 820.);
    assert!(zn_ui_state::backend::saved_prefs_watch_documents());
    let saved = zn_ui_state::backend::saved_cite_watch_config().unwrap();
    assert_eq!(saved.folders[0].path, vault);

    click_selector(vcx, &overlay, "note-folder-remove-0", 1024., 820.);
    assert!(vcx.debug_bounds("note-folder-pause-0").is_none());
    assert!(vcx.read(|cx| !state.read(cx).watches_while_closed()));
}

/// Documents watched since before Zinc did this with its window closed wait for the user's yes, one
/// by one, also where Zinc itself runs on without a window.
#[gpui::test]
fn only_documents_the_user_agreed_to_are_refreshed_with_the_window_closed(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "watch-upgrade");
    let link = "[old](#zn-cite:751766:v1:smith2026enhanced)";
    let (old_note, new_note) = (fixture.dir.join("Old.md"), fixture.dir.join("New.md"));
    for note in [&old_note, &new_note] {
        fs::write(note, "nothing yet").unwrap();
    }
    // As a version before this one saved it.
    let mut old = serde_json::to_value(zn_ui_state::PersistedPrefs::default()).unwrap();
    old["watched_documents"] = json!([
        {"source_path": old_note, "style_id": "apa", "mode": "in_place_when_unlocked"}
    ]);
    let old: zn_ui_state::PersistedPrefs = serde_json::from_value(old).unwrap();
    assert!(!old.cite_watch_config().is_active());

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    state.update(vcx, |s, cx| {
        s.watched_documents = old.watched_documents;
        s.watch_document_on_save(
            new_note.clone(),
            "apa".into(),
            DocWatchMode::InPlaceWhenUnlocked,
            false,
            cx,
        );
        s.open_document_scanner(cx);
    });
    let saved = zn_ui_state::backend::saved_cite_watch_config().unwrap();
    let paths: Vec<_> = saved.documents.iter().map(|doc| &doc.source_path).collect();
    assert_eq!(paths, [&new_note], "the new document is no yes for the old one");

    let is_fresh = |note: &std::path::Path| read_watched_note(note).starts_with("[(Smith");
    state.update(vcx, |s, _| s.set_main_windows(0, None));
    fs::write(&old_note, link).unwrap();
    fs::write(&new_note, link).unwrap();
    wait_for_watch(&state, vcx, |_| is_fresh(&new_note));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!is_fresh(&old_note), "refreshed with the window closed");
    state.update(vcx, |s, _| s.set_main_windows(1, None));
    wait_for_watch(&state, vcx, |_| is_fresh(&old_note));

    // Row 0 is the old document, row 1 the new one.
    click_selector(vcx, &overlay, "doc-watch-while-closed-0", 1024., 820.);
    click_selector(vcx, &overlay, "doc-watch-while-closed-1", 1024., 820.);
    let saved = zn_ui_state::backend::saved_cite_watch_config().unwrap();
    let paths: Vec<_> = saved.documents.iter().map(|doc| &doc.source_path).collect();
    assert_eq!(paths, [&old_note]);
    click_selector(vcx, &overlay, "doc-watch-while-closed-0", 1024., 820.);
    assert!(!zn_ui_state::backend::saved_prefs_watch_documents());
    assert!(vcx.read(|cx| !state.read(cx).watches_while_closed()));

    // On Linux and Windows the services stop before the window goes, and the engine takes over.
    state.update(vcx, |s, _| {
        assert!(s.is_watching_documents());
        s.stop_services();
        s.set_main_windows(0, None);
        assert!(!s.is_watching_documents(), "the closing window watches again");
    });
}

#[gpui::test]
fn wordcraft_and_word_docx_scanner_watch_on_save_and_live_protocol(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "docx-wordcraft-watch-live");
    let input_path = fixture.dir.join("wordcraft_draft.docx");

    let content_types_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#;
    let styles_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!-- ZINC_DOCX_STYLES_SENTINEL -->"#,
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#,
    );
    let comments_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!-- ZINC_DOCX_COMMENTS_SENTINEL -->"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="1"><w:p><w:r><w:t>Reviewer note</w:t></w:r></w:p></w:comment></w:comments>"#,
    );
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Split citation [@patel</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:t>2026foundation]</w:t></w:r><w:proofErr w:type="spellEnd"/><w:del w:id="7"><w:r><w:delText>[@sobo2025gpu]</w:delText></w:r><w:r><w:t>[@sobo2025gpu]</w:t></w:r></w:del><w:r><w:t>.</w:t></w:r></w:p>"#,
        r#"<w:sectPr/>"#,
        r#"</w:body></w:document>"#,
    );
    let initial_docx = build_test_docx_bytes(
        doc_xml,
        styles_xml,
        comments_xml,
        content_types_xml,
        rels_xml,
    );
    fs::write(&input_path, &initial_docx).expect("write source .docx");

    // 1. Preview & export `.docx` through DocumentScannerDialog.
    {
        let st = state.clone();
        let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

        state.update(vcx, |s, cx| s.open_document_scanner(cx));
        draw_view(vcx, &overlay, 1024., 820.);

        let path_str = input_path.to_string_lossy().into_owned();
        vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str)));
        vcx.simulate_keystrokes("ctrl-v");
        draw_view(vcx, &overlay, 1024., 820.);

        click_selector(vcx, &overlay, "doc-scan-preview", 1024., 820.);
        assert!(vcx.debug_bounds("doc-scan-summary").is_some());
        assert!(vcx.debug_bounds("doc-scan-row-0").is_some());
        assert!(
            vcx.debug_bounds("doc-scan-row-1").is_none(),
            "<w:del> Track Changes deletion must not appear as a scanned cluster"
        );
        let preview = vcx.read(|cx| {
            state
                .read(cx)
                .preview_document_file(&input_path)
                .expect("preview .docx file")
        });
        assert_eq!(preview.kind, ScanDocumentKind::Docx);
        assert_eq!(preview.total_clusters, 1);
        assert_eq!(preview.matched_clusters, 1);

        click_selector(vcx, &overlay, "doc-scan-export", 1024., 820.);
        let expected_out = default_scanned_output_path(&input_path);
        assert!(
            expected_out.is_file(),
            "expected exported .docx at {}",
            expected_out.display()
        );
        let exported_bytes = fs::read(&expected_out).expect("read exported .docx");
        assert!(is_zip(&exported_bytes));
        assert_eq!(
            read_zip_entry_utf8(&exported_bytes, "word/styles.xml"),
            styles_xml,
            "word/styles.xml must survive byte-for-byte"
        );
        assert_eq!(
            read_zip_entry_utf8(&exported_bytes, "word/comments.xml"),
            comments_xml,
            "word/comments.xml must survive byte-for-byte"
        );
        let exported_doc = read_zip_entry_utf8(&exported_bytes, "word/document.xml");
        assert!(
            exported_doc.contains(r#"<w:del w:id="7">"#) && exported_doc.contains("[@sobo2025gpu]"),
            "<w:del> block must remain untouched: {exported_doc}"
        );
        assert!(
            !exported_doc.contains("Sub-millisecond retained-mode GPU layout"),
            "deleted citation must not enter bibliography: {exported_doc}"
        );
        assert!(
            exported_doc.contains("<w:sdt>")
                && exported_doc.contains(r#"<w:tag w:val="zn-cite:v1:patel2026foundation"#),
            "expected native <w:sdt> Content Control with zn-cite tag: {exported_doc}"
        );
        let bib_pos = exported_doc
            .find(r#"<w:tag w:val="zn-bibliography"/>"#)
            .unwrap_or_else(|| panic!("expected zn-bibliography SDT: {exported_doc}"));
        let sect_pos = exported_doc
            .find("<w:sectPr/>")
            .unwrap_or_else(|| panic!("expected preserved <w:sectPr/>: {exported_doc}"));
        assert!(
            bib_pos < sect_pos,
            "bibliography must be inserted before <w:sectPr/>: {exported_doc}"
        );
        assert!(
            exported_doc.contains("Diagnostic accuracy of foundation models"),
            "expected Patel bibliography entry: {exported_doc}"
        );

        // 2. Watch-on-Save in InPlaceWhenUnlocked mode: defer while Word lock file exists,
        //    then surgically update in-place after unlock without echo loops.
        state.update(vcx, |s, cx| {
            s.watch_document_on_save(
                input_path.clone(),
                "apa".into(),
                DocWatchMode::InPlaceWhenUnlocked,
                false,
                cx,
            );
        });
        wait_for_watch(&state, vcx, |st| !st.cite_watch_status.documents.is_empty());
        let lock_path = fixture.dir.join("~$wordcraft_draft.docx");
        fs::write(&lock_path, b"word-lock").expect("create Word lock file");

        let updated_doc_xml = doc_xml.replace(
            "<w:sectPr/>",
            "<w:p><w:r><w:t>Second claim [@smith2026enhanced].</w:t></w:r></w:p><w:sectPr/>",
        );
        let updated_docx = build_test_docx_bytes(
            &updated_doc_xml,
            styles_xml,
            comments_xml,
            content_types_xml,
            rels_xml,
        );
        fs::write(&input_path, &updated_docx).expect("write modified .docx while locked");

        // Longer than the settle time and two polls.
        std::thread::sleep(Duration::from_millis(2_500));
        assert_eq!(
            fs::read(&input_path).expect("read locked .docx"),
            updated_docx,
            "locked .docx must not be modified in place"
        );

        fs::remove_file(&lock_path).expect("remove Word lock file");
        wait_for_watch(&state, vcx, |st| {
            st.cite_watch_status.documents[0].last_scan_citations == 2
        });

        let inplace_bytes = fs::read(&input_path).expect("read in-place updated .docx");
        assert_eq!(
            read_zip_entry_utf8(&inplace_bytes, "word/styles.xml"),
            styles_xml
        );
        assert_eq!(
            read_zip_entry_utf8(&inplace_bytes, "word/comments.xml"),
            comments_xml
        );
        let inplace_doc = read_zip_entry_utf8(&inplace_bytes, "word/document.xml");
        assert!(
            inplace_doc.contains("Diagnostic accuracy of foundation models")
                && inplace_doc.contains("Enhanced recovery after surgery"),
            "expected both citations in in-place updated .docx: {inplace_doc}"
        );
        assert!(
            inplace_doc.contains(r#"<w:del w:id="7">"#),
            "expected preserved <w:del> after in-place update: {inplace_doc}"
        );
        let inplace_bib = inplace_doc
            .find(r#"<w:tag w:val="zn-bibliography"/>"#)
            .expect("zn-bibliography in-place");
        let inplace_sect = inplace_doc.find("<w:sectPr/>").expect("sectPr in-place");
        assert!(inplace_bib < inplace_sect);

        // Zinc's own write is not taken for a change.
        let written = fs::metadata(&input_path).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(2_500));
        assert_eq!(
            fs::metadata(&input_path).unwrap().modified().unwrap(),
            written,
            "self-write must not echo-loop"
        );
        assert_eq!(
            fs::read(&input_path).expect("re-read .docx after echo polls"),
            inplace_bytes
        );
    }

    // 3. Test IntegrationDialogView in WordCraft / LibreOffice live socket mode
    //    (Port 23116 `"citation"` dialog carrying `processorName: "LibreOffice / WordCraft"`).
    {
        let st = state.clone();
        let (picker, vcx) =
            cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
        state.update(vcx, |s, cx| {
            s.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
                id: "dlg-wordcraft-live-1".into(),
                secret: "sec-wordcraft-live-1".into(),
                kind: "citation".into(),
                payload: json!({
                    "isNote": false,
                    "unsorted": false,
                    "style": "https://www.zotero.org/styles/apa",
                    "processorName": "LibreOffice / WordCraft",
                    "items": []
                }),
            }));
            cx.notify();
        });
        draw_view(vcx, &picker, 560., 510.);

        assert!(
            vcx.debug_bounds("cite-picker-refresh-clipboard-btn")
                .is_none(),
            "live word-processor dialog must not render universal-only clipboard refresh button"
        );
        assert!(
            vcx.debug_bounds("cite-picker-format-dropdown-btn").is_none(),
            "live word-processor dialog must not render the format menu"
        );

        vcx.simulate_input("patel2026foundation");
        draw_view(vcx, &picker, 560., 510.);
        click_selector(vcx, &picker, "integration-result-0", 560., 510.);
        assert_eq!(vcx.read(|cx| picker.read(cx).cluster_len()), 1);

        click_selector(vcx, &picker, "integration-citation-submit", 560., 510.);
        assert!(
            vcx.read(|cx| state.read(cx).open_dialog.is_none()),
            "submitting WordCraft/LibreOffice citation dialog must answer and close cleanly"
        );
    }
}

#[gpui::test]
fn pinned_edge_sidebar_rapid_sequential_citations_and_cache_coherence(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "edge-sidebar-rapid-cache");
    state.update(cx, |s, cx| {
        s.set_universal_picker_default_format(UniversalCiteFormat::Pandoc, cx);
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

    let sidebar_ref = sidebar.clone();

    // Query A -> copy via `edge-cite-copy-btn` -> sidebar stays open and `copied_flash` triggers.
    vcx.update(|window, cx| {
        let fh = sidebar_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("patel2026foundation", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-copy-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    assert!(
        vcx.debug_bounds("edge-cite-copied-banner").is_some(),
        "expected copied_flash confirmation banner after query A copy"
    );
    assert!(
        vcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
        "pinned edge sidebar must stay open after query A copy"
    );
    let copied_a = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied_a.as_deref(), Some("[@patel2026foundation]"));

    // Advance past unpinned collapse delay (320 ms): pinned sidebar stays open.
    vcx.executor().advance_clock(Duration::from_millis(400));
    vcx.run_until_parked();
    assert!(vcx.read(|cx| state.read(cx).edge_cite_sidebar_open));

    // Query B -> copy via `edge-cite-copy-btn` -> second citation copied cleanly.
    vcx.update(|window, cx| {
        let fh = sidebar_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("smith2026enhanced", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-copy-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    assert!(
        vcx.debug_bounds("edge-cite-copied-banner").is_some(),
        "expected copied_flash confirmation banner after query B copy"
    );
    assert!(vcx.read(|cx| state.read(cx).edge_cite_sidebar_open));
    let copied_b = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied_b.as_deref(), Some("[@smith2026enhanced]"));

    // Cache coherence: search for an item that does not exist yet -> 0 matches cached.
    vcx.update(|window, cx| {
        let fh = sidebar_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("quasar2026cache", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    assert!(
        vcx.debug_bounds("edge-cite-item-0").is_none(),
        "no item should match `quasar2026cache` before library mutation"
    );

    // Mutate `AppState.items` + bump items revision and redraw: cached match list must invalidate
    // immediately and surface the newly added item.
    let mut fields = serde_json::Map::new();
    fields.insert(
        "citationKey".to_owned(),
        serde_json::Value::String("quasar2026cache".to_owned()),
    );
    state.update(vcx, |s, cx| {
        s.items.push(ItemSummary {
            key: "ITEMCACHE1".to_owned(),
            item_type: "journalArticle".to_owned(),
            title: "Quasar cache invalidation in pinned citation sidebars".to_owned(),
            creators_summary: "Ada Lovelace".to_owned(),
            year: Some(2026),
            publication: Some("Journal of Interactive Systems".to_owned()),
            date_added: "2026-12-13".to_owned(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields: Some(fields),
            creators: None,
            tags: None,
        });
        s.bump_items_revision();
        cx.notify();
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    assert!(
        vcx.debug_bounds("edge-cite-item-0").is_some(),
        "cached match list must immediately invalidate and show newly added item"
    );

    // Copying the newly surfaced item succeeds immediately with the new citation key.
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-copy-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    let copied_c = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied_c.as_deref(), Some("[@quasar2026cache]"));
}

#[gpui::test]
fn standalone_cite_settings_panel_updates_engine_style_sample_and_prefs(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "standalone-cite-settings");
    state.update(cx, |s, cx| {
        s.set_cite_engine(CiteEngine::Hayagriva, cx);
        s.cite_style = "apa".to_owned();
        s.set_cite_preview_sample(CitePreviewSample::Book, cx);
        s.set_universal_picker_default_format(UniversalCiteFormat::Formatted, cx);
        s.set_universal_picker_pinned(false, cx);
        s.set_universal_picker_hotkey_enabled(true, cx);
        s.set_universal_picker_edge_tab_enabled(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
        s.save_prefs_now();
        cx.notify();
    });
    cx.run_until_parked();

    // 1. EdgeCiteSidebarView: toggle standalone settings, switch engine/style/sample/format/prefs,
    //    and verify Escape closes Settings back to search without collapsing the sidebar.
    {
        let st = state.clone();
        let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 1100.);

        assert!(!vcx.read(|cx| sidebar.read(cx).settings_open_for_test()));
        assert!(
            vcx.debug_bounds("edge-cite-settings-btn").is_some(),
            "expected settings gear button in edge sidebar header"
        );

        click_selector(
            vcx,
            &sidebar,
            "edge-cite-settings-btn",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert!(
            vcx.read(|cx| sidebar.read(cx).settings_open_for_test()),
            "clicking gear button must open inline citation settings"
        );

        for sel in [
            "edge-cite-settings-back-btn",
            "edge-cite-engine-rs",
            "edge-cite-engine-js",
            "edge-cite-engine-hayagriva",
            "edge-cite-recent-style-apa",
            "edge-cite-sample-article",
            "edge-cite-sample-book",
            "edge-cite-sample-webpage",
            "edge-cite-sample-all",
            "edge-cite-live-preview-card",
            "edge-cite-fmt-formatted",
            "edge-cite-fmt-pandoc",
            "edge-cite-toggle-hotkey",
            "edge-cite-toggle-pin",
            "edge-cite-toggle-edge-tab",
        ] {
            assert!(
                vcx.debug_bounds(sel).is_some(),
                "expected standalone settings control `{sel}` to render"
            );
        }

        // Switch engine: Hayagriva -> CiteprocRs
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-engine-rs",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert_eq!(
            vcx.read(|cx| state.read(cx).cite_engine),
            CiteEngine::CiteprocRs
        );

        // Switch citation style: apa -> vancouver, which the search finds
        let sidebar_ref = sidebar.clone();
        vcx.update(|window, cx| {
            sidebar_ref.update(cx, |v, cx| v.set_style_search_query_for_test("vanc", window, cx));
        });
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-installed-style-vancouver",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert_eq!(
            vcx.read(|cx| state.read(cx).cite_style.clone()),
            "vancouver"
        );

        // Switch preview sample: Book -> Webpage
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-sample-webpage",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert_eq!(
            vcx.read(|cx| state.read(cx).cite_preview_sample),
            CitePreviewSample::Webpage
        );

        // Switch default copy format -> Pandoc
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-fmt-pandoc",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert_eq!(
            vcx.read(|cx| state.read(cx).universal_picker_default_format),
            UniversalCiteFormat::Pandoc
        );

        // Toggle pin and global shortcut
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-toggle-pin",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert!(vcx.read(|cx| state.read(cx).universal_picker_pinned));

        click_selector(
            vcx,
            &sidebar,
            "edge-cite-toggle-hotkey",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert!(!vcx.read(|cx| state.read(cx).universal_picker_hotkey_enabled));

        // Pressing Escape while settings is open closes settings back to search without
        // collapsing the sidebar itself.
        vcx.simulate_keystrokes("escape");
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 1100.);
        assert!(
            !vcx.read(|cx| sidebar.read(cx).settings_open_for_test()),
            "Escape must close inline settings panel"
        );
        assert!(
            vcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
            "Escape from inline settings must keep edge sidebar open"
        );

        // Reopen settings and verify Back button returns to search view cleanly.
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-settings-btn",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert!(vcx.read(|cx| sidebar.read(cx).settings_open_for_test()));
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-settings-back-btn",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert!(!vcx.read(|cx| sidebar.read(cx).settings_open_for_test()));

        // Reopen settings and toggle always-on right-edge tab off.
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-settings-btn",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-toggle-edge-tab",
            EDGE_CITE_SIDEBAR_W,
            1100.,
        );
        assert!(!vcx.read(|cx| state.read(cx).universal_picker_edge_tab_enabled));
    }

    // Verify all updated preferences persisted to disk.
    let reopened = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert_eq!(reopened.cite_engine, CiteEngine::CiteprocRs);
    assert_eq!(reopened.cite_style, "vancouver");
    assert_eq!(
        reopened.universal_picker_default_format,
        UniversalCiteFormat::Pandoc
    );
    assert!(reopened.universal_picker_pinned);
    assert!(!reopened.universal_picker_hotkey_enabled);
    assert!(!reopened.universal_picker_edge_tab_enabled);

    // 2. IntegrationDialogView (Universal Cite mode): renders settings toggle, updates prefs,
    //    and Escape closes inline settings before dismissing the picker dialog.
    state.update(cx, |s, cx| {
        s.set_universal_picker_pinned(false, cx);
    });
    cx.run_until_parked();

    {
        let st = state.clone();
        let (picker, vcx) =
            cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
        state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
        draw_view(vcx, &picker, 580., 560.);

        assert!(!vcx.read(|cx| picker.read(cx).settings_open_for_test()));
        assert!(
            vcx.debug_bounds("cite-picker-settings-btn").is_some(),
            "expected settings gear button in universal picker header"
        );

        click_selector(vcx, &picker, "cite-picker-settings-btn", 580., 560.);
        assert!(
            vcx.read(|cx| picker.read(cx).settings_open_for_test()),
            "clicking gear button must open inline settings in universal picker"
        );
        for sel in [
            "cite-picker-settings-back-btn",
            "cite-picker-engine-hayagriva",
            "cite-picker-recent-style-apa",
            "cite-picker-sample-book",
            "cite-picker-live-preview-card",
        ] {
            assert!(
                vcx.debug_bounds(sel).is_some(),
                "expected picker standalone settings control `{sel}` to render"
            );
        }

        click_selector(vcx, &picker, "cite-picker-engine-hayagriva", 580., 560.);
        click_selector(vcx, &picker, "cite-picker-recent-style-apa", 580., 560.);
        click_selector(vcx, &picker, "cite-picker-sample-book", 580., 560.);
        vcx.read(|cx| {
            let s = state.read(cx);
            assert_eq!(s.cite_engine, CiteEngine::Hayagriva);
            assert_eq!(s.cite_style, "apa");
            assert_eq!(s.cite_preview_sample, CitePreviewSample::Book);
        });

        // First Escape closes inline settings back to the citation picker (dialog stays open).
        vcx.simulate_keystrokes("escape");
        draw_view(vcx, &picker, 580., 560.);
        assert!(
            !vcx.read(|cx| picker.read(cx).settings_open_for_test()),
            "first Escape must close inline settings panel"
        );
        assert!(
            vcx.read(|cx| state.read(cx).open_dialog.is_some()),
            "first Escape must keep the universal citation picker open"
        );

        // Second Escape dismisses the unpinned universal citation picker dialog.
        vcx.simulate_keystrokes("escape");
        draw_view(vcx, &picker, 580., 560.);
        assert!(
            vcx.read(|cx| state.read(cx).open_dialog.is_none()),
            "second Escape must close the universal citation picker dialog"
        );
    }
}

#[gpui::test]
fn edge_sidebar_auto_copies_single_and_multi_item_cluster_immediately(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "edge-autocopy-cluster");
    state.update(cx, |s, cx| {
        s.cite_style = "apa".to_owned();
        s.set_universal_picker_default_format(UniversalCiteFormat::Formatted, cx);
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

    // 1. Select 1st item (Patel) WITHOUT clicking Copy: clipboard must update immediately.
    let sidebar_ref = sidebar.clone();
    vcx.update(|window, cx| {
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("patel2026foundation", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(vcx, &sidebar, "edge-cite-item-0", EDGE_CITE_SIDEBAR_W, 720.);

    assert!(
        vcx.debug_bounds("edge-cite-autocopied-badge").is_some(),
        "expected live auto-copied badge after selecting first item"
    );
    let clip_1 = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("clipboard must be populated automatically on first item selection");
    assert!(
        clip_1.contains("Patel") && clip_1.contains("2026"),
        "expected formatted Patel citation on clipboard: {clip_1}"
    );
    assert_eq!(
        vcx.read(|cx| sidebar
            .read(cx)
            .live_copied_text_for_test()
            .map(str::to_owned)),
        Some(clip_1.clone())
    );

    // 2. Select 2nd item (Smith) WITHOUT clicking Copy: combined 2-item cluster auto-copies immediately.
    vcx.update(|window, cx| {
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("smith2026enhanced", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(vcx, &sidebar, "edge-cite-item-0", EDGE_CITE_SIDEBAR_W, 720.);

    assert!(
        vcx.debug_bounds("edge-cite-autocopied-badge").is_some(),
        "expected auto-copied badge after selecting second item"
    );
    let clip_2 = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("clipboard must update automatically on second item selection");
    assert!(
        clip_2.contains("Patel") && clip_2.contains("Smith"),
        "expected combined 2-item citation on clipboard without clicking Copy: {clip_2}"
    );
    assert_eq!(
        vcx.read(|cx| sidebar
            .read(cx)
            .live_copied_text_for_test()
            .map(str::to_owned)),
        Some(clip_2)
    );

    // 3. Removing 1st chip immediately re-syncs clipboard to the remaining item (Smith only).
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-chip-remove-0",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    let clip_after_remove = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("clipboard after chip removal");
    assert!(
        clip_after_remove.contains("Smith") && !clip_after_remove.contains("Patel"),
        "removing first chip must re-copy remaining citation immediately: {clip_after_remove}"
    );

    // 4. Removing the last chip clears `live_copied_text`.
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-chip-remove-0",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    assert_eq!(
        vcx.read(|cx| sidebar
            .read(cx)
            .live_copied_text_for_test()
            .map(str::to_owned)),
        None
    );
}

#[gpui::test]
fn citation_manager_insert_button_copies_and_invokes_system_paste_callback(
    cx: &mut TestAppContext,
) {
    let (state, _fixture, _env) = open_seeded_state(cx, "cite-manager-direct-insert");
    let paste_calls = Arc::new(AtomicUsize::new(0));
    let paste_succeeds = Arc::new(AtomicBool::new(true));
    let paste_calls_cb = Arc::clone(&paste_calls);
    let paste_succeeds_cb = Arc::clone(&paste_succeeds);

    state.update(cx, |s, cx| {
        s.cite_style = "apa".to_owned();
        s.set_universal_picker_default_format(UniversalCiteFormat::Formatted, cx);
        s.set_universal_picker_pinned(false, cx);
        s.set_edge_cite_sidebar_open(true, cx);
        s.set_system_paste_fn(Arc::new(move || {
            paste_calls_cb.fetch_add(1, Ordering::SeqCst);
            paste_succeeds_cb.load(Ordering::SeqCst)
        }));
    });
    cx.run_until_parked();

    // 1. EdgeCiteSidebarView Insert button formats/copies, collapses unpinned sidebar, and pastes.
    {
        let st = state.clone();
        let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

        assert!(
            vcx.debug_bounds("edge-cite-insert-btn").is_some(),
            "expected primary Insert button in edge sidebar footer"
        );
        assert!(
            vcx.debug_bounds("edge-cite-copy-btn").is_some(),
            "expected secondary Copy button in edge sidebar footer"
        );

        let sidebar_ref = sidebar.clone();
        vcx.update(|window, cx| {
            sidebar_ref.update(cx, |v, cx| {
                v.set_search_query_for_test("patel2026foundation", window, cx);
            });
        });
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
        click_selector(vcx, &sidebar, "edge-cite-item-0", EDGE_CITE_SIDEBAR_W, 720.);
        click_selector(
            vcx,
            &sidebar,
            "edge-cite-insert-btn",
            EDGE_CITE_SIDEBAR_W,
            720.,
        );

        assert!(
            !vcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
            "unpinned edge sidebar should collapse when Insert is clicked"
        );
        vcx.executor().advance_clock(Duration::from_millis(150));
        vcx.run_until_parked();

        assert_eq!(
            paste_calls.load(Ordering::SeqCst),
            1,
            "expected SystemPasteFn to be invoked once after Insert delay"
        );
        let clip = vcx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .expect("clipboard populated on Insert");
        assert!(clip.contains("Patel"), "unexpected clipboard: {clip}");
    }

    // 2. IntegrationDialogView (Universal mode): Insert invokes SystemPasteFn, and fallback
    //    toast triggers cleanly when synthetic paste returns `false`.
    paste_succeeds.store(false, Ordering::SeqCst);
    {
        let st = state.clone();
        let (picker, vcx) =
            cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
        state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
        draw_view(vcx, &picker, 580., 560.);

        vcx.simulate_input("smith2026enhanced");
        draw_view(vcx, &picker, 580., 560.);
        click_selector(vcx, &picker, "integration-result-0", 580., 560.);
        assert!(
            vcx.debug_bounds("cite-picker-autocopied-badge").is_some(),
            "expected auto-copied badge in universal picker"
        );
        click_selector(vcx, &picker, "cite-picker-insert-btn", 580., 560.);
        assert!(
            vcx.read(|cx| state.read(cx).open_dialog.is_none()),
            "unpinned universal picker should close on Insert"
        );

        vcx.executor().advance_clock(Duration::from_millis(150));
        vcx.run_until_parked();

        assert_eq!(paste_calls.load(Ordering::SeqCst), 2);
        vcx.read(|cx| {
            let last_toast = state.read(cx).toasts.last().map(|t| t.title.as_str());
            let expected = if cfg!(target_os = "macos") {
                "Copied — press Cmd+V to paste"
            } else {
                "Copied — press Ctrl+V to paste"
            };
            assert_eq!(
                last_toast,
                Some(expected),
                "fallback toast must appear when OS synthetic paste returns false"
            );
        });
    }
}

#[gpui::test]
fn citation_manager_style_search_finds_non_popular_styles_and_switches_style(
    cx: &mut TestAppContext,
) {
    let (state, _fixture, _env) = open_seeded_state(cx, "cite-manager-style-search");
    state.update(cx, |s, cx| {
        s.cite_style = "apa".to_owned();
        s.set_universal_picker_default_format(UniversalCiteFormat::Formatted, cx);
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 900.);

    // Click the active-style dropdown button beside the Format dropdown to open the inline
    // searchable style picker directly in the citation search view.
    assert!(
        vcx.debug_bounds("edge-cite-active-style-btn").is_some(),
        "expected clickable active-style dropdown button in edge sidebar"
    );
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-active-style-btn",
        EDGE_CITE_SIDEBAR_W,
        900.,
    );
    assert!(
        vcx.read(|cx| sidebar.read(cx).style_dropdown_open_for_test()),
        "clicking active-style dropdown button must open inline searchable style dropdown"
    );
    assert!(
        vcx.debug_bounds("edge-cite-style-search").is_some(),
        "expected style search box in style dropdown"
    );
    assert!(
        vcx.debug_bounds("edge-cite-browse-repo-btn").is_some(),
        "expected Browse repository button in style dropdown"
    );

    // Search for bundled styles beyond the 7 popular ones (`the-lancet`, `bmj`, `plos-one`).
    let sidebar_ref = sidebar.clone();
    for (query, expected_id, selector) in [
        (
            "lancet",
            "the-lancet",
            "edge-cite-installed-style-the-lancet",
        ),
        ("bmj", "bmj", "edge-cite-installed-style-bmj"),
        ("plos", "plos-one", "edge-cite-installed-style-plos-one"),
    ] {
        if !vcx.read(|cx| sidebar.read(cx).style_dropdown_open_for_test()) {
            click_selector(
                vcx,
                &sidebar,
                "edge-cite-active-style-btn",
                EDGE_CITE_SIDEBAR_W,
                900.,
            );
        }
        vcx.update(|window, cx| {
            sidebar_ref.update(cx, |v, cx| {
                v.set_style_search_query_for_test(query, window, cx);
            });
        });
        draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 900.);
        assert!(
            vcx.debug_bounds(selector).is_some(),
            "style search for `{query}` must surface `{selector}`"
        );
        click_selector(vcx, &sidebar, selector, EDGE_CITE_SIDEBAR_W, 900.);
        assert_eq!(
            vcx.read(|cx| state.read(cx).cite_style.clone()),
            expected_id,
            "selecting `{selector}` must switch active cite_style to `{expected_id}`"
        );
        assert!(
            !vcx.read(|cx| sidebar.read(cx).style_dropdown_open_for_test()),
            "selecting a style from the quick dropdown must close the dropdown"
        );
    }
}

#[gpui::test]
fn edge_cite_sidebar_format_dropdown_and_style_dropdown_single_row(cx: &mut TestAppContext) {
    assert_eq!(UniversalCiteFormat::default(), UniversalCiteFormat::PlainText);
    assert_eq!(UniversalCiteFormat::PlainText.label(), "Plain Text");
    assert_eq!(UniversalCiteFormat::PlainText.id(), "plain");
    assert_eq!(UniversalCiteFormat::Formatted.label(), "Rich Citation");
    assert_eq!(UniversalCiteFormat::Formatted.id(), "formatted");

    let (state, _fixture, _env) = open_seeded_state(cx, "edge-cite-format-dropdown");
    state.update(cx, |s, cx| {
        s.cite_style = "vancouver".to_owned();
        s.set_universal_picker_default_format(UniversalCiteFormat::Formatted, cx);
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

    // Single-row Format dropdown + Style dropdown + left-edge resize handle all render.
    let fmt_bounds = vcx
        .debug_bounds("edge-cite-format-dropdown-btn")
        .expect("expected Format dropdown button");
    let style_bounds = vcx
        .debug_bounds("edge-cite-active-style-btn")
        .expect("expected Style dropdown button");
    assert!(
        vcx.debug_bounds("edge-cite-resize-handle").is_some(),
        "expected left-edge resize handle"
    );
    assert!(
        (f32::from(fmt_bounds.origin.y) - f32::from(style_bounds.origin.y)).abs() < 2.0,
        "Format and Style dropdowns must sit on one horizontal row"
    );
    assert!(!vcx.read(|cx| sidebar.read(cx).format_dropdown_open_for_test()));

    // Open Format dropdown, verify all options render, select LaTeX, and verify dropdown closes.
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-format-dropdown-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );
    assert!(vcx.read(|cx| sidebar.read(cx).format_dropdown_open_for_test()));
    assert!(vcx.debug_bounds("edge-cite-format-dropdown-menu").is_some());
    for sel in [
        "edge-cite-fmt-0",
        "edge-cite-fmt-1",
        "edge-cite-fmt-2",
        "edge-cite-fmt-3",
        "edge-cite-fmt-4",
        "edge-cite-fmt-5",
        "edge-cite-fmt-6",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "expected format dropdown option `{sel}`"
        );
    }

    click_selector(vcx, &sidebar, "edge-cite-fmt-3", EDGE_CITE_SIDEBAR_W, 720.);
    assert_eq!(
        vcx.read(|cx| sidebar.read(cx).format_for_test()),
        UniversalCiteFormat::Latex
    );
    assert!(!vcx.read(|cx| sidebar.read(cx).format_dropdown_open_for_test()));

    // Reflow at narrow (320px) and wide (520px) widths renders header buttons cleanly.
    for w in [EDGE_CITE_SIDEBAR_MIN_W, 520.0] {
        draw_view(vcx, &sidebar, w, 720.);
        assert!(
            vcx.debug_bounds("edge-cite-refresh-clipboard-btn")
                .is_some()
        );
        assert!(vcx.debug_bounds("edge-cite-pin-btn").is_some());
        assert!(vcx.debug_bounds("edge-cite-settings-btn").is_some());
    }
}

#[gpui::test]
fn pinned_edge_sidebar_insert_yields_focus_pastes_and_reopens_without_stealing_focus(
    cx: &mut TestAppContext,
) {
    let (state, _fixture, _env) = open_seeded_state(cx, "edge-pinned-insert-reopen");
    let paste_calls = Arc::new(AtomicUsize::new(0));
    let paste_calls_cb = Arc::clone(&paste_calls);

    state.update(cx, |s, cx| {
        s.cite_style = "apa".to_owned();
        s.set_universal_picker_default_format(UniversalCiteFormat::Formatted, cx);
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
        s.set_system_paste_fn(Arc::new(move || {
            paste_calls_cb.fetch_add(1, Ordering::SeqCst);
            true
        }));
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);

    let sidebar_ref = sidebar.clone();
    vcx.update(|window, cx| {
        sidebar_ref.update(cx, |v, cx| {
            v.set_search_query_for_test("patel2026foundation", window, cx);
        });
    });
    draw_view(vcx, &sidebar, EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(vcx, &sidebar, "edge-cite-item-0", EDGE_CITE_SIDEBAR_W, 720.);
    click_selector(
        vcx,
        &sidebar,
        "edge-cite-insert-btn",
        EDGE_CITE_SIDEBAR_W,
        720.,
    );

    // Immediately after Insert on a pinned sidebar, it hides briefly to yield OS/Wayland focus.
    assert!(
        !vcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
        "pinned sidebar must briefly close on Insert so synthetic paste reaches the editor"
    );

    // After paste delay (140ms) + settle (80ms), SystemPasteFn fires and sidebar reopens with focus=false.
    vcx.executor().advance_clock(Duration::from_millis(250));
    vcx.run_until_parked();

    assert_eq!(
        paste_calls.load(Ordering::SeqCst),
        1,
        "expected SystemPasteFn to be called once"
    );
    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(
            s.edge_cite_sidebar_open,
            "pinned sidebar must automatically reopen after Insert paste"
        );
        assert!(
            !s.edge_cite_sidebar_focus_on_open,
            "reopened pinned sidebar must not steal keyboard focus back from the editor"
        );
    });

    // Direct `set_edge_cite_sidebar_open(true, cx)` restores `edge_cite_sidebar_focus_on_open = true`.
    state.update(vcx, |s, cx| {
        s.set_edge_cite_sidebar_open(false, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    assert!(vcx.read(|cx| state.read(cx).edge_cite_sidebar_focus_on_open));
}

#[gpui::test]
fn edge_cite_sidebar_width_clamps_and_persists_in_prefs(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "edge-sidebar-width-persist");

    assert_eq!(
        cx.read(|cx| state.read(cx).edge_cite_sidebar_width),
        EDGE_CITE_SIDEBAR_W
    );

    state.update(cx, |s, cx| {
        s.set_edge_cite_sidebar_width(200.0, cx);
    });
    assert_eq!(
        cx.read(|cx| state.read(cx).edge_cite_sidebar_width),
        EDGE_CITE_SIDEBAR_MIN_W
    );

    state.update(cx, |s, cx| {
        s.set_edge_cite_sidebar_width(999.0, cx);
    });
    assert_eq!(
        cx.read(|cx| state.read(cx).edge_cite_sidebar_width),
        EDGE_CITE_SIDEBAR_MAX_W
    );

    state.update(cx, |s, cx| {
        s.set_edge_cite_sidebar_width(512.0, cx);
    });
    assert_eq!(cx.read(|cx| state.read(cx).edge_cite_sidebar_width), 512.0);

    let reopened = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen temp library");
    assert_eq!(reopened.edge_cite_sidebar_width, 512.0);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn edge_cite_layer_drag_and_width_cycle_keep_the_right_edge_fixed(cx: &mut TestAppContext) {
    use gpui::MouseButton::Left;

    let (state, _fixture, _env) = open_seeded_state(cx, "edge-sidebar-layer-surface-drag-resize");
    state.update(cx, |s, cx| {
        s.set_universal_picker_pinned(true, cx);
        s.set_edge_cite_sidebar_open(true, cx);
    });
    cx.run_until_parked();

    let st = state.clone();
    let (sidebar, vcx) =
        cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx).with_layer_surface());
    vcx.simulate_resize(size(px(720.), px(720.)));
    let check_panel = |vcx: &mut VisualTestContext, visible: f32, saved: f32| {
        draw_view(vcx, &sidebar, 720., 720.);
        let panel = vcx.debug_bounds("edge-cite-sidebar-root").unwrap();
        assert_eq!(panel.size.width, px(visible));
        assert_eq!(panel.right(), px(720.));
        assert_eq!(vcx.update(|w, _| w.bounds().size.width), px(720.));
        assert_eq!(vcx.read(|cx| state.read(cx).edge_cite_sidebar_width), saved);
    };
    check_panel(vcx, 380., 380.);
    let start = vcx
        .debug_bounds("edge-cite-resize-handle")
        .unwrap()
        .center();
    vcx.simulate_mouse_down(start, Left, Modifiers::default());

    // Leave the old hitbox, cross the surface boundary, then reverse the drag.
    let at = |dx| point(start.x + px(dx), start.y);
    for (dx, width) in [(-120., 500.), (-400., 720.), (30., 350.), (-120., 500.)] {
        vcx.simulate_mouse_move(at(dx), Left, Modifiers::default());
        check_panel(vcx, width, 380.);
    }
    vcx.simulate_mouse_up(at(-121.), Left, Modifiers::default());
    check_panel(vcx, 501., 501.);

    for width in [620., 380., 480.] {
        click_selector(vcx, &sidebar, "edge-cite-width-btn", 720., 720.);
        check_panel(vcx, width, width);
    }
}
