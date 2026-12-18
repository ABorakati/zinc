//! Headless end-to-end tests for item pane header layout, scroll-spy section tabs,
//! "+N more" author expansion, and drag-to-reorder creator rows.
//!
//! All tests run against isolated throwaway SQLite libraries (`TempLibraryFixture`) and
//! never touch `data/library.sqlite`.

use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Entity, IntoElement, Pixels, TestAppContext, VisualTestContext, point,
    px, size,
};
use serde_json::{Map, Value, json};
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::AppState;
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture, seed_keys};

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
    let notes_y = r
        .cx
        .read(|cx| r.view.read(cx).test_section_top_offset(2))
        .expect("Notes section bounds were measured");
    assert!(abstract_y > 50.0, "Abstract sits below Info: {abstract_y}");
    assert!(notes_y > abstract_y, "Notes sits below Abstract: {notes_y} vs {abstract_y}");

    // Scroll to Abstract -> tab follows to "abstract".
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(abstract_y));
    r.redraw();
    assert_eq!(r.active_section(), "abstract");

    // Scroll to Notes -> tab follows to "notes".
    r.cx.read(|cx| r.view.read(cx).test_scroll_body(notes_y));
    r.redraw();
    assert_eq!(r.active_section(), "notes");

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
