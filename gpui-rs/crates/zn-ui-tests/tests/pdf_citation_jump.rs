//! Regression: hovering an in-text citation in the normal PDF view must offer a "Go to
//! reference" action that scrolls to the entry in the paper's own reference list (and offers a
//! way back), and the hover card must stay open long enough to reach that button.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::ReaderView;
use zn_ui_tests::{EnvIsolationGuard, ZnTestHarness, find_repo_demo_pdf, seed_keys};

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
    // Let the background load + reference/citation analysis finish.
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
    Rig {
        reader,
        _harness: harness,
        _env: env,
    }
}

#[gpui::test]
fn hovering_a_citation_offers_go_to_reference_and_it_scrolls_to_the_entry(cx: &mut TestAppContext) {
    let rig = open_demo_reader(cx);
    let reader = &rig.reader;

    // Find an in-text citation whose reference has a known place in the bibliography.
    let (page, c_idx, ref_numbers) = cx
        .read(|cx| reader.read(cx).first_jumpable_citation_for_test())
        .expect("the demo PDF has an in-text citation matched to a located reference");

    // Hover it: the card opens.
    let opened = reader.update(cx, |v, cx| v.hover_citation_for_test(page, c_idx, cx));
    assert!(opened, "the citation hit should exist");
    assert!(cx.read(|cx| reader.read(cx).has_open_popover_for_test()));

    // The card offers "Go to reference" for the matched reference(s).
    let targets = cx.read(|cx| reader.read(cx).popover_go_to_reference_targets_for_test());
    assert!(!targets.is_empty(), "the card should list the matched reference");
    let (ref_index, bib_page) = targets
        .iter()
        .copied()
        .find(|(i, p)| ref_numbers.contains(i) && p.is_some())
        .expect("a matched reference has a located bibliography entry");
    let bib_page = bib_page.unwrap();

    // Hover bridge: moving the mouse from the citation onto the card must not close it, even
    // after the hide timer would have fired.
    reader.update(cx, |v, cx| v.move_mouse_onto_card_for_test(cx));
    cx.executor().advance_clock(Duration::from_millis(1000));
    cx.run_until_parked();
    assert!(
        cx.read(|cx| reader.read(cx).has_open_popover_for_test()),
        "the card must stay open while the mouse is on it"
    );

    // Press the button: the PDF moves to the bibliography entry's page and position.
    let (entry_page, entry_y) = cx
        .read(|cx| reader.read(cx).reference_location_for_test(ref_index))
        .expect("reference location is recorded by the references engine");
    assert_eq!(entry_page, bib_page);
    reader.update(cx, |v, cx| v.press_go_to_reference_for_test(ref_index, cx));

    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.current_page_for_test(), entry_page, "reader moved to the entry's page");
        let (target_page, y_frac) = v
            .pending_scroll_target_for_test()
            .expect("a scroll to the entry is queued");
        assert_eq!(target_page, entry_page);
        assert!(
            (y_frac - (entry_y - 0.12).clamp(0.0, 0.92)).abs() < 1e-3,
            "scroll lands just above the entry (got {y_frac}, entry at {entry_y})"
        );
        assert_eq!(v.jump_highlight_page_for_test(), Some(entry_page), "entry is highlighted");
        assert!(!v.has_open_popover_for_test(), "the card closes after the jump");
        assert!(v.can_go_back_for_test(), "a way back to where the reader was is offered");
    });

    // Back returns to the citation's page and clears the highlight.
    reader.update(cx, |v, cx| v.press_back_from_reference_for_test(cx));
    cx.read(|cx| {
        let v = reader.read(cx);
        assert_eq!(v.current_page_for_test(), 0, "back returns to the page the reader was on");
        assert!(!v.can_go_back_for_test());
        assert_eq!(v.jump_highlight_page_for_test(), None);
    });
}
