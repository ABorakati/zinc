//! A draggable scrollbar for the item list (cards and table), with a small label beside the thumb
//! that names the group (or, for an ungrouped list, the sort value) at the top of the view.
//!
//! Behaviour follows the earlier app (`gpui-ui/src/cards/ListScrollbar.tsx` and the scroll pill in
//! `CardList.tsx`):
//! - a thin thumb at the right edge that widens on hover; a 14 px strip takes the mouse;
//! - pressing the thumb and moving drags it, keeping the point that was grabbed;
//! - pressing the empty track jumps so the thumb centres on the pointer, and the drag carries on;
//! - while dragging, and for a moment after the wheel stops, a pill beside the thumb names the group
//!   at the top of the view (with its item count), or the sort value / item position when ungrouped.
//!
//! Everything is computed from a [`ScrollModel`]: the running height of every row, built from each
//! card's own height and fixed header, child and table row heights (plus an allowance for rows that
//! are still loading in the background). Finding the row or group at a scroll position is a binary
//! search, so dragging stays instant with tens of thousands of items.

use std::time::Duration;

use gpui::{
    AnyElement, AsyncApp, Bounds, Context, InteractiveElement, IntoElement, ListOffset,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, WeakEntity, div, point, px, size,
};
use zn_ui_state::{ItemSummary, ViewMode};
use zn_ui_theme::bidi::safe_truncate_chars;
use zn_ui_theme::{
    LogicalStyled, ThemeTokens, format_number, localized_item_type_label, with_alpha,
};

use crate::ItemsPaneView;
use crate::rows::ListRow;
use crate::groups::field_str;

/// Width of the strip that takes the mouse (the painted thumb sits inside it).
pub(crate) const STRIP_W: f32 = 14.0;
/// Thumb width at rest and while hovered or dragged.
const THUMB_IDLE_W: f32 = 4.0;
const THUMB_ACTIVE_W: f32 = 8.0;
/// Smallest thumb, so it stays easy to grab in a very long list.
const MIN_THUMB: f32 = 28.0;
/// How long the label stays after the wheel stops.
const LABEL_HIDE_MS: u64 = 700;
/// Lists shorter than this never show the label while the wheel scrolls (dragging always does).
const MIN_ROWS_FOR_WHEEL_LABEL: usize = 40;
/// Height of a group header row in the card list, before the UI scale: 27 px of text line plus the
/// header's padding and borders.
const CARD_HEADER_H: f32 = 49.0;
/// Fixed height of a child (attachment or note) row in the card list, before the UI scale: the
/// row's two lines of text (or its 28 px icon box, the taller) plus its padding and the gap.
const CARD_CHILD_H: f32 = 60.0;
const CARD_CHILD_H_COMPACT: f32 = 50.0;
/// Extra height below the last child of an expanded card, before the UI scale: the space that
/// brings its bottom padding up to a card's own (7 px), the card's 1 px divider and the 2 px
/// the list row leaves below it.
const CARD_CHILD_TAIL: f32 = 10.0;

/// Height of a child row in the card list, combining unscaled padding/borders with the scaled
/// two-line text body so child rows never clip in compact mode or at small UI scales.
pub(crate) fn card_child_height(compact: bool, scale: f32) -> f32 {
    let chrome = if compact { 16.0 } else { 22.0 };
    let body = (36.0 * scale).ceil().max(28.0);
    (chrome + body + 2.0).max((if compact { CARD_CHILD_H_COMPACT } else { CARD_CHILD_H }) * scale)
}

/// Extra height of the last child row of an expanded card (see `CARD_CHILD_TAIL`).
pub(crate) fn card_child_tail(scale: f32) -> f32 {
    CARD_CHILD_TAIL * scale
}

// ---------------------------------------------------------------------------------------------
// Pure geometry
// ---------------------------------------------------------------------------------------------

/// Where the thumb sits in the track, all in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Thumb {
    /// Distance from the top of the track to the top of the thumb.
    pub top: f32,
    pub len: f32,
    /// How far the top of the thumb can travel (`track - len`).
    pub travel: f32,
    /// Largest scroll offset of the content (`content - viewport`).
    pub max_offset: f32,
}

/// Thumb size and position for `content` pixels of rows seen through a `viewport`, scrolled down by
/// `offset`. `None` when everything fits (nothing to scroll) or there is no track yet.
pub(crate) fn thumb_geometry(content: f32, viewport: f32, offset: f32, track: f32) -> Option<Thumb> {
    if !(content.is_finite() && viewport.is_finite() && offset.is_finite() && track.is_finite()) {
        return None;
    }
    let content_f64 = f64::from(content);
    let viewport_f64 = f64::from(viewport);
    let offset_f64 = f64::from(offset);
    let track_f64 = f64::from(track);
    if track_f64 <= 0.0 || viewport_f64 <= 0.0 || content_f64 <= viewport_f64 + 0.5 {
        return None;
    }
    let min_thumb = f64::from(MIN_THUMB).min(track_f64);
    let len_f64 = (track_f64 * viewport_f64 / content_f64).clamp(min_thumb, track_f64);
    let travel_f64 = (track_f64 - len_f64).max(0.0);
    let max_offset_f64 = content_f64 - viewport_f64;
    let max_offset = max_offset_f64 as f32;
    let frac = if offset >= max_offset {
        1.0
    } else {
        (offset_f64 / max_offset_f64).clamp(0.0, 1.0)
    };
    Some(Thumb {
        top: (frac * travel_f64) as f32,
        len: len_f64 as f32,
        travel: travel_f64 as f32,
        max_offset,
    })
}

/// The scroll offset that puts the top of the thumb at `thumb_top` (clamped to the track).
pub(crate) fn offset_for_thumb_top(thumb: &Thumb, thumb_top: f32) -> f32 {
    if !(thumb_top.is_finite() && thumb.travel.is_finite() && thumb.max_offset.is_finite()) {
        return 0.0;
    }
    let travel = f64::from(thumb.travel);
    if travel <= 0.0 {
        return 0.0;
    }
    let frac = (f64::from(thumb_top) / travel).clamp(0.0, 1.0);
    (frac * f64::from(thumb.max_offset)) as f32
}

/// Running heights of every row of the list, and where the group headers are.
#[derive(Debug, Clone, Default)]
pub(crate) struct ScrollModel {
    /// `tops[i]` is the `f64` distance from the top of the list to the top of row `i`; one longer
    /// than the row count, so the last entry is the exact height of all loaded rows without `f32`
    /// mantissa drift past 16.7M px.
    tops: Vec<f64>,
    /// Row numbers of the group headers, ascending.
    headers: Vec<usize>,
    /// Allowance for rows that have not loaded yet.
    tail: f64,
}

impl ScrollModel {
    pub(crate) fn new(
        heights: impl IntoIterator<Item = f32>,
        headers: Vec<usize>,
        tail: f32,
    ) -> Self {
        let iter = heights.into_iter();
        let mut tops = Vec::with_capacity(iter.size_hint().0 + 1);
        let mut y = 0.0_f64;
        tops.push(y);
        for h in iter {
            if h.is_finite() {
                y += f64::from(h).max(0.0);
            }
            tops.push(y);
        }
        let tail = if tail.is_finite() { f64::from(tail).max(0.0) } else { 0.0 };
        Self { tops, headers, tail }
    }

    pub(crate) fn rows(&self) -> usize {
        self.tops.len().saturating_sub(1)
    }

    /// Exact `f64` height of the rows that are loaded.
    pub(crate) fn loaded_height_f64(&self) -> f64 {
        self.tops.last().copied().unwrap_or(0.0)
    }

    /// Height of the rows that are loaded.
    #[allow(dead_code, reason = "f32 compatibility shim over f64 ScrollModel")]
    pub(crate) fn loaded_height(&self) -> f32 {
        self.loaded_height_f64() as f32
    }

    /// Exact `f64` height of the whole list, counting rows still loading.
    pub(crate) fn total_height_f64(&self) -> f64 {
        self.loaded_height_f64() + self.tail
    }

    /// Height of the whole list, counting rows still loading.
    pub(crate) fn total_height(&self) -> f32 {
        self.total_height_f64() as f32
    }

    pub(crate) fn has_groups(&self) -> bool {
        !self.headers.is_empty()
    }

    /// The row at `f64` distance `y` from the top, and how far into that row `y` falls.
    pub(crate) fn row_at_f64(&self, y: f64) -> (usize, f64) {
        let rows = self.rows();
        if rows == 0 {
            return (0, 0.0);
        }
        let y = y.max(0.0);
        // Last row whose top is at or above `y`.
        let ix = self.tops[..rows].partition_point(|&t| t <= y).saturating_sub(1);
        let row_h = (self.tops[ix + 1] - self.tops[ix]).max(0.0);
        (ix, (y - self.tops[ix]).min(row_h).max(0.0))
    }

    /// The row at distance `y` from the top, and how far into that row `y` falls.
    #[allow(dead_code, reason = "f32 compatibility shim over f64 ScrollModel")]
    pub(crate) fn row_at(&self, y: f32) -> (usize, f32) {
        let (row, within) = self.row_at_f64(f64::from(y));
        (row, within as f32)
    }

    /// Exact `f64` scroll offset of a position `within` pixels into `row`.
    pub(crate) fn offset_of_f64(&self, row: usize, within: f64) -> f64 {
        let rows = self.rows();
        if row >= rows {
            return self.loaded_height_f64();
        }
        let row_h = (self.tops[row + 1] - self.tops[row]).max(0.0);
        self.tops[row] + within.max(0.0).min(row_h)
    }

    /// Scroll offset of a position `within` pixels into `row`.
    #[allow(dead_code, reason = "f32 compatibility shim over f64 ScrollModel")]
    pub(crate) fn offset_of(&self, row: usize, within: f32) -> f32 {
        self.offset_of_f64(row, f64::from(within)) as f32
    }

    /// The group header row that `row` belongs to: the last header at or above it.
    pub(crate) fn group_header_at(&self, row: usize) -> Option<usize> {
        let n = self.headers.partition_point(|&h| h <= row);
        n.checked_sub(1).map(|i| self.headers[i])
    }
}

/// Row model for the card list: group headers and expanded child rows have fixed heights, and
/// every card its own (`item_h` of the card's item index), so the model's running heights match
/// the list exactly. Rows still loading count `est_unloaded_h` each.
#[cfg(test)]
pub(crate) fn card_model(
    rows: &[ListRow],
    item_h: impl Fn(usize) -> f32,
    est_unloaded_h: f32,
    header_h: f32,
    child_h: f32,
    last_child_tail: f32,
    unloaded_rows: usize,
) -> ScrollModel {
    let mut tops = Vec::with_capacity(rows.len() + 1);
    let mut headers = Vec::new();
    let mut y = 0.0_f64;
    tops.push(y);
    for (i, r) in rows.iter().enumerate() {
        let h = match r {
            ListRow::GroupHeader { .. } => {
                headers.push(i);
                f64::from(header_h)
            }
            ListRow::Item { item_index, .. } => f64::from(item_h(*item_index)),
            ListRow::Child { is_last, .. } => {
                f64::from(child_h) + if *is_last { f64::from(last_child_tail) } else { 0.0 }
            }
        };
        if h.is_finite() {
            y += h.max(0.0);
        }
        tops.push(y);
    }
    let est = if est_unloaded_h.is_finite() { f64::from(est_unloaded_h).max(0.0) } else { 0.0 };
    ScrollModel {
        tops,
        headers,
        tail: (unloaded_rows as f64 * est).max(0.0),
    }
}

/// Single-pass card list scrollbar model: evaluates `item_h` at most once per visible item row,
/// computes the average card height in the same pass for unloaded tail estimation, and returns
/// `(ScrollModel, avg_item_h)` so the caller can reuse both for `CardListSyncState` and list
/// height hints without measuring every item twice.
pub(crate) fn card_model_single_pass(
    rows: &[ListRow],
    mut item_h: impl FnMut(usize) -> f32,
    fallback_unloaded_h: f32,
    header_h: f32,
    child_h: f32,
    last_child_tail: f32,
    unloaded_rows: usize,
) -> (ScrollModel, f32) {
    let mut tops = Vec::with_capacity(rows.len() + 1);
    let mut headers = Vec::new();
    let mut y = 0.0_f64;
    let mut item_sum = 0.0_f64;
    let mut item_count = 0usize;
    tops.push(y);
    for (i, r) in rows.iter().enumerate() {
        let h = match r {
            ListRow::GroupHeader { .. } => {
                headers.push(i);
                f64::from(header_h)
            }
            ListRow::Item { item_index, .. } => {
                let raw = item_h(*item_index);
                let ih = if raw.is_finite() { f64::from(raw).max(0.0) } else { 0.0 };
                item_sum += ih;
                item_count += 1;
                ih
            }
            ListRow::Child { is_last, .. } => {
                f64::from(child_h) + if *is_last { f64::from(last_child_tail) } else { 0.0 }
            }
        };
        if h.is_finite() {
            y += h.max(0.0);
        }
        tops.push(y);
    }
    let fallback = if fallback_unloaded_h.is_finite() {
        f64::from(fallback_unloaded_h).max(0.0)
    } else {
        0.0
    };
    let avg_item_h_f64 = if item_count > 0 {
        item_sum / item_count as f64
    } else {
        fallback
    };
    let model = ScrollModel {
        tops,
        headers,
        tail: (unloaded_rows as f64 * avg_item_h_f64).max(0.0),
    };
    (model, avg_item_h_f64 as f32)
}

/// Row model for the table: every row is the same height.
pub(crate) fn table_model(rows: &[ListRow], row_h: f32, unloaded_rows: usize) -> ScrollModel {
    let headers = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, ListRow::GroupHeader { .. }))
        .map(|(i, _)| i)
        .collect();
    let mut model = ScrollModel::new(std::iter::repeat_n(row_h, rows.len()), headers, 0.0);
    let rh = if row_h.is_finite() { f64::from(row_h).max(0.0) } else { 0.0 };
    model.tail = (unloaded_rows as f64 * rh).max(0.0);
    model
}

// ---------------------------------------------------------------------------------------------
// The label
// ---------------------------------------------------------------------------------------------

/// Text of the pill beside the thumb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScrollLabel {
    pub title: String,
    pub detail: Option<String>,
}

/// What a list row stands for, as far as the label cares.
pub(crate) enum RowRef<'a> {
    Header { label: &'a str, count: i64 },
    Item(usize),
    Child(usize),
}

pub(crate) fn row_ref(row: &ListRow) -> RowRef<'_> {
    match row {
        ListRow::GroupHeader { label, count, .. } => RowRef::Header { label, count: *count },
        ListRow::Item { item_index, .. } => RowRef::Item(*item_index),
        ListRow::Child { parent_index, .. } => RowRef::Child(*parent_index),
    }
}

/// "1 item" / "214 items".
pub(crate) fn items_phrase(count: i64) -> String {
    let formatted = format_number(count);
    zn_ui_theme::tr_plural(
        zn_i18n::MsgId::ListScrollbarItemsCount,
        count.max(0) as u64,
        &[("formatted", zn_i18n::Arg::Text(&formatted))],
    )
    .to_string()
}

/// The value of the primary sort column for an item, shortened for the pill. `None` when the item
/// has nothing in that column.
pub(crate) fn sort_value_label(item: &ItemSummary, key: &str) -> Option<String> {
    let raw: String = match key {
        "title" => {
            let first = item.title.trim().chars().next()?;
            return Some(first.to_uppercase().collect());
        }
        "year" => item.year.map(|y| y.to_string()).unwrap_or_default(),
        "dateAdded" => item.date_added.clone(),
        "dateModified" => field_str(item, "dateModified").unwrap_or_default(),
        "creator" | "firstAuthor" => item.creators_summary.clone(),
        "publication" => item.publication.clone().unwrap_or_default(),
        "itemType" => localized_item_type_label(&item.item_type).to_string(),
        other => field_str(item, other).unwrap_or_default(),
    };
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    if key.to_ascii_lowercase().contains("date") || key == "year" {
        let year: String = v.chars().take(4).collect();
        if year.len() == 4 && year.chars().all(|c| c.is_ascii_digit()) {
            return Some(year);
        }
        return Some(v.chars().take(12).collect());
    }
    Some(safe_truncate_chars(v, 28))
}

/// The label for the row at the top of the view. Grouped lists name the group; ungrouped lists
/// show the sort value of the first visible item, or its position when there is none.
pub(crate) fn scroll_label<'a>(
    model: &ScrollModel,
    row: usize,
    row_ref: impl Fn(usize) -> Option<RowRef<'a>>,
    items: &[ItemSummary],
    sort_key: Option<&str>,
    total_items: i64,
) -> Option<ScrollLabel> {
    if model.has_groups() {
        let header = model.group_header_at(row)?;
        return match row_ref(header)? {
            RowRef::Header { label, count } => Some(ScrollLabel {
                title: label.to_owned(),
                detail: Some(items_phrase(count)),
            }),
            _ => None,
        };
    }
    let index = match row_ref(row)? {
        RowRef::Item(i) | RowRef::Child(i) => i,
        RowRef::Header { label, .. } => {
            return Some(ScrollLabel { title: label.to_owned(), detail: None });
        }
    };
    let item = items.get(index)?;
    if let Some(value) = sort_key.and_then(|k| sort_value_label(item, k)) {
        return Some(ScrollLabel { title: value, detail: None });
    }
    let total = total_items.max(items.len() as i64);
    let item_num = format_number(index as i64 + 1);
    let total_num = format_number(total);
    Some(ScrollLabel {
        title: zn_ui_theme::tf(
            zn_i18n::MsgId::ListScrollbarItemN,
            &[("num", zn_i18n::Arg::Text(&item_num))],
        )
        .to_string(),
        detail: Some(
            zn_ui_theme::tf(
                zn_i18n::MsgId::ListScrollbarOfTotal,
                &[("total", zn_i18n::Arg::Text(&total_num))],
            )
            .to_string(),
        ),
    })
}

// ---------------------------------------------------------------------------------------------
// State and behaviour on the items pane
// ---------------------------------------------------------------------------------------------

/// Everything the scrollbar remembers between frames.
pub(crate) struct ScrollbarState {
    pub(crate) mode: ViewMode,
    /// Which results `model` is for, while those of a full-text or semantic search are on screen.
    pub(crate) results: Option<((u64, u64), usize, u32)>,
    pub(crate) model: ScrollModel,
    pub(crate) card_sync: crate::cards::CardListSyncState,
    pub(crate) drag_arm: crate::drag::MultiDragArm,
    /// Distance from the top of the thumb to where it was grabbed, while dragging.
    drag_grab: Option<f32>,
    hovered: bool,
    label_visible: bool,
    pub(crate) label: Option<ScrollLabel>,
    last_offset: Option<f64>,
    generation: u64,
    timer_running: bool,
}

impl Default for ScrollbarState {
    fn default() -> Self {
        Self {
            mode: ViewMode::Cards,
            results: None,
            model: ScrollModel::default(),
            card_sync: crate::cards::CardListSyncState::default(),
            drag_arm: crate::drag::MultiDragArm::default(),
            drag_grab: None,
            hovered: false,
            label_visible: false,
            label: None,
            last_offset: None,
            generation: 0,
            timer_running: false,
        }
    }
}

impl ScrollbarState {
    pub(crate) fn dragging(&self) -> bool {
        self.drag_grab.is_some()
    }
}

/// Where the list is, in window coordinates, and how far it has scrolled in model pixels.
struct Metrics {
    viewport: Bounds<Pixels>,
    offset: f64,
    /// Largest offset the loaded rows can reach.
    loaded_max: f64,
}

/// Track and thumb rectangles in window coordinates. Used by tests and diagnostics.
#[derive(Debug, Clone, Copy)]
pub struct ScrollbarGeometry {
    pub track: Bounds<Pixels>,
    pub thumb: Bounds<Pixels>,
}

impl ItemsPaneView {
    /// A list's bounds as laid out are shifted by the elastic stretch, the scrollbar strip is
    /// not: take the shift out so pointer positions still map onto the thumb.
    fn unstretched(&self, mut bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        bounds.origin.y -= px(self.elastic.stretch());
        bounds
    }

    /// The list of cards or results that the scrollbar and the coasting move.
    pub(crate) fn scrolled_list(&self) -> &gpui::ListState {
        if self.scrollbar.results.is_some() { &self.results_list } else { &self.card_list_state }
    }

    fn scroll_metrics(&self) -> Option<Metrics> {
        let model = &self.scrollbar.model;
        let loaded_max_of = |viewport: f64| (model.loaded_height_f64() - viewport).max(0.0);
        match self.scrollbar.mode {
            ViewMode::Cards => {
                let viewport = self.unstretched(self.scrolled_list().viewport_bounds());
                let vh = f64::from(f32::from(viewport.size.height));
                if vh <= 0.0 {
                    return None;
                }
                let loaded_max = loaded_max_of(vh);
                let at = self.scrolled_list().logical_scroll_top();
                let mut offset = model
                    .offset_of_f64(at.item_ix, f64::from(f32::from(at.offset_in_item)));
                // The real rows may be a little taller or shorter than the model's; at the very
                // end the thumb must still touch the bottom of the track.
                if self.scrolled_list().is_scrolled_to_end() == Some(true) {
                    offset = loaded_max;
                }
                Some(Metrics { viewport, offset: offset.min(loaded_max), loaded_max })
            }
            ViewMode::Table => {
                let handle = self.table_scroll_handle.0.borrow();
                let viewport = self.unstretched(handle.base_handle.bounds());
                let vh = f64::from(f32::from(viewport.size.height));
                if vh <= 0.0 {
                    return None;
                }
                let loaded_max = loaded_max_of(vh);
                // The table's real rows need not be as tall as the model's estimate: read the
                // scroll position as a share of the table's own scroll range, so the thumb sits at
                // the bottom exactly when the table is at its end.
                let real_max = f64::from(f32::from(handle.base_handle.max_offset().y));
                let real = -f64::from(f32::from(handle.base_handle.offset().y));
                let offset = if real_max > 0.0 {
                    (real / real_max).clamp(0.0, 1.0) * loaded_max
                } else {
                    0.0
                };
                Some(Metrics { viewport, offset, loaded_max })
            }
        }
    }

    fn current_thumb(&self, m: &Metrics) -> Option<Thumb> {
        let track = f32::from(m.viewport.size.height);
        thumb_geometry(self.scrollbar.model.total_height(), track, m.offset as f32, track)
    }

    /// Scroll the list so `offset` pixels of rows are above the top of the view.
    fn scroll_to_offset(&mut self, offset: f64, loaded_max: f64) {
        match self.scrollbar.mode {
            ViewMode::Cards => {
                if offset >= loaded_max - 0.5 {
                    self.scrolled_list().scroll_to_end();
                } else {
                    let (row, within) = self.scrollbar.model.row_at_f64(offset);
                    self.scrolled_list().scroll_to(ListOffset {
                        item_ix: row,
                        offset_in_item: px(within as f32),
                    });
                }
            }
            ViewMode::Table => {
                // The same share of the table's own scroll range (see `scroll_metrics`), so
                // dragging the thumb to the bottom reaches the last row.
                let handle = self.table_scroll_handle.0.borrow();
                let x = handle.base_handle.offset().x;
                let real_max = f64::from(f32::from(handle.base_handle.max_offset().y));
                let share = if loaded_max > 0.0 { (offset / loaded_max).clamp(0.0, 1.0) } else { 0.0 };
                handle.base_handle.set_offset(point(x, px(-((share * real_max) as f32))));
            }
        }
    }

    fn on_scrollbar_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        self.inertia.cancel();
        let Some(m) = self.scroll_metrics() else { return };
        let Some(thumb) = self.current_thumb(&m) else { return };
        let y = f32::from(ev.position.y - m.viewport.origin.y);
        let grab = if y >= thumb.top && y <= thumb.top + thumb.len {
            y - thumb.top
        } else {
            // On the empty track: jump so the thumb centres on the pointer, then keep dragging.
            let grab = thumb.len / 2.0;
            let off = f64::from(offset_for_thumb_top(&thumb, y - grab));
            self.scroll_to_offset(off, m.loaded_max);
            grab
        };
        self.scrollbar.drag_grab = Some(grab);
        self.scrollbar.label_visible = true;
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn on_scrollbar_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(grab) = self.scrollbar.drag_grab else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            // The button was let go outside the window.
            self.end_scrollbar_drag(cx);
            return;
        }
        let Some(m) = self.scroll_metrics() else { return };
        let Some(thumb) = self.current_thumb(&m) else { return };
        let y = f32::from(ev.position.y - m.viewport.origin.y);
        let off = f64::from(offset_for_thumb_top(&thumb, y - grab));
        self.scroll_to_offset(off, m.loaded_max);
        cx.notify();
    }

    pub(crate) fn end_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        if self.scrollbar.drag_grab.take().is_some() {
            // The label lingers a moment after the drag, like after the wheel.
            self.scrollbar.generation += 1;
            self.ensure_label_timer(cx);
            cx.notify();
        }
    }

    /// Show the label while the list moves, and hide it a moment after it stops.
    fn note_scroll_position(&mut self, offset: f64, cx: &mut Context<Self>) {
        let prev = self.scrollbar.last_offset.replace(offset);
        let moved = prev.is_some_and(|p| (p - offset).abs() > 0.5);
        if moved
            && !self.scrollbar.dragging()
            && self.scrollbar.model.rows() >= MIN_ROWS_FOR_WHEEL_LABEL
        {
            self.scrollbar.label_visible = true;
            self.scrollbar.generation += 1;
            self.ensure_label_timer(cx);
        }
    }

    fn ensure_label_timer(&mut self, cx: &mut Context<Self>) {
        if self.scrollbar.timer_running {
            return;
        }
        self.scrollbar.timer_running = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                let Ok(seen) = this.update(cx, |v, _| v.scrollbar.generation) else {
                    return;
                };
                cx.background_executor().timer(Duration::from_millis(LABEL_HIDE_MS)).await;
                let done = this.update(cx, |v, cx| {
                    zn_ui_theme::hot_call(|| {
                        if v.scrollbar.generation != seen || v.scrollbar.dragging() {
                            return false;
                        }
                        v.scrollbar.label_visible = false;
                        v.scrollbar.timer_running = false;
                        cx.notify();
                        true
                    })
                });
                if !matches!(done, Ok(false)) {
                    return;
                }
            }
        })
        .detach();
    }

    fn label_at(&self, row: usize, cx: &Context<Self>) -> Option<ScrollLabel> {
        if self.scrollbar.results.is_some() {
            return None;
        }
        let st = self.state.read(cx);
        let key = st.sort_levels.first().map(|l| l.key.as_str());
        match self.scrollbar.mode {
            ViewMode::Cards => scroll_label(
                &self.scrollbar.model,
                row,
                |i| self.card_rows.get(i).map(row_ref),
                &st.items,
                key,
                st.total_items,
            ),
            ViewMode::Table => scroll_label(
                &self.scrollbar.model,
                row,
                |i| self.table_rows.get(i).map(row_ref),
                &st.items,
                key,
                st.total_items,
            ),
        }
    }

    // --- diagnostics for tests ---------------------------------------------------------------

    /// Track and thumb rectangles in window coordinates, `None` when nothing scrolls.
    pub fn scrollbar_geometry(&self) -> Option<ScrollbarGeometry> {
        let m = self.scroll_metrics()?;
        let thumb = self.current_thumb(&m)?;
        let left = m.viewport.origin.x + m.viewport.size.width - px(STRIP_W);
        Some(ScrollbarGeometry {
            track: Bounds { origin: point(left, m.viewport.origin.y), size: size(px(STRIP_W), m.viewport.size.height) },
            thumb: Bounds {
                origin: point(left, m.viewport.origin.y + px(thumb.top)),
                size: size(px(STRIP_W), px(thumb.len)),
            },
        })
    }

    /// How far down the list is scrolled, from 0 (top) to 1 (end of the whole list).
    pub fn scroll_fraction(&self) -> Option<f32> {
        let m = self.scroll_metrics()?;
        let thumb = self.current_thumb(&m)?;
        let max_offset = f64::from(thumb.max_offset);
        if max_offset <= 0.0 {
            return Some(0.0);
        }
        Some((m.offset / max_offset).clamp(0.0, 1.0) as f32)
    }

    /// The text of the label beside the thumb while it is showing: `(title, detail)`.
    pub fn scroll_label_text(&self) -> Option<(String, Option<String>)> {
        let visible = self.scrollbar.dragging() || self.scrollbar.label_visible;
        if !visible {
            return None;
        }
        self.scrollbar.label.as_ref().map(|l| (l.title.clone(), l.detail.clone()))
    }

    /// Name of the group heading at or above the first visible card row (card view).
    pub fn top_visible_group(&self) -> Option<String> {
        let at = self.card_list_state.logical_scroll_top();
        self.card_rows
            .iter()
            .take(at.item_ix.saturating_add(1))
            .rev()
            .find_map(|r| match r {
                ListRow::GroupHeader { label, .. } => Some(label.clone()),
                _ => None,
            })
    }

    /// Whether the Classic (table) view is scrolled to its very end, so its last row is on screen.
    pub fn table_scrolled_to_end(&self) -> bool {
        let handle = self.table_scroll_handle.0.borrow();
        let max = f32::from(handle.base_handle.max_offset().y);
        let at = -f32::from(handle.base_handle.offset().y);
        max > 0.0 && (max - at).abs() < 1.0
    }

    /// Whether the very last card row is on screen.
    pub fn last_card_row_visible(&self) -> bool {
        let n = self.card_list_state.item_count();
        if n == 0 {
            return false;
        }
        let view = self.card_list_state.viewport_bounds();
        self.card_list_state
            .bounds_for_item(n - 1)
            .is_some_and(|b| b.bottom() <= view.bottom() + px(1.0) && b.bottom() > view.top())
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------------------------

/// How tall the scrollbar takes a result to be: it is only measured once it is drawn.
const RESULT_H: f32 = 124.0;

/// The scrollbar over the results of a full-text or semantic search.
pub(crate) fn render_results_scrollbar(
    this: &mut ItemsPaneView,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> Option<AnyElement> {
    let count = this.results_list.item_count();
    let key = (this.results_of, count, theme.scale.to_bits());
    if this.scrollbar.results != Some(key) {
        this.scrollbar.results = Some(key);
        this.scrollbar.model = ScrollModel::new(std::iter::repeat_n(RESULT_H * theme.scale, count), Vec::new(), 0.0);
        this.scrollbar_model_key = None;
    }
    render_scrollbar(this, ViewMode::Cards, theme, cx)
}

/// The scrollbar overlay for the list that is currently shown. Place it as a child of the
/// `relative()` box that holds the list. `None` when everything fits or the list has not been laid
/// out yet.
pub(crate) fn render_scrollbar(
    this: &mut ItemsPaneView,
    mode: ViewMode,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> Option<AnyElement> {
    this.scrollbar.mode = mode;
    let Some(m) = this.scroll_metrics() else {
        this.scrollbar.label = None;
        return None;
    };
    let Some(thumb) = this.current_thumb(&m) else {
        this.scrollbar.label = None;
        this.scrollbar.drag_grab = None;
        return None;
    };
    this.note_scroll_position(m.offset, cx);

    let dragging = this.scrollbar.dragging();
    let show_label = dragging || this.scrollbar.label_visible;
    this.scrollbar.label = if show_label {
        let (row, _) = this.scrollbar.model.row_at_f64(m.offset);
        this.label_at(row, cx)
    } else {
        None
    };

    let active = dragging || this.scrollbar.hovered;
    let thumb_w = if active { THUMB_ACTIVE_W } else { THUMB_IDLE_W };
    let thumb_alpha = if dragging {
        0.75
    } else if active {
        0.55
    } else {
        0.32
    };
    let track_tint = if active { with_alpha(theme.muted_foreground, 0.08) } else { gpui::transparent_black() };

    let strip = div()
        .id("zn-list-scrollbar")
        .absolute()
        .top_0()
        .inset_e(theme.dir, px(0.))
        .bottom_0()
        .w(px(STRIP_W))
        .bg(track_tint)
        .block_mouse_except_scroll()
        .on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
            if this.scrollbar.hovered != *hovered {
                this.scrollbar.hovered = *hovered;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _w, cx| this.on_scrollbar_down(ev, cx)),
        )
        // The strip blocks the mouse for what is behind it, so the list pane's own move and
        // release listeners do not hear the pointer while it is over the strip, which is where
        // a drag mostly happens: the strip listens too.
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| this.on_scrollbar_move(ev, cx)))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _ev: &MouseUpEvent, _w, cx| this.end_scrollbar_drag(cx)),
        )
        .child(
            div()
                .absolute()
                .top(px(thumb.top))
                .h(px(thumb.len))
                .inset_e(theme.dir, px(3.0))
                .w(px(thumb_w))
                .rounded_full()
                .bg(with_alpha(theme.muted_foreground, thumb_alpha)),
        );

    let mut overlay = div().absolute().top_0().left_0().size_full().child(strip);

    if let Some(label) = this.scrollbar.label.clone() {
        let pill_h = 28.0 * theme.scale;
        let track = f32::from(m.viewport.size.height);
        let pill_top = (thumb.top + thumb.len / 2.0 - pill_h / 2.0)
            .clamp(4.0, (track - pill_h - 4.0).max(4.0));
        let mut pill = div()
            .absolute()
            .top(px(pill_top))
            .inset_e(theme.dir, px(STRIP_W + 8.0))
            .h(px(pill_h))
            .max_w(px(300.0))
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(6.0))
            .rounded_full()
            .bg(theme.primary)
            .px(px(12.0))
            .shadow(theme.raised_shadow())
            .child(
                div()
                    .font_family(theme.font_title.clone())
                    .text_size(px(13.5 * theme.scale))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.primary_foreground)
                    .whitespace_nowrap()
                    .truncate()
                    .child(label.title),
            );
        if let Some(detail) = label.detail {
            pill = pill.child(
                div()
                    .flex_none()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(with_alpha(theme.primary_foreground, 0.80))
                    .whitespace_nowrap()
                    .child(detail),
            );
        }
        overlay = overlay.child(pill);
    }

    Some(overlay.into_any_element())
}

/// Fixed heights `(group header, child row, last child's extra tail)` the card list model uses
/// for the current density and UI scale.
pub(crate) fn card_heights(compact: bool, scale: f32) -> (f32, f32, f32) {
    (
        CARD_HEADER_H * scale,
        card_child_height(compact, scale),
        card_child_tail(scale),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_ui_state::ChildSummary;

    fn item(key: &str, title: &str, year: Option<i64>) -> ItemSummary {
        ItemSummary {
            key: key.into(),
            item_type: "journalArticle".into(),
            title: title.into(),
            creators_summary: "Smith et al.".into(),
            year,
            publication: Some("Nature".into()),
            date_added: "2024-03-09T10:00:00Z".into(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields: None,
            creators: None,
            tags: None,
        }
    }

    fn header(label: &str, count: i64) -> ListRow {
        ListRow::GroupHeader {
            label: label.into(),
            count,
            group_key: label.into(),
            collapsed: false,
        }
    }

    #[test]
    fn thumb_is_hidden_when_everything_fits() {
        assert_eq!(thumb_geometry(500.0, 600.0, 0.0, 600.0), None);
        assert_eq!(thumb_geometry(600.0, 600.0, 0.0, 600.0), None);
        assert_eq!(thumb_geometry(1000.0, 0.0, 0.0, 600.0), None);
        assert_eq!(thumb_geometry(1000.0, 600.0, 0.0, 0.0), None);
    }

    #[test]
    fn thumb_size_reflects_the_whole_list() {
        let t = thumb_geometry(6000.0, 600.0, 0.0, 600.0).unwrap();
        assert!((t.len - 60.0).abs() < 0.01, "a tenth of the list in view: {t:?}");
        assert_eq!(t.top, 0.0);
        assert!((t.travel - 540.0).abs() < 0.01);
        assert!((t.max_offset - 5400.0).abs() < 0.01);
    }

    #[test]
    fn thumb_never_shrinks_below_the_minimum() {
        let t = thumb_geometry(10_000_000.0, 600.0, 0.0, 600.0).unwrap();
        assert_eq!(t.len, MIN_THUMB);
    }

    #[test]
    fn thumb_position_tracks_the_offset_and_clamps() {
        let at = |off| thumb_geometry(6000.0, 600.0, off, 600.0).unwrap().top;
        assert_eq!(at(0.0), 0.0);
        assert!((at(2700.0) - 270.0).abs() < 0.01, "halfway down is halfway along the track");
        assert!((at(5400.0) - 540.0).abs() < 0.01, "the end is the bottom of the track");
        assert!((at(99_999.0) - 540.0).abs() < 0.01);
        assert_eq!(at(-50.0), 0.0);
    }

    #[test]
    fn thumb_to_offset_round_trips() {
        let t = thumb_geometry(6000.0, 600.0, 0.0, 600.0).unwrap();
        assert_eq!(offset_for_thumb_top(&t, 0.0), 0.0);
        assert!((offset_for_thumb_top(&t, 270.0) - 2700.0).abs() < 0.01);
        assert!((offset_for_thumb_top(&t, 540.0) - 5400.0).abs() < 0.01);
        assert!((offset_for_thumb_top(&t, 9999.0) - 5400.0).abs() < 0.01, "clamped to the end");
        assert_eq!(offset_for_thumb_top(&t, -30.0), 0.0);
        for off in [0.0, 13.0, 777.0, 4321.0, 5400.0] {
            let top = thumb_geometry(6000.0, 600.0, off, 600.0).unwrap().top;
            assert!((offset_for_thumb_top(&t, top) - off).abs() < 0.01);
        }
    }

    fn sample_model() -> ScrollModel {
        // header 40, three rows of 100, header 40, two rows of 100, header 40, one row of 100
        ScrollModel::new(
            [40.0, 100.0, 100.0, 100.0, 40.0, 100.0, 100.0, 40.0, 100.0],
            vec![0, 4, 7],
            0.0,
        )
    }

    #[test]
    fn model_finds_the_row_at_a_position() {
        let m = sample_model();
        assert_eq!(m.rows(), 9);
        assert_eq!(m.loaded_height(), 720.0);
        assert_eq!(m.row_at(0.0), (0, 0.0));
        assert_eq!(m.row_at(39.9).0, 0);
        assert_eq!(m.row_at(40.0), (1, 0.0));
        assert_eq!(m.row_at(155.0), (2, 15.0));
        assert_eq!(m.row_at(340.0), (4, 0.0));
        assert_eq!(m.row_at(10_000.0).0, 8, "past the end is the last row");
        assert_eq!(m.row_at(-5.0), (0, 0.0));
    }

    #[test]
    fn model_offsets_round_trip_through_rows() {
        let m = sample_model();
        for y in [0.0, 12.5, 40.0, 199.0, 340.0, 500.0, 679.0] {
            let (row, within) = m.row_at(y);
            assert!((m.offset_of(row, within) - y).abs() < 0.001, "y={y}");
        }
        assert_eq!(m.offset_of(99, 0.0), 720.0, "past the last row is the end");
    }

    #[test]
    fn model_maps_rows_to_their_group_header() {
        let m = sample_model();
        assert_eq!(m.group_header_at(0), Some(0));
        assert_eq!(m.group_header_at(3), Some(0));
        assert_eq!(m.group_header_at(4), Some(4));
        assert_eq!(m.group_header_at(6), Some(4));
        assert_eq!(m.group_header_at(7), Some(7));
        assert_eq!(m.group_header_at(8), Some(7));
        assert_eq!(m.group_header_at(500), Some(7));
        let ungrouped = ScrollModel::new([10.0, 10.0], vec![], 0.0);
        assert_eq!(ungrouped.group_header_at(1), None);
        assert!(!ungrouped.has_groups());
    }

    #[test]
    fn unloaded_rows_count_towards_the_total_but_not_the_reachable_end() {
        let m = ScrollModel::new([100.0; 10], vec![], 4000.0);
        assert_eq!(m.loaded_height(), 1000.0);
        assert_eq!(m.total_height(), 5000.0);
        let loaded = thumb_geometry(m.loaded_height(), 500.0, 0.0, 500.0).unwrap();
        let whole = thumb_geometry(m.total_height(), 500.0, 0.0, 500.0).unwrap();
        assert!(whole.len < loaded.len, "the thumb is sized for the whole list while it loads");
    }

    #[test]
    fn position_to_group_is_fast_on_a_large_list() {
        // 12,000 cards in 240 groups of 50: the lookup is a binary search over the headers.
        let mut rows = Vec::new();
        for g in 0..240 {
            rows.push(header(&format!("Group {g}"), 50));
            for i in 0..50 {
                rows.push(ListRow::Item { item_index: g * 50 + i, expanded: false });
            }
        }
        let model = card_model(&rows, |_| 132.0, 132.0, 49.0, 36.0, 0.0, 0);
        assert_eq!(model.rows(), 240 * 51);
        let start = std::time::Instant::now();
        let mut hits = 0usize;
        for step in 0..200_000 {
            let y = (step as f32 / 200_000.0) * model.loaded_height();
            let (row, _) = model.row_at(y);
            hits += model.group_header_at(row).unwrap_or(0) % 7;
        }
        assert!(hits > 0);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "200,000 lookups took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn card_model_uses_each_row_kind_height() {
        let rows = vec![
            header("2024", 2),
            ListRow::Item { item_index: 0, expanded: true },
            ListRow::Child {
                parent_index: 0,
                parent_key: "A".into(),
                child: ChildSummary {
                    key: "C".into(),
                    item_type: "note".into(),
                    title: "n".into(),
                    content_type: None,
                    link_mode: None,
                    has_file: false,
                    annotation_count: 0,
                    agent_file: false,
                },
                child_index: 0,
                is_last: true,
                is_main: false,
            },
            ListRow::Item { item_index: 1, expanded: false },
        ];
        let m = card_model(&rows, |_| 132.0, 132.0, 49.0, 36.0, 10.0, 3);
        assert_eq!(m.loaded_height(), 49.0 + 132.0 + 36.0 + 10.0 + 132.0);
        assert_eq!(m.total_height(), m.loaded_height() + 3.0 * 132.0);
        assert_eq!(m.group_header_at(3), Some(0));
    }

    #[test]
    fn card_model_uses_each_cards_own_height() {
        // Cards of 90, 150 and 120 px (by item index, not row index) under one header of 40.
        let heights = [90.0_f32, 150.0, 120.0];
        let rows = vec![
            header("2024", 3),
            ListRow::Item { item_index: 2, expanded: false },
            ListRow::Item { item_index: 0, expanded: false },
            ListRow::Item { item_index: 1, expanded: false },
        ];
        let m = card_model(
            &rows,
            |ix| heights.get(ix).copied().unwrap_or(100.0),
            100.0,
            40.0,
            36.0,
            0.0,
            4,
        );
        assert_eq!(m.rows(), 4);
        assert_eq!(m.offset_of(0, 0.0), 0.0);
        assert_eq!(m.offset_of(1, 0.0), 40.0);
        assert_eq!(m.offset_of(2, 0.0), 160.0, "after the 120 px card at index 2");
        assert_eq!(m.offset_of(3, 0.0), 250.0, "after the 90 px card at index 0");
        assert_eq!(m.offset_of(3, 999.0), 400.0, "clamped inside the 150 px card");
        assert_eq!(m.loaded_height(), 400.0);
        assert_eq!(m.total_height(), 400.0 + 4.0 * 100.0, "unloaded rows use the estimate");

        assert_eq!(m.row_at(39.9).0, 0);
        assert_eq!(m.row_at(40.0), (1, 0.0));
        assert_eq!(m.row_at(159.0), (1, 119.0));
        assert_eq!(m.row_at(160.0), (2, 0.0));
        assert_eq!(m.row_at(300.0), (3, 50.0));
        assert_eq!(m.row_at(10_000.0).0, 3);
        for y in [0.0, 20.0, 40.0, 100.0, 160.0, 249.0, 250.0, 399.0] {
            let (row, within) = m.row_at(y);
            assert!((m.offset_of(row, within) - y).abs() < 0.001, "y={y}");
        }
        assert_eq!(m.group_header_at(3), Some(0));
    }

    #[test]
    fn grouped_label_names_the_group_with_its_count() {
        let rows = vec![
            header("March 2024", 214),
            ListRow::Item { item_index: 0, expanded: false },
            header("February 2024", 1),
            ListRow::Item { item_index: 1, expanded: false },
        ];
        let model = card_model(&rows, |_| 100.0, 100.0, 40.0, 30.0, 0.0, 0);
        let items = vec![item("A", "First", Some(2024)), item("B", "Second", Some(2024))];
        let at = |row| {
            scroll_label(&model, row, |i| rows.get(i).map(row_ref), &items, Some("title"), 2)
        };
        assert_eq!(
            at(1).unwrap(),
            ScrollLabel { title: "March 2024".into(), detail: Some("214 items".into()) }
        );
        let feb = at(3).unwrap();
        assert_eq!(feb.title, "February 2024");
        assert_eq!(feb.detail.as_deref(), Some("1 item"));
    }

    #[test]
    fn ungrouped_label_uses_the_sort_value_then_the_position() {
        let rows = vec![
            ListRow::Item { item_index: 0, expanded: false },
            ListRow::Item { item_index: 1, expanded: false },
        ];
        let model = card_model(&rows, |_| 100.0, 100.0, 40.0, 30.0, 0.0, 0);
        let items = vec![item("A", "alpha paper", Some(2019)), item("B", "", None)];
        let label = |row, key| {
            scroll_label(&model, row, |i| rows.get(i).map(row_ref), &items, key, 12_000)
        };
        assert_eq!(label(0, Some("title")).unwrap().title, "A");
        assert_eq!(label(0, Some("year")).unwrap().title, "2019");
        assert_eq!(label(0, Some("dateAdded")).unwrap().title, "2024");
        let pos = label(1, Some("year")).unwrap();
        assert_eq!(pos.title, "Item 2");
        assert_eq!(pos.detail.as_deref(), Some("of 12,000"));
        assert_eq!(label(0, None).unwrap().title, "Item 1");
    }

    #[test]
    fn sort_values_are_short_and_safe() {
        let mut it = item("A", "x", Some(2001));
        it.creators_summary = "Ünïcode-Ñame ".repeat(10);
        let v = sort_value_label(&it, "creator").unwrap();
        assert!(v.chars().count() <= 29, "{v}");
        assert_eq!(sort_value_label(&it, "itemType").unwrap(), "Journal Article");
        assert!(sort_value_label(&it, "doesNotExist").is_none());
    }

    #[test]
    fn card_model_single_pass_evaluates_each_item_once_and_estimates_tail() {
        let heights = [80.0_f32, 120.0, 160.0];
        let rows = vec![
            header("2025", 3),
            ListRow::Item { item_index: 0, expanded: false },
            ListRow::Item { item_index: 1, expanded: false },
            ListRow::Item { item_index: 2, expanded: false },
        ];
        let mut calls = 0usize;
        let (model, avg) = card_model_single_pass(
            &rows,
            |ix| {
                calls += 1;
                heights[ix]
            },
            96.0,
            40.0,
            36.0,
            0.0,
            5,
        );
        assert_eq!(calls, 3, "each item height must be computed exactly once");
        assert!((avg - 120.0).abs() < 0.001);
        assert!((model.loaded_height() - (40.0 + 80.0 + 120.0 + 160.0)).abs() < 0.001);
        assert!((model.total_height() - (model.loaded_height() + 5.0 * 120.0)).abs() < 0.001);
    }

    #[test]
    fn proof_scroll_model_150k_rows_f64_precision_and_galois_connection() {
        const N: usize = 150_000;
        let mut lcg: u64 = 0x5EED_CAFE_1234_5678;
        let mut heights = Vec::with_capacity(N);
        let mut expected_half_px: u64 = 0;

        // Deterministic heterogeneous half-pixel heights spanning 28.0..=185.5 whose sum exceeds
        // 18,000,000 px (well past the 2^24 = 16,777,216 f32 integer-precision cliff).
        for i in 0..N {
            lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let half_px = if i % 10 == 0 {
                // Header/compact rows: 28.0..=64.0 px
                56 + ((lcg >> 33) % 73)
            } else {
                // Card rows: 96.0..=185.5 px
                192 + ((lcg >> 33) % 180)
            };
            expected_half_px += half_px;
            heights.push(half_px as f32 * 0.5);
        }

        let model = ScrollModel::new(heights.iter().copied(), Vec::new(), 0.0);
        assert_eq!(model.rows(), N);

        // 1. Exact prefix-sum conservation: zero cumulative drift at 150,000 rows.
        let expected_total = expected_half_px as f64 * 0.5;
        assert!(
            expected_total > 18_000_000.0,
            "total height must exceed 18,000,000 px (past 2^24): {expected_total}"
        );
        assert_eq!(model.loaded_height_f64(), expected_total);
        assert_eq!(model.total_height_f64(), expected_total);

        // 2. Galois connection / order-homomorphism (TC6a): monotonicity of row_at_f64.
        let mut ys = Vec::with_capacity(1_200);
        ys.push(0.0);
        ys.push(0.25);
        ys.push(1.0);
        for r in (0..10).chain((N / 2 - 5)..(N / 2 + 5)).chain((N - 10)..N) {
            let top = model.offset_of_f64(r, 0.0);
            if top >= 0.25 {
                ys.push(top - 0.25);
            }
            ys.push(top);
            ys.push(top + 0.25);
        }
        for step in 0..=1_000 {
            ys.push((step as f64 / 1_000.0) * expected_total);
        }
        ys.push(expected_total + 100.0);
        ys.sort_by(f64::total_cmp);

        for pair in ys.windows(2) {
            let (y1, y2) = (pair[0], pair[1]);
            let (r1, w1) = model.row_at_f64(y1);
            let (r2, w2) = model.row_at_f64(y2);
            assert!(
                r1 < r2 || (r1 == r2 && w1 <= w2 + 1e-9),
                "row_at_f64 monotonicity violated: y1={y1} -> ({r1}, {w1}), y2={y2} -> ({r2}, {w2})"
            );
        }

        // 3. Exact round-trip bijection at start, middle, and tail (y > 18,000,000 px).
        assert!(model.offset_of_f64(N - 1, 0.25) > 18_000_000.0);
        for r in (0..10).chain((N / 2 - 5)..(N / 2 + 5)).chain((N - 10)..N) {
            let h = f64::from(heights[r]);
            for within in [0.0, 0.25, 1.0, h * 0.5, h - 0.25] {
                let y = model.offset_of_f64(r, within);
                let (r_back, w_back) = model.row_at_f64(y);
                assert_eq!(
                    r_back, r,
                    "row_at_f64(offset_of_f64({r}, {within})) returned row {r_back} at y={y}"
                );
                assert!(
                    (w_back - within).abs() < 1e-6,
                    "within round-trip error at r={r}, within={within}, y={y}, got {w_back}"
                );
            }
        }
    }

    #[test]
    fn proof_thumb_geometry_and_offset_monotonic_roundtrip() {
        let cases: &[(f32, f32, f32)] = &[
            (100.0, 50.0, 50.0),
            (1_000.0, 300.0, 300.0),
            (50_000.0, 600.0, 600.0),
            (1_500_000.0, 720.0, 720.0),
            (18_000_000.0, 603.0, 603.0),
            (20_000_000.0, 800.0, 800.0),
        ];

        for &(content, viewport, track) in cases {
            let t0 = thumb_geometry(content, viewport, 0.0, track).unwrap();
            assert_eq!(t0.top, 0.0, "offset=0 must clamp top to 0 (content={content})");

            let t_neg = thumb_geometry(content, viewport, -250.0, track).unwrap();
            assert_eq!(t_neg.top, 0.0, "negative offset must clamp top to 0 (content={content})");

            let t_end = thumb_geometry(content, viewport, t0.max_offset, track).unwrap();
            assert_eq!(
                t_end.top, t_end.travel,
                "offset=max_offset must clamp top to travel (content={content})"
            );

            let t_over = thumb_geometry(content, viewport, t0.max_offset + 50_000.0, track).unwrap();
            assert_eq!(
                t_over.top, t_over.travel,
                "offset>max_offset must clamp top to travel (content={content})"
            );

            assert_eq!(offset_for_thumb_top(&t0, -50.0), 0.0);
            assert_eq!(offset_for_thumb_top(&t0, t0.travel + 50.0), t0.max_offset);

            let mut prev_top = -1.0_f32;
            for step in 0..=200 {
                let offset = ((step as f64 / 200.0) * f64::from(t0.max_offset)) as f32;
                let t = thumb_geometry(content, viewport, offset, track).unwrap();
                assert!(
                    t.top >= prev_top,
                    "thumb_geometry monotonicity violated at content={content}, step={step}: {} < {}",
                    t.top,
                    prev_top
                );
                prev_top = t.top;

                let roundtrip = offset_for_thumb_top(&t, t.top);
                let tol = 1e-3 * t.max_offset;
                assert!(
                    (roundtrip - offset).abs() <= tol,
                    "round-trip error exceeded tolerance at content={content}, offset={offset}: got {roundtrip} (tol={tol})"
                );
            }
        }
    }
}
