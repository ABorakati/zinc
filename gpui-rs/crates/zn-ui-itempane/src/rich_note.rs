//! Unified read-only note renderer built strictly on `zn_richtext::model::Document`.
//!
//! Used by both `NoteTabView` (Read mode, editorial typography) and `ItemPaneView` (compact
//! preview when "Edit notes natively" is off or a note fell back to source). There is no
//! second HTML parser or serializer: HTML is always parsed via `zn_richtext::html::parse_note`.

use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, Div, Entity, FontStyle, FontWeight, HighlightStyle, Hsla, ObjectFit, SharedString,
    StrikethroughStyle, StyledText, UnderlineStyle, div, img, prelude::*, px,
};
use serde_json::Value;
use zn_richtext::html::{NoteMeta, citation_label, parse_note};
use zn_richtext::model::{Block, BlockKind, Document, InlineKind, Marks, RichText, Script, Table};
use zn_ui_state::AppState;
use zn_ui_theme::bidi::{BlockAlign, Dir, bidi_isolate, block_align, block_dir};
use zn_ui_theme::{ThemeTokens, icon, with_alpha};

pub use crate::note_session::{is_rich_zotero_html, note_editable_source, note_html_from_source};
use crate::note_session::{
    open_annotation_backlink, open_cited_item, open_note_link, parse_annotation_attrs,
};
use crate::util::parse_css_color;

/// Typography and spacing profile for read-only note rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteRenderStyle {
    /// Item-pane compact view and split live preview.
    Compact,
    /// Full-screen note tab editorial reader.
    Editorial,
}

impl NoteRenderStyle {
    fn block_gap(self) -> f32 {
        match self {
            Self::Compact => 8.0,
            Self::Editorial => 14.0,
        }
    }

    fn body_size(self) -> (f32, f32) {
        match self {
            Self::Compact => (13.0, 19.5),
            Self::Editorial => (15.5, 26.0),
        }
    }

    fn heading_size(self, level: u8) -> (f32, f32, f32) {
        match (self, level) {
            (Self::Compact, 1) => (18.0, 24.0, 2.0),
            (Self::Compact, 2) => (15.5, 21.0, 2.0),
            (Self::Compact, _) => (14.0, 19.0, 2.0),
            (Self::Editorial, 1) => (26.0, 34.0, 8.0),
            (Self::Editorial, 2) => (21.0, 29.0, 10.0),
            (Self::Editorial, _) => (17.5, 25.0, 6.0),
        }
    }

    fn radius(self, theme: &ThemeTokens) -> f32 {
        match self {
            Self::Compact => theme.radius_md,
            Self::Editorial => theme.radius_lg,
        }
    }

    fn empty_label(self) -> SharedString {
        match self {
            Self::Compact => zn_ui_theme::tr(zn_i18n::MsgId::NoteEmptyCompact),
            Self::Editorial => zn_ui_theme::tr(zn_i18n::MsgId::NoteEmptySentence),
        }
    }
}

struct RenderCtx<'a> {
    meta: &'a NoteMeta,
    parent_item_key: &'a str,
    state: &'a Entity<AppState>,
    style: NoteRenderStyle,
    switch_to_library_tab: bool,
    id_prefix: &'static str,
    theme: &'a ThemeTokens,
}

fn resolve_css_color(raw: &str) -> Option<Hsla> {
    zn_ui_richtext::parse_css_color(raw).or_else(|| parse_css_color(raw))
}

fn is_doc_empty(doc: &Document) -> bool {
    doc.blocks.is_empty()
        || (doc.blocks.len() == 1
            && doc.blocks[0].kind == BlockKind::Text
            && doc.blocks[0].text.is_empty()
            && doc.blocks[0].children.is_empty())
}

fn block_dir_attr(block: &Block) -> Option<&str> {
    let attrs = block.attrs.as_ref()?;
    attrs
        .get("dir")
        .and_then(Value::as_str)
        .or_else(|| attrs.get("list").and_then(|l| l.get("dir")).and_then(Value::as_str))
}

fn block_align_attr(block: &Block) -> Option<&str> {
    block.attrs.as_ref()?.get("align").and_then(Value::as_str)
}

/// Parse `html` via `zn_richtext::html::parse_note` and render it read-only. If parsing fails,
/// falls back to the note's plain text so the view is never blank.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_note_html(
    html: &str,
    parent_item_key: &str,
    state: &Entity<AppState>,
    style: NoteRenderStyle,
    switch_to_library_tab: bool,
    id_prefix: &'static str,
    theme: &ThemeTokens,
) -> Div {
    match parse_note(html) {
        Ok((doc, meta)) => render_note_document(
            &doc,
            &meta,
            parent_item_key,
            state,
            style,
            switch_to_library_tab,
            id_prefix,
            theme,
        ),
        Err(_) => {
            let (plain, _) = zn_notes::note_plain_text_and_title(html);
            let (body_sz, body_lh) = style.body_size();
            if plain.trim().is_empty() {
                div()
                    .text_size(px(body_sz * theme.scale))
                    .italic()
                    .text_color(theme.muted_foreground)
                    .child(style.empty_label())
            } else {
                div()
                    .w_full()
                    .text_size(px(body_sz * theme.scale))
                    .line_height(px(body_lh * theme.scale))
                    .text_color(theme.foreground)
                    .child(plain)
            }
        }
    }
}

/// Render a parsed `zn_richtext::model::Document` read-only with clickable links, citations,
/// and PDF annotation backlinks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_note_document(
    doc: &Document,
    meta: &NoteMeta,
    parent_item_key: &str,
    state: &Entity<AppState>,
    style: NoteRenderStyle,
    switch_to_library_tab: bool,
    id_prefix: &'static str,
    theme: &ThemeTokens,
) -> Div {
    let (body_sz, _) = style.body_size();
    if is_doc_empty(doc) {
        return div()
            .text_size(px(body_sz * theme.scale))
            .italic()
            .text_color(theme.muted_foreground)
            .child(style.empty_label());
    }
    let ctx = RenderCtx {
        meta,
        parent_item_key,
        state,
        style,
        switch_to_library_tab,
        id_prefix,
        theme,
    };
    let mut seq_id = 0usize;
    render_blocks(&doc.blocks, &ctx, &mut seq_id)
}

fn render_blocks(blocks: &[Block], ctx: &RenderCtx<'_>, seq_id: &mut usize) -> Div {
    let theme = ctx.theme;
    let style = ctx.style;
    let (body_sz, body_lh) = style.body_size();
    let radius = style.radius(ctx.theme);
    let mut root = div().flex().flex_col().w_full().gap(px(style.block_gap()));
    let mut ordered_counter = 0u32;

    for block in blocks {
        let block_idx = *seq_id;
        *seq_id += 1;

        if !matches!(block.kind, BlockKind::Ordered { .. }) {
            ordered_counter = 0;
        }

        match &block.kind {
            BlockKind::Heading { level } => {
                let (sz, lh, top_pad) = style.heading_size(*level);
                let plain = block.text.plain_text();
                let resolved_dir = block_dir(block_dir_attr(block), &plain);
                let resolved_align = block_align(block_align_attr(block), resolved_dir);
                root = root.child(
                    div()
                        .w_full()
                        .pt(px(top_pad))
                        .when(*level == 1, |d| d.font_family(theme.font_title.clone()))
                        .text_size(px(sz * theme.scale))
                        .line_height(px(lh * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                        .child(render_rich_text(
                            &block.text,
                            block_idx,
                            sz,
                            resolved_dir,
                            resolved_align,
                            ctx,
                        )),
                );
            }
            BlockKind::Text => {
                let plain = block.text.plain_text();
                let resolved_dir = block_dir(block_dir_attr(block), &plain);
                let resolved_align = block_align(block_align_attr(block), resolved_dir);
                root = root.child(
                    div()
                        .w_full()
                        .text_size(px(body_sz * theme.scale))
                        .line_height(px(body_lh * theme.scale))
                        .text_color(theme.foreground)
                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                        .child(render_rich_text(
                            &block.text,
                            block_idx,
                            body_sz,
                            resolved_dir,
                            resolved_align,
                            ctx,
                        )),
                );
            }
            BlockKind::Bullet | BlockKind::Ordered { .. } => {
                let marker = match block.kind {
                    BlockKind::Bullet => "•".to_owned(),
                    BlockKind::Ordered { seq } => {
                        let num = seq.unwrap_or(ordered_counter + 1);
                        ordered_counter = num;
                        format!("{num}.")
                    }
                    _ => String::new(),
                };
                let plain = block.text.plain_text();
                let resolved_dir = block_dir(block_dir_attr(block), &plain);
                let resolved_align = block_align(block_align_attr(block), resolved_dir);
                let is_rtl_item = resolved_dir == Dir::Rtl;
                let gap = if style == NoteRenderStyle::Editorial {
                    10.0
                } else {
                    6.0
                };
                let marker_w = if matches!(block.kind, BlockKind::Ordered { .. }) {
                    if style == NoteRenderStyle::Editorial {
                        22.0
                    } else {
                        18.0
                    }
                } else {
                    14.0
                };

                let mut body_col = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .text_size(px(body_sz * theme.scale))
                    .line_height(px(body_lh * theme.scale))
                    .text_color(theme.foreground)
                    .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                    .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                    .child(render_rich_text(
                        &block.text,
                        block_idx,
                        body_sz,
                        resolved_dir,
                        resolved_align,
                        ctx,
                    ));
                if !block.children.is_empty() {
                    body_col = body_col.child(
                        div()
                            .w_full()
                            .when(is_rtl_item, |d| d.pr(px(12.)))
                            .when(!is_rtl_item, |d| d.pl(px(12.)))
                            .child(render_blocks(&block.children, ctx, seq_id)),
                    );
                }

                root = root.child(
                    div()
                        .flex()
                        .items_start()
                        .w_full()
                        .pl(px(4.))
                        .gap(px(gap))
                        .when(is_rtl_item, |d| d.flex_row_reverse())
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(marker_w))
                                .text_size(px((body_sz - 0.5) * theme.scale))
                                .line_height(px(body_lh * theme.scale))
                                .text_color(theme.muted_foreground)
                                .when(is_rtl_item, |d| d.text_right())
                                .child(marker),
                        )
                        .child(body_col),
                );
            }
            BlockKind::Quote => {
                let first_child = block.children.first();
                let quote_plain = first_child
                    .map(|c| c.text.plain_text())
                    .unwrap_or_default();
                let explicit_dir = block_dir_attr(block)
                    .or_else(|| first_child.and_then(block_dir_attr));
                let resolved_dir = block_dir(explicit_dir, &quote_plain);
                let is_rtl_quote = resolved_dir == Dir::Rtl;
                let pad_lead = if style == NoteRenderStyle::Editorial {
                    16.0
                } else {
                    10.0
                };
                let pad_trail = if style == NoteRenderStyle::Editorial {
                    14.0
                } else {
                    8.0
                };
                let pad_y = if style == NoteRenderStyle::Editorial {
                    10.0
                } else {
                    6.0
                };
                let inner = if block.children.is_empty() {
                    div()
                } else {
                    render_blocks(&block.children, ctx, seq_id)
                };
                root = root.child(
                    div()
                        .w_full()
                        .bg(with_alpha(theme.primary_soft, 0.55))
                        .border_color(theme.primary_line)
                        .when(is_rtl_quote, |d| {
                            d.rounded_l(px(radius))
                                .border_r_2()
                                .pr(px(pad_lead))
                                .pl(px(pad_trail))
                        })
                        .when(!is_rtl_quote, |d| {
                            d.rounded_r(px(radius))
                                .border_l_2()
                                .pl(px(pad_lead))
                                .pr(px(pad_trail))
                        })
                        .py(px(pad_y))
                        .italic()
                        .text_color(theme.secondary_foreground)
                        .child(inner),
                );
            }
            BlockKind::Code => {
                let (pad_x, pad_y, sz, lh) = if style == NoteRenderStyle::Editorial {
                    (14.0, 12.0, 13.0, 20.0)
                } else {
                    (10.0, 8.0, 12.0, 17.0)
                };
                root = root.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .rounded(px(radius))
                        .bg(theme.muted)
                        .border_1()
                        .border_color(theme.border_soft)
                        .overflow_hidden()
                        .child(
                            div()
                                .px(px(pad_x))
                                .py(px(pad_y))
                                .font_family(theme.font_mono.clone())
                                .text_size(px(sz * theme.scale))
                                .line_height(px(lh * theme.scale))
                                .text_color(theme.foreground)
                                .child(block.text.text.clone()),
                        ),
                );
            }
            BlockKind::Math => {
                let (pad_x, pad_y, sz, lh) = if style == NoteRenderStyle::Editorial {
                    (16.0, 12.0, 14.0, 21.0)
                } else {
                    (12.0, 8.0, 12.5, 18.0)
                };
                root = root.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(4.))
                        .rounded(px(radius))
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .px(px(pad_x))
                        .py(px(pad_y))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(icon("sigma", 11., theme.primary_deep))
                                .child(
                                    div()
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                        .child("MATH"),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .font_family(theme.font_mono.clone())
                                .text_size(px(sz * theme.scale))
                                .line_height(px(lh * theme.scale))
                                .text_color(theme.foreground)
                                .child(block.text.text.clone()),
                        ),
                );
            }
            BlockKind::Table(table) => {
                root = root.child(render_table(table, ctx, seq_id));
            }
            BlockKind::Divider => {
                let my = if style == NoteRenderStyle::Editorial {
                    8.0
                } else {
                    4.0
                };
                root = root.child(div().my(px(my)).h(px(1.)).w_full().bg(theme.border));
            }
            BlockKind::Raw(_) => {}
        }
    }

    root
}

fn render_table(table: &Table, ctx: &RenderCtx<'_>, seq_id: &mut usize) -> Div {
    let theme = ctx.theme;
    let style = ctx.style;
    let radius = style.radius(theme);
    let (pad_x, pad_y) = if style == NoteRenderStyle::Editorial {
        (12.0, 8.0)
    } else {
        (8.0, 5.0)
    };

    let mut el = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(radius))
        .border_1()
        .border_color(theme.border)
        .overflow_hidden();

    for (ri, row) in table.rows.iter().enumerate() {
        let is_header_row = ri < table.header_rows;
        let default_row_bg = if is_header_row {
            theme.muted
        } else if ri % 2 == 1 {
            with_alpha(theme.muted, 0.4)
        } else {
            theme.background
        };

        let mut rdiv = div()
            .flex()
            .flex_row()
            .w_full()
            .bg(default_row_bg)
            .when(ri > 0, |d| {
                d.border_t_1().border_color(if ri == table.header_rows {
                    theme.border
                } else {
                    theme.border_soft
                })
            });

        let mut visible_col = 0usize;
        for (ci, cell) in row.iter().enumerate() {
            if cell.is_covered() {
                continue;
            }
            let is_header = cell
                .header
                .unwrap_or(is_header_row || (table.header_col && ci == 0));
            let cell_bg = cell
                .bg
                .as_ref()
                .and_then(|c| resolve_css_color(&c.0))
                .map(|c| {
                    if c.a > 0.85 {
                        with_alpha(c, if theme.dark { 0.3 } else { 0.45 })
                    } else {
                        c
                    }
                });
            let cell_body = render_blocks(&cell.blocks, ctx, seq_id);
            rdiv = rdiv.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(visible_col > 0, |d| {
                        d.border_l_1().border_color(if is_header {
                            theme.border
                        } else {
                            theme.border_soft
                        })
                    })
                    .when_some(cell_bg, |d, bg| d.bg(bg))
                    .when(is_header, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .px(px(pad_x))
                    .py(px(pad_y))
                    .child(cell_body),
            );
            visible_col += 1;
        }
        el = el.child(rdiv);
    }

    el
}

fn render_rich_text(
    rt: &RichText,
    block_idx: usize,
    base_size: f32,
    resolved_dir: Dir,
    resolved_align: BlockAlign,
    ctx: &RenderCtx<'_>,
) -> AnyElement {
    let theme = ctx.theme;
    let has_widgets = rt.runs.iter().any(|r| {
        r.marks.inline.is_some() || r.marks.link.is_some() || r.marks.annotation.is_some()
    });
    if !has_widgets {
        return build_styled_text_from_spans(
            rt.spans().map(|(r, m)| (&rt.text[r], m)),
            resolved_dir,
            theme,
        )
        .into_any_element();
    }

    let mut row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .gap_x(px(4.))
        .gap_y(px(3.))
        .when(resolved_dir == Dir::Rtl, |d| d.flex_row_reverse())
        .when(resolved_align == BlockAlign::Right, |d| d.justify_end())
        .when(resolved_align == BlockAlign::Center, |d| d.justify_center());

    let mut text_buf: Vec<(&str, &Marks)> = Vec::new();
    let flush_text = |buf: &mut Vec<(&str, &Marks)>, row: Div| -> Div {
        if buf.is_empty() {
            return row;
        }
        let st = build_styled_text_from_spans(buf.iter().copied(), resolved_dir, theme);
        buf.clear();
        row.child(div().child(st))
    };

    let spans: Vec<(Range<usize>, &Marks)> = rt.spans().collect();
    let mut i = 0usize;
    let mut r_idx = 0usize;
    while i < spans.len() {
        let (ref range, marks) = spans[i];
        let chunk = &rt.text[range.clone()];

        if let Some(inline) = &marks.inline {
            row = flush_text(&mut text_buf, row);
            match inline {
                InlineKind::Citation(attrs) => {
                    let label = citation_label(attrs, ctx.meta);
                    let attrs_click = (**attrs).clone();
                    let label_click = label.clone();
                    let state = ctx.state.clone();
                    let switch = ctx.switch_to_library_tab;
                    let pill_hover = theme.primary_tint;
                    row = row.child(
                        div()
                            .id(SharedString::from(format!(
                                "{}-cite-{block_idx}-{r_idx}",
                                ctx.id_prefix
                            )))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .rounded_full()
                            .bg(theme.primary_soft)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(8.))
                            .py(px(1.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pill_hover))
                            .on_click(move |_ev, _window, cx| {
                                open_cited_item(
                                    &state,
                                    &attrs_click,
                                    Some(&label_click),
                                    switch,
                                    cx,
                                );
                            })
                            .child(icon("quote", 10., theme.primary_deep))
                            .child(
                                div()
                                    .text_size(px((base_size - 1.5).max(11.5) * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(label),
                            ),
                    );
                }
                InlineKind::Math(tex) => {
                    row = row.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .rounded(px(theme.radius_sm))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border_soft)
                            .px(px(5.))
                            .py(px(1.))
                            .font_family(theme.font_mono.clone())
                            .text_size(px((base_size - 1.0).max(11.0) * theme.scale))
                            .text_color(theme.primary_deep)
                            .child(tex.clone()),
                    );
                }
                InlineKind::Image(attrs) => {
                    row = row.child(render_image_card(attrs, ctx));
                }
                InlineKind::Other(_) => {}
            }
            r_idx += 1;
            i += 1;
            continue;
        }

        if let Some(ann) = &marks.annotation {
            row = flush_text(&mut text_buf, row);
            let ann_id = ann.id;
            let ann_attrs = &ann.attrs;
            let mut text = chunk.to_owned();
            i += 1;
            while i < spans.len()
                && spans[i]
                    .1
                    .annotation
                    .as_ref()
                    .is_some_and(|a| a.id == ann_id)
                && spans[i].1.inline.is_none()
            {
                text.push_str(&rt.text[spans[i].0.clone()]);
                i += 1;
            }
            let parsed = parse_annotation_attrs(ann_attrs, text);
            let accent = parsed
                .color
                .as_deref()
                .and_then(resolve_css_color)
                .unwrap_or(theme.amber);
            let pill = theme.tinted_pill(accent);
            let pill_hover = pill.hover_bg;
            let page_badge = parsed
                .page_label
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|p| {
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderPageAbbr,
                        &[("page", zn_i18n::Arg::Text(p))],
                    )
                    .to_string()
                })
                .or_else(|| {
                    parsed.page_index.map(|idx| {
                        zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderPageAbbr,
                            &[("page", zn_i18n::Arg::Int((idx + 1) as i64))],
                        )
                        .to_string()
                    })
                });

            let state = ctx.state.clone();
            let parent_key = ctx.parent_item_key.to_owned();
            let att_key = parsed.attachment_key.clone();
            let page_idx = parsed.page_index;

            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "{}-annot-{block_idx}-{r_idx}",
                        ctx.id_prefix
                    )))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(theme.radius_md))
                    .bg(pill.bg)
                    .border_1()
                    .border_color(pill.border)
                    .px(px(7.))
                    .py(px(2.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(pill_hover))
                    .on_click(move |_ev, _window, cx| {
                        open_annotation_backlink(
                            &state,
                            &parent_key,
                            att_key.as_deref(),
                            page_idx,
                            cx,
                        );
                    })
                    .child(div().size(px(7.)).flex_none().rounded_full().bg(accent))
                    .child(
                        div()
                            .text_size(px((base_size - 0.5).max(12.5) * theme.scale))
                            .text_color(theme.foreground)
                            .child(parsed.text),
                    )
                    .when_some(page_badge, |d, badge| {
                        d.child(
                            div()
                                .flex_none()
                                .rounded(px(theme.radius_sm))
                                .bg(with_alpha(theme.background, 0.72))
                                .px(px(4.))
                                .py(px(1.))
                                .text_size(px(10. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(badge),
                        )
                    }),
            );
            r_idx += 1;
            continue;
        }

        if let Some(href) = &marks.link {
            row = flush_text(&mut text_buf, row);
            let href_click = href.clone();
            let mut label = chunk.to_owned();
            i += 1;
            while i < spans.len()
                && spans[i].1.link.as_deref() == Some(href.as_str())
                && spans[i].1.inline.is_none()
                && spans[i].1.annotation.is_none()
            {
                label.push_str(&rt.text[spans[i].0.clone()]);
                i += 1;
            }
            let state = ctx.state.clone();
            let link_fg = theme.primary;
            let link_hover = theme.primary_deep;
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "{}-link-{block_idx}-{r_idx}",
                        ctx.id_prefix
                    )))
                    .flex()
                    .flex_none()
                    .items_center()
                    .cursor_pointer()
                    .underline()
                    .text_size(px(base_size * theme.scale))
                    .text_color(link_fg)
                    .hover(move |s| s.text_color(link_hover))
                    .on_click(move |_ev, _window, cx| {
                        open_note_link(&state, &href_click, cx);
                    })
                    .child(label),
            );
            r_idx += 1;
            continue;
        }

        text_buf.push((chunk, marks));
        i += 1;
    }

    row = flush_text(&mut text_buf, row);
    row.into_any_element()
}

fn render_image_card(attrs: &Value, ctx: &RenderCtx<'_>) -> Div {
    let theme = ctx.theme;
    let radius = ctx.style.radius(theme);
    let src = attrs
        .get("src")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let alt = attrs
        .get("alt")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let caption = if !alt.trim().is_empty() {
        alt.to_owned()
    } else {
        zn_ui_theme::tr(zn_i18n::MsgId::NoteEmbeddedImage).to_string()
    };
    let local_path = PathBuf::from(src);
    #[cfg(not(target_arch = "wasm32"))]
    let has_local_file = !src.is_empty() && !src.starts_with("data:") && local_path.is_file();
    #[cfg(target_arch = "wasm32")]
    let has_local_file = false;

    if has_local_file {
        let max_h = if ctx.style == NoteRenderStyle::Editorial {
            420.0
        } else {
            180.0
        };
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.))
            .rounded(px(radius))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.card)
            .p(px(8.))
            .child(
                img(local_path)
                    .w_full()
                    .max_h(px(max_h))
                    .rounded(px(theme.radius_sm))
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(caption),
            )
    } else {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .rounded(px(radius))
            .bg(theme.muted)
            .border_1()
            .border_color(theme.border_soft)
            .px(px(10.))
            .py(px(8.))
            .child(icon("image", 15., theme.muted_foreground))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(caption),
                    )
                    .when(!src.is_empty() && !src.starts_with("data:"), |d| {
                        d.child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(10.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(src.to_owned()),
                        )
                    }),
            )
    }
}

fn build_styled_text_from_spans<'a>(
    spans: impl IntoIterator<Item = (&'a str, &'a Marks)>,
    resolved_dir: Dir,
    theme: &ThemeTokens,
) -> StyledText {
    let mut plain = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();

    for (text, marks) in spans {
        if text.is_empty() {
            continue;
        }
        let start = plain.len();
        match marks.script {
            Some(Script::Sup) => plain.push('^'),
            Some(Script::Sub) => plain.push('_'),
            None => {}
        }
        plain.push_str(text);
        let end = plain.len();

        let parsed_fg: Option<Hsla> = marks
            .text_color
            .as_ref()
            .and_then(|c| resolve_css_color(&c.0));
        let parsed_bg: Option<Hsla> = marks
            .bg_color
            .as_ref()
            .and_then(|c| resolve_css_color(&c.0))
            .map(|c| {
                if c.a > 0.85 {
                    with_alpha(c, if theme.dark { 0.35 } else { 0.45 })
                } else {
                    c
                }
            });

        let mut hs = HighlightStyle::default();
        let mut any = false;

        if marks.bold {
            hs.font_weight = Some(FontWeight::BOLD);
            any = true;
        }
        if marks.italic {
            hs.font_style = Some(FontStyle::Italic);
            any = true;
        }
        if marks.underline {
            hs.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                color: parsed_fg.or(Some(theme.foreground)),
                wavy: false,
            });
            any = true;
        }
        if marks.strike {
            hs.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.0),
                color: parsed_fg.or(Some(theme.muted_foreground)),
            });
            any = true;
        }
        if marks.code {
            hs.background_color = Some(theme.muted);
            hs.color = Some(theme.primary_deep);
            any = true;
        }
        if let Some(fg) = parsed_fg {
            hs.color = Some(fg);
            any = true;
        }
        if let Some(bg) = parsed_bg {
            hs.background_color = Some(bg);
            any = true;
        }

        if any {
            highlights.push((start..end, hs));
        }
    }

    let (final_text, final_highlights) = if resolved_dir == Dir::Rtl && !plain.is_empty() {
        let isolated = bidi_isolate(&plain, Dir::Rtl);
        let shift = '\u{2067}'.len_utf8();
        let shifted = highlights
            .into_iter()
            .map(|(r, st)| ((r.start + shift)..(r.end + shift), st))
            .collect();
        (isolated, shifted)
    } else {
        (plain, highlights)
    };

    if final_highlights.is_empty() {
        StyledText::new(final_text)
    } else {
        StyledText::new(final_text).with_highlights(final_highlights)
    }
}
