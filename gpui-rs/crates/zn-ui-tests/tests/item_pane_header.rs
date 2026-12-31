//! Headless end-to-end tests for item pane header layout, scroll-spy section tabs,
//! "+N more" author expansion, and drag-to-reorder creator rows.
//!
//! All tests run against isolated throwaway SQLite libraries (`TempLibraryFixture`) and
//! never touch `data/library.sqlite`.

use std::fs;
use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Entity, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    ScrollDelta, ScrollEvent, TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use serde_json::{Map, Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_itempane::{
    HEADER_DEFAULT_COMPACT_H, HEADER_DEFAULT_EXPANDED_H, HEADER_MINIMAL_THRESHOLD_H,
    HEADER_MIN_H, HEADER_STAGE_THRESHOLD_H, ItemPaneView,
};
use zn_ui_state::{AppState, ItemPaneHeaderMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_theme::{ThemeMode, ThemeTokens};

const CUSTOM_KEY: &str = "ITEMHDR1";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    width: f32,
    height: f32,
    _env: EnvIsolationGuard,
}

fn open_rig<'a>(
    cx: &'a mut TestAppContext,
    fixture: TempLibraryFixture,
    width: f32,
    height: f32,
) -> Rig<'a> {
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    vcx.simulate_resize(size(px(width), px(height)));
    Rig {
        cx: vcx,
        view,
        state,
        fixture,
        width,
        height,
        _env: env,
    }
}

fn seeded_rig<'a>(cx: &'a mut TestAppContext, label: &str, width: f32, height: f32) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("seeded fixture");
    open_rig(cx, fixture, width, height)
}

fn custom_item_rig<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    fields: Map<String, Value>,
    width: f32,
    height: f32,
) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        create_item(
            &db,
            &fields,
            Some(1),
            CreateItemOptions {
                key: Some(CUSTOM_KEY.to_owned()),
                now_iso: None,
            },
        )
        .map_err(|e| e.to_string())
        .expect("create item");
    }
    let mut r = open_rig(cx, fixture, width, height);
    r.select(CUSTOM_KEY);
    r
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        let w = self.width;
        let h = self.height;
        self.cx
            .draw(point(px(0.), px(0.)), size(px(w), px(h)), move |_, _| {
                v.into_element()
            });
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    fn select(&mut self, key: &str) {
        let key = key.to_owned();
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == key).unwrap_or(0);
            s.select_item(key, idx, false, false, cx);
        });
        self.settle();
    }

    fn stored_creators(&self, key: &str) -> Vec<Value> {
        let db = self.fixture.open_db().expect("open db");
        get_item_detail(&db as &dyn SqlBackend, key)
            .expect("detail")
            .expect("item exists")
            .data
            .get("creators")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn active_section(&self) -> String {
        self.cx.read(|cx| self.view.read(cx).test_active_section(cx))
    }

    fn action_bounds(&self) -> Vec<Bounds<Pixels>> {
        self.cx.read(|cx| self.view.read(cx).test_action_row_bounds())
    }

    fn settle_window(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
    }

    fn resize_window(&mut self, width: f32, height: f32) {
        self.width = width;
        self.height = height;
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.update(|window, _| window.refresh());
        for _ in 0..4 {
            self.settle_window();
        }
    }
}

fn last_names(creators: &[Value]) -> Vec<String> {
    creators
        .iter()
        .map(|c| {
            c.get("lastName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        })
        .collect()
}

#[gpui::test]
fn dragging_creator_row_reorders_and_saves(cx: &mut TestAppContext) {
    let mut fields = Map::new();
    fields.insert("itemType".into(), json!("journalArticle"));
    fields.insert("title".into(), json!("Author drag reorder study"));
    fields.insert(
        "creators".into(),
        json!([
            { "creatorType": "author", "firstName": "Alice", "lastName": "One" },
            { "creatorType": "author", "firstName": "Bob", "lastName": "Two" },
            { "creatorType": "author", "firstName": "Carol", "lastName": "Three" }
        ]),
    );
    let mut r = custom_item_rig(cx, "header-creator-drag", fields, 420.0, 700.0);

    assert_eq!(last_names(&r.stored_creators(CUSTOM_KEY)), ["One", "Two", "Three"]);

    // Drag the third creator onto the first row.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_drop_creator(CUSTOM_KEY, 2, 0, cx)));
    r.settle();
    assert_eq!(
        last_names(&r.stored_creators(CUSTOM_KEY)),
        ["Three", "One", "Two"],
        "dragging upward moves the creator to the target index and persists it"
    );

    // Drag the first creator down onto the last row.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_drop_creator(CUSTOM_KEY, 0, 2, cx)));
    r.settle();
    assert_eq!(
        last_names(&r.stored_creators(CUSTOM_KEY)),
        ["One", "Two", "Three"],
        "dragging downward moves the creator to the target index and persists it"
    );

    // Dropping a creator onto itself leaves the order unchanged.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_drop_creator(CUSTOM_KEY, 1, 1, cx)));
    r.settle();
    assert_eq!(last_names(&r.stored_creators(CUSTOM_KEY)), ["One", "Two", "Three"]);
}

#[gpui::test]
fn scrolling_body_updates_active_section_tab_and_clicking_tab_scrolls(cx: &mut TestAppContext) {
    let mut r = seeded_rig(cx, "header-scroll-spy", 390.0, 520.0);
    r.select(seed_keys::ITEM_LANCET);

    assert_eq!(r.active_section(), "info");

    let abstract_y = r
        .cx
        .read(|cx| r.view.read(cx).test_section_top_offset(1))
        .expect("Abstract section bounds were measured");
    let files_y = r
        .cx
        .read(|cx| r.view.read(cx).test_section_top_offset(2))
        .expect("Attachments section bounds were measured");
    assert!(abstract_y > 50.0, "Abstract sits below Info: {abstract_y}");
    assert!(files_y > abstract_y, "Attachments sits below Abstract: {files_y} vs {abstract_y}");

    // Scroll to Abstract -> tab follows to "abstract".
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(abstract_y));
    r.redraw();
    assert_eq!(r.active_section(), "abstract");

    // Scroll to Attachments -> tab follows to "attachments".
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(files_y));
    r.redraw();
    assert_eq!(r.active_section(), "attachments");

    // Scroll back to the top -> tab returns to "info".
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(0.0));
    r.redraw();
    assert_eq!(r.active_section(), "info");

    // Clicking a section tab still sets it active and scrolls the body down.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_jump_to_section("tags", cx)));
    r.settle();
    assert_eq!(r.active_section(), "tags");
    let scrolled_y = r.cx.read(|cx| r.view.read(cx).test_body_scroll_y());
    assert!(
        scrolled_y > 0.0,
        "clicking the Tags tab scrolled the body down (got y={scrolled_y})"
    );
}

#[gpui::test]
fn action_buttons_stay_on_one_row_at_normal_pane_width(cx: &mut TestAppContext) {
    // Default item pane width is 390px.
    let mut r = seeded_rig(cx, "header-action-row", 390.0, 700.0);

    // Item without a PDF shows: Cite, Locate, [Find full text + "..."].
    r.select(seed_keys::ITEM_NEJM);
    let bounds = r.action_bounds();
    assert_eq!(bounds.len(), 3, "expected Cite, Locate, and [Find full text + More]: {bounds:?}");
    let first_y = f32::from(bounds[0].origin.y);
    for (idx, b) in bounds.iter().enumerate() {
        let y = f32::from(b.origin.y);
        assert!(
            (y - first_y).abs() <= 1.0,
            "action child {idx} wrapped onto another line at 390px width: {bounds:?}"
        );
    }

    // Item with a PDF shows: Open PDF, Cite, [Locate + "..."].
    r.select(seed_keys::ITEM_LANCET);
    let pdf_bounds = r.action_bounds();
    assert_eq!(
        pdf_bounds.len(),
        3,
        "expected Open PDF, Cite, and [Locate + More]: {pdf_bounds:?}"
    );
    let first_y = f32::from(pdf_bounds[0].origin.y);
    for (idx, b) in pdf_bounds.iter().enumerate() {
        let y = f32::from(b.origin.y);
        assert!(
            (y - first_y).abs() <= 1.0,
            "PDF item action child {idx} wrapped at 390px width: {pdf_bounds:?}"
        );
    }
    // (No narrow-width check: below the layout's own minimum pane width the header's long title
    // and venue text keep it wider than the pane, so wrapping there is not meaningful.)
}

#[gpui::test]
fn header_more_authors_pill_expands_and_collapses_all_authors(cx: &mut TestAppContext) {
    let mut fields = Map::new();
    fields.insert("itemType".into(), json!("journalArticle"));
    fields.insert("title".into(), json!("Multi-author surgical outcomes study"));
    fields.insert(
        "publicationTitle".into(),
        json!("Journal of Gastrointestinal Surgery: Official Journal of the Society for Surgery of the Alimentary Tract"),
    );
    fields.insert("volume".into(), json!("27"));
    fields.insert("issue".into(), json!("8"));
    fields.insert("pages".into(), json!("1716-1719"));
    fields.insert("date".into(), json!("2023"));
    fields.insert("DOI".into(), json!("10.1007/s11605-023-05712-3"));
    fields.insert(
        "creators".into(),
        json!([
            { "creatorType": "author", "firstName": "Alice", "lastName": "One" },
            { "creatorType": "author", "firstName": "Bob", "lastName": "Two" },
            { "creatorType": "author", "firstName": "Carol", "lastName": "Three" },
            { "creatorType": "author", "firstName": "David", "lastName": "Four" },
            { "creatorType": "author", "firstName": "Eve", "lastName": "Five" },
            { "creatorType": "author", "firstName": "Frank", "lastName": "Six" },
            { "creatorType": "author", "firstName": "Grace", "lastName": "Seven" },
            { "creatorType": "author", "firstName": "Henry", "lastName": "Eight" }
        ]),
    );
    let mut r = custom_item_rig(cx, "header-more-authors", fields, 390.0, 700.0);

    assert!(!r.cx.read(|cx| r.view.read(cx).test_header_authors_expanded()));
    assert_eq!(
        r.cx.read(|cx| r.view.read(cx).test_rendered_header_more_label())
            .as_deref(),
        Some("+2 more")
    );
    let collapsed = r
        .cx
        .read(|cx| r.view.read(cx).test_rendered_header_authors())
        .expect("authors rendered");
    assert!(collapsed.contains("Alice One"));
    assert!(collapsed.contains("Frank Six"));
    assert!(!collapsed.contains("Grace Seven"));
    assert!(!collapsed.contains("Henry Eight"));

    // Clicking "+2 more" expands the header to show all 8 authors.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_toggle_header_authors(cx)));
    r.settle();

    assert!(r.cx.read(|cx| r.view.read(cx).test_header_authors_expanded()));
    assert_eq!(
        r.cx.read(|cx| r.view.read(cx).test_rendered_header_more_label())
            .as_deref(),
        Some("Show fewer")
    );
    let expanded = r
        .cx
        .read(|cx| r.view.read(cx).test_rendered_header_authors())
        .expect("authors rendered");
    assert!(expanded.contains("Grace Seven"));
    assert!(expanded.contains("Henry Eight"));

    // Clicking "Show fewer" collapses back to the first 6 authors.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_toggle_header_authors(cx)));
    r.settle();

    assert!(!r.cx.read(|cx| r.view.read(cx).test_header_authors_expanded()));
    assert_eq!(
        r.cx.read(|cx| r.view.read(cx).test_rendered_header_more_label())
            .as_deref(),
        Some("+2 more")
    );
    let collapsed_again = r
        .cx
        .read(|cx| r.view.read(cx).test_rendered_header_authors())
        .expect("authors rendered");
    assert!(!collapsed_again.contains("Grace Seven"));
    assert!(!collapsed_again.contains("Henry Eight"));
}

#[gpui::test]
fn header_preview_shows_pdf_or_favicon_web_card_and_omits_empty_items(cx: &mut TestAppContext) {
    // 1. Seeded PDF item shows the recessed top header preview stage above the action row.
    let mut r = seeded_rig(cx, "header-preview-pdf", 420.0, 820.0);
    r.select(seed_keys::ITEM_LANCET);
    let pdf_preview = r
        .cx
        .debug_bounds("ip-header-preview")
        .expect("PDF item must render the top header preview stage");
    let action_y = f32::from(r.action_bounds()[0].origin.y);
    assert!(
        f32::from(pdf_preview.bottom()) <= action_y + 1.0,
        "header preview must sit above the action row ({pdf_preview:?} vs action y={action_y})"
    );

    // 2. Seeded item with a DOI/URL and NO PDF shows the favicon web/publisher preview card.
    r.select(seed_keys::ITEM_NEJM);
    assert!(
        r.cx.debug_bounds("ip-header-preview").is_some(),
        "item with DOI/URL and no PDF must render the top header web/favicon preview card"
    );
    assert!(
        r.cx.debug_bounds("ip-header-favicon").is_some(),
        "item with DOI/URL and no PDF must render its favicon badge in the header"
    );

    // 3. Item with no PDF, no snapshot, no URL, and no DOI renders no empty preview box.
    drop(r);
    let mut bare_fields = Map::new();
    bare_fields.insert("itemType".into(), json!("book"));
    bare_fields.insert("title".into(), json!("Print-only monograph without URL or PDF"));
    let bare = custom_item_rig(cx, "header-preview-bare", bare_fields, 420.0, 820.0);
    assert!(
        bare.cx.debug_bounds("ip-header-preview").is_none(),
        "bare item without PDF, snapshot, URL, or DOI must omit the header preview box"
    );
}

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
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {pages} >>\nendobj\n",
            kids.join(" ")
        ),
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
fn header_pdf_preview_starts_at_top_scrolls_with_touchpad_and_scrollbar_and_steps_to_page_tops(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("header-preview-pdf-scroll").expect("empty fixture");
    let pdf_dir = fixture.dir.join("linked-files");
    fs::create_dir_all(&pdf_dir).expect("create linked-files dir");
    let pdf_path = pdf_dir.join("five_pages.pdf");
    fs::write(&pdf_path, make_pdf(5)).expect("write five_pages.pdf");
    let pdf_path_str = pdf_path.to_string_lossy().into_owned();

    {
        let db = fixture.open_db().expect("open db");
        let mut fields = Map::new();
        fields.insert("itemType".into(), json!("journalArticle"));
        fields.insert("title".into(), json!("Multi-page PDF header preview study"));
        create_item(
            &db,
            &fields,
            Some(1),
            CreateItemOptions {
                key: Some(CUSTOM_KEY.to_owned()),
                now_iso: None,
            },
        )
        .map_err(|e| e.to_string())
        .expect("create parent item");

        let att_key = "HDRPDF01";
        let now = "2026-01-01T00:00:00Z";
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, 'five_pages.pdf', '', NULL, NULL, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(att_key.to_owned()),
                SqlValue::Text(CUSTOM_KEY.to_owned()),
                SqlValue::Text(format!(
                    "{{\"key\":\"{att_key}\",\"itemType\":\"attachment\",\"linkMode\":\"linked_file\",\"title\":\"five_pages.pdf\",\"contentType\":\"application/pdf\",\"filename\":\"five_pages.pdf\",\"parentItem\":\"{CUSTOM_KEY}\"}}"
                )),
                SqlValue::Text(now.to_owned()),
                SqlValue::Text(now.to_owned()),
                SqlValue::Integer(USER_LIBRARY),
            ],
        )
        .expect("insert pdf attachment item");
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'linked_file', 'application/pdf', ?, NULL)",
            &[SqlValue::Text(att_key.to_owned()), SqlValue::Text(pdf_path_str)],
        )
        .expect("insert pdf attachment row");
    }

    let mut r = open_rig(cx, fixture, 390.0, 760.0);
    let settle_window = |r: &mut Rig<'_>| {
        r.cx.executor().advance_clock(Duration::from_millis(50));
        r.cx.run_until_parked();
    };
    r.state.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == CUSTOM_KEY).unwrap_or(0);
        s.select_item(CUSTOM_KEY.to_owned(), idx, false, false, cx);
    });
    // Let background PDF metadata loading, width measurement, and page rasterization settle.
    for _ in 0..8 {
        settle_window(&mut r);
    }

    // 1. Default position is the top of page 1 (scroll_y == 0, page 0), with page 0 aligned at
    //    the top inset of the preview scroll viewport (not centered/cropped).
    let scroll_bounds = r
        .cx
        .debug_bounds("ip-header-preview-scroll")
        .expect("header preview scroll viewport must render");
    let page0_bounds = r
        .cx
        .debug_bounds("ip-header-preview-page-0")
        .expect("page 0 must render at the top of the header preview");
    let initial_scroll_y = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    let max_scroll_y = r
        .cx
        .read(|cx| r.view.read(cx).test_header_preview_max_scroll_y());
    assert!(
        initial_scroll_y.abs() <= 0.5,
        "header PDF preview must start at scroll_y=0 (got {initial_scroll_y})"
    );
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_preview_row()), 0);
    assert!(
        max_scroll_y > 500.0,
        "multi-page PDF header preview must be vertically scrollable (max_scroll_y={max_scroll_y})"
    );
    let page0_top_inset = f32::from(page0_bounds.top() - scroll_bounds.top());
    assert!(
        (page0_top_inset - 10.0).abs() <= 2.0,
        "top of page 1 must align to the top of the header preview stage (inset={page0_top_inset}, scroll={scroll_bounds:?}, page0={page0_bounds:?})"
    );

    let scrollbar = r
        .cx
        .read(|cx| r.view.read(cx).test_header_preview_scrollbar_bounds())
        .expect("scrollable header PDF preview must paint a right-edge scrollbar");
    assert!(
        f32::from(scrollbar.size.height) > 80.0,
        "scrollbar track should span the preview height: {scrollbar:?}"
    );

    // 2. Touchpad / trackpad pixel scroll moves the PDF down smoothly and updates page index.
    let scroll_center = scroll_bounds.center();
    r.cx.simulate_event(ScrollEvent {
        position: scroll_center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    settle_window(&mut r);
    let after_touchpad_y = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        (after_touchpad_y - 120.0).abs() <= 2.0,
        "touchpad scroll must scroll the header PDF preview down by ~120px (got y={after_touchpad_y})"
    );

    // Scroll further into page 2 (index 1), stopping partway down page 2.
    let page1_top = r
        .cx
        .read(|cx| r.view.read(cx).test_header_preview_row_top(1, cx))
        .expect("page 1 top offset");
    let page2_top = r
        .cx
        .read(|cx| r.view.read(cx).test_header_preview_row_top(2, cx))
        .expect("page 2 top offset");
    let delta_into_page1 = -((page1_top + 90.0) - after_touchpad_y);
    r.cx.simulate_event(ScrollEvent {
        position: scroll_center,
        delta: ScrollDelta::Pixels(point(px(0.), px(delta_into_page1))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    settle_window(&mut r);
    let after_second_y = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert_eq!(
        r.cx.read(|cx| r.view.read(cx).test_header_preview_row()),
        1,
        "touchpad scrolling into page 2 must update the pager to page 2 (index 1); after_touchpad_y={after_touchpad_y}, delta={delta_into_page1}, after_second_y={after_second_y}, page1_top={page1_top}, max={max_scroll_y}"
    );

    // 3. Clicking next/previous arrows jumps directly to the TOP of the next/previous page.
    r.hover_preview();
    let next_btn = r
        .cx
        .debug_bounds("ip-header-preview-next")
        .expect("next page arrow button");
    r.cx.simulate_click(next_btn.center(), Modifiers::default());
    settle_window(&mut r);
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_preview_row()), 2);
    let y_on_page2 = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        (y_on_page2 - page2_top).abs() <= 1.5,
        "clicking next arrow must jump to top of page 3 ({page2_top}), got {y_on_page2}"
    );
    let page2_bounds = r
        .cx
        .debug_bounds("ip-header-preview-page-2")
        .expect("page 2 must be mounted after jumping to it");
    let page2_top_inset = f32::from(page2_bounds.top() - scroll_bounds.top());
    assert!(
        (page2_top_inset - 10.0).abs() <= 2.0,
        "page 3 top edge must align with top of preview stage (inset={page2_top_inset})"
    );

    r.hover_preview();
    let prev_btn = r
        .cx
        .debug_bounds("ip-header-preview-prev")
        .expect("previous page arrow button");
    r.cx.simulate_click(prev_btn.center(), Modifiers::default());
    settle_window(&mut r);
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_preview_row()), 1);
    let y_on_page1 = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        (y_on_page1 - page1_top).abs() <= 1.5,
        "clicking previous arrow must jump to top of page 2 ({page1_top}), got {y_on_page1}"
    );

    r.cx.simulate_click(prev_btn.center(), Modifiers::default());
    settle_window(&mut r);
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_preview_row()), 0);
    let y_back_to_0 = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        y_back_to_0.abs() <= 1.0,
        "clicking previous arrow from page 2 must return to top of page 1 (got {y_back_to_0})"
    );

    // 4. Clicking and dragging the scrollbar scrolls through the PDF without opening the reader.
    let tabs_before = r.cx.read(|cx| r.state.read(cx).reader_tabs.len());
    let sb_x = scrollbar.center().x;
    let sb_mid = point(sb_x, scrollbar.center().y);
    let sb_bottom = point(sb_x, scrollbar.bottom() - px(2.0));
    let sb_top = point(sb_x, scrollbar.top() + px(2.0));

    r.cx.simulate_mouse_down(sb_mid, MouseButton::Left, Modifiers::default());
    settle_window(&mut r);
    let y_mid = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        y_mid > max_scroll_y * 0.25 && y_mid < max_scroll_y * 0.75,
        "clicking middle of scrollbar track must jump near middle of PDF (y={y_mid}, max={max_scroll_y})"
    );

    r.cx.simulate_mouse_move(sb_bottom, Some(MouseButton::Left), Modifiers::default());
    settle_window(&mut r);
    let y_bottom = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        y_bottom >= max_scroll_y - 4.0,
        "dragging scrollbar to bottom must scroll to end of PDF (y={y_bottom}, max={max_scroll_y})"
    );
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_preview_row()), 4);

    r.cx.simulate_mouse_move(sb_top, Some(MouseButton::Left), Modifiers::default());
    settle_window(&mut r);
    r.cx.simulate_mouse_up(sb_top, MouseButton::Left, Modifiers::default());
    settle_window(&mut r);
    let y_top = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
    assert!(
        y_top <= 1.0,
        "dragging scrollbar back to top must return to top of page 1 (y={y_top})"
    );
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_preview_row()), 0);
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).reader_tabs.len()),
        tabs_before,
        "dragging the header preview scrollbar must not open a reader tab"
    );
}

/// Partway down a page, the arrow back goes to the top of that page, in the small and in the large preview.
#[gpui::test]
fn the_arrow_back_goes_to_the_top_of_the_page(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-page-arrows", 512.0, 820.0);
    let mut heights = Vec::new();
    for _ in 0..2 {
        r.hover_preview();
        let stage = r.cx.debug_bounds("ip-header-preview").expect("the preview");
        heights.push(stage.size.height);
        let top = |r: &Rig<'_>, page| r.cx.read(|cx| r.view.read(cx).test_header_preview_row_top(page, cx)).expect("a page");
        let (second, third) = (top(&r, 1), top(&r, 2));
        for (from, arrow, page, wanted) in [
            (0., "ip-header-preview-prev", 0, 0.),
            (20., "ip-header-preview-prev", 0, 0.),
            (20., "ip-header-preview-next", 1, second),
            (third + 20., "ip-header-preview-prev", 2, third),
            (third, "ip-header-preview-prev", 1, second),
        ] {
            let now = r.cx.read(|cx| r.view.read(cx).test_header_preview_scroll_y());
            r.cx.simulate_event(ScrollEvent {
                position: stage.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(now - from))),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
            r.settle_window();
            r.click(arrow);
            r.settle_window();
            let (y, shown) = r.cx.read(|cx| {
                let view = r.view.read(cx);
                (view.test_header_preview_scroll_y(), view.test_header_preview_row())
            });
            assert!((y - wanted).abs() <= 1., "{arrow} from {from}: at {y}, not {wanted}");
            assert_eq!(shown, page, "{arrow} from {from}");
        }
        r.click("ip-header-preview-expand");
        for _ in 0..4 {
            r.settle_window();
        }
    }
    assert_ne!(heights[0], heights[1], "small and large");
}

fn open_pdf_item_rig<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    width: f32,
    height: f32,
) -> Rig<'a> {
    pdf_item_rig(cx, label, width, height, true)
}

fn pdf_item_rig<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    width: f32,
    height: f32,
    file_exists: bool,
) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    let pdf_dir = fixture.dir.join("linked-files");
    fs::create_dir_all(&pdf_dir).expect("create linked-files dir");
    let pdf_path = pdf_dir.join("five_pages.pdf");
    if file_exists {
        fs::write(&pdf_path, make_pdf(5)).expect("write five_pages.pdf");
    }
    let pdf_path_str = pdf_path.to_string_lossy().into_owned();

    {
        let db = fixture.open_db().expect("open db");
        let mut fields = Map::new();
        fields.insert("itemType".into(), json!("journalArticle"));
        fields.insert(
            "title".into(),
            json!("Growth Trajectories of Medication Adherence in Pediatric Organ Transplantation"),
        );
        fields.insert("publicationTitle".into(), json!("Transplantation Direct"));
        fields.insert("volume".into(), json!("12"));
        fields.insert("issue".into(), json!("3"));
        fields.insert("pages".into(), json!("e1907"));
        fields.insert("date".into(), json!("Feb 2026"));
        fields.insert("DOI".into(), json!("10.1097/TXD.0000000000001907"));
        fields.insert(
            "abstractNote".into(),
            json!("Medication adherence is essential to long-term graft health in pediatric organ transplantation."),
        );
        fields.insert(
            "creators".into(),
            json!([
                { "creatorType": "author", "firstName": "Michael O.", "lastName": "Killian" },
                { "creatorType": "author", "firstName": "Callie W.", "lastName": "Little" }
            ]),
        );
        create_item(
            &db,
            &fields,
            Some(1),
            CreateItemOptions {
                key: Some(CUSTOM_KEY.to_owned()),
                now_iso: None,
            },
        )
        .map_err(|e| e.to_string())
        .expect("create parent item");

        let att_key = "HDRPDF01";
        let now = "2026-01-01T00:00:00Z";
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, 'five_pages.pdf', '', NULL, NULL, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(att_key.to_owned()),
                SqlValue::Text(CUSTOM_KEY.to_owned()),
                SqlValue::Text(format!(
                    "{{\"key\":\"{att_key}\",\"itemType\":\"attachment\",\"linkMode\":\"linked_file\",\"title\":\"five_pages.pdf\",\"contentType\":\"application/pdf\",\"filename\":\"five_pages.pdf\",\"parentItem\":\"{CUSTOM_KEY}\"}}"
                )),
                SqlValue::Text(now.to_owned()),
                SqlValue::Text(now.to_owned()),
                SqlValue::Integer(USER_LIBRARY),
            ],
        )
        .expect("insert pdf attachment item");
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'linked_file', 'application/pdf', ?, NULL)",
            &[SqlValue::Text(att_key.to_owned()), SqlValue::Text(pdf_path_str)],
        )
        .expect("insert pdf attachment row");
    }

    let mut r = open_rig(cx, fixture, width, height);
    r.state.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == CUSTOM_KEY).unwrap_or(0);
        s.select_item(CUSTOM_KEY.to_owned(), idx, false, false, cx);
    });
    for _ in 0..8 {
        r.settle_window();
    }
    r
}

#[gpui::test]
fn responsive_section_tab_labels_show_when_wide_and_hide_when_narrow(cx: &mut TestAppContext) {
    let mut r = seeded_rig(cx, "header-responsive-tabs", 512.0, 760.0);
    r.state.update(r.cx, |s, cx| {
        let idx = s
            .items
            .iter()
            .position(|it| it.key == seed_keys::ITEM_LANCET)
            .unwrap_or(0);
        s.select_item(seed_keys::ITEM_LANCET.to_owned(), idx, false, false, cx);
    });
    for _ in 0..4 {
        r.settle_window();
    }

    let expected_wide: Vec<(String, Option<String>)> = vec![
        ("info".into(), Some("Details".into())),
        ("abstract".into(), Some("Abstract".into())),
        ("attachments".into(), Some("Files".into())),
        ("notes".into(), Some("Notes".into())),
        ("collections".into(), Some("Collections".into())),
        ("tags".into(), Some("Tags".into())),
        ("related".into(), Some("Related".into())),
    ];

    const TAB_SELECTORS: &[(&str, &str)] = &[
        ("ip-tab-info", "ip-tab-label-info"),
        ("ip-tab-abstract", "ip-tab-label-abstract"),
        ("ip-tab-notes", "ip-tab-label-notes"),
        ("ip-tab-attachments", "ip-tab-label-attachments"),
        ("ip-tab-collections", "ip-tab-label-collections"),
        ("ip-tab-tags", "ip-tab-label-tags"),
        ("ip-tab-related", "ip-tab-label-related"),
    ];

    let tabs_wide = r.cx.read(|cx| r.view.read(cx).test_rendered_tab_labels());
    assert_eq!(
        tabs_wide, expected_wide,
        "at 512px width all 7 section tabs must show their text labels"
    );
    for &(tab_sel, lbl_sel) in TAB_SELECTORS {
        assert!(
            r.cx.debug_bounds(tab_sel).is_some(),
            "wide tab `{tab_sel}` must render"
        );
        assert!(
            r.cx.debug_bounds(lbl_sel).is_some(),
            "wide tab label `{lbl_sel}` must render"
        );
    }

    // Resize below the 480px breakpoint -> all 7 tab text labels disappear cleanly while
    // every icon tab remains mounted and clickable.
    for narrow_w in [360.0_f32, 320.0_f32] {
        r.resize_window(narrow_w, 760.0);
        let tabs_narrow = r.cx.read(|cx| r.view.read(cx).test_rendered_tab_labels());
        assert_eq!(tabs_narrow.len(), 7, "all 7 tabs stay present at {narrow_w}px");
        assert!(
            tabs_narrow.iter().all(|(_, lbl)| lbl.is_none()),
            "all tab text labels must hide at {narrow_w}px (got {tabs_narrow:?})"
        );
        for &(tab_sel, lbl_sel) in TAB_SELECTORS {
            assert!(
                r.cx.debug_bounds(tab_sel).is_some(),
                "icon tab `{tab_sel}` must remain rendered at {narrow_w}px"
            );
            assert!(
                r.cx.debug_bounds(lbl_sel).is_none(),
                "tab label `{lbl_sel}` must be hidden at {narrow_w}px"
            );
        }
    }

    // Clicking an icon-only tab at 320px still activates that section cleanly.
    let notes_tab = r
        .cx
        .debug_bounds("ip-tab-notes")
        .expect("Notes icon tab at 320px");
    r.cx.simulate_click(notes_tab.center(), Modifiers::default());
    r.settle_window();
    assert_eq!(r.active_section(), "notes");

    // Widening back to 512px restores all 7 text labels.
    r.resize_window(512.0, 760.0);
    let tabs_restored = r.cx.read(|cx| r.view.read(cx).test_rendered_tab_labels());
    assert_eq!(
        tabs_restored, expected_wide,
        "widening back to 512px must restore all 7 tab labels"
    );
}

#[gpui::test]
fn compact_default_and_vertical_splitter_drag_resize_and_reset(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-splitter-resize", 512.0, 820.0);

    // 1. Default modest Expanded state: 356px tall with full-width preview below the title
    //    (not expanded all the way to 460–630px, leaving ample editing room below).
    let init_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (init_h - HEADER_DEFAULT_EXPANDED_H).abs() <= 0.5,
        "PDF item must start at modest default Expanded height 356px (got {init_h})"
    );
    assert!(
        init_h < 400.0,
        "default Expanded height must stay modest (<400px, got {init_h})"
    );
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    let init_header = r.cx.debug_bounds("ip-header").expect("ip-header");
    let init_title = r.cx.debug_bounds("ip-header-title").expect("ip-header-title");
    let init_preview = r
        .cx
        .debug_bounds("ip-header-preview")
        .expect("modest expanded full-width preview");
    assert!(
        (f32::from(init_header.size.height) - HEADER_DEFAULT_EXPANDED_H).abs() <= 2.0,
        "default Expanded header height should be ~356px (got {:?})",
        init_header.size.height
    );
    assert!(
        f32::from(init_preview.size.width) > 400.0,
        "default Expanded stage preview must span full header width (got {:?})",
        init_preview.size
    );
    assert!(
        init_preview.origin.y >= init_title.bottom() - px(2.0),
        "default Expanded stage preview must sit below the title block"
    );

    // 2. Dragging ip-header-splitter downward to 520px grows the preview stage further.
    let splitter = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("ip-header-splitter");
    let drag_start = splitter.center();
    let drag_down = point(drag_start.x, drag_start.y + px(164.0));
    r.cx.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(drag_down, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(drag_down, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }

    let tall_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (tall_h - 520.0).abs() <= 2.0,
        "dragging splitter down by 164px must resize header to ~520px (got {tall_h})"
    );
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    let tall_preview = r
        .cx
        .debug_bounds("ip-header-preview")
        .expect("tall stage preview");
    assert!(
        f32::from(tall_preview.size.height) > f32::from(init_preview.size.height) + 100.0,
        "dragging splitter to 520px must grow the preview stage ({:?} vs {:?})",
        tall_preview.size,
        init_preview.size
    );

    // 3. Dragging ip-header-splitter upward to 240px docks the portrait thumbnail beside the title.
    let splitter_tall = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("splitter at 520px");
    let to_compact_start = splitter_tall.center();
    let to_compact_target = point(to_compact_start.x, to_compact_start.y - px(280.0));
    r.cx.simulate_mouse_down(to_compact_start, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(
        to_compact_target,
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    r.settle_window();
    r.cx.simulate_mouse_up(to_compact_target, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }

    let compact_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (compact_h - HEADER_DEFAULT_COMPACT_H).abs() <= 2.0,
        "dragging splitter up to 240px must enter compact docked mode (got {compact_h})"
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    let compact_title = r
        .cx
        .debug_bounds("ip-header-title")
        .expect("compact ip-header-title");
    let compact_preview = r
        .cx
        .debug_bounds("ip-header-preview")
        .expect("compact portrait thumbnail");
    assert!(
        f32::from(compact_preview.size.width) <= 150.0,
        "compact thumbnail must be narrow portrait docked on the right (got {:?})",
        compact_preview.size
    );
    assert!(
        compact_preview.origin.x > compact_title.origin.x,
        "compact thumbnail ({compact_preview:?}) must dock beside title ({compact_title:?})"
    );

    // 4. Dragging ip-header-splitter upward to 120px enters minimal mode and hides preview.
    let splitter_compact = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("splitter at 240px");
    let up_start = splitter_compact.center();
    let up_target = point(up_start.x, up_start.y - px(120.0));
    r.cx.simulate_mouse_down(up_start, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(up_target, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(up_target, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }

    let min_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (min_h - 120.0).abs() <= 2.0 && min_h < HEADER_MINIMAL_THRESHOLD_H,
        "dragging splitter up to 120px must enter minimal mode (got {min_h})"
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    assert!(
        r.cx.debug_bounds("ip-header-preview").is_none(),
        "minimal mode (<158px) must hide ip-header-preview"
    );

    // 5. Double-clicking ip-header-splitter resets cleanly to active Expanded default (356px).
    let splitter_min = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("splitter at 120px");
    let dbl_pt = splitter_min.center();
    r.cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: dbl_pt,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    r.cx.simulate_mouse_up(dbl_pt, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }

    let reset_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (reset_h - HEADER_DEFAULT_EXPANDED_H).abs() <= 0.5,
        "double-clicking splitter in Expanded mode must reset header to 356px (got {reset_h})"
    );
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    assert!(!r.cx.read(|cx| r.view.read(cx).test_header_height_custom()));
    assert!(
        r.cx.debug_bounds("ip-header-preview").is_some(),
        "resetting to 356px must restore the full-width preview stage"
    );

    // 6. Changing Settings > Layout default to Compact switches immediately to 240px portrait
    //    docked thumbnail, and double-clicking the splitter resets to 240px.
    r.state.update(r.cx, |s, cx| {
        s.itempane_header_mode = ItemPaneHeaderMode::Compact;
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    let mode_compact_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (mode_compact_h - HEADER_DEFAULT_COMPACT_H).abs() <= 0.5,
        "switching default mode to Compact must set header height to 240px (got {mode_compact_h})"
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    let mode_compact_title = r
        .cx
        .debug_bounds("ip-header-title")
        .expect("Compact setting title");
    let mode_compact_preview = r
        .cx
        .debug_bounds("ip-header-preview")
        .expect("Compact setting portrait thumbnail");
    assert!(
        f32::from(mode_compact_preview.size.width) <= 150.0
            && mode_compact_preview.origin.x > mode_compact_title.origin.x,
        "Compact setting must dock the portrait thumbnail beside the title ({mode_compact_preview:?} vs {mode_compact_title:?})"
    );

    let splitter_c = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("splitter in Compact mode");
    let c_start = splitter_c.center();
    let c_down = point(c_start.x, c_start.y + px(200.0));
    r.cx.simulate_mouse_down(c_start, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(c_down, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(c_down, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    let splitter_c2 = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("splitter after drag in Compact mode");
    let dbl_c = splitter_c2.center();
    r.cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: dbl_c,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    r.cx.simulate_mouse_up(dbl_c, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    let reset_compact_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (reset_compact_h - HEADER_DEFAULT_COMPACT_H).abs() <= 0.5,
        "double-clicking splitter in Compact mode must reset header to 240px (got {reset_compact_h})"
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    assert!(!r.cx.read(|cx| r.view.read(cx).test_header_height_custom()));
}

#[gpui::test]
fn clicking_or_editing_either_half_expands_that_half(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-click-half-expand", 512.0, 820.0);
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()),
        "PDF item starts in modest Expanded mode by default"
    );
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_EXPANDED_H).abs()
            <= 0.5
    );

    // 1. Clicking inside the bottom editing body returns the top pane to compact (240px).
    let body_b = r.cx.debug_bounds("ip-scroll-body").expect("ip-scroll-body");
    let body_pt = point(body_b.right() - px(28.0), body_b.bottom() - px(10.0));
    r.cx.simulate_click(body_pt, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_COMPACT_H).abs()
            <= 0.5
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    // 2. Clicking the top header container expands the top pane back to >= 324px.
    let header_b = r.cx.debug_bounds("ip-header").expect("ip-header");
    let header_bg_pt = point(header_b.origin.x + px(4.0), header_b.origin.y + px(4.0));
    r.cx.simulate_click(header_bg_pt, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_header_height()) >= HEADER_STAGE_THRESHOLD_H,
        "clicking top header must expand to >= 324px"
    );

    // 3. Clicking collapse button `[↙]` returns cleanly to compact without re-expanding.
    r.hover_preview();
    let collapse_btn = r
        .cx
        .debug_bounds("ip-header-preview-expand")
        .expect("collapse button");
    r.cx.simulate_click(collapse_btn.center(), Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_COMPACT_H).abs()
            <= 0.5
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    // 4. One click on the page sheet does nothing, in compact and expanded mode. The button expands the preview
    //    without opening a reader tab, and a double-click on the sheet opens the Reader tab.
    let tabs_before = r.cx.read(|cx| r.state.read(cx).reader_tabs.len());
    let compact_scroll = r
        .cx
        .debug_bounds("ip-header-preview-scroll")
        .expect("compact preview scroll");
    let compact_sheet_pt = point(compact_scroll.center().x, compact_scroll.top() + px(30.0));
    r.cx.simulate_click(compact_sheet_pt, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    r.click("ip-header-preview-expand");
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()),
        "the button must expand the top pane"
    );
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).reader_tabs.len()),
        tabs_before,
        "expanding the compact preview must not immediately open a reader tab"
    );

    let expanded_scroll = r
        .cx
        .debug_bounds("ip-header-preview-scroll")
        .expect("expanded preview scroll");
    let expanded_sheet_pt = point(expanded_scroll.center().x, expanded_scroll.top() + px(30.0));
    r.double_click(expanded_sheet_pt);
    for _ in 0..4 {
        r.settle_window();
    }
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).reader_tabs.len()),
        tabs_before + 1,
        "a double-click on the page sheet while already expanded must open it in the Reader"
    );

    // 5. Starting a header title edit from compact expands the top pane. The clicks on the preview above chose a
    //    height, which would stay; a reset gives it up.
    let v = r.view.clone();
    r.cx.update(|_, cx| {
        v.update(cx, |v, cx| {
            v.test_reset_header_height(cx);
            v.test_compact_top_pane(cx);
        })
    });
    for _ in 0..2 {
        r.settle_window();
    }
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    let v = r.view.clone();
    r.cx.update(|window, cx| {
        v.update(cx, |v, cx| {
            v.test_begin_field_edit("header:title", "Title", window, cx);
        });
    });
    for _ in 0..2 {
        r.settle_window();
    }
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    // 6. Starting a bottom Info field edit returns top pane to compact.
    let v = r.view.clone();
    r.cx.update(|window, cx| {
        v.update(cx, |v, cx| {
            v.test_begin_field_edit("volume", "12", window, cx);
        });
    });
    for _ in 0..2 {
        r.settle_window();
    }
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_COMPACT_H).abs()
            <= 0.5
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    // 7. Starting a bottom creator edit also returns an expanded top pane to compact.
    let v = r.view.clone();
    r.cx.update(|window, cx| {
        v.update(cx, |v, cx| {
            v.test_expand_top_pane(cx);
            assert!(v.test_is_header_expanded());
            v.test_begin_creator_edit(Some(0), false, window, cx);
        });
    });
    for _ in 0..2 {
        r.settle_window();
    }
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_COMPACT_H).abs()
            <= 0.5
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    // 8. Clicking a section tab also returns an expanded top pane to compact.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_expand_top_pane(cx)));
    for _ in 0..2 {
        r.settle_window();
    }
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    let abs_tab = r.cx.debug_bounds("ip-tab-abstract").expect("Abstract tab");
    r.cx.simulate_click(abs_tab.center(), Modifiers::default());
    for _ in 0..2 {
        r.settle_window();
    }
    assert_eq!(r.active_section(), "abstract");
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_COMPACT_H).abs()
            <= 0.5
    );
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
}

#[gpui::test]
fn dark_and_light_mode_parity_across_compact_expanded_splitter_and_accordions(
    cx: &mut TestAppContext,
) {
    let mut r = open_pdf_item_rig(cx, "header-dark-light-parity", 512.0, 820.0);

    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        r.state.update(r.cx, |s, cx| {
            s.theme_mode = mode;
            cx.notify();
        });
        let tokens = r.cx.read(|cx| r.state.read(cx).build_theme_tokens());
        let v = r.view.clone();
        r.cx.update(|window, cx| {
            cx.set_global(tokens);
            v.update(cx, |v, cx| v.test_reset_header_height(cx));
            window.refresh();
        });
        for _ in 0..4 {
            r.settle_window();
        }

        assert_eq!(
            r.cx.read(|cx| cx.global::<ThemeTokens>().dark),
            mode == ThemeMode::Dark,
            "theme global must reflect {mode:?}"
        );

        // Modest Expanded default renders cleanly in both Dark and Light mode.
        assert!(
            r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()),
            "{mode:?}: default state must be Expanded"
        );
        assert!(r.cx.debug_bounds("ip-header").is_some());
        assert!(r.cx.debug_bounds("ip-header-preview").is_some());
        let splitter = r
            .cx
            .debug_bounds("ip-header-splitter")
            .expect("splitter must render in both modes");
        assert!(r.cx.debug_bounds("ip-section-tabs").is_some());

        // Hovering the splitter exercises the hover-glow paint path in both modes.
        r.cx.simulate_mouse_move(splitter.center(), None, Modifiers::default());
        r.settle_window();

        // Collapse to compact via `[↙]` button, then expand back via `[↗]` button.
        r.hover_preview();
        let collapse_btn = r
            .cx
            .debug_bounds("ip-header-preview-expand")
            .expect("collapse button");
        r.cx.simulate_click(collapse_btn.center(), Modifiers::default());
        for _ in 0..4 {
            r.settle_window();
        }
        assert!(
            !r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()),
            "{mode:?}: collapse button must return top pane to compact"
        );
        r.hover_preview();
        let expand_btn = r
            .cx
            .debug_bounds("ip-header-preview-expand")
            .expect("expand button");
        r.cx.simulate_click(expand_btn.center(), Modifiers::default());
        for _ in 0..4 {
            r.settle_window();
        }
        assert!(
            r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()),
            "{mode:?}: expand button must expand top pane"
        );

        // Clicking an accordion section header both toggles collapse and returns top pane to compact, unless the
        // reader chose a height, as the click on the button above did.
        let v = r.view.clone();
        r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_reset_header_height(cx)));
        r.settle_window();
        let info_head = r
            .cx
            .debug_bounds("ip-sec-head-info")
            .expect("Info accordion header");
        r.cx.simulate_click(info_head.center(), Modifiers::default());
        for _ in 0..4 {
            r.settle_window();
        }
        assert!(
            r.cx.read(|cx| {
                r.state
                    .read(cx)
                    .collapsed_itempane_sections
                    .contains("info")
            }),
            "{mode:?}: clicking Info accordion header must toggle it collapsed"
        );
        assert!(
            (r.cx.read(|cx| r.view.read(cx).test_header_height()) - HEADER_DEFAULT_COMPACT_H).abs()
                <= 0.5,
            "{mode:?}: clicking Info accordion header must return top pane to compact"
        );
        assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

        // Click Info accordion header again to restore it open before the next mode pass.
        let info_head_again = r
            .cx
            .debug_bounds("ip-sec-head-info")
            .expect("Info accordion header after compact");
        r.cx.simulate_click(info_head_again.center(), Modifiers::default());
        for _ in 0..2 {
            r.settle_window();
        }
        assert!(
            !r.cx.read(|cx| {
                r.state
                    .read(cx)
                    .collapsed_itempane_sections
                    .contains("info")
            }),
            "{mode:?}: second click on Info accordion header must re-open it"
        );
    }
}

fn ajt_ten_author_doi_fields() -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("itemType".into(), json!("journalArticle"));
    fields.insert(
        "title".into(),
        json!("Long-Term Graft Survival and Immunosuppression Outcomes in Multi-Center Organ Transplantation"),
    );
    fields.insert(
        "publicationTitle".into(),
        json!("American Journal of Transplantation"),
    );
    fields.insert("volume".into(), json!("26"));
    fields.insert("issue".into(), json!("8"));
    fields.insert("pages".into(), json!("S214-S320"));
    fields.insert("date".into(), json!("Jun 2026"));
    fields.insert("DOI".into(), json!("10.1016/j.ajt.2026.05.721"));
    fields.insert(
        "abstractNote".into(),
        json!(
            "A comprehensive multi-center cohort analysis of long-term graft survival, medication adherence, \
             rejection episodes, and biomarker trajectories across adult and pediatric solid-organ transplant \
             recipients followed over ten years."
        ),
    );
    fields.insert(
        "creators".into(),
        json!([
            { "creatorType": "author", "firstName": "Alice", "lastName": "Alvarez" },
            { "creatorType": "author", "firstName": "Ben", "lastName": "Bennett" },
            { "creatorType": "author", "firstName": "Clara", "lastName": "Chen" },
            { "creatorType": "author", "firstName": "David", "lastName": "Diaz" },
            { "creatorType": "author", "firstName": "Elena", "lastName": "Evans" },
            { "creatorType": "author", "firstName": "Farid", "lastName": "Farouk" },
            { "creatorType": "author", "firstName": "Grace", "lastName": "Gupta" },
            { "creatorType": "author", "firstName": "Henry", "lastName": "Huang" },
            { "creatorType": "author", "firstName": "Iris", "lastName": "Ibrahim" },
            { "creatorType": "author", "firstName": "Jonas", "lastName": "Jensen" }
        ]),
    );
    fields
}

#[gpui::test]
fn doi_and_snapshot_header_preview_cards_never_crop_above_action_buttons(
    cx: &mut TestAppContext,
) {
    // 1. DOI item with 10 authors (+4 more), multi-part venue, and no PDF (sciencedirect.com card).
    let mut r = custom_item_rig(
        cx,
        "header-doi-uncropped",
        ajt_ten_author_doi_fields(),
        390.0,
        760.0,
    );

    assert_eq!(
        r.cx.read(|cx| r.view.read(cx).test_rendered_header_more_label())
            .as_deref(),
        Some("+4 more")
    );

    for width in [390.0_f32, 500.0_f32] {
        r.resize_window(width, 760.0);
        for header_mode in [ItemPaneHeaderMode::Expanded, ItemPaneHeaderMode::Compact] {
            r.state.update(r.cx, |s, cx| {
                s.itempane_header_mode = header_mode;
                cx.notify();
            });
            for _ in 0..4 {
                r.settle_window();
            }

            let preview_bounds = r
                .cx
                .debug_bounds("ip-header-preview")
                .expect("DOI item must render ip-header-preview card");
            let action_bounds = r.action_bounds();
            assert!(
                !action_bounds.is_empty(),
                "action row must paint at {width}px ({header_mode:?})"
            );
            assert!(
                f32::from(preview_bounds.size.height) >= 42.0,
                "DOI preview card must keep full uncropped height >= 42px at {width}px ({header_mode:?}), got {:?}",
                preview_bounds.size
            );
            assert!(
                f32::from(preview_bounds.bottom()) <= f32::from(action_bounds[0].origin.y) - 4.0,
                "DOI preview card ({preview_bounds:?}) must sit cleanly above action buttons ({:?}) at {width}px ({header_mode:?})",
                action_bounds[0]
            );
            let header_bounds = r.cx.debug_bounds("ip-header").expect("ip-header");
            assert!(
                f32::from(action_bounds[0].bottom()) <= f32::from(header_bounds.bottom()) + 1.0,
                "action row ({:?}) must remain unclipped inside ip-header ({header_bounds:?}) at {width}px ({header_mode:?})",
                action_bounds[0]
            );
        }
    }

    // 2. Web Snapshot item (no PDF) also keeps its full uncropped card cleanly above the action row.
    drop(r);
    let fixture = TempLibraryFixture::empty("header-snapshot-uncropped").expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        let mut fields = Map::new();
        fields.insert("itemType".into(), json!("webpage"));
        fields.insert(
            "title".into(),
            json!("Clinical Practice Guidelines for Solid Organ Transplantation"),
        );
        fields.insert(
            "url".into(),
            json!("https://www.sciencedirect.com/science/article/pii/S1600613526005721"),
        );
        fields.insert(
            "abstractNote".into(),
            json!("Updated consensus recommendations covering donor selection and post-transplant care."),
        );
        create_item(
            &db,
            &fields,
            Some(1),
            CreateItemOptions {
                key: Some(CUSTOM_KEY.to_owned()),
                now_iso: None,
            },
        )
        .map_err(|e| e.to_string())
        .expect("create webpage item");

        let att_key = "HDRSNAP1";
        let now = "2026-01-01T00:00:00Z";
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, 'Snapshot', '', NULL, NULL, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(att_key.to_owned()),
                SqlValue::Text(CUSTOM_KEY.to_owned()),
                SqlValue::Text(format!(
                    "{{\"key\":\"{att_key}\",\"itemType\":\"attachment\",\"linkMode\":\"imported_url\",\"title\":\"Snapshot\",\"contentType\":\"text/html\",\"filename\":\"index.html\",\"parentItem\":\"{CUSTOM_KEY}\"}}"
                )),
                SqlValue::Text(now.to_owned()),
                SqlValue::Text(now.to_owned()),
                SqlValue::Integer(USER_LIBRARY),
            ],
        )
        .expect("insert snapshot attachment item");
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, 'imported_url', 'text/html', 'storage:index.html', ?)",
            &[
                SqlValue::Text(att_key.to_owned()),
                SqlValue::Text("https://www.sciencedirect.com/science/article/pii/S1600613526005721".to_owned()),
            ],
        )
        .expect("insert snapshot attachment row");
    }

    let mut snap_rig = open_rig(cx, fixture, 390.0, 760.0);
    snap_rig.select(CUSTOM_KEY);
    for header_mode in [ItemPaneHeaderMode::Expanded, ItemPaneHeaderMode::Compact] {
        snap_rig.state.update(snap_rig.cx, |s, cx| {
            s.itempane_header_mode = header_mode;
            cx.notify();
        });
        for _ in 0..4 {
            snap_rig.settle_window();
        }
        let preview_bounds = snap_rig
            .cx
            .debug_bounds("ip-header-preview")
            .expect("Web Snapshot item must render ip-header-preview");
        let action_bounds = snap_rig.action_bounds();
        assert!(
            f32::from(preview_bounds.size.height) >= 60.0,
            "Web Snapshot preview card must remain uncropped ({header_mode:?}, got {:?})",
            preview_bounds.size
        );
        assert!(
            f32::from(preview_bounds.bottom()) <= f32::from(action_bounds[0].origin.y) - 4.0,
            "Web Snapshot preview card ({preview_bounds:?}) must sit above action buttons ({:?}) in {header_mode:?}",
            action_bounds[0]
        );
    }
}

#[gpui::test]
fn top_and_bottom_panes_render_draggable_vertical_scrollbars_when_overflowing(
    cx: &mut TestAppContext,
) {
    let mut r = custom_item_rig(
        cx,
        "header-top-bottom-scrollbars",
        ajt_ten_author_doi_fields(),
        390.0,
        560.0,
    );
    for _ in 0..4 {
        r.settle_window();
    }

    // 1. Bottom editing pane (`ip-scroll-body`) overflows and renders a draggable scrollbar.
    let was_expanded = r.cx.read(|cx| r.view.read(cx).test_is_header_expanded());
    let body_sb = r
        .cx
        .read(|cx| r.view.read(cx).test_body_scrollbar_bounds())
        .expect("overflowing bottom editing pane must paint a vertical scrollbar");
    assert!(
        f32::from(body_sb.size.height) > 60.0,
        "bottom scrollbar track should span the body viewport: {body_sb:?}"
    );

    let body_x = body_sb.center().x;
    let body_mid = point(body_x, body_sb.center().y);
    let body_bottom = point(body_x, body_sb.bottom() - px(2.0));
    let body_top = point(body_x, body_sb.top() + px(2.0));

    r.cx.simulate_mouse_down(body_mid, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(body_bottom, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(body_bottom, MouseButton::Left, Modifiers::default());
    r.settle_window();

    let body_y_after = r.cx.read(|cx| r.view.read(cx).test_body_scroll_y());
    assert!(
        body_y_after > 100.0,
        "dragging bottom scrollbar to end must scroll body down (got y={body_y_after})"
    );
    assert_eq!(
        r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()),
        was_expanded,
        "dragging the bottom pane scrollbar must not collapse or expand the top header"
    );

    r.cx.simulate_mouse_down(body_bottom, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(body_top, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(body_top, MouseButton::Left, Modifiers::default());
    r.settle_window();
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_body_scroll_y()) <= 2.0,
        "dragging bottom scrollbar back to top must return body to y=0"
    );

    // 2. Top pane (`ip-header`) has no scrollbar while naturally sized, and renders a draggable
    //    vertical scrollbar once dragged smaller than its content (e.g. 175px).
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_header_scrollbar_bounds())
            .is_none(),
        "naturally sized header that fits all content must not show a redundant scrollbar"
    );

    let natural_h = f32::from(
        r.cx.debug_bounds("ip-header")
            .expect("natural ip-header")
            .size
            .height,
    );
    let splitter = r
        .cx
        .debug_bounds("ip-header-splitter")
        .expect("ip-header-splitter");
    let drag_delta = (natural_h - 175.0).max(40.0);
    let drag_start = splitter.center();
    let drag_up = point(drag_start.x, drag_start.y - px(drag_delta));
    r.cx.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(drag_up, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(drag_up, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }

    let squished_h = r.cx.read(|cx| r.view.read(cx).test_header_height());
    assert!(
        (squished_h - 175.0).abs() <= 3.0,
        "dragging splitter up should constrain header to ~175px (got {squished_h})"
    );
    let header_max_y = r.cx.read(|cx| r.view.read(cx).test_header_max_scroll_y());
    assert!(
        header_max_y > 15.0,
        "constrained 175px header on 10-author DOI item must overflow vertically (max_scroll_y={header_max_y})"
    );

    let header_sb = r
        .cx
        .read(|cx| r.view.read(cx).test_header_scrollbar_bounds())
        .expect("overflowing top header pane must paint a vertical scrollbar");
    let hdr_x = header_sb.center().x;
    let hdr_mid = point(hdr_x, header_sb.center().y);
    let hdr_bottom = point(hdr_x, header_sb.bottom() - px(2.0));
    let hdr_top = point(hdr_x, header_sb.top() + px(2.0));

    r.cx.simulate_mouse_down(hdr_mid, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(hdr_bottom, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(hdr_bottom, MouseButton::Left, Modifiers::default());
    r.settle_window();

    let hdr_y_bottom = r.cx.read(|cx| r.view.read(cx).test_header_scroll_y());
    assert!(
        hdr_y_bottom >= header_max_y - 4.0 && hdr_y_bottom > 15.0,
        "dragging top pane scrollbar to bottom must reveal lower header actions (y={hdr_y_bottom}, max={header_max_y})"
    );
    assert!(
        (r.cx.read(|cx| r.view.read(cx).test_header_height()) - squished_h).abs() <= 0.5,
        "dragging top pane scrollbar must not expand or resize the header"
    );

    r.cx.simulate_mouse_down(hdr_bottom, MouseButton::Left, Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_move(hdr_top, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(hdr_top, MouseButton::Left, Modifiers::default());
    r.settle_window();
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_header_scroll_y()) <= 1.5,
        "dragging top pane scrollbar back to top must return header to y=0"
    );
}

/// Three papers of very different length: a long abstract and many fields, a bare title, and one in between.
fn uneven_papers_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        for (key, title, abstract_words) in [("LONGPAPR", "Long", 400), ("BAREPAPR", "Bare", 0), ("MIDPAPER", "Middle", 60)] {
            let mut fields = Map::new();
            fields.insert("itemType".into(), json!("journalArticle"));
            fields.insert("title".into(), json!(title));
            if abstract_words > 0 {
                fields.insert("abstractNote".into(), json!("adherence ".repeat(abstract_words)));
                fields.insert("volume".into(), json!("12"));
            }
            let options = CreateItemOptions { key: Some(key.to_owned()), now_iso: None };
            create_item(&db, &fields, Some(1), options).map_err(|e| e.to_string()).expect("create item");
        }
    }
    let mut r = open_rig(cx, fixture, 420.0, 760.0);
    r.show("LONGPAPR");
    r
}

impl Rig<'_> {
    /// Selects an item and draws the window as the app does.
    fn show(&mut self, key: &str) {
        let key = key.to_owned();
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == key).expect("item is listed");
            s.select_item(key, idx, false, false, cx);
        });
        for _ in 0..8 {
            self.settle_window();
        }
    }

    fn double_click(&mut self, position: gpui::Point<Pixels>) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        for click_count in 1..=2 {
            self.cx.simulate_event(MouseDownEvent { position, modifiers, button, click_count, first_mouse: false });
            self.cx.simulate_event(MouseUpEvent { position, modifiers, button, click_count });
        }
    }

    /// Move the mouse over the preview, which shows its buttons.
    fn hover_preview(&mut self) {
        let preview = self.cx.debug_bounds("ip-header-preview").expect("preview");
        self.cx.simulate_mouse_move(preview.center(), None, Modifiers::default());
        self.settle_window();
    }

    fn click(&mut self, selector: &'static str) {
        if selector.starts_with("ip-header-preview-") {
            self.hover_preview();
        }
        let target = self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"));
        self.cx.simulate_click(target.center(), Modifiers::default());
        for _ in 0..4 {
            self.settle_window();
        }
    }

    fn wheel(&mut self, dy: f32) {
        let body = self.cx.debug_bounds("ip-scroll-body").expect("ip-scroll-body");
        self.cx.simulate_event(ScrollEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            ..Default::default()
        });
        for _ in 0..4 {
            self.settle_window();
        }
    }

    fn scroll_y(&self) -> f32 {
        self.cx.read(|cx| self.view.read(cx).test_body_scroll_y())
    }

    /// How far the top of a section is below the top of the scrolling part, as drawn.
    fn section_y(&self, section: &str) -> f32 {
        let index = self.cx.read(|cx| {
            let sections = self.state.read(cx).item_pane_sections();
            sections.iter().position(|s| s.id() == section).expect("section is shown")
        });
        let top = self.cx.read(|cx| self.view.read(cx).test_section_top_offset(index));
        top.expect("section was measured") - self.scroll_y()
    }
}

#[gpui::test]
fn a_clicked_section_stays_on_top_while_moving_through_papers(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor");
    for (section, tab) in [("notes", "ip-tab-notes"), ("tags", "ip-tab-tags"), ("related", "ip-tab-related")] {
        r.show("LONGPAPR");
        let before = r.cx.debug_bounds(tab).expect("tab").top();
        r.click(tab);
        let moved = f32::from(r.cx.debug_bounds(tab).expect("tab").top() - before).abs();
        assert!(moved <= 4.0, "the tabs moved {moved} px away from the pointer");
        r.show("BAREPAPR");
        let tab_y = r.cx.debug_bounds(tab).expect("tab").top();
        for key in ["LONGPAPR", "BAREPAPR", "MIDPAPER", "LONGPAPR"] {
            r.show(key);
            let y = r.section_y(section);
            assert!(y.abs() <= 1.0, "{section} of {key} is {y} px away from the top");
            assert_eq!(r.active_section(), section, "{key}");
            assert_eq!(r.cx.debug_bounds(tab).expect("tab").top(), tab_y, "the tabs moved for {key}");
        }
    }
}

#[gpui::test]
fn the_next_paper_starts_with_the_highlighted_section(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor-release");
    r.click("ip-tab-tags");

    // Nothing to scroll to below the tags, and a finger resting on the touchpad: the section stays.
    r.wheel(-60.0);
    r.wheel(0.0);
    r.show("MIDPAPER");
    assert!(r.section_y("tags").abs() <= 1.0);
    r.show("LONGPAPR");

    // The body moves by what the reader scrolled and not further, and the tabs stay where they are, also after
    // a click in the body.
    let before = r.scroll_y();
    let tab_y = r.cx.debug_bounds("ip-tab-tags").expect("tab").top();
    r.wheel(40.0);
    assert!((r.scroll_y() - (before - 40.0)).abs() <= 1.0, "{} after {before}", r.scroll_y());
    r.click("ip-scroll-body");
    assert_eq!(r.cx.debug_bounds("ip-tab-tags").expect("tab").top(), tab_y);
    // The empty space under the last section is gone once it is out of view.
    r.wheel(5000.0);
    r.wheel(-5000.0);
    assert!(r.section_y("tags") > 100.0, "{}", r.section_y("tags"));

    // After reading down through a long section, the next paper starts at the top of the same section.
    r.wheel(5000.0);
    r.wheel(-300.0);
    assert_eq!(r.active_section(), "info");
    assert!(r.section_y("info") < -200.0, "{}", r.section_y("info"));
    r.show("BAREPAPR");
    r.show("LONGPAPR");
    assert!(r.section_y("info").abs() <= 1.0, "{}", r.section_y("info"));

    // Scrolled on into the next section, that one is highlighted, and the next paper starts there.
    r.wheel(-(r.section_y("abstract") + 100.0));
    assert_eq!(r.active_section(), "abstract");
    r.show("MIDPAPER");
    assert!(r.section_y("abstract").abs() <= 1.0, "{}", r.section_y("abstract"));
    assert_eq!(r.active_section(), "abstract");
}

#[gpui::test]
fn a_section_opened_from_the_item_list_goes_to_the_top(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor-jump");
    r.state.update(r.cx, |s, cx| {
        s.pending_section_jump = Some(("LONGPAPR".into(), "tags".into()));
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(r.section_y("tags").abs() <= 1.0, "{}", r.section_y("tags"));
    assert_eq!(r.active_section(), "tags");
}

#[gpui::test]
fn the_top_part_keeps_its_size_for_the_next_papers(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-size-kept", 512.0, 820.0);
    {
        let db = r.fixture.open_db().expect("open db");
        let mut fields = Map::new();
        fields.insert("itemType".into(), json!("journalArticle"));
        fields.insert("title".into(), json!("Without a PDF"));
        let options = CreateItemOptions { key: Some("NOPDFPAP".to_owned()), now_iso: None };
        create_item(&db, &fields, Some(1), options).map_err(|e| e.to_string()).expect("create item");
    }
    r.state.update(r.cx, |s, cx| {
        s.reload_items_sync();
        cx.notify();
    });
    let size = |r: &Rig| {
        let expanded = r.cx.read(|cx| r.view.read(cx).test_is_header_expanded());
        (r.cx.read(|cx| r.view.read(cx).test_header_height()), expanded)
    };
    let next_and_back = |r: &mut Rig| {
        r.show("NOPDFPAP");
        r.show(CUSTOM_KEY);
    };
    assert_eq!(size(&r), (HEADER_DEFAULT_EXPANDED_H, true));

    r.click("ip-tab-notes");
    next_and_back(&mut r);
    assert_eq!(size(&r), (HEADER_DEFAULT_COMPACT_H, false), "small after a click on a tab");

    // The top part stays small when the reader scrolls.
    r.wheel(30.0);
    next_and_back(&mut r);
    assert_eq!(size(&r), (HEADER_DEFAULT_COMPACT_H, false), "small after scrolling");

    r.click("ip-header-preview-expand");
    let large = size(&r);
    assert!(large.0 > HEADER_DEFAULT_EXPANDED_H && large.1, "{large:?}");
    next_and_back(&mut r);
    assert_eq!(size(&r), large, "large after a click on the preview");

    // Made large by an edit on a paper without a preview, it is also large on the next one.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_reset_header_height(cx)));
    r.click("ip-tab-notes");
    r.show("NOPDFPAP");
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_expand_top_pane(cx)));
    r.show(CUSTOM_KEY);
    assert_eq!(size(&r), (HEADER_DEFAULT_EXPANDED_H, true), "large from a paper without a preview");
}

#[gpui::test]
fn the_body_follows_its_scrollbar_after_a_click_on_a_tab(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor-scrollbar");
    r.show("MIDPAPER");
    r.click("ip-tab-related");
    let strip = r.cx.read(|cx| r.view.read(cx).test_body_scrollbar_bounds()).expect("scrollbar");
    // The thumb is at the end of its strip.
    let mut at = point(strip.center().x, strip.bottom() - px(6.0));
    r.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    r.settle_window();
    let mut steps = Vec::new();
    for _ in 0..4 {
        let before = r.scroll_y();
        at.y -= px(10.0);
        r.cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::default());
        r.settle_window();
        r.settle_window();
        steps.push(before - r.scroll_y());
    }
    assert!(steps[0] > 1.0, "{steps:?}");
    assert!(steps.iter().all(|s| (s - steps[0]).abs() <= 1.0), "the same way for each 10 px: {steps:?}");

    // Released at the top, outside the scrolling part: the empty space under the last section is gone.
    r.cx.simulate_mouse_move(point(at.x, strip.top()), Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    r.cx.simulate_mouse_up(point(at.x, px(5.0)), MouseButton::Left, Modifiers::default());
    let end = |r: &mut Rig| {
        for _ in 0..4 {
            r.settle_window();
        }
        r.cx.read(|cx| r.view.read(cx).test_body_max_scroll_y())
    };
    let released = end(&mut r);
    r.wheel(-1.0);
    let scrolled = end(&mut r);
    assert!((released - scrolled).abs() <= 1.0, "{released} {scrolled}");
}

#[gpui::test]
fn a_menu_command_does_not_change_the_top_part_of_the_next_papers(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "header-size-menu-command");
    let size = |r: &Rig| {
        let expanded = r.cx.read(|cx| r.view.read(cx).test_is_header_expanded());
        (r.cx.read(|cx| r.view.read(cx).test_header_height()), expanded)
    };
    r.state.update(r.cx, |s, cx| {
        s.itempane_header_mode = ItemPaneHeaderMode::Compact;
        cx.notify();
    });
    r.show("BAREPAPR");
    // As after "Duplicate Item": the title is opened for editing.
    r.state.update(r.cx, |s, cx| {
        s.pending_title_edit = Some("BAREPAPR".into());
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(size(&r).1, "large while the title is edited");
    r.show("MIDPAPER");
    assert_eq!(size(&r), (HEADER_DEFAULT_COMPACT_H, false));
}

#[gpui::test]
fn moving_a_section_does_not_scroll_the_body(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor-reorder");
    assert_eq!(r.active_section(), "info");
    assert_eq!(r.scroll_y(), 0.0);
    r.state.update(r.cx, |s, cx| {
        s.apply_section_move(zn_ui_state::ItemSection::Info, zn_ui_state::SectionMove::Down, cx);
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(r.section_y("info") > 1.0, "{}", r.section_y("info"));
    assert_eq!(r.scroll_y(), 0.0);
    assert_eq!(r.active_section(), "abstract");
}

#[gpui::test]
fn selecting_a_short_paper_with_a_detached_active_section_shows_top(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor-detached-short");
    r.click("ip-tab-tags");
    assert_eq!(r.active_section(), "tags");
    assert!(r.scroll_y() > 0.0);

    r.state.update(r.cx, |s, cx| {
        s.detached_sections.push(zn_ui_state::ItemSection::Tags);
        s.detached_sections.push(zn_ui_state::ItemSection::Notes);
        s.detached_sections.push(zn_ui_state::ItemSection::Collections);
        s.detached_sections.push(zn_ui_state::ItemSection::Related);
        let idx = s.items.iter().position(|it| it.key == "BAREPAPR").expect("item is listed");
        s.select_item("BAREPAPR".to_owned(), idx, false, false, cx);
    });
    for _ in 0..8 {
        r.settle_window();
    }
    assert_eq!(r.scroll_y(), 0.0);
    assert!(r.section_y("info").abs() <= 1.0, "{}", r.section_y("info"));
    assert_eq!(r.active_section(), "info");
    // No empty space is left below the last section: the first section never has any.
    let height = r.cx.read(|cx| r.view.read(cx).test_body_max_scroll_y());
    r.click("ip-tab-info");
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_body_max_scroll_y()), height);
}

#[gpui::test]
fn releasing_scrollbar_outside_window_shrinks_tail_space(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "section-anchor-scrollbar-release-move");
    r.show("MIDPAPER");
    r.click("ip-tab-related");
    let strip = r.cx.read(|cx| r.view.read(cx).test_body_scrollbar_bounds()).expect("scrollbar");
    let from = point(strip.center().x, strip.bottom() - px(6.0));
    r.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    r.settle_window();
    let top = point(strip.center().x, strip.top());
    r.cx.simulate_mouse_move(top, Some(MouseButton::Left), Modifiers::default());
    r.settle_window();
    // Simulate pointer returning with left button already released outside the window.
    r.cx.simulate_mouse_move(top, None, Modifiers::default());
    let end = |r: &mut Rig| {
        for _ in 0..4 {
            r.settle_window();
        }
        r.cx.read(|cx| r.view.read(cx).test_body_max_scroll_y())
    };
    let released = end(&mut r);
    r.wheel(-1.0);
    let scrolled = end(&mut r);
    assert!((released - scrolled).abs() <= 1.0, "{released} {scrolled}");
}

#[gpui::test]
fn changing_header_mode_with_an_item_switch_clears_kept_header(cx: &mut TestAppContext) {
    let mut r = uneven_papers_rig(cx, "header-mode-switch-with-item");
    r.state.update(r.cx, |s, cx| {
        s.itempane_header_mode = ItemPaneHeaderMode::Expanded;
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    let from = r.cx.debug_bounds("ip-header-splitter").expect("splitter").center();
    let to = point(from.x, from.y + px(400.0));
    r.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    r.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    r.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));

    r.state.update(r.cx, |s, cx| {
        s.itempane_header_mode = ItemPaneHeaderMode::Compact;
        let idx = s.items.iter().position(|it| it.key == "MIDPAPER").expect("item is listed");
        s.select_item("MIDPAPER".to_owned(), idx, false, false, cx);
    });
    for _ in 0..8 {
        r.settle_window();
    }
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_height()), HEADER_DEFAULT_COMPACT_H);
}

#[gpui::test]
fn expanding_preview_in_a_short_pane_does_not_save_a_height(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-short-pane-expand", 512.0, 460.0);
    r.state.update(r.cx, |s, cx| {
        s.itempane_header_mode = ItemPaneHeaderMode::Compact;
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(r.cx.read(|cx| r.view.read(cx).test_pane_size().1) < 464.0);
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    r.click("ip-header-preview-expand");
    for _ in 0..8 {
        r.settle_window();
    }
    assert_eq!(r.cx.read(|cx| r.state.read(cx).itempane_header_height), None);
    let saved = AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("open library");
    assert_eq!(saved.itempane_header_height, None);
}

#[gpui::test]
fn out_of_range_saved_header_height_is_clamped_on_load(cx: &mut TestAppContext) {
    let _ = cx;
    let fixture = TempLibraryFixture::empty("header-height-clamp").expect("empty fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let prefs_file = zn_ui_state::backend::prefs_path().expect("prefs path");
    if let Some(parent) = prefs_file.parent() {
        fs::create_dir_all(parent).expect("create prefs dir");
    }
    for raw in [-500.0_f32, 10.0_f32] {
        fs::write(&prefs_file, format!("{{\"itempane_header_height\": {raw}}}")).expect("write prefs");
        let state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open library");
        assert_eq!(state.itempane_header_height, Some(HEADER_MIN_H), "raw={raw}");
        state.save_prefs_now();
        let persisted: Value = serde_json::from_str(&fs::read_to_string(&prefs_file).expect("read prefs")).expect("parse prefs");
        assert_eq!(persisted["itempane_header_height"].as_f64(), Some(HEADER_MIN_H as f64), "raw={raw}");
    }
}

#[gpui::test]
fn a_chosen_height_changes_only_when_the_reader_changes_it(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-dragged-height", 512.0, 1100.0);
    let size = |r: &Rig| {
        let expanded = r.cx.read(|cx| r.view.read(cx).test_is_header_expanded());
        (r.cx.read(|cx| r.view.read(cx).test_header_height()), expanded)
    };
    let drag = |r: &mut Rig, dy: f32| {
        let from = r.cx.debug_bounds("ip-header-splitter").expect("splitter").center();
        let to = point(from.x, from.y + px(dy));
        r.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        r.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        r.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        for _ in 0..4 {
            r.settle_window();
        }
    };
    let saved = |r: &Rig| {
        let state = AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("open library");
        state.itempane_header_height
    };

    drag(&mut r, 400.0);
    let tall = size(&r);
    assert!(tall.0 > 700.0 && tall.1, "{tall:?}");
    let drawn = f32::from(r.cx.debug_bounds("ip-header").expect("ip-header").size.height);
    assert!((drawn - tall.0).abs() <= 1.0, "drawn {drawn} px high");

    r.click("ip-scroll-body");
    assert_eq!(size(&r), tall, "after a click below");
    r.click("ip-tab-notes");
    assert_eq!(size(&r), tall, "after a click on a tab");
    assert!(r.section_y("notes").abs() <= 1.0, "{}", r.section_y("notes"));
    let v = r.view.clone();
    r.cx.update(|window, cx| v.update(cx, |v, cx| v.test_begin_field_edit("volume", "12", window, cx)));
    r.settle_window();
    assert_eq!(size(&r), tall, "while editing below");
    assert_eq!(saved(&r), Some(tall.0));

    // The button on the preview makes it small, and then large enough for the whole first page and not more.
    r.click("ip-header-preview-expand");
    assert_eq!(size(&r), (HEADER_DEFAULT_COMPACT_H, false));
    assert_eq!(saved(&r), Some(HEADER_DEFAULT_COMPACT_H));
    r.click("ip-header-preview-expand");
    let page = size(&r);
    let stage = r.cx.debug_bounds("ip-header-preview-scroll").expect("preview").size;
    let page_h = (f32::from(stage.width) - 30.0) * 792.0 / 612.0;
    let room = f32::from(stage.height) - page_h;
    assert!((0.0..50.0).contains(&room), "{room} px more than the page needs, {stage:?}");
    assert_eq!(saved(&r), Some(page.0));
    r.click("ip-scroll-body");
    assert_eq!(size(&r), page, "after a click below, once large again");

    // In a lower window it takes what there is, and leaves room for the tabs and a section.
    r.resize_window(512.0, 700.0);
    let tabs = r.cx.debug_bounds("ip-section-tabs").expect("tabs");
    assert!(f32::from(tabs.bottom()) <= 650.0, "{tabs:?}");
    r.resize_window(512.0, 1100.0);
    assert_eq!(size(&r), page);

    // The usual pane width on a 1440 x 900 screen: the whole page still fits.
    r.resize_window(389.0, 780.0);
    r.click("ip-header-preview-expand");
    r.click("ip-header-preview-expand");
    let stage = r.cx.debug_bounds("ip-header-preview-scroll").expect("preview").size;
    let page_h = (f32::from(stage.width) - 30.0) * 792.0 / 612.0;
    assert!(f32::from(stage.height) >= page_h, "{stage:?} for a page {page_h} px high");
    r.resize_window(512.0, 1100.0);
    r.click("ip-header-preview-expand");
    r.click("ip-header-preview-expand");
    assert_eq!(size(&r), page);

    // A small height stays too, also when the title above is clicked.
    drag(&mut r, 170.0 - page.0);
    let small = size(&r);
    assert!((small.0 - 170.0).abs() <= 2.0 && !small.1, "{small:?}");
    r.click("ip-header-title");
    r.click("ip-scroll-body");
    assert_eq!(size(&r), small);

    // The next start of Zinc uses the saved height.
    assert_eq!(saved(&r), Some(small.0));
    let state = r.state.clone();
    let next = r.cx.update(|_, cx| cx.new(|cx| ItemPaneView::new(state, cx)));
    assert_eq!(r.cx.read(|cx| next.read(cx).test_header_height()), small.0);

    // "Reset layout" and a double-click on the splitter give it up.
    r.state.update(r.cx, |s, cx| {
        s.itempane_header_height = None;
        cx.notify();
    });
    r.settle_window();
    assert_eq!(size(&r), (HEADER_DEFAULT_EXPANDED_H, true));
    drag(&mut r, 100.0);
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_reset_header_height(cx)));
    r.settle_window();
    assert_eq!(size(&r), (HEADER_DEFAULT_EXPANDED_H, true));
    assert_eq!(saved(&r), None);
}

#[gpui::test]
fn the_preview_shows_its_buttons_under_the_pointer_and_opens_with_a_double_click(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-preview-buttons", 512.0, 1100.0);
    let drawn = |r: &mut Rig| r.cx.debug_bounds("ip-header-preview-expand").is_some();
    let tabs = |r: &Rig| r.cx.read(|cx| r.state.read(cx).reader_tabs.len());
    // A chosen height, so that a click below does not make the preview small.
    r.click("ip-header-preview-fit");
    let below = r.cx.debug_bounds("ip-scroll-body").expect("body").center();
    let page = r.cx.debug_bounds("ip-header-preview").expect("preview").center();
    r.cx.simulate_mouse_move(below, None, Modifiers::default());
    r.settle_window();
    assert!(!drawn(&mut r));
    assert!(r.cx.debug_bounds("ip-header-preview-next").is_none());

    // The same for the small preview: the button makes it small and large again.
    for expanded in [false, true] {
        r.hover_preview();
        assert!(drawn(&mut r));
        r.cx.simulate_mouse_move(below, None, Modifiers::default());
        r.settle_window();
        assert!(!drawn(&mut r));
        r.click("ip-header-preview-expand");
        assert_eq!(r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()), expanded);
    }
    r.cx.simulate_mouse_move(below, None, Modifiers::default());
    r.settle_window();

    // A tap comes without a mouse move. It shows the buttons, and a tap elsewhere hides them.
    r.cx.simulate_click(page, Modifiers::default());
    r.settle_window();
    assert!(drawn(&mut r));
    r.cx.simulate_click(below, Modifiers::default());
    r.settle_window();
    r.settle_window();
    assert!(!drawn(&mut r));
    assert_eq!(tabs(&r), 0, "one click does not open the PDF");

    // A double-click or a double tap opens it, also from the small preview, which keeps its size.
    r.click("ip-header-preview-expand");
    let small = r.cx.debug_bounds("ip-header-preview").expect("preview").center();
    r.double_click(small);
    r.settle_window();
    assert_eq!(tabs(&r), 1);
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
}

#[gpui::test]
fn the_fit_button_gives_the_page_the_height_it_needs(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-preview-fit", 512.0, 1100.0);
    let height = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_header_height());
    let fit = |r: &mut Rig| {
        r.hover_preview();
        r.cx.debug_bounds("ip-header-preview-fit").is_some()
    };
    let drag = |r: &mut Rig, dy: f32| {
        let from = r.cx.debug_bounds("ip-header-splitter").expect("splitter").center();
        let to = point(from.x, from.y + px(dy));
        r.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        r.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        r.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        for _ in 0..4 {
            r.settle_window();
        }
    };

    // Too low: the page is cut off.
    assert!(fit(&mut r));
    r.click("ip-header-preview-fit");
    let fitted = height(&r);
    let stage = r.cx.debug_bounds("ip-header-preview-scroll").expect("preview").size;
    let page_h = (f32::from(stage.width) - 30.0) * 792.0 / 612.0;
    let room = f32::from(stage.height) - page_h;
    assert!((0.0..50.0).contains(&room), "{room} px more than the page needs, {stage:?}");
    assert!(!fit(&mut r), "nothing to do");

    // Too high.
    drag(&mut r, 80.0);
    assert!(height(&r) > fitted + 60.0, "{}", height(&r));
    assert!(fit(&mut r));
    r.click("ip-header-preview-fit");
    assert_eq!(height(&r), fitted);
    let saved = AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("open library");
    assert_eq!(saved.itempane_header_height, Some(fitted));

    // The window has no more room.
    r.resize_window(512.0, 650.0);
    assert!(height(&r) < fitted);
    assert!(!fit(&mut r));
}

#[gpui::test]
fn two_pages_side_by_side_need_about_half_the_height(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-two-pages", 512.0, 1100.0);
    let height = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_header_height());
    let page = |r: &mut Rig, i: usize| {
        let name: &'static str = ["ip-header-preview-page-0", "ip-header-preview-page-1", "ip-header-preview-page-2"][i];
        r.cx.debug_bounds(name)
    };
    let row = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_header_preview_row());
    r.click("ip-header-preview-fit");
    let (one_high, one) = (height(&r), page(&mut r, 0).expect("page 1").size);

    r.click("ip-header-preview-two-pages");
    let (left, right) = (page(&mut r, 0).expect("page 1"), page(&mut r, 1).expect("page 2"));
    assert_eq!(left.top(), right.top());
    assert!(right.left() > left.right());
    let stage = r.cx.debug_bounds("ip-header-preview-scroll").expect("preview");
    assert!(right.right() < stage.right() && left.bottom() < stage.bottom(), "both pages fit");
    let saved_height = f32::from(one.height - left.size.height);
    assert!((one_high - height(&r) - saved_height).abs() < 2.0, "the preview is lower by {saved_height}");

    let room = f32::from(stage.size.height - left.size.height);
    assert!((0.0..50.0).contains(&room), "{room} px more than the two pages need");

    // After the splitter was moved, the fit button gives the two pages their height again.
    let two_high = height(&r);
    let from = r.cx.debug_bounds("ip-header-splitter").expect("splitter").center();
    let to = point(from.x, from.y + px(120.0));
    r.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    r.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    r.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    for _ in 0..4 {
        r.settle_window();
    }
    assert!(height(&r) > two_high + 100.0);
    r.click("ip-header-preview-fit");
    assert_eq!(height(&r), two_high);

    // An arrow turns two pages.
    r.click("ip-header-preview-next");
    assert_eq!(row(&r), 1);
    let third = page(&mut r, 2).expect("page 3");
    assert!((f32::from(third.top() - stage.top()) - 10.0).abs() < 2.0, "{third:?} in {stage:?}");

    // It is remembered, and the small preview still shows one page.
    let saved = AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("open library");
    assert!(saved.two_page_preview && !saved.two_page_files_preview, "only at the top");
    r.click("ip-header-preview-expand");
    r.hover_preview();
    assert!(r.cx.debug_bounds("ip-header-preview-two-pages").is_none());

    // Back to one page: page 3, the first one in view, stays in view.
    r.click("ip-header-preview-expand");
    assert_eq!(row(&r), 1);
    r.click("ip-header-preview-two-pages");
    assert_eq!(row(&r), 2);
    assert_eq!(height(&r), one_high);
}

#[gpui::test]
fn the_page_in_view_stays_when_the_preview_gets_large_or_small(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-two-pages-sizes", 512.0, 1100.0);
    // The row in view, and how far the preview is from the top of that row.
    let place = |r: &Rig| {
        r.cx.read(|cx| {
            let view = r.view.read(cx);
            let row = view.test_header_preview_row();
            let top = view.test_header_preview_row_top(row, cx).expect("a row");
            (row, (view.test_header_preview_scroll_y() - top).abs() < 1.0)
        })
    };
    r.click("ip-header-preview-two-pages");
    r.click("ip-header-preview-next");
    assert_eq!(place(&r), (1, true), "pages 3 and 4");
    r.click("ip-header-preview-expand");
    assert_eq!(place(&r), (2, true), "page 3");
    r.click("ip-header-preview-expand");
    for _ in 0..4 {
        r.settle_window();
    }
    assert_eq!(place(&r), (1, true), "pages 3 and 4");

    // A window so low that only the small preview fits.
    r.resize_window(512.0, 400.0);
    for _ in 0..4 {
        r.settle_window();
    }
    r.hover_preview();
    assert!(r.cx.debug_bounds("ip-header-preview-two-pages").is_none());
    assert_eq!(place(&r), (2, true), "page 3");
}

#[gpui::test]
fn a_click_on_the_card_of_a_missing_pdf_does_not_change_the_height(cx: &mut TestAppContext) {
    let mut r = pdf_item_rig(cx, "header-missing-pdf", 512.0, 1100.0, false);
    let expanded = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_is_header_expanded());
    r.click("ip-scroll-body");
    assert!(!expanded(&r));
    // Otherwise the card moves before the second click of a double-click.
    r.click("ip-header-preview");
    assert!(!expanded(&r));
    assert_eq!(r.cx.read(|cx| r.state.read(cx).itempane_header_height), None);
}

#[gpui::test]
fn a_click_on_the_splitter_does_not_choose_a_height(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-splitter-click", 512.0, 1100.0);
    let at = r.cx.debug_bounds("ip-header-splitter").expect("splitter").center();
    let chosen = |r: &Rig| r.cx.read(|cx| r.state.read(cx).itempane_header_height);
    for (dy, is_chosen) in [(0.0, false), (1.0, false), (40.0, true)] {
        let to = point(at.x, at.y + px(dy));
        r.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        r.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        r.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        r.settle_window();
        assert_eq!(chosen(&r).is_some(), is_chosen, "moved by {dy} px");
    }
}

#[gpui::test]
fn the_page_is_not_fitted_while_the_title_is_edited(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-fit-title-edit", 512.0, 1100.0);
    let height = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_header_height());
    let v = r.view.clone();
    r.cx.update(|window, cx| v.update(cx, |v, cx| v.test_begin_field_edit("header:title", "Title", window, cx)));
    for _ in 0..4 {
        r.settle_window();
    }
    r.hover_preview();
    assert!(r.cx.debug_bounds("ip-header-preview-fit").is_none());
    let before = height(&r);
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_expand_preview(cx)));
    for _ in 0..6 {
        r.settle_window();
    }
    assert_eq!(r.cx.read(|cx| r.state.read(cx).editing_field.clone()).as_deref(), Some("header:title"));
    assert!(height(&r) <= before.max(HEADER_DEFAULT_EXPANDED_H) + 1.0, "{} after {before}", height(&r));
}

#[gpui::test]
fn a_reset_ends_a_fit_that_has_not_finished(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-fit-reset", 512.0, 1100.0);
    let v = r.view.clone();
    r.cx.update(|window, cx| v.update(cx, |v, cx| v.test_begin_field_edit("header:title", "Title", window, cx)));
    for _ in 0..4 {
        r.settle_window();
    }
    // The fit waits for the end of the edit.
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_expand_preview(cx)));
    for _ in 0..6 {
        r.settle_window();
    }
    r.state.update(r.cx, |s, cx| {
        s.itempane_header_height = None;
        cx.notify();
    });
    r.settle_window();
    r.state.update(r.cx, |s, cx| {
        s.editing_field = None;
        cx.notify();
    });
    for _ in 0..6 {
        r.settle_window();
    }
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_header_height()), HEADER_DEFAULT_EXPANDED_H);
    assert_eq!(r.cx.read(|cx| r.state.read(cx).itempane_header_height), None);
}

#[gpui::test]
fn the_buttons_beside_the_small_preview_stay_in_place(cx: &mut TestAppContext) {
    let mut r = open_pdf_item_rig(cx, "header-pinned-buttons", 390.0, 1100.0);
    r.click("ip-header-preview-expand");
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
    let header = |r: &mut Rig| r.cx.debug_bounds("ip-header").expect("header");
    let buttons = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_action_row_bounds());
    let overflow = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_header_max_scroll_y());
    let set = |r: &mut Rig, title: &str, authors: usize| {
        let creators: Vec<_> = (0..authors)
            .map(|i| json!({ "creatorType": "author", "firstName": "Christopher", "lastName": format!("Chamberland{i}") }))
            .collect();
        let db = r.fixture.open_db().expect("open db");
        db.execute(
            "UPDATE items SET title = ?1, data = json_set(data, '$.title', ?1, '$.creators', json(?2)) WHERE key = ?3",
            &[
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(serde_json::to_string(&creators).unwrap()),
                SqlValue::Text(CUSTOM_KEY.to_owned()),
            ],
        )
        .expect("update item");
        drop(db);
        r.state.update(r.cx, |s, cx| {
            s.load_selected_detail_sync();
            cx.notify();
        });
        for _ in 0..4 {
            r.settle_window();
        }
    };

    set(&mut r, "Short", 1);
    let (short_header, short_buttons) = (header(&mut r), buttons(&r));
    assert!(short_buttons.len() >= 3, "{short_buttons:?}");

    // Many authors: the "+N more" pill needs a line, and the text still fits.
    let title = "Building a Fault-Tolerant Quantum Computer Using Concatenated Cat Codes and More";
    set(&mut r, title, 16);
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_rendered_header_more_label()).as_deref(), Some("+10 more"));
    assert_eq!(overflow(&r), 0.0);
    assert_eq!((header(&mut r), buttons(&r)), (short_header, short_buttons.clone()));

    // Lower, some of the text no longer fits. Only the text scrolls, and the buttons stay at the bottom.
    let below = short_header.bottom() - short_buttons[0].bottom();
    let mut scrolled = false;
    for _ in 0..8 {
        let from = r.cx.debug_bounds("ip-header-splitter").expect("splitter").center();
        let to = point(from.x, from.y - px(8.0));
        r.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        r.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        r.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        for _ in 0..4 {
            r.settle_window();
        }
        scrolled |= overflow(&r) > 0.0;
        // Below 190 px, the layout has 2 px less below the buttons.
        let now = header(&mut r).bottom() - buttons(&r)[0].bottom();
        assert!(now == below || now == below - px(2.), "{now:?}, {below:?}");
    }
    assert!(scrolled);
}

#[gpui::test]
fn the_card_of_a_web_address_opens_with_a_double_click(cx: &mut TestAppContext) {
    let mut r = pdf_item_rig(cx, "header-link-card", 512.0, 1100.0, false);
    let db = r.fixture.open_db().expect("open db");
    db.execute("DELETE FROM items WHERE parent_key = ?1", &[SqlValue::Text(CUSTOM_KEY.to_owned())]).expect("no PDF");
    drop(db);
    r.state.update(r.cx, |s, cx| {
        s.load_selected_detail_sync();
        cx.notify();
    });
    for _ in 0..4 {
        r.settle_window();
    }
    // Without this, the test opens the browser of the computer it runs on.
    let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = opened.clone();
    r.state.update(r.cx, |s, _| {
        s.extra.url_open_hook = Some(std::sync::Arc::new(move |url: &str| {
            log.lock().unwrap().push(url.to_owned());
            Ok(())
        }));
    });
    let card = r.cx.debug_bounds("ip-header-preview").expect("card").center();
    r.cx.simulate_click(card, Modifiers::default());
    assert!(opened.lock().unwrap().is_empty());
    r.double_click(card);
    assert_eq!(*opened.lock().unwrap(), ["https://doi.org/10.1097/TXD.0000000000001907"]);
}

#[gpui::test]
fn the_numbers_on_the_section_tabs_do_not_move_the_icons(cx: &mut TestAppContext) {
    const ICONS: [&str; 7] = [
        "ip-tab-icon-info", "ip-tab-icon-abstract", "ip-tab-icon-notes", "ip-tab-icon-attachments",
        "ip-tab-icon-collections", "ip-tab-icon-tags", "ip-tab-icon-related",
    ];
    let mut r = open_pdf_item_rig(cx, "header-tab-numbers", 390.0, 1100.0);
    let icons = |r: &mut Rig| {
        // Icons only, and with labels.
        [390.0, 480.0].map(|width| {
            r.resize_window(width, 1100.0);
            for _ in 0..4 {
                r.settle_window();
            }
            let last = r.cx.debug_bounds("ip-tab-related").expect("last tab");
            assert!(last.right() <= px(width), "{last:?} in {width}");
            ICONS.map(|icon| r.cx.debug_bounds(icon).expect("icon"))
        })
    };
    let without = icons(&mut r);
    let db = r.fixture.open_db().expect("open db");
    let tags: Vec<_> = (0..12).map(|i| format!("tag {i}")).collect();
    zn_db::db::tags::add_tags(&db, CUSTOM_KEY, &tags).expect("add tags");
    drop(db);
    r.state.update(r.cx, |s, cx| {
        s.load_selected_detail_sync();
        cx.notify();
    });
    let with = icons(&mut r);
    assert!(r.cx.debug_bounds("ip-tab-count-tags").expect("the number").size.width > px(5.));
    assert_eq!(without, with);
}

#[gpui::test]
fn a_double_click_on_the_small_file_card_opens_the_file(cx: &mut TestAppContext) {
    let mut r = pdf_item_rig(cx, "header-small-card", 512.0, 1100.0, false);
    for (x, y) in [(0.1, 0.1), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9)] {
        r.state.update(r.cx, |s, cx| {
            s.itempane_header_mode = ItemPaneHeaderMode::Compact;
            cx.notify();
        });
        let v = r.view.clone();
        r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_compact_top_pane(cx)));
        for _ in 0..4 {
            r.settle_window();
        }
        assert!(!r.cx.read(|cx| r.view.read(cx).test_is_header_expanded()));
        let card = r.cx.debug_bounds("ip-header-preview").expect("card");
        let at = point(card.left() + card.size.width * x, card.top() + card.size.height * y);
        let asked = |r: &Rig| r.cx.read(|cx| (r.state.read(cx).reader_tabs.len(), r.state.read(cx).toasts.len()));
        let before = asked(&r);
        for click_count in 1..=2 {
            let (button, modifiers) = (MouseButton::Left, Modifiers::default());
            r.cx.simulate_event(MouseDownEvent { position: at, modifiers, button, click_count, first_mouse: false });
            r.cx.simulate_event(MouseUpEvent { position: at, modifiers, button, click_count });
            r.settle_window();
            r.settle_window();
        }
        assert_ne!(asked(&r), before, "at {x}, {y} of {card:?}, then {:?}", r.cx.debug_bounds("ip-header-preview"));
        r.state.update(r.cx, |s, _| {
            s.reader_tabs.clear();
            s.toasts.clear();
        });
    }
}
