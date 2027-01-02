//! The menu of an attachment or a note below an item in the list.
use std::sync::{Arc, Mutex};

use gpui::{
    AppContext as _, Entity, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::backend::menus_extra::ExtraAction;
use zn_ui_state::{AppState, ChildOrder, GroupBy, LibraryView, MenuAction, PopupMenuItem, QuickSearchMode, ViewMode};

const ITEM: &str = "PARENT01";

pub(crate) struct Rig<'a> {
    pub cx: &'a mut VisualTestContext,
    pub state: Entity<AppState>,
    list: Entity<ItemsPaneView>,
    pub pdf: String,
    pub _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// One article, opened and selected, with a linked PDF, a linked file that is gone, a web address and a note.
pub(crate) fn rig(cx: &mut TestAppContext, mode: ViewMode) -> Rig<'_> {
    let fixture = TempLibraryFixture::empty("child-menu").expect("fixture");
    let pdf = fixture.dir.join("paper.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").expect("write the file");
    let pdf = pdf.to_string_lossy().into_owned();
    let gone = fixture.dir.join("gone.pdf").to_string_lossy().into_owned();
    {
        let db = fixture.open_db().expect("db");
        let text = |s: &str| SqlValue::Text(s.to_owned());
        for (n, (key, kind, title)) in [
            (ITEM, "journalArticle", "An article"),
            ("ATTPDF01", "attachment", "The PDF"),
            ("ATTGONE1", "attachment", "The lost file"),
            ("ATTLINK1", "attachment", "The web page"),
            ("NOTE0001", "note", "The note"),
        ]
        .into_iter()
        .enumerate()
        {
            let date = format!("2026-01-0{}T00:00:00Z", n + 1);
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id)
                 VALUES(?, ?, ?, ?, '{}', ?, ?, 0, 1)",
                &[
                    text(key),
                    text(kind),
                    if key == ITEM { SqlValue::Null } else { text(ITEM) },
                    text(title),
                    text(&date),
                    text(&date),
                ],
            )
            .expect("insert an item");
        }
        for (key, mode, content_type, path, url) in [
            ("ATTPDF01", "linked_file", "application/pdf", text(&pdf), SqlValue::Null),
            ("ATTGONE1", "linked_file", "application/pdf", text(&gone), SqlValue::Null),
            ("ATTLINK1", "linked_url", "text/html", SqlValue::Null, text("https://example.org/page")),
        ] {
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, ?)",
                &[text(key), text(mode), text(content_type), path, url],
            )
            .expect("insert an attachment");
        }
    }
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.ask_before_trash = false;
    app.reload_items_sync();
    app.view_mode = mode;
    app.group_by = GroupBy::None;
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, cx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));
    cx.simulate_resize(size(px(1000.), px(800.)));
    state.update(cx, |s, cx| {
        s.select_item(ITEM.into(), 0, false, false, cx);
        s.toggle_item_children(ITEM, cx);
    });
    cx.update(|window, cx| {
        let focus = list.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
    Rig { cx, state, list, pdf, _fixture: fixture, _env: env }
}

impl Rig<'_> {
    fn children(&self) -> Vec<String> {
        self.cx.read(|cx| self.state.read(cx).item_children[ITEM].iter().map(|c| c.key.clone()).collect())
    }

    fn selected(&self) -> Option<String> {
        self.cx.read(|cx| self.list.read(cx).selected_child_key())
    }

    /// Select the row of `key` with the arrow keys.
    fn select(&mut self, key: &str) {
        for _ in 0..8 {
            if self.selected().as_deref() == Some(key) {
                return;
            }
            self.cx.simulate_keystrokes("down");
            self.cx.run_until_parked();
        }
        panic!("{key} is not in the list");
    }

    /// The entries of the menu that is open, which closes: label, whether it can be used, action.
    pub fn take_menu(&mut self) -> Vec<(String, bool, MenuAction)> {
        let menu = self.state.update(self.cx, |s, _| s.open_menu.take()).expect("the menu");
        menu.items
            .into_iter()
            .filter_map(|item| match item {
                PopupMenuItem::Action { label, disabled, action, .. } => Some((label, !disabled, action)),
                _ => None,
            })
            .collect()
    }

    pub fn menu_of(&mut self, key: &str) -> Vec<(String, bool, MenuAction)> {
        self.select(key);
        self.cx.simulate_keystrokes("shift-f10");
        self.cx.run_until_parked();
        self.take_menu()
    }

    /// The middle of the last row below the article.
    fn last_row(&mut self, selector: &'static str) -> gpui::Point<gpui::Pixels> {
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        self.cx.debug_bounds(selector).expect("the row").center()
    }

    /// The web addresses that Zinc opens in the browser from now on.
    fn capture_urls(&mut self) -> Arc<Mutex<Vec<String>>> {
        let opened: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = opened.clone();
        self.state.update(self.cx, |s, _| {
            s.extra.url_open_hook = Some(Arc::new(move |url: &str| {
                seen.lock().unwrap().push(url.to_owned());
                Ok(())
            }));
        });
        opened
    }

    pub fn run(&mut self, menu: Vec<(String, bool, MenuAction)>, label: &str) {
        let action = menu.into_iter().find(|e| e.0 == label).expect(label).2;
        self.state.update(self.cx, |s, cx| s.run_menu_action(action, cx));
        self.cx.run_until_parked();
    }
}

fn usable(menu: &[(String, bool, MenuAction)]) -> Vec<(&str, bool)> {
    menu.iter().map(|e| (e.0.as_str(), e.1)).collect()
}

fn a_right_click_opens_the_menu_of_the_row(cx: &mut TestAppContext, mode: ViewMode, selector: &'static str) {
    let mut r = rig(cx, mode);
    assert_eq!(r.selected(), None);
    // The rows share their selector, which finds the last one: first the note, then an attachment.
    for is_note in [true, false] {
        let last = r.children().pop().expect("a row");
        assert_eq!(last == "NOTE0001", is_note);
        let row = r.last_row(selector);
        r.cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::default());
        r.cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::default());
        assert_eq!(r.selected().as_deref(), Some(last.as_str()));
        let menu = r.take_menu();
        assert!(format!("{:?}", menu.last().expect("an entry").2).contains(&last), "{menu:?}");
        assert_eq!(menu.iter().any(|e| e.0 == "Open"), !is_note, "{menu:?}");
        r.run(menu, "Move to Trash");
    }
}

#[gpui::test]
fn a_right_click_opens_the_menu_of_a_card_row(cx: &mut TestAppContext) {
    a_right_click_opens_the_menu_of_the_row(cx, ViewMode::Cards, "card-child-row");
}

#[gpui::test]
fn a_right_click_opens_the_menu_of_a_table_row(cx: &mut TestAppContext) {
    a_right_click_opens_the_menu_of_the_row(cx, ViewMode::Table, "table-child-row");
}

#[gpui::test]
fn each_kind_of_child_has_its_own_entries(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let show = format!("Show in {}", zn_ui_theme::platform::file_manager_name());
    let file = |on_disk: bool| {
        vec![
            ("Open", on_disk),
            ("Open in Default App", on_disk),
            (show.as_str(), on_disk),
            ("Copy Link", true),
            ("Edit Title…", true),
            ("Rename File…", on_disk),
            ("Rename File from Metadata", on_disk),
            ("Move into Zinc", on_disk),
            ("Move to Trash", true),
        ]
    };
    assert_eq!(usable(&r.menu_of("ATTPDF01")), file(true));
    assert_eq!(usable(&r.menu_of("ATTGONE1")), file(false));
    let link = [("Open", true), ("Copy Link", true), ("Edit Title…", true), ("Move to Trash", true)];
    assert_eq!(usable(&r.menu_of("ATTLINK1")), link);
    assert_eq!(usable(&r.menu_of("NOTE0001")), [("Copy Link", true), ("Move to Trash", true)]);
}

#[gpui::test]
fn the_default_app_gets_the_file_of_the_row(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = opened.clone();
    r.state.update(r.cx, |s, _| {
        s.external_open_hook = Some(Arc::new(move |path: &std::path::Path| {
            seen.lock().unwrap().push(path.to_string_lossy().into_owned());
            Ok(())
        }));
    });
    let menu = r.menu_of("ATTPDF01");
    r.run(menu, "Open in Default App");
    assert_eq!(*opened.lock().unwrap(), [r.pdf.clone()]);
}

#[gpui::test]
fn after_move_to_trash_the_next_note_opens(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let before = r.children();
    assert_eq!(before[3], "NOTE0001");
    let menu = r.menu_of(&before[2]);
    r.run(menu, "Move to Trash");
    assert_eq!(r.selected().as_deref(), Some("NOTE0001"));
    assert_eq!(r.cx.read(|cx| r.state.read(cx).editing_note_key.clone()).as_deref(), Some("NOTE0001"));
}

#[gpui::test]
fn after_select_all_the_menu_is_the_one_of_the_items(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    r.select("ATTPDF01");
    r.state.update(r.cx, |s, _| s.selected_keys = vec![ITEM.into(), "OTHER001".into()]);
    r.cx.simulate_keystrokes("shift-f10");
    r.cx.run_until_parked();
    assert!(r.take_menu().iter().all(|e| e.0 != "Open in Default App"));
}

#[gpui::test]
fn move_to_trash_keeps_the_article_and_selects_the_next_row(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let before = r.children();
    let menu = r.menu_of(&before[1]);
    r.run(menu, "Move to Trash");
    assert_eq!(r.children(), [&before[0], &before[2], &before[3]].map(Clone::clone));
    assert_eq!(r.selected().as_ref(), Some(&before[2]));
    // The Delete key goes on with that row, not with the article.
    r.cx.simulate_keystrokes("delete");
    r.cx.run_until_parked();
    assert_eq!(r.children(), [before[0].clone(), before[3].clone()]);
    r.cx.read(|cx| {
        let s = r.state.read(cx);
        assert!(s.items.iter().any(|i| i.key == ITEM));
        assert!(s.view != LibraryView::Trash && s.open_dialog.is_none());
    });
}

#[gpui::test]
fn rename_file_asks_with_the_current_name(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let menu = r.menu_of("ATTPDF01");
    let path = r.state.read_with(r.cx, |s, _| s.resolve_attachment_path_and_url("ATTPDF01").0).expect("the file");
    r.run(menu, "Rename File…");
    match r.state.read_with(r.cx, |s, _| s.open_dialog.clone()) {
        Some(zn_ui_state::ActiveDialog::RenameAttachmentFile { keys, current_name }) => {
            assert_eq!(keys, ["ATTPDF01"]);
            assert_eq!(Some(current_name.as_str()), std::path::Path::new(&path).file_name().and_then(|n| n.to_str()));
        }
        other => panic!("{other:?}"),
    }
}

#[gpui::test]
fn without_a_title_an_attachment_gets_its_file_name_or_address(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    for (key, name) in [("ATTPDF01", "paper.pdf"), ("ATTGONE1", "gone.pdf"), ("ATTLINK1", "https://example.org/page")] {
        let data = serde_json::json!({ "itemType": "attachment", "parentItem": ITEM });
        change_library(&r, &format!("UPDATE items SET data = '{data}' WHERE key = '{key}'"));
        r.state.update(r.cx, |s, cx| s.save_attachment_title(key, "  ", cx));
        let children = r.cx.read(|cx| r.state.read(cx).item_children[ITEM].clone());
        assert_eq!(children.iter().find(|c| c.key == key).expect(key).title, name);
    }

    // A file from Zotero that is not on this computer.
    let title = |r: &mut Rig, name: Option<&str>, path: &str| {
        let data = serde_json::json!({ "itemType": "attachment", "parentItem": ITEM, "title": "Old", "filename": name });
        change_library(r, &format!("UPDATE items SET title = 'Old', data = '{data}' WHERE key = 'ATTGONE1'"));
        change_library(
            r,
            &format!("UPDATE attachments SET link_mode = 'imported_file', path = {path} WHERE item_key = 'ATTGONE1'"),
        );
        r.state.update(r.cx, |s, cx| s.save_attachment_title("ATTGONE1", "", cx));
        let db = r._fixture.open_db().expect("db");
        let rows = db.query_rows("SELECT title FROM items WHERE key = 'ATTGONE1'", &[]).expect("read the title");
        rows[0].get_str("title").map(str::to_owned)
    };
    assert_eq!(title(&mut r, None, "'storage:lost.pdf'"), Some("lost.pdf".to_owned()));
    assert_eq!(title(&mut r, None, "'attachments:lost.pdf'"), Some("lost.pdf".to_owned()));
    assert_eq!(title(&mut r, Some("lost.pdf"), "NULL"), Some("lost.pdf".to_owned()));
    assert_eq!(title(&mut r, None, "NULL"), Some("Old".to_owned()), "Zinc knows no name");
}

#[gpui::test]
fn after_the_last_row_the_one_above_it_is_selected(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let mut left = r.children();
    r.select(&left[3].clone());
    // One row after the other from the end, until the article has none.
    while let Some(key) = left.pop() {
        assert_eq!(r.selected().as_ref(), Some(&key));
        let menu = r.menu_of(&key);
        r.run(menu, "Move to Trash");
        assert_eq!(r.selected().as_ref(), left.last());
        r.cx.read(|cx| assert!(r.state.read(cx).items.iter().any(|i| i.key == ITEM)));
    }
}

/// `Shift+F10` opens no menu for a note, or for the article, that `hide` took out of the list.
fn a_hidden_row_has_no_menu(cx: &mut TestAppContext, hide: fn(&mut AppState, &mut gpui::Context<AppState>)) {
    let mut r = rig(cx, ViewMode::Table);
    for child in [None, Some("NOTE0001")] {
        if let Some(key) = child {
            r.select(key);
        }
        let menu = |r: &mut Rig| {
            r.cx.run_until_parked();
            r.cx.simulate_keystrokes("shift-f10");
            r.cx.run_until_parked();
            r.state.update(r.cx, |s, _| s.open_menu.take().is_some())
        };
        assert!(menu(&mut r), "{child:?}: shown");
        r.state.update(r.cx, |s, cx| {
            hide(s, cx);
            s.bump_items_revision();
            cx.notify();
        });
        assert!(!menu(&mut r), "{child:?}: hidden");
        r.state.update(r.cx, |s, cx| {
            s.collapsed_groups.clear();
            s.set_filter_query(String::new(), cx);
            s.bump_items_revision();
            cx.notify();
        });
        assert!(menu(&mut r), "{child:?}: shown again");
    }
}

#[gpui::test]
fn a_row_in_a_collapsed_group_has_no_menu(cx: &mut TestAppContext) {
    a_hidden_row_has_no_menu(cx, |s, cx| {
        s.set_group_by(GroupBy::ItemType, cx);
        s.collapsed_groups.insert("journalArticle".to_owned());
    });
}

#[gpui::test]
fn a_row_behind_the_full_text_results_has_no_menu(cx: &mut TestAppContext) {
    a_hidden_row_has_no_menu(cx, |s, cx| {
        s.set_qmode(QuickSearchMode::Fulltext, cx);
        s.set_filter_query("nothing has this".into(), cx);
    });
}

#[gpui::test]
fn a_removal_outside_the_menu_leaves_the_item_pane_in_place(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let before = r.children();
    r.select("NOTE0001");
    r.state.update(r.cx, |s, cx| {
        s.pending_section_jump = None;
        s.pending_attachment_jump = None;
        // The trash button of the note in the item pane.
        s.set_items_deleted(&["NOTE0001".to_owned()], true, cx);
    });
    r.cx.run_until_parked();
    assert_eq!(r.selected().as_ref(), Some(&before[2]), "the list selects the row above");
    r.cx.read(|cx| {
        let s = r.state.read(cx);
        assert!(s.pending_section_jump.is_none() && s.pending_attachment_jump.is_none());
    });
}

/// The menu of the only row moved it to the Trash, so there was no neighbour to go to. A later removal in the item pane
/// still leaves the pane where it is.
#[gpui::test]
fn a_restored_note_does_not_move_the_item_pane_when_it_is_removed_there(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let others: Vec<String> = r.children().into_iter().filter(|key| key != "NOTE0001").collect();
    r.state.update(r.cx, |s, cx| s.set_items_deleted(&others, true, cx));
    r.cx.run_until_parked();
    let menu = r.menu_of("NOTE0001");
    r.run(menu, "Move to Trash");
    assert!(r.children().is_empty());
    r.state.update(r.cx, |s, cx| s.set_items_deleted(&["NOTE0001".to_owned(), "ATTPDF01".to_owned()], false, cx));
    r.cx.run_until_parked();
    // Without rows below it, the article was closed.
    r.state.update(r.cx, |s, cx| s.toggle_item_children(ITEM, cx));
    r.cx.run_until_parked();
    r.select("NOTE0001");
    r.state.update(r.cx, |s, cx| {
        s.pending_section_jump = None;
        s.pending_attachment_jump = None;
        s.set_items_deleted(&["NOTE0001".to_owned()], true, cx);
    });
    r.cx.run_until_parked();
    assert_eq!(r.selected().as_deref(), Some("ATTPDF01"));
    r.cx.read(|cx| {
        let s = r.state.read(cx);
        assert!(s.pending_section_jump.is_none() && s.pending_attachment_jump.is_none());
    });
}

#[gpui::test]
fn in_the_trash_the_menu_ends_with_delete_permanently(cx: &mut TestAppContext) {
    let r = rig(cx, ViewMode::Table);
    r.state.update(r.cx, |s, _| {
        s.view = LibraryView::Trash;
        let pdf = s.item_children[ITEM].iter().find(|c| c.key == "ATTPDF01").cloned().expect("the PDF");
        let labels: Vec<String> = s
            .child_menu(ITEM, "The PDF", &pdf, MenuAction::Noop)
            .into_iter()
            .filter_map(|item| match item {
                PopupMenuItem::Action { label, .. } => Some(label),
                _ => None,
            })
            .collect();
        let show = format!("Show in {}", zn_ui_theme::platform::file_manager_name());
        assert_eq!(labels, ["Open", "Open in Default App", show.as_str(), "Delete Permanently…"]);
    });
}

fn a_web_link_opens_in_the_browser(cx: &mut TestAppContext, mode: ViewMode, selector: &'static str) {
    let mut r = rig(cx, mode);
    let opened = r.capture_urls();
    r.select("ATTLINK1");
    r.cx.simulate_keystrokes("enter");
    r.cx.run_until_parked();
    assert_eq!(*opened.lock().unwrap(), ["https://example.org/page"]);
    // A double-click, on the last row.
    for key in r.children().into_iter().filter(|key| key != "ATTLINK1").collect::<Vec<_>>() {
        r.state.update(r.cx, |s, cx| s.set_items_deleted(&[key], true, cx));
    }
    r.cx.run_until_parked();
    assert_eq!(r.children(), ["ATTLINK1"]);
    let row = r.last_row(selector);
    // The third click of a triple-click opens nothing more.
    for click_count in [1, 2, 3] {
        r.cx.simulate_event(gpui::MouseDownEvent {
            position: row,
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
        r.cx.simulate_event(gpui::MouseUpEvent {
            position: row,
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
    }
    r.cx.run_until_parked();
    assert_eq!(opened.lock().unwrap().len(), 2);
    r.cx.read(|cx| assert!(r.state.read(cx).reader_tabs.is_empty()));
}

#[gpui::test]
fn a_web_link_opens_in_the_browser_from_a_table_row(cx: &mut TestAppContext) {
    a_web_link_opens_in_the_browser(cx, ViewMode::Table, "table-child-row");
}

#[gpui::test]
fn a_web_link_opens_in_the_browser_from_a_card_row(cx: &mut TestAppContext) {
    a_web_link_opens_in_the_browser(cx, ViewMode::Cards, "card-child-row");
}

#[gpui::test]
fn show_file_says_when_the_file_is_gone(cx: &mut TestAppContext) {
    let r = rig(cx, ViewMode::Table);
    r.state.update(r.cx, |s, cx| s.show_attachment_file(vec!["ATTGONE1".into()], cx));
    let titles: Vec<String> = r.cx.read(|cx| r.state.read(cx).toasts.iter().map(|t| t.title.clone()).collect());
    assert_eq!(titles, ["This attachment has no file on this computer"]);
    // Of several files, it shows the first one that is there.
    let shown = r.cx.read(|cx| r.state.read(cx).file_to_show(&["ATTGONE1".into(), "ATTPDF01".into()]));
    assert_eq!(shown.as_deref(), Some(r.pdf.as_str()));
}

/// Runs `sql` on the library of the test.
pub(crate) fn change_library(r: &Rig<'_>, sql: &str) {
    r._fixture.open_db().expect("db").execute(sql, &[]).expect("change the library");
}

/// Zinc never renames the files of a group, or a file that the library does not name.
#[gpui::test]
fn a_file_that_zinc_leaves_alone_can_be_opened_but_not_renamed(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let names = ["Open", "Open in Default App", "Rename File…", "Rename File from Metadata"];
    let entries = |menu: &[(String, bool, MenuAction)]| {
        names.map(|name| menu.iter().find(|e| e.0 == name).expect(name).1)
    };
    assert_eq!(entries(&r.menu_of("ATTPDF01")), [true; 4]);

    change_library(
        &r,
        "INSERT INTO libraries(id, type, group_id, name, editable, files_editable, removed)
         VALUES(2, 'group', 99, 'Lab group', 1, 1, 0)",
    );
    change_library(&r, "UPDATE items SET library_id = 2 WHERE key = 'ATTPDF01'");
    assert_eq!(entries(&r.menu_of("ATTPDF01")), [true, true, false, false], "in a group");

    change_library(&r, "UPDATE items SET library_id = 1 WHERE key = 'ATTPDF01'");
    change_library(&r, "UPDATE attachments SET link_mode = 'imported_file', path = NULL WHERE item_key = 'ATTPDF01'");
    let folder = std::path::Path::new(r._fixture.db_path_str().unwrap()).with_file_name("storage").join("ATTPDF01");
    std::fs::create_dir_all(&folder).expect("the storage folder");
    std::fs::write(folder.join("paper.pdf"), b"%PDF-1.4\n").expect("the stored file");
    assert_eq!(entries(&r.menu_of("ATTPDF01")), [true, true, false, false], "without a path");
}

#[gpui::test]
fn an_attachment_without_an_address_or_a_file_says_so(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    change_library(&r, "UPDATE attachments SET url = '  ' WHERE item_key = 'ATTLINK1'");
    let link = [("Open", false), ("Copy Link", true), ("Edit Title…", true), ("Move to Trash", true)];
    assert_eq!(usable(&r.menu_of("ATTLINK1")), link);

    // The file went away while the menu was open.
    r.state.update(r.cx, |s, cx| {
        s.toasts.clear();
        s.run_menu_action(MenuAction::Extra(ExtraAction::OpenInDefaultApp("ATTGONE1".into())), cx);
    });
    let titles: Vec<String> = r.cx.read(|cx| r.state.read(cx).toasts.iter().map(|t| t.title.clone()).collect());
    assert_eq!(titles, ["This attachment has no file on this computer"]);
}

/// The attachments come before the notes, in the order chosen under **Customise**. The main file keeps its label.
#[gpui::test]
fn the_main_file_has_a_label_in_both_views(cx: &mut TestAppContext) {
    for mode in [ViewMode::Cards, ViewMode::Table] {
        let r = rig(cx, mode);
        let db = r._fixture.open_db().expect("db");
        db.execute("UPDATE items SET date_added = '2026-02-01T00:00:00Z' WHERE key = 'ATTPDF01'", &[]).expect("date");
        r.state.update(r.cx, |s, cx| {
            s.expanded_items.clear();
            s.item_children.clear();
            s.toggle_item_children(ITEM, cx);
        });
        r.cx.run_until_parked();
        for (order, rows) in [
            (ChildOrder::ByDate, ["ATTGONE1", "ATTLINK1", "ATTPDF01", "NOTE0001"]),
            (ChildOrder::ByTitle, ["ATTGONE1", "ATTPDF01", "ATTLINK1", "NOTE0001"]),
        ] {
            r.state.update(r.cx, |s, cx| {
                s.set_child_order(order);
                cx.notify();
            });
            r.cx.run_until_parked();
            let drawn = rows.map(|_| {
                r.cx.simulate_keystrokes("down");
                r.cx.run_until_parked();
                r.selected().unwrap_or_default()
            });
            assert_eq!(drawn, rows, "{mode:?}, {order:?}");
            for _ in rows {
                r.cx.simulate_keystrokes("up");
                r.cx.run_until_parked();
            }
        }

        let label = r.cx.debug_bounds("main-file-label").expect("the label").center();
        r.cx.simulate_click(label, Modifiers::default());
        r.cx.run_until_parked();
        assert_eq!(r.selected().as_deref(), Some("ATTPDF01"), "{mode:?}");

        // A single file needs no label.
        r.state.update(r.cx, |s, cx| s.set_items_deleted(&["ATTGONE1".to_owned()], true, cx));
        r.cx.run_until_parked();
        assert!(r.cx.debug_bounds("main-file-label").is_none(), "{mode:?}");
    }
}
