//! `zinc://` links that other programs open, and the menu entry that copies one.
use gpui::TestAppContext;
use zn_db::db::libraries::{GroupInfo, upsert_group_library};
use zn_ui_reader::ReaderView;
use zn_ui_state::{ActiveTab, AppState, LibraryView, MenuAction, ViewMode};

use crate::child_menu::{Rig, rig};
use crate::reader_zoom_and_thumbs_ui::make_multi_page_pdf;

const PAPER: &str = "PARENT01";
const PDF: &str = "ATTPDF01";

fn open(r: &mut Rig, link: &str) {
    r.state.update(r.cx, |s, cx| s.open_zinc_link(link, cx));
    r.cx.run_until_parked();
}

fn read<T>(r: &Rig, f: impl FnOnce(&AppState) -> T) -> T {
    r.state.read_with(&*r.cx, |s, _| f(s))
}

/// Nothing selected, in a view that does not list the paper.
fn look_elsewhere(r: &mut Rig) {
    r.state.update(r.cx, |s, cx| {
        s.set_view(LibraryView::Trash, cx);
        s.selected_keys.clear();
        s.primary_selected = None;
    });
    r.cx.run_until_parked();
}

fn last_toast(r: &Rig) -> Option<String> {
    read(r, |s| s.toasts.last().map(|t| t.title.to_string()))
}

#[gpui::test]
fn a_link_selects_the_paper_and_brings_the_window_to_the_front(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/library/items/PARENT01");
    assert_eq!(read(&r, |s| s.selected_keys.clone()), [PAPER]);
    assert!(read(&r, |s| s.reader_tabs.is_empty()));
    assert!(r.state.update(r.cx, |s, _| s.take_pending_reveal_activate()));
}

#[gpui::test]
fn a_link_to_a_file_selects_its_paper_and_shows_the_file(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |s, _| s.right_open = true);
    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/library/items/ATTGONE1");
    assert_eq!(read(&r, |s| s.selected_keys.clone()), [PAPER]);
    assert_eq!(read(&r, |s| s.pending_attachment_jump.clone()).as_deref(), Some("ATTGONE1"));
    assert!(read(&r, |s| s.reader_tabs.is_empty()));
}

#[gpui::test]
fn a_link_opens_a_pdf_at_its_page(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    look_elsewhere(&mut r);
    open(&mut r, "zinc://open-pdf/library/items/ATTPDF01?page=3");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));
    assert_eq!(read(&r, |s| s.pending_reader_jump.clone()), Some((PDF.into(), 2, None)));
}

#[gpui::test]
fn the_reader_goes_to_the_page_of_the_link(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    std::fs::write(&r.pdf, make_multi_page_pdf(5)).expect("a PDF with 5 pages");
    r.cx.executor().allow_parking();
    open(&mut r, "zinc://open-pdf/library/items/ATTPDF01?page=3");
    let (state, path) = (r.state.clone(), r.pdf.clone());
    let (reader, window) = r.cx.add_window_view(move |_, cx| {
        ReaderView::new(PDF.into(), "The PDF".into(), Some(path), state, cx)
    });
    // The first link opened the file. The others find it open; the last one names the paper and a
    // page after the end.
    for (link, page) in [
        (None, 3),
        (Some("zinc://open-pdf/library/items/ATTPDF01?page=5"), 5),
        (Some("zinc://open-pdf/library/items/ATTPDF01"), 5),
        (Some("zinc://open-pdf/library/items/PARENT01?page=2"), 2),
        (Some("zinc://open-pdf/library/items/PARENT01?page=99"), 5),
    ] {
        if let Some(link) = link {
            r.state.update(window, |s, cx| s.open_zinc_link(link, cx));
        }
        for _ in 0..50 {
            window.run_until_parked();
            if window.read(|cx| reader.read(cx).is_ready_for_test()) {
                break;
            }
            window.executor().advance_clock(std::time::Duration::from_millis(100));
        }
        assert_eq!(window.read(|cx| reader.read(cx).current_page_for_test()) + 1, page, "{link:?}");
    }
}

#[gpui::test]
fn the_page_of_a_link_is_dropped_for_a_file_without_pages(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    let book = r._fixture.dir.join("book.epub");
    std::fs::write(&book, b"PK").expect("write the book");
    let sql = format!(
        "UPDATE attachments SET content_type = 'application/epub+zip', path = '{}' WHERE item_key = 'ATTGONE1'",
        book.display()
    );
    let db = r._fixture.open_db().expect("db");
    zn_base::traits::SqlBackend::execute(&db, &sql, &[]).expect("make it a book");
    drop(db);
    open(&mut r, "zinc://open-pdf/library/items/ATTGONE1?page=3");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader("ATTGONE1".into()));
    assert_eq!(read(&r, |s| s.pending_reader_jump.clone()), None);
}

#[gpui::test]
fn a_link_to_a_paper_opens_its_main_file(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    open(&mut r, "zinc://open-pdf/library/items/PARENT01");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));
    assert_eq!(read(&r, |s| s.pending_reader_jump.clone()), None);
}

#[gpui::test]
fn a_link_that_leads_nowhere_says_so_and_changes_nothing(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    let before = read(&r, |s| (s.selected_keys.clone(), s.view.clone()));
    open(&mut r, "zinc://select/library/items/NOTHERE1");
    assert_eq!(last_toast(&r).as_deref(), Some("The item of this link is not in your library"));
    open(&mut r, "zinc://frobnicate");
    assert_eq!(last_toast(&r).as_deref(), Some("Zinc cannot open this link"));
    assert_eq!(read(&r, |s| (s.selected_keys.clone(), s.view.clone())), before);
}

#[gpui::test]
fn a_link_into_a_group_library_switches_to_it_and_back(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    let db = r._fixture.open_db().expect("db");
    let group = GroupInfo {
        group_id: 77,
        name: "The group".into(),
        editable: true,
        files_editable: true,
        version: 1,
    };
    let group = upsert_group_library(&db, &group).expect("a group").id;
    zn_base::traits::SqlBackend::execute(
        &db,
        &format!(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, deleted, library_id)
             VALUES('GROUPED1', 'book', 'A shared book', '{{}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, {group})"
        ),
        &[],
    )
    .expect("an item in the group");
    drop(db);

    let link = read(&r, |s| s.zinc_link("GROUPED1"));
    assert_eq!(link, "zinc://select/groups/77/items/GROUPED1");
    for (link, library, key) in [
        (link.as_str(), group, "GROUPED1"),
        ("zinc://select/library/items/PARENT01", 1, PAPER),
    ] {
        open(&mut r, link);
        for _ in 0..200 {
            if read(&r, |s| s.selected_keys == [key]) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            r.state.update(r.cx, |s, cx| {
                s.poll_services(cx);
            });
            r.cx.run_until_parked();
        }
        assert_eq!(read(&r, |s| (s.library_id, s.selected_keys.clone())), (library, vec![key.into()]));
    }
}

#[gpui::test]
fn a_link_with_a_citation_key_finds_the_paper(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |s, cx| s.bbt_pin_citekey(PAPER, Some("miller2025"), cx));
    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/items/@miller2025");
    assert_eq!(read(&r, |s| s.selected_keys.clone()), [PAPER]);

    open(&mut r, "zinc://open-pdf/library/items/@miller2025?page=2");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));

    // It belongs to My Library, not to a group.
    open(&mut r, "zinc://select/groups/77/items/@miller2025");
    assert_eq!(last_toast(&r).as_deref(), Some("The item of this link is not in your library"));
}

#[gpui::test]
fn copy_link_gives_one_link_per_line(cx: &mut TestAppContext) {
    let r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |s, cx| {
        s.run_menu_action(MenuAction::CopyLinks(vec![PAPER.into(), PDF.into()]), cx);
    });
    let copied = r.cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(
        copied.as_deref(),
        Some("zinc://select/library/items/PARENT01\nzinc://select/library/items/ATTPDF01")
    );
}
