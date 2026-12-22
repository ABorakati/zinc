//! Headless UI tests for the active tag filter bar under the item list toolbar and the
//! updated Tags pane selection state. Every test uses a throwaway library (`TempLibraryFixture`)
//! and never touches `data/library.sqlite`.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, ParentElement, Render, Styled,
    TestAppContext, VisualTestContext, Window, div, point, px, size,
};
use serde_json::json;
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_db::db::tags::{add_tags, set_tag_colors};
use zn_ui_chrome::SidebarView;
use zn_ui_list::{
    ItemsPaneView, TAG_FILTER_CHIP_MAX_W, fit_tag_filter_bar, tag_filter_bar_inner_width,
};
use zn_ui_state::{AppState, CardDensity, GroupBy, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn put_item(db: &dyn SqlBackend, key: &str, title: &str) {
    let mut map = json!({ "itemType": "journalArticle", "title": title })
        .as_object()
        .cloned()
        .unwrap_or_default();
    map.insert("itemType".into(), json!("journalArticle"));
    create_item(
        db,
        &map,
        Some(1),
        CreateItemOptions {
            key: Some(key.to_owned()),
            now_iso: None,
        },
    )
    .map_err(|e| e.to_string())
    .expect("create item");
}

fn tagged_fixture(label: &str, extra_tags: &[&str]) -> TempLibraryFixture {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    {
        let db = fixture.open_db().expect("db");
        let db: &dyn SqlBackend = &db;
        put_item(db, "ITEM0001", "Alpha and Beta paper");
        put_item(db, "ITEM0002", "Beta only paper");
        let mut item1_tags = vec!["Alpha".to_owned(), "Beta".to_owned()];
        item1_tags.extend(extra_tags.iter().map(|t| (*t).to_owned()));
        add_tags(db, "ITEM0001", &item1_tags).expect("add tags to item 1");
        add_tags(db, "ITEM0002", &["Beta".to_owned()]).expect("add tags to item 2");
        set_tag_colors(db, &json!([{ "name": "Alpha", "color": "#2b5fa8" }]))
            .expect("set tag color");
    }
    fixture
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    list: Entity<ItemsPaneView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_rig<'a>(cx: &'a mut TestAppContext, label: &str, extra_tags: &[&str]) -> Rig<'a> {
    let fixture = tagged_fixture(label, extra_tags);
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.tags_section_open = true;
    app.group_by = GroupBy::None;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));
    Rig {
        cx: vcx,
        list,
        state,
        _fixture: fixture,
        _env: env,
    }
}

impl Rig<'_> {
    fn draw_list(&mut self, width: f32, height: f32) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
        for _ in 0..2 {
            let list = self.list.clone();
            self.cx.draw(
                point(px(0.), px(0.)),
                size(px(width), px(height)),
                move |_, _| list.into_element(),
            );
            self.cx.run_until_parked();
        }
    }
}

/// Side-by-side root view matching the real app so SidebarView and ItemsPaneView render and
/// receive clicks in the same frame without one root view painting over the other.
struct SplitTestView {
    sidebar: Entity<SidebarView>,
    list: Entity<ItemsPaneView>,
}

impl Render for SplitTestView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(260.))
                    .h_full()
                    .overflow_hidden()
                    .child(self.sidebar.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(self.list.clone()),
            )
    }
}

#[gpui::test]
fn no_bar_without_tag_filter_in_cards_and_table_views(cx: &mut TestAppContext) {
    let mut r = open_rig(cx, "tag-bar-empty", &[]);

    for (mode, density) in [
        (ViewMode::Cards, CardDensity::Comfortable),
        (ViewMode::Cards, CardDensity::Compact),
        (ViewMode::Table, CardDensity::Comfortable),
        (ViewMode::Table, CardDensity::Compact),
    ] {
        r.state.update(r.cx, |st, cx| {
            st.view_mode = mode;
            st.card_density = density;
            cx.notify();
        });
        r.draw_list(900.0, 700.0);
        assert!(
            r.cx.debug_bounds("tag-filter-bar").is_none(),
            "filter bar must stay hidden when tag_filter is empty ({mode:?}, {density:?})"
        );
    }
}

#[gpui::test]
fn selecting_two_tags_shows_chips_removing_one_keeps_the_other_and_clear_hides_bar(
    cx: &mut TestAppContext,
) {
    let mut r = open_rig(cx, "tag-bar-select-remove-clear", &[]);

    r.state.update(r.cx, |st, cx| {
        st.toggle_tag_filter("Alpha", cx);
        st.toggle_tag_filter("Beta", cx);
    });

    // Bar and both chips appear in both Card and Table views and both densities.
    for (mode, density) in [
        (ViewMode::Cards, CardDensity::Comfortable),
        (ViewMode::Cards, CardDensity::Compact),
        (ViewMode::Table, CardDensity::Comfortable),
        (ViewMode::Table, CardDensity::Compact),
    ] {
        r.state.update(r.cx, |st, cx| {
            st.view_mode = mode;
            st.card_density = density;
            cx.notify();
        });
        r.draw_list(900.0, 700.0);
        assert!(
            r.cx.debug_bounds("tag-filter-bar").is_some(),
            "filter bar visible ({mode:?}, {density:?})"
        );
        assert!(
            r.cx.debug_bounds("tag-filter-chip-0").is_some(),
            "first tag chip visible ({mode:?}, {density:?})"
        );
        assert!(
            r.cx.debug_bounds("tag-filter-chip-1").is_some(),
            "second tag chip visible ({mode:?}, {density:?})"
        );
        assert!(
            r.cx.debug_bounds("tag-filter-clear").is_some(),
            "Clear button visible ({mode:?}, {density:?})"
        );
    }

    // Clicking the x on the first chip removes only "Alpha", leaving "Beta".
    let remove_0 = r
        .cx
        .debug_bounds("tag-filter-chip-remove-0")
        .expect("first chip remove button rendered");
    r.cx.simulate_click(remove_0.center(), Modifiers::default());
    r.draw_list(900.0, 700.0);

    let remaining = r.cx.read(|cx| r.state.read(cx).tag_filter.clone());
    assert_eq!(remaining, vec!["Beta".to_owned()]);
    assert!(r.cx.debug_bounds("tag-filter-bar").is_some());
    assert!(r.cx.debug_bounds("tag-filter-chip-0").is_some());
    assert!(
        r.cx.debug_bounds("tag-filter-chip-1").is_none(),
        "second chip removed after dismissing Alpha"
    );

    // Clicking Clear removes all remaining tags and hides the bar.
    let clear = r
        .cx
        .debug_bounds("tag-filter-clear")
        .expect("Clear button rendered");
    r.cx.simulate_click(clear.center(), Modifiers::default());
    r.draw_list(900.0, 700.0);

    assert!(r.cx.read(|cx| r.state.read(cx).tag_filter.is_empty()));
    assert!(
        r.cx.debug_bounds("tag-filter-bar").is_none(),
        "bar hides once Clear empties tag_filter"
    );
}

#[gpui::test]
fn narrow_list_wraps_at_most_two_lines_and_more_chip_opens_tags_pane_without_clearing(
    cx: &mut TestAppContext,
) {
    let extra = [
        "very-long-tag-name-that-must-truncate-with-ellipsis-in-a-narrow-list",
        "Methodology",
        "Cardiology",
        "Machine Learning",
        "Epidemiology",
        "Neuroscience",
    ];
    let mut r = open_rig(cx, "tag-bar-narrow-collapse", &extra);

    r.state.update(r.cx, |st, cx| {
        st.toggle_tag_filter(extra[0], cx);
        st.toggle_tag_filter("Alpha", cx);
        st.toggle_tag_filter("Beta", cx);
        for t in &extra[1..] {
            st.toggle_tag_filter(t, cx);
        }
        st.left_open = false;
        st.tags_section_open = false;
        cx.notify();
    });

    let pane_w = 320.0;
    r.draw_list(pane_w, 700.0);

    let bar = r
        .cx
        .debug_bounds("tag-filter-bar")
        .expect("filter bar rendered");
    assert!(
        f32::from(bar.size.width) <= pane_w + 0.5,
        "bar width {} must never widen the {pane_w}px list",
        f32::from(bar.size.width)
    );
    assert!(
        f32::from(bar.size.height) <= 64.0,
        "bar height {} must stay within two lines",
        f32::from(bar.size.height)
    );

    let chip0 = r
        .cx
        .debug_bounds("tag-filter-chip-0")
        .expect("first long tag chip rendered");
    assert!(
        f32::from(chip0.size.width) <= TAG_FILTER_CHIP_MAX_W + 0.5,
        "long chip width {} must truncate at ~{TAG_FILTER_CHIP_MAX_W}px",
        f32::from(chip0.size.width)
    );
    assert!(
        f32::from(chip0.origin.x) + f32::from(chip0.size.width)
            <= f32::from(bar.origin.x) + f32::from(bar.size.width) + 0.5,
        "chip must stay inside the filter bar bounds"
    );

    let more = r
        .cx
        .debug_bounds("tag-filter-more")
        .expect("overflow collapses into +N more chip");
    let before_count = r.cx.read(|cx| r.state.read(cx).tag_filter.len());
    r.cx.simulate_click(more.center(), Modifiers::default());
    r.cx.run_until_parked();

    let (left_open, tags_open, after_count) = r.cx.read(|cx| {
        let st = r.state.read(cx);
        (st.left_open, st.tags_section_open, st.tag_filter.len())
    });
    assert!(left_open, "+N more opens the sidebar");
    assert!(tags_open, "+N more opens the Tags pane");
    assert_eq!(
        after_count, before_count,
        "+N more clears nothing from tag_filter"
    );

    // Narrowest side-pane width (180px): bar still matches the pane and stays within two lines.
    let min_w = 180.0;
    r.draw_list(min_w, 700.0);
    let narrow_bar = r
        .cx
        .debug_bounds("tag-filter-bar")
        .expect("filter bar rendered at 180px");
    assert!(
        f32::from(narrow_bar.size.width) <= min_w + 0.5,
        "bar width {} must never widen the {min_w}px list",
        f32::from(narrow_bar.size.width)
    );
    assert!(
        f32::from(narrow_bar.size.height) <= 64.0,
        "bar height {} must stay within two lines at {min_w}px",
        f32::from(narrow_bar.size.height)
    );
    assert!(
        r.cx.debug_bounds("tag-filter-more").is_some(),
        "+N more chip rendered at {min_w}px"
    );
}

#[gpui::test]
fn sidebar_removes_duplicate_strip_and_shares_state_with_list_bar(cx: &mut TestAppContext) {
    let fixture = tagged_fixture("tag-bar-sidebar-sync", &[]);
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.tags_section_open = true;
    app.group_by = GroupBy::None;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let st_for_split = state.clone();
    let (split, vcx) = cx.add_window_view(move |_, cx| {
        let sidebar = cx.new(|cx| SidebarView::new(st_for_split.clone(), cx));
        let list = cx.new(|cx| ItemsPaneView::new(st_for_split, cx));
        SplitTestView { sidebar, list }
    });

    let win_w = 1160.0;
    let win_h = 700.0;
    vcx.simulate_resize(size(px(win_w), px(win_h)));
    let draw_split = |vcx: &mut VisualTestContext| {
        vcx.run_until_parked();
        for _ in 0..2 {
            let split_el = split.clone();
            vcx.draw(
                point(px(0.), px(0.)),
                size(px(win_w), px(win_h)),
                move |_, _| split_el.into_element(),
            );
            vcx.run_until_parked();
        }
    };

    state.update(vcx, |st, cx| {
        st.toggle_tag_filter("Alpha", cx);
    });
    draw_split(vcx);

    assert!(
        vcx.debug_bounds("active-tag-chip").is_none(),
        "old sidebar active-tag-chip strip is removed"
    );
    assert!(
        vcx.debug_bounds("sidebar-tags-clear-all").is_none(),
        "old sidebar Clear all button is removed"
    );
    assert!(vcx.debug_bounds("tag-filter-bar").is_some());
    assert!(vcx.debug_bounds("tag-filter-chip-0").is_some());

    // Alpha is coloured so it sorts first as sidebar-tag-pill-0; clicking it deselects it.
    let pill0 = vcx
        .debug_bounds("sidebar-tag-pill-0")
        .expect("Alpha tag pill rendered in sidebar");
    vcx.simulate_click(pill0.center(), Modifiers::default());
    draw_split(vcx);

    assert!(vcx.read(|cx| state.read(cx).tag_filter.is_empty()));
    assert!(
        vcx.debug_bounds("tag-filter-bar").is_none(),
        "deselecting in sidebar immediately hides the list filter bar"
    );

    // Clicking the pill in the sidebar again selects Alpha and immediately shows the bar.
    let pill0 = vcx
        .debug_bounds("sidebar-tag-pill-0")
        .expect("Alpha tag pill still rendered in sidebar");
    vcx.simulate_click(pill0.center(), Modifiers::default());
    draw_split(vcx);

    assert_eq!(
        vcx.read(|cx| state.read(cx).tag_filter.clone()),
        vec!["Alpha".to_owned()]
    );
    assert!(vcx.debug_bounds("tag-filter-bar").is_some());
    assert!(vcx.debug_bounds("tag-filter-chip-0").is_some());
}

#[test]
fn fit_tag_filter_bar_respects_two_lines_and_narrowest_widths() {
    let empty = fit_tag_filter_bar(&[], 900.0, 1.0);
    assert_eq!((empty.shown, empty.hidden), (0, 0));

    let tags = [
        ("Alpha", true),
        ("Beta", false),
        ("Very long tag name that exceeds one hundred eighty pixels easily", false),
        ("Methodology", false),
        ("Epidemiology", false),
        ("Neuroscience", true),
    ];

    // Unmeasured first frame keeps every chip at the default max width.
    let unmeasured = fit_tag_filter_bar(&tags, 0.0, 1.0);
    assert_eq!(unmeasured.shown, tags.len());
    assert_eq!(unmeasured.hidden, 0);
    assert!((unmeasured.chip_max_w - TAG_FILTER_CHIP_MAX_W).abs() < 0.01);

    // Wide desktop fits all chips with no overflow.
    let wide = fit_tag_filter_bar(&tags, 1000.0, 1.0);
    assert_eq!(wide.shown, tags.len());
    assert_eq!(wide.hidden, 0);
    assert!(wide.chip_max_w <= TAG_FILTER_CHIP_MAX_W);

    // Narrow desktop (320px) caps chips to two lines and counts the rest in hidden.
    let narrow = fit_tag_filter_bar(&tags, 320.0, 1.0);
    assert!(narrow.shown > 0 && narrow.shown < tags.len(), "{narrow:?}");
    assert_eq!(narrow.shown + narrow.hidden, tags.len());
    assert!(narrow.chip_max_w <= TAG_FILTER_CHIP_MAX_W);

    // Narrowest layout widths (180px and 160px) never widen the pane and keep a single long tag.
    for min_w in [180.0_f32, 160.0] {
        let inner = tag_filter_bar_inner_width(min_w);
        let single = fit_tag_filter_bar(&[(tags[2].0, true)], min_w, 1.0);
        assert_eq!(single.shown, 1, "single tag stays visible at {min_w}px");
        assert_eq!(single.hidden, 0);
        assert!(
            single.chip_max_w <= inner,
            "chip_max_w {} must fit inner width {inner} at {min_w}px",
            single.chip_max_w
        );

        let many = fit_tag_filter_bar(&tags, min_w, 1.0);
        assert_eq!(many.shown + many.hidden, tags.len());
        assert!(many.chip_max_w <= inner);
    }
}
