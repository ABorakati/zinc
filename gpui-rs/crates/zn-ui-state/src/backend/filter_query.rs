//! The quick search box while the user types.
//!
//! Every keystroke updates `filter_query` at once, so the box shows each character without delay.
//! The list query itself waits until typing pauses ([`FILTER_QUERY_DEBOUNCE`]), runs on a
//! read-only connection off the UI thread, and its result is applied only if no newer query or
//! reload has started since (`search_generation`). `search_pending` is `true` from the first
//! keystroke until the results are on screen; the toolbar shows a spinner while it is.
//! The browser build has no second connection: it waits the same pause, then queries on the UI
//! thread.

use super::*;
#[cfg(not(target_arch = "wasm32"))]
use gpui::AppContext as _;

/// How long typing must pause before the list is searched.
pub const FILTER_QUERY_DEBOUNCE: Duration = Duration::from_millis(180);

/// First page size on `wasm32`, where the remaining pages hydrate cooperatively across frames.
#[cfg(target_arch = "wasm32")]
const WASM_FIRST_PAGE_ITEMS: i64 = 200;
#[cfg(target_arch = "wasm32")]
const WASM_HYDRATE_PAGE_SIZE: i64 = 400;

/// What one list query needs, copied out of `AppState` so it can run on another thread.
pub(super) enum ItemsQuery {
    Fulltext {
        query: String,
        library_id: i64,
    },
    List {
        opts: ListOptions,
        group_by_key: Option<&'static str>,
        /// Load every page now instead of a first page (the rest follows in the background).
        load_everything: bool,
        /// Pre-fetch the first row's `ItemDetail` on the worker thread (for view/library switches).
        fetch_first_detail: bool,
    },
}

pub(super) enum ItemsQueryResult {
    /// `None` when the search failed: the hits on screen stay.
    Fulltext(Option<(i64, Vec<SearchHit>)>),
    List {
        loaded: Option<(Vec<ItemSummary>, i64)>,
        groups: Vec<ItemGroup>,
        first_detail: Option<ItemDetail>,
    },
}

/// Run `query` on `db`. Pure with respect to `AppState`, so it may run on any thread.
pub(super) fn run_items_query(db: &dyn SqlBackend, query: ItemsQuery) -> ItemsQueryResult {
    match query {
        ItemsQuery::Fulltext { query, library_id } => {
            let res = search_items(
                db,
                &query,
                SearchOpts {
                    limit: Some(200),
                    offset: Some(0),
                    library: Some(library_id),
                },
            );
            ItemsQueryResult::Fulltext(res.ok().map(|r| (r.total, r.hits)))
        }
        ItemsQuery::List {
            mut opts,
            group_by_key,
            load_everything,
            fetch_first_detail,
        } => {
            let loaded = if load_everything {
                list_all_items(db, &mut opts)
            } else {
                list_items(db, &opts).ok().map(|l| (l.items, l.total))
            };
            let first_detail = if fetch_first_detail {
                loaded
                    .as_ref()
                    .and_then(|(items, _)| items.first())
                    .and_then(|first| get_item_detail(db, &first.key).ok().flatten())
            } else {
                None
            };
            let groups = group_by_key
                .and_then(|by| list_item_groups(db, by, opts.dir.as_deref(), &opts).ok())
                .map(|g| g.groups)
                .unwrap_or_default();
            ItemsQueryResult::List {
                loaded,
                groups,
                first_detail,
            }
        }
    }
}

impl AppState {
    /// Can the list be read on a second, read-only connection? (File-backed libraries on the
    /// desktop only.)
    /// True when interactive UI mutations (view/sort/group switches, duplicate scans,
    /// import/export) should run off the UI thread. The real desktop app opens via
    /// `AppState::open_fast` (`fast_boot == true`), while synchronous headless UI tests use
    /// `AppState::open` (`fast_boot == false`).
    pub(super) fn async_ui_ops_ok(&self) -> bool {
        self.fast_boot && self.background_reads_ok()
    }

    pub(super) fn background_reads_ok(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            !self.is_demo && !self.db_path.trim().is_empty() && self.db_path != ":memory:"
        }
    }

    /// The query for what the list should show now (view, tags, search text, sort, grouping).
    pub(super) fn items_query(&self) -> ItemsQuery {
        let text = self.filter_query.trim();
        if self.qmode == QuickSearchMode::Fulltext && !text.is_empty() {
            return ItemsQuery::Fulltext {
                query: text.to_owned(),
                library_id: self.library_id,
            };
        }
        // A small first page keeps the UI responsive; the rest of the view hydrates in the
        // background (read-only connection on desktop, yielding timer loop on wasm32).
        // In-memory / demo libraries load fully right away so synchronous tests see all rows.
        #[cfg(target_arch = "wasm32")]
        let (load_everything, first_limit) = (false, WASM_FIRST_PAGE_ITEMS);
        #[cfg(not(target_arch = "wasm32"))]
        let (load_everything, first_limit) = if !self.background_reads_ok() {
            (true, ITEM_PAGE_SIZE)
        } else {
            (false, FIRST_PAGE_ITEMS)
        };
        let opts = self.build_list_options(first_limit, 0);
        ItemsQuery::List {
            opts,
            group_by_key: self.group_by.api_key(),
            load_everything,
            fetch_first_detail: self.select_first_after_query,
        }
    }

    /// Put a finished query on screen. Any search still waiting or running is now outdated, so
    /// it is cancelled (its result is dropped when it arrives) and the spinner goes away.
    pub(super) fn apply_items_result(&mut self, result: ItemsQueryResult) {
        let fulltext = matches!(result, ItemsQueryResult::Fulltext(_));
        self.boot_generation = self.boot_generation.wrapping_add(1);
        #[cfg(not(target_arch = "wasm32"))]
        self.cancel_background_hydration();
        self.search_generation = self.search_generation.wrapping_add(1);
        self.search_pending = false;
        let select_first = std::mem::take(&mut self.select_first_after_query);
        let mut first_detail_loaded: Option<ItemDetail> = None;
        match result {
            ItemsQueryResult::Fulltext(found) => {
                if let Some((total, hits)) = found {
                    self.fulltext_total = total;
                    self.fulltext_hits = hits;
                }
            }
            ItemsQueryResult::List {
                loaded,
                groups,
                first_detail,
            } => {
                self.fulltext_hits.clear();
                self.fulltext_total = 0;
                first_detail_loaded = first_detail;
                if let Some((items, total)) = loaded {
                    self.total_items = total;
                    self.items = items;
                }
                self.groups = groups;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if self.background_reads_ok()
                        && (self.items.len() as i64) < self.total_items
                    {
                        self.spawn_background_hydration();
                    }
                }
            }
        }
        if select_first && !fulltext {
            if let Some(first) = self.items.first().map(|i| i.key.clone()) {
                self.selected_keys = vec![first.clone()];
                self.primary_selected = Some(first);
                self.focus_index = 0;
                self.invalidate_selection_cache();
                if let Some(det) = first_detail_loaded {
                    self.selected_detail = Some(det);
                } else {
                    self.load_selected_detail_sync();
                }
            } else {
                self.selected_keys.clear();
                self.primary_selected = None;
                self.focus_index = 0;
                self.invalidate_selection_cache();
                self.selected_detail = None;
            }
            self.sync_services_selection();
        } else {
            self.reconcile_selection(fulltext);
        }
    }

    /// Run the active list query off the UI thread on file-backed desktop libraries, or
    /// synchronously on `:memory:`, demo, and browser libraries (with cooperative page
    /// hydration on `wasm32`).
    pub(super) fn reload_items_async_or_sync(&mut self, cx: &mut Context<Self>) {
        if self.async_ui_ops_ok() {
            #[cfg(not(target_arch = "wasm32"))]
            self.cancel_background_hydration();
            self.search_generation = self.search_generation.wrapping_add(1);
            self.search_pending = true;
            self.spawn_filter_query(self.search_generation, Duration::ZERO, cx);
        } else {
            self.reload_items_sync();
            #[cfg(target_arch = "wasm32")]
            self.spawn_wasm_hydration_if_needed(cx);
        }
    }

    /// On `wasm32`, incrementally hydrate pages beyond the first 200 items across yielding
    /// event-loop turns so large browser libraries never freeze the tab.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn spawn_wasm_hydration_if_needed(&mut self, cx: &mut Context<Self>) {
        if self.fulltext_results_shown() || (self.items.len() as i64) >= self.total_items {
            return;
        }
        if self.wasm_hydration_gen == self.boot_generation {
            return;
        }
        let search_gen = self.search_generation;
        let boot_gen = self.boot_generation;
        let library_id = self.library_id;
        self.wasm_hydration_gen = boot_gen;
        let mut opts = self.build_list_options(WASM_HYDRATE_PAGE_SIZE, self.items.len() as i64);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(Duration::ZERO).await;
                let keep_going = this
                    .update(cx, |st, cx| {
                        if st.search_generation != search_gen
                            || st.boot_generation != boot_gen
                            || st.library_id != library_id
                        {
                            return false;
                        }
                        let offset = st.items.len() as i64;
                        if offset >= st.total_items {
                            return false;
                        }
                        opts.offset = Some(offset);
                        match list_items(&*st.db, &opts) {
                            Ok(page) => {
                                let n = page.items.len();
                                st.total_items = page.total;
                                st.items.extend(page.items);
                                st.bump_items_revision();
                                let more = n > 0 && (st.items.len() as i64) < st.total_items;
                                if !more {
                                    st.reconcile_selection(false);
                                }
                                cx.notify();
                                more
                            }
                            Err(_) => false,
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// The search box changed to `q`. The text is kept at once; the list follows after a pause.
    /// Clearing the box (or a change that leaves the search the same) does not wait.
    pub fn type_filter_query(&mut self, q: String, cx: &mut Context<Self>) {
        if q == self.filter_query {
            return;
        }
        if q.trim() == self.filter_query.trim() && !self.search_pending {
            // Only spaces at the ends changed: the search is the same, nothing to run.
            self.filter_query = q;
            cx.notify();
            return;
        }
        if q.trim().is_empty() {
            self.set_filter_query(q, cx);
            return;
        }
        let was_pending = self.search_pending;
        self.filter_query = q;
        self.search_generation = self.search_generation.wrapping_add(1);
        self.search_pending = true;
        self.spawn_filter_query(self.search_generation, FILTER_QUERY_DEBOUNCE, cx);
        if !was_pending {
            // The spinner and the clear button appear; later keystrokes change nothing else.
            cx.notify();
        }
    }

    /// Enter in the search box: run the waiting search now instead of after the pause.
    pub fn flush_filter_query(&mut self, cx: &mut Context<Self>) {
        if !self.search_pending {
            return;
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        self.spawn_filter_query(self.search_generation, Duration::ZERO, cx);
    }

    /// Wait `delay`, then run the query for `generation` (unless a newer one replaced it) and
    /// apply its result (unless one replaced it meanwhile).
    fn spawn_filter_query(&mut self, generation: u64, delay: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let job = this
                .update(cx, |st, cx| st.start_filter_query(generation, cx))
                .ok()
                .flatten();
            let Some(job) = job else {
                return;
            };
            let result = job.await;
            let _ = this.update(cx, |st, cx| st.apply_filter_query(generation, result, cx));
        })
        .detach();
    }

    /// Start the query for `generation` on a read-only connection. Returns `None` when the
    /// generation is outdated, or (browser build, in-memory and demo libraries) after running
    /// the query right here.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_filter_query(
        &mut self,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Option<ItemsQueryResult>>> {
        if generation != self.search_generation {
            return None;
        }
        self.filter_query_runs += 1;
        if !self.background_reads_ok() {
            self.reload_items_sync();
            cx.notify();
            return None;
        }
        let query = self.items_query();
        let db_path = self.db_path.clone();
        Some(cx.background_spawn(async move {
            let db = RusqliteBackend::open_readonly(&db_path).ok()?;
            Some(run_items_query(&db, query))
        }))
    }

    #[cfg(target_arch = "wasm32")]
    fn start_filter_query(
        &mut self,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Option<ItemsQueryResult>>> {
        if generation != self.search_generation {
            return None;
        }
        self.filter_query_runs += 1;
        self.reload_items_sync();
        self.spawn_wasm_hydration_if_needed(cx);
        cx.notify();
        None
    }

    /// Store a finished background query. Does nothing when `generation` is not the newest
    /// request, so a slow, outdated result never replaces a newer one. `None` means the read-only
    /// connection could not be opened: the query runs here instead.
    fn apply_filter_query(
        &mut self,
        generation: u64,
        result: Option<ItemsQueryResult>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.search_generation {
            return;
        }
        match result {
            Some(result) => {
                self.apply_items_result(result);
                self.bump_items_revision();
            }
            None => self.reload_items_sync(),
        }
        cx.notify();
    }
}

/// The keys the list shows: the full-text hits while those are on screen, else the items.
fn listed_keys<'a>(
    items: &'a [ItemSummary],
    hits: &'a [SearchHit],
    fulltext: bool,
) -> HashSet<&'a str> {
    if fulltext {
        hits.iter().map(|hit| hit.key.as_str()).collect()
    } else {
        items.iter().map(|item| item.key.as_str()).collect()
    }
}

/// Drop the selected keys that are not `listed`. A primary selection that is gone moves to the
/// last key left (or none). Returns whether anything changed.
fn prune_selection(
    selected: &mut Vec<String>,
    primary: &mut Option<String>,
    listed: &HashSet<&str>,
) -> bool {
    let before = selected.len();
    selected.retain(|key| listed.contains(key.as_str()));
    let mut changed = selected.len() != before;
    if primary.as_deref().is_some_and(|key| !listed.contains(key)) {
        *primary = selected.last().cloned();
        changed = true;
    }
    changed
}

/// The keys a delete may act on: the selection (or, without one, the primary item), cut down
/// to the keys that are `listed`.
fn delete_targets(
    selected: &[String],
    primary: Option<&str>,
    listed: &HashSet<&str>,
) -> Vec<String> {
    let wanted: Vec<&str> = if selected.is_empty() {
        primary.into_iter().collect()
    } else {
        selected.iter().map(String::as_str).collect()
    };
    wanted
        .into_iter()
        .filter(|key| listed.contains(key))
        .map(str::to_owned)
        .collect()
}

impl AppState {
    /// Is the list showing full-text hits instead of items?
    pub fn fulltext_results_shown(&self) -> bool {
        self.qmode == QuickSearchMode::Fulltext && !self.filter_query.trim().is_empty()
    }

    /// What Delete and Shift+Delete may act on: the selected items that the list shows right
    /// now. A selection the search, tag filter or view has hidden never reaches the Trash.
    pub fn delete_target_keys(&self) -> Vec<String> {
        let listed = listed_keys(
            &self.items,
            &self.fulltext_hits,
            self.fulltext_results_shown(),
        );
        delete_targets(
            &self.selected_keys,
            self.primary_selected.as_deref(),
            &listed,
        )
    }

    /// After the list changed, drop selected items it no longer shows. A list that is still
    /// loading page by page is left alone until its last page arrives (`drain_bg_hydration`).
    pub(super) fn reconcile_selection(&mut self, fulltext: bool) {
        if !fulltext && (self.items.len() as i64) < self.total_items {
            return;
        }
        if self.selected_keys.is_empty() && self.primary_selected.is_none() {
            return;
        }
        let primary_before = self.primary_selected.clone();
        let changed = {
            let listed = listed_keys(&self.items, &self.fulltext_hits, fulltext);
            prune_selection(&mut self.selected_keys, &mut self.primary_selected, &listed)
        };
        if !changed {
            return;
        }
        if !fulltext {
            self.focus_index = self.focus_index.min(self.items.len().saturating_sub(1));
        }
        if self.primary_selected != primary_before {
            self.editing_field = None;
            self.editing_note_key = None;
            self.load_selected_detail_sync();
            self.sync_services_selection();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set<'a>(keys: &[&'a str]) -> HashSet<&'a str> {
        keys.iter().copied().collect()
    }

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| (*k).to_owned()).collect()
    }

    #[test]
    fn a_search_that_hides_the_selected_item_clears_the_selection() {
        let mut selected = keys(&["PAPER001"]);
        let mut primary = Some("PAPER001".to_owned());
        // The search matches nothing: the list is empty.
        let changed = prune_selection(&mut selected, &mut primary, &set(&[]));
        assert!(changed);
        assert!(selected.is_empty());
        assert_eq!(primary, None);
    }

    #[test]
    fn pruning_keeps_listed_items_and_moves_the_primary_to_one_that_is_left() {
        let mut selected = keys(&["A", "B", "C"]);
        let mut primary = Some("C".to_owned());
        let changed = prune_selection(&mut selected, &mut primary, &set(&["A", "B"]));
        assert!(changed);
        assert_eq!(selected, keys(&["A", "B"]));
        assert_eq!(primary.as_deref(), Some("B"));

        let changed = prune_selection(&mut selected, &mut primary, &set(&["A", "B"]));
        assert!(!changed, "a selection the list still shows is left alone");
    }

    #[test]
    fn trash_targets_never_include_an_item_the_list_does_not_show() {
        // A stale selection (the filter was applied without pruning it) trashes nothing.
        let hidden = delete_targets(&keys(&["PAPER001"]), Some("PAPER001"), &set(&[]));
        assert!(hidden.is_empty());

        // The primary item alone is used when nothing is selected, but only if it is listed.
        assert!(delete_targets(&[], Some("PAPER001"), &set(&[])).is_empty());
        assert_eq!(
            delete_targets(&[], Some("PAPER001"), &set(&["PAPER001"])),
            keys(&["PAPER001"])
        );

        // Of a mixed selection only the listed items remain.
        assert_eq!(
            delete_targets(&keys(&["SHOWN", "HIDDEN"]), None, &set(&["SHOWN"])),
            keys(&["SHOWN"])
        );
    }
}
