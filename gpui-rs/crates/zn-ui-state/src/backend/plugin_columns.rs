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
    /// `ExtendRegistry::column_reg_revision` when the request was made.
    reg_rev: u64,
    levels: Vec<SortLevel>,
    /// `ExtendRegistry::column_cells_revision` of each plugin column among the levels.
    cells: Vec<u64>,
}

/// Queue, running call, and retry backoff of one plugin's columns.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct PluginColumnQueue {
    /// Calls to make. The last one is next, so the rows on screen come before older requests.
    waiting: Vec<WaitingCall>,
    calling: bool,
    /// When to ask again after a call that failed or invalidated its column while running.
    retry_at: Option<u64>,
    /// Consecutive failures or self-invalidations, used for the growing retry pause.
    failures: u32,
    /// Set when the plugin does not export `extend-handlers.on-column-values`; cleared on restart.
    missing_export: bool,
    /// `ExtendRegistry::plugin_epoch` that this queue state belongs to.
    epoch: u64,
    /// This plugin's columns and items last asked for to show them.
    shown: (Vec<String>, Vec<String>),
}

#[derive(Default)]
pub(super) struct PluginColumnsState {
    #[cfg(not(target_arch = "wasm32"))]
    registry: zn_wasm_runtime::SharedExtendRegistry,
    #[cfg(not(target_arch = "wasm32"))]
    queues: HashMap<String, PluginColumnQueue>,
    #[cfg(not(target_arch = "wasm32"))]
    seen_revision: u64,
    #[cfg(not(target_arch = "wasm32"))]
    seen_reg_rev: u64,
    /// What each item looked like when a plugin was last asked about it.
    #[cfg(not(target_arch = "wasm32"))]
    asked: HashMap<String, u64>,
    #[cfg(not(target_arch = "wasm32"))]
    sort_asked: Option<SortAsked>,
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

    /// Whether a sort level has a column right now (all built-in keys, plus registered plugin columns).
    pub fn has_sort_column(&self, key: &str) -> bool {
        if tag_columns::tag_of_column(key).is_some() {
            return self.tag_column(key).is_some();
        }
        !is_plugin_column_id(key) || self.plugin_column(key).is_some()
    }

    /// The name of a sort level.
    pub fn sort_key_label(&self, key: &str) -> String {
        self.plugin_column(key)
            .map(|c| c.label.clone())
            .or_else(|| self.tag_column(key).map(|column| column.title.clone()))
            .unwrap_or_else(|| match SortLevel::key_msg_id(key) {
                zn_i18n::MsgId::StateFieldGeneric => super::list_options::field_name(key),
                _ => SortLevel::localized_key_label(key).to_string(),
            })
    }

    /// The direction of a sort level in words ("A–Z") or as an arrow.
    pub fn sort_dir_label(&self, level: &SortLevel) -> &'static str {
        match self.plugin_column(&level.key) {
            Some(c) => SortLevel::dir_label_for(level.dir, c.numeric),
            None if tag_columns::tag_of_column(&level.key).is_some() => SortLevel::dir_label_for(level.dir, true),
            None => level.dir_label(),
        }
    }

    /// The direction of the first click on a column header.
    pub fn default_sort_dir(&self, key: &str) -> SortDir {
        match self.plugin_column(key) {
            Some(c) if c.sort_reverse => SortDir::Desc,
            // The papers with the tag come first.
            None if tag_columns::tag_of_column(key).is_some() => SortDir::Desc,
            _ => SortLevel::default_dir_for(key),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashSet;
    use std::ops::Range;

    use super::*;
    use zn_wasm_runtime::host_extend::{
        Cell, ColumnAlign, ExtendRegistry, InvalidationTarget, MAX_COLUMN_CACHE_ENTRIES, RETRY_MS,
        SortMode, compare_cells, parse_plugin_column_id, plugin_column_id,
    };
    use zn_wasm_runtime::monotonic_now_ms;

    /// Longest pause between retries of a failing or self-invalidating plugin column (5 minutes).
    const MAX_RETRY_MS: u64 = 300_000;

    fn retry_delay_ms(failures: u32) -> u64 {
        let shift = failures.saturating_sub(1).min(10);
        RETRY_MS.saturating_mul(1u64 << shift).min(MAX_RETRY_MS)
    }

    fn month_prefix(s: &str) -> &str {
        if s.len() >= 7 && s.is_char_boundary(7) {
            &s[..7]
        } else {
            s
        }
    }

    fn item_month<'a>(item: &'a ItemSummary, key: &str) -> &'a str {
        let raw = match key {
            "dateAdded" => item.date_added.as_str(),
            "dateModified" => item
                .fields
                .as_ref()
                .and_then(|f| f.get("dateModified"))
                .and_then(Value::as_str)
                .unwrap_or(""),
            _ => return "",
        };
        month_prefix(raw)
    }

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
        (tag_columns::tag_of_column(key).is_some() || matches!(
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
        )) && filter_query::cmp_item_by_key(a, b, key).is_eq()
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
        group_by: GroupBy,
        mut order: Vec<usize>,
    ) -> Vec<usize> {
        let mut runs = vec![0..order.len()];
        for (idx, level) in levels.iter().enumerate() {
            if !is_plugin_column_id(&level.key) {
                let is_date_group = idx == 0
                    && group_by.api_key() == Some(level.key.as_str())
                    && matches!(group_by, GroupBy::DateAdded | GroupBy::DateModified);
                runs = split_runs(runs, |a, b| {
                    let (ia, ib) = (&items[order[a]], &items[order[b]]);
                    if is_date_group {
                        item_month(ia, &level.key) == item_month(ib, &level.key)
                    } else {
                        same_db_value(ia, ib, &level.key)
                    }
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
                .filter(|c| self.shows_plugin_column(c) || self.card_fields.contains(&c.id))
                .map(|c| c.id.clone())
                .collect();
            if shown.is_empty() {
                return;
            }
            let keys = self.current_item_keys(rows.iter().copied());
            self.ask_plugins(&shown, &keys, false, cx);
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

        /// The call itself checks this again: while the plugin host is busy the answer here is yes, because a question
        /// that is not asked now is not asked later.
        fn can_read_library(&self, plugin: &str) -> bool {
            self.plugin_host
                .try_lock()
                .map_or(true, |runtime| runtime.require_permission(plugin, "library.read").is_ok())
        }

        fn drop_plugin_calls(&mut self, plugin: &str) {
            let Some(queue) = self.plugin_columns.queues.get_mut(plugin) else {
                return;
            };
            let mut registry = self.plugin_columns.registry.lock();
            for call in queue.waiting.drain(..) {
                registry.drop_column_fetch(&call.fetch);
            }
        }

        fn any_sort_plugin_busy(&self) -> bool {
            self.sort_levels
                .iter()
                .filter_map(|l| parse_plugin_column_id(&l.key))
                .any(|(plugin, _)| {
                    self.plugin_columns
                        .queues
                        .get(plugin)
                        .is_some_and(|q| q.calling || !q.waiting.is_empty())
                })
        }

        fn any_sort_plugin_calling(&self) -> bool {
            self.sort_levels
                .iter()
                .filter_map(|l| parse_plugin_column_id(&l.key))
                .any(|(plugin, _)| {
                    self.plugin_columns
                        .queues
                        .get(plugin)
                        .is_some_and(|q| q.calling)
                })
        }

        fn ask_plugins(
            &mut self,
            column_ids: &[String],
            keys: &[String],
            for_sorting: bool,
            cx: &mut Context<Self>,
        ) {
            let mut by_plugin: Vec<(String, Vec<String>)> = Vec::new();
            for id in column_ids {
                let Some((plugin, _)) = parse_plugin_column_id(id) else {
                    continue;
                };
                if let Some((_, list)) = by_plugin.iter_mut().find(|(p, _)| p == plugin) {
                    list.push(id.clone());
                } else {
                    by_plugin.push((plugin.to_owned(), vec![id.clone()]));
                }
            }

            let now = monotonic_now_ms();
            let mut to_start: Vec<String> = Vec::new();
            for (plugin, cols) in by_plugin {
                if !self.can_read_library(&plugin) {
                    continue;
                }
                let epoch = self.plugin_columns.registry.lock().plugin_epoch(&plugin);
                let mut stale_calls: Vec<WaitingCall> = Vec::new();
                {
                    let queue = self.plugin_columns.queues.entry(plugin.clone()).or_default();
                    if queue.epoch != epoch {
                        stale_calls = std::mem::take(&mut queue.waiting);
                        queue.epoch = epoch;
                        queue.failures = 0;
                        queue.retry_at = None;
                        queue.missing_export = false;
                    }
                    if queue.missing_export || queue.retry_at.is_some_and(|at| now < at) {
                        if !for_sorting {
                            queue.shown = (cols, keys.to_vec());
                        }
                        if !stale_calls.is_empty() {
                            let mut registry = self.plugin_columns.registry.lock();
                            for call in stale_calls {
                                registry.drop_column_fetch(&call.fetch);
                            }
                        }
                        continue;
                    }
                }
                let mut calls: Vec<WaitingCall> = Vec::new();
                {
                    let mut registry = self.plugin_columns.registry.lock();
                    for call in stale_calls {
                        registry.drop_column_fetch(&call.fetch);
                    }
                    for (p, data_key) in cols.iter().filter_map(|id| parse_plugin_column_id(id)) {
                        calls.extend(
                            registry
                                .request_column_values(p, data_key, keys, now)
                                .into_iter()
                                .map(|fetch| WaitingCall { fetch, for_sorting }),
                        );
                    }
                }
                let queue = self.plugin_columns.queues.entry(plugin.clone()).or_default();
                if !for_sorting {
                    queue.shown = (cols, keys.to_vec());
                }
                if calls.is_empty() {
                    continue;
                }
                calls.reverse();
                let at = if for_sorting { 0 } else { queue.waiting.len() };
                queue.waiting.splice(at..at, calls);
                to_start.push(plugin);
            }

            for plugin in to_start {
                self.call_waiting_plugins(&plugin, cx);
            }
        }

        fn call_waiting_plugins(&mut self, plugin: &str, cx: &mut Context<Self>) {
            let queue = self
                .plugin_columns
                .queues
                .entry(plugin.to_owned())
                .or_default();
            if std::mem::replace(&mut queue.calling, true) {
                return;
            }
            let plugin = plugin.to_owned();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    let next = this.update(cx, |st, _| {
                        let now = monotonic_now_ms();
                        let registered: HashSet<String> = st
                            .plugins
                            .columns
                            .iter()
                            .map(|c| c.id.clone())
                            .collect();
                        let mut registry = st.plugin_columns.registry.lock();
                        let queue = st.plugin_columns.queues.entry(plugin.clone()).or_default();
                        if queue.missing_export || queue.retry_at.is_some_and(|at| now < at) {
                            queue.calling = false;
                            return None;
                        }
                        let next = loop {
                            let Some(call) = queue.waiting.pop() else {
                                break None;
                            };
                            let col_id = plugin_column_id(&call.fetch.plugin, &call.fetch.id);
                            if registered.contains(&col_id) {
                                break Some(call);
                            }
                            registry.drop_column_fetch(&call.fetch);
                        };
                        queue.calling = next.is_some();
                        next.map(|call| {
                            let inv_before = registry.invalidation_rev(
                                InvalidationTarget::Column,
                                &call.fetch.plugin,
                                &call.fetch.id,
                            );
                            (
                                Arc::clone(&st.plugin_host),
                                call.fetch,
                                call.for_sorting,
                                inv_before,
                            )
                        })
                    });
                    let Ok(Some((host, fetch, for_sorting, inv_before))) = next else {
                        break;
                    };
                    let (fetch, answer) = cx
                        .background_executor()
                        .spawn(async move {
                            let answer = PluginHostRuntime::call_plugin_off_lock(&host, &fetch.call);
                            (fetch, answer)
                        })
                        .await;
                    let keep_going = this.update(cx, |st, cx| {
                        let now = monotonic_now_ms();
                        let missing_export = answer
                            .as_ref()
                            .is_err_and(|e| e.starts_with("the plugin has no "));
                        let not_running = answer.as_ref().is_err_and(|e| {
                            matches!(
                                e.as_str(),
                                "the plugin is not running" | "the plugin host is gone"
                            )
                        });
                        let (answered, inv_after) = {
                            let mut registry = st.plugin_columns.registry.lock();
                            let answered = registry.complete_fetch(&fetch, answer, now);
                            let inv_after = registry.invalidation_rev(
                                InvalidationTarget::Column,
                                &fetch.plugin,
                                &fetch.id,
                            );
                            (answered, inv_after)
                        };
                        let drop_rest = {
                            let queue =
                                st.plugin_columns.queues.entry(plugin.clone()).or_default();
                            if missing_export {
                                queue.missing_export = true;
                                queue.retry_at = None;
                                true
                            } else if not_running {
                                true
                            } else if !answered || inv_after != inv_before {
                                queue.failures = queue.failures.saturating_add(1);
                                queue.retry_at = Some(now + retry_delay_ms(queue.failures));
                                true
                            } else {
                                queue.failures = 0;
                                queue.retry_at = None;
                                false
                            }
                        };
                        if drop_rest {
                            st.drop_plugin_calls(&plugin);
                        }
                        st.drop_outdated_sort_calls();
                        let more = st.plugin_columns.queues.get_mut(&plugin).is_some_and(|q| {
                            let more = !q.waiting.is_empty()
                                && !q.missing_export
                                && q.retry_at.is_none_or(|at| now >= at);
                            q.calling = more;
                            more
                        });
                        let mut changed = answered && !for_sorting && inv_after == inv_before;
                        if !st.any_sort_plugin_busy() && st.plugin_columns.sort_asked.is_some() {
                            changed |= st.sort_items_by_plugin_columns(false);
                        }
                        if changed {
                            cx.notify();
                        }
                        more
                    });
                    if !matches!(keep_going, Ok(true)) {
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
                reg_rev: registry.column_reg_revision(),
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
        /// for, and any waiting calls for columns that are no longer registered.
        fn drop_outdated_sort_calls(&mut self) {
            let outdated_sort = self.plugin_columns.sort_asked.as_ref().is_some_and(|asked| {
                asked.rows_revision != self.list_rows_revision()
                    || asked.levels != self.sort_levels
            });
            if outdated_sort {
                self.plugin_columns.sort_asked = None;
            }
            let registered: HashSet<String> = self
                .plugins
                .columns
                .iter()
                .map(|c| c.id.clone())
                .collect();
            let mut registry = self.plugin_columns.registry.lock();
            for queue in self.plugin_columns.queues.values_mut() {
                queue.waiting.retain(|call| {
                    let col_id = plugin_column_id(&call.fetch.plugin, &call.fetch.id);
                    let drop = (outdated_sort && call.for_sorting) || !registered.contains(&col_id);
                    if drop {
                        registry.drop_column_fetch(&call.fetch);
                    }
                    !drop
                });
            }
        }

        /// Draws the list again after a plugin changed its columns, and keeps the values that the sort order needs up
        /// to date.
        pub(in crate::backend) fn poll_plugin_columns(&mut self, cx: &mut Context<Self>) {
            let (revision, reg_rev) = {
                let registry = self.plugin_columns.registry.lock();
                (registry.revision(), registry.column_reg_revision())
            };
            let mut notify = false;
            if std::mem::replace(&mut self.plugin_columns.seen_reg_rev, reg_rev) != reg_rev {
                let registry = self.plugin_columns.registry.clone();
                self.plugins.columns = self.take_plugin_columns(registry);
                let live_plugins: HashSet<String> = self
                    .plugins
                    .columns
                    .iter()
                    .map(|c| c.plugin_id.clone())
                    .collect();
                let mut registry = self.plugin_columns.registry.lock();
                self.plugin_columns.queues.retain(|plugin, queue| {
                    let epoch = registry.plugin_epoch(plugin);
                    let keep = live_plugins.contains(plugin) && queue.epoch == epoch;
                    if !keep {
                        for call in queue.waiting.drain(..) {
                            registry.drop_column_fetch(&call.fetch);
                        }
                    }
                    keep
                });
                notify = true;
            }
            if std::mem::replace(&mut self.plugin_columns.seen_revision, revision) != revision {
                let has_visible = self
                    .plugins
                    .columns
                    .iter()
                    .any(|c| self.shows_plugin_column(c));
                if has_visible || self.sorts_by_plugin_column() {
                    notify = true;
                }
            }
            if notify {
                cx.notify();
            }
            self.drop_outdated_sort_calls();
            if self.plugins.columns.is_empty() || self.library_still_loading() {
                return;
            }
            if self.plugin_columns.asked.len() > MAX_COLUMN_CACHE_ENTRIES
                || self.plugin_columns.registry.lock().max_column_cache_len()
                    > MAX_COLUMN_CACHE_ENTRIES
            {
                let keep: HashSet<&str> = self.items.iter().map(|i| i.key.as_str()).collect();
                self.plugin_columns
                    .asked
                    .retain(|k, _| keep.contains(k.as_str()));
                self.plugin_columns
                    .registry
                    .lock()
                    .prune_column_caches(&keep, MAX_COLUMN_CACHE_ENTRIES);
            }
            let now = monotonic_now_ms();
            let due: Vec<(String, Vec<String>, Vec<String>)> = self
                .plugin_columns
                .queues
                .iter_mut()
                .filter(|(_, q)| {
                    !q.calling && !q.missing_export && q.retry_at.is_some_and(|at| now >= at)
                })
                .map(|(plugin, q)| {
                    q.retry_at = None;
                    (plugin.clone(), q.shown.0.clone(), q.shown.1.clone())
                })
                .collect();
            for (plugin, cols, keys) in due {
                if self
                    .sort_levels
                    .iter()
                    .any(|l| parse_plugin_column_id(&l.key).is_some_and(|(p, _)| p == plugin))
                {
                    self.plugin_columns.sort_asked = None;
                }
                if !cols.is_empty() && !keys.is_empty() {
                    self.ask_plugins(&cols, &keys, false, cx);
                }
            }
            let wanted = self.sort_wanted();
            if wanted.is_none() || wanted == self.plugin_columns.sort_asked {
                return;
            }
            if self.any_sort_plugin_calling() {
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
            if !self.any_sort_plugin_busy() && self.sort_items_by_plugin_columns(false) {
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
                self.group_by,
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
