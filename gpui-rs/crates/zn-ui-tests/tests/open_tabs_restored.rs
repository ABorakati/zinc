//! The tabs that were open when Zinc was last used are open again at the next start.

use gpui::{AppContext as _, Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::json;
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_db::db::items::patch_item;
use zn_db::db::libraries::USER_LIBRARY;
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys as key};
use zn_ui_state::{ActiveTab, AppState, LibraryView, SplitTabOrientation, SplitTabPane};
use zn_ui_theme::CloseWindow;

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

#[gpui::test]
fn library_tabs_restore_collection_search_and_selected_paper(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-library-state").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = start_with_setting(&fixture, cx);
    state.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(key::COL_CLINICAL.into()), cx);
        st.set_filter_query("radiology".into(), cx);
        let idx = st
            .items
            .iter()
            .position(|i| i.key == key::ITEM_LANCET)
            .expect("lancet paper in clinical collection");
        st.select_item(key::ITEM_LANCET.into(), idx, false, false, cx);

        let extra_id = st.open_library_tab(
            1,
            LibraryView::Collection(key::COL_SYSTEMS.into()),
            String::new(),
            cx,
        );
        st.set_filter_query("GPU".into(), cx);
        let idx = st
            .items
            .iter()
            .position(|i| i.key == key::ITEM_GPU)
            .expect("gpu paper in systems collection");
        st.select_item(key::ITEM_GPU.into(), idx, false, false, cx);

        // Switching back to the primary library tab preserves its own collection, search, and paper.
        st.activate_library_tab(None, cx);
        assert_eq!(st.view, LibraryView::Collection(key::COL_CLINICAL.into()));
        assert_eq!(st.filter_query, "radiology");
        assert_eq!(st.primary_selected.as_deref(), Some(key::ITEM_LANCET));

        // Switching back to the extra library tab preserves its state too.
        st.activate_library_tab(Some(&extra_id), cx);
        assert_eq!(st.view, LibraryView::Collection(key::COL_SYSTEMS.into()));
        assert_eq!(st.filter_query, "GPU");
        assert_eq!(st.primary_selected.as_deref(), Some(key::ITEM_GPU));
    });
    drop(state);

    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| {
        assert_eq!(st.extra_library_tabs.len(), 1);
        assert_eq!(st.view, LibraryView::Collection(key::COL_SYSTEMS.into()));
        assert_eq!(st.filter_query, "GPU");
        assert_eq!(st.primary_selected.as_deref(), Some(key::ITEM_GPU));
    });

    // Switching to the primary library tab after restart brings back its saved collection, search,
    // and selected paper as well.
    state.update(cx, |st, cx| {
        st.activate_library_tab(None, cx);
    });
    state.read_with(cx, |st, _| {
        assert_eq!(st.view, LibraryView::Collection(key::COL_CLINICAL.into()));
        assert_eq!(st.filter_query, "radiology");
        assert_eq!(st.primary_selected.as_deref(), Some(key::ITEM_LANCET));
    });
}

#[gpui::test]
fn quitting_with_several_windows_reopens_all_with_frames_tabs_and_splits(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("windows-restored-multi").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();

    let (st0, st1) = cx.update(|cx| {
        let mut s0 = AppState::open(Some(db_path.clone()), false).unwrap();
        s0.reopen_tabs = true;
        s0.save_prefs_now();
        cx.set_global(s0.build_theme_tokens());
        let s1 = AppState::open(Some(db_path.clone()), false).unwrap();
        zn_gpui_app::window_session::init(db_path.clone(), true, None, cx);
        (cx.new(|_| s0), cx.new(|_| s1))
    });

    let st0_view = st0.clone();
    let win0 = cx.open_window(size(px(1080.), px(700.)), move |_, cx| {
        ZincApp::new(st0_view, cx)
    });
    let st1_view = st1.clone();
    let win1 = cx.open_window(size(px(1220.), px(760.)), move |_, cx| {
        ZincApp::new(st1_view, cx)
    });

    cx.update(|cx| {
        zn_gpui_app::window_session::register_window(&win0, st0.clone(), false, cx);
        zn_gpui_app::window_session::register_window(&win1, st1.clone(), true, cx);
    });

    st0.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(key::COL_CLINICAL.into()), cx);
        st.set_filter_query("radiology".into(), cx);
        st.open_attachment_tab(key::ATT_LANCET_PDF, "Lancet", key::ITEM_LANCET, cx);
        st.select_tab(ActiveTab::Library, cx);
    });
    st1.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(key::COL_SYSTEMS.into()), cx);
        st.set_filter_query("GPU".into(), cx);
        let idx = st
            .items
            .iter()
            .position(|i| i.key == key::ITEM_GPU)
            .expect("gpu paper");
        st.select_item(key::ITEM_GPU.into(), idx, false, false, cx);
        st.open_note_tab(
            key::NOTE_RICH_V9,
            "Notes",
            Some(key::ITEM_LANCET.into()),
            None,
            cx,
        );
        st.open_attachment_tab(key::ATT_ARABIC_PDF, "Arabic", key::ITEM_ARABIC, cx);
        st.select_tab(note(), cx);
        st.toggle_or_set_split(
            SplitTabOrientation::Vertical,
            Some(reader(key::ATT_ARABIC_PDF)),
            cx,
        );
    });
    cx.run_until_parked();

    cx.update(|cx| {
        zn_gpui_app::window_session::prepare_for_quit(cx);
    });

    let saved = zn_ui_state::backend::read_saved_session(&db_path).expect("saved multi-window");
    assert_eq!(saved.windows.len(), 2);
    assert_eq!(saved.windows[0].frame.as_ref().map(|f| (f.width, f.height)), Some((1080.0, 700.0)));
    assert_eq!(saved.windows[1].frame.as_ref().map(|f| (f.width, f.height)), Some((1220.0, 760.0)));

    // Close the old windows and restore the saved session into a fresh primary window.
    cx.update(|cx| {
        let _ = win0.update(cx, |_, w, _| w.remove_window());
        let _ = win1.update(cx, |_, w, _| w.remove_window());
    });
    cx.run_until_parked();

    let fresh_primary = cx.update(|cx| {
        let s = AppState::open(Some(db_path.clone()), false).unwrap();
        cx.set_global(s.build_theme_tokens());
        zn_gpui_app::window_session::init(db_path.clone(), true, None, cx);
        cx.new(|_| s)
    });
    let fresh_view = fresh_primary.clone();
    let fresh_win0 = cx.open_window(size(px(1080.), px(700.)), move |_, cx| {
        ZincApp::new(fresh_view, cx)
    });
    cx.update(|cx| {
        zn_gpui_app::window_session::register_window(&fresh_win0, fresh_primary.clone(), false, cx);
        zn_gpui_app::window_session::restore_saved_session_now(
            &fresh_primary,
            Some(saved),
            false,
            false,
            cx,
        );
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let main_windows: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<ZincApp>())
            .collect();
        assert_eq!(main_windows.len(), 2, "both library windows must reopen");
        assert_eq!(
            fresh_primary.read(cx).view,
            LibraryView::Collection(key::COL_CLINICAL.into())
        );
        assert_eq!(fresh_primary.read(cx).filter_query, "radiology");

        let secondary_handle = main_windows
            .into_iter()
            .find(|w| *w != fresh_win0)
            .expect("restored secondary window");
        secondary_handle
            .update(cx, |view, window, cx| {
                assert_eq!(
                    window.bounds().size,
                    size(px(1220.), px(760.)),
                    "reopened secondary window must restore its saved size"
                );
                let st = view.state_for_test().read(cx);
                let split = st.tab_split.as_ref().expect("restored split in window 2");
                assert_eq!(split.orientation, SplitTabOrientation::Vertical);
                assert_eq!(
                    (&split.primary, &split.secondary),
                    (&note(), &reader(key::ATT_ARABIC_PDF))
                );
                assert_eq!(st.view, LibraryView::Collection(key::COL_SYSTEMS.into()));
                assert_eq!(st.filter_query, "GPU");
                assert_eq!(st.primary_selected.as_deref(), Some(key::ITEM_GPU));
            })
            .unwrap();
    });
}

#[gpui::test]
fn closing_one_window_excludes_it_while_closing_the_last_keeps_it(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("windows-restored-close").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();

    let (st0, st1) = cx.update(|cx| {
        let mut s0 = AppState::open(Some(db_path.clone()), false).unwrap();
        s0.reopen_tabs = true;
        s0.save_prefs_now();
        cx.set_global(s0.build_theme_tokens());
        let s1 = AppState::open(Some(db_path.clone()), false).unwrap();
        zn_gpui_app::window_session::init(db_path.clone(), true, None, cx);
        (cx.new(|_| s0), cx.new(|_| s1))
    });

    let st0_view = st0.clone();
    let win0 = cx.open_window(size(px(1000.), px(700.)), move |_, cx| {
        ZincApp::new(st0_view, cx)
    });
    let st1_view = st1.clone();
    let win1 = cx.open_window(size(px(1100.), px(720.)), move |_, cx| {
        ZincApp::new(st1_view, cx)
    });

    let (id0, id1) = cx.update(|cx| {
        let id0 = zn_gpui_app::window_session::register_window(&win0, st0.clone(), false, cx);
        let id1 = zn_gpui_app::window_session::register_window(&win1, st1.clone(), true, cx);
        (id0, id1)
    });
    st1.update(cx, |st, cx| {
        st.open_attachment_tab(key::ATT_ARABIC_PDF, "Arabic", key::ITEM_ARABIC, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        zn_ui_state::backend::read_saved_session(&db_path)
            .expect("both windows saved")
            .windows
            .len(),
        2
    );

    // Close window 1 on purpose while window 0 remains open -> removed from saved session.
    cx.update(|cx| {
        let _ = win1.update(cx, |_, window, cx| {
            zn_gpui_app::window_session::on_window_closing(id1, window, true, cx);
            window.remove_window();
        });
    });
    cx.run_until_parked();
    let after_close = zn_ui_state::backend::read_saved_session(&db_path).expect("w0 remains");
    assert_eq!(after_close.windows.len(), 1);
    assert_eq!(after_close.windows[0].tabs, vec![zn_ui_state::backend::SavedTab::Library]);

    // Closing the last open window counts as quitting -> window 0 stays saved.
    st0.update(cx, |st, cx| {
        st.open_attachment_tab(key::ATT_LANCET_PDF, "Lancet", key::ITEM_LANCET, cx);
    });
    cx.update(|cx| {
        let _ = win0.update(cx, |_, window, cx| {
            zn_gpui_app::window_session::on_window_closing(id0, window, true, cx);
            window.remove_window();
        });
    });
    cx.run_until_parked();
    let after_last = zn_ui_state::backend::read_saved_session(&db_path).expect("last window kept");
    assert_eq!(after_last.windows.len(), 1);
    assert_eq!(after_last.windows[0].tabs.len(), 2);
}

#[gpui::test]
fn reopen_closed_tab_brings_back_a_closed_window_in_close_order(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("windows-reopen-closed").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();

    let (st0, st1) = cx.update(|cx| {
        let s0 = AppState::open(Some(db_path.clone()), false).unwrap();
        cx.set_global(s0.build_theme_tokens());
        let s1 = AppState::open(Some(db_path.clone()), false).unwrap();
        zn_gpui_app::window_session::init(db_path.clone(), true, None, cx);
        (cx.new(|_| s0), cx.new(|_| s1))
    });

    let st0_view = st0.clone();
    let win0 = cx.open_window(size(px(1000.), px(700.)), move |_, cx| {
        ZincApp::new(st0_view, cx)
    });
    let st1_view = st1.clone();
    let win1 = cx.open_window(size(px(1160.), px(740.)), move |_, cx| {
        ZincApp::new(st1_view, cx)
    });

    let id1 = cx.update(|cx| {
        zn_gpui_app::window_session::register_window(&win0, st0.clone(), false, cx);
        zn_gpui_app::window_session::register_window(&win1, st1.clone(), true, cx)
    });

    // Close a tab in window 0 first, then close window 1 second.
    st0.update(cx, |st, cx| {
        st.open_attachment_tab(key::ATT_LANCET_PDF, "Lancet", key::ITEM_LANCET, cx);
        st.close_reader_tab(key::ATT_LANCET_PDF, cx);
    });
    st1.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(key::COL_SYSTEMS.into()), cx);
        st.set_filter_query("GPU".into(), cx);
        st.open_attachment_tab(key::ATT_ARABIC_PDF, "Arabic", key::ITEM_ARABIC, cx);
    });
    cx.update(|cx| {
        let _ = win1.update(cx, |_, window, cx| {
            zn_gpui_app::window_session::on_window_closing(id1, window, true, cx);
            window.remove_window();
        });
    });
    cx.run_until_parked();

    // First Ctrl+Shift+T brings back window 1 (closed last), not the older closed tab.
    st0.update(cx, |st, cx| assert!(st.reopen_closed_tab(cx)));
    cx.run_until_parked();
    cx.update(|cx| {
        let main_windows: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<ZincApp>())
            .collect();
        assert_eq!(main_windows.len(), 2, "closed window must reopen");
        assert!(st0.read(cx).reader_tabs.is_empty(), "older tab stays closed until next press");
        let reopened = main_windows
            .into_iter()
            .find(|w| *w != win0)
            .expect("reopened window");
        reopened
            .update(cx, |view, _, cx| {
                let st = view.state_for_test().read(cx);
                assert_eq!(st.active_tab, reader(key::ATT_ARABIC_PDF));
                assert_eq!(st.view, LibraryView::Collection(key::COL_SYSTEMS.into()));
                assert_eq!(st.filter_query, "GPU");
            })
            .unwrap();
    });

    // Second Ctrl+Shift+T now brings back the earlier closed tab in window 0.
    st0.update(cx, |st, cx| assert!(st.reopen_closed_tab(cx)));
    st0.read_with(cx, |st, _| {
        assert_eq!(st.active_tab, reader(key::ATT_LANCET_PDF));
    });
}

#[gpui::test]
fn closing_primary_then_secondary_via_close_request_keeps_secondary(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("windows-close-via-request").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();

    let (st0, theme) = cx.update(|cx| {
        let mut s0 = AppState::open(Some(db_path.clone()), false).unwrap();
        s0.reopen_tabs = true;
        s0.save_prefs_now();
        let theme = s0.build_theme_tokens();
        cx.set_global(theme.clone());
        zn_gpui_app::window_session::init(db_path.clone(), true, None, cx);
        (cx.new(|_| s0), theme)
    });

    let st0_view = st0.clone();
    let win0 = cx.open_window(size(px(1000.), px(700.)), move |_, cx| {
        ZincApp::new(st0_view, cx)
    });
    cx.update(|cx| {
        let id0 = zn_gpui_app::window_session::register_window(&win0, st0.clone(), false, cx);
        let _ = win0.update(cx, |view, window, cx| {
            let close_req: zn_gpui_app::CloseRequest = std::rc::Rc::new(move |window, cx| {
                zn_gpui_app::window_session::on_window_closing(id0, window, true, cx);
                true
            });
            view.set_close_request(close_req.clone());
            window.on_window_should_close(cx, move |window, cx| close_req(window, cx));
        });
        zn_gpui_app::open_secondary_main_window(
            Some(db_path.clone()),
            false,
            theme,
            cx,
            |opened, _| {
                opened.expect("secondary window opens");
            },
        )
        .expect("spawn secondary")
        .detach();
    });
    cx.run_until_parked();

    let win1 = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<ZincApp>())
            .find(|w| *w != win0)
            .expect("wired secondary window")
    });
    cx.update(|cx| {
        win1.update(cx, |view, window, cx| {
            view.state_for_test().update(cx, |st, cx| {
                st.open_attachment_tab(key::ATT_ARABIC_PDF, "Arabic", key::ITEM_ARABIC, cx);
            });
            window.refresh();
        })
        .unwrap();
        win0.update(cx, |_, window, _| window.refresh()).unwrap();
    });
    cx.run_until_parked();

    // 1. Close primary window 0 first via CloseWindow (its wired CloseRequest runs).
    cx.update(|cx| {
        win0.update(cx, |view, window, cx| {
            let fh = view.focus_handle(cx);
            window.focus(&fh, cx);
            window.dispatch_action(Box::new(CloseWindow), cx);
        })
        .unwrap();
    });
    cx.run_until_parked();

    let after_primary_close =
        zn_ui_state::backend::read_saved_session(&db_path).expect("secondary remains saved");
    assert_eq!(after_primary_close.windows.len(), 1);
    assert!(
        after_primary_close.windows[0].tabs.iter().any(|t| matches!(
            t,
            zn_ui_state::backend::SavedTab::Reader { key, .. } if key == key::ATT_ARABIC_PDF
        )),
        "closing window 0 must leave window 1 in open-tabs.json"
    );

    // 2. Close secondary window 1 last via CloseWindow (exercises wire_secondary_main_window's
    // real CloseRequest -> close_secondary_main_window_request).
    cx.update(|cx| {
        win1.update(cx, |view, window, cx| {
            let fh = view.focus_handle(cx);
            window.focus(&fh, cx);
            window.dispatch_action(Box::new(CloseWindow), cx);
        })
        .unwrap();
    });
    cx.run_until_parked();

    let after_last_close =
        zn_ui_state::backend::read_saved_session(&db_path).expect("last secondary stays saved");
    assert_eq!(after_last_close.windows.len(), 1);
    assert!(after_last_close.windows[0].tabs.iter().any(|t| matches!(
        t,
        zn_ui_state::backend::SavedTab::Reader { key, .. } if key == key::ATT_ARABIC_PDF
    )));
}

#[gpui::test]
fn hidden_restored_tabs_load_content_only_when_shown(cx: &mut TestAppContext) {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let fixture = TempLibraryFixture::seeded("tabs-restored-lazy").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let img_path = fixture.attachments_dir.join("figure.png");
    std::fs::write(&img_path, TINY_PNG).unwrap();
    {
        let db = fixture.open_db().unwrap();
        let now = "2026-01-01T00:00:00Z";
        let path_str = img_path.to_string_lossy().into_owned();
        let data = json!({
            "key": "ATTIMG01",
            "itemType": "attachment",
            "linkMode": "linked_file",
            "title": "Figure",
            "contentType": "image/png",
            "filename": "figure.png",
            "parentItem": key::ITEM_LANCET,
        })
        .to_string();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES('ATTIMG01', 'attachment', ?, 'Figure', '', NULL, NULL, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(key::ITEM_LANCET.into()),
                SqlValue::Text(data),
                SqlValue::Text(now.into()),
                SqlValue::Text(now.into()),
                SqlValue::Integer(USER_LIBRARY),
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url)
             VALUES('ATTIMG01', 'linked_file', 'image/png', ?, NULL)",
            &[SqlValue::Text(path_str)],
        )
        .unwrap();
    }

    let state = start_with_setting(&fixture, cx);
    state.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(key::COL_SYSTEMS.into()), cx);
        st.set_filter_query("GPU".into(), cx);
        let idx = st
            .items
            .iter()
            .position(|i| i.key == key::ITEM_GPU)
            .expect("gpu paper");
        st.select_item(key::ITEM_GPU.into(), idx, false, false, cx);
        st.open_attachment_tab(key::ATT_LANCET_PDF, "Lancet", key::ITEM_LANCET, cx);
        st.open_attachment_tab(key::ATT_ARABIC_PDF, "Arabic", key::ITEM_ARABIC, cx);
        st.open_attachment_tab("ATTIMG01", "Figure", key::ITEM_LANCET, cx);
        st.open_note_tab(
            key::NOTE_RICH_V9,
            "Notes",
            Some(key::ITEM_LANCET.into()),
            None,
            cx,
        );
        st.select_tab(reader(key::ATT_LANCET_PDF), cx);
    });
    drop(state);

    let state = start(&fixture, false, cx);
    let shown = state.clone();
    let (app, window) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    window.run_until_parked();

    // Only the visible PDF tab is loaded; the hidden PDF, hidden image, hidden note, and hidden
    // library list wait until shown.
    app.read_with(window, |view, _| {
        assert_eq!(view.loaded_tab_view_counts_for_test(), (1, 0, 0, 0));
    });
    state.read_with(window, |st, _| {
        assert_eq!(st.active_tab, reader(key::ATT_LANCET_PDF));
        assert!(st.items.is_empty(), "hidden library tab waits until shown");
    });

    // Showing the image tab loads its view on demand.
    state.update(window, |st, cx| st.select_tab(reader("ATTIMG01"), cx));
    window.run_until_parked();
    app.read_with(window, |view, _| {
        assert_eq!(view.loaded_tab_view_counts_for_test().2, 1);
    });

    // Showing the note tab loads its view on demand.
    state.update(window, |st, cx| st.select_tab(note(), cx));
    window.run_until_parked();
    app.read_with(window, |view, _| {
        assert_eq!(view.loaded_tab_view_counts_for_test().3, 1);
    });

    // Showing the Library tab loads its saved collection, search, and selected paper on demand.
    state.update(window, |st, cx| st.select_tab(ActiveTab::Library, cx));
    window.run_until_parked();
    state.read_with(window, |st, _| {
        assert_eq!(st.view, LibraryView::Collection(key::COL_SYSTEMS.into()));
        assert_eq!(st.filter_query, "GPU");
        assert_eq!(st.primary_selected.as_deref(), Some(key::ITEM_GPU));
        assert!(st.items.iter().any(|i| i.key == key::ITEM_GPU));
    });
}

#[gpui::test]
fn partly_damaged_open_tabs_file_restores_intact_windows_and_tabs(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("tabs-restored-damaged-partial").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let state = start_with_setting(&fixture, cx);
    drop(state);

    let damaged = json!({
        "library": db_path,
        "tabs": [
            { "kind": "library" },
            { "kind": "unknownFutureKind", "id": 99 },
            { "kind": "reader", "key": key::ATT_LANCET_PDF, "item": key::ITEM_LANCET, "title": "Lancet" }
        ],
        "pinned": [2, "bad"],
        "active": 2,
        "frame": { "x": 0, "y": 0, "width": -10, "height": 0 },
        "windows": [
            "corrupt-entry",
            {
                "tabs": [
                    { "kind": "library" },
                    { "kind": "note", "key": key::NOTE_RICH_V9, "title": "Notes" }
                ],
                "active": 1
            }
        ]
    });
    std::fs::write(
        fixture.appdata_dir.join("open-tabs.json"),
        damaged.to_string(),
    )
    .unwrap();

    let session = zn_ui_state::backend::read_saved_session(&db_path).expect("partial session");
    assert_eq!(session.windows.len(), 2);
    assert_eq!(session.windows[0].frame, None);

    let state = start(&fixture, false, cx);
    state.read_with(cx, |st, _| {
        assert_eq!(
            st.all_tabs_in_order(),
            [reader(key::ATT_LANCET_PDF), ActiveTab::Library]
        );
        assert_eq!(st.active_tab, reader(key::ATT_LANCET_PDF));
        assert_eq!(st.pinned_tabs, [reader(key::ATT_LANCET_PDF)].into());
    });
}

#[gpui::test]
fn secondary_window_mirrors_process_service_status_and_keeps_early_search_typing(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("windows-secondary-status-search").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db_path = fixture.db_path_str().unwrap().to_owned();

    let (st0, theme) = cx.update(|cx| {
        let mut s0 = AppState::open(Some(db_path.clone()), false).unwrap();
        s0.service_status.connector_running = true;
        s0.service_status.connector_port = 23119;
        s0.service_status.word_processor_running = true;
        s0.service_status.word_processor_port = 23116;
        let theme = s0.build_theme_tokens();
        cx.set_global(theme.clone());
        zn_gpui_app::window_session::init(db_path.clone(), true, None, cx);
        (cx.new(|_| s0), theme)
    });

    let st0_view = st0.clone();
    let win0 = cx.open_window(size(px(1000.), px(700.)), move |_, cx| {
        ZincApp::new(st0_view, cx)
    });
    cx.update(|cx| {
        zn_gpui_app::window_session::register_window(&win0, st0.clone(), false, cx);
        zn_gpui_app::open_secondary_main_window(
            Some(db_path.clone()),
            false,
            theme,
            cx,
            |opened, _| {
                opened.expect("secondary window opens");
            },
        )
        .expect("spawn secondary")
        .detach();
    });
    cx.run_until_parked();

    let win1 = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<ZincApp>())
            .find(|w| *w != win0)
            .expect("secondary window")
    });

    // 1. Secondary window reflects the primary window's live process service status immediately.
    let st1 = cx.update(|cx| {
        win1.update(cx, |view, _, cx| {
            let st1 = view.state_for_test().clone();
            let s = st1.read(cx);
            assert!(
                s.service_status.connector_running,
                "secondary window must show Browser & Word ready when primary provides it"
            );
            assert_eq!(s.service_status.connector_port, 23119);
            assert!(s.service_status.word_processor_running);
            st1
        })
        .unwrap()
    });

    // 2. Updates on the primary window propagate to secondary windows too.
    st0.update(cx, |st, cx| {
        st.service_status.mcp_enabled = true;
        st.service_status.connector_port = 24119;
        cx.notify();
    });
    cx.run_until_parked();
    st1.read_with(cx, |s, _| {
        assert!(s.service_status.mcp_enabled);
        assert_eq!(s.service_status.connector_port, 24119);
    });

    // 3. Typing into the secondary window's search box early cancels background hydration and
    // keeps the typed query intact.
    st1.update(cx, |st, cx| {
        st.type_filter_query("radiology".into(), cx);
        st.poll_secondary_window(cx);
    });
    cx.run_until_parked();
    st1.read_with(cx, |s, _| {
        assert_eq!(s.filter_query, "radiology");
        assert!(!s.has_pending_secondary_hydration());
    });
}
