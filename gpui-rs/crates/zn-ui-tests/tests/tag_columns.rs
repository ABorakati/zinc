//! A column with a check box for a tag: made in the dialog, clicked in the table and on the cards, and sorted by.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px, size,
};
use serde_json::json;
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_chrome::OverlayHostView;
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{ActiveDialog, AppState, GroupBy, LibraryView, MenuAction, PopupMenuItem, SortDir, SortLevel, ViewMode, backend::tag_columns::has_tag};

const NONE: Modifiers = Modifiers { control: false, alt: false, shift: false, platform: false, function: false };
const TAG: &str = "/to-be-read";
const COLUMN: &str = "tag:/to-be-read";

struct Panes {
    list: Entity<ItemsPaneView>,
    overlay: Entity<OverlayHostView>,
}

impl Render for Panes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let list = div().w(px(900.)).h_full().child(self.list.clone());
        div().size_full().flex().child(list).child(self.overlay.clone())
    }
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// The papers A, B, C and D, sorted by title. C has the tag, D has another one.
fn rig<'a>(view: ViewMode, cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty("tag-columns").expect("fixture");
    let db = fixture.open_db().expect("open library");
    for (key, tags) in [("AAAAAAAA", json!([])), ("BBBBBBBB", json!([])), ("CCCCCCCC", json!([{ "tag": TAG }])), ("DDDDDDDD", json!([{ "tag": "gas" }]))] {
        let data = json!({ "itemType": "journalArticle", "title": &key[..1], "volume": "7", "tags": tags });
        let options = CreateItemOptions { key: Some(key.into()), ..Default::default() };
        create_item(&db, data.as_object().unwrap(), None, options).expect("item");
    }
    drop(db);
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.new(|_| app);
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| {
        let (list, over) = (st.clone(), st);
        Panes { list: cx.new(|cx| ItemsPaneView::new(list, cx)), overlay: cx.new(|cx| OverlayHostView::new(over, cx)) }
    });
    cx.simulate_resize(size(px(1400.), px(900.)));
    let mut r = Rig { cx, state, fixture, _env: env };
    r.update(|st, cx| {
        st.visible_columns = vec!["title".into(), "year".into()];
        st.set_group_by(GroupBy::None, cx);
        st.set_view_mode(view, cx);
        st.set_sort_levels(vec![SortLevel { key: "title".into(), dir: SortDir::Asc }], cx);
    });
    r
}

impl Rig<'_> {
    fn update(&mut self, change: impl FnOnce(&mut AppState, &mut Context<AppState>)) {
        self.state.update(self.cx, change);
        self.redraw();
    }

    fn redraw(&mut self) {
        self.cx.run_until_parked();
        self.state.update(self.cx, |st, cx| st.poll_service_events(cx));
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
    }

    fn read<T>(&self, look: impl FnOnce(&AppState) -> T) -> T {
        self.cx.read(|cx| look(self.state.read(cx)))
    }

    fn bounds(&mut self, name: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.cx.debug_bounds(name.to_owned().leak())
    }

    fn click(&mut self, name: &str) {
        let place = self.bounds(name).unwrap_or_else(|| panic!("no {name}")).center();
        self.cx.simulate_click(place, NONE);
        self.redraw();
    }

    /// Behind the text of the field for the tag, which is under its label.
    fn click_tag_field(&mut self) {
        let field = self.bounds("tag-column-field").expect("the field");
        self.cx.simulate_click(field.bottom_right() - gpui::point(px(20.), px(15.)), NONE);
        self.redraw();
    }

    fn titles(&self) -> String {
        self.read(|st| st.items.iter().map(|item| item.title.as_str()).collect())
    }

    /// The papers that have the tag in the library.
    fn tagged(&self, tag: &str) -> String {
        let db = self.fixture.open_db().unwrap();
        let has = |key: &&str| get_item_detail(&db, key).unwrap().unwrap().tags.iter().any(|t| t.tag == tag);
        ["AAAAAAAA", "BBBBBBBB", "CCCCCCCC", "DDDDDDDD"].iter().filter(|key| has(key)).map(|key| &key[..1]).collect()
    }

    /// The entries of the column menu, opened on the header of the tag's column.
    fn column_menu(&mut self) -> Vec<(String, bool, MenuAction)> {
        let header = self.read(|st| st.visible_columns.iter().position(|id| id == COLUMN)).expect("the column is shown");
        let name = format!("table-tag-0-{TAG}");
        let x = self.bounds(&name).expect("the first row").center().x;
        assert!(header > 0);
        let top = self.bounds("table-row-0").unwrap().top();
        self.cx.simulate_mouse_down(gpui::point(x, top - px(12.)), MouseButton::Right, NONE);
        self.redraw();
        self.read(|st| {
            let menu = st.open_menu.as_ref().expect("the column menu");
            let entries = menu.items.iter().filter_map(|item| match item {
                PopupMenuItem::Action { label, checked, action, .. } => Some((label.to_string(), *checked, action.clone())),
                _ => None,
            });
            entries.collect()
        })
    }
}

#[gpui::test]
fn a_column_is_added_for_a_tag_and_a_click_changes_the_tag(cx: &mut TestAppContext) {
    let mut r = rig(ViewMode::Table, cx);
    r.update(|st, cx| st.run_menu_action(MenuAction::ToggleCustomisePanel, cx));
    r.click("customise-OpenTagColumnDialog(None)");
    assert!(r.read(|st| !st.customise_open && matches!(st.open_dialog, Some(ActiveDialog::TagColumn { tag: None }))));

    // The tags of the library are offered, and those that contain what is typed. The title follows.
    for name in ["tag-column-tag-0", "tag-column-tag-1"] {
        assert!(r.bounds(name).is_some(), "{name}");
    }
    r.click_tag_field();
    r.cx.simulate_input("read");
    r.redraw();
    assert!(r.bounds("tag-column-tag-1").is_none());
    r.click("tag-column-tag-0");
    assert!(r.bounds("tag-column-tag-1").is_none(), "the list stays as it is after the click");
    r.click("dialog-confirm-btn");
    r.read(|st| {
        assert!(st.open_dialog.is_none());
        let column = st.tag_column(COLUMN).expect("the column");
        assert_eq!((column.tag.as_str(), column.title.as_str()), (TAG, "To be read"));
        assert_eq!(st.visible_columns, ["title", COLUMN, "year"]);
        assert!(st.card_fields.is_empty());
    });

    // A click sets the tag and selects nothing; another one removes it. Both can be undone.
    assert_eq!(r.tagged(TAG), "C");
    let selected = r.read(|st| st.selected_keys.clone());
    r.click("table-tag-0-/to-be-read");
    assert_eq!(r.tagged(TAG), "AC");
    assert_eq!(r.read(|st| st.selected_keys.clone()), selected);
    r.click("table-tag-2-/to-be-read");
    assert_eq!(r.tagged(TAG), "A");
    r.update(|st, cx| drop(st.undo(cx)));
    assert_eq!(r.tagged(TAG), "AC");
    r.update(|st, cx| drop(st.undo(cx)));
    assert_eq!(r.tagged(TAG), "C");
    assert_eq!(r.tagged("gas"), "D", "the other tags stay");
    assert!(r.read(|st| has_tag(&st.items[2], TAG) && !has_tag(&st.items[0], TAG)));

    // The settings keep the column.
    let again = AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("open again");
    assert_eq!(again.tag_columns, r.read(|st| st.tag_columns.clone()));
    assert_eq!(again.visible_columns, r.read(|st| st.visible_columns.clone()));
}

#[gpui::test]
fn several_selected_papers_become_like_the_clicked_one(cx: &mut TestAppContext) {
    let mut r = rig(ViewMode::Table, cx);
    r.update(|st, cx| st.save_tag_column(None, TAG, "", cx));
    r.update(|st, cx| {
        st.select_item("AAAAAAAA".into(), 0, false, false, cx);
        st.select_item("CCCCCCCC".into(), 2, true, false, cx);
    });
    // A, B and C are selected, and C has the tag.
    r.click("table-tag-0-/to-be-read");
    assert_eq!(r.tagged(TAG), "ABC");
    r.click("table-tag-3-/to-be-read");
    assert_eq!(r.tagged(TAG), "ABCD", "a paper outside the selection changes alone");
    assert_eq!(r.read(|st| st.selected_keys.len()), 3);
    r.click("table-tag-1-/to-be-read");
    assert_eq!(r.tagged(TAG), "D");
    r.update(|st, cx| drop(st.undo(cx)));
    assert_eq!(r.tagged(TAG), "ABCD", "one step for all of them");

    r.update(|st, _| st.library_read_only = true);
    r.click("table-tag-1-/to-be-read");
    assert_eq!(r.tagged(TAG), "ABCD");
}

#[gpui::test]
fn the_list_is_sorted_by_the_tag(cx: &mut TestAppContext) {
    let mut r = rig(ViewMode::Table, cx);
    r.update(|st, cx| st.save_tag_column(None, TAG, "", cx));
    assert_eq!(r.titles(), "ABCD");
    let (label, dir) = r.read(|st| {
        assert!(st.more_sort_keys(&[]).iter().any(|key| key == COLUMN) && st.has_sort_column(COLUMN));
        (st.sort_key_label(COLUMN), st.default_sort_dir(COLUMN))
    });
    assert_eq!((label.as_str(), dir), ("To be read", SortDir::Desc));
    let by_title = SortLevel { key: "title".into(), dir: SortDir::Desc };
    r.update(|st, cx| st.set_sort_levels(vec![SortLevel { key: COLUMN.into(), dir }, by_title], cx));
    assert_eq!(r.titles(), "CDBA");
    // With several views selected, Zinc sorts the papers itself.
    r.update(|st, cx| {
        st.selected_views = vec![(st.library_id, LibraryView::MyLibrary), (st.library_id, LibraryView::Unfiled)];
        st.reload_all_async(cx);
    });
    assert_eq!(r.titles(), "CDBA", "several views");
    r.update(|st, cx| {
        st.selected_views.clear();
        st.reload_all_async(cx);
    });

    // A removed column does not sort any more, and the papers keep the tag.
    r.update(|st, cx| st.remove_tag_column(TAG, cx));
    r.read(|st| {
        assert!(st.tag_columns.is_empty() && !st.visible_columns.iter().any(|id| id == COLUMN));
        assert!(!st.has_sort_column(COLUMN) && st.sort_levels.iter().all(|level| level.key == "title"));
    });
    assert_eq!((r.titles().as_str(), r.tagged(TAG).as_str()), ("DCBA", "C"));
}

#[gpui::test]
fn the_dialog_changes_and_removes_a_column(cx: &mut TestAppContext) {
    let mut r = rig(ViewMode::Table, cx);
    r.update(|st, cx| {
        st.save_tag_column(None, TAG, "Later", cx);
        st.column_widths.insert(COLUMN.into(), 77.);
    });
    let menu = r.column_menu();
    assert!(menu.iter().any(|(label, checked, _)| label == "Later" && *checked));
    let (_, _, edit) = menu.into_iter().find(|(label, ..)| label.contains("Edit")).expect("an entry to edit it");
    r.update(|st, cx| {
        st.open_menu = None;
        st.run_menu_action(edit, cx);
    });
    // The title of the user stays when the tag changes.
    r.click_tag_field();
    r.cx.simulate_input("-soon");
    r.click("dialog-confirm-btn");
    r.read(|st| {
        assert_eq!(st.tag_columns.len(), 1);
        assert_eq!((st.tag_columns[0].tag.as_str(), st.tag_columns[0].title.as_str()), ("/to-be-read-soon", "Later"));
        assert!(!st.visible_columns.iter().any(|id| id == COLUMN));
        assert!(st.visible_columns.iter().any(|id| id == "tag:/to-be-read-soon"));
        assert_eq!(st.column_widths.get("tag:/to-be-read-soon"), Some(&77.));
    });
    assert_eq!(r.tagged(TAG), "C", "the papers do not change");

    // A tag that is renamed in the whole library takes its column with it.
    r.update(|st, cx| {
        st.save_tag_column(Some("/to-be-read-soon"), TAG, "Later", cx);
        st.rename_tag(TAG, "/later", cx);
    });
    assert_eq!(r.read(|st| st.tag_columns[0].tag.clone()), "/later");
    assert!(r.bounds("table-tag-2-/later").is_some());
    let again = AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("open again");
    assert_eq!(again.tag_columns[0].tag, "/later", "saved at once");
    for (undo, tag) in [(true, TAG), (false, "/later")] {
        r.update(|st, cx| { if undo { st.undo(cx) } else { st.redo(cx) }; });
        r.cx.run_until_parked();
        assert_eq!(r.tagged(tag), "C");
        assert_eq!(r.read(|st| st.tag_columns[0].tag.clone()), tag, "undo: {undo}");
    }

    // Papers of another library still have the old name: the column stays with them.
    let db = r.fixture.open_db().unwrap();
    db.execute_batch(
        "INSERT INTO libraries(id, type, name) VALUES(77, 'group', 'Group');
         INSERT INTO items(key, library_id, item_type, data, date_added, date_modified) VALUES('GROUPPAP', 77, 'book', '{}', '', '');
         INSERT INTO item_tags(item_key, tag) VALUES('GROUPPAP', '/later');",
    )
    .unwrap();
    r.update(|st, cx| st.rename_tag("/later", "/done", cx));
    assert_eq!((r.tagged("/done").as_str(), r.read(|st| st.tag_columns[0].tag.clone()).as_str()), ("C", "/later"));
    r.update(|st, cx| st.rename_tag("/done", "/later", cx));

    r.update(|st, cx| st.open_tag_column_dialog(Some("/later".into()), cx));
    r.click("tag-column-remove");
    assert!(r.read(|st| st.tag_columns.is_empty() && st.open_dialog.is_none()));
    assert_eq!(r.tagged("/later"), "C");

    // Capital letters matter: the tag `gas` is still offered when `Gas` is typed.
    r.update(|st, cx| st.open_tag_column_dialog(None, cx));
    r.click_tag_field();
    r.cx.simulate_input("Gas");
    r.redraw();
    assert!(r.bounds("tag-column-tag-0").is_some() && r.bounds("tag-column-tag-1").is_none());
}

#[gpui::test]
fn the_dialog_shows_all_tags_in_a_list_that_scrolls(cx: &mut TestAppContext) {
    let mut r = rig(ViewMode::Table, cx);
    let db = r.fixture.open_db().unwrap();
    for nr in 0..200 {
        db.execute("INSERT INTO item_tags(item_key, tag) VALUES('AAAAAAAA', ?)", &[SqlValue::Text(format!("tag number {nr:03}"))]).unwrap();
    }
    r.update(|st, cx| st.reload_all_async(cx));
    r.update(|st, cx| st.open_tag_column_dialog(None, cx));
    let list = r.bounds("tag-column-tags").expect("the list");
    let add = r.bounds("dialog-confirm-btn").unwrap();
    // `/to-be-read` and `gas` come first.
    let last = r.bounds("tag-column-tag-201").expect("the last tag");
    assert!(last.top() > list.bottom() && add.top() >= list.bottom() && add.bottom() < px(900.));

    let scroll = gpui::ScrollWheelEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-100_000.))),
        ..Default::default()
    };
    r.cx.simulate_event(scroll);
    r.redraw();
    let last = r.bounds("tag-column-tag-201").unwrap();
    assert!(last.top() >= list.top() && last.bottom() <= list.bottom(), "{last:?} in {list:?}");

    // The dialog starts in the title, and a title of the user stays.
    r.cx.simulate_input("Last");
    r.click("tag-column-tag-201");
    assert_eq!(r.bounds("dialog-confirm-btn"), Some(add), "the buttons stay where they are");
    r.click("dialog-confirm-btn");
    r.read(|st| {
        let column = st.tag_columns.first().expect("the column");
        assert_eq!((column.tag.as_str(), column.title.as_str()), ("tag number 199", "Last"));
    });
}

#[gpui::test]
fn the_cards_show_the_tag_before_the_other_fields(cx: &mut TestAppContext) {
    let mut r = rig(ViewMode::Cards, cx);
    r.update(|st, cx| st.save_tag_column(None, TAG, "", cx));
    r.read(|st| {
        assert_eq!(st.card_fields, [COLUMN]);
        assert!(!st.visible_columns.iter().any(|id| id == COLUMN) && st.card_view_config().extra_line);
    });
    r.click("card-tag-box-0-/to-be-read");
    assert_eq!(r.tagged(TAG), "AC");
    let place = r.bounds("card-tag-box-0-/to-be-read").unwrap();
    r.update(|st, cx| st.run_menu_action(MenuAction::ToggleCardField("volume".into()), cx));
    assert_eq!(r.bounds("card-tag-box-0-/to-be-read").unwrap(), place);

    // The panel switches it off, and the definition stays for the next time.
    r.update(|st, cx| st.run_menu_action(MenuAction::ToggleCustomisePanel, cx));
    r.click(&format!("customise-ToggleCardField({COLUMN:?})"));
    assert!(r.bounds("card-tag-box-0-/to-be-read").is_none());
    assert_eq!(r.read(|st| (st.card_fields.clone(), st.tag_columns.len())), (vec!["volume".to_owned()], 1));
    r.click("customise-edit-tag-/to-be-read");
    assert!(r.read(|st| matches!(&st.open_dialog, Some(ActiveDialog::TagColumn { tag: Some(tag) }) if tag == TAG)));
}
