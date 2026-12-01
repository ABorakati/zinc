//! Regression tests for the Reading View of the PDF reader.
//!
//! * Hovering an in-text citation (or a "Figure N" mention) in the Reading View must show the
//!   same hover card as the normal PDF view.
//! * Clicking a figure in the Reading View must keep the reader in the Reading View and enlarge
//!   the figure there; only the explicit "Open in PDF" / "Show in PDF" controls leave it.
//!
//! The headless harness has no real mouse, so these tests feed the Reading View the same actions
//! its mouse handlers produce.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::{ReaderView, ReadingViewAction, ReadingViewProbe};
use zn_ui_tests::{EnvIsolationGuard, ZnTestHarness, find_repo_demo_pdf, seed_keys};

struct Rig {
    reader: Entity<ReaderView>,
    _harness: ZnTestHarness,
    _env: EnvIsolationGuard,
}

/// Open the demo article in a reader and switch it to the Reading View.
fn open_reading_view(cx: &mut TestAppContext) -> Rig {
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
        if cx.read(|cx| reader.read(cx).reading_probe_for_test().ready) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        cx.read(|cx| reader.read(cx).reading_probe_for_test().ready),
        "the demo PDF should finish loading"
    );
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));
    Rig {
        reader,
        _harness: harness,
        _env: env,
    }
}

fn probe(cx: &mut TestAppContext, reader: &Entity<ReaderView>) -> ReadingViewProbe {
    cx.read(|cx| reader.read(cx).reading_probe_for_test())
}

fn act(cx: &mut TestAppContext, reader: &Entity<ReaderView>, action: ReadingViewAction) {
    reader.update(cx, |v, cx| v.reading_action_for_test(action, cx));
}

#[gpui::test]
fn hovering_a_citation_in_reading_view_shows_the_reference_card(cx: &mut TestAppContext) {
    let rig = open_reading_view(cx);
    let reader = &rig.reader;

    let before = probe(cx, reader);
    assert!(before.reading_view, "the reader should be in Reading View");
    assert!(before.hover_kind.is_none(), "no card before hovering");

    // A real citation from the Reading View text, and the references it points at.
    let (raw_text, ref_indices) = cx
        .read(|cx| reader.read(cx).first_reading_citation_for_test())
        .expect("the demo article has an in-text citation matching a listed reference");
    assert!(!ref_indices.is_empty());

    // Hover it.
    act(
        cx,
        reader,
        ReadingViewAction::HoverCitation {
            ref_indices: ref_indices.clone(),
            raw_text,
            x: 320.0,
            y: 240.0,
        },
    );

    let after = probe(cx, reader);
    assert_eq!(after.hover_kind.as_deref(), Some("citation"));
    assert_eq!(after.hover_ref_indices, ref_indices);
    assert_eq!(after.hover_anchor, Some((320.0, 240.0)));
    assert!(after.reading_view, "hovering must not leave Reading View");

    // The card shows the right reference: titles match the paper's reference list.
    let expected: Vec<String> = ref_indices
        .iter()
        .filter_map(|i| {
            after
                .references
                .iter()
                .find(|(n, _)| n == i)
                .map(|(_, t)| t.clone())
        })
        .collect();
    assert!(!expected.is_empty(), "the cited reference exists in the paper");
    assert_eq!(after.hover_ref_titles, expected);

    // Moving off the citation and letting the hide timer run closes the card.
    act(cx, reader, ReadingViewAction::HoverEnd);
    cx.executor().advance_clock(Duration::from_millis(2000));
    cx.run_until_parked();
    assert!(probe(cx, reader).hover_kind.is_none(), "card hides after leaving");
}

#[gpui::test]
fn hovering_a_figure_mention_in_reading_view_shows_the_figure_card(cx: &mut TestAppContext) {
    let rig = open_reading_view(cx);
    let reader = &rig.reader;

    let (label, page) = probe(cx, reader)
        .figures
        .first()
        .cloned()
        .unwrap_or_else(|| ("Figure 1".to_owned(), 0));

    act(
        cx,
        reader,
        ReadingViewAction::HoverFigure {
            label: label.clone(),
            page_index: page,
            x: 100.0,
            y: 150.0,
        },
    );

    let after = probe(cx, reader);
    assert_eq!(after.hover_kind.as_deref(), Some("figure"));
    assert_eq!(after.hover_figure_label.as_deref(), Some(label.as_str()));
    assert!(after.reading_view);
}

#[gpui::test]
fn clicking_a_figure_in_reading_view_keeps_reading_view_and_enlarges_it(cx: &mut TestAppContext) {
    let rig = open_reading_view(cx);
    let reader = &rig.reader;

    let (label, page) = probe(cx, reader)
        .figures
        .first()
        .cloned()
        .unwrap_or_else(|| ("Figure 1".to_owned(), 0));
    assert!(probe(cx, reader).lightbox_label.is_none());

    // Click a "Figure N" mention in the text.
    act(
        cx,
        reader,
        ReadingViewAction::ClickFigureMention {
            label: label.clone(),
            page_index: page,
        },
    );
    let after = probe(cx, reader);
    assert!(after.reading_view, "clicking a figure mention must stay in Reading View");
    assert_eq!(after.lightbox_label.as_deref(), Some(label.as_str()));

    // Close it, then click the figure picture itself.
    act(cx, reader, ReadingViewAction::CloseFigure);
    let closed = probe(cx, reader);
    assert!(closed.reading_view);
    assert!(closed.lightbox_label.is_none());

    act(
        cx,
        reader,
        ReadingViewAction::OpenFigure {
            label: label.clone(),
            page_index: page,
        },
    );
    let opened = probe(cx, reader);
    assert!(opened.reading_view, "clicking a figure picture must stay in Reading View");
    assert_eq!(opened.lightbox_label.as_deref(), Some(label.as_str()));

    // The explicit "Open in PDF" control is the only way out.
    act(cx, reader, ReadingViewAction::JumpToPdfPage(page));
    let in_pdf = probe(cx, reader);
    assert!(!in_pdf.reading_view, "the explicit PDF control switches to the PDF view");
}
