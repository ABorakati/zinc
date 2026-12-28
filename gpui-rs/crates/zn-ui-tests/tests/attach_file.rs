//! "Attach File…", "Link to File…" and the attachments that the list shows below an open item.
use std::fs;

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::{Map, json};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::backend::menus_extra::ExtraAction;
use zn_ui_state::{AppState, AttachForm, MenuAction, StoragePatch};

const ITEM: &str = "PARENT01";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// The item pane with an article that has no attachments. The article is open in the list.
fn rig(cx: &mut TestAppContext) -> Rig<'_> {
    let fixture = TempLibraryFixture::empty("attach-file").expect("fixture");
    let article = Map::from_iter([
        ("itemType".to_owned(), json!("journalArticle")),
        ("title".to_owned(), json!("An article")),
    ]);
    let options = CreateItemOptions { key: Some(ITEM.into()), now_iso: None };
    create_item(&fixture.open_db().expect("db"), &article, Some(1), options).expect("article");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.reload_items_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let pane_state = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ItemPaneView::new(pane_state, cx));
    cx.simulate_resize(size(px(600.), px(1200.)));
    state.update(cx, |s, cx| {
        s.select_item(ITEM.into(), 0, false, false, cx);
        s.toggle_item_children(ITEM, cx);
    });
    cx.run_until_parked();
    Rig { cx, state, fixture, _env: env }
}

impl Rig<'_> {
    fn attach(&mut self, form: AttachForm, target: &str) {
        self.state.update(self.cx, |s, cx| {
            s.run_menu_action(MenuAction::Extra(ExtraAction::ShowAttachForm(ITEM.into(), form)), cx);
        });
        self.cx.run_until_parked();
        self.cx.simulate_input(target);
        self.submit();
    }

    fn submit(&mut self) {
        let button = self.cx.debug_bounds("ip-att-form-submit").expect("the button of the form");
        self.cx.simulate_click(button.center(), Modifiers::default());
        self.cx.run_until_parked();
    }

    /// Link mode, title and file of each attachment, as the library has them.
    fn stored(&self) -> Vec<(String, String, Option<String>)> {
        let db = self.fixture.open_db().expect("db");
        let detail = get_item_detail(&db, ITEM).expect("detail").expect("the article");
        self.cx.read(|cx| {
            let s = self.state.read(cx);
            detail
                .children
                .iter()
                .map(|c| (c.link_mode.clone().unwrap(), c.title.clone(), s.resolve_attachment_path(&c.key)))
                .collect()
        })
    }

    /// The titles that the list shows below the article.
    fn listed(&self) -> Vec<String> {
        self.cx.read(|cx| self.state.read(cx).item_children[ITEM].iter().map(|c| c.title.clone()).collect())
    }
}

#[gpui::test]
fn attach_file_copies_the_file_and_shows_it_in_the_list(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let file = r.fixture.dir.join("paper.txt");
    fs::write(&file, "The text of the paper").expect("write the file");
    r.attach(AttachForm::StoredFile, file.to_str().unwrap());

    let stored = r.stored();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!((stored[0].0.as_str(), stored[0].1.as_str()), ("imported_file", "paper.txt"));
    let copy = stored[0].2.as_deref().expect("the file in the library");
    assert_ne!(std::path::Path::new(copy), file);
    assert_eq!(fs::read_to_string(copy).expect("read the copy"), "The text of the paper");
    assert!(file.is_file(), "the original stays");
    assert_eq!(r.listed(), ["paper.txt"]);
}

#[gpui::test]
fn link_to_file_keeps_the_file_where_it_is(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let file = r.fixture.dir.join("paper.txt");
    fs::write(&file, "The text of the paper").expect("write the file");
    let path = file.to_str().unwrap().to_owned();
    r.attach(AttachForm::LinkedFile, &path);
    assert_eq!(r.stored(), [("linked_file".to_owned(), "paper.txt".to_owned(), Some(path))]);
    assert_eq!(r.listed(), ["paper.txt"]);
}

#[gpui::test]
fn a_wrong_path_attaches_nothing_and_can_be_corrected(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let file = r.fixture.dir.join("paper.txt");
    r.attach(AttachForm::StoredFile, file.to_str().unwrap());
    assert!(r.stored().is_empty());
    r.cx.read(|cx| {
        assert!(r.state.read(cx).toasts.iter().any(|t| t.title == "There is no file at this path"));
    });
    // Also a path that is not complete: the program runs in the folder of its tests, which has this file.
    let whole = file.to_str().unwrap().to_owned();
    r.attach(AttachForm::WebLink, "");
    r.attach(AttachForm::StoredFile, "Cargo.toml");
    assert!(r.stored().is_empty());
    r.cx.read(|cx| {
        assert!(r.state.read(cx).toasts.iter().any(|t| t.title == "Could not attach file"));
    });
    assert!(r.cx.debug_bounds("ip-att-form-submit").is_some(), "the form is open");
    r.attach(AttachForm::WebLink, "");
    r.attach(AttachForm::StoredFile, &whole);
    // The form is still open with the path.
    fs::write(&file, "The text of the paper").expect("write the file");
    r.submit();
    assert_eq!(r.listed(), ["paper.txt"]);
}

#[gpui::test]
fn the_path_stays_when_changing_from_a_copy_to_a_link(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let file = r.fixture.dir.join("paper.txt");
    let path = file.to_str().unwrap().to_owned();
    r.attach(AttachForm::StoredFile, &path);
    assert!(r.stored().is_empty(), "there is no file yet");
    fs::write(&file, "The text of the paper").expect("write the file");
    r.attach(AttachForm::LinkedFile, "");
    assert_eq!(r.stored(), [("linked_file".to_owned(), "paper.txt".to_owned(), Some(path))]);
}

#[gpui::test]
fn the_demo_library_gets_a_link(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |s, _| s.is_demo = true);
    r.attach(AttachForm::StoredFile, "/made-up/paper.pdf");
    let stored = r.stored();
    assert_eq!((stored[0].0.as_str(), stored[0].1.as_str()), ("linked_file", "paper.pdf"));
}

#[gpui::test]
fn an_attachment_that_a_sync_adds_appears_below_the_open_article(cx: &mut TestAppContext) {
    let r = rig(cx);
    assert!(r.listed().is_empty());
    let link = Map::from_iter([
        ("itemType".to_owned(), json!("attachment")),
        ("parentItem".to_owned(), json!(ITEM)),
        ("linkMode".to_owned(), json!("linked_url")),
        ("title".to_owned(), json!("The web page")),
        ("url".to_owned(), json!("https://example.org/")),
    ]);
    create_item(&r.fixture.open_db().expect("db"), &link, Some(1), CreateItemOptions::default()).expect("link");
    r.state.update(r.cx, |s, cx| s.reload_all_async(cx));
    r.cx.run_until_parked();
    assert_eq!(r.listed(), ["The web page"]);

    // A closed item reads them again when it is opened.
    r.state.update(r.cx, |s, cx| {
        s.toggle_item_children(ITEM, cx);
        s.reload_items_sync();
        assert!(!s.item_children.contains_key(ITEM));
    });
}

/// The attachment title follows the new file name (a setting), but not one that the person typed.
#[gpui::test]
fn a_typed_title_stays_when_the_file_is_organized(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let papers = r.fixture.dir.join("papers");
    fs::create_dir_all(&papers).expect("folder");
    let patch = StoragePatch {
        dir: Some(Some(papers.to_str().unwrap().to_owned())),
        auto: Some(true),
        rename: Some(true),
        rename_title: Some(true),
        ..Default::default()
    };
    r.state.update(r.cx, |s, cx| s.save_attachment_storage(patch, cx));
    for (name, title) in [("typed.pdf", Some("My title")), ("plain.pdf", None)] {
        let file = r.fixture.dir.join(name);
        fs::write(&file, format!("%PDF-1.4\n% {name}\n%%EOF\n")).expect("write the file");
        r.state.update(r.cx, |s, cx| {
            assert!(s.attach_stored_file(ITEM.into(), file.to_str().unwrap().into(), title.map(str::to_owned), cx));
        });
        r.cx.run_until_parked();
    }
    let stored = r.stored();
    assert_eq!(stored.len(), 2, "{stored:?}");
    let moved = |path: &Option<String>| std::path::Path::new(path.as_deref().unwrap()).starts_with(&papers);
    assert!(stored.iter().all(|(_, _, path)| moved(path)), "{stored:?}");
    assert!(stored.iter().any(|(_, title, _)| title == "My title"), "{stored:?}");
    assert!(!stored.iter().any(|(_, title, _)| title == "plain.pdf"), "{stored:?}");
}

#[gpui::test]
fn switching_libraries_during_attach_skips_the_new_library(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let other = TempLibraryFixture::empty("attach-file-other").expect("other fixture");
    let file = r.fixture.dir.join("paper.txt");
    fs::write(&file, "The text of the paper").expect("write the file");
    let path = file.to_str().unwrap().to_owned();
    let other_db_path = other.db_path_str().unwrap().to_owned();

    r.state.update(r.cx, |s, cx| {
        assert!(s.attach_stored_file(ITEM.into(), path, Some("My title".into()), cx));
        s.db_path = other_db_path;
    });
    r.cx.run_until_parked();

    r.cx.read(|cx| {
        assert!(
            !r.state.read(cx).toasts.iter().any(|t| t.title == "Attached \"My title\""),
            "switching libraries must not report the old attach in the new library"
        );
    });
    let db = r.fixture.open_db().expect("db");
    let detail = get_item_detail(&db, ITEM).expect("detail").expect("the article");
    assert_eq!(detail.children.len(), 1, "the file was still stored in the original library");
}
