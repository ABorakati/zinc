//! Copying items into another library: dropped on a library in the sidebar, and with "Copy to…".

use gpui::{
    AppContext as _, Context, CursorStyle, Entity, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext,
    Window, div, point, px, size,
};
use serde_json::{Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_chrome::{OverlayHostView, SidebarView};
use zn_ui_itempane::item_copy_menu_items;
use zn_ui_list::item_context_menu;
use zn_ui_state::{AppState, DragItemsPayload, LibraryView, MenuAction, PopupMenuItem, ToastKind};

const GROUP: i64 = 2;
const NONE: Modifiers = Modifiers { control: false, alt: false, shift: false, platform: false, function: false };

/// A paper to drag, the sidebar next to it, and the dialogs.
struct Panes {
    sidebar: Entity<SidebarView>,
    overlay: Entity<OverlayHostView>,
}

impl Render for Panes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let payload = DragItemsPayload { keys: vec!["PAPER001".into()], label: String::new() };
        let paper = div().id("paper").debug_selector(|| "paper".into()).size(px(80.));
        div()
            .size_full()
            .flex()
            .child(div().w(px(260.)).h_full().child(self.sidebar.clone()))
            .child(paper.cursor_pointer().on_drag(payload, |payload, _, _, cx| cx.new(|_| Ghost(payload.keys.len()))))
            .child(self.overlay.clone())
    }
}

struct Ghost(usize);

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(self.0.to_string())
    }
}

/// My Library with one paper that has a file, a note and AI notes; a group with nested collections; a group that one
/// may only read.
fn library(name: &str) -> TempLibraryFixture {
    let fixture = TempLibraryFixture::empty(name).expect("fixture");
    let db = fixture.open_db().expect("open library");
    db.execute(
        "INSERT INTO libraries(id, type, group_id, name, editable, files_editable)
         VALUES(2, 'group', 98, 'Lab group', 1, 1), (3, 'group', 99, 'Read only', 0, 0)",
        &[],
    )
    .expect("groups");
    let item = |key: &str, data: Value| {
        let options = CreateItemOptions { key: Some(key.into()), ..Default::default() };
        create_item(&db, data.as_object().unwrap(), None, options).expect("item");
    };
    item("PAPER001", json!({ "itemType": "journalArticle", "title": "A paper" }));
    item("NOTE0001", json!({ "itemType": "note", "note": "<p>private</p>", "parentItem": "PAPER001" }));
    for (key, file) in [("FILE0001", "data.txt"), ("FILE0002", "AGENTS.md")] {
        item(key, json!({ "itemType": "attachment", "title": file, "filename": file, "linkMode": "imported_file",
            "contentType": "text/plain", "parentItem": "PAPER001" }));
        let folder = std::path::Path::new(fixture.db_path_str().unwrap()).with_file_name("storage").join(key);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(file), file).unwrap();
        let path = folder.join(file).to_string_lossy().into_owned();
        db.execute("UPDATE attachments SET path = ? WHERE item_key = ?", &[SqlValue::Text(path), SqlValue::Text(key.into())])
            .unwrap();
    }
    for (key, parent) in [("READING1", None), ("THISWEEK", Some("READING1"))] {
        let options = CreateCollectionOptions { key: Some(key.into()) };
        create_collection(&db, key, parent, Some(GROUP), options).expect("collection");
    }
    fixture
}

fn open<'a>(fixture: &TempLibraryFixture, cx: &'a mut TestAppContext) -> (Entity<AppState>, &'a mut VisualTestContext) {
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.new(|_| app);
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| {
        let (side, over) = (st.clone(), st);
        Panes { sidebar: cx.new(|cx| SidebarView::new(side, cx)), overlay: cx.new(|cx| OverlayHostView::new(over, cx)) }
    });
    cx.simulate_resize(size(px(1000.), px(900.)));
    redraw(cx);
    (state, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, name: &'static str) {
    let place = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}")).center();
    cx.simulate_click(place, NONE);
    redraw(cx);
}

/// Drags the paper onto `to` and gives the pointer's shape there.
fn drag_paper(cx: &mut VisualTestContext, to: &'static str) -> Option<CursorStyle> {
    let from = cx.debug_bounds("paper").unwrap().center();
    let to = cx.debug_bounds(to).unwrap_or_else(|| panic!("no {to}")).center();
    cx.simulate_mouse_down(from, MouseButton::Left, NONE);
    cx.simulate_mouse_move(from + point(px(0.), px(8.)), MouseButton::Left, NONE);
    cx.simulate_mouse_move(to, MouseButton::Left, NONE);
    let shape = cx.update(|_, cx| cx.active_drag_cursor_style());
    cx.simulate_mouse_move(from, MouseButton::Left, NONE);
    assert_ne!(cx.update(|_, cx| cx.active_drag_cursor_style()), Some(CursorStyle::DragCopy), "away from the library");
    cx.simulate_mouse_move(to, MouseButton::Left, NONE);
    cx.simulate_mouse_up(to, MouseButton::Left, NONE);
    redraw(cx);
    shape
}

/// The titles of the items in a library, children after their parents.
fn items(fixture: &TempLibraryFixture, library: i64) -> Vec<String> {
    let rows = fixture.open_db().unwrap().query_rows(
        "SELECT i.item_type || ' ' || coalesce(json_extract(i.data, '$.filename'), i.title) AS name FROM items i
         WHERE i.library_id = ? ORDER BY i.parent_key IS NOT NULL, name",
        &[SqlValue::Integer(library)],
    );
    rows.unwrap().iter().map(|row| row.get_str("name").unwrap().to_owned()).collect()
}

fn last_toast(state: &Entity<AppState>, cx: &VisualTestContext) -> (String, String, ToastKind) {
    cx.read(|cx| {
        let toast = state.read(cx).toasts.last().expect("a message");
        (toast.title.to_string(), toast.description.clone().unwrap_or_default().to_string(), toast.kind)
    })
}

#[gpui::test]
fn a_paper_dropped_on_a_library_is_copied(cx: &mut TestAppContext) {
    let fixture = library("copy-drop");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (state, cx) = open(&fixture, cx);
    let mine = items(&fixture, 1);

    assert_eq!(drag_paper(cx, "group-lib-2"), Some(CursorStyle::DragCopy));
    assert_eq!(items(&fixture, GROUP), ["journalArticle A paper", "attachment data.txt"]);
    assert_eq!(items(&fixture, 1), mine, "the originals stay");
    let (title, details, kind) = last_toast(&state, cx);
    assert_eq!((title.as_str(), kind), ("Copied 1 item to “Lab group”", ToastKind::Success));
    assert_eq!(details, "Notes left out: 1\nAI notes left out: 1\n“Copy to…” in the right-click menu can include them.");

    drag_paper(cx, "group-lib-2");
    assert_eq!(items(&fixture, GROUP).len(), 2, "there is one copy only");
    assert_eq!(last_toast(&state, cx).0, "Already in “Lab group”");

    // The open library and a group that one may only read take nothing.
    let toasts = cx.read(|cx| state.read(cx).toasts.len());
    for library in ["nav-my-library", "group-lib-3"] {
        assert_ne!(drag_paper(cx, library), Some(CursorStyle::DragCopy), "{library}");
    }
    assert_eq!((items(&fixture, 1), items(&fixture, 3).len()), (mine.clone(), 0));
    assert_eq!(cx.read(|cx| state.read(cx).toasts.len()), toasts);

    // From the group, My Library takes papers.
    state.update(cx, |st, cx| st.switch_library(GROUP, LibraryView::MyLibrary, cx));
    redraw(cx);
    assert_eq!(drag_paper(cx, "nav-my-library"), Some(CursorStyle::DragCopy));
}

#[gpui::test]
fn copy_to_asks_for_the_place_and_for_the_notes(cx: &mut TestAppContext) {
    let fixture = library("copy-dialog");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (state, cx) = open(&fixture, cx);
    let copy_to = |cx: &mut VisualTestContext| {
        let action = state.update(cx, |st, _| {
            let paper = st.items.iter().find(|item| item.key == "PAPER001").expect("the paper").clone();
            item_context_menu(st, &paper).into_iter().find_map(|entry| match entry {
                PopupMenuItem::Action { label, action, .. } if label == "Copy to…" => Some(action),
                _ => None,
            })
        });
        assert!(matches!(&action, Some(MenuAction::CopyItemsTo(keys)) if keys == &["PAPER001"]));
        state.update(cx, |st, cx| st.run_menu_action(action.unwrap(), cx));
        redraw(cx);
    };

    // The group, its collection and the one inside; no group that one may only read.
    copy_to(cx);
    assert!(cx.debug_bounds("copy-to-place-2").is_some() && cx.debug_bounds("copy-to-place-3").is_none());
    click(cx, "copy-to-copy");
    assert!(cx.debug_bounds("copy-to-copy").is_some(), "nothing happens before a place is chosen");
    click(cx, "copy-to-notes");
    click(cx, "copy-to-place-2");
    click(cx, "copy-to-copy");
    assert!(cx.debug_bounds("copy-to-copy").is_none());
    let copied = items(&fixture, GROUP);
    assert_eq!(copied.len(), 3, "{copied:?}");
    assert!(copied.iter().any(|item| item.starts_with("note ")) && !copied.contains(&"attachment AGENTS.md".to_owned()));
    let placed = fixture.open_db().unwrap().query_rows("SELECT collection_key AS k FROM collection_items", &[]).unwrap();
    assert_eq!(placed.iter().map(|row| row.get_str("k").unwrap()).collect::<Vec<_>>(), ["THISWEEK"]);
    assert_eq!(last_toast(&state, cx).1, "AI notes left out: 1");

    // Both choices start unticked again, and the copy of a paper in the trash does not count.
    fixture.open_db().unwrap().execute("UPDATE items SET deleted = 1 WHERE library_id = 2", &[]).unwrap();
    copy_to(cx);
    click(cx, "copy-to-ai-notes");
    click(cx, "copy-to-place-0");
    click(cx, "copy-to-copy");
    let copied = items(&fixture, GROUP);
    assert_eq!((copied.len(), copied.iter().filter(|item| *item == "attachment AGENTS.md").count()), (6, 1), "{copied:?}");
    assert_eq!(last_toast(&state, cx).1, "Notes left out: 1");
}

#[gpui::test]
fn the_menus_offer_only_the_copies_that_work(cx: &mut TestAppContext) {
    let fixture = library("copy-no-library");
    fixture.open_db().unwrap().execute("UPDATE libraries SET editable = 0 WHERE id = 2", &[]).unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (state, cx) = open(&fixture, cx);
    // The menu of the list and the one of the item pane, only the entries that make a copy.
    let offered = |cx: &VisualTestContext| {
        cx.read(|cx| {
            let st = state.read(cx);
            let detail = get_item_detail(&*st.db(), &st.items[0].key).unwrap().unwrap();
            [item_context_menu(st, &st.items[0]), item_copy_menu_items(st, &detail)].map(|menu| {
                let labels = menu.into_iter().filter_map(|entry| match entry {
                    PopupMenuItem::Action { label, .. } => Some(label),
                    _ => None,
                });
                labels.filter(|label| ["Duplicate Item", "Copy to…"].contains(&label.as_str())).collect::<Vec<_>>()
            })
        })
    };
    assert_eq!(offered(cx), [["Duplicate Item"], ["Duplicate Item"]]);
    fixture.open_db().unwrap().execute(
        "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
         VALUES('GROUP001', 'book', 'Theirs', '{\"key\":\"GROUP001\",\"itemType\":\"book\",\"title\":\"Theirs\"}', '', '', 2)", &[],
    ).unwrap();
    state.update(cx, |st, cx| st.switch_library(GROUP, LibraryView::MyLibrary, cx));
    redraw(cx);
    assert_eq!(offered(cx), [["Copy to…"], ["Copy to…"]], "a group that one may only read takes no duplicate");
}
