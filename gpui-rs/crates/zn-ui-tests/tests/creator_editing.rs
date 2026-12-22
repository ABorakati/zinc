//! Headless end-to-end tests for creator rows in the item pane's Info section.
//!
//! Each test builds a real `AppState` over a throwaway SQLite library, mounts the real
//! `ItemPaneView` in a GPUI test window, drives the creator rows (last-name and first-name boxes,
//! the one-box/two-box switch, "Add creator" and the creator-type menu) and reads what was saved
//! back from the library file.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::{Map, Value, json};
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::{AppState, MenuAction, PopupMenuItem};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

const KEY: &str = "ITEM0001";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// Open a library holding one item (`ITEM0001`) of `item_type` with the given creators, select it
/// and mount the item pane.
fn rig<'a>(cx: &'a mut TestAppContext, item_type: &str, creators: Value) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty("creator-editing").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    {
        let db = fixture.open_db().expect("db");
        let mut map = Map::new();
        map.insert("itemType".into(), json!(item_type));
        map.insert("title".into(), json!("A test item"));
        map.insert("creators".into(), creators);
        create_item(
            &db,
            &map,
            Some(1),
            CreateItemOptions { key: Some(KEY.to_owned()), now_iso: None },
        )
        .map_err(|e| e.to_string())
        .expect("create item");
    }
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    let mut r = Rig { cx: vcx, view, state, fixture, _env: env };
    r.select();
    r
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(520.), px(700.)), move |_, _| v.into_element());
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    fn select(&mut self) {
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == KEY).unwrap_or(0);
            s.select_item(KEY.to_owned(), idx, false, false, cx);
        });
        self.settle();
    }

    /// Click a creator's last-name box (or first-name box); `None` is "Add creator".
    fn begin(&mut self, index: Option<usize>, first_name_box: bool) {
        let v = self.view.clone();
        self.cx.update(|window, cx| {
            v.update(cx, |v, cx| v.test_begin_creator_edit(index, first_name_box, window, cx))
        });
        self.settle();
    }

    /// `(last or full name, first name, two boxes?)` of the open row.
    fn inputs(&self) -> (String, String, bool) {
        self.cx.read(|cx| self.view.read(cx).test_creator_inputs(cx))
    }

    fn editing(&self) -> Option<String> {
        self.cx.read(|cx| self.view.read(cx).test_editing_creator_field(cx))
    }

    fn type_into(&mut self, last: &str, first: &str) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_set_creator_inputs(last, first, cx)));
        self.settle();
    }

    fn enter(&mut self) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_commit_creator(cx)));
        self.settle();
    }

    fn tab(&mut self, shift: bool) {
        let v = self.view.clone();
        self.cx.update(|window, cx| v.update(cx, |v, cx| v.test_creator_tab(shift, window, cx)));
        self.settle();
    }

    fn toggle(&mut self, index: Option<usize>) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_toggle_creator_mode(KEY, index, cx)));
        self.settle();
    }

    fn click_type_button(&mut self, index: usize) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_click_creator_type(KEY, index, cx)));
        self.settle();
    }

    /// The stored creators, read back through a fresh connection to the library file.
    fn stored(&self) -> Vec<Value> {
        let db = self.fixture.open_db().expect("db");
        get_item_detail(&db as &dyn SqlBackend, KEY)
            .expect("detail")
            .expect("item exists")
            .data
            .get("creators")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// Menu entries `(label, ticked, enabled)` of the open pop-up menu.
    fn menu(&self) -> Vec<(String, bool, bool)> {
        let menu = self.cx.read(|cx| self.state.read(cx).open_menu.clone());
        menu.map(|m| {
            m.items
                .into_iter()
                .filter_map(|it| match it {
                    PopupMenuItem::Action { label, checked, disabled, .. } => Some((label, checked, !disabled)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
    }

    /// Choose a menu entry by its label, as clicking it does.
    fn pick(&mut self, label: &str) {
        let menu = self.cx.read(|cx| self.state.read(cx).open_menu.clone()).expect("menu is open");
        let action: MenuAction = menu
            .items
            .into_iter()
            .find_map(|it| match it {
                PopupMenuItem::Action { label: l, action, .. } if l == label => Some(action),
                _ => None,
            })
            .unwrap_or_else(|| panic!("menu has no entry {label:?}"));
        self.state.update(self.cx, |s, cx| s.run_menu_action(action, cx));
        self.settle();
    }
}

fn str_of<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
    v.get(key).and_then(Value::as_str)
}

// A two-field creator shows its last and first name separately, and each can be changed alone.
#[gpui::test]
fn two_field_creator_edits_last_and_first_independently(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "journalArticle",
        json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
    );
    r.begin(Some(0), false);
    assert_eq!(r.inputs(), ("Smith".to_owned(), "Jane".to_owned(), true));
    assert_eq!(r.editing().as_deref(), Some("creator:0"));

    // Change only the first name.
    r.type_into("Smith", "Janet");
    r.enter();
    assert_eq!(r.editing(), None, "Enter closes the row");
    let c = r.stored();
    assert_eq!(c.len(), 1);
    assert_eq!(str_of(&c[0], "creatorType"), Some("author"));
    assert_eq!(str_of(&c[0], "firstName"), Some("Janet"));
    assert_eq!(str_of(&c[0], "lastName"), Some("Smith"));
    assert!(c[0].get("name").is_none(), "a two-field creator has no single name: {:?}", c[0]);

    // Change only the last name (clicking the first-name box starts the row the same way).
    r.begin(Some(0), true);
    assert_eq!(r.inputs(), ("Smith".to_owned(), "Janet".to_owned(), true));
    r.type_into("Smyth", "Janet");
    r.enter();
    let c = r.stored();
    assert_eq!(str_of(&c[0], "firstName"), Some("Janet"));
    assert_eq!(str_of(&c[0], "lastName"), Some("Smyth"));
}

// A row emptied out is dropped when it is saved.
#[gpui::test]
fn emptied_creator_row_is_dropped_on_commit(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "journalArticle",
        json!([
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
        ]),
    );
    r.begin(Some(0), false);
    r.type_into("", "");
    r.enter();
    let c = r.stored();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(str_of(&c[0], "lastName"), Some("Jones"));
}

// The switch joins "First Last" going to one box and splits at the last space coming back, and
// the result is what gets saved.
#[gpui::test]
fn switching_modes_joins_and_splits_and_saves(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "journalArticle",
        json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
    );

    // While the row is open.
    r.begin(Some(0), false);
    r.toggle(Some(0));
    assert_eq!(r.inputs(), ("Jane Smith".to_owned(), String::new(), false));
    let c = r.stored();
    assert_eq!(str_of(&c[0], "name"), Some("Jane Smith"), "{c:?}");
    assert!(c[0].get("firstName").is_none() && c[0].get("lastName").is_none(), "{c:?}");
    r.enter();
    assert_eq!(str_of(&r.stored()[0], "name"), Some("Jane Smith"));

    // Back to two boxes without opening the row first.
    r.toggle(Some(0));
    let c = r.stored();
    assert_eq!(str_of(&c[0], "firstName"), Some("Jane"), "{c:?}");
    assert_eq!(str_of(&c[0], "lastName"), Some("Smith"), "{c:?}");
    assert!(c[0].get("name").is_none(), "{c:?}");

    // A name with several words splits at the last space.
    r.begin(Some(0), false);
    r.toggle(Some(0));
    r.type_into("Mary Jane Watson", "");
    r.toggle(Some(0));
    assert_eq!(r.inputs(), ("Watson".to_owned(), "Mary Jane".to_owned(), true));
    r.enter();
    let c = r.stored();
    assert_eq!(str_of(&c[0], "firstName"), Some("Mary Jane"), "{c:?}");
    assert_eq!(str_of(&c[0], "lastName"), Some("Watson"), "{c:?}");
}

// A corporate (single-field) creator opens as one box and stays single-field when saved.
#[gpui::test]
fn corporate_creator_loads_as_single_field_and_round_trips(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "report",
        json!([
            { "creatorType": "author", "name": "World Health Organization" },
            { "creatorType": "author", "lastName": "ACME Consortium", "fieldMode": 1 }
        ]),
    );
    r.begin(Some(0), false);
    assert_eq!(r.inputs(), ("World Health Organization".to_owned(), String::new(), false));
    r.type_into("World Health Organisation", "");
    r.enter();
    let c = r.stored();
    assert_eq!(str_of(&c[0], "name"), Some("World Health Organisation"), "{c:?}");
    assert!(c[0].get("firstName").is_none(), "{c:?}");

    // A creator stored as last name only with fieldMode 1 also opens as one box and stays one.
    r.begin(Some(1), false);
    assert_eq!(r.inputs(), ("ACME Consortium".to_owned(), String::new(), false));
    r.enter();
    let c = r.stored();
    assert_eq!(c.len(), 2);
    assert_eq!(str_of(&c[1], "name"), Some("ACME Consortium"), "{c:?}");
    assert!(c[1].get("firstName").is_none(), "{c:?}");
    // The first row was not touched.
    assert_eq!(str_of(&c[0], "name"), Some("World Health Organisation"));
}

// "Add creator" opens a two-box row (or the previous row's mode) and saves first and last name.
#[gpui::test]
fn add_creator_starts_with_two_boxes_and_saves(cx: &mut TestAppContext) {
    let mut r = rig(cx, "journalArticle", json!([]));
    r.begin(None, false);
    assert_eq!(r.editing().as_deref(), Some("creator:new"));
    assert_eq!(r.inputs(), (String::new(), String::new(), true));
    r.type_into("Lovelace", "Ada");
    r.enter();
    let c = r.stored();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(str_of(&c[0], "creatorType"), Some("author"));
    assert_eq!(str_of(&c[0], "firstName"), Some("Ada"));
    assert_eq!(str_of(&c[0], "lastName"), Some("Lovelace"));

    // An empty new row adds nothing.
    r.begin(None, false);
    r.enter();
    assert_eq!(r.stored().len(), 1);
}

// A new creator after a single-field one starts as a single-field row.
#[gpui::test]
fn add_creator_after_organisation_starts_single_field(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "report",
        json!([{ "creatorType": "author", "name": "World Health Organization" }]),
    );
    r.begin(None, false);
    assert_eq!(r.inputs(), (String::new(), String::new(), false));
    r.type_into("Pan American Health Organization", "");
    r.enter();
    let c = r.stored();
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(str_of(&c[1], "name"), Some("Pan American Health Organization"));
}

// Tab goes last name -> first name -> next row; the row left behind is saved.
#[gpui::test]
fn tab_moves_from_last_to_first_to_the_next_row(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "journalArticle",
        json!([
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
        ]),
    );
    r.begin(Some(0), false);
    r.type_into("Smith", "Janet");
    r.tab(false);
    assert_eq!(r.editing().as_deref(), Some("creator:0"), "first Tab only moves to the first-name box");
    r.tab(false);
    assert_eq!(r.editing().as_deref(), Some("creator:1"), "second Tab moves to the next row");
    assert_eq!(r.inputs(), ("Jones".to_owned(), "Alan".to_owned(), true));
    assert_eq!(str_of(&r.stored()[0], "firstName"), Some("Janet"), "the row left behind is saved");

    // Shift-Tab from the last-name box goes back to the previous row.
    r.tab(true);
    assert_eq!(r.editing().as_deref(), Some("creator:0"));
}

// The creator-type button opens a menu of the item type's creator types; it does not cycle.
#[gpui::test]
fn creator_type_button_opens_a_menu_and_picking_editor_saves(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "journalArticle",
        json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
    );
    r.click_type_button(0);
    let entries = r.menu();
    let labels: Vec<&str> = entries.iter().map(|(l, _, _)| l.as_str()).collect();
    for want in ["Author", "Editor", "Contributor", "Translator"] {
        assert!(labels.contains(&want), "{want} is offered for a journal article: {labels:?}");
    }
    assert!(!labels.contains(&"Inventor"), "{labels:?}");
    assert!(
        entries.iter().any(|(l, ticked, _)| l == "Author" && *ticked),
        "the current type is marked: {entries:?}"
    );
    assert!(!entries.iter().any(|(l, ticked, _)| l == "Editor" && *ticked));
    for want in ["Move up", "Move down", "Move to top"] {
        assert!(labels.contains(&want), "{want} is offered: {labels:?}");
    }
    assert_eq!(
        str_of(&r.stored()[0], "creatorType"),
        Some("author"),
        "opening the menu does not change the type"
    );

    r.pick("Editor");
    let c = r.stored();
    assert_eq!(str_of(&c[0], "creatorType"), Some("editor"), "{c:?}");
    assert_eq!(str_of(&c[0], "firstName"), Some("Jane"), "the name is untouched: {c:?}");
    assert_eq!(str_of(&c[0], "lastName"), Some("Smith"));

    // Pressing the button again offers the menu again, now with Editor marked.
    r.click_type_button(0);
    assert!(r.menu().iter().any(|(l, ticked, _)| l == "Editor" && *ticked));
}

// The menu's creator types follow the item type.
#[gpui::test]
fn creator_type_menu_lists_the_item_types_creator_types(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "patent",
        json!([{ "creatorType": "inventor", "firstName": "Ada", "lastName": "Lovelace" }]),
    );
    r.click_type_button(0);
    let labels: Vec<String> = r.menu().into_iter().map(|(l, _, _)| l).collect();
    assert!(labels.iter().any(|l| l == "Inventor"), "{labels:?}");
    assert!(!labels.iter().any(|l| l == "Editor"), "a patent has no editor: {labels:?}");
}

// Move up / Move down / Move to top reorder the creators.
#[gpui::test]
fn creator_menu_reorders_rows(cx: &mut TestAppContext) {
    let mut r = rig(
        cx,
        "journalArticle",
        json!([
            { "creatorType": "author", "firstName": "A", "lastName": "One" },
            { "creatorType": "author", "firstName": "B", "lastName": "Two" },
            { "creatorType": "author", "firstName": "C", "lastName": "Three" }
        ]),
    );
    let order = |r: &Rig| -> Vec<String> {
        r.stored().iter().map(|c| str_of(c, "lastName").unwrap_or("").to_owned()).collect()
    };

    r.click_type_button(0);
    assert!(
        r.menu().iter().any(|(l, _, enabled)| l == "Move up" && !*enabled),
        "the first row cannot move up"
    );

    r.click_type_button(2);
    r.pick("Move to top");
    assert_eq!(order(&r), ["Three", "One", "Two"]);

    r.click_type_button(0);
    r.pick("Move down");
    assert_eq!(order(&r), ["One", "Three", "Two"]);

    r.click_type_button(2);
    r.pick("Move up");
    assert_eq!(order(&r), ["One", "Two", "Three"]);
}
