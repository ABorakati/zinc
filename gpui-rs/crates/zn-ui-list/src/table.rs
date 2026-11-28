use gpui::{
    App, ClickEvent, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    px,
};
use zn_ui_state::{
    AppState, ChildSummary, GroupBy, ItemSummary, LibraryView, MenuAction, SortDir, SortLevel,
};
use zn_ui_theme::{
    ThemeTokens, WhenExt, attachment_icon, format_number, icon, item_type_icon, item_type_label,
    mix_hsla, with_alpha,
};

use crate::ItemsPaneView;
use crate::groups::{DisplayGroup, child_label, child_look, compute_groups, date10, field_str};
use crate::menus::{column_label, column_picker_menu, item_context_menu};

const HEADER_H: f32 = 32.0;
const ROW_H: f32 = 30.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColAlign {
    Left,
    Right,
    Center,
}

#[derive(Clone)]
struct TableCol {
    id: String,
    label: &'static str,
    sort_key: &'static str,
    width: f32,
    align: ColAlign,
    header_icon: Option<&'static str>,
}

fn resolve_columns(st: &AppState) -> Vec<TableCol> {
    st.visible_columns
        .iter()
        .map(|id| {
            let (default_w, sort_key, align, header_icon) = match id.as_str() {
                "title" => (360.0, "title", ColAlign::Left, None),
                "creator" => (160.0, "creator", ColAlign::Left, None),
                "year" => (72.0, "year", ColAlign::Right, None),
                "publicationTitle" => (180.0, "publication", ColAlign::Left, None),
                "dateAdded" => (112.0, "dateAdded", ColAlign::Left, None),
                "dateModified" => (112.0, "dateModified", ColAlign::Left, None),
                "itemType" => (120.0, "itemType", ColAlign::Left, None),
                "publisher" => (140.0, "publisher", ColAlign::Left, None),
                "language" => (90.0, "language", ColAlign::Left, None),
                "citationKey" => (140.0, "citationKey", ColAlign::Left, None),
                "DOI" => (160.0, "DOI", ColAlign::Left, None),
                "attachments" => (44.0, "attachmentCount", ColAlign::Center, Some("paperclip")),
                "notes" => (48.0, "noteCount", ColAlign::Center, Some("sticky-note")),
                _ => (120.0, "title", ColAlign::Left, None),
            };
            let width = st.column_widths.get(id).copied().unwrap_or(default_w);
            TableCol {
                id: id.clone(),
                label: column_label(id),
                sort_key,
                width,
                align,
                header_icon,
            }
        })
        .collect()
}

fn cell_text(col_id: &str, item: &ItemSummary) -> String {
    match col_id {
        "title" => {
            if item.title.trim().is_empty() {
                "(untitled)".to_owned()
            } else {
                item.title.clone()
            }
        }
        "creator" => item.creators_summary.clone(),
        "year" => item.year.map(|y| y.to_string()).unwrap_or_default(),
        "publicationTitle" => item.publication.clone().unwrap_or_default(),
        "itemType" => item_type_label(&item.item_type).to_owned(),
        "dateAdded" => date10(&item.date_added),
        "dateModified" => field_str(item, "dateModified")
            .map(|s| date10(&s))
            .unwrap_or_default(),
        "attachments" => {
            if item.attachment_count > 0 {
                item.attachment_count.to_string()
            } else {
                String::new()
            }
        }
        "notes" => {
            if item.note_count > 0 {
                item.note_count.to_string()
            } else {
                String::new()
            }
        }
        other => field_str(item, other).unwrap_or_default(),
    }
}

pub fn render_table_view(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let st = state.read(cx);
    let cols = resolve_columns(st);

    let header = render_table_header(state, st, &cols, theme);

    let body = if st.items.is_empty() {
        let empty_msg = match st.view {
            LibraryView::Publications => "No items in My Publications",
            LibraryView::Trash => "Trash is empty",
            _ => "No items",
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_start()
            .justify_center()
            .pt(px(48.))
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(empty_msg),
            )
            .into_any_element()
    } else {
        let mut scroll = div()
            .id("table-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll();

        if st.group_by != GroupBy::None {
            let groups = compute_groups(st);
            for (g_idx, group) in groups.iter().enumerate() {
                let collapsed = st.collapsed_groups.contains(&group.key);
                scroll = scroll.child(render_table_group_row(state, group, g_idx, collapsed, theme));
                if !collapsed {
                    for &idx in &group.item_indices {
                        if let Some(item) = st.items.get(idx) {
                            scroll = scroll.child(render_table_row_with_children(
                                state, st, item, idx, &cols, theme,
                            ));
                        }
                    }
                }
            }
        } else {
            for (idx, item) in st.items.iter().enumerate() {
                scroll = scroll.child(render_table_row_with_children(
                    state, st, item, idx, &cols, theme,
                ));
            }
        }
        scroll.into_any_element()
    };

    // Footer status strip
    let footer_text = if st.selected_keys.len() > 1 {
        format!(
            "{} items · {} selected",
            format_number(st.total_items),
            format_number(st.selected_keys.len() as i64)
        )
    } else {
        format!(
            "{} {}",
            format_number(st.total_items),
            if st.total_items == 1 { "item" } else { "items" }
        )
    };

    let footer = div()
        .flex()
        .flex_none()
        .h(px(30.))
        .w_full()
        .items_center()
        .border_t_1()
        .border_color(with_alpha(theme.border, 0.70))
        .bg(with_alpha(theme.muted, 0.50))
        .px(px(12.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(footer_text),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(header)
        .child(body)
        .child(footer)
        .into_any_element()
}

fn render_table_header(
    state: &Entity<AppState>,
    st: &AppState,
    cols: &[TableCol],
    theme: &ThemeTokens,
) -> impl IntoElement {
    let hover_bg = with_alpha(theme.accent, 0.60);
    let state_ctx = state.clone();

    let mut row = div()
        .id("table-header")
        .flex()
        .flex_none()
        .h(px(HEADER_H))
        .w_full()
        .items_center()
        .bg(theme.background)
        .border_b_1()
        .border_color(theme.border)
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_ctx.update(cx, |st, cx| {
                    let menu = column_picker_menu(&st.visible_columns);
                    st.open_popup_menu(ev.position, 210., menu, cx);
                });
            },
        );

    for (c_idx, col) in cols.iter().enumerate() {
        let sort_match = st
            .sort_levels
            .iter()
            .enumerate()
            .find(|(_, l)| l.key == col.sort_key);
        let sort_mark: Option<String> = sort_match.map(|(lvl_idx, lvl)| {
            let arrow = match lvl.dir {
                SortDir::Asc => "↑",
                SortDir::Desc => "↓",
            };
            if st.sort_levels.len() > 1 {
                format!("{arrow}{}", lvl_idx + 1)
            } else {
                arrow.to_owned()
            }
        });

        let state_sort = state.clone();
        let sort_key = col.sort_key;
        let is_title = col.id == "title";

        let mut cell = div()
            .id(("table-col-hdr", c_idx))
            .flex()
            .h_full()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .border_r_1()
            .border_color(with_alpha(theme.border, 0.40))
            .overflow_hidden()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .when(is_title, |d| d.flex_1().min_w(px(140.)))
            .when(!is_title, |d| d.flex_none().w(px(col.width)))
            .when(col.align == ColAlign::Right, |d| d.justify_end())
            .when(col.align == ColAlign::Center, |d| d.justify_center())
            .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                let shift = ev.modifiers().shift;
                state_sort.update(cx, |st, cx| {
                    sort_by_column(st, sort_key, shift, cx);
                });
            });

        if let Some(ic) = col.header_icon {
            cell = cell.child(icon(ic, 14., theme.muted_foreground));
        } else {
            cell = cell.child(
                div()
                    .min_w_0()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(col.label),
            );
        }

        if let Some(mark) = sort_mark {
            cell = cell.child(
                div()
                    .flex_none()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary)
                    .whitespace_nowrap()
                    .child(mark),
            );
        }

        row = row.child(cell);
    }

    row
}

fn sort_by_column(
    st: &mut AppState,
    sort_key: &str,
    shift: bool,
    cx: &mut gpui::Context<AppState>,
) {
    let existing_idx = st.sort_levels.iter().position(|l| l.key == sort_key);
    if shift {
        match existing_idx {
            None => {
                st.run_menu_action(
                    MenuAction::AddSortLevel {
                        key: sort_key.to_owned(),
                    },
                    cx,
                );
            }
            Some(idx) => {
                let cur_dir = st.sort_levels[idx].dir;
                if idx == 0 || cur_dir == SortLevel::default_dir_for(sort_key) {
                    st.run_menu_action(
                        MenuAction::SetSortLevel {
                            index: idx,
                            key: sort_key.to_owned(),
                            dir: cur_dir.flip(),
                        },
                        cx,
                    );
                } else {
                    st.run_menu_action(MenuAction::RemoveSortLevel { index: idx }, cx);
                }
            }
        }
        return;
    }

    // While grouped, level 0 is the group field: plain click edits level 1 if different
    let target_idx = if st.group_by != GroupBy::None && st.group_by.api_key() != Some(sort_key) {
        1
    } else {
        0
    };
    let next_dir = match st.sort_levels.get(target_idx) {
        Some(cur) if cur.key == sort_key => cur.dir.flip(),
        _ => SortLevel::default_dir_for(sort_key),
    };
    st.run_menu_action(
        MenuAction::SetSortLevel {
            index: target_idx,
            key: sort_key.to_owned(),
            dir: next_dir,
        },
        cx,
    );
}

fn render_table_group_row(
    state: &Entity<AppState>,
    group: &DisplayGroup,
    g_idx: usize,
    collapsed: bool,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let state_c = state.clone();
    let gkey = group.key.clone();

    div()
        .id(("table-group-row", g_idx))
        .flex()
        .flex_none()
        .h(px(ROW_H))
        .w_full()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(with_alpha(theme.border, 0.60))
        .bg(with_alpha(theme.muted, 0.60))
        .px(px(12.))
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
        .child(icon(
            if collapsed {
                "chevron-right"
            } else {
                "chevron-down"
            },
            14.,
            theme.muted_foreground,
        ))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(group.label.clone()),
        )
        .child(
            div()
                .text_size(px(12.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(format_number(group.count)),
        )
}

fn render_table_row_with_children(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    index: usize,
    cols: &[TableCol],
    theme: &ThemeTokens,
) -> impl IntoElement {
    let selected = st.is_selected(&item.key);
    let unread = st.is_unread(item);
    let has_children = (item.attachment_count + item.note_count) > 0;
    let expanded = has_children && st.expanded_items.contains(&item.key);

    let mut wrapper = div()
        .flex()
        .flex_col()
        .w_full()
        .flex_none()
        .child(render_table_row(
            state,
            item,
            index,
            cols,
            selected,
            unread,
            has_children,
            expanded,
            theme,
        ));

    if expanded {
        if let Some(children) = st.item_children.get(&item.key) {
            for (c_idx, child) in children.iter().enumerate() {
                wrapper = wrapper.child(render_table_child_row(
                    state,
                    item,
                    child,
                    index,
                    c_idx,
                    theme,
                ));
            }
        }
    }

    wrapper
}

#[allow(clippy::too_many_arguments)]
fn render_table_row(
    state: &Entity<AppState>,
    item: &ItemSummary,
    index: usize,
    cols: &[TableCol],
    selected: bool,
    unread: bool,
    has_children: bool,
    expanded: bool,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let key = item.key.clone();
    let title_str = if item.title.trim().is_empty() {
        "(untitled)".to_owned()
    } else {
        item.title.clone()
    };
    let primary_att = item.primary_attachment.clone();

    let hover_bg = with_alpha(theme.accent, 0.50);
    let selected_bg = mix_hsla(theme.primary, 0.10, theme.card);
    let twisty_hover = with_alpha(theme.foreground, 0.10);

    let state_click = state.clone();
    let key_click = key.clone();
    let title_dbl = title_str.clone();

    let state_ctx = state.clone();
    let item_ctx = item.clone();

    let mut row = div()
        .id(("table-row", index))
        .flex()
        .flex_none()
        .h(px(ROW_H))
        .w_full()
        .items_center()
        .border_b_1()
        .border_color(with_alpha(theme.border, 0.40))
        .cursor_pointer()
        .when(selected, |d| d.bg(selected_bg))
        .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            let mods = ev.modifiers();
            let ctrl = mods.control || mods.platform;
            let shift = mods.shift;
            state_click.update(cx, |st, cx| {
                st.select_item(key_click.clone(), index, shift, ctrl, cx);
                if ev.click_count() >= 2 && !shift && !ctrl {
                    if let Some(ref pa) = primary_att {
                        st.open_attachment_tab(&pa.key, &title_dbl, &key_click, cx);
                    }
                }
            });
        })
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_ctx.update(cx, |st, cx| {
                    if !st.is_selected(&item_ctx.key) {
                        st.select_item(item_ctx.key.clone(), index, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 220., menu, cx);
                });
            },
        );

    for col in cols {
        let is_title = col.id == "title";
        let cell = if is_title {
            // Twisty slot (always 14px so titles align)
            let mut twisty_slot = div()
                .flex()
                .flex_none()
                .size(px(14.))
                .items_center()
                .justify_center();
            if has_children {
                let state_tw = state.clone();
                let key_tw = key.clone();
                twisty_slot = twisty_slot.child(
                    div()
                        .id(("table-twisty", index))
                        .flex()
                        .size(px(14.))
                        .items_center()
                        .justify_center()
                        .rounded(px(3.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(twisty_hover))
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
                            11.,
                            theme.muted_foreground,
                        )),
                );
            }

            // Type icon + optional 6px unread dot
            let mut icon_box = div()
                .relative()
                .flex()
                .flex_none()
                .size(px(14.))
                .items_center()
                .justify_center()
                .child(icon(
                    item_type_icon(&item.item_type),
                    14.,
                    theme.muted_foreground,
                ));
            if unread {
                icon_box = icon_box.child(
                    div()
                        .absolute()
                        .top(px(-2.))
                        .right(px(-2.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(theme.primary),
                );
            }

            div()
                .flex()
                .flex_1()
                .min_w(px(140.))
                .h_full()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .overflow_hidden()
                .child(twisty_slot)
                .child(icon_box)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13. * theme.scale))
                        .text_color(theme.foreground)
                        .truncate()
                        .child(title_str.clone()),
                )
        } else if col.id == "attachments" {
            let mut att_cell = div()
                .flex()
                .flex_none()
                .w(px(col.width))
                .h_full()
                .items_center()
                .justify_center()
                .px(px(8.));

            if item.attachment_count > 0 {
                let att_ic = attachment_icon(
                    item.primary_attachment
                        .as_ref()
                        .map(|p| p.content_type.as_str()),
                    if item.primary_attachment.is_some() {
                        None
                    } else {
                        Some("linked_url")
                    },
                );
                let state_att = state.clone();
                let pa_opt = item.primary_attachment.clone();
                let key_att = key.clone();
                let title_att = title_str.clone();
                let hover_att = with_alpha(theme.foreground, 0.12);
                att_cell = att_cell.child(
                    div()
                        .id(("table-att-btn", index))
                        .flex()
                        .size(px(24.))
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_att))
                        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            state_att.update(cx, |st, cx| {
                                if let Some(ref pa) = pa_opt {
                                    st.open_attachment_tab(&pa.key, &title_att, &key_att, cx);
                                } else {
                                    st.toggle_item_children(&key_att, cx);
                                }
                            });
                        })
                        .child(icon(att_ic, 14., theme.muted_foreground)),
                );
            }
            att_cell
        } else {
            let txt = cell_text(&col.id, item);
            div()
                .flex()
                .flex_none()
                .w(px(col.width))
                .h_full()
                .items_center()
                .px(px(8.))
                .overflow_hidden()
                .when(col.align == ColAlign::Right, |d| d.justify_end())
                .when(col.align == ColAlign::Center, |d| d.justify_center())
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(13. * theme.scale))
                        .text_color(with_alpha(theme.foreground, 0.80))
                        .truncate()
                        .child(txt),
                )
        };

        row = row.child(cell);
    }

    row
}

fn render_table_child_row(
    state: &Entity<AppState>,
    parent: &ItemSummary,
    child: &ChildSummary,
    parent_index: usize,
    child_index: usize,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let (ic_name, ic_color) = child_look(child, theme);
    let label = child_label(child);
    let hover_bg = with_alpha(theme.accent, 0.50);

    let state_c = state.clone();
    let child_key = child.key.clone();
    let child_type = child.item_type.clone();
    let child_title = label.clone();
    let parent_key = parent.key.clone();
    let row_id: SharedString = format!("table-child-{parent_index}-{child_index}").into();

    div()
        .id(row_id)
        .flex()
        .flex_none()
        .h(px(ROW_H))
        .w_full()
        .items_center()
        .gap(px(6.))
        .pl(px(36.))
        .pr(px(12.))
        .border_b_1()
        .border_color(with_alpha(theme.border, 0.40))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_c.update(cx, |st, cx| {
                st.select_item(parent_key.clone(), parent_index, false, false, cx);
                if ev.click_count() >= 2 && child_type == "attachment" {
                    st.open_attachment_tab(&child_key, &child_title, &parent_key, cx);
                }
            });
        })
        .child(icon(ic_name, 14., ic_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13. * theme.scale))
                .text_color(with_alpha(theme.foreground, 0.85))
                .truncate()
                .child(label),
        )
}
