//! Files from the desktop, dropped on the item pane or on the attachments below an expanded paper.
use std::{fs, path::PathBuf};

use gpui::{
    AppContext as _, Entity, ExternalPaths, FileDropEvent, Pixels, PlatformInput, Point, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Map, json};
use zn_base::traits::SqlBackend as _;
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_gpui_app::app::ZincApp;
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, LibraryView, ViewMode};

const PAPER: &str = "PAPER001";
const OTHER: &str = "PAPER002";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

enum Pane {
    Item,
    List(ViewMode),
    /// Zinc's whole window.
    Window,
}

/// Two papers with a note each. The first one is selected and expanded.
fn rig(pane: Pane, cx: &mut TestAppContext) -> Rig<'_> {
    let fixture = TempLibraryFixture::empty("drop-on-attachments").expect("fixture");
    let db = fixture.open_db().expect("db");
    let add = |key: &str, data: serde_json::Value| {
        let data: Map<_, _> = data.as_object().expect("an object").clone();
        create_item(&db, &data, Some(1), CreateItemOptions { key: Some(key.into()), now_iso: None }).expect("item");
    };
    add(PAPER, json!({"itemType": "journalArticle", "title": "A paper"}));
    add(OTHER, json!({"itemType": "journalArticle", "title": "B paper"}));
    add("NOTE0001", json!({"itemType": "note", "note": "<p>One</p>", "parentItem": PAPER}));
    add("NOTE0002", json!({"itemType": "note", "note": "<p>Two</p>", "parentItem": OTHER}));
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    if let Pane::List(mode) = pane {
        app.view_mode = mode;
    }
    app.reload_items_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let view_state = state.clone();
    let cx = match pane {
        Pane::Window => cx.add_window_view(move |_, cx| ZincApp::new(view_state, cx)).1,
        Pane::Item => cx.add_window_view(move |_, cx| ItemPaneView::new(view_state, cx)).1,
        Pane::List(_) => cx.add_window_view(move |_, cx| ItemsPaneView::new(view_state, cx)).1,
    };
    let width = if matches!(pane, Pane::Window) { 1400. } else { 700. };
    cx.simulate_resize(size(px(width), px(900.)));
    state.update(cx, |s, cx| {
        let index = s.items.iter().position(|item| item.key == PAPER).expect("the paper");
        s.select_item(PAPER.into(), index, false, false, cx);
        s.toggle_item_children(PAPER, cx);
        s.right_open = true;
    });
    cx.run_until_parked();
    Rig { cx, state, fixture, _env: env }
}

impl Rig<'_> {
    fn file(&self, name: &str) -> PathBuf {
        let path = self.fixture.dir.join(name);
        fs::write(&path, format!("The text of {name}")).expect("write the file");
        path
    }

    fn send(&mut self, event: FileDropEvent) {
        self.cx.update(|window, cx| {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
        });
        self.cx.run_until_parked();
    }

    fn drag(&mut self, files: Vec<PathBuf>, position: Point<Pixels>) {
        self.send(FileDropEvent::Entered { position, paths: ExternalPaths(files.into()) });
        self.send(FileDropEvent::Pending { position });
    }

    fn drop_at(&mut self, files: Vec<PathBuf>, position: Point<Pixels>) {
        self.drag(files, position);
        self.send(FileDropEvent::Submit { position });
    }

    fn center(&mut self, selector: &'static str) -> Point<Pixels> {
        self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}")).center()
    }

    /// The titles of the attachments of `key`.
    fn attached(&self, key: &str) -> Vec<String> {
        let detail = get_item_detail(&self.fixture.open_db().unwrap(), key).unwrap().expect("the paper");
        let mut titles: Vec<String> = detail
            .children
            .iter()
            .filter(|child| child.item_type == "attachment")
            .map(|child| child.title.clone())
            .collect();
        titles.sort();
        titles
    }

    /// The number of items that are attached to nothing, without the two papers.
    fn on_their_own(&self) -> usize {
        let db = self.fixture.open_db().unwrap();
        db.query_rows("SELECT key FROM items WHERE parent_key IS NULL", &[])
            .unwrap()
            .len()
            - 2
    }

    fn toasts(&mut self) -> Vec<String> {
        self.state.read_with(self.cx, |s, _| s.toasts.iter().map(|t| t.title.clone()).collect())
    }
}

#[gpui::test]
fn files_dropped_on_the_item_pane_are_attached_to_its_paper(cx: &mut TestAppContext) {
    let mut r = rig(Pane::Item, cx);
    let files = vec![r.file("one.txt"), r.file("two.txt")];
    r.drag(files, point(px(300.), px(600.)));
    let label = r.cx.debug_bounds("file-drop-label").expect("a label says what happens");
    // The label itself does not get in the way of the drop.
    r.send(FileDropEvent::Pending { position: label.center() });
    r.send(FileDropEvent::Submit { position: label.center() });
    assert!(r.cx.debug_bounds("file-drop-label").is_none(), "the label goes away after the drop");
    assert_eq!(r.attached(PAPER), ["one.txt", "two.txt"]);
    assert_eq!(r.on_their_own(), 0);
    assert_eq!(r.toasts(), Vec::<String>::new(), "the files appear in the pane, so there is no message");
    let shown = r.state.read_with(r.cx, |s, _| s.selected_detail.as_ref().unwrap().children.len());
    assert_eq!(shown, 3, "the pane lists the note and both files");
}

#[gpui::test]
fn a_dropped_folder_and_a_paper_in_the_trash_give_a_message(cx: &mut TestAppContext) {
    let mut r = rig(Pane::Item, cx);
    let folder = r.fixture.dir.join("folder");
    fs::create_dir(&folder).expect("folder");
    r.drop_at(vec![folder], point(px(300.), px(600.)));
    assert_eq!(r.toasts(), ["Folders cannot be attached"]);

    r.fixture.open_db().unwrap().execute_batch("UPDATE items SET deleted = 1 WHERE key = 'PAPER001'").unwrap();
    let file = r.file("one.txt");
    r.drop_at(vec![file], point(px(300.), px(600.)));
    assert!(r.toasts().contains(&"Could not attach 1 file".to_owned()), "{:?}", r.toasts());
    assert!(r.attached(PAPER).is_empty());
    assert_eq!(r.on_their_own(), 0);
}

fn check_list(mode: ViewMode, child_row: &'static str, cx: &mut TestAppContext) {
    let mut r = rig(Pane::List(mode), cx);
    let child = r.center(child_row);
    let first = r.file("below.txt");
    r.drag(vec![first], child);
    assert!(r.cx.debug_bounds("file-drop-paper").is_some(), "the paper is highlighted");
    assert!(r.cx.debug_bounds("file-drop-label").is_some(), "a label says what happens");
    // Outside the rows nothing of the paper is highlighted.
    r.send(FileDropEvent::Pending { position: point(px(350.), px(880.)) });
    assert!(r.cx.debug_bounds("file-drop-paper").is_none(), "the highlight goes away");
    r.send(FileDropEvent::Pending { position: child });
    r.send(FileDropEvent::Submit { position: child });
    assert_eq!(r.attached(PAPER), ["below.txt"], "dropped on a row below the paper");

    // The row of the expanded paper is right above its first child row.
    let above = r.cx.debug_bounds(child_row).expect("a child row");
    let second = r.file("paper.txt");
    // `debug_bounds` gives the last child row; there are two now.
    let paper = point(above.center().x, above.top() - above.size.height - px(12.));
    r.drop_at(vec![second], paper);
    assert_eq!(r.attached(PAPER), ["below.txt", "paper.txt"], "dropped on the paper itself");
    assert_eq!(r.on_their_own(), 0);

    let third = r.file("own.txt");
    r.drop_at(vec![third], point(px(350.), px(880.)));
    assert_eq!(r.on_their_own(), 1, "an empty part of the list still makes a new item");
    assert!(r.cx.debug_bounds("file-drop-label").is_none(), "the label goes away after the drop");
    assert!(r.attached(OTHER).is_empty());
}

#[gpui::test]
fn files_dropped_on_an_expanded_paper_in_the_table_are_attached_to_it(cx: &mut TestAppContext) {
    check_list(ViewMode::Table, "table-child-row", cx);
}

#[gpui::test]
fn files_dropped_on_an_expanded_paper_in_the_cards_are_attached_to_it(cx: &mut TestAppContext) {
    check_list(ViewMode::Cards, "card-child-row", cx);
}

#[gpui::test]
fn a_file_dropped_on_a_paper_that_is_not_expanded_makes_a_new_item(cx: &mut TestAppContext) {
    let mut r = rig(Pane::List(ViewMode::Table), cx);
    r.state.update(r.cx, |s, cx| s.toggle_item_children(PAPER, cx));
    r.cx.run_until_parked();
    let row = r.center("table-row-0");
    let file = r.file("own.txt");
    r.drop_at(vec![file], row);
    assert_eq!(r.on_their_own(), 1);
    assert!(r.attached(PAPER).is_empty() && r.attached(OTHER).is_empty());
}

#[gpui::test]
fn the_trash_takes_no_files(cx: &mut TestAppContext) {
    let mut r = rig(Pane::List(ViewMode::Table), cx);
    r.state.update(r.cx, |s, cx| s.set_view(LibraryView::Trash, cx));
    r.cx.run_until_parked();
    let file = r.file("own.txt");
    r.drop_at(vec![file.clone()], point(px(350.), px(600.)));
    assert_eq!(r.on_their_own(), 0);
    assert_eq!(r.toasts(), ["Files cannot be added to the Trash."]);
    // A collection in the sidebar still takes them.
    let collection = {
        let db = r.fixture.open_db().unwrap();
        create_collection(&db, "Atoms", None, None, CreateCollectionOptions::default()).expect("collection")
    };
    r.state.update(r.cx, |s, cx| s.add_dropped_files(vec![file], Some(collection.key.clone()), cx));
    r.cx.run_until_parked();
    assert_eq!(r.on_their_own(), 1);
}

/// The window around the item pane takes dropped files too, and makes new items of them.
#[gpui::test]
fn in_the_whole_window_the_item_pane_takes_the_files_first(cx: &mut TestAppContext) {
    let mut r = rig(Pane::Window, cx);
    let pane = r.center("ip-scroll-body");
    let file = r.file("one.txt");
    r.drop_at(vec![file], pane);
    assert_eq!(r.attached(PAPER), ["one.txt"]);
    assert_eq!(r.on_their_own(), 0);
}

#[gpui::test]
fn the_label_names_the_place_and_the_number_of_files(cx: &mut TestAppContext) {
    let r = rig(Pane::List(ViewMode::Table), cx);
    let collection = {
        let db = r.fixture.open_db().unwrap();
        create_collection(&db, "Atoms", None, None, CreateCollectionOptions::default()).expect("collection")
    };
    r.state.update(r.cx, |s, _| {
        assert_eq!(s.attach_files_label("A paper", 1), "Attach to “A paper”");
        assert_eq!(s.attach_files_label(" ", 3), "Attach 3 files to “(untitled)”");
        assert_eq!(s.add_files_label(1), "Add as a new item to “My Library”");
        s.reload_all_sync();
        s.view = LibraryView::Collection(collection.key.clone());
        assert_eq!(s.add_files_label(3), "Add as 3 new items to “Atoms”");
        s.view = LibraryView::Trash;
        assert_eq!(s.attach_files_label("A paper", 1), "Files cannot be attached to an item in the Trash.");
        assert_eq!(s.add_files_label(1), "Files cannot be added to the Trash.");
        s.library_read_only = true;
        assert_eq!(s.add_files_label(1), "This library is read-only.");
        assert_eq!(s.attach_files_label("A paper", 1), "This library is read-only.");
    });
}

/// A key press hides the hover of the pointer until the pointer moves. Files that are dragged in must still arrive.
#[gpui::test]
fn files_can_be_dropped_after_a_key_press(cx: &mut TestAppContext) {
    let mut r = rig(Pane::Item, cx);
    r.cx.simulate_keystrokes("down");
    let file = r.file("one.txt");
    r.drop_at(vec![file], point(px(300.), px(600.)));
    assert_eq!(r.attached(PAPER), ["one.txt"]);
}
