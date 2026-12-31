//! The sections of the left sidebar: dragging a heading, the arrow keys, the buttons in Settings,
//! the saved order, and folded sections.

use gpui::{
    AppContext as _, Entity, IntoElement as _, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px, size,
};
use zn_base::traits::SqlBackend as _;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_chrome::SidebarView;
use zn_ui_settings::SettingsView;
use zn_ui_state::SidebarSection::{self, *};
use zn_ui_state::{AppState, ItemSection, LibraryView, MenuAction, PopupMenuItem};

const HEADINGS: [(&str, SidebarSection); 4] = [
    ("sidebar-hdr-library", Library),
    ("sidebar-hdr-searches", SavedSearches),
    ("sidebar-hdr-collections", Collections),
    ("sidebar-hdr-groups", GroupLibraries),
];

/// A library with one group.
fn library(name: &str) -> TempLibraryFixture {
    let fixture = TempLibraryFixture::seeded(name).expect("fixture");
    fixture
        .open_db()
        .expect("open library")
        .execute(
            "INSERT INTO libraries(id, type, group_id, name) VALUES(2, 'group', 99, 'Lab group')",
            &[],
        )
        .expect("insert group library");
    fixture
}

fn open(fixture: &TempLibraryFixture) -> AppState {
    AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open")
}

fn state(fixture: &TempLibraryFixture, cx: &mut TestAppContext) -> Entity<AppState> {
    let app = open(fixture);
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    cx.new(|_| app)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
fn a_folded_section_stays_folded_after_a_restart(cx: &mut TestAppContext) {
    let fixture = library("sidebar-folded");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = state(&fixture, cx);
    let (_, cx) = cx.add_window_view(move |_, cx| SidebarView::new(state, cx));
    cx.simulate_resize(size(px(260.), px(900.)));
    for (heading, _) in HEADINGS {
        redraw(cx);
        let place = cx.debug_bounds(heading).unwrap().center();
        cx.simulate_click(place, Modifiers::default());
    }
    let app = open(&fixture);
    let still_open = [
        app.library_section_open,
        app.searches_section_open,
        app.collections_section_open,
        app.groups_section_open,
    ];
    assert_eq!(still_open, [false; 4]);
}

#[gpui::test]
fn a_group_can_be_hidden_and_shown_again(cx: &mut TestAppContext) {
    let fixture = library("sidebar-hide-group");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = state(&fixture, cx);
    let st = state.clone();
    let (sidebar, cx) = cx.add_window_view(move |_, cx| SidebarView::new(st, cx));
    cx.simulate_resize(size(px(260.), px(900.)));
    state.update(cx, |st, cx| st.switch_library(2, LibraryView::MyLibrary, cx));
    redraw(cx);
    let (group, eye) = ("group-lib-2", "group-lib-eye-2");
    let click_eye = |cx: &mut VisualTestContext| {
        let place = cx.debug_bounds(eye).unwrap().center();
        cx.simulate_click(place, Modifiers::default());
        redraw(cx);
    };
    let hide = |cx: &mut VisualTestContext| {
        state.update(cx, |st, cx| st.run_menu_action(MenuAction::ToggleGroupHidden(2), cx));
        redraw(cx);
    };

    // Nothing appears under the pointer. The menu of the group hides it.
    let row = cx.debug_bounds(group).expect("the group").center();
    cx.simulate_mouse_move(row, None, Modifiers::default());
    redraw(cx);
    assert!(cx.debug_bounds(eye).is_none(), "only a hidden group has an eye");
    cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::default());
    assert!(cx.read(|cx| state.read(cx).open_menu.is_some()));
    hide(cx);
    assert!(cx.debug_bounds(group).is_none(), "the group is not in the list");
    assert_eq!(cx.read(|cx| state.read(cx).library_id), 1, "the open group is hidden, so My Library opens");
    assert_eq!(drawn(cx), [Library, SavedSearches, Collections, GroupLibraries], "the heading has the menu");
    assert_eq!(open(&fixture).hidden_groups, [99], "the next start hides it too");

    // A link can still open it. Then it is in the list.
    state.update(cx, |st, cx| st.switch_library(2, LibraryView::MyLibrary, cx));
    redraw(cx);
    assert!(cx.debug_bounds(eye).is_some());
    state.update(cx, |st, cx| st.switch_library(1, LibraryView::MyLibrary, cx));
    redraw(cx);
    assert!(cx.debug_bounds(group).is_none());

    // The menu of the heading.
    let heading = cx.debug_bounds("sidebar-hdr-groups").unwrap().center();
    cx.simulate_mouse_down(heading, MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(heading, MouseButton::Right, Modifiers::default());
    assert!(cx.read(|cx| state.read(cx).open_menu.is_some()));
    state.update(cx, |st, cx| st.run_menu_action(MenuAction::ToggleShowHiddenGroups, cx));
    redraw(cx);
    click_eye(cx);
    assert!(cx.read(|cx| state.read(cx).hidden_groups.is_empty()));
    assert_eq!(cx.read(|cx| state.read(cx).library_id), 1, "the eye does not open the group");

    // While hidden groups are shown, hiding the open one leaves it open.
    state.update(cx, |st, cx| st.switch_library(2, LibraryView::MyLibrary, cx));
    redraw(cx);
    hide(cx);
    assert_eq!(cx.read(|cx| state.read(cx).library_id), 2);
    click_eye(cx);

    // No group is hidden now, but the switch in the menu can still be turned off. The keyboard opens the menu too.
    cx.update(|window, cx| window.focus(&gpui::Focusable::focus_handle(sidebar.read(cx), cx), cx));
    cx.simulate_keystrokes("shift-f10");
    let menu = state.update(cx, |st, _| st.open_menu.take()).expect("the menu of the group");
    let entries: Vec<_> = menu
        .items
        .iter()
        .filter_map(|item| match item {
            PopupMenuItem::Action { label, checked, disabled, .. } => Some((label.as_str(), *checked, *disabled)),
            _ => None,
        })
        .collect();
    assert_eq!(entries, [("Hide Group", false, false), ("Show Hidden Groups", true, false)]);
    state.update(cx, |st, cx| st.run_menu_action(MenuAction::ToggleShowHiddenGroups, cx));

    // With several libraries selected, only the hidden one is left out.
    state.update(cx, |st, cx| {
        st.switch_library(1, LibraryView::MyLibrary, cx);
        st.set_view(LibraryView::Trash, cx);
        st.toggle_select_view(2, LibraryView::MyLibrary, cx);
        st.run_menu_action(MenuAction::ToggleGroupHidden(2), cx);
    });
    let open_now = cx.read(|cx| {
        let st = state.read(cx);
        (st.library_id, st.view.clone(), st.selected_views.len())
    });
    assert_eq!(open_now, (1, LibraryView::Trash, 0));
}

/// The headings in the window, top to bottom.
fn drawn(cx: &mut VisualTestContext) -> Vec<SidebarSection> {
    let mut found: Vec<_> = HEADINGS
        .into_iter()
        .filter_map(|(id, section)| cx.debug_bounds(id).map(|b| (b.top(), section)))
        .collect();
    found.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    found.into_iter().map(|(_, section)| section).collect()
}

fn drag(cx: &mut VisualTestContext, from: &'static str, to: &'static str) {
    let (from, to) = (cx.debug_bounds(from).unwrap().center(), cx.debug_bounds(to).unwrap().center());
    let none = Modifiers::default();
    cx.simulate_mouse_down(from, MouseButton::Left, none);
    cx.simulate_mouse_move(from + point(px(0.), px(8.)), MouseButton::Left, none);
    cx.simulate_mouse_move(to, MouseButton::Left, none);
    cx.simulate_mouse_up(to, MouseButton::Left, none);
    redraw(cx);
}

#[gpui::test]
fn dragging_a_heading_moves_its_section_and_the_order_is_kept(cx: &mut TestAppContext) {
    let fixture = library("sidebar-drag");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = state(&fixture, cx);
    let st = state.clone();
    let (sidebar, cx) = cx.add_window_view(move |_, cx| SidebarView::new(st, cx));
    cx.simulate_resize(size(px(260.), px(900.)));
    redraw(cx);
    assert_eq!(drawn(cx), [Library, SavedSearches, Collections, GroupLibraries]);

    // Up: above the section it is dropped on.
    drag(cx, "sidebar-hdr-groups", "sidebar-hdr-collections");
    assert_eq!(drawn(cx), [Library, SavedSearches, GroupLibraries, Collections]);
    // Down: below it.
    drag(cx, "sidebar-hdr-library", "sidebar-hdr-groups");
    assert_eq!(drawn(cx), [SavedSearches, GroupLibraries, Library, Collections]);
    assert!(cx.read(|cx| state.read(cx).library_section_open), "a drag does not fold the section");
    assert_eq!(open(&fixture).sidebar_section_order, drawn(cx), "the next start uses the order");

    // The free space below the sections is the last place.
    drag(cx, "sidebar-hdr-library", "sidebar-below-sections");
    assert_eq!(drawn(cx), [SavedSearches, GroupLibraries, Collections, Library]);
    drag(cx, "sidebar-hdr-library", "sidebar-hdr-collections");
    assert_eq!(drawn(cx), [SavedSearches, GroupLibraries, Library, Collections]);

    // A click during which the pointer moves a little still folds the section, and moves nothing.
    drag(cx, "sidebar-hdr-collections", "sidebar-hdr-collections");
    assert!(!cx.read(|cx| state.read(cx).collections_section_open));
    assert_eq!(drawn(cx), [SavedSearches, GroupLibraries, Library, Collections]);

    // The arrow keys follow the order on the screen: My Library now comes after the group.
    cx.update(|window, cx| window.focus(&gpui::Focusable::focus_handle(sidebar.read(cx), cx), cx));
    state.update(cx, |st, cx| st.set_view(LibraryView::MyLibrary, cx));
    redraw(cx);
    cx.simulate_keystrokes("up");
    assert_eq!(cx.read(|cx| state.read(cx).library_id), 2);
}

#[gpui::test]
fn the_buttons_in_settings_move_a_section_and_reset_restores_the_order(cx: &mut TestAppContext) {
    let fixture = library("sidebar-settings");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = state(&fixture, cx);
    state.update(cx, |s, cx| s.open_settings(Some("sidebars"), cx));
    let st = state.clone();
    let (settings, cx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        for clicked in [false, true] {
            cx.run_until_parked();
            let settings = settings.clone();
            cx.draw(point(px(0.), px(0.)), size(px(1280.), px(1400.)), move |_, _| {
                settings.into_element()
            });
            if !clicked {
                let at = cx.debug_bounds(id).expect(id).center();
                cx.simulate_click(at, Modifiers::default());
            }
        }
        cx.read(|cx| state.read(cx).sidebar_section_order.clone())
    };
    assert_eq!(
        click(cx, "settings-sidebar-up-group-libraries"),
        [Library, SavedSearches, GroupLibraries, Collections]
    );
    assert_eq!(
        click(cx, "settings-sidebar-down-library"),
        [SavedSearches, Library, GroupLibraries, Collections]
    );
    // The first one cannot go up.
    assert_eq!(click(cx, "settings-sidebar-up-saved-searches")[0], SavedSearches);

    // Without a group, the sidebar does not show Group Libraries: one click moves past it.
    state.update(cx, |s, cx| {
        s.libraries.retain(|l| l.id == 1);
        s.move_item_section_before(ItemSection::Tags, Some(ItemSection::Info), cx);
    });
    click(cx, "settings-sidebar-up-collections");
    let shown = cx.read(|cx| state.read(cx).shown_sidebar_sections());
    assert_eq!(shown, [SavedSearches, Collections, Library]);
    assert!(cx.debug_bounds("settings-sidebar-up-group-libraries").is_none());

    state.update(cx, |s, _| {
        s.searches_section_open = false;
        s.groups_section_open = false;
        s.hidden_groups = vec![99];
    });
    assert_eq!(click(cx, "settings-sidebars-reset"), SidebarSection::DEFAULT_ORDER);
    assert!(cx.read(|cx| state.read(cx).searches_section_open && state.read(cx).groups_section_open));
    assert!(cx.read(|cx| state.read(cx).hidden_groups.is_empty()));
    let item_pane = cx.read(|cx| state.read(cx).item_section_order.clone());
    assert_eq!(item_pane, ItemSection::DEFAULT_ORDER);
}
