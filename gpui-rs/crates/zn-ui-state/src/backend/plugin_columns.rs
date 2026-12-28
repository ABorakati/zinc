//! Item list columns of plugins. A plugin answers for up to 200 items per call, on the background executor and
//! without the plugin host's lock; the answers stay in the runtime's `ExtendRegistry`. SQL cannot sort by a plugin
//! column, so the list is loaded in the order of the other sort levels and put in order here.

use super::*;

/// True for the column id and sort key of a plugin column (`plugin:<plugin id>:<data key>`).
pub fn is_plugin_column_id(id: &str) -> bool {
    id.starts_with("plugin:")
}

#[cfg(not(target_arch = "wasm32"))]
struct WaitingCall {
    fetch: zn_wasm_runtime::host_extend::PendingFetch,
    for_sorting: bool,
}

/// The list whose values were asked for, to sort it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(PartialEq)]
struct SortAsked {
    rows_revision: u64,
    levels: Vec<SortLevel>,
    /// `ExtendRegistry::column_cells_revision` of each plugin column among the levels.
    cells: Vec<u64>,
}

#[derive(Default)]
pub(super) struct PluginColumnsState {
    #[cfg(not(target_arch = "wasm32"))]
    registry: zn_wasm_runtime::SharedExtendRegistry,
    /// Calls to make. The last one is next, so the rows on screen come before older requests.
    #[cfg(not(target_arch = "wasm32"))]
    waiting: Vec<WaitingCall>,
    #[cfg(not(target_arch = "wasm32"))]
    calling: bool,
    #[cfg(not(target_arch = "wasm32"))]
    seen_revision: u64,
    /// What each item looked like when a plugin was last asked about it.
    #[cfg(not(target_arch = "wasm32"))]
    asked: HashMap<String, u64>,
    #[cfg(not(target_arch = "wasm32"))]
    sort_asked: Option<SortAsked>,
    /// The columns and items last asked for to show them.
    #[cfg(not(target_arch = "wasm32"))]
    shown: (Vec<String>, Vec<String>),
    /// When to ask again after a call that failed.
    #[cfg(not(target_arch = "wasm32"))]
    retry_at: Option<u64>,
    /// Position of each item as the database sorted the list.
    #[cfg(not(target_arch = "wasm32"))]
    db_order: HashMap<String, usize>,
}

#[cfg(target_arch = "wasm32")]
impl AppState {
    pub fn plugin_cells_revision(&self) -> u64 {
        0
    }

    pub fn plugin_cell_text(&self, _column_id: &str, _item_key: &str) -> String {
        String::new()
    }

    pub fn request_plugin_cells(&mut self, _rows: &[usize], _cx: &mut Context<Self>) {}

    pub(super) fn sorts_by_plugin_column(&self) -> bool {
        false
    }

    pub(super) fn sort_loaded_items_by_plugin_columns(&mut self) {}
}

impl AppState {
    fn plugin_column(&self, id: &str) -> Option<&PluginColumnDef> {
        if !is_plugin_column_id(id) {
            return None;
        }
        self.plugins.columns.iter().find(|c| c.id == id)
    }

    /// Whether the list shows this column. A column that the column menu does not offer is always shown.
    pub fn shows_plugin_column(&self, column: &PluginColumnDef) -> bool {
        !column.in_picker || self.visible_columns.contains(&column.id)
    }

    /// The name of a sort level.
    pub fn sort_key_label(&self, key: &str) -> String {
        self.plugin_column(key)
            .map(|c| c.label.clone())
            .unwrap_or_else(|| SortLevel::key_label(key).to_owned())
    }

    /// The direction of a sort level in words ("A–Z") or as an arrow.
    pub fn sort_dir_label(&self, level: &SortLevel) -> &'static str {
        match self.plugin_column(&level.key) {
            Some(c) => SortLevel::dir_label_for(level.dir, c.numeric),
            None => level.dir_label(),
        }
    }

    /// The direction of the first click on a column header.
    pub fn default_sort_dir(&self, key: &str) -> SortDir {
        match self.plugin_column(key) {
            Some(c) if c.sort_reverse => SortDir::Desc,
            _ => SortLevel::default_dir_for(key),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::ops::Range;

    use super::*;
    use zn_wasm_runtime::host_extend::{
        Cell, ColumnAlign, ExtendRegistry, RETRY_MS, SortMode, compare_cells,
        parse_plugin_column_id, plugin_column_id,
    };
    use zn_wasm_runtime::monotonic_now_ms;

    fn item_fingerprint(item: &ItemSummary) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&item.title, &item.creators_summary, item.year, &item.publication).hash(&mut h);
        (&item.item_type, item.attachment_count, item.note_count).hash(&mut h);
        for field in ["dateModified", "extra"] {
            item.fields
                .as_ref()
                .and_then(|f| f.get(field))
                .and_then(Value::as_str)
                .hash(&mut h);
        }
        for tag in item.tags.iter().flatten() {
            tag.tag.hash(&mut h);
        }
        h.finish()
    }

    /// Whether two neighbours of the database's order have the same value for a built-in sort key. `false` for a
    /// key whose value is not in the list's rows.
    fn same_db_value(a: &ItemSummary, b: &ItemSummary, key: &str) -> bool {
        matches!(
            key,
            "title"
                | "creator"
                | "year"
                | "publication"
                | "publicationTitle"
                | "itemType"
                | "dateAdded"
                | "dateModified"
                | "attachmentCount"
                | "noteCount"
                | "publisher"
                | "language"
                | "DOI"
                | "volume"
                | "issue"
                | "pages"
        ) && filter_query::cmp_item_by_key(a, b, key).is_eq()
    }

    /// Splits each run of positions where `same` says that two neighbours differ.
    fn split_runs(
        runs: Vec<Range<usize>>,
        same: impl Fn(usize, usize) -> bool,
    ) -> Vec<Range<usize>> {
        let mut out = Vec::with_capacity(runs.len());
        for run in runs {
            let mut start = run.start;
            for pos in run.start + 1..run.end {
                if !same(pos - 1, pos) {
                    out.push(start..pos);
                    start = pos;
                }
            }
            out.push(start..run.end);
        }
        out
    }

    /// The order of `items` by `levels`. `order` holds the items as the database sorted them, by the levels that are
    /// not plugin columns; items with equal cells keep that order.
    fn plugin_sorted_order(
        registry: &ExtendRegistry,
        items: &[ItemSummary],
        levels: &[SortLevel],
        mut order: Vec<usize>,
    ) -> Vec<usize> {
        let mut runs = vec![0..order.len()];
        for level in levels {
            if !is_plugin_column_id(&level.key) {
                runs = split_runs(runs, |a, b| {
                    same_db_value(&items[order[a]], &items[order[b]], &level.key)
                });
                continue;
            }
            let Some(column) = registry.column_by_id(&level.key) else {
                continue;
            };
            let mode = column.reg.sort;
            let cells: Vec<Option<&Cell>> = items
                .iter()
                .map(|i| registry.column_cell(&column.plugin, &column.id, &i.key))
                .collect();
            for run in &runs {
                order[run.clone()].sort_by(|&a, &b| {
                    let ord = compare_cells(mode, cells[a], cells[b]);
                    match level.dir {
                        SortDir::Asc => ord,
                        SortDir::Desc => ord.reverse(),
                    }
                });
            }
            runs = split_runs(runs, |a, b| {
                compare_cells(mode, cells[order[a]], cells[order[b]]).is_eq()
            });
        }
        order
    }

    impl AppState {
        /// The columns the running plugins registered for the library list.
        pub(in crate::backend) fn take_plugin_columns(
            &mut self,
            registry: zn_wasm_runtime::SharedExtendRegistry,
        ) -> Vec<PluginColumnDef> {
            let columns = registry
                .lock()
                .columns()
                .list()
                .iter()
                .filter(|c| c.reg.offered_in("main"))
                .map(|c| PluginColumnDef {
                    plugin_id: c.plugin.clone(),
                    id: plugin_column_id(&c.plugin, &c.id),
                    label: c.reg.label.text(),
                    width: c.reg.pixel_width() as f32,
                    align: match c.reg.align {
                        ColumnAlign::Start => PluginColumnAlign::Start,
                        ColumnAlign::Center => PluginColumnAlign::Center,
                        ColumnAlign::End => PluginColumnAlign::End,
                    },
                    sortable: c.reg.sort != SortMode::None,
                    numeric: c.reg.sort == SortMode::Number,
                    sort_reverse: c.reg.sort_reverse,
                    in_picker: c.reg.show_in_picker,
                })
                .collect();
            self.plugin_columns.registry = registry;
            columns
        }

        /// What the plugins registered, and the values they gave.
        pub fn plugin_extend_registry(&self) -> zn_wasm_runtime::SharedExtendRegistry {
            self.plugin_columns.registry.clone()
        }

        /// Changes whenever a cell of a plugin column may have changed.
        pub fn plugin_cells_revision(&self) -> u64 {
            self.plugin_columns.registry.lock().revision()
        }

        /// The text of a plugin column for an item. Blank until the plugin has answered.
        pub fn plugin_cell_text(&self, column_id: &str, item_key: &str) -> String {
            parse_plugin_column_id(column_id)
                .and_then(|(plugin, data_key)| {
                    let registry = self.plugin_columns.registry.lock();
                    registry
                        .column_cell(plugin, data_key, item_key)
                        .map(Cell::text)
                })
                .unwrap_or_default()
        }

        /// Asks the plugins for the cells of these rows (indices of [`AppState::items`]) that are not known yet.
        pub fn request_plugin_cells(&mut self, rows: &[usize], cx: &mut Context<Self>) {
            let shown: Vec<String> = self
                .plugins
                .columns
                .iter()
                .filter(|c| self.shows_plugin_column(c))
                .map(|c| c.id.clone())
                .collect();
            if shown.is_empty() {
                return;
            }
            let keys = self.current_item_keys(rows.iter().copied());
            self.ask_plugins(&shown, &keys, false, cx);
            self.plugin_columns.shown = (shown, keys);
        }

        /// The keys of these rows. Items that changed since a plugin was asked about them are marked, so that their
        /// cells are read again.
        fn current_item_keys(&mut self, rows: impl Iterator<Item = usize>) -> Vec<String> {
            let mut keys = Vec::new();
            let mut changed = Vec::new();
            for item in rows.filter_map(|row| self.items.get(row)) {
                let now = item_fingerprint(item);
                match self.plugin_columns.asked.get_mut(&item.key) {
                    Some(before) if *before == now => {}
                    Some(before) => {
                        *before = now;
                        changed.push(item.key.clone());
                    }
                    None => {
                        self.plugin_columns.asked.insert(item.key.clone(), now);
                    }
                }
                keys.push(item.key.clone());
            }
            if !changed.is_empty() {
                self.plugin_columns
                    .registry
                    .lock()
                    .items_changed(Some(&changed));
            }
            keys
        }

        fn ask_plugins(
            &mut self,
            column_ids: &[String],
            keys: &[String],
            for_sorting: bool,
            cx: &mut Context<Self>,
        ) {
            let now = monotonic_now_ms();
            let mut calls: Vec<WaitingCall> = Vec::new();
            {
                let mut registry = self.plugin_columns.registry.lock();
                for (plugin, data_key) in
                    column_ids.iter().filter_map(|id| parse_plugin_column_id(id))
                {
                    calls.extend(
                        registry
                            .request_column_values(plugin, data_key, keys, now)
                            .into_iter()
                            .map(|fetch| WaitingCall { fetch, for_sorting }),
                    );
                }
            }
            if calls.is_empty() {
                return;
            }
            calls.reverse();
            let waiting = &mut self.plugin_columns.waiting;
            let at = if for_sorting { 0 } else { waiting.len() };
            waiting.splice(at..at, calls);
            self.call_waiting_plugins(cx);
        }

        fn call_waiting_plugins(&mut self, cx: &mut Context<Self>) {
            if std::mem::replace(&mut self.plugin_columns.calling, true) {
                return;
            }
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    let next = this.update(cx, |st, _| {
                        let next = st.plugin_columns.waiting.pop();
                        st.plugin_columns.calling = next.is_some();
                        next.map(|call| (Arc::clone(&st.plugin_host), call.fetch))
                    });
                    let Ok(Some((host, fetch))) = next else {
                        break;
                    };
                    let (fetch, answer) = cx
                        .background_executor()
                        .spawn(async move {
                            let answer = PluginHostRuntime::call_plugin_off_lock(&host, &fetch.call);
                            (fetch, answer)
                        })
                        .await;
                    let stored = this.update(cx, |st, cx| {
                        let now = monotonic_now_ms();
                        let answered =
                            st.plugin_columns.registry.lock().complete_fetch(&fetch, answer, now);
                        if !answered {
                            st.plugin_columns.retry_at = Some(now + RETRY_MS);
                        }
                        st.drop_outdated_sort_calls();
                        if st.plugin_columns.waiting.is_empty()
                            && st.plugin_columns.sort_asked.is_some()
                        {
                            st.sort_items_by_plugin_columns(false);
                        }
                        cx.notify();
                    });
                    if stored.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        /// What the values for sorting are needed for now. `None` when no plugin column sorts the list.
        fn sort_wanted(&self) -> Option<SortAsked> {
            if !self.sorts_by_plugin_column() {
                return None;
            }
            let registry = self.plugin_columns.registry.lock();
            Some(SortAsked {
                rows_revision: self.list_rows_revision(),
                levels: self.sort_levels.clone(),
                cells: self
                    .sort_levels
                    .iter()
                    .filter_map(|l| parse_plugin_column_id(&l.key))
                    .map(|(plugin, data_key)| registry.column_cells_revision(plugin, data_key))
                    .collect(),
            })
        }

        /// Drops the waiting calls for sorting when the list or its sort levels are no longer the ones they were made
        /// for.
        fn drop_outdated_sort_calls(&mut self) {
            let Some(asked) = &self.plugin_columns.sort_asked else {
                return;
            };
            if asked.rows_revision == self.list_rows_revision()
                && asked.levels == self.sort_levels
            {
                return;
            }
            self.plugin_columns.sort_asked = None;
            let mut registry = self.plugin_columns.registry.lock();
            self.plugin_columns.waiting.retain(|call| {
                if call.for_sorting {
                    registry.drop_column_fetch(&call.fetch);
                }
                !call.for_sorting
            });
        }

        /// Draws the list again after a plugin changed its columns, and keeps the values that the sort order needs up
        /// to date.
        pub(in crate::backend) fn poll_plugin_columns(&mut self, cx: &mut Context<Self>) {
            let revision = self.plugin_cells_revision();
            if std::mem::replace(&mut self.plugin_columns.seen_revision, revision) != revision {
                let registry = self.plugin_columns.registry.clone();
                self.plugins.columns = self.take_plugin_columns(registry);
                cx.notify();
            }
            if self.plugins.columns.is_empty() {
                return;
            }
            self.drop_outdated_sort_calls();
            if self.plugin_columns.calling || self.library_still_loading() {
                return;
            }
            if self.plugin_columns.retry_at.is_some_and(|at| monotonic_now_ms() >= at) {
                self.plugin_columns.retry_at = None;
                self.plugin_columns.sort_asked = None;
                let (shown, keys) = std::mem::take(&mut self.plugin_columns.shown);
                self.ask_plugins(&shown, &keys, false, cx);
                self.plugin_columns.shown = (shown, keys);
            }
            let wanted = self.sort_wanted();
            if wanted.is_none() || wanted == self.plugin_columns.sort_asked {
                return;
            }
            let columns: Vec<String> = self
                .sort_levels
                .iter()
                .filter(|l| self.plugin_column(&l.key).is_some())
                .map(|l| l.key.clone())
                .collect();
            let keys = self.current_item_keys(0..self.items.len());
            self.ask_plugins(&columns, &keys, true, cx);
            // Values may be known already, for example when the plugins started after the list was loaded.
            if !self.plugin_columns.calling && self.sort_items_by_plugin_columns(false) {
                cx.notify();
            }
            self.plugin_columns.sort_asked = self.sort_wanted();
        }

        pub(in crate::backend) fn sorts_by_plugin_column(&self) -> bool {
            self.sort_levels
                .iter()
                .any(|l| self.plugin_column(&l.key).is_some_and(|c| c.sortable))
        }

        /// Sorts the rows that a list load just delivered.
        pub(in crate::backend) fn sort_loaded_items_by_plugin_columns(&mut self) {
            self.sort_items_by_plugin_columns(true);
        }

        /// Puts the loaded list in the order of the sort levels when one of them is a plugin column. `loaded`: the
        /// rows are in the database's order. Returns whether rows moved.
        fn sort_items_by_plugin_columns(&mut self, loaded: bool) -> bool {
            if !self.sorts_by_plugin_column() {
                self.plugin_columns.db_order.clear();
                return false;
            }
            if self.library_still_loading() || (self.items.len() as i64) < self.total_items {
                self.plugin_columns.db_order.clear();
                return false;
            }
            if loaded || self.plugin_columns.db_order.is_empty() {
                self.plugin_columns.db_order = self
                    .items
                    .iter()
                    .enumerate()
                    .map(|(pos, item)| (item.key.clone(), pos))
                    .collect();
            }
            let db_order = &self.plugin_columns.db_order;
            let mut order: Vec<usize> = (0..self.items.len()).collect();
            order.sort_by_key(|&i| db_order.get(&self.items[i].key).copied().unwrap_or(usize::MAX));
            let order = plugin_sorted_order(
                &self.plugin_columns.registry.lock(),
                &self.items,
                &self.sort_levels,
                order,
            );
            if order.iter().enumerate().all(|(pos, &i)| pos == i) {
                return false;
            }
            let mut old: Vec<Option<ItemSummary>> =
                std::mem::take(&mut self.items).into_iter().map(Some).collect();
            self.items = order.into_iter().filter_map(|i| old[i].take()).collect();
            if let Some(pos) = self
                .primary_selected
                .as_ref()
                .and_then(|key| self.items.iter().position(|i| &i.key == key))
            {
                self.focus_index = pos;
            }
            self.bump_items_revision();
            true
        }
    }
}
