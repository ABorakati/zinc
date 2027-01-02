//! Deleting, restoring and finding an attachment of an item, with the keys and the menu of the list.
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, point, px, size};
use zn_base::traits::SqlBackend as _;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{ActiveTab, AppState, GroupBy, LibraryView, MenuAction, PopupMenuItem, ViewMode};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    list: Entity<ItemsPaneView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// Two articles. The first is selected and open in the list, with a PDF, a second file and two notes.
fn rig(cx: &mut TestAppContext) -> Rig<'_> {
    let fixture = TempLibraryFixture::empty("delete-attachment").expect("fixture");
    let pdf = fixture.dir.join("paper.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").expect("write the file");
    let pdf = pdf.to_string_lossy().replace('\'', "''");
    fixture
        .open_db()
        .expect("db")
        .execute_batch(&format!(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id) VALUES
             ('ARTICLE1', 'journalArticle', NULL, 'An article', '{{\"title\":\"An article\"}}', '2026-01-01', '2026-01-01', 0, 1),
             ('ARTICLE2', 'journalArticle', NULL, 'Something else', '{{\"title\":\"Something else\"}}', '2026-01-02', '2026-01-02', 0, 1),
             ('ATTPDF01', 'attachment', 'ARTICLE1', 'Published version', '{{\"title\":\"Published version\"}}', '2026-01-03', '2026-01-03', 0, 1),
             ('ATTTXT01', 'attachment', 'ARTICLE1', 'Measured data', '{{\"title\":\"Measured data\"}}', '2026-01-04', '2026-01-04', 0, 1),
             ('NOTE0001', 'note', 'ARTICLE1', 'First note', '{{\"title\":\"First note\"}}', '2026-01-05', '2026-01-05', 0, 1),
             ('NOTE0002', 'note', 'ARTICLE1', 'Second note', '{{\"title\":\"Second note\"}}', '2026-01-06', '2026-01-06', 0, 1);
             INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES
             ('ATTPDF01', 'linked_file', 'application/pdf', '{pdf}'),
             ('ATTTXT01', 'linked_file', 'text/plain', '/nowhere/data.txt');"
        ))
        .expect("the library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.ask_before_trash = false;
    app.reload_items_sync();
    app.view_mode = ViewMode::Table;
    app.group_by = GroupBy::None;
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, cx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));
    cx.simulate_resize(size(px(1000.), px(800.)));
    let mut rig = Rig { cx, state, list, _fixture: fixture, _env: env };
    rig.focus_article();
    rig
}

impl Rig<'_> {
    fn read<R>(&self, f: impl FnOnce(&AppState) -> R) -> R {
        self.cx.read(|cx| f(self.state.read(cx)))
    }

    fn wait(&mut self, what: &str, ready: impl Fn(&AppState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.cx.run_until_parked();
            if self.read(&ready) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "never happened: {what}; search {:?}, rows {:?}",
                self.read(|s| s.filter_query.clone()),
                self.read(|s| s.items.iter().map(|i| i.key.clone()).collect::<Vec<_>>())
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn show(&mut self, view: LibraryView, rows: usize) {
        self.state.update(self.cx, |s, cx| s.set_view(view, cx));
        self.wait("the view", |s| s.items.len() == rows);
    }

    /// Select the first article, open its row and give the list the keyboard.
    fn focus_article(&mut self) {
        self.wait("the articles", |s| s.items.iter().any(|i| i.key == "ARTICLE1"));
        self.state.update(self.cx, |s, cx| {
            let at = s.items.iter().position(|i| i.key == "ARTICLE1").unwrap();
            s.select_item("ARTICLE1".into(), at, false, false, cx);
            if !s.expanded_items.contains("ARTICLE1") {
                s.toggle_item_children("ARTICLE1", cx);
            }
        });
        let list = self.list.clone();
        self.cx.update(|window, cx| {
            let focus = list.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        self.wait("the rows below it", |s| s.item_children.contains_key("ARTICLE1"));
    }

    fn selected_child(&self) -> Option<String> {
        self.cx.read(|cx| self.list.read(cx).selected_child_key())
    }

    fn select_child(&mut self, key: &str) {
        for _ in 0..8 {
            if self.selected_child().as_deref() == Some(key) {
                return;
            }
            self.keys("down");
        }
        panic!("{key} is not in the list");
    }

    fn children(&self) -> Vec<String> {
        self.read(|s| s.item_children["ARTICLE1"].iter().map(|c| c.key.clone()).collect())
    }

    /// Run an entry of the right-click menu of an item.
    fn menu(&mut self, key: &str, entry: &str) {
        let action = self.state.update(self.cx, |s, cx| {
            let item = s.items.iter().find(|i| i.key == key).cloned().expect("the row");
            let entries = zn_ui_list::item_context_menu(s, &item);
            s.open_popup_menu(point(px(10.), px(10.)), 260., entries, cx);
            let found: Option<MenuAction> = s.open_menu.as_ref().unwrap().active_items().iter().find_map(|i| match i {
                PopupMenuItem::Action { label, disabled: false, action, .. } if label == entry => Some(action.clone()),
                _ => None,
            });
            found.unwrap_or_else(|| panic!("no entry {entry}"))
        });
        self.state.update(self.cx, |s, cx| s.run_menu_action(action, cx));
        self.cx.run_until_parked();
    }

    /// The attachment that Enter opens for the article.
    fn opened_with_enter(&mut self) -> Option<String> {
        self.state.update(self.cx, |s, cx| {
            s.active_tab = ActiveTab::Library;
            cx.notify();
        });
        self.focus_article();
        assert_eq!(self.selected_child(), None, "the article is selected");
        self.keys("enter");
        self.read(|s| match &s.active_tab {
            ActiveTab::Reader(key) => Some(key.clone()),
            _ => None,
        })
    }
}

#[gpui::test]
fn a_deleted_pdf_no_longer_opens_is_found_in_the_trash_and_can_be_restored(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    assert_eq!(r.opened_with_enter().as_deref(), Some("ATTPDF01"));
    r.state.update(r.cx, |s, _| s.active_tab = ActiveTab::Library);
    r.focus_article();

    r.select_child("ATTPDF01");
    r.keys("delete");
    r.wait("the PDF is gone", |s| s.item_children["ARTICLE1"].iter().all(|c| c.key != "ATTPDF01"));
    assert_eq!(r.read(|s| s.items.len()), 2, "both articles stay");
    r.keys("left");
    assert_ne!(r.opened_with_enter().as_deref(), Some("ATTPDF01"));
    r.state.update(r.cx, |s, _| s.active_tab = ActiveTab::Library);

    // The search field in the Trash finds it.
    r.show(LibraryView::Trash, 1);
    let list = r.list.clone();
    r.cx.update(|window, cx| list.update(cx, |l, cx| l.focus_search(window, cx)));
    for (text, rows) in [("xyz", 0), ("Publ", 1)] {
        r.cx.simulate_input(text);
        // The search starts a moment after the last letter.
        r.cx.executor().advance_clock(Duration::from_secs(2));
        r.wait(text, |s| s.filter_query == text && s.items.len() == rows);
        r.state.update(r.cx, |s, cx| s.set_filter_query(String::new(), cx));
        r.wait("the Trash without a search", |s| s.items.len() == 1);
    }

    r.menu("ATTPDF01", "Restore from Trash");
    r.wait("an empty Trash", |s| s.items.is_empty());
    r.show(LibraryView::MyLibrary, 2);
    assert_eq!(r.opened_with_enter().as_deref(), Some("ATTPDF01"));
}

#[gpui::test]
fn delete_after_select_all_asks_about_all_the_items(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.select_child("ATTTXT01");
    r.keys("secondary-a");
    assert_eq!(r.read(|s| s.selected_keys.len()), 2);
    r.keys("delete");
    assert!(r.read(|s| s.open_dialog.is_some()), "Zinc asks first");
    assert_eq!(r.children().len(), 4, "nothing is removed yet");
}

#[gpui::test]
fn after_a_deleted_note_the_next_one_opens(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.select_child("NOTE0001");
    r.keys("delete");
    assert_eq!(r.children(), ["ATTPDF01", "ATTTXT01", "NOTE0002"]);
    assert_eq!(r.selected_child().as_deref(), Some("NOTE0002"));
    assert_eq!(r.read(|s| s.editing_note_key.clone()).as_deref(), Some("NOTE0002"));
}
