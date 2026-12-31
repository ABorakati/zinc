//! Settings that used to be lost on restart or never applied: the "System" theme, reader
//! defaults, import choices, the library link address and the sidebar and menu bar switches.
//! Every test runs against a throwaway library and a throwaway config folder, never the real
//! `data/library.sqlite` or the person's own preferences.

use gpui::{AppContext as _, TestAppContext, WindowAppearance};
use zn_ui_state::AppState;
use zn_test_fixtures::TempLibraryFixture;
use zn_ui_theme::tokens::{ColorSchemeId, FontChoice, ThemeMode, ThemeTokens};

fn open(fixture: &TempLibraryFixture) -> AppState {
    AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open library")
}

fn tokens(mode: ThemeMode, system_dark: bool) -> ThemeTokens {
    ThemeTokens::build_with_system(
        mode,
        system_dark,
        ColorSchemeId::Paper,
        "#2f6fdc",
        FontChoice::Inter,
        13.0,
    )
}

#[test]
fn system_theme_is_dark_only_when_the_computer_is_dark() {
    assert!(tokens(ThemeMode::System, true).dark);
    assert!(!tokens(ThemeMode::System, false).dark);
    // A fixed choice ignores the computer's setting.
    assert!(!tokens(ThemeMode::Light, true).dark);
    assert!(tokens(ThemeMode::Dark, false).dark);
}

#[gpui::test]
fn system_theme_restyles_the_app_when_the_computer_switches(cx: &mut TestAppContext) {
    crate::run_test_app_with_fixture(
        cx,
        TempLibraryFixture::empty("settings-system-theme").unwrap(),
        |fixture, cx| {
            let mut app_state = open(fixture);
            app_state.theme_mode = ThemeMode::System;
            let state = cx.new(|_| app_state);

            state.update(cx, |s, cx| {
                s.set_system_appearance(WindowAppearance::VibrantDark, cx)
            });
            assert!(cx.global::<ThemeTokens>().dark, "dark computer, dark app");

            state.update(cx, |s, cx| {
                s.set_system_appearance(WindowAppearance::Light, cx)
            });
            assert!(
                !cx.global::<ThemeTokens>().dark,
                "light computer, light app"
            );

            // With a fixed Light choice the computer's setting changes nothing.
            state.update(cx, |s, cx| {
                s.theme_mode = ThemeMode::Light;
                s.apply_theme(cx);
                s.set_system_appearance(WindowAppearance::Dark, cx);
            });
            assert!(!cx.global::<ThemeTokens>().dark, "Light stays light");
        },
    );
}

#[gpui::test]
fn reader_defaults_survive_a_restart(cx: &mut TestAppContext) {
    crate::run_test_app_with_fixture(
        cx,
        TempLibraryFixture::empty("settings-reader").unwrap(),
        |fixture, _cx| {
            {
                let mut s = open(fixture);
                s.reader_default_zoom = "125".into();
                s.reader_appearance = "sepia".into();
                s.reader_scroll_mode = "horizontal".into();
                s.reader_spread_mode = "odd".into();
                s.reader_open_reading_view = true;
                s.save_prefs_now();
            }
            let s = open(fixture);
            assert_eq!(s.reader_default_zoom, "125");
            assert_eq!(s.reader_appearance, "sepia");
            assert_eq!(s.reader_scroll_mode, "horizontal");
            assert_eq!(s.reader_spread_mode, "odd");
            assert!(s.reader_open_reading_view);
        },
    );
}

#[gpui::test]
fn import_and_link_settings_survive_a_restart(cx: &mut TestAppContext) {
    crate::run_test_app_with_fixture(
        cx,
        TempLibraryFixture::empty("settings-import").unwrap(),
        |fixture, _cx| {
            {
                let mut s = open(fixture);
                assert!(s.auto_attach_pdfs && s.auto_tag, "both start on");
                s.auto_attach_pdfs = false;
                s.auto_tag = false;
                s.openurl_resolver = "https://resolver.example.edu/openurl".into();
                s.save_prefs_now();
            }
            let s = open(fixture);
            assert!(!s.auto_attach_pdfs);
            assert!(!s.auto_tag);
            assert_eq!(s.openurl_resolver, "https://resolver.example.edu/openurl");
        },
    );
}

#[gpui::test]
fn sidebar_and_menu_bar_choices_survive_a_restart(cx: &mut TestAppContext) {
    crate::run_test_app_with_fixture(
        cx,
        TempLibraryFixture::empty("settings-sidebar").unwrap(),
        |fixture, cx| {
            {
                let state = cx.new(|_| open(fixture));
                state.update(cx, |s, cx| {
                    s.library_section_open = false;
                    s.collections_section_open = false;
                    s.show_auto_tags = false;
                    s.show_menubar = true;
                    // Closing Tags saves on its own, with the other choices above.
                    s.set_tags_section_open(false, cx);
                });
            }
            let s = open(fixture);
            assert!(!s.library_section_open);
            assert!(!s.collections_section_open);
            assert!(!s.tags_section_open);
            assert!(!s.show_auto_tags);
            assert!(s.show_menubar);
        },
    );
}

#[gpui::test]
fn a_preferences_file_from_an_older_version_keeps_the_old_behaviour(cx: &mut TestAppContext) {
    crate::run_test_app_with_fixture(
        cx,
        TempLibraryFixture::empty("settings-legacy").unwrap(),
        |fixture, _cx| {
            open(fixture).save_prefs_now();
            let path = zn_ui_state::backend::prefs_path().expect("prefs path");
            let mut json: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read prefs"))
                    .expect("prefs are JSON");
            let fields = json.as_object_mut().expect("prefs are an object");
            for key in [
                "show_menubar",
                "library_section_open",
                "collections_section_open",
                "searches_section_open",
                "groups_section_open",
                "tags_section_open",
                "show_auto_tags",
                "reader_default_zoom",
                "reader_appearance",
                "reader_scroll_mode",
                "reader_spread_mode",
                "reader_open_reading_view",
                "auto_attach_pdfs",
                "auto_tag",
                "openurl_resolver",
            ] {
                assert!(fields.remove(key).is_some(), "{key} is saved");
            }
            std::fs::write(&path, serde_json::to_string(&json).unwrap()).expect("write prefs");

            let s = open(fixture);
            assert_eq!(s.reader_default_zoom, "fit-width");
            assert_eq!(s.reader_appearance, "normal");
            assert_eq!(s.reader_scroll_mode, "vertical");
            assert_eq!(s.reader_spread_mode, "none");
            assert!(!s.reader_open_reading_view);
            assert!(s.auto_attach_pdfs && s.auto_tag);
            assert!(s.openurl_resolver.is_empty());
            assert!(s.library_section_open && s.collections_section_open && s.show_auto_tags);
            assert!(s.searches_section_open && s.groups_section_open);
            assert!(!s.show_menubar);
        },
    );
}

#[gpui::test]
fn graphics_acceleration_switches_update_runtime_flags_immediately(cx: &mut TestAppContext) {
    use gpui::{Modifiers, px, size};
    use zn_ui_settings::SettingsView;
    use zn_ui_state::GraphicsMode;

    let fixture = TempLibraryFixture::empty("settings-graphics-switches").expect("empty fixture");
    let _env = zn_test_fixtures::EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state = open(&fixture);
    app_state.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (_settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
    vcx.simulate_resize(size(px(1024.), px(2400.)));

    state.update(vcx, |s, cx| {
        s.open_settings(Some("general"), cx);
        cx.notify();
    });

    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
    };
    let click_with_query = |vcx: &mut gpui::VisualTestContext, query: &str, selector: &'static str| {
        let q = query.to_owned();
        state.update(vcx, |s, cx| {
            s.settings_query = q;
            cx.notify();
        });
        draw(vcx);
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("expected settings control `{selector}` to be visible"));
        let vp = vcx.update(|window, _| window.viewport_size());
        assert!(
            f32::from(bounds.center().y) < f32::from(vp.height),
            "control `{selector}` at {:?} is outside viewport {:?}",
            bounds,
            vp
        );
        vcx.simulate_click(bounds.center(), Modifiers::default());
        draw(vcx);
    };

    draw(vcx);

    // Defaults: Auto mode, all three toggles ON and synced to runtime flags.
    assert_eq!(vcx.read(|cx| state.read(cx).graphics_mode), GraphicsMode::Auto);
    assert!(vcx.read(|cx| state.read(cx).effective_pdf_gpu()));
    assert!(zn_ui_state::embeddings_gpu_enabled());
    assert!(zn_ui_state::ocr_gpu_enabled());

    // 1. Flip PDF rendering switch
    click_with_query(vcx, "vello", "settings-graphics-pdf-gpu");
    assert!(!vcx.read(|cx| state.read(cx).effective_pdf_gpu()));
    click_with_query(vcx, "vello", "settings-graphics-pdf-gpu");
    assert!(vcx.read(|cx| state.read(cx).effective_pdf_gpu()));

    // 2. Flip Local AI search GPU switch -> updates embeddings runtime flag immediately
    click_with_query(vcx, "local ai search", "settings-graphics-embeddings-gpu");
    assert!(!vcx.read(|cx| state.read(cx).effective_embeddings_gpu()));
    assert!(!zn_ui_state::embeddings_gpu_enabled());
    click_with_query(vcx, "local ai search", "settings-graphics-embeddings-gpu");
    assert!(vcx.read(|cx| state.read(cx).effective_embeddings_gpu()));
    assert!(zn_ui_state::embeddings_gpu_enabled());

    // 3. Flip Scanned PDF text recognition (OCR) GPU switch -> updates OCR runtime flag immediately
    click_with_query(vcx, "scanned pdf text recognition", "settings-graphics-onnx-gpu");
    assert!(!vcx.read(|cx| state.read(cx).effective_onnx_gpu()));
    assert!(
        !zn_ui_state::ocr_gpu_enabled(),
        "flipping general.graphics_onnx_gpu must update ocr_gpu_enabled() immediately"
    );
    click_with_query(vcx, "scanned pdf text recognition", "settings-graphics-onnx-gpu");
    assert!(vcx.read(|cx| state.read(cx).effective_onnx_gpu()));
    assert!(zn_ui_state::ocr_gpu_enabled());

    // 4. Master mode switch -> CPU only disables all three immediately; Auto restores them
    click_with_query(vcx, "driver", "settings-graphics-mode-1");
    assert_eq!(vcx.read(|cx| state.read(cx).graphics_mode), GraphicsMode::Cpu);
    assert!(!vcx.read(|cx| state.read(cx).effective_pdf_gpu()));
    assert!(!zn_ui_state::embeddings_gpu_enabled());
    assert!(!zn_ui_state::ocr_gpu_enabled());

    click_with_query(vcx, "driver", "settings-graphics-mode-0");
    assert_eq!(vcx.read(|cx| state.read(cx).graphics_mode), GraphicsMode::Auto);
    assert!(vcx.read(|cx| state.read(cx).effective_pdf_gpu()));
    assert!(zn_ui_state::embeddings_gpu_enabled());
    assert!(zn_ui_state::ocr_gpu_enabled());

    // 5. Legacy saved `"gpu"` value in preferences deserializes as `Auto`.
    let parsed_legacy: GraphicsMode =
        serde_json::from_str("\"gpu\"").expect("legacy gpu mode should deserialize");
    assert_eq!(parsed_legacy, GraphicsMode::Auto);
}
