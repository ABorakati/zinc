//! Layout guards for the two rows that used to run past their pane: a card's tag pills and the
//! item pane's citekey chip.
//!
//! Both rows now shrink their flexible part (pills in the card, the key in the item pane), so the
//! tests cover the numbers the layout relies on: which pills a card draws whole, how many the
//! `+N` chip counts, and how much of the Citekey row the key keeps beside Copy and Pin.
//! The GPUI tests also check the rendered card and action bounds after a resize.

use gpui::{AppContext as _, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, point, px, size};
use serde_json::json;
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_ui_itempane::{citekey_row_widths, meta_value_width};
use zn_ui_list::{
    CARD_ACTION_GAP, ItemsPaneView, SortBarMode, TAG_PILL_GAP, ToolbarMode,
    card_action_button_width, fit_card_actions, fit_tag_pills, sort_bar_mode_for_width,
    tag_overflow_chip_width, tag_pill_width, tags_row_width, toolbar_mode_for_width,
};
use zn_ui_state::{AppState, CardDensity, GroupBy, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn a_narrow_card_draws_whole_tag_pills_and_counts_the_rest() {
    let tag_font = 11.0;
    let pill_pad = 8.0;
    let tags = [
        "ventricular assist device",
        "heart transplantation",
        "Shapley additive explanations",
        "machine learning",
        "risk prediction",
        "cohort study",
        "propensity score",
    ];
    let widths: Vec<f32> = tags
        .iter()
        .map(|tag| tag_pill_width(tag, tag_font, pill_pad))
        .collect();

    // A 360 px card leaves 286 px for its tags row after the icon column and the padding.
    let available = tags_row_width(360.0);
    assert!(close(available, 286.0), "available={available}");
    assert!(
        widths.iter().all(|w| *w <= 164.0),
        "a pill is capped at 164 px: {widths:?}"
    );

    let chip = tag_overflow_chip_width(tags.len(), 10.5);
    let fit = fit_tag_pills(&widths, available, TAG_PILL_GAP, chip);

    assert!(fit.shown > 0, "some pill must fit: {fit:?}");
    assert!(
        fit.shown < tags.len(),
        "the row is too narrow for all: {fit:?}"
    );
    assert!(!fit.truncate_first);
    // N counts everything the row hides, so the whole library is still accounted for.
    assert_eq!(fit.shown + fit.hidden, tags.len());
    assert_eq!(fit.hidden, tags.len() - fit.shown);

    // The whole pills, the gaps and the chip fit the row, so nothing is cut mid-word.
    let drawn = widths[..fit.shown].iter().sum::<f32>()
        + TAG_PILL_GAP * (fit.shown.saturating_sub(1) as f32)
        + TAG_PILL_GAP
        + chip;
    assert!(drawn <= available, "drawn {drawn} must fit {available}");
}

#[test]
fn one_pill_wider_than_the_row_shrinks_instead_of_being_cut() {
    let wide_tag = "very long tag name ".repeat(6);
    let wide = tag_pill_width(&wide_tag, 11.0, 8.0);
    let available = 50.0;
    assert!(
        wide > available,
        "the pill {wide} exceeds the row {available}"
    );

    let chip = tag_overflow_chip_width(2, 10.5);
    let fit = fit_tag_pills(&[wide, 120.0], available, TAG_PILL_GAP, chip);

    assert_eq!(fit.shown, 1, "the oversized pill still shows");
    assert_eq!(fit.hidden, 1, "the other pill is counted");
    assert!(
        fit.truncate_first,
        "the shown pill truncates with an ellipsis"
    );
}

#[test]
fn an_unmeasured_card_keeps_every_pill() {
    let widths = vec![100.0; 8];
    let fit = fit_tag_pills(&widths, 0.0, TAG_PILL_GAP, 20.0);
    assert_eq!(
        fit.shown, 8,
        "the first frame, before the width is measured"
    );
    assert_eq!(fit.hidden, 0);
    assert!(!fit.truncate_first);
}

#[test]
fn a_long_citekey_leaves_the_copy_and_pin_buttons_inside_a_narrow_pane() {
    let narrow = 320.0;
    let row = citekey_row_widths(narrow);
    let value = meta_value_width(narrow);

    assert!(close(value, 164.0), "value cell at {narrow}: {value}");
    assert!(row.key > 0.0, "the key keeps {0} px", row.key);
    assert!(row.copy > 0.0 && row.pin > 0.0, "{row:?}");
    assert!(row.labels, "a 320 px pane keeps the buttons' labels");
    // Copy, Pin and the shrunk key stay inside the value cell, so the buttons stay in the pane
    // even with a very long key.
    assert!(
        row.total() <= value,
        "row {} exceeds the value cell {value}",
        row.total()
    );

    // At the pane's 260 px drag minimum the buttons drop their labels and still stay inside.
    let narrowest = citekey_row_widths(260.0);
    assert!(!narrowest.labels, "{narrowest:?}");
    assert!(narrowest.key > 0.0, "{narrowest:?}");
    assert!(
        narrowest.total() <= meta_value_width(260.0),
        "row {} exceeds the value cell {}",
        narrowest.total(),
        meta_value_width(260.0)
    );

    // A wider pane only widens the key, never the buttons.
    let wide = citekey_row_widths(390.0);
    assert!(close(wide.copy, row.copy) && close(wide.pin, row.pin));
    assert!(wide.key > row.key, "narrow={:?}, wide={wide:?}", row);
}

#[test]
fn toolbar_and_sort_bar_modes_collapse_progressively_with_width_and_scale() {
    assert_eq!(toolbar_mode_for_width(800.0, 1.0), ToolbarMode::Full);
    assert_eq!(toolbar_mode_for_width(560.0, 1.0), ToolbarMode::Compact);
    assert_eq!(toolbar_mode_for_width(390.0, 1.0), ToolbarMode::Narrow);
    assert_eq!(toolbar_mode_for_width(280.0, 1.0), ToolbarMode::UltraNarrow);
    // Higher UI scale collapses earlier so larger text never clips.
    assert_eq!(toolbar_mode_for_width(720.0, 1.25), ToolbarMode::Compact);
    assert_eq!(toolbar_mode_for_width(560.0, 1.25), ToolbarMode::Narrow);

    assert_eq!(sort_bar_mode_for_width(800.0, 1.0), SortBarMode::Full);
    assert_eq!(sort_bar_mode_for_width(580.0, 1.0), SortBarMode::Compact);
    assert_eq!(sort_bar_mode_for_width(390.0, 1.0), SortBarMode::Narrow);
    assert_eq!(sort_bar_mode_for_width(720.0, 1.25), SortBarMode::Compact);
}

#[test]
fn card_actions_collapse_secondary_labels_before_dropping_buttons() {
    let labels = ["Open PDF", "Open webpage", "Cite", "Quick Copy"];
    let full: Vec<f32> = labels
        .iter()
        .map(|l| card_action_button_width(l, true, false, 1.0))
        .collect();
    let sec_compact: Vec<f32> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| card_action_button_width(l, i == 0, false, 1.0))
        .collect();
    let all_compact: Vec<f32> = labels
        .iter()
        .map(|l| card_action_button_width(l, false, false, 1.0))
        .collect();

    // Wide card keeps every button labeled.
    let wide = fit_card_actions(&full, &sec_compact, &all_compact, 520.0, CARD_ACTION_GAP);
    assert!(wide.primary_labeled && wide.secondary_labeled);
    assert_eq!(wide.visible_count, 4);

    // Mobile portrait card (366px card -> ~292px actions row): primary stays labeled, secondary
    // buttons switch to icon-only so all 4 buttons fit whole with zero right-edge clipping.
    let mobile_avail = tags_row_width(366.0);
    let mobile = fit_card_actions(
        &full,
        &sec_compact,
        &all_compact,
        mobile_avail,
        CARD_ACTION_GAP,
    );
    assert!(mobile.primary_labeled);
    assert!(!mobile.secondary_labeled);
    assert_eq!(mobile.visible_count, 4);

    // Ultra-narrow card drops labels on all buttons and still fits whole buttons only.
    let tiny = fit_card_actions(&full, &sec_compact, &all_compact, 120.0, CARD_ACTION_GAP);
    assert!(!tiny.primary_labeled && !tiny.secondary_labeled);
    assert!(tiny.visible_count >= 1 && tiny.visible_count < 4);
}

#[gpui::test]
fn narrow_list_toolbar_and_sort_bar_stay_within_bounds_and_never_clip(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("responsive-toolbar-geometry").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.group_by = GroupBy::Year;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

    for &(pane_w, min_search_w) in &[(780.0_f32, 200.0_f32), (540.0, 140.0), (390.0, 120.0), (260.0, 60.0)] {
        vcx.simulate_resize(size(px(pane_w), px(700.)));
        vcx.run_until_parked();
        for _ in 0..3 {
            let list_el = list.clone();
            vcx.draw(
                point(px(0.), px(0.)),
                size(px(pane_w), px(700.)),
                move |_, _| list_el.into_element(),
            );
            vcx.run_until_parked();
        }

        let tb = vcx
            .debug_bounds("items-toolbar")
            .expect("toolbar rendered");
        let search = vcx
            .debug_bounds("toolbar-search-box")
            .expect("search box rendered");
        let add = vcx
            .debug_bounds("toolbar-add-btn")
            .expect("add button rendered");
        let sort_bar = vcx
            .debug_bounds("items-sort-bar")
            .expect("sort bar rendered");
        let group_chip = vcx
            .debug_bounds("sortbar-group-chip")
            .expect("group chip rendered");
        let add_level = vcx
            .debug_bounds("sortbar-add-level")
            .expect("add level chip rendered");
        let customise = vcx
            .debug_bounds("sortbar-customise-btn")
            .expect("customise button rendered");

        assert!(
            f32::from(tb.size.width) <= pane_w + 0.5,
            "toolbar width {} must fit {pane_w}px",
            f32::from(tb.size.width)
        );
        assert!(
            f32::from(search.size.width) >= min_search_w,
            "search box width {} must stay usable (>= {min_search_w}px) at {pane_w}px",
            f32::from(search.size.width)
        );
        assert!(
            f32::from(add.origin.x) + f32::from(add.size.width) <= pane_w + 0.5,
            "add button right edge {} clipped past {pane_w}px",
            f32::from(add.origin.x) + f32::from(add.size.width)
        );
        assert!(
            f32::from(sort_bar.size.width) <= pane_w + 0.5,
            "sort bar width {} must fit {pane_w}px",
            f32::from(sort_bar.size.width)
        );
        for (name, b) in [
            ("group_chip", group_chip),
            ("add_level", add_level),
            ("customise", customise),
        ] {
            let right = f32::from(b.origin.x) + f32::from(b.size.width);
            assert!(
                right <= pane_w + 0.5,
                "{name} right edge {right} clipped past {pane_w}px"
            );
        }

        // Verify the expected toolbar collapse tier fired at each width.
        if pane_w >= 660.0 {
            assert!(vcx.debug_bounds("toolbar-view-toggle").is_some());
            assert!(vcx.debug_bounds("toolbar-tools-btn").is_some());
        } else if pane_w >= 500.0 {
            assert!(vcx.debug_bounds("toolbar-view-toggle").is_some());
            assert!(vcx.debug_bounds("toolbar-tools-btn").is_some());
        } else if pane_w >= 340.0 {
            assert!(vcx.debug_bounds("toolbar-view-toggle-compact").is_some());
            assert!(vcx.debug_bounds("toolbar-tools-btn").is_some());
        } else {
            assert!(vcx.debug_bounds("toolbar-overflow-btn").is_some());
        }
    }
}

#[gpui::test]
fn cards_skip_empty_rows_and_reflow_without_overflow_at_each_tier(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("card-variable-heights").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");

    // Keep the preview, title and metadata identical. Only these two rows can add height.
    let mut item = json!({
        "itemType": "journalArticle",
        "title": "Card layout study",
        "publicationTitle": "Journal of Layout",
        "date": "2025",
        "url": "https://example.org/study"
    });
    for rich in [false, true] {
        if rich {
            item["abstractNote"] = json!(
                "We measured how abstracts and long tag lists fit into a library pane as it narrows."
            );
            item["tags"] = json!([{"tag": "Layout"}, {"tag": "Responsive design"}]);
        }
        create_item(
            app.db(),
            item.as_object().unwrap(),
            Some(1),
            CreateItemOptions::default(),
        )
        .expect("create card");
    }

    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.card_density = CardDensity::Comfortable;
    app.show_card_abstract = true;
    app.show_card_tags = true;
    app.show_card_action_quick_copy = true;
    app.card_actions_on_hover = false;
    app.reload_all_sync();
    // Tied sort keys need not come back in insertion order.
    app.items
        .sort_by_key(|item| item.tags.as_ref().is_none_or(Vec::is_empty));

    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

    let mut previous_width = px(0.);
    for (tier, width) in [
        ("Narrow", 420.),
        ("Medium", 600.),
        ("Wide", 760.),
        ("Spacious", 920.),
    ] {
        let viewport = size(px(width), px(900.));
        vcx.simulate_resize(viewport);
        vcx.run_until_parked();
        for _ in 0..3 {
            let view = list.clone();
            vcx.draw(point(px(0.), px(0.)), viewport, move |_, _| {
                view.into_element()
            });
            vcx.run_until_parked();
        }
        let rich = vcx.debug_bounds("card-surface-0").expect("rich card");
        let plain = vcx.debug_bounds("card-surface-1").expect("plain card");
        assert!(
            plain.size.height < rich.size.height,
            "{tier}: missing tags and abstract still take space: {plain:?} vs {rich:?}"
        );
        assert!(
            rich.size.width > previous_width && rich.bottom() <= plain.top() + px(0.5),
            "{tier}: cards did not reflow or overlap: {rich:?}, {plain:?}"
        );
        previous_width = rich.size.width;

        for (card, selector) in [(rich, "card-actions-row-0"), (plain, "card-actions-row-1")] {
            let actions = vcx.debug_bounds(selector).expect("card actions");
            assert!(
                card.left() >= px(-0.5)
                    && card.right() <= viewport.width + px(0.5)
                    && card.top() >= px(-0.5)
                    && card.bottom() <= viewport.height + px(0.5),
                "{tier}: card outside {viewport:?}: {card:?}"
            );
            assert!(
                actions.size.width > px(0.)
                    && actions.size.height > px(0.)
                    && actions.left() >= card.left() - px(0.5)
                    && actions.right() <= card.right() + px(0.5)
                    && actions.top() >= card.top()
                    && actions.bottom() <= card.bottom() - px(10.) + px(0.5),
                "{tier}: {selector} clipped: {actions:?} in {card:?}"
            );
        }
    }
}

#[gpui::test]
fn cards_never_clip_bottom_action_buttons_in_compact_or_comfortable_mode(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("compact-card-vertical-fit").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.card_actions_on_hover = false;
    // Seed an item that shows every optional card row: title, meta, 2-line abstract, tag pill,
    // and bottom action buttons (Find full text + Open webpage + Cite).
    let item_data = json!({
        "itemType": "journalArticle",
        "title": "Attention Is All You Need",
        "abstractNote": "A comprehensive survey of 3,000+ references covering attention mechanisms and sequence transduction models across NLP benchmarks.",
        "url": "https://example.org/paper",
        "DOI": "10.48550/arXiv.1706.03762",
        "publicationTitle": "NeurIPS",
        "date": "2017",
        "tags": [{"tag": "Key Paper"}, {"tag": "Transformers"}],
    })
    .as_object()
    .cloned()
    .expect("json object");
    let _ = create_item(app.db(), &item_data, Some(1), CreateItemOptions::default())
        .expect("create item");

    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.show_card_tags = true;
    app.show_card_icons = true;
    app.show_card_doi = true;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

    for density in [CardDensity::Compact, CardDensity::Comfortable] {
        for show_abstract in [false, true] {
            for scale in [0.85_f32, 1.0, 1.25] {
                state.update(vcx, |st, cx| {
                    st.card_density = density;
                    st.show_card_abstract = show_abstract;
                    let mut tokens = st.build_theme_tokens();
                    tokens.scale = scale;
                    cx.set_global(tokens);
                    cx.notify();
                });
                vcx.run_until_parked();
                for _ in 0..3 {
                    let list_el = list.clone();
                    vcx.draw(
                        point(px(0.), px(0.)),
                        size(px(420.), px(700.)),
                        move |_, _| list_el.into_element(),
                    );
                    vcx.run_until_parked();
                }

                let card = vcx
                    .debug_bounds("card-surface-0")
                    .expect("card surface rendered");
                let actions = vcx
                    .debug_bounds("card-actions-row-0")
                    .expect("card actions row rendered");

                let card_bottom = f32::from(card.origin.y) + f32::from(card.size.height);
                let actions_bottom = f32::from(actions.origin.y) + f32::from(actions.size.height);
                let card_pad_b = if density == CardDensity::Compact {
                    6.0
                } else {
                    10.0
                };
                // Border (1px) + card bottom padding must remain below the actions row, so the
                // buttons and their press shadows are never clipped by the card's bottom edge.
                assert!(
                    actions_bottom <= card_bottom - card_pad_b - 1.0 + 0.5,
                    "density={density:?} abstract={show_abstract} scale={scale}: \
                     actions_bottom={actions_bottom:.1} clipped against card_bottom={card_bottom:.1} \
                     (card_h={:.1}, actions_h={:.1})",
                    f32::from(card.size.height),
                    f32::from(actions.size.height),
                );
            }
        }
    }
}

/// The buttons are drawn over the authors and the source line: no card moves or grows for them.
#[gpui::test]
fn card_buttons_appear_on_the_card_under_the_pointer_and_nothing_moves(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("card-hover-buttons").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    for title in ["Paper one", "Paper two"] {
        let item = json!({
            "itemType": "journalArticle",
            "title": title,
            "publicationTitle": "Journal of Layout",
            "url": "https://example.org/study"
        });
        create_item(app.db(), item.as_object().unwrap(), Some(1), CreateItemOptions::default()).expect("create card");
    }
    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.new(|_| app);
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let outside = point(px(1.), px(1.));

    for width in [420., 600., 760., 920.] {
        cx.simulate_resize(size(px(width), px(900.)));
        cx.simulate_mouse_move(outside, None, Modifiers::default());
        let cards = |cx: &mut gpui::VisualTestContext, on_hover| {
            state.update(cx, |st, cx| {
                st.card_actions_on_hover = on_hover;
                cx.notify();
            });
            cx.run_until_parked();
            ["card-surface-0", "card-surface-1"].map(|card| cx.debug_bounds(card).expect(card))
        };
        let always = cards(cx, false);
        let at_rest = cards(cx, true);
        assert_eq!(at_rest, always, "{width}: the cards keep their place");
        assert!(cx.debug_bounds("card-actions-row-0").is_none(), "{width}");

        cx.simulate_mouse_move(at_rest[1].center(), None, Modifiers::default());
        cx.run_until_parked();
        let buttons = cx.debug_bounds("card-actions-row-1").expect("the buttons under the pointer");
        assert!(at_rest[1].contains(&buttons.origin) && at_rest[1].contains(&buttons.bottom_right()), "{width}");
        assert!(cx.debug_bounds("card-actions-row-0").is_none(), "{width}: only on that card");
        assert_eq!(cards(cx, true), at_rest, "{width}: nothing moves");
    }

    // Selecting a card does not show them.
    cx.simulate_mouse_move(outside, None, Modifiers::default());
    state.update(cx, |st, cx| {
        let key = st.items[0].key.clone();
        st.select_item(key, 0, false, false, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("card-actions-row-0").is_none());

    // They leave room where they would cover the title (without the star and a year), or the first author of a
    // right-to-left list.
    for (star, authors) in [(false, "Doe"), (true, "\u{5db}\u{5d4}\u{5df}, \u{5dc}\u{5d5}\u{5d9}")] {
        state.update(cx, |st, cx| {
            st.show_card_star = star;
            st.items[1].creators_summary = authors.to_owned();
            cx.notify();
        });
        for width in [600., 760., 920.] {
            cx.simulate_resize(size(px(width), px(900.)));
            cx.run_until_parked();
            let card = cx.debug_bounds("card-surface-1").expect("the card");
            cx.simulate_mouse_move(card.center(), None, Modifiers::default());
            cx.run_until_parked();
            let buttons = cx.debug_bounds("card-actions-row-1").expect("the buttons under the pointer");
            let text = cx.debug_bounds("card-head-1").expect("the title and the authors");
            // The box has 4 pixels around the buttons, for their shadow.
            assert!(!buttons.dilate(px(-4.)).intersects(&text), "{width}, {authors}: {buttons:?} covers {text:?}");
        }
    }
}

/// One click on the preview selects the paper, as one on the rest of the card does.
#[gpui::test]
fn a_double_click_on_the_preview_of_a_card_opens_the_pdf(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("card-preview-click").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    let add = |item: serde_json::Value| {
        create_item(app.db(), item.as_object().unwrap(), Some(1), CreateItemOptions::default()).expect("create item").data["key"].clone()
    };
    let paper = add(json!({ "itemType": "journalArticle", "title": "A paper" }));
    let pdf = json!({
        "itemType": "attachment",
        "linkMode": "imported_file",
        "title": "scan.pdf",
        "filename": "scan.pdf",
        "contentType": "application/pdf"
    });
    let mut of_paper = pdf.clone();
    of_paper["parentItem"] = json!(paper);
    add(of_paper);
    // A PDF without a paper is a card of its own.
    add(pdf);
    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.reload_all_sync();
    assert_eq!(app.items.len(), 2);
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.new(|_| app);
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    cx.simulate_resize(size(px(920.), px(900.)));
    cx.run_until_parked();
    // There are no files on the disk, so each attempt to open one ends with a message.
    let opened = |cx: &mut gpui::VisualTestContext| {
        state.update(cx, |st, _| {
            let messages = std::mem::take(&mut st.toasts);
            messages.iter().filter(|toast| toast.title == "File not found").count()
        })
    };

    for (index, preview) in ["card-tile-pdf-0", "card-tile-pdf-1"].into_iter().enumerate() {
        let position = cx.debug_bounds(preview).expect(preview).center();
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        for (click_count, expected) in [(1, 0), (2, 1)] {
            cx.simulate_event(MouseDownEvent { position, modifiers, button, click_count, first_mouse: false });
            cx.simulate_event(MouseUpEvent { position, modifiers, button, click_count });
            cx.run_until_parked();
            assert_eq!(opened(cx), expected, "{preview}: click {click_count}");
            assert!(cx.read(|cx| state.read(cx).is_selected(&state.read(cx).items[index].key)));
        }
    }
}

#[gpui::test]
fn a_double_click_on_the_website_icon_of_a_card_opens_the_page(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("card-site-click").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    let item = json!({ "itemType": "journalArticle", "title": "A paper", "url": "https://example.org/study" });
    create_item(app.db(), item.as_object().unwrap(), Some(1), CreateItemOptions::default()).expect("create item");
    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.card_fetch_site_icons = false;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.new(|_| app);
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    cx.simulate_resize(size(px(920.), px(900.)));
    cx.run_until_parked();

    let position = cx.debug_bounds("card-tile-site-0").expect("the icon").center();
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    for (click_count, opened) in [(1, None), (2, Some("https://example.org/study"))] {
        cx.simulate_event(MouseDownEvent { position, modifiers, button, click_count, first_mouse: false });
        cx.simulate_event(MouseUpEvent { position, modifiers, button, click_count });
        cx.run_until_parked();
        assert_eq!(cx.opened_url().as_deref(), opened, "click {click_count}");
        assert!(cx.read(|cx| state.read(cx).is_selected(&state.read(cx).items[0].key)));
    }
}
