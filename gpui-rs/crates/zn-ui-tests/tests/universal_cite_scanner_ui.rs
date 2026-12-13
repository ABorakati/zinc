//! Headless GPUI UI harness tests for the Universal Floating Citation Picker
//! ("SmartCite Anywhere"), Document Citation Scanner (RTF / Markdown), and
//! Settings > Citations Universal Citation Picker controls.
//!
//! All tests use isolated throwaway temp libraries (`TempLibraryFixture`) and
//! `EnvIsolationGuard` so `data/library.sqlite` and real user prefs are never touched.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext as _, ClipboardItem, Entity, IntoElement, Modifiers, TestAppContext,
    VisualTestContext, point, px, size,
};
use zn_ui_chrome::{
    EDGE_CITE_HANDLE_H, EDGE_CITE_HANDLE_W, EDGE_CITE_SIDEBAR_W, EdgeCiteHandleView,
    EdgeCiteSidebarView, IntegrationDialogView, OverlayHostView,
};
use zn_ui_settings::SettingsView;
use zn_ui_state::{
    ActiveDialog, AppState, MenuAction, UNIVERSAL_CITE_DIALOG_KIND, UniversalCiteFormat,
    default_scanned_output_path,
};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};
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

    // All 5 output format pills must be visible.
    for sel in [
        "universal-format-pill-0",
        "universal-format-pill-1",
        "universal-format-pill-2",
        "universal-format-pill-3",
        "universal-format-pill-4",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "missing format pill `{sel}`"
        );
    }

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
    vcx.simulate_keystrokes("ctrl-a backspace");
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

    // Verify all 5 output modes via pill clicks and live preview output.
    // 0: Formatted
    click_selector(vcx, &picker, "universal-format-pill-0", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Formatted
    );
    let formatted_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("formatted preview");
    assert!(formatted_preview.contains("in-text"), "{formatted_preview}");

    // 1: Bibliography
    click_selector(vcx, &picker, "universal-format-pill-1", 580., 560.);
    assert_eq!(
        vcx.read(|cx| picker.read(cx).universal_format()),
        UniversalCiteFormat::Bibliography
    );
    let bib_preview = vcx
        .read(|cx| picker.read(cx).universal_live_preview())
        .expect("bibliography preview");
    assert!(bib_preview.contains("bibliography"), "{bib_preview}");

    // 2: LaTeX
    click_selector(vcx, &picker, "universal-format-pill-2", 580., 560.);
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

    // 3: Pandoc
    click_selector(vcx, &picker, "universal-format-pill-3", 580., 560.);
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

    // 4: Scannable
    click_selector(vcx, &picker, "universal-format-pill-4", 580., 560.);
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

    // Keyboard shortcut switching (`alt-3` -> LaTeX, `tab` -> Pandoc, `alt-5` -> Scannable).
    vcx.update(|window, cx| {
        let fh = picker_ref.read(cx).input_focus_handle(cx);
        window.focus(&fh, cx);
    });
    vcx.simulate_keystrokes("alt-3");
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
    vcx.simulate_keystrokes("alt-5");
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
fn universal_picker_copies_plain_and_rich_html_flashes_and_auto_dismisses(
    cx: &mut TestAppContext,
) {
    let (state, _fixture, _env) = open_seeded_state(cx, "universal-picker-rich-copy");
    let rich_writes: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let rich_writes_cb = Arc::clone(&rich_writes);
    state.update(cx, |s, _| {
        s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
            rich_writes_cb
                .lock()
                .unwrap()
                .push((plain.to_owned(), html.to_owned()));
            true
        }));
    });

    let st = state.clone();
    let (picker, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));

    // 1. Copy Formatted in-text citation (plain + rich HTML).
    state.update(vcx, |s, cx| s.open_universal_cite_picker(cx));
    draw_view(vcx, &picker, 580., 560.);
    vcx.simulate_input("patel");
    draw_view(vcx, &picker, 580., 560.);
    click_selector(vcx, &picker, "integration-result-0", 580., 560.);
    click_selector(vcx, &picker, "universal-format-pill-0", 580., 560.);
    click_selector(vcx, &picker, "integration-citation-submit", 580., 560.);

    // Brief confirmation flash appears right after copy.
    assert!(
        vcx.debug_bounds("universal-copied-flash").is_some(),
        "expected copied confirmation flash banner"
    );
    let plain_copied = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("plain clipboard text");
    assert!(
        plain_copied.contains("Patel") && plain_copied.contains("2026"),
        "unexpected plain formatted citation: {plain_copied}"
    );
    {
        let writes = rich_writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert!(writes[0].0.contains("Patel"));
        assert!(!writes[0].1.trim().is_empty());
    }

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
    click_selector(vcx, &picker, "universal-format-pill-1", 580., 560.);
    click_selector(vcx, &picker, "integration-citation-submit", 580., 560.);

    let bib_plain = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("bibliography clipboard text");
    assert!(
        bib_plain.contains("Diagnostic accuracy of foundation models"),
        "unexpected bibliography plain text: {bib_plain}"
    );
    {
        let writes = rich_writes.lock().unwrap();
        assert_eq!(writes.len(), 2);
        assert!(
            writes[1].1.contains("<i>") || writes[1].1.contains("Lancet"),
            "expected rich HTML bibliography: {}",
            writes[1].1
        );
    }
}

#[gpui::test]
fn universal_picker_renders_embedded_in_overlay_host_and_copies_pandoc(cx: &mut TestAppContext) {
    let (state, _fixture, _env) = open_seeded_state(cx, "universal-picker-overlay");
    let rich_writes: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let rich_writes_cb = Arc::clone(&rich_writes);
    state.update(cx, |s, _| {
        s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
            rich_writes_cb
                .lock()
                .unwrap()
                .push((plain.to_owned(), html.to_owned()));
            true
        }));
    });

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    // Trigger via MenuAction (Tools > Quick Cite Picker…).
    state.update(vcx, |s, cx| {
        s.run_menu_action(MenuAction::OpenUniversalCitePicker, cx)
    });
    draw_view(vcx, &overlay, 1024., 760.);

    assert!(vcx.debug_bounds("universal-format-pill-3").is_some());
    vcx.simulate_input("patel2026foundation");
    draw_view(vcx, &overlay, 1024., 760.);
    click_selector(vcx, &overlay, "integration-result-0", 1024., 760.);
    click_selector(vcx, &overlay, "universal-format-pill-3", 1024., 760.);
    click_selector(vcx, &overlay, "integration-citation-submit", 1024., 760.);

    let copied = vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("pandoc clipboard text");
    assert_eq!(copied, "[@patel2026foundation]");
    assert!(
        rich_writes.lock().unwrap().is_empty(),
        "plain-syntax Pandoc copy should not invoke HTML clipboard writer"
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
        "settings-cite-universal-fmt-3",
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
    click_selector(vcx, &settings, "settings-cite-universal-fmt-3", 1024., 760.);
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
        assert_eq!(s.universal_picker_default_format, UniversalCiteFormat::Pandoc);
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
    click_selector(vcx, &picker, "universal-format-pill-3", 580., 560.);
    click_selector(vcx, &picker, "integration-citation-submit", 580., 560.);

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
    click_selector(vcx, &picker, "integration-citation-submit", 580., 560.);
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
