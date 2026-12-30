//! Find in the PDF reader: highlights leave the pages when Find closes and come back with the
//! last search when it opens again; the list of matches drops down under the Find field with
//! each match in its sentence; on a narrow window the Find field drops down from its button
//! instead of squeezing the toolbar; and Find reaches pages past the first 120, which are read
//! in the background.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, ScrollDelta, ScrollEvent, TestAppContext,
    VisualTestContext, point, px, size,
};
use zn_gpui_app::ZincApp;
use zn_ui_reader::{ReaderView, register_memory_pdf};
use zn_ui_state::{ActiveTab, AppState, ReaderTabInfo};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// A PDF of `pages` letter pages, each with two lines of text in Helvetica.
fn text_pdf(pages: usize) -> Vec<u8> {
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    bodies.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    bodies.push(
        format!(
            "<< /Type /Pages /Kids [ {} ] /Count {pages} >>",
            kids.join(" ")
        )
        .into_bytes(),
    );
    bodies.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for i in 0..pages {
        let n = i + 1;
        let content = format!(
            "BT /F1 12 Tf 72 700 Td (Water covers part of page {n}. The Water here is calm.) Tj \
             0 -16 Td (Leaf {n} ends the page.) Tj ET"
        );
        bodies.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        bodies.push(
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        );
    }
    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (k, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", k + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", bodies.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            bodies.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// The GPUI test window defaults to a pixel density of 2.0, which makes every page raster ~4x
/// larger and these tests several times slower. Find reads text positions and logical bounds
/// only, never pixel sizes, so the windows here run at 1.0.
const TEST_SCALE_FACTOR: f32 = 1.0;

fn open_rig<'a>(cx: &'a mut TestAppContext, label: &str, pages: usize, width: f32) -> Rig<'a> {
    let path = format!("mem://reader-find-{label}.pdf");
    register_memory_pdf(&path, text_pdf(pages));
    let fixture = TempLibraryFixture::empty(label).expect("temp library fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            format!("ATT_FIND_{pages}"),
            "Find Test PDF".to_owned(),
            Some(path),
            state,
            cx,
        )
    });
    vcx.simulate_scale_factor_change(TEST_SCALE_FACTOR);
    vcx.simulate_resize(size(px(width), px(800.0)));
    let mut rig = Rig {
        cx: vcx,
        reader,
        _fixture: fixture,
        _env: env,
    };
    for _ in 0..50 {
        rig.cx.run_until_parked();
        if rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()) {
            break;
        }
        rig.cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()),
        "the PDF should finish loading"
    );
    rig.reader.update(rig.cx, |v, cx| {
        v.set_reading_view(false, cx);
        v.set_sidebar_open_for_test(false, cx);
    });
    rig.settle();
    rig
}

impl Rig<'_> {
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(200));
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        let center = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        self.cx
            .simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        self.cx
            .simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
        self.settle();
    }

    fn type_query(&mut self, query: &str) {
        self.reader
            .update(self.cx, |v, cx| v.type_find_query_for_test(query, cx));
        self.settle();
    }

    fn matches(&self) -> Vec<(usize, String, String)> {
        self.cx
            .read(|cx| self.reader.read(cx).find_matches_for_test())
    }
}

/// The toolbar's three groups sit side by side without overlapping, and stay in the window.
fn assert_toolbar_groups_apart(rig: &mut Rig<'_>, width: f32, label: &str) {
    let eps = 0.5_f32;
    let left = rig
        .cx
        .debug_bounds("reader-toolbar-left")
        .expect("left group");
    let center = rig
        .cx
        .debug_bounds("reader-toolbar-center")
        .expect("center group");
    let right = rig
        .cx
        .debug_bounds("reader-toolbar-right")
        .expect("right group");
    assert!(
        f32::from(left.right()) <= f32::from(center.left()) + eps,
        "{label}: left group overlaps the center ({left:?} vs {center:?})"
    );
    assert!(
        f32::from(center.right()) <= f32::from(right.left()) + eps,
        "{label}: center group overlaps the right ({center:?} vs {right:?})"
    );
    assert!(
        f32::from(right.right()) <= width + eps,
        "{label}: right group runs out of the window ({right:?})"
    );
}

#[gpui::test]
fn closing_find_takes_its_highlights_off_the_pages(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, "close", 3, 1500.0);
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.type_query("water");
    assert_eq!(rig.matches().len(), 6, "two matches on each of three pages");
    assert!(
        rig.shown("reader-find-highlight-active"),
        "the first match is highlighted"
    );

    rig.click("reader-find-close");
    assert!(
        !rig.shown("reader-find-highlight-active"),
        "closing Find must take its highlights off the page"
    );
    assert!(
        !rig.shown("reader-find-dropdown"),
        "the list of matches closes with Find"
    );

    // Opening Find again brings back the last search and its highlights.
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.settle();
    let (open, query, _) = rig
        .cx
        .read(|cx| rig.reader.read(cx).find_state_for_test(cx));
    assert!(open);
    assert_eq!(query, "water");
    assert!(rig.shown("reader-find-highlight-active"));

    // Clearing the field clears the highlights too.
    rig.type_query("");
    assert!(rig.matches().is_empty());
    assert!(!rig.shown("reader-find-highlight-active"));
}

#[gpui::test]
fn the_list_of_matches_drops_down_with_each_match_in_its_sentence(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, "list", 3, 1500.0);
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.type_query("WATER");

    let matches = rig.matches();
    assert_eq!(matches.len(), 6);
    // The document's own spelling, the whole sentence, and the matched word marked.
    assert_eq!(matches[0].0, 0);
    assert_eq!(matches[0].1, "Water covers part of page 1.");
    assert_eq!(matches[0].2, "Water");
    assert_eq!(matches[1].1, "The Water here is calm.");

    let field = rig
        .cx
        .debug_bounds("reader-find-inline")
        .expect("inline Find field");
    let list = rig
        .cx
        .debug_bounds("reader-find-dropdown")
        .expect("list drops down");
    assert!(rig.shown("reader-find-results"), "the matches are listed");
    assert!(
        f32::from(list.top()) >= f32::from(field.bottom()),
        "the list hangs below the field ({list:?} vs {field:?})"
    );
    assert!(
        f32::from(list.right()) <= 1500.5,
        "the list stays in the window ({list:?})"
    );

    // With a query the field grows a counter and a list button; nothing overlaps, at any width.
    for width in [1500.0, 1300.0, 1100.0, 900.0, 700.0, 520.0] {
        rig.cx.simulate_resize(size(px(width), px(800.0)));
        rig.settle();
        assert_toolbar_groups_apart(
            &mut rig,
            width,
            &format!("{width}px, Find open with matches"),
        );
        let list = rig
            .cx
            .debug_bounds("reader-find-dropdown")
            .unwrap_or_else(|| panic!("{width}px: the Find drop-down is shown"));
        assert!(
            f32::from(list.left()) >= -0.5 && f32::from(list.right()) <= width + 0.5,
            "{width}px: the drop-down stays in the window ({list:?})"
        );
    }
    rig.cx.simulate_resize(size(px(1500.0), px(800.0)));
    rig.settle();

    // The list toggle folds it away and brings it back; Find stays open.
    rig.click("reader-find-results-toggle");
    assert!(!rig.shown("reader-find-dropdown"));
    assert!(rig.shown("reader-find-highlight-active"));
    rig.click("reader-find-results-toggle");
    assert!(rig.shown("reader-find-results"));
}

#[gpui::test]
fn on_a_narrow_window_find_drops_down_instead_of_crowding_the_toolbar(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, "narrow", 3, 600.0);
    let toolbar_before = rig
        .cx
        .debug_bounds("reader-toolbar-primary")
        .or_else(|| rig.cx.debug_bounds("reader-toolbar-right"))
        .expect("toolbar drawn");
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.settle();

    assert!(
        !rig.shown("reader-find-inline"),
        "no room for the field in the toolbar"
    );
    let field = rig
        .cx
        .debug_bounds("reader-find-dropdown-field")
        .expect("the Find field drops down from its button");
    let button = rig
        .cx
        .debug_bounds("reader-find-open")
        .expect("Find button stays");
    assert!(
        f32::from(field.top()) >= f32::from(button.bottom()),
        "the field hangs below the toolbar ({field:?} vs button {button:?})"
    );
    assert!(f32::from(field.left()) >= 0.0 && f32::from(field.right()) <= 600.5);

    // The toolbar keeps its height: the drop-down floats over the page.
    let toolbar_after = rig
        .cx
        .debug_bounds("reader-toolbar-primary")
        .or_else(|| rig.cx.debug_bounds("reader-toolbar-right"))
        .expect("toolbar drawn");
    assert_eq!(toolbar_before.size.height, toolbar_after.size.height);

    rig.type_query("calm");
    assert_eq!(rig.matches().len(), 3);
    assert!(rig.shown("reader-find-results"));
    assert!(rig.shown("reader-find-highlight-active"));

    rig.click("reader-find-open");
    assert!(!rig.shown("reader-find-dropdown"));
    assert!(!rig.shown("reader-find-highlight-active"));
}

#[gpui::test]
fn find_reaches_pages_past_the_first_hundred_and_twenty(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, "long", 130, 1500.0);
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.type_query("leaf 126 ");
    for _ in 0..100 {
        if !rig.matches().is_empty() {
            break;
        }
        rig.settle();
        std::thread::sleep(Duration::from_millis(10));
    }
    let matches = rig.matches();
    assert_eq!(
        matches.len(),
        1,
        "page 126 is read in the background: {matches:?}"
    );
    assert_eq!(matches[0].0, 125);
    assert_eq!(matches[0].1, "Leaf 126 ends the page.");
    assert_eq!(matches[0].2, "Leaf 126");

    // Every page is searched once the background reading is done.
    rig.type_query("water");
    assert_eq!(rig.matches().len(), 260);
}

/// Esc in the whole app (with its own Esc shortcut for closing menus and dialogs) closes Find,
/// from the search box and from the page, and takes the highlights with it.
#[gpui::test]
fn escape_closes_find_in_the_full_app(cx: &mut TestAppContext) {
    let path = "mem://reader-find-escape.pdf".to_owned();
    register_memory_pdf(&path, text_pdf(3));
    let fixture = TempLibraryFixture::empty("find-escape").expect("temp library fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    vcx.simulate_scale_factor_change(TEST_SCALE_FACTOR);
    vcx.simulate_resize(size(px(1500.0), px(900.0)));
    let draw = |vcx: &mut VisualTestContext| {
        vcx.executor().advance_clock(Duration::from_millis(200));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
    };
    state.update(vcx, |st, cx| {
        st.reader_tabs.push(ReaderTabInfo {
            id: "TAB_FIND_ESCAPE".to_owned(),
            item_key: "ITEM_FIND_ESCAPE".to_owned(),
            title: "Find Escape PDF".to_owned(),
            file_path: Some(path),
            content_type: "application/pdf".to_owned(),
        });
        st.active_tab = ActiveTab::Reader("TAB_FIND_ESCAPE".to_owned());
        cx.notify();
    });
    draw(vcx);
    let reader = vcx
        .read(|cx| app.read(cx).active_reader_for_test(cx))
        .expect("the PDF tab has a reader");
    for _ in 0..50 {
        draw(vcx);
        if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
    }
    assert!(vcx.read(|cx| reader.read(cx).is_ready_for_test()));
    reader.update(vcx, |v, cx| v.set_reading_view(false, cx));
    let find_open =
        |vcx: &mut VisualTestContext| vcx.read(|cx| reader.read(cx).find_state_for_test(cx).0);

    // 1. Esc in the search box.
    reader.update(vcx, |v, cx| v.open_find_for_test(cx));
    draw(vcx);
    reader.update(vcx, |v, cx| v.type_find_query_for_test("water", cx));
    draw(vcx);
    assert!(vcx.debug_bounds("reader-find-highlight-active").is_some());
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!find_open(vcx), "Esc in the search box must close Find");
    assert!(
        vcx.debug_bounds("reader-find-highlight-active").is_none(),
        "Esc must take the highlights off the page"
    );

    // 2. Esc with the page focused.
    reader.update(vcx, |v, cx| v.open_find_for_test(cx));
    draw(vcx);
    assert!(vcx.debug_bounds("reader-find-highlight-active").is_some());
    let r = reader.clone();
    vcx.update(|window, cx| r.update(cx, |r, cx| r.focus_for_test(window, cx)));
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!find_open(vcx), "Esc on the page must close Find");
    assert!(vcx.debug_bounds("reader-find-highlight-active").is_none());

    // 2b. Esc in the search box that drops down on a narrow window.
    vcx.simulate_resize(size(px(700.0), px(900.0)));
    reader.update(vcx, |v, cx| v.open_find_for_test(cx));
    draw(vcx);
    assert!(vcx.debug_bounds("reader-find-dropdown-field").is_some());
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(
        !find_open(vcx),
        "Esc in the drop-down search box must close Find"
    );
    assert!(vcx.debug_bounds("reader-find-dropdown").is_none());
    vcx.simulate_resize(size(px(1500.0), px(900.0)));
    draw(vcx);

    // 3. Esc still closes an open menu first, and leaves Find alone.
    reader.update(vcx, |v, cx| v.open_find_for_test(cx));
    draw(vcx);
    state.update(vcx, |st, cx| {
        st.notification_tray_open = true;
        cx.notify();
    });
    draw(vcx);
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!vcx.read(|cx| state.read(cx).notification_tray_open));
    assert!(
        find_open(vcx),
        "the first Esc closes the open panel, not Find"
    );
}

#[gpui::test]
fn scrolling_over_find_dropdown_does_not_scroll_the_pdf_behind_it(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, "scroll-trap", 6, 1500.0);
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.type_query("water");
    assert!(rig.shown("reader-find-dropdown"));
    assert!(rig.shown("reader-find-results-status"));

    let (_, y_before) = rig
        .cx
        .read(|cx| rig.reader.read(cx).canvas_scroll_offset_for_test());

    // Scroll over the status header and past the bottom of the dropdown list.
    for selector in ["reader-find-results-status", "reader-find-dropdown"] {
        let pos = rig
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        for _ in 0..5 {
            rig.cx.simulate_event(ScrollEvent {
                position: pos,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
                ..Default::default()
            });
        }
        rig.settle();
    }

    let (_, y_after) = rig
        .cx
        .read(|cx| rig.reader.read(cx).canvas_scroll_offset_for_test());
    assert!(
        (y_after - y_before).abs() < 1.0,
        "scrolling over the Find dropdown must not scroll the PDF underneath ({y_before} -> {y_after})"
    );
}

#[gpui::test]
fn pending_reader_jump_with_query_opens_find_results_dropdown(cx: &mut TestAppContext) {
    let path = "mem://reader-find-jump.pdf".to_owned();
    register_memory_pdf(&path, text_pdf(4));
    let fixture = TempLibraryFixture::empty("find-jump").expect("temp library fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let mut app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    app_state.pending_reader_jump = Some(("ATT_JUMP".to_owned(), 2, Some("water".to_owned())));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            "ATT_JUMP".to_owned(),
            "Jump PDF".to_owned(),
            Some(path),
            state,
            cx,
        )
    });
    vcx.simulate_scale_factor_change(TEST_SCALE_FACTOR);
    vcx.simulate_resize(size(px(1500.0), px(800.0)));
    let mut rig = Rig {
        cx: vcx,
        reader,
        _fixture: fixture,
        _env,
    };
    for _ in 0..50 {
        rig.cx.run_until_parked();
        if rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()) {
            break;
        }
        rig.cx.executor().advance_clock(Duration::from_millis(100));
    }
    rig.settle();

    let (open, query, active_idx) = rig
        .cx
        .read(|cx| rig.reader.read(cx).find_state_for_test(cx));
    assert!(open, "jump with query should open Find");
    assert_eq!(query, "water");
    assert_eq!(
        rig.matches()[active_idx].0,
        2,
        "active match should land on the jumped-to page"
    );
    assert!(
        rig.shown("reader-find-results"),
        "jump with query should also open the Find results dropdown"
    );
}

/// A PDF of `pages` letter pages where each page holds several tall prose paragraphs so Reading
/// View spans several thousand pixels and requires genuine vertical scrolling between matches.
fn tall_reading_pdf(pages: usize) -> Vec<u8> {
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    bodies.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    bodies.push(
        format!(
            "<< /Type /Pages /Kids [ {} ] /Count {pages} >>",
            kids.join(" ")
        )
        .into_bytes(),
    );
    bodies.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for i in 0..pages {
        let n = i + 1;
        let mut ops = String::from("BT /F1 11 Tf 72 720 Td ");
        for p in 0..6 {
            let line1 = if p == 0 {
                format!(
                    "Opening paragraph on page {n} introduces the alpine water study in detail across multiple observations."
                )
            } else if p == 5 {
                format!(
                    "Closing paragraph on page {n} concludes with marker Leaf {n} and summarizes the alpine water findings."
                )
            } else {
                format!(
                    "Body paragraph {p} on page {n} records intermediate laboratory measurements and discussion notes for review."
                )
            };
            let line2 = format!(
                "Additional context sentence for section {p} of page {n} ensures each reflowed block takes multiple lines."
            );
            let line3 = format!(
                "Further explanatory prose continues section {p} on page {n} so vertical spacing between paragraphs is realistic."
            );
            if p > 0 {
                ops.push_str("0 -32 Td ");
            }
            ops.push_str(&format!("({line1}) Tj 0 -14 Td ({line2}) Tj 0 -14 Td ({line3}) Tj "));
        }
        ops.push_str("ET");
        bodies.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        bodies.push(
            format!("<< /Length {} >>\nstream\n{ops}\nendstream", ops.len()).into_bytes(),
        );
    }
    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (k, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", k + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", bodies.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            bodies.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[gpui::test]
fn clicking_contextual_find_result_jumps_to_match_in_reading_view(cx: &mut TestAppContext) {
    let path = "mem://reader-find-reading-tall.pdf".to_owned();
    register_memory_pdf(&path, tall_reading_pdf(12));
    let fixture = TempLibraryFixture::empty("reading-find-jump").expect("temp library fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            "ATT_READING_FIND".to_owned(),
            "Tall Reading Find PDF".to_owned(),
            Some(path),
            state,
            cx,
        )
    });
    vcx.simulate_scale_factor_change(TEST_SCALE_FACTOR);
    vcx.simulate_resize(size(px(1500.0), px(800.0)));
    let mut rig = Rig {
        cx: vcx,
        reader,
        _fixture: fixture,
        _env,
    };
    for _ in 0..50 {
        rig.cx.run_until_parked();
        if rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()) {
            break;
        }
        rig.cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()));
    rig.reader.update(rig.cx, |v, cx| {
        v.set_sidebar_open_for_test(false, cx);
        v.set_reading_view(true, cx);
    });
    for _ in 0..8 {
        rig.settle();
    }

    let y_start = rig
        .cx
        .read(|cx| rig.reader.read(cx).reading_scroll_y_for_test());
    assert!(
        y_start < 200.0,
        "Reading View should start near the top (got {y_start})"
    );

    // 1. Typing a query whose only match is on page 10 must scroll Reading View far down to it.
    rig.reader.update(rig.cx, |v, cx| v.open_find_for_test(cx));
    rig.type_query("leaf 10");
    for _ in 0..4 {
        rig.settle();
    }
    assert_eq!(rig.matches().len(), 1);
    assert_eq!(rig.matches()[0].0, 9);
    let y_page10 = rig
        .cx
        .read(|cx| rig.reader.read(cx).reading_scroll_y_for_test());
    assert!(
        y_page10 > 1200.0,
        "typing a late-page Find query in Reading View must scroll far down (got {y_page10})"
    );
    assert_eq!(
        rig.cx.read(|cx| rig.reader.read(cx).current_page_for_test()),
        9
    );

    // 2. Search "water" (opening + closing paragraph on every page): verify jumping to row 0
    //    scrolls back to the top, clicking row 1 (same page 1, bottom paragraph) advances down,
    //    clicking row 5 (page 3, bottom paragraph) scrolls much further down, and clicking row 0
    //    returns cleanly to page 1.
    rig.type_query("water");
    for _ in 0..4 {
        rig.settle();
    }
    let y_row0 = rig
        .cx
        .read(|cx| rig.reader.read(cx).reading_scroll_y_for_test());
    assert!(
        y_row0 < y_page10 - 1000.0,
        "jumping to first 'water' match on page 1 must scroll back near top ({y_page10} -> {y_row0})"
    );

    let list_bounds = rig
        .cx
        .debug_bounds("reader-find-results")
        .expect("contextual Find results list should be open in Reading View");

    // Click row 1 (same page 0, closing paragraph): must scroll down past opening paragraphs!
    let row1_pos = point(
        list_bounds.center().x,
        list_bounds.origin.y + px(62.0 * 1.5),
    );
    rig.cx
        .simulate_mouse_down(row1_pos, MouseButton::Left, Modifiers::default());
    rig.cx
        .simulate_mouse_up(row1_pos, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        rig.settle();
    }
    let y_row1 = rig
        .cx
        .read(|cx| rig.reader.read(cx).reading_scroll_y_for_test());
    assert!(
        y_row1 > y_row0 + 150.0,
        "clicking a second match later on the same page must scroll down to its paragraph ({y_row0} -> {y_row1})"
    );

    // Click row 5 (page 3, closing paragraph): must scroll much further down!
    let row5_pos = point(
        list_bounds.center().x,
        list_bounds.origin.y + px(62.0 * 5.5),
    );
    rig.cx
        .simulate_mouse_down(row5_pos, MouseButton::Left, Modifiers::default());
    rig.cx
        .simulate_mouse_up(row5_pos, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        rig.settle();
    }

    let (_, _, active_after_click) = rig
        .cx
        .read(|cx| rig.reader.read(cx).find_state_for_test(cx));
    assert_eq!(active_after_click, 5, "clicking row 5 must activate match 5");
    let y_row5 = rig
        .cx
        .read(|cx| rig.reader.read(cx).reading_scroll_y_for_test());
    assert!(
        y_row5 > y_row1 + 400.0,
        "clicking row 5 in the contextual Find list must scroll Reading View down ({y_row1} -> {y_row5})"
    );
    assert_eq!(
        rig.cx.read(|cx| rig.reader.read(cx).current_page_for_test()),
        rig.matches()[5].0
    );

    // Click row 0 in the contextual Find list and confirm Reading View scrolls back up to page 1.
    let row0_pos = point(
        list_bounds.center().x,
        list_bounds.origin.y + px(62.0 * 0.5),
    );
    rig.cx
        .simulate_mouse_down(row0_pos, MouseButton::Left, Modifiers::default());
    rig.cx
        .simulate_mouse_up(row0_pos, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        rig.settle();
    }
    let y_back_to_0 = rig
        .cx
        .read(|cx| rig.reader.read(cx).reading_scroll_y_for_test());
    assert!(
        (y_back_to_0 - y_row0).abs() < 40.0,
        "clicking row 0 in the contextual Find list must scroll Reading View back to row 0 ({y_row5} -> {y_back_to_0}, expected ~{y_row0})"
    );
}
