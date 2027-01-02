//! Headless end-to-end tests for the previews in the item pane's attachments section.
//!
//! The real `ItemPaneView` is mounted over a throwaway library. The seeded article has a PDF
//! attachment (its path points at the checked-in sample PDF); the tests add an image, a Word
//! file, a saved web page and a PDF whose file is gone, all inside the test's temp folder.
//! `data/library.sqlite` is never touched.

use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, TouchPhase, MouseButton, MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollEvent, TestAppContext,
    VisualTestContext, point, px, size,
};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::{ActiveDialog, AppState, ChildOrder, MenuAction, PopupMenuItem, PreparePreviews};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};

const PARENT: &str = seed_keys::ITEM_LANCET;

/// A 1x1 PNG.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

/// Add an attachment to the article. `path` is stored as the attachment's path.
fn seed_attachment(
    fixture: &TempLibraryFixture,
    key: &str,
    content_type: &str,
    filename: &str,
    path: &str,
) {
    let db = fixture.open_db().expect("open temp library");
    let now = "2026-01-01T00:00:00Z";
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(key),
            text(PARENT),
            text(filename),
            text(&format!(
                "{{\"key\":\"{key}\",\"itemType\":\"attachment\",\"linkMode\":\"linked_file\",\"title\":\"{filename}\",\"contentType\":\"{content_type}\",\"filename\":\"{filename}\",\"parentItem\":\"{PARENT}\"}}"
            )),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'linked_file', ?, ?, NULL)",
        &[text(key), text(content_type), text(path)],
    )
    .expect("insert attachment row");
}

/// Write a file in the test's temp folder and return its path.
fn write_file(fixture: &TempLibraryFixture, name: &str, bytes: &[u8]) -> String {
    let dir = fixture.dir.join("linked-files");
    fs::create_dir_all(&dir).expect("create folder");
    let file = dir.join(name);
    fs::write(&file, bytes).expect("write file");
    file.to_string_lossy().into_owned()
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext) -> Rig<'a> {
    rig_with(cx, None, false)
}

/// The item pane with the article selected; `collapsed` is a section that is closed from the start. `other_main`: the
/// main file, shown at the top of the pane, is another PDF than [`LONG`], so that only the card of [`LONG`] reads it.
fn rig_with<'a>(cx: &'a mut TestAppContext, collapsed: Option<&str>, other_main: bool) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded("attachment-previews").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));

    let image = write_file(&fixture, "figure.png", TINY_PNG);
    let word = write_file(&fixture, "notes.docx", b"PK not really a document");
    let page = write_file(&fixture, "saved.html", b"<html><body>hi</body></html>");
    let gone = fixture.dir.join("linked-files").join("vanished.pdf").to_string_lossy().into_owned();
    seed_attachment(&fixture, "ATTIMG01", "image/png", "figure.png", &image);
    seed_attachment(
        &fixture,
        "ATTDOC01",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "notes.docx",
        &word,
    );
    seed_attachment(&fixture, "ATTWEB01", "text/html", "saved.html", &page);
    seed_attachment(&fixture, "ATTGONE1", "application/pdf", "vanished.pdf", &gone);
    if other_main {
        write_file(&fixture, "vanished.pdf", &make_pdf(2));
    }
    let long = write_file(&fixture, "long.pdf", &make_pdf(6));
    seed_attachment(&fixture, LONG, "application/pdf", "long.pdf", &long);

    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.ask_before_trash = false;
    app_state.on_battery = || false;
    app_state.collapsed_itempane_sections.extend(collapsed.map(str::to_owned));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    // A narrow pane, narrower than the widest a fitted page gets.
    vcx.simulate_resize(size(px(520.), px(1200.)));
    let mut r = Rig { cx: vcx, view, state, _fixture: fixture, _env: env };
    r.select_article();
    r
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(520.), px(1200.)), move |_, _| v.into_element());
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    /// Lets time pass without drawing: the pane has to ask for its own redraws.
    fn settle_untouched(&mut self) {
        for _ in 0..8 {
            self.cx.executor().advance_clock(Duration::from_millis(50));
            self.cx.run_until_parked();
        }
    }

    fn select_article(&mut self) {
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == PARENT).unwrap_or(0);
            s.select_item(PARENT.to_owned(), idx, false, false, cx);
        });
        // Previews are made in the background: draw, let the work finish, draw again.
        for _ in 0..6 {
            self.settle();
        }
    }

    fn kind(&self, att_key: &str) -> Option<&'static str> {
        self.cx.read(|cx| self.view.read(cx).test_preview_kind(att_key))
    }

    fn settle_n(&mut self, n: usize) {
        for _ in 0..n {
            self.settle();
        }
    }

    /// `(page width, first page in the strip, last + 1, page count)` of the long PDF.
    fn strip(&self) -> (f32, usize, usize, usize) {
        self.cx
            .read(|cx| self.view.read(cx).test_pdf_preview_layout(LONG))
            .expect("the long PDF has a preview strip")
    }

    fn pane_width(&self) -> f32 {
        self.cx
            .read(|cx| self.view.read(cx).test_pdf_preview_pane_width())
            .expect("the preview area was measured")
    }

    fn cached(&self) -> Vec<usize> {
        self.cx.read(|cx| self.view.read(cx).test_pdf_preview_cached_pages(LONG))
    }

    fn bitmap_width(&self, page: usize) -> Option<i32> {
        self.cx.read(|cx| self.view.read(cx).test_pdf_preview_bitmap_width(LONG, page))
    }

    fn scroll_to(&mut self, y: f32) {
        self.cx.read(|cx| self.view.read(cx).test_scroll_pdf_preview(LONG, y));
        self.settle_n(6);
    }

    /// Scroll the pane down to the long PDF.
    fn show_long_pdf(&mut self) {
        let strip = self.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip");
        let body = self.cx.debug_bounds("ip-scroll-body").expect("the pane");
        let down = f32::from(strip.top() - body.top());
        self.cx.read(|cx| self.view.read(cx).test_scroll_body(down));
        self.settle_n(8);
    }

    fn scrolled(&self) -> f32 {
        self.cx.read(|cx| self.view.read(cx).test_pdf_preview_scroll(LONG))
    }

    fn double_click(&mut self, position: gpui::Point<gpui::Pixels>) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        for click_count in 1..=2 {
            self.cx.simulate_event(MouseDownEvent { position, modifiers, button, click_count, first_mouse: false });
            self.cx.simulate_event(MouseUpEvent { position, modifiers, button, click_count });
        }
        self.settle();
    }

    /// Scrolls the pane to an element, and returns its middle.
    fn show(&mut self, id: &'static str) -> gpui::Point<gpui::Pixels> {
        let body = self.cx.debug_bounds("ip-scroll-body").expect("the pane");
        let top = self.cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}")).top();
        let y = self.cx.read(|cx| self.view.read(cx).test_body_scroll_y());
        self.cx.read(|cx| self.view.read(cx).test_scroll_body(y + f32::from(top - body.center().y)));
        self.settle_n(3);
        self.cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}")).center()
    }

    fn lock_scrolling(&mut self, on: bool) {
        self.view.update(self.cx, |v, cx| v.test_set_lock_preview_scrolling(on, cx));
        self.settle_n(8);
    }
}

const LONG: &str = "ATTLONG1";

/// A PDF of `pages` blank US Letter pages.
fn make_pdf(pages: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    let mut add = |out: &mut Vec<u8>, body: String| {
        offsets.push(out.len());
        out.extend_from_slice(body.as_bytes());
    };
    add(&mut out, "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_owned());
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
    add(
        &mut out,
        format!("2 0 obj\n<< /Type /Pages /Kids [{}] /Count {pages} >>\nendobj\n", kids.join(" ")),
    );
    for i in 0..pages {
        add(
            &mut out,
            format!(
                "{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
                3 + i
            ),
        );
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
    for o in &offsets {
        tail.push_str(&format!("{o:010} 00000 n \n"));
    }
    tail.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        offsets.len() + 1
    ));
    out.extend_from_slice(tail.as_bytes());
    out
}

#[gpui::test]
fn a_pdf_attachment_shows_its_first_page(cx: &mut TestAppContext) {
    if find_repo_demo_pdf().is_none() {
        eprintln!("skipped: the sample PDF is not in this checkout");
        return;
    }
    let r = rig(cx);
    assert_eq!(r.kind(seed_keys::ATT_LANCET_PDF), Some("pdf"));
}

#[gpui::test]
fn an_image_attachment_shows_the_picture(cx: &mut TestAppContext) {
    let r = rig(cx);
    assert_eq!(r.kind("ATTIMG01"), Some("image"));
}

#[gpui::test]
fn other_files_show_a_file_card(cx: &mut TestAppContext) {
    let r = rig(cx);
    assert_eq!(r.kind("ATTDOC01"), Some("card"), "a Word file");
    assert_eq!(r.kind("ATTWEB01"), Some("card"), "a saved web page");
}

#[gpui::test]
fn a_file_that_is_gone_says_file_not_found(cx: &mut TestAppContext) {
    let r = rig(cx);
    assert_eq!(r.kind("ATTGONE1"), Some("missing"));
}

#[gpui::test]
fn a_file_that_comes_back_is_previewed_the_next_time_the_item_is_shown(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    assert_eq!(r.kind("ATTGONE1"), Some("missing"));
    // Put a file where the missing one should be, show another item, then this one again.
    let gone = r._fixture.dir.join("linked-files").join("vanished.pdf");
    fs::write(&gone, b"%PDF-1.4 not a real document").expect("write file");
    let state = r.cx.read(|cx| r.view.read(cx).test_state());
    state.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == seed_keys::ITEM_NEJM).unwrap_or(0);
        s.select_item(seed_keys::ITEM_NEJM.to_owned(), idx, false, false, cx);
    });
    r.settle();
    r.select_article();
    assert_ne!(r.kind("ATTGONE1"), Some("missing"), "the file is there now");
}

/// Select another item, then the article again.
fn leave_and_come_back(r: &mut Rig) {
    r.state.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == seed_keys::ITEM_NEJM).unwrap_or(0);
        s.select_item(seed_keys::ITEM_NEJM.to_owned(), idx, false, false, cx);
    });
    r.settle();
    r.select_article();
    r.settle_n(4);
}

#[gpui::test]
fn a_file_deleted_after_its_preview_was_made_is_missing_the_next_time(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    assert_eq!(r.kind(LONG), Some("pdf"));
    assert!(!r.cached().is_empty());
    leave_and_come_back(&mut r);
    assert_eq!(r.kind(LONG), Some("pdf"), "the file did not change");

    let folder = r._fixture.dir.join("linked-files");
    fs::remove_file(folder.join("long.pdf")).expect("delete the PDF");
    fs::remove_file(folder.join("figure.png")).expect("delete the picture");
    leave_and_come_back(&mut r);
    assert_eq!(r.kind(LONG), Some("missing"));
    assert_eq!(r.kind("ATTIMG01"), Some("missing"));
    assert!(r.cached().is_empty(), "{:?}", r.cached());
}

#[gpui::test]
fn a_replaced_file_gets_a_new_preview_the_next_time(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    assert_eq!(r.strip().3, 6);
    fs::write(r._fixture.dir.join("linked-files").join("long.pdf"), make_pdf(3)).expect("replace the PDF");
    leave_and_come_back(&mut r);
    r.show_long_pdf();
    assert_eq!(r.strip().3, 3);

    // Also a file of the same size: these pages are half as wide, so they are shown twice as high.
    let height = |r: &mut Rig| r.cx.debug_bounds("ip-att-preview-page-ATTLONG1-0").expect("the page").size.height;
    let before = height(&mut r);
    let narrow = String::from_utf8(make_pdf(3)).unwrap().replace("612 792", "306 792");
    fs::write(r._fixture.dir.join("linked-files").join("long.pdf"), narrow).expect("replace the PDF");
    leave_and_come_back(&mut r);
    r.show_long_pdf();
    let after = height(&mut r);
    assert!(after > before * 1.9, "{after}, before {before}");
}

#[gpui::test]
fn a_file_card_shows_the_new_size_after_the_library_was_reloaded(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let size = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_card_size("ATTDOC01"));
    assert_eq!(size(&r), Some(24));
    // An assistant creates an empty agent file, writes into it, then tells Zinc.
    write_file(&r._fixture, "notes.docx", b"longer than it was before");
    r.state.update(r.cx, |s, cx| s.reload_all_async(cx));
    r.settle_n(6);
    assert_eq!(size(&r), Some(25), "the paper stayed selected");
}

#[gpui::test]
fn a_replaced_picture_is_read_again(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let path = r._fixture.dir.join("linked-files").join("figure.png");
    let source = gpui::Resource::Path(path.clone().into());
    let width = |r: &mut Rig| {
        r.settle_n(3);
        let loaded = r.cx.update(|_, cx| cx.fetch_asset::<gpui::ImgResourceLoader>(&source));
        let picture = loaded.expect("loaded").expect("a picture");
        picture.size(0).width.0
    };
    assert_eq!(width(&mut r), 1);
    image::RgbaImage::new(3, 2).save(&path).expect("replace the picture");
    leave_and_come_back(&mut r);
    assert_eq!(width(&mut r), 3);
}

#[gpui::test]
fn a_file_without_a_preview_is_looked_for_too(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    for i in 0..8 {
        let name = format!("more{i}.pdf");
        let path = write_file(&r._fixture, &name, &make_pdf(1));
        seed_attachment(&r._fixture, &format!("ATTMORE{i}"), "application/pdf", &name, &path);
    }
    leave_and_come_back(&mut r);
    assert!(r.cx.debug_bounds("ip-att-reveal-ATTMORE7").is_some());
    fs::remove_file(r._fixture.dir.join("linked-files").join("more7.pdf")).expect("delete the PDF");
    leave_and_come_back(&mut r);
    assert!(r.cx.debug_bounds("ip-att-main-ATTMORE7").is_some());
    assert!(r.cx.debug_bounds("ip-att-reveal-ATTMORE7").is_none(), "it is missing");
    assert!(r.cx.debug_bounds("ip-att-reveal-ATTMORE6").is_some());
}

#[gpui::test]
fn a_saved_web_page_without_its_file_opens_at_the_address_of_its_item(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    fs::remove_file(r._fixture.dir.join("linked-files").join("saved.html")).expect("delete the page");
    let open_is_on = |r: &mut Rig| {
        leave_and_come_back(r);
        let more = r.show("ip-att-more-ATTWEB01");
        r.cx.simulate_click(more, Modifiers::default());
        let menu = r.state.update(r.cx, |s, _| s.open_menu.take()).expect("the menu");
        matches!(&menu.items[0], PopupMenuItem::Action { label, disabled: false, .. } if label == "Open")
    };
    let set = |r: &Rig, sql: &str| {
        r._fixture.open_db().expect("db").execute(sql, &[text(PARENT)]).expect("update");
    };
    set(&r, "UPDATE items SET data = json_remove(data, '$.url') WHERE key = ?");
    assert!(!open_is_on(&mut r), "no address");
    set(&r, "UPDATE items SET data = json_set(data, '$.url', 'https://example.org/article') WHERE key = ?");
    assert!(open_is_on(&mut r), "the address of the item");
    // Without a type, the name of the file tells that it is a web page.
    set(&r, "UPDATE attachments SET content_type = NULL WHERE item_key = 'ATTWEB01' AND ? != ''");
    assert!(open_is_on(&mut r), "a page without a type");
}

#[gpui::test]
fn a_held_attachment_that_is_removed_is_let_go(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let held = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_held_attachment());
    jump_to(&mut r, "ATTWEB01");
    assert_eq!(held(&r).as_deref(), Some("ATTWEB01"));
    r.state.update(r.cx, |s, cx| s.run_menu_action(MenuAction::MoveItemsToTrash(vec!["ATTWEB01".into()]), cx));
    r.settle_n(4);
    assert!(r.cx.debug_bounds("ip-att-main-ATTWEB01").is_none(), "it is in the trash");
    assert_eq!(held(&r), None);
}

/// What a click on an attachment below the item in the list asks the pane for.
fn jump_to(r: &mut Rig, key: &str) {
    r.state.update(r.cx, |s, cx| {
        s.pending_section_jump = Some((PARENT.to_owned(), "attachments".into()));
        s.pending_attachment_jump = Some(key.to_owned());
        cx.notify();
    });
    r.settle_n(8);
}

#[gpui::test]
fn a_jump_to_an_attachment_brings_its_card_to_the_top(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let from_top = |r: &mut Rig, id: &'static str| {
        let body = r.cx.debug_bounds("ip-scroll-body").expect("the pane").top();
        f32::from(r.cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}")).top() - body)
    };
    // Also the last card, which needs empty space below it, and back up.
    for (key, id) in [
        ("ATTGONE1", "ip-att-main-ATTGONE1"),
        ("ATTWEB01", "ip-att-main-ATTWEB01"),
        ("ATTIMG01", "ip-att-main-ATTIMG01"),
    ] {
        jump_to(&mut r, key);
        let y = from_top(&mut r, id);
        assert!((0. ..30.).contains(&y), "{key} is {y} px below the top");
        assert_eq!(r.cx.read(|cx| r.state.read(cx).active_itempane_section.clone()), "attachments");
    }
    // The first one keeps the heading of the section in view.
    jump_to(&mut r, "ATTDOC01");
    let y = from_top(&mut r, "ip-sec-head-attachments");
    assert!(y.abs() < 2., "the heading is {y} px below the top");

    // Scrolling lets go of it.
    jump_to(&mut r, "ATTWEB01");
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(0.));
    r.settle_n(3);
    assert!(r.cx.read(|cx| r.view.read(cx).test_body_scroll_y()) < 1.);
}

#[gpui::test]
fn the_pages_of_a_pdf_are_drawn_once_it_is_scrolled_into_view(cx: &mut TestAppContext) {
    let mut r = rig_with(cx, None, true);
    assert_eq!(r.kind(LONG), Some("pdf"));
    r.settle_untouched();
    assert!(r.cached().is_empty(), "drawn while out of view: {:?}", r.cached());

    // Small turns of the mouse wheel until the strip is near enough to load (300 px below), then
    // nothing. The draw that notices this is too late to load the page: the pane has to ask for
    // another draw itself. A further turn would hide that it did not.
    let body = r.cx.debug_bounds("ip-scroll-body").expect("the pane");
    let mut turns = 0;
    while r.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip").top()
        >= body.bottom() + px(300.)
    {
        turns += 1;
        assert!(turns < 200, "the strip never came into view");
        r.cx.simulate_event(ScrollEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
            ..Default::default()
        });
    }
    r.settle_untouched();
    assert!(r.cached().contains(&0), "the first page is drawn: {:?}", r.cached());
}

#[gpui::test]
fn a_collapsed_attachments_section_loads_its_files_when_it_is_opened(cx: &mut TestAppContext) {
    let mut r = rig_with(cx, Some("attachments"), true);
    assert_eq!(r.kind(LONG), None, "loaded while collapsed");

    r.state.update(r.cx, |s, cx| {
        s.collapsed_itempane_sections.remove("attachments");
        cx.notify();
    });
    r.settle_untouched();
    assert_eq!(r.kind(LONG), Some("pdf"));
}

#[gpui::test]
fn a_long_pdf_is_scrolled_through_and_only_nearby_pages_are_drawn(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    assert_eq!(r.kind(LONG), Some("pdf"));
    let (_, first, last, pages) = r.strip();
    assert_eq!(pages, 6, "every page of the file is in the strip");
    assert_eq!(first, 0);
    assert!(last < pages, "the strip does not draw all {pages} pages at once (drew {first}..{last})");
    let cached = r.cached();
    assert!(cached.contains(&0), "the first page is drawn: {cached:?}");
    assert!(!cached.contains(&5), "the last page is not drawn before it is scrolled to: {cached:?}");

    // Scrolling to the bottom reaches the last page and draws it.
    r.scroll_to(100_000.0);
    assert!(r.scrolled() > 0.0, "the strip scrolled");
    let (_, _, last, _) = r.strip();
    assert_eq!(
        last,
        pages,
        "the last page is in the strip after scrolling down (scrolled {}px, strip {:?})",
        r.scrolled(),
        r.strip()
    );
    assert!(r.cached().contains(&5), "the last page was drawn: {:?}", r.cached());

    // And back to the top.
    r.scroll_to(0.0);
    assert_eq!(r.strip().1, 0);
}

/// The preview reads the pages by the path of the file, which a rename changes.
#[gpui::test]
fn the_pages_of_a_pdf_are_still_drawn_after_its_file_is_renamed(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    assert!(r.cached().contains(&0) && !r.cached().contains(&5));

    r.state.update(r.cx, |s, cx| {
        s.run_menu_action(MenuAction::RenameAttachmentFromMetadata(vec![LONG.to_owned()]), cx);
    });
    r.settle_n(8);
    let folder = r._fixture.dir.join("linked-files");
    assert!(!folder.join("long.pdf").exists(), "the file has its new name");
    assert!(folder.join("figure.png").exists(), "only that file is renamed");

    r.scroll_to(100_000.0);
    assert!(r.cached().contains(&5), "the last page is drawn: {:?}", r.cached());
}

#[gpui::test]
fn the_metadata_of_a_paper_names_only_its_main_file(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    let folder = r._fixture.dir.join("linked-files");
    let names = || {
        let files = fs::read_dir(&folder).expect("read the folder");
        files.map(|file| file.expect("a file").file_name().to_string_lossy().into_owned()).collect::<BTreeSet<_>>()
    };
    let before = names();
    assert!(before.len() > 3, "{before:?}");
    assert_eq!(r.cx.read(|cx| r.state.read(cx).main_file_of(PARENT)).as_deref(), Some(LONG));

    r.state.update(r.cx, |s, cx| s.run_menu_action(MenuAction::RenameAttachmentFromMetadata(vec![PARENT.to_owned()]), cx));
    r.settle_n(8);
    let after = names();
    assert_eq!(before.difference(&after).collect::<Vec<_>>(), ["long.pdf"]);
    assert_eq!(after.len(), before.len());
}

#[gpui::test]
fn the_pages_are_as_wide_as_the_pane(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    let pane = r.pane_width();
    let (fitted, ..) = r.strip();
    assert!(
        fitted <= pane && fitted >= pane - 20.0 - 8.0,
        "fitted page width {fitted} should fill the pane width {pane}"
    );

    // The strip is as high as one page.
    let strip = r.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip").size;
    let room = f32::from(strip.height) - fitted * 792.0 / 612.0;
    assert!((0.0..30.0).contains(&room), "{room} px more than the page");
}

#[gpui::test]
fn the_pages_are_stretched_while_the_pane_is_resized_and_then_drawn_again(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    // As many pixels as the page fills inside its border.
    let pixels = |r: &mut Rig| {
        let scale = r.cx.update(|window, _| window.scale_factor());
        ((r.strip().0 - 2.) * scale).round() as i32
    };
    let drawn = r.bitmap_width(0).expect("the first page is drawn");
    assert!((drawn - pixels(&mut r)).abs() <= 1, "{drawn} pixels");
    for width in [500., 430., 330., 600.] {
        r.cx.simulate_resize(size(px(width), px(1200.)));
        r.cx.run_until_parked();
        r.cx.executor().advance_clock(Duration::from_millis(60));
        r.cx.run_until_parked();
        assert_ne!(pixels(&mut r), drawn, "the page is shown at another width");
        assert_eq!(r.bitmap_width(0), Some(drawn), "at {width}");
    }
    r.settle_untouched();
    let sharp = r.bitmap_width(0).expect("the page is still there");
    assert!((sharp - pixels(&mut r)).abs() <= 1, "{sharp} pixels");
}

#[gpui::test]
fn the_pages_under_files_line_up_with_those_at_the_top(cx: &mut TestAppContext) {
    let mut r = rig_with(cx, None, true);
    r.view.update(r.cx, |v, cx| v.test_expand_preview(cx));
    r.settle_n(8);
    let top = r.cx.debug_bounds("ip-header-preview-page-0").expect("the page at the top");
    let files = r.cx.debug_bounds("ip-att-preview-page-ATTGONE1-0").expect("the page under Files");
    assert_eq!((top.left(), top.right()), (files.left(), files.right()));
}

#[gpui::test]
fn the_size_of_a_pdf_stays_beside_a_long_name(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    let bounds = |r: &mut Rig| {
        ["ip-att-size-ATTLONG1", "ip-att-preview-strip-ATTLONG1"].map(|id| r.cx.debug_bounds(id).expect(id))
    };
    let [size, strip] = bounds(&mut r);
    assert!(size.size.width > px(20.) && size.right() < strip.right(), "{size:?}, {strip:?}");
    assert!(strip.top() - size.bottom() < px(15.), "one line above the pages");

    let db = r._fixture.open_db().expect("open db");
    let title = "A long file name ".repeat(20);
    db.execute(
        "UPDATE items SET title = ?1, data = json_set(data, '$.title', ?1) WHERE key = ?2",
        &[text(&title), text(LONG)],
    )
    .expect("rename");
    drop(db);
    r.state.update(r.cx, |s, cx| {
        s.load_selected_detail_sync();
        cx.notify();
    });
    r.settle_n(3);
    assert_eq!(bounds(&mut r), [size, strip]);
}

#[gpui::test]
fn a_file_opens_with_a_double_click(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    let tabs = |r: &Rig| r.cx.read(|cx| r.state.read(cx).reader_tabs.len());
    let page = r.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip");
    let page = point(page.center().x, page.top() + px(40.));
    r.cx.simulate_click(page, Modifiers::default());
    assert_eq!(tabs(&r), 0);
    r.double_click(page);
    assert_eq!(tabs(&r), 1);

    // The line of a saved web page.
    let row = r.show("ip-att-main-ATTWEB01");
    r.cx.simulate_click(row, Modifiers::default());
    assert_eq!(tabs(&r), 1);
    r.double_click(row);
    assert_eq!(tabs(&r), 2);

    // The name of a PDF, above its pages.
    r.state.update(r.cx, |s, cx| {
        s.reader_tabs.clear();
        cx.notify();
    });
    let name = r.show("ip-att-main-ATTLONG1");
    r.cx.simulate_click(name, Modifiers::default());
    assert_eq!(tabs(&r), 0);
    r.double_click(name);
    assert_eq!(tabs(&r), 1);

    // A file that is gone: Zinc says so.
    let toasts = |r: &Rig| r.cx.read(|cx| r.state.read(cx).toasts.iter().map(|t| t.title.clone()).collect::<Vec<_>>());
    let gone = r.show("ip-att-main-ATTGONE1");
    r.double_click(gone);
    assert!(toasts(&r).iter().any(|t| t == "File not found"), "{:?}", toasts(&r));
}

#[gpui::test]
fn the_first_click_on_a_file_does_not_move_it(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let view = r.view.clone();
    r.cx.update(|_, cx| view.update(cx, |v, cx| v.test_expand_top_pane(cx)));
    r.settle_n(4);
    for id in ["ip-att-main-ATTWEB01", "ip-att-preview-strip-ATTLONG1"] {
        let at = r.show(id);
        let before = r.cx.debug_bounds(id);
        r.cx.simulate_click(at, Modifiers::default());
        r.settle_n(3);
        assert_eq!(r.cx.debug_bounds(id), before, "{id}");
    }
}

#[gpui::test]
fn each_attachment_has_one_card_with_its_own_menu(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    // Eight files more, so that some get no preview.
    for i in 0..8 {
        let name = format!("more{i}.pdf");
        let path = write_file(&r._fixture, &name, &make_pdf(1));
        seed_attachment(&r._fixture, &format!("ATTMORE{i}"), "application/pdf", &name, &path);
    }
    r.state.update(r.cx, |s, cx| {
        s.load_selected_detail_sync();
        cx.notify();
    });
    r.settle_n(8);
    let keys: Vec<String> = r.cx.read(|cx| {
        let detail = r.state.read(cx).selected_detail.clone().expect("the item");
        detail.children.iter().filter(|c| c.item_type == "attachment").map(|c| c.key.clone()).collect()
    });
    assert!(keys.len() >= 13, "{keys:?}");
    let mut last = px(-1e6);
    for key in &keys {
        let id = |name: &str| -> &'static str { format!("ip-att-{name}-{key}").leak() };
        let more = r.show(id("more"));
        let missing = key == "ATTGONE1";
        assert_eq!(r.cx.debug_bounds(id("reveal")).is_none(), missing, "{key}");
        // The cards are below each other.
        let y = more.y + px(r.cx.read(|cx| r.view.read(cx).test_body_scroll_y()));
        assert!(y > last, "{key}");
        last = y;

        r.cx.simulate_click(more, Modifiers::default());
        let menu = r.state.update(r.cx, |s, _| s.open_menu.take()).expect("the menu");
        let entries: Vec<(String, bool, String)> = menu
            .items
            .iter()
            .filter_map(|item| match item {
                PopupMenuItem::Action { label, disabled, action, .. } => Some((label.clone(), *disabled, format!("{action:?}"))),
                _ => None,
            })
            .collect();
        let labels: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
        // The files of this test are linked, the one of the fixture is stored.
        let linked = !key.starts_with("ATT0");
        let show = format!("Show in {}", zn_ui_theme::platform::file_manager_name());
        let mut expected = vec!["Open", "Open in Default App", &show, "Copy Link", "Edit Title…", "Rename File…", "Rename File from Metadata", "Move into Zinc", "Move to Trash"];
        if !linked {
            expected.remove(7);
        }
        assert_eq!(labels, expected, "{key}");
        // Without the file on this computer, only the entries that do not need it are on.
        let without_file = ["Copy Link", "Edit Title…"];
        let off: Vec<bool> = entries.iter().filter(|e| !without_file.contains(&e.0.as_str())).map(|e| e.1).collect();
        let (trash, rest) = off.split_last().expect("entries");
        for name in without_file {
            assert!(entries.iter().any(|e| e.0 == name && !e.1), "{key}: {entries:?}");
        }
        assert!(!trash && rest.iter().all(|off| *off == missing), "{key}: {entries:?}");
        assert!(entries.iter().all(|e| e.2.contains(key.as_str())), "{key}: {entries:?}");
        r.settle();
    }
    assert_eq!(r.cx.read(|cx| r.state.read(cx).reader_tabs.len()), 0, "the buttons do not open the file");

    // "Open" in the menu opens this file.
    let more = r.show("ip-att-more-ATTMORE7");
    r.cx.simulate_click(more, Modifiers::default());
    r.state.update(r.cx, |s, cx| {
        let PopupMenuItem::Action { action, .. } = s.open_menu.take().expect("the menu").items.remove(0) else {
            panic!("no entry")
        };
        s.run_menu_action(action, cx);
        assert_eq!(s.reader_tabs.len(), 1);
        assert!(s.reader_tabs[0].file_path.as_deref().unwrap().ends_with("more7.pdf"));
    });

    // "Rename File…" asks with the current name of this file.
    let more = r.show("ip-att-more-ATTMORE7");
    r.cx.simulate_click(more, Modifiers::default());
    r.state.update(r.cx, |s, cx| {
        let action = s.open_menu.take().expect("the menu").items.into_iter().find_map(|item| match item {
            PopupMenuItem::Action { label, action, .. } if label == "Rename File…" => Some(action),
            _ => None,
        });
        s.run_menu_action(action.expect("the entry"), cx);
        match &s.open_dialog {
            Some(ActiveDialog::RenameAttachmentFile { keys, current_name }) => {
                assert_eq!((keys.as_slice(), current_name.as_str()), (["ATTMORE7".to_owned()].as_slice(), "more7.pdf"));
            }
            other => panic!("{other:?}"),
        }
        s.open_dialog = None;
    });
    r.settle();

    // "Move to Trash" removes this attachment only.
    let more = r.show("ip-att-more-ATTMORE7");
    r.cx.simulate_click(more, Modifiers::default());
    r.state.update(r.cx, |s, cx| {
        let children = s.item_children.get(PARENT).map(Vec::len);
        let menu = s.open_menu.take().expect("the menu").items;
        let Some(PopupMenuItem::Action { label, action, .. }) = menu.into_iter().last() else { panic!("no entry") };
        assert_eq!(label, "Move to Trash");
        // Only the menu in the list makes the item pane go to the next attachment.
        assert!(matches!(action, MenuAction::MoveItemsToTrash(_)), "{action:?}");
        s.run_menu_action(action, cx);
        assert!(s.items.iter().any(|i| i.key == PARENT));
        if let Some(before) = children {
            assert_eq!(s.item_children[PARENT].len(), before - 1);
        }
    });
    r.settle();
    assert!(r.cx.debug_bounds("ip-att-more-ATTMORE7").is_none(), "its card is gone");
}

#[gpui::test]
fn the_card_menu_hides_file_actions_in_trash_and_disables_them_in_readonly_libraries(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx);
    let menu_entries = |r: &mut Rig| -> Vec<(String, bool)> {
        let more = r.show("ip-att-more-ATTIMG01");
        r.cx.simulate_click(more, Modifiers::default());
        r.state.update(r.cx, |s, _| {
            s.open_menu
                .take()
                .expect("the menu")
                .items
                .into_iter()
                .filter_map(|item| match item {
                    PopupMenuItem::Action { label, disabled, .. } => Some((label, disabled)),
                    _ => None,
                })
                .collect()
        })
    };

    // In the Trash, the file-modifying actions are hidden.
    r.state.update(r.cx, |s, cx| {
        s.view = zn_ui_state::LibraryView::Trash;
        cx.notify();
    });
    r.settle_n(2);
    let show = format!("Show in {}", zn_ui_theme::platform::file_manager_name());
    let trash_entries = menu_entries(&mut r);
    assert_eq!(
        trash_entries,
        vec![
            ("Open".to_owned(), false),
            ("Open in Default App".to_owned(), false),
            (show.clone(), false),
            ("Delete Permanently…".to_owned(), false),
        ]
    );

    // In a read-only group library, they remain visible but disabled.
    r.state.update(r.cx, |s, cx| {
        s.view = zn_ui_state::LibraryView::MyLibrary;
        s.libraries.push(zn_db::db::libraries::Library {
            id: 42,
            library_type: zn_db::db::libraries::LibraryType::Group,
            group_id: Some(9001),
            name: "Read-only Group".into(),
            editable: false,
            files_editable: false,
            removed: false,
        });
        s.library_id = 42;
        cx.notify();
    });
    r.settle_n(2);
    let readonly_entries = menu_entries(&mut r);
    assert_eq!(
        readonly_entries,
        vec![
            ("Open".to_owned(), false),
            ("Open in Default App".to_owned(), false),
            (show, false),
            ("Copy Link".to_owned(), false),
            ("Edit Title…".to_owned(), true),
            ("Rename File…".to_owned(), true),
            ("Rename File from Metadata".to_owned(), true),
            ("Move into Zinc".to_owned(), true),
            ("Move to Trash".to_owned(), true),
        ]
    );
}

#[gpui::test]
fn the_preview_under_the_pointer_has_a_button_to_lock_scrolling(cx: &mut TestAppContext) {
    const LOCK: &str = "ip-att-preview-lock-ATTLONG1";
    let mut r = rig(cx);
    r.show_long_pdf();
    let strip = r.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip");
    let above = point(strip.center().x, strip.top() - px(25.));
    r.cx.simulate_mouse_move(above, None, Modifiers::default());
    r.settle();
    assert!(r.cx.debug_bounds(LOCK).is_none());

    r.cx.simulate_mouse_move(point(strip.center().x, strip.top() + px(40.)), None, Modifiers::default());
    r.settle();
    let all = r.strip();
    let button = r.cx.debug_bounds(LOCK).expect("the button").center();
    r.cx.simulate_click(button, Modifiers::default());
    r.settle_n(3);
    assert_eq!(r.strip(), all, "the same page at the same size");
    let saved = |r: &Rig| {
        AppState::open(Some(r._fixture.db_path_str().unwrap().to_owned()), false).expect("open library").lock_preview_scrolling
    };
    assert!(saved(&r), "kept after a restart");
    let button = r.cx.debug_bounds(LOCK).expect("the button").center();
    r.cx.simulate_click(button, Modifiers::default());
    r.settle_n(3);
    assert_eq!(r.strip(), all);
    assert!(!saved(&r));
    assert_eq!(r.cx.read(|cx| r.state.read(cx).reader_tabs.len()), 0);

    r.cx.simulate_mouse_move(above, None, Modifiers::default());
    r.settle();
    assert!(r.cx.debug_bounds(LOCK).is_none());
}

#[gpui::test]
fn the_previews_under_files_have_their_own_choice_of_two_pages(cx: &mut TestAppContext) {
    const STRIP: &str = "ip-att-preview-strip-ATTLONG1";
    const TWO: &str = "ip-att-preview-two-pages-ATTLONG1";
    // The card above it has a PDF with two pages.
    let mut r = rig_with(cx, None, true);
    r.show_long_pdf();
    let strip = r.cx.debug_bounds(STRIP).expect("the strip");
    let page_h = f32::from(strip.size.height) - 20.0;
    r.scroll_to(2.0 * (page_h + 10.0));
    let above = r.cx.debug_bounds("ip-att-preview-strip-ATTGONE1").expect("the strip above").size.height;
    let press = |r: &mut Rig| {
        let strip = r.cx.debug_bounds(STRIP).expect("the strip");
        r.cx.simulate_mouse_move(point(strip.center().x, strip.top() + px(60.)), None, Modifiers::default());
        r.settle();
        let button = r.cx.debug_bounds(TWO).expect("the button").center();
        r.cx.simulate_click(button, Modifiers::default());
        r.settle_n(8);
    };

    press(&mut r);
    let two = r.cx.debug_bounds(STRIP).expect("the strip");
    assert!(two.size.height < strip.size.height * 0.55, "{two:?}, before {strip:?}");
    assert!(r.cx.debug_bounds("ip-att-preview-strip-ATTGONE1").expect("the strip above").size.height < above);
    assert!((f32::from(two.top() - strip.top())).abs() < 1.0, "the preview stays where it was: {two:?}, {strip:?}");
    let page = |r: &mut Rig, id: &'static str| r.cx.debug_bounds(id).expect(id);
    let (third, fourth) =
        (page(&mut r, "ip-att-preview-page-ATTLONG1-2"), page(&mut r, "ip-att-preview-page-ATTLONG1-3"));
    assert_eq!(third.top(), fourth.top());
    assert!(third.right() < fourth.left() && fourth.right() < two.right());
    assert!((f32::from(third.top() - two.top()) - 10.0).abs() < 1.0, "page 3 is still in view: {third:?}, {two:?}");
    assert!(r.cached().contains(&2) && r.cached().contains(&3), "both are drawn: {:?}", r.cached());

    // The arrow turns two pages.
    let next = r.cx.debug_bounds("ip-att-preview-ATTLONG1-next").expect("the arrow").center();
    r.cx.simulate_click(next, Modifiers::default());
    r.settle_n(3);
    let fifth = page(&mut r, "ip-att-preview-page-ATTLONG1-4");
    assert!((f32::from(fifth.top() - two.top()) - 10.0).abs() < 1.0, "{fifth:?}, {two:?}");

    // Kept after a restart, without a change to the preview at the top.
    let saved = AppState::open(Some(r._fixture.db_path_str().unwrap().to_owned()), false).expect("open library");
    assert!(saved.two_page_files_preview && !saved.two_page_preview);

    press(&mut r);
    let one = r.cx.debug_bounds(STRIP).expect("the strip");
    assert_eq!(one.size, strip.size);
    let fifth = page(&mut r, "ip-att-preview-page-ATTLONG1-4");
    assert!((f32::from(fifth.top() - one.top()) - 10.0).abs() < 1.0, "{fifth:?}, {one:?}");
}

/// Adds three papers with a PDF each to the library.
pub(crate) fn seed_papers(fixture: &TempLibraryFixture) {
    let db = fixture.open_db().expect("open temp library");
    for n in 1..=3 {
        let path = write_file(fixture, &format!("paper{n}.pdf"), &make_pdf(3));
        seed_attachment(fixture, &format!("PAPERPD{n}"), "application/pdf", &format!("paper{n}.pdf"), &path);
        let now = "2026-01-01T00:00:00Z";
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'journalArticle', NULL, ?, '', NULL, NULL, '{}', ?, ?, 0, ?)",
            &[text(&format!("PAPERIT{n}")), text(&format!("Paper {n}")), text(now), text(now), SqlValue::Integer(USER_LIBRARY)],
        )
        .expect("insert item");
        db.execute(
            "UPDATE items SET parent_key = ? WHERE key = ?",
            &[text(&format!("PAPERIT{n}")), text(&format!("PAPERPD{n}"))],
        )
        .expect("move the attachment");
    }
}

/// Adds the papers and returns their places in the item list.
fn add_papers(r: &mut Rig<'_>) -> [usize; 3] {
    seed_papers(&r._fixture);
    r.state.update(r.cx, |s, _| s.reload_items_sync());
    let place = |n: usize| {
        let key = format!("PAPERIT{n}");
        r.cx.read(|cx| r.state.read(cx).items.iter().position(|it| it.key == key)).expect("the paper is in the list")
    };
    [place(1), place(2), place(3)]
}

fn select_paper(r: &mut Rig<'_>, n: usize, place: usize) {
    r.state.update(r.cx, |s, cx| s.select_item(format!("PAPERIT{n}"), place, false, false, cx));
}

fn pages_of_paper(r: &Rig<'_>, n: usize) -> Vec<usize> {
    r.cx.read(|cx| r.view.read(cx).test_header_preview_pages(&format!("PAPERPD{n}")))
}

#[gpui::test]
fn the_previews_of_the_papers_around_the_selected_one_are_made_ahead(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let places = add_papers(&mut r);
    select_paper(&mut r, 1, places[0]);
    r.settle_n(3);
    let made = |r: &Rig<'_>| r.cx.read(|cx| r.view.read(cx).test_prepared_previews());
    assert!(!made(&r).contains(&"PAPERPD2".to_owned()), "the selected paper comes first");
    r.settle_n(8);
    let ahead = made(&r);
    assert!(ahead.contains(&"PAPERPD2".to_owned()) && ahead.contains(&"PAPERPD3".to_owned()), "{ahead:?}");
    assert!(!ahead.contains(&"PAPERPD1".to_owned()), "the selected paper is not drawn twice");
    assert!(pages_of_paper(&r, 2).is_empty(), "they take the memory of drawn pages only when they are shown");

    // The page is only unpacked: the file cannot be drawn any more, but looks the same. No time passes.
    let path = r._fixture.dir.join("linked-files").join("paper2.pdf");
    let modified = std::fs::metadata(&path).and_then(|meta| meta.modified()).expect("the file");
    let length = std::fs::read(&path).expect("the file").len();
    std::fs::write(&path, vec![b' '; length]).expect("spoil the file");
    std::fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(modified)).expect("the same time");
    select_paper(&mut r, 2, places[1]);
    r.redraw();
    assert!(pages_of_paper(&r, 2).is_empty(), "unpacking does not hold up the window");
    r.cx.run_until_parked();
    assert!(pages_of_paper(&r, 2).contains(&0));
    assert!(made(&r).contains(&"PAPERPD2".to_owned()), "the Files section keeps the prepared pages");

    // The file of the third paper is another one now.
    write_file(&r._fixture, "paper3.pdf", &make_pdf(5));
    r.settle_n(8);
    select_paper(&mut r, 3, places[2]);
    r.cx.run_until_parked();
    assert!(pages_of_paper(&r, 3).contains(&0));
    r.settle_n(8);
    let pages = r.cx.read(|cx| r.view.read(cx).test_header_preview_row_top(4, cx));
    assert!(pages.is_some_and(|top| top > 0.0), "the new file has five pages");
}

/// The pages of a paper that was left are kept once, not both drawn and prepared.
#[gpui::test]
fn the_drawn_pages_of_a_prepared_paper_are_freed_when_another_is_selected(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let places = add_papers(&mut r);
    select_paper(&mut r, 1, places[0]);
    r.settle_n(11);
    select_paper(&mut r, 2, places[1]);
    r.settle_n(11);
    assert!(pages_of_paper(&r, 2).contains(&0));
    assert!(pages_of_paper(&r, 1).contains(&0), "paper 1 was not prepared, so its pages stay for a return");
    let width = |r: &Rig<'_>, page| r.cx.read(|cx| r.view.read(cx).test_pdf_preview_bitmap_width("PAPERPD2", page));
    let at_the_top = width(&r, 0);
    select_paper(&mut r, 3, places[2]);
    r.redraw();
    // Those that were drawn for the preview under Files have another width, and stay.
    let left = pages_of_paper(&r, 2);
    assert!(left.iter().all(|page| width(&r, *page) != at_the_top), "{left:?}");
    assert!(!left.contains(&0));
    // Two steps right after each other count as quick, and quick steps wait.
    r.settle_n(11);
    assert!(!pages_of_paper(&r, 2).contains(&0));
    select_paper(&mut r, 2, places[1]);
    r.cx.run_until_parked();
    assert!(pages_of_paper(&r, 2).contains(&0), "the prepared page is unpacked again");
}

#[gpui::test]
fn on_battery_previews_are_made_ahead_only_if_the_reader_wants_it(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let places = add_papers(&mut r);
    r.state.update(r.cx, |s, _| s.on_battery = || true);
    let made = |r: &Rig<'_>| r.cx.read(|cx| r.view.read(cx).test_prepared_previews());
    select_paper(&mut r, 1, places[0]);
    r.settle_n(10);
    let before = made(&r);
    assert!(!before.contains(&"PAPERPD2".to_owned()) && !before.contains(&"PAPERPD3".to_owned()), "{before:?}");
    r.state.update(r.cx, |s, _| s.prepare_previews = PreparePreviews::Always);
    r.settle_n(10);
    assert!(made(&r).contains(&"PAPERPD2".to_owned()));
}

/// The battery is asked again for each selected paper.
#[gpui::test]
fn on_battery_the_previews_made_ahead_are_freed(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let places = add_papers(&mut r);
    let made = |r: &Rig<'_>| r.cx.read(|cx| r.view.read(cx).test_prepared_previews());
    select_paper(&mut r, 1, places[0]);
    r.settle_n(10);
    assert!(made(&r).contains(&"PAPERPD3".to_owned()));
    r.state.update(r.cx, |s, _| s.on_battery = || true);
    select_paper(&mut r, 2, places[1]);
    r.cx.run_until_parked();
    assert!(pages_of_paper(&r, 2).contains(&0), "what is there is still shown");
    r.settle_n(10);
    assert!(made(&r).is_empty(), "{:?}", made(&r));
    assert!(pages_of_paper(&r, 2).contains(&0));
}

#[gpui::test]
fn the_preview_waits_only_while_the_selection_moves_quickly(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let places = add_papers(&mut r);
    // Lets the work finish, but no time pass: no preview is made ahead.
    let work = |r: &mut Rig<'_>| {
        for _ in 0..4 {
            r.redraw();
            r.cx.run_until_parked();
        }
    };
    select_paper(&mut r, 1, places[0]);
    work(&mut r);
    assert!(pages_of_paper(&r, 1).contains(&0), "a single step");
    select_paper(&mut r, 2, places[1]);
    work(&mut r);
    assert!(pages_of_paper(&r, 2).is_empty(), "a second step right after it");
    r.settle_n(8);
    assert!(pages_of_paper(&r, 2).contains(&0));
}

/// The preview at the top is small, that under Files is large, and both show the same page.
#[gpui::test]
fn a_page_is_drawn_for_the_files_preview_only_while_that_is_in_view(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let places = add_papers(&mut r);
    select_paper(&mut r, 1, places[0]);
    r.settle_n(8);
    let top = r.cx.debug_bounds("ip-header-preview").expect("the preview at the top").center();
    r.cx.simulate_mouse_move(top, None, Modifiers::default());
    r.settle();
    let small = r.cx.debug_bounds("ip-header-preview-expand").expect("the button").center();
    r.cx.simulate_click(small, Modifiers::default());
    r.settle_n(8);
    let pixels = |r: &mut Rig<'_>, page: &'static str| {
        let scale = r.cx.update(|window, _| window.scale_factor());
        ((f32::from(r.cx.debug_bounds(page).expect(page).size.width) - 2.) * scale).round() as i32
    };
    let drawn = |r: &Rig<'_>, file: &str| {
        r.cx.read(|cx| r.view.read(cx).test_pdf_preview_bitmap_width(file, 0)).expect("the page is drawn")
    };

    r.show("ip-att-preview-strip-PAPERPD1");
    r.settle_n(8);
    let large = drawn(&r, "PAPERPD1");
    assert!((large - pixels(&mut r, "ip-att-preview-page-PAPERPD1-0")).abs() <= 1, "{large} pixels");

    // Meanwhile the page is also made ahead for the small preview.
    select_paper(&mut r, 2, places[1]);
    r.settle_n(12);
    select_paper(&mut r, 1, places[0]);
    for _ in 0..12 {
        while r.cx.executor().tick() {
            assert_eq!(drawn(&r, "PAPERPD1"), large, "the sharp page was replaced");
        }
        r.redraw();
        assert_eq!(drawn(&r, "PAPERPD1"), large, "the sharp page was replaced");
    }

    // The Files section is further down.
    r.cx.simulate_resize(size(px(520.), px(420.)));
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(0.));
    r.settle_untouched();
    select_paper(&mut r, 3, places[2]);
    r.settle_untouched();
    let small = pixels(&mut r, "ip-header-preview-page-0");
    assert!(small < large / 2);
    assert!((drawn(&r, "PAPERPD3") - small).abs() <= 1, "{} pixels", drawn(&r, "PAPERPD3"));
}

#[gpui::test]
fn the_pressed_preview_stays_under_the_pointer_while_the_pane_holds_the_section(cx: &mut TestAppContext) {
    const STRIP: &str = "ip-att-preview-strip-ATTLONG1";
    let mut r = rig_with(cx, None, true);
    // Two pages and a small preview at the top leave room for the second preview below the first.
    r.state.update(r.cx, |s, _| s.two_page_files_preview = true);
    let top = r.cx.debug_bounds("ip-header-preview").expect("the preview at the top").center();
    r.cx.simulate_mouse_move(top, None, Modifiers::default());
    r.settle();
    let small = r.cx.debug_bounds("ip-header-preview-expand").expect("the button").center();
    r.cx.simulate_click(small, Modifiers::default());
    r.settle_n(3);
    let tab = r.cx.debug_bounds("ip-tab-attachments").expect("the tab").center();
    r.cx.simulate_click(tab, Modifiers::default());
    r.settle_n(8);
    let before = r.cx.debug_bounds(STRIP).expect("the strip");
    r.cx.simulate_mouse_move(point(before.center().x, before.top() + px(20.)), None, Modifiers::default());
    r.settle();
    let button = r.cx.debug_bounds("ip-att-preview-two-pages-ATTLONG1").expect("the button").center();
    r.cx.simulate_click(button, Modifiers::default());
    r.settle_n(8);
    let after = r.cx.debug_bounds(STRIP).expect("the strip");
    assert!(after.size.height > before.size.height);
    assert!(f32::from(after.top() - before.top()).abs() < 1.0, "{after:?}, before {before:?}");
}

#[gpui::test]
fn each_scroll_movement_moves_the_pdf_or_the_pane_but_not_both(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    r.cx.update(|window, _| window.refresh());
    r.settle_untouched();
    let strip = r.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip");
    let on_pdf = point(strip.center().x, strip.top() + px(60.));
    // Beside the strip, in the pane.
    let beside = point(strip.left() - px(8.), on_pdf.y);
    let scroll = |r: &mut Rig, position, dy: f32, touch_phase| {
        let delta = ScrollDelta::Pixels(point(px(0.), px(dy)));
        r.cx.simulate_event(ScrollEvent { position, delta, touch_phase, ..Default::default() });
        // Not `settle`, which draws the pane a second time in the same window: it would scroll twice.
        r.cx.run_until_parked();
    };
    let at = |r: &Rig| (r.scrolled(), r.cx.read(|cx| r.view.read(cx).test_body_scroll_y()));
    let (_, pane) = at(&r);

    scroll(&mut r, on_pdf, -50., TouchPhase::Started);
    scroll(&mut r, on_pdf, -50., TouchPhase::Moved);
    assert_eq!(at(&r), (100., pane));

    // The end of the PDF stops this movement, and the next one scrolls the pane.
    for _ in 0..12 {
        scroll(&mut r, on_pdf, -600., TouchPhase::Moved);
    }
    let (end, still) = at(&r);
    assert!(end > 1000. && still == pane, "{end}, {still}");
    scroll(&mut r, on_pdf, -10., TouchPhase::Started);
    assert_eq!(at(&r), (end, pane + 10.));
    // It keeps scrolling the pane, also back.
    scroll(&mut r, on_pdf, 20., TouchPhase::Moved);
    assert_eq!(at(&r), (end, pane - 10.));

    // A mouse wheel has no phases: a pause ends the movement.
    r.settle_untouched();
    scroll(&mut r, on_pdf, 30., TouchPhase::Moved);
    assert_eq!(at(&r), (end - 30., pane - 10.));

    // A movement that starts beside the PDF does not scroll it when the PDF comes under the pointer.
    scroll(&mut r, beside, -5., TouchPhase::Started);
    scroll(&mut r, on_pdf, -5., TouchPhase::Moved);
    assert_eq!(at(&r), (end - 30., pane));

    // With scrolling locked, only the pane scrolls.
    r.lock_scrolling(true);
    r.cx.update(|window, _| window.refresh());
    r.settle_untouched();
    let pane = at(&r).1;
    let page = r.scrolled();
    scroll(&mut r, on_pdf, 5., TouchPhase::Started);
    assert_eq!(at(&r), (page, pane - 5.));
}

#[gpui::test]
fn the_arrows_turn_the_pages_of_the_preview(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.show_long_pdf();
    let strip = r.cx.debug_bounds("ip-att-preview-strip-ATTLONG1").expect("the strip");
    let page_h = f32::from(strip.size.height) - 10.;
    for locked in [false, true] {
        r.lock_scrolling(locked);
        r.scroll_to(0.0);
        r.cx.simulate_mouse_move(strip.center(), None, Modifiers::default());
        r.settle();
        // Six pages: at the first and the last page, one arrow does nothing.
        for (arrow, page) in [("prev", 0), ("next", 1), ("next", 2), ("prev", 1), ("next", 2), ("next", 3), ("next", 4), ("next", 5), ("next", 5)] {
            let selector = if arrow == "prev" { "ip-att-preview-ATTLONG1-prev" } else { "ip-att-preview-ATTLONG1-next" };
            let at = r.cx.debug_bounds(selector).expect("the arrow").center();
            r.cx.simulate_click(at, Modifiers::default());
            r.settle_n(2);
            let off = r.scrolled() - page as f32 * page_h;
            assert!(off.abs() < 1.0, "{arrow} to page {page}: {off} px off");
        }
    }
    assert_eq!(r.cx.read(|cx| r.state.read(cx).reader_tabs.len()), 0);

    // Locking keeps the page and puts it in place.
    r.lock_scrolling(false);
    r.scroll_to(2.0 * page_h + 60.0);
    r.lock_scrolling(true);
    assert!((r.scrolled() - 2.0 * page_h).abs() < 1.0, "{}", r.scrolled());
}

#[gpui::test]
fn the_main_file_keeps_its_place_and_has_a_label(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    // As the browser extension saves them: the web page before the PDF. A second PDF comes last.
    let db = r._fixture.open_db().expect("open db");
    db.execute("DELETE FROM items WHERE parent_key = ?1", &[text(PARENT)]).expect("no attachments");
    drop(db);
    for (i, (key, kind)) in [("PAGE", "text/html"), ("PDFONE", "application/pdf"), ("PDFTWO", "application/pdf")].iter().enumerate() {
        let path = write_file(&r._fixture, key, &make_pdf(1));
        seed_attachment(&r._fixture, key, kind, key, &path);
        let db = r._fixture.open_db().expect("open db");
        db.execute("UPDATE items SET date_added = ?1 WHERE key = ?2", &[text(&format!("2026-01-0{}", i + 1)), text(key)]).expect("date");
    }
    r.state.update(r.cx, |s, cx| {
        s.load_selected_detail_sync();
        s.item_children.clear();
        s.expanded_items.clear();
        s.toggle_item_children(PARENT, cx);
        let list: Vec<&str> = s.item_children[PARENT].iter().map(|c| c.key.as_str()).collect();
        assert_eq!(list, ["PAGE", "PDFONE", "PDFTWO"]);

        // Also after an attachment is edited, moved to the Trash and restored.
        let order = |s: &AppState| s.item_children[PARENT].iter().map(|c| c.key.clone()).collect::<Vec<_>>();
        s.patch_item_field("PAGE", "title", "A new name".into(), cx);
        assert_eq!(order(s), ["PAGE", "PDFONE", "PDFTWO"]);
        s.set_items_deleted(&["PDFONE".to_owned()], true, cx);
        assert_eq!(order(s), ["PAGE", "PDFTWO"]);
        s.set_items_deleted(&["PDFONE".to_owned()], false, cx);
        assert_eq!(order(s), ["PAGE", "PDFONE", "PDFTWO"]);
    });
    r.settle_n(8);
    let tops = ["ip-att-more-PAGE", "ip-att-more-PDFONE", "ip-att-more-PDFTWO"].map(|id| r.cx.debug_bounds(id).expect(id).top());
    assert!(tops[0] < tops[1] && tops[1] < tops[2], "{tops:?}");
    let label = r.cx.debug_bounds("main-file-label").expect("the label").top();
    assert!((label - tops[1]).abs() < px(12.), "{label:?} is on the card of the first PDF: {tops:?}");

    // By title, the other PDF comes first. The same file has the label, and opens.
    r.state.update(r.cx, |s, cx| {
        s.patch_item_field("PDFTWO", "title", "A first name".into(), cx);
        s.set_child_order(ChildOrder::ByTitle);
        cx.notify();
    });
    r.settle_n(8);
    let tops = ["ip-att-more-PDFTWO", "ip-att-more-PAGE", "ip-att-more-PDFONE"].map(|id| r.cx.debug_bounds(id).expect(id).top());
    assert!(tops[0] < tops[1] && tops[1] < tops[2], "{tops:?}");
    let label = r.cx.debug_bounds("main-file-label").expect("the label").top();
    assert!((label - tops[2]).abs() < px(12.), "{label:?} is on the card of the first PDF: {tops:?}");
    assert_eq!(r.cx.read(|cx| r.state.read(cx).main_file_of(PARENT)).as_deref(), Some("PDFONE"));
}

/// The oldest PDF of the article is gone, and a newer one is there: **Open PDF**, the preview at the top and the label
/// in the list belong to the one that can be shown.
#[gpui::test]
fn a_pdf_that_exists_goes_before_an_older_one_that_is_gone(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let db = r._fixture.open_db().expect("open db");
    db.execute("DELETE FROM items WHERE parent_key = ?1", &[text(PARENT)]).expect("no attachments");
    drop(db);
    let good = write_file(&r._fixture, "good.pdf", &make_pdf(2));
    let gone = r._fixture.dir.join("linked-files").join("gone.pdf").to_string_lossy().into_owned();
    seed_attachment(&r._fixture, "PDFGONE1", "application/pdf", "gone.pdf", &gone);
    seed_attachment(&r._fixture, "PDFGOOD1", "application/pdf", "good.pdf", &good);
    let db = r._fixture.open_db().expect("open db");
    db.execute("UPDATE items SET date_added = '2026-02-01T00:00:00Z' WHERE key = 'PDFGOOD1'", &[]).expect("date");

    for in_storage in [false, true] {
        if in_storage {
            // A file in the library's own folder, with no path recorded.
            let folder = std::path::Path::new(r._fixture.db_path_str().unwrap()).parent().unwrap().join("storage/PDFGOOD1");
            fs::create_dir_all(&folder).expect("storage folder");
            fs::rename(&good, folder.join("good.pdf")).expect("move the file");
            db.execute(
                "UPDATE attachments SET path = NULL, link_mode = 'imported_file' WHERE item_key = 'PDFGOOD1'",
                &[],
            )
            .expect("stored file");
        }
        r.state.update(r.cx, |s, cx| {
            s.reload_items_sync();
            s.load_selected_detail_sync();
            s.item_children.clear();
            s.expanded_items.clear();
            s.toggle_item_children(PARENT, cx);
            let main = zn_ui_state::attachment_kind::main_file_to_label(&s.item_children[PARENT]);
            assert_eq!(main, Some("PDFGOOD1"), "in the list, in_storage={in_storage}");
            assert_eq!(s.main_file_of(PARENT).as_deref(), Some("PDFGOOD1"), "to open, in_storage={in_storage}");
        });
        r.select_article();
        let shown = r.cx.read(|cx| r.view.read(cx).test_header_preview_row_top(0, cx));
        assert!(shown.is_some(), "the preview at the top, in_storage={in_storage}");
    }
    r.state.update(r.cx, |s, cx| {
        s.run_menu_action(MenuAction::OpenItemPrimary(PARENT.to_owned()), cx);
        assert_eq!(s.active_tab, zn_ui_state::ActiveTab::Reader("PDFGOOD1".to_owned()));
    });
}

/// The label and "Open PDF" agree when a plugin opens one of the files.
#[gpui::test]
fn the_main_file_can_be_one_that_a_plugin_opens(cx: &mut TestAppContext) {
    use zn_wasm_runtime::document_format::{self as formats, DocumentFormatManifestConfig, DocumentFormatRegistration};
    let r = rig(cx);
    let db = r._fixture.open_db().expect("open db");
    db.execute("DELETE FROM items WHERE parent_key = ?1", &[text(PARENT)]).expect("no attachments");
    drop(db);
    let page = write_file(&r._fixture, "page.html", b"<html></html>");
    let scan = write_file(&r._fixture, "scan.znmainfile", b"scan");
    seed_attachment(&r._fixture, "WEBPAGE1", "text/html", "page.html", &page);
    seed_attachment(&r._fixture, "PLUGIN01", "application/x-zinc-main-file", "scan.znmainfile", &scan);
    let manifest = serde_json::json!({
        "document_format": { "label": "Scan", "extensions": ["znmainfile"], "mime_types": ["application/x-zinc-main-file"] }
    });
    let config = DocumentFormatManifestConfig::parse_from_manifest(&manifest).expect("manifest").expect("a format");
    r.state.update(r.cx, |s, cx| {
        s.reload_items_sync();
        s.item_children.clear();
        s.expanded_items.clear();
        s.toggle_item_children(PARENT, cx);
        let mut all: Vec<_> = formats::registered().iter().map(|f| (**f).clone()).collect();
        all.push(DocumentFormatRegistration {
            plugin_id: "main-file@zinc.test".into(),
            plugin_name: "Scans".into(),
            config,
            wasm_path: "/nowhere/plugin.wasm".into(),
            cwasm_path: "/nowhere/plugin.format.cwasm".into(),
        });
        formats::publish(all);
        let label = zn_ui_state::attachment_kind::main_file_to_label(&s.item_children[PARENT]);
        assert_eq!((label, s.main_file_of(PARENT).as_deref()), (Some("PLUGIN01"), Some("PLUGIN01")));
        let others = formats::registered().iter().filter(|f| f.plugin_id != "main-file@zinc.test").map(|f| (**f).clone()).collect();
        formats::publish(others);
    });
}

#[gpui::test]
fn the_notes_of_a_paper_are_sorted_by_date_or_by_title(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let db = r._fixture.open_db().expect("open db");
    db.execute("DELETE FROM items WHERE parent_key = ?1", &[text(PARENT)]).expect("no attachments");
    for (key, title, date) in [("NOTEOLD1", "Second by title", "2026-01-01"), ("NOTENEW1", "First by title", "2026-01-02")] {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'note', ?, ?, '{}', ?, ?, 0, 1)",
            &[text(key), text(PARENT), text(title), text(date), text(date)],
        )
        .expect("insert a note");
    }
    drop(db);
    for (order, old_first) in [(ChildOrder::ByDate, true), (ChildOrder::ByTitle, false)] {
        r.state.update(r.cx, |s, cx| {
            s.load_selected_detail_sync();
            s.set_child_order(order);
            cx.notify();
        });
        r.settle_n(3);
        let [old, new] = ["ip-note-row-NOTEOLD1", "ip-note-row-NOTENEW1"].map(|id| r.cx.debug_bounds(id).expect(id).top());
        assert_eq!(old < new, old_first, "{order:?}");
    }

    // An open note keeps its place while its first words change, and moves when it is closed.
    r.view.update_in(r.cx, |v, window, cx| v.test_edit_note("NOTEOLD1", window, cx));
    r.settle_n(3);
    let db = r._fixture.open_db().expect("open db");
    db.execute("UPDATE items SET title = 'A new start' WHERE key = 'NOTEOLD1'", &[]).expect("other first words");
    drop(db);
    let old_first = |r: &mut Rig| {
        r.state.update(r.cx, |s, cx| {
            s.load_selected_detail_sync();
            cx.notify();
        });
        r.settle_n(3);
        let [old, new] = ["ip-note-row-NOTEOLD1", "ip-note-row-NOTENEW1"].map(|id| r.cx.debug_bounds(id).expect(id).top());
        old < new
    };
    assert!(!old_first(&mut r), "while it is open");
    r.view.update(r.cx, |v, cx| {
        v.test_click_close(cx);
    });
    assert!(old_first(&mut r), "after it is closed");
}
