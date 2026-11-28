use std::ops::Range;

use gpui::{
    App, AppContext, ClickEvent, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, div, px, uniform_list,
};
use zn_ui_state::{
    AppState, ChildSummary, DragItemsPayload, GroupBy, ItemSummary, LibraryView, MenuAction,
    SortDir, SortLevel,
};
use zn_ui_theme::{
    ThemeTokens, WhenExt, attachment_icon, format_number, icon, item_type_icon, item_type_label,
    mix_hsla, with_alpha,
};

use crate::ItemsPaneView;
use crate::drag::{DragGhostView, build_drag_payload};
use crate::groups::{child_label, child_look, compute_groups, date10, field_str, webpage_of};
use crate::menus::{column_label, column_picker_menu, is_plugin_enabled, item_context_menu};

const HEADER_H: f32 = 32.0;
const ROW_H: f32 = 30.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColAlign {
    Left,
    Right,
    Center,
}

#[derive(Clone)]
pub(crate) struct TableCol {
    pub id: String,
    pub label: String,
    pub sort_key: Option<String>,
    pub width: f32,
    pub align: ColAlign,
    pub header_icon: Option<&'static str>,
    pub plugin_id: Option<String>,
}

/// Flattened fixed-height (30px) virtualised table row model.
#[derive(Clone)]
pub(crate) enum TableRow {
    GroupHeader {
        label: String,
        count: i64,
        group_key: String,
        collapsed: bool,
    },
    Item(usize),
    Child {
        parent_index: usize,
        parent_key: String,
        child: ChildSummary,
    },
}

pub(crate) fn resolve_columns(st: &AppState) -> Vec<TableCol> {
    let mut cols: Vec<TableCol> = st
        .visible_columns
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
                label: column_label(id).to_owned(),
                sort_key: Some(sort_key.to_owned()),
                width,
                align,
                header_icon,
                plugin_id: None,
            }
        })
        .collect();

    // Append enabled plugin-contributed custom columns
    for pcol in &st.plugins.columns {
        if !is_plugin_enabled(st, &pcol.plugin_id) {
            continue;
        }
        if cols.iter().any(|c| c.id == pcol.id) {
            continue;
        }
        let width = st
            .column_widths
            .get(&pcol.id)
            .copied()
            .unwrap_or_else(|| if pcol.width > 0.0 { pcol.width.max(64.0) } else { 120.0 });
        cols.push(TableCol {
            id: pcol.id.clone(),
            label: pcol.label.clone(),
            sort_key: None,
            width,
            align: ColAlign::Left,
            header_icon: None,
            plugin_id: Some(pcol.plugin_id.clone()),
        });
    }

    cols
}

pub(crate) fn build_table_rows(st: &AppState) -> Vec<TableRow> {
    let mut rows = Vec::with_capacity(st.items.len());
    if st.group_by != GroupBy::None {
        let groups = compute_groups(st);
        for group in groups {
            let collapsed = st.collapsed_groups.contains(&group.key);
            rows.push(TableRow::GroupHeader {
                label: group.label,
                count: group.count,
                group_key: group.key,
                collapsed,
            });
            if !collapsed {
                for idx in group.item_indices {
                    push_item_and_children(st, idx, &mut rows);
                }
            }
        }
    } else {
        for idx in 0..st.items.len() {
            push_item_and_children(st, idx, &mut rows);
        }
    }
    rows
}

fn push_item_and_children(st: &AppState, idx: usize, rows: &mut Vec<TableRow>) {
    let Some(item) = st.items.get(idx) else {
        return;
    };
    rows.push(TableRow::Item(idx));
    let has_children = (item.attachment_count + item.note_count) > 0;
    if has_children && st.expanded_items.contains(&item.key) {
        if let Some(children) = st.item_children.get(&item.key) {
            for child in children {
                rows.push(TableRow::Child {
                    parent_index: idx,
                    parent_key: item.key.clone(),
                    child: child.clone(),
                });
            }
        }
    }
}

fn cell_text(col: &TableCol, item: &ItemSummary) -> String {
    if let Some(ref plugin_id) = col.plugin_id {
        if let Some(v) = field_str(item, &col.id) {
            return v;
        }
        let scoped = format!("{plugin_id}:{}", col.id);
        if let Some(v) = field_str(item, &scoped) {
            return v;
        }
        let lower = col.id.to_ascii_lowercase();
        if lower.contains("citekey") || lower.contains("citationkey") || lower.contains("bibtex") {
            if let Some(ck) = field_str(item, "citationKey") {
                return ck;
            }
            if let Some(extra) = field_str(item, "extra") {
                for line in extra.lines() {
                    if let Some(rest) = line.trim_start().strip_prefix("Citation Key:") {
                        let trimmed = rest.trim();
                        if !trimmed.is_empty() {
                            return trimmed.to_owned();
                        }
                    }
                }
            }
        }
        return String::new();
    }

    match col.id.as_str() {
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

pub(crate) fn render_table_view(
    this: &mut ItemsPaneView,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let (cols, rows, is_empty, empty_msg, footer_text, header) = {
        let st = this.state.read(cx);
        let cols = resolve_columns(st);
        let rows = build_table_rows(st);
        let is_empty = st.items.is_empty() || rows.is_empty();
        let empty_msg = match st.view {
            LibraryView::Publications => "No items in My Publications",
            LibraryView::Trash => "Trash is empty",
            LibraryView::Duplicates => "No duplicate items",
            _ => "No items",
        };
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
        let header = render_table_header(&this.state, st, &cols, theme);
        (cols, rows, is_empty, empty_msg, footer_text, header)
    };

    this.table_cols = cols;
    this.table_rows = rows;
    let row_count = this.table_rows.len();

    let body = if is_empty {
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
        let scroll_handle = this.table_scroll_handle.clone();
        let list = uniform_list(
            "items-table-list",
            row_count,
            cx.processor(|this, range: Range<usize>, _window, cx| {
                render_table_range(this, range, cx)
            }),
        )
        .size_full()
        .track_scroll(scroll_handle);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(list)
            .into_any_element()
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

fn render_table_range(
    this: &mut ItemsPaneView,
    range: Range<usize>,
    cx: &mut Context<ItemsPaneView>,
) -> Vec<gpui::AnyElement> {
    let theme = cx.global::<ThemeTokens>().clone();
    let st = this.state.read(cx);
    let mut out = Vec::with_capacity(range.len());

    for row_idx in range {
        let Some(row) = this.table_rows.get(row_idx) else {
            continue;
        };
        let el = match row {
            TableRow::GroupHeader {
                label,
                count,
                group_key,
                collapsed,
            } => render_table_group_row(
                &this.state,
                row_idx,
                label,
                *count,
                group_key,
                *collapsed,
                &theme,
            )
            .into_any_element(),
            TableRow::Item(item_idx) => {
                if let Some(item) = st.items.get(*item_idx) {
                    render_table_row(
                        &this.state,
                        st,
                        item,
                        *item_idx,
                        row_idx,
                        &this.table_cols,
                        &this.focus_handle,
                        &theme,
                    )
                    .into_any_element()
                } else {
                    div().h(px(ROW_H)).w_full().into_any_element()
                }
            }
            TableRow::Child {
                parent_index,
                parent_key,
                child,
            } => render_table_child_row(
                &this.state,
                parent_key,
                *parent_index,
                child,
                row_idx,
                &this.focus_handle,
                &theme,
            )
            .into_any_element(),
        };
        out.push(el);
    }

    out
}

fn render_table_header(
    state: &Entity<AppState>,
    st: &AppState,
    cols: &[TableCol],
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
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
        let sort_match = col.sort_key.as_deref().and_then(|sk| {
            st.sort_levels
                .iter()
                .enumerate()
                .find(|(_, l)| l.key == sk)
        });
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
            .when(is_title, |d| d.flex_1().min_w(px(140.)))
            .when(!is_title, |d| d.flex_none().w(px(col.width)))
            .when(col.align == ColAlign::Right, |d| d.justify_end())
            .when(col.align == ColAlign::Center, |d| d.justify_center());

        if let Some(ref sk) = col.sort_key {
            let state_sort = state.clone();
            let sort_key = sk.clone();
            cell = cell
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let shift = ev.modifiers().shift;
                    state_sort.update(cx, |st, cx| {
                        sort_by_column(st, &sort_key, shift, cx);
                    });
                });
        }

        if let Some(ic) = col.header_icon {
            cell = cell.child(icon(ic, 14., theme.muted_foreground));
        } else {
            cell = cell.child(
                div()
                    .min_w_0()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if col.plugin_id.is_some() {
                        with_alpha(theme.primary, 0.85)
                    } else {
                        theme.muted_foreground
                    })
                    .truncate()
                    .child(col.label.clone()),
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
    row_idx: usize,
    label: &str,
    count: i64,
    group_key: &str,
    collapsed: bool,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let state_c = state.clone();
    let gkey = group_key.to_owned();

    div()
        .id(("table-group-row", row_idx))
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
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(px(12.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(format_number(count)),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_table_row(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    item_index: usize,
    row_idx: usize,
    cols: &[TableCol],
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let key = item.key.clone();
    let selected = st.is_selected(&item.key);
    let unread = st.is_unread(item);
    let has_children = (item.attachment_count + item.note_count) > 0;
    let expanded = has_children && st.expanded_items.contains(&item.key);

    let title_str = if item.title.trim().is_empty() {
        "(untitled)".to_owned()
    } else {
        item.title.clone()
    };
    let primary_att = item.primary_attachment.clone();
    let webpage_opt = webpage_of(item);

    let hover_bg = with_alpha(theme.accent, 0.50);
    let selected_bg = mix_hsla(theme.primary, 0.10, theme.card);
    let twisty_hover = with_alpha(theme.foreground, 0.10);

    let state_click = state.clone();
    let key_click = key.clone();
    let title_dbl = title_str.clone();
    let focus_click = focus_handle.clone();

    let state_ctx = state.clone();
    let item_ctx = item.clone();
    let focus_ctx = focus_handle.clone();

    let drag_payload = build_drag_payload(st, item);
    let state_drag = state.clone();

    let mut row = div()
        .id(("table-row", row_idx))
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
                st.select_item(key_click.clone(), item_index, shift, ctrl, cx);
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
                        st.select_item(item_ctx.key.clone(), item_index, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 236., menu, cx);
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
                        .id(("table-twisty", row_idx))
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
                        .id(("table-att-btn", row_idx))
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
            let txt = cell_text(col, item);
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
    parent_key: &str,
    parent_index: usize,
    child: &ChildSummary,
    row_idx: usize,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let (ic_name, ic_color) = child_look(child, theme);
    let label = child_label(child);
    let hover_bg = with_alpha(theme.accent, 0.50);

    let state_c = state.clone();
    let child_key = child.key.clone();
    let child_type = child.item_type.clone();
    let child_title = label.clone();
    let p_key = parent_key.to_owned();
    let focus_c = focus_handle.clone();

    div()
        .id(("table-child-row", row_idx))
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
        .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            focus_c.focus(window);
            state_c.update(cx, |st, cx| {
                st.select_item(p_key.clone(), parent_index, false, false, cx);
                if ev.click_count() >= 2 && child_type == "attachment" {
                    st.open_attachment_tab(&child_key, &child_title, &p_key, cx);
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
