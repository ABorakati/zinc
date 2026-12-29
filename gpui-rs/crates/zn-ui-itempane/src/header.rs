use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui::{
    AnyElement, AnyView, App, Bounds, BoxShadow, Context, Corners, CursorStyle, DispatchPhase, Div,
    FontWeight, HighlightStyle, HitboxBehavior, Hsla, ImageSource, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Render, ScrollHandle, SharedString, Stateful,
    StyledText, Task, Window, canvas, div, fill, img, point, prelude::*, px, size,
};
use web_time::Instant;
use zn_ui_state::{AttachmentKind, ItemDetail, ItemSection, MenuAction, PopupMenuItem};
use zn_ui_theme::bidi::{bidi_isolate, field_direction, Dir};
use zn_ui_theme::{
    ScrollEdges, ScrollInertia, ThemeTokens, glow_layer, icon, inertia_listener, item_type_icon,
    item_type_label, mix_hsla, with_alpha,
};

use crate::previews::{
    HEADER_MIN_H, HEADER_MINIMAL_THRESHOLD_H, HEADER_PREVIEW_PAGE_GAP, HEADER_PREVIEW_TOP_PAD,
    HEADER_STAGE_THRESHOLD_H, HeaderPdfLayout, LayoutNote, PreviewState, TAB_LABELS_MIN_WIDTH,
    header_preview_attachment, scroll_top,
};
use crate::util::{
    container_venue, data_str, has_pdf_attachment, header_authors, primary_attachment,
    reader_button_icon, reader_button_label, venue_rest_parts, MAX_HEADER_AUTHORS,
};
use crate::ItemPaneView;

/// "Duplicate Item" and "Create Parent Item…" for the More (...) menu, with the same rules as the item list's
/// right-click menu: nothing for an item in the Trash, a child item or an annotation; Create Parent Item only for a
/// standalone attachment or note.
pub fn item_copy_menu_items(detail: &ItemDetail) -> Vec<PopupMenuItem> {
    let key = data_str(detail, "key");
    let item_type = data_str(detail, "itemType");
    // The library stores the Trash flag as `1`; a synced or imported record may carry `true`.
    let in_trash = match detail.data.get("deleted") {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        _ => false,
    };
    let is_child = !data_str(detail, "parentItem").is_empty();
    if key.is_empty() || in_trash || is_child || item_type == "annotation" {
        return Vec::new();
    }
    let mut out = vec![PopupMenuItem::Action {
        label: "Duplicate Item".into(),
        icon: Some("copy".into()),
        shortcut: None,
        checked: false,
        danger: false,
        disabled: false,
        action: MenuAction::DuplicateItems(vec![key.to_owned()]),
    }];
    if matches!(item_type, "attachment" | "note") {
        out.push(PopupMenuItem::Action {
            label: "Create Parent Item…".into(),
            icon: Some("corner-left-up".into()),
            shortcut: None,
            checked: false,
            danger: false,
            disabled: false,
            action: MenuAction::OpenCreateParentDialog(key.to_owned()),
        });
    }
    out
}

/// A "More actions" (...) button for the standalone note pane, which has no action row of its own.
pub(crate) fn note_more_button(
    items: Vec<PopupMenuItem>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement {
    let hover_bg = theme.muted;
    div()
        .id("ip-action-more")
        .flex()
        .flex_none()
        .size(px(theme.fixed_height(30.)))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.input)
        .bg(theme.background)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(text_tooltip("More actions"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _window: &mut Window, cx| {
                cx.stop_propagation();
                let pos = point(
                    (ev.position.x - px(212.)).max(px(8.)),
                    ev.position.y + px(12.),
                );
                let items = items.clone();
                this.state.update(cx, |s, cx| {
                    s.open_popup_menu(pos, 236.0, items, cx);
                });
            }),
        )
        .child(icon("ellipsis", 14., theme.foreground))
}

struct SimpleTooltip(SharedString);

impl Render for SimpleTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(320.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

pub(crate) fn text_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| SimpleTooltip(text.clone())).into()
}

pub const SECTIONS: &[(&str, &str, &str)] = &[
    ("info", "Details", "info"),
    ("abstract", "Abstract", "align-left"),
    ("notes", "Notes", "sticky-note"),
    ("attachments", "Files", "paperclip"),
    ("collections", "Collections", "library"),
    ("tags", "Tags", "tag"),
    ("related", "Related", "link-2"),
];

pub fn render_header(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Stateful<Div> {
    let item_key = data_str(detail, "key").to_owned();
    let item_type = data_str(detail, "itemType");
    let type_icon = item_type_icon(item_type);
    let type_label = item_type_label(item_type).to_uppercase();

    let title = data_str(detail, "title").to_owned();
    let doi = data_str(detail, "DOI").trim().to_owned();
    let item_lang = {
        let l = data_str(detail, "language").trim();
        (!l.is_empty()).then_some(l)
    };
    let is_starred = detail.tags.iter().any(|t| t.tag == "Starred");

    let authors = header_authors(detail);
    let venue = container_venue(detail).to_owned();
    let mut venue_rest = venue_rest_parts(detail);
    let raw_date = data_str(detail, "date").trim();
    if !raw_date.is_empty() && crate::util::parse_date(raw_date).is_none() {
        // Non-breaking, so the date stays on one line.
        venue_rest.push(raw_date.replace(' ', "\u{00A0}"));
    }

    let reader_att = primary_attachment(&detail.children).cloned();
    let has_pdf = has_pdf_attachment(&detail.children);

    let (editing_title, is_retrievable_pdf, sparse_parent_pdf) = {
        let st = view.state.read(cx);
        let standalone = item_type == "attachment" && st.is_retrievable_pdf_attachment(&item_key);
        let child_pdf = if standalone {
            None
        } else {
            st.retrievable_pdf_for_sparse_parent(&item_key)
        };
        (
            st.editing_field.as_deref() == Some("header:title"),
            standalone,
            child_pdf,
        )
    };

    let (pane_w, _pane_h) = view.pane_size.get();
    let narrow = pane_w < 460.0;
    let very_narrow = pane_w < 360.0;
    let max_h = view.max_header_height().max(HEADER_MIN_H);
    let h = view.header_height.clamp(HEADER_MIN_H, max_h);
    let is_minimal = h < HEADER_MINIMAL_THRESHOLD_H;
    let is_stage = h >= HEADER_STAGE_THRESHOLD_H;

    let preview_att = header_preview_attachment(detail);
    let has_tall_preview = preview_att
        .as_ref()
        .is_some_and(|att| matches!(att.kind, AttachmentKind::Pdf | AttachmentKind::Image));
    let has_any_preview =
        preview_att.is_some() || !data_str(detail, "url").trim().is_empty() || !doi.is_empty();
    let unclamp_non_tall = !has_tall_preview && view.header_preview_expanded;

    let show_badge = !is_minimal && h >= 182.0;
    let show_creators = (!is_minimal && h >= 166.0) || view.header_authors_expanded;
    let title_lines: usize = if is_stage {
        if h < 390.0 { 2 } else { 3 }
    } else if is_minimal {
        if h >= 136.0 { 2 } else { 1 }
    } else if !has_tall_preview && has_any_preview && h < 260.0 {
        2
    } else if h >= 232.0 {
        if narrow { 3 } else { 4 }
    } else if h >= 205.0 {
        3
    } else if h >= 175.0 {
        2
    } else {
        1
    };

    let pad_x = if very_narrow { 13.0 } else { 16.0 };
    let (pad_top, pad_bot, actions_mt) = if is_minimal {
        (10.0, 10.0, 6.0)
    } else if h < 190.0 {
        (10.0, 10.0, 8.0)
    } else {
        (14.0, 12.0, 10.0)
    };
    let title_font_px = if narrow { 15.0 } else { 16.0 };
    let title_lh_px = if narrow { 18.5 } else { 20.0 };

    // Item-type badge pill (compact Astra proportion; hidden below 182px)
    let type_badge = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .rounded(px(theme.radius_md))
        .bg(theme.primary_tint)
        .px(px(8.))
        .py(px(2.))
        .child(icon(type_icon, 12., theme.primary_deep))
        .child(
            div()
                .text_size(px(10. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.primary_deep)
                .whitespace_nowrap()
                .child(type_label),
        );

    // Title (click-to-edit)
    let title_block = if editing_title {
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .w_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.ring)
                    .bg(theme.background)
                    .px(px(8.))
                    .py(px(4.))
                    .child(view.field_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("ip-title-save")
                            .flex()
                            .h(px(theme.fixed_height(24.)))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(theme.radius_sm))
                            .bg(theme.primary)
                            .px(px(10.))
                            .cursor_pointer()
                            .hover({
                                let hover_bg = with_alpha(theme.primary, 0.9);
                                move |s| s.bg(hover_bg)
                            })
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                cx.stop_propagation();
                                this.commit_field_edit(cx);
                            }))
                            .child(icon("save", 11., theme.primary_foreground))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_foreground)
                                    .child("Save"),
                            ),
                    )
                    .child(
                        div()
                            .id("ip-title-cancel")
                            .flex()
                            .h(px(theme.fixed_height(24.)))
                            .items_center()
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.border)
                            .px(px(8.))
                            .cursor_pointer()
                            .hover({
                                let hover_bg = theme.muted;
                                move |s| s.bg(hover_bg)
                            })
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                cx.stop_propagation();
                                this.cancel_field_edit(cx);
                            }))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Cancel"),
                            ),
                    ),
            )
            .into_any_element()
    } else {
        let current_title = title.clone();
        let title_dir = field_direction("title", None, item_lang).resolve(&title);
        let title_is_rtl = !title.is_empty() && title_dir == Dir::Rtl;
        let display_title = if title.is_empty() {
            "Untitled".to_owned()
        } else if title_is_rtl {
            bidi_isolate(&title, Dir::Rtl)
        } else {
            title.clone()
        };
        let title_color = if title.is_empty() {
            with_alpha(theme.muted_foreground, 0.7)
        } else {
            theme.foreground
        };
        let hover_bg = with_alpha(theme.muted, 0.65);

        div()
            .id("ip-header-title")
            .debug_selector(|| "ip-header-title".into())
            .w_full()
            .min_w_0()
            .rounded(px(theme.radius_sm))
            .px(px(2.))
            .py(px(1.))
            .cursor(CursorStyle::IBeam)
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, window, cx| {
                cx.stop_propagation();
                this.begin_field_edit("header:title", current_title.clone(), 16.0, window, cx);
            }))
            .child(
                div()
                    .font_family(theme.font_title.clone())
                    .text_size(px(title_font_px * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(title_lh_px * theme.scale))
                    .text_color(title_color)
                    .when(title_is_rtl, |d| d.text_right())
                    .when(!unclamp_non_tall, |d| {
                        d.line_clamp(title_lines).text_ellipsis()
                    })
                    .child(display_title),
            )
            .into_any_element()
    };

    // Creators line (up to 6 + "+N more" pill that expands/collapses all authors inline)
    let creators_block = if show_creators && !authors.is_empty() {
        let extra = authors.len().saturating_sub(MAX_HEADER_AUTHORS);
        // Beside the small preview the pill takes a line of its own, so the names get one line less.
        let beside_preview = has_tall_preview && !is_minimal && !is_stage;
        let author_lines = if beside_preview && extra > 0 { 1 } else { 2 };
        let header_expanded = view.header_authors_expanded && extra > 0;
        let shown: Vec<&str> = if header_expanded || extra == 0 {
            authors.iter().map(String::as_str).collect()
        } else {
            authors
                .iter()
                .take(MAX_HEADER_AUTHORS)
                .map(String::as_str)
                .collect()
        };
        let authors_joined = shown.join(", ");
        *view.rendered_header_authors.borrow_mut() = Some(authors_joined.clone());

        let authors_dir = field_direction("creator", None, item_lang).resolve(&authors_joined);
        let authors_rtl = authors_dir == Dir::Rtl;
        let authors_display = if authors_rtl {
            bidi_isolate(&authors_joined, Dir::Rtl)
        } else {
            authors_joined
        };

        let more_pill = if extra > 0 {
            let pill_label = if header_expanded {
                "Show fewer".to_owned()
            } else {
                format!("+{extra} more")
            };
            let tooltip_text = if header_expanded {
                "Show fewer authors".to_owned()
            } else if extra == 1 {
                "1 more author".to_owned()
            } else {
                format!("{extra} more authors")
            };
            *view.rendered_header_more_label.borrow_mut() = Some(pill_label.clone());
            let hover_bg = theme.primary_tint;
            Some(
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("ip-header-more-creators")
                            .flex()
                            .flex_none()
                            .items_center()
                            .rounded_full()
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .px(px(7.))
                            .py(px(1.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .tooltip(text_tooltip(tooltip_text))
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                cx.stop_propagation();
                                this.header_authors_expanded = !this.header_authors_expanded;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .line_height(px(15. * theme.scale))
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(pill_label),
                            ),
                    ),
            )
        } else {
            None
        };

        Some(
            div()
                .px(px(2.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(6.))
                .gap_y(px(3.))
                .w_full()
                .min_w_0()
                .when(authors_rtl, |d| d.justify_end())
                .child(
                    div()
                        .max_w_full()
                        .min_w_0()
                        .text_size(px(12.5 * theme.scale))
                        .line_height(px(17. * theme.scale))
                        .text_color(theme.secondary_foreground)
                        .when(authors_rtl, |d| d.text_right())
                        .when(!view.header_authors_expanded && !unclamp_non_tall, |d| {
                            d.line_clamp(author_lines).text_ellipsis()
                        })
                        .child(authors_display),
                )
                .when_some(more_pill, |row, pill| row.child(pill)),
        )
    } else {
        None
    };

    // Publication / venue line
    let venue_block = if !venue.is_empty() || !venue_rest.is_empty() {
        let has_venue = !venue.is_empty();
        let venue_dir = field_direction("publicationTitle", None, item_lang).resolve(&venue);
        let venue_rtl = has_venue && venue_dir == Dir::Rtl;
        let venue_display = if venue_rtl {
            bidi_isolate(&venue, Dir::Rtl)
        } else {
            venue.clone()
        };

        let mut text = String::new();
        let mut highlights = Vec::new();
        if has_venue {
            let start = text.len();
            text.push_str(&venue_display);
            let end = text.len();
            highlights.push((
                start..end,
                HighlightStyle {
                    color: Some(theme.journal),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            ));
        }
        for (i, part) in venue_rest.iter().enumerate() {
            // The line may break after the dot, never before it.
            let prefix = if i > 0 || has_venue { "\u{00A0}· " } else { "" };
            text.push_str(prefix);
            if venue_rtl {
                text.push_str(&bidi_isolate(part, Dir::Ltr));
            } else {
                text.push_str(part);
            }
        }

        let styled = if highlights.is_empty() {
            StyledText::new(text)
        } else {
            StyledText::new(text).with_highlights(highlights)
        };
        let venue_lines = if is_minimal {
            1
        } else if pane_w < 420.0 {
            2
        } else {
            1
        };

        Some(
            div()
                .px(px(2.))
                .w_full()
                .min_w_0()
                .text_size(px(12. * theme.scale))
                .line_height(px(17. * theme.scale))
                .text_color(theme.muted_foreground)
                .when(venue_rtl, |d| d.text_right())
                .when(!unclamp_non_tall, |d| {
                    d.line_clamp(venue_lines).text_ellipsis()
                })
                .child(styled),
        )
    } else {
        None
    };

    // Action buttons row (fits on one line at normal pane widths; keeps `...` flush-right)
    let primary_btn_px = if very_narrow { 7.0 } else { 9.0 };
    let sec_btn_px = if very_narrow { 6.0 } else { 8.0 };
    let row_gap = if very_narrow { 5.0 } else { 6.0 };

    let open_reader_btn = reader_att.map(|att| {
        let label = reader_button_label(&att);
        let att_key = att.key.clone();
        let tab_title = if !title.is_empty() {
            title.clone()
        } else if !att.title.is_empty() {
            att.title.clone()
        } else {
            "Reader".to_owned()
        };
        let parent_key = item_key.clone();
        let hover_bg = with_alpha(theme.primary, 0.92);

        div()
            .id("ip-action-open-reader")
            .flex()
            .flex_none()
            .h(px(theme.fixed_height(30.)))
            .items_center()
            .justify_center()
            .gap(px(5.))
            .rounded(px(theme.radius_md))
            .px(px(primary_btn_px))
            .bg(theme.primary)
            .shadow(theme.primary_shadow())
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                cx.stop_propagation();
                this.state.update(cx, |s, cx| {
                    s.open_attachment(&att_key, &tab_title, &parent_key, cx);
                });
            }))
            .child(icon(reader_button_icon(&att), 13., theme.primary_foreground))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary_foreground)
                    .whitespace_nowrap()
                    .child(label),
            )
    });

    let cite_btn = {
        let cite_key = item_key.clone();
        let hover_bg = theme.muted;
        div()
            .id("ip-action-cite")
            .flex()
            .flex_none()
            .h(px(theme.fixed_height(30.)))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .px(px(sec_btn_px))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                cx.stop_propagation();
                this.state.update(cx, |s, cx| {
                    s.copy_citation(&cite_key, false, cx);
                });
            }))
            .child(icon("quote", 13., theme.foreground))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child("Cite"),
            )
    };

    let locate_btn = {
        let hover_bg = theme.muted;
        let detail_for_locate = detail.clone();

        div()
            .id("ip-action-locate")
            .flex()
            .flex_none()
            .h(px(theme.fixed_height(30.)))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .px(px(sec_btn_px))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window: &mut Window, cx| {
                    cx.stop_propagation();
                    let detail = detail_for_locate.clone();
                    let pos = point(
                        (ev.position.x - px(16.)).max(px(8.)),
                        ev.position.y + px(14.),
                    );
                    this.state.update(cx, |s, cx| {
                        let items = s.locate_menu_items(Some(&detail));
                        s.open_popup_menu(pos, 240.0, items, cx);
                    });
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(icon("compass", 13., theme.foreground))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child("Locate"),
            )
            .child(icon("chevron-down", 11., theme.muted_foreground))
    };

    let find_fulltext_btn = (!has_pdf).then(|| {
        let find_key = item_key.clone();
        let hover_bg = theme.primary_tint;
        div()
            .id("ip-action-find-fulltext")
            .flex()
            .flex_none()
            .h(px(theme.fixed_height(30.)))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .px(px(sec_btn_px))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.primary_soft)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                cx.stop_propagation();
                this.state.update(cx, |s, cx| {
                    s.find_full_text_for_item(&find_key, cx);
                });
            }))
            .child(icon("download", 13., theme.primary_deep))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.primary_deep)
                    .whitespace_nowrap()
                    .child("Find full text"),
            )
    });

    let more_btn = {
        let more_key = item_key.clone();
        let more_doi = doi.clone();
        let copy_items = item_copy_menu_items(detail);
        let hover_bg = theme.muted;

        div()
            .id("ip-action-more")
            .flex()
            .flex_none()
            .size(px(theme.fixed_height(30.)))
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .tooltip(text_tooltip("More actions"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window: &mut Window, cx| {
                    cx.stop_propagation();
                    let mut menu_items = Vec::new();
                    if is_retrievable_pdf {
                        menu_items.push(PopupMenuItem::Action {
                            label: "Retrieve Metadata for PDF".into(),
                            icon: Some("wand-sparkles".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::RetrieveMetadataForPdf(vec![more_key.clone()]),
                        });
                        menu_items.push(PopupMenuItem::Separator);
                    } else if let Some(ref att_key) = sparse_parent_pdf {
                        menu_items.push(PopupMenuItem::Action {
                            label: "Retrieve Metadata from PDF".into(),
                            icon: Some("wand-sparkles".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::RetrieveMetadataFromChildPdf {
                                parent_key: more_key.clone(),
                                attachment_key: att_key.clone(),
                            },
                        });
                        menu_items.push(PopupMenuItem::Separator);
                    }
                    menu_items.extend([
                        PopupMenuItem::Action {
                            label: "Copy Bibliography".into(),
                            icon: Some("list".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::CopyBibliography(more_key.clone()),
                        },
                        PopupMenuItem::Action {
                            label: "Copy DOI".into(),
                            icon: Some("copy".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: more_doi.is_empty(),
                            action: MenuAction::CopyDoi(more_doi.clone()),
                        },
                        PopupMenuItem::Action {
                            label: "Find Full Text".into(),
                            icon: Some("file-search".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::FindFullText(more_key.clone()),
                        },
                    ]);
                    #[cfg(not(target_arch = "wasm32"))]
                    menu_items.push(PopupMenuItem::Action {
                        label: "Find Reference Updates…".into(),
                        icon: Some("refresh-cw".into()),
                        shortcut: None,
                        checked: false,
                        danger: false,
                        disabled: false,
                        action: MenuAction::FindReferenceUpdates(vec![more_key.clone()]),
                    });
                    if !copy_items.is_empty() {
                        menu_items.push(PopupMenuItem::Separator);
                        menu_items.extend(copy_items.iter().cloned());
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if this.state.read(cx).can_find_pdf_via_library(&more_key) {
                        menu_items.push(PopupMenuItem::Action {
                            label: "Find PDF via library sign-in".into(),
                            icon: Some("shield".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::FindPdfViaLibrary(more_key.clone()),
                        });
                    }
                    menu_items.extend([
                        PopupMenuItem::Separator,
                        PopupMenuItem::Action {
                            label: if is_starred {
                                "Remove Star".into()
                            } else {
                                "Star Item".into()
                            },
                            icon: Some("star".into()),
                            shortcut: None,
                            checked: is_starred,
                            danger: false,
                            disabled: false,
                            action: MenuAction::ToggleStar(more_key.clone()),
                        },
                        PopupMenuItem::Separator,
                        PopupMenuItem::Action {
                            label: "Move to Trash".into(),
                            icon: Some("trash-2".into()),
                            shortcut: None,
                            checked: false,
                            danger: true,
                            disabled: false,
                            action: MenuAction::MoveItemsToTrash(vec![more_key.clone()]),
                        },
                    ]);
                    let pos = point(
                        (ev.position.x - px(212.)).max(px(8.)),
                        ev.position.y + px(12.),
                    );
                    this.state.update(cx, |s, cx| {
                        s.open_popup_menu(pos, 236.0, menu_items, cx);
                    });
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(icon("ellipsis", 14., theme.foreground))
    };

    let action_bounds = Rc::clone(&view.action_row_bounds);
    let mut actions_row = div()
        .mt(px(actions_mt))
        .flex_none()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .flex_row()
        .items_center()
        .gap(px(row_gap))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_children_prepainted(move |bounds, _window, _cx| {
            *action_bounds.borrow_mut() = bounds;
        });

    if let Some(btn) = open_reader_btn {
        actions_row = actions_row.child(btn);
    }
    actions_row = actions_row.child(cite_btn);
    if let Some(find_btn) = find_fulltext_btn {
        actions_row = actions_row.child(locate_btn).child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(row_gap))
                .child(find_btn)
                .child(more_btn),
        );
    } else {
        actions_row = actions_row.child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(row_gap))
                .child(locate_btn)
                .child(more_btn),
        );
    }

    let compact_thumb = (!is_minimal && !is_stage && has_tall_preview).then(|| {
        let thumb_w = if pane_w < 350.0 { 116.0 } else { 136.0 };
        let thumb_h = (h - 86.0).round().clamp(96.0, 154.0);
        (thumb_w, thumb_h)
    });
    let preview_stage = if is_minimal {
        None
    } else {
        render_header_preview_stage(
            view,
            detail,
            &item_key,
            &title,
            compact_thumb,
            is_stage,
            theme,
            cx,
        )
    };

    let fixed_h = !editing_title
        && !view.header_authors_expanded
        && (has_tall_preview || view.header_height_custom);
    let has_min_h = editing_title || view.header_authors_expanded;
    let stage_fill = fixed_h && is_stage && has_tall_preview;
    let compact_fill = fixed_h && !is_stage && has_tall_preview;

    let identity_col = div()
        .flex()
        .flex_col()
        .min_w_0()
        .when(compact_thumb.is_some(), |d| d.flex_1().gap(px(5.)))
        .when(compact_thumb.is_none(), |d| {
            d.flex_none()
                .w_full()
                .gap(px(if is_minimal {
                    3.
                } else if is_stage {
                    4.
                } else {
                    5.
                }))
        })
        .when(show_badge, |d| {
            d.child(div().flex().items_start().child(type_badge))
        })
        .child(title_block)
        .when_some(creators_block, |d, el| d.child(el))
        .when_some(venue_block, |d, el| d.child(el));

    let upper_body = if compact_thumb.is_some() {
        div()
            .flex()
            .flex_row()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_start()
            .gap(px(if very_narrow { 10. } else { 14. }))
            .child(identity_col)
            .when_some(preview_stage, |d, el| d.child(el))
    } else {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .when(stage_fill, |d| d.flex_1().min_h_0())
            .when(!stage_fill, |d| d.flex_none())
            .child(identity_col)
            .when_some(preview_stage, |d, el| d.child(el))
    };

    let header_h_cell = Rc::clone(&view.rendered_header_h);
    let header_h_probe = canvas(
        move |bounds, _window, _app| {
            let bh = f32::from(bounds.size.height);
            if bh >= 1.0 {
                header_h_cell.set(bh);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();

    let inner_col = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .px(px(pad_x))
        .pt(px(pad_top))
        .when(!compact_fill, |d| d.pb(px(pad_bot)))
        .when(stage_fill, |d| d.h(px(h)))
        .when(fixed_h && !has_tall_preview, |d| d.min_h(px(h)))
        .when(
            !fixed_h && has_min_h && (has_tall_preview || view.header_height_custom),
            |d| d.min_h(px(h)),
        )
        .child(upper_body);
    // Beside the small preview the buttons stay in place below the text, and only the text scrolls.
    let (inner_col, pinned_actions) = if compact_fill {
        let row = div().flex_none().w_full().px(px(pad_x)).pb(px(pad_bot)).child(actions_row);
        (inner_col, Some(row))
    } else {
        (inner_col.child(actions_row), None)
    };

    let header_scroll_viewport = div()
        .id("ip-header-scroll")
        .debug_selector(|| "ip-header-scroll".into())
        .flex()
        .flex_col()
        .w_full()
        .when(fixed_h, |d| d.flex_1().min_h_0())
        .when(!fixed_h, |d| d.max_h(px(max_h)))
        .overflow_y_scroll()
        .track_scroll(&view.header_scroll)
        .child(inner_col);

    let header_scrollbar = pane_vertical_scrollbar(
        "ip-header-scrollbar-grab",
        &view.header_scroll,
        Some(Rc::clone(&view.header_scrollbar_bounds)),
        theme.muted_foreground,
        |_, _| {},
        || {},
    );

    let mut root = div()
        .id("ip-header")
        .debug_selector(|| "ip-header".into())
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .bg(theme.item_header_bg())
        .rounded_t(px(theme.radius_panel_inner()))
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.click_top_pane(cx);
        }));

    if fixed_h {
        root = root.h(px(h)).overflow_hidden();
    }

    root.child(header_h_probe)
        .child(header_scroll_viewport)
        .children(pinned_actions)
        .child(header_scrollbar)
}

/// The second click of a double-click. The fourth counts too: the reader may double-click again at once.
pub(crate) fn is_double_click(ev: &gpui::ClickEvent) -> bool {
    ev.click_count() % 2 == 0
}

/// The icon and the tip of the button that switches a preview with `columns` pages in a row.
pub(crate) fn two_pages_button(columns: usize) -> (&'static str, &'static str) {
    if columns > 1 { ("file", "Show one page") } else { ("columns-2", "Show two pages side by side") }
}

/// "3 / 9" for one page, "3–4 / 9" for two.
pub(crate) fn page_label(shown: std::ops::Range<usize>, total: usize) -> String {
    if shown.len() > 1 {
        format!("{}\u{2013}{} / {total}", shown.start + 1, shown.end)
    } else {
        format!("{} / {total}", shown.start + 1)
    }
}

/// The arrows and `label`, the page number, at the bottom of a PDF preview. `can` says which of the two arrows moves it, and
/// `on_step` gets -1 or 1.
pub(crate) fn page_arrows(
    id: impl Into<SharedString>,
    label: String,
    [can_prev, can_next]: [bool; 2],
    is_compact: bool,
    theme: &ThemeTokens,
    on_step: impl Fn(&isize, &mut Window, &mut App) + 'static,
) -> Div {
    let id: SharedString = id.into();
    let (prev_id, next_id) = (id.clone(), id.clone());
    let on_prev = Rc::new(on_step);
    let on_next = Rc::clone(&on_prev);
    let pill_bg = with_alpha(theme.card, 0.95);
    let hover_bg = theme.muted;
    let prev_color = if can_prev {
        theme.foreground
    } else {
        with_alpha(theme.muted_foreground, 0.4)
    };
    let next_color = if can_next {
        theme.foreground
    } else {
        with_alpha(theme.muted_foreground, 0.4)
    };
    let arrow_sz = if is_compact { 18.0 } else { 20.0 };
    let arrow_ic = if is_compact { 11.0 } else { 12.0 };

    div()
        .absolute()
        .bottom(px(if is_compact { 6. } else { 8. }))
        .left_0()
        .right(px(if is_compact { 12. } else { 14. }))
        .flex()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(if is_compact { 1. } else { 2. }))
                .rounded_full()
                .border_1()
                .border_color(theme.border)
                .bg(pill_bg)
                .shadow(theme.sm_shadow())
                .px(px(if is_compact { 3. } else { 4. }))
                .py(px(if is_compact { 1. } else { 2. }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-prev")))
                        .debug_selector(move || format!("{prev_id}-prev"))
                        .flex()
                        .size(px(arrow_sz))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .tooltip(text_tooltip("Previous page"))
                        .when(can_prev, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_prev(&-1, window, cx);
                        })
                        .child(icon("chevron-left", arrow_ic, prev_color)),
                )
                .child(
                    div()
                        .px(px(if is_compact { 4. } else { 6. }))
                        .text_size(px(
                            (if is_compact { 10. } else { 11. })
                                * theme.scale,
                        ))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(label),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-next")))
                        .debug_selector(move || format!("{next_id}-next"))
                        .flex()
                        .size(px(arrow_sz))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .tooltip(text_tooltip("Next page"))
                        .when(can_next, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_next(&1, window, cx);
                        })
                        .child(icon("chevron-right", arrow_ic, next_color)),
                ),
        )
}

fn header_preview_probe(view: &ItemPaneView, cx: &mut Context<ItemPaneView>) -> impl IntoElement {
    let on_preview = Rc::clone(&view.pointer_on_preview);
    preview_pointer_probe(move |over| on_preview.replace(over) != over, cx)
}

/// Tells `set` whether the pointer is over a preview; `set` says whether that is new. A tap on a touch screen comes without a mouse move, so presses count too. The
/// hitbox also counts below the scrollbar, so the buttons stay there, but not below a dialog.
pub(crate) fn preview_pointer_probe<F: Fn(bool) -> bool + 'static>(
    set: F,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement + use<F> {
    let set = Rc::new(set);
    let weak = cx.entity().downgrade();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let tell: Rc<dyn Fn(bool, &mut App)> = Rc::new(move |over, cx| {
                if set(over) {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                }
            });
            window.on_mouse_event({
                let tell = Rc::clone(&tell);
                let hitbox = hitbox.clone();
                move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        tell(hitbox.should_handle_scroll(window), cx);
                    }
                }
            });
            window.on_mouse_event({
                let tell = Rc::clone(&tell);
                move |_: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        tell(hitbox.should_handle_scroll(window), cx);
                    }
                }
            });
            window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    tell(false, cx);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Recessed Astra-style preview stage directly inside the Item Pane top header:
/// * PDF attachment: continuously scrollable page strip starting at the top of page 1, with
///   touchpad/wheel scrolling, a draggable right-edge scrollbar, page-top arrow navigation
///   (`< 1 / N >`), and an expand/collapse toggle; docked beside the title in compact mode
///   (`compact_thumb = Some((w, h))`) and full-width vertical stage when expanded (`is_stage`);
/// * Image attachment: fitted image inside the same recessed stage;
/// * Web Snapshot (no PDF): miniature browser card with the site's favicon, domain & excerpt;
/// * URL or DOI without a PDF/snapshot: compact favicon + domain source preview card;
/// * Nothing attachable or linkable: returns `None` (no empty placeholder box).
#[allow(clippy::too_many_arguments)]
fn render_header_preview_stage(
    view: &ItemPaneView,
    detail: &ItemDetail,
    item_key: &str,
    item_title: &str,
    compact_thumb: Option<(f32, f32)>,
    is_stage: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Option<Stateful<Div>> {
    if let Some(att) = header_preview_attachment(detail) {
        match att.kind {
            AttachmentKind::Pdf => {
                let state = view
                    .attachment_previews
                    .state(&att.key)
                    .cloned()
                    .unwrap_or(PreviewState::Loading);
                let att_key = att.key.clone();
                let tab_title = if !item_title.trim().is_empty() {
                    item_title.to_owned()
                } else if !att.title.trim().is_empty() {
                    att.title.clone()
                } else {
                    "Reader".to_owned()
                };
                let parent_key = item_key.to_owned();
                let expanded = view.header_preview_expanded;
                let is_compact = compact_thumb.is_some();

                match state {
                    PreviewState::Pdf { doc, .. } => {
                        let total_pages = doc.sizes.len().max(1);
                        let stage_w = view.attachment_previews.header_stage_w();
                        let viewport_h = view.header_preview_viewport_h();
                        let lay = HeaderPdfLayout::new(&doc.sizes, view.header_preview_columns(cx), stage_w, viewport_h);
                        let top = scroll_top(&view.header_preview_scroll);
                        let (first, last) = lay.visible_for_mode(top, expanded);
                        let pages = lay.pages_of((first, last));
                        view.attachment_previews.set_header_layout(
                            &att.key,
                            LayoutNote {
                                page_w: lay.sheet_w,
                                first: pages.start,
                                last: pages.end,
                                pages: doc.sizes.len(),
                            },
                        );
                        let row_idx = view.header_preview_row.min(lay.row_count().saturating_sub(1));

                        let mut pages_column = div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .flex_none()
                            .pl(px(lay.pad_left))
                            .pr(px(lay.pad_right))
                            .pt(px(HEADER_PREVIEW_TOP_PAD))
                            .pb(px(lay.bottom_pad))
                            .child(div().w_full().h(px(lay.offsets[first])).flex_none());

                        let new_row = || div().flex().flex_none().items_start().w_full().gap(px(HEADER_PREVIEW_PAGE_GAP));
                        let mut row = new_row();
                        for i in pages {
                            let page_h = lay.page_heights[i];
                            let page_img = view.attachment_previews.header_page_image(&att.key, i);

                            let sheet_inner: AnyElement = if let Some(rendered) = page_img {
                                img(ImageSource::Render(rendered))
                                    .w(px((lay.sheet_w - 2.0).max(1.0)))
                                    .h(px((page_h - 2.0).max(1.0)))
                                    .object_fit(ObjectFit::Fill)
                                    .into_any_element()
                            } else {
                                // Calm Quiet Paper skeleton while the page rasterizes off-thread.
                                div()
                                    .flex()
                                    .flex_col()
                                    .size_full()
                                    .p(px(if is_compact { 8. } else { 14. }))
                                    .gap(px(if is_compact { 5. } else { 8. }))
                                    .child(
                                        div()
                                            .h(px(if is_compact { 7. } else { 10. }))
                                            .w(px(if is_compact { 64. } else { 120. }))
                                            .rounded(px(theme.radius_sm))
                                            .bg(theme.border_soft),
                                    )
                                    .child(
                                        div()
                                            .h(px(if is_compact { 10. } else { 14. }))
                                            .w_full()
                                            .rounded(px(theme.radius_sm))
                                            .bg(theme.muted),
                                    )
                                    .child(
                                        div()
                                            .h(px(6.))
                                            .w_full()
                                            .rounded(px(theme.radius_sm))
                                            .bg(theme.border_soft),
                                    )
                                    .child(
                                        div()
                                            .h(px(6.))
                                            .w(px(if is_compact { 72. } else { 180. }))
                                            .rounded(px(theme.radius_sm))
                                            .bg(theme.border_soft),
                                    )
                                    .into_any_element()
                            };

                            let open_key = att_key.clone();
                            let open_title = tab_title.clone();
                            let open_parent = parent_key.clone();
                            let page_sheet = div()
                                .id(SharedString::from(format!("ip-header-preview-page-{i}")))
                                .debug_selector(move || format!("ip-header-preview-page-{i}"))
                                .flex()
                                .flex_col()
                                .flex_none()
                                .w(px(lay.sheet_w))
                                .h(px(page_h))
                                .overflow_hidden()
                                .rounded(px(if is_compact { theme.radius_sm } else { theme.radius_md }))
                                .border_1()
                                .border_color(with_alpha(theme.border, 0.85))
                                .bg(gpui::rgb(0xFFFFFF))
                                .shadow(theme.sm_shadow())
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                                    cx.stop_propagation();
                                    if !is_double_click(ev) {
                                        return;
                                    }
                                    this.state.update(cx, |s, cx| {
                                        s.open_attachment(
                                            &open_key,
                                            &open_title,
                                            &open_parent,
                                            cx,
                                        );
                                    });
                                }))
                                .child(sheet_inner);

                            row = row.child(page_sheet);
                            let has_next_gap = i + 1 < doc.sizes.len();
                            if (i + 1) % lay.columns == 0 || !has_next_gap {
                                let full = std::mem::replace(&mut row, new_row());
                                pages_column = pages_column
                                    .child(full.when(has_next_gap, |d| d.pb(px(HEADER_PREVIEW_PAGE_GAP))));
                            }
                        }

                        pages_column = pages_column.child(
                            div()
                                .w_full()
                                .flex_none()
                                .h(px(lay.trailing_spacer(last))),
                        );

                        // Measure the actual inner width & height of the preview stage so page
                        // aspect ratios and current-page math stay exact across resizes.
                        let width_bits = Arc::clone(&view.attachment_previews.header_avail_bits);
                        let height_bits = Arc::clone(&view.attachment_previews.header_avail_h_bits);
                        let weak_view = cx.entity().downgrade();
                        let measure = canvas(
                            move |bounds, _window, app| {
                                let w = f32::from(bounds.size.width);
                                let h = f32::from(bounds.size.height);
                                let old_w = f32::from_bits(width_bits.load(Ordering::Relaxed));
                                let old_h = f32::from_bits(height_bits.load(Ordering::Relaxed));
                                let mut changed = false;
                                if w >= 1.0 && (w - old_w).abs() >= 1.0 {
                                    width_bits.store(w.to_bits(), Ordering::Relaxed);
                                    changed = true;
                                }
                                if h >= 1.0 && (h - old_h).abs() >= 1.0 {
                                    height_bits.store(h.to_bits(), Ordering::Relaxed);
                                    changed = true;
                                }
                                if changed {
                                    app.defer(move |app| {
                                        let _ = weak_view.update(app, |_, cx| cx.notify());
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full();

                        let inertia_layer = inertia_listener(&view.header_preview_inertia, {
                            let h = view.header_preview_scroll.clone();
                            move || ScrollEdges::of_handle(&h)
                        });

                        let scroll_jump_pending = Rc::clone(&view.header_preview_jump_pending);
                        let scroll_viewport = div()
                            .id("ip-header-preview-scroll")
                            .debug_selector(|| "ip-header-preview-scroll".into())
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&view.header_preview_scroll)
                            .on_scroll(cx.listener(move |_this, _ev, _window, cx| {
                                scroll_jump_pending.set(false);
                                cx.notify();
                            }))
                            .child(pages_column);

                        let scrollbar = header_preview_scrollbar(
                            &view.header_preview_scroll,
                            &view.header_preview_inertia,
                            Rc::clone(&view.header_preview_jump_pending),
                            Rc::clone(&view.header_preview_scrollbar_bounds),
                            theme.muted_foreground,
                        );

                        let expand_bg = with_alpha(theme.card, 0.94);
                        let expand_hover = theme.card;
                        let expand_sz = if is_compact { 22.0 } else { 26.0 };
                        let show_controls = view.pointer_on_preview.get();
                        let fit_btn = view.row_does_not_fit(row_idx, cx).then(|| {
                            div()
                                .id("ip-header-preview-fit")
                                .debug_selector(|| "ip-header-preview-fit".into())
                                .flex()
                                .size(px(expand_sz))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(theme.border)
                                .bg(expand_bg)
                                .shadow(theme.sm_shadow())
                                .cursor_pointer()
                                .hover(move |s| s.bg(expand_hover))
                                .tooltip(text_tooltip("Fit height to page"))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    cx.stop_propagation();
                                    this.fit_height_to_page(cx);
                                }))
                                .child(icon("fit-height", 12., theme.foreground))
                        });
                        let two_pages_btn = (expanded && !is_compact && total_pages > 1).then(|| {
                            let (glyph, tip) = two_pages_button(lay.columns);
                            div()
                                .id("ip-header-preview-two-pages")
                                .debug_selector(|| "ip-header-preview-two-pages".into())
                                .flex()
                                .size(px(expand_sz))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(theme.border)
                                .bg(expand_bg)
                                .shadow(theme.sm_shadow())
                                .cursor_pointer()
                                .hover(move |s| s.bg(expand_hover))
                                .tooltip(text_tooltip(tip))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_two_page_preview(cx);
                                }))
                                .child(icon(glyph, 12., theme.foreground))
                        });
                        let expand_btn = show_controls.then(|| div()
                            .absolute()
                            .top(px(if is_compact { 5. } else { 8. }))
                            .right(px(if is_compact { 14. } else { 18. }))
                            .flex()
                            .gap(px(4.))
                            .children(fit_btn)
                            .children(two_pages_btn)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .id("ip-header-preview-expand")
                                    .debug_selector(|| "ip-header-preview-expand".into())
                                    .flex()
                                    .size(px(expand_sz))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(theme.radius_md))
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(expand_bg)
                                    .shadow(theme.sm_shadow())
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(expand_hover))
                                    .tooltip(text_tooltip(if expanded {
                                        "Collapse preview"
                                    } else {
                                        "Expand preview"
                                    }))
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        cx.stop_propagation();
                                        if this.header_preview_expanded {
                                            this.collapse_preview(cx);
                                        } else {
                                            this.expand_preview(cx);
                                        }
                                    }))
                                    .child(icon(
                                        if expanded { "minimize-2" } else { "maximize-2" },
                                        if is_compact { 11. } else { 12. },
                                        theme.foreground,
                                    )),
                            ));

                        let pager = (total_pages > 1 && show_controls).then(|| {
                            let at_start = row_idx == 0 && crate::previews::scroll_top(&view.header_preview_scroll) <= 0.5;
                            let shown = lay.pages_of((row_idx, row_idx + 1));
                            page_arrows(
                                "ip-header-preview",
                                page_label(shown, total_pages),
                                [!at_start, row_idx + 1 < lay.row_count()],
                                is_compact,
                                theme,
                                cx.listener(|this, delta: &isize, _, cx| this.step_header_preview_page(*delta, cx)),
                            )
                        });

                        let mut stage = div()
                            .id("ip-header-preview")
                            .debug_selector(|| "ip-header-preview".into())
                            .relative()
                            .overflow_hidden()
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.muted);
                        stage = if let Some((tw, th)) = compact_thumb {
                            stage.w(px(tw)).h(px(th)).flex_none().rounded(px(theme.radius_md))
                        } else {
                            stage
                                .mt(px(8.))
                                .w_full()
                                .flex_1()
                                .min_h(px(108.))
                                .rounded(px(theme.radius_lg))
                        };

                        return Some(
                            stage
                                .child(inertia_layer)
                                .child(measure)
                                .child(header_preview_probe(view, cx))
                                .child(scroll_viewport)
                                .child(scrollbar)
                                .children(expand_btn)
                                .when_some(pager, |d, el| d.child(el)),
                        );
                    }
                    PreviewState::Loading => {
                        let mut box_el = div()
                            .id("ip-header-preview")
                            .debug_selector(|| "ip-header-preview".into())
                            .overflow_hidden()
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.muted)
                            .px(px(if is_compact { 8. } else { 14. }))
                            .pt(px(if is_compact { 8. } else { 10. }));
                        box_el = if let Some((tw, th)) = compact_thumb {
                            box_el.w(px(tw)).h(px(th)).flex_none().rounded(px(theme.radius_md))
                        } else {
                            box_el
                                .mt(px(8.))
                                .w_full()
                                .flex_1()
                                .min_h(px(108.))
                                .rounded(px(theme.radius_lg))
                        };
                        return Some(
                            box_el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .size_full()
                                    .rounded_t(px(theme.radius_md))
                                    .border_1()
                                    .border_color(with_alpha(theme.border, 0.7))
                                    .bg(theme.card)
                                    .p(px(if is_compact { 8. } else { 14. }))
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(10.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child("Loading PDF preview…"),
                                    ),
                            ),
                        );
                    }
                    PreviewState::Card { .. } | PreviewState::Missing => {
                        // Browser WASM or uncached/missing file: compact PDF file card inside header.
                        let open_key = att_key.clone();
                        let open_title = tab_title.clone();
                        let open_parent = parent_key.clone();
                        let subtitle = if matches!(state, PreviewState::Missing) {
                            "File not found on disk".to_owned()
                        } else {
                            att.title.clone()
                        };
                        let hover_bg = with_alpha(theme.muted, 0.9);
                        if let Some((tw, th)) = compact_thumb {
                            return Some(
                                div()
                                    .id("ip-header-preview")
                                    .debug_selector(|| "ip-header-preview".into())
                                    .flex()
                                    .flex_col()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.))
                                    .w(px(tw))
                                    .h(px(th))
                                    .rounded(px(theme.radius_md))
                                    .border_1()
                                    .border_color(theme.border_soft)
                                    .bg(theme.muted)
                                    .p(px(8.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .tooltip(text_tooltip("Double-click to open"))
                                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                                        cx.stop_propagation();
                                        if !is_double_click(ev) {
                                            return;
                                        }
                                        this.state.update(cx, |s, cx| {
                                            s.open_attachment(
                                                &open_key,
                                                &open_title,
                                                &open_parent,
                                                cx,
                                            );
                                        });
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .size(px(30.))
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(theme.radius_md))
                                            .bg(theme.primary_tint)
                                            .child(icon("file-text", 16., theme.primary_deep)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .text_center()
                                            .child("PDF"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .text_size(px(10. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .text_center()
                                            .line_clamp(2)
                                            .text_ellipsis()
                                            .child(subtitle),
                                    ),
                            );
                        }
                        return Some(
                            div()
                                .id("ip-header-preview")
                                .debug_selector(|| "ip-header-preview".into())
                                .mt(px(8.))
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .w_full()
                                .when(!is_stage, |d| d.flex_none())
                                .when(is_stage, |d| d.flex_1().min_h(px(96.)))
                                .rounded(px(theme.radius_lg))
                                .border_1()
                                .border_color(theme.border_soft)
                                .bg(theme.muted)
                                .px(px(11.))
                                .py(px(9.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .tooltip(text_tooltip("Double-click to open"))
                                .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                                    cx.stop_propagation();
                                    if !is_double_click(ev) {
                                        return;
                                    }
                                    this.state.update(cx, |s, cx| {
                                        s.open_attachment(
                                            &open_key,
                                            &open_title,
                                            &open_parent,
                                            cx,
                                        );
                                    });
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .size(px(28.))
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(theme.radius_md))
                                        .bg(theme.primary_tint)
                                        .child(icon("file-text", 15., theme.primary_deep)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(12. * theme.scale))
                                                .line_height(px(17. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .truncate()
                                                .child("PDF Attachment"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11. * theme.scale))
                                                .line_height(px(16. * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                )
                                .child(icon("book-open", 13., theme.muted_foreground)),
                        );
                    }
                    PreviewState::Image { .. } => {}
                }
            }
            AttachmentKind::Image => {
                if let Some(PreviewState::Image { path, .. }) =
                    view.attachment_previews.state(&att.key).cloned()
                {
                    let open_key = att.key.clone();
                    let open_title = if !item_title.trim().is_empty() {
                        item_title.to_owned()
                    } else {
                        att.title.clone()
                    };
                    let open_parent = item_key.to_owned();
                    let expanded = view.header_preview_expanded;
                    let is_compact = compact_thumb.is_some();
                    let expand_bg = with_alpha(theme.card, 0.94);
                    let expand_hover = theme.card;
                    let fallback_fg = theme.muted_foreground;
                    let expand_sz = if is_compact { 22.0 } else { 26.0 };

                    let mut box_el = div()
                        .id("ip-header-preview")
                        .debug_selector(|| "ip-header-preview".into())
                        .relative()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.muted)
                        .p(px(if is_compact { 6. } else { 10. }))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            if !is_double_click(ev) {
                                return;
                            }
                            this.state.update(cx, |s, cx| {
                                s.open_attachment(&open_key, &open_title, &open_parent, cx);
                            });
                        }));
                    box_el = if let Some((tw, th)) = compact_thumb {
                        box_el.w(px(tw)).h(px(th)).flex_none().rounded(px(theme.radius_md))
                    } else {
                        box_el
                            .mt(px(8.))
                            .w_full()
                            .flex_1()
                            .min_h(px(108.))
                            .rounded(px(theme.radius_lg))
                    };

                    let show_controls = view.pointer_on_preview.get();
                    return Some(
                        box_el
                            .child(header_preview_probe(view, cx))
                            .child(
                                img(path)
                                    .size_full()
                                    .object_fit(ObjectFit::Contain)
                                    .with_fallback(move || {
                                        div()
                                            .flex()
                                            .size_full()
                                            .items_center()
                                            .justify_center()
                                            .child(icon("image", 24., fallback_fg))
                                            .into_any_element()
                                    }),
                            )
                            .children(show_controls.then(||
                                div()
                                    .absolute()
                                    .top(px(if is_compact { 5. } else { 8. }))
                                    .right(px(if is_compact { 5. } else { 8. }))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(
                                        div()
                                            .id("ip-header-preview-expand")
                                            .debug_selector(|| "ip-header-preview-expand".into())
                                            .flex()
                                            .size(px(expand_sz))
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(theme.radius_md))
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(expand_bg)
                                            .shadow(theme.sm_shadow())
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(expand_hover))
                                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                                cx.stop_propagation();
                                                if this.header_preview_expanded {
                                                    this.collapse_preview(cx);
                                                } else {
                                                    this.expand_preview(cx);
                                                }
                                            }))
                                            .child(icon(
                                                if expanded { "minimize-2" } else { "maximize-2" },
                                                if is_compact { 11. } else { 12. },
                                                theme.foreground,
                                            )),
                                    ),
                            )),
                    );
                }
            }
            AttachmentKind::Web => {
                // Web snapshot preview card with browser chrome + live site favicon.
                let url = data_str(detail, "url").trim();
                let doi = data_str(detail, "DOI").trim();
                let (host_opt, favicon_path) = view.cached_header_favicon(
                    (!url.is_empty()).then_some(url),
                    (!doi.is_empty()).then_some(doi),
                    cx,
                );
                let domain_label = host_opt
                    .clone()
                    .unwrap_or_else(|| "Saved web page".to_owned());
                let excerpt = {
                    let abs = data_str(detail, "abstractNote").trim();
                    if !abs.is_empty() {
                        abs.to_owned()
                    } else if !url.is_empty() {
                        url.to_owned()
                    } else {
                        att.title.clone()
                    }
                };
                let open_key = att.key.clone();
                let open_title = if !item_title.trim().is_empty() {
                    item_title.to_owned()
                } else {
                    att.title.clone()
                };
                let open_parent = item_key.to_owned();
                let favicon_el =
                    render_header_favicon_badge(favicon_path, "globe", 18.0, 12.0, theme);

                return Some(
                    div()
                        .id("ip-header-preview")
                        .debug_selector(|| "ip-header-preview".into())
                        .mt(px(8.))
                        .w_full()
                        .when(!is_stage, |d| d.flex_none())
                        .when(is_stage, |d| d.flex_1().min_h(px(100.)))
                        .overflow_hidden()
                        .rounded(px(theme.radius_lg))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.muted)
                        .p(px(8.))
                        .cursor_pointer()
                        .tooltip(text_tooltip("Double-click to open the snapshot"))
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            if !is_double_click(ev) {
                                return;
                            }
                            this.state.update(cx, |s, cx| {
                                s.open_attachment(&open_key, &open_title, &open_parent, cx);
                            });
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .overflow_hidden()
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(with_alpha(theme.border, 0.85))
                                .bg(theme.card)
                                .shadow(theme.sm_shadow())
                                // Mini browser chrome bar
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.))
                                        .w_full()
                                        .px(px(10.))
                                        .py(px(5.))
                                        .border_b_1()
                                        .border_color(theme.border_soft)
                                        .bg(with_alpha(theme.muted, 0.5))
                                        .child(favicon_el)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11. * theme.scale))
                                                .line_height(px(16. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .child(domain_label),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .rounded_full()
                                                .bg(theme.primary_tint)
                                                .px(px(7.))
                                                .py(px(1.))
                                                .text_size(px(10. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.primary_deep)
                                                .child("Snapshot"),
                                        ),
                                )
                                // Mini page preview body
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.))
                                        .px(px(10.))
                                        .py(px(7.))
                                        .child(
                                            div()
                                                .font_family(theme.font_title.clone())
                                                .text_size(px(12.5 * theme.scale))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .line_height(px(16. * theme.scale))
                                                .text_color(theme.foreground)
                                                .line_clamp(if is_stage { 2 } else { 1 })
                                                .text_ellipsis()
                                                .child(if item_title.trim().is_empty() {
                                                    att.title.clone()
                                                } else {
                                                    item_title.to_owned()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11. * theme.scale))
                                                .line_height(px(15. * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .line_clamp(if is_stage { 5 } else { 1 })
                                                .text_ellipsis()
                                                .child(excerpt),
                                        ),
                                ),
                        ),
                );
            }
            AttachmentKind::External => {}
        }
    }

    // No PDF / Image / Web Snapshot: when the item has a URL or DOI, show a compact web/source
    // preview card with the site's favicon so every web/DOI item gets visual identity in the header.
    let raw_url = data_str(detail, "url").trim();
    let raw_doi = data_str(detail, "DOI").trim();
    let url_opt = (!raw_url.is_empty()).then_some(raw_url);
    let doi_opt = (!raw_doi.is_empty()).then_some(raw_doi);
    if url_opt.is_none() && doi_opt.is_none() {
        return None;
    }

    let (host_opt, favicon_path) = view.cached_header_favicon(url_opt, doi_opt, cx);
    let open_href = if let Some(u) = url_opt {
        u.to_owned()
    } else if let Some(d) = doi_opt {
        if d.starts_with("http://") || d.starts_with("https://") {
            d.to_owned()
        } else {
            format!("https://doi.org/{d}")
        }
    } else {
        return None;
    };
    let domain_label = host_opt.unwrap_or_else(|| {
        if url_opt.is_some() {
            "Web link".to_owned()
        } else {
            "doi.org".to_owned()
        }
    });
    let subtitle = if let Some(u) = url_opt {
        u.strip_prefix("https://")
            .or_else(|| u.strip_prefix("http://"))
            .unwrap_or(u)
            .to_owned()
    } else {
        let d = doi_opt.unwrap_or("");
        let bare = d
            .strip_prefix("https://doi.org/")
            .or_else(|| d.strip_prefix("http://doi.org/"))
            .or_else(|| d.strip_prefix("doi.org/"))
            .unwrap_or(d);
        format!("doi.org/{bare}")
    };
    let fallback_icon = if url_opt.is_some() {
        "globe"
    } else {
        "book-open"
    };
    let favicon_tile = render_header_favicon_badge(favicon_path, fallback_icon, 26.0, 13.0, theme);
    let hover_bg = with_alpha(theme.card, 0.85);

    Some(
        div()
            .id("ip-header-preview")
            .debug_selector(|| "ip-header-preview".into())
            .mt(px(8.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            .w_full()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.muted)
            .px(px(9.))
            .py(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .tooltip(text_tooltip(format!("Double-click to open {domain_label}")))
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                cx.stop_propagation();
                if !is_double_click(ev) {
                    return;
                }
                let href = open_href.clone();
                this.state.update(cx, |s, cx| {
                    s.open_link(&href, cx);
                });
            }))
            .child(favicon_tile)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .line_height(px(17. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(domain_label),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .line_height(px(16. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .child(icon("external-link", 13., theme.muted_foreground)),
    )
}

const HEADER_SCROLLBAR_STRIP_W: f32 = 12.0;
const HEADER_SCROLLBAR_INSET_Y: f32 = 4.0;
const HEADER_SCROLLBAR_MIN_THUMB: f32 = 24.0;

#[derive(Clone, Copy)]
struct HeaderPreviewThumb {
    start: f32,
    length: f32,
    travel: f32,
    max: f32,
}

impl HeaderPreviewThumb {
    fn new(viewport: f32, track: f32, max: f32, offset: f32) -> Option<Self> {
        if max < 1.0 || viewport <= 1.0 || track <= HEADER_SCROLLBAR_MIN_THUMB {
            return None;
        }
        let length = (track * viewport / (viewport + max)).clamp(HEADER_SCROLLBAR_MIN_THUMB, track);
        let travel = (track - length).max(0.0);
        Some(Self {
            start: travel * (-offset / max).clamp(0.0, 1.0),
            length,
            travel,
            max,
        })
    }

    // Track click centres the thumb on the pointer; thumb press preserves the grabbed offset.
    fn grab(self, pos: f32) -> f32 {
        let relative = (pos - self.start) / self.length;
        if (0.0..=1.0).contains(&relative) {
            relative
        } else {
            0.5
        }
    }

    fn offset(self, pos: f32, grab: f32) -> f32 {
        if self.travel <= 0.0 {
            return 0.0;
        }
        -self.max * ((pos - grab * self.length) / self.travel).clamp(0.0, 1.0)
    }
}

/// How long a scrollbar stays after the last scrolling, and how long it then takes to fade out.
const SCROLLBAR_STAY: Duration = Duration::from_millis(1000);
const SCROLLBAR_FADE: Duration = Duration::from_millis(250);

/// What a scrollbar keeps from one frame to the next.
struct ScrollbarState {
    /// Where on the thumb the pointer holds it.
    grab: Option<f32>,
    /// The system hides scrollbars that are not in use.
    auto_hide: bool,
    /// Where the pane was when it last counted as scrolled.
    offset: f32,
    /// Whether the pointer is on the scrollbar, or drags it.
    held: bool,
    /// The last scrolling, or the last time the pointer was on the scrollbar.
    used: Option<Instant>,
    /// Draws the pane again when the fading starts.
    wake: Option<Task<()>>,
}

impl ScrollbarState {
    /// Notes whether the scrollbar is in use, and returns how visible it is, from 0 to 1. `system_hides` is asked again
    /// each time a scrollbar that was hidden comes back, so that a changed system setting applies without a restart.
    fn opacity(&mut self, offset: f32, held: bool, now: Instant, system_hides: impl FnOnce() -> bool) -> f32 {
        // Slow scrolling moves the pane by less than this in one frame, and adds up.
        let scrolled = (offset - self.offset).abs() > 0.5;
        if scrolled {
            self.offset = offset;
        }
        let was_held = std::mem::replace(&mut self.held, held);
        if (held || scrolled) && !was_held && self.idle(now).is_none_or(|idle| idle >= SCROLLBAR_STAY) {
            self.auto_hide = system_hides();
        }
        if held || was_held || scrolled {
            self.used = Some(now);
        }
        if !self.auto_hide {
            return 1.0;
        }
        self.idle(now).map_or(0.0, |idle| {
            1.0 - (idle.saturating_sub(SCROLLBAR_STAY).as_secs_f32() / SCROLLBAR_FADE.as_secs_f32()).min(1.0)
        })
    }

    fn idle(&self, now: Instant) -> Option<Duration> {
        self.used.map(|used| now.saturating_duration_since(used))
    }
}

/// Draggable right-edge vertical scrollbar overlay for any `ScrollHandle` container.
///
/// Must be added as a child *after* the scroll container inside a `.relative()` parent so
/// `handle.bounds()` and `handle.max_offset()` are freshly populated during prepaint.
/// Hides automatically (and clears `recorded_bounds`) when content fits (`max_offset.y < 1.0`).
/// Where the system hides scrollbars that are not in use, it shows while the pane scrolls or the pointer is on it.
pub(crate) fn pane_vertical_scrollbar(
    state_key: &'static str,
    handle: &ScrollHandle,
    recorded_bounds: Option<Rc<RefCell<Option<Bounds<Pixels>>>>>,
    ink: Hsla,
    on_scroll: impl Fn(&mut Window, &mut App) + 'static,
    on_end: impl Fn() + 'static,
) -> AnyElement {
    let handle = handle.clone();
    let on_scroll: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_scroll);
    let on_end: Rc<dyn Fn()> = Rc::new(on_end);
    canvas(
        move |_, window, _| {
            let bounds = handle.bounds();
            let viewport = f32::from(bounds.size.height);
            let track = (viewport - HEADER_SCROLLBAR_INSET_Y * 2.0).max(0.0);
            let max_y = f32::from(handle.max_offset().y);
            let offset_y = f32::from(handle.offset().y);
            let Some(thumb) = HeaderPreviewThumb::new(viewport, track, max_y, offset_y) else {
                if let Some(ref rec) = recorded_bounds {
                    *rec.borrow_mut() = None;
                }
                return None;
            };
            let strip = Bounds::new(
                point(
                    bounds.origin.x + bounds.size.width - px(HEADER_SCROLLBAR_STRIP_W),
                    bounds.origin.y + px(HEADER_SCROLLBAR_INSET_Y),
                ),
                size(px(HEADER_SCROLLBAR_STRIP_W), px(track)),
            );
            if let Some(ref rec) = recorded_bounds {
                *rec.borrow_mut() = Some(strip);
            }
            let hit = window.insert_hitbox(strip, HitboxBehavior::BlockMouseExceptScroll);
            Some((handle, thumb, hit))
        },
        move |_, state, window, cx| {
            let Some((handle, thumb, hit)) = state else {
                return;
            };
            let view = window.current_view();
            let offset = f32::from(handle.offset().y);
            let drag = window.use_keyed_state((state_key, view), cx, |_, cx| ScrollbarState {
                grab: None,
                auto_hide: cx.should_auto_hide_scrollbars(),
                offset,
                held: false,
                used: None,
                wake: None,
            });
            let dragging = drag.read(cx).grab.is_some();
            let hovered = hit.is_hovered(window);
            let now = cx.background_executor().now();
            let opacity = drag.update(cx, |bar, cx| {
                let opacity = bar.opacity(offset, hovered || dragging, now, || cx.should_auto_hide_scrollbars());
                let left = bar.idle(now).and_then(|idle| SCROLLBAR_STAY.checked_sub(idle));
                bar.wake = left.filter(|_| bar.auto_hide && !bar.held).map(|left| {
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(left).await;
                        cx.update(|cx| cx.notify(view));
                    })
                });
                opacity
            });
            if opacity > 0.0 && opacity < 1.0 {
                window.request_animation_frame();
            }
            let thumb_w = if hovered || dragging { 7.0 } else { 4.5 };
            let alpha = if dragging {
                0.78
            } else if hovered {
                0.58
            } else {
                0.38
            };
            if hovered || dragging {
                window.paint_quad(
                    fill(hit.bounds, with_alpha(ink, 0.07))
                        .corner_radii(px(HEADER_SCROLLBAR_STRIP_W / 2.0)),
                );
            }
            let bar = Bounds::new(
                point(
                    hit.origin.x + px((HEADER_SCROLLBAR_STRIP_W - thumb_w) / 2.0),
                    hit.origin.y + px(thumb.start),
                ),
                size(px(thumb_w), px(thumb.length)),
            );
            window.paint_quad(fill(bar, with_alpha(ink, alpha * opacity)).corner_radii(px(thumb_w / 2.0)));

            let origin_y = hit.origin.y;
            let scroll = move |pos_y: f32, grab: f32| {
                handle.set_offset(point(px(0.0), px(thumb.offset(pos_y, grab))));
            };

            let press = drag.clone();
            let down_hit = hit.clone();
            let down_scroll = scroll.clone();
            let down_on_scroll = Rc::clone(&on_scroll);
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && ev.button == MouseButton::Left
                    && down_hit.is_hovered(window)
                {
                    // A tap on a touch screen comes without a mouse move. On a hidden scrollbar it only shows it.
                    if opacity > 0.0 {
                        let pos = f32::from(ev.position.y - origin_y);
                        let grab = thumb.grab(pos);
                        down_on_scroll(window, cx);
                        press.update(cx, |bar, _| bar.grab = Some(grab));
                        down_scroll(pos, grab);
                    }
                    cx.notify(view);
                    cx.stop_propagation();
                }
            });

            let moving = drag.clone();
            let move_on_scroll = Rc::clone(&on_scroll);
            let move_on_end = Rc::clone(&on_end);
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some(grab) = moving.read(cx).grab {
                    if ev.dragging() {
                        let pos = f32::from(ev.position.y - origin_y);
                        move_on_scroll(window, cx);
                        scroll(pos, grab);
                        cx.stop_propagation();
                    } else {
                        moving.update(cx, |bar, _| bar.grab = None);
                        move_on_end();
                    }
                    cx.notify(view);
                } else if hovered != hit.is_hovered(window) {
                    window.refresh();
                }
            });

            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture
                    && ev.button == MouseButton::Left
                    && drag.read(cx).grab.is_some()
                {
                    drag.update(cx, |bar, _| bar.grab = None);
                    on_end();
                    cx.notify(view);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Draggable right-edge vertical scrollbar for the top header PDF preview.
///
/// Must be added as a child *after* the scroll container so `handle.bounds()` and
/// `handle.max_offset()` are freshly populated during prepaint.
fn header_preview_scrollbar(
    handle: &ScrollHandle,
    inertia: &ScrollInertia,
    jump_pending: Rc<Cell<bool>>,
    recorded_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    ink: Hsla,
) -> AnyElement {
    let inertia = inertia.clone();
    pane_vertical_scrollbar(
        "header-preview-scrollbar-grab",
        handle,
        Some(recorded_bounds),
        ink,
        move |_, _| {
            inertia.cancel();
            jump_pending.set(false);
        },
        || {},
    )
}

/// Crisp rounded favicon badge: renders the cached site PNG when available, falling back cleanly
/// to a vector icon (e.g. `globe` or `book-open`).
fn render_header_favicon_badge(
    favicon_path: Option<std::path::PathBuf>,
    fallback_icon: &'static str,
    box_px: f32,
    icon_px: f32,
    theme: &ThemeTokens,
) -> Div {
    let fg = theme.primary_deep;
    let img_px = (box_px - 6.0).max(12.0);
    let inner: AnyElement = match favicon_path {
        Some(path) => img(path)
            .debug_selector(|| "ip-header-site-icon".into())
            .size(px(img_px))
            .object_fit(ObjectFit::Contain)
            .with_fallback(move || icon(fallback_icon, icon_px, fg).into_any_element())
            .into_any_element(),
        None => icon(fallback_icon, icon_px, fg).into_any_element(),
    };
    div()
        .debug_selector(|| "ip-header-favicon".into())
        .flex()
        .flex_none()
        .size(px(box_px))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .overflow_hidden()
        .child(inner)
}

/// Hover-glow vertical splitter between the top header and the section tab bar.
///
/// Owns the `1px` seam at rest with zero thick center pill/bar, lighting up along the full seam
/// on hover and while dragging in both Dark and Light mode.
pub fn render_header_splitter(
    view: &ItemPaneView,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement {
    let drag_state = Rc::clone(&view.header_splitter_drag);
    let weak_view = cx.entity().downgrade();
    let border_soft = theme.border_soft;
    let border = theme.border;
    let primary = theme.primary;
    let dark = theme.dark;

    let splitter_canvas = canvas(
        move |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hit, window, _cx| {
            let dragging = drag_state.get().is_some();
            let hovered = hit.is_hovered(window);
            let seam_y = bounds.origin.y + px(4.0);

            if dragging {
                let line = Bounds::new(
                    point(bounds.origin.x, seam_y - px(0.5)),
                    size(bounds.size.width, px(2.0)),
                );
                let glow = BoxShadow {
                    color: with_alpha(primary, if dark { 0.55 } else { 0.38 }),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(10.),
                    spread_radius: px(1.),
                    inset: false,
                };
                window.paint_drop_shadows(line, Corners::all(px(0.)), &[glow]);
                window.paint_quad(fill(line, primary));
            } else if hovered {
                let line = Bounds::new(
                    point(bounds.origin.x, seam_y - px(0.25)),
                    size(bounds.size.width, px(1.5)),
                );
                let line_bg = mix_hsla(primary, if dark { 0.72 } else { 0.65 }, border);
                let glow = BoxShadow {
                    color: with_alpha(primary, if dark { 0.42 } else { 0.28 }),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(8.),
                    spread_radius: px(1.),
                    inset: false,
                };
                window.paint_drop_shadows(line, Corners::all(px(0.)), &[glow]);
                window.paint_quad(fill(line, line_bg));
            } else {
                let line = Bounds::new(
                    point(bounds.origin.x, seam_y),
                    size(bounds.size.width, px(1.0)),
                );
                window.paint_quad(fill(line, border_soft));
            }

            let down_drag = Rc::clone(&drag_state);
            let down_hit = hit.clone();
            let down_view = weak_view.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && ev.button == MouseButton::Left
                    && down_hit.is_hovered(window)
                {
                    if ev.click_count >= 2 {
                        down_drag.set(None);
                        let _ = down_view.update(cx, |this, cx| {
                            this.reset_header_height(cx);
                        });
                    } else {
                        let start_y = f32::from(ev.position.y);
                        let _ = down_view.update(cx, |this, cx| {
                            let base_h = if this.header_height_custom
                                || this.selected_has_tall_preview(cx)
                            {
                                this.header_height
                            } else {
                                this.rendered_header_h.get().max(HEADER_MIN_H)
                            };
                            down_drag.set(Some((start_y, base_h)));
                            this.header_splitter_moved.set(false);
                            cx.notify();
                        });
                    }
                    cx.stop_propagation();
                }
            });

            let move_drag = Rc::clone(&drag_state);
            let move_hit = hit.clone();
            let move_view = weak_view.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some((start_y, start_h)) = move_drag.get() {
                    if ev.dragging() {
                        let cur_y = f32::from(ev.position.y);
                        let _ = move_view.update(cx, |this, cx| {
                            if !this.header_splitter_moved.get() && (cur_y - start_y).abs() < 2. {
                                return;
                            }
                            this.header_splitter_moved.set(true);
                            this.set_header_height_from_drag(start_h + (cur_y - start_y), cx);
                        });
                        cx.stop_propagation();
                    } else {
                        move_drag.set(None);
                        let _ = move_view.update(cx, |this, cx| this.save_chosen_header_height(cx));
                    }
                } else if hovered != move_hit.is_hovered(window) {
                    window.refresh();
                }
            });

            let up_drag = Rc::clone(&drag_state);
            let up_view = weak_view.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture
                    && ev.button == MouseButton::Left
                    && up_drag.get().is_some()
                {
                    up_drag.set(None);
                    let _ = up_view.update(cx, |this, cx| this.save_chosen_header_height(cx));
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0();

    div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(1.))
        .child(
            div()
                .id("ip-header-splitter")
                .debug_selector(|| "ip-header-splitter".into())
                .absolute()
                .top(px(-4.))
                .left_0()
                .right_0()
                .h(px(10.))
                .cursor(CursorStyle::ResizeUpDown)
                .child(glow_layer(theme))
                .child(splitter_canvas),
        )
}

pub fn render_section_tabs(
    view: &ItemPaneView,
    detail: &ItemDetail,
    order: &[ItemSection],
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement {
    let active_section = view.state.read(cx).active_itempane_section.clone();
    let show_labels = view.pane_size.get().0 >= TAB_LABELS_MIN_WIDTH * theme.scale;
    let notes_count = detail
        .children
        .iter()
        .filter(|c| c.item_type == "note")
        .count();
    let files_count = detail
        .children
        .iter()
        .filter(|c| c.item_type == "attachment")
        .count();
    let collections_count = detail.collections.len();
    let tags_count = detail.tags.len();
    let related_count = detail.related.as_ref().map(Vec::len).unwrap_or(0);

    let count_for = |id: &str| -> usize {
        match id {
            "notes" => notes_count,
            "attachments" => files_count,
            "collections" => collections_count,
            "tags" => tags_count,
            "related" => related_count,
            _ => 0,
        }
    };

    let visible_tabs: Vec<(&'static str, &'static str, &'static str)> = order
        .iter()
        .filter_map(|s| SECTIONS.iter().copied().find(|(id, _, _)| *id == s.id()))
        .collect();

    *view.rendered_tab_labels.borrow_mut() = visible_tabs
        .iter()
        .map(|&(id, label, _)| (id.to_owned(), show_labels.then(|| label.to_owned())))
        .collect();

    let hover_fg = theme.foreground;
    let hover_bg = with_alpha(theme.foreground, 0.04);

    div()
        .id("ip-section-tabs")
        .debug_selector(|| "ip-section-tabs".into())
        .flex()
        .flex_none()
        .w_full()
        .h(px(40.))
        .when(show_labels, |d| d.px(px(6.)).gap(px(1.)).justify_between())
        .when(!show_labels, |d| d.px(px(5.)).gap(px(0.)))
        .items_center()
        .overflow_hidden()
        .border_b_1()
        .border_color(theme.border_soft)
        .children(visible_tabs.into_iter().map(|(id, label, icon_name)| {
            let active = active_section == id;
            let cnt = count_for(id);
            let has_count = !matches!(id, "info" | "abstract");
            let border_color = if active {
                theme.primary
            } else {
                Hsla::transparent_black()
            };
            let fg = if active {
                theme.primary_deep
            } else {
                theme.muted_foreground
            };
            let tooltip_text = if cnt > 0 {
                format!("{label} ({cnt})")
            } else {
                label.to_owned()
            };

            div()
                .id(SharedString::from(format!("ip-tab-{id}")))
                .debug_selector(move || format!("ip-tab-{id}"))
                .relative()
                .flex()
                .h(px(40.))
                .items_center()
                .justify_center()
                .when(show_labels, |d| d.flex_none().px(px(2.)).gap(px(3.)))
                .when(!show_labels, |d| d.flex_1().min_w_0().gap(px(3.)))
                .cursor_pointer()
                .border_b_2()
                .border_color(border_color)
                .text_color(fg)
                .hover(move |s| s.text_color(hover_fg).bg(hover_bg))
                .when(!show_labels, |d| d.tooltip(text_tooltip(tooltip_text)))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.click_section_tab(id, cx);
                }))
                .child(
                    div()
                        .debug_selector(move || format!("ip-tab-icon-{id}"))
                        .flex_none()
                        .child(icon(icon_name, if show_labels { 13.5 } else { 15. }, fg)),
                )
                .when(show_labels, |tab| {
                    tab.child(
                        div()
                            .debug_selector(move || format!("ip-tab-label-{id}"))
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    )
                })
                // A number never moves the icons: it is drawn to the right of its icon, or has a place of its own after the label.
                .when(cnt > 0 || (show_labels && has_count), |tab| {
                    let number = div()
                        .debug_selector(move || format!("ip-tab-count-{id}"))
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .when(cnt > 0, |d| d.child(cnt.to_string()));
                    if show_labels {
                        tab.child(number.flex_none().min_w(px(13. * theme.scale)))
                    } else {
                        tab.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(gpui::relative(0.5))
                                .ml(px(15. / 2. + 3.))
                                .flex()
                                .items_center()
                                .child(number),
                        )
                    }
                })
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_preview_scrollbar_thumb_geometry_and_clamping() {
        assert!(HeaderPreviewThumb::new(156., 148., 0., 0.).is_none());
        assert!(HeaderPreviewThumb::new(20., 12., 500., 0.).is_none());

        let thumb = HeaderPreviewThumb::new(156., 148., 624., -312.).unwrap();
        assert!((thumb.length - 148. * 156. / 780.).abs() < 0.01);
        assert!((thumb.start - thumb.travel * 0.5).abs() < 0.01);

        // Grabbing on the thumb keeps the current scroll offset unchanged.
        let pos_on_thumb = thumb.start + thumb.length * 0.25;
        let grab = thumb.grab(pos_on_thumb);
        assert!((thumb.offset(pos_on_thumb, grab) - (-312.)).abs() < 0.01);

        // Grabbing outside the thumb centres the thumb on the click point.
        assert_eq!(thumb.grab(0.0), 0.5);

        // Clamps cleanly at top and bottom ends.
        assert_eq!(thumb.offset(-50., grab), 0.0);
        assert_eq!(thumb.offset(500., grab), -624.0);

        // Very long PDF respects MIN_THUMB and reaches the end of the track.
        let long = HeaderPreviewThumb::new(156., 148., 100_000., -100_000.).unwrap();
        assert_eq!(long.length, HEADER_SCROLLBAR_MIN_THUMB);
        assert!((long.start + long.length - 148.).abs() < 0.01);
    }

    #[test]
    fn a_scrollbar_hides_after_use_where_the_system_does_so() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut bar = ScrollbarState { grab: None, auto_hide: true, offset: 0.0, held: false, used: None, wake: None };
        assert_eq!(bar.opacity(0.0, false, at(0), || true), 0.0, "hidden before the first scrolling");
        assert_eq!(bar.opacity(-20.0, false, at(100), || true), 1.0);
        assert_eq!(bar.opacity(-20.0, false, at(1000), || true), 1.0);
        let fading = bar.opacity(-20.0, false, at(1225), || true);
        assert!(fading > 0.0 && fading < 1.0, "{fading}");
        assert_eq!(bar.opacity(-20.0, false, at(1400), || true), 0.0);
        // The pointer on it brings it back, and it stays for as long as the pointer does.
        assert_eq!(bar.opacity(-20.0, true, at(5000), || true), 1.0);
        assert_eq!(bar.opacity(-20.0, true, at(9000), || true), 1.0);
        assert_eq!(bar.opacity(-20.0, false, at(20000), || true), 1.0, "the pointer leaves");
        assert_eq!(bar.opacity(-20.0, false, at(20900), || true), 1.0);
        assert_eq!(bar.opacity(-20.0, false, at(21400), || true), 0.0);
        // Slow scrolling.
        assert_eq!(bar.opacity(-20.4, false, at(22000), || true), 0.0);
        assert_eq!(bar.opacity(-20.8, false, at(22016), || true), 1.0);
        assert_eq!(bar.opacity(-20.8, false, at(24000), || true), 0.0);
        // The person chose "Always" in the system settings.
        assert_eq!(bar.opacity(-40.0, false, at(25000), || false), 1.0);
        assert_eq!(bar.opacity(-40.0, false, at(60000), || false), 1.0);
    }
}
