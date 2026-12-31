//! The tabs that were open when Zinc was last used are open again at the next start.

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::json;
use zn_base::traits::SqlBackend as _;
use zn_db::db::items::patch_item;
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys as key};
use zn_ui_state::{ActiveTab, AppState, LibraryView, SplitTabOrientation, SplitTabPane};

fn start(fixture: &TempLibraryFixture, after_crash: bool, cx: &mut TestAppContext) -> Entity<AppState> {
    let state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).unwrap();
    cx.update(|cx| {
        cx.set_global(state.build_theme_tokens());
        let state = cx.new(|_| state);
        state.update(cx, |st, cx| st.restore_open_tabs(after_crash, cx));
        zn_ui_state::backend::save_open_tabs_on_change(&state, cx);
        state
    })
}

/// The setting is off by default.
fn start_with_setting(fixture: &TempLibraryFixture, cx: &mut TestAppContext) -> Entity<AppState> {
    let state = start(fixture, false, cx);
    state.update(cx, |st, cx| {
        assert!(!st.reopen_tabs);
        st.reopen_tabs = true;
        st.save_prefs_now();
        cx.notify();
    });
    state
}

fn reader(id: &str) -> ActiveTab {
    ActiveTab::Reader(id.into())
}

fn note() -> ActiveTab {
    ActiveTab::Note(key::NOTE_RICH_V9.into())
}

/// Opens two papers and a note, with the note first in the strip.
fn open_tabs(state: &Entity<AppState>, cx: &mut TestAppContext) {
    state.update(cx, |st, cx| {
        assert_eq!(st.all_tabs_in_order(), [ActiveTab::Library]);
        st.open_attachment_tab(key::ATT_LANCET_PDF, "Lancet", key::ITEM_LANCET, cx);
        st.open_new_tab(cx);
        st.open_note_tab(key::NOTE_RICH_V9, "Notes", Some(key::ITEM_LANCET.into()), None, cx);
        st.open_attachment_tab(key::ATT_ARABIC_PDF, "Arabic", key::ITEM_ARABIC, cx);
        st.reorder_tab(&note(), &ActiveTab::Library, false, cx);
    });
}

#[gpui::test]
fn tabs_come_back_in_order_with_the_shown_one(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    open_tabs(&state, cx);
    state.update(cx, |st, cx| {
        st.toggle_pin_tab(&note(), cx);
        st.select_tab(reader(key::ATT_LANCET_PDF), cx);
    });
    drop(state);

    let state = start(&fixture, false, cx);
    let order = [
        note(),
        ActiveTab::Library,
        reader(key::ATT_LANCET_PDF),
        reader(key::ATT_ARABIC_PDF),
    ];
    state.read_with(cx, |st, _| {
        // The New Tab page has nothing to come back to.
        assert_eq!(st.all_tabs_in_order(), order);
        assert_eq!(st.active_tab, reader(key::ATT_LANCET_PDF));
        assert_eq!(st.pinned_tabs, [note()].into());
        assert!(st.reader_tabs[0].file_path.is_some());
        assert!(st.reader_tabs[0].title.starts_with("Diagnostic accuracy"));
        assert_eq!(st.note_tabs[0].parent_key.as_deref(), Some(key::ITEM_LANCET));
        assert!(st.toasts.is_empty());
    });

    // The window draws them, and only the shown paper is loaded.
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    cx.run_until_parked();

    // A closed tab stays closed.
    state.update(cx, |st, cx| st.close_reader_tab(key::ATT_LANCET_PDF, cx));
    cx.run_until_parked();
    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| {
        assert_eq!(st.all_tabs_in_order(), [note(), ActiveTab::Library, reader(key::ATT_ARABIC_PDF)]);
        assert_eq!(st.active_tab, ActiveTab::Library);
    });
}

#[gpui::test]
fn a_split_view_and_library_tabs_come_back(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-split").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    open_tabs(&state, cx);
    state.update(cx, |st, cx| {
        let collection = LibraryView::Collection(key::COL_SYSTEMS.into());
        st.open_library_tab(1, collection, String::new(), cx);
        st.select_tab(note(), cx);
        st.toggle_or_set_split(SplitTabOrientation::Horizontal, Some(reader(key::ATT_ARABIC_PDF)), cx);
        st.focus_split_pane(SplitTabPane::Primary, cx);
    });
    drop(state);

    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| {
        let split = st.tab_split.as_ref().expect("split view");
        assert_eq!(split.orientation, SplitTabOrientation::Horizontal);
        assert_eq!((&split.primary, &split.secondary), (&note(), &reader(key::ATT_ARABIC_PDF)));
        assert_eq!(split.focused, SplitTabPane::Primary);
        assert_eq!(st.active_tab, note());
        let [tab] = &st.extra_library_tabs[..] else { panic!("one library tab") };
        assert_eq!(tab.title, "Systems & Compilers");
        assert_eq!(tab.view, LibraryView::Collection(key::COL_SYSTEMS.into()));
        assert_eq!(st.active_library_tab_id.as_ref(), Some(&tab.id));
        assert_eq!(st.view, tab.view);
    });
}

#[gpui::test]
fn what_is_gone_is_left_out_without_a_message(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-gone").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    open_tabs(&state, cx);
    drop(state);

    // The first paper, and with it its note, goes to the trash; the file of the other is deleted.
    let db = fixture.open_db().unwrap();
    let trash = json!({ "deleted": 1 });
    patch_item(&db, key::ITEM_LANCET, trash.as_object().unwrap()).unwrap();
    db.execute("UPDATE attachments SET path = '/nowhere/paper.pdf'", &[]).unwrap();
    drop(db);

    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| {
        assert_eq!(st.all_tabs_in_order(), [ActiveTab::Library]);
        assert_eq!(st.active_tab, ActiveTab::Library);
        assert!(st.toasts.is_empty());
    });
}

#[gpui::test]
fn after_a_crash_the_library_is_shown(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-crash").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    open_tabs(&state, cx);
    drop(state);

    let state = start(&fixture, true, cx);
    state.read_with(cx, |st, _| {
        assert_eq!(st.all_tabs_in_order().len(), 4);
        assert_eq!(st.active_tab, ActiveTab::Library);
    });
}

#[gpui::test]
fn the_setting_is_off_until_it_is_switched_on(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-setting").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start(&fixture, false, cx);
    open_tabs(&state, cx);
    state.update(cx, |st, cx| st.open_settings(Some("general"), cx));
    let shown = state.clone();
    let (_, window) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    window.simulate_resize(size(px(1280.), px(2400.)));
    window.run_until_parked();
    let file = fixture.appdata_dir.join("open-tabs.json");
    assert!(!file.exists(), "nothing is saved while it is off");
    let switch = |cx: &mut VisualTestContext| {
        let at = cx.debug_bounds("settings-general-reopen-tabs").expect("the switch").center();
        cx.simulate_click(at, Modifiers::default());
        cx.run_until_parked();
    };

    // The tabs that are open now come back.
    switch(window);
    assert!(file.exists());
    let on = start(&fixture, false, window);
    on.read_with(window, |st, _| assert_eq!(st.all_tabs_in_order().len(), 4));

    switch(window);
    let off = start(&fixture, false, window);
    off.read_with(window, |st, _| {
        assert!(!st.reopen_tabs, "the choice is saved");
        assert_eq!(st.all_tabs_in_order(), [ActiveTab::Library]);
    });
}

#[gpui::test]
fn a_tab_that_is_shown_already_stays_in_front(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-front").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    open_tabs(&state, cx);
    drop(state);

    let state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).unwrap();
    let state = cx.update(|cx| {
        cx.set_global(state.build_theme_tokens());
        cx.new(|_| state)
    });
    state.update(cx, |st, cx| {
        st.open_settings(Some("general"), cx);
        st.restore_open_tabs(false, cx);
        assert_eq!(st.active_tab, ActiveTab::Settings);
        assert_eq!(st.all_tabs_in_order().len(), 5);
    });
}

#[gpui::test]
fn a_library_tab_on_a_deleted_saved_search_is_left_out(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-search").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    state.update(cx, |st, cx| {
        st.open_library_tab(1, LibraryView::SavedSearch("GONE0001".into()), "Gone".into(), cx);
        assert_eq!(st.extra_library_tabs.len(), 1);
    });
    drop(state);

    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| {
        assert!(st.extra_library_tabs.is_empty());
        assert_eq!(st.view, LibraryView::MyLibrary);
    });
}

#[gpui::test]
fn another_library_or_a_damaged_file_opens_no_tabs(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-other").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    open_tabs(&state, cx);
    drop(state);

    let other = TempLibraryFixture::seeded("tabs-restored-other-2").unwrap();
    let state = start(&other, false, cx);
    state.read_with(cx, |st, _| assert_eq!(st.all_tabs_in_order(), [ActiveTab::Library]));
    drop(state);

    std::fs::write(fixture.appdata_dir.join("open-tabs.json"), "{\"library\":").unwrap();
    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| assert_eq!(st.all_tabs_in_order(), [ActiveTab::Library]));
}
