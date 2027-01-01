//! Copying items into another library: dropped on a library in the sidebar, and with "Copy to…".

use gpui::{
    AppContext as _, Context, CursorStyle, Entity, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    ParentElement as _, Render, ScrollDelta, ScrollEvent, StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext,
    Window, div, point, px, size,
};
use serde_json::{Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail, patch_item};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_chrome::{OverlayHostView, SidebarView};
use zn_ui_itempane::item_copy_menu_items;
use zn_ui_list::item_context_menu;
use zn_ui_state::{
    AddItemsPrompt, AppState, CopyOptions, CopyTarget, DragItemsPayload, Keep, LibraryView, MenuAction, PopupMenuItem, ToastKind,
};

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
    // The panel shows only a part of a long list: scroll until the row is on screen.
    let in_list = name.starts_with("copy-keep") || name.starts_with("copy-take");
    for down in [-60., 60.].into_iter().flat_map(|down| [down; 12]).take(if in_list { 24 } else { 0 }) {
        let list = cx.debug_bounds("copy-differences").expect("the panel");
        if cx.debug_bounds(name).is_some_and(|row| list.contains(&row.center())) {
            break;
        }
        let delta = ScrollDelta::Pixels(point(px(0.), px(down)));
        cx.simulate_event(ScrollEvent { position: list.center(), delta, ..Default::default() });
        redraw(cx);
    }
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
    assert!(cx.read(|cx| state.read(cx).undo_stack.last_cannot_be_undone()), "Undo does not take back an older change");
    let (title, details, kind) = last_toast(&state, cx);
    assert_eq!((title.as_str(), kind), ("Copied 1 item to “Lab group”", ToastKind::Success));
    assert_eq!(details, "Notes left out: 1\nAI notes left out: 1\nTo include notes, right-click the item and choose “Copy to…”.");

    let toasts = cx.read(|cx| state.read(cx).toasts.len());
    drag_paper(cx, "group-lib-2");
    assert_eq!(cx.read(|cx| state.read(cx).toasts.len()), toasts, "the dialog says it");
    click(cx, "copy-exists-cancel");
    assert!(cx.debug_bounds("copy-exists-merge").is_none());
    assert_eq!(items(&fixture, GROUP).len(), 2, "there is one copy only");

    // The question does not take the place of a dialog that the user opened meanwhile.
    let target = CopyTarget { library_id: GROUP, collection: None };
    state.update(cx, |st, cx| {
        st.copy_items_to_library(vec!["PAPER001".into()], target, CopyOptions::default(), cx);
        st.open_copy_dialog(vec!["PAPER001".into()], cx);
    });
    redraw(cx);
    assert_eq!(last_toast(&state, cx).0, "Already in “Lab group”");
    click(cx, "copy-to-cancel");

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
fn a_file_dropped_without_its_paper_is_explained(cx: &mut TestAppContext) {
    let fixture = library("copy-only-a-file");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (state, cx) = open(&fixture, cx);
    let target = CopyTarget { library_id: GROUP, collection: None };
    state.update(cx, |st, cx| st.copy_items_to_library(vec!["FILE0001".into()], target, CopyOptions::default(), cx));
    redraw(cx);
    let (title, details, kind) = last_toast(&state, cx);
    assert_eq!((title.as_str(), kind), ("Nothing was copied", ToastKind::Info));
    assert_eq!(details, "A file or note is copied only together with its item. Left out: 1");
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

    // Both panels ask only about what the paper has.
    fn boxes(cx: &mut VisualTestContext) -> [bool; 2] {
        ["copy-to-notes", "copy-to-ai-notes"].map(|name| cx.debug_bounds(name).is_some())
    }
    for (gone, left) in [("FILE0002", [true, false]), ("NOTE0001", [false, false])] {
        fixture.open_db().unwrap().execute("UPDATE items SET deleted = 1 WHERE key = ?", &[SqlValue::Text(gone.into())]).unwrap();
        copy_to(cx);
        assert_eq!(boxes(cx), left, "without {gone}");
        click(cx, "copy-to-place-0");
        click(cx, "copy-to-copy");
        assert!(cx.debug_bounds("copy-exists-merge").is_some());
        assert_eq!(boxes(cx), left, "without {gone}");
        click(cx, "copy-exists-cancel");
    }
}

/// The rows of the panel: name, text of the copy, text of the original.
fn differences(state: &Entity<AppState>, cx: &VisualTestContext) -> Vec<(String, String, String)> {
    cx.read(|cx| match &state.read(cx).add_items_dialog().expect("a question").prompt {
        AddItemsPrompt::CopyExists(p) => {
            p.differences.iter().map(|d| (d.label.clone(), d.existing.text.clone(), d.new.text.clone())).collect()
        }
        other => panic!("{other:?}"),
    })
}

fn row(name: &str, existing: &str, new: &str) -> (String, String, String) {
    (name.into(), existing.into(), new.into())
}

#[gpui::test]
fn a_copy_that_exists_is_merged_or_overwritten(cx: &mut TestAppContext) {
    let fixture = library("copy-exists");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (state, cx) = open(&fixture, cx);
    let patch = |key: &str, data: Value| {
        patch_item(&fixture.open_db().unwrap(), key, data.as_object().unwrap()).unwrap();
    };
    drag_paper(cx, "group-lib-2");

    // Only something new: "Merge" adds it without another question.
    drag_paper(cx, "group-lib-2");
    click(cx, "copy-to-notes");
    click(cx, "copy-exists-merge");
    assert!(cx.debug_bounds("copy-exists-merge").is_none());
    assert_eq!(items(&fixture, GROUP).len(), 3);
    let (title, details, kind) = last_toast(&state, cx);
    assert_eq!((title.as_str(), details.as_str(), kind), ("Updated 1 item in “Lab group”", "AI notes left out: 1", ToastKind::Success));
    drag_paper(cx, "group-lib-2");
    click(cx, "copy-exists-merge");
    assert_eq!(last_toast(&state, cx).0, "Nothing was changed in “Lab group”");

    // The title, the note and the file differ. Long texts begin shortly before the difference.
    let start = "The same beginning of both notes, which says nothing about what was changed later:";
    patch("NOTE0001", json!({ "note": format!("<p>{start} new</p>") }));
    let copied_note = "SELECT key FROM items WHERE library_id = 2 AND item_type = 'note'";
    let copied_note = fixture.open_db().unwrap().query_rows(copied_note, &[]).unwrap()[0].get_str("key").unwrap().to_owned();
    patch(&copied_note, json!({ "note": format!("<p>{start} old</p>") }));
    patch("PAPER001", json!({ "title": "A better title" }));
    let file = std::path::Path::new(fixture.db_path_str().unwrap()).with_file_name("storage").join("FILE0001/data.txt");
    std::fs::write(&file, "x".repeat(3000)).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)).unwrap();
    drag_paper(cx, "group-lib-2");
    click(cx, "copy-to-notes");
    click(cx, "copy-exists-merge");
    // No time passes in a test: the messages of the earlier steps would lie over the buttons.
    state.update(cx, |st, _| st.toasts.clear());
    let mut rows = differences(&state, cx);
    rows.sort();
    assert_eq!(rows, [
        row("", "…s nothing about what was changed later: old", "…s nothing about what was changed later: new"),
        row("Title", "A paper", "A better title"),
        row("data.txt", "data.txt · 1 KB", "data.txt · 3 KB"),
    ]);
    let place = |name: &str| {
        cx.read(|cx| match &state.read(cx).add_items_dialog().unwrap().prompt {
            AddItemsPrompt::CopyExists(p) => {
                let index = p.differences.iter().position(|d| d.label == name).unwrap();
                (index, p.differences[index].new.changed.clone())
            }
            other => panic!("{other:?}"),
        })
    };
    let (title, (note, _), (file, changed)) = (place("Title").0, place(""), place("data.txt"));
    assert_eq!(changed, "2023-11-14 22:13", "the date of the file, not of the item");
    let named = |name: &str, index: usize| -> &'static str { Box::leak(format!("{name}-{index}").into_boxed_str()) };
    assert!(cx.debug_bounds(named("copy-keep-both", title)).is_none(), "a field has one value");
    click(cx, named("copy-take-new", title));
    click(cx, named("copy-take-new", note));
    click(cx, named("copy-keep-existing", note));
    click(cx, named("copy-keep-both", file));
    let keeps = cx.read(|cx| match &state.read(cx).add_items_dialog().unwrap().prompt {
        AddItemsPrompt::CopyExists(p) => [title, note, file].map(|index| p.differences[index].keep),
        other => panic!("{other:?}"),
    });
    assert_eq!(keeps, [Keep::New, Keep::Existing, Keep::Both]);

    // One click for all of them, and back.
    for (name, keep) in [("copy-take-all-new", Keep::New), ("copy-keep-all-existing", Keep::Existing)] {
        click(cx, name);
        cx.read(|cx| match &state.read(cx).add_items_dialog().unwrap().prompt {
            AddItemsPrompt::CopyExists(p) => assert!(p.differences.iter().all(|d| d.keep == keep), "{name}"),
            other => panic!("{other:?}"),
        });
    }
    click(cx, named("copy-take-new", title));
    click(cx, named("copy-keep-both", file));

    // A sync changes the title meanwhile: nothing is merged, and only the title must be chosen again.
    let before = items(&fixture, GROUP);
    patch("PAPER001", json!({ "title": "The best title" }));
    click(cx, "copy-exists-merge");
    assert_eq!(items(&fixture, GROUP), before);
    assert!(last_toast(&state, cx).0.starts_with("Something changed in the meantime."));
    state.update(cx, |st, _| st.toasts.clear());
    let keeps = cx.read(|cx| match &state.read(cx).add_items_dialog().unwrap().prompt {
        AddItemsPrompt::CopyExists(p) => [title, note, file].map(|index| p.differences[index].keep),
        other => panic!("{other:?}"),
    });
    assert_eq!(keeps, [Keep::Existing, Keep::Existing, Keep::Both]);
    click(cx, named("copy-take-new", title));
    click(cx, "copy-exists-merge");
    assert_eq!(last_toast(&state, cx).0, "Updated 1 item in “Lab group”", "{}", last_toast(&state, cx).1);
    assert_eq!(items(&fixture, GROUP), [
        "journalArticle The best title", "attachment data.txt", "attachment data.txt",
        &format!("note {start} old"),
    ]);

    // "Overwrite" takes the note of the original, and the file that only the copy has goes to the trash.
    drag_paper(cx, "group-lib-2");
    click(cx, "copy-to-notes");
    click(cx, "copy-to-ai-notes");
    click(cx, "copy-exists-overwrite");
    let left = fixture.open_db().unwrap().query_rows("SELECT title FROM items WHERE library_id = 2 AND deleted = 0", &[]).unwrap();
    let mut left: Vec<_> = left.iter().map(|row| row.get_str("title").unwrap().to_owned()).collect();
    left.sort();
    assert_eq!(left, ["AGENTS.md".to_owned(), "The best title".into(), format!("{start} new"), "data.txt".into()]);
    assert_eq!(last_toast(&state, cx).0, "Updated 1 item in “Lab group”");
}

#[gpui::test]
fn both_sides_of_a_difference_can_be_looked_at(cx: &mut TestAppContext) {
    let fixture = library("copy-show");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (state, cx) = open(&fixture, cx);
    let patch = |key: &str, data: Value| {
        patch_item(&fixture.open_db().unwrap(), key, data.as_object().unwrap()).unwrap();
    };
    let key_in_group = |item_type: &str| {
        let sql = "SELECT key FROM items WHERE library_id = 2 AND item_type = ?";
        let rows = fixture.open_db().unwrap().query_rows(sql, &[SqlValue::Text(item_type.into())]).unwrap();
        rows[0].get_str("key").unwrap().to_owned()
    };
    drag_paper(cx, "group-lib-2");
    drag_paper(cx, "group-lib-2");
    click(cx, "copy-to-notes");
    click(cx, "copy-exists-merge");
    patch("PAPER001", json!({ "title": "A better title" }));
    patch("NOTE0001", json!({ "note": "<p>changed</p>" }));
    drag_paper(cx, "group-lib-2");
    click(cx, "copy-to-notes");
    click(cx, "copy-exists-merge");
    state.update(cx, |st, _| st.toasts.clear());
    let rows: Vec<String> = differences(&state, cx).into_iter().map(|row| row.0).collect();
    assert_eq!(rows, ["Title", ""]);
    click(cx, "copy-take-new-0");

    // The note of the copy, in the group. The bar takes the place of the panel, and the user can work.
    click(cx, "copy-keep-existing-show-1");
    let shown = |cx: &VisualTestContext| {
        cx.read(|cx| {
            let st = state.read(cx);
            assert!(st.open_dialog.is_none() && st.right_open);
            (st.library_id, st.primary_selected.clone().unwrap(), st.editing_note_key.clone())
        })
    };
    assert_eq!(shown(cx), (GROUP, key_in_group("journalArticle"), Some(key_in_group("note"))));
    assert!(cx.debug_bounds("copy-exists-merge").is_none() && cx.debug_bounds("copy-waiting-continue").is_some());
    patch("NOTE0001", json!({ "note": "<p>changed again</p>" }));

    // Back in the panel the earlier choice is there, and the note is the present one.
    click(cx, "copy-waiting-continue");
    assert!(cx.debug_bounds("copy-waiting-continue").is_none());
    assert_eq!(differences(&state, cx), [row("Title", "A paper", "A better title"), row("", "private", "changed again")]);
    let keeps = cx.read(|cx| match &state.read(cx).add_items_dialog().unwrap().prompt {
        AddItemsPrompt::CopyExists(p) => p.differences.iter().map(|d| d.keep).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    });
    assert_eq!(keeps, [Keep::New, Keep::Existing]);

    // The original's note and the paper itself, in My Library.
    click(cx, "copy-take-new-show-1");
    assert_eq!(shown(cx), (1, "PAPER001".into(), Some("NOTE0001".into())));
    click(cx, "copy-waiting-continue");
    click(cx, "copy-take-new-show-0");
    assert_eq!(shown(cx), (1, "PAPER001".into(), None));

    // "Back to Merge" only shows the panel: nothing was merged so far. "Cancel" in the bar forgets it.
    assert!(items(&fixture, GROUP).contains(&"journalArticle A paper".to_owned()));
    click(cx, "copy-waiting-cancel");
    assert!(cx.debug_bounds("copy-waiting-continue").is_none());
    assert!(cx.read(|cx| state.read(cx).open_dialog.is_none() && state.read(cx).waiting_copy_panel().is_none()));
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
