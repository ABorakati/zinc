//! The results of a full-text or semantic search: the list of them, the card of each one, and how one opens.

use std::ops::Range;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, HighlightStyle, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledText, Window, div, px,
};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::{AppState, CardDensity, MatchedIn};
use zn_ui_theme::skeleton::list_rows;
use zn_ui_theme::bidi::{auto_bidi, is_rtl, safe_truncate_chars};
use zn_ui_theme::{ThemeTokens, WhenExt, format_number, icon, mix_hsla, tf, tp, tr, with_alpha};

use crate::ItemsPaneView;
use crate::cards::scrolling_list;
use crate::scrollbar::render_results_scrollbar;

/// What the card of a result shows. Both searches fill it in.
struct Hit<'a> {
    key: &'a str,
    title: &'a str,
    creators: &'a str,
    year: Option<i64>,
    snippet: &'a str,
    attachment: Option<&'a str>,
    /// The page of the match; the first one is 1.
    page: Option<u32>,
    /// Icon, name and whether it stands out.
    badges: Vec<(&'static str, SharedString, bool)>,
    /// From 0 to 1, for a semantic search.
    relevance: Option<f32>,
}

fn hit(st: &AppState, index: usize) -> Option<Hit<'_>> {
    if st.is_semantic_results_mode() {
        let hit = st.hybrid_search_hits.get(index)?;
        let badge = match (hit.lexical_rank.is_some(), hit.semantic_score.is_some()) {
            (true, true) => ("sparkles", tr(MsgId::ListSemanticKeywordHybrid), true),
            (false, true) => ("sparkles", tr(MsgId::ListCompactSemantic), true),
            _ => ("search", tr(MsgId::ListSemanticKeyword), false),
        };
        return Some(Hit {
            key: &hit.key,
            title: &hit.title,
            creators: &hit.creators_summary,
            year: hit.year,
            snippet: &hit.snippet,
            attachment: hit.matched_attachment_key.as_deref(),
            page: hit.matched_page,
            badges: vec![badge],
            relevance: Some(if hit.relevance.is_finite() { hit.relevance.clamp(0.0, 1.0) } else { 0.0 }),
        });
    }
    let hit = st.fulltext_hits.get(index)?;
    let badge = |found: &MatchedIn| match found {
        MatchedIn::Fulltext => ("file-text", tr(MsgId::ListFulltextPdfSource), false),
        MatchedIn::Notes => ("sticky-note", tr(MsgId::ColNotes), false),
        MatchedIn::Metadata => ("tag", tr(MsgId::ListFulltextMetadataSource), false),
    };
    Some(Hit {
        key: &hit.key,
        title: &hit.title,
        creators: &hit.creators_summary,
        year: hit.year,
        snippet: &hit.snippet,
        attachment: hit.matched_attachment_key.as_deref(),
        page: hit.matched_page.or_else(|| page_in(&parse_snippet(&hit.snippet).0)),
        badges: hit.matched_in.iter().map(badge).collect(),
        relevance: None,
    })
}

/// Opens a result at the page of the match: in the place of the New Tab page `new_tab`, or beside the other tabs.
pub(crate) fn open_hit(st: &mut AppState, key: &str, new_tab: Option<&str>, cx: &mut Context<AppState>) {
    let index = if st.is_semantic_results_mode() {
        st.hybrid_search_hits.iter().position(|hit| hit.key == key)
    } else {
        st.fulltext_hits.iter().position(|hit| hit.key == key)
    };
    let Some(hit) = index.and_then(|index| hit(st, index)) else {
        return;
    };
    let title = title_of(&hit);
    let page = hit.page.map_or(0, |page| page.saturating_sub(1) as usize);
    let file = hit.attachment.filter(|file| !file.is_empty()).map(str::to_owned);
    let query = Some(st.filter_query.trim().to_owned()).filter(|query| !query.is_empty());
    st.pending_reader_jump = Some((key.to_owned(), page, query));
    if let Some(file) = file.or_else(|| crate::open::file_of(st, key)) {
        crate::open::open_file(st, &file, &title, key, new_tab, cx);
    } else if let Some(tab) = new_tab {
        crate::open::open_item_in_place(st, key, tab, cx);
    }
}

fn title_of(hit: &Hit<'_>) -> String {
    if hit.title.trim().is_empty() { tr(MsgId::ListUntitled).to_string() } else { hit.title.to_owned() }
}

pub(crate) fn render_results(
    this: &mut ItemsPaneView,
    stretch: f32,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> AnyElement {
    let st = this.state.read(cx);
    let semantic = st.is_semantic_results_mode();
    let (count, total) = if semantic {
        (st.hybrid_search_hits.len(), st.hybrid_search_hits.len() as i64)
    } else {
        (st.fulltext_hits.len(), st.fulltext_total)
    };

    let (pending, slow) = (st.search_pending, st.search_is_slow());
    let list = if count == 0 && this.new_tab.is_some() {
        if !pending {
            return crate::new_tab::render_empty(this, theme, cx);
        }
        let compact = st.card_density == CardDensity::Compact;
        div().flex_1().min_h_0().overflow_hidden().child(list_rows(8, compact, theme)).into_any_element()
    } else if count == 0 {
        let (empty_icon, message) = nothing_found(st, semantic);
        div()
            .flex_1()
            .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .w_full()
                .gap(px(8.))
                .p(px(28.))
                .children(empty_icon.map(|name| icon(name, 18., theme.muted_foreground)))
                .child(div().text_size(px(13. * theme.scale)).text_color(theme.muted_foreground).child(message)),
            )
            .into_any_element()
    } else {
        let (state, new_tab, card_theme) = (this.state.clone(), this.new_tab_id().cloned(), theme.clone());
        let card = move |index: usize, _: &mut Window, cx: &mut App| {
            result_card(&state, index, new_tab.as_ref(), &card_theme, cx)
        };
        let scrollbar = render_results_scrollbar(this, theme, cx);
        scrolling_list(this, gpui::list(this.results_list.clone(), card), scrollbar, stretch, slow, theme, cx)
    };

    let formatted = format_number(total);
    let message = if semantic { MsgId::ListSemanticResultCount } else { MsgId::ListFulltextHitCount };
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
                .flex()
                .items_center()
                .gap(px(5.))
                .when(semantic, |d| d.child(icon("sparkles", 11.5, theme.primary)))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(tp(message, total, &[("formatted", Arg::Ltr(&formatted))])),
                ),
        )
        .when(this.new_tab.is_none(), |d| {
            d.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(tr(MsgId::ListDoubleClickOpenPdf)),
            )
        });

    div().flex().flex_col().flex_1().min_h_0().w_full().child(list).child(footer).into_any_element()
}

fn nothing_found(st: &AppState, semantic: bool) -> (Option<&'static str>, SharedString) {
    if !semantic {
        return (None, tr(MsgId::ListFulltextNoMatches));
    }
    let (icon, message) = if st.semantic.indexing {
        let (done, total) = (st.semantic.indexed_items as i64, st.semantic.total_items as i64);
        ("rotate-cw", tf(MsgId::ListSemanticBuildingIndex, &[("done", Arg::Int(done)), ("total", Arg::Int(total))]))
    } else if !st.semantic.enabled {
        ("alert-circle", tr(MsgId::ListSemanticDisabled))
    } else {
        ("search", tr(MsgId::ListSemanticNoMatches))
    };
    (Some(icon), message)
}

/// The card of one result. On the New Tab page `new_tab` a click opens it there; in the library it selects it.
fn result_card(
    state: &Entity<AppState>,
    index: usize,
    new_tab: Option<&SharedString>,
    theme: &ThemeTokens,
    cx: &App,
) -> AnyElement {
    let st = state.read(cx);
    let Some(hit) = hit(st, index) else {
        return div().into_any_element();
    };

    let (raw, marked) = parse_snippet(hit.snippet);
    let (plain, mut ranges) = truncate_snippet_preserving_ranges(&raw, marked, 420);
    ranges.extend(find_query_highlight_ranges(&plain, st.filter_query.trim()));
    let ranges = merge_ranges(ranges);
    let matches = ranges.len() as i64;

    let score = match hit.relevance {
        Some(relevance) => Some(relevance_meter(relevance, theme)),
        None => (matches > 0).then(|| {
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
                        .child(tp(MsgId::ListMatchCount, matches, &[("count", Arg::Int(matches))])),
                )
        }),
    };

    let (state_open, key_open, tab_open) = (state.clone(), hit.key.to_owned(), new_tab.cloned());
    let open_hover = mix_hsla(theme.orange, 0.18, theme.card);
    let open = div()
        .id(("result-open", index))
        .flex()
        .flex_none()
        .h(px(24.))
        .items_center()
        .gap(px(5.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(mix_hsla(theme.orange, 0.32, theme.card))
        .bg(mix_hsla(theme.orange, 0.11, theme.card))
        .px(px(9.))
        .cursor_pointer()
        .hover(move |s| s.bg(open_hover))
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            state_open.update(cx, |st, cx| {
                if tab_open.is_none() {
                    st.select_item(key_open.clone(), index, false, false, cx);
                }
                open_hit(st, &key_open, tab_open.as_deref(), cx);
            });
        })
        .child(icon("file-text", 13., theme.open_pill_fg))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.open_pill_fg)
                .whitespace_nowrap()
                .child(tr(if new_tab.is_some() { MsgId::ItemMenuOpen } else { MsgId::ItemMenuOpenPdf })),
        );

    let title = title_of(&hit);
    let header = div()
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
                .when(is_rtl(&title), |d| d.text_right())
                .child(auto_bidi(&title)),
        )
        .child(div().flex().flex_none().items_center().gap(px(6.)).children(score).child(open));

    let mut byline = hit.creators.to_owned();
    if let Some(year) = hit.year {
        if !byline.is_empty() {
            byline.push(' ');
        }
        byline.push_str(&format!("({year})"));
    }
    let badge = |(name, label, accent): (&'static str, SharedString, bool)| {
        let (border, bg, fg) = if accent {
            (with_alpha(theme.primary, 0.24), theme.primary_soft, theme.primary_deep)
        } else {
            (theme.border, theme.muted, theme.muted_foreground)
        };
        small_pill(Some(name), label, fg, theme).border_1().border_color(border).bg(bg)
    };
    let details = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .mt(px(2.))
        .when(!byline.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .when(is_rtl(&byline), |d| d.text_right())
                    .child(auto_bidi(&byline)),
            )
        })
        .children(hit.badges.into_iter().map(badge))
        .children(hit.page.map(|page| {
            let label = tf(MsgId::ReaderPageAbbr, &[("page", Arg::Int(page.into()))]);
            small_pill(None, label, theme.primary_deep, theme).bg(with_alpha(theme.primary, 0.10))
        }));

    let snippet = (!plain.trim().is_empty()).then(|| {
        let (plain, ranges, rtl) = isolate_styled_snippet(plain, ranges);
        let found = HighlightStyle {
            background_color: Some(mix_hsla(theme.amber, 0.34, theme.card)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        div()
            .mt(px(3.))
            .rounded(px(theme.radius_md))
            .bg(with_alpha(theme.muted, 0.35))
            .px(px(10.))
            .py(px(7.))
            .text_size(px(12.5 * theme.scale))
            .line_height(px(18.5 * theme.scale))
            .text_color(theme.foreground)
            .when(rtl, |d| d.text_right())
            .child(StyledText::new(plain).with_highlights(ranges.into_iter().map(|range| (range, found))))
    });

    let selected = st.is_selected(hit.key);
    let hover_bg = theme.glass.row_hover;
    let (state, key, new_tab) = (state.clone(), hit.key.to_owned(), new_tab.cloned());
    let card = div()
        .id(("result", index))
        .debug_selector(|| format!("result-{index}"))
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .gap(px(4.))
        .rounded(px(theme.radius_lg))
        .px(px(14.))
        .py(px(10.))
        .cursor_pointer()
        .bg(if selected { theme.glass.row_selected } else { theme.card_surface_bg() })
        .border_1()
        .border_color(theme.card_surface_border(selected))
        .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
        .on_click(move |ev: &ClickEvent, _: &mut Window, cx: &mut App| {
            let ctrl = ev.modifiers().control || ev.modifiers().platform;
            state.update(cx, |st, cx| {
                let opens = if new_tab.is_some() { !ctrl } else { ev.click_count() >= 2 && !ctrl };
                if new_tab.is_none() || ctrl {
                    st.select_item(key.clone(), index, false, ctrl, cx);
                }
                if opens {
                    open_hit(st, &key, new_tab.as_deref(), cx);
                }
            });
        })
        .child(header)
        .child(details)
        .children(snippet);

    div().w_full().px(px(10.)).py(px(2.)).child(card).into_any_element()
}

fn relevance_meter(relevance: f32, theme: &ThemeTokens) -> gpui::Div {
    const WIDTH: f32 = 54.;
    div()
        .flex()
        .flex_none()
        .h(px(22.))
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .bg(with_alpha(theme.muted, 0.7))
        .px(px(8.))
        .child(
            div()
                .w(px(WIDTH))
                .h(px(5.))
                .rounded_full()
                .bg(with_alpha(theme.foreground, 0.12))
                .overflow_hidden()
                .child(div().h_full().w(px(WIDTH * relevance)).rounded_full().bg(theme.primary)),
        )
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(format!("{}%", (relevance * 100.0).round() as u32)),
        )
}

fn small_pill(
    name: Option<&'static str>,
    label: SharedString,
    color: gpui::Hsla,
    theme: &ThemeTokens,
) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .h(px(18.))
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .px(px(7.))
        .children(name.map(|name| icon(name, 11., color)))
        .child(
            div()
                .text_size(px(10.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .whitespace_nowrap()
                .child(label),
        )
}

/// The page that a snippet names, as in "page 4" or "p. 4".
fn page_in(snippet: &str) -> Option<u32> {
    let lower = snippet.to_ascii_lowercase();
    ["page ", "p. ", "pp. "].into_iter().find_map(|prefix| {
        let after = &lower[lower.find(prefix)? + prefix.len()..];
        let digits = after.find(|c: char| !c.is_ascii_digit()).map_or(after, |end| &after[..end]);
        digits.parse().ok()
    })
}

/// Truncate `plain` to at most `max_chars` Unicode scalar values via `safe_truncate_chars`
/// while preserving and clamping any highlight byte ranges to valid UTF-8 boundaries.
fn truncate_snippet_preserving_ranges(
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
fn isolate_styled_snippet(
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
fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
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
fn find_query_highlight_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn highlighted<'a>(text: &'a str, query: &str) -> Vec<&'a str> {
        find_query_highlight_ranges(text, query).into_iter().map(|range| &text[range]).collect()
    }

    #[test]
    fn finds_every_word_in_any_case() {
        let snippet = "Neural networks and NEURAL attention outperform classic models.";
        assert_eq!(highlighted(snippet, "neural ATTENTION"), ["Neural", "NEURAL", "attention"]);
        let snippet = "Café naïve — İSTANBUL & 日本語 research on café culture.";
        assert_eq!(highlighted(snippet, "café 日本語"), ["Café", "日本語", "café"]);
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
        assert_eq!(page_in(&plain), Some(4));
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
