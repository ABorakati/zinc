//! Duplicate Item and Create Parent Item in the item pane's More (...) menu: the same rules as the
//! item list's right-click menu, and the new item's title opens for editing afterwards.
//!
//! Every test uses a throwaway SQLite library and never touches `data/library.sqlite`.

use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext,
};
use serde_json::{json, Map, Value};
use zn_base::traits::SqlBackend;
use zn_db::db::items::{create_item, get_item_detail, patch_item, CreateItemOptions};
use zn_ui_itempane::{item_copy_menu_items, ItemPaneView};
use zn_ui_state::{AppState, MenuAction, PopupMenuItem};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn put(db: &dyn SqlBackend, key: &str, value: Value) {
    create_item(
        db,
        value.as_object().expect("a JSON object"),
        None,
        CreateItemOptions {
            key: Some(key.to_owned()),
            ..Default::default()
        },
    )
    .expect("seed an item");
}

fn seed(db: &dyn SqlBackend) {
    put(
        db,
        "REG00001",
        json!({ "itemType": "journalArticle", "title": "Original Title",
                "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }] }),
    );
    put(
        db,
        "ATT00001",
        json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Saved page",
                "url": "https://example.org/saved" }),
    );
    put(
        db,
        "NOTE0001",
        json!({ "itemType": "note", "note": "<p>A thought</p>" }),
    );
    put(
        db,
        "NOTE0002",
        json!({ "itemType": "note", "note": "<p>Under the article</p>", "parentItem": "REG00001" }),
    );
    put(
        db,
        "TRASH001",
        json!({ "itemType": "book", "title": "Thrown away" }),
    );
    let mut patch = Map::new();
    patch.insert("deleted".into(), json!(true));
    patch_item(db, "TRASH001", &patch).expect("move to the Trash");
}

fn menu_labels(st: &AppState, key: &str) -> Vec<String> {
    let detail = get_item_detail(&*st.db(), key)
        .expect("read the item")
        .expect("the item exists");
    item_copy_menu_items(st, &detail)
        .into_iter()
        .filter_map(|item| match item {
            PopupMenuItem::Action { label, .. } => Some(label),
            _ => None,
        })
        .collect()
}

#[test]
fn more_menu_offers_duplicate_and_create_parent_by_the_list_menu_rules() {
    let fixture = TempLibraryFixture::empty("dup-parent-menu-rules").expect("empty fixture");
    seed(&fixture.open_db().expect("open db"));
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let st = &AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open library");

    assert_eq!(menu_labels(st, "REG00001"), ["Duplicate Item"]);
    assert_eq!(
        menu_labels(st, "ATT00001"),
        ["Duplicate Item", "Create Parent Item…"]
    );
    assert_eq!(
        menu_labels(st, "NOTE0001"),
        ["Duplicate Item", "Create Parent Item…"]
    );
    assert!(
        menu_labels(st, "NOTE0002").is_empty(),
        "a note under an item can be neither duplicated nor given a parent"
    );
    assert!(
        menu_labels(st, "TRASH001").is_empty(),
        "nothing is offered for an item in the Trash"
    );

    // Each entry runs the action the list menu runs.
    let detail = get_item_detail(&*st.db(), "ATT00001").unwrap().unwrap();
    let actions: Vec<MenuAction> = item_copy_menu_items(st, &detail)
        .into_iter()
        .filter_map(|item| match item {
            PopupMenuItem::Action { action, .. } => Some(action),
            _ => None,
        })
        .collect();
    assert!(matches!(&actions[0], MenuAction::DuplicateItems(keys) if keys.as_slice() == ["ATT00001"]));
    assert!(matches!(&actions[1], MenuAction::OpenCreateParentDialog(key) if key == "ATT00001"));
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        seed(&db);
    }
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    Rig {
        cx: vcx,
        view,
        state,
        _fixture: fixture,
        _env: env,
    }
}

impl Rig<'_> {
    fn settle(&mut self) {
        for _ in 0..3 {
            self.cx.executor().advance_clock(Duration::from_millis(50));
            self.cx.run_until_parked();
            let v = self.view.clone();
            self.cx.draw(
                point(px(0.), px(0.)),
                size(px(390.), px(700.)),
                move |_, _| v.into_element(),
            );
        }
    }

    fn select(&mut self, key: &str) {
        let key = key.to_owned();
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == key).unwrap_or(0);
            s.select_item(key, idx, false, false, cx);
        });
        self.settle();
    }

    fn run(&mut self, action: MenuAction) {
        self.state
            .update(self.cx, |s, cx| s.run_menu_action(action, cx));
        self.settle();
    }

    fn selected(&self) -> Option<String> {
        self.cx
            .read(|cx| self.state.read(cx).primary_selected.clone())
    }

    fn editing_field(&self) -> Option<String> {
        self.cx.read(|cx| self.state.read(cx).editing_field.clone())
    }

    fn pending(&self) -> Option<String> {
        self.cx
            .read(|cx| self.state.read(cx).pending_title_edit.clone())
    }

    fn field_text(&self) -> String {
        self.cx
            .read(|cx| self.view.read(cx).test_field_input_text(cx))
    }

    fn shown_title(&self) -> String {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .selected_detail
                .as_ref()
                .and_then(|d| d.data.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        })
    }

    fn regular_item_count(&self) -> usize {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .items
                .iter()
                .filter(|it| it.item_type == "journalArticle")
                .count()
        })
    }
}

#[gpui::test]
fn duplicating_one_item_selects_the_copy_and_opens_its_title_for_editing(cx: &mut TestAppContext) {
    let mut r = rig(cx, "dup-parent-duplicate-focus");
    r.select("REG00001");
    assert_eq!(r.editing_field(), None);
    assert_eq!(r.regular_item_count(), 1);

    r.run(MenuAction::DuplicateItems(vec!["REG00001".to_owned()]));

    let copy = r.selected().expect("the copy is selected");
    assert_ne!(copy, "REG00001");
    assert_eq!(r.regular_item_count(), 2);
    assert_eq!(r.shown_title(), "Original Title");
    assert_eq!(
        r.editing_field().as_deref(),
        Some("header:title"),
        "the copy's title is open for editing"
    );
    assert_eq!(r.field_text(), "Original Title");
    assert_eq!(r.pending(), None, "the request is used up");

    // Leaving the title and duplicating again edits the newest copy, not the old one.
    r.select("REG00001");
    r.run(MenuAction::DuplicateItems(vec!["REG00001".to_owned()]));
    let second = r.selected().expect("the second copy is selected");
    assert!(second != copy && second != "REG00001");
    assert_eq!(r.regular_item_count(), 3);
    assert_eq!(r.editing_field().as_deref(), Some("header:title"));
}

#[gpui::test]
fn duplicating_several_items_or_a_note_opens_no_title(cx: &mut TestAppContext) {
    let mut r = rig(cx, "dup-parent-no-focus");
    r.select("NOTE0001");
    r.run(MenuAction::DuplicateItems(vec!["NOTE0001".to_owned()]));
    assert_ne!(
        r.selected().as_deref(),
        Some("NOTE0001"),
        "the note's copy is shown"
    );
    assert_eq!(r.editing_field(), None, "a note has no title to edit");
    assert_eq!(r.pending(), None);

    r.run(MenuAction::DuplicateItems(vec![
        "REG00001".to_owned(),
        "ATT00001".to_owned(),
    ]));
    assert_eq!(r.editing_field(), None, "two copies: nothing opens");
    assert_eq!(r.pending(), None);
}

#[gpui::test]
fn a_new_parent_opens_its_title_for_editing_but_a_matching_item_does_not(cx: &mut TestAppContext) {
    let mut r = rig(cx, "dup-parent-parent-focus");
    r.select("ATT00001");

    r.state.update(r.cx, |s, cx| {
        s.create_parent_of_type("ATT00001".to_owned(), "book", cx)
    });
    r.settle();
    let parent = r.selected().expect("the new parent is shown");
    assert_ne!(parent, "ATT00001");
    assert_eq!(
        r.editing_field().as_deref(),
        Some("header:title"),
        "the empty parent's title is open for editing"
    );
    assert_eq!(r.field_text(), "");
    assert_eq!(r.pending(), None);

    // A request for an item the reader has already left is dropped, never applied later.
    r.state.update(r.cx, |s, cx| {
        s.editing_field = None;
        s.pending_title_edit = Some("REG00001".to_owned());
        cx.notify();
    });
    r.select("NOTE0001");
    assert_eq!(r.pending(), None);
    assert_eq!(r.editing_field(), None);
}
