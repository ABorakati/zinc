use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, ClickTiming, Context, CursorStyle,
    DispatchPhase, Entity, FocusHandle, Font, FontFeatures, FontStyle, FontWeight, HitboxBehavior,
    Hsla, InteractiveElement, IntoElement, ListHorizontalSizingBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, Role,
    ScrollEvent, SharedString, Stateful, StatefulInteractiveElement, Styled, TextRun, UniformListScrollHandle,
    Window, canvas, div, point, px, relative, size, uniform_list,
};
use zn_i18n::MsgId;
use zn_ui_state::{
    AppState, ChildSummary, DragItemsPayload, ItemSummary, LibraryView, MenuAction,
    PluginColumnAlign, PluginColumnDef, SortDir, SortLevel, TableColumnAction, ViewMode,
};
use zn_ui_state::backend::is_plugin_column_id;
use zn_ui_state::backend::tag_columns::{has_tag, tag_of_column};
use zn_ui_theme::bidi::{Dir, bidi_isolate, field_direction};
use zn_ui_theme::{
    DirExt, LogicalStyled, ScrollEdges, ThemeTokens, WhenExt, attachment_icon, elastic_listener,
    focus_ring_shadows, format_number, glow_layer_rounded, icon, inertia_listener, item_type_icon,
    list_checkbox, localized_item_type_label, main_file_label, mix_hsla, parse_hex_color, stretch_layer, tr,
    with_alpha,
};

use crate::a11y::{RowClick, row_name};
use crate::rows::{build_rows, ListRow, Scope};
use crate::ItemsPaneView;
use crate::drag::{DragGhostView, MultiDragArm, build_row_drag_payload};
use crate::groups::{
    STAR_TAG, child_label, child_look, date10, field_str, webpage_of,
};
use crate::menus::{
    canonical_column_id, column_picker_menu, is_plugin_enabled, item_context_menu,
    localized_column_label,
};

const HEADER_H: f32 = 32.0;
/// Row height up to a 15 px text size; larger text gets taller rows.
const ROW_H: f32 = 30.0;

pub(crate) fn row_height(theme: &ThemeTokens) -> f32 {
    theme.fixed_height(ROW_H)
}
const CHECKBOX_COL_W: f32 = 32.0;
const TAG_COL_W: f32 = 110.0;
pub const MIN_COL_WIDTH: f32 = 48.0;
pub const MAX_COL_WIDTH: f32 = 640.0;

/// Horizontal scrollbar geometry matching the vertical scrollbar in `scrollbar.rs`.
const HSCROLL_STRIP_H: f32 = 14.0;
const HSCROLL_THUMB_IDLE_H: f32 = 4.0;
const HSCROLL_THUMB_ACTIVE_H: f32 = 8.0;
const HSCROLL_MIN_THUMB: f32 = 28.0;
/// Maximum number of items sampled when autofitting columns so large libraries stay instant.
const AUTOFIT_SAMPLE_CAP: usize = 200;
const PLUGIN_CELL_MARGIN: usize = 30;

/// Horizontal scrollbar drag & hover state for the Classic table.
#[derive(Default)]
pub(crate) struct TableHScrollState {
    /// Distance from the left edge of the thumb to where it was grabbed, while dragging.
    drag_grab: Option<f32>,
    hovered: bool,
    /// Space reserved on the right when the vertical scrollbar is also visible.
    right_inset: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HThumb {
    left: f32,
    len: f32,
    travel: f32,
    max_offset: f32,
}

fn hthumb_geometry(content: f32, viewport: f32, offset: f32, track: f32) -> Option<HThumb> {
    if !(content.is_finite() && viewport.is_finite() && offset.is_finite() && track.is_finite()) {
        return None;
    }
    if track <= 0.0 || viewport <= 0.0 || content <= viewport + 0.5 {
        return None;
    }
    let len = (track * viewport / content).clamp(HSCROLL_MIN_THUMB.min(track), track);
    let travel = (track - len).max(0.0);
    let max_offset = content - viewport;
    let frac = (offset / max_offset).clamp(0.0, 1.0);
    Some(HThumb {
        left: frac * travel,
        len,
        travel,
        max_offset,
    })
}

fn hoffset_for_thumb_left(thumb: &HThumb, thumb_left: f32) -> f32 {
    if thumb.travel <= 0.0 {
        return 0.0;
    }
    (thumb_left / thumb.travel).clamp(0.0, 1.0) * thumb.max_offset
}

struct HScrollMetrics {
    viewport: Bounds<Pixels>,
    content_w: f32,
    track_w: f32,
    offset_x: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColAlign {
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ColumnSpec {
    pub id: &'static str,
    #[allow(dead_code, reason = "canonical English label kept alongside ALL_COLUMNS spec")]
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
            .border_1().border_color(with_alpha(theme.foreground, 0.45))
            .bg(mix_hsla(theme.foreground, 0.08, theme.card))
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
    /// The column has a check box for this tag.
    pub tag: Option<String>,
}

pub(crate) fn resolve_columns(st: &AppState) -> Vec<TableCol> {
    let mut seen_canon: HashSet<&str> = HashSet::new();
    let mut cols: Vec<TableCol> = Vec::with_capacity(st.visible_columns.len());

    for id in &st.visible_columns {
        let canon = canonical_column_id(id);
        if !seen_canon.insert(canon) {
            continue;
        }
        if tag_of_column(id).is_some() {
            cols.extend(st.tag_column(id).map(|column| TableCol {
                id: id.clone(),
                label: column.title.clone(),
                sort_key: Some(id.clone()),
                width: clamp_col_width(st.column_widths.get(id).copied().unwrap_or(TAG_COL_W)),
                align: ColAlign::Center,
                header_icon: None,
                plugin_id: None,
                tag: Some(column.tag.clone()),
            }));
            continue;
        }
        if is_plugin_column_id(id) {
            // The columns of a plugin that is off or removed stay in the settings and come back with it.
            let column = st.plugins.columns.iter().find(|c| &c.id == id);
            cols.extend(column.and_then(|c| plugin_table_col(st, c)));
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
        let label = localized_column_label(id).to_string();
        let sort_key = match spec {
            Some(spec) => spec.sort_key.map(str::to_owned),
            None => zn_ui_state::backend::list_options::schema_field(canon).map(str::to_owned),
        };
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
            tag: None,
        });
    }

    for column in &st.plugins.columns {
        if st.shows_plugin_column(column) && !st.visible_columns.contains(&column.id) {
            cols.extend(plugin_table_col(st, column));
        }
    }

    cols
}

fn plugin_table_col(st: &AppState, column: &PluginColumnDef) -> Option<TableCol> {
    if !is_plugin_enabled(st, &column.plugin_id) {
        return None;
    }
    let width = st.column_widths.get(&column.id).copied();
    Some(TableCol {
        id: column.id.clone(),
        label: column.label.clone(),
        sort_key: column.sortable.then(|| column.id.clone()),
        width: clamp_col_width(width.unwrap_or(column.width)),
        align: match column.align {
            PluginColumnAlign::Start => ColAlign::Left,
            PluginColumnAlign::Center => ColAlign::Center,
            PluginColumnAlign::End => ColAlign::Right,
        },
        header_icon: None,
        plugin_id: Some(column.plugin_id.clone()),
        tag: None,
    })
}

pub(crate) fn cell_text(st: &AppState, column_id: &str, item: &ItemSummary) -> String {
    if is_plugin_column_id(column_id) {
        return st.plugin_cell_text(column_id, &item.key);
    }
    if let Some(tag) = tag_of_column(column_id) {
        return if has_tag(item, tag) { "✓".to_owned() } else { String::new() };
    }

    match canonical_column_id(column_id) {
        "title" => {
            if item.title.trim().is_empty() {
                tr(MsgId::ListUntitledItem).to_string()
            } else {
                item.title.clone()
            }
        }
        "creator" => item.creators_summary.clone(),
        "year" => item.year.map(|y| y.to_string()).unwrap_or_default(),
        "publication" => item.publication.clone().unwrap_or_default(),
        "itemType" => localized_item_type_label(&item.item_type).to_string(),
        "citationKey" => crate::cards::item_citekey(item).unwrap_or_default(),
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
        "accessDate" => field_str(item, "accessDate").map(|s| date10(&s)).unwrap_or_default(),
        other => field_str(item, other).unwrap_or_default(),
    }
}

fn measure_text_width(
    window: &mut Window,
    text: &str,
    font_family: &SharedString,
    font_size: f32,
    weight: FontWeight,
    color: Hsla,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let font = Font {
        family: font_family.clone(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight,
        style: FontStyle::Normal,
    };
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        SharedString::from(text.to_owned()),
        px(font_size),
        &[run],
        None,
    );
    f32::from(line.width)
}

fn sample_item_indices_for_autofit(
    rows: &[ListRow],
    total_items: usize,
    scroll_top: f32,
    viewport_h: f32,
    row_h: f32,
) -> Vec<usize> {
    if total_items == 0 {
        return Vec::new();
    }
    if total_items <= AUTOFIT_SAMPLE_CAP {
        return (0..total_items).collect();
    }
    let mut seen: HashSet<usize> = HashSet::with_capacity(AUTOFIT_SAMPLE_CAP);
    let mut out: Vec<usize> = Vec::with_capacity(AUTOFIT_SAMPLE_CAP);

    // Always include currently visible item rows first.
    if !rows.is_empty() {
        let vh = if viewport_h > 0.0 { viewport_h } else { 600.0 };
        let first = (scroll_top.max(0.0) / row_h).floor() as usize;
        let count = (vh / row_h).ceil() as usize + 6;
        let end = first.saturating_add(count).min(rows.len());
        for row in &rows[first.min(rows.len())..end] {
            if let ListRow::Item { item_index: idx, .. } = *row {
                if idx < total_items && seen.insert(idx) {
                    out.push(idx);
                    if out.len() >= AUTOFIT_SAMPLE_CAP {
                        return out;
                    }
                }
            }
        }
    }

    // Fill the remaining budget with an evenly spaced sample across loaded items.
    let remaining = AUTOFIT_SAMPLE_CAP.saturating_sub(out.len());
    if remaining > 0 {
        let stride = (total_items / remaining).max(1);
        let mut idx = 0usize;
        while idx < total_items && out.len() < AUTOFIT_SAMPLE_CAP {
            if seen.insert(idx) {
                out.push(idx);
            }
            idx += stride;
        }
        if out.len() < AUTOFIT_SAMPLE_CAP && seen.insert(total_items - 1) {
            out.push(total_items - 1);
        }
    }
    out
}

fn autofit_column_width(
    st: &AppState,
    col: &TableCol,
    sample_indices: &[usize],
    theme: &ThemeTokens,
    window: &mut Window,
) -> f32 {
    let header_font_size = 12.0 * theme.scale;
    let body_font_size = 13.0 * theme.scale;

    // Header width: pl(8) + pr(10) + border(1) + sort indicator room.
    let header_w = if col.header_icon.is_some() {
        14.0 + 18.0 + 1.0 + if col.sort_key.is_some() { 14.0 } else { 0.0 }
    } else {
        let label_w = measure_text_width(
            window,
            &col.label,
            &theme.font_sans,
            header_font_size,
            FontWeight::MEDIUM,
            theme.muted_foreground,
        );
        label_w + 18.0 + 1.0 + if col.sort_key.is_some() { 18.0 } else { 6.0 }
    };

    // Widest cell content across the sampled rows.
    let canon = canonical_column_id(&col.id);
    let mut max_cell_w = 0.0f32;
    let mut seen_texts: HashSet<String> = HashSet::new();

    for &idx in sample_indices {
        let Some(item) = st.items.get(idx) else {
            continue;
        };
        let cell_w = match canon {
            "title" => {
                let txt = cell_text(st, &col.id, item);
                if !seen_texts.insert(txt.clone()) {
                    continue;
                }
                let text_w = measure_text_width(
                    window,
                    &txt,
                    &theme.font_sans,
                    body_font_size,
                    FontWeight::NORMAL,
                    theme.foreground,
                );
                // px(8)*2 (16) + twisty (14) + gap (6) + icon (14) + gap (6) + slack (6)
                text_w + 62.0
            }
            "attachmentCount" => {
                if item.attachment_count > 0 {
                    let count_str = item.attachment_count.to_string();
                    if !seen_texts.insert(count_str.clone()) {
                        continue;
                    }
                    let num_w = measure_text_width(
                        window,
                        &count_str,
                        &theme.font_sans,
                        11.0 * theme.scale,
                        FontWeight::NORMAL,
                        theme.muted_foreground,
                    );
                    // The icon is in the middle: on each side half of it (7), a gap (3) and room for
                    // the number, plus slack (6).
                    26.0 + 2.0 * num_w
                } else {
                    0.0
                }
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
                if visible_tags.is_empty() {
                    0.0
                } else {
                    let shown = visible_tags.len().min(3);
                    let mut w = 16.0; // px(8)*2
                    for (t_idx, tag_name) in visible_tags.iter().take(shown).enumerate() {
                        if t_idx > 0 {
                            w += 4.0;
                        }
                        let tw = measure_text_width(
                            window,
                            tag_name,
                            &theme.font_sans,
                            10.5 * theme.scale,
                            FontWeight::MEDIUM,
                            theme.foreground,
                        );
                        // pill px(6)*2 + border(2) = 14, capped at max_w(84)
                        w += (tw + 14.0).min(84.0);
                    }
                    if visible_tags.len() > shown {
                        let extra = format!("+{}", visible_tags.len() - shown);
                        let ew = measure_text_width(
                            window,
                            &extra,
                            &theme.font_sans,
                            10.5 * theme.scale,
                            FontWeight::NORMAL,
                            theme.muted_foreground,
                        );
                        w += 4.0 + ew;
                    }
                    w + 6.0
                }
            }
            _ => {
                let txt = cell_text(st, &col.id, item);
                if txt.is_empty() || !seen_texts.insert(txt.clone()) {
                    continue;
                }
                let text_w = measure_text_width(
                    window,
                    &txt,
                    &theme.font_sans,
                    body_font_size,
                    FontWeight::NORMAL,
                    theme.foreground,
                );
                // px(8)*2 (16) + slack (6)
                text_w + 22.0
            }
        };
        if cell_w > max_cell_w {
            max_cell_w = cell_w;
        }
    }

    clamp_col_width(header_w.max(max_cell_w).ceil())
}

/// Distribute `pane_width` across `cols` proportionally to their current widths,
/// keeping every column within `[MIN_COL_WIDTH, MAX_COL_WIDTH]` and the total
/// width `<= pane_width` whenever `cols.len() * MIN_COL_WIDTH <= pane_width`.
pub(crate) fn fit_columns_to_window_widths(cols: &[TableCol], pane_width: f32) -> Vec<(String, f32)> {
    if cols.is_empty() || !pane_width.is_finite() || pane_width <= 0.0 {
        return Vec::new();
    }
    let n = cols.len();
    let target = pane_width.floor();

    if (n as f32) * MIN_COL_WIDTH >= target {
        return cols.iter().map(|c| (c.id.clone(), MIN_COL_WIDTH)).collect();
    }

    let weights: Vec<f32> = cols.iter().map(|c| c.width.max(MIN_COL_WIDTH)).collect();
    let mut locked = vec![false; n];
    let mut result = vec![0.0f32; n];
    let mut remaining = target;

    for _ in 0..=n {
        let unlocked_weight: f32 = (0..n).filter(|&i| !locked[i]).map(|i| weights[i]).sum();
        if unlocked_weight <= 0.0 {
            break;
        }

        let mut hit_min = false;
        for i in 0..n {
            if !locked[i] {
                let share = remaining * weights[i] / unlocked_weight;
                if share < MIN_COL_WIDTH {
                    locked[i] = true;
                    result[i] = MIN_COL_WIDTH;
                    remaining -= MIN_COL_WIDTH;
                    hit_min = true;
                }
            }
        }
        if hit_min {
            continue;
        }

        let mut hit_max = false;
        for i in 0..n {
            if !locked[i] {
                let share = remaining * weights[i] / unlocked_weight;
                if share > MAX_COL_WIDTH {
                    locked[i] = true;
                    result[i] = MAX_COL_WIDTH;
                    remaining -= MAX_COL_WIDTH;
                    hit_max = true;
                }
            }
        }
        if hit_max {
            continue;
        }

        let mut floored_sum = 0.0f32;
        let mut unlocked_indices = Vec::new();
        for i in 0..n {
            if !locked[i] {
                let w = (remaining * weights[i] / unlocked_weight)
                    .floor()
                    .clamp(MIN_COL_WIDTH, MAX_COL_WIDTH);
                result[i] = w;
                floored_sum += w;
                unlocked_indices.push(i);
            }
        }
        unlocked_indices.sort_by(|&a, &b| weights[b].total_cmp(&weights[a]));
        let mut leftover = (remaining - floored_sum).floor().max(0.0) as usize;
        for idx in unlocked_indices {
            if leftover == 0 {
                break;
            }
            if result[idx] + 1.0 <= MAX_COL_WIDTH {
                result[idx] += 1.0;
                leftover -= 1;
            }
        }
        break;
    }

    cols.iter()
        .enumerate()
        .map(|(i, c)| (c.id.clone(), clamp_col_width(result[i])))
        .collect()
}

impl ItemsPaneView {
    fn table_hscroll_metrics(&self) -> Option<HScrollMetrics> {
        let handle = self.table_scroll_handle.0.borrow();
        let viewport = handle.base_handle.bounds();
        let vw = f32::from(viewport.size.width);
        if vw <= 0.0 {
            return None;
        }
        let real_max = f32::from(handle.base_handle.max_offset().x);
        let content_w = self.table_total_width.max(vw + real_max);
        if content_w <= vw + 0.5 {
            return None;
        }
        let max_offset = (content_w - vw).max(0.0);
        let offset_x = (-f32::from(handle.base_handle.offset().x)).clamp(0.0, max_offset);
        let track_w = (vw - self.table_hscroll.right_inset).max(0.0);
        Some(HScrollMetrics {
            viewport,
            content_w,
            track_w,
            offset_x,
        })
    }

    fn set_table_scroll_x(&self, positive_offset: f32) {
        let handle = self.table_scroll_handle.0.borrow();
        let vw = f32::from(handle.base_handle.bounds().size.width);
        let max_x = f32::from(handle.base_handle.max_offset().x)
            .max((self.table_total_width - vw).max(0.0));
        let clamped = positive_offset.clamp(0.0, max_x);
        let cur_y = handle.base_handle.offset().y;
        handle.base_handle.set_offset(point(px(-clamped), cur_y));
    }

    fn scroll_table_by_x(&mut self, delta_x: f32, cx: &mut Context<Self>) {
        let moved = {
            let handle = self.table_scroll_handle.0.borrow();
            let vw = f32::from(handle.base_handle.bounds().size.width);
            let max_x = f32::from(handle.base_handle.max_offset().x)
                .max((self.table_total_width - vw).max(0.0));
            if max_x <= 0.5 {
                false
            } else {
                let cur = handle.base_handle.offset();
                let next_x = (f32::from(cur.x) + delta_x).clamp(-max_x, 0.0);
                if (next_x - f32::from(cur.x)).abs() > 0.01 {
                    handle.base_handle.set_offset(point(px(next_x), cur.y));
                    true
                } else {
                    false
                }
            }
        };
        if moved {
            cx.notify();
        }
    }

    fn on_table_hscroll_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        self.inertia.cancel();
        let Some(m) = self.table_hscroll_metrics() else {
            return;
        };
        let vw = f32::from(m.viewport.size.width);
        let Some(thumb) = hthumb_geometry(m.content_w, vw, m.offset_x, m.track_w) else {
            return;
        };
        let x = f32::from(ev.position.x - m.viewport.origin.x);
        let grab = if x >= thumb.left && x <= thumb.left + thumb.len {
            x - thumb.left
        } else {
            let grab = thumb.len / 2.0;
            let off = hoffset_for_thumb_left(&thumb, x - grab);
            self.set_table_scroll_x(off);
            grab
        };
        self.table_hscroll.drag_grab = Some(grab);
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn on_table_hscroll_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(grab) = self.table_hscroll.drag_grab else {
            return;
        };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.end_table_hscroll_drag(cx);
            return;
        }
        let Some(m) = self.table_hscroll_metrics() else {
            return;
        };
        let vw = f32::from(m.viewport.size.width);
        let Some(thumb) = hthumb_geometry(m.content_w, vw, m.offset_x, m.track_w) else {
            return;
        };
        let x = f32::from(ev.position.x - m.viewport.origin.x);
        let off = hoffset_for_thumb_left(&thumb, x - grab);
        self.set_table_scroll_x(off);
        cx.notify();
    }

    pub(crate) fn end_table_hscroll_drag(&mut self, cx: &mut Context<Self>) {
        if self.table_hscroll.drag_grab.take().is_some() {
            cx.notify();
        }
    }

    fn apply_table_column_action(
        &mut self,
        action: TableColumnAction,
        theme: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reset_hscroll = matches!(action, TableColumnAction::FitColumnsToWindow);
        let (cols, rows, scroll_top, viewport_w, viewport_h) = {
            let st = self.state.read(cx);
            let cols = resolve_columns(st);
            let rows = if self.table_rows.is_empty() {
                build_rows(st, Scope::All)
            } else {
                self.table_rows.clone()
            };
            let handle = self.table_scroll_handle.0.borrow();
            let bounds = handle.base_handle.bounds();
            let vw = f32::from(bounds.size.width);
            let vh = f32::from(bounds.size.height);
            let st_y = (-f32::from(handle.base_handle.offset().y)).max(0.0);
            (cols, rows, st_y, vw, vh)
        };

        let updates: Vec<(String, f32)> = match action {
            TableColumnAction::AutofitColumn(target_id) => {
                let target_canon = canonical_column_id(&target_id);
                let st = self.state.read(cx);
                let sample = sample_item_indices_for_autofit(
                    &rows,
                    st.items.len(),
                    scroll_top,
                    viewport_h,
                    row_height(theme),
                );
                cols.iter()
                    .find(|c| c.id == target_id || canonical_column_id(&c.id) == target_canon)
                    .map(|col| {
                        let w = autofit_column_width(st, col, &sample, theme, window);
                        vec![(col.id.clone(), w)]
                    })
                    .unwrap_or_default()
            }
            TableColumnAction::AutofitAllColumns => {
                let st = self.state.read(cx);
                let sample = sample_item_indices_for_autofit(
                    &rows,
                    st.items.len(),
                    scroll_top,
                    viewport_h,
                    row_height(theme),
                );
                cols.iter()
                    .map(|col| {
                        let w = autofit_column_width(st, col, &sample, theme, window);
                        (col.id.clone(), w)
                    })
                    .collect()
            }
            TableColumnAction::FitColumnsToWindow => {
                let pane_w = if viewport_w > 0.0 {
                    viewport_w
                } else {
                    f32::from(window.viewport_size().width)
                };
                let cb_w = if self.state.read(cx).show_list_checkboxes {
                    CHECKBOX_COL_W
                } else {
                    0.0
                };
                fit_columns_to_window_widths(&cols, (pane_w - cb_w).max(1.0))
            }
        };

        self.state.update(cx, |st, _cx| {
            st.pending_table_column_action = None;
            for (id, w) in updates {
                st.column_widths.insert(id, w);
            }
            st.save_prefs_now();
        });

        if reset_hscroll {
            let handle = self.table_scroll_handle.0.borrow();
            let cur_y = handle.base_handle.offset().y;
            handle.base_handle.set_offset(point(px(0.), cur_y));
        }
    }

    // --- diagnostics for tests ---------------------------------------------------------------

    /// Track and thumb rectangles of the table's horizontal scrollbar in window coordinates,
    /// `None` when all visible columns fit without horizontal overflow.
    pub fn table_hscrollbar_geometry(&self) -> Option<crate::ScrollbarGeometry> {
        let m = self.table_hscroll_metrics()?;
        let vw = f32::from(m.viewport.size.width);
        let thumb = hthumb_geometry(m.content_w, vw, m.offset_x, m.track_w)?;
        let top = m.viewport.origin.y + m.viewport.size.height - px(HSCROLL_STRIP_H);
        Some(crate::ScrollbarGeometry {
            track: Bounds {
                origin: point(m.viewport.origin.x, top),
                size: size(px(m.track_w), px(HSCROLL_STRIP_H)),
            },
            thumb: Bounds {
                origin: point(m.viewport.origin.x + px(thumb.left), top),
                size: size(px(thumb.len), px(HSCROLL_STRIP_H)),
            },
        })
    }

    /// Current horizontal scroll `(offset_px, max_offset_px)` of the Classic table (`>= 0.0`).
    pub fn table_horizontal_scroll(&self) -> (f32, f32) {
        let handle = self.table_scroll_handle.0.borrow();
        let max_x = f32::from(handle.base_handle.max_offset().x).max(0.0);
        let at_x = (-f32::from(handle.base_handle.offset().x)).clamp(0.0, max_x);
        (at_x, max_x)
    }

    /// Horizontal offset (`<= 0.0`) currently applied to the table header strip.
    pub fn table_header_scroll_x(&self) -> f32 {
        self.table_header_scroll_x
    }

    /// Painted window bounds of every visible table column header cell, in display order.
    pub fn table_header_bounds(&self) -> Vec<Bounds<Pixels>> {
        self.table_header_cell_bounds.borrow().clone()
    }

    /// Viewport bounds of the Classic table body in window coordinates.
    pub fn table_viewport_bounds(&self) -> Bounds<Pixels> {
        self.table_scroll_handle.0.borrow().base_handle.bounds()
    }

    /// Resolved `(column_id, width_px)` pairs for the currently visible Classic table columns.
    pub fn table_column_widths(&self) -> Vec<(String, f32)> {
        self.table_cols.iter().map(|c| (c.id.clone(), c.width)).collect()
    }
}

fn shift_wheel_interceptor(
    scroll_handle: UniformListScrollHandle,
    total_col_width: f32,
) -> impl IntoElement {
    canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            let current_view = window.current_view();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                if !event.modifiers.shift {
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height());
                if delta.x != px(0.) || delta.y == px(0.) {
                    return;
                }
                let (intercepted, moved) = {
                    let handle = scroll_handle.0.borrow();
                    let vw = f32::from(handle.base_handle.bounds().size.width);
                    let max_x = f32::from(handle.base_handle.max_offset().x)
                        .max((total_col_width - vw).max(0.0));
                    if max_x <= 0.5 {
                        (false, false)
                    } else {
                        let cur = handle.base_handle.offset();
                        let next_x = (f32::from(cur.x) + f32::from(delta.y)).clamp(-max_x, 0.0);
                        let moved = (next_x - f32::from(cur.x)).abs() > 0.01;
                        if moved {
                            handle.base_handle.set_offset(point(px(next_x), cur.y));
                        }
                        (true, moved)
                    }
                };
                if moved {
                    cx.notify(current_view);
                }
                if intercepted {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

fn render_table_hscrollbar(
    this: &mut ItemsPaneView,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> Option<AnyElement> {
    let m = this.table_hscroll_metrics()?;
    let vw = f32::from(m.viewport.size.width);
    let Some(thumb) = hthumb_geometry(m.content_w, vw, m.offset_x, m.track_w) else {
        this.table_hscroll.drag_grab = None;
        return None;
    };

    let dragging = this.table_hscroll.drag_grab.is_some();
    let active = dragging || this.table_hscroll.hovered;
    let thumb_h = if active {
        HSCROLL_THUMB_ACTIVE_H
    } else {
        HSCROLL_THUMB_IDLE_H
    };
    let thumb_alpha = if dragging {
        0.75
    } else if active {
        0.55
    } else {
        0.32
    };
    let track_tint = if active {
        with_alpha(theme.muted_foreground, 0.08)
    } else {
        gpui::transparent_black()
    };

    let strip = div()
        .id("zn-table-hscrollbar")
        .absolute()
        .left_0()
        .right(px(this.table_hscroll.right_inset))
        .bottom_0()
        .h(px(HSCROLL_STRIP_H))
        .bg(track_tint)
        .block_mouse_except_scroll()
        .on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
            if this.table_hscroll.hovered != *hovered {
                this.table_hscroll.hovered = *hovered;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _w, cx| this.on_table_hscroll_down(ev, cx)),
        )
        .on_mouse_move(
            cx.listener(|this, ev: &MouseMoveEvent, _w, cx| this.on_table_hscroll_move(ev, cx)),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _ev: &MouseUpEvent, _w, cx| this.end_table_hscroll_drag(cx)),
        )
        .child(
            div()
                .absolute()
                .left(px(thumb.left))
                .w(px(thumb.len))
                .bottom(px(3.0))
                .h(px(thumb_h))
                .rounded_full()
                .bg(with_alpha(theme.muted_foreground, thumb_alpha)),
        );

    Some(strip.into_any_element())
}

pub(crate) fn render_table_view(
    this: &mut ItemsPaneView,
    theme: &ThemeTokens,
    window: &mut Window,
    stretch: f32,
    cx: &mut Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let pending_action = this.state.read(cx).pending_table_column_action.clone();
    if let Some(action) = pending_action {
        this.apply_table_column_action(action, theme, window, cx);
    }

    let (
        cols,
        row_key,
        is_empty,
        empty_msg,
        sort_levels,
        show_checkboxes,
        all_selected,
        some_selected,
    ) = {
        let st = this.state.read(cx);
        let cols = resolve_columns(st);
        let key = crate::RowCacheKey::from_state(st);
        if this.table_rows_key != Some(key) {
            this.table_rows = build_rows(st, Scope::All);
            this.table_rows_key = Some(key);
        }
        if st.selected_keys.len() <= 1 {
            this.scrollbar.drag_arm.clear();
        }
        let is_empty = st.items.is_empty() || this.table_rows.is_empty();
        let all_selected = st.show_list_checkboxes && st.all_items_selected();
        let some_selected =
            st.show_list_checkboxes && !st.selected_keys.is_empty() && !all_selected;
        let empty_msg: gpui::SharedString = match st.view {
            LibraryView::Publications => tr(MsgId::ListEmptyPublications),
            LibraryView::Trash => tr(MsgId::ListEmptyTrashTitle),
            LibraryView::Duplicates => tr(MsgId::ListEmptyDuplicates),
            _ => crate::empty_list_message(st),
        };
        (
            cols,
            key,
            is_empty,
            empty_msg,
            st.sort_levels.clone(),
            st.show_list_checkboxes,
            all_selected,
            some_selected,
        )
    };

    let cb_w = if show_checkboxes { CHECKBOX_COL_W } else { 0.0 };
    let total_col_width: f32 = (cols.iter().map(|c| c.width).sum::<f32>() + cb_w).max(1.0);
    this.table_total_width = total_col_width;

    let (viewport_w, raw_scroll_x) = {
        let handle = this.table_scroll_handle.0.borrow();
        let vw = f32::from(handle.base_handle.bounds().size.width);
        let sx = f32::from(handle.base_handle.offset().x);
        (vw, sx)
    };
    let max_scroll_x = if viewport_w > 0.0 {
        (total_col_width - viewport_w).max(0.0)
    } else {
        0.0
    };
    let scroll_x = if is_empty || max_scroll_x <= 0.0 {
        0.0
    } else {
        raw_scroll_x.clamp(-max_scroll_x, 0.0)
    };
    if !is_empty && viewport_w > 0.0 && (scroll_x - raw_scroll_x).abs() > 0.01 {
        let handle = this.table_scroll_handle.0.borrow();
        let cur_y = handle.base_handle.offset().y;
        handle.base_handle.set_offset(point(px(scroll_x), cur_y));
    }
    this.table_header_scroll_x = scroll_x;

    let active_resize_col = this.resizing_col.as_ref().map(|(k, _, _)| k.clone());
    let header = render_table_header(
        &this.state,
        &sort_levels,
        &cols,
        total_col_width,
        scroll_x,
        active_resize_col.as_deref(),
        show_checkboxes,
        all_selected,
        some_selected,
        this.table_header_cell_bounds.clone(),
        theme,
        cx,
    );

    this.table_cols = cols;
    let row_count = this.table_rows.len();

    let body = if is_empty {
        this.inertia.cancel();
        this.table_hscroll.drag_grab = None;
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
                    .max_w(px(420.))
                    .px(px(16.))
                    .text_center()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .debug_selector({
                        let message = empty_msg.clone();
                        move || format!("empty-list: {message}")
                    })
                    .child(empty_msg),
            )
            .into_any_element()
    } else {
        let scroll_handle = this.table_scroll_handle.clone();
        let list = uniform_list(
            "items-table-list",
            row_count,
            cx.processor(|this, range: Range<usize>, window, cx| {
                render_table_range(this, range, window.is_a11y_active(), cx)
            }),
        )
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .size_full()
        .track_scroll(&scroll_handle);

        // Uniform rows: the list measures one row, so use that height once it has.
        let row_h = scroll_handle
            .0
            .borrow()
            .last_item_size
            .map(|s| f32::from(s.item.height))
            .filter(|h| *h > 0.0)
            .unwrap_or_else(|| row_height(theme));
        let sb_key = (row_key, ViewMode::Table, row_h.to_bits());
        if this.scrollbar_model_key != Some(sb_key) {
            let unloaded = {
                let st = this.state.read(cx);
                (st.total_items.max(0) as usize).saturating_sub(st.items.len())
            };
            this.scrollbar.model =
                crate::scrollbar::table_model(&this.table_rows, row_h, unloaded);
            this.scrollbar_model_key = Some(sb_key);
        }
        let scrollbar = crate::scrollbar::render_scrollbar(this, ViewMode::Table, theme, cx);
        this.table_hscroll.right_inset = if scrollbar.is_some() {
            crate::scrollbar::STRIP_W
        } else {
            0.0
        };
        let hscrollbar = render_table_hscrollbar(this, theme, cx);
        // Scrolling past the first or last row stretches the rows a little (see `overscroll`).
        let edge_handle = scroll_handle.clone();
        let inertia_edge_handle = scroll_handle.clone();
        let inertia_wheel = inertia_listener(&this.inertia, move || {
            let handle = inertia_edge_handle.0.borrow();
            ScrollEdges::from_offset(
                f32::from(handle.base_handle.offset().y),
                f32::from(handle.base_handle.max_offset().y),
            )
        });
        let wheel = elastic_listener(&this.elastic, move || {
            let handle = edge_handle.0.borrow();
            ScrollEdges::from_offset(
                f32::from(handle.base_handle.offset().y),
                f32::from(handle.base_handle.max_offset().y),
            )
        });

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(inertia_wheel)
            .child(wheel)
            .child(stretch_layer(stretch, list))
            .children(scrollbar)
            .children(hscrollbar)
            .into_any_element()
    };

    let mut table_area = div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden();
    if !is_empty {
        table_area = table_area.child(shift_wheel_interceptor(
            this.table_scroll_handle.clone(),
            total_col_width,
        ));
    }
    table_area = table_area.child(header).child(body);

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(table_area)
        .into_any_element()
}

/// Asks for the plugin columns' values of the rows on screen and of [`PLUGIN_CELL_MARGIN`] rows above and below.
fn request_plugin_cells(
    this: &ItemsPaneView,
    range: &Range<usize>,
    cx: &mut Context<ItemsPaneView>,
) {
    if !this.table_cols.iter().any(|c| c.plugin_id.is_some()) {
        return;
    }
    let last = (range.end + PLUGIN_CELL_MARGIN).min(this.table_rows.len());
    let first = range.start.saturating_sub(PLUGIN_CELL_MARGIN).min(last);
    let rows: Vec<usize> = this.table_rows[first..last]
        .iter()
        .filter_map(|row| match row {
            ListRow::Item { item_index: idx, .. } => Some(*idx),
            _ => None,
        })
        .collect();
    let state = this.state.clone();
    cx.defer(move |cx| state.update(cx, |st, cx| st.request_plugin_cells(&rows, cx)));
}

fn render_table_range(
    this: &mut ItemsPaneView,
    range: Range<usize>,
    a11y: bool,
    cx: &mut Context<ItemsPaneView>,
) -> Vec<gpui::AnyElement> {
    request_plugin_cells(this, &range, cx);
    let theme = cx.global::<ThemeTokens>().clone();
    let st = this.state.read(cx);
    let total_width = this.table_total_width;
    let selected_set: Option<HashSet<&str>> = (st.selected_keys.len() > 16)
        .then(|| st.selected_keys.iter().map(String::as_str).collect());
    let drag_arm = &this.scrollbar.drag_arm;
    let mut out = Vec::with_capacity(range.len());

    for row_idx in range {
        let Some(row) = this.table_rows.get(row_idx) else {
            continue;
        };
        let el = match row {
            ListRow::GroupHeader {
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
                total_width,
                &theme,
            )
            .into_any_element(),
            ListRow::Item { item_index: item_idx, .. } => {
                if let Some(item) = st.items.get(*item_idx) {
                    let selected = match selected_set.as_ref() {
                        Some(set) => set.contains(item.key.as_str()),
                        None => st.is_selected(&item.key),
                    };
                    render_table_row(
                        &this.state,
                        st,
                        item,
                        *item_idx,
                        row_idx,
                        selected,
                        drag_arm,
                        &this.table_cols,
                        total_width,
                        &this.focus_handle,
                        &this.selected_child,
                        a11y,
                        &theme,
                    )
                    .into_any_element()
                } else {
                    div()
                        .h(px(row_height(&theme)))
                        .w(px(total_width))
                        .min_w(relative(1.))
                        .into_any_element()
                }
            }
            ListRow::Child {
                parent_index,
                parent_key,
                child,
                is_main,
                ..
            } => render_table_child_row(
                &this.state,
                parent_key,
                *parent_index,
                child,
                *is_main,
                row_idx,
                total_width,
                st.show_list_checkboxes,
                &this.focus_handle,
                &this.selected_child,
                a11y,
                &theme,
            )
            .into_any_element(),
        };
        #[cfg(not(target_arch = "wasm32"))]
        let el = {
            let paper_key = match row {
                ListRow::GroupHeader { .. } => None,
                ListRow::Item { item_index: item_idx, .. } => st
                    .items
                    .get(*item_idx)
                    .filter(|item| {
                        item.attachment_count + item.note_count > 0 && st.expanded_items.contains(&item.key)
                    })
                    .map(|item| item.key.as_str()),
                ListRow::Child { parent_key, .. } => Some(parent_key.as_str()),
            };
            match paper_key {
                Some(key) => {
                    let scroll = this.table_scroll_handle.clone();
                    crate::file_drop::paper_drop_row(
                        el,
                        key,
                        Some(total_width),
                        &this.state,
                        &this.file_drop_paper,
                        move || scroll.0.borrow().base_handle.bounds(),
                        &theme,
                        cx,
                    )
                }
                None => el,
            }
        };
        out.push(el);
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn render_table_header(
    state: &Entity<AppState>,
    sort_levels: &[SortLevel],
    cols: &[TableCol],
    total_width: f32,
    scroll_x: f32,
    active_resize_col: Option<&str>,
    show_checkboxes: bool,
    all_selected: bool,
    some_selected: bool,
    header_cell_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> impl IntoElement + use<> {
    let hover_bg = theme.glass.row_hover;
    let drop_border = theme.primary;
    let drop_bg = with_alpha(theme.primary, 0.10);
    let resize_hover = with_alpha(theme.primary, 0.45);
    let resize_active = theme.primary;
    let state_ctx = state.clone();

    let mut cols_strip = div()
        .flex_row_dir(theme.dir)
        .h_full()
        .items_center()
        .on_children_prepainted(move |children_bounds, _window, _cx| {
            *header_cell_bounds.borrow_mut() = children_bounds;
        });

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
        let col_id_ctx = col.id.clone();
        let state_cell_ctx = state.clone();
        let is_resizing_this = active_resize_col == Some(col.id.as_str());

        let mut cell = div()
            .id(("table-col-hdr", c_idx))
            .role(Role::ColumnHeader)
            .aria_label(col.label.clone())
            .relative()
            .flex_row_dir(theme.dir)
            .flex_none()
            .w(px(col.width))
            .h_full()
            .items_center()
            .gap(px(4.))
            .ps(theme.dir, px(8.))
            .pe(theme.dir, px(10.))
            .border_e_1(theme.dir)
            .border_color(with_alpha(theme.border, 0.40))
            .overflow_hidden()
            .when(col.align == ColAlign::Right, |d| d.justify_end_dir(theme.dir))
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
                        let menu = column_picker_menu(
                            &st.visible_columns,
                            &st.plugins.columns,
                            &st.tag_columns,
                            Some(&col_id_ctx),
                        );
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

        // 6px-wide drag-to-resize handle on the trailing edge of every column header
        let resize_key = col.id.clone();
        let col_w = col.width;
        cell = cell.child(
            div()
                .id(("table-col-resize", c_idx))
                .absolute()
                .top_0()
                .inset_e(theme.dir, px(0.))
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

        cols_strip = cols_strip.child(cell);
    }

    let mut strip = div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(scroll_x))
        .w(px(total_width))
        .min_w(relative(1.))
        .flex_row_dir(theme.dir)
        .items_center();

    if show_checkboxes {
        let state_all = state.clone();
        strip = strip.child(
            div()
                .id("table-select-all-hdr")
                .debug_selector(|| "table-select-all-hdr".into())
                .flex()
                .flex_none()
                .w(px(CHECKBOX_COL_W))
                .h_full()
                .items_center()
                .justify_center()
                .border_r_1()
                .border_color(with_alpha(theme.border, 0.40))
                .cursor_pointer()
                .tooltip(crate::cards::tag_tooltip(if all_selected || some_selected {
                    tr(MsgId::ListDeselectAll)
                } else {
                    tr(MsgId::ListSelectAll)
                }))
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_all.update(cx, |st, cx| st.toggle_select_all_items(cx));
                })
                .child(list_checkbox(
                    "table-select-all-box",
                    all_selected,
                    some_selected,
                    theme,
                )),
        );
    }

    strip = strip.child(cols_strip);

    div()
        .id("table-header")
        .relative()
        .flex_none()
        .h(px(HEADER_H))
        .w_full()
        .bg(theme.glass.bar)
        .border_b_1()
        .border_color(theme.border)
        .overflow_hidden()
        .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| {
            let delta = ev.delta.pixel_delta(window.line_height());
            let dx = if delta.x != px(0.) {
                f32::from(delta.x)
            } else if ev.modifiers.shift && delta.y != px(0.) {
                f32::from(delta.y)
            } else {
                return;
            };
            this.scroll_table_by_x(dx, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_ctx.update(cx, |st, cx| {
                    let menu = column_picker_menu(&st.visible_columns, &st.plugins.columns, &st.tag_columns, None);
                    st.open_popup_menu(ev.position, 224., menu, cx);
                });
            },
        )
        .child(strip)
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
                if idx == 0 || cur_dir == st.default_sort_dir(sort_key) {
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
    let target_idx = if st.group_by != zn_ui_state::GroupBy::None && st.group_by.api_key() != Some(sort_key) {
        1
    } else {
        0
    };
    let next_dir = match st.sort_levels.get(target_idx) {
        Some(cur) if cur.key == sort_key => cur.dir.flip(),
        _ => st.default_sort_dir(sort_key),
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

#[allow(clippy::too_many_arguments)]
fn render_table_group_row(
    state: &Entity<AppState>,
    row_idx: usize,
    label: &str,
    count: i64,
    group_key: &str,
    collapsed: bool,
    total_width: f32,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let state_c = state.clone();
    let gkey = group_key.to_owned();
    let glass = theme.glass;
    let head_bg = theme.section_header_bg();
    let hover_bg = theme.section_header_hover();

    div()
        .id(("table-group-row", row_idx))
        .relative()
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(row_height(theme)))
        .w(px(total_width))
        .min_w(relative(1.))
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(theme.section_header_border())
        .bg(head_bg)
        .px(px(12.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| {
            s.bg(glass.accordion_pressed_fill(head_bg))
                .shadow(glass.accordion_pressed_shadows())
        })
        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_c.update(cx, |st, cx| {
                if st.collapsed_groups.contains(&gkey) {
                    st.collapsed_groups.remove(&gkey);
                } else {
                    st.collapsed_groups.insert(gkey.clone());
                }
                st.bump_items_revision();
                cx.notify();
            });
        })
        .child(icon(
            if collapsed {
                theme.dir.directional_icon("chevron-right")
            } else {
                "chevron-down"
            },
            14.,
            theme.muted_foreground,
        ))
        .child(
            div()
                .font_family(theme.font_title.clone())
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

/// The check box that shows whether a paper has `tag`, and changes that. In a read-only library it is paler, and a
/// click says why nothing changes.
#[expect(clippy::too_many_arguments, reason = "one check box of one row")]
pub(crate) fn tag_checkbox(
    id: SharedString,
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    tag: &str,
    title: &str,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> Stateful<gpui::Div> {
    let (state, key, tag_name) = (state.clone(), item.key.clone(), tag.to_owned());
    let (focus, selector) = (focus_handle.clone(), id.to_string());
    list_checkbox(id, has_tag(item, tag), false, theme)
        .debug_selector(move || selector)
        .aria_label(title.to_owned())
        .when(st.is_active_library_readonly(), |d| d.opacity(0.5))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            focus.focus(window, cx);
            state.update(cx, |st, cx| st.toggle_tag_in_column(&key, &tag_name, cx));
        })
}

#[allow(clippy::too_many_arguments)]
fn render_table_row(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    item_index: usize,
    row_idx: usize,
    selected: bool,
    drag_arm: &MultiDragArm,
    cols: &[TableCol],
    total_width: f32,
    focus_handle: &FocusHandle,
    selected_child: &Rc<RefCell<Option<(String, String)>>>,
    a11y: bool,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let key = item.key.clone();
    let unread = st.is_unread(item);
    let has_children = (item.attachment_count + item.note_count) > 0;
    let expanded = has_children && st.expanded_items.contains(&item.key);

    let title_str = if item.title.trim().is_empty() {
        tr(MsgId::ListUntitledItem).to_string()
    } else {
        item.title.clone()
    };

    let hover_bg = theme.glass.row_hover;
    let selected_bg = theme.glass.row_selected;
    let twisty_hover = with_alpha(theme.foreground, 0.10);

    let state_click = state.clone();
    let key_click = key.clone();
    let focus_click = focus_handle.clone();
    let drag_arm_click = drag_arm.clone();
    let sel_child_click = selected_child.clone();
    let is_primary_active =
        st.primary_selected.as_deref() == Some(key.as_str()) && selected_child.borrow().is_none();

    let state_ctx = state.clone();
    let key_ctx = key.clone();
    let focus_ctx = focus_handle.clone();

    let several_selected = st.selected_keys.len() > 1;
    let multi_selected = selected && several_selected;
    let drag_payload = build_row_drag_payload(st, &item.key, selected, drag_arm);
    let state_drag = state.clone();
    let key_drag = key.clone();
    let drag_arm_on_drag = drag_arm.clone();

    let mut row = div()
        .id(("table-row", row_idx))
        .role(Role::Row)
        .when(a11y, |d| d.aria_label(row_name(item, &title_str)))
        .debug_selector(move || format!("table-row-{item_index}"))
        .aria_selected(selected)
        .when(has_children, |d| d.aria_expanded(expanded))
        .when(is_primary_active, |d| d.aria_active_descendant())
        .relative()
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(row_height(theme)))
        .w(px(total_width))
        .min_w(relative(1.))
        .items_center()
        .border_b_1()
        .border_color(with_alpha(theme.border, 0.40))
        .cursor_pointer()
        // The selected fill alone is too faint to see, so the row also gets an accent bar.
        .when(selected, |d| {
            d.bg(selected_bg).child(
                div()
                    .absolute()
                    .inset_s(theme.dir, px(0.))
                    .top_0()
                    .bottom_0()
                    .w(px(2.))
                    .bg(theme.primary),
            )
        })
        .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
        .when(multi_selected, |d| {
            let arm_hover = drag_arm.clone();
            let key_hover = key.clone();
            let arm_press = drag_arm.clone();
            let key_press = key.clone();
            d.on_hover(move |hovered: &bool, window: &mut Window, _cx: &mut App| {
                if arm_hover.set_hovered(&key_hover, *hovered) {
                    window.refresh();
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                move |_ev: &MouseDownEvent, _window: &mut Window, _cx: &mut App| {
                    arm_press.set_pressed(&key_press);
                },
            )
        })
        .on_drag(
            drag_payload,
            move |payload: &DragItemsPayload, _pos: Point<Pixels>, window: &mut Window, cx: &mut App| {
                drag_arm_on_drag.clear_pressed();
                let quick_copy = window.modifiers().shift;
                if quick_copy {
                    let keys = payload.keys.clone();
                    state_drag.update(cx, |st, cx| {
                        st.trigger_quick_copy_drag(&keys, cx);
                    });
                }
                let ghost = {
                    let st = state_drag.read(cx);
                    DragGhostView::for_drag(payload, st, item_index, &key_drag, quick_copy)
                };
                cx.new(|_| ghost)
            },
        )
        // With several items selected, a drag must neither split them up nor deselect them.
        .click_timing(if several_selected {
            ClickTiming::Release
        } else {
            ClickTiming::Press
        })
        .on_row_click(a11y, move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            drag_arm_click.clear_pressed();
            *sel_child_click.borrow_mut() = None;
            focus_click.focus(window, cx);
            let mods = ev.modifiers();
            let ctrl = mods.control || mods.platform;
            let shift = mods.shift;
            let mut open_url: Option<String> = None;
            state_click.update(cx, |st, cx| {
                st.select_item(key_click.clone(), item_index, shift, ctrl, cx);
                if ev.click_count() >= 2 && !shift && !ctrl {
                    let action = st
                        .items
                        .get(item_index)
                        .filter(|it| it.key == key_click)
                        .or_else(|| st.items.iter().find(|it| it.key == key_click))
                        .map(|it| {
                            if let Some(main) = st.main_file_to_open(it) {
                                let title = if it.title.trim().is_empty() {
                                    zn_ui_theme::tr(zn_i18n::MsgId::ListUntitled).to_string()
                                } else {
                                    it.title.clone()
                                };
                                (Some((main, title)), None)
                            } else {
                                (None, webpage_of(it))
                            }
                        });
                    if let Some((Some((pa_key, title)), _)) = action {
                        st.open_attachment(&pa_key, &title, &key_click, cx);
                    } else if let Some((None, Some(url))) = action {
                        open_url = Some(url);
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
                    let found = st
                        .items
                        .get(item_index)
                        .filter(|it| it.key == key_ctx)
                        .map(|it| (item_index, it.clone()))
                        .or_else(|| {
                            st.items
                                .iter()
                                .enumerate()
                                .find(|(_, it)| it.key == key_ctx)
                                .map(|(i, it)| (i, it.clone()))
                        });
                    let Some((idx, item_ctx)) = found else {
                        return;
                    };
                    if !st.is_selected(&item_ctx.key) {
                        st.select_item(item_ctx.key.clone(), idx, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 236., menu, cx);
                });
            },
        )
        .child(glow_layer_rounded(theme, 0.));

    if st.show_list_checkboxes {
        let state_cb = state.clone();
        let key_cb = key.clone();
        let focus_cb = focus_handle.clone();
        row = row.child(
            div()
                .id(("table-row-cb-cell", row_idx))
                .flex()
                .flex_none()
                .w(px(CHECKBOX_COL_W))
                .h_full()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    focus_cb.focus(window, cx);
                    let shift = ev.modifiers().shift;
                    state_cb.update(cx, |st, cx| {
                        st.toggle_select_item(key_cb.clone(), item_index, shift, cx);
                    });
                })
                .child(list_checkbox(("table-row-cb", row_idx), selected, false, theme)),
        );
    }

    let item_lang = field_str(item, "language");
    let item_lang_opt = item_lang.as_deref();

    for col in cols {
        if let Some(tag) = &col.tag {
            let id = SharedString::from(format!("table-tag-{row_idx}-{tag}"));
            row = row.child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(col.width))
                    .h_full()
                    .items_center()
                    .justify_center()
                    .child(tag_checkbox(id, state, st, item, tag, &col.label, focus_handle, theme)),
            );
            continue;
        }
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
                    let sel_child_tw = selected_child.clone();
                    let tw_ring = focus_ring_shadows(theme);
                    twisty_slot = twisty_slot.child(
                        div()
                            .id(("table-twisty", row_idx))
                            .tab_index(0)
                            .role(Role::DisclosureTriangle)
                            .aria_label(if expanded {
                                tr(MsgId::ListCollapseChildren)
                            } else {
                                tr(MsgId::ListExpandChildren)
                            })
                            .aria_expanded(expanded)
                            .flex()
                            .size(px(14.))
                            .items_center()
                            .justify_center()
                            .rounded(px(theme.radius_sm))
                            .cursor_pointer()
                            .hover(move |s| s.bg(twisty_hover))
                            .focus_visible(move |s| s.shadow(tw_ring))
                            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                state_tw.update(cx, |st, cx| {
                                    let closing = st.expanded_items.contains(&key_tw);
                                    st.toggle_item_children(&key_tw, cx);
                                    if closing {
                                        let mut slot = sel_child_tw.borrow_mut();
                                        if slot.as_ref().is_some_and(|(p, _)| p == &key_tw) {
                                            *slot = None;
                                        }
                                    }
                                });
                            })
                            .child(icon(
                                if expanded {
                                    "chevron-down"
                                } else {
                                    theme.dir.directional_icon("chevron-right")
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
                    .flex_row_dir(theme.dir)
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
                    let btn = div()
                        .id(("table-att-btn", row_idx))
                        .debug_selector(move || format!("table-att-btn-{row_idx}"))
                        .flex()
                        .h(px(24.))
                        .px(px(4.))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_att))
                        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            state_att.update(cx, |st, cx| {
                                if let Some(ref pa) = pa_opt {
                                    let main = st.main_file_of(&key_att);
                                    st.open_attachment(main.as_ref().unwrap_or(&pa.key), &title_att, &key_att, cx);
                                } else {
                                    st.toggle_item_children(&key_att, cx);
                                }
                            });
                        })
                        .child(
                            div()
                                .debug_selector(move || format!("table-att-icon-{row_idx}"))
                                .flex_none()
                                .child(icon(att_ic, 14., theme.muted_foreground)),
                        )
                        // The number hangs beside the icon, so the icons of all rows are in one line.
                        .relative()
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(gpui::relative(0.5))
                                .ml(px(14. / 2. + 3.))
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .debug_selector(move || format!("table-att-count-{row_idx}"))
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(item.attachment_count.to_string()),
                                ),
                        );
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
                let txt = cell_text(st, &col.id, item);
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

#[allow(clippy::too_many_arguments)]
fn render_table_child_row(
    state: &Entity<AppState>,
    parent_key: &str,
    parent_index: usize,
    child: &ChildSummary,
    is_main: bool,
    row_idx: usize,
    total_width: f32,
    show_checkboxes: bool,
    focus_handle: &FocusHandle,
    selected_child: &Rc<RefCell<Option<(String, String)>>>,
    a11y: bool,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let (ic_name, ic_color) = child_look(child, theme);
    let label = child_label(child);
    let hover_bg = theme.glass.row_hover;
    let selected_bg = theme.glass.row_selected;
    let is_attachment = child.item_type == "attachment";
    let child_selected = selected_child
        .borrow()
        .as_ref()
        .is_some_and(|(pk, ck)| pk == parent_key && ck == &child.key);

    let state_c = state.clone();
    let child_key = child.key.clone();
    let child_type = child.item_type.clone();
    let child_title = label.clone();
    let p_key = parent_key.to_owned();
    let focus_c = focus_handle.clone();
    let sel_child_c = selected_child.clone();
    let (state_menu, focus_menu, sel_child_menu) = (state.clone(), focus_handle.clone(), selected_child.clone());
    let (p_key_menu, child_menu, child_open) = (parent_key.to_owned(), child.clone(), child.clone());

    div()
        .id(("table-child-row", row_idx))
        .debug_selector(|| "table-child-row".into())
        .role(Role::Row)
        .when(a11y, |d| {
            d.aria_label(format!(
                "{label}, {}",
                if is_main {
                    tr(MsgId::ListChildMainFile)
                } else if is_attachment {
                    tr(MsgId::ListChildAttachment)
                } else {
                    tr(MsgId::ListChildNote)
                }
            ))
        })
        .aria_selected(child_selected)
        .when(child_selected, |d| d.aria_active_descendant())
        .relative()
        .flex()
        .flex_none()
        .h(px(row_height(theme)))
        .w(px(total_width))
        .min_w(relative(1.))
        .items_center()
        .gap(px(6.))
        .pl(px(36. + if show_checkboxes { CHECKBOX_COL_W } else { 0. }))
        .pr(px(12.))
        .border_b_1()
        .border_color(with_alpha(theme.border, 0.40))
        .cursor_pointer()
        .when(child_selected, |d| {
            d.bg(selected_bg).child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.))
                    .bg(theme.primary),
            )
        })
        .when(!child_selected, |d| d.hover(move |s| s.bg(hover_bg)))
        .on_row_click(a11y, move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            focus_c.focus(window, cx);
            *sel_child_c.borrow_mut() = Some((p_key.clone(), child_key.clone()));
            state_c.update(cx, |st, cx| {
                crate::select_child_in_state(
                    st,
                    parent_index,
                    &p_key,
                    &child_key,
                    &child_type,
                    true,
                    cx,
                );
                if ev.click_count() == 2 && child_type == "attachment" {
                    st.open_child(&p_key, &child_title, &child_open, cx);
                }
            });
        })
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            focus_menu.focus(window, cx);
            *sel_child_menu.borrow_mut() = Some((p_key_menu.clone(), child_menu.key.clone()));
            state_menu.update(cx, |st, cx| {
                crate::open_child_menu(st, parent_index, &p_key_menu, &child_menu, ev.position, cx);
            });
        })
        .child(icon(ic_name, 14., ic_color))
        .child(
            div()
                .min_w_0()
                .text_size(px(13. * theme.scale))
                .text_color(with_alpha(theme.foreground, 0.85))
                .truncate()
                .child(label),
        )
        .when(is_main, |d| d.child(main_file_label(theme)))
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

    #[test]
    fn fit_columns_to_window_shares_pane_width_without_overflow() {
        let cols: Vec<TableCol> = ALL_COLUMNS
            .iter()
            .take(10)
            .map(|spec| TableCol {
                id: spec.id.to_owned(),
                label: spec.label.to_owned(),
                sort_key: spec.sort_key.map(str::to_owned),
                width: spec.default_width,
                align: spec.align,
                header_icon: spec.header_icon,
                plugin_id: None,
                tag: None,
            })
            .collect();

        let pane_w = 800.0;
        let fitted = fit_columns_to_window_widths(&cols, pane_w);
        assert_eq!(fitted.len(), cols.len());
        let sum: f32 = fitted.iter().map(|(_, w)| *w).sum();
        assert!(
            sum <= pane_w && (pane_w - sum).abs() <= 1.0,
            "expected sum close to {pane_w}, got {sum}"
        );
        for (_, w) in &fitted {
            assert!(*w >= MIN_COL_WIDTH && *w <= MAX_COL_WIDTH, "width {w} out of bounds");
        }
        // Title was widest before fitting and should remain wider than Year after fitting.
        let title_w = fitted.iter().find(|(id, _)| id == "title").unwrap().1;
        let year_w = fitted.iter().find(|(id, _)| id == "year").unwrap().1;
        assert!(title_w > year_w, "title ({title_w}) should stay wider than year ({year_w})");
    }

    #[test]
    fn horizontal_thumb_geometry_hides_when_columns_fit_and_maps_scroll_range() {
        assert_eq!(hthumb_geometry(800.0, 900.0, 0.0, 900.0), None);
        assert_eq!(hthumb_geometry(900.0, 900.0, 0.0, 900.0), None);
        let t = hthumb_geometry(1800.0, 900.0, 450.0, 900.0).unwrap();
        assert!((t.len - 450.0).abs() < 0.01);
        assert!((t.left - 225.0).abs() < 0.01);
        assert!((hoffset_for_thumb_left(&t, t.travel) - 900.0).abs() < 0.01);
    }

    #[test]
    fn column_header_menu_includes_autofit_and_fit_to_window_actions() {
        let visible: Vec<String> = vec!["title".into(), "creator".into(), "year".into()];
        let items = column_picker_menu(&visible, &[], &[], Some("creator"));
        let labels: Vec<&str> = items
            .iter()
            .filter_map(|it| match it {
                zn_ui_state::PopupMenuItem::Action { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"Autofit this column"));
        assert!(labels.contains(&"Autofit all columns"));
        assert!(labels.contains(&"Fit columns to window"));
        assert!(labels.contains(&"Restore Default Columns"));

        // Right-clicking empty header area omits "Autofit this column"
        let empty_items = column_picker_menu(&visible, &[], &[], None);
        let empty_labels: Vec<&str> = empty_items
            .iter()
            .filter_map(|it| match it {
                zn_ui_state::PopupMenuItem::Action { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert!(!empty_labels.contains(&"Autofit this column"));
        assert!(empty_labels.contains(&"Autofit all columns"));
        assert!(empty_labels.contains(&"Fit columns to window"));
    }
}
