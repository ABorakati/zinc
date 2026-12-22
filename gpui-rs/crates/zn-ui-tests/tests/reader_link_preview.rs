//! Right-clicking an internal or external PDF link in either PDF view or Reading View opens a
//! persistent (pinned) preview card without triggering a page context menu; left-clicking a link
//! follows it immediately (recording Back/Forward history for internal links). Hovering a link
//! never opens a preview card, while citations and figure mentions continue to open on hover.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, point, px,
    size,
};
use zn_ui_reader::citations_overlay::PopoverAction;
use zn_ui_reader::{LinkCardProbe, NormalizedRect, ReaderView, ReadingViewAction};
use zn_ui_state::AppState;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};
use zn_ui_tests::ZnTestHarness;

/// The demo article has three A4 pages; its outline puts "References" on the second page at
/// y = 605.77 pt from the bottom of 841.92 pt.
const REFERENCES_Y: f32 = 1.0 - 605.77 / 841.92;
const SCALE: f32 = 2.0;

struct Rig {
    reader: Entity<ReaderView>,
    _harness: ZnTestHarness,
    _env: EnvIsolationGuard,
}

fn open_demo_reader(cx: &mut TestAppContext) -> Rig {
    let env = EnvIsolationGuard::enter(None);
    let pdf = find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned();
    cx.executor().allow_parking();
    let harness = cx
        .update(|cx| ZnTestHarness::demo(cx))
        .expect("demo harness mounts");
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
    reader.update(cx, |v, cx| v.set_reading_view(false, cx));
    Rig {
        reader,
        _harness: harness,
        _env: env,
    }
}

fn card(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> Option<LinkCardProbe> {
    cx.read(|cx| reader.read(cx).link_card_for_test())
}

/// Wait until every page the card shows is in the page cache.
fn wait_rendered(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> LinkCardProbe {
    for _ in 0..100 {
        cx.run_until_parked();
        if let Some(probe) = card(cx, reader).filter(|p| p.rendered.iter().all(|r| *r)) {
            return probe;
        }
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    panic!("the card's pages should render: {:?}", card(cx, reader));
}

fn sample_anchor() -> NormalizedRect {
    NormalizedRect {
        x: 0.6,
        y: 0.31,
        w: 0.02,
        h: 0.014,
    }
}

fn right_click_internal(
    cx: &mut TestAppContext,
    reader: &Entity<ReaderView>,
    target_page: usize,
    target_y: Option<f32>,
) {
    reader.update(cx, |v, cx| {
        v.right_click_internal_link_for_test(0, sample_anchor(), target_page, target_y, SCALE, cx)
    });
}

fn press(cx: &mut TestAppContext, reader: &Entity<ReaderView>, action: PopoverAction) {
    reader.update(cx, |v, cx| v.popover_action_for_test(action, cx));
}

#[gpui::test]
fn right_clicking_pdf_internal_link_opens_pinned_card_grows_switches_and_dismisses(
    cx: &mut TestAppContext,
) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    assert!(card(cx, reader).is_none());

    // Right-clicking an internal link opens a pinned scrollable link card onto the target page.
    right_click_internal(cx, reader, 1, Some(REFERENCES_Y));
    let probe = card(cx, reader).expect("the link card opens on right-click");
    assert_eq!((probe.target_page, probe.target_y), (1, Some(REFERENCES_Y)));
    assert_eq!((probe.first_page, probe.last_page), (1, 1), "only the target page at first");
    assert!(probe.pinned, "a right-clicked link card starts pinned");
    let r = probe.region;
    assert!(
        r.y < REFERENCES_Y && REFERENCES_Y < r.y + r.h,
        "the window starts at the destination: {r:?}"
    );
    assert!(r.w > 0.5, "the window spans the text block, not one column: {r:?}");

    let probe = wait_rendered(cx, reader);
    assert_eq!(probe.rendered, vec![true]);

    // Moving the pointer off the link or card never auto-closes a pinned link card.
    reader.update(cx, |v, cx| {
        v.move_mouse_onto_card_for_test(cx);
        v.unhover_link_for_test(cx);
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_some(), "pinned link card stays open when pointer leaves");

    // Scrolling past the bottom (or Show page 3) brings in the next page, rendered on demand.
    press(cx, reader, PopoverAction::ShowAdjacentPage { previous: false });
    let probe = card(cx, reader).expect("card still open");
    assert_eq!((probe.first_page, probe.last_page), (1, 2));
    assert_eq!(wait_rendered(cx, reader).rendered, vec![true, true]);

    // One page each way at most; asking again changes nothing.
    press(cx, reader, PopoverAction::ShowAdjacentPage { previous: false });
    assert_eq!(card(cx, reader).map(|p| p.last_page), Some(2));

    press(cx, reader, PopoverAction::ShowAdjacentPage { previous: true });
    let probe = wait_rendered(cx, reader);
    assert_eq!((probe.first_page, probe.last_page), (0, 2));
    assert_eq!(probe.rendered, vec![true, true, true]);

    // Right-clicking another internal link switches the pinned card to the new target.
    right_click_internal(cx, reader, 2, Some(0.25));
    let switched = wait_rendered(cx, reader);
    assert_eq!((switched.target_page, switched.first_page, switched.last_page), (2, 2, 2));
    assert!(switched.pinned);

    // Dismissing via Close, Escape, and clicking outside the card all close cleanly.
    press(cx, reader, PopoverAction::Close);
    assert!(card(cx, reader).is_none(), "Close button dismisses the card");

    right_click_internal(cx, reader, 1, Some(REFERENCES_Y));
    assert!(card(cx, reader).is_some());
    reader.update(cx, |v, cx| v.press_escape_for_test(cx));
    assert!(card(cx, reader).is_none(), "Escape dismisses the card");

    right_click_internal(cx, reader, 1, Some(REFERENCES_Y));
    assert!(card(cx, reader).is_some());
    reader.update(cx, |v, cx| v.click_outside_popover_for_test(cx));
    assert!(card(cx, reader).is_none(), "clicking outside on the canvas dismisses the card");
}

#[gpui::test]
fn left_clicking_pdf_internal_link_follows_directly_and_records_history(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;

    // Open a preview card first to confirm left-clicking a link also dismisses it.
    right_click_internal(cx, reader, 2, Some(0.2));
    assert!(card(cx, reader).is_some());

    reader.update(cx, |v, cx| {
        v.left_click_internal_link_for_test(1, Some(REFERENCES_Y), cx);
    });
    assert!(card(cx, reader).is_none(), "left-clicking a link closes any open preview card");

    let (page, _scroll_y, reading_view) = cx.read(|cx| reader.read(cx).nav_location_for_test());
    assert!(!reading_view);
    assert_eq!(page, 1, "left-clicking an internal link jumps directly to its destination page");
    assert!(
        cx.read(|cx| reader.read(cx).can_go_back_for_test()),
        "following an internal link records Back history"
    );

    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    let (back_page, _, _) = cx.read(|cx| reader.read(cx).nav_location_for_test());
    assert_eq!(back_page, 0);
    assert!(cx.read(|cx| reader.read(cx).can_go_forward_for_test()));

    reader.update(cx, |v, cx| v.press_forward_for_test(cx));
    let (fwd_page, _, _) = cx.read(|cx| reader.read(cx).nav_location_for_test());
    assert_eq!(fwd_page, 1);
}

#[gpui::test]
fn right_clicking_pdf_external_link_opens_pinned_card_until_dismissed(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    assert!(cx.read(|cx| reader.read(cx).external_link_card_for_test()).is_none());

    reader.update(cx, |v, cx| {
        v.right_click_external_link_for_test(
            0,
            sample_anchor(),
            "https://example.org/zinc".to_owned(),
            cx,
        );
    });
    assert_eq!(
        cx.read(|cx| reader.read(cx).external_link_card_for_test()),
        Some(("https://example.org/zinc".to_owned(), true)),
        "right-clicking an external link opens a pinned URL preview card"
    );

    // Moving away does not auto-close the pinned external link card.
    reader.update(cx, |v, cx| v.unhover_link_for_test(cx));
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| reader.read(cx).external_link_card_for_test()),
        Some(("https://example.org/zinc".to_owned(), true))
    );

    // Copy keeps the card usable; Escape closes it.
    press(
        cx,
        reader,
        PopoverAction::CopyExternalUrl("https://example.org/zinc".to_owned()),
    );
    reader.update(cx, |v, cx| v.press_escape_for_test(cx));
    assert!(cx.read(|cx| reader.read(cx).external_link_card_for_test()).is_none());
}

#[gpui::test]
fn reading_view_internal_link_right_click_preview_and_left_click_follow(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));
    assert!(cx.read(|cx| reader.read(cx).reading_probe_for_test().reading_view));
    assert!(card(cx, reader).is_none());

    // Right-clicking an internal link in Reading View opens the pinned scrollable target-page card.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::PreviewInternalLink {
                source_page: 0,
                link_index: 0,
                target_page: 1,
                target_y: Some(REFERENCES_Y),
                x: 320.0,
                y: 240.0,
            },
            cx,
        );
    });
    let rv_probe = cx.read(|cx| reader.read(cx).reading_probe_for_test());
    assert_eq!(rv_probe.hover_kind.as_deref(), Some("internal_link"));
    assert_eq!(rv_probe.hover_anchor, Some((320.0, 240.0)));
    let lc = wait_rendered(cx, reader);
    assert_eq!((lc.target_page, lc.first_page, lc.last_page), (1, 1, 1));
    assert!(lc.pinned, "right-clicking a link in Reading View opens its card pinned");
    assert_eq!(lc.rendered, vec![true]);

    // Moving away from the link or card, or hovering a citation, never dismisses or replaces the
    // pinned link card.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::HoverEnd, cx);
        v.reading_action_for_test(ReadingViewAction::CardHover(false), cx);
        v.reading_action_for_test(
            ReadingViewAction::HoverCitation {
                ref_indices: vec![1],
                raw_text: "[1]".to_owned(),
                x: 150.0,
                y: 120.0,
            },
            cx,
        );
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| reader.read(cx).reading_probe_for_test().hover_kind)
            .as_deref(),
        Some("internal_link"),
        "pinned link card stays open while pointer moves away or over citations"
    );

    // Expanding adds the neighbouring page in the cache.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::Popover(PopoverAction::ShowAdjacentPage { previous: false }),
            cx,
        );
    });
    let lc = wait_rendered(cx, reader);
    assert_eq!((lc.first_page, lc.last_page), (1, 2));
    assert_eq!(lc.rendered, vec![true, true]);

    // Clicking Go to (or a page in the card) jumps INSIDE Reading View and pushes Back history.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::Popover(PopoverAction::JumpToPageAt {
                page: 1,
                y_frac: REFERENCES_Y,
            }),
            cx,
        );
    });
    assert!(card(cx, reader).is_none(), "Go to closes the card");
    let (page, _scroll_y, still_reading) = cx.read(|cx| reader.read(cx).nav_location_for_test());
    assert!(still_reading, "Go to inside Reading View keeps Reading View active");
    assert_eq!(page, 1);
    assert!(
        cx.read(|cx| reader.read(cx).can_go_back_for_test()),
        "Go to records Back history"
    );

    // Back returns to page 0 inside Reading View.
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    let (back_page, _back_y, back_reading) =
        cx.read(|cx| reader.read(cx).nav_location_for_test());
    assert!(back_reading);
    assert_eq!(back_page, 0);

    // Left-clicking an internal link in Reading View follows it immediately without opening a card.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::ClickInternalLink {
                source_page: 0,
                link_index: 1,
                target_page: 2,
                target_y: Some(0.25),
            },
            cx,
        );
    });
    assert!(card(cx, reader).is_none(), "left-clicking follows the link instead of opening a card");
    let (jumped_page, _, still_reading) = cx.read(|cx| reader.read(cx).nav_location_for_test());
    assert!(still_reading);
    assert_eq!(jumped_page, 2);
    assert!(cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // Opening again on right-click and dismissing via outside click / Escape / Close works cleanly.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::PreviewInternalLink {
                source_page: 2,
                link_index: 0,
                target_page: 0,
                target_y: Some(0.1),
                x: 200.0,
                y: 180.0,
            },
            cx,
        );
    });
    assert!(card(cx, reader).is_some());
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::DismissPopover, cx);
    });
    assert!(card(cx, reader).is_none());
}

#[gpui::test]
fn reading_view_external_link_right_click_stays_open_until_dismissed(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::PreviewExternalLink {
                source_page: 0,
                link_index: 0,
                url: "https://example.org/zinc".to_owned(),
                x: 280.0,
                y: 190.0,
            },
            cx,
        );
    });
    let probe = cx.read(|cx| reader.read(cx).reading_probe_for_test());
    assert_eq!(probe.hover_kind.as_deref(), Some("external_link"));
    assert_eq!(probe.hover_anchor, Some((280.0, 190.0)));
    assert_eq!(
        cx.read(|cx| reader.read(cx).external_link_card_for_test()),
        Some(("https://example.org/zinc".to_owned(), true))
    );

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::HoverEnd, cx);
        v.reading_action_for_test(ReadingViewAction::CardHover(false), cx);
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| reader.read(cx).reading_probe_for_test().hover_kind)
            .as_deref(),
        Some("external_link"),
        "right-clicked external link card stays open until dismissed"
    );

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::DismissPopover, cx);
    });
    assert_eq!(
        cx.read(|cx| reader.read(cx).reading_probe_for_test().hover_kind),
        None
    );
    assert!(cx.read(|cx| reader.read(cx).external_link_card_for_test()).is_none());
}

#[gpui::test]
fn hovering_onto_citation_card_body_keeps_card_open_in_pdf_and_reading_view(
    cx: &mut TestAppContext,
) {
    const WINDOW_W: f32 = 1200.0;
    const WINDOW_H: f32 = 800.0;

    let fixture = TempLibraryFixture::seeded("hover-card-occlude").expect("seeded fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf = find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned();

    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            seed_keys::ATT_LANCET_PDF.to_owned(),
            "Full Text PDF".to_owned(),
            Some(pdf),
            st,
            cx,
        )
    });
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));

    let redraw = |vcx: &mut VisualTestContext, _reader: &Entity<ReaderView>| {
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    };

    for _ in 0..50 {
        vcx.run_until_parked();
        if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        vcx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        vcx.read(|cx| reader.read(cx).is_ready_for_test()),
        "the demo PDF should finish loading"
    );

    // 1. PDF view: open an unpinned citation hover card, then move the real mouse pointer onto
    //    `reader-citation-popover-body`. Previously `.occlude()` on the inner body broke hit
    //    testing before reaching `reader-anchored-popover-host`, causing the card to close.
    reader.update(vcx, |v, cx| v.set_reading_view(false, cx));
    redraw(vcx, &reader);

    let (page, c_idx, _) = vcx
        .read(|cx| reader.read(cx).first_jumpable_citation_for_test())
        .expect("demo PDF has a jumpable citation");
    let cite_y = vcx
        .read(|cx| reader.read(cx).citation_hit_y_for_test(page, c_idx))
        .unwrap_or(0.0);
    reader.update(vcx, |v, cx| {
        v.follow_internal_link_for_test(page, (cite_y - 0.25).clamp(0.0, 0.8), cx);
    });
    redraw(vcx, &reader);
    redraw(vcx, &reader);

    assert!(reader.update(vcx, |v, cx| v.hover_citation_for_test(page, c_idx, cx)));
    redraw(vcx, &reader);

    let bounds = vcx
        .read(|cx| reader.read(cx).popover_bounds_for_test())
        .expect("unpinned citation hover card should paint with measurable bounds");
    assert!(
        f32::from(bounds.size.height) > 80.0,
        "citation card should include header and body: {bounds:?}"
    );

    let body_pt = point(
        bounds.origin.x + bounds.size.width * 0.5,
        bounds.origin.y + bounds.size.height * 0.65,
    );
    reader.update(vcx, |v, cx| v.unhover_link_for_test(cx));
    vcx.simulate_mouse_move(body_pt, None, Modifiers::default());
    vcx.executor().advance_clock(Duration::from_millis(700));
    vcx.run_until_parked();
    assert!(
        vcx.read(|cx| reader.read(cx).has_open_popover_for_test()),
        "moving the mouse onto reader-citation-popover-body must keep the PDF hover card open"
    );

    // Moving the real mouse pointer outside the card lets the 450 ms hide timer dismiss it.
    vcx.simulate_mouse_move(point(px(4.), px(4.)), None, Modifiers::default());
    vcx.executor().advance_clock(Duration::from_millis(700));
    vcx.run_until_parked();
    assert!(
        !vcx.read(|cx| reader.read(cx).has_open_popover_for_test()),
        "moving the mouse off the unpinned PDF citation card should close it"
    );

    // 2. Reading View: verify the same real-mouse hover retention over `reading-hover-card`.
    reader.update(vcx, |v, cx| v.set_reading_view(true, cx));
    redraw(vcx, &reader);
    let (raw_cite, cite_refs) = vcx
        .read(|cx| reader.read(cx).first_reading_citation_for_test())
        .unwrap_or_else(|| ("[1]".to_owned(), vec![1]));
    reader.update(vcx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::HoverCitation {
                ref_indices: cite_refs,
                raw_text: raw_cite,
                x: 320.0,
                y: 200.0,
            },
            cx,
        );
    });
    vcx.executor().advance_clock(Duration::from_millis(200));
    vcx.run_until_parked();
    redraw(vcx, &reader);
    assert!(vcx.read(|cx| reader.read(cx).has_open_popover_for_test()));

    // Anchored TopLeft at (308, 200) with 6 px top hover-bridge padding and width 360,
    // so (480, 275) lands squarely inside `reader-citation-popover-body`.
    reader.update(vcx, |v, cx| v.reading_action_for_test(ReadingViewAction::HoverEnd, cx));
    vcx.simulate_mouse_move(point(px(480.), px(275.)), None, Modifiers::default());
    vcx.executor().advance_clock(Duration::from_millis(700));
    vcx.run_until_parked();
    assert!(
        vcx.read(|cx| reader.read(cx).has_open_popover_for_test()),
        "moving the mouse onto reader-citation-popover-body in Reading View must keep the card open"
    );

    vcx.simulate_mouse_move(point(px(4.), px(4.)), None, Modifiers::default());
    vcx.executor().advance_clock(Duration::from_millis(700));
    vcx.run_until_parked();
    assert!(
        !vcx.read(|cx| reader.read(cx).has_open_popover_for_test()),
        "moving the mouse off the unpinned Reading View citation card should close it"
    );
}
