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
    open(&mut r, "zinc://open-file/library/items/ATTPDF01?page=3");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));
    assert_eq!(read(&r, |s| s.pending_reader_jump.clone()), Some((PDF.into(), 2, None)));
}

#[gpui::test]
fn the_reader_goes_to_the_page_of_the_link(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    std::fs::write(&r.pdf, make_multi_page_pdf(5)).expect("a PDF with 5 pages");
    r.cx.executor().allow_parking();
    open(&mut r, "zinc://open-file/library/items/ATTPDF01?page=3");
    let (state, path) = (r.state.clone(), r.pdf.clone());
    let (reader, window) = r.cx.add_window_view(move |_, cx| {
        ReaderView::new(PDF.into(), "The PDF".into(), Some(path), state, cx)
    });
    // The first link opened the file. The others find it open; the last one names the paper and a
    // page after the end.
    for (link, page) in [
        (None, 3),
        (Some("zinc://open-file/library/items/ATTPDF01?page=5"), 5),
        (Some("zinc://open-file/library/items/ATTPDF01"), 5),
        (Some("zinc://open-file/library/items/PARENT01?page=2"), 2),
        (Some("zinc://open-file/library/items/PARENT01?page=4"), 4),
        (None, 1),
        (Some("zinc://open-file/library/items/PARENT01?page=4"), 4),
        (Some("zinc://open-file/library/items/PARENT01?page=99"), 5),
    ] {
        if let Some(link) = link {
            r.state.update(window, |s, cx| s.open_zinc_link(link, cx));
        } else if page == 1 {
            reader.update(window, |view, cx| view.go_to_page(0, cx));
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
    open(&mut r, "zinc://open-file/library/items/ATTGONE1?page=3&annotation=HIGHLT03");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader("ATTGONE1".into()));
    assert_eq!(read(&r, |s| s.pending_reader_jump.clone()), None);
    assert_eq!(read(&r, |s| s.extra.pending_reader_annotation.clone()), None);
}

#[gpui::test]
fn a_link_goes_to_a_highlight_and_the_card_copies_it(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    std::fs::write(&r.pdf, make_multi_page_pdf(5)).expect("a PDF with 5 pages");
    r.cx.executor().allow_parking();
    let highlight = |id: &str, page: usize| {
        serde_json::json!({
            "id": id,
            "type": "highlight",
            "color": "#ffd400",
            "text": "a sentence",
            "comment": "",
            "pageLabel": (page + 1).to_string(),
            "sortIndex": format!("{page:05}|000000|00100"),
            "position": { "pageIndex": page, "rects": [[20.0, 100.0, 120.0, 112.0]] },
            "tags": [],
            "dateCreated": "2026-03-01T09:00:00Z",
            "dateModified": "2026-03-01T09:30:00Z"
        })
    };
    r.state.update(r.cx, |s, _| {
        s.save_reader_annotations(PDF, &[highlight("HIGHLT03", 2), highlight("HIGHLT05", 4)], &[])
            .expect("save the highlights");
    });
    // A link from Zotero, with an old page: the highlight decides.
    open(&mut r, "zinc://open-pdf/library/items/ATTPDF01?page=1&annotation=HIGHLT03");
    let (state, path) = (r.state.clone(), r.pdf.clone());
    let (reader, window) = r.cx.add_window_view(move |_, cx| {
        ReaderView::new(PDF.into(), "The PDF".into(), Some(path), state, cx)
    });
    window.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(800.)));
    let wait = |window: &mut gpui::VisualTestContext| {
        for _ in 0..50 {
            window.run_until_parked();
            if window.read(|cx| reader.read(cx).is_ready_for_test()) {
                break;
            }
            window.executor().advance_clock(std::time::Duration::from_millis(100));
        }
        window.read(|cx| {
            let view = reader.read(cx);
            (view.current_page_for_test() + 1, view.annotation_card_for_test().map(|card| card.0))
        })
    };
    assert_eq!(wait(window), (3, Some("HIGHLT03".into())));
    let follow = |window: &mut gpui::VisualTestContext, link: &str| {
        r.state.update(window, |s, cx| s.open_zinc_link(link, cx));
    };
    follow(window, "zinc://open-file/library/items/PARENT01?annotation=HIGHLT05");
    assert_eq!(wait(window), (5, Some("HIGHLT05".into())));

    // The card is in its place after the page has scrolled.
    for _ in 0..3 {
        window.update(|window, _| window.refresh());
        window.run_until_parked();
    }
    let button = window.debug_bounds("ann-pop-copy-link").expect("Copy Link on the card");
    window.simulate_click(button.center(), gpui::Modifiers::default());
    let link = window.read_from_clipboard().and_then(|c| c.text()).expect("a copied link");
    assert_eq!(link, "zinc://open-file/library/items/ATTPDF01?annotation=HIGHLT05");

    // The same link again, from another page.
    reader.update(window, |view, cx| view.go_to_page(0, cx));
    assert_eq!(wait(window).0, 1);
    follow(window, &link);
    assert_eq!(wait(window), (5, Some("HIGHLT05".into())));

    // A highlight that is gone: the page of the link still counts.
    follow(window, "zinc://open-file/library/items/ATTPDF01?page=2&annotation=GONE0001");
    assert_eq!(wait(window).0, 2);
    let title = window.read(|cx| r.state.read(cx).toasts.last().map(|t| t.title.to_string()));
    assert_eq!(title.as_deref(), Some("The annotation of this link is not in the PDF"));
}

#[gpui::test]
fn a_link_to_a_paper_opens_its_main_file(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    open(&mut r, "zinc://open-file/library/items/PARENT01");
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

/// A group library with a paper and a note below it. Gives the number of the library.
fn add_group(r: &Rig) -> i64 {
    let db = r._fixture.open_db().expect("db");
    let group = GroupInfo {
        group_id: 77,
        name: "The group".into(),
        editable: true,
        files_editable: true,
        version: 1,
    };
    let group = upsert_group_library(&db, &group).expect("a group").id;
    for (key, item_type, parent) in [("GROUPED1", "book", "NULL"), ("GRPNOTE1", "note", "'GROUPED1'")] {
        zn_base::traits::SqlBackend::execute(
            &db,
            &format!(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id)
                 VALUES('{key}', '{item_type}', {parent}, 'A shared book', '{{}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, {group})"
            ),
            &[],
        )
        .expect("an item in the group");
    }
    group
}

/// Lets the list load until `done`.
fn wait_for(r: &mut Rig, done: impl Fn(&AppState) -> bool) {
    for _ in 0..200 {
        if read(r, &done) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        r.state.update(r.cx, |s, cx| {
            s.poll_services(cx);
        });
        r.cx.run_until_parked();
    }
}

#[gpui::test]
fn a_link_to_a_note_in_another_library_shows_the_note(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    add_group(&r);
    r.state.update(r.cx, |s, _| s.right_open = false);
    open(&mut r, "zinc://select/groups/77/items/GRPNOTE1");
    wait_for(&mut r, |s| s.selected_keys == ["GROUPED1"]);
    assert_eq!(read(&r, |s| s.selected_keys.clone()), ["GROUPED1"]);
    assert_eq!(read(&r, |s| s.editing_note_key.clone()).as_deref(), Some("GRPNOTE1"));
    assert!(read(&r, |s| s.right_open), "the item pane opens to show it");
}

#[gpui::test]
fn a_saved_search_of_a_group_opens_in_the_group(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    let group = add_group(&r);
    let search = add_saved_search(&r);
    r.state.update(r.cx, |s, cx| {
        s.reload_all_sync();
        s.switch_library(group, LibraryView::MyLibrary, cx);
        s.run_menu_action(MenuAction::CopyViewLink(LibraryView::SavedSearch(search.clone())), cx);
    });
    let link = r.cx.read_from_clipboard().and_then(|c| c.text()).expect("a copied link");
    assert_eq!(link, format!("zinc://select/groups/77/searches/{search}"));
    r.state.update(r.cx, |s, cx| {
        s.switch_library(1, LibraryView::MyLibrary, cx);
        s.searches_section_open = false;
    });
    open(&mut r, &link);
    assert!(read(&r, |s| s.searches_section_open), "the sidebar shows the search");
    assert_eq!(read(&r, |s| (s.library_id, s.view.clone())), (group, LibraryView::SavedSearch(search.clone())));
    open(&mut r, &format!("zinc://select/library/searches/{search}"));
    assert_eq!(read(&r, |s| (s.library_id, s.view.clone())), (1, LibraryView::SavedSearch(search)));
}

/// A search that finished earlier can leave a page behind that no reader took.
#[gpui::test]
fn a_link_without_a_page_forgets_the_place_of_an_earlier_action(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |s, _| s.pending_reader_jump = Some(("OTHER001".into(), 7, Some("old words".into()))));
    open(&mut r, "zinc://open-file/library/items/ATTPDF01");
    assert_eq!(read(&r, |s| s.reader_tabs.len()), 1);
    assert_eq!(read(&r, |s| s.pending_reader_jump.clone()), None);
}

/// Other programs give their highlights keys that are not like Zotero's.
#[gpui::test]
fn a_highlight_of_another_program_has_a_link(cx: &mut TestAppContext) {
    const HIGHLIGHT: &str = "3f2a9c1e-7b4d-4e0a-9c1f-0a1b2c3d4e5f";
    let mut r = rig(cx, ViewMode::Cards);
    let highlight = serde_json::json!({
        "id": HIGHLIGHT, "type": "highlight", "color": "#ffd400", "text": "a sentence", "comment": "mine",
        "pageLabel": "1", "sortIndex": "00000|000000|00100", "tags": [],
        "position": { "pageIndex": 0, "rects": [[20.0, 100.0, 120.0, 112.0]] },
        "dateCreated": "2026-03-01T09:00:00Z", "dateModified": "2026-03-01T09:30:00Z"
    });
    r.state.update(r.cx, |s, cx| {
        s.save_reader_annotations(PDF, &[highlight], &[]).expect("save the highlight");
        s.copy_annotation_link(PDF, HIGHLIGHT, cx);
    });
    let link = r.cx.read_from_clipboard().and_then(|c| c.text()).expect("a copied link");
    open(&mut r, &link);
    let wanted = read(&r, |s| s.extra.pending_reader_annotation.clone());
    assert_eq!(wanted, Some((PDF.into(), HIGHLIGHT.into())), "{link}");
}

#[gpui::test]
fn a_paper_is_selected_also_when_the_collection_of_its_link_is_gone(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/library/collections/GONE2345/items/PARENT01");
    assert_eq!(read(&r, |s| s.selected_keys.clone()), [PAPER]);
    assert_eq!(last_toast(&r), None);
}

#[gpui::test]
fn a_link_into_a_group_library_switches_to_it_and_back(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    let group = add_group(&r);
    r.state.update(r.cx, |s, _| s.groups_section_open = false);
    let link = read(&r, |s| s.zinc_link("GROUPED1"));
    assert_eq!(link, "zinc://select/groups/77/items/GROUPED1");
    for (link, library, key) in [
        (link.as_str(), group, "GROUPED1"),
        ("zinc://select/library/items/PARENT01", 1, PAPER),
    ] {
        open(&mut r, link);
        wait_for(&mut r, |s| s.selected_keys == [key]);
        assert_eq!(read(&r, |s| (s.library_id, s.selected_keys.clone())), (library, vec![key.into()]));
        assert!(read(&r, |s| s.groups_section_open), "the sidebar shows the group");
    }
}

#[gpui::test]
fn a_link_with_a_citation_key_finds_the_paper(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |s, cx| s.bbt_pin_citekey(PAPER, Some("miller2025"), cx));
    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/items/@miller2025");
    assert_eq!(read(&r, |s| s.selected_keys.clone()), [PAPER]);

    open(&mut r, "zinc://open-file/library/items/@miller2025?page=2");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));

    // It belongs to My Library, not to a group.
    open(&mut r, "zinc://select/groups/77/items/@miller2025");
    assert_eq!(last_toast(&r).as_deref(), Some("The item of this link is not in your library"));
}

#[gpui::test]
fn copy_link_gives_one_link_per_line(cx: &mut TestAppContext) {
    let r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |s, cx| {
        s.run_menu_action(MenuAction::CopyLinks(vec![PAPER.into(), "NOTE0001".into()]), cx);
    });
    let copied = r.cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(
        copied.as_deref(),
        Some("zinc://select/library/items/PARENT01\nzinc://select/library/items/NOTE0001")
    );
}

/// The links of a preprint must not lead to the published PDF.
#[gpui::test]
fn the_link_of_a_file_opens_this_file_and_not_the_main_one(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Table);
    let preprint = r._fixture.dir.join("preprint.pdf");
    std::fs::write(&preprint, make_multi_page_pdf(2)).expect("write the preprint");
    let sql = format!("UPDATE attachments SET path = '{}' WHERE item_key = 'ATTGONE1'", preprint.display());
    crate::child_menu::change_library(&r, &sql);

    let menu = r.menu_of("ATTGONE1");
    r.run(menu, "Copy Link");
    let link = r.cx.read_from_clipboard().and_then(|c| c.text()).expect("a copied link");
    assert_eq!(link, "zinc://open-file/library/items/ATTGONE1");
    look_elsewhere(&mut r);
    open(&mut r, &format!("{link}?page=2"));
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader("ATTGONE1".into()));

    // The paper itself opens its main file.
    open(&mut r, "zinc://open-file/library/items/PARENT01");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));
}

/// The paper is in "Below", which is in "Above". "Other" is empty.
fn add_collections(r: &Rig) {
    for sql in [
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES('ABOVE234', 'Above', NULL, 1)",
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES('BELOW234', 'Below', 'ABOVE234', 1)",
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES('OTHER234', 'Other', NULL, 1)",
        "INSERT INTO collection_items(collection_key, item_key) VALUES('BELOW234', 'PARENT01')",
    ] {
        crate::child_menu::change_library(r, sql);
    }
}

#[gpui::test]
fn a_link_shows_a_collection_or_a_paper_in_it(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    add_collections(&r);
    let below = LibraryView::Collection("BELOW234".into());
    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/library/collections/BELOW234");
    assert_eq!(read(&r, |s| s.view.clone()), below);
    assert!(read(&r, |s| s.expanded_collections.contains("ABOVE234")), "the sidebar shows it");
    assert_eq!(read(&r, |s| s.items.len()), 1);

    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/library/collections/BELOW234/items/PARENT01");
    assert_eq!(read(&r, |s| (s.view.clone(), s.selected_keys.clone())), (below.clone(), vec![PAPER.into()]));

    // A paper that is no longer in the collection is still found.
    open(&mut r, "zinc://select/library/collections/OTHER234/items/PARENT01");
    assert_eq!(
        read(&r, |s| (s.view.clone(), s.selected_keys.clone())),
        (LibraryView::MyLibrary, vec![PAPER.into()])
    );

    open(&mut r, "zinc://open-pdf/library/collections/BELOW234/items/PARENT01?page=2");
    assert_eq!(read(&r, |s| s.active_tab.clone()), ActiveTab::Reader(PDF.into()));

    look_elsewhere(&mut r);
    open(&mut r, "zinc://select/library/collections/GONE2345");
    assert_eq!(last_toast(&r).as_deref(), Some("The collection of this link is not in your library"));
    open(&mut r, "zinc://select/library/searches/GONE2345");
    assert_eq!(last_toast(&r).as_deref(), Some("The saved search of this link is not in your library"));
    assert_eq!(read(&r, |s| s.view.clone()), LibraryView::Trash);
}

#[gpui::test]
fn a_link_to_a_collection_of_a_group_switches_to_the_group(cx: &mut TestAppContext) {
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
    drop(db);
    for sql in [
        format!("INSERT INTO collections(key, name, parent_key, library_id) VALUES('GRPCOL23', 'Shared', NULL, {group})"),
        format!(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, deleted, library_id)
             VALUES('GROUPED1', 'book', 'A shared book', '{{}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, {group})"
        ),
        "INSERT INTO collection_items(collection_key, item_key) VALUES('GRPCOL23', 'GROUPED1')".to_owned(),
    ] {
        crate::child_menu::change_library(&r, &sql);
    }
    let shared = LibraryView::Collection("GRPCOL23".into());
    r.state.update(r.cx, |s, cx| s.run_menu_action(MenuAction::CopyViewLink(shared.clone()), cx));
    let link = r.cx.read_from_clipboard().and_then(|c| c.text()).expect("a copied link");
    assert_eq!(link, "zinc://select/groups/77/collections/GRPCOL23");
    open(&mut r, &format!("{link}/items/GROUPED1"));
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        r.state.update(r.cx, |s, cx| {
            s.poll_services(cx);
        });
        r.cx.run_until_parked();
    }
    assert_eq!(
        read(&r, |s| (s.library_id, s.view.clone(), s.selected_keys.clone())),
        (group, shared, vec!["GROUPED1".into()])
    );
    assert!(read(&r, |s| s.collections.iter().any(|c| c.key == "GRPCOL23")), "the sidebar has the group");
}

fn add_saved_search(r: &Rig) -> String {
    let db = r._fixture.open_db().expect("db");
    zn_search::searches::store::create_saved_search(
        &db,
        &serde_json::json!({
            "name": "Everything",
            "conditions": [{ "field": "title", "operator": "isNot", "value": "nothing" }]
        }),
        &zn_search::searches::store::SystemClock,
    )
    .expect("a saved search")
    .key
}

#[gpui::test]
fn the_sidebar_copies_the_link_of_a_saved_search(cx: &mut TestAppContext) {
    let r = rig(cx, ViewMode::Cards);
    let search = add_saved_search(&r);
    let state = r.state.clone();
    state.update(r.cx, |s, _| s.reload_all_sync());
    let (_, window) = r.cx.add_window_view(move |_, cx| zn_ui_chrome::SidebarView::new(state, cx));
    window.run_until_parked();
    let row = window.debug_bounds("saved-search-row-0").expect("the search in the sidebar").center();
    window.simulate_mouse_down(row, gpui::MouseButton::Right, gpui::Modifiers::default());
    let action = r.state.update(window, |s, _| {
        s.open_menu.take().expect("the menu").items.into_iter().find_map(|item| match item {
            zn_ui_state::PopupMenuItem::Action { label, action, .. } if label == "Copy Link" => Some(action),
            _ => None,
        })
    });
    r.state.update(window, |s, cx| s.run_menu_action(action.expect("Copy Link"), cx));
    let link = window.read_from_clipboard().and_then(|c| c.text()).expect("a copied link");
    assert_eq!(link, format!("zinc://select/library/searches/{search}"));
    r.state.update(window, |s, cx| s.open_zinc_link(&link, cx));
    window.run_until_parked();
    assert_eq!(r.state.read_with(window, |s, _| s.view.clone()), LibraryView::SavedSearch(search));
}
