//! Headless GPUI tests covering:
//! 1. Nested dropdown scroll isolation (`ip-item-type-list` scrolls without bleeding to `ItemPane`).
//! 2. Wrench (Tools) menu "Customise List View…" opening `ActiveDialog::CustomizeCards`.
//! 3. List selection checkboxes & Select All in both Cards and Classic Table views.

use std::time::Duration;

use gpui::{
    AppContext as _, IntoElement, Modifiers, ScrollDelta, ScrollEvent, TestAppContext, TouchPhase,
    VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::{ItemsPaneView, tools_menu};
use zn_ui_state::{ActiveDialog, AppState, MenuAction, PopupMenuItem, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn seed_three_items(db: &dyn SqlBackend) {
    for (idx, (key, title)) in [
        ("ITEM0001", "Alpha Study on Reference Management"),
        ("ITEM0002", "Beta Review of Citation Engines"),
        ("ITEM0003", "Gamma Benchmark of Scrollable Lists"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut fields = serde_json::Map::new();
        fields.insert("itemType".into(), json!("journalArticle"));
        fields.insert("title".into(), json!(title));
        fields.insert("date".into(), json!(format!("202{}", 4 + idx)));
        fields.insert(
            "abstractNote".into(),
            json!("Long abstract body to ensure the item pane overflows vertically and has room to scroll when testing nested dropdown scroll isolation."),
        );
        fields.insert("publicationTitle".into(), json!("Journal of Testing"));
        fields.insert("volume".into(), json!("12"));
        fields.insert("issue".into(), json!("3"));
        fields.insert("pages".into(), json!("100-125"));
        fields.insert("DOI".into(), json!(format!("10.1000/test.{idx}")));
        fields.insert("url".into(), json!("https://example.org/paper"));
        fields.insert("extra".into(), json!("Extra line 1\nExtra line 2\nExtra line 3"));
        create_item(
            db,
            &fields,
            Some(1),
            CreateItemOptions {
                key: Some(key.to_owned()),
                now_iso: None,
            },
        )
        .expect("create seeded item");
    }
}

#[gpui::test]
fn nested_item_type_dropdown_scroll_does_not_bleed_to_item_pane(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("nested-scroll-isolation").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    {
        let db = fixture.open_db().expect("db");
        seed_three_items(&db as &dyn SqlBackend);
    }

    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    state.update(vcx, |st, cx| {
        let idx = st.items.iter().position(|it| it.key == "ITEM0001").unwrap_or(0);
        st.select_item("ITEM0001".into(), idx, false, false, cx);
    });

    let viewport = size(px(380.), px(520.));
    let draw = |vcx: &mut VisualTestContext| {
        vcx.executor().advance_clock(Duration::from_millis(50));
        vcx.run_until_parked();
        let v = view.clone();
        vcx.draw(point(px(0.), px(0.)), viewport, move |_, _| {
            v.into_element()
        });
    };

    // Open the Item Type picker dropdown inside the scrollable Item Pane.
    view.update(vcx, |v, cx| v.test_toggle_type_picker(cx));
    draw(vcx);
    draw(vcx);

    let list_bounds = view.read_with(vcx, |v, _| {
        assert!(v.test_type_picker_open());
        v.test_type_picker_bounds()
    });
    assert!(
        f32::from(list_bounds.size.height) > 40.0,
        "expected ip-item-type-list to have painted bounds, got {list_bounds:?}"
    );

    let body_before = view.read_with(vcx, |v, _| v.test_body_scroll_y());
    let list_before = view.read_with(vcx, |v, _| v.test_type_picker_scroll_y());

    // Scroll down right over the center of ip-item-type-list.
    let center = list_bounds.center();
    vcx.simulate_event(ScrollEvent {
        position: center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    draw(vcx);

    let body_after = view.read_with(vcx, |v, _| v.test_body_scroll_y());
    let list_after = view.read_with(vcx, |v, _| v.test_type_picker_scroll_y());

    assert!(
        list_after > list_before,
        "expected ip-item-type-list to scroll down (before={list_before}, after={list_after})"
    );
    assert!(
        (body_after - body_before).abs() < 0.01,
        "scrolling inside ip-item-type-list bled out to ItemPane body_scroll (before={body_before}, after={body_after})"
    );
}

#[gpui::test]
fn wrench_menu_customize_cards_opens_customize_cards_dialog(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("wrench-customize-cards").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    let state = cx.update(|cx| cx.new(|_| app_state));

    let action = state.read_with(cx, |st, _| {
        tools_menu(st)
            .into_iter()
            .find_map(|item| match item {
                PopupMenuItem::Action { label, action, .. }
                    if label.contains("Customise List View") =>
                {
                    Some(action)
                }
                _ => None,
            })
            .expect("Customise List View entry in wrench tools_menu")
    });
    assert!(
        matches!(action, MenuAction::OpenCustomizeCards),
        "expected MenuAction::OpenCustomizeCards, got {action:?}"
    );

    state.update(cx, |st, cx| {
        st.run_menu_action(action, cx);
    });
    state.read_with(cx, |st, _| {
        assert!(
            matches!(st.open_dialog, Some(ActiveDialog::CustomizeCards)),
            "expected ActiveDialog::CustomizeCards"
        );
    });
}

#[gpui::test]
fn list_checkboxes_multi_select_and_select_all_in_cards_and_table(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("list-checkboxes").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    {
        let db = fixture.open_db().expect("db");
        seed_three_items(&db as &dyn SqlBackend);
    }

    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    assert!(app_state.show_list_checkboxes);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let viewport = size(px(820.), px(600.));
    let draw = |vcx: &mut VisualTestContext| {
        vcx.executor().advance_clock(Duration::from_millis(50));
        vcx.run_until_parked();
        let v = view.clone();
        vcx.draw(point(px(0.), px(0.)), viewport, move |_, _| {
            v.into_element()
        });
    };

    // Draw Cards view with checkboxes enabled.
    state.update(vcx, |st, cx| st.set_view_mode(ViewMode::Cards, cx));
    draw(vcx);

    // Toggle individual checkboxes (multi-select without clearing previous).
    let (k0, k1, k2) = state.read_with(vcx, |st, _| {
        assert_eq!(st.items.len(), 3);
        (
            st.items[0].key.clone(),
            st.items[1].key.clone(),
            st.items[2].key.clone(),
        )
    });

    state.update(vcx, |st, cx| {
        st.clear_selection(cx);
        st.toggle_select_item(k0.clone(), 0, false, cx);
        st.toggle_select_item(k2.clone(), 2, false, cx);
    });
    draw(vcx);
    state.read_with(vcx, |st, _| {
        assert_eq!(st.selected_keys, vec![k0.clone(), k2.clone()]);
    });

    // Uncheck first item via checkbox toggle.
    state.update(vcx, |st, cx| {
        st.toggle_select_item(k0.clone(), 0, false, cx);
    });
    state.read_with(vcx, |st, _| {
        assert_eq!(st.selected_keys, vec![k2.clone()]);
    });

    // With some items selected, the box at the top deselects them.
    state.update(vcx, |st, cx| st.toggle_select_all_items(cx));
    state.read_with(vcx, |st, _| {
        assert!(st.selected_keys.is_empty());
        assert!(st.primary_selected.is_none());
    });

    // With none selected, it selects all 3 items; invoking again deselects all.
    state.update(vcx, |st, cx| st.toggle_select_all_items(cx));
    draw(vcx);
    state.read_with(vcx, |st, _| {
        assert_eq!(st.selected_keys.len(), 3);
        assert!(st.is_selected(&k0) && st.is_selected(&k1) && st.is_selected(&k2));
    });

    state.update(vcx, |st, cx| st.toggle_select_all_items(cx));
    state.read_with(vcx, |st, _| {
        assert!(st.selected_keys.is_empty());
        assert!(st.primary_selected.is_none());
    });

    // Switch to Classic Table view and verify checkboxes render + column header bounds stay aligned.
    state.update(vcx, |st, cx| st.set_view_mode(ViewMode::Table, cx));
    draw(vcx);
    let col_count = view.read_with(vcx, |v, _| v.table_column_widths().len());
    let hdr_bounds_count = view.read_with(vcx, |v, _| v.table_header_bounds().len());
    assert_eq!(
        hdr_bounds_count, col_count,
        "table_header_bounds must stay 1-to-1 with data columns when checkbox column is shown"
    );

    // Toggle checkboxes off and redraw both modes cleanly.
    state.update(vcx, |st, cx| {
        st.show_list_checkboxes = false;
        cx.notify();
    });
    draw(vcx);
    state.update(vcx, |st, cx| st.set_view_mode(ViewMode::Cards, cx));
    draw(vcx);
}
