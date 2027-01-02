//! The list of the library's tags, for the sidebar and for the dialogs: which tags it shows, and how they look.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, Stateful, Styled, div,
    prelude::FluentBuilder as _, px,
};
use zn_i18n::MsgId;
use zn_ui_state::{AppState, TagColor, TagCount};
use zn_ui_theme::{
    ThemeTokens,
    bidi::{auto_bidi, is_rtl},
    icon, parse_hex_color, tr, with_alpha,
};

const TAG_LIMIT: usize = 500;

/// Where the tags of [`tag_pill`] go.
pub(crate) fn tag_pills() -> Div {
    div().flex().flex_wrap().items_start().gap(px(4.)).w_full()
}

/// One tag, with its colour and the number of its key. `active`: it is chosen. The caller adds what a click does.
pub(crate) fn tag_pill(
    name: &'static str,
    idx: usize,
    tag: &str,
    active: bool,
    colors: &HashMap<String, TagColor>,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let color = colors.get(tag);
    let dot = color.and_then(|c| parse_hex_color(&c.color));
    let slot = color.filter(|c| c.position < 9).map(|c| c.position + 1);
    let (background, border, hover_border) = if active {
        (theme.primary_tint, with_alpha(theme.primary, 0.55), theme.primary)
    } else {
        (theme.background, theme.border, with_alpha(theme.primary, 0.5))
    };
    let (text, slot_text, weight) = if active {
        (theme.primary_deep, theme.primary_deep, FontWeight::SEMIBOLD)
    } else {
        (theme.secondary_foreground, theme.muted_foreground, FontWeight::NORMAL)
    };
    div()
        .id((name, idx))
        .debug_selector(move || format!("{name}-{idx}"))
        .flex()
        .flex_none()
        .h(px(crate::grow(theme.scale, 24.)))
        .max_w_full()
        .items_center()
        .gap(px(5.))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(background)
        .px(px(10.))
        .cursor_pointer()
        .hover(move |s| s.border_color(hover_border))
        .when(active, |d| d.shadow(theme.sm_shadow()).child(icon("check", 12., theme.primary_deep)))
        .children(dot.map(|dot| div().size(px(7.)).flex_none().rounded_full().bg(dot)))
        .child(
            div()
                .max_w(px(crate::grow(theme.scale, 200.)))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12. * theme.scale))
                .font_weight(weight)
                .text_color(text)
                .when(is_rtl(tag), |d| d.text_right())
                .child(auto_bidi(tag)),
        )
        .children(slot.map(|slot| {
            div()
                .flex_none()
                .text_size(px(10. * theme.scale))
                .font_family(theme.font_mono.clone())
                .text_color(slot_text)
                .child(slot.to_string())
        }))
}

/// Says how many tags there are beyond the limit.
pub(crate) fn more_tags(total: usize, theme: &ThemeTokens) -> Option<Div> {
    let more = total.checked_sub(TAG_LIMIT).filter(|more| *more > 0)?;
    let text = zn_ui_theme::tf(MsgId::SidebarPlusMore, &[("count", zn_i18n::Arg::Int(more as i64))]);
    let line = div().flex().h(px(crate::grow(theme.scale, 24.))).items_center().px(px(6.));
    Some(line.text_size(px(12. * theme.scale)).text_color(theme.muted_foreground).child(text))
}

/// Says why the list is empty.
pub(crate) fn no_tags(loading: bool, has_visible_tags: bool, theme: &ThemeTokens) -> impl IntoElement + use<> {
    let text: SharedString = if loading {
        tr(MsgId::SidebarLoadingTags)
    } else if !has_visible_tags {
        tr(MsgId::SidebarNoTags)
    } else {
        tr(MsgId::SidebarNoMatchingTags)
    };
    div().px(px(4.)).py(px(2.)).text_size(px(12. * theme.scale)).text_color(theme.muted_foreground).child(text)
}

fn contains_ascii_ignore_case(haystack: &str, needle_ascii_lower: &str) -> bool {
    let q = needle_ascii_lower.as_bytes();
    if q.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    if q.len() > h.len() {
        return false;
    }
    h.windows(q.len()).any(|w| w.eq_ignore_ascii_case(q))
}

fn cmp_ascii_lowercase(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|x| x.to_ascii_lowercase())
        .cmp(b.bytes().map(|y| y.to_ascii_lowercase()))
}

/// The tags that the list shows for what is typed: whether the library has any, how many match, and the first
/// [`TAG_LIMIT`] of them, those with a colour first.
pub(crate) fn compute_visible_tags_top(st: &AppState, query_lower: &str) -> (bool, usize, Rc<[TagCount]>) {
    let filter_auto = !st.show_auto_tags && !st.auto_only_tags.is_empty();
    let has_query = !query_lower.is_empty();
    let mut has_visible_tags = false;
    let mut matching: Vec<(&TagCount, usize)> = Vec::new();
    for t in &st.tags {
        if filter_auto
            && st.auto_only_tags.contains(&t.tag)
            && !st.tag_colors.contains_key(&t.tag)
        {
            continue;
        }
        has_visible_tags = true;
        if has_query && !contains_ascii_ignore_case(&t.tag, query_lower) {
            continue;
        }
        let pos = st
            .tag_colors
            .get(&t.tag)
            .map(|c| c.position)
            .unwrap_or(usize::MAX);
        matching.push((t, pos));
    }
    let total_filtered = matching.len();
    let cmp = |a: &(&TagCount, usize), b: &(&TagCount, usize)| {
        a.1.cmp(&b.1)
            .then_with(|| cmp_ascii_lowercase(&a.0.tag, &b.0.tag))
    };
    if matching.len() > TAG_LIMIT {
        matching.select_nth_unstable_by(TAG_LIMIT, cmp);
        matching.truncate(TAG_LIMIT);
    }
    matching.sort_unstable_by(cmp);
    let shown: Rc<[TagCount]> = matching
        .into_iter()
        .map(|(t, _)| t.clone())
        .collect::<Vec<_>>()
        .into();
    (has_visible_tags, total_filtered, shown)
}
