//! Regression: the rounded corners of pane cards must read as the same 1px line as the
//! straight edges.
//!
//! GPUI grows a spread shadow's bounds but not its corner radius, and snaps shadow and quad
//! bounds differently, so the old 1px spread ring drew a second, differently curved line just
//! outside the card's border at the corners. Children that paint a background into a card
//! corner must also follow the inner curve (card radius minus border), because GPUI clips to
//! rectangles only.

use gpui::{Styled, px};
use zn_ui_theme::tokens::{
    ColorSchemeId, CornerStyle, FontChoice, ThemeAppearance, ThemeMode, ThemeTokens,
};
use zn_ui_theme::{CARD_BORDER_WIDTH, CARD_INNER_RADIUS, CARD_RADIUS, card_surface};

fn tokens(mode: ThemeMode) -> ThemeTokens {
    ThemeTokens::build(mode, ColorSchemeId::Paper, "#2f6fdc", FontChoice::Inter, 13.0)
}

fn tokens_with_corners(mode: ThemeMode, corners: CornerStyle) -> ThemeTokens {
    ThemeTokens::build_with_appearance(
        mode,
        false,
        ColorSchemeId::Paper,
        "#2f6fdc",
        FontChoice::Inter,
        13.0,
        ThemeAppearance {
            corners,
            ..ThemeAppearance::default()
        },
    )
}

const MODES: [ThemeMode; 2] = [ThemeMode::Light, ThemeMode::Dark];

#[test]
fn card_shadow_has_no_spread_ring_but_keeps_soft_shadows() {
    for mode in MODES {
        let t = tokens(mode);
        let shadows = t.card_shadow();
        assert!(!shadows.is_empty(), "{mode:?}: card lost its drop shadow");
        for s in &shadows {
            assert_eq!(s.spread_radius, px(0.), "{mode:?}: card shadow has a spread ring");
            assert!(s.blur_radius > px(0.), "{mode:?}: card shadow is a hard ring");
        }
        let raised = t.raised_shadow();
        assert!(
            raised.iter().any(|s| s.spread_radius != px(0.)),
            "{mode:?}: raised shadow no longer has a ring; revisit card_shadow"
        );
        // the ring and the wide 32px blur are dropped: the blur showed as a square halo behind
        // the rounded top corners
        assert_eq!(shadows.len() + 2, raised.len(), "{mode:?}: only the ring and the wide blur are dropped");
        assert!(
            shadows.iter().all(|s| s.blur_radius <= px(4.)),
            "{mode:?}: a card shadow blurs further than its corners are rounded"
        );
    }
}

#[test]
fn card_surface_uses_the_ringless_shadow_and_declared_radius() {
    for mode in MODES {
        for corners in CornerStyle::ALL {
            let t = tokens_with_corners(mode, *corners);
            let mut card = card_surface(&t);
            let style = card.style();
            let shadows = style.box_shadow.clone().expect("card has a shadow");
            assert_eq!(shadows.len(), t.card_shadow().len(), "{mode:?}/{corners:?}: card shadow");
            assert!(
                shadows.iter().all(|s| s.spread_radius == px(0.)),
                "{mode:?}/{corners:?}: card shadow has a spread ring"
            );
            let r = Some(px(t.radius_panel).into());
            assert_eq!(style.corner_radii.top_left, r, "{mode:?}/{corners:?}: top_left");
            assert_eq!(style.corner_radii.top_right, r, "{mode:?}/{corners:?}: top_right");
            assert_eq!(style.corner_radii.bottom_left, r, "{mode:?}/{corners:?}: bottom_left");
            assert_eq!(style.corner_radii.bottom_right, r, "{mode:?}/{corners:?}: bottom_right");
            assert_eq!(style.border_widths.top, Some(px(CARD_BORDER_WIDTH).into()));
        }
    }
}

#[test]
fn inner_radius_is_card_radius_minus_border() {
    assert_eq!(CARD_RADIUS, 14.0);
    assert_eq!(CARD_BORDER_WIDTH, 1.0);
    assert_eq!(CARD_INNER_RADIUS, CARD_RADIUS - CARD_BORDER_WIDTH);
    for (corners, expected_inner) in [
        (CornerStyle::Rounded, 13.0),
        (CornerStyle::Subtle, 7.0),
        (CornerStyle::Sharp, 1.0),
    ] {
        let t = tokens_with_corners(ThemeMode::Light, corners);
        assert_eq!(
            t.radius_panel_inner(),
            expected_inner,
            "{corners:?}: radius_panel_inner must track radius_panel - border"
        );
    }
}

/// Edge children of the pane cards must derive their inner radius from `theme.radius_panel_inner()`,
/// not a literal `14.` or the fixed `CARD_INNER_RADIUS` constant.
#[test]
fn edge_children_use_the_inner_corner_radius() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let files = [
        "zn-ui-list/src/lib.rs",
        "zn-ui-itempane/src/header.rs",
        "zn-ui-itempane/src/views.rs",
    ];
    for f in files {
        let src = std::fs::read_to_string(root.join(f)).expect(f);
        assert!(
            src.contains("radius_panel_inner()"),
            "{f}: expected edge children to derive inner radius via theme.radius_panel_inner()"
        );
        for (i, line) in src.lines().enumerate() {
            let l = line.trim();
            assert!(
                !(l.starts_with(".rounded_t(px(14.")
                    || l.starts_with(".rounded_b(px(14.")
                    || l.contains("CARD_INNER_RADIUS")),
                "{f}:{}: edge child uses a hardcoded radius inside the card border: {l}",
                i + 1
            );
        }
    }
}
