//! Regression tests for the Reading View of the PDF reader.
//!
//! * Hovering an in-text citation (or a "Figure N" mention) in the Reading View must show the
//!   same hover card as the normal PDF view.
//! * Clicking a figure in the Reading View must keep the reader in the Reading View and enlarge
//!   the figure there; only the explicit "Open in PDF" / "Show in PDF" controls leave it.
//! * Hover cards open only after the pointer rests on a citation, and never while scrolling.
//! * Text selected in the Reading View becomes a highlight that is shared with the PDF view.
//!
//! The headless harness has no real mouse, so these tests feed the Reading View the same actions
//! its mouse handlers produce.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use zn_ui_reader::{ReaderView, ReadingViewAction, ReadingViewProbe};
use zn_test_fixtures::{EnvIsolationGuard, find_repo_demo_pdf, seed_keys};
use zn_ui_tests::ZnTestHarness;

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

/// Let the test clock run for `ms` milliseconds and finish the work that falls due.
fn wait_ms(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

/// A hover long enough for the card to open.
fn dwell(cx: &mut TestAppContext) {
    wait_ms(cx, 200);
}

/// The first citation of the paper whose reference is listed, as a hover action at `(x, y)`.
fn citation_hover(
    cx: &mut TestAppContext,
    reader: &Entity<ReaderView>,
    x: f32,
    y: f32,
) -> ReadingViewAction {
    let (raw_text, ref_indices) = cx
        .read(|cx| reader.read(cx).first_reading_citation_for_test())
        .expect("the demo article has an in-text citation matching a listed reference");
    ReadingViewAction::HoverCitation {
        ref_indices,
        raw_text,
        x,
        y,
    }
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

    // Hover it. The card waits for the pointer to rest before it opens.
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
    assert!(
        probe(cx, reader).hover_kind.is_none(),
        "the card does not open the instant the pointer arrives"
    );
    dwell(cx);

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
    dwell(cx);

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

#[gpui::test]
fn scrolling_in_reading_view_dismisses_and_suppresses_hover_popups(cx: &mut TestAppContext) {
    let rig = open_reading_view(cx);
    let reader = &rig.reader;
    let hover = citation_hover(cx, reader, 320.0, 240.0);

    // Resting on a citation opens its card.
    act(cx, reader, hover.clone());
    dwell(cx);
    assert_eq!(probe(cx, reader).hover_kind.as_deref(), Some("citation"));

    // The first scroll event closes the card at once.
    act(cx, reader, ReadingViewAction::ScrollActivity);
    assert!(
        probe(cx, reader).hover_kind.is_none(),
        "scrolling closes the open card immediately"
    );

    // Hovering a citation while the page is still scrolling opens nothing, however long it rests.
    act(cx, reader, hover.clone());
    dwell(cx);
    assert!(
        probe(cx, reader).hover_kind.is_none(),
        "no card opens during the scroll cooldown"
    );

    // A scroll event inside the cooldown restarts it.
    act(cx, reader, ReadingViewAction::ScrollActivity);
    wait_ms(cx, 200);
    act(cx, reader, hover.clone());
    dwell(cx);
    assert!(
        probe(cx, reader).hover_kind.is_none(),
        "continued scrolling keeps the cards suppressed"
    );

    // Once scrolling has been quiet for the cooldown, hovering works again.
    wait_ms(cx, 400);
    act(cx, reader, hover);
    dwell(cx);
    let reopened = probe(cx, reader);
    assert_eq!(reopened.hover_kind.as_deref(), Some("citation"));
    assert!(reopened.reading_view);
}

#[gpui::test]
fn brief_hover_in_reading_view_does_not_open_popover(cx: &mut TestAppContext) {
    let rig = open_reading_view(cx);
    let reader = &rig.reader;
    let hover = citation_hover(cx, reader, 320.0, 240.0);

    // The pointer sweeps across a citation and leaves before resting on it.
    act(cx, reader, hover);
    wait_ms(cx, 60);
    act(cx, reader, ReadingViewAction::HoverEnd);
    wait_ms(cx, 300);
    assert!(
        probe(cx, reader).hover_kind.is_none(),
        "a card never opens for a pointer that already left"
    );
    wait_ms(cx, 2000);
    assert!(probe(cx, reader).hover_kind.is_none());
}

#[gpui::test]
fn selecting_and_highlighting_in_reading_view_creates_synced_annotation(cx: &mut TestAppContext) {
    let rig = open_reading_view(cx);
    let reader = &rig.reader;

    let before = probe(cx, reader);
    assert!(before.reading_view);
    assert!(!before.has_selection && !before.has_floating_bar);
    let base = before.annotation_count;

    // Select a phrase of the paper's own text, the way a drag over it does.
    let (page, phrase) = reader
        .update(cx, |v, _| v.reading_sample_phrase_for_test())
        .expect("the demo article has a paragraph of selectable text");
    let selected = reader.update(cx, |v, cx| {
        v.select_reading_text_for_test(page, &phrase, cx)
    });
    assert!(selected, "dragging over text selects it");

    let picked = probe(cx, reader);
    assert!(picked.has_selection);
    assert!(
        picked.has_floating_bar,
        "a finished selection opens the annotation bar"
    );
    assert_eq!(picked.selected_text.as_deref(), Some(phrase.as_str()));
    assert_eq!(
        picked.annotation_count, base,
        "selecting alone adds no annotation"
    );

    // Saving through the bar makes a highlight of that text with a real position.
    let saved = reader.update(cx, |v, cx| v.commit_selection_for_test(0, "", cx));
    assert!(saved, "choosing a color saves the highlight");
    let after = probe(cx, reader);
    assert_eq!(after.annotation_count, base + 1);
    assert!(
        !after.has_selection && !after.has_floating_bar,
        "the bar closes after saving"
    );

    let annotations = cx.read(|cx| reader.read(cx).annotations_for_test());
    let highlight = annotations
        .iter()
        .find(|a| a.text.as_deref() == Some(phrase.as_str()))
        .expect("the highlight exists");
    assert_eq!(highlight.annotation_type, "highlight");
    assert_eq!(highlight.text.as_deref(), Some(phrase.as_str()));
    assert!(
        highlight.page_index >= page,
        "the highlight is on the page of its text"
    );
    assert!(
        !highlight.rects.is_empty(),
        "the highlight has PDF rectangles"
    );
    for r in &highlight.rects {
        assert!(r.w > 0.0 && r.h > 0.0, "rectangle has a size: {r:?}");
        assert!(
            (0.0..=1.0).contains(&r.x) && (0.0..=1.0).contains(&r.y),
            "rectangle lies on the page: {r:?}"
        );
    }

    // The same annotation is there in the PDF view, and back in the Reading View.
    reader.update(cx, |v, cx| v.set_reading_view(false, cx));
    cx.run_until_parked();
    assert!(!probe(cx, reader).reading_view);
    let in_pdf = cx.read(|cx| reader.read(cx).annotations_for_test());
    assert_eq!(in_pdf.len(), base + 1);
    assert!(
        in_pdf
            .iter()
            .any(|a| a.text.as_deref() == Some(phrase.as_str()))
    );
    reader.update(cx, |v, cx| v.set_reading_view(true, cx));
    cx.run_until_parked();
    let back = probe(cx, reader);
    assert!(back.reading_view);
    assert_eq!(back.annotation_count, base + 1);

    // Let the delayed save finish before the test ends.
    for _ in 0..6 {
        wait_ms(cx, 500);
    }
}
