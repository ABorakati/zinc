use gpui::{
    Context, Div, FontWeight, InteractiveElement, ParentElement, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, px,
};
use zn_ui_theme::{ThemeTokens, parse_hex_color, with_alpha};

use crate::pdf_engine::PageAppearance;
use crate::reader_view::ReaderView;

pub fn render_reading_view(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let appearance = view.appearance;
    let paper_bg = appearance.paper_color();
    let ink = appearance.reading_text_color();
    let muted_ink = appearance.reading_muted_color();
    let rule_color = match appearance {
        PageAppearance::Dark => with_alpha(ink, 0.14),
        PageAppearance::Sepia => with_alpha(ink, 0.16),
        PageAppearance::Normal => theme.border_soft,
    };
    let canvas_bg = match appearance {
        PageAppearance::Dark => gpui::rgb(0x111113).into(),
        PageAppearance::Sepia => gpui::rgb(0xEAE0C8).into(),
        PageAppearance::Normal => theme.muted,
    };

    let sections = view
        .doc
        .as_ref()
        .map(|d| d.extract_reading_sections(&view.title))
        .unwrap_or_default();
    let page_count = view.page_count();
    let font_size = view.reading_font_size;
    let line_height = (font_size * 1.65).round();
    let hover_bg = with_alpha(ink, 0.08);

    let mut article = div()
        .flex()
        .flex_col()
        .w_full()
        .max_w(px(680.))
        .rounded(px(12.))
        .bg(paper_bg)
        .shadow(theme.raised_shadow())
        .px(px(44.))
        .py(px(36.))
        .gap(px(16.));

    // Scholarly header block
    article = article.child(
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .pb(px(14.))
            .border_b_1()
            .border_color(rule_color)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_ink)
                            .child(format!(
                                "Reading view · {} page{}",
                                page_count,
                                if page_count == 1 { "" } else { "s" }
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .id("reading-font-dec")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(24.))
                                    .px(px(8.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(rule_color)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reading_font_size =
                                            (this.reading_font_size - 1.5).max(13.0);
                                        cx.notify();
                                    }))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink)
                                    .child("A-"),
                            )
                            .child(
                                div()
                                    .id("reading-font-inc")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(24.))
                                    .px(px(8.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(rule_color)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reading_font_size =
                                            (this.reading_font_size + 1.5).min(24.0);
                                        cx.notify();
                                    }))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink)
                                    .child("A+"),
                            ),
                    ),
            )
            .child(
                div()
                    .font_family(SharedString::from("Source Serif 4"))
                    .text_size(px(24.))
                    .line_height(px(32.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ink)
                    .child(view.title.clone()),
            ),
    );

    // Reflowed page sections
    for section in sections {
        let mut sec_col = div().flex().flex_col().w_full().gap(px(12.));

        if section.page_index > 0 {
            sec_col = sec_col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .pt(px(8.))
                    .child(div().flex_1().h(px(1.)).bg(rule_color))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_ink)
                            .child(format!("Page {}", section.page_index + 1)),
                    )
                    .child(div().flex_1().h(px(1.)).bg(rule_color)),
            );
        }

        if let Some(heading) = section.heading {
            sec_col = sec_col.child(
                div()
                    .font_family(SharedString::from("Source Serif 4"))
                    .text_size(px(font_size + 3.0))
                    .line_height(px((font_size + 3.0) * 1.35))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ink)
                    .child(heading),
            );
        }

        for para in section.paragraphs {
            sec_col = sec_col.child(
                div()
                    .font_family(SharedString::from("Literata"))
                    .text_size(px(font_size))
                    .line_height(px(line_height))
                    .text_color(ink)
                    .child(para),
            );
        }

        article = article.child(sec_col);
    }

    if !view.annotations.is_empty() {
        let mut notes_block = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(8.))
            .pt(px(16.))
            .border_t_1()
            .border_color(rule_color)
            .child(
                div()
                    .font_family(SharedString::from("Source Serif 4"))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ink)
                    .child(format!("Reader Annotations ({})", view.annotations.len())),
            );

        for ann in &view.annotations {
            let dot = parse_hex_color(&ann.color).unwrap_or(theme.amber);
            let quote = ann.text.clone().filter(|t| !t.trim().is_empty());
            let mut body = div().flex().flex_1().flex_col().gap(px(3.));
            if let Some(q) = quote {
                body = body.child(
                    div()
                        .font_family(SharedString::from("Literata"))
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(ink)
                        .child(format!("“{q}”")),
                );
            }
            if !ann.comment.trim().is_empty() {
                body = body.child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .text_color(muted_ink)
                        .child(ann.comment.clone()),
                );
            }
            notes_block = notes_block.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(with_alpha(dot, 0.10))
                    .child(div().w(px(3.)).flex_none().rounded_full().bg(dot))
                    .child(body),
            );
        }
        article = article.child(notes_block);
    }

    div()
        .id("reader-reading-canvas")
        .flex()
        .flex_1()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .bg(canvas_bg)
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .items_center()
        .py(px(24.))
        .px(px(24.))
        .child(article)
}
