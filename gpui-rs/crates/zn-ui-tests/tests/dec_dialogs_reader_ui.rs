//! Headless GPUI UI-harness tests covering Dec 6–9 Dialogs, Top Bar, Reader, EPUB, and
//! Responsive Card UI features:
//!
//! 1. Floating citation picker & document preferences integration dialogs (`OverlayHostView`,
//!    `IntegrationDialogView`, `with_standalone_integration_dialog`, dynamic window sizing,
//!    search/selection, and close/answer lifecycle).
//! 2. Top Bar layout without redundant status badges across `SyncState` variants and widths,
//!    plus `MenuAction::OpenZoteroSignIn` -> `ActiveDialog::ZoteroSignIn`.
//! 3. Reading View `PageAppearance` theming (`Normal`, `Dark`, `Sepia`) in Light and Dark app
//!    themes, plus opening, serving, and mounting a minimal valid EPUB attachment tab.
//! 4. Responsive `ItemsPaneView` card layout in `CardDensity::Compact` vs `CardDensity::Comfortable`
//!    across narrow (520 px) and wide (1280 px) viewports and multiple `base_font_size` settings,
//!    verifying positive, non-overlapping, non-clipped card heights.

use std::cell::Cell;
use std::fs;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_db::db::libraries::USER_LIBRARY;
use zn_services::{ConnectorServerConfig, ConnectorServerHandle};
use zn_engine_ctl::PendingIntegrationDialog;
use zn_sync::websync::zip::{ZipWriteEntry, write_zip};
use zn_ui_chrome::{
    IntegrationDialogView, OverlayHostView, TopBarView, integration_dialog_desired_size,
    integration_dialog_window_spec,
};
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::{PageAppearance, ReaderView};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, AttachmentKind, CardDensity, CardTileMode, GroupBy,
    MenuAction, SyncState, ToastKind, ViewMode, classify_attachment,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf};
use zn_ui_theme::{ThemeMode, ThemeTokens, bind_text_input_keys};
use zn_ui_webview::host::CreateHook;
use zn_ui_webview::{WebTabKind, WebTabView, build_web_tab_url, is_web_tab_content_type};

/// Draw a view for `frames` passes at `(w, h)` and settle queued GPUI tasks.
fn draw_frames<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    w: f32,
    h: f32,
    frames: usize,
) {
    for _ in 0..frames {
        let v = view.clone();
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(w), px(h)),
            move |_, _| v.into_element(),
        );
        vcx.run_until_parked();
    }
}

/// Seed a realistic set of library items into an empty throwaway `AppState`.
fn seed_sample_items(app: &mut AppState) {
    let entries = [
        json!({
            "itemType": "journalArticle",
            "title": "Attention Is All You Need",
            "creators": [
                { "creatorType": "author", "firstName": "Ashish", "lastName": "Vaswani" },
                { "creatorType": "author", "firstName": "Noam", "lastName": "Shazeer" }
            ],
            "publicationTitle": "Advances in Neural Information Processing Systems",
            "date": "2017",
            "DOI": "10.48550/arXiv.1706.03762",
            "url": "https://example.org/attention",
            "abstractNote": "The dominant sequence transduction models are based on complex recurrent or convolutional neural networks.",
            "extra": "Citation Key: vaswani2017",
            "tags": [{ "tag": "Key Paper" }, { "tag": "Transformers" }, { "tag": "NLP" }]
        }),
        json!({
            "itemType": "book",
            "title": "Bayesian Data Analysis",
            "creators": [
                { "creatorType": "author", "firstName": "Andrew", "lastName": "Gelman" }
            ],
            "publisher": "CRC Press",
            "date": "2013",
            "ISBN": "978-1439840955",
            "url": "https://example.org/bda",
            "abstractNote": "Comprehensive treatment of Bayesian statistical methods, hierarchical models, and Markov chain Monte Carlo computation.",
            "extra": "Citation Key: gelman2013",
            "tags": [{ "tag": "Statistics" }, { "tag": "Methodology" }]
        }),
        json!({
            "itemType": "conferencePaper",
            "title": "Sub-millisecond Retained-Mode GPU Layout for Scholarly Reference Managers",
            "creators": [
                { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }
            ],
            "publicationTitle": "Proceedings of ACM UIST",
            "date": "2026",
            "DOI": "10.1145/3654777.3676388",
            "url": "https://example.org/gpu-layout",
            "abstractNote": "Deterministic high-refresh layout geometry preventing text and button clipping across narrow and scaled displays.",
            "extra": "Citation Key: lovelace2026gpu",
            "tags": [{ "tag": "GPU" }, { "tag": "Layout" }, { "tag": "Responsive" }]
        }),
    ];

    for entry in entries {
        let obj = entry.as_object().cloned().expect("json object");
        let _ = create_item(app.db(), &obj, Some(1), CreateItemOptions::default())
            .expect("create seeded item");
    }
    app.reload_all_sync();
}

/// Build a minimal valid EPUB 3 archive (ZIP) containing container.xml, OPF package, and one XHTML chapter.
fn build_minimal_epub_bytes(title: &str, author: &str, body_text: &str) -> Vec<u8> {
    let container_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

    let opf_xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#
    );

    let ch1_xhtml = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml">
<body><h1>Chapter One</h1><p>{body_text}</p><script>alert(1)</script></body>
</html>"#
    );

    write_zip(&[
        ZipWriteEntry {
            name: "mimetype",
            data: b"application/epub+zip",
            deflate: false,
        },
        ZipWriteEntry {
            name: "META-INF/container.xml",
            data: container_xml,
            deflate: false,
        },
        ZipWriteEntry {
            name: "OEBPS/content.opf",
            data: opf_xml.as_bytes(),
            deflate: true,
        },
        ZipWriteEntry {
            name: "OEBPS/ch1.xhtml",
            data: ch1_xhtml.as_bytes(),
            deflate: true,
        },
    ])
    .expect("write minimal EPUB archive")
}

// ============================================================================
// 1. Floating citation picker & document preferences dialogs
// ============================================================================

#[gpui::test]
fn overlay_host_renders_integration_citation_dialog_searches_selects_and_closes(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("dec-integration-citation").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    seed_sample_items(&mut app);
    let first_item_key = app.items[0].key.clone();

    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));
    let overlay_state = state.clone();
    let (overlays, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(overlay_state, cx));

    // Open an empty "citation" picker dialog inside OverlayHostView.
    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
            id: "dlg-cite-add".into(),
            secret: "sec-cite-add".into(),
            kind: "citation".into(),
            payload: json!({
                "isNote": false,
                "unsorted": false,
                "style": "https://www.zotero.org/styles/apa",
                "items": []
            }),
        }));
        cx.notify();
    });
    draw_frames(vcx, &overlays, 900.0, 700.0, 3);

    // Search for "vaswani" in the focused Quick Format search input and press Enter to append
    // the top match into the citation cluster (Quick Format stays open for multi-citation clusters).
    vcx.simulate_input("vaswani");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    vcx.simulate_keystrokes("enter");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    assert!(
        matches!(
            state.read_with(vcx, |st, _| st.open_dialog.clone()),
            Some(ActiveDialog::IntegrationDialog(ref d)) if d.id == "dlg-cite-add"
        ),
        "pressing Enter with a search query appends to the cluster and keeps the citation picker open"
    );

    // Pressing Escape cancels the focused search input and closes/answers the dialog cleanly.
    vcx.simulate_keystrokes("escape");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    assert!(
        state.read_with(vcx, |st, _| st.open_dialog.is_none()),
        "Escape must close and answer the integration citation dialog"
    );

    // Re-open in "Edit Citation" mode with an existing cluster item (exercising chip pills and
    // locator/prefix/suffix/suppress-author controls), then answer cleanly via AppState.
    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
            id: "dlg-cite-edit".into(),
            secret: "sec-cite-edit".into(),
            kind: "citation".into(),
            payload: json!({
                "isNote": false,
                "unsorted": true,
                "style": "https://www.zotero.org/styles/vancouver",
                "items": [
                    {
                        "key": first_item_key,
                        "title": "Attention Is All You Need",
                        "creators": "Vaswani, Shazeer",
                        "year": "2017",
                        "locator": "42-45",
                        "label": "page",
                        "prefix": "see ",
                        "suffix": "; ch. 3",
                        "suppressAuthor": true,
                        "authorOnly": false
                    }
                ]
            }),
        }));
        cx.notify();
    });
    draw_frames(vcx, &overlays, 900.0, 700.0, 3);

    state.update(vcx, |st, cx| {
        st.answer_integration_dialog(
            "dlg-cite-edit",
            "sec-cite-edit",
            Some(json!({
                "items": [{ "key": first_item_key, "existing": 0, "locator": "42-45", "label": "page" }],
                "unsorted": true
            })),
            cx,
        );
    });
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    assert!(
        state.read_with(vcx, |st, _| st.open_dialog.is_none()),
        "answering the integration citation dialog must clear open_dialog cleanly"
    );
}

#[gpui::test]
fn overlay_host_renders_integration_prefs_dialog_filters_styles_and_submits(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("dec-integration-prefs").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");

    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));
    let overlay_state = state.clone();
    let (overlays, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(overlay_state, cx));

    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
            id: "dlg-prefs-1".into(),
            secret: "sec-prefs-1".into(),
            kind: "prefs".into(),
            payload: json!({
                "style": "http://www.zotero.org/styles/chicago-note-bibliography",
                "locale": "en-GB",
                "noteType": 1,
                "fieldType": "Field",
                "supportedNotes": ["footnotes", "endnotes"],
                "delayCitationUpdates": false,
                "automaticJournalAbbreviations": true,
                "isNew": true,
                "styles": [
                    { "id": "custom-med", "title": "Custom Medical Style", "category": "numeric" }
                ]
            }),
        }));
        cx.notify();
    });
    draw_frames(vcx, &overlays, 900.0, 700.0, 3);

    // Filter the style list via the focused search input, then submit with Enter.
    vcx.simulate_input("vancouver");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    vcx.simulate_keystrokes("enter");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);

    assert!(
        state.read_with(vcx, |st, _| st.open_dialog.is_none()),
        "submitting the Document Preferences dialog must answer and clear open_dialog"
    );
}

#[gpui::test]
fn standalone_integration_dialog_flag_suppresses_main_overlay_and_resizes_floating_view(
    cx: &mut TestAppContext,
) {
    // Verify window spec and dynamic sizing invariants directly.
    assert_eq!(
        integration_dialog_window_spec("citation", false, false),
        ("Zinc — Add Citation", 600.0, 390.0)
    );
    assert_eq!(
        integration_dialog_window_spec("citation", true, false),
        ("Zinc — Edit Citation", 600.0, 580.0)
    );
    assert_eq!(
        integration_dialog_window_spec("citation", false, true),
        ("Zinc — Insert Note", 600.0, 390.0)
    );
    assert_eq!(
        integration_dialog_window_spec("prefs", false, false),
        ("Zinc — Document Preferences", 580.0, 610.0)
    );
    assert_eq!(
        integration_dialog_desired_size("citation", false, false),
        (600.0, 390.0)
    );
    assert_eq!(
        integration_dialog_desired_size("citation", true, false),
        (600.0, 580.0)
    );
    assert_eq!(
        integration_dialog_desired_size("prefs", false, false),
        (580.0, 610.0)
    );

    let fixture = TempLibraryFixture::empty("dec-integration-standalone").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    seed_sample_items(&mut app);
    let first_item_key = app.items[0].key.clone();

    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));

    // 1. Main-window OverlayHostView with `with_standalone_integration_dialog(true)` must suppress
    //    rendering ActiveDialog::IntegrationDialog while leaving `open_dialog` intact for the
    //    floating window (and must still render non-integration dialogs cleanly).
    {
        state.update(cx, |st, cx| {
            st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
                id: "dlg-float-1".into(),
                secret: "sec-float-1".into(),
                kind: "citation".into(),
                payload: json!({ "isNote": false, "unsorted": false, "style": "apa", "items": [] }),
            }));
            cx.notify();
        });
        let overlay_state = state.clone();
        let (overlays, vcx) = cx.add_window_view(move |_, cx| {
            OverlayHostView::new(overlay_state, cx).with_standalone_integration_dialog(true)
        });
        draw_frames(vcx, &overlays, 900.0, 700.0, 2);

        // Pressing Escape in the suppressed main window must NOT dismiss the floating dialog.
        vcx.simulate_keystrokes("escape");
        draw_frames(vcx, &overlays, 900.0, 700.0, 2);
        assert!(
            matches!(
                state.read_with(vcx, |st, _| st.open_dialog.clone()),
                Some(ActiveDialog::IntegrationDialog(ref d)) if d.id == "dlg-float-1"
            ),
            "suppressed OverlayHostView must not steal focus or dismiss the floating integration dialog"
        );
    }

    // 2. Standalone floating IntegrationDialogView (`standalone = true`) resizes dynamically for
    //    empty citation picker (560x340), populated citation cluster (560x510), prefs (580x610),
    //    and renders the waiting placeholder when open_dialog is None.
    {
        let float_state = state.clone();
        let (floating, vcx) =
            cx.add_window_view(move |_, cx| IntegrationDialogView::new(float_state, true, cx));
        draw_frames(vcx, &floating, 600.0, 390.0, 2);
        let bounds_empty = vcx.update(|window, _| window.bounds().size);
        assert_eq!(
            (f32::from(bounds_empty.width), f32::from(bounds_empty.height)),
            (600.0, 390.0),
            "empty floating citation picker must size to compact 600x390"
        );

        // Switch to an existing citation cluster -> expands to 560x510.
        state.update(vcx, |st, cx| {
            st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
                id: "dlg-float-2".into(),
                secret: "sec-float-2".into(),
                kind: "citation".into(),
                payload: json!({
                    "isNote": false,
                    "unsorted": false,
                    "style": "apa",
                    "items": [{
                        "key": first_item_key,
                        "title": "Attention Is All You Need",
                        "creators": "Vaswani et al.",
                        "year": "2017",
                        "locator": "12",
                        "label": "page",
                        "prefix": "",
                        "suffix": "",
                        "suppressAuthor": false,
                        "authorOnly": false
                    }]
                }),
            }));
            cx.notify();
        });
        draw_frames(vcx, &floating, 600.0, 580.0, 2);
        let bounds_cluster = vcx.update(|window, _| window.bounds().size);
        assert_eq!(
            (
                f32::from(bounds_cluster.width),
                f32::from(bounds_cluster.height)
            ),
            (600.0, 580.0),
            "populated floating citation picker must expand to 600x580"
        );

        // Switch to Document Preferences -> resizes to 580x610.
        state.update(vcx, |st, cx| {
            st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
                id: "dlg-float-prefs".into(),
                secret: "sec-float-prefs".into(),
                kind: "prefs".into(),
                payload: json!({
                    "style": "apa",
                    "locale": "en-US",
                    "noteType": 1,
                    "fieldType": "Field",
                    "supportedNotes": ["footnotes", "endnotes"],
                    "delayCitationUpdates": false,
                    "automaticJournalAbbreviations": false,
                    "isNew": false
                }),
            }));
            cx.notify();
        });
        draw_frames(vcx, &floating, 580.0, 610.0, 2);
        let bounds_prefs = vcx.update(|window, _| window.bounds().size);
        assert_eq!(
            (f32::from(bounds_prefs.width), f32::from(bounds_prefs.height)),
            (580.0, 610.0),
            "floating Document Preferences dialog must resize to 580x610"
        );

        // Close dialog via IntegrationDialogView::close_dialog and draw idle waiting state.
        floating.update(vcx, |view, cx| view.close_dialog(cx));
        draw_frames(vcx, &floating, 580.0, 610.0, 2);
        assert!(
            state.read_with(vcx, |st, _| st.open_dialog.is_none()),
            "close_dialog must answer and clear open_dialog"
        );
    }
}

// ============================================================================
// 2. Top Bar layout (without redundant status badges) & ZoteroSignIn dialog
// ============================================================================

#[gpui::test]
fn top_bar_renders_compact_right_controls_without_status_badges_across_widths(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("dec-topbar-compact").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));

    let bar_state = state.clone();
    let (top_bar, vcx) = cx.add_window_view(move |_, cx| TopBarView::new(bar_state, cx));

    let sync_states = [
        SyncState::Idle,
        SyncState::Syncing,
        SyncState::Synced("Synced 12 items".into()),
        SyncState::Error("Connection timed out".into()),
    ];

    for (connector_running, mcp_enabled) in [(false, false), (true, true)] {
        for sync_state in &sync_states {
            state.update(vcx, |st, cx| {
                st.service_status.connector_running = connector_running;
                st.service_status.mcp_enabled = mcp_enabled;
                st.service_status.zotero_username = Some("ada".into());
                st.sync_status = sync_state.clone();
                st.show_menubar = connector_running;
                cx.notify();
            });
            vcx.run_until_parked();

            for &viewport_w in &[1280.0_f32, 580.0, 460.0] {
                vcx.simulate_resize(size(px(viewport_w), px(80.)));
                draw_frames(vcx, &top_bar, viewport_w, 80.0, 2);

                let main_row = vcx
                    .debug_bounds("topbar-main-row")
                    .expect("topbar-main-row rendered");
                let tab_strip = vcx
                    .debug_bounds("topbar-tab-strip")
                    .expect("topbar-tab-strip rendered");
                let right_controls = vcx
                    .debug_bounds("topbar-right-controls")
                    .expect("topbar-right-controls rendered");

                assert!(
                    vcx.debug_bounds("topbar-service-status").is_none(),
                    "redundant local-tools status pill must not render in top bar"
                );
                assert!(
                    vcx.debug_bounds("topbar-sync-btn").is_none(),
                    "redundant sync status pill must not render in top bar"
                );

                let row_w = f32::from(main_row.size.width);
                let tab_right = f32::from(tab_strip.origin.x) + f32::from(tab_strip.size.width);
                let right_left = f32::from(right_controls.origin.x);
                let right_w = f32::from(right_controls.size.width);
                let right_edge = right_left + right_w;
                assert!(
                    right_w >= 56.0 && right_w <= 136.0,
                    "right controls should only hold compact icon buttons (pane toggle, split controls, settings gear), got {right_w:.1}px at width={viewport_w} sync={sync_state:?}"
                );
                assert!(
                    row_w <= viewport_w + 0.5 && f32::from(main_row.size.height) > 0.0,
                    "main row bounds invalid at width={viewport_w} sync={sync_state:?}: {main_row:?}"
                );
                assert!(
                    right_edge <= viewport_w + 0.5,
                    "right controls clipped past {viewport_w}px (right={right_edge:.1}) for sync={sync_state:?}"
                );
                assert!(
                    tab_right <= right_left + 0.5,
                    "tab strip (right={tab_right:.1}) overlapped right controls (left={right_left:.1}) at {viewport_w}px"
                );
            }
        }
    }
}

#[gpui::test]
fn open_zotero_sign_in_menu_action_mounts_dialog_in_light_and_dark_themes(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("dec-zotero-signin").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");

    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));
    let overlay_state = state.clone();
    let (overlays, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(overlay_state, cx));

    // Trigger MenuAction::OpenZoteroSignIn and confirm ActiveDialog::ZoteroSignIn opens.
    state.update(vcx, |st, cx| {
        st.run_menu_action(MenuAction::OpenZoteroSignIn, cx);
    });
    assert!(
        matches!(
            state.read_with(vcx, |st, _| st.open_dialog.clone()),
            Some(ActiveDialog::ZoteroSignIn)
        ),
        "MenuAction::OpenZoteroSignIn must open ActiveDialog::ZoteroSignIn"
    );

    // Render cleanly across Light and Dark app themes.
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        state.update(vcx, |st, cx| {
            st.theme_mode = mode;
            st.apply_theme(cx);
        });
        draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    }

    // Submitting with an empty API key keeps the dialog open and posts an error toast.
    vcx.simulate_keystrokes("enter");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    assert!(
        matches!(
            state.read_with(vcx, |st, _| st.open_dialog.clone()),
            Some(ActiveDialog::ZoteroSignIn)
        ),
        "empty API key submit must keep ZoteroSignIn open"
    );
    assert!(
        state.read_with(vcx, |st, _| {
            st.toasts
                .iter()
                .any(|t| t.kind == ToastKind::Error && t.title.contains("API key"))
        }),
        "empty API key submit must display an API key validation toast"
    );

    // Pressing Escape dismisses the ZoteroSignIn dialog cleanly.
    vcx.simulate_keystrokes("escape");
    draw_frames(vcx, &overlays, 900.0, 700.0, 2);
    assert!(
        state.read_with(vcx, |st, _| st.open_dialog.is_none()),
        "Escape must close ActiveDialog::ZoteroSignIn"
    );
}

// ============================================================================
// 3. Reading View PageAppearance theming & EPUB reader tab
// ============================================================================

#[gpui::test]
fn reading_view_renders_across_all_page_appearances_in_light_and_dark_themes(
    cx: &mut TestAppContext,
) {
    // Verify PageAppearance state cycle and metadata invariants.
    assert_eq!(PageAppearance::from_pref("normal"), PageAppearance::Normal);
    assert_eq!(PageAppearance::from_pref("dark"), PageAppearance::Dark);
    assert_eq!(PageAppearance::from_pref("sepia"), PageAppearance::Sepia);
    assert_eq!(PageAppearance::Normal.cycle(), PageAppearance::Dark);
    assert_eq!(PageAppearance::Dark.cycle(), PageAppearance::Sepia);
    assert_eq!(PageAppearance::Sepia.cycle(), PageAppearance::Normal);
    assert!(!PageAppearance::Normal.is_dark());
    assert!(PageAppearance::Dark.is_dark());
    assert!(!PageAppearance::Sepia.is_dark());
    assert_ne!(
        PageAppearance::Normal.paper_color(),
        PageAppearance::Dark.paper_color()
    );
    assert_ne!(
        PageAppearance::Normal.paper_color(),
        PageAppearance::Sepia.paper_color()
    );
    assert_ne!(
        PageAppearance::Dark.reading_text_color(),
        PageAppearance::Normal.reading_text_color()
    );

    let fixture = TempLibraryFixture::empty("dec-reader-appearance").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf_path = find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned());

    cx.executor().allow_parking();
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));

    for pref in ["normal", "dark", "sepia"] {
        state.update(cx, |st, cx| {
            st.reader_appearance = pref.to_owned();
            cx.notify();
        });
        let st = state.clone();
        let path_for_view = pdf_path.clone();
        let att_key = format!("ATT-APPEARANCE-{pref}");
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(att_key, "Sample Article".into(), path_for_view, st, cx)
        });
        vcx.simulate_resize(size(px(1100.), px(780.)));

        for _ in 0..50 {
            vcx.run_until_parked();
            if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
                break;
            }
            vcx.executor().advance_clock(Duration::from_millis(100));
        }
        assert!(
            vcx.read(|cx| reader.read(cx).is_ready_for_test()),
            "PDF should finish loading for appearance={pref}"
        );

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            state.update(vcx, |st, cx| {
                st.theme_mode = mode;
                st.apply_theme(cx);
            });
            assert_eq!(
                vcx.read(|cx| cx.global::<ThemeTokens>().dark),
                mode == ThemeMode::Dark
            );

            // Render in Reading View.
            reader.update(vcx, |v, cx| v.set_reading_view(true, cx));
            draw_frames(vcx, &reader, 1100.0, 780.0, 2);
            assert!(
                vcx.read(|cx| reader.read(cx).reading_probe_for_test().reading_view),
                "ReaderView should stay in Reading View ({mode:?}/{pref})"
            );
            assert!(
                vcx.debug_bounds("reader-toolbar-primary").is_some(),
                "Reader toolbar must render in Reading View ({mode:?}/{pref})"
            );

            // Render in standard PDF View as well.
            reader.update(vcx, |v, cx| v.set_reading_view(false, cx));
            draw_frames(vcx, &reader, 1100.0, 780.0, 2);
            assert!(
                !vcx.read(|cx| reader.read(cx).reading_probe_for_test().reading_view),
                "ReaderView should switch back to PDF View ({mode:?}/{pref})"
            );
            assert!(
                vcx.debug_bounds("reader-toolbar-primary").is_some(),
                "Reader toolbar must render in PDF View ({mode:?}/{pref})"
            );
        }
    }
}

#[gpui::test]
fn epub_attachment_tab_opens_serves_and_mounts_cleanly(cx: &mut TestAppContext) {
    const PARENT_KEY: &str = "BOOK0001";
    const EPUB_KEY: &str = "EPUB0001";

    let fixture = TempLibraryFixture::empty("dec-epub-reader-tab").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    // Write a minimal valid EPUB fixture into the library's own storage directory.
    let epub_bytes = build_minimal_epub_bytes(
        "Minimal Monograph",
        "Ada Lovelace",
        "Verified EPUB chapter body.",
    );
    let storage_dir = fixture.dir.join("storage").join(EPUB_KEY);
    fs::create_dir_all(&storage_dir).expect("create epub storage dir");
    let epub_path = storage_dir.join("monograph.epub");
    fs::write(&epub_path, &epub_bytes).expect("write minimal epub");
    let epub_path_str = epub_path.to_string_lossy().into_owned();

    // Seed parent book + child EPUB attachment in the isolated temp library.
    {
        let db = fixture.open_db().expect("open temp db");
        let now = "2026-12-08T00:00:00Z";
        let text = |s: &str| SqlValue::Text(s.to_owned());

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'book', NULL, ?, 'Lovelace', 2026, NULL, ?, ?, ?, 0, ?)",
            &[
                text(PARENT_KEY),
                text("Minimal Monograph"),
                text(&format!(
                    "{{\"key\":\"{PARENT_KEY}\",\"itemType\":\"book\",\"title\":\"Minimal Monograph\"}}"
                )),
                text(now),
                text(now),
                SqlValue::Integer(USER_LIBRARY),
            ],
        )
        .expect("insert parent book");

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
            &[
                text(EPUB_KEY),
                text(PARENT_KEY),
                text("Full Text EPUB"),
                text(&format!(
                    "{{\"key\":\"{EPUB_KEY}\",\"itemType\":\"attachment\",\"linkMode\":\"imported_file\",\"title\":\"Full Text EPUB\",\"contentType\":\"application/epub+zip\",\"filename\":\"monograph.epub\",\"parentItem\":\"{PARENT_KEY}\"}}"
                )),
                text(now),
                text(now),
                SqlValue::Integer(USER_LIBRARY),
            ],
        )
        .expect("insert epub attachment item");

        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'imported_file', 'application/epub+zip', ?, NULL)",
            &[text(EPUB_KEY), text(&epub_path_str)],
        )
        .expect("insert epub attachment row");
    }

    cx.executor().allow_parking();
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));

    // Open the EPUB attachment tab through AppState::open_attachment_tab.
    state.update(cx, |st, cx| {
        st.open_attachment_tab(EPUB_KEY, "Minimal Monograph", PARENT_KEY, cx);
    });

    let tab = cx.read(|cx| {
        let st = state.read(cx);
        assert_eq!(st.active_tab, ActiveTab::Reader(EPUB_KEY.to_owned()));
        assert_eq!(st.reader_tabs.len(), 1);
        st.reader_tabs[0].clone()
    });
    assert_eq!(tab.id, EPUB_KEY);
    assert_eq!(tab.item_key, PARENT_KEY);
    assert_eq!(tab.content_type, "application/epub+zip");
    assert_eq!(tab.file_path.as_deref(), Some(epub_path_str.as_str()));
    assert_eq!(
        classify_attachment(&tab.content_type, tab.file_path.as_deref()),
        AttachmentKind::Web
    );
    assert!(is_web_tab_content_type(
        &tab.content_type,
        tab.file_path.as_deref()
    ));

    // Start an isolated loopback server and verify /reader/epub serves sanitized Quiet Paper HTML.
    let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
        port: 0,
        fallback_ephemeral: true,
        retry_preferred: false,
        // The reader page serves only files that belong to an attachment of this library.
        db_path: Some(fixture.db_path_str().unwrap().to_owned()),
    })
    .expect("start loopback connector server");
    let port = server.port();

    state.update(cx, |st, cx| {
        st.service_status.connector_port = port;
        cx.notify();
    });

    let epub_kind = WebTabKind::Epub {
        title: tab.title.clone(),
        file_path: epub_path_str.clone(),
    };
    let epub_url = build_web_tab_url(&epub_kind, port).expect("epub local reader URL");
    assert!(
        epub_url.starts_with(&format!("http://127.0.0.1:{port}/reader/epub?path=")),
        "unexpected EPUB URL: {epub_url}"
    );

    let resp = ureq::get(&epub_url).call().expect("GET /reader/epub");
    assert_eq!(resp.status().as_u16(), 200);
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    assert!(ct.starts_with("text/html"), "expected text/html, got {ct}");
    let html = resp
        .into_body()
        .read_to_string()
        .expect("read EPUB HTML body");
    assert!(html.contains("Minimal Monograph"), "missing book title");
    assert!(html.contains("Ada Lovelace"), "missing book author");
    assert!(
        html.contains("Verified EPUB chapter body."),
        "missing chapter paragraph"
    );
    assert!(!html.contains("alert(1)"), "script tags must be sanitized");

    // Mount TopBarView to verify the EPUB tab chip renders cleanly.
    {
        let bar_state = state.clone();
        let (top_bar, vcx) = cx.add_window_view(move |_, cx| TopBarView::new(bar_state, cx));
        draw_frames(vcx, &top_bar, 1000.0, 72.0, 2);
        assert!(vcx.debug_bounds("topbar-tab-strip").is_some());
    }

    // Mount WebTabView for the EPUB tab using a headless create hook (no native OS webview spawn).
    {
        let hook_calls = Rc::new(Cell::new(0usize));
        let seen_url = Rc::new(std::cell::RefCell::new(String::new()));
        let hook: CreateHook = {
            let calls = Rc::clone(&hook_calls);
            let url_slot = Rc::clone(&seen_url);
            Rc::new(move |_tab_id: &str, url: &str| {
                calls.set(calls.get() + 1);
                *url_slot.borrow_mut() = url.to_owned();
                Ok(())
            })
        };
        let web_state = state.clone();
        let (web_view, vcx) = cx.add_window_view(move |_, cx| {
            let view = WebTabView::new(EPUB_KEY.into(), epub_kind, port, web_state, cx);
            view.set_native_create_hook_for_test(hook);
            view
        });
        draw_frames(vcx, &web_view, 960.0, 700.0, 2);
        assert_eq!(hook_calls.get(), 1, "EPUB WebTabView must initialize once");
        assert!(
            seen_url.borrow().contains("/reader/epub?path="),
            "hook must receive the local /reader/epub URL, got {:?}",
            seen_url.borrow()
        );
        assert!(web_view.read_with(vcx, |v, _| v.native_view_ready_for_test()));
    }

    // A ReaderView mounted on an EPUB (the app opens those in a web tab) says it cannot open it.
    {
        let rv_state = state.clone();
        let epub_path_for_rv = epub_path_str.clone();
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                EPUB_KEY.into(),
                "Minimal Monograph".into(),
                Some(epub_path_for_rv),
                rv_state,
                cx,
            )
        });
        for _ in 0..50 {
            vcx.run_until_parked();
            if vcx.read(|cx| reader.read(cx).load_error_for_test().is_some()) {
                break;
            }
            vcx.executor().advance_clock(Duration::from_millis(100));
        }
        assert!(vcx.read(|cx| reader.read(cx).load_error_for_test().is_some()));
        draw_frames(vcx, &reader, 960.0, 700.0, 2);
    }

    // Closing the EPUB tab returns cleanly to the Library tab.
    state.update(cx, |st, cx| st.close_reader_tab(EPUB_KEY, cx));
    cx.read(|cx| {
        let st = state.read(cx);
        assert_eq!(st.active_tab, ActiveTab::Library);
        assert!(st.reader_tabs.is_empty());
    });

    server.stop();
}

// ============================================================================
// 4. Responsive layout & compact card height non-clipping
// ============================================================================

#[gpui::test]
fn customise_cards_keeps_reset_and_done_visible_in_a_short_window(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("customise-cards").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    let defaults = app.card_view_config();
    app.open_dialog = Some(ActiveDialog::CustomizeCards);
    app.show_card_action_primary = false;
    app.show_card_action_webpage = false;
    app.show_card_action_cite = false;
    app.show_card_action_quick_copy = true;
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));
    let overlay_state = state.clone();
    let (overlays, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(overlay_state, cx));
    vcx.simulate_resize(size(px(520.), px(400.)));
    draw_frames(vcx, &overlays, 520., 400., 2);
    let body = vcx.debug_bounds("customize-cards-scroll").expect("body");
    for id in ["dialog-customize-reset", "dialog-customize-done"] {
        let button = vcx.debug_bounds(id).expect("footer button");
        assert!(body.top() >= px(0.) && body.bottom() <= button.top());
        assert!(
            button.bottom() <= px(400.),
            "{id} outside window: {button:?}"
        );
    }
    let click = |vcx: &mut VisualTestContext, id: &'static str| {
        let bounds = vcx.debug_bounds(id).expect("card control");
        vcx.simulate_click(bounds.center(), gpui::Modifiers::default());
        vcx.run_until_parked();
        draw_frames(vcx, &overlays, 520., 400., 2);
    };
    click(vcx, "card-opt-fetch-site-icons");
    click(vcx, "card-tile-pdf");
    click(vcx, "child-order-title");
    let custom = state.read_with(vcx, |st, _| st.card_view_config());
    assert!(!custom.fetch_site_icons);
    assert_eq!(custom.tile, CardTileMode::PdfOnly);
    assert_eq!(custom.child_order, zn_ui_state::ChildOrder::ByTitle);
    let reload = || {
        AppState::open(Some(":memory:".into()), false)
            .expect("reload isolated preferences")
            .card_view_config()
    };
    assert_eq!(reload(), custom);
    click(vcx, "dialog-customize-reset");
    assert_eq!(
        state.read_with(vcx, |st, _| st.card_view_config()),
        defaults
    );
    assert_eq!(reload(), defaults);
    click(vcx, "dialog-customize-done");
    assert!(state.read_with(vcx, |st, _| st.open_dialog.is_none()));
}

#[gpui::test]
fn responsive_cards_compact_and_comfortable_stay_non_clipped_across_widths_and_font_sizes(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("dec-responsive-cards").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    seed_sample_items(&mut app);

    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.show_card_tags = true;
    app.show_card_icons = true;
    app.show_card_doi = true;
    app.show_card_citekey = true;
    app.reload_all_sync();
    // Compare the same populated item across densities, not the heights of adjacent cards.
    let first = &app.items[0];
    assert!(first.tags.as_ref().is_some_and(|tags| !tags.is_empty()));
    assert!(
        first
            .fields
            .as_ref()
            .and_then(|fields| fields.get("abstractNote"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| !text.is_empty())
    );

    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

    for &pane_w in &[520.0_f32, 1280.0] {
        for &base_font_size in &[11.0_f32, 13.0, 16.0, 17.5] {
            for show_abstract in [false, true] {
                let mut compact_card_h = 0.0_f32;
                let mut comfortable_card_h = 0.0_f32;

                for density in [CardDensity::Compact, CardDensity::Comfortable] {
                    state.update(vcx, |st, cx| {
                        st.card_density = density;
                        st.show_card_abstract = show_abstract;
                        st.base_font_size = base_font_size;
                        st.apply_theme(cx);
                    });
                    vcx.simulate_resize(size(px(pane_w), px(800.)));
                    vcx.run_until_parked();
                    draw_frames(vcx, &list, pane_w, 800.0, 3);

                    let card0 = vcx
                        .debug_bounds("card-surface-0")
                        .expect("card-surface-0 rendered");
                    let actions0 = vcx
                        .debug_bounds("card-actions-row-0")
                        .expect("card-actions-row-0 rendered");
                    let card1 = vcx
                        .debug_bounds("card-surface-1")
                        .expect("card-surface-1 rendered");

                    let card0_w = f32::from(card0.size.width);
                    let card0_h = f32::from(card0.size.height);
                    let actions0_h = f32::from(actions0.size.height);
                    let card0_right = f32::from(card0.origin.x) + card0_w;
                    let actions0_right =
                        f32::from(actions0.origin.x) + f32::from(actions0.size.width);
                    let card0_bottom = f32::from(card0.origin.y) + card0_h;
                    let actions0_bottom = f32::from(actions0.origin.y) + actions0_h;
                    let card1_top = f32::from(card1.origin.y);

                    let card_pad_b = if density == CardDensity::Compact {
                        6.0
                    } else {
                        10.0
                    };

                    assert!(
                        card0_h > 0.0 && actions0_h > 0.0,
                        "card and actions heights must stay positive (w={pane_w}, font={base_font_size}, density={density:?}, abstract={show_abstract})"
                    );
                    assert!(
                        card0.left() >= px(-0.5) && card0_right <= pane_w + 0.5,
                        "card {card0:?} exceeded pane width {pane_w:.1}"
                    );
                    assert!(
                        actions0.left() >= card0.left() - px(0.5)
                            && actions0_right <= card0_right + 0.5,
                        "actions {actions0:?} overflowed card {card0:?} at w={pane_w}"
                    );
                    assert!(
                        actions0_bottom <= card0_bottom - card_pad_b + 0.5,
                        "w={pane_w} font={base_font_size} density={density:?} abstract={show_abstract}: \
                         actions_bottom={actions0_bottom:.1} clipped against card_bottom={card0_bottom:.1} \
                         (card_h={card0_h:.1}, actions_h={actions0_h:.1})"
                    );
                    assert!(
                        card1_top >= card0_bottom - 0.5,
                        "adjacent cards overlapped: card0_bottom={card0_bottom:.1} > card1_top={card1_top:.1}"
                    );

                    match density {
                        CardDensity::Compact => compact_card_h = card0_h,
                        CardDensity::Comfortable => comfortable_card_h = card0_h,
                    }
                }

                assert!(
                    compact_card_h < comfortable_card_h,
                    "Compact card height ({compact_card_h:.1}) should be smaller than Comfortable ({comfortable_card_h:.1}) \
                     at w={pane_w} font={base_font_size} abstract={show_abstract}"
                );
            }
        }
    }
}
