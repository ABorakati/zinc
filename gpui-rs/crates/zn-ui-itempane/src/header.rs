use std::rc::Rc;

use gpui::{
    div, point, prelude::*, px, AnyView, App, Context, CursorStyle, Div, FontWeight,
    HighlightStyle, Hsla, MouseButton, MouseDownEvent, Render, SharedString, StyledText, Window,
};
use zn_ui_state::{ItemDetail, ItemSection, MenuAction, PopupMenuItem, ToastKind};
use zn_ui_theme::bidi::{bidi_isolate, field_direction, Dir};
use zn_ui_theme::{icon, item_type_icon, item_type_label, with_alpha, ThemeTokens};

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
        .size(px(30.))
        .items_center()
        .justify_center()
        .rounded(px(7.))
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
            .rounded(px(6.))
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
) -> Div {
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
        venue_rest.push(raw_date.to_owned());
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
    let locate_open = view.locate_menu_open;

    // Item-type badge pill
    let type_badge = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .bg(theme.primary_tint)
        .px(px(10.))
        .py(px(4.))
        .child(icon(type_icon, 14., theme.primary_deep))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.primary_deep)
                .whitespace_nowrap()
                .child(type_label),
        );

    // Title (click-to-edit)
    let title_block = if editing_title {
        div()
            .mt(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .w_full()
            .child(
                div()
                    .w_full()
                    .rounded(px(6.))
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
                            .h(px(24.))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(5.))
                            .bg(theme.primary)
                            .px(px(10.))
                            .cursor_pointer()
                            .hover({
                                let hover_bg = with_alpha(theme.primary, 0.9);
                                move |s| s.bg(hover_bg)
                            })
                            .on_click(cx.listener(|this, _ev, _window, cx| {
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
                            .h(px(24.))
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(theme.border)
                            .px(px(8.))
                            .cursor_pointer()
                            .hover({
                                let hover_bg = theme.muted;
                                move |s| s.bg(hover_bg)
                            })
                            .on_click(cx.listener(|this, _ev, _window, cx| {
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
            .mt(px(10.))
            .w_full()
            .rounded(px(5.))
            .px(px(6.))
            .py(px(2.))
            .cursor(CursorStyle::IBeam)
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, window, cx| {
                this.begin_field_edit("header:title", current_title.clone(), 17.0, window, cx);
            }))
            .child(
                div()
                    .font_family(theme.font_title.clone())
                    .text_size(px(21. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(27. * theme.scale))
                    .text_color(title_color)
                    .when(title_is_rtl, |d| d.text_right())
                    .child(display_title),
            )
            .into_any_element()
    };

    // Creators line (up to 6 + "+N more" pill that expands/collapses all authors inline)
    let creators_block = if !authors.is_empty() {
        let extra = authors.len().saturating_sub(MAX_HEADER_AUTHORS);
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
                    .id("ip-header-more-creators")
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .px(px(8.))
                    .py(px(1.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .tooltip(text_tooltip(tooltip_text))
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.header_authors_expanded = !this.header_authors_expanded;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .line_height(px(16. * theme.scale))
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(pill_label),
                    ),
            )
        } else {
            None
        };

        Some(
            div()
                .mt(px(10.))
                .px(px(6.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(6.))
                .gap_y(px(4.))
                .w_full()
                .min_w_0()
                .when(authors_rtl, |d| d.justify_end())
                .child(
                    div()
                        .max_w_full()
                        .min_w_0()
                        .text_size(px(13. * theme.scale))
                        .line_height(px(19. * theme.scale))
                        .text_color(theme.secondary_foreground)
                        .when(authors_rtl, |d| d.text_right())
                        .child(authors_display),
                )
                .when_some(more_pill, |row, pill| row.child(pill)),
        )
    } else {
        None
    };

    // Publication / venue line (wraps naturally instead of clipping long journal names)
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
            let prefix = if i > 0 || has_venue { " ·\u{00A0}" } else { "" };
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

        Some(
            div()
                .mt(px(10.))
                .px(px(6.))
                .w_full()
                .min_w_0()
                .text_size(px(13. * theme.scale))
                .line_height(px(19. * theme.scale))
                .text_color(theme.muted_foreground)
                .when(venue_rtl, |d| d.text_right())
                .child(styled),
        )
    } else {
        None
    };

    // Action buttons row (fits on one line at normal pane widths; wraps the last button and "..." together when narrow)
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
            .h(px(30.))
            .items_center()
            .justify_center()
            .gap(px(5.))
            .rounded(px(7.))
            .px(px(9.))
            .bg(theme.primary)
            .shadow(theme.primary_shadow())
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.open_attachment_tab(&att_key, &tab_title, &parent_key, cx);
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
            .h(px(30.))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(7.))
            .px(px(8.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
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
        let hover_bg = if locate_open {
            theme.primary_tint
        } else {
            theme.muted
        };
        let btn_bg = if locate_open {
            theme.primary_soft
        } else {
            theme.background
        };
        let btn_border = if locate_open {
            theme.primary_line
        } else {
            theme.input
        };
        let btn_fg = if locate_open {
            theme.primary_deep
        } else {
            theme.foreground
        };

        div()
            .id("ip-action-locate")
            .flex()
            .flex_none()
            .h(px(30.))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(7.))
            .px(px(8.))
            .border_1()
            .border_color(btn_border)
            .bg(btn_bg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.locate_menu_open = !this.locate_menu_open;
                cx.notify();
            }))
            .child(icon("compass", 13., btn_fg))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(btn_fg)
                    .whitespace_nowrap()
                    .child("Locate"),
            )
            .child(icon(
                if locate_open {
                    "chevron-up"
                } else {
                    "chevron-down"
                },
                11.,
                theme.muted_foreground,
            ))
    };

    let find_fulltext_btn = (!has_pdf).then(|| {
        let find_key = item_key.clone();
        let hover_bg = theme.primary_tint;
        div()
            .id("ip-action-find-fulltext")
            .flex()
            .flex_none()
            .h(px(30.))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(7.))
            .px(px(8.))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.primary_soft)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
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
            .size(px(30.))
            .items_center()
            .justify_center()
            .rounded(px(7.))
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
            .child(icon("ellipsis", 14., theme.foreground))
    };

    let action_bounds = Rc::clone(&view.action_row_bounds);
    let mut actions_row = div()
        .mt(px(14.))
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .flex_row()
        .items_center()
        .gap(px(6.))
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
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(find_btn)
                .child(more_btn),
        );
    } else {
        actions_row = actions_row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(locate_btn)
                .child(more_btn),
        );
    }

    // Inline Locate dropdown: View Online, Library Lookup, Search Google Scholar, Show File, then
    // the engines chosen in Settings (the old app's Locate menu).
    let locate_panel = if locate_open {
        let (entries, engines_from) = view.state.read(cx).locate_entries_for(detail);

        let mut panel = div()
            .mt(px(8.))
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .p(px(4.))
            .gap(px(2.));

        for (idx, entry) in entries.into_iter().enumerate() {
            if idx == engines_from && idx > 0 {
                panel = panel.child(
                    div()
                        .flex_none()
                        .my(px(3.))
                        .h(px(1.))
                        .w_full()
                        .bg(theme.border_soft),
                );
            }
            let target = entry.target.clone();
            let enabled = target.is_some();
            let hover_bg = theme.accent;
            let row_fg = if enabled {
                theme.foreground
            } else {
                with_alpha(theme.muted_foreground, 0.55)
            };
            let ic_fg = if enabled {
                theme.primary_deep
            } else {
                with_alpha(theme.muted_foreground, 0.45)
            };
            let eng_label = entry.label.clone();

            let mut row = div()
                .id(SharedString::from(format!("ip-locate-{idx}")))
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .h(px(28.))
                .rounded(px(5.))
                .px(px(8.))
                .gap(px(8.))
                .child(icon(entry.icon, 13., ic_fg))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(12. * theme.scale))
                        .text_color(row_fg)
                        .child(entry.label.clone()),
                )
                .when_some(entry.hint.clone(), |d, h| {
                    d.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(px(10.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(h),
                    )
                });

            if let Some(target) = target {
                row = row
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.locate_menu_open = false;
                        let target = target.clone();
                        let label = eng_label.clone();
                        this.state.update(cx, |s, cx| match target {
                            zn_ui_state::locate::LocateTarget::Url(url) => {
                                if s.open_link(&url, cx) {
                                    s.toast(
                                        format!("Opened in {label}"),
                                        Some(url),
                                        ToastKind::Info,
                                        cx,
                                    );
                                }
                            }
                            zn_ui_state::locate::LocateTarget::ShowFile(key) => {
                                s.run_menu_action(MenuAction::ShowAttachmentFile(vec![key]), cx);
                            }
                        });
                        cx.notify();
                    }));
            }

            panel = panel.child(row);
        }

        Some(panel)
    } else {
        None
    };

    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .px(px(20.))
        .pt(px(20.))
        .pb(px(16.))
        .bg(theme.item_header_bg())
        .rounded_t(px(zn_ui_theme::CARD_INNER_RADIUS))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(div().flex().items_start().child(type_badge))
        .child(title_block)
        .when_some(creators_block, |d, el| d.child(el))
        .when_some(venue_block, |d, el| d.child(el))
        .child(actions_row)
        .when_some(locate_panel, |d, el| d.child(el))
}

pub fn render_section_tabs(
    view: &ItemPaneView,
    detail: &ItemDetail,
    order: &[ItemSection],
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement {
    let active_section = view.state.read(cx).active_itempane_section.clone();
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

    div()
        .id("ip-section-tabs")
        .flex()
        .flex_none()
        .w_full()
        .h(px(38.))
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .justify_between()
        .overflow_x_scroll()
        .border_b_1()
        .border_color(theme.border_soft)
        .children(order.iter().filter_map(|s| SECTIONS.iter().find(|(id, _, _)| *id == s.id())).map(|&(id, label, icon_name)| {
            let active = active_section == id;
            let cnt = count_for(id);
            let border_color = if active {
                theme.foreground
            } else {
                Hsla::transparent_black()
            };
            let fg = if active {
                theme.foreground
            } else {
                theme.muted_foreground
            };

            div()
                .id(SharedString::from(format!("ip-tab-{id}")))
                .flex()
                .flex_none()
                .h(px(38.))
                .px(px(2.))
                .items_center()
                .cursor_pointer()
                .border_b_2()
                .border_color(border_color)
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.jump_to_section(id, cx);
                }))
                .child(icon(icon_name, 14., fg))
                .when(active, |tab| {
                    tab.child(
                        div()
                            .ml(px(5.))
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(label),
                    )
                })
                .when(cnt > 0, |tab| {
                    tab.child(
                        div()
                            .ml(px(3.))
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(cnt.to_string()),
                    )
                })
        }))
}
