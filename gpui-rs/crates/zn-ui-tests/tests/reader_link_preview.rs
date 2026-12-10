//! Hovering an internal PDF link (a LaTeX `\ref` to a theorem, an equation, a section) opens a
//! card onto the page it points to in both PDF view and Reading View, following the exact same
//! interaction model as citation and figure cards: hover to preview, move onto the card to scroll
//! or expand neighbouring pages, click to pin, and click Go to / the page to follow the link.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::citations_overlay::PopoverAction;
use zn_ui_reader::{LinkCardProbe, NormalizedRect, ReaderView, ReadingViewAction};
use zn_ui_tests::{EnvIsolationGuard, ZnTestHarness, find_repo_demo_pdf, seed_keys};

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

fn hover_link(cx: &mut TestAppContext, reader: &Entity<ReaderView>) {
    reader.update(cx, |v, cx| {
        v.hover_internal_link_for_test(0, sample_anchor(), 1, Some(REFERENCES_Y), SCALE, cx)
    });
}

fn click_link(cx: &mut TestAppContext, reader: &Entity<ReaderView>) {
    reader.update(cx, |v, cx| {
        v.click_internal_link_for_test(0, sample_anchor(), 1, Some(REFERENCES_Y), SCALE, cx)
    });
}

fn press(cx: &mut TestAppContext, reader: &Entity<ReaderView>, action: PopoverAction) {
    reader.update(cx, |v, cx| v.popover_action_for_test(action, cx));
}

#[gpui::test]
fn hovering_an_internal_link_opens_target_page_stays_on_card_and_dismisses_on_leave(
    cx: &mut TestAppContext,
) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    assert!(card(cx, reader).is_none());

    hover_link(cx, reader);
    let probe = card(cx, reader).expect("the link card opens on hover");
    assert_eq!((probe.target_page, probe.target_y), (1, Some(REFERENCES_Y)));
    assert_eq!((probe.first_page, probe.last_page), (1, 1), "only the target page at first");
    assert!(!probe.pinned, "a hovered card starts unpinned, matching citations");
    let r = probe.region;
    assert!(
        r.y < REFERENCES_Y && REFERENCES_Y < r.y + r.h,
        "the window starts at the destination: {r:?}"
    );
    assert!(r.w > 0.5, "the window spans the text block, not one column: {r:?}");

    let probe = wait_rendered(cx, reader);
    assert_eq!(probe.rendered, vec![true]);

    // Moving the pointer off the link onto the card keeps it open past the hide grace period.
    reader.update(cx, |v, cx| v.move_mouse_onto_card_for_test(cx));
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_some(), "hovering the card keeps it open for scrolling");

    // Moving away from both link and card closes an unpinned card cleanly.
    reader.update(cx, |v, cx| {
        v.popover_action_for_test(PopoverAction::Close, cx);
    });
    assert!(card(cx, reader).is_none());

    // Hovering again and immediately leaving auto-dismisses after the 450 ms grace timer.
    hover_link(cx, reader);
    assert!(card(cx, reader).is_some());
    reader.update(cx, |v, cx| v.unhover_link_for_test(cx));
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_none(), "unpinned hover card closes once pointer leaves");
}

#[gpui::test]
fn clicked_link_card_pins_grows_to_neighbouring_pages_and_stays_open(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    click_link(cx, reader);
    let probe = wait_rendered(cx, reader);
    assert!(probe.pinned, "clicking a link pins its card, matching citations");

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

    // Moving the pointer away does not close a pinned card; Close does.
    reader.update(cx, |v, cx| v.unhover_link_for_test(cx));
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_some(), "the pinned card stays open while reading it");
    press(cx, reader, PopoverAction::Close);
    assert!(card(cx, reader).is_none());
}

#[gpui::test]
fn reading_view_internal_link_hover_pin_expand_and_in_view_jump(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));
    assert!(cx.read(|cx| reader.read(cx).reading_probe_for_test().reading_view));

    // Hovering an internal link in Reading View opens the same scrollable target-page card.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::HoverInternalLink {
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
    assert!(!lc.pinned);
    assert_eq!(lc.rendered, vec![true]);

    // Moving onto the card keeps it open; expanding adds the neighbouring page in the cache.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::HoverEnd, cx);
        v.reading_action_for_test(ReadingViewAction::CardHover(true), cx);
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_some(), "card stays open while pointer is over it");

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::Popover(PopoverAction::ShowAdjacentPage { previous: false }),
            cx,
        );
    });
    let lc = wait_rendered(cx, reader);
    assert_eq!((lc.first_page, lc.last_page), (1, 2));
    assert_eq!(lc.rendered, vec![true, true]);

    // Leaving the card dismisses it when unpinned.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::CardHover(false), cx);
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_none());

    // Clicking an internal link in Reading View pins the card; clicking Go to jumps INSIDE
    // Reading View (never kicking the user back to PDF view) and pushes Back history.
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::ClickInternalLink {
                source_page: 0,
                link_index: 0,
                target_page: 1,
                target_y: Some(REFERENCES_Y),
            },
            cx,
        );
    });
    let lc = wait_rendered(cx, reader);
    assert!(lc.pinned, "clicking a link in Reading View pins the card");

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
}

#[gpui::test]
fn reading_view_external_link_hover_and_pin_dismiss(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::HoverExternalLink {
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

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(
            ReadingViewAction::ClickExternalLink {
                source_page: 0,
                link_index: 0,
                url: "https://example.org/zinc".to_owned(),
            },
            cx,
        );
    });
    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::HoverEnd, cx);
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| reader.read(cx).reading_probe_for_test().hover_kind)
            .as_deref(),
        Some("external_link"),
        "pinned external link card stays open until dismissed"
    );

    reader.update(cx, |v, cx| {
        v.reading_action_for_test(ReadingViewAction::DismissPopover, cx);
    });
    assert_eq!(
        cx.read(|cx| reader.read(cx).reading_probe_for_test().hover_kind),
        None
    );
}
