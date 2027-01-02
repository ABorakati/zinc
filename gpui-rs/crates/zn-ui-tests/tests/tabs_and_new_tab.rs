//! Headless GPUI UI tests for tab hover/layout stability, drag-to-reorder across all tabs
//! (including moving the Library tab), 2-pane vertical/horizontal Split Tab View, the `+` New Tab
//! button & `Ctrl+T` shortcut, the simplified Library Card View New Tab page with library search
//! options, and the Full-Screen Note Editor / Reader tab.

use gpui::{
    AppContext as _, Entity, Focusable, Keystroke, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Map, json};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_gpui_app::ZincApp;
use zn_search::searches::types::{ConditionGroup, ConditionNode, Operator, SearchCondition, SearchResultLevel};
use zn_ui_state::{
    ActiveTab, AppState, GroupBy, QuickSearchMode, ReaderTabInfo, SortDir, SortLevel, SplitTabOrientation,
    SplitTabPane,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

const WINDOW_W: f32 = 1280.0;
const WINDOW_H: f32 = 800.0;

struct TabsRig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_tabs_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> TabsRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("temp library fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let app_state_for_view = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(app_state_for_view, cx));
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));
    let mut rig = TabsRig {
        cx: vcx,
        app,
        state,
        _fixture: fixture,
        _env: env,
    };
    rig.focus_app();
    rig.draw_frame();
    rig
}

impl TabsRig<'_> {
    fn draw_frame(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn focus_app(&mut self) {
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            let handle = app.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
    }

    fn click_selector(&mut self, selector: &'static str) {
        let bounds = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing debug selector `{selector}`"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.cx.run_until_parked();
        self.draw_frame();
    }
}

/// A library with two notes between two articles, and a New Tab page on screen that lists only the notes.
/// Returns the key of each item by its title.
fn page_with_notes_only(r: &mut TabsRig<'_>) -> impl Fn(&str) -> String + use<> {
    let keys = r.state.update(r.cx, |st, cx| {
        let mut keys = std::collections::HashMap::new();
        for (kind, title) in [("journalArticle", "A article"), ("note", "B note"), ("journalArticle", "C article"), ("note", "D note")] {
            let mut item = Map::new();
            item.insert("itemType".into(), json!(kind));
            item.insert("title".into(), json!(title));
            item.insert("note".into(), json!(format!("<p>{title}</p>")));
            let made = create_item(&*st.db(), &item, Some(st.library_id), CreateItemOptions::default()).expect("create");
            keys.insert(title.to_owned(), made.data["key"].as_str().unwrap().to_owned());
        }
        st.group_by = GroupBy::None;
        st.sort_levels = vec![SortLevel { key: "title".into(), dir: SortDir::Asc }];
        st.reload_items_sync();
        st.open_new_tab(cx);
        keys
    });
    r.draw_frame();
    r.click_selector("new-tab-card-note");
    move |title| keys[title].clone()
}

#[gpui::test]
fn the_keys_of_a_new_tab_page_see_only_what_its_filter_shows(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "new-tab-filter-keys");
    let key = page_with_notes_only(&mut r);
    let notes = vec![key("B note"), key("D note")];
    let selected = |r: &mut TabsRig<'_>| r.state.read_with(r.cx, |st, _| st.selected_keys.clone());

    // Ctrl and a click selects, where a click alone opens.
    let first = r.cx.debug_bounds("card-surface-0").expect("the first note").center();
    r.cx.simulate_click(first, Modifiers::control());
    r.draw_frame();
    assert_eq!(selected(&mut r), notes[..1]);
    r.cx.simulate_keystrokes("down");
    assert_eq!(selected(&mut r), notes[1..]);
    r.cx.simulate_keystrokes("up shift-down");
    assert_eq!(selected(&mut r), notes, "the article between the two notes stays out of the range");
    r.cx.simulate_keystrokes("escape secondary-a");
    assert_eq!(selected(&mut r), notes);
    r.draw_frame();

    r.cx.simulate_keystrokes("shift-delete");
    r.cx.run_until_parked();
    let left = r.state.read_with(r.cx, |st, _| st.items.iter().map(|i| i.key.clone()).collect::<Vec<_>>());
    assert_eq!(left, [key("A article"), key("C article")]);
}

#[gpui::test]
fn a_filter_of_a_new_tab_page_takes_hidden_items_out_of_the_selection(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "new-tab-filter-selection");
    let key = page_with_notes_only(&mut r);
    r.click_selector("new-tab-filter-all");
    r.state.update(r.cx, |st, cx| {
        for title in ["A article", "B note"] {
            let index = st.items.iter().position(|i| i.key == key(title)).unwrap();
            st.select_item(key(title), index, false, title != "A article", cx);
        }
    });
    r.draw_frame();
    r.click_selector("new-tab-card-note");
    assert_eq!(r.state.read_with(r.cx, |st, _| st.selected_keys.clone()), [key("B note")]);

    // Another tab can select an item that this page hides: Delete leaves it alone.
    r.state.update(r.cx, |st, cx| st.select_item(key("A article"), 0, false, false, cx));
    let first = r.cx.debug_bounds("card-surface-0").expect("the first note").center();
    r.cx.simulate_click(first, Modifiers::control());
    r.cx.simulate_keystrokes("shift-delete");
    r.cx.run_until_parked();
    let left = r.state.read_with(r.cx, |st, _| st.items.iter().map(|i| i.key.clone()).collect::<Vec<_>>());
    assert_eq!(left, [key("A article"), key("C article"), key("D note")]);
}

#[gpui::test]
fn what_a_new_tab_page_opens_takes_its_place(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "new-tab-opens-in-place");
    let key = page_with_notes_only(&mut r);
    let other = r.state.update(r.cx, |st, cx| st.open_new_tab(cx));
    r.draw_frame();
    assert!(r.cx.debug_bounds("new-tab-count: 4 items").is_some(), "each page has a filter of its own");

    // A click opens the note.
    let second = r.cx.debug_bounds("card-surface-1").expect("the second item").center();
    r.cx.simulate_click(second, Modifiers::default());
    r.draw_frame();
    assert_eq!(r.state.read_with(r.cx, |st, _| st.active_tab.clone()), ActiveTab::Note(key("B note")));
    let pages = r.state.read_with(r.cx, |st, _| st.new_tabs.clone());
    assert!(pages.len() == 1 && !pages.contains(&other), "{pages:?}");

    // Enter in the search box opens the first item of the page, and the page still has its filter.
    r.state.update(r.cx, |st, cx| {
        st.close_note_tab(&key("B note"), cx);
        st.select_tab(ActiveTab::NewTab(pages[0].clone()), cx);
    });
    r.draw_frame();
    assert!(r.cx.debug_bounds("new-tab-count: 2 items").is_some());
    let search = r.cx.debug_bounds("toolbar-search-box").expect("the search box").center();
    r.cx.simulate_click(search, Modifiers::default());
    r.cx.simulate_keystrokes("enter");
    r.draw_frame();
    assert_eq!(r.state.read_with(r.cx, |st, _| st.active_tab.clone()), ActiveTab::Note(key("B note")));
    assert!(r.state.read_with(r.cx, |st, _| st.new_tabs.is_empty()));
}

#[gpui::test]
fn a_new_tab_page_shows_a_nested_advanced_search(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "new-tab-nested-search");
    r.click_selector("topbar-new-tab");
    r.state.update(r.cx, |st, cx| {
        let condition = SearchCondition {
            field: "title".into(),
            operator: Operator::Contains,
            value: "note".into(),
        };
        let inner = ConditionGroup { match_all: false, children: vec![ConditionNode::Leaf(condition)] };
        let tree = ConditionGroup { match_all: true, children: vec![ConditionNode::Group(inner)] };
        st.run_advanced_search_tree(tree, SearchResultLevel::TopLevelItems, Vec::new(), cx);
        assert!(st.active_advanced_search_tree.is_some());
    });
    r.draw_frame();
    assert!(r.cx.debug_bounds("new-tab-page").is_some(), "the search stays on the page");
    assert!(r.cx.debug_bounds("adv-filter-tree-chip").is_some());
    r.click_selector("search-filter-clear");
    assert!(r.state.read_with(r.cx, |st, _| st.active_advanced_search_tree.is_none()));
}

fn dummy_reader(id: &str, title: &str) -> ReaderTabInfo {
    ReaderTabInfo {
        id: id.to_owned(),
        item_key: format!("PARENT-{id}"),
        title: title.to_owned(),
        file_path: None,
        content_type: "application/pdf".to_owned(),
    }
}

#[gpui::test]
fn tab_reordering_moves_library_tab_and_updates_cycle_order(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "tabs-reorder-state");

    let nt_id = r.state.update(r.cx, |st, cx| {
        st.reader_tabs.push(dummy_reader("DOC1", "First PDF"));
        st.reader_tabs.push(dummy_reader("DOC2", "Second PDF"));
        st.open_note_tab("NOTE1", "Research Note", None, None, cx);
        let nt = st.open_new_tab(cx);
        st.open_settings(None, cx);
        nt
    });

    let initial = r.state.read_with(r.cx, |st, _| st.tab_order());
    assert_eq!(
        initial,
        vec![
            ActiveTab::Library,
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::NewTab(nt_id.clone()),
            ActiveTab::Settings,
        ]
    );

    // Move Settings before DOC1.
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(
            &ActiveTab::Settings,
            &ActiveTab::Reader("DOC1".into()),
            false,
            cx,
        );
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Library,
            ActiveTab::Settings,
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::NewTab(nt_id.clone()),
        ]
    );

    // Move DOC1 after NOTE1.
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(
            &ActiveTab::Reader("DOC1".into()),
            &ActiveTab::Note("NOTE1".into()),
            true,
            cx,
        );
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Library,
            ActiveTab::Settings,
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::NewTab(nt_id.clone()),
        ]
    );

    // Library tab CAN be moved anywhere in the tab strip (and remains non-closable).
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(&ActiveTab::Library, &ActiveTab::Note("NOTE1".into()), true, cx);
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Settings,
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::Library,
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::NewTab(nt_id.clone()),
        ]
    );

    // Another tab can also be dropped before Library.
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(&ActiveTab::Reader("DOC1".into()), &ActiveTab::Library, false, cx);
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Settings,
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::Library,
            ActiveTab::NewTab(nt_id.clone()),
        ]
    );

    // Ctrl+1..9 and Ctrl+Tab follow the new reordered order including the moved Library tab.
    r.state.update(r.cx, |st, cx| {
        st.go_to_tab(1, cx);
        assert_eq!(st.active_tab, ActiveTab::Settings);
        st.go_to_tab(5, cx);
        assert_eq!(st.active_tab, ActiveTab::Library);
        assert!(!st.close_active_tab(cx), "Library tab stays non-closable even after moving");
        st.step_tab(-1, cx);
        assert_eq!(st.active_tab, ActiveTab::Reader("DOC1".into()));
    });

    r.draw_frame();
}

#[gpui::test]
fn new_tab_button_and_shortcut_open_launcher_and_create_fullscreen_note(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "tabs-new-tab-and-note");

    // Seed one parent item with a PDF attachment in the temp DB.
    let (parent_key, att_key) = r.state.update(r.cx, |st, _| {
        let mut parent = Map::new();
        parent.insert("itemType".into(), json!("journalArticle"));
        parent.insert("title".into(), json!("Cardiac MRI Biomarkers"));
        let p = create_item(
            &*st.db(),
            &parent,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create parent");
        let p_key = p.data["key"].as_str().unwrap().to_owned();

        let mut att = Map::new();
        att.insert("itemType".into(), json!("attachment"));
        att.insert("parentItem".into(), json!(p_key));
        att.insert("linkMode".into(), json!("imported_file"));
        att.insert("title".into(), json!("Cardiac MRI PDF"));
        att.insert("contentType".into(), json!("application/pdf"));
        let a = create_item(
            &*st.db(),
            &att,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create pdf attachment");
        let a_key = a.data["key"].as_str().unwrap().to_owned();
        let pdf_dir = std::path::Path::new(&st.db_path)
            .parent()
            .unwrap()
            .join("storage")
            .join(&a_key);
        std::fs::create_dir_all(&pdf_dir).expect("create attachment storage dir");
        let pdf_path = pdf_dir.join("cardiac.pdf");
        std::fs::write(&pdf_path, b"%PDF-1.4\n%%EOF\n").expect("write dummy pdf");
        st.db()
            .execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[
                    zn_base::traits::SqlValue::Text(pdf_path.to_string_lossy().into_owned()),
                    zn_base::traits::SqlValue::Text(a_key.clone()),
                ],
            )
            .expect("set attachment path");

        st.reload_items_sync();
        (p_key, a_key)
    });

    // 1. Click the `+` New Tab button in the top bar.
    let plus_bounds = r
        .cx
        .debug_bounds("topbar-new-tab")
        .expect("topbar-new-tab button should render");
    let right_controls = r
        .cx
        .debug_bounds("topbar-right-controls")
        .expect("topbar-right-controls should render");
    assert!(
        plus_bounds.right() <= right_controls.left(),
        "`+` button must stay clear of right controls"
    );
    r.click_selector("topbar-new-tab");

    let first_nt_id = match r.state.read_with(r.cx, |st, _| st.active_tab.clone()) {
        ActiveTab::NewTab(id) => id,
        other => panic!("expected ActiveTab::NewTab after clicking `+`, got {other:?}"),
    };
    assert!(r.cx.debug_bounds("new-tab-page").is_some());
    assert!(r.cx.debug_bounds("toolbar-qmode-btn").is_some());
    assert!(r.cx.debug_bounds("new-tab-card-pdf").is_some());
    assert!(r.cx.debug_bounds("new-tab-card-note").is_some());
    assert!(r.cx.debug_bounds("new-tab-create-note").is_some());

    // Verify regular library search options work on the New Tab page.
    r.state.update(r.cx, |st, cx| {
        st.set_qmode(QuickSearchMode::Everything, cx);
        st.set_filter_query("Cardiac".into(), cx);
    });
    r.draw_frame();
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.qmode),
        QuickSearchMode::Everything
    );
    r.state.update(r.cx, |st, cx| {
        st.set_filter_query(String::new(), cx);
        st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
    });
    r.draw_frame();

    // 2. Click "New Note" on the New Tab page -> replaces NewTab slot with a full-screen Note tab.
    r.click_selector("new-tab-create-note");
    let created_note_key = match r.state.read_with(r.cx, |st, _| st.active_tab.clone()) {
        ActiveTab::Note(k) => k,
        other => panic!("expected ActiveTab::Note after creating note, got {other:?}"),
    };
    assert!(
        !r.state
            .read_with(r.cx, |st, _| st.new_tabs.contains(&first_nt_id)),
        "New Tab slot should be replaced in place"
    );
    assert!(r.cx.debug_bounds("note-tab-header").is_some());
    assert!(r.cx.debug_bounds("note-tab-mode-edit").is_some());
    assert!(r.cx.debug_bounds("note-tab-mode-read").is_some());
    assert!(r.cx.debug_bounds("note-tab-mode-source").is_some());

    // Switch through Read -> Source -> Edit modes cleanly.
    r.click_selector("note-tab-mode-read");
    r.click_selector("note-tab-mode-source");
    r.click_selector("note-tab-mode-edit");

    // 3. Ctrl+T / Cmd+T shortcut opens another New Tab, then opening a PDF replaces it in place.
    let shortcut = if cfg!(target_os = "macos") {
        Keystroke::parse("cmd-t").unwrap()
    } else {
        Keystroke::parse("ctrl-t").unwrap()
    };
    r.state.update(r.cx, |st, cx| {
        st.handle_global_key(&shortcut, cx);
    });
    r.draw_frame();
    let second_nt_id = match r.state.read_with(r.cx, |st, _| st.active_tab.clone()) {
        ActiveTab::NewTab(id) => id,
        other => panic!("expected Ctrl+T to open NewTab, got {other:?}"),
    };
    r.state.update(r.cx, |st, cx| {
        st.open_attachment_replacing_new_tab(
            &att_key,
            "Cardiac MRI Biomarkers",
            &parent_key,
            &second_nt_id,
            cx,
        );
    });
    r.draw_frame();
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.active_tab.clone()),
        ActiveTab::Reader(att_key.clone())
    );
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Library,
            ActiveTab::Note(created_note_key.clone()),
            ActiveTab::Reader(att_key.clone()),
        ]
    );

    // 4. Drag-reorder in the rendered tab strip: simulate dragging Settings/Reader over Note.
    let strip_bounds = r
        .cx
        .debug_bounds("topbar-tab-strip")
        .expect("topbar-tab-strip bounds");
    let lib_bounds = r
        .cx
        .debug_bounds("topbar-tab-library")
        .expect("topbar-tab-library bounds");
    assert!(lib_bounds.size.height >= px(28.0));
    assert!(strip_bounds.contains(&lib_bounds.center()));

    // Hover across Library tab -> click -> returns to Library cleanly.
    r.cx.simulate_mouse_move(lib_bounds.center(), None, Modifiers::default());
    r.draw_frame();
    r.cx.simulate_mouse_down(lib_bounds.center(), MouseButton::Left, Modifiers::default());
    r.cx.simulate_mouse_up(lib_bounds.center(), MouseButton::Left, Modifiers::default());
    r.cx.run_until_parked();
    r.draw_frame();
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.active_tab.clone()),
        ActiveTab::Library
    );

    // Close note tab cleanly via Ctrl+W.
    r.state.update(r.cx, |st, cx| {
        st.active_tab = ActiveTab::Note(created_note_key.clone());
        assert!(st.close_active_tab(cx));
        assert!(st.note_tabs.is_empty());
        assert_eq!(st.active_tab, ActiveTab::Library);
    });
    r.draw_frame();
}

#[gpui::test]
fn dragging_an_inactive_tab_splits_the_view_and_does_not_open_it(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "tabs-drag-to-split");
    let none = Modifiers::default();
    r.state
        .update(r.cx, |st, cx| st.select_tab(ActiveTab::Settings, cx));
    r.draw_frame();
    let active = |r: &mut TabsRig| r.state.read_with(r.cx, |st, _| st.active_tab.clone());
    let split = |r: &mut TabsRig| r.state.read_with(r.cx, |st, _| st.tab_split.clone());
    let center = |r: &mut TabsRig, id: &'static str| r.cx.debug_bounds(id).expect(id).center();

    let library = center(&mut r, "topbar-tab-library");
    r.cx.simulate_mouse_down(library, MouseButton::Left, none);
    r.cx.simulate_mouse_move(library + point(px(0.), px(60.)), MouseButton::Left, none);
    r.draw_frame();
    assert_eq!(active(&mut r), ActiveTab::Settings, "the drag opened the tab");
    let right = center(&mut r, "split-drop-right");
    r.cx.simulate_mouse_move(right, MouseButton::Left, none);
    r.cx.simulate_mouse_up(right, MouseButton::Left, none);
    r.draw_frame();
    let both = split(&mut r).expect("dropping on Split Right splits the view");
    assert_eq!(both.orientation, SplitTabOrientation::Vertical);
    assert_eq!(both.primary, ActiveTab::Settings);
    assert_eq!(both.secondary, ActiveTab::Library);

    // With the view split, dragging a third tab changes no pane before it is dropped.
    r.state.update(r.cx, |st, cx| st.close_tab_split(cx));
    r.draw_frame();
    r.state.update(r.cx, |st, cx| {
        st.open_new_tab(cx);
        st.toggle_or_set_split(SplitTabOrientation::Vertical, Some(ActiveTab::Settings), cx);
    });
    r.draw_frame();
    let before = split(&mut r).expect("split");
    assert!(before.primary != ActiveTab::Library && before.secondary != ActiveTab::Library);
    let third = center(&mut r, "topbar-tab-library");
    r.cx.simulate_mouse_down(third, MouseButton::Left, none);
    r.cx.simulate_mouse_move(third + point(px(0.), px(60.)), MouseButton::Left, none);
    r.draw_frame();
    let during = split(&mut r).expect("split");
    assert_eq!((&during.primary, &during.secondary), (&before.primary, &before.secondary));
    let target = center(&mut r, "split-drop-secondary");
    r.cx.simulate_mouse_move(target, MouseButton::Left, none);
    r.cx.simulate_mouse_up(target, MouseButton::Left, none);
    r.draw_frame();
    assert_eq!(split(&mut r).expect("split").secondary, ActiveTab::Library);
}

#[gpui::test]
fn split_tab_view_supports_vertical_horizontal_resize_swap_and_close_max_two_panes(
    cx: &mut TestAppContext,
) {
    let mut r = open_tabs_rig(cx, "tabs-split-view");

    // TopBar exposes both vertical and horizontal split buttons.
    assert!(r.cx.debug_bounds("topbar-split-vertical").is_some());
    assert!(r.cx.debug_bounds("topbar-split-horizontal").is_some());

    // Starting a vertical split with only Library open opens a companion NewTab (2 panes total).
    r.click_selector("topbar-split-vertical");
    let split = r
        .state
        .read_with(r.cx, |st, _| st.tab_split.clone())
        .expect("vertical split should activate");
    assert_eq!(split.orientation, SplitTabOrientation::Vertical);
    assert_eq!(split.primary, ActiveTab::Library);
    assert!(matches!(split.secondary, ActiveTab::NewTab(_)));
    assert_eq!(split.focused, SplitTabPane::Secondary);
    assert!(r.cx.debug_bounds("split-tab-container").is_some());
    assert!(r.cx.debug_bounds("split-pane-primary").is_some());
    assert!(r.cx.debug_bounds("split-pane-secondary").is_some());
    assert!(r.cx.debug_bounds("split-tab-divider").is_some());

    // Vertical split lays out Primary to the left of Secondary.
    let p_bounds = r.cx.debug_bounds("split-pane-primary").unwrap();
    let s_bounds = r.cx.debug_bounds("split-pane-secondary").unwrap();
    assert!(
        p_bounds.right() <= s_bounds.left() + px(8.0),
        "vertical split must place primary left of secondary"
    );

    // Clicking horizontal split flips the SAME 2 panes to top/bottom (never creates a 3rd pane).
    r.click_selector("topbar-split-horizontal");
    let split_h = r
        .state
        .read_with(r.cx, |st, _| st.tab_split.clone())
        .expect("split should stay active when switching orientation");
    assert_eq!(split_h.orientation, SplitTabOrientation::Horizontal);
    let p_bounds_h = r.cx.debug_bounds("split-pane-primary").unwrap();
    let s_bounds_h = r.cx.debug_bounds("split-pane-secondary").unwrap();
    assert!(
        p_bounds_h.bottom() <= s_bounds_h.top() + px(8.0),
        "horizontal split must place primary above secondary"
    );

    // Resize ratio clamps cleanly to 0.20..=0.80.
    r.state.update(r.cx, |st, cx| {
        st.set_split_ratio(0.95, cx);
    });
    assert!(
        (r.state.read_with(r.cx, |st, _| st.tab_split.as_ref().unwrap().ratio) - 0.80).abs()
            < 0.001
    );
    r.state.update(r.cx, |st, cx| {
        st.set_split_ratio(0.05, cx);
    });
    assert!(
        (r.state.read_with(r.cx, |st, _| st.tab_split.as_ref().unwrap().ratio) - 0.20).abs()
            < 0.001
    );
    r.state.update(r.cx, |st, cx| {
        st.set_split_ratio(0.5, cx);
    });

    // Swap panes preserves focus on the same tab.
    let before_swap = r.state.read_with(r.cx, |st, _| st.tab_split.clone().unwrap());
    r.state.update(r.cx, |st, cx| st.swap_split_panes(cx));
    r.draw_frame();
    let after_swap = r.state.read_with(r.cx, |st, _| st.tab_split.clone().unwrap());
    assert_eq!(after_swap.primary, before_swap.secondary);
    assert_eq!(after_swap.secondary, before_swap.primary);
    assert_eq!(after_swap.focused, SplitTabPane::Primary);

    // Creating a note from the NewTab in Primary replaces Primary in place while keeping Secondary (Library) open!
    r.state.update(r.cx, |st, cx| {
        let nt_id = match &st.tab_split.as_ref().unwrap().primary {
            ActiveTab::NewTab(id) => id.clone(),
            other => panic!("expected NewTab in primary after swap, got {other:?}"),
        };
        st.create_and_open_note_tab(Some("Split Note"), Some(&nt_id), cx);
    });
    r.draw_frame();
    let after_replace = r.state.read_with(r.cx, |st, _| st.tab_split.clone().unwrap());
    assert!(matches!(after_replace.primary, ActiveTab::Note(_)));
    assert_eq!(after_replace.secondary, ActiveTab::Library);

    // Closing the Note tab exits split cleanly and returns to the surviving pane (Library).
    let note_id = match after_replace.primary {
        ActiveTab::Note(id) => id,
        _ => unreachable!(),
    };
    r.state.update(r.cx, |st, cx| st.close_note_tab(&note_id, cx));
    r.draw_frame();
    assert!(r.state.read_with(r.cx, |st, _| st.tab_split.is_none()));
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.active_tab.clone()),
        ActiveTab::Library
    );
}
