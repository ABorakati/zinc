//! Regression: the PDF reader keeps a real navigation history (like Zotero's reader). Every
//! jump records where the reader was; Back / Forward (Alt+Left / Alt+Right, or the on-screen
//! buttons) walk it; a new jump after Back drops Forward; ordinary scrolling is not recorded.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::ReaderView;
use zn_test_fixtures::{EnvIsolationGuard, find_repo_demo_pdf, seed_keys};
use zn_ui_tests::ZnTestHarness;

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
    // These tests are about the page view. The UI tests share one program, and the reader
    // remembers Reading View per attachment, so another test's Reading View must not carry over.
    reader.update(cx, |v, cx| v.set_reading_view(false, cx));
    Rig {
        reader,
        _harness: harness,
        _env: env,
    }
}

/// A page other than 0 to jump to (the bibliography page when known, else the last page).
fn far_page(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> usize {
    cx.read(|cx| {
        let v = reader.read(cx);
        (1..=40)
            .find_map(|r| v.reference_location_for_test(r).map(|(p, _)| p))
            .unwrap_or(0)
    })
}

fn location(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> (usize, f32, bool) {
    cx.read(|cx| reader.read(cx).nav_location_for_test())
}

fn pending(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> Option<(usize, f32)> {
    cx.read(|cx| reader.read(cx).pending_scroll_target_for_test())
}

#[gpui::test]
fn internal_link_click_makes_back_available_and_back_returns(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    let far = far_page(cx, reader);

    // The reader has scrolled to a place of its own; scrolling alone is not history.
    reader.update(cx, |v, _| v.scroll_to_for_test(0, 120.0));
    assert!(!cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // Clicking an internal link jumps and records the place it left.
    reader.update(cx, |v, cx| v.follow_internal_link_for_test(far, 0.3, cx));
    assert!(cx.read(|cx| reader.read(cx).can_go_back_for_test()), "Back appears after a jump");
    assert_eq!(pending(cx, reader), Some((far, 0.3)));
    assert_eq!(cx.read(|cx| reader.read(cx).back_depth_for_test()), 1);

    // Back returns to the original page and scroll offset.
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    assert_eq!(location(cx, reader), (0, 120.0, false));
    assert_eq!(pending(cx, reader), None);
    assert!(!cx.read(|cx| reader.read(cx).can_go_back_for_test()));
    assert!(cx.read(|cx| reader.read(cx).can_go_forward_for_test()), "Forward is offered after Back");
}

#[gpui::test]
fn two_jumps_walk_back_and_forward_step_by_step(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    let far = far_page(cx, reader);

    reader.update(cx, |v, _| v.scroll_to_for_test(0, 120.0));
    reader.update(cx, |v, cx| v.follow_internal_link_for_test(far, 0.3, cx));
    reader.update(cx, |v, cx| v.follow_internal_link_for_test(0, 0.6, cx));
    assert_eq!(cx.read(|cx| reader.read(cx).back_depth_for_test()), 2);
    assert_eq!(pending(cx, reader), Some((0, 0.6)));

    // Back once: the place after the first jump.
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    assert_eq!(pending(cx, reader), Some((far, 0.3)));
    assert_eq!(cx.read(|cx| reader.read(cx).current_page_for_test()), far);

    // Back twice: the original place.
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    assert_eq!(location(cx, reader), (0, 120.0, false));
    assert!(!cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // Forward re-applies both jumps in order.
    reader.update(cx, |v, cx| v.press_forward_for_test(cx));
    assert_eq!(pending(cx, reader), Some((far, 0.3)));
    reader.update(cx, |v, cx| v.press_forward_for_test(cx));
    assert_eq!(pending(cx, reader), Some((0, 0.6)));
    assert!(!cx.read(|cx| reader.read(cx).can_go_forward_for_test()));
    assert!(cx.read(|cx| reader.read(cx).can_go_back_for_test()));
}

#[gpui::test]
fn a_new_jump_after_back_clears_forward(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    let far = far_page(cx, reader);

    reader.update(cx, |v, _| v.scroll_to_for_test(0, 40.0));
    reader.update(cx, |v, cx| v.follow_internal_link_for_test(far, 0.3, cx));
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    assert!(cx.read(|cx| reader.read(cx).can_go_forward_for_test()));

    reader.update(cx, |v, cx| v.follow_internal_link_for_test(far, 0.5, cx));
    assert!(
        !cx.read(|cx| reader.read(cx).can_go_forward_for_test()),
        "a new jump drops the Forward trail"
    );
    assert!(cx.read(|cx| reader.read(cx).can_go_back_for_test()));
}

#[gpui::test]
fn alt_left_and_alt_right_are_back_and_forward(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;
    let far = far_page(cx, reader);

    reader.update(cx, |v, _| v.scroll_to_for_test(0, 80.0));
    reader.update(cx, |v, cx| v.follow_internal_link_for_test(far, 0.3, cx));

    // Plain arrow keys are not navigation shortcuts.
    let plain = reader.update(cx, |v, cx| v.press_nav_shortcut_for_test("left", false, cx));
    assert!(!plain, "Left without Alt must not navigate");
    assert!(cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // Alt+Left goes back.
    let handled = reader.update(cx, |v, cx| v.press_nav_shortcut_for_test("left", true, cx));
    assert!(handled, "Alt+Left is bound to Back");
    assert_eq!(location(cx, reader), (0, 80.0, false));
    assert!(!cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // Alt+Right goes forward.
    let handled = reader.update(cx, |v, cx| v.press_nav_shortcut_for_test("right", true, cx));
    assert!(handled, "Alt+Right is bound to Forward");
    assert_eq!(pending(cx, reader), Some((far, 0.3)));
    assert!(!cx.read(|cx| reader.read(cx).can_go_forward_for_test()));
}

#[gpui::test]
fn go_to_reference_joins_the_same_history(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;

    let (page, c_idx, ref_numbers) = cx
        .read(|cx| reader.read(cx).first_jumpable_citation_for_test())
        .expect("the demo PDF has a citation matched to a located reference");
    reader.update(cx, |v, cx| v.hover_citation_for_test(page, c_idx, cx));
    let ref_index = cx
        .read(|cx| reader.read(cx).popover_go_to_reference_targets_for_test())
        .into_iter()
        .find(|(i, p)| ref_numbers.contains(i) && p.is_some())
        .map(|(i, _)| i)
        .expect("a matched reference has a located entry");

    reader.update(cx, |v, cx| v.press_go_to_reference_for_test(ref_index, cx));
    assert_eq!(cx.read(|cx| reader.read(cx).back_depth_for_test()), 1);
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    assert!(cx.read(|cx| reader.read(cx).can_go_forward_for_test()));
    assert_eq!(cx.read(|cx| reader.read(cx).jump_highlight_page_for_test()), None);
}
