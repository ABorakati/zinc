//! Right-clicking an internal PDF link (a LaTeX `\ref` to a theorem, an equation, a section)
//! opens a card onto the page it points to, much as Evince and Zotero preview links. The card
//! starts with the target page alone, drawn from the reader's page cache and scrolled to the
//! destination; it can grow to the page before and after, for a statement that a page break
//! cuts; and it stays open until it is closed.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::citations_overlay::PopoverAction;
use zn_ui_reader::{LinkCardProbe, NormalizedRect, ReaderView};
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

fn right_click(cx: &mut TestAppContext, reader: &Entity<ReaderView>) {
    let anchor = NormalizedRect {
        x: 0.6,
        y: 0.31,
        w: 0.02,
        h: 0.014,
    };
    reader.update(cx, |v, cx| {
        v.right_click_internal_link_for_test(0, anchor, 1, Some(REFERENCES_Y), SCALE, cx)
    });
}

fn press(cx: &mut TestAppContext, reader: &Entity<ReaderView>, action: PopoverAction) {
    reader.update(cx, |v, cx| v.popover_action_for_test(action, cx));
}

#[gpui::test]
fn right_clicking_an_internal_link_opens_its_target_page_at_the_destination(
    cx: &mut TestAppContext,
) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    assert!(card(cx, reader).is_none());

    right_click(cx, reader);
    let probe = card(cx, reader).expect("the link card opens at once");
    assert_eq!((probe.target_page, probe.target_y), (1, Some(REFERENCES_Y)));
    assert_eq!((probe.first_page, probe.last_page), (1, 1), "only the target page at first");
    assert!(probe.pinned, "a right-clicked card stays open");
    let r = probe.region;
    assert!(
        r.y < REFERENCES_Y && REFERENCES_Y < r.y + r.h,
        "the window starts at the destination: {r:?}"
    );
    assert!(r.w > 0.5, "the window spans the text block, not one column: {r:?}");

    let probe = wait_rendered(cx, reader);
    assert_eq!(probe.rendered, vec![true]);
}

#[gpui::test]
fn link_card_grows_to_neighbouring_pages_on_demand_and_stays_open(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    right_click(cx, reader);
    wait_rendered(cx, reader);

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

    // Moving the pointer away does not close a right-clicked card; Close does.
    reader.update(cx, |v, cx| v.unhover_link_for_test(cx));
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(card(cx, reader).is_some(), "the card stays open while reading it");
    press(cx, reader, PopoverAction::Close);
    assert!(card(cx, reader).is_none());
}
