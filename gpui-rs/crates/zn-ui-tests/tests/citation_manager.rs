//! The button of the Citation Manager in the top bar, its Format and Style menus, and what it
//! remembers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext as _, BorrowAppContext as _, Bounds, Entity, Focusable as _, Modifiers, MouseButton,
    Pixels, TestAppContext, VisualTestContext, point, px, size,
};
use zn_engine_ctl::PendingIntegrationDialog;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_chrome::{
    EDGE_CITE_SIDEBAR_W, EdgeCiteSidebarView, IntegrationDialogView, TopBarView,
    integration_dialog_desired_size,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, CitationTab, CitationWindowPlace, MenuAction,
    PersistedPrefs, PopupMenuItem, ReaderPageSuggestion, ReaderTabInfo,
    UNIVERSAL_CITE_DIALOG_KIND, UniversalCiteFormat,
};
use zn_ui_theme::{
    ColorSchemeId, Dir, FontChoice, ThemeMode, ThemeTokens, TopChromePlatform, bind_text_input_keys,
};

fn open_state(fixture: &TempLibraryFixture, cx: &mut TestAppContext) -> Entity<AppState> {
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));
    cx.run_until_parked();
    state
}

/// What Zinc puts on the clipboard, newest last.
fn record_clipboard(state: &Entity<AppState>, cx: &mut TestAppContext) -> Arc<Mutex<Vec<String>>> {
    let copied: Arc<Mutex<Vec<String>>> = Arc::default();
    let writes = copied.clone();
    state.update(cx, |st, _| {
        st.set_rich_clipboard_writer(Arc::new(move |plain, _| {
            writes.lock().unwrap().push(plain.to_owned());
            true
        }));
    });
    copied
}

fn last(copied: &Mutex<Vec<String>>) -> String {
    copied.lock().unwrap().last().cloned().unwrap_or_default()
}

fn resize(vcx: &mut VisualTestContext, w: f32, h: f32) {
    vcx.simulate_resize(size(px(w), px(h)));
    vcx.run_until_parked();
}

fn bounds(vcx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    vcx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is not shown"))
}

fn click(vcx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(vcx, selector).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

fn open_window(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
) -> (Entity<IntegrationDialogView>, VisualTestContext) {
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
    let mut vcx = vcx.clone();
    resize(&mut vcx, 600., 600.);
    (view, vcx)
}

fn is_window_open(state: &Entity<AppState>, cx: &mut VisualTestContext) -> bool {
    cx.read(|cx| {
        matches!(
            state.read(cx).open_dialog,
            Some(ActiveDialog::IntegrationDialog(_))
        )
    })
}

fn type_text(vcx: &mut VisualTestContext, text: &str) {
    vcx.simulate_input(text);
    vcx.run_until_parked();
}

#[gpui::test]
fn the_button_opens_and_closes_and_its_menu_takes_the_selected_papers(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-button").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let copied = record_clipboard(&state, cx);
    let st = state.clone();
    let (_bar, vcx) = cx.add_window_view(move |_, cx| TopBarView::new(st, cx));
    resize(vcx, 1400., 300.);

    click(vcx, "topbar-cite");
    assert!(is_window_open(&state, vcx));
    click(vcx, "topbar-cite");
    assert!(!is_window_open(&state, vcx), "the second click closes it");

    let menu = |vcx: &mut VisualTestContext| {
        vcx.read(|cx| state.read(cx).open_menu.clone().expect("the menu is open"))
    };
    let take_along = |items: &[PopupMenuItem]| {
        items
            .iter()
            .find_map(|item| match item {
                PopupMenuItem::Action {
                    action: MenuAction::OpenCitePickerWithSelection,
                    disabled,
                    ..
                } => Some(!disabled),
                _ => None,
            })
            .expect("the menu has the entry")
    };
    state.update(vcx, |st, _| {
        st.selected_keys.clear();
        st.primary_selected = None;
    });
    click(vcx, "topbar-cite-menu");
    assert!(!take_along(&menu(vcx).items), "nothing is selected");
    state.update(vcx, |st, cx| {
        st.close_menu(cx);
        st.selected_keys = [
            seed_keys::NOTE_RICH_V9,
            seed_keys::ITEM_LANCET,
            seed_keys::ITEM_NEJM,
        ]
        .map(str::to_owned)
        .to_vec();
    });
    click(vcx, "topbar-cite-menu");
    let opened = menu(vcx);
    assert!(take_along(&opened.items));
    let button = bounds(vcx, "topbar-cite-group");
    assert_eq!(opened.position.x, button.left());
    assert!(opened.position.y >= button.bottom());

    // A note stands for its paper, and no paper comes twice.
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    state.update(vcx, |st, cx| {
        st.set_universal_picker_last_format(UniversalCiteFormat::CitationKey, cx);
        st.run_menu_action(MenuAction::OpenCitePickerWithSelection, cx);
    });
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| view.read(cx).cluster_len()), 2);
    let keys = last(&copied);
    assert_eq!(
        keys.split(',').count(),
        2,
        "both papers are ready to paste: {keys}"
    );
    assert!(!keys.contains(' ') && !keys.contains("ITEM"), "{keys}");
}

#[gpui::test]
fn the_button_leaves_the_tabs_and_window_buttons_alone(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-button-layout").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let st = state.clone();
    let (_bar, vcx) = cx.add_window_view(move |_, cx| TopBarView::new(st, cx));
    use TopChromePlatform::{LinuxClient, MacOs, NativeServer, Windows};
    for dir in [Dir::Ltr, Dir::Rtl] {
        for chrome in [NativeServer, Windows, LinuxClient, MacOs] {
            for (width, tabs) in [(1400., 1), (1400., 12), (900., 1), (900., 12), (480., 3)] {
                vcx.update(|_, cx| {
                    cx.update_global::<ThemeTokens, _>(|theme, _| theme.dir = dir);
                });
                state.update(vcx, |st, cx| {
                    st.top_chrome_override = Some(chrome);
                    while st.all_tabs_in_order().len() < tabs {
                        st.open_new_tab(cx);
                    }
                    while st.all_tabs_in_order().len() > tabs {
                        let tab = st.all_tabs_in_order().pop().unwrap();
                        if let zn_ui_state::ActiveTab::NewTab(id) = tab {
                            st.close_new_tab(&id, cx);
                        }
                    }
                    cx.notify();
                });
                resize(vcx, width, 120.);
                let case = format!("{dir:?} {chrome:?} {width} px, {tabs} tabs");
                let button = bounds(vcx, "topbar-cite-group");
                let strip = bounds(vcx, "topbar-tab-strip");
                let controls = bounds(vcx, "topbar-right-controls");
                let apart = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
                    a.right() <= b.left() + px(0.5) || b.right() <= a.left() + px(0.5)
                };
                assert!(apart(button, strip), "{case}: over the tabs");
                assert!(apart(button, controls), "{case}: over the other buttons");
                assert!(
                    button.left() >= px(0.) && button.right() <= px(width),
                    "{case}"
                );
                assert!(
                    controls.left() >= px(0.) && controls.right() <= px(width),
                    "{case}"
                );
                assert_eq!(
                    button.left() > strip.left(),
                    dir == Dir::Ltr,
                    "{case}: on the far side of the tabs"
                );
                let named = vcx.debug_bounds("topbar-cite-name").is_some();
                assert_eq!(named, width > 1050. && tabs < 6, "{case}: the name");
                let has_arrow = vcx.debug_bounds("topbar-cite-menu").is_some();
                assert_eq!(has_arrow, width > 500., "{case}: the arrow");
            }
        }
    }
    // Where the arrow has no room, a right click opens the menu.
    let at = bounds(vcx, "topbar-cite").center();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.read(|cx| state.read(cx).open_menu.is_some()));
}

#[gpui::test]
fn the_style_changes_by_keyboard_reaches_the_citation_and_is_remembered(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-style-keys").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let copied = record_clipboard(&state, cx);
    state.update(cx, |st, cx| {
        st.set_cite_style("apa".into(), cx);
        st.open_universal_cite_picker(cx);
    });
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(last(&copied).contains("Patel"), "{}", last(&copied));

    for (typed, style) in [
        ("vancouver", "vancouver"),
        ("ieee", "ieee"),
        ("lancet", "the-lancet"),
    ] {
        vcx.simulate_keystrokes("alt-s");
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("cite-picker-style-dropdown-menu")
                .is_some()
        );
        type_text(vcx, typed);
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(vcx.read(|cx| state.read(cx).cite_style.clone()), style);
        assert!(
            vcx.debug_bounds("cite-picker-style-dropdown-menu")
                .is_none()
        );
        let text = last(&copied);
        assert!(
            text.contains('1') && !text.contains("Patel"),
            "{style}: {text}"
        );
    }
    assert_eq!(
        vcx.read(|cx| state.read(cx).recent_cite_styles.clone()),
        ["the-lancet", "ieee", "vancouver"]
    );

    // The arrows go through the list; the second entry is the style used before.
    vcx.simulate_keystrokes("alt-s");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("cite-picker-recent-style-ieee").is_some());
    vcx.simulate_keystrokes("down enter");
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| state.read(cx).cite_style.clone()), "ieee");

    // The cursor is back in the library search, and Escape closes one thing at a time.
    vcx.update(|window, cx| {
        assert!(view.read(cx).input_focus_handle(cx).is_focused(window));
    });
    vcx.simulate_keystrokes("alt-s");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("cite-picker-style-dropdown-menu")
            .is_none()
    );
    assert!(is_window_open(&state, vcx));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!is_window_open(&state, vcx));
}

#[gpui::test]
fn a_click_elsewhere_closes_the_style_menu_and_nothing_else(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-style-click").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, cx| st.open_universal_cite_picker(cx));
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    click(vcx, "cite-picker-active-style-btn");
    let menu = bounds(vcx, "cite-picker-style-dropdown-menu");
    assert!(
        menu.bottom() <= px(600.) && menu.right() <= px(600.) && menu.left() >= px(0.),
        "the menu fits the window: {menu:?}"
    );
    let result = bounds(vcx, "integration-result-0");
    vcx.simulate_click(point(px(40.), result.center().y), Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("cite-picker-style-dropdown-menu")
            .is_none()
    );
    assert_eq!(
        vcx.read(|cx| view.read(cx).cluster_len()),
        0,
        "the click did not choose a paper"
    );
    // The button itself closes its menu too.
    click(vcx, "cite-picker-active-style-btn");
    click(vcx, "cite-picker-active-style-btn");
    assert!(
        vcx.debug_bounds("cite-picker-style-dropdown-menu")
            .is_none()
    );
}

#[gpui::test]
fn formats_that_only_name_the_paper_need_no_style_or_details(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-keys").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let copied = record_clipboard(&state, cx);
    state.update(cx, |st, cx| st.open_universal_cite_picker(cx));
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    for name in ["patel2026foundation", "smith2026enhanced"] {
        type_text(vcx, name);
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
    }
    click(vcx, "integration-suppress-author");
    for (keys, format) in [
        ("alt-4", UniversalCiteFormat::Latex),
        ("alt-5", UniversalCiteFormat::Pandoc),
        ("alt-6", UniversalCiteFormat::Scannable),
        ("alt-7", UniversalCiteFormat::CitationKey),
    ] {
        vcx.simulate_keystrokes(keys);
        vcx.run_until_parked();
        assert_eq!(vcx.read(|cx| view.read(cx).universal_format()), format);
        vcx.simulate_keystrokes("alt-s");
        vcx.run_until_parked();
        click(vcx, "cite-picker-active-style-btn");
        assert!(
            vcx.debug_bounds("cite-picker-style-dropdown-menu")
                .is_none(),
            "{format:?}"
        );
    }
    assert_eq!(last(&copied), "patel2026foundation,smith2026enhanced");
    assert!(vcx.debug_bounds("integration-suppress-author").is_none());
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|cx| view.read(cx).universal_format()),
        UniversalCiteFormat::PlainText,
        "Tab goes round all of them"
    );
    assert!(vcx.debug_bounds("integration-suppress-author").is_some());
}

#[gpui::test]
fn enter_copies_and_it_knows_whether_zinc_or_another_app_opened_it(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-from-zinc").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let front: Arc<Mutex<Option<String>>> = Arc::default();
    let asked = front.clone();
    let copied = record_clipboard(&state, cx);
    let pasted = Arc::new(AtomicUsize::new(0));
    let pastes = pasted.clone();
    state.update(cx, |st, cx| {
        st.set_system_paste_fn(Arc::new(move || {
            pastes.fetch_add(1, Ordering::SeqCst);
            true
        }));
        st.set_foreground_app_fn(Arc::new(move || asked.lock().unwrap().clone()));
        // No window of Zinc is in front: the shortcut was pressed in an app we cannot name.
        st.open_universal_cite_picker(cx);
        assert!(!st.is_picker_from_zinc());
        st.toggle_citation_manager(cx);
    });

    let st = state.clone();
    let (_bar, vcx) = cx.add_window_view(move |_, cx| TopBarView::new(st, cx));
    vcx.update(|window, _| window.activate_window());
    resize(vcx, 1400., 200.);
    click(vcx, "topbar-cite");
    assert!(vcx.read(|cx| state.read(cx).is_picker_from_zinc()));
    cite_by_keyboard(&state, cx);
    assert!(last(&copied).contains("Patel"), "{}", last(&copied));

    *front.lock().unwrap() = Some("winword".into());
    state.update(cx, |st, cx| st.open_universal_cite_picker(cx));
    assert!(!state.read_with(cx, |st, _| st.is_picker_from_zinc()));
    cite_by_keyboard(&state, cx);
    assert_eq!(pasted.load(Ordering::SeqCst), 0, "only Insert pastes");
}

/// Chooses a paper and confirms with Enter, which closes the Citation Manager.
fn cite_by_keyboard(state: &Entity<AppState>, cx: &mut TestAppContext) {
    let (_view, mut window) = open_window(state, cx);
    type_text(&mut window, "patel2026foundation");
    window.simulate_keystrokes("enter");
    window.run_until_parked();
    window.simulate_keystrokes("enter");
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(500));
    window.run_until_parked();
    assert!(!is_window_open(state, &mut window));
}

#[gpui::test]
fn kept_at_the_side_it_opens_there_until_it_is_a_window_again(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-docked").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, cx| {
        st.run_menu_action(MenuAction::ToggleCitationManagerDocked, cx);
        assert!(st.edge_cite_sidebar_open && st.open_dialog.is_none());
        st.toggle_citation_manager(cx);
        assert!(!st.is_citation_manager_open());
        // The shortcut and the button open it at the side from now on.
        st.open_universal_cite_picker(cx);
        assert!(st.edge_cite_sidebar_open && st.open_dialog.is_none());
        // A click on the button first takes the focus from the sidebar, which closes it.
        st.leave_edge_cite_sidebar(cx);
        st.toggle_citation_manager(cx);
        assert!(
            !st.is_citation_manager_open(),
            "one click must not close and open it"
        );
        st.toggle_citation_manager(cx);
        assert!(st.edge_cite_sidebar_open);

        st.run_menu_action(MenuAction::ToggleCitationManagerDocked, cx);
        assert!(!st.edge_cite_sidebar_open && st.open_dialog.is_some());
        assert!(!st.universal_picker_edge_tab_enabled);
    });
}

#[gpui::test]
fn the_sidebar_has_the_same_menus(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-sidebar-menus").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let copied = record_clipboard(&state, cx);
    state.update(cx, |st, cx| {
        st.set_cite_style("apa".into(), cx);
        st.set_edge_cite_sidebar_open(true, cx);
    });
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    resize(vcx, EDGE_CITE_SIDEBAR_W, 720.);
    vcx.update(|window, cx| window.focus(&view.read(cx).input_focus_handle(cx), cx));
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("alt-s");
    vcx.run_until_parked();
    let menu = bounds(vcx, "edge-cite-style-dropdown-menu");
    assert!(
        menu.left() >= px(0.) && menu.right() <= px(EDGE_CITE_SIDEBAR_W),
        "{menu:?}"
    );
    type_text(vcx, "ieee");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(last(&copied), "[1]");
    vcx.simulate_keystrokes("alt-7");
    vcx.run_until_parked();
    assert_eq!(last(&copied), "patel2026foundation");
    vcx.update(|window, cx| {
        assert!(view.focus_handle(cx).contains_focused(window, cx));
    });
}

/// Every option of the Citation Manager, as a tuple that can be compared.
fn options(st: &AppState) -> impl PartialEq + std::fmt::Debug + use<> {
    (
        (st.cite_style.clone(), st.recent_cite_styles.clone()),
        (
            st.universal_picker_default_format,
            st.universal_picker_last_format,
            st.universal_picker_app_formats.clone(),
        ),
        (
            st.citation_manager_tab,
            st.universal_picker_pinned,
            st.citation_manager_docked,
        ),
        (st.citation_window.clone(), st.edge_cite_sidebar_width),
    )
}

#[gpui::test]
fn every_option_is_there_after_a_restart(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-restart").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let fresh = state.read_with(cx, |st, _| options(st));
    let front: Arc<Mutex<Option<String>>> = Arc::default();
    let asked = front.clone();
    state.update(cx, |st, cx| {
        st.set_foreground_app_fn(Arc::new(move || asked.lock().unwrap().clone()));
        st.open_universal_cite_picker(cx);
    });
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    click(vcx, "integration-mode-library");
    click(vcx, "cite-picker-pin-btn");
    view.update(vcx, |view, cx| {
        view.set_universal_format(UniversalCiteFormat::CitationKey, cx)
    });
    *front.lock().unwrap() = Some("texstudio".into());
    state.update(vcx, |st, cx| st.open_universal_cite_picker(cx));
    vcx.run_until_parked();
    view.update(vcx, |view, cx| {
        view.set_universal_format(UniversalCiteFormat::CitationKey, cx)
    });
    state.update(vcx, |st, cx| {
        st.set_cite_style("nature".into(), cx);
        st.set_cite_style("ieee".into(), cx);
        st.set_universal_picker_default_format(UniversalCiteFormat::CitationKey, cx);
        st.set_edge_cite_sidebar_width(512., cx);
        st.set_citation_manager_docked(true, cx);
        st.set_citation_window(
            CitationWindowPlace {
                position: Some((40., 60.)),
                size: Some((640., 700.)),
                display: None,
            },
            cx,
        );
    });
    vcx.executor().advance_clock(Duration::from_millis(250));
    vcx.run_until_parked();
    let set = state.read_with(vcx, |st, _| {
        assert_eq!(st.citation_manager_tab, CitationTab::Library);
        assert!(st.universal_picker_pinned);
        options(st)
    });
    assert_ne!(fresh, set);

    // Nothing was closed or quit: every change was saved when it was made.
    let again = open_state(&fixture, cx);
    assert_eq!(again.read_with(cx, |st, _| options(st)), set);
    again.update(cx, |st, cx| {
        st.set_citation_manager_docked(false, cx);
        st.open_universal_cite_picker(cx);
        assert_eq!(
            st.effective_universal_picker_format(),
            UniversalCiteFormat::CitationKey
        );
    });
    let (view, mut window) = open_window(&again, cx);
    assert_eq!(
        window.read(|cx| view.read(cx).cluster_len()),
        0,
        "papers are not remembered"
    );
}

#[gpui::test]
fn the_app_and_a_citation_manager_on_its_own_keep_each_others_changes(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-two-processes").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app = open_state(&fixture, cx);
    app.update(cx, |st, cx| st.set_cite_style("apa".into(), cx));
    let alone = open_state(&fixture, cx);
    alone.update(cx, |st, cx| {
        st.set_cite_style("nature".into(), cx);
        st.set_universal_picker_last_format(UniversalCiteFormat::Pandoc, cx);
    });
    // The app saves something else, and knows nothing of that yet.
    app.update(cx, |st, _| {
        st.right_open = !st.right_open;
        st.save_prefs_now();
    });
    let right_open = app.read_with(cx, |st, _| st.right_open);
    let saved = open_state(&fixture, cx);
    saved.read_with(cx, |st, _| {
        assert_eq!(st.cite_style, "nature");
        assert_eq!(
            st.universal_picker_last_format,
            Some(UniversalCiteFormat::Pandoc)
        );
        assert_eq!(st.right_open, right_open);
    });
    app.update(cx, |st, cx| {
        st.open_universal_cite_picker(cx);
        assert_eq!(
            st.cite_style, "nature",
            "it reads the options again when it opens"
        );
        assert_eq!(
            st.effective_universal_picker_format(),
            UniversalCiteFormat::Pandoc
        );
    });
}

#[test]
fn an_older_zinc_reads_the_settings_and_a_newer_format_costs_no_other_setting() {
    use UniversalCiteFormat::{CitationKey, Latex, PlainText};
    let mut prefs = PersistedPrefs::default();
    let apps = [
        ("code".to_owned(), CitationKey),
        ("texstudio".to_owned(), Latex),
    ];
    let formats = (CitationKey, Some(CitationKey), apps.into_iter().collect());
    prefs.set_picker_formats(formats.clone());
    let json = serde_json::to_value(&prefs).unwrap();
    // The names version 0.10 knows, in the fields it reads.
    assert_eq!(json["universal_picker_default_format"], "plain");
    assert!(json["universal_picker_last_format"].is_null());
    assert_eq!(
        json["universal_picker_app_formats"],
        serde_json::json!({ "texstudio": "latex" })
    );
    let read: PersistedPrefs = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(read.picker_formats(), formats);

    let mut newer = json;
    newer["cite_style"] = "nature".into();
    newer["universal_picker_default_format"] = "some-later-format".into();
    newer["citation_key_format"] = serde_json::json!({});
    newer["citation_manager_tab"] = "some-later-tab".into();
    let read: PersistedPrefs = serde_json::from_value(newer).unwrap();
    assert_eq!(read.cite_style, "nature");
    assert_eq!(read.picker_formats().0, PlainText);
}

#[gpui::test]
fn page_suggestion_never_auto_fills_and_works_in_window_sidebar_and_word_dialog(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("cite-page-suggestion").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let copied = record_clipboard(&state, cx);

    // Open a reader tab for Patel with a printed PDF page label ("iv").
    state.update(cx, |st, cx| {
        st.set_cite_style("apa".into(), cx);
        st.reader_tabs.push(ReaderTabInfo {
            id: seed_keys::ATT_LANCET_PDF.into(),
            item_key: seed_keys::ITEM_LANCET.into(),
            title: "Patel PDF".into(),
            file_path: None,
            content_type: "application/pdf".into(),
        });
        st.select_tab(ActiveTab::Reader(seed_keys::ATT_LANCET_PDF.into()), cx);
        st.set_reader_tab_page_label(
            seed_keys::ATT_LANCET_PDF,
            seed_keys::ITEM_LANCET,
            ReaderPageSuggestion::printed("iv"),
            cx,
        );
        st.open_universal_cite_picker(cx);
    });

    // 1. Citation Manager window: never auto-fills; Down then Enter accepts; Escape/typing dismisses only the suggestion.
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some(String::new()),
        "open reader page must never be inserted automatically"
    );
    assert!(
        !last(&copied).contains("iv"),
        "clipboard must not include unaccepted page: {}",
        last(&copied)
    );
    assert!(
        vcx.debug_bounds("integration-page-suggestion").is_some(),
        "page suggestion should be shown for the open reader paper"
    );

    // Focus page field -> Down then Enter takes the suggestion without closing the window.
    vcx.update(|win, cx| win.focus(&view.read(cx).locator_focus_handle(cx), cx));
    vcx.simulate_keystrokes("down enter");
    vcx.run_until_parked();
    assert!(is_window_open(&state, vcx), "accepting suggestion must keep dialog open");
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some("iv".to_owned())
    );
    assert!(
        vcx.debug_bounds("integration-page-suggestion").is_none(),
        "suggestion hides once locator is non-empty"
    );
    assert!(
        last(&copied).contains("iv"),
        "clipboard should include accepted page: {}",
        last(&copied)
    );

    // Escape in the page field dismisses ONLY the suggestion; a second Escape closes the window.
    state.update(vcx, |st, cx| {
        st.set_reader_tab_page_label(
            seed_keys::ATT_LANCET_PDF,
            seed_keys::ITEM_LANCET,
            ReaderPageSuggestion::file_page("6"),
            cx,
        );
        st.open_universal_cite_picker(cx);
    });
    vcx.run_until_parked();
    vcx.update(|win, cx| win.focus(&view.read(cx).input_focus_handle(cx), cx));
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("integration-page-suggestion").is_some());
    vcx.update(|win, cx| win.focus(&view.read(cx).locator_focus_handle(cx), cx));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        is_window_open(&state, vcx),
        "first Escape must dismiss only the suggestion"
    );
    assert!(vcx.debug_bounds("integration-page-suggestion").is_none());
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some(String::new())
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!is_window_open(&state, vcx), "second Escape closes the dialog");

    // Typing in the page field dismisses the suggestion; one click takes it when fresh.
    state.update(vcx, |st, cx| st.open_universal_cite_picker(cx));
    vcx.run_until_parked();
    vcx.update(|win, cx| win.focus(&view.read(cx).input_focus_handle(cx), cx));
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    vcx.update(|win, cx| win.focus(&view.read(cx).locator_focus_handle(cx), cx));
    type_text(vcx, "99");
    assert!(vcx.debug_bounds("integration-page-suggestion").is_none());
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some("99".to_owned())
    );

    // 2. Citation Manager sidebar: same never-auto-fill + click + Down/Enter + Escape behavior.
    state.update(cx, |st, cx| {
        st.open_dialog = None;
        st.set_reader_tab_page_label(
            seed_keys::ATT_LANCET_PDF,
            seed_keys::ITEM_LANCET,
            ReaderPageSuggestion::printed("327"),
            cx,
        );
        st.set_edge_cite_sidebar_open(true, cx);
    });
    let st_side = state.clone();
    let (sidebar, svcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st_side, cx));
    resize(svcx, EDGE_CITE_SIDEBAR_W, 720.);
    svcx.update(|win, cx| win.focus(&sidebar.read(cx).input_focus_handle(cx), cx));
    type_text(svcx, "patel2026foundation");
    svcx.simulate_keystrokes("enter");
    svcx.run_until_parked();
    assert_eq!(
        svcx.read(|cx| sidebar.read(cx).active_locator_for_test().map(str::to_owned)),
        Some(String::new())
    );
    assert!(svcx.debug_bounds("edge-cite-page-suggestion").is_some());
    svcx.update(|win, cx| win.focus(&sidebar.read(cx).locator_focus_handle(cx), cx));
    svcx.simulate_keystrokes("escape");
    svcx.run_until_parked();
    assert!(
        svcx.read(|cx| state.read(cx).edge_cite_sidebar_open),
        "first Escape in sidebar must dismiss only the suggestion"
    );
    assert!(svcx.debug_bounds("edge-cite-page-suggestion").is_none());

    // Re-add fresh item after clearing chip, then accept via Down then Enter.
    click(svcx, "edge-cite-chip-remove-0");
    svcx.update(|win, cx| win.focus(&sidebar.read(cx).input_focus_handle(cx), cx));
    type_text(svcx, "patel2026foundation");
    svcx.simulate_keystrokes("enter");
    svcx.run_until_parked();
    assert!(svcx.debug_bounds("edge-cite-page-suggestion").is_some());
    svcx.update(|win, cx| win.focus(&sidebar.read(cx).locator_focus_handle(cx), cx));
    svcx.simulate_keystrokes("down enter");
    svcx.run_until_parked();
    assert_eq!(
        svcx.read(|cx| sidebar.read(cx).active_locator_for_test().map(str::to_owned)),
        Some("327".to_owned())
    );
    assert!(
        last(&copied).contains("327"),
        "sidebar clipboard should include accepted page: {}",
        last(&copied)
    );
    assert!(svcx.read(|cx| state.read(cx).edge_cite_sidebar_open));

    // 3. Word / LibreOffice Add Citation (click takes suggestion) & Edit Citation (keeps existing page, no suggestion).
    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
            id: "wp-add-1".into(),
            secret: "sec".into(),
            kind: "citation".into(),
            payload: serde_json::json!({
                "items": [],
                "style": "apa"
            }),
        }));
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|win, cx| win.focus(&view.read(cx).input_focus_handle(cx), cx));
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some(String::new())
    );
    click(vcx, "integration-page-suggestion");
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some("327".to_owned())
    );

    // Edit Citation with an existing locator keeps its page and offers NO suggestion over it.
    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
            id: "wp-edit-1".into(),
            secret: "sec".into(),
            kind: "citation".into(),
            payload: serde_json::json!({
                "items": [{
                    "key": seed_keys::ITEM_LANCET,
                    "title": "Diagnostic accuracy of foundation models in multi-centre radiology workflows",
                    "creators": "Patel, Vance",
                    "year": "2026",
                    "locator": "42",
                    "label": "page"
                }],
                "style": "apa"
            }),
        }));
        cx.notify();
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|cx| view.read(cx).active_locator_for_test().map(str::to_owned)),
        Some("42".to_owned())
    );
    assert!(
        vcx.debug_bounds("integration-page-suggestion").is_none(),
        "edited citation with an existing page must never show a page suggestion"
    );
}

#[gpui::test]
fn page_suggestion_keeps_footer_buttons_inside_default_window_and_fits_narrow_and_large_text(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("cite-page-suggestion-layout").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);

    state.update(cx, |st, cx| {
        st.set_cite_style("apa".into(), cx);
        st.reader_tabs.push(ReaderTabInfo {
            id: seed_keys::ATT_LANCET_PDF.into(),
            item_key: seed_keys::ITEM_LANCET.into(),
            title: "Patel PDF".into(),
            file_path: None,
            content_type: "application/pdf".into(),
        });
        st.select_tab(ActiveTab::Reader(seed_keys::ATT_LANCET_PDF.into()), cx);
        st.set_reader_tab_page_label(
            seed_keys::ATT_LANCET_PDF,
            seed_keys::ITEM_LANCET,
            ReaderPageSuggestion::printed("322"),
            cx,
        );
        st.open_universal_cite_picker(cx);
    });

    // 1. Default Citation Manager window size (600x600): Copy and Insert buttons must stay
    // completely inside the window even with a page suggestion visible.
    let (win_w, win_h) = integration_dialog_desired_size(UNIVERSAL_CITE_DIALOG_KIND, true, true);
    let (view, mut window) = open_window(&state, cx);
    let vcx = &mut window;
    resize(vcx, win_w, win_h);
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    let chip = bounds(vcx, "integration-page-suggestion");
    let cancel_btn = bounds(vcx, "integration-citation-cancel");
    let copy_btn = bounds(vcx, "cite-picker-copy-btn");
    let insert_btn = bounds(vcx, "cite-picker-insert-btn");
    assert!(
        cancel_btn.bottom() <= px(win_h - 4.),
        "Cancel button clipped at bottom of default Citation Manager window: cancel_btn={cancel_btn:?}, win_h={win_h}"
    );
    assert!(
        copy_btn.bottom() <= px(win_h - 4.),
        "Copy button clipped at bottom of default Citation Manager window: copy_btn={copy_btn:?}, win_h={win_h}"
    );
    assert!(
        insert_btn.bottom() <= px(win_h - 4.),
        "Insert button clipped at bottom of default Citation Manager window: insert_btn={insert_btn:?}, win_h={win_h}"
    );
    // Chip must sit inside the first (Page / Locator) column on the label row, not a full-width row.
    assert!(
        chip.right() <= px(win_w * 0.40) && chip.size.width < px(win_w * 0.30),
        "suggestion chip should fit compactly inside the locator column, got {chip:?}"
    );

    // At 150% text size with a file-page fallback ("PDF p. 322") in Light and Dark themes,
    // the chip stays intact inside the locator column without pushing into Prefix.
    state.update(vcx, |st, cx| {
        st.set_reader_tab_page_label(
            seed_keys::ATT_LANCET_PDF,
            seed_keys::ITEM_LANCET,
            ReaderPageSuggestion::file_page("322"),
            cx,
        );
    });
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        vcx.update(|_, cx| {
            cx.update_global::<ThemeTokens, _>(|theme, _| {
                *theme = ThemeTokens::build(
                    mode,
                    ColorSchemeId::default(),
                    "",
                    FontChoice::default(),
                    13.0,
                );
                theme.scale = 1.5;
            });
        });
        resize(vcx, win_w, win_h);
        let scaled_chip = bounds(vcx, "integration-page-suggestion");
        assert!(
            scaled_chip.right() <= px(win_w * 0.40) && scaled_chip.size.width > px(40.),
            "150% file-page chip must fit inside locator column ({mode:?}): {scaled_chip:?}"
        );
    }
    vcx.update(|_, cx| {
        cx.update_global::<ThemeTokens, _>(|theme, _| {
            *theme = ThemeTokens::build(
                ThemeMode::Light,
                ColorSchemeId::default(),
                "",
                FontChoice::default(),
                13.0,
            );
        });
    });

    // 2. Word / LibreOffice default size (600x580): Insert Citation button stays inside window.
    let (wp_w, wp_h) = integration_dialog_desired_size("citation", true, true);
    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
            id: "wp-layout-1".into(),
            secret: "sec".into(),
            kind: "citation".into(),
            payload: serde_json::json!({
                "items": [],
                "style": "apa"
            }),
        }));
        cx.notify();
    });
    resize(vcx, wp_w, wp_h);
    vcx.update(|win, cx| win.focus(&view.read(cx).input_focus_handle(cx), cx));
    type_text(vcx, "patel2026foundation");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let wp_submit = bounds(vcx, "integration-citation-submit");
    assert!(
        wp_submit.bottom() <= px(wp_h - 4.),
        "Word Insert Citation button clipped at bottom: submit={wp_submit:?}, wp_h={wp_h}"
    );

    // 3. Narrow sidebar at 150% text size with a PDF file page fallback (no printed label),
    // in both light and dark themes: chip fits inside the sidebar without clipping.
    const NARROW_SIDEBAR_W: f32 = 320.0;
    state.update(cx, |st, cx| {
        st.open_dialog = None;
        st.set_reader_tab_page_label(
            seed_keys::ATT_LANCET_PDF,
            seed_keys::ITEM_LANCET,
            ReaderPageSuggestion::file_page("2"),
            cx,
        );
        st.set_edge_cite_sidebar_open(true, cx);
    });
    let st_side = state.clone();
    let (sidebar, svcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st_side, cx));
    svcx.update(|_, cx| {
        cx.update_global::<ThemeTokens, _>(|theme, _| theme.scale = 1.5);
    });
    resize(svcx, NARROW_SIDEBAR_W, 720.);
    svcx.update(|win, cx| win.focus(&sidebar.read(cx).input_focus_handle(cx), cx));
    type_text(svcx, "patel2026foundation");
    svcx.simulate_keystrokes("enter");
    svcx.run_until_parked();

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        svcx.update(|_, cx| {
            cx.update_global::<ThemeTokens, _>(|theme, _| {
                *theme = ThemeTokens::build(
                    mode,
                    ColorSchemeId::default(),
                    "",
                    FontChoice::default(),
                    13.0,
                );
                theme.scale = 1.5;
            });
        });
        resize(svcx, NARROW_SIDEBAR_W, 720.);
        let side_chip = bounds(svcx, "edge-cite-page-suggestion");
        assert!(
            side_chip.right() <= px(NARROW_SIDEBAR_W),
            "sidebar chip overflowed at narrow width + 150% text ({mode:?}): {side_chip:?}"
        );
        assert!(
            side_chip.size.width > px(24.),
            "sidebar chip collapsed at narrow width + 150% text ({mode:?}): {side_chip:?}"
        );
    }
}
