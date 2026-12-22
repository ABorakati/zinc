//! Regression: clicking an entry in the PDF reader's Outline (table of contents) must jump to
//! the right destination in both the normal PDF view (preserving `y_frac` and recording
//! navigation history) and Reading View (matching the reflowed section heading, staying in
//! Reading View, and recording navigation history).

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::ReaderView;
use zn_ui_reader::reading_view::normalize_outline_title;
use zn_test_fixtures::{EnvIsolationGuard, find_repo_demo_pdf, seed_keys};
use zn_ui_tests::ZnTestHarness;

struct Rig {
    reader: Entity<ReaderView>,
    _harness: ZnTestHarness,
    _env: EnvIsolationGuard,
}

fn open_demo_reader(cx: &mut TestAppContext, reading_view: bool) -> Rig {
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
    reader.update(cx, |v, cx| v.set_reading_view(reading_view, cx));
    Rig {
        reader,
        _harness: harness,
        _env: env,
    }
}

#[gpui::test]
fn outline_click_in_pdf_view_jumps_to_destination_y_and_records_history(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx, false);
    let reader = &rig.reader;

    let outline = cx.read(|cx| reader.read(cx).outline_entries_for_test());
    assert!(
        outline.len() >= 3,
        "demo-article.pdf should have multiple outline entries, got {outline:?}"
    );

    // Pick a mid-page entry on page 0 (non-zero y_frac) and an entry on a later page.
    let (first_idx, first_page, first_y) = outline
        .iter()
        .enumerate()
        .find_map(|(i, (_, page, yf))| {
            let y = (*yf)?;
            (*page == 0 && y > 0.15).then_some((i, *page, y))
        })
        .expect("demo PDF outline should have a mid-page entry on page 0");
    let (second_idx, second_page, second_y) = outline
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, (_, page, yf))| (*page != first_page).then_some((i, *page, yf.unwrap_or(0.0))))
        .expect("demo PDF outline should have an entry on another page");

    // Start from a scrolled spot; scrolling alone is not recorded in navigation history.
    reader.update(cx, |v, _| v.scroll_to_for_test(0, 90.0));
    assert!(!cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // First outline click jumps to (first_page, first_y) and pushes history.
    assert!(reader.update(cx, |v, cx| v.click_outline_entry_for_test(first_idx, cx)));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.current_page_for_test(), first_page);
        let (target_page, target_y) = v
            .pending_scroll_target_for_test()
            .expect("outline click must queue a scroll target");
        assert_eq!(target_page, first_page);
        assert!(
            (target_y - first_y).abs() < 1e-3,
            "outline click must preserve bookmark y_frac (expected {first_y}, got {target_y})"
        );
        assert!(v.can_go_back_for_test(), "Back must be available after an outline jump");
        assert_eq!(v.back_depth_for_test(), 1);
    });

    // Second outline click on another page lands on its destination and deepens history.
    assert!(reader.update(cx, |v, cx| v.click_outline_entry_for_test(second_idx, cx)));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.current_page_for_test(), second_page);
        let (target_page, target_y) = v
            .pending_scroll_target_for_test()
            .expect("second outline click must queue a scroll target");
        assert_eq!(target_page, second_page);
        assert!((target_y - second_y).abs() < 1e-3);
        assert_eq!(v.back_depth_for_test(), 2);
    });

    // Back walks to the first outline target, then back to the original scroll offset.
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    cx.read(|cx| {
        let v = reader.read(cx);
        let (p, y) = v
            .pending_scroll_target_for_test()
            .expect("Back should restore the first outline jump");
        assert_eq!(p, first_page);
        assert!((y - first_y).abs() < 1e-3);
    });

    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.nav_location_for_test(), (0, 90.0, false));
        assert!(!v.can_go_back_for_test());
        assert!(v.can_go_forward_for_test());
    });

    // Forward re-applies the first outline jump.
    reader.update(cx, |v, cx| v.press_forward_for_test(cx));
    cx.read(|cx| {
        let v = reader.read(cx);
        let (p, y) = v
            .pending_scroll_target_for_test()
            .expect("Forward should re-apply the first outline jump");
        assert_eq!(p, first_page);
        assert!((y - first_y).abs() < 1e-3);
    });
}

#[gpui::test]
fn outline_click_in_reading_view_matches_section_and_records_history(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx, true);
    let reader = &rig.reader;

    let outline = cx.read(|cx| reader.read(cx).outline_entries_for_test());
    assert!(
        outline.len() >= 3,
        "demo-article.pdf should have multiple outline entries, got {outline:?}"
    );

    // Pick an early section (e.g. "1. Background") and a later section on a later page (e.g. "References").
    let (early_idx, early_title, early_page) = outline
        .iter()
        .enumerate()
        .find_map(|(i, (t, page, _))| {
            let norm = normalize_outline_title(t);
            (*page == 0 && norm.contains("background")).then(|| (i, t.clone(), *page))
        })
        .unwrap_or_else(|| (1, outline[1].0.clone(), outline[1].1));
    let (late_idx, late_title, late_page) = outline
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, (t, page, _))| (*page > early_page).then(|| (i, t.clone(), *page)))
        .expect("demo PDF outline should have a section on a later page");

    reader.update(cx, |v, _| v.scroll_to_for_test(0, 48.0));
    assert!(!cx.read(|cx| reader.read(cx).can_go_back_for_test()));

    // Click the later section first: stays in Reading View, matches its heading, records history.
    assert!(reader.update(cx, |v, cx| v.click_outline_entry_for_test(late_idx, cx)));
    let late_child = cx.read(|cx| {
        let v = reader.read(cx);
        assert!(v.nav_location_for_test().2, "outline click must stay in Reading View");
        assert_eq!(v.current_page_for_test(), late_page);
        let (child_idx, matched_page, matched_heading) = v
            .last_reading_outline_match_for_test()
            .expect("Reading View outline click must resolve to a target block");
        assert_eq!(matched_page, late_page);
        if let Some(h) = matched_heading.as_deref() {
            let nh = normalize_outline_title(h);
            let nt = normalize_outline_title(&late_title);
            assert!(
                nh == nt || nh.contains(&nt) || nt.contains(&nh),
                "matched Reading View heading '{h}' should match outline title '{late_title}'"
            );
        }
        assert!(v.can_go_back_for_test());
        assert_eq!(v.back_depth_for_test(), 1);
        child_idx
    });

    // Click the earlier section: lands on a strictly earlier block and deepens history.
    assert!(reader.update(cx, |v, cx| v.click_outline_entry_for_test(early_idx, cx)));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert!(v.nav_location_for_test().2, "outline click must stay in Reading View");
        assert_eq!(v.current_page_for_test(), early_page);
        let (early_child, matched_page, matched_heading) = v
            .last_reading_outline_match_for_test()
            .expect("second Reading View outline click must resolve to a target block");
        assert_eq!(matched_page, early_page);
        assert!(
            late_child > early_child,
            "later outline entry '{late_title}' must land after earlier entry '{early_title}' ({late_child} vs {early_child})"
        );
        if let Some(h) = matched_heading.as_deref() {
            let nh = normalize_outline_title(h);
            let nt = normalize_outline_title(&early_title);
            assert!(
                nh == nt || nh.contains(&nt) || nt.contains(&nh),
                "matched Reading View heading '{h}' should match outline title '{early_title}'"
            );
        }
        assert_eq!(v.back_depth_for_test(), 2);
    });

    // Back once returns to late_page in Reading View; Back twice returns to (0, 48.0, true).
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.current_page_for_test(), late_page);
        assert!(v.nav_location_for_test().2);
    });

    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.nav_location_for_test(), (0, 48.0, true));
        assert!((v.reading_scroll_y_for_test() - 48.0).abs() < 1e-3);
        assert!(!v.can_go_back_for_test());
    });
}
