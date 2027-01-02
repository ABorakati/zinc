//! Headless end-to-end tests for changing keyboard shortcuts in Settings.
//!
//! A real `ZincApp` is mounted over a throwaway library. The Settings page records new keys for a
//! command; the tests then press keys in the window and check that the new keys run the command,
//! the old keys no longer do, a clash is not saved silently, and the change survives a restart.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Focusable, IntoElement, TestAppContext, VisualTestContext, point, px,
    size,
};
use serde_json::json;
use zn_gpui_app::ZincApp;
use zn_ui_settings::SettingsView;
use zn_ui_state::{ActiveTab, AppState, GlobalKey};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

/// The main shortcut key as the test platform spells it.
const MAIN: &str = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    settings: Entity<SettingsView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    let settings = vcx.read(|cx| app.read(cx).settings_view().clone());
    let mut r = Rig { cx: vcx, app, settings, state, _fixture: fixture, _env: env };
    r.state.update(r.cx, |s, cx| s.open_settings(Some("shortcuts"), cx));
    r.settle();
    let app = r.app.clone();
    r.cx.update(|window, cx| {
        let handle = app.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    r.settle();
    r
}

impl Rig<'_> {
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        let app = self.app.clone();
        self.cx
            .draw(point(px(0.), px(0.)), size(px(1280.), px(800.)), move |_, _| app.into_element());
    }

    /// Press keys and let the work they start finish, without drawing a frame. GPUI draws a dirty
    /// window itself before it dispatches the next key (`Window::dispatch_key_event`), so every
    /// key already meets a frame that shows the effect of the one before. Steps that do not go
    /// through a key (`begin_edit`, reset, confirm, `close_settings`) still call `settle`.
    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
    }

    fn sidebar_open(&self) -> bool {
        self.cx.read(|cx| self.state.read(cx).left_open)
    }

    fn settings_tab_open(&self) -> bool {
        self.cx.read(|cx| self.state.read(cx).settings_open)
    }

    fn close_settings(&mut self) {
        self.state.update(self.cx, |s, cx| {
            s.settings_open = false;
            cx.notify();
        });
        self.settle();
    }

    fn shown(&self, id: &str) -> String {
        self.cx.read(|cx| self.state.read(cx).shortcuts.display(id))
    }

    fn revision(&self) -> u64 {
        self.cx.read(|cx| self.state.read(cx).shortcuts_revision)
    }

    fn begin_edit(&mut self, id: &'static str) {
        let s = self.settings.clone();
        self.cx.update(|_, cx| s.update(cx, |v, cx| v.begin_shortcut_edit(id, cx)));
        self.settle();
    }

    fn edit_status(&self) -> (Option<&'static str>, Option<String>) {
        self.cx.read(|cx| self.settings.read(cx).shortcut_edit_status())
    }
}

// Recording new keys for "Show or hide the left sidebar" makes the new keys work and the old ones
// stop working, and Reset brings the old keys back.
#[gpui::test]
fn new_keys_run_the_command_and_old_keys_stop(cx: &mut TestAppContext) {
    let mut r = rig(cx, "shortcut-change");
    assert!(r.settings_tab_open());
    let before = r.revision();

    // Default keys work.
    assert!(r.sidebar_open());
    r.press(&format!("{MAIN}-b"));
    assert!(!r.sidebar_open(), "the default keys hide the sidebar");
    r.press(&format!("{MAIN}-b"));
    assert!(r.sidebar_open());

    // Choose "Change", then press the new keys. Recording must not also run the command.
    r.begin_edit("app.toggle_sidebar");
    assert_eq!(r.edit_status().0, Some("app.toggle_sidebar"), "now waiting for keys");
    r.press(&format!("{MAIN}-alt-j"));
    assert_eq!(r.edit_status(), (None, None), "recording ended");
    assert!(r.sidebar_open(), "recording the keys did not run the command");
    assert!(r.revision() > before, "the app is told the shortcuts changed");
    assert_eq!(r.shown("app.toggle_sidebar"), if MAIN == "cmd" { "Cmd+Option+J" } else { "Ctrl+Alt+J" });

    // New keys run it; old keys do nothing.
    r.press(&format!("{MAIN}-alt-j"));
    assert!(!r.sidebar_open(), "the new keys hide the sidebar");
    r.press(&format!("{MAIN}-alt-j"));
    assert!(r.sidebar_open());
    r.press(&format!("{MAIN}-b"));
    assert!(r.sidebar_open(), "the old keys no longer do anything");

    // Reset puts the default back.
    let s = r.settings.clone();
    r.cx.update(|_, cx| s.update(cx, |v, cx| v.reset_shortcut_to_default("app.toggle_sidebar", cx)));
    r.settle();
    assert_eq!(r.shown("app.toggle_sidebar"), if MAIN == "cmd" { "Cmd+B" } else { "Ctrl+B" });
    r.press(&format!("{MAIN}-b"));
    assert!(!r.sidebar_open(), "the default keys work again");
    r.press(&format!("{MAIN}-alt-j"));
    assert!(!r.sidebar_open(), "the changed keys are gone after Reset");
}

// Keys another command already uses are not saved silently: the page asks first, and only
// agreeing moves the keys over.
#[gpui::test]
fn clashing_keys_need_confirmation(cx: &mut TestAppContext) {
    let mut r = rig(cx, "shortcut-clash");
    r.close_settings();

    // Try to give the sidebar command the keys that open Settings.
    r.begin_edit("app.toggle_sidebar");
    r.press(&format!("{MAIN}-,"));
    let (capturing, note) = r.edit_status();
    assert_eq!(capturing, None);
    assert_eq!(note.as_deref(), Some("in use: app.settings"), "the page names the clash");
    assert_eq!(r.shown("app.toggle_sidebar").to_lowercase(), format!("{}+b", if MAIN == "cmd" { "cmd" } else { "ctrl" }));
    assert!(!r.settings_tab_open(), "recording the keys did not open Settings");
    assert!(r.sidebar_open());

    // Agree: the sidebar command takes the keys, Settings loses them.
    let s = r.settings.clone();
    r.cx.update(|_, cx| s.update(cx, |v, cx| v.confirm_shortcut_replace(cx)));
    r.settle();
    assert_eq!(r.shown("app.settings"), "Not set");
    r.press(&format!("{MAIN}-,"));
    assert!(!r.settings_tab_open(), "Settings no longer opens with those keys");
    assert!(!r.sidebar_open(), "the sidebar command now uses them");

    // "Reset all shortcuts" restores every default.
    let s = r.settings.clone();
    r.cx.update(|_, cx| s.update(cx, |v, cx| v.reset_all_shortcuts_to_default(cx)));
    r.settle();
    r.press(&format!("{MAIN}-,"));
    assert!(r.settings_tab_open(), "Settings opens with its own keys again");
}

// Plain keys are refused (they would break typing) and Esc cancels recording.
#[gpui::test]
fn plain_keys_are_refused_and_escape_cancels(cx: &mut TestAppContext) {
    let mut r = rig(cx, "shortcut-refuse");
    let before = r.shown("app.toggle_sidebar");

    r.begin_edit("app.toggle_sidebar");
    r.press("j");
    let (capturing, note) = r.edit_status();
    assert_eq!(capturing, Some("app.toggle_sidebar"), "still waiting for usable keys");
    assert!(note.unwrap().contains("Ctrl"), "the page explains what to press");
    assert_eq!(r.shown("app.toggle_sidebar"), before);

    r.press("escape");
    assert_eq!(r.edit_status(), (None, None));
    assert_eq!(r.shown("app.toggle_sidebar"), before);
}

// A plugin's command is on the page like Zinc's own: its keys work where it applies, can be changed, and go with the
// plugin.
#[gpui::test]
fn a_plugin_command_can_get_other_keys(cx: &mut TestAppContext) {
    const ID: &str = "plugin:org@zinc.test:copy";
    let mut r = rig(cx, "shortcut-plugin");
    crate::table_columns::install_plugin_in(&r.state, r.cx, &r._fixture.dir, "org@zinc.test", &["library.read"]);
    let registry = r.cx.read(|cx| r.state.read(cx).plugin_extend_registry());
    let shortcut = json!({
        "shortcutId": "copy", "label": { "tag": "plain", "val": "Copy for Org" },
        "defaultAccelerator": "mod+shift+y", "scope": "library", "enabledWhen": { "minItems": 1 }, "inCommandSearch": true,
    });
    registry.call("org@zinc.test", "register-shortcut", &[shortcut], &|_| true).expect("known import").expect("registered");
    let poll = |r: &mut Rig| r.state.update(r.cx, |st, cx| st.poll_service_events(cx));
    poll(&mut r);
    r.settle();
    assert_eq!(r.shown(ID), if MAIN == "cmd" { "Cmd+Shift+Y" } else { "Ctrl+Shift+Y" });

    // Only with a paper selected in the library.
    let call = |r: &Rig| r.cx.read(|cx| r.state.read(cx).plugin_shortcut_call(ID));
    assert_eq!(call(&r), None, "Settings are open");
    r.state.update(r.cx, |st, _| st.active_tab = ActiveTab::Library);
    assert_eq!(call(&r), None, "nothing is selected");
    r.state.update(r.cx, |st, _| st.selected_keys = vec!["QUIET001".into()]);
    let (plugin, args) = call(&r).expect("applies");
    assert_eq!((plugin.as_str(), &args[0], &args[1]["itemCount"]), ("org@zinc.test", &json!("copy"), &json!(1)));

    // The keys reach it, and new ones after a change.
    const FIRST: &str = if cfg!(target_os = "macos") { "cmd-shift-y" } else { "ctrl-shift-y" };
    const LATER: &str = if cfg!(target_os = "macos") { "cmd-alt-j" } else { "ctrl-alt-j" };
    fn press(r: &mut Rig, keys: &'static str) -> GlobalKey {
        let keys = gpui::Keystroke::parse(keys).unwrap();
        r.state.update(r.cx, |st, cx| st.handle_global_key(&keys, cx))
    }
    assert_eq!(press(&mut r, FIRST), GlobalKey::Handled);
    r.begin_edit(ID);
    r.press(LATER);
    assert_eq!(press(&mut r, FIRST), GlobalKey::Ignored);
    assert_eq!(press(&mut r, LATER), GlobalKey::Handled);

    registry.clear_plugin("org@zinc.test");
    poll(&mut r);
    assert_eq!(press(&mut r, LATER), GlobalKey::Ignored);
}

// A changed shortcut is saved with the preferences and is there after a restart.
#[gpui::test]
fn changed_shortcut_survives_a_restart(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("shortcut-persist").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.db_path_str().unwrap().to_owned();

    let first = AppState::open(Some(db.clone()), false).expect("open");
    cx.update(|cx| cx.set_global(first.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| first));
    state.update(cx, |s, cx| {
        let chord = zn_ui_state::Chord::parse("ctrl-alt-j").unwrap();
        s.set_shortcut("app.toggle_sidebar", &chord, false, cx).expect("set");
    });
    drop(state);

    let second = AppState::open(Some(db), false).expect("reopen");
    // The Windows/Linux spelling, so the check is the same on every platform (macOS shows Cmd+Option+J).
    assert_eq!(second.shortcuts.display_for("app.toggle_sidebar", false), "Ctrl+Alt+J");
    assert_eq!(second.shortcuts.display_for("app.settings", false), "Ctrl+,");
}
