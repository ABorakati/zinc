//! Static, theme-derived skeleton placeholder primitives.
//!
//! Zero animations, timers, or frame-invalidation overhead — every primitive is a
//! plain GPUI [`Div`] styled from [`ThemeTokens`] so light and dark themes both
//! render subtle, crisp placeholders instantly without delaying real content.

use gpui::{Div, Hsla, ParentElement, Styled, div, px, relative};

use crate::{ThemeTokens, with_alpha};

#[inline]
fn fill_primary(theme: &ThemeTokens) -> Hsla {
    with_alpha(theme.muted_foreground, if theme.dark { 0.16 } else { 0.13 })
}

#[inline]
fn fill_secondary(theme: &ThemeTokens) -> Hsla {
    with_alpha(theme.muted_foreground, if theme.dark { 0.10 } else { 0.08 })
}

#[inline]
fn bar_radius(height_px: f32, theme: &ThemeTokens) -> f32 {
    theme.radius_sm.min((height_px * 0.5).max(1.0))
}

fn paragraph_line_widths(line_count: usize) -> Vec<f32> {
    const BODY_WIDTHS: [f32; 5] = [0.96, 0.92, 0.98, 0.89, 0.94];
    let mut widths = Vec::with_capacity(line_count);
    for idx in 0..line_count {
        if line_count == 1 {
            widths.push(0.74);
        } else if idx + 1 == line_count {
            widths.push(0.62);
        } else {
            widths.push(BODY_WIDTHS[idx % BODY_WIDTHS.len()]);
        }
    }
    widths
}

fn page_frame_dimensions(aspect_w: f32, aspect_h: f32, max_w: f32) -> (f32, f32) {
    let w = if max_w.is_finite() && max_w > 0.0 {
        max_w
    } else {
        0.0
    };
    let ratio = if aspect_w.is_finite()
        && aspect_h.is_finite()
        && aspect_w > 0.0
        && aspect_h > 0.0
    {
        (aspect_h / aspect_w).clamp(0.25, 4.0)
    } else {
        // US Letter portrait fallback (~1.294) when page dimensions are unavailable.
        11.0 / 8.5
    };
    let h = (w * ratio).max(if w > 0.0 { 1.0 } else { 0.0 });
    (w, h)
}

/// Single rounded placeholder bar of exact pixel width and height.
pub fn bar(width_px: f32, height_px: f32, theme: &ThemeTokens) -> Div {
    let w = width_px.max(0.0);
    let h = height_px.max(1.0);
    div()
        .flex_none()
        .w(px(w))
        .h(px(h))
        .rounded(px(bar_radius(h, theme)))
        .bg(fill_primary(theme))
}

/// Full-width rounded placeholder bar.
pub fn bar_full(height_px: f32, theme: &ThemeTokens) -> Div {
    let h = height_px.max(1.0);
    div()
        .w_full()
        .min_w_0()
        .h(px(h))
        .rounded(px(bar_radius(h, theme)))
        .bg(fill_primary(theme))
}

/// Vertical stack of fractional-width (`0.0..=1.0`) placeholder lines.
pub fn lines(widths_pct: &[f32], line_h: f32, gap: f32, theme: &ThemeTokens) -> Div {
    let h = line_h.max(1.0);
    let radius = bar_radius(h, theme);
    let fill = fill_primary(theme);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(gap.max(0.0)))
        .children(widths_pct.iter().map(|&pct| {
            let clamped = if pct.is_finite() {
                pct.clamp(0.0, 1.0)
            } else {
                0.0
            };
            div()
                .w(relative(clamped))
                .h(px(h))
                .rounded(px(radius))
                .bg(fill)
        }))
}

/// Lightweight placeholder rows for item lists / duplicates / search results.
pub fn list_rows(count: usize, compact: bool, theme: &ThemeTokens) -> Div {
    const TITLE_WIDTHS: [f32; 6] = [0.76, 0.64, 0.84, 0.58, 0.72, 0.68];
    const META_WIDTHS: [f32; 6] = [0.42, 0.34, 0.48, 0.38, 0.45, 0.32];

    let title_fill = fill_primary(theme);
    let meta_fill = fill_secondary(theme);
    let divider_color = with_alpha(theme.border_soft, 0.85);

    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .children((0..count).map(|idx| {
            let title_w = TITLE_WIDTHS[idx % TITLE_WIDTHS.len()];
            let meta_w = META_WIDTHS[idx % META_WIDTHS.len()];
            if compact {
                let title_h = 10.0;
                let meta_h = 9.0;
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(7.0))
                    .gap(px(12.0))
                    .border_b_1()
                    .border_color(divider_color)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w(relative(title_w))
                                    .h(px(title_h))
                                    .rounded(px(bar_radius(title_h, theme)))
                                    .bg(title_fill),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(44.0))
                            .h(px(meta_h))
                            .rounded(px(bar_radius(meta_h, theme)))
                            .bg(meta_fill),
                    )
            } else {
                let title_h = 12.0;
                let meta_h = 9.0;
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .px(px(14.0))
                    .py(px(11.0))
                    .gap(px(7.0))
                    .border_b_1()
                    .border_color(divider_color)
                    .child(
                        div()
                            .w(relative(title_w))
                            .h(px(title_h))
                            .rounded(px(bar_radius(title_h, theme)))
                            .bg(title_fill),
                    )
                    .child(
                        div()
                            .w(relative(meta_w))
                            .h(px(meta_h))
                            .rounded(px(bar_radius(meta_h, theme)))
                            .bg(meta_fill),
                    )
            }
        }))
}

/// Reflowed reading-view paragraph skeleton block (`lines` lines of varied natural widths).
pub fn paragraph_block(lines: usize, theme: &ThemeTokens) -> Div {
    let widths = paragraph_line_widths(lines);
    crate::skeleton::lines(&widths, 11.0, 9.0, theme)
}

/// Lightweight PDF page frame skeleton sized to `(aspect_w, aspect_h)` within `max_w`.
pub fn page_frame(aspect_w: f32, aspect_h: f32, max_w: f32, theme: &ThemeTokens) -> Div {
    let (w, h) = page_frame_dimensions(aspect_w, aspect_h, max_w);
    let mut frame = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(w))
        .h(px(h))
        .rounded(px(theme.radius_md))
        .bg(theme.card)
        .border_1()
        .border_color(with_alpha(theme.border, 0.65))
        .overflow_hidden();

    if w >= 120.0 && h >= 140.0 {
        let pad = (w * 0.09).clamp(12.0, 40.0);
        let heading_h = if h >= 260.0 { 13.0 } else { 10.0 };
        frame = frame
            .p(px(pad))
            .gap(px(14.0))
            .child(
                div()
                    .w(relative(0.55))
                    .h(px(heading_h))
                    .rounded(px(bar_radius(heading_h, theme)))
                    .bg(fill_primary(theme)),
            )
            .child(paragraph_block(if h >= 320.0 { 4 } else { 2 }, theme));
        if h >= 380.0 {
            frame = frame.child(paragraph_block(3, theme));
        }
    }

    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraph_widths_have_natural_trailing_line() {
        assert!(paragraph_line_widths(0).is_empty());
        assert_eq!(paragraph_line_widths(1), vec![0.74]);
        let four = paragraph_line_widths(4);
        assert_eq!(four.len(), 4);
        assert!(four[0] > four[3]);
        assert!(four.iter().all(|&w| (0.0..=1.0).contains(&w)));
    }

    #[test]
    fn page_frame_dimensions_preserve_aspect_and_handle_invalid_inputs() {
        let (w, h) = page_frame_dimensions(612.0, 792.0, 600.0);
        assert!((w - 600.0).abs() < 0.01);
        assert!((h - 600.0 * (792.0 / 612.0)).abs() < 0.01);

        let (fw, fh) = page_frame_dimensions(0.0, -10.0, 400.0);
        assert!((fw - 400.0).abs() < 0.01);
        assert!(fh > fw);

        let (zw, zh) = page_frame_dimensions(100.0, 100.0, f32::NAN);
        assert_eq!((zw, zh), (0.0, 0.0));
    }

    #[test]
    fn skeleton_builders_construct_for_light_and_dark_themes() {
        for mode in [crate::ThemeMode::Light, crate::ThemeMode::Dark] {
            let theme = ThemeTokens::build(
                mode,
                crate::ColorSchemeId::Paper,
                "#2f6fdc",
                crate::FontChoice::Inter,
                13.0,
            );
            let _ = bar(80.0, 12.0, &theme);
            let _ = bar_full(10.0, &theme);
            let _ = lines(&[0.9, 0.7, 0.5], 10.0, 6.0, &theme);
            let _ = list_rows(5, true, &theme);
            let _ = list_rows(5, false, &theme);
            let _ = paragraph_block(4, &theme);
            let _ = page_frame(612.0, 792.0, 540.0, &theme);
            let _ = page_frame(612.0, 792.0, 64.0, &theme);
        }
    }
}
