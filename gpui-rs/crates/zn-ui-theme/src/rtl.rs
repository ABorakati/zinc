//! Shared right-to-left (RTL) layout mirroring and i18n bridge helpers.
//!
//! Instead of scattering `if rtl { ... } else { ... }` checks across every UI crate, all
//! containers, logical paddings/margins/borders, directional icons, resize handles, sliders,
//! and horizontal keyboard navigation flow through [`LogicalStyled`] and [`DirExt`].
//!
//! Physical LTR zones (PDF pages, media/Read-Aloud controls, numbers, code, formulas, and
//! content-directed user text) simply use standard physical GPUI methods or [`Dir::Ltr`].

use gpui::{DefiniteLength, FontFallbacks, Length, SharedString, Styled};
use zn_i18n::{Arg, MsgId, SharedText, TextDir};

use crate::bidi::Dir;

/// Zero-allocation bridge from [`zn_i18n::SharedText`] to GPUI's [`SharedString`].
#[inline]
pub fn to_shared_string(text: SharedText) -> SharedString {
    match text {
        SharedText::Static(s) => SharedString::new_static(s),
        SharedText::Owned(arc) => SharedString::from(arc),
    }
}

/// Look up a fixed UI translation as a GPUI [`SharedString`].
///
/// Zero-allocation in LTR locales; in RTL locales wraps non-empty text in Unicode `RLI`..`PDI`
/// isolates so trailing punctuation (`.`, `…`, `?`, `!`), parentheses, and embedded Latin words
/// shape in true RTL paragraph order regardless of the text engine's default base direction.
#[inline]
pub fn tr(id: MsgId) -> SharedString {
    let text = zn_i18n::t(id);
    if zn_i18n::is_rtl() && !text.as_str().is_empty() {
        return SharedString::from(crate::bidi::bidi_isolate(text.as_str(), Dir::Rtl));
    }
    to_shared_string(text)
}

/// Format a parameterised UI translation as a GPUI [`SharedString`].
#[inline]
pub fn tf(id: MsgId, args: &[(&str, Arg<'_>)]) -> SharedString {
    let text = zn_i18n::tf(id, args);
    if zn_i18n::is_rtl() && !text.is_empty() {
        return SharedString::from(crate::bidi::bidi_isolate(&text, Dir::Rtl));
    }
    SharedString::from(text)
}

/// Format a pluralised UI translation as a GPUI [`SharedString`].
#[inline]
pub fn tp(id: MsgId, count: i64, args: &[(&str, Arg<'_>)]) -> SharedString {
    let text = zn_i18n::tp(id, count, args);
    if zn_i18n::is_rtl() && !text.is_empty() {
        return SharedString::from(crate::bidi::bidi_isolate(&text, Dir::Rtl));
    }
    SharedString::from(text)
}

/// Convenience wrapper for [`tf`] accepting `&str` or [`Arg`] values.
#[inline]
pub fn tr_args<'a, V: Into<Arg<'a>> + Copy>(id: MsgId, args: &[(&str, V)]) -> SharedString {
    let converted: Vec<(&str, Arg<'a>)> = args.iter().map(|&(k, v)| (k, v.into())).collect();
    tf(id, &converted)
}

/// Convenience wrapper for [`tp`] accepting `u64` count and `&str` or [`Arg`] values.
#[inline]
pub fn tr_plural<'a, V: Into<Arg<'a>> + Copy>(
    id: MsgId,
    count: u64,
    args: &[(&str, V)],
) -> SharedString {
    let converted: Vec<(&str, Arg<'a>)> = args.iter().map(|&(k, v)| (k, v.into())).collect();
    tp(id, count as i64, &converted)
}

/// Convert [`zn_i18n::TextDir`] into [`crate::bidi::Dir`].
#[inline]
pub const fn dir_from_text_dir(d: TextDir) -> Dir {
    match d {
        TextDir::Ltr => Dir::Ltr,
        TextDir::Rtl => Dir::Rtl,
    }
}

/// Logical horizontal navigation step resolved from physical Left/Right arrow keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalStep {
    /// Towards the start edge (Left in LTR, Right in RTL — e.g. collapse tree node / decrease).
    Backward,
    /// Towards the end edge (Right in LTR, Left in RTL — e.g. expand tree node / increase).
    Forward,
}

/// Shared RTL helpers on [`Dir`].
pub trait DirExt {
    fn is_rtl(self) -> bool;

    /// Mirror directional Lucide icon names in RTL; leave non-directional icons (play, pause,
    /// search, settings, check, plus, etc.) untouched.
    fn directional_icon(self, name: &str) -> &str;

    /// Transform a horizontal pointer drag delta so pane splitters grow/shrink naturally in RTL.
    fn drag_delta_x(self, dx: f32) -> f32;

    /// Map physical `"left"` / `"right"` keys to logical [`LogicalStep`].
    fn horizontal_nav(self, key: &str) -> Option<LogicalStep>;

    /// Compute normalized `[0.0, 1.0]` slider ratio from local pointer `x` within `width`.
    fn slider_ratio(self, local_x: f32, width: f32) -> f32;
}

impl DirExt for Dir {
    #[inline]
    fn is_rtl(self) -> bool {
        matches!(self, Dir::Rtl)
    }

    #[inline]
    fn directional_icon(self, name: &str) -> &str {
        if !self.is_rtl() {
            return name;
        }
        match name {
            "chevron-right" => "chevron-left",
            "chevron-left" => "chevron-right",
            "chevrons-right" => "chevrons-left",
            "chevrons-left" => "chevrons-right",
            "arrow-right" => "arrow-left",
            "arrow-left" => "arrow-right",
            "panel-left" => "panel-right",
            "panel-right" => "panel-left",
            "panel-left-close" => "panel-right-close",
            "panel-right-close" => "panel-left-close",
            "panel-left-open" => "panel-right-open",
            "panel-right-open" => "panel-left-open",
            "corner-down-right" => "corner-down-left",
            "corner-down-left" => "corner-down-right",
            "align-left" => "align-right",
            "align-right" => "align-left",
            other => other,
        }
    }

    #[inline]
    fn drag_delta_x(self, dx: f32) -> f32 {
        if self.is_rtl() { -dx } else { dx }
    }

    #[inline]
    fn horizontal_nav(self, key: &str) -> Option<LogicalStep> {
        let lower = key.to_ascii_lowercase();
        match (self, lower.as_str()) {
            (Dir::Ltr, "left" | "arrowleft") | (Dir::Rtl, "right" | "arrowright") => {
                Some(LogicalStep::Backward)
            }
            (Dir::Ltr, "right" | "arrowright") | (Dir::Rtl, "left" | "arrowleft") => {
                Some(LogicalStep::Forward)
            }
            _ => None,
        }
    }

    #[inline]
    fn slider_ratio(self, local_x: f32, width: f32) -> f32 {
        if width <= 0.0 {
            return 0.0;
        }
        let raw = (local_x / width).clamp(0.0, 1.0);
        if self.is_rtl() { 1.0 - raw } else { raw }
    }
}

/// Logical CSS-like styling helpers on any GPUI [`Styled`] element.
///
/// Maps logical start/end properties onto physical left/right according to `dir`, keeping
/// LTR layout 100% identical to existing code while mirroring cleanly in RTL.
pub trait LogicalStyled: Styled + Sized {
    /// Row flow in reading direction (`flex + flex_row` in LTR, `flex + flex_row_reverse` in RTL).
    #[inline]
    fn flex_row_dir(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.flex().flex_row_reverse()
        } else {
            self.flex().flex_row()
        }
    }

    /// Logical padding-inline-start (`pl` in LTR, `pr` in RTL).
    #[inline]
    fn ps(self, dir: Dir, len: impl Into<DefiniteLength>) -> Self {
        let len: DefiniteLength = len.into();
        if dir.is_rtl() {
            self.pr(len)
        } else {
            self.pl(len)
        }
    }

    /// Logical padding-inline-end (`pr` in LTR, `pl` in RTL).
    #[inline]
    fn pe(self, dir: Dir, len: impl Into<DefiniteLength>) -> Self {
        let len: DefiniteLength = len.into();
        if dir.is_rtl() {
            self.pl(len)
        } else {
            self.pr(len)
        }
    }

    /// Logical margin-inline-start (`ml` in LTR, `mr` in RTL).
    #[inline]
    fn ms(self, dir: Dir, len: impl Into<Length>) -> Self {
        let len: Length = len.into();
        if dir.is_rtl() {
            self.mr(len)
        } else {
            self.ml(len)
        }
    }

    /// Logical margin-inline-end (`mr` in LTR, `ml` in RTL).
    #[inline]
    fn me(self, dir: Dir, len: impl Into<Length>) -> Self {
        let len: Length = len.into();
        if dir.is_rtl() {
            self.ml(len)
        } else {
            self.mr(len)
        }
    }

    /// Logical start 1px border (`border_l_1` in LTR, `border_r_1` in RTL).
    #[inline]
    fn border_s_1(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.border_r_1()
        } else {
            self.border_l_1()
        }
    }

    /// Logical end 1px border (`border_r_1` in LTR, `border_l_1` in RTL).
    #[inline]
    fn border_e_1(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.border_l_1()
        } else {
            self.border_r_1()
        }
    }

    /// Logical inset-inline-start (`left` in LTR, `right` in RTL).
    #[inline]
    fn inset_s(self, dir: Dir, len: impl Into<Length>) -> Self {
        let len: Length = len.into();
        if dir.is_rtl() {
            self.right(len)
        } else {
            self.left(len)
        }
    }

    /// Logical inset-inline-end (`right` in LTR, `left` in RTL).
    #[inline]
    fn inset_e(self, dir: Dir, len: impl Into<Length>) -> Self {
        let len: Length = len.into();
        if dir.is_rtl() {
            self.left(len)
        } else {
            self.right(len)
        }
    }

    /// Logical text alignment at the start edge (`text_left` in LTR, `text_right` in RTL).
    #[inline]
    fn text_start(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.text_right()
        } else {
            self.text_left()
        }
    }

    /// Logical text alignment at the end edge (`text_right` in LTR, `text_left` in RTL).
    #[inline]
    fn text_end(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.text_left()
        } else {
            self.text_right()
        }
    }

    /// Logical horizontal items alignment on a column container (`items_start` in LTR, `items_end` in RTL).
    #[inline]
    fn items_start_dir(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.items_end()
        } else {
            self.items_start()
        }
    }

    /// Logical horizontal items alignment at the end edge on a column container.
    #[inline]
    fn items_end_dir(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.items_start()
        } else {
            self.items_end()
        }
    }

    /// Logical justify-start on a physical row (or toggle track).
    #[inline]
    fn justify_start_dir(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.justify_end()
        } else {
            self.justify_start()
        }
    }

    /// Logical justify-end on a physical row (or toggle track).
    #[inline]
    fn justify_end_dir(self, dir: Dir) -> Self {
        if dir.is_rtl() {
            self.justify_start()
        } else {
            self.justify_end()
        }
    }

    /// Apply locale-appropriate font fallbacks without overwriting weight or style.
    #[inline]
    fn with_locale_fallbacks(mut self, fallbacks: &Option<FontFallbacks>) -> Self {
        if let Some(fb) = fallbacks {
            self.text_style().font_fallbacks = Some(fb.clone());
        }
        self
    }
}

impl<T: Styled + Sized> LogicalStyled for T {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directional_icons_flip_only_in_rtl_and_keep_media_icons_unchanged() {
        assert_eq!(Dir::Ltr.directional_icon("chevron-right"), "chevron-right");
        assert_eq!(Dir::Rtl.directional_icon("chevron-right"), "chevron-left");
        assert_eq!(Dir::Rtl.directional_icon("chevron-left"), "chevron-right");
        assert_eq!(Dir::Rtl.directional_icon("panel-left"), "panel-right");
        assert_eq!(Dir::Rtl.directional_icon("arrow-right"), "arrow-left");
        // Media controls and neutral icons must NEVER flip in RTL.
        assert_eq!(Dir::Rtl.directional_icon("play"), "play");
        assert_eq!(Dir::Rtl.directional_icon("pause"), "pause");
        assert_eq!(Dir::Rtl.directional_icon("skip-forward"), "skip-forward");
        assert_eq!(Dir::Rtl.directional_icon("search"), "search");
        assert_eq!(Dir::Rtl.directional_icon("check"), "check");
    }

    #[test]
    fn drag_nav_and_slider_mirror_cleanly() {
        assert_eq!(Dir::Ltr.drag_delta_x(10.0), 10.0);
        assert_eq!(Dir::Rtl.drag_delta_x(10.0), -10.0);

        assert_eq!(Dir::Ltr.horizontal_nav("left"), Some(LogicalStep::Backward));
        assert_eq!(Dir::Rtl.horizontal_nav("left"), Some(LogicalStep::Forward));
        assert_eq!(Dir::Rtl.horizontal_nav("right"), Some(LogicalStep::Backward));

        assert!((Dir::Ltr.slider_ratio(25.0, 100.0) - 0.25).abs() < 1e-6);
        assert!((Dir::Rtl.slider_ratio(25.0, 100.0) - 0.75).abs() < 1e-6);
    }
}
