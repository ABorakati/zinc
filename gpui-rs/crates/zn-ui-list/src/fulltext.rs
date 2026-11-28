use std::ops::Range;

use gpui::{
    App, ClickEvent, Context, Entity, FontWeight, HighlightStyle, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, StyledText, Window, div, px,
};
use zn_ui_state::{AppState, MenuAction};
use zn_ui_theme::{ThemeTokens, WhenExt, format_number, mix_hsla, with_alpha};

use crate::ItemsPaneView;

pub fn render_fulltext_view(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let st = state.read(cx);
    let hits = &st.fulltext_hits;
    let total = st.fulltext_total;
    let has_query = !st.filter_query.trim().is_empty();

    let match_bg = with_alpha(theme.primary, 0.28);
    let hover_bg = with_alpha(theme.accent, 0.50);
    let selected_bg = mix_hsla(theme.primary, 0.10, theme.card);

    let mut scroll = div()
        .id("items-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll();

    if hits.is_empty() {
        scroll = scroll.child(
            div()
                .flex()
                .w_full()
                .justify_center()
                .p(px(24.))
                .child(
                    div()
                        .text_size(px(13. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(if has_query {
                            "No matches"
                        } else {
                            "Type to search titles, notes and full text"
                        }),
                ),
        );
    } else {
        for (idx, hit) in hits.iter().enumerate() {
            let selected = st.is_selected(&hit.key);
            let title_str = if hit.title.trim().is_empty() {
                "(untitled)".to_owned()
            } else {
                hit.title.clone()
            };
            let matched: Vec<String> = hit
                .matched_in
                .iter()
                .map(|m| format!("{m:?}").to_ascii_lowercase())
                .collect();
            let mut meta = hit.creators_summary.clone();
            if let Some(y) = hit.year {
                if !meta.is_empty() {
                    meta.push(' ');
                }
                meta.push_str(&format!("({y})"));
            }
            if !matched.is_empty() {
                if !meta.is_empty() {
                    meta.push_str(" · ");
                }
                meta.push_str(&matched.join(", "));
            }

            let (plain, ranges) = parse_snippet(&hit.snippet);
            let highlights: Vec<(Range<usize>, HighlightStyle)> = ranges
                .into_iter()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            background_color: Some(match_bg),
                            ..Default::default()
                        },
                    )
                })
                .collect();

            let state_c = state.clone();
            let key_c = hit.key.clone();
            let hit_title = title_str.clone();

            scroll = scroll.child(
                div()
                    .id(("ft-hit", idx))
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .gap(px(2.))
                    .border_b_1()
                    .border_color(with_alpha(theme.border, 0.40))
                    .px(px(16.))
                    .py(px(10.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(selected_bg))
                    .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        let mods = ev.modifiers();
                        let ctrl = mods.control || mods.platform;
                        state_c.update(cx, |st, cx| {
                            st.select_item(key_c.clone(), idx, false, ctrl, cx);
                            if ev.click_count() >= 2 && !ctrl {
                                if let Some(att_key) = st
                                    .selected_detail
                                    .as_ref()
                                    .and_then(|d| {
                                        d.children
                                            .iter()
                                            .find(|c| c.item_type == "attachment")
                                            .map(|c| c.key.clone())
                                    })
                                {
                                    st.open_attachment_tab(&att_key, &hit_title, &key_c, cx);
                                } else {
                                    st.run_menu_action(
                                        MenuAction::OpenItemPrimary(key_c.clone()),
                                        cx,
                                    );
                                }
                            }
                        });
                    })
                    .child(
                        div()
                            .font_family(theme.font_title.clone())
                            .text_size(px(15.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title_str),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(meta),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .text_size(px(12.5 * theme.scale))
                            .line_height(px(18. * theme.scale))
                            .text_color(theme.foreground)
                            .child(StyledText::new(plain).with_highlights(highlights)),
                    ),
            );
        }
    }

    let footer = div()
        .flex()
        .flex_none()
        .h(px(28.))
        .w_full()
        .items_center()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.card)
        .px(px(12.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(format!(
                    "{} {}",
                    format_number(total),
                    if total == 1 { "hit" } else { "hits" }
                )),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(scroll)
        .child(footer)
        .into_any_element()
}

/// Parse an FTS5 snippet containing `<mark>…</mark>` tags into plain UTF-8 text and
/// byte-offset highlight ranges, decoding HTML entities and collapsing line breaks.
fn parse_snippet(html: &str) -> (String, Vec<Range<usize>>) {
    let mut text = String::with_capacity(html.len());
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut open_start: Option<usize> = None;

    let mut rest = html;
    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                push_decoded(&mut text, &rest[..lt]);
            }
            let after_lt = &rest[lt..];
            if let Some(gt) = after_lt.find('>') {
                let tag = &after_lt[..=gt];
                let lower = tag.to_ascii_lowercase();
                if lower.starts_with("<mark") {
                    open_start = Some(text.len());
                } else if lower.starts_with("</mark") {
                    if let Some(start) = open_start.take() {
                        if text.len() > start {
                            ranges.push(start..text.len());
                        }
                    }
                }
                rest = &after_lt[gt + 1..];
            } else {
                push_decoded(&mut text, after_lt);
                break;
            }
        } else {
            push_decoded(&mut text, rest);
            break;
        }
    }

    (text, ranges)
}

fn push_decoded(out: &mut String, raw: &str) {
    let decoded = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#039;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");

    let mut prev_ws = false;
    for ch in decoded.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = ch == ' ';
        }
    }
}
