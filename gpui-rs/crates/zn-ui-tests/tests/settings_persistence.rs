//! Settings that used to be lost on restart or never applied: the "System" theme, reader
//! defaults, import choices, the library link address and the sidebar and menu bar switches.
//! Every test runs against a throwaway library and a throwaway config folder, never the real
//! `data/library.sqlite` or the person's own preferences.

use gpui::{AppContext as _, WindowAppearance};
use zn_ui_state::AppState;
use zn_ui_tests::{run_headless_gpui_with_fixture, TempLibraryFixture};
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

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn system_theme_restyles_the_app_when_the_computer_switches() {
    run_headless_gpui_with_fixture(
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

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn reader_defaults_survive_a_restart() {
    run_headless_gpui_with_fixture(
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

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn import_and_link_settings_survive_a_restart() {
    run_headless_gpui_with_fixture(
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

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn sidebar_and_menu_bar_choices_survive_a_restart() {
    run_headless_gpui_with_fixture(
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

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn a_preferences_file_from_an_older_version_keeps_the_old_behaviour() {
    run_headless_gpui_with_fixture(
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
            assert!(!s.show_menubar);
        },
    );
}
