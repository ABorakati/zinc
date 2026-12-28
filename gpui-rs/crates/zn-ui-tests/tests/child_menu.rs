//! The menu of an attachment or a note below an item in the list.
use std::sync::{Arc, Mutex};

use gpui::{
    AppContext as _, Entity, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, GroupBy, LibraryView, MenuAction, PopupMenuItem, ViewMode};

const ITEM: &str = "PARENT01";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    list: Entity<ItemsPaneView>,
    pdf: String,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// One article, opened and selected, with a linked PDF, a linked file that is gone, a web address and a note.
fn rig(cx: &mut TestAppContext, mode: ViewMode) -> Rig<'_> {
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
    fn take_menu(&mut self) -> Vec<(String, bool, MenuAction)> {
        let menu = self.state.update(self.cx, |s, _| s.open_menu.take()).expect("the menu");
        menu.items
            .into_iter()
            .filter_map(|item| match item {
                PopupMenuItem::Action { label, disabled, action, .. } => Some((label, !disabled, action)),
                _ => None,
            })
            .collect()
    }

    fn menu_of(&mut self, key: &str) -> Vec<(String, bool, MenuAction)> {
        self.select(key);
        self.cx.simulate_keystrokes("shift-f10");
        self.cx.run_until_parked();
        self.take_menu()
    }

    fn run(&mut self, menu: Vec<(String, bool, MenuAction)>, label: &str) {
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
    let last = r.children().pop().expect("a row");
    assert_eq!(r.selected(), None);
    // The rows share their selector: this finds the last one.
    let row = r.cx.debug_bounds(selector).expect("the row").center();
    r.cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::default());
    r.cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::default());
    assert_eq!(r.selected().as_deref(), Some(last.as_str()));
    let menu = r.take_menu();
    assert!(menu.iter().all(|e| format!("{:?}", e.2).contains(&last)), "{menu:?}");
    assert!(menu.iter().any(|e| e.0 == "Move to Trash"), "{menu:?}");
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
            ("Rename File…", on_disk),
            ("Rename from Metadata", on_disk),
            ("Move into Zinc", on_disk),
            ("Move to Trash", true),
        ]
    };
    assert_eq!(usable(&r.menu_of("ATTPDF01")), file(true));
    assert_eq!(usable(&r.menu_of("ATTGONE1")), file(false));
    assert_eq!(usable(&r.menu_of("ATTLINK1")), [("Open", true), ("Move to Trash", true)]);
    assert_eq!(usable(&r.menu_of("NOTE0001")), [("Move to Trash", true)]);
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
