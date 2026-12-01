use std::collections::HashSet;
use std::ops::Range;

use gpui::{
    App, AppContext, ClickEvent, Context, CursorStyle, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px, uniform_list,
};
use zn_ui_state::{
    AppState, ChildSummary, DragItemsPayload, GroupBy, ItemSummary, LibraryView, MenuAction,
    SortDir, SortLevel, ViewMode,
};
use zn_ui_theme::bidi::{Dir, bidi_isolate, field_direction};
use zn_ui_theme::{
    ThemeTokens, WhenExt, attachment_icon, format_number, icon, item_type_icon, item_type_label,
    mix_hsla, parse_hex_color, with_alpha,
};

use crate::ItemsPaneView;
use crate::drag::{DragGhostView, build_drag_payload};
use crate::groups::{
    STAR_TAG, child_label, child_look, compute_groups, date10, field_str, webpage_of,
};
use crate::menus::{
    canonical_column_id, column_label, column_picker_menu, is_plugin_enabled, item_context_menu,
};

const HEADER_H: f32 = 32.0;
const ROW_H: f32 = 30.0;
pub const MIN_COL_WIDTH: f32 = 48.0;
pub const MAX_COL_WIDTH: f32 = 640.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColAlign {
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ColumnSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub sort_key: Option<&'static str>,
    pub default_width: f32,
    pub align: ColAlign,
    pub header_icon: Option<&'static str>,
}

/// Complete 15-column Zotero set supported by the Classic Table.
pub(crate) const ALL_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec {
        id: "title",
        label: "Title",
        sort_key: Some("title"),
        default_width: 360.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "creator",
        label: "Creator",
        sort_key: Some("creator"),
        default_width: 160.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "year",
        label: "Year",
        sort_key: Some("year"),
        default_width: 72.0,
        align: ColAlign::Right,
        header_icon: None,
    },
    ColumnSpec {
        id: "publication",
        label: "Publication",
        sort_key: Some("publication"),
        default_width: 180.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "itemType",
        label: "Item Type",
        sort_key: Some("itemType"),
        default_width: 120.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "citationKey",
        label: "Citation Key",
        sort_key: Some("citationKey"),
        default_width: 140.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "DOI",
        label: "DOI",
        sort_key: Some("DOI"),
        default_width: 160.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "tags",
        label: "Tags",
        sort_key: None,
        default_width: 160.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "publisher",
        label: "Publisher",
        sort_key: Some("publisher"),
        default_width: 140.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "language",
        label: "Language",
        sort_key: Some("language"),
        default_width: 90.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "extra",
        label: "Extra",
        sort_key: None,
        default_width: 160.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "dateAdded",
        label: "Date Added",
        sort_key: Some("dateAdded"),
        default_width: 112.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "dateModified",
        label: "Date Modified",
        sort_key: Some("dateModified"),
        default_width: 112.0,
        align: ColAlign::Left,
        header_icon: None,
    },
    ColumnSpec {
        id: "attachmentCount",
        label: "Attachments",
        sort_key: Some("attachmentCount"),
        default_width: 48.0,
        align: ColAlign::Center,
        header_icon: Some("paperclip"),
    },
    ColumnSpec {
        id: "noteCount",
        label: "Notes",
        sort_key: Some("noteCount"),
        default_width: 48.0,
        align: ColAlign::Center,
        header_icon: Some("sticky-note"),
    },
];

/// Drag payload for reordering Classic Table columns via drag-and-drop.
#[derive(Debug, Clone)]
pub struct DragColumnPayload {
    pub key: String,
    pub label: String,
}

struct DragColumnGhostView {
    label: String,
}

impl Render for DragColumnGhostView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded_full()
            .border_1()
            .border_color(with_alpha(theme.primary, 0.45))
            .bg(mix_hsla(theme.primary, 0.08, theme.card))
            .px(px(12.))
            .py(px(5.))
            .shadow(theme.raised_shadow())
            .font_family(theme.font_sans.clone())
            .child(icon("grip-vertical", 13., theme.primary))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child(self.label.clone()),
            )
    }
}

pub(crate) fn clamp_col_width(width: f32) -> f32 {
    if !width.is_finite() {
        return MIN_COL_WIDTH;
    }
    width.clamp(MIN_COL_WIDTH, MAX_COL_WIDTH)
}

/// Reorder `visible` so `dragged_key` is inserted immediately before `target_key`
/// (matching the crisp left-border drop indicator on the target column header).
pub(crate) fn reorder_columns(
    visible: &mut Vec<String>,
    dragged_key: &str,
    target_key: &str,
) -> bool {
    if dragged_key == target_key {
        return false;
    }
    let Some(from_idx) = visible.iter().position(|c| c == dragged_key) else {
        return false;
    };
    if !visible.iter().any(|c| c == target_key) {
        return false;
    }
    let col = visible.remove(from_idx);
    let insert_idx = visible
        .iter()
        .position(|c| c == target_key)
        .unwrap_or(visible.len());
    visible.insert(insert_idx, col);
    true
}

pub(crate) fn find_column_spec(id: &str) -> Option<&'static ColumnSpec> {
    let canon = canonical_column_id(id);
    ALL_COLUMNS.iter().find(|spec| spec.id == canon)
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
    let mut seen_canon: HashSet<&str> = HashSet::new();
    let mut cols: Vec<TableCol> = Vec::with_capacity(st.visible_columns.len());

    for id in &st.visible_columns {
        let canon = canonical_column_id(id);
        if !seen_canon.insert(canon) {
            continue;
        }
        let spec = find_column_spec(id);
        let default_w = spec.map(|s| s.default_width).unwrap_or(120.0);
        let raw_w = st
            .column_widths
            .get(id)
            .or_else(|| st.column_widths.get(canon))
            .copied()
            .unwrap_or(default_w);
        let width = clamp_col_width(raw_w);
        let label = spec
            .map(|s| s.label.to_owned())
            .unwrap_or_else(|| column_label(id).to_owned());
        let sort_key = spec.and_then(|s| s.sort_key.map(str::to_owned));
        let align = spec.map(|s| s.align).unwrap_or(ColAlign::Left);
        let header_icon = spec.and_then(|s| s.header_icon);

        cols.push(TableCol {
            id: id.clone(),
            label,
            sort_key,
            width,
            align,
            header_icon,
            plugin_id: None,
        });
    }

    // Append enabled plugin-contributed custom columns
    for pcol in &st.plugins.columns {
        if !is_plugin_enabled(st, &pcol.plugin_id) {
            continue;
        }
        if cols.iter().any(|c| c.id == pcol.id) {
            continue;
        }
        let raw_w = st
            .column_widths
            .get(&pcol.id)
            .copied()
            .unwrap_or_else(|| if pcol.width > 0.0 { pcol.width } else { 120.0 });
        cols.push(TableCol {
            id: pcol.id.clone(),
            label: pcol.label.clone(),
            sort_key: None,
            width: clamp_col_width(raw_w),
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

fn extract_citation_key(item: &ItemSummary) -> Option<String> {
    if let Some(ck) = field_str(item, "citationKey") {
        return Some(ck);
    }
    if let Some(extra) = field_str(item, "extra") {
        for line in extra.lines() {
            if let Some(rest) = line.trim_start().strip_prefix("Citation Key:") {
                let trimmed = rest.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    None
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
            if let Some(ck) = extract_citation_key(item) {
                return ck;
            }
        }
        return String::new();
    }

    match canonical_column_id(&col.id) {
        "title" => {
            if item.title.trim().is_empty() {
                "(untitled)".to_owned()
            } else {
                item.title.clone()
            }
        }
        "creator" => item.creators_summary.clone(),
        "year" => item.year.map(|y| y.to_string()).unwrap_or_default(),
        "publication" => item.publication.clone().unwrap_or_default(),
        "itemType" => item_type_label(&item.item_type).to_owned(),
        "citationKey" => extract_citation_key(item).unwrap_or_default(),
        "DOI" => field_str(item, "DOI").unwrap_or_default(),
        "tags" => item
            .tags
            .as_ref()
            .map(|ts| {
                ts.iter()
                    .filter(|t| t.tag != STAR_TAG)
                    .map(|t| t.tag.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default(),
        "publisher" => field_str(item, "publisher").unwrap_or_default(),
        "language" => field_str(item, "language").unwrap_or_default(),
        "extra" => field_str(item, "extra")
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default(),
        "dateAdded" => date10(&item.date_added),
        "dateModified" => field_str(item, "dateModified")
            .map(|s| date10(&s))
            .unwrap_or_default(),
        "attachmentCount" => {
            if item.attachment_count > 0 {
                item.attachment_count.to_string()
            } else {
                String::new()
            }
        }
        "noteCount" => {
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
    let (cols, rows, is_empty, empty_msg, footer_text, sort_levels) = {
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
        (
            cols,
            rows,
            is_empty,
            empty_msg,
            footer_text,
            st.sort_levels.clone(),
        )
    };

    let active_resize_col = this.resizing_col.as_ref().map(|(k, _, _)| k.clone());
    let header = render_table_header(
        &this.state,
        &sort_levels,
        &cols,
        active_resize_col.as_deref(),
        theme,
        cx,
    );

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
        .track_scroll(&scroll_handle);

        // Uniform rows: the list measures one row, so use that height (30 px until measured).
        let row_h = scroll_handle
            .0
            .borrow()
            .last_item_size
            .map(|s| f32::from(s.item.height))
            .filter(|h| *h > 0.0)
            .unwrap_or(ROW_H);
        let unloaded = {
            let st = this.state.read(cx);
            (st.total_items.max(0) as usize).saturating_sub(st.items.len())
        };
        this.scrollbar.model = crate::scrollbar::table_model(&this.table_rows, row_h, unloaded);
        let scrollbar = crate::scrollbar::render_scrollbar(this, ViewMode::Table, theme, cx);

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(list)
            .children(scrollbar)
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
    sort_levels: &[SortLevel],
    cols: &[TableCol],
    active_resize_col: Option<&str>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> impl IntoElement + use<> {
    let hover_bg = with_alpha(theme.accent, 0.60);
    let drop_border = theme.primary;
    let drop_bg = with_alpha(theme.primary, 0.10);
    let resize_hover = with_alpha(theme.primary, 0.45);
    let resize_active = theme.primary;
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
                    st.open_popup_menu(ev.position, 224., menu, cx);
                });
            },
        );

    for (c_idx, col) in cols.iter().enumerate() {
        let sort_match = col.sort_key.as_deref().and_then(|sk| {
            sort_levels
                .iter()
                .enumerate()
                .find(|(_, l)| l.key == sk)
        });
        let sort_mark: Option<String> = sort_match.map(|(lvl_idx, lvl)| {
            let arrow = match lvl.dir {
                SortDir::Asc => "↑",
                SortDir::Desc => "↓",
            };
            if sort_levels.len() > 1 {
                format!("{arrow}{}", lvl_idx + 1)
            } else {
                arrow.to_owned()
            }
        });

        let drag_payload = DragColumnPayload {
            key: col.id.clone(),
            label: col.label.clone(),
        };
        let target_key = col.id.clone();
        let state_cell_ctx = state.clone();
        let is_resizing_this = active_resize_col == Some(col.id.as_str());

        let mut cell = div()
            .id(("table-col-hdr", c_idx))
            .relative()
            .flex()
            .flex_none()
            .w(px(col.width))
            .h_full()
            .items_center()
            .gap(px(4.))
            .pl(px(8.))
            .pr(px(10.))
            .border_r_1()
            .border_color(with_alpha(theme.border, 0.40))
            .overflow_hidden()
            .when(col.align == ColAlign::Right, |d| d.justify_end())
            .when(col.align == ColAlign::Center, |d| d.justify_center())
            .on_drag(
                drag_payload,
                |payload: &DragColumnPayload, _pos: Point<Pixels>, _w: &mut Window, cx: &mut App| {
                    let label = payload.label.clone();
                    cx.new(|_| DragColumnGhostView { label })
                },
            )
            .drag_over::<DragColumnPayload>(move |style, _payload, _window, _cx| {
                style.border_l_2().border_color(drop_border).bg(drop_bg)
            })
            .on_drop::<DragColumnPayload>(cx.listener(
                move |this, payload: &DragColumnPayload, _window, cx| {
                    let dragged = payload.key.clone();
                    let target = target_key.clone();
                    this.state.update(cx, |st, cx| {
                        if reorder_columns(&mut st.visible_columns, &dragged, &target) {
                            st.save_prefs_now();
                            cx.notify();
                        }
                    });
                },
            ))
            .on_mouse_down(
                MouseButton::Right,
                move |ev: &MouseDownEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_cell_ctx.update(cx, |st, cx| {
                        let menu = column_picker_menu(&st.visible_columns);
                        st.open_popup_menu(ev.position, 224., menu, cx);
                    });
                },
            );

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

        // 6px-wide drag-to-resize handle on the right edge of every column header
        let resize_key = col.id.clone();
        let col_w = col.width;
        cell = cell.child(
            div()
                .id(("table-col-resize", c_idx))
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(px(6.))
                .cursor(CursorStyle::ResizeLeftRight)
                .when(is_resizing_this, |d| d.bg(resize_active))
                .when(!is_resizing_this, |d| d.hover(move |s| s.bg(resize_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        this.resizing_col =
                            Some((resize_key.clone(), f32::from(ev.position.x), col_w));
                        cx.notify();
                    }),
                )
                .on_click(|_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                }),
        );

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

/// Resolve visual direction for a Classic Table cell, keeping identifiers/numbers/dates
/// strictly LTR while allowing RTL detection for titles, creators, publications, and tags.
pub(crate) fn resolve_table_cell_dir(
    canon_col: &str,
    text: &str,
    item_lang: Option<&str>,
) -> Dir {
    if matches!(
        canon_col,
        "DOI"
            | "citationKey"
            | "year"
            | "dateAdded"
            | "dateModified"
            | "attachmentCount"
            | "noteCount"
            | "language"
            | "extra"
    ) {
        return Dir::Ltr;
    }
    let field = match canon_col {
        "publication" => "publicationTitle",
        other => other,
    };
    field_direction(field, None, item_lang).resolve(text)
}

fn is_strict_ltr_col(canon_col: &str) -> bool {
    matches!(
        canon_col,
        "DOI"
            | "citationKey"
            | "year"
            | "dateAdded"
            | "dateModified"
            | "attachmentCount"
            | "noteCount"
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
            focus_click.focus(window, cx);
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
                focus_ctx.focus(window, cx);
                state_ctx.update(cx, |st, cx| {
                    if !st.is_selected(&item_ctx.key) {
                        st.select_item(item_ctx.key.clone(), item_index, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 236., menu, cx);
                });
            },
        );

    let item_lang = field_str(item, "language");
    let item_lang_opt = item_lang.as_deref();

    for col in cols {
        let canon = canonical_column_id(&col.id);
        let cell = match canon {
            "title" => {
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

                let title_dir = resolve_table_cell_dir("title", &title_str, item_lang_opt);
                let title_display = if title_dir == Dir::Rtl {
                    bidi_isolate(&title_str, Dir::Rtl)
                } else {
                    title_str.clone()
                };

                div()
                    .flex()
                    .flex_none()
                    .w(px(col.width))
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
                            .when(title_dir == Dir::Rtl, |d| d.text_right())
                            .child(title_display),
                    )
            }
            "attachmentCount" => {
                let mut att_cell = div()
                    .flex()
                    .flex_none()
                    .w(px(col.width))
                    .h_full()
                    .items_center()
                    .justify_center()
                    .px(px(4.));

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
                    let mut btn = div()
                        .id(("table-att-btn", row_idx))
                        .flex()
                        .h(px(24.))
                        .px(px(4.))
                        .items_center()
                        .justify_center()
                        .gap(px(3.))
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
                        .child(icon(att_ic, 14., theme.muted_foreground));

                    if item.attachment_count > 1 {
                        btn = btn.child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(item.attachment_count.to_string()),
                        );
                    }
                    att_cell = att_cell.child(btn);
                }
                att_cell
            }
            "tags" => {
                let visible_tags: Vec<&str> = item
                    .tags
                    .as_ref()
                    .map(|tags| {
                        tags.iter()
                            .filter(|t| t.tag != STAR_TAG)
                            .map(|t| t.tag.as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                let tags_rtl = visible_tags
                    .first()
                    .is_some_and(|t| resolve_table_cell_dir("tags", t, item_lang_opt) == Dir::Rtl);

                let mut tags_cell = div()
                    .flex()
                    .flex_none()
                    .w(px(col.width))
                    .h_full()
                    .items_center()
                    .gap(px(4.))
                    .px(px(8.))
                    .overflow_hidden()
                    .when(tags_rtl, |d| d.justify_end());

                if !visible_tags.is_empty() {
                    let shown = visible_tags.len().min(3);
                    for (t_idx, tag_name) in visible_tags.iter().take(shown).enumerate() {
                        let (bg, border, fg) = if let Some(tc) = st.tag_colors.get(*tag_name) {
                            if let Some(c) = parse_hex_color(&tc.color) {
                                (
                                    with_alpha(c, 0.16),
                                    with_alpha(c, 0.36),
                                    mix_hsla(c, 0.62, theme.foreground),
                                )
                            } else {
                                (theme.muted, theme.border, theme.muted_foreground)
                            }
                        } else {
                            (theme.muted, theme.border, theme.muted_foreground)
                        };
                        let tag_id: SharedString = format!("tbl-tag-{row_idx}-{t_idx}").into();
                        let state_t = state.clone();
                        let tag_owned = (*tag_name).to_owned();
                        let tag_dir = resolve_table_cell_dir("tags", tag_name, item_lang_opt);
                        let tag_display = if tag_dir == Dir::Rtl {
                            bidi_isolate(tag_name, Dir::Rtl)
                        } else {
                            (*tag_name).to_owned()
                        };
                        tags_cell = tags_cell.child(
                            div()
                                .id(tag_id)
                                .flex()
                                .flex_none()
                                .h(px(18.))
                                .max_w(px(84.))
                                .items_center()
                                .rounded_full()
                                .border_1()
                                .border_color(border)
                                .bg(bg)
                                .px(px(6.))
                                .cursor_pointer()
                                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                                    cx.stop_propagation();
                                    state_t
                                        .update(cx, |st, cx| st.toggle_tag_filter(&tag_owned, cx));
                                })
                                .child(
                                    div()
                                        .text_size(px(10.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .truncate()
                                        .when(tag_dir == Dir::Rtl, |d| d.text_right())
                                        .child(tag_display),
                                ),
                        );
                    }
                    if visible_tags.len() > shown {
                        tags_cell = tags_cell.child(
                            div()
                                .flex_none()
                                .text_size(px(10.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(format!("+{}", visible_tags.len() - shown)),
                        );
                    }
                }
                tags_cell
            }
            _ => {
                let txt = cell_text(col, item);
                let cell_dir = resolve_table_cell_dir(canon, &txt, item_lang_opt);
                let is_rtl_cell = cell_dir == Dir::Rtl;
                let display_txt = if txt.is_empty() {
                    txt
                } else if is_rtl_cell {
                    bidi_isolate(&txt, Dir::Rtl)
                } else if is_strict_ltr_col(canon) {
                    bidi_isolate(&txt, Dir::Ltr)
                } else {
                    txt
                };
                div()
                    .flex()
                    .flex_none()
                    .w(px(col.width))
                    .h_full()
                    .items_center()
                    .px(px(8.))
                    .overflow_hidden()
                    .when(col.align == ColAlign::Right || is_rtl_cell, |d| {
                        d.justify_end()
                    })
                    .when(col.align == ColAlign::Center && !is_rtl_cell, |d| {
                        d.justify_center()
                    })
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(13. * theme.scale))
                            .text_color(with_alpha(theme.foreground, 0.80))
                            .truncate()
                            .when(is_rtl_cell, |d| d.text_right())
                            .child(display_txt),
                    )
            }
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
            focus_c.focus(window, cx);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menus::TABLE_PICKER_COLUMNS;

    #[test]
    fn all_15_zotero_columns_defined_and_widths_clamped() {
        let expected = [
            "title",
            "creator",
            "year",
            "publication",
            "itemType",
            "citationKey",
            "DOI",
            "tags",
            "publisher",
            "language",
            "extra",
            "dateAdded",
            "dateModified",
            "attachmentCount",
            "noteCount",
        ];

        assert_eq!(ALL_COLUMNS.len(), 15);
        assert_eq!(TABLE_PICKER_COLUMNS.len(), 15);

        for id in expected {
            let spec = find_column_spec(id).unwrap_or_else(|| panic!("missing column spec: {id}"));
            assert_eq!(spec.id, id);
            assert!(!spec.label.is_empty());
            assert_eq!(clamp_col_width(spec.default_width), spec.default_width);
            assert_eq!(clamp_col_width(10.0), MIN_COL_WIDTH);
            assert_eq!(clamp_col_width(999.0), MAX_COL_WIDTH);
            assert_eq!(clamp_col_width(f32::NAN), MIN_COL_WIDTH);
        }

        // Legacy aliases resolve cleanly
        assert_eq!(find_column_spec("publicationTitle").unwrap().id, "publication");
        assert_eq!(find_column_spec("attachments").unwrap().id, "attachmentCount");
        assert_eq!(find_column_spec("notes").unwrap().id, "noteCount");
    }

    #[test]
    fn reorder_columns_moves_left_and_right_and_handles_edge_cases() {
        let mut cols: Vec<String> = vec![
            "title".into(),
            "creator".into(),
            "year".into(),
            "publication".into(),
            "DOI".into(),
        ];

        // Move right-to-left: DOI before creator
        assert!(reorder_columns(&mut cols, "DOI", "creator"));
        assert_eq!(cols, vec!["title", "DOI", "creator", "year", "publication"]);

        // Move left-to-right: DOI before publication
        assert!(reorder_columns(&mut cols, "DOI", "publication"));
        assert_eq!(cols, vec!["title", "creator", "year", "DOI", "publication"]);

        // Dropping onto self is a no-op
        assert!(!reorder_columns(&mut cols, "year", "year"));
        assert_eq!(cols, vec!["title", "creator", "year", "DOI", "publication"]);

        // Missing keys are no-ops
        assert!(!reorder_columns(&mut cols, "nonexistent", "title"));
        assert!(!reorder_columns(&mut cols, "title", "nonexistent"));
    }

    #[test]
    fn rtl_table_cell_direction_respects_ltr_identifiers() {
        assert_eq!(
            resolve_table_cell_dir("title", "العربية في الطب", None),
            Dir::Rtl
        );
        assert_eq!(
            resolve_table_cell_dir("creator", "ابن سينا", Some("ar")),
            Dir::Rtl
        );
        assert_eq!(
            resolve_table_cell_dir("publication", "مجلة الطب", Some("ar")),
            Dir::Rtl
        );
        assert_eq!(
            resolve_table_cell_dir("tags", "تاريخ", Some("ar")),
            Dir::Rtl
        );
        // Identifiers, dates, years, and counts stay strictly LTR even for Arabic items
        for ltr_col in [
            "DOI",
            "citationKey",
            "year",
            "dateAdded",
            "dateModified",
            "attachmentCount",
            "noteCount",
        ] {
            assert_eq!(
                resolve_table_cell_dir(ltr_col, "10.1000/xyz", Some("ar")),
                Dir::Ltr,
                "column {ltr_col} must stay strictly LTR"
            );
        }
    }
}
