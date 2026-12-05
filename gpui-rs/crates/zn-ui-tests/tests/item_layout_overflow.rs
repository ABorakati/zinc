//! Layout guards for the two rows that used to run past their pane: a card's tag pills and the
//! item pane's citekey chip.
//!
//! Both rows now shrink their flexible part (pills in the card, the key in the item pane), so the
//! tests cover the numbers the layout relies on: which pills a card draws whole, how many the
//! `+N` chip counts, and how much of the Citekey row the key keeps beside Copy and Pin.
//! The harness does not expose element bounds, so these assert the pure width logic instead of
//! the laid-out geometry.

use zn_ui_itempane::{citekey_row_widths, meta_value_width};
use zn_ui_list::{
    TAG_PILL_GAP, fit_tag_pills, tag_overflow_chip_width, tag_pill_width, tags_row_width,
};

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
