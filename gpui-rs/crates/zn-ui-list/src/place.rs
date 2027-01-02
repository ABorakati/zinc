//! Keeps the list at the same paper when its rows change.
//!
//! Row numbers and offsets say nothing after a delete, an undo or a sync: this remembers the papers on screen.

use gpui::{Context, ListOffset, point, px};
use zn_ui_state::{LibraryView, ViewMode};

use crate::cards::card_base_query_sig;
use crate::rows::ListRow;
use crate::table::row_height;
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
    /// The list went to this paper after it was sorted, and nobody has scrolled since. The values that a plugin sorts
    /// by come later and can move it again.
    went_to: Option<String>,
    /// For [`zn_ui_state::AppState::list_rows_used`].
    used: usize,
}

impl ItemsPaneView {
    /// The results of a full-text or semantic search are on screen instead: the list comes back in another order.
    /// The results of another search start with the best one. Call this before they are drawn.
    pub(crate) fn leave_place(&mut self, cx: &mut Context<Self>) {
        for place in &mut self.places {
            place.order = 0;
        }
        let st = self.state.read(cx);
        let now = (card_base_query_sig(st), st.list_rows_revision());
        let count = st.items.len();
        if !st.search_pending && self.results_of != now {
            let top = self.results_list.logical_scroll_top();
            self.results_list.reset(count);
            if self.results_of.0 == now.0 {
                self.results_list.scroll_to(top);
            }
            self.results_of = now;
            self.inertia.cancel();
        }
    }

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
        let mut went_to = None;
        if old.rows.is_some_and(|known| known != rows) && old.shown.as_ref() == Some(&shown) {
            let at_top = old.top == 0 && old.above <= 0.;
            let again = old.went_to.is_some() && old.went_to == selected;
            if old.order == order && !again {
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
                went_to = wanted.clone();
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
            self.places[mode as usize].above = above;
            self.note_rows_used(self.places[mode as usize].used, cx);
            return;
        }
        let count = self.row_count(mode);
        let item = |row: usize| match mode {
            ViewMode::Cards => match self.card_rows[row] {
                ListRow::GroupHeader { .. } => 0,
                ListRow::Item { item_index, .. } => item_index + 1,
                ListRow::Child { parent_index, .. } => parent_index + 1,
            },
            ViewMode::Table => match self.table_rows[row] {
                ListRow::GroupHeader { .. } => 0,
                ListRow::Item { item_index: index, .. } => index + 1,
                ListRow::Child { parent_index, .. } => parent_index + 1,
            },
        };
        let used = if top == 0 && above <= 0. { 0 } else { (top..count.min(top + ROWS)).map(item).max().unwrap_or(0) };
        self.note_rows_used(used, cx);
        let keys = (top..count.min(top + ROWS)).map(|row| self.row_key(mode, row, cx).unwrap_or_default().to_owned());
        let keys = keys.collect();
        self.places[mode as usize] = Place { rows: Some(rows), shown: Some(shown), order, search, top, above, keys, went_to, used };
    }

    /// Beside the library, a New Tab page leaves this to it.
    fn note_rows_used(&self, used: usize, cx: &gpui::App) {
        let st = self.state.read(cx);
        if self.new_tab.is_none() || st.tab_split.is_none() {
            st.list_rows_used.set(used);
        }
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
                ListRow::GroupHeader { group_key, .. } => Some(group_key),
                ListRow::Item { item_index, .. } => item(*item_index),
                ListRow::Child { child, .. } => Some(&child.key),
            },
            ViewMode::Table => match self.table_rows.get(row)? {
                ListRow::GroupHeader { group_key, .. } => Some(group_key),
                ListRow::Item { item_index: index, .. } => item(*index),
                ListRow::Child { child, .. } => Some(&child.key),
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
        let mode = self.view_mode(cx);
        let (top, above) = self.top_row(mode, cx);
        let paper = |row: &usize| match mode {
            ViewMode::Cards => matches!(self.card_rows[*row], ListRow::Item { .. }),
            ViewMode::Table => matches!(self.table_rows[*row], ListRow::Item { item_index: _, .. }),
        };
        let row = (top..self.row_count(mode)).find(paper)?;
        Some((self.row_key(mode, row, cx)?.to_owned(), if row == top { above } else { 0. }))
    }
}
