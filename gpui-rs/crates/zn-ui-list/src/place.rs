//! Keeps the list at the same paper when its rows change.
//!
//! Row numbers and offsets say nothing after a delete, an undo or a sync: this remembers the papers on screen.

use gpui::{Context, ListOffset, point, px};
use zn_ui_state::{LibraryView, ViewMode};

use crate::cards::{CardListRow, card_base_query_sig};
use crate::table::{TableRow, row_height};
use crate::{ItemsPaneView, RowCacheKey};

/// How many rows are remembered from the top one on: if that one goes, the next that is left takes its place.
const ROWS: usize = 32;

/// Where one of the two views is.
#[derive(Default)]
pub(crate) struct Place {
    rows: Option<RowCacheKey>,
    shown: Option<(i64, LibraryView)>,
    /// What is searched, and how the list is sorted and grouped.
    order: u64,
    search: String,
    top: usize,
    /// How much of the top row is above the edge.
    above: f32,
    keys: Vec<String>,
    /// For [`zn_ui_state::AppState::list_rows_used`].
    used: usize,
}

impl ItemsPaneView {
    /// Call this after the rows are built, and before they are drawn.
    pub(crate) fn keep_place(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        let st = self.state.read(cx);
        // While a search waits for its results, the rows still belong to the last one.
        if st.search_pending {
            return;
        }
        let Some(rows) = (match mode {
            ViewMode::Cards => self.card_rows_key,
            ViewMode::Table => self.table_rows_key,
        }) else {
            return;
        };
        let (shown, order) = ((st.library_id, st.view.clone()), card_base_query_sig(st));
        let search = st.filter_query.trim().to_owned();
        let selected = st.primary_selected.clone();
        let switched = self.drawn_mode.replace(mode).is_some_and(|drawn| drawn != mode);
        let some_above = if mode == ViewMode::Table { 6 } else { 1 };
        let row_of = |this: &Self, key: &str| (0..this.row_count(mode)).find(|row| this.row_key(mode, *row, cx) == Some(key));
        let old = &self.places[mode as usize];
        if old.rows.is_some_and(|known| known != rows) && old.shown.as_ref() == Some(&shown) {
            let at_top = old.top == 0 && old.above <= 0.;
            if old.order == order {
                // At the very top it stays there, so that a new first paper shows.
                if !at_top {
                    let found = (0..self.row_count(mode))
                        .filter_map(|row| {
                            let key = self.row_key(mode, row, cx)?;
                            Some((old.keys.iter().position(|known| known == key)?, row))
                        })
                        .min();
                    let row = found.map_or(old.top, |(_, row)| row);
                    self.scroll_row_to_top(mode, row, old.above, cx);
                }
            } else {
                // Sorted or grouped in another way, or a search was cleared: the selected paper stays in sight. New
                // results start with the best one.
                let wanted = selected.clone().filter(|_| search.is_empty() || search == old.search);
                let row = wanted.and_then(|key| row_of(self, &key));
                self.scroll_row_to_top(mode, row.unwrap_or(0).saturating_sub(some_above), 0., cx);
            }
        }
        // The other view may have been left somewhere else.
        if switched && let Some(row) = selected.and_then(|key| row_of(self, &key)) {
            let top = self.top_row(mode, cx).0;
            let surely_fit = if mode == ViewMode::Table { 15 } else { 4 };
            if !(top..top + surely_fit).contains(&row) {
                self.scroll_row_to_top(mode, row.saturating_sub(some_above), 0., cx);
            }
        }
        let (top, above) = self.top_row(mode, cx);
        let same = {
            let old = &self.places[mode as usize];
            old.rows == Some(rows) && old.top == top
        };
        if same {
            let place = &mut self.places[mode as usize];
            place.above = above;
            self.state.read(cx).list_rows_used.set(place.used);
            return;
        }
        let count = self.row_count(mode);
        let item = |row: usize| match mode {
            ViewMode::Cards => if let CardListRow::Item { item_index, .. } = self.card_rows[row] { item_index + 1 } else { 0 },
            ViewMode::Table => if let TableRow::Item(index) = self.table_rows[row] { index + 1 } else { 0 },
        };
        let used = if top == 0 && above <= 0. { 0 } else { (top..count.min(top + ROWS)).map(item).max().unwrap_or(0) };
        self.state.read(cx).list_rows_used.set(used);
        let keys = (top..count.min(top + ROWS)).map(|row| self.row_key(mode, row, cx).unwrap_or_default().to_owned());
        let keys = keys.collect();
        self.places[mode as usize] = Place { rows: Some(rows), shown: Some(shown), order, search, top, above, keys, used };
    }

    fn row_count(&self, mode: ViewMode) -> usize {
        match mode {
            ViewMode::Cards => self.card_rows.len(),
            ViewMode::Table => self.table_rows.len(),
        }
    }

    fn row_key<'a>(&'a self, mode: ViewMode, row: usize, cx: &'a gpui::App) -> Option<&'a str> {
        let item = |index: usize| self.state.read(cx).items.get(index).map(|item| item.key.as_str());
        match mode {
            ViewMode::Cards => match self.card_rows.get(row)? {
                CardListRow::GroupHeader { group_key, .. } => Some(group_key),
                CardListRow::Item { item_index, .. } => item(*item_index),
                CardListRow::Child { child, .. } => Some(&child.key),
            },
            ViewMode::Table => match self.table_rows.get(row)? {
                TableRow::GroupHeader { group_key, .. } => Some(group_key),
                TableRow::Item(index) => item(*index),
                TableRow::Child { child, .. } => Some(&child.key),
            },
        }
    }

    /// The first row that is at least partly on screen, and how much of it is above the edge.
    fn top_row(&self, mode: ViewMode, cx: &gpui::App) -> (usize, f32) {
        match mode {
            ViewMode::Cards => {
                let at = self.card_list_state.logical_scroll_top();
                (at.item_ix, f32::from(at.offset_in_item))
            }
            ViewMode::Table => {
                let height = row_height(cx.global());
                let y = (-f32::from(self.table_scroll_handle.0.borrow().base_handle.offset().y)).max(0.);
                let row = (y / height).floor();
                (row as usize, y - row * height)
            }
        }
    }

    fn scroll_row_to_top(&self, mode: ViewMode, row: usize, above: f32, cx: &gpui::App) {
        let row = row.min(self.row_count(mode).saturating_sub(1));
        match mode {
            ViewMode::Cards => self.card_list_state.scroll_to(ListOffset { item_ix: row, offset_in_item: px(above) }),
            ViewMode::Table => {
                let handle = self.table_scroll_handle.0.borrow();
                let x = handle.base_handle.offset().x;
                handle.base_handle.set_offset(point(x, px(-(row as f32 * row_height(cx.global()) + above))));
            }
        }
    }

    /// The first paper that is at least partly on screen, and how much of it is above the edge.
    pub fn first_paper_shown(&self, cx: &gpui::App) -> Option<(String, f32)> {
        let mode = self.state.read(cx).view_mode;
        let (top, above) = self.top_row(mode, cx);
        let paper = |row: &usize| match mode {
            ViewMode::Cards => matches!(self.card_rows[*row], CardListRow::Item { .. }),
            ViewMode::Table => matches!(self.table_rows[*row], TableRow::Item(_)),
        };
        let row = (top..self.row_count(mode)).find(paper)?;
        Some((self.row_key(mode, row, cx)?.to_owned(), if row == top { above } else { 0. }))
    }
}
