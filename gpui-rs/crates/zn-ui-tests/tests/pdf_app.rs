//! "Open PDFs with" (Settings > Reader), and the entries of the right-click menus that go with it.
use std::path::Path;
use std::sync::{Arc, Mutex};

use gpui::TestAppContext;
use zn_ui_state::{ActiveTab, AppState, MenuAction, PdfOpenWith, PopupMenuItem, ViewMode};

use crate::child_menu::{Rig, change_library, rig};

const ITEM: &str = "PARENT01";
const PDF: &str = "ATTPDF01";

/// The app ("default" for the default app) and the file, each time something opens outside Zinc.
type Opened = Arc<Mutex<Vec<(String, String)>>>;

fn with(cx: &mut TestAppContext, with: PdfOpenWith) -> (Rig<'_>, Opened) {
    let r = rig(cx, ViewMode::Table);
    let opened = Opened::default();
    let (by_default, by_app) = (opened.clone(), opened.clone());
    r.state.update(r.cx, |s, _| {
        s.external_open_hook = Some(Arc::new(move |file: &Path| {
            by_default.lock().unwrap().push(("default".into(), file.to_string_lossy().into_owned()));
            Ok(())
        }));
        s.extra.app_open_hook = Some(Arc::new(move |app: &Path, file: &Path| {
            by_app.lock().unwrap().push((app.to_string_lossy().into_owned(), file.to_string_lossy().into_owned()));
            Ok(())
        }));
        s.pdf_app = Some("my-app".into());
        s.pdf_open_with = with;
    });
    (r, opened)
}

fn tabs(r: &Rig<'_>) -> Vec<String> {
    r.cx.read(|cx| r.state.read(cx).reader_tabs.iter().map(|t| t.id.clone()).collect())
}

/// The entries of `menu` that open something.
fn ways(menu: &[(String, bool, MenuAction)]) -> Vec<(&str, bool)> {
    menu.iter().filter(|e| e.0.starts_with("Open")).map(|e| (e.0.as_str(), e.1)).collect()
}

#[gpui::test]
fn a_pdf_opens_in_the_app_of_the_setting(cx: &mut TestAppContext) {
    for (setting, app) in
        [(PdfOpenWith::Zinc, None), (PdfOpenWith::System, Some("default")), (PdfOpenWith::App, Some("my-app"))]
    {
        let (mut r, opened) = with(cx, setting);
        // Enter on the paper, its menu, and the row of the PDF.
        r.cx.simulate_keystrokes("enter");
        r.cx.simulate_keystrokes("shift-f10");
        r.cx.run_until_parked();
        let menu = r.take_menu();
        r.run(menu, "Open PDF");
        let menu = r.menu_of(PDF);
        r.run(menu, "Open");
        match app {
            None => assert!(opened.lock().unwrap().is_empty() && tabs(&r) == [PDF]),
            Some(app) => {
                assert_eq!(*opened.lock().unwrap(), vec![(app.to_owned(), r.pdf.clone()); 3]);
                assert_eq!(tabs(&r), Vec::<String>::new());
            }
        }
    }
}

#[gpui::test]
fn the_menus_offer_the_other_ways(cx: &mut TestAppContext) {
    let zinc = ("Open in Zinc", true);
    let default = ("Open in Default App", true);
    for (setting, others) in
        [(PdfOpenWith::Zinc, vec![default]), (PdfOpenWith::System, vec![zinc]), (PdfOpenWith::App, vec![zinc, default])]
    {
        let (mut r, opened) = with(cx, setting);
        r.cx.simulate_keystrokes("shift-f10");
        r.cx.run_until_parked();
        let paper = r.take_menu();
        assert_eq!(ways(&paper), [vec![("Open PDF", true)], others.clone()].concat(), "{setting:?}");
        let row = r.menu_of(PDF);
        assert_eq!(ways(&row), [vec![("Open", true)], others].concat(), "{setting:?}");
        if setting != PdfOpenWith::Zinc {
            r.run(paper, "Open in Zinc");
            assert!(opened.lock().unwrap().is_empty());
            assert_eq!(tabs(&r), [PDF]);
        } else {
            r.run(paper, "Open in Default App");
            assert_eq!(*opened.lock().unwrap(), [("default".to_owned(), r.pdf.clone())]);
        }
    }
}

#[gpui::test]
fn a_place_in_a_pdf_and_other_files_open_in_zinc(cx: &mut TestAppContext) {
    let (r, opened) = with(cx, PdfOpenWith::App);
    r.state.update(r.cx, |s, cx| {
        s.pending_reader_jump = Some((ITEM.into(), 3, None));
        s.run_menu_action(MenuAction::OpenItemPrimary(ITEM.into()), cx);
    });
    assert_eq!(tabs(&r), [PDF]);

    let epub = r._fixture.dir.join("book.epub");
    std::fs::write(&epub, b"PK").expect("write the book");
    change_library(
        &r,
        &format!(
            "UPDATE attachments SET content_type = 'application/epub+zip', path = '{}' WHERE item_key = 'ATTGONE1'",
            epub.display()
        ),
    );
    r.state.update(r.cx, |s, cx| {
        s.pending_reader_jump = None;
        s.open_attachment("ATTGONE1", "A book", ITEM, cx);
    });
    assert_eq!(tabs(&r), [PDF, "ATTGONE1"]);
    assert!(opened.lock().unwrap().is_empty());
}

#[gpui::test]
fn a_pdf_that_the_app_cannot_open_opens_in_zinc(cx: &mut TestAppContext) {
    let (r, _) = with(cx, PdfOpenWith::App);
    r.state.update(r.cx, |s, cx| {
        s.extra.app_open_hook = None;
        s.pdf_app = Some(r._fixture.dir.join("Removed.exe").to_string_lossy().into_owned());
        s.open_attachment(PDF, "The PDF", ITEM, cx);
    });
    assert_eq!(tabs(&r), [PDF]);
    let why = r.cx.read(|cx| r.state.read(cx).toasts.last().and_then(|t| t.description.clone()));
    assert!(why.as_deref().is_some_and(|why| why.starts_with("Removed is not there any more")), "{why:?}");
}

/// A New Tab page stays when the PDF opens elsewhere.
#[gpui::test]
fn a_new_tab_is_not_replaced_by_another_app(cx: &mut TestAppContext) {
    let (r, opened) = with(cx, PdfOpenWith::System);
    r.state.update(r.cx, |s, cx| {
        s.new_tabs.push("new-1".into());
        s.active_tab = ActiveTab::NewTab("new-1".into());
        s.open_attachment_replacing_new_tab(PDF, "The PDF", ITEM, "new-1", cx);
        assert_eq!(s.new_tabs, ["new-1"]);
        assert_eq!(s.active_tab, ActiveTab::NewTab("new-1".into()));
    });
    assert_eq!(opened.lock().unwrap().len(), 1);
    assert_eq!(tabs(&r), Vec::<String>::new());
}

/// Zinc asks before another app gets a file of a group, and the answer keeps the app.
#[gpui::test]
fn a_pdf_of_a_group_opens_in_the_app_after_a_question(cx: &mut TestAppContext) {
    let (r, opened) = with(cx, PdfOpenWith::App);
    change_library(
        &r,
        "INSERT INTO libraries(id, type, group_id, name, editable, files_editable, removed)
         VALUES(2, 'group', 99, 'Lab group', 1, 1, 0)",
    );
    change_library(&r, "UPDATE items SET library_id = 2 WHERE key = 'ATTPDF01'");
    r.state.update(r.cx, |s, cx| {
        s.open_attachment(PDF, "The PDF", ITEM, cx);
        assert!(s.pending_group_attachment_confirm.is_some());
        assert!(opened.lock().unwrap().is_empty());
        assert!(s.confirm_pending_external_attachment(cx));
    });
    assert_eq!(*opened.lock().unwrap(), [("my-app".to_owned(), r.pdf.clone())]);
    assert_eq!(tabs(&r), Vec::<String>::new());
}

/// The paper's entry is grey when its file is not on this computer.
#[gpui::test]
fn a_missing_file_can_not_be_opened_elsewhere(cx: &mut TestAppContext) {
    let (r, _) = with(cx, PdfOpenWith::App);
    std::fs::remove_file(&r.pdf).expect("remove the file");
    let entries = r.cx.read(|cx| {
        let s: &AppState = r.state.read(cx);
        s.item_open_with_entries(s.items.iter().find(|i| i.key == ITEM).expect("the paper"))
    });
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| matches!(e, PopupMenuItem::Action { disabled: true, .. })));
}
