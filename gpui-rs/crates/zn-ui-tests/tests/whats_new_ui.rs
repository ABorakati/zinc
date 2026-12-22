//! Headless GPUI UI tests for the Quiet Paper "What's New" modal:
//! 1. `MenuAction::OpenWhatsNew` opens `ActiveDialog::WhatsNew`, renders cleanly in
//!    `OverlayHostView` with version switcher pills and `whats-new-got-it-btn`, and closes cleanly.
//! 2. `check_and_show_whats_new_for_version` skips fresh installs, shows once on upgrade
//!    (`0.4.15` → `0.5.0`), persists `last_seen_version`, and skips subsequent launches and
//!    downgrades.
//! 3. `Settings > About` exposes `settings-about-whats-new` which opens `ActiveDialog::WhatsNew`.

use std::fs;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, TestAppContext, VisualTestContext, point, px,
    size,
};
use zn_ui_chrome::OverlayHostView;
use zn_ui_settings::SettingsView;
use zn_ui_state::{ActiveDialog, AppState, MenuAction, PersistedPrefs};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::bind_text_input_keys;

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
fn menu_action_opens_whats_new_modal_and_got_it_closes_it(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("whats-new-menu-modal").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let app_state =
        AppState::open_fast(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));

    state.update(vcx, |st, cx| {
        st.run_menu_action(MenuAction::OpenWhatsNew, cx);
    });
    assert!(matches!(
        state.read_with(vcx, |s, _| s.open_dialog.clone()),
        Some(ActiveDialog::WhatsNew)
    ));

    draw_view(vcx, &overlay, 1200., 860.);
    let releases = zn_ui_state::recent_release_notes();
    let v070 = releases
        .iter()
        .find(|r| r.version == "0.7.0")
        .expect("recent_release_notes() must contain 0.7.0");
    assert_eq!(v070.date.as_deref(), Some("2026-12-21"));
    for heading in ["Added", "Changed", "Fixed"] {
        assert!(
            v070.groups
                .iter()
                .any(|g| g.heading == heading && !g.items.is_empty()),
            "0.7.0 must include non-empty `{heading}` group"
        );
    }

    for sel in [
        "whats-new-modal",
        "whats-new-close-btn",
        "whats-new-releases-btn",
        "whats-new-got-it-btn",
        "whats-new-ver-0",
        "whats-new-ver-1",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "What's New modal must render `{sel}`"
        );
    }

    // Switching to an older release pill keeps the modal open and responsive.
    click_selector(vcx, &overlay, "whats-new-ver-1", 1200., 860.);
    assert!(matches!(
        state.read_with(vcx, |s, _| s.open_dialog.clone()),
        Some(ActiveDialog::WhatsNew)
    ));

    // Clicking "Got it" dismisses the modal cleanly.
    click_selector(vcx, &overlay, "whats-new-got-it-btn", 1200., 860.);
    assert!(
        state.read_with(vcx, |s, _| s.open_dialog.is_none()),
        "clicking Got it must close What's New modal"
    );
}

#[gpui::test]
fn startup_whats_new_skips_fresh_install_shows_once_on_upgrade_and_persists(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("whats-new-startup-trigger").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();

    // 1. Fresh install (no prefs.json yet): must NOT open modal, but silently records 0.4.15.
    let fresh_raw = AppState::open_fast(Some(db_path.clone()), false).expect("open fresh");
    assert!(!fresh_raw.had_existing_prefs_on_load);
    assert_eq!(fresh_raw.last_seen_version, None);
    let fresh_state = cx.update(|cx| {
        cx.set_global(fresh_raw.build_theme_tokens());
        cx.new(|_| fresh_raw)
    });
    let shown_fresh = cx.update(|cx| {
        fresh_state.update(cx, |st, cx| {
            st.check_and_show_whats_new_for_version(Some("0.4.15"), false, cx)
        })
    });
    assert!(!shown_fresh, "fresh install must not auto-open What's New");
    cx.update(|cx| {
        let st = fresh_state.read(cx);
        assert!(st.open_dialog.is_none());
        assert_eq!(st.last_seen_version.as_deref(), Some("0.4.15"));
    });
    cx.update(|cx| fresh_state.update(cx, |st, _| st.stop_services()));

    let prefs_file = zn_ui_state::backend::prefs_path().expect("isolated prefs path");
    let saved_after_fresh: PersistedPrefs =
        serde_json::from_str(&fs::read_to_string(&prefs_file).expect("read prefs.json"))
            .expect("parse prefs.json");
    assert_eq!(
        saved_after_fresh.last_seen_version.as_deref(),
        Some("0.4.15")
    );

    // 2. Upgraded launch (0.4.15 -> 0.5.0): MUST open What's New once and record 0.5.0.
    let upgraded_raw = AppState::open_fast(Some(db_path.clone()), false).expect("open upgraded");
    assert!(upgraded_raw.had_existing_prefs_on_load);
    assert_eq!(upgraded_raw.last_seen_version.as_deref(), Some("0.4.15"));
    let upgraded_state = cx.update(|cx| cx.new(|_| upgraded_raw));
    let shown_upgrade = cx.update(|cx| {
        upgraded_state.update(cx, |st, cx| {
            st.check_and_show_whats_new_for_version(Some("v0.5.0+abc1234-20261213"), false, cx)
        })
    });
    assert!(
        shown_upgrade,
        "upgrade 0.4.15 -> 0.5.0 must open What's New"
    );
    cx.update(|cx| {
        let st = upgraded_state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::WhatsNew)));
        assert_eq!(st.last_seen_version.as_deref(), Some("0.5.0"));
    });
    cx.update(|cx| upgraded_state.update(cx, |st, _| st.stop_services()));

    let saved_after_upgrade: PersistedPrefs =
        serde_json::from_str(&fs::read_to_string(&prefs_file).expect("read prefs.json"))
            .expect("parse prefs.json");
    assert_eq!(
        saved_after_upgrade.last_seen_version.as_deref(),
        Some("0.5.0")
    );

    // 3. Second launch on 0.5.0 (and downgrade to 0.4.15): must NOT re-open What's New.
    let second_raw = AppState::open_fast(Some(db_path), false).expect("open second");
    assert!(second_raw.had_existing_prefs_on_load);
    assert_eq!(second_raw.last_seen_version.as_deref(), Some("0.5.0"));
    let second_state = cx.update(|cx| cx.new(|_| second_raw));
    let shown_repeat = cx.update(|cx| {
        second_state.update(cx, |st, cx| {
            st.check_and_show_whats_new_for_version(Some("0.5.0"), false, cx)
        })
    });
    assert!(!shown_repeat, "repeat launch on 0.5.0 must not re-open");
    let shown_downgrade = cx.update(|cx| {
        second_state.update(cx, |st, cx| {
            st.check_and_show_whats_new_for_version(Some("0.4.15"), false, cx)
        })
    });
    assert!(
        !shown_downgrade,
        "downgrade to 0.4.15 must not open What's New"
    );
    cx.update(|cx| {
        let st = second_state.read(cx);
        assert!(st.open_dialog.is_none());
        assert_eq!(st.last_seen_version.as_deref(), Some("0.5.0"));
    });
    cx.update(|cx| second_state.update(cx, |st, _| st.stop_services()));
}

#[gpui::test]
fn settings_about_whats_new_button_opens_modal(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("whats-new-settings-about").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let app_state =
        AppState::open_fast(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.update(|cx| state.update(cx, |st, cx| st.open_settings(Some("about"), cx)));
    let (settings, vcx) = cx.add_window_view(|_, cx| SettingsView::new(state.clone(), cx));

    draw_view(vcx, &settings, 1100., 760.);
    assert!(
        vcx.debug_bounds("settings-about-whats-new").is_some(),
        "Settings > About must render the What's New button"
    );

    click_selector(vcx, &settings, "settings-about-whats-new", 1100., 760.);
    assert!(matches!(
        state.read_with(vcx, |s, _| s.open_dialog.clone()),
        Some(ActiveDialog::WhatsNew)
    ));
}
