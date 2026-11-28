use gpui::{
    Context, Div, FontWeight, InteractiveElement, MouseButton, ObjectFit, ParentElement,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledImage, div,
    img, px,
};
use zn_ui_theme::{ThemeTokens, WhenExt, icon, parse_hex_color, with_alpha};

use crate::pdf_engine::PageAppearance;
use crate::reader_view::ReaderView;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Thumbnails,
    Outline,
    Annotations,
    FindResults,
}

impl SidebarTab {
    pub const ALL: &'static [SidebarTab] = &[
        SidebarTab::Thumbnails,
        SidebarTab::Outline,
        SidebarTab::Annotations,
        SidebarTab::FindResults,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Thumbnails => "thumbnails",
            Self::Outline => "outline",
            Self::Annotations => "annotations",
            Self::FindResults => "find",
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Thumbnails => "layout-grid",
            Self::Outline => "list-tree",
            Self::Annotations => "highlighter",
            Self::FindResults => "search",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Thumbnails => "Thumbnails",
            Self::Outline => "Outline",
            Self::Annotations => "Annotations",
            Self::FindResults => "Find Results",
        }
    }
}

pub fn render_sidebar(
    view: &mut ReaderView,
    theme: &ThemeTokens,
    sidebar_scroll: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Div {
    let active_tab = view.sidebar_tab;
    let hover_bg = with_alpha(theme.foreground, 0.06);

    let mut tab_strip = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .w_full()
        .min_h(px(36.))
        .border_b_1()
        .border_color(theme.border)
        .px(px(6.))
        .py(px(4.))
        .gap(px(4.));

    for tab in SidebarTab::ALL {
        let tab = *tab;
        let active = active_tab == tab;
        let fg = if active {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let active_bg = theme.accent;

        tab_strip = tab_strip.child(
            div()
                .id(SharedString::from(format!("reader-sb-tab-{}", tab.id())))
                .flex()
                .flex_none()
                .size(px(28.))
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .when(active, |d| d.bg(active_bg))
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sidebar_tab = tab;
                    cx.notify();
                }))
                .child(icon(tab.icon_name(), 15., fg)),
        );
    }

    let tab_title = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .px(px(10.))
        .py(px(6.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(active_tab.label()),
        )
        .child(
            div()
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(match active_tab {
                    SidebarTab::Thumbnails => format!("{} pp.", view.page_count()),
                    SidebarTab::Outline => format!(
                        "{}",
                        view.doc.as_ref().map_or(0, |d| d.outline.len())
                    ),
                    SidebarTab::Annotations => format!("{}", view.annotations.len()),
                    SidebarTab::FindResults => format!("{}", view.find_matches.len()),
                }),
        );

    let body = match active_tab {
        SidebarTab::Thumbnails => render_thumbnails_body(view, theme, sidebar_scroll, cx),
        SidebarTab::Outline => render_outline_body(view, theme, sidebar_scroll, cx),
        SidebarTab::Annotations => render_annotations_body(view, theme, sidebar_scroll, cx),
        SidebarTab::FindResults => render_find_results_body(view, theme, sidebar_scroll, cx),
    };

    div()
        .flex()
        .flex_none()
        .flex_col()
        .w(px(236.))
        .h_full()
        .min_h_0()
        .border_r_1()
        .border_color(theme.border)
        .bg(theme.card)
        .child(tab_strip)
        .child(tab_title)
        .child(body)
}

fn render_thumbnails_body(
    view: &mut ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let page_count = view.page_count();
    let current_page = view.current_page;
    let rotation = view.rotation;
    let appearance = view.appearance;
    let paper_bg = appearance.paper_color();
    let thumb_w = 124.0f32;

    // Request thumbnails lazily for pages near current_page (and first 12 pages).
    let req_lo = current_page.saturating_sub(4);
    let req_hi = (current_page + 12).min(page_count);
    for idx in req_lo..req_hi {
        view.ensure_thumbnail_rendered(idx, cx);
    }

    let mut list = div()
        .id("reader-sb-thumbs")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .items_center()
        .py(px(10.))
        .gap(px(10.));

    if page_count == 0 {
        return list.child(empty_sidebar_state("No pages to preview", theme));
    }

    let hover_bg = with_alpha(theme.foreground, 0.05);
    for page_idx in 0..page_count {
        let (pw, ph) = view
            .doc
            .as_ref()
            .map(|d| d.rotated_dims(page_idx, rotation))
            .unwrap_or((612.0, 792.0));
        let thumb_h = (thumb_w * (ph / pw)).clamp(64.0, 210.0);
        let is_current = page_idx == current_page;
        let thumb_img = view.cached_thumbnail(page_idx);

        let mut frame = div()
            .flex()
            .items_center()
            .justify_center()
            .w(px(thumb_w))
            .h(px(thumb_h))
            .rounded(px(4.))
            .overflow_hidden()
            .bg(paper_bg)
            .border_1()
            .border_color(if is_current {
                theme.primary
            } else {
                theme.border
            })
            .shadow(theme.sm_shadow());

        if let Some(thumb) = thumb_img {
            frame = frame.child(
                img(thumb)
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            frame = frame.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(if appearance == PageAppearance::Dark {
                        with_alpha(theme.foreground, 0.45)
                    } else {
                        theme.muted_foreground
                    })
                    .child(format!("{}", page_idx + 1)),
            );
        }

        list = list.child(
            div()
                .id(SharedString::from(format!("reader-thumb-{page_idx}")))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(6.))
                .rounded(px(8.))
                .cursor_pointer()
                .when(is_current, |d| d.bg(theme.primary_soft))
                .when(!is_current, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.go_to_page(page_idx, cx);
                }))
                .child(frame)
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(if is_current {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_current {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        })
                        .child(format!("{}", page_idx + 1)),
                ),
        );
    }

    list
}

fn render_outline_body(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let entries = view
        .doc
        .as_ref()
        .map(|d| d.outline.as_slice())
        .unwrap_or(&[]);
    let current_page = view.current_page;
    let hover_bg = with_alpha(theme.foreground, 0.05);

    let mut list = div()
        .id("reader-sb-outline")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .py(px(6.))
        .px(px(6.))
        .gap(px(2.));

    if entries.is_empty() {
        return list.child(empty_sidebar_state("This document has no outline", theme));
    }

    for (idx, entry) in entries.iter().enumerate() {
        let target_page = entry.page;
        let is_current = target_page == current_page;
        let indent = 8.0 + (entry.level.min(4) as f32) * 12.0;

        list = list.child(
            div()
                .id(SharedString::from(format!("reader-outline-{idx}")))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .pl(px(indent))
                .pr(px(8.))
                .py(px(5.))
                .gap(px(6.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(is_current, |d| d.bg(theme.primary_soft))
                .when(!is_current, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.go_to_page(target_page, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12. * theme.scale))
                        .font_weight(if entry.level == 0 {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_current {
                            theme.primary
                        } else {
                            theme.foreground
                        })
                        .child(entry.title.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format!("{}", target_page + 1)),
                ),
        );
    }

    list
}

fn render_annotations_body(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let hover_bg = with_alpha(theme.foreground, 0.04);
    let mut list = div()
        .id("reader-sb-annots")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .p(px(8.))
        .gap(px(8.));

    if view.annotations.is_empty() {
        return list.child(empty_sidebar_state(
            "No annotations yet. Drag over text to highlight, or pick Note in the toolbar.",
            theme,
        ));
    }

    let editing_id = view.editing_annotation_id.clone();

    for (idx, ann) in view.annotations.iter().enumerate() {
        let target_page = ann.page_index;
        let ann_id = ann.id.clone();
        let bar_color = parse_hex_color(&ann.color).unwrap_or(theme.amber);
        let type_icon = match ann.annotation_type.as_str() {
            "note" => "sticky-note",
            "underline" => "underline",
            _ => "highlighter",
        };
        let quote = ann.text.clone().filter(|t| !t.trim().is_empty());
        let comment = ann.comment.clone();
        let is_editing = editing_id.as_deref() == Some(ann.id.as_str());

        let mut content = div()
            .flex()
            .flex_1()
            .flex_col()
            .min_w_0()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .child(icon(type_icon, 12., bar_color))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(annotation_type_label(&ann.annotation_type)),
                            ),
                    )
                    .child(
                        div()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(theme.muted)
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(format!("p. {}", target_page + 1)),
                    ),
            );

        if let Some(q) = quote {
            content = content.child(
                div()
                    .font_family(theme.font_title.clone())
                    .text_size(px(11.5 * theme.scale))
                    .line_height(px(15.5 * theme.scale))
                    .text_color(theme.foreground)
                    .child(format!("“{q}”")),
            );
        }

        if is_editing {
            let cancel_hover = theme.muted;
            let save_hover = with_alpha(theme.primary, 0.90);
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(5.))
                    .pt(px(2.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .child(view.annot_comment_input.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(4.))
                            .child(
                                div()
                                    .id(SharedString::from(format!("reader-ann-cancel-{idx}")))
                                    .flex()
                                    .h(px(22.))
                                    .items_center()
                                    .px(px(7.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(cancel_hover))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_editing_annotation(cx);
                                    }))
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("reader-ann-save-{idx}")))
                                    .flex()
                                    .h(px(22.))
                                    .items_center()
                                    .px(px(8.))
                                    .rounded(px(4.))
                                    .bg(theme.primary)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(save_hover))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.save_editing_annotation_comment(cx);
                                    }))
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_foreground)
                                    .child("Save"),
                            ),
                    ),
            );
        } else if !comment.trim().is_empty() {
            content = content.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .line_height(px(15.5 * theme.scale))
                    .text_color(theme.secondary_foreground)
                    .child(comment.clone()),
            );
        } else {
            content = content.child(
                div()
                    .text_size(px(10.5 * theme.scale))
                    .italic()
                    .text_color(with_alpha(theme.muted_foreground, 0.75))
                    .child("Click to add comment…"),
            );
        }

        let card_border = if is_editing {
            theme.primary_line
        } else {
            theme.border_soft
        };
        let card_bg = if is_editing {
            theme.primary_soft
        } else {
            theme.background
        };

        list = list.child(
            div()
                .id(SharedString::from(format!("reader-ann-{idx}")))
                .flex()
                .flex_row()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .p(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(card_border)
                .bg(card_bg)
                .cursor_pointer()
                .when(!is_editing, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_annotation_in_sidebar(
                        ann_id.clone(),
                        target_page,
                        comment.clone(),
                        window,
                        cx,
                    );
                }))
                .child(div().w(px(3.)).flex_none().rounded_full().bg(bar_color))
                .child(content),
        );
    }

    list
}

fn render_find_results_body(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let active_bg = with_alpha(theme.primary, 0.14);

    let mut list = div()
        .id("reader-sb-find")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .p(px(6.))
        .gap(px(4.));

    if view.find_query.trim().is_empty() {
        return list.child(empty_sidebar_state(
            "Open Find in the toolbar and enter text to search across pages.",
            theme,
        ));
    }
    if view.find_matches.is_empty() {
        return list.child(empty_sidebar_state(
            "No matches found in this document.",
            theme,
        ));
    }

    for (idx, m) in view.find_matches.iter().enumerate() {
        let is_active = idx == view.active_match_idx;
        let page = m.page;
        list = list.child(
            div()
                .id(SharedString::from(format!("reader-find-hit-{idx}")))
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(is_active, |d| d.bg(active_bg))
                .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_match_idx = idx;
                    this.go_to_page(page, cx);
                }))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_active {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        })
                        .child(format!("Page {}", page + 1)),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(15.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(m.snippet.clone()),
                ),
        );
    }

    list
}

fn empty_sidebar_state(msg: &str, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_1()
        .w_full()
        .items_center()
        .justify_center()
        .p(px(16.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .line_height(px(17. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(msg.to_owned()),
        )
}

fn annotation_type_label(ty: &str) -> &'static str {
    match ty {
        "highlight" => "Highlight",
        "underline" => "Underline",
        "note" => "Sticky Note",
        "image" | "area" => "Area",
        "ink" => "Drawing",
        _ => "Annotation",
    }
}
