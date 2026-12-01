//! Regression: pane cards must draw a real 1px stroke in the theme border colour.
//!
//! The cards used to rely only on a ~5% opaque 1px shadow ring, so their edges and rounded
//! outside corners were barely visible against the window background.

use gpui::{Styled, px};
use zn_ui_theme::card_surface;
use zn_ui_theme::tokens::{ColorSchemeId, FontChoice, ThemeMode, ThemeTokens};

fn tokens(mode: ThemeMode) -> ThemeTokens {
    ThemeTokens::build(mode, ColorSchemeId::Paper, "#2f6fdc", FontChoice::Inter, 13.0)
}

/// Lightness difference between two colours.
fn visible_gap(a: gpui::Hsla, b: gpui::Hsla) -> f32 {
    (a.l - b.l).abs()
}

#[test]
fn border_token_is_visible_against_pane_and_window_backgrounds() {
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let t = tokens(mode);
        assert_ne!(t.border, t.background, "{mode:?}: border equals pane background");
        assert_ne!(t.border, t.canvas, "{mode:?}: border equals window background");
        assert!(
            visible_gap(t.border, t.background) >= 0.04,
            "{mode:?}: border too close to pane background"
        );
        assert!(
            visible_gap(t.border, t.canvas) >= 0.04,
            "{mode:?}: border too close to window background"
        );
    }
}

#[test]
fn pane_card_container_applies_one_pixel_border_in_theme_border_colour() {
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let t = tokens(mode);
        let mut card = card_surface(&t);
        let style = card.style();
        assert_eq!(
            style.border_color,
            Some(t.border),
            "{mode:?}: card border colour is not the theme border token"
        );
        assert_eq!(style.border_widths.top, Some(px(1.).into()), "{mode:?}: top");
        assert_eq!(style.border_widths.right, Some(px(1.).into()), "{mode:?}: right");
        assert_eq!(style.border_widths.bottom, Some(px(1.).into()), "{mode:?}: bottom");
        assert_eq!(style.border_widths.left, Some(px(1.).into()), "{mode:?}: left");
    }
}
