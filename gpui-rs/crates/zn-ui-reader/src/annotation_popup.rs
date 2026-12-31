//! Anchored Quiet Paper floating card for editing or deleting an existing PDF annotation.

use gpui::{
    App, ClickEvent, Div, Entity, FontWeight, InteractiveElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_theme::{
    ThemeTokens, WhenExt, ZnTextInput, divider, icon, icon_button, parse_hex_color, with_alpha,
};

use crate::pdf_engine::{NormalizedRect, ReaderAnnotation};

pub const ANNOTATION_POPUP_WIDTH: f32 = 308.0;
pub const ANNOTATION_POPUP_EST_HEIGHT: f32 = 210.0;

/// 5 Quiet Paper / Zotero highlight colors.
pub const POPUP_COLORS: [(&str, &str); 5] = [
    ("Yellow", "#FFD400"),
    ("Red", "#FF6666"),
    ("Green", "#5FB236"),
    ("Blue", "#2EA8E5"),
    ("Purple", "#A28AE5"),
];

const QUICK_TAGS: [&str; 3] = ["key-finding", "methods", "follow-up"];

/// Actions emitted by the floating per-annotation popup card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnotationPopupAction {
    Close,
    SetColor { id: String, color: String },
    StartEditComment(String),
    SaveComment(String),
    CancelEditComment,
    AddTag { id: String, tag: String },
    RemoveTag { id: String, tag: String },
    ExportAreaPng(String),
    AskAi(String),
    CopyLink(String),
    Delete(String),
}

pub fn is_area_annotation(ann_type: &str) -> bool {
    matches!(
        ann_type.trim().to_ascii_lowercase().as_str(),
        "image" | "area"
    )
}

pub fn annotation_kind_label(ann_type: &str) -> &'static str {
    match ann_type.trim().to_ascii_lowercase().as_str() {
        "highlight" => "Highlight",
        "underline" => "Underline",
        "note" => "Sticky Note",
        "image" | "area" => "Area Crop",
        "ink" => "Ink Drawing",
        _ => "Annotation",
    }
}

pub fn annotation_kind_label_tr(ann_type: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    zn_ui_theme::tr(match ann_type.trim().to_ascii_lowercase().as_str() {
        "highlight" => MsgId::NoteHighlight,
        "underline" => MsgId::AdvSearchAnnotUnderline,
        "note" => MsgId::ReaderAnnotTypeStickyNote,
        "image" | "area" => MsgId::ReaderAnnotTypeAreaCrop,
        "ink" => MsgId::ReaderAnnotTypeInkDrawing,
        _ => MsgId::ReaderAnnotTypeGeneric,
    })
}

/// Primary normalized anchor rectangle for positioning the annotation popup card.
pub fn anchor_rect_for_annotation(ann: &ReaderAnnotation) -> NormalizedRect {
    if let Some(first) = ann.rects.first() {
        return *first;
    }
    if !ann.ink_paths.is_empty() {
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for path in &ann.ink_paths {
            for &(x, y) in path {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        if min_x.is_finite() && min_y.is_finite() {
            return NormalizedRect {
                x: min_x.clamp(0.0, 1.0),
                y: min_y.clamp(0.0, 1.0),
                w: (max_x - min_x).max(0.02).min(1.0 - min_x.clamp(0.0, 1.0)),
                h: (max_y - min_y).max(0.02).min(1.0 - min_y.clamp(0.0, 1.0)),
            };
        }
    }
    NormalizedRect {
        x: 0.25,
        y: 0.25,
        w: 0.20,
        h: 0.03,
    }
}

/// Render a Quiet Paper floating card for `ann` (color swatches, comment editor, tags, Export PNG, optional Ask AI, Delete).
pub fn render_annotation_popup(
    ann: &ReaderAnnotation,
    is_editing_comment: bool,
    comment_input: &Entity<ZnTextInput>,
    ai_chat_enabled: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(AnnotationPopupAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let ann_id = ann.id.clone();
    let kind_label = annotation_kind_label_tr(&ann.annotation_type);
    let hover_bg = with_alpha(theme.foreground, 0.06);
    let del_hover = with_alpha(theme.destructive, 0.14);
    let save_hover = with_alpha(theme.primary, 0.90);

    // 5 Quiet Paper color swatches
    let mut swatches = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(4.));

    for (name, hex) in POPUP_COLORS {
        let col = parse_hex_color(hex).unwrap_or(theme.amber);
        let active = ann.color.trim().eq_ignore_ascii_case(hex);
        let cb = on_action.clone();
        let id_for_cb = ann_id.clone();
        let hex_owned = hex.to_owned();
        swatches = swatches.child(
            div()
                .id(SharedString::from(format!("ann-pop-swatch-{name}")))
                .flex()
                .flex_none()
                .size(px(20.))
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .when(active, |d| {
                    d.border_1()
                        .border_color(theme.foreground)
                        .bg(with_alpha(col, 0.20))
                })
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    cb(
                        AnnotationPopupAction::SetColor {
                            id: id_for_cb.clone(),
                            color: hex_owned.clone(),
                        },
                        window,
                        cx,
                    );
                })
                .child(
                    div()
                        .size(px(12.))
                        .rounded_full()
                        .bg(col)
                        .border_1()
                        .border_color(with_alpha(theme.foreground, 0.22)),
                ),
        );
    }

    let close_cb = on_action.clone();
    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .px(px(10.))
        .py(px(7.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.secondary_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderAnnotKindPage,
                            &[
                                ("kind", zn_i18n::Arg::Text(&kind_label)),
                                ("page", zn_i18n::Arg::Int((ann.page_index + 1) as i64)),
                            ],
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .child(swatches)
                .child(
                    icon_button("ann-pop-close", "x", 22., 12., false, false, theme)
                        .debug_selector(|| "ann-pop-close".into())
                        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            close_cb(AnnotationPopupAction::Close, window, cx);
                        }),
                ),
        );

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(10.));

    // Quoted passage preview (if any)
    if let Some(ref quote) = ann.text {
        let trimmed = quote.trim();
        if !trimmed.is_empty() {
            let preview = if trimmed.chars().count() > 130 {
                let s: String = trimmed.chars().take(130).collect();
                format!("“{s}…”")
            } else {
                format!("“{trimmed}”")
            };
            let accent = parse_hex_color(&ann.color).unwrap_or(theme.amber);
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(7.))
                    .child(div().w(px(2.5)).flex_none().rounded_full().bg(accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme.font_title.clone())
                            .text_size(px(11.5 * theme.scale))
                            .line_height(px(15.5 * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(preview),
                    ),
            );
        }
    }

    // Comment section (display or inline editor)
    if is_editing_comment {
        let cancel_cb = on_action.clone();
        let save_cb = on_action.clone();
        let save_id = ann_id.clone();
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(comment_input.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("ann-pop-comment-cancel")
                                .flex()
                                .h(px(24.))
                                .items_center()
                                .px(px(8.))
                                .rounded(px(theme.radius_sm))
                                .border_1()
                                .border_color(theme.border)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    cancel_cb(AnnotationPopupAction::CancelEditComment, window, cx);
                                })
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel)),
                        )
                        .child(
                            div()
                                .id("ann-pop-comment-save")
                                .flex()
                                .h(px(24.))
                                .items_center()
                                .px(px(10.))
                                .rounded(px(theme.radius_sm))
                                .bg(theme.primary)
                                .cursor_pointer()
                                .hover(move |s| s.bg(save_hover))
                                .on_click(move |_: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    save_cb(
                                        AnnotationPopupAction::SaveComment(save_id.clone()),
                                        window,
                                        cx,
                                    );
                                })
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_foreground)
                                .gap(px(4.))
                                .child(icon("save", 11., theme.primary_foreground))
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonSave)),
                        ),
                ),
        );
    } else {
        let edit_cb = on_action.clone();
        let edit_id = ann_id.clone();
        let has_comment = !ann.comment.trim().is_empty();
        body = body.child(
            div()
                .id("ann-pop-comment-box")
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(6.))
                .p(px(7.))
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .border_1()
                .border_color(theme.border_soft)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    edit_cb(
                        AnnotationPopupAction::StartEditComment(edit_id.clone()),
                        window,
                        cx,
                    );
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(15.5 * theme.scale))
                        .text_color(if has_comment {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .when(!has_comment, |d| d.italic())
                        .child(if has_comment {
                            SharedString::from(ann.comment.clone())
                        } else {
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderAddComment)
                        }),
                )
                .child(icon("pencil", 11.5, theme.muted_foreground)),
        );
    }

    // Tag chips + quick toggle pills
    let mut tags_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.));

    for (t_idx, tag) in ann.tags.iter().enumerate() {
        let rm_cb = on_action.clone();
        let id_c = ann_id.clone();
        let tag_c = tag.clone();
        tags_row = tags_row.child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .h(px(20.))
                .pl(px(6.))
                .pr(px(4.))
                .gap(px(3.))
                .rounded_full()
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .child(
                    div()
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .child(format!("#{tag}")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("ann-pop-tag-rm-{t_idx}")))
                        .flex()
                        .size(px(12.))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(move |_: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            rm_cb(
                                AnnotationPopupAction::RemoveTag {
                                    id: id_c.clone(),
                                    tag: tag_c.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                        .child(icon("x", 9., theme.primary_deep)),
                ),
        );
    }

    for (q_idx, preset) in QUICK_TAGS.iter().enumerate() {
        if ann.tags.iter().any(|t| t.eq_ignore_ascii_case(preset)) {
            continue;
        }
        let add_cb = on_action.clone();
        let id_c = ann_id.clone();
        let tag_c = (*preset).to_owned();
        tags_row = tags_row.child(
            div()
                .id(SharedString::from(format!("ann-pop-tag-add-{q_idx}")))
                .flex()
                .flex_none()
                .h(px(20.))
                .items_center()
                .px(px(6.))
                .rounded_full()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    add_cb(
                        AnnotationPopupAction::AddTag {
                            id: id_c.clone(),
                            tag: tag_c.clone(),
                        },
                        window,
                        cx,
                    );
                })
                .text_size(px(9.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(format!("+#{preset}")),
        );
    }

    body = body.child(tags_row);

    // Footer action bar (Export PNG for Area, Copy Link, Delete)
    let mut footer_left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.));

    if is_area_annotation(&ann.annotation_type) {
        let exp_cb = on_action.clone();
        let exp_id = ann_id.clone();
        footer_left = footer_left.child(
            div()
                .id("ann-pop-export-png")
                .flex()
                .flex_none()
                .flex_row()
                .h(px(24.))
                .items_center()
                .gap(px(5.))
                .px(px(8.))
                .rounded(px(theme.radius_md))
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    exp_cb(
                        AnnotationPopupAction::ExportAreaPng(exp_id.clone()),
                        window,
                        cx,
                    );
                })
                .child(icon("download", 11.5, theme.primary))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderExportPng)),
                ),
        );
    }

    if ai_chat_enabled {
        let ai_cb = on_action.clone();
        let ai_id = ann_id.clone();
        footer_left = footer_left.child(
            div()
                .id("ann-pop-ask-ai")
                .debug_selector(|| "ann-pop-ask-ai".into())
                .flex()
                .flex_none()
                .flex_row()
                .h(px(24.))
                .items_center()
                .gap(px(4.))
                .px(px(8.))
                .rounded(px(theme.radius_md))
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    ai_cb(AnnotationPopupAction::AskAi(ai_id.clone()), window, cx);
                })
                .child(icon("sparkles", 11.5, theme.primary))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAskAi)),
                ),
        );
    }

    // "Cite Quote" lies over the left side of this bar.
    let link_cb = on_action.clone();
    let link_id = ann_id.clone();
    let copy_link = div()
        .id("ann-pop-copy-link")
        .debug_selector(|| "ann-pop-copy-link".into())
        .flex()
        .flex_none()
        .size(px(24.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(crate::reader_view::toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuCopyLink)))
        .on_click(move |_: &ClickEvent, window, cx| {
            cx.stop_propagation();
            link_cb(AnnotationPopupAction::CopyLink(link_id.clone()), window, cx);
        })
        .child(icon("link", 11.5, theme.muted_foreground));

    let del_cb = on_action;
    let del_id = ann_id;
    let footer = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(10.))
        .py(px(7.))
        .child(footer_left)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                // The web edition does not open these links.
                .when(!cfg!(target_arch = "wasm32"), |d| d.child(copy_link))
                .child(
                    div()
                        .id("ann-pop-delete")
                        .flex()
                        .flex_none()
                        .flex_row()
                        .h(px(24.))
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .hover(move |s| s.bg(del_hover))
                        .on_click(move |_: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            del_cb(AnnotationPopupAction::Delete(del_id.clone()), window, cx);
                        })
                        .child(icon("trash-2", 11.5, theme.destructive))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.destructive)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonDelete)),
                        ),
                ),
        );

    div()
        .flex()
        .flex_col()
        .w(px(ANNOTATION_POPUP_WIDTH))
        .bg(theme.card)
        .border_1()
        .border_color(theme.primary_line)
        .rounded(px(theme.radius_lg))
        .shadow(theme.raised_shadow())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(body)
        .child(divider(theme))
        .child(footer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_popup_helpers_and_color_palette() {
        assert_eq!(POPUP_COLORS.len(), 5);
        assert!(is_area_annotation("image"));
        assert!(is_area_annotation("area"));
        assert!(!is_area_annotation("highlight"));
        assert_eq!(annotation_kind_label("highlight"), "Highlight");
        assert_eq!(annotation_kind_label("note"), "Sticky Note");
        assert_eq!(annotation_kind_label("image"), "Area Crop");
        assert_eq!(annotation_kind_label("ink"), "Ink Drawing");

        // Ink annotation with empty rects falls back to tight polyline bounds.
        let ink_ann = ReaderAnnotation {
            id: "INK_1".into(),
            annotation_type: "ink".into(),
            text: None,
            comment: String::new(),
            color: "#FF6666".into(),
            page_index: 0,
            rects: Vec::new(),
            author_name: "You".into(),
            tags: Vec::new(),
            ink_paths: vec![vec![(0.20, 0.30), (0.50, 0.45)]],
        };
        let r = anchor_rect_for_annotation(&ink_ann);
        assert!((r.x - 0.20).abs() < 1e-4);
        assert!((r.y - 0.30).abs() < 1e-4);
        assert!((r.w - 0.30).abs() < 1e-4);
        assert!((r.h - 0.15).abs() < 1e-4);
    }
}
