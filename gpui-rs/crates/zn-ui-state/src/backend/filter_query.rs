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

/// What one list query needs, copied out of `AppState` so it can run on another thread.
pub(super) enum ItemsQuery {
    Fulltext {
        query: String,
        library_id: i64,
    },
    List {
        opts: ListOptions,
        /// With more than one tag the database filters on the first and the rest are checked
        /// here; empty or one tag is left to the database.
        tags: Vec<String>,
        group_by_key: Option<&'static str>,
        /// Load every page now instead of a first page (the rest follows in the background).
        load_everything: bool,
    },
}

pub(super) enum ItemsQueryResult {
    /// `None` when the search failed: the hits on screen stay.
    Fulltext(Option<(i64, Vec<SearchHit>)>),
    List {
        loaded: Option<(Vec<ItemSummary>, i64)>,
        /// `None` when the several-tags filter ran: the groups are counted from the items.
        groups: Option<Vec<ItemGroup>>,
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
            tags,
            group_by_key,
            load_everything,
        } => {
            let mut loaded = if load_everything {
                list_all_items(db, &mut opts)
            } else {
                list_items(db, &opts).ok().map(|l| (l.items, l.total))
            };
            if tags.len() > 1 {
                if let Some((items, total)) = loaded.as_mut() {
                    items.retain(|it| {
                        it.tags.as_ref().is_some_and(|have| {
                            tags.iter().all(|want| have.iter().any(|t| t.tag == *want))
                        })
                    });
                    *total = items.len() as i64;
                    return ItemsQueryResult::List {
                        loaded,
                        groups: None,
                    };
                }
            }
            let groups = group_by_key
                .and_then(|by| list_item_groups(db, by, opts.dir.as_deref(), &opts).ok())
                .map(|g| g.groups)
                .unwrap_or_default();
            ItemsQueryResult::List {
                loaded,
                groups: Some(groups),
            }
        }
    }
}

impl AppState {
    /// Can the list be read on a second, read-only connection? (File-backed libraries on the
    /// desktop only.)
    fn background_reads_ok(&self) -> bool {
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
        let needs_client_filter = self.tag_filter.len() > 1;
        // A small first page keeps the UI responsive; the rest of the view is loaded on a
        // background connection (file-backed libraries only). Everything else loads fully now.
        let load_everything = needs_client_filter || !self.background_reads_ok();
        let opts = self.build_list_options(
            if load_everything {
                ITEM_PAGE_SIZE
            } else {
                FIRST_PAGE_ITEMS
            },
            0,
        );
        ItemsQuery::List {
            opts,
            tags: if needs_client_filter {
                self.tag_filter.clone()
            } else {
                Vec::new()
            },
            group_by_key: self.group_by.api_key(),
            load_everything,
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
        match result {
            ItemsQueryResult::Fulltext(found) => {
                if let Some((total, hits)) = found {
                    self.fulltext_total = total;
                    self.fulltext_hits = hits;
                }
            }
            ItemsQueryResult::List { loaded, groups } => {
                self.fulltext_hits.clear();
                self.fulltext_total = 0;
                if let Some((items, total)) = loaded {
                    self.total_items = total;
                    self.items = items;
                }
                match groups {
                    None => {
                        self.groups = compute_groups_from_items(&self.items, self.group_by);
                    }
                    Some(groups) => {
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
            }
        }
        self.reconcile_selection(fulltext);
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
            Some(result) => self.apply_items_result(result),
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
