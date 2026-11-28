use gpui::{
    App, AppContext, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::{
    AppState, CardDensity, ChildSummary, DragItemsPayload, GroupBy, ItemSummary, LibraryView,
    MenuAction, ToastKind, ViewMode,
};
use zn_ui_theme::{
    ThemeTokens, WhenExt, format_number, icon, item_type_icon, item_type_label, mix_hsla,
    parse_hex_color, with_alpha,
};

use crate::ItemsPaneView;
use crate::drag::{DragGhostView, build_drag_payload};
use crate::groups::{
    DisplayGroup, STAR_TAG, authors_text, child_label, child_look, compute_groups,
    extra_attachments, is_regular, is_starred, needs_full_text, open_label, plural, webpage_of,
};
use crate::menus::item_context_menu;

pub const DEFAULT_CARDS_LIMIT: usize = 400;

pub fn render_cards_view(
    state: &Entity<AppState>,
    focus_handle: &FocusHandle,
    cards_limit: usize,
    pane: Entity<ItemsPaneView>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let st = state.read(cx);

    if st.items.is_empty() {
        let empty_msg = match st.view {
            LibraryView::Publications => "No items in My Publications",
            LibraryView::Trash => "Trash is empty",
            LibraryView::Duplicates => "No duplicate items",
            _ => "No items",
        };
        return div()
            .flex()
            .flex_1()
            .size_full()
            .items_start()
            .justify_center()
            .pt(px(40.))
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(empty_msg),
            )
            .into_any_element();
    }

    let mut list = div()
        .id("items-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .pb(px(10.));

    let mut rendered = 0usize;
    let mut total_visible = 0usize;

    if st.group_by != GroupBy::None {
        let groups = compute_groups(st);
        for (g_idx, group) in groups.iter().enumerate() {
            let collapsed = st.collapsed_groups.contains(&group.key);
            if !collapsed {
                total_visible += group.item_indices.len();
            }
            if rendered >= cards_limit {
                continue;
            }
            list = list.child(render_group_header(state, group, g_idx, collapsed, theme));
            if !collapsed {
                for &idx in &group.item_indices {
                    if rendered >= cards_limit {
                        break;
                    }
                    if let Some(item) = st.items.get(idx) {
                        list = list.child(render_card_with_children(
                            state,
                            st,
                            item,
                            idx,
                            focus_handle,
                            theme,
                        ));
                        rendered += 1;
                    }
                }
            }
        }
    } else {
        total_visible = st.items.len();
        for (idx, item) in st.items.iter().enumerate().take(cards_limit) {
            list = list.child(render_card_with_children(
                state,
                st,
                item,
                idx,
                focus_handle,
                theme,
            ));
            rendered += 1;
        }
    }

    if total_visible > rendered {
        let remaining = total_visible - rendered;
        list = list.child(render_show_more_bar(
            state,
            pane,
            rendered,
            total_visible,
            remaining,
            theme,
        ));
    }

    list.into_any_element()
}

fn render_show_more_bar(
    state: &Entity<AppState>,
    pane: Entity<ItemsPaneView>,
    rendered: usize,
    total_visible: usize,
    remaining: usize,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let hover_bg = theme.accent;
    let pane_more = pane.clone();
    let batch = remaining.min(DEFAULT_CARDS_LIMIT);

    let mut controls = div().flex().items_center().gap(px(8.)).child(
        div()
            .id("cards-show-more-btn")
            .flex()
            .flex_none()
            .h(px(30.))
            .items_center()
            .gap(px(6.))
            .rounded(px(7.))
            .border_1()
            .border_color(with_alpha(theme.primary, 0.30))
            .bg(mix_hsla(theme.primary, 0.08, theme.card))
            .px(px(12.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                pane_more.update(cx, |v, cx| {
                    v.cards_limit = v.cards_limit.saturating_add(DEFAULT_CARDS_LIMIT);
                    cx.notify();
                });
            })
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary)
                    .whitespace_nowrap()
                    .child(format!(
                        "Show {} more ({} remaining)",
                        format_number(batch as i64),
                        format_number(remaining as i64)
                    )),
            ),
    );

    if remaining <= 1200 {
        let pane_all = pane;
        controls = controls.child(
            div()
                .id("cards-show-all-btn")
                .flex()
                .flex_none()
                .h(px(30.))
                .items_center()
                .rounded(px(7.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.card)
                .px(px(10.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    pane_all.update(cx, |v, cx| {
                        v.cards_limit = usize::MAX;
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child("Show all"),
                ),
        );
    } else {
        let state_tbl = state.clone();
        controls = controls.child(
            div()
                .id("cards-switch-table-btn")
                .flex()
                .flex_none()
                .h(px(30.))
                .items_center()
                .gap(px(5.))
                .rounded(px(7.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.card)
                .px(px(10.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_tbl.update(cx, |st, cx| st.set_view_mode(ViewMode::Table, cx));
                })
                .child(icon("table-2", 13., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child("Switch to Classic Table"),
                ),
        );
    }

    div()
        .flex()
        .flex_none()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .px(px(20.))
        .py(px(14.))
        .border_t_1()
        .border_color(with_alpha(theme.border, 0.50))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(format!(
                    "Showing {} of {} items",
                    format_number(rendered as i64),
                    format_number(total_visible as i64)
                )),
        )
        .child(controls)
}

fn render_group_header(
    state: &Entity<AppState>,
    group: &DisplayGroup,
    g_idx: usize,
    collapsed: bool,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let state_c = state.clone();
    let gkey = group.key.clone();

    div()
        .id(("card-group-hdr", g_idx))
        .flex()
        .flex_none()
        .w_full()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(with_alpha(theme.border, 0.60))
        .bg(with_alpha(theme.muted, 0.50))
        .px(px(20.))
        .pt(px(12.))
        .pb(px(6.))
        .cursor_pointer()
        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_c.update(cx, |st, cx| {
                if st.collapsed_groups.contains(&gkey) {
                    st.collapsed_groups.remove(&gkey);
                } else {
                    st.collapsed_groups.insert(gkey.clone());
                }
                cx.notify();
            });
        })
        .child(
            div()
                .font_family(theme.font_title.clone())
                .text_size(px(16.7 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.primary_deep)
                .whitespace_nowrap()
                .child(group.label.clone()),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .rounded_full()
                .bg(with_alpha(theme.primary, 0.10))
                .px(px(8.))
                .py(px(1.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary)
                        .whitespace_nowrap()
                        .child(format_number(group.count)),
                ),
        )
        .child(div().flex_1())
        .child(icon(
            if collapsed {
                "chevron-right"
            } else {
                "chevron-down"
            },
            16.,
            theme.muted_foreground,
        ))
}

fn render_card_with_children(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    index: usize,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let compact = st.card_density == CardDensity::Compact;
    let selected = st.is_selected(&item.key);
    let unread = st.is_unread(item);
    let has_children = (item.attachment_count + item.note_count) > 0;
    let expanded = has_children && st.expanded_items.contains(&item.key);

    let mut wrapper = div()
        .flex()
        .flex_col()
        .w_full()
        .flex_none()
        .child(render_card_row(
            state,
            st,
            item,
            index,
            compact,
            selected,
            unread,
            has_children,
            expanded,
            focus_handle,
            theme,
        ));

    if expanded {
        if let Some(children) = st.item_children.get(&item.key) {
            let count = children.len();
            for (c_idx, child) in children.iter().enumerate() {
                let is_last = c_idx + 1 == count;
                wrapper = wrapper.child(render_card_child_row(
                    state,
                    item,
                    child,
                    index,
                    c_idx,
                    is_last,
                    compact,
                    focus_handle,
                    theme,
                ));
            }
        }
    }

    wrapper
}

#[allow(clippy::too_many_arguments)]
fn render_card_row(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    index: usize,
    compact: bool,
    selected: bool,
    unread: bool,
    has_children: bool,
    expanded: bool,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let key = item.key.clone();
    let title_str = if item.title.trim().is_empty() {
        "(untitled)".to_owned()
    } else {
        item.title.clone()
    };
    let starred = is_starred(item);
    let hover_card_bg = with_alpha(theme.accent, 0.40);
    let hover_btn_bg = with_alpha(theme.foreground, 0.08);

    // Left column: unread dot + item type icon + optional twisty
    let mut left_col = div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(22.))
        .items_center()
        .pt(px(3.));

    if unread {
        left_col = left_col.child(
            div()
                .absolute()
                .top(px(1.))
                .right(px(0.))
                .size(px(7.))
                .rounded_full()
                .bg(theme.primary),
        );
    }

    left_col = left_col.child(icon(
        item_type_icon(&item.item_type),
        if compact { 16. } else { 18. },
        with_alpha(theme.muted_foreground, 0.80),
    ));

    if has_children {
        let state_tw = state.clone();
        let key_tw = key.clone();
        let tw_sz = if compact { 16. } else { 20. };
        left_col = left_col.child(
            div()
                .id(("card-twisty", index))
                .mt(px(if compact { 2. } else { 6. }))
                .flex()
                .flex_none()
                .size(px(tw_sz))
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_btn_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_tw.update(cx, |st, cx| st.toggle_item_children(&key_tw, cx));
                })
                .child(icon(
                    if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    tw_sz - 4.,
                    theme.muted_foreground,
                )),
        );
    }

    // Right column: title + star/ellipsis, tag badges, metadata line, actions row
    let state_more = state.clone();
    let item_more = item.clone();
    let more_btn = div()
        .id(("card-more", index))
        .flex()
        .flex_none()
        .size(px(24.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .opacity(0.45)
        .cursor_pointer()
        .hover(|s| s.opacity(1.0))
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            state_more.update(cx, |st, cx| {
                let menu = item_context_menu(st, &item_more);
                st.open_popup_menu(ev.position(), 236., menu, cx);
            });
        })
        .child(icon("ellipsis", 16., theme.muted_foreground));

    let btn_box_w = 24.0 + if st.show_card_star { 20.0 } else { 0.0 };
    let mut right_btns = div()
        .flex()
        .flex_none()
        .flex_row_reverse()
        .items_start()
        .w(px(btn_box_w))
        .h(px(24.))
        .child(more_btn);

    if st.show_card_star {
        let state_star = state.clone();
        let key_star = key.clone();
        right_btns = right_btns.child(
            div()
                .id(("card-star", index))
                .flex()
                .flex_none()
                .size(px(20.))
                .mt(px(2.))
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .opacity(if starred { 1.0 } else { 0.35 })
                .cursor_pointer()
                .hover(|s| s.opacity(1.0))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_star.update(cx, |st, cx| st.toggle_star(&key_star, cx));
                })
                .child(icon(
                    "star",
                    16.,
                    if starred {
                        theme.amber
                    } else {
                        with_alpha(theme.muted_foreground, 0.60)
                    },
                )),
        );
    }

    let title_row = div()
        .flex()
        .w_full()
        .items_start()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(theme.font_title.clone())
                .text_size(px((if compact { 14.7 } else { 16.2 }) * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .line_height(px((if compact { 20.0 } else { 22.3 }) * theme.scale))
                .text_color(theme.foreground)
                .child(title_str.clone()),
        )
        .child(right_btns);

    let mut right_col = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(title_row);

    // Tag badges row
    if st.show_card_tags {
        let mut badge_list: Vec<(String, Option<Hsla>, usize)> = Vec::new();
        if let Some(ref tags) = item.tags {
            for t in tags {
                if t.tag == STAR_TAG {
                    continue;
                }
                if let Some(tc) = st.tag_colors.get(&t.tag) {
                    badge_list.push((t.tag.clone(), parse_hex_color(&tc.color), tc.position));
                } else {
                    badge_list.push((t.tag.clone(), None, usize::MAX));
                }
            }
        }
        badge_list.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

        if !badge_list.is_empty() {
            let mut tags_row = div().flex().flex_wrap().gap(px(4.)).mt(px(4.));
            for (t_idx, (tag_name, color_opt, _)) in badge_list.into_iter().enumerate() {
                let (bg, border, text_c) = if let Some(c) = color_opt {
                    (
                        with_alpha(c, 0.16),
                        with_alpha(c, 0.38),
                        mix_hsla(c, 0.62, theme.foreground),
                    )
                } else {
                    (theme.muted, theme.border, theme.muted_foreground)
                };
                let state_tag = state.clone();
                let tag_c = tag_name.clone();
                let tag_id: SharedString = format!("card-tag-{index}-{t_idx}").into();
                tags_row = tags_row.child(
                    div()
                        .id(tag_id)
                        .flex()
                        .flex_none()
                        .h(px(20.))
                        .max_w(px(192.))
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .px(px(8.))
                        .cursor_pointer()
                        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            state_tag.update(cx, |st, cx| st.toggle_tag_filter(&tag_c, cx));
                        })
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_c)
                                .truncate()
                                .child(tag_name),
                        ),
                );
            }
            right_col = right_col.child(tags_row);
        }
    }

    // Metadata line: creators · publication (primary/90) · year · item type
    let meta_size = px((if compact { 12. } else { 13. }) * theme.scale);
    let authors = authors_text(item);
    let pub_opt = item
        .publication
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let year_opt = item.year.map(|y| y.to_string());
    let type_lbl = item_type_label(&item.item_type);

    let mut meta_row = div()
        .mt(px(3.))
        .flex()
        .min_w_0()
        .items_baseline()
        .gap_x(px(4.))
        .overflow_hidden();

    let mut had_prev = false;
    if !authors.is_empty() {
        meta_row = meta_row.child(
            div()
                .min_w_0()
                .max_w(px(260.))
                .text_size(meta_size)
                .text_color(theme.muted_foreground)
                .truncate()
                .child(authors),
        );
        had_prev = true;
    }

    if let Some(pub_title) = pub_opt {
        if had_prev {
            meta_row = meta_row.child(meta_sep(meta_size, theme));
        }
        let clipped_pub: String = if pub_title.chars().count() > 38 {
            let mut s: String = pub_title.chars().take(37).collect();
            s.push('…');
            s
        } else {
            pub_title.to_owned()
        };
        meta_row = meta_row.child(
            div()
                .min_w_0()
                .text_size(meta_size)
                .text_color(with_alpha(theme.primary, 0.90))
                .whitespace_nowrap()
                .child(clipped_pub),
        );
        had_prev = true;
    }

    let mut trailing_parts: Vec<String> = Vec::new();
    if let Some(yr) = year_opt {
        trailing_parts.push(yr);
    }
    if !type_lbl.is_empty() {
        trailing_parts.push(type_lbl.to_owned());
    }
    if !trailing_parts.is_empty() {
        if had_prev {
            meta_row = meta_row.child(meta_sep(meta_size, theme));
        }
        meta_row = meta_row.child(
            div()
                .flex_none()
                .text_size(meta_size)
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(trailing_parts.join(" · ")),
        );
    }
    right_col = right_col.child(meta_row);

    // Actions row
    let mut actions_row = div()
        .flex()
        .flex_wrap()
        .gap(px(6.))
        .mt(px(if compact { 4. } else { 8. }));
    let mut has_any_action = false;

    if let Some(ref pa) = item.primary_attachment {
        has_any_action = true;
        let state_open = state.clone();
        let att_key = pa.key.clone();
        let it_key = key.clone();
        let it_title = title_str.clone();
        actions_row = actions_row.child(card_action_btn(
            ("card-open-pdf", index),
            "file-text",
            open_label(&pa.content_type),
            ActionTint::Orange,
            true,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_open.update(cx, |st, cx| {
                    st.open_attachment_tab(&att_key, &it_title, &it_key, cx);
                });
            },
        ));
    }

    if needs_full_text(item) {
        has_any_action = true;
        let state_ft = state.clone();
        let key_ft = key.clone();
        actions_row = actions_row.child(card_action_btn(
            ("card-find-ft", index),
            "download",
            "Find full text",
            ActionTint::Blue,
            true,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_ft.update(cx, |st, cx| {
                    st.run_menu_action(MenuAction::FindFullText(key_ft.clone()), cx);
                });
            },
        ));
    }

    let webpage_opt = webpage_of(item);
    if let Some(url) = webpage_opt.clone() {
        has_any_action = true;
        actions_row = actions_row.child(card_action_btn(
            ("card-open-web", index),
            "external-link",
            "Open webpage",
            ActionTint::Neutral,
            false,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                cx.open_url(&url);
            },
        ));
    }

    if is_regular(item) {
        has_any_action = true;
        let state_cite = state.clone();
        let key_cite = key.clone();
        actions_row = actions_row.child(card_action_btn(
            ("card-cite", index),
            "copy",
            "Cite",
            ActionTint::Neutral,
            false,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_cite.update(cx, |st, cx| st.copy_citation(&key_cite, false, cx));
            },
        ));

        let state_qc = state.clone();
        let key_qc = key.clone();
        actions_row = actions_row.child(card_action_btn(
            ("card-quick-copy", index),
            "clipboard-copy",
            "Quick Copy",
            ActionTint::Neutral,
            false,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_qc.update(cx, |st, cx| {
                    let keys = if st.is_selected(&key_qc) && st.selected_keys.len() > 1 {
                        st.selected_keys.clone()
                    } else {
                        vec![key_qc.clone()]
                    };
                    st.trigger_quick_copy_drag(&keys, cx);
                    let (plain, _) = st.format_quick_copy_payload(&keys, true);
                    if !plain.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(plain.clone()));
                        st.toast(
                            if keys.len() > 1 {
                                format!("Quick Copied {} citations", keys.len())
                            } else {
                                "Quick Copied citation".into()
                            },
                            Some(plain),
                            ToastKind::Success,
                            cx,
                        );
                    }
                });
            },
        ));
    }

    if st.show_card_icons && item.note_count > 0 {
        has_any_action = true;
        let state_notes = state.clone();
        let key_notes = key.clone();
        let label = if compact {
            item.note_count.to_string()
        } else {
            plural(item.note_count, "note")
        };
        actions_row = actions_row.child(count_chip(
            ("card-notes", index),
            "sticky-note",
            label,
            true,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_notes.update(cx, |st, cx| st.toggle_item_children(&key_notes, cx));
            },
        ));
    }

    let extra_atts = extra_attachments(item);
    if st.show_card_icons && extra_atts > 0 {
        has_any_action = true;
        let state_atts = state.clone();
        let key_atts = key.clone();
        actions_row = actions_row.child(count_chip(
            ("card-atts", index),
            "paperclip",
            extra_atts.to_string(),
            false,
            compact,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_atts.update(cx, |st, cx| st.toggle_item_children(&key_atts, cx));
            },
        ));
    }

    if has_any_action {
        right_col = right_col.child(actions_row);
    }

    // Card surface + click / double-click / right-click / drag handlers
    let state_click = state.clone();
    let key_click = key.clone();
    let primary_att = item.primary_attachment.clone();
    let title_dbl = title_str.clone();
    let focus_click = focus_handle.clone();

    let state_ctx = state.clone();
    let item_ctx = item.clone();
    let focus_ctx = focus_handle.clone();

    let drag_payload = build_drag_payload(st, item);
    let state_drag = state.clone();

    let card = div()
        .id(("card-item", index))
        .relative()
        .flex()
        .w_full()
        .items_start()
        .gap(px(12.))
        .px(px(10.))
        .py(px(if compact { 6. } else { 10. }))
        .cursor_pointer()
        .when(selected, |d| {
            d.rounded(px(10.))
                .bg(mix_hsla(theme.primary, 0.07, theme.card))
                .shadow(theme.selected_card_shadow())
        })
        .when(!selected, |d| {
            d.when(!expanded, |d| {
                d.border_b_1().border_color(with_alpha(theme.border, 0.60))
            })
            .hover(move |s| s.bg(hover_card_bg))
        })
        .on_drag(
            drag_payload,
            move |payload: &DragItemsPayload, _pos: Point<Pixels>, window: &mut Window, cx: &mut App| {
                let quick_copy = window.modifiers().shift;
                if quick_copy {
                    let keys = payload.keys.clone();
                    state_drag.update(cx, |st, cx| {
                        st.trigger_quick_copy_drag(&keys, cx);
                    });
                }
                let ghost = DragGhostView::new(payload, quick_copy);
                cx.new(|_| ghost)
            },
        )
        .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            focus_click.focus(window);
            let mods = ev.modifiers();
            let ctrl = mods.control || mods.platform;
            let shift = mods.shift;
            let mut open_url: Option<String> = None;
            state_click.update(cx, |st, cx| {
                st.select_item(key_click.clone(), index, shift, ctrl, cx);
                if ev.click_count() >= 2 && !shift && !ctrl {
                    if let Some(ref pa) = primary_att {
                        st.open_attachment_tab(&pa.key, &title_dbl, &key_click, cx);
                    } else if let Some(ref url) = webpage_opt {
                        open_url = Some(url.clone());
                    }
                }
            });
            if let Some(url) = open_url {
                cx.open_url(&url);
            }
        })
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                focus_ctx.focus(window);
                state_ctx.update(cx, |st, cx| {
                    if !st.is_selected(&item_ctx.key) {
                        st.select_item(item_ctx.key.clone(), index, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 236., menu, cx);
                });
            },
        )
        .child(left_col)
        .child(right_col);

    div().flex().flex_col().w_full().px(px(10.)).child(card)
}

#[allow(clippy::too_many_arguments)]
fn render_card_child_row(
    state: &Entity<AppState>,
    parent: &ItemSummary,
    child: &ChildSummary,
    parent_index: usize,
    child_index: usize,
    is_last: bool,
    compact: bool,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let (ic_name, ic_color) = child_look(child, theme);
    let label = child_label(child);
    let ann_count = child.annotation_count;
    let hover_bg = with_alpha(theme.accent, 0.40);

    let state_c = state.clone();
    let child_key = child.key.clone();
    let child_type = child.item_type.clone();
    let child_title = label.clone();
    let parent_key = parent.key.clone();
    let focus_c = focus_handle.clone();
    let row_id: SharedString = format!("card-child-{parent_index}-{child_index}").into();

    let mut inner = div()
        .id(row_id)
        .flex()
        .w_full()
        .h(px(if compact { 26. } else { 28. }))
        .items_center()
        .gap(px(8.))
        .rounded(px(7.))
        .pl(px(44.))
        .pr(px(10.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            focus_c.focus(window);
            state_c.update(cx, |st, cx| {
                st.select_item(parent_key.clone(), parent_index, false, false, cx);
                if ev.click_count() >= 2 && child_type == "attachment" {
                    st.open_attachment_tab(&child_key, &child_title, &parent_key, cx);
                }
            });
        })
        .child(icon(ic_name, 15., ic_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13. * theme.scale))
                .text_color(with_alpha(theme.foreground, 0.85))
                .truncate()
                .child(label),
        );

    if ann_count > 0 {
        inner = inner.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .child(icon("highlighter", 13., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format_number(ann_count)),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .w_full()
        .px(px(10.))
        .when(is_last, |d| {
            d.pb(px(4.))
                .border_b_1()
                .border_color(with_alpha(theme.border, 0.60))
        })
        .child(inner)
}

#[derive(Clone, Copy)]
enum ActionTint {
    Orange,
    Blue,
    Neutral,
}

#[allow(clippy::too_many_arguments)]
fn card_action_btn(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: &'static str,
    tint: ActionTint,
    strong: bool,
    compact: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, border, fg, hover_bg) = match tint {
        ActionTint::Orange => (
            mix_hsla(theme.orange, 0.11, theme.card),
            mix_hsla(theme.orange, 0.32, theme.card),
            mix_hsla(theme.orange, 0.72, theme.foreground),
            mix_hsla(theme.orange, 0.17, theme.card),
        ),
        ActionTint::Blue => (
            mix_hsla(theme.primary, 0.09, theme.card),
            mix_hsla(theme.primary, 0.28, theme.card),
            mix_hsla(theme.primary, 0.85, theme.foreground),
            mix_hsla(theme.primary, 0.15, theme.card),
        ),
        ActionTint::Neutral => (
            theme.card,
            theme.border,
            with_alpha(theme.foreground, 0.85),
            theme.accent,
        ),
    };

    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(if compact { 24. } else { 28. }))
        .items_center()
        .gap(px(6.))
        .rounded(px(7.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(if compact { 6. } else { 11. }))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(icon(icon_name, 15., fg));

    if !compact {
        el = el.child(
            div()
                .text_size(px(12.5 * theme.scale))
                .font_weight(if strong {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        );
    }

    el
}

fn count_chip(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: String,
    is_notes: bool,
    compact: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let fg = if is_notes {
        with_alpha(theme.foreground, 0.85)
    } else {
        theme.muted_foreground
    };
    let hover_bg = theme.accent;
    let pad_x = if compact {
        6.
    } else if is_notes {
        11.
    } else {
        10.
    };

    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(if compact { 24. } else { 28. }))
        .items_center()
        .gap(px(6.))
        .rounded(px(7.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .px(px(pad_x))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(icon(icon_name, 15., fg))
        .child(
            div()
                .text_size(px(12.5 * theme.scale))
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        )
}

fn meta_sep(size: gpui::Pixels, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .flex_none()
        .text_size(size)
        .text_color(theme.muted_foreground)
        .child("·")
}
