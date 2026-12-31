use std::ops::Range;

use gpui::{
    App, ClickEvent, Context, Entity, FontWeight, HighlightStyle, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, StyledText, Window, div, px,
};
use zn_ui_state::{AppState, MenuAction};
use zn_ui_theme::bidi::{auto_bidi, is_rtl, safe_truncate_chars};
use zn_ui_theme::{ThemeTokens, WhenExt, format_number, icon, mix_hsla, with_alpha};

use crate::ItemsPaneView;

pub fn render_fulltext_view(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let st = state.read(cx);
    let hits = &st.fulltext_hits;
    let total = st.fulltext_total;
    let query = st.filter_query.trim().to_owned();
    let has_query = !query.is_empty();

    // Warm Quiet Paper highlight tint blending yellow/amber with the card surface
    let match_bg = mix_hsla(theme.amber, 0.34, theme.card);
    let hover_bg = theme.glass.row_hover;
    let selected_bg = theme.glass.row_selected;
    let open_pdf_bg = mix_hsla(theme.orange, 0.11, theme.card);
    let open_pdf_border = mix_hsla(theme.orange, 0.32, theme.card);
    let open_pdf_fg = theme.open_pill_fg;
    let open_pdf_hover = mix_hsla(theme.orange, 0.18, theme.card);

    let mut scroll = div()
        .id("items-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .pb(px(8.));

    if hits.is_empty() {
        scroll = scroll.child(
            div()
                .flex()
                .w_full()
                .justify_center()
                .p(px(28.))
                .child(
                    div()
                        .text_size(px(13. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(if has_query {
                            zn_ui_theme::tr(zn_i18n::MsgId::ListFulltextNoMatches)
                        } else {
                            zn_ui_theme::tr(zn_i18n::MsgId::ListFulltextPrompt)
                        }),
                ),
        );
    } else {
        for (idx, hit) in hits.iter().enumerate() {
            let selected = st.is_selected(&hit.key);
            let title_str = if hit.title.trim().is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::ListUntitled).to_string()
            } else {
                hit.title.clone()
            };

            let matched_sources: Vec<(&'static str, gpui::SharedString)> = hit
                .matched_in
                .iter()
                .map(|m| {
                    let s = format!("{m:?}").to_ascii_lowercase();
                    if s.contains("fulltext") || s.contains("full_text") || s.contains("pdf") {
                        ("file-text", zn_ui_theme::tr(zn_i18n::MsgId::ListFulltextPdfSource))
                    } else if s.contains("note") {
                        ("sticky-note", zn_ui_theme::tr(zn_i18n::MsgId::ColNotes))
                    } else if s.contains("title") {
                        ("book-open", zn_ui_theme::tr(zn_i18n::MsgId::ColTitle))
                    } else {
                        ("tag", zn_ui_theme::tr(zn_i18n::MsgId::ListFulltextMetadataSource))
                    }
                })
                .collect();

            let (raw_plain, raw_mark_ranges) = parse_snippet(&hit.snippet);
            let page_hint = hit
                .matched_page
                .map(|p| {
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderPageAbbr,
                        &[("page", zn_i18n::Arg::Int(p as i64))],
                    )
                    .to_string()
                })
                .or_else(|| extract_page_hint(&raw_plain));
            let page_idx = hit
                .matched_page
                .map(|p| p.saturating_sub(1) as usize)
                .unwrap_or_else(|| extract_page_index(&raw_plain));
            let (truncated_plain, mark_ranges) =
                truncate_snippet_preserving_ranges(&raw_plain, raw_mark_ranges, 420);
            let query_ranges = find_query_highlight_ranges(&truncated_plain, &query);
            let mut combined_ranges = mark_ranges;
            combined_ranges.extend(query_ranges);
            let merged_ranges = merge_ranges(combined_ranges);
            let match_count = merged_ranges.len();
            let (plain, shifted_ranges, snippet_rtl) =
                isolate_styled_snippet(truncated_plain, merged_ranges);

            let highlights: Vec<(Range<usize>, HighlightStyle)> = shifted_ranges
                .into_iter()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            background_color: Some(match_bg),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    )
                })
                .collect();

            let mut meta = hit.creators_summary.clone();
            if let Some(y) = hit.year {
                if !meta.is_empty() {
                    meta.push(' ');
                }
                meta.push_str(&format!("({y})"));
            }

            let state_click = state.clone();
            let key_click = hit.key.clone();
            let att_key_click = hit.matched_attachment_key.clone();
            let hit_title_click = title_str.clone();
            let query_click = query.clone();

            let state_pdf = state.clone();
            let key_pdf = hit.key.clone();
            let att_key_pdf = hit.matched_attachment_key.clone();
            let hit_title_pdf = title_str.clone();
            let query_pdf = query.clone();

            let title_rtl = is_rtl(&title_str);
            let title_display = auto_bidi(&title_str);

            // Header row: title + match count pill + Open PDF button
            let mut header_row = div()
                .flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.font_title.clone())
                        .text_size(px(15.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .truncate()
                        .when(title_rtl, |d| d.text_right())
                        .child(title_display),
                );

            let mut right_actions = div().flex().flex_none().items_center().gap(px(6.));

            if match_count > 0 {
                right_actions = right_actions.child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(22.))
                        .items_center()
                        .rounded_full()
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(with_alpha(theme.primary, 0.24))
                        .px(px(8.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tp(
                                    zn_i18n::MsgId::ListMatchCount,
                                    match_count as i64,
                                    &[("count", zn_i18n::Arg::Int(match_count as i64))],
                                )),
                        ),
                );
            }

            right_actions = right_actions.child(
                div()
                    .id(("ft-open-pdf", idx))
                    .flex()
                    .flex_none()
                    .h(px(24.))
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(open_pdf_border)
                    .bg(open_pdf_bg)
                    .px(px(9.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(open_pdf_hover))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_pdf.update(cx, |st, cx| {
                            st.select_item(key_pdf.clone(), idx, false, false, cx);
                            open_hit_pdf(
                                st,
                                &key_pdf,
                                att_key_pdf.as_deref(),
                                &hit_title_pdf,
                                page_idx,
                                &query_pdf,
                                cx,
                            );
                        });
                    })
                    .child(icon("file-text", 13., open_pdf_fg))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(open_pdf_fg)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuOpenPdf)),
                    ),
            );

            header_row = header_row.child(right_actions);

            // Meta + source/page indicator row
            let mut meta_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .mt(px(2.));

            if !meta.is_empty() {
                let meta_rtl = is_rtl(&meta);
                let meta_display = auto_bidi(&meta);
                meta_row = meta_row.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .when(meta_rtl, |d| d.text_right())
                        .child(meta_display),
                );
            }

            for (ic_name, source_lbl) in matched_sources {
                meta_row = meta_row.child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(18.))
                        .items_center()
                        .gap(px(4.))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted)
                        .px(px(7.))
                        .child(icon(ic_name, 11., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(source_lbl),
                        ),
                );
            }

            if let Some(page_lbl) = page_hint {
                meta_row = meta_row.child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(18.))
                        .items_center()
                        .gap(px(3.))
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.10))
                        .px(px(7.))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(page_lbl),
                        ),
                );
            }

            let card = div()
                .id(("ft-hit", idx))
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .gap(px(4.))
                .rounded(px(theme.radius_lg))
                .px(px(14.))
                .py(px(10.))
                .cursor_pointer()
                .bg(if selected {
                    selected_bg
                } else {
                    theme.card_surface_bg()
                })
                .border_1()
                .border_color(theme.card_surface_border(selected))
                .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let mods = ev.modifiers();
                    let ctrl = mods.control || mods.platform;
                    state_click.update(cx, |st, cx| {
                        st.select_item(key_click.clone(), idx, false, ctrl, cx);
                        if ev.click_count() >= 2 && !ctrl {
                            open_hit_pdf(
                                st,
                                &key_click,
                                att_key_click.as_deref(),
                                &hit_title_click,
                                page_idx,
                                &query_click,
                                cx,
                            );
                        }
                    });
                })
                .child(header_row)
                .child(meta_row)
                .child(
                    div()
                        .mt(px(3.))
                        .rounded(px(theme.radius_md))
                        .bg(with_alpha(theme.muted, 0.35))
                        .px(px(10.))
                        .py(px(7.))
                        .text_size(px(12.5 * theme.scale))
                        .line_height(px(18.5 * theme.scale))
                        .text_color(theme.foreground)
                        .when(snippet_rtl, |d| d.text_right())
                        .child(StyledText::new(plain).with_highlights(highlights)),
                );

            scroll = scroll.child(div().w_full().px(px(10.)).py(px(2.)).child(card));
        }
    }

    let footer = div()
        .flex()
        .flex_none()
        .h(px(30.))
        .w_full()
        .items_center()
        .justify_between()
        .border_t_1()
        .border_color(theme.border)
        .bg(with_alpha(theme.muted, 0.50))
        .px(px(14.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child({
                    let formatted = format_number(total);
                    zn_ui_theme::tp(
                        zn_i18n::MsgId::ListFulltextHitCount,
                        total as i64,
                        &[("formatted", zn_i18n::Arg::Ltr(&formatted))],
                    )
                }),
        )
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ListDoubleClickOpenPdf)),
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

fn open_hit_pdf(
    st: &mut AppState,
    item_key: &str,
    matched_att_key: Option<&str>,
    hit_title: &str,
    page_idx: usize,
    query: &str,
    cx: &mut gpui::Context<AppState>,
) {
    let q_opt = (!query.trim().is_empty()).then(|| query.trim().to_owned());
    st.pending_reader_jump = Some((item_key.to_owned(), page_idx, q_opt));

    if let Some(att_key) = matched_att_key.filter(|k| !k.is_empty()) {
        st.open_attachment_tab(att_key, hit_title, item_key, cx);
        return;
    }

    if let Some(att_key) = st.main_file_of(item_key) {
        st.open_attachment_tab(&att_key, hit_title, item_key, cx);
        return;
    }

    if let Some(att_key) = st.selected_detail.as_ref().and_then(|d| {
        d.children
            .iter()
            .find(|c| c.item_type == "attachment")
            .map(|c| c.key.clone())
    }) {
        st.open_attachment_tab(&att_key, hit_title, item_key, cx);
        return;
    }

    st.run_menu_action(MenuAction::OpenItemPrimary(item_key.to_owned()), cx);
}

fn extract_page_index(snippet: &str) -> usize {
    let lower = snippet.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "pp. "] {
        if let Some(pos) = lower.find(prefix) {
            let after = &snippet[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(num) = digits.parse::<usize>() {
                return num.saturating_sub(1);
            }
        }
    }
    0
}

fn extract_page_hint(snippet: &str) -> Option<String> {
    let lower = snippet.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "pp. "] {
        if let Some(pos) = lower.find(prefix) {
            let after = &snippet[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderPageAbbr,
                        &[("page", zn_i18n::Arg::Ltr(&digits))],
                    )
                    .to_string(),
                );
            }
        }
    }
    None
}

/// Truncate `plain` to at most `max_chars` Unicode scalar values via `safe_truncate_chars`
/// while preserving and clamping any highlight byte ranges to valid UTF-8 boundaries.
pub(crate) fn truncate_snippet_preserving_ranges(
    plain: &str,
    ranges: Vec<Range<usize>>,
    max_chars: usize,
) -> (String, Vec<Range<usize>>) {
    if plain.chars().count() <= max_chars {
        return (plain.to_owned(), ranges);
    }
    let truncated = safe_truncate_chars(plain, max_chars);
    let prefix_len = truncated.len().saturating_sub('…'.len_utf8());
    let preserved = ranges
        .into_iter()
        .filter_map(|r| {
            if r.start < prefix_len {
                let end = r.end.min(prefix_len);
                if r.start < end && truncated.is_char_boundary(r.start) && truncated.is_char_boundary(end) {
                    return Some(r.start..end);
                }
            }
            None
        })
        .collect();
    (truncated, preserved)
}

/// Apply `auto_bidi` to a snippet and shift byte-offset highlight ranges by the isolate prefix
/// length when the snippet is RTL so `StyledText::with_highlights` stays UTF-8 safe.
pub(crate) fn isolate_styled_snippet(
    plain: String,
    ranges: Vec<Range<usize>>,
) -> (String, Vec<Range<usize>>, bool) {
    if is_rtl(&plain) {
        let isolated = auto_bidi(&plain);
        let prefix_bytes = '\u{2067}'.len_utf8();
        let shifted = ranges
            .into_iter()
            .map(|r| (r.start + prefix_bytes)..(r.end + prefix_bytes))
            .collect();
        (isolated, shifted, true)
    } else {
        (plain, ranges, false)
    }
}

/// Merge overlapping or adjacent byte ranges into sorted, disjoint non-empty ranges.
pub(crate) fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| r.start < r.end);
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut() {
            if r.start <= last.end {
                last.end = last.end.max(r.end);
                continue;
            }
        }
        merged.push(r);
    }
    merged
}

/// Find all UTF-8 safe, case-insensitive byte-offset highlight ranges in `text` for every
/// whitespace-separated term in `query`.
pub(crate) fn find_query_highlight_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let mut terms: Vec<Vec<char>> = Vec::new();
    for raw_tok in query.split_whitespace() {
        let cleaned = raw_tok.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '*'));
        if cleaned.is_empty() {
            continue;
        }
        let lower: Vec<char> = cleaned.chars().flat_map(|c| c.to_lowercase()).collect();
        if !lower.is_empty() && !terms.contains(&lower) {
            terms.push(lower);
        }
    }
    if terms.is_empty() || text.is_empty() {
        return Vec::new();
    }

    // Precompute (byte_start, byte_end, lowercased_chars) per original char so all byte
    // offsets stay strictly on valid UTF-8 boundaries even when case folding changes lengths.
    let chars: Vec<(usize, usize, Vec<char>)> = text
        .char_indices()
        .map(|(byte_start, ch)| {
            let byte_end = byte_start + ch.len_utf8();
            let folded: Vec<char> = ch.to_lowercase().collect();
            (byte_start, byte_end, folded)
        })
        .collect();

    let mut ranges = Vec::new();
    for start_idx in 0..chars.len() {
        for term in &terms {
            let mut ti = 0usize;
            let mut ci = start_idx;
            let mut matched = true;
            while ti < term.len() {
                let Some((_, _, folded)) = chars.get(ci) else {
                    matched = false;
                    break;
                };
                if folded.is_empty() || ti + folded.len() > term.len() {
                    matched = false;
                    break;
                }
                if &term[ti..ti + folded.len()] != folded.as_slice() {
                    matched = false;
                    break;
                }
                ti += folded.len();
                ci += 1;
            }
            if matched && ci > start_idx {
                let byte_start = chars[start_idx].0;
                let byte_end = chars[ci - 1].1;
                ranges.push(byte_start..byte_end);
            }
        }
    }

    merge_ranges(ranges)
}

/// Split `text` into `(segment, is_highlighted)` slices on case-insensitive query words.
/// Always UTF-8 safe and lossless (`segments.map(|(s, _)| s).concat() == text`).
#[allow(dead_code)]
pub(crate) fn split_highlight_segments<'a>(text: &'a str, query: &str) -> Vec<(&'a str, bool)> {
    let ranges = find_query_highlight_ranges(text, query);
    if ranges.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![(text, false)]
        };
    }

    let mut out = Vec::with_capacity(ranges.len() * 2 + 1);
    let mut cursor = 0usize;
    for r in ranges {
        if r.start > cursor {
            out.push((&text[cursor..r.start], false));
        }
        out.push((&text[r.start..r.end], true));
        cursor = r.end;
    }
    if cursor < text.len() {
        out.push((&text[cursor..], false));
    }
    out
}

/// Parse an FTS5 snippet containing `<mark>…</mark>` tags into plain UTF-8 text and
/// byte-offset highlight ranges, decoding HTML entities and collapsing line breaks.
pub(crate) fn parse_snippet(html: &str) -> (String, Vec<Range<usize>>) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_case_insensitive_multi_word_segments() {
        let snippet = "Neural networks and NEURAL attention outperform classic models.";
        let segs = split_highlight_segments(snippet, "neural ATTENTION");
        assert_eq!(
            segs,
            vec![
                ("Neural", true),
                (" networks and ", false),
                ("NEURAL", true),
                (" ", false),
                ("attention", true),
                (" outperform classic models.", false),
            ]
        );
        let reconstructed: String = segs.iter().map(|(s, _)| *s).collect();
        assert_eq!(reconstructed, snippet);
    }

    #[test]
    fn handles_utf8_multibyte_and_case_folding_safely() {
        let snippet = "Café naïve — İSTANBUL & 日本語 research on café culture.";
        let segs = split_highlight_segments(snippet, "café 日本語 istanbul");
        let reconstructed: String = segs.iter().map(|(s, _)| *s).collect();
        assert_eq!(reconstructed, snippet);

        let highlighted: Vec<&str> = segs.iter().filter(|(_, hi)| *hi).map(|(s, _)| *s).collect();
        assert!(highlighted.contains(&"Café"));
        assert!(highlighted.contains(&"café"));
        assert!(highlighted.contains(&"日本語"));
    }

    #[test]
    fn merges_mark_tags_and_query_highlights_without_overlap() {
        let (plain, mut ranges) = parse_snippet("Study of <mark>Transformer</mark> models on page 4");
        assert_eq!(plain, "Study of Transformer models on page 4");
        ranges.extend(find_query_highlight_ranges(&plain, "transformer models"));
        let merged = merge_ranges(ranges);
        assert_eq!(merged.len(), 2);
        assert_eq!(&plain[merged[0].clone()], "Transformer");
        assert_eq!(&plain[merged[1].clone()], "models");
        assert_eq!(extract_page_hint(&plain).as_deref(), Some("p. 4"));
    }

    #[test]
    fn rtl_snippet_isolates_and_shifts_highlight_ranges_safely() {
        let (raw, mark_ranges) = parse_snippet("دراسة عن <mark>الذكاء</mark> الاصطناعي في الطب الحديث");
        let (trunc, preserved) = truncate_snippet_preserving_ranges(&raw, mark_ranges, 32);
        assert!(trunc.ends_with('…'));
        let (isolated, shifted, rtl) = isolate_styled_snippet(trunc, preserved);
        assert!(rtl);
        assert!(isolated.starts_with('\u{2067}') && isolated.ends_with('\u{2069}'));
        assert_eq!(shifted.len(), 1);
        assert_eq!(&isolated[shifted[0].clone()], "الذكاء");
    }
}
