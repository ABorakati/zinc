//! Randomized headless GPUI UI tests covering:
//! 1. Folio Split card layout configurations and width tiers (Narrow, Medium, Wide, Spacious).
//! 2. `AppState::reveal_item` focus, group expansion, scroll consumption, and keyboard navigation
//!    in both Classic Table and Card views.
//! 3. Reader scroll/hover suppression guard (PDF view + Reading View) and Reading View text
//!    selection + highlight persistence.
//! 4. Deterministic scroll smoothness & virtualization invariants across Card View, Classic Table,
//!    PDF View, and Reading View.
//!
//! All randomness comes from a deterministic xorshift64* PRNG, optionally seeded via
//! `ZN_UI_RANDOM_SEED` so CI is 100% reproducible while supporting stress runs with arbitrary seeds.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, ScrollDelta, ScrollEvent, TestAppContext,
    TouchPhase, VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_db::db::annotations::get_annotations;
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::controls::{
    CanvasLayoutParams, CanvasSpacing, PdfCanvasLayoutCache, ScrollMode, SpreadMode,
};
use zn_ui_reader::reading_slice::BlockHeightIndex;
use zn_ui_reader::{ReaderView, ReadingViewAction};
use zn_ui_state::{ActiveTab, AppState, CardDensity, CardTileMode, GroupBy, ToastKind, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};
use zn_ui_tests::{ZnTestHarness, seed_large_library};

/// Deterministic xorshift64* PRNG, optionally seeded via `ZN_UI_RANDOM_SEED`.
struct Xorshift64Star(u64);

impl Xorshift64Star {
    fn from_env(default_seed: u64, salt: u64) -> Self {
        let base = std::env::var("ZN_UI_RANDOM_SEED")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&s| s != 0)
            .unwrap_or(default_seed);
        let mixed = base ^ salt;
        Self(if mixed == 0 { default_seed } else { mixed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn gen_range_usize(&mut self, lo: usize, hi_exclusive: usize) -> usize {
        debug_assert!(lo < hi_exclusive);
        lo + (self.next_u64() as usize % (hi_exclusive - lo))
    }

    fn gen_range_u64(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        debug_assert!(lo <= hi_inclusive);
        lo + (self.next_u64() % (hi_inclusive - lo + 1))
    }

    fn gen_range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        let frac = ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32);
        lo + frac * (hi - lo)
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.gen_range_usize(0, items.len())]
    }
}

fn draw_items_pane(
    vcx: &mut VisualTestContext,
    list: &Entity<ItemsPaneView>,
    width: f32,
    height: f32,
    frames: usize,
) {
    let viewport = size(px(width), px(height));
    vcx.refresh().expect("refresh windows");
    vcx.run_until_parked();
    for _ in 0..frames {
        let view = list.clone();
        vcx.draw(point(px(0.), px(0.)), viewport, move |_, _| {
            view.into_element()
        });
        vcx.run_until_parked();
    }
}

#[gpui::test]
fn random_folio_split_card_configs_and_tiers_never_panic_or_overflow(cx: &mut TestAppContext) {
    let mut rng = Xorshift64Star::from_env(0xF011_05B1_7CA2_D001, 0x1111_2222_3333_4444);
    let fixture = TempLibraryFixture::empty("random-folio-cards").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");

    // Seed one rich item (every optional field populated) and one minimal item (no authors,
    // venue, DOI, citekey, abstract, URL, or tags) so we can verify row-height invariants.
    let rich_item = json!({
        "itemType": "journalArticle",
        "title": "Randomized Folio Split Card Layout Verification Study",
        "creators": [
            { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
            { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }
        ],
        "publicationTitle": "Journal of Responsive Typography & Layout",
        "date": "2025",
        "url": "https://example.org/folio-split",
        "DOI": "10.1000/folio.split.2025",
        "extra": "Citation Key: lovelace2025folio",
        "abstractNote": "Measures how variable-height cards collapse empty rows across all four Folio Split responsive width tiers without horizontal clipping or vertical overlap.",
        "tags": [
            { "tag": "Starred" },
            { "tag": "Layout" },
            { "tag": "Folio Split" },
            { "tag": "Responsive Design" }
        ]
    });
    let plain_item = json!({
        "itemType": "journalArticle",
        "title": "Randomized Folio Split Card Layout Verification Study",
        "date": "2025"
    });
    create_item(
        app.db(),
        rich_item.as_object().unwrap(),
        Some(1),
        CreateItemOptions::default(),
    )
    .expect("create rich item");
    create_item(
        app.db(),
        plain_item.as_object().unwrap(),
        Some(1),
        CreateItemOptions::default(),
    )
    .expect("create plain item");

    app.view_mode = ViewMode::Cards;
    app.group_by = GroupBy::None;
    app.card_fetch_site_icons = false;
    app.reload_all_sync();
    // Keep rich item at row 0 and plain item at row 1 deterministically.
    app.items
        .sort_by_key(|item| item.tags.as_ref().is_none_or(Vec::is_empty));
    assert_eq!(app.items.len(), 2);

    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

    let tier_ranges: [(&str, f32, f32); 4] = [
        ("Narrow", 430.0, 530.0),
        ("Medium", 550.0, 700.0),
        ("Wide", 730.0, 860.0),
        ("Spacious", 900.0, 1250.0),
    ];
    let densities = [CardDensity::Comfortable, CardDensity::Compact];
    let tile_modes = [
        CardTileMode::Off,
        CardTileMode::PdfOrSite,
        CardTileMode::PdfOnly,
    ];
    let viewport_h = 900.0_f32;

    for step in 0..20 {
        // Cover all 4 Folio Split tiers evenly while randomizing width inside each tier.
        let (tier_name, min_w, max_w) = tier_ranges[step % tier_ranges.len()];
        let width = rng.gen_range_f32(min_w, max_w).round();
        let density = rng.pick(&densities);
        let tile_mode = rng.pick(&tile_modes);
        let show_venue = rng.next_bool();
        let show_doi = rng.next_bool();
        let show_citekey = rng.next_bool();
        let show_icons = rng.next_bool();
        let show_abstract = rng.next_bool();
        let show_tags = rng.next_bool();
        let show_checkbox = rng.next_bool();
        let show_star = rng.next_bool();
        let show_unread = rng.next_bool();
        let show_actions = rng.next_bool();
        let act_primary = rng.next_bool();
        let act_webpage = rng.next_bool();
        let act_cite = rng.next_bool();
        let act_quick_copy = rng.next_bool();
        let on_hover = rng.next_bool();

        state.update(vcx, |st, cx| {
            st.view_mode = ViewMode::Cards;
            st.card_density = density;
            st.card_tile_mode = tile_mode;
            st.show_card_venue = show_venue;
            st.show_card_doi = show_doi;
            st.show_card_citekey = show_citekey;
            st.show_card_icons = show_icons;
            st.show_card_abstract = show_abstract;
            st.show_card_tags = show_tags;
            st.show_list_checkboxes = show_checkbox;
            st.show_card_star = show_star;
            st.show_unread_dots = show_unread;
            st.show_card_actions = show_actions;
            st.show_card_action_primary = act_primary;
            st.show_card_action_webpage = act_webpage;
            st.show_card_action_cite = act_cite;
            st.show_card_action_quick_copy = act_quick_copy;
            st.card_actions_on_hover = on_hover;
            cx.notify();
        });

        vcx.simulate_resize(size(px(width), px(viewport_h)));
        draw_items_pane(vcx, &list, width, viewport_h, 3);

        if cfg!(debug_assertions) {
            let rich = vcx
                .debug_bounds("card-surface-0")
                .expect("rich card rendered");
            let plain = vcx
                .debug_bounds("card-surface-1")
                .expect("plain card rendered");

            for (label, card) in [("rich", rich), ("plain", plain)] {
                assert!(
                    card.size.width > px(0.) && card.size.height > px(0.),
                    "step {step} ({tier_name} {width}px): {label} card collapsed: {card:?}"
                );
                assert!(
                    card.left() >= px(-0.5) && card.right() <= px(width) + px(0.5),
                    "step {step} ({tier_name} {width}px): {label} card overflowed horizontally: {card:?}"
                );
                assert!(
                    card.top() >= px(-0.5) && card.bottom() <= px(viewport_h) + px(0.5),
                    "step {step} ({tier_name} {width}px): {label} card outside viewport: {card:?}"
                );
            }

            assert!(
                rich.bottom() <= plain.top() + px(0.5),
                "step {step} ({tier_name} {width}px): cards overlapped: rich={rich:?}, plain={plain:?}"
            );
            assert!(
                plain.size.height <= rich.size.height + px(0.5),
                "step {step} ({tier_name} {width}px): plain card taller than rich card: plain={plain:?}, rich={rich:?}"
            );
            if show_abstract || show_tags {
                assert!(
                    plain.size.height < rich.size.height,
                    "step {step} ({tier_name} {width}px): empty abstract/tags rows must not reserve height (plain={plain:?}, rich={rich:?})"
                );
            }

            vcx.simulate_mouse_move(rich.center(), None, gpui::Modifiers::default());
            draw_items_pane(vcx, &list, width, viewport_h, 3);
            let buttons = vcx.debug_bounds("card-actions-row-0");
            let buttons_wanted = show_actions && (act_primary || act_webpage || act_cite || act_quick_copy);
            assert_eq!(buttons.is_some(), buttons_wanted, "step {step} ({tier_name} {width}px)");
            if let Some(actions) = buttons {
                assert!(
                    actions.left() >= rich.left() - px(0.5)
                        && actions.right() <= rich.right() + px(0.5)
                        && actions.top() >= rich.top() - px(0.5)
                        && actions.bottom() <= rich.bottom() + px(0.5),
                    "step {step} ({tier_name} {width}px): actions row clipped outside card: actions={actions:?}, card={rich:?}"
                );
            }
        }
    }

    // Explicit paired height invariant: disabling optional rows (abstract + tags) shrinks the
    // rich card so disabled rows reserve zero vertical space.
    if cfg!(debug_assertions) {
        let width = 780.0_f32;
        vcx.simulate_resize(size(px(width), px(viewport_h)));
        state.update(vcx, |st, cx| {
            st.card_density = CardDensity::Comfortable;
            st.card_tile_mode = CardTileMode::Off;
            st.show_card_abstract = true;
            st.show_card_tags = true;
            cx.notify();
        });
        draw_items_pane(vcx, &list, width, viewport_h, 3);
        let rich_expanded = vcx
            .debug_bounds("card-surface-0")
            .expect("expanded rich card");

        state.update(vcx, |st, cx| {
            st.show_card_abstract = false;
            st.show_card_tags = false;
            cx.notify();
        });
        draw_items_pane(vcx, &list, width, viewport_h, 3);
        let rich_compact_rows = vcx
            .debug_bounds("card-surface-0")
            .expect("compact-rows rich card");

        assert!(
            rich_compact_rows.size.height < rich_expanded.size.height,
            "disabling abstract & tags must shrink card height: disabled={rich_compact_rows:?} vs enabled={rich_expanded:?}"
        );
    }
}

#[gpui::test]
fn random_reveal_focuses_and_scrolls_in_both_table_and_card_views(cx: &mut TestAppContext) {
    let mut rng = Xorshift64Star::from_env(0x5EED_2E7E_A15C_2011, 0x5555_6666_7777_8888);
    let fixture = TempLibraryFixture::empty("random-reveal-scroll").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.card_fetch_site_icons = false;

    // Seed 48 items across 6 years so both Card and Table views require scrolling and grouping.
    const ITEM_COUNT: usize = 48;
    let years = ["2021", "2022", "2023", "2024", "2025", "2026"];
    for i in 0..ITEM_COUNT {
        let year = years[i % years.len()];
        let key = format!("REV{:05}", i + 1);
        let item = json!({
            "itemType": "journalArticle",
            "title": format!("Reveal Scroll Target {:02} ({year})", i + 1),
            "publicationTitle": "Journal of Scroll Verification",
            "date": format!("{year}-01-{:02}", (i % 28) + 1)
        });
        create_item(
            app.db(),
            item.as_object().unwrap(),
            Some(1),
            CreateItemOptions {
                key: Some(key),
                now_iso: None,
            },
        )
        .expect("create seeded item");
    }
    app.reload_all_sync();
    assert_eq!(app.items.len(), ITEM_COUNT);

    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

    let width = 760.0_f32;
    let height = 420.0_f32;
    vcx.simulate_resize(size(px(width), px(height)));
    draw_items_pane(vcx, &list, width, height, 2);

    for step in 0..16 {
        // Guarantee both views are exercised up front, then randomize.
        let mode = match step {
            0 => ViewMode::Cards,
            1 => ViewMode::Table,
            _ => rng.pick(&[ViewMode::Cards, ViewMode::Table]),
        };
        let group_by = match step {
            0 | 1 => GroupBy::Year,
            _ => rng.pick(&[GroupBy::None, GroupBy::Year]),
        };
        let leave_library_tab = rng.next_bool();

        // Pick targets spanning top, middle, and bottom of the 48-item library.
        let target_idx = match step % 3 {
            0 => rng.gen_range_usize(0, 6),
            1 => rng.gen_range_usize(18, 30),
            _ => rng.gen_range_usize(ITEM_COUNT - 6, ITEM_COUNT),
        };

        let mut collapse_groups = Vec::new();
        if group_by == GroupBy::Year {
            let count = rng.gen_range_usize(1, 4);
            for _ in 0..count {
                collapse_groups.push(rng.pick(&years).to_owned());
            }
        }

        let target_key = state.update(vcx, |st, cx| {
            st.set_view_mode(mode, cx);
            st.set_group_by(group_by, cx);
            if leave_library_tab {
                st.active_tab = ActiveTab::Settings;
            }
            st.collapsed_groups.clear();
            for g in &collapse_groups {
                st.collapsed_groups.insert(g.clone());
            }
            cx.notify();
            st.items[target_idx].key.clone()
        });
        draw_items_pane(vcx, &list, width, height, 1);

        let revealed = state.update(vcx, |st, cx| st.reveal_item(&target_key, cx));
        assert!(
            revealed,
            "step {step} ({mode:?}, {group_by:?}): reveal_item must locate {target_key}"
        );

        // Drive GPUI render so ItemsPaneView consumes pending_scroll_to_item and focuses itself.
        draw_items_pane(vcx, &list, width, height, 2);

        state.read_with(vcx, |st, _| {
            assert_eq!(
                st.active_tab,
                ActiveTab::Library,
                "step {step} ({mode:?}): reveal_item must switch active_tab to Library"
            );
            assert_eq!(
                st.primary_selected.as_deref(),
                Some(target_key.as_str()),
                "step {step} ({mode:?}): reveal_item must select {target_key}"
            );
            assert!(
                st.collapsed_groups.is_empty(),
                "step {step} ({mode:?}): reveal_item must expand all collapsed groups"
            );
            assert_eq!(
                st.pending_scroll_to_item(),
                None,
                "step {step} ({mode:?}): ItemsPaneView must consume pending_scroll_to_item"
            );
        });

        // Keyboard navigation (Down / Up) must work immediately after reveal without extra clicks.
        vcx.simulate_keystrokes("down");
        draw_items_pane(vcx, &list, width, height, 1);
        let after_down = state.read_with(vcx, |st, _| st.primary_selected.clone());
        if after_down.as_deref() != Some(target_key.as_str()) {
            assert!(
                after_down.is_some(),
                "step {step} ({mode:?}): Down must keep a valid selection"
            );
            vcx.simulate_keystrokes("up");
            draw_items_pane(vcx, &list, width, height, 1);
            let after_up = state.read_with(vcx, |st, _| st.primary_selected.clone());
            assert_eq!(
                after_up.as_deref(),
                Some(target_key.as_str()),
                "step {step} ({mode:?}): Up after Down must return to revealed item"
            );
        } else {
            // Revealed item was the last visible row: Up must move away, then Down returns.
            vcx.simulate_keystrokes("up");
            draw_items_pane(vcx, &list, width, height, 1);
            let after_up = state.read_with(vcx, |st, _| st.primary_selected.clone());
            assert!(
                after_up.is_some() && after_up.as_deref() != Some(target_key.as_str()),
                "step {step} ({mode:?}): Up from last row must move to previous item (got {after_up:?})"
            );
            vcx.simulate_keystrokes("down");
            draw_items_pane(vcx, &list, width, height, 1);
            let back = state.read_with(vcx, |st, _| st.primary_selected.clone());
            assert_eq!(
                back.as_deref(),
                Some(target_key.as_str()),
                "step {step} ({mode:?}): Down after Up must return to revealed item"
            );
        }
    }
}

fn advance_ms(cx: &mut TestAppContext, now_ms: &mut u64, dt_ms: u64) {
    *now_ms += dt_ms;
    cx.executor().advance_clock(Duration::from_millis(dt_ms));
    cx.run_until_parked();
}

fn pdf_popover_open(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> bool {
    cx.read(|cx| reader.read(cx).has_open_popover_for_test())
}

#[gpui::test]
fn random_reader_scroll_hover_guard_and_reading_view_annotations(cx: &mut TestAppContext) {
    let mut rng = Xorshift64Star::from_env(0x2EAD_E260_A2D0_0003, 0x9999_AAAA_BBBB_CCCC);
    let fixture = TempLibraryFixture::seeded("random-reader-guard-and-ann").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf = find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned();

    cx.executor().allow_parking();
    let harness = cx
        .update(|cx| ZnTestHarness::from_fixture(&fixture, cx))
        .expect("seeded harness mounts");
    let reader = cx.update(|cx| {
        harness.mount_reader(seed_keys::ATT_LANCET_PDF, "Full Text PDF", Some(pdf), cx)
    });

    for _ in 0..50 {
        cx.run_until_parked();
        if cx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        cx.read(|cx| reader.read(cx).is_ready_for_test()),
        "the demo PDF should finish loading"
    );

    let (cite_page, cite_idx, _) = cx
        .read(|cx| reader.read(cx).first_jumpable_citation_for_test())
        .expect("demo PDF has an in-text citation");

    let mut now_ms = 0u64;
    let mut scroll_until_ms = 0u64;

    // Part 1: Randomized scroll / hover-enter / hover-leave stress sequence in PDF view.
    // SCROLL_COOLDOWN = 300 ms, HOVER_DWELL = 180 ms, unpinned hide = 450 ms.
    for step in 0..24 {
        // Cover all 4 scenarios in the first 4 steps, then randomize.
        let scenario = if step < 4 {
            step
        } else {
            rng.gen_range_usize(0, 4)
        };

        match scenario {
            // Scroll burst + hover enter while suppressed -> must never open.
            0 => {
                reader.update(cx, |v, cx| v.note_scroll_activity_for_test(cx));
                scroll_until_ms = now_ms + 300;
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: scroll must immediately dismiss any unpinned popover"
                );

                let dt1 = rng.gen_range_u64(25, 220);
                advance_ms(cx, &mut now_ms, dt1);
                assert!(reader.update(cx, |v, cx| {
                    v.hover_citation_dwell_for_test(cite_page, cite_idx, cx)
                }));
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: hover during scroll cooldown must not open immediately"
                );

                if rng.next_bool() {
                    reader.update(cx, |v, cx| v.note_scroll_activity_for_test(cx));
                    scroll_until_ms = now_ms + 300;
                    let dt2 = rng.gen_range_u64(20, 200);
                    advance_ms(cx, &mut now_ms, dt2);
                }

                // Wait well past cooldown + dwell without a fresh hover enter: still closed.
                let wait = scroll_until_ms.saturating_sub(now_ms) + 230;
                advance_ms(cx, &mut now_ms, wait);
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: hover initiated while scroll-suppressed must never open later"
                );
            }
            // Brief hover enter then leave before 180 ms dwell -> must never flash open.
            1 => {
                if now_ms <= scroll_until_ms {
                    let wait = scroll_until_ms - now_ms + 30;
                    advance_ms(cx, &mut now_ms, wait);
                }
                if pdf_popover_open(cx, &reader) {
                    reader.update(cx, |v, cx| v.leave_hover_for_test(cx));
                    advance_ms(cx, &mut now_ms, 500);
                }
                assert!(reader.update(cx, |v, cx| {
                    v.hover_citation_dwell_for_test(cite_page, cite_idx, cx)
                }));
                let brief = rng.gen_range_u64(15, 140);
                advance_ms(cx, &mut now_ms, brief);
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: popover must not open before 180 ms dwell ({brief} ms)"
                );
                reader.update(cx, |v, cx| v.leave_hover_for_test(cx));
                advance_ms(cx, &mut now_ms, 260);
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: cancelled dwell must never open after leave"
                );
            }
            // Scroll interrupts an in-flight hover dwell -> cancels it cleanly.
            2 => {
                if now_ms <= scroll_until_ms {
                    let wait = scroll_until_ms - now_ms + 30;
                    advance_ms(cx, &mut now_ms, wait);
                }
                if pdf_popover_open(cx, &reader) {
                    reader.update(cx, |v, cx| v.leave_hover_for_test(cx));
                    advance_ms(cx, &mut now_ms, 500);
                }
                assert!(reader.update(cx, |v, cx| {
                    v.hover_citation_dwell_for_test(cite_page, cite_idx, cx)
                }));
                let partial = rng.gen_range_u64(20, 140);
                advance_ms(cx, &mut now_ms, partial);
                reader.update(cx, |v, cx| v.note_scroll_activity_for_test(cx));
                scroll_until_ms = now_ms + 300;
                advance_ms(cx, &mut now_ms, 220);
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: scroll during dwell must cancel hover popup"
                );
            }
            // Cooldown elapsed + full >= 180 ms dwell -> popover opens cleanly, then dismisses.
            _ => {
                if now_ms <= scroll_until_ms {
                    let wait = scroll_until_ms - now_ms + 30;
                    advance_ms(cx, &mut now_ms, wait);
                }
                if pdf_popover_open(cx, &reader) {
                    reader.update(cx, |v, cx| v.leave_hover_for_test(cx));
                    advance_ms(cx, &mut now_ms, 500);
                }
                assert!(!pdf_popover_open(cx, &reader));
                assert!(reader.update(cx, |v, cx| {
                    v.hover_citation_dwell_for_test(cite_page, cite_idx, cx)
                }));
                let pre = rng.gen_range_u64(15, 135);
                advance_ms(cx, &mut now_ms, pre);
                assert!(
                    !pdf_popover_open(cx, &reader),
                    "step {step}: popover opened early at {pre} ms"
                );
                advance_ms(cx, &mut now_ms, (180 - pre) + 30);
                assert!(
                    pdf_popover_open(cx, &reader),
                    "step {step}: popover must open cleanly after cooldown + 180 ms dwell"
                );

                if rng.next_bool() {
                    reader.update(cx, |v, cx| v.note_scroll_activity_for_test(cx));
                    scroll_until_ms = now_ms + 300;
                    assert!(
                        !pdf_popover_open(cx, &reader),
                        "step {step}: scroll must close open popover immediately"
                    );
                } else {
                    reader.update(cx, |v, cx| v.leave_hover_for_test(cx));
                    advance_ms(cx, &mut now_ms, 500);
                    assert!(
                        !pdf_popover_open(cx, &reader),
                        "step {step}: leave_hover must close popover after hide delay"
                    );
                }
            }
        }
    }

    // Ensure cooldown has cleared before entering Reading View.
    if now_ms <= scroll_until_ms {
        let wait = scroll_until_ms - now_ms + 40;
        advance_ms(cx, &mut now_ms, wait);
    }

    // Part 2: Switch to Reading View, verify scroll/hover guard, select text, and persist a highlight.
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));
    cx.run_until_parked();
    let rv_before = cx.read(|cx| reader.read(cx).reading_probe_for_test());
    assert!(rv_before.reading_view, "reader must enter Reading View");

    if let Some((raw_text, ref_indices)) =
        cx.read(|cx| reader.read(cx).first_reading_citation_for_test())
    {
        let hover = ReadingViewAction::HoverCitation {
            ref_indices,
            raw_text,
            x: 310.0,
            y: 220.0,
        };
        reader.update(cx, |v, cx| {
            v.reading_action_for_test(ReadingViewAction::ScrollActivity, cx);
            v.reading_action_for_test(hover.clone(), cx);
        });
        advance_ms(cx, &mut now_ms, 220);
        assert!(
            cx.read(|cx| reader
                .read(cx)
                .reading_probe_for_test()
                .hover_kind
                .is_none()),
            "Reading View hover must stay suppressed during scroll cooldown"
        );
        advance_ms(cx, &mut now_ms, 150);
        reader.update(cx, |v, cx| v.reading_action_for_test(hover, cx));
        advance_ms(cx, &mut now_ms, 210);
        assert_eq!(
            cx.read(|cx| reader.read(cx).reading_probe_for_test().hover_kind)
                .as_deref(),
            Some("citation"),
            "Reading View hover must open once scroll cooldown + dwell elapse"
        );
        reader.update(cx, |v, cx| {
            v.reading_action_for_test(ReadingViewAction::HoverEnd, cx);
        });
        advance_ms(cx, &mut now_ms, 500);
    }

    let base_count = cx.read(|cx| reader.read(cx).reading_probe_for_test().annotation_count);
    let (sample_page, phrase) = reader
        .update(cx, |v, _| v.reading_sample_phrase_for_test())
        .expect("demo article has selectable Reading View text");
    let selected = reader.update(cx, |v, cx| {
        v.select_reading_text_for_test(sample_page, &phrase, cx)
    });
    assert!(selected, "Reading View text selection must succeed");

    let picked = cx.read(|cx| reader.read(cx).reading_probe_for_test());
    assert!(picked.has_selection && picked.has_floating_bar);
    assert_eq!(picked.selected_text.as_deref(), Some(phrase.as_str()));

    let color_idx = rng.gen_range_usize(0, 8);
    let comment = "randomized reading view highlight";
    let committed = reader.update(cx, |v, cx| {
        v.commit_selection_for_test(color_idx, comment, cx)
    });
    assert!(
        committed,
        "committing Reading View selection must add a highlight"
    );

    let after = cx.read(|cx| reader.read(cx).reading_probe_for_test());
    assert_eq!(after.annotation_count, base_count + 1);
    assert!(!after.has_selection && !after.has_floating_bar);

    let live_anns = cx.read(|cx| reader.read(cx).annotations_for_test());
    let created = live_anns
        .iter()
        .find(|a| a.text.as_deref() == Some(phrase.as_str()) && a.comment == comment)
        .expect("created highlight must be present in reader annotations");
    assert_eq!(created.annotation_type, "highlight");
    assert!(
        !created.rects.is_empty(),
        "highlight must carry PDF rectangles"
    );

    // Verify highlight remains visible when toggling back to PDF view and persists to SQLite.
    reader.update(cx, |v, cx| v.set_reading_view(false, cx));
    cx.run_until_parked();
    assert!(
        cx.read(|cx| reader.read(cx).annotations_for_test())
            .iter()
            .any(|a| a.text.as_deref() == Some(phrase.as_str()) && a.comment == comment),
        "highlight must stay synced when switching from Reading View to PDF view"
    );

    for _ in 0..12 {
        advance_ms(cx, &mut now_ms, 500);
    }
    let db = fixture.open_db().expect("open fixture db");
    let persisted =
        get_annotations(&db, seed_keys::ATT_LANCET_PDF).expect("read persisted annotations");
    assert!(
        persisted.iter().any(|a| {
            a["type"].as_str() == Some("highlight")
                && a["text"].as_str() == Some(phrase.as_str())
                && a["comment"].as_str() == Some(comment)
        }),
        "Reading View highlight must persist to the attachment's SQLite annotations: {persisted:?}"
    );
}

fn send_wheel(vcx: &mut VisualTestContext, pos: gpui::Point<gpui::Pixels>, dy: f32) {
    vcx.simulate_event(ScrollEvent {
        position: pos,
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
}

fn draw_reader_frame(vcx: &mut VisualTestContext, reader: &Entity<ReaderView>, w: f32, h: f32) {
    let view = reader.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(w), px(h)), move |_, _| {
        view.into_element()
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn scroll_smoothness_invariants_across_lists_pdf_and_reading_view(cx: &mut TestAppContext) {
    // -------------------------------------------------------------------------
    // Surfaces 1 & 2: Library Lists — Card View & Classic Table (140 items)
    // -------------------------------------------------------------------------
    {
        let fixture = seed_large_library(140).expect("seed 140-item library");
        let _env = EnvIsolationGuard::enter(Some(&fixture));
        let mut app =
            AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
        app.card_fetch_site_icons = false;
        app.group_by = GroupBy::None;
        app.reload_all_sync();
        assert!(
            app.items.len() >= 120,
            "expected >= 120 items for list scroll smoothness check, got {}",
            app.items.len()
        );

        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        let list_state = state.clone();
        let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

        let list_w = 1000.0_f32;
        let list_h = 700.0_f32;
        let wheel_pos = point(px(400.), px(400.));
        vcx.simulate_resize(size(px(list_w), px(list_h)));

        for mode in [ViewMode::Cards, ViewMode::Table] {
            state.update(vcx, |st, cx| st.set_view_mode(mode, cx));
            draw_items_pane(vcx, &list, list_w, list_h, 2);

            assert!(
                vcx.read(|cx| list.read(cx).scrollbar_geometry().is_some()),
                "{mode:?}: 140-item list must be scrollable"
            );
            let start_frac = vcx
                .read(|cx| list.read(cx).scroll_fraction())
                .expect("initial scroll fraction");
            assert!(
                start_frac <= 0.01,
                "{mode:?}: expected initial scroll fraction near 0, got {start_frac}"
            );

            // Rapid downward wheel burst: monotonic progress without sticking or resetting to 0.
            let mut prev_frac = start_frac;
            let mut advanced_down = 0usize;
            for step in 0..10 {
                send_wheel(vcx, wheel_pos, -280.0);
                vcx.executor().advance_clock(Duration::from_millis(16));
                draw_items_pane(vcx, &list, list_w, list_h, 1);
                let frac = vcx
                    .read(|cx| list.read(cx).scroll_fraction())
                    .expect("scroll fraction during downward burst");
                assert!(
                    frac >= prev_frac - 0.001,
                    "{mode:?} down step {step}: scroll jumped backwards/reset ({prev_frac} -> {frac})"
                );
                if frac > prev_frac + 1e-4 {
                    advanced_down += 1;
                }
                prev_frac = frac;
            }
            let mid_frac = prev_frac;
            assert!(
                advanced_down >= 6 && mid_frac > 0.05,
                "{mode:?}: downward scroll stalled (advanced={advanced_down}, mid_frac={mid_frac})"
            );

            // Mid-scroll selection + toast notification must NOT reset scroll position or panic.
            state.update(vcx, |st, cx| {
                let target_idx = 20.min(st.items.len().saturating_sub(1));
                let target_key = st.items[target_idx].key.clone();
                st.select_item(target_key, target_idx, false, false, cx);
                st.toast(
                    "Mid-scroll notification",
                    Some("Background sync completed".to_owned()),
                    ToastKind::Info,
                    cx,
                );
            });
            draw_items_pane(vcx, &list, list_w, list_h, 2);
            let after_notify = vcx
                .read(|cx| list.read(cx).scroll_fraction())
                .expect("scroll fraction after mid-scroll selection/toast");
            assert!(
                after_notify > 0.04 && (after_notify - mid_frac).abs() < 0.02,
                "{mode:?}: mid-scroll selection/toast altered scroll offset ({mid_frac} -> {after_notify})"
            );

            // Rapid upward wheel burst: monotonic return back to the top.
            let mut prev_up = after_notify;
            let mut advanced_up = 0usize;
            for step in 0..12 {
                send_wheel(vcx, wheel_pos, 280.0);
                vcx.executor().advance_clock(Duration::from_millis(16));
                draw_items_pane(vcx, &list, list_w, list_h, 1);
                let frac = vcx
                    .read(|cx| list.read(cx).scroll_fraction())
                    .expect("scroll fraction during upward burst");
                assert!(
                    frac <= prev_up + 0.001,
                    "{mode:?} up step {step}: scroll jumped downward ({prev_up} -> {frac})"
                );
                if frac + 1e-4 < prev_up {
                    advanced_up += 1;
                }
                prev_up = frac;
            }
            assert!(
                advanced_up >= 6 && prev_up < 0.02,
                "{mode:?}: upward scroll failed to return cleanly (advanced={advanced_up}, end_frac={prev_up})"
            );
        }
    }

    // -------------------------------------------------------------------------
    // Surfaces 3 & 4: PDF View & Reading View (multi-page demo-article.pdf)
    // -------------------------------------------------------------------------
    {
        let fixture = TempLibraryFixture::seeded("scroll-smoothness-reader").expect("fixture");
        let _env = EnvIsolationGuard::enter(Some(&fixture));
        let pdf = find_repo_demo_pdf()
            .expect("demo-article.pdf must exist in the repository")
            .to_string_lossy()
            .into_owned();

        cx.executor().allow_parking();
        let mut app =
            AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
        app.reader_scroll_mode = "vertical".to_owned();
        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        let st = state.clone();

        let win_w = 1200.0_f32;
        let win_h = 800.0_f32;
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                seed_keys::ATT_LANCET_PDF.to_owned(),
                "Full Text PDF".to_owned(),
                Some(pdf),
                st,
                cx,
            )
        });
        vcx.simulate_resize(size(px(win_w), px(win_h)));

        for _ in 0..50 {
            vcx.run_until_parked();
            if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
                break;
            }
            vcx.executor().advance_clock(Duration::from_millis(100));
        }
        assert!(
            vcx.read(|cx| reader.read(cx).is_ready_for_test()),
            "demo PDF must finish loading"
        );

        reader.update(vcx, |v, cx| {
            v.set_reading_view(false, cx);
            v.set_sidebar_open_for_test(false, cx);
        });
        vcx.executor().advance_clock(Duration::from_millis(50));
        vcx.run_until_parked();
        draw_reader_frame(vcx, &reader, win_w, win_h);
        draw_reader_frame(vcx, &reader, win_w, win_h);

        let pane_center = vcx
            .read(|cx| reader.read(cx).pane_bounds_for_test())
            .expect("PDF canvas pane bounds painted")
            .center();
        let (cite_page, cite_idx, _) = vcx
            .read(|cx| reader.read(cx).first_jumpable_citation_for_test())
            .expect("demo PDF has an in-text citation");

        // PDF View: rapid downward scroll burst across pages + hover suppression guard.
        let mut prev_pdf_y = vcx.read(|cx| reader.read(cx).nav_location_for_test().1);
        let mut pdf_advanced_down = 0usize;
        let mut pdf_max_page = 0usize;
        for step in 0..10 {
            send_wheel(vcx, pane_center, -260.0);
            vcx.executor().advance_clock(Duration::from_millis(16));
            draw_reader_frame(vcx, &reader, win_w, win_h);

            let (page, scroll_y, in_rv) = vcx.read(|cx| reader.read(cx).nav_location_for_test());
            assert!(!in_rv, "PDF scroll burst must stay in PDF view");
            assert!(
                scroll_y >= prev_pdf_y - 1.0,
                "PDF down step {step}: scroll jumped backwards/reset ({prev_pdf_y} -> {scroll_y})"
            );
            if scroll_y > prev_pdf_y + 1.0 {
                pdf_advanced_down += 1;
            }
            pdf_max_page = pdf_max_page.max(page);
            prev_pdf_y = scroll_y;

            if step == 3 {
                assert!(reader.update(vcx, |v, cx| {
                    v.hover_citation_dwell_for_test(cite_page, cite_idx, cx)
                }));
                assert!(
                    !vcx.read(|cx| reader.read(cx).has_open_popover_for_test()),
                    "PDF hover popover must stay suppressed during rapid scroll"
                );
            }
        }
        let pdf_peak_y = prev_pdf_y;
        assert!(
            pdf_advanced_down >= 6 && pdf_peak_y > 1200.0 && pdf_max_page > 0,
            "PDF scroll did not smoothly cross pages (advanced={pdf_advanced_down}, peak_y={pdf_peak_y}, max_page={pdf_max_page})"
        );
        // Hover queued during the rapid scroll burst must still stay closed after dwell elapses.
        vcx.executor().advance_clock(Duration::from_millis(220));
        vcx.run_until_parked();
        assert!(
            !vcx.read(|cx| reader.read(cx).has_open_popover_for_test()),
            "PDF hover triggered mid-scroll must not open later"
        );

        // PDF View: rapid upward scroll burst back toward top.
        let mut prev_pdf_up = pdf_peak_y;
        let mut pdf_advanced_up = 0usize;
        for step in 0..12 {
            send_wheel(vcx, pane_center, 260.0);
            vcx.executor().advance_clock(Duration::from_millis(16));
            draw_reader_frame(vcx, &reader, win_w, win_h);

            let (_, scroll_y, _) = vcx.read(|cx| reader.read(cx).nav_location_for_test());
            assert!(
                scroll_y <= prev_pdf_up + 1.0,
                "PDF up step {step}: scroll jumped downward ({prev_pdf_up} -> {scroll_y})"
            );
            if scroll_y + 1.0 < prev_pdf_up {
                pdf_advanced_up += 1;
            }
            prev_pdf_up = scroll_y;
        }
        assert!(
            pdf_advanced_up >= 6 && prev_pdf_up < pdf_peak_y * 0.25,
            "PDF upward scroll failed to return cleanly (advanced={pdf_advanced_up}, end_y={prev_pdf_up}, peak={pdf_peak_y})"
        );

        // PDF canvas virtualization & cache invariant over a 100-page document.
        let mut canvas_cache = PdfCanvasLayoutCache::new();
        let canvas_params = CanvasLayoutParams {
            spread_mode: SpreadMode::None,
            scroll_mode: ScrollMode::Vertical,
            zoom: 1.0,
            view_w: win_w,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let total_extent = canvas_cache
            .get_or_compute(100, canvas_params, |i| i, |_| 0, |_, _| (612.0, 792.0))
            .total_extent;
        assert!(total_extent > 70_000.0);
        for step in 0..20 {
            let y = (step as f32 / 19.0) * (total_extent - win_h).max(0.0);
            let geom = canvas_cache.get_or_compute(
                100,
                canvas_params,
                |i| i,
                |_| 0,
                |_, _| (612.0, 792.0),
            );
            let visible = geom.visible_row_range(y, y + win_h);
            assert!(
                !visible.is_empty() && visible.len() <= 3,
                "PDF visible page window must stay bounded at y={y}: {visible:?}"
            );
        }
        assert_eq!(
            canvas_cache.recompute_count(),
            1,
            "PDF canvas geometry cache must not thrash across scroll frames"
        );

        // Reading View: switch mode, rapid downward + upward wheel bursts + hover suppression.
        vcx.executor().advance_clock(Duration::from_millis(400));
        vcx.run_until_parked();
        reader.update(vcx, |v, cx| v.set_reading_view(true, cx));
        vcx.executor().advance_clock(Duration::from_millis(50));
        vcx.run_until_parked();
        draw_reader_frame(vcx, &reader, win_w, win_h);
        draw_reader_frame(vcx, &reader, win_w, win_h);

        assert!(
            vcx.read(|cx| reader.read(cx).reading_probe_for_test().reading_view),
            "reader must be in Reading View"
        );
        let rv_cite = vcx.read(|cx| reader.read(cx).first_reading_citation_for_test());
        let mut prev_rv_y = vcx.read(|cx| reader.read(cx).reading_scroll_y_for_test());
        assert!(
            prev_rv_y <= 1.0,
            "Reading View should start at top, got {prev_rv_y}"
        );

        let mut rv_advanced_down = 0usize;
        for step in 0..8 {
            send_wheel(vcx, pane_center, -180.0);
            vcx.executor().advance_clock(Duration::from_millis(16));
            draw_reader_frame(vcx, &reader, win_w, win_h);

            let y = vcx.read(|cx| reader.read(cx).reading_scroll_y_for_test());
            assert!(
                y >= prev_rv_y - 1.0,
                "Reading View down step {step}: scroll jumped backwards/reset ({prev_rv_y} -> {y})"
            );
            if y > prev_rv_y + 1.0 {
                rv_advanced_down += 1;
            }
            prev_rv_y = y;

            if step == 3
                && let Some((ref raw_text, ref ref_indices)) = rv_cite
            {
                let hover = ReadingViewAction::HoverCitation {
                    ref_indices: ref_indices.clone(),
                    raw_text: raw_text.clone(),
                    x: 320.0,
                    y: 220.0,
                };
                reader.update(vcx, |v, cx| v.reading_action_for_test(hover, cx));
                assert!(
                    vcx.read(|cx| reader
                        .read(cx)
                        .reading_probe_for_test()
                        .hover_kind
                        .is_none()),
                    "Reading View hover popover must stay suppressed during rapid scroll"
                );
            }
        }
        let rv_peak_y = prev_rv_y;
        assert!(
            rv_advanced_down >= 5 && rv_peak_y > 500.0,
            "Reading View downward scroll stalled (advanced={rv_advanced_down}, peak_y={rv_peak_y})"
        );

        let mut prev_rv_up = rv_peak_y;
        let mut rv_advanced_up = 0usize;
        for step in 0..10 {
            send_wheel(vcx, pane_center, 180.0);
            vcx.executor().advance_clock(Duration::from_millis(16));
            draw_reader_frame(vcx, &reader, win_w, win_h);

            let y = vcx.read(|cx| reader.read(cx).reading_scroll_y_for_test());
            assert!(
                y <= prev_rv_up + 1.0,
                "Reading View up step {step}: scroll jumped downward ({prev_rv_up} -> {y})"
            );
            if y + 1.0 < prev_rv_up {
                rv_advanced_up += 1;
            }
            prev_rv_up = y;
        }
        assert!(
            rv_advanced_up >= 5 && prev_rv_up < rv_peak_y * 0.25,
            "Reading View upward scroll failed to return cleanly (advanced={rv_advanced_up}, end_y={prev_rv_up}, peak={rv_peak_y})"
        );

        // Reading View virtualization (`BlockHeightIndex`) bound & monotonic slice invariants.
        let block_heights: Vec<f32> = (0..200).map(|i| 48.0 + ((i % 5) as f32) * 24.0).collect();
        let index = BlockHeightIndex::from_heights(block_heights, 14.0, 32.0);
        let mut prev_start = 0usize;
        for step in 0..20 {
            let y = (step as f32 / 19.0) * index.total_height();
            let slice = index.visible_slice(y, win_h, 400.0, 400.0, 1200.0);
            assert!(
                slice.end > slice.start && (slice.end - slice.start) <= 40,
                "Reading View mounted slice must stay bounded at y={y}: {slice:?}"
            );
            assert!(
                slice.start >= prev_start,
                "Reading View visible slice start regressed ({prev_start} -> {})",
                slice.start
            );
            assert!(
                slice.top_spacer >= 0.0
                    && slice.bottom_spacer >= 0.0
                    && (slice.total_height - index.total_height()).abs() < 0.01,
                "Reading View spacer geometry invariant broken: {slice:?}"
            );
            prev_start = slice.start;
        }
    }
}
