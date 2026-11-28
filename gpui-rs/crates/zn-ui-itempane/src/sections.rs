use std::ops::Range;

use gpui::{
    AnyElement, ClipboardItem, Context, CursorStyle, Div, ElementId, FontStyle, FontWeight,
    HighlightStyle, Hsla, SharedString, Stateful, StyledText, div, prelude::*, px,
};
use zn_ui_state::{
    ChildSummary, ItemDetail, ItemTag, LibraryView, PluginSectionDef, RelatedItem, ToastKind,
};
use zn_ui_theme::{
    ThemeTokens, collection_folder_color, count_badge, icon, icon_button, item_type_icon,
    item_type_label, parse_hex_color, with_alpha,
};

use crate::util::{
    attachment_icon_and_color, citation_key_of, collection_path, data_str, extract_creators,
    first_note_title, fmt_timestamp,
};
use crate::{ItemPaneView, NoteFormatAction, NoteViewMode};

const INFO_FIELDS: &[(&str, &str, Option<&str>)] = &[
    ("title", "Title", Some("type")),
    ("publicationTitle", "Publication", Some("book-open")),
    ("volume", "Volume", Some("list-ordered")),
    ("issue", "Issue", Some("list-ordered")),
    ("pages", "Pages", Some("file-text")),
    ("date", "Date", Some("calendar")),
    ("DOI", "DOI", Some("link-2")),
    ("url", "URL", Some("globe")),
    ("publisher", "Publisher", None),
    ("ISBN", "ISBN", None),
    ("language", "Language", None),
    ("citationKey", "Citation Key", None),
    ("extra", "Extra", None),
];

const COLLAPSE_CREATORS_AT: usize = 10;
const SHOW_CREATORS_WHEN_COLLAPSED: usize = 5;

#[allow(clippy::too_many_arguments)]
fn render_section_frame(
    view: &ItemPaneView,
    id: &'static str,
    title: &str,
    icon_name: &str,
    count: Option<i64>,
    first: bool,
    right_action: Option<AnyElement>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
    body: impl FnOnce(&mut Context<ItemPaneView>) -> Div,
) -> Div {
    let collapsed = view.state.read(cx).collapsed_itempane_sections.contains(id);
    let chevron = if collapsed {
        "chevron-right"
    } else {
        "chevron-down"
    };
    let head_bg = with_alpha(theme.foreground, 0.03);
    let head_hover = with_alpha(theme.foreground, 0.055);

    let mut head_row = div()
        .flex()
        .flex_none()
        .h(px(36.))
        .w_full()
        .items_center()
        .gap(px(6.))
        .px(px(20.))
        .bg(head_bg)
        .child(
            div()
                .id(SharedString::from(format!("ip-sec-toggle-{id}")))
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |s| s.bg(head_hover))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.update(cx, |s, cx| {
                        if s.collapsed_itempane_sections.contains(id) {
                            s.collapsed_itempane_sections.remove(id);
                        } else {
                            s.collapsed_itempane_sections.insert(id.to_owned());
                        }
                        cx.notify();
                    });
                }))
                .child(icon(chevron, 12., theme.muted_foreground))
                .child(icon(icon_name, 14., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(title.to_uppercase()),
                )
                .when_some(count.filter(|&c| c > 0), |d, c| d.child(count_badge(c, theme))),
        );

    if let Some(action) = right_action {
        head_row = head_row.child(div().flex().flex_none().items_center().child(action));
    }

    let body_el = if collapsed {
        None
    } else {
        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .px(px(20.))
                .pt(px(6.))
                .pb(px(14.))
                .gap(px(4.))
                .child(body(cx)),
        )
    };

    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .when(!first, |d| d.border_t_1().border_color(theme.border_soft))
        .child(head_row)
        .when_some(body_el, |d, el| d.child(el))
}

fn render_small_action_btn(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: &str,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = theme.accent;
    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(24.))
        .items_center()
        .gap(px(4.))
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .px(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(icon(icon_name, 12., theme.foreground))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(label.to_owned()),
        )
}

fn render_empty_hint(text: &str, theme: &ThemeTokens) -> Div {
    div()
        .px(px(6.))
        .py(px(4.))
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text.to_owned())
}

fn render_meta_row(
    label: &str,
    icon_name: Option<&str>,
    value_el: AnyElement,
    theme: &ThemeTokens,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap_x(px(12.))
        .py(px(2.))
        .w_full()
        .child(
            div()
                .w(px(104.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .pt(px(4.))
                .overflow_hidden()
                .when_some(icon_name, |d, ic| {
                    d.child(icon(ic, 12., theme.muted_foreground))
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(label.to_owned()),
                ),
        )
        .child(div().flex_1().min_w_0().child(value_el))
}

// ---------------------------------------------------------------------------
// 1. Details (Info)
// ---------------------------------------------------------------------------

pub fn render_info_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let item_key = data_str(detail, "key").to_owned();
    let (editing_field, citekey, plugin_sections) = {
        let st = view.state.read(cx);
        let ck = st.compute_citekey(detail);
        let secs: Vec<PluginSectionDef> = st
            .plugins
            .sections
            .iter()
            .filter(|sec| {
                st.plugins
                    .plugins
                    .iter()
                    .find(|p| p.id == sec.plugin_id)
                    .map_or(true, |p| p.enabled)
            })
            .cloned()
            .collect();
        (st.editing_field.clone(), ck, secs)
    };
    let is_citekey_pinned = data_str(detail, "extra")
        .lines()
        .any(|l| l.trim_start().starts_with("Citation Key:"));
    let item_type_str = item_type_label(data_str(detail, "itemType"));
    let creators = extract_creators(detail);
    let expanded_creators = view.expanded_creators;

    let plugin_header_badge = if !plugin_sections.is_empty() {
        let n = plugin_sections.len();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .px(px(7.))
                .py(px(1.))
                .child(icon("puzzle", 11., theme.primary_deep))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(if n == 1 {
                            "1 plugin".to_owned()
                        } else {
                            format!("{n} plugins")
                        }),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    render_section_frame(
        view,
        "info",
        "Info",
        "info",
        None,
        true,
        plugin_header_badge,
        theme,
        cx,
        |cx| {
            let mut col = div().flex().flex_col().w_full().gap(px(2.));

            // Item Type row
            col = col.child(render_meta_row(
                "Item Type",
                None,
                div()
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(13. * theme.scale))
                    .line_height(px(18. * theme.scale))
                    .text_color(theme.foreground)
                    .child(item_type_str)
                    .into_any_element(),
                theme,
            ));

            // Better BibTeX Citekey chip row (computed/pinned + Copy + Pin)
            {
                let ck_copy = citekey.clone();
                let key_pin = item_key.clone();
                let hover_bg = theme.accent;
                let pin_bg = if is_citekey_pinned {
                    theme.primary_soft
                } else {
                    theme.background
                };
                let pin_border = if is_citekey_pinned {
                    theme.primary_line
                } else {
                    theme.border
                };
                let pin_fg = if is_citekey_pinned {
                    theme.primary_deep
                } else {
                    theme.foreground
                };

                let chip_row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(5.))
                    .px(px(4.))
                    .py(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if is_citekey_pinned {
                                theme.primary_line
                            } else {
                                theme.border_soft
                            })
                            .bg(if is_citekey_pinned {
                                theme.primary_soft
                            } else {
                                theme.muted
                            })
                            .px(px(7.))
                            .py(px(2.))
                            .when(is_citekey_pinned, |d| {
                                d.child(icon("pin", 11., theme.primary_deep))
                            })
                            .child(
                                div()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_citekey_pinned {
                                        theme.primary_deep
                                    } else {
                                        theme.foreground
                                    })
                                    .whitespace_nowrap()
                                    .child(citekey.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id("ip-citekey-copy")
                            .flex()
                            .flex_none()
                            .h(px(22.))
                            .items_center()
                            .gap(px(3.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.background)
                            .px(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(ck_copy.clone()));
                                this.state.update(cx, |s, cx| {
                                    s.toast(
                                        "Copied citekey",
                                        Some(ck_copy.clone()),
                                        ToastKind::Success,
                                        cx,
                                    );
                                });
                            }))
                            .child(icon("copy", 11., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child("Copy"),
                            ),
                    )
                    .child(
                        div()
                            .id("ip-citekey-pin")
                            .flex()
                            .flex_none()
                            .h(px(22.))
                            .items_center()
                            .gap(px(3.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(pin_border)
                            .bg(pin_bg)
                            .px(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.pin_citekey(&key_pin, cx);
                                });
                            }))
                            .child(icon("pin", 11., pin_fg))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(if is_citekey_pinned {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(pin_fg)
                                    .whitespace_nowrap()
                                    .child(if is_citekey_pinned { "Pinned" } else { "Pin" }),
                            ),
                    );

                col = col.child(render_meta_row(
                    "Citekey",
                    Some("key-round"),
                    chip_row.into_any_element(),
                    theme,
                ));
            }

            // Creators list
            if creators.is_empty() {
                col = col.child(render_meta_row(
                    "Author",
                    None,
                    div()
                        .px(px(6.))
                        .py(px(3.))
                        .text_size(px(13. * theme.scale))
                        .text_color(with_alpha(theme.muted_foreground, 0.7))
                        .child("—")
                        .into_any_element(),
                    theme,
                ));
            } else {
                let total = creators.len();
                let limit = if total <= COLLAPSE_CREATORS_AT || expanded_creators {
                    total
                } else {
                    SHOW_CREATORS_WHEN_COLLAPSED
                };
                for c in creators.iter().take(limit) {
                    col = col.child(render_meta_row(
                        &c.label,
                        None,
                        div()
                            .px(px(6.))
                            .py(px(3.))
                            .border_b_1()
                            .border_color(theme.border_soft)
                            .text_size(px(13. * theme.scale))
                            .line_height(px(18. * theme.scale))
                            .text_color(theme.foreground)
                            .child(c.full_name.clone())
                            .into_any_element(),
                        theme,
                    ));
                }
                if total > COLLAPSE_CREATORS_AT {
                    let hidden = total.saturating_sub(limit);
                    let primary = theme.primary;
                    let toggle_label = if hidden > 0 {
                        format!("Show {hidden} more…")
                    } else {
                        "Show fewer".to_owned()
                    };
                    col = col.child(render_meta_row(
                        "",
                        None,
                        div()
                            .id("ip-creators-toggle")
                            .px(px(6.))
                            .py(px(2.))
                            .cursor_pointer()
                            .text_size(px(12. * theme.scale))
                            .text_color(primary)
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.expanded_creators = !this.expanded_creators;
                                cx.notify();
                            }))
                            .child(toggle_label)
                            .into_any_element(),
                        theme,
                    ));
                }
            }

            // Metadata fields (click-to-edit)
            for &(field_key, label, field_icon) in INFO_FIELDS {
                let raw_val = if field_key == "citationKey" {
                    citation_key_of(detail)
                } else if field_key == "publicationTitle" {
                    let v = data_str(detail, "publicationTitle");
                    if !v.is_empty() {
                        v.to_owned()
                    } else {
                        let fallback = data_str(detail, "proceedingsTitle");
                        if !fallback.is_empty() {
                            fallback.to_owned()
                        } else {
                            data_str(detail, "bookTitle").to_owned()
                        }
                    }
                } else {
                    data_str(detail, field_key).to_owned()
                };

                let is_editing = editing_field.as_deref() == Some(field_key);
                let val_el: AnyElement = if is_editing {
                    div()
                        .w_full()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme.ring)
                        .bg(theme.background)
                        .px(px(6.))
                        .py(px(2.))
                        .child(view.field_input.clone())
                        .into_any_element()
                } else {
                    let is_empty = raw_val.is_empty();
                    let display = if is_empty {
                        "—".to_owned()
                    } else {
                        raw_val.clone()
                    };
                    let text_color = if is_empty {
                        with_alpha(theme.muted_foreground, 0.55)
                    } else {
                        theme.foreground
                    };
                    let hover_bg = with_alpha(theme.muted, 0.6);
                    let edit_val = raw_val.clone();

                    div()
                        .id(SharedString::from(format!("ip-field-{field_key}")))
                        .w_full()
                        .min_h(px(24.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .border_b_1()
                        .border_color(theme.border_soft)
                        .cursor(CursorStyle::IBeam)
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, window, cx| {
                            this.begin_field_edit(field_key, edit_val.clone(), 13.0, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .line_height(px(18. * theme.scale))
                                .text_color(text_color)
                                .child(display),
                        )
                        .into_any_element()
                };

                col = col.child(render_meta_row(label, field_icon, val_el, theme));
            }

            // Read-only timestamps: Date Added & Date Modified
            let date_added = fmt_timestamp(data_str(detail, "dateAdded"));
            let date_modified = fmt_timestamp(data_str(detail, "dateModified"));

            col = col.child(render_meta_row(
                "Date Added",
                None,
                div()
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if date_added.is_empty() {
                        "—".to_owned()
                    } else {
                        date_added
                    })
                    .into_any_element(),
                theme,
            ));
            col = col.child(render_meta_row(
                "Date Modified",
                None,
                div()
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if date_modified.is_empty() {
                        "—".to_owned()
                    } else {
                        date_modified
                    })
                    .into_any_element(),
                theme,
            ));

            // Plugin-contributed collapsible sections at the bottom of Info / Details
            if !plugin_sections.is_empty() {
                let mut plugins_wrap = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .mt(px(10.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .gap(px(6.));

                for (idx, psec) in plugin_sections.iter().enumerate() {
                    let collapse_key = format!("plugin:{}:{}", psec.plugin_id, psec.id);
                    let collapsed = view
                        .state
                        .read(cx)
                        .collapsed_itempane_sections
                        .contains(&collapse_key);
                    let chevron = if collapsed {
                        "chevron-right"
                    } else {
                        "chevron-down"
                    };
                    let toggle_key = collapse_key.clone();
                    let head_hover = with_alpha(theme.foreground, 0.05);

                    let mut card = div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.card)
                        .overflow_hidden()
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "ip-plugin-sec-{idx}-{}",
                                    psec.id
                                )))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .w_full()
                                .px(px(10.))
                                .py(px(7.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(head_hover))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    let k = toggle_key.clone();
                                    this.state.update(cx, |s, cx| {
                                        if s.collapsed_itempane_sections.contains(&k) {
                                            s.collapsed_itempane_sections.remove(&k);
                                        } else {
                                            s.collapsed_itempane_sections.insert(k);
                                        }
                                        cx.notify();
                                    });
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(icon(chevron, 12., theme.muted_foreground))
                                        .child(icon("puzzle", 13., theme.primary_deep))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_size(px(12. * theme.scale))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .child(psec.title.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .rounded_full()
                                        .bg(theme.primary_soft)
                                        .px(px(6.))
                                        .py(px(1.))
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary_deep)
                                        .whitespace_nowrap()
                                        .child("Plugin"),
                                ),
                        );

                    if !collapsed {
                        card = card.child(
                            div()
                                .w_full()
                                .border_t_1()
                                .border_color(theme.border_soft)
                                .bg(theme.background)
                                .px(px(10.))
                                .py(px(8.))
                                .child(render_markdown_preview(&psec.body, theme)),
                        );
                    }

                    plugins_wrap = plugins_wrap.child(card);
                }

                col = col.child(plugins_wrap);
            }

            col
        },
    )
}

// ---------------------------------------------------------------------------
// 2. Abstract
// ---------------------------------------------------------------------------

pub fn render_abstract_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let abstract_text = data_str(detail, "abstractNote").to_owned();
    let is_editing = view.state.read(cx).editing_field.as_deref() == Some("abstractNote");

    render_section_frame(
        view,
        "abstract",
        "Abstract",
        "align-left",
        None,
        false,
        None,
        theme,
        cx,
        |cx| {
            if is_editing {
                div()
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
                            .py(px(6.))
                            .child(view.field_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("ip-abs-save")
                                    .flex()
                                    .h(px(24.))
                                    .items_center()
                                    .rounded(px(5.))
                                    .bg(theme.primary)
                                    .px(px(10.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        this.commit_field_edit(cx);
                                    }))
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
                                    .id("ip-abs-cancel")
                                    .flex()
                                    .h(px(24.))
                                    .items_center()
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .px(px(8.))
                                    .cursor_pointer()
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
            } else {
                let is_empty = abstract_text.is_empty();
                let display = if is_empty {
                    "Add abstract…".to_owned()
                } else {
                    abstract_text.clone()
                };
                let fg = if is_empty {
                    with_alpha(theme.muted_foreground, 0.7)
                } else {
                    theme.foreground
                };
                let hover_bg = with_alpha(theme.muted, 0.6);
                let val_for_edit = abstract_text.clone();

                div().w_full().child(
                    div()
                        .id("ip-abstract-block")
                        .w_full()
                        .min_h(px(28.))
                        .rounded(px(5.))
                        .px(px(6.))
                        .py(px(4.))
                        .cursor(CursorStyle::IBeam)
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, window, cx| {
                            this.begin_field_edit(
                                "abstractNote",
                                val_for_edit.clone(),
                                13.0,
                                window,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .line_height(px(19. * theme.scale))
                                .text_color(fg)
                                .child(display),
                        ),
                )
            }
        },
    )
}

// ---------------------------------------------------------------------------
// 3. Notes (with Markdown preview & editor powered by zn-notes)
// ---------------------------------------------------------------------------

/// Renders Markdown (from `zn_notes::html_to_markdown`) into styled GPUI blocks.
pub fn render_markdown_preview(markdown: &str, theme: &ThemeTokens) -> Div {
    let trimmed = markdown.trim();
    if trimmed.is_empty() {
        return div()
            .text_size(px(13. * theme.scale))
            .italic()
            .text_color(theme.muted_foreground)
            .child("Empty note");
    }

    let mut container = div().flex().flex_col().w_full().gap(px(6.));
    let mut in_code_block = false;
    let mut code_lines: Vec<String> = Vec::new();

    for raw_line in trimmed.lines() {
        let line = raw_line.trim_end();
        if line.trim_start().starts_with("```") {
            if in_code_block {
                let block_text = code_lines.join("\n");
                code_lines.clear();
                in_code_block = false;
                container = container.child(
                    div()
                        .w_full()
                        .rounded(px(6.))
                        .bg(theme.muted)
                        .border_1()
                        .border_color(theme.border_soft)
                        .px(px(10.))
                        .py(px(8.))
                        .font_family(theme.font_mono.clone())
                        .text_size(px(12. * theme.scale))
                        .line_height(px(17. * theme.scale))
                        .text_color(theme.foreground)
                        .child(block_text),
                );
            } else {
                in_code_block = true;
            }
            continue;
        }
        if in_code_block {
            code_lines.push(line.to_owned());
            continue;
        }

        let s = line.trim();
        if s.is_empty() {
            continue;
        }

        if s == "---" || s == "***" || s == "___" {
            container = container.child(div().my(px(4.)).h(px(1.)).w_full().bg(theme.border));
            continue;
        }

        if let Some(rest) = s.strip_prefix("### ") {
            container = container.child(
                div()
                    .pt(px(2.))
                    .text_size(px(14. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(20. * theme.scale))
                    .text_color(theme.foreground)
                    .child(render_inline_md(rest, theme)),
            );
        } else if let Some(rest) = s.strip_prefix("## ") {
            container = container.child(
                div()
                    .pt(px(2.))
                    .text_size(px(15.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(21. * theme.scale))
                    .text_color(theme.foreground)
                    .child(render_inline_md(rest, theme)),
            );
        } else if let Some(rest) = s.strip_prefix("# ") {
            container = container.child(
                div()
                    .pt(px(2.))
                    .text_size(px(17.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(23. * theme.scale))
                    .text_color(theme.foreground)
                    .child(render_inline_md(rest, theme)),
            );
        } else if let Some(rest) = s.strip_prefix("> ") {
            container = container.child(
                div()
                    .w_full()
                    .border_l_2()
                    .border_color(theme.primary_line)
                    .pl(px(10.))
                    .py(px(2.))
                    .text_size(px(13. * theme.scale))
                    .line_height(px(19. * theme.scale))
                    .italic()
                    .text_color(theme.secondary_foreground)
                    .child(render_inline_md(rest, theme)),
            );
        } else if let Some(rest) = s.strip_prefix("- [x] ").or_else(|| s.strip_prefix("- [X] ")) {
            container = container.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .pl(px(4.))
                    .child(icon("check", 13., theme.primary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13. * theme.scale))
                            .line_height(px(19. * theme.scale))
                            .line_through()
                            .text_color(theme.muted_foreground)
                            .child(render_inline_md(rest, theme)),
                    ),
            );
        } else if let Some(rest) = s.strip_prefix("- [ ] ") {
            container = container.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .pl(px(4.))
                    .child(icon("square", 13., theme.muted_foreground))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13. * theme.scale))
                            .line_height(px(19. * theme.scale))
                            .text_color(theme.foreground)
                            .child(render_inline_md(rest, theme)),
                    ),
            );
        } else if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
            container = container.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .pl(px(4.))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .line_height(px(19. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("•"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13. * theme.scale))
                            .line_height(px(19. * theme.scale))
                            .text_color(theme.foreground)
                            .child(render_inline_md(rest, theme)),
                    ),
            );
        } else {
            container = container.child(
                div()
                    .text_size(px(13. * theme.scale))
                    .line_height(px(19. * theme.scale))
                    .text_color(theme.foreground)
                    .child(render_inline_md(s, theme)),
            );
        }
    }

    if in_code_block && !code_lines.is_empty() {
        container = container.child(
            div()
                .w_full()
                .rounded(px(6.))
                .bg(theme.muted)
                .px(px(10.))
                .py(px(8.))
                .font_family(theme.font_mono.clone())
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .child(code_lines.join("\n")),
        );
    }

    container
}

/// Parses inline Markdown spans (`**bold**`, `*italic*`, `` `code` ``, `[@citekey]`) into `StyledText`.
fn render_inline_md(src: &str, theme: &ThemeTokens) -> StyledText {
    let mut plain = String::with_capacity(src.len());
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut rest = src;

    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                if end > 0 {
                    let start = plain.len();
                    plain.push_str(&after[..end]);
                    highlights.push((
                        start..plain.len(),
                        HighlightStyle {
                            font_weight: Some(FontWeight::BOLD),
                            ..Default::default()
                        },
                    ));
                    rest = &after[end + 2..];
                    continue;
                }
            }
        }
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                if end > 0 {
                    let start = plain.len();
                    plain.push_str(&after[..end]);
                    highlights.push((
                        start..plain.len(),
                        HighlightStyle {
                            background_color: Some(theme.muted),
                            color: Some(theme.primary_deep),
                            ..Default::default()
                        },
                    ));
                    rest = &after[end + 1..];
                    continue;
                }
            }
        }
        if let Some(after) = rest.strip_prefix('*') {
            if !after.starts_with('*') {
                if let Some(end) = after.find('*') {
                    if end > 0 {
                        let start = plain.len();
                        plain.push_str(&after[..end]);
                        highlights.push((
                            start..plain.len(),
                            HighlightStyle {
                                font_style: Some(FontStyle::Italic),
                                ..Default::default()
                            },
                        ));
                        rest = &after[end + 1..];
                        continue;
                    }
                }
            }
        }
        if let Some(after) = rest.strip_prefix("[@") {
            if let Some(end) = after.find(']') {
                if end > 0 {
                    let start = plain.len();
                    plain.push('[');
                    plain.push('@');
                    plain.push_str(&after[..end]);
                    plain.push(']');
                    highlights.push((
                        start..plain.len(),
                        HighlightStyle {
                            background_color: Some(theme.primary_soft),
                            color: Some(theme.primary_deep),
                            font_weight: Some(FontWeight::MEDIUM),
                            ..Default::default()
                        },
                    ));
                    rest = &after[end + 1..];
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        plain.push(ch);
        rest = &rest[ch.len_utf8()..];
    }

    if highlights.is_empty() {
        StyledText::new(plain)
    } else {
        StyledText::new(plain).with_highlights(highlights)
    }
}

pub fn render_note_editor_box(
    view: &ItemPaneView,
    note_key: &str,
    markdown: &str,
    show_close: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let view_mode = view.note_view_mode;
    let is_editing = view.is_note_editing();
    let is_split = view_mode == NoteViewMode::SplitPreview;
    let key_for_save = note_key.to_owned();
    let key_for_edit = note_key.to_owned();
    let key_for_split = note_key.to_owned();
    let md_for_edit = markdown.to_owned();
    let md_for_split = markdown.to_owned();

    let cite_token = {
        let st = view.state.read(cx);
        st.selected_detail
            .as_ref()
            .map(|det| format!("[@{}]", st.compute_citekey(det)))
    };

    let mode_toggle = div()
        .flex()
        .items_center()
        .rounded(px(6.))
        .bg(theme.muted)
        .p(px(2.))
        .gap(px(2.))
        .child(
            div()
                .id(SharedString::from(format!("ip-note-mode-edit-{note_key}")))
                .flex()
                .h(px(20.))
                .items_center()
                .gap(px(4.))
                .rounded(px(4.))
                .px(px(7.))
                .cursor_pointer()
                .when(view_mode == NoteViewMode::Edit, |d| d.bg(theme.background))
                .on_click(cx.listener(move |this, _ev, window, cx| {
                    this.open_note_with_mode(
                        &key_for_edit,
                        &md_for_edit,
                        NoteViewMode::Edit,
                        window,
                        cx,
                    );
                }))
                .child(icon(
                    "pencil",
                    11.,
                    if view_mode == NoteViewMode::Edit {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(if view_mode == NoteViewMode::Edit {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child("Edit"),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("ip-note-mode-split-{note_key}")))
                .flex()
                .h(px(20.))
                .items_center()
                .gap(px(4.))
                .rounded(px(4.))
                .px(px(7.))
                .cursor_pointer()
                .when(is_split, |d| d.bg(theme.background))
                .on_click(cx.listener(move |this, _ev, window, cx| {
                    this.open_note_with_mode(
                        &key_for_split,
                        &md_for_split,
                        NoteViewMode::SplitPreview,
                        window,
                        cx,
                    );
                }))
                .child(icon(
                    "columns-2",
                    11.,
                    if is_split {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(if is_split {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child("Split Preview"),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "ip-note-mode-preview-{note_key}"
                )))
                .flex()
                .h(px(20.))
                .items_center()
                .gap(px(4.))
                .rounded(px(4.))
                .px(px(7.))
                .cursor_pointer()
                .when(view_mode == NoteViewMode::Preview, |d| {
                    d.bg(theme.background)
                })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    if this.is_note_editing() {
                        this.save_active_note(cx);
                    }
                    this.note_view_mode = NoteViewMode::Preview;
                    cx.notify();
                }))
                .child(icon(
                    "eye",
                    11.,
                    if view_mode == NoteViewMode::Preview {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(if view_mode == NoteViewMode::Preview {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child("Preview"),
                ),
        );

    let save_btn = if is_editing {
        Some(
            div()
                .id(SharedString::from(format!("ip-note-save-{note_key}")))
                .flex()
                .h(px(22.))
                .items_center()
                .rounded(px(4.))
                .bg(theme.primary)
                .px(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let md = this.note_input.read(cx).text().to_owned();
                    this.state.update(cx, |s, cx| {
                        s.save_note_markdown(&key_for_save, &md, cx);
                    });
                    this.note_view_mode = NoteViewMode::Preview;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_foreground)
                        .child("Save"),
                ),
        )
    } else {
        None
    };

    let close_btn = if show_close {
        let hover_bg = theme.accent;
        Some(
            div()
                .id(SharedString::from(format!("ip-note-close-{note_key}")))
                .flex()
                .h(px(22.))
                .items_center()
                .gap(px(3.))
                .rounded(px(4.))
                .px(px(6.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    if this.is_note_editing() {
                        this.save_active_note(cx);
                    }
                    this.open_note_key = None;
                    this.note_view_mode = NoteViewMode::Preview;
                    this.state.update(cx, |s, cx| {
                        s.editing_note_key = None;
                        cx.notify();
                    });
                }))
                .child(icon("x", 12., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("Close"),
                ),
        )
    } else {
        None
    };

    let toolbar = div()
        .flex()
        .h(px(32.))
        .w_full()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .bg(with_alpha(theme.muted, 0.7))
        .border_b_1()
        .border_color(theme.border)
        .child(mode_toggle)
        .child(div().flex_1())
        .when_some(save_btn, |bar, el| bar.child(el))
        .when_some(close_btn, |bar, el| bar.child(el));

    // Quiet Paper Markdown formatting toolbar (shown in Edit & Split Preview modes)
    let fmt_bar = if is_editing {
        const FMT_BTNS: &[(&str, &str, &str, NoteFormatAction)] = &[
            ("h1", "H1", "heading-1", NoteFormatAction::H1),
            ("h2", "H2", "heading-2", NoteFormatAction::H2),
            ("bold", "Bold", "bold", NoteFormatAction::Bold),
            ("italic", "Italic", "italic", NoteFormatAction::Italic),
            ("list", "List", "list", NoteFormatAction::List),
            ("quote", "Quote", "quote", NoteFormatAction::Quote),
            ("code", "Code", "code", NoteFormatAction::Code),
            ("cite", "Cite", "book-open", NoteFormatAction::Cite),
        ];
        let fmt_hover = with_alpha(theme.foreground, 0.06);
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .gap(px(3.))
            .px(px(8.))
            .py(px(5.))
            .bg(theme.card)
            .border_b_1()
            .border_color(theme.border_soft);

        for &(slug, label, ic, action) in FMT_BTNS {
            let cite = cite_token.clone();
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("ip-note-fmt-{slug}-{note_key}")))
                    .flex()
                    .flex_none()
                    .h(px(22.))
                    .items_center()
                    .gap(px(3.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(fmt_hover))
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        this.apply_note_format(action, cite.clone(), window, cx);
                    }))
                    .child(icon(ic, 11., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }
        Some(bar)
    } else {
        None
    };

    let content = if is_editing {
        let live_md = view.note_input.read(cx).text().to_owned();
        let mut edit_col = div()
            .flex()
            .flex_col()
            .w_full()
            .p(px(10.))
            .gap(px(8.))
            .child(
                div()
                    .w_full()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(theme.ring)
                    .bg(theme.background)
                    .px(px(8.))
                    .py(px(6.))
                    .child(view.note_input.clone()),
            );

        if is_split {
            edit_col = edit_col.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(6.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(icon("eye", 11., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child("LIVE PREVIEW"),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .rounded(px(5.))
                            .bg(theme.card)
                            .border_1()
                            .border_color(theme.border_soft)
                            .p(px(10.))
                            .child(render_markdown_preview(&live_md, theme)),
                    ),
            );
        } else {
            edit_col = edit_col.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        "Markdown supported (# heading, **bold**, *italic*, > quote, `code`) · Enter to save",
                    ),
            );
        }
        edit_col
    } else {
        div()
            .w_full()
            .p(px(12.))
            .child(render_markdown_preview(markdown, theme))
    };

    div()
        .flex()
        .flex_col()
        .w_full()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(toolbar)
        .when_some(fmt_bar, |box_el, bar| box_el.child(bar))
        .child(content)
}

pub fn render_notes_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parent_key = data_str(detail, "key").to_owned();
    let notes: Vec<&ChildSummary> = detail
        .children
        .iter()
        .filter(|c| c.item_type == "note")
        .collect();
    let notes_count = notes.len() as i64;
    let open_note_key = view.open_note_key.clone();

    let add_btn = render_small_action_btn("ip-notes-add-head", "plus", "Add Note", theme)
        .on_click(cx.listener({
            let pk = parent_key.clone();
            move |this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.create_child_note(&pk, cx);
                });
            }
        }))
        .into_any_element();

    render_section_frame(
        view,
        "notes",
        "Notes",
        "sticky-note",
        Some(notes_count),
        false,
        Some(add_btn),
        theme,
        cx,
        |cx| {
            if notes.is_empty() {
                let pk = parent_key.clone();
                return div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(render_empty_hint("No notes", theme))
                    .child(
                        render_small_action_btn("ip-notes-add-empty", "plus", "Add Note", theme)
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.create_child_note(&pk, cx);
                                });
                            })),
                    );
            }

            let mut list = div().flex().flex_col().w_full().gap(px(4.));
            for note in notes {
                let nk = note.key.clone();
                let is_open = open_note_key.as_deref() == Some(nk.as_str());
                let note_html = view.load_note_html(&nk, cx);
                let note_md = zn_notes::html_to_markdown(&note_html);
                let display_title = if !note.title.trim().is_empty() {
                    note.title.clone()
                } else {
                    first_note_title(&note_html)
                };
                let hover_bg = theme.accent;
                let row_bg = if is_open {
                    theme.accent
                } else {
                    Hsla::transparent_black()
                };

                let editor_box = if is_open {
                    Some(
                        div()
                            .mt(px(4.))
                            .mb(px(6.))
                            .w_full()
                            .child(render_note_editor_box(
                                view, &nk, &note_md, true, theme, cx,
                            )),
                    )
                } else {
                    None
                };

                let row = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(
                        div()
                            .id(SharedString::from(format!("ip-note-row-{nk}")))
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(5.))
                            .px(px(6.))
                            .py(px(4.))
                            .bg(row_bg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener({
                                let nk = nk.clone();
                                let md = note_md.clone();
                                move |this, _ev, _window, cx| {
                                    if this.open_note_key.as_deref() == Some(nk.as_str()) {
                                        if this.is_note_editing() {
                                            this.save_active_note(cx);
                                        }
                                        this.open_note_key = None;
                                        this.note_view_mode = NoteViewMode::Preview;
                                    } else {
                                        this.open_note_key = Some(nk.clone());
                                        this.note_view_mode = NoteViewMode::Preview;
                                        this.sync_note_input_text(&nk, &md, cx);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(icon("sticky-note", 15., theme.amber))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(13. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(display_title),
                            )
                            .child(
                                icon_button(
                                    SharedString::from(format!("ip-note-edit-btn-{nk}")),
                                    "pencil",
                                    22.,
                                    13.,
                                    false,
                                    false,
                                    theme,
                                )
                                .on_click(cx.listener({
                                    let nk = nk.clone();
                                    let md = note_md.clone();
                                    move |this, _ev, window, cx| {
                                        cx.stop_propagation();
                                        this.open_note_for_editing(&nk, &md, window, cx);
                                    }
                                })),
                            )
                            .child(
                                icon_button(
                                    SharedString::from(format!("ip-note-trash-btn-{nk}")),
                                    "trash-2",
                                    22.,
                                    13.,
                                    false,
                                    false,
                                    theme,
                                )
                                .on_click(cx.listener({
                                    let nk = nk.clone();
                                    move |this, _ev, _window, cx| {
                                        cx.stop_propagation();
                                        if this.open_note_key.as_deref() == Some(nk.as_str()) {
                                            this.open_note_key = None;
                                            this.note_view_mode = NoteViewMode::Preview;
                                        }
                                        this.state.update(cx, |s, cx| {
                                            s.set_items_deleted(&[nk.clone()], true, cx);
                                        });
                                    }
                                })),
                            ),
                    )
                    .when_some(editor_box, |container, box_el| container.child(box_el));

                list = list.child(row);
            }
            list
        },
    )
}

// ---------------------------------------------------------------------------
// 4. Attachments (Files)
// ---------------------------------------------------------------------------

pub fn render_attachments_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parent_key = data_str(detail, "key").to_owned();
    let parent_title = data_str(detail, "title").to_owned();
    let atts: Vec<&ChildSummary> = detail
        .children
        .iter()
        .filter(|c| c.item_type == "attachment")
        .collect();
    let count = atts.len() as i64;

    let find_btn = render_small_action_btn("ip-att-find", "file-search", "Find Full Text", theme)
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.state.update(cx, |s, cx| {
                s.toast(
                    "Find full text",
                    Some("Looking up open-access PDF via DOI/Unpaywall…".into()),
                    ToastKind::Info,
                    cx,
                );
            });
        }))
        .into_any_element();

    render_section_frame(
        view,
        "attachments",
        "Attachments",
        "paperclip",
        Some(count),
        false,
        Some(find_btn),
        theme,
        cx,
        |cx| {
            if atts.is_empty() {
                return render_empty_hint("No attachments", theme);
            }

            let mut list = div().flex().flex_col().w_full().gap(px(2.));
            for att in atts {
                let (ic_name, ic_color) = attachment_icon_and_color(att, theme.muted_foreground);
                let is_url = att.link_mode.as_deref() == Some("linked_url");
                let missing = !is_url && !att.has_file;
                let att_key = att.key.clone();
                let att_title = if att.title.trim().is_empty() {
                    "Attachment".to_owned()
                } else {
                    att.title.clone()
                };
                let tab_title = if !parent_title.is_empty() {
                    parent_title.clone()
                } else {
                    att_title.clone()
                };
                let pk = parent_key.clone();
                let hover_bg = theme.accent;
                let annot_count = att.annotation_count;

                list = list.child(
                    div()
                        .id(SharedString::from(format!("ip-att-{att_key}")))
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(5.))
                        .px(px(6.))
                        .py(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            if !missing {
                                this.state.update(cx, |s, cx| {
                                    s.open_attachment_tab(&att_key, &tab_title, &pk, cx);
                                });
                            }
                        }))
                        .child(
                            div()
                                .flex_none()
                                .when(missing, |d| d.opacity(0.4))
                                .child(icon(ic_name, 16., ic_color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(13. * theme.scale))
                                .text_color(if missing {
                                    theme.muted_foreground
                                } else {
                                    theme.foreground
                                })
                                .when(missing, |d| d.line_through())
                                .child(att_title),
                        )
                        .when(missing, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .rounded(px(4.))
                                    .bg(theme.warning)
                                    .px(px(5.))
                                    .py(px(1.))
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.warning_foreground)
                                    .whitespace_nowrap()
                                    .child("File missing"),
                            )
                        })
                        .when(annot_count > 0, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(px(3.))
                                    .child(icon(
                                        "message-square-text",
                                        12.,
                                        theme.muted_foreground,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(annot_count.to_string()),
                                    ),
                            )
                        }),
                );
            }
            list
        },
    )
}

// ---------------------------------------------------------------------------
// 5. Collections
// ---------------------------------------------------------------------------

pub fn render_collections_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let (lib_name, all_cols) = {
        let state = view.state.read(cx);
        let name = state
            .libraries
            .iter()
            .find(|l| l.id == state.library_id)
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "My Library".to_owned());
        (name, state.collections.clone())
    };
    let mine = detail.collections.clone();
    let count = mine.len() as i64;

    render_section_frame(
        view,
        "collections",
        "Libraries and Collections",
        "library",
        Some(count),
        false,
        None,
        theme,
        cx,
        |cx| {
            let mut col = div().flex().flex_col().w_full().gap(px(2.));

            // Current library root row
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(6.))
                    .py(px(3.))
                    .child(icon("library", 15., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .text_color(theme.foreground)
                            .child(lib_name),
                    ),
            );

            for ck in mine {
                let path = collection_path(&ck, &all_cols);
                let folder_color = collection_folder_color(&ck, theme.dark);
                let hover_bg = theme.accent;
                let path_len = path.len();
                let ck_click = ck.clone();

                col = col.child(
                    div()
                        .id(SharedString::from(format!("ip-col-{ck}")))
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(5.))
                        .pl(px(20.))
                        .pr(px(6.))
                        .py(px(3.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, cx| {
                                s.set_view(LibraryView::Collection(ck_click.clone()), cx);
                            });
                        }))
                        .child(icon("folder-filled", 15., folder_color))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .overflow_hidden()
                                .children(path.into_iter().enumerate().map(|(i, seg)| {
                                    let is_last = i + 1 == path_len;
                                    div()
                                        .flex()
                                        .items_center()
                                        .when(i > 0, |d| {
                                            d.child(
                                                div()
                                                    .px(px(3.))
                                                    .text_size(px(13. * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child("›"),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(13. * theme.scale))
                                                .text_color(if is_last {
                                                    theme.foreground
                                                } else {
                                                    theme.muted_foreground
                                                })
                                                .whitespace_nowrap()
                                                .child(seg),
                                        )
                                })),
                        ),
                );
            }

            col
        },
    )
}

// ---------------------------------------------------------------------------
// 6. Tags
// ---------------------------------------------------------------------------

fn render_tag_chip(
    item_key: &str,
    tag: &ItemTag,
    hex_color: Option<&str>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parsed_color = hex_color.and_then(parse_hex_color);
    let is_auto = tag.tag_type == 1;

    let fg = if parsed_color.is_some() {
        theme.foreground
    } else if is_auto {
        theme.muted_foreground
    } else {
        theme.secondary_foreground
    };

    let bg = if let Some(c) = parsed_color {
        with_alpha(c, 0.18)
    } else if is_auto {
        Hsla::transparent_black()
    } else {
        theme.secondary
    };

    let border_color = parsed_color
        .map(|c| with_alpha(c, 0.5))
        .or_else(|| is_auto.then_some(theme.input));

    let key_owned = item_key.to_owned();
    let tag_owned = tag.tag.clone();

    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .bg(bg)
        .pl(px(8.))
        .pr(px(3.))
        .py(px(2.))
        .when_some(border_color, |d, bc| d.border_1().border_color(bc))
        .when_some(parsed_color, |d, c| {
            d.child(div().size(px(7.)).flex_none().rounded_full().bg(c))
        })
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(fg)
                .whitespace_nowrap()
                .child(tag.tag.clone()),
        )
        .child(
            icon_button(
                SharedString::from(format!("ip-tag-rm-{}", tag.tag)),
                "x",
                16.,
                11.,
                false,
                false,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.remove_tag_from_item(&key_owned, &tag_owned, cx);
                });
            })),
        )
}

pub fn render_tags_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let item_key = data_str(detail, "key").to_owned();
    let tag_colors = view.state.read(cx).tag_colors.clone();
    let mut tags = detail.tags.clone();
    tags.sort_by(|a, b| a.tag.to_ascii_lowercase().cmp(&b.tag.to_ascii_lowercase()));
    let count = tags.len() as i64;

    render_section_frame(
        view,
        "tags",
        "Tags",
        "tag",
        Some(count),
        false,
        None,
        theme,
        cx,
        |cx| {
            let mut chips = Vec::with_capacity(tags.len());
            for t in &tags {
                let hex = tag_colors.get(&t.tag).map(|tc| tc.color.as_str());
                chips.push(render_tag_chip(&item_key, t, hex, theme, cx));
            }

            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(8.))
                .when(!chips.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.))
                            .w_full()
                            .children(chips),
                    )
                })
                .child(div().w_full().child(view.tag_input.clone()))
        },
    )
}

// ---------------------------------------------------------------------------
// 7. Related
// ---------------------------------------------------------------------------

pub fn render_related_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let related: Vec<RelatedItem> = detail.related.clone().unwrap_or_default();
    let count = related.len() as i64;

    render_section_frame(
        view,
        "related",
        "Related",
        "link-2",
        Some(count),
        false,
        None,
        theme,
        cx,
        |cx| {
            if related.is_empty() {
                return render_empty_hint("No related items", theme);
            }

            let mut list = div().flex().flex_col().w_full().gap(px(2.));
            for rel in related {
                let rel_key = rel.key.clone();
                let title = if rel.title.trim().is_empty() {
                    "Untitled".to_owned()
                } else {
                    rel.title.clone()
                };
                let subtitle = match (rel.creators_summary.trim().is_empty(), rel.year) {
                    (false, Some(y)) => format!("{} · {y}", rel.creators_summary.trim()),
                    (false, None) => rel.creators_summary.trim().to_owned(),
                    (true, Some(y)) => y.to_string(),
                    (true, None) => String::new(),
                };
                let hover_bg = theme.accent;

                list = list.child(
                    div()
                        .id(SharedString::from(format!("ip-rel-{rel_key}")))
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(5.))
                        .px(px(6.))
                        .py(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, cx| {
                                let idx = s
                                    .items
                                    .iter()
                                    .position(|i| i.key == rel_key)
                                    .unwrap_or(0);
                                s.select_item(rel_key.clone(), idx, false, false, cx);
                            });
                        }))
                        .child(icon(
                            item_type_icon(&rel.item_type),
                            15.,
                            theme.muted_foreground,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(13. * theme.scale))
                                .text_color(theme.foreground)
                                .child(title),
                        )
                        .when(!subtitle.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .max_w(px(110.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(subtitle),
                            )
                        }),
                );
            }
            list
        },
    )
}
