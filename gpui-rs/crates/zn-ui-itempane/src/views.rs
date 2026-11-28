use gpui::{ClipboardItem, Context, Div, FontWeight, SharedString, div, prelude::*, px};
use zn_ui_state::{ItemDetail, ToastKind};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, icon, item_type_icon};

use crate::ItemPaneView;
use crate::sections::render_note_editor_box;
use crate::util::{data_str, first_note_title};

pub fn render_empty_state(theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .p(px(24.))
        .child(
            div()
                .opacity(0.4)
                .child(icon("file-text", 40., theme.muted_foreground)),
        )
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .text_color(theme.muted_foreground)
                .text_center()
                .child("Select an item to view its details"),
        )
}

pub fn render_multi_select(
    view: &ItemPaneView,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let state = view.state.read(cx);
    let selected_keys = state.selected_keys.clone();
    let count = selected_keys.len();

    let selected_items: Vec<(String, String, String)> = selected_keys
        .iter()
        .map(|k| {
            if let Some(item) = state.items.iter().find(|i| &i.key == k) {
                let title = if item.title.trim().is_empty() {
                    "Untitled".to_owned()
                } else {
                    item.title.clone()
                };
                (k.clone(), item.item_type.clone(), title)
            } else {
                (k.clone(), "document".to_owned(), k.clone())
            }
        })
        .collect();

    let keys_for_cite = selected_keys.clone();
    let keys_for_trash = selected_keys.clone();

    div()
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .pt(px(24.))
                .pb(px(16.))
                .bg(theme.header_tint)
                .rounded_t(px(14.))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(
                    div()
                        .opacity(0.5)
                        .child(icon("files", 36., theme.muted_foreground)),
                )
                .child(
                    div()
                        .text_size(px(15. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(format!("{count} items selected")),
                ),
        )
        .child(
            div()
                .id("ip-multi-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .px(px(20.))
                .py(px(14.))
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child("SELECTED ITEMS"),
                        )
                        .children(selected_items.into_iter().map(|(k, ty, title)| {
                            div()
                                .id(SharedString::from(format!("ip-multi-item-{k}")))
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(px(8.))
                                .rounded(px(6.))
                                .px(px(8.))
                                .py(px(5.))
                                .bg(theme.card)
                                .border_1()
                                .border_color(theme.border_soft)
                                .child(icon(item_type_icon(&ty), 14., theme.muted_foreground))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(12.5 * theme.scale))
                                        .text_color(theme.foreground)
                                        .child(title),
                                )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(8.))
                        .pt(px(12.))
                        .border_t_1()
                        .border_color(theme.border_soft)
                        .child(
                            button(
                                "ip-multi-copy-citations",
                                "Copy Citations",
                                Some("quote"),
                                ButtonVariant::Outline,
                                32.,
                                theme,
                            )
                            .w_full()
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                let state_ref = this.state.read(cx);
                                let mut cites = Vec::new();
                                for key in &keys_for_cite {
                                    if let Some(item) = state_ref.items.iter().find(|i| &i.key == key)
                                    {
                                        let lead = if !item.creators_summary.trim().is_empty() {
                                            item.creators_summary.trim().to_owned()
                                        } else {
                                            item.title.chars().take(28).collect()
                                        };
                                        match item.year {
                                            Some(y) => cites.push(format!("{lead}, {y}")),
                                            None => cites.push(lead),
                                        }
                                    }
                                }
                                let joined = format!("({})", cites.join("; "));
                                cx.write_to_clipboard(ClipboardItem::new_string(joined.clone()));
                                this.state.update(cx, |s, cx| {
                                    s.toast(
                                        format!("Copied {} citations", cites.len()),
                                        Some(joined),
                                        ToastKind::Success,
                                        cx,
                                    );
                                });
                            })),
                        )
                        .child(
                            button(
                                "ip-multi-trash",
                                "Move to Trash",
                                Some("trash-2"),
                                ButtonVariant::Danger,
                                32.,
                                theme,
                            )
                            .w_full()
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.set_items_deleted(&keys_for_trash, true, cx);
                                    s.selected_keys.clear();
                                    s.primary_selected = None;
                                    s.selected_detail = None;
                                    cx.notify();
                                });
                            })),
                        )
                        .child(
                            button(
                                "ip-multi-clear",
                                "Clear Selection",
                                Some("x"),
                                ButtonVariant::Ghost,
                                30.,
                                theme,
                            )
                            .w_full()
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.selected_keys.clear();
                                    s.primary_selected = None;
                                    s.selected_detail = None;
                                    cx.notify();
                                });
                            })),
                        ),
                ),
        )
}

pub fn render_note_pane(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let note_key = data_str(detail, "key").to_owned();
    let note_html = data_str(detail, "note");
    let title = first_note_title(note_html);
    let markdown = zn_notes::html_to_markdown(note_html);

    div()
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(10.))
                .px(px(20.))
                .pt(px(20.))
                .pb(px(16.))
                .bg(theme.header_tint)
                .rounded_t(px(14.))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(
                    div().flex().items_start().child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .rounded_full()
                            .bg(theme.primary_tint)
                            .px(px(10.))
                            .py(px(4.))
                            .child(icon("sticky-note", 14., theme.primary_deep))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child("NOTE"),
                            ),
                    ),
                )
                .child(
                    div()
                        .pl(px(6.))
                        .font_family(theme.font_title.clone())
                        .text_size(px(21. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(27. * theme.scale))
                        .text_color(theme.foreground)
                        .child(title),
                ),
        )
        .child(
            div()
                .id("ip-note-pane-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .p(px(16.))
                .child(render_note_editor_box(
                    view,
                    &note_key,
                    &markdown,
                    false,
                    theme,
                    cx,
                )),
        )
}
