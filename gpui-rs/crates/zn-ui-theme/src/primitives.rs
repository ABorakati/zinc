use std::time::Duration;

use gpui::{
    Div, ElementId, FontWeight, Hsla, InteractiveElement, ParentElement, ScrollHandle, SharedString,
    Stateful, Styled, Svg, TimedTransformation, Transformation, div, px,
};

use crate::assets::icon;
use crate::glass::pressable;
use crate::tokens::{ThemeTokens, with_alpha};

/// Raised 14px rounded card matching `const CARD = "min-w-0 rounded-[14px] bg-background shadow-raised"`.
///
/// The shadow's 1px ring is only ~5% opaque, so the card also draws a real 1px
/// stroke in the theme border colour; it follows the rounded corners.
pub fn card_surface(theme: &ThemeTokens) -> Div {
    div()
        .min_w_0()
        .rounded(px(theme.radius_panel))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .shadow(theme.card_shadow())
}

/// Outer corner radius of a pane card.
pub const CARD_RADIUS: f32 = 14.;
/// Border width of a pane card.
pub const CARD_BORDER_WIDTH: f32 = 1.;
/// Corner radius for a child that paints a background in a pane card's corner. GPUI clips
/// to rectangles only, so such a child must follow the card's inner (inside the border) curve.
pub const CARD_INNER_RADIUS: f32 = CARD_RADIUS - CARD_BORDER_WIDTH;

/// 1px hairline divider (`border-soft`).
pub fn divider(theme: &ThemeTokens) -> Div {
    div().h(px(1.)).w_full().flex_none().bg(theme.border_soft)
}

/// A small "busy" mark: the `loader` icon turning once every 0.9 seconds. Draw it only while
/// work is running; it asks the window for a new frame while it is on screen.
pub fn spinner(size_px: f32, color: Hsla) -> Svg {
    icon("loader", size_px, color).with_timed_transformation(TimedTransformation::rotation(
        Duration::from_millis(900),
        Transformation::default(),
    ))
}

/// Vertical 1px divider inside toolbars.
pub fn v_divider(height_px: f32, theme: &ThemeTokens) -> Div {
    div()
        .w(px(1.))
        .h(px(height_px))
        .flex_none()
        .bg(theme.border)
}

/// Small rounded pill count badge (`h-[18px] min-w-[22px] rounded-full bg-border-soft px-1.5`).
pub fn count_badge(n: i64, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(18.)))
        .min_w(px(22.))
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.border_soft)
        .px(px(6.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.secondary_foreground)
                .whitespace_nowrap()
                .child(format_number(n)),
        )
}

/// Format an integer with comma grouping (`1234` -> `"1,234"`).
pub fn format_number(n: i64) -> String {
    let neg = n < 0;
    let s = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Square ghost/toggle icon button (TopBar `PanelButton`, Reader toolbar `IconButton`, ItemPane `IconBtn`).
pub fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    box_px: f32,
    icon_px: f32,
    active: bool,
    accent: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let fg = if accent {
        theme.primary
    } else if active {
        theme.foreground
    } else {
        theme.muted_foreground
    };
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let el = div()
        .id(id)
        .flex()
        .flex_none()
        .size(px(box_px))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .cursor_pointer()
        .child(icon(icon_name, icon_px, fg));
    if active {
        pressable(el.bg(theme.border), theme, theme.border, false)
    } else {
        pressable(el, theme, hover_bg, false)
    }
}

/// Toggle switch matching `ui/Switch` in Settings.
pub fn toggle_switch(
    id: impl Into<ElementId>,
    checked: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let track_bg = if checked { theme.primary } else { theme.switch_off };
    let thumb_bg = theme.background;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .w(px(36.))
        .h(px(20.))
        .rounded_full()
        .p(px(2.))
        .bg(track_bg)
        .cursor_pointer()
        .when(checked, |d| d.justify_end())
        .when(!checked, |d| d.justify_start())
        .child(
            div()
                .size(px(16.))
                .rounded_full()
                .bg(thumb_bg)
                .shadow(theme.sm_shadow()),
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Outline,
    Ghost,
    Danger,
}

/// Quiet Paper button (`sm` or `md`).
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_name: Option<&str>,
    variant: ButtonVariant,
    height_px: f32,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let (bg, fg, border, hover_bg): (Hsla, Hsla, Option<Hsla>, Hsla) = match variant {
        ButtonVariant::Primary => (
            theme.primary,
            theme.primary_foreground,
            None,
            with_alpha(theme.primary, 0.90),
        ),
        ButtonVariant::Outline => (
            theme.background,
            theme.foreground,
            Some(theme.input),
            theme.muted,
        ),
        ButtonVariant::Ghost => (
            Hsla::transparent_black(),
            theme.foreground,
            None,
            with_alpha(theme.foreground, 0.06),
        ),
        ButtonVariant::Danger => (
            theme.destructive,
            theme.destructive_foreground,
            None,
            with_alpha(theme.destructive, 0.90),
        ),
    };

    let mut d = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(height_px)))
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .px(px(12.))
        .bg(bg)
        .cursor_pointer();
    d = pressable(d, theme, hover_bg, variant != ButtonVariant::Ghost);

    if let Some(bc) = border {
        d = d.border_1().border_color(bc);
    }
    if variant == ButtonVariant::Primary {
        d = d.shadow(theme.primary_shadow());
    }
    if let Some(ic) = icon_name {
        d = d.child(icon(ic, 14., fg));
    }
    d.child(
        div()
            .text_size(px(12.5 * theme.scale))
            .font_weight(if variant == ButtonVariant::Primary {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(fg)
            .whitespace_nowrap()
            .child(label.into()),
    )
}

/// Compact Quiet Paper selection checkbox (supports unchecked, checked, and indeterminate).
pub fn list_checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    indeterminate: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let active = checked || indeterminate;
    let border_col = if active {
        theme.primary
    } else {
        with_alpha(theme.muted_foreground, 0.55)
    };
    let hover_border = theme.primary;
    let hover_bg = if active {
        with_alpha(theme.primary, 0.88)
    } else {
        with_alpha(theme.primary, 0.10)
    };
    let mut box_el = div()
        .id(id)
        .flex()
        .flex_none()
        .size(px(16.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(border_col)
        .bg(if active {
            theme.primary
        } else {
            Hsla::transparent_black()
        })
        .cursor_pointer()
        .hover(move |s| s.border_color(hover_border).bg(hover_bg));
    if checked {
        box_el = box_el.child(icon("check", 11., theme.primary_foreground));
    } else if indeterminate {
        box_el = box_el.child(icon("minus", 11., theme.primary_foreground));
    }
    box_el
}

/// Thin right-edge scrollbar thumb indicator for scrollable popovers and nested lists.
/// Renders nothing when the list fits without vertical scrolling.
pub fn scroll_thumb_overlay(handle: &ScrollHandle, theme: &ThemeTokens) -> Option<Div> {
    let max_y = f32::from(handle.max_offset().y);
    if max_y <= 1.0 {
        return None;
    }
    let viewport_h = f32::from(handle.bounds().size.height);
    if viewport_h <= 8.0 {
        return None;
    }
    let track_pad = 3.0_f32;
    let track_h = (viewport_h - track_pad * 2.0).max(8.0);
    let content_h = viewport_h + max_y;
    let thumb_h = ((viewport_h / content_h) * track_h).clamp(22.0, track_h);
    let scroll_y = (-f32::from(handle.offset().y)).clamp(0.0, max_y);
    let frac = (scroll_y / max_y).clamp(0.0, 1.0);
    let thumb_top = track_pad + frac * (track_h - thumb_h);

    Some(
        div()
            .absolute()
            .top(px(thumb_top))
            .right(px(2.))
            .w(px(4.))
            .h(px(thumb_h))
            .rounded_full()
            .bg(with_alpha(theme.muted_foreground, 0.42)),
    )
}

/// Extension helper to keep `.when(...)` ergonomic in all UI crates without extra imports.
pub trait WhenExt: Sized {
    fn when(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
    }
}

impl<T> WhenExt for T {}
