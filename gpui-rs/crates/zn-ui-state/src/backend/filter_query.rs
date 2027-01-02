//! The quick search box while the user types.
//!
//! Every keystroke updates `filter_query` at once, so the box shows each character without delay.
//! The list query runs on a read-only connection off the UI thread, and its result is applied only
//! if no newer query or reload has started since (`generation`). The normal mode searches after every
//! letter; the others wait until typing pauses ([`FILTER_QUERY_DEBOUNCE`]). Only one typed query
//! runs at a time: a new letter stops it, and the newest text is searched as soon as it has ended.
//! `search_pending` is `true` from the first keystroke until the results are on screen. The spinner
//! and the dimmed list follow `search_slow`, so that they do not flicker with every letter.
//! The browser build has no second connection: it waits for the pause in every mode, then queries
//! on the UI thread.

use super::*;
#[cfg(not(target_arch = "wasm32"))]
use gpui::AppContext as _;

/// How long typing must pause before the list is searched, in the modes that do not search after every letter.
pub const FILTER_QUERY_DEBOUNCE: Duration = Duration::from_millis(180);

/// How long the results may take before the list shows that it waits for them.
pub const SEARCH_IS_SLOW: Duration = Duration::from_millis(150);

/// First page size on `wasm32`, where the remaining pages hydrate cooperatively across frames.
#[cfg(target_arch = "wasm32")]
const WASM_FIRST_PAGE_ITEMS: i64 = 200;
#[cfg(target_arch = "wasm32")]
const WASM_HYDRATE_PAGE_SIZE: i64 = 400;

/// Where a full-text or semantic search looks: the library, or only what the view, the tags and the advanced
/// search leave of it.
pub(super) struct SearchScope {
    library_id: i64,
    /// `None` for the whole library.
    views: Option<Vec<ListOptions>>,
    pub(super) in_trash: bool,
    /// What the rows of the results show, and how they are sorted unless the best match is first.
    rows: ListOptions,
    sorted: bool,
}

impl SearchScope {
    /// The items to search, or `None` for all of the library.
    pub(super) fn keys(&self, db: &dyn SqlBackend) -> Option<Vec<String>> {
        let views = self.views.as_ref()?;
        Some(views.iter().flat_map(|opts| list_item_keys(db, opts).unwrap_or_default()).collect())
    }

    /// Every item of the library that is not in the Trash.
    pub(super) fn whole_library(&self, db: &dyn SqlBackend) -> Vec<ItemSummary> {
        list_all_items(db, &mut self.rows.clone()).map(|(items, _)| items).unwrap_or_default()
    }

    pub(super) fn is_whole_library(&self) -> bool {
        self.views.is_none()
    }

    pub(super) fn search(
        &self,
        db: &dyn SqlBackend,
        query: &str,
        limit: i64,
        keys: Option<&[String]>,
    ) -> zn_base::error::CoreResult<zn_search::search::fts::SearchResult> {
        let opts = SearchOpts { limit: Some(limit), offset: Some(0), library: Some(self.library_id) };
        match keys {
            None => search_items(db, query, opts),
            Some(keys) => {
                let within = zn_search::search::fts::SearchWithin { keys, may_read: &|_| true, in_trash: self.in_trash };
                zn_search::search::fts::search_items_within(db, query, opts, &within)
            }
        }
    }

    /// Of these keys, the ones of items in this library, in the Trash or not in it.
    pub(super) fn in_library(&self, db: &dyn SqlBackend, keys: &[&str]) -> HashSet<String> {
        let sql = "SELECT i.key FROM json_each(?) j CROSS JOIN items i ON i.key = j.value WHERE i.deleted = ? AND i.library_id = ?";
        let keys = zn_base::traits::SqlValue::Text(serde_json::to_string(keys).unwrap_or_default());
        let found = db.query_rows(sql, &[keys, zn_base::traits::SqlValue::Integer(self.in_trash.into()), zn_base::traits::SqlValue::Integer(self.library_id)]);
        found.unwrap_or_default().iter().filter_map(|row| row.get_str("key").map(str::to_owned)).collect()
    }

    /// Sorts `hits` as the list would. The database does it, so that the same rules apply.
    fn sort<H>(&self, db: &dyn SqlBackend, hits: &mut [H], key: impl Fn(&H) -> &str) {
        let keys: Vec<&str> = hits.iter().map(&key).collect();
        let filter = zn_db::db::items::ExtraFilter {
            sql: "i.key IN (SELECT value FROM json_each(?))".to_owned(),
            params: vec![zn_base::traits::SqlValue::Text(serde_json::to_string(&keys).unwrap_or_default())],
            include_trash: false,
        };
        let opts = ListOptions { extra_filter: Some(filter), trash: self.in_trash, ..self.rows.clone() };
        let order = list_item_keys(db, &opts).unwrap_or_default();
        let places: HashMap<&str, usize> = order.iter().enumerate().map(|(at, key)| (key.as_str(), at)).collect();
        hits.sort_by_key(|hit| places.get(key(hit)).copied().unwrap_or(usize::MAX));
    }

    /// The rows of the list for `hits`, in the same order. Hits without a row are dropped, so that both have the same
    /// length.
    pub(super) fn rows_of<H>(&self, db: &dyn SqlBackend, hits: &mut Vec<H>, key: impl Fn(&H) -> &str) -> Vec<ItemSummary> {
        if self.sorted {
            self.sort(db, hits, &key);
        }
        let keys: Vec<&str> = hits.iter().map(&key).collect();
        let read = list_items_with_keys(db, &keys, &self.rows).unwrap_or_default();
        let order = list_load::RowOrder::new(keys.into_iter().map(str::to_owned).collect());
        let (rows, _) = list_load::in_order(&order, [Vec::new(), Vec::new()], read);
        let listed: HashSet<&str> = rows.iter().map(|item| item.key.as_str()).collect();
        hits.retain(|hit| listed.contains(key(hit)));
        rows
    }
}

/// What one list query needs, copied out of `AppState` so it can run on another thread.
pub(super) enum ItemsQuery {
    Fulltext {
        query: String,
        scope: SearchScope,
    },
    /// Nothing: [`AppState::run_hybrid_semantic_search`] reads the results with their rows.
    Semantic,
    List {
        opts: ListOptions,
        group_mode: list_load::ListGroupMode,
        /// Load every page now instead of a first page (the rest follows in the background).
        load_everything: bool,
        /// Pre-fetch the first row's `ItemDetail` on the worker thread (for view/library switches).
        fetch_first_detail: bool,
        /// The rows in memory, when only the order and the others have to be read.
        known: Option<list_load::KnownRows>,
    },
    /// Deduplicated union across two or more selected collections, saved searches, or libraries.
    MultiView {
        views: Vec<ListOptions>,
        sort_levels: Vec<SortLevel>,
        fetch_first_detail: bool,
    },
}

pub(super) enum ItemsQueryResult {
    /// `None` when the search failed: the hits on screen stay.
    Fulltext(Option<(i64, Vec<SearchHit>, Vec<ItemSummary>)>),
    Semantic,
    List {
        loaded: Option<LoadedRows>,
        groups: Vec<ItemGroup>,
        first_detail: Option<ItemDetail>,
    },
}

pub(super) enum LoadedRows {
    /// Rows from the first one on, and the total of the view.
    First(Vec<ItemSummary>, i64),
    /// The whole view: the order of its items, and those that were not in memory or have changed.
    Order { order: list_load::RowOrder, read: Vec<ItemSummary> },
}

impl LoadedRows {
    fn first_key(&self) -> Option<&str> {
        match self {
            Self::First(items, _) => items.first().map(|item| item.key.as_str()),
            Self::Order { order, .. } => order.first.as_deref(),
        }
    }

    pub(super) fn read(&self) -> &[ItemSummary] {
        match self {
            Self::First(items, _) | Self::Order { read: items, .. } => items,
        }
    }
}

/// The items that files and notes with these keys belong to.
pub(super) fn parents_of(db: &dyn SqlBackend, keys: &[String]) -> Vec<String> {
    let sql = "SELECT i.parent_key AS key FROM json_each(?) j CROSS JOIN items i ON i.key = j.value WHERE i.parent_key IS NOT NULL";
    let keys = zn_base::traits::SqlValue::Text(serde_json::to_string(keys).unwrap_or_default());
    let rows = db.query_rows(sql, &[keys]).unwrap_or_default();
    rows.iter().filter_map(|row| row.get_str("key").map(str::to_owned)).collect()
}

/// Reads the order of the view and only the items that are not `known`. `None` when so many are missing that a first
/// page shows sooner.
fn read_what_changed(db: &dyn SqlBackend, opts: &ListOptions, known: list_load::KnownRows, all: bool) -> Option<LoadedRows> {
    let list_load::KnownRows { keys, mut changed } = known;
    // The row of an item shows its files and notes as well.
    changed.extend(parents_of(db, &changed));
    let changed: HashSet<String> = changed.into_iter().collect();
    let order = list_item_keys(db, opts).ok()?;
    let missing: Vec<&str> = order.iter().map(String::as_str).filter(|key| !keys.contains(*key) || changed.contains(*key)).collect();
    if !all && missing.len() as i64 > opts.limit.unwrap_or(ITEM_PAGE_SIZE) {
        return None;
    }
    let read = list_items_with_keys(db, &missing, opts).ok()?;
    Some(LoadedRows::Order { order: list_load::RowOrder::new(order), read })
}

/// Run `query` on `db`. Pure with respect to `AppState`, so it may run on any thread.
/// `base_dir` is the folder of linked files with a relative path.
pub(super) fn run_items_query(db: &dyn SqlBackend, query: ItemsQuery, base_dir: Option<&str>) -> ItemsQueryResult {
    match query {
        ItemsQuery::Fulltext { query, scope } => {
            let found = scope.search(db, &query, 200, scope.keys(db).as_deref());
            ItemsQueryResult::Fulltext(found.ok().map(|mut found| {
                let rows = scope.rows_of(db, &mut found.hits, |hit| &hit.key);
                (found.total, found.hits, rows)
            }))
        }
        ItemsQuery::Semantic => ItemsQueryResult::Semantic,
        ItemsQuery::List {
            mut opts,
            group_mode,
            load_everything,
            fetch_first_detail,
            known,
        } => {
            let changed = known.and_then(|known| read_what_changed(db, &opts, known, load_everything));
            let loaded = if changed.is_some() {
                changed
            } else if load_everything {
                list_all_items(db, &mut opts).map(|(items, total)| LoadedRows::First(items, total))
            } else if let Some(wanted) = opts.limit.filter(|limit| *limit > ITEM_PAGE_SIZE) {
                list_first_items(db, &mut opts, wanted as usize).map(|(items, total)| LoadedRows::First(items, total))
            } else {
                list_items(db, &opts).ok().map(|l| LoadedRows::First(l.items, l.total))
            };
            let first_detail = if fetch_first_detail {
                loaded
                    .as_ref()
                    .and_then(LoadedRows::first_key)
                    .and_then(|first| item_detail_in(db, first, base_dir))
            } else {
                None
            };
            let groups = match group_mode {
                list_load::ListGroupMode::None => Vec::new(),
                list_load::ListGroupMode::Sql(by) => {
                    list_item_groups(db, by, opts.dir.as_deref(), &opts)
                        .ok()
                        .map(|g| g.groups)
                        .unwrap_or_default()
                }
            };
            ItemsQueryResult::List {
                loaded,
                groups,
                first_detail,
            }
        }
        ItemsQuery::MultiView {
            views,
            sort_levels,
            fetch_first_detail,
        } => {
            let mut seen = HashSet::new();
            let mut union_items = Vec::new();
            let mut any_ok = false;
            for mut opts in views {
                if let Some((items, _)) = list_all_items(db, &mut opts) {
                    any_ok = true;
                    for item in items {
                        if seen.insert(item.key.clone()) {
                            union_items.push(item);
                        }
                    }
                }
            }
            sort_items_by_levels(&mut union_items, &sort_levels);
            let total = union_items.len() as i64;
            let first_detail = if fetch_first_detail {
                union_items
                    .first()
                    .and_then(|first| item_detail_in(db, &first.key, base_dir))
            } else {
                None
            };
            ItemsQueryResult::List {
                loaded: any_ok.then_some(LoadedRows::First(union_items, total)),
                groups: Vec::new(),
                first_detail,
            }
        }
    }
}

/// Apply structured Zotero-11 quick-search syntax (e.g. `by:smith`, `after:2020`, `tag:"to read"`,
/// `creator is smith and (tag is foo or bar)`) onto `opts.extra_filter`.
/// Returns `true` when structured syntax was compiled and attached (so callers should clear `opts.q`).
pub(super) fn apply_structured_quick_query(
    db: &dyn SqlBackend,
    raw_query: &str,
    qmode: QuickSearchMode,
    opts: &mut ListOptions,
) -> bool {
    let trimmed = raw_query.trim();
    if trimmed.is_empty()
        || matches!(qmode, QuickSearchMode::Fulltext | QuickSearchMode::Semantic)
    {
        return false;
    }
    let parsed = zn_search::search::quick::parse_structured_quick_query(trimmed);
    if !parsed.has_structured_syntax {
        return false;
    }
    let engine_mode = match qmode {
        QuickSearchMode::TitleCreatorYear => {
            zn_search::searches::types::QuickSearchMode::TitleCreatorYear
        }
        QuickSearchMode::Fields => zn_search::searches::types::QuickSearchMode::Fields,
        QuickSearchMode::Everything => zn_search::searches::types::QuickSearchMode::Everything,
        QuickSearchMode::Fulltext | QuickSearchMode::Semantic => return false,
    };
    #[cfg(not(target_arch = "wasm32"))]
    let now_ms = zn_search::searches::eval::system_now_ms();
    #[cfg(target_arch = "wasm32")]
    let now_ms = 0;
    let Ok(clause) =
        zn_search::search::quick::compile_structured_quick_query(db, &parsed, engine_mode, now_ms)
    else {
        return false;
    };
    saved_search_full::and_extra_filter(
        opts,
        zn_db::db::items::ExtraFilter {
            sql: clause.sql,
            params: clause.params,
            include_trash: false,
        },
    );
    true
}

fn item_field_str<'a>(item: &'a ItemSummary, key: &str) -> &'a str {
    match key {
        "title" => &item.title,
        "creator" => &item.creators_summary,
        "publication" | "publicationTitle" => item.publication.as_deref().unwrap_or(""),
        "dateAdded" => &item.date_added,
        "itemType" => &item.item_type,
        other => item
            .fields
            .as_ref()
            .and_then(|f| f.get(other))
            .and_then(Value::as_str)
            .unwrap_or(""),
    }
}

pub(super) fn cmp_item_by_key(a: &ItemSummary, b: &ItemSummary, key: &str) -> std::cmp::Ordering {
    if let Some(tag) = tag_columns::tag_of_column(key) {
        return tag_columns::has_tag(a, tag).cmp(&tag_columns::has_tag(b, tag));
    }
    match key {
        "year" => a.year.cmp(&b.year),
        "attachmentCount" => a.attachment_count.cmp(&b.attachment_count),
        "noteCount" => a.note_count.cmp(&b.note_count),
        "dateAddedMonth" => a.date_added.get(..7).cmp(&b.date_added.get(..7)),
        "dateModifiedMonth" => item_field_str(a, "dateModified").get(..7).cmp(&item_field_str(b, "dateModified").get(..7)),
        other => item_field_str(a, other)
            .to_lowercase()
            .cmp(&item_field_str(b, other).to_lowercase()),
    }
}

fn cmp_item_by_level(a: &ItemSummary, b: &ItemSummary, level: &SortLevel) -> std::cmp::Ordering {
    let ord = cmp_item_by_key(a, b, &level.key);
    match level.dir {
        SortDir::Asc => ord,
        SortDir::Desc => ord.reverse(),
    }
}

fn sort_items_by_levels(items: &mut [ItemSummary], levels: &[SortLevel]) {
    items.sort_by(|a, b| {
        for level in levels {
            let ord = cmp_item_by_level(a, b, level);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then_with(|| a.key.cmp(&b.key))
    });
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

    /// Where the full-text and semantic searches look now.
    pub(super) fn search_scope(&self) -> SearchScope {
        let filtered = !self.tag_filter.is_empty()
            || self.active_advanced_search.is_some()
            || self.active_advanced_search_tree.is_some();
        let options = |view: &LibraryView| self.build_list_options_for(self.library_id, view, ITEM_PAGE_SIZE, 0);
        let rows = ListOptions {
            tags: None,
            extra_filter: None,
            sort: self.results_sort.as_ref().map(|level| tag_columns::db_sort_key(&level.key)),
            dir: self.results_sort.as_ref().map(|level| level.dir.as_str().to_owned()),
            then: Some("title:asc".to_owned()),
            ..options(&LibraryView::MyLibrary)
        };
        let in_trash = self.view == LibraryView::Trash && self.selected_views.len() < 2;
        let views = if self.selected_views.len() >= 2 {
            let here = self.selected_views.iter().filter(|(library, _)| *library == self.library_id);
            Some(here.map(|(_, view)| options(view)).collect())
        } else {
            (filtered || self.view != LibraryView::MyLibrary).then(|| vec![options(&self.view)])
        };
        SearchScope { library_id: self.library_id, views, in_trash, rows, sorted: self.results_sort.is_some() }
    }

    /// The query for what the list should show now (view, tags, search text, sort, grouping).
    pub(super) fn items_query(&self) -> ItemsQuery {
        let text = self.filter_query.trim();
        if self.qmode == QuickSearchMode::Fulltext && !text.is_empty() {
            return ItemsQuery::Fulltext {
                query: text.to_owned(),
                scope: self.search_scope(),
            };
        }
        if self.is_semantic_results_mode() {
            return ItemsQuery::Semantic;
        }
        if self.selected_views.len() >= 2 {
            let views = self
                .selected_views
                .iter()
                .map(|(lib_id, view)| self.build_list_options_for(*lib_id, view, ITEM_PAGE_SIZE, 0))
                .collect();
            return ItemsQuery::MultiView {
                views,
                sort_levels: self.db_sort_levels(),
                fetch_first_detail: self.list_load.select_first_after_query,
            };
        }
        // A small first page keeps the UI responsive; the rest of the view hydrates in the
        // background (read-only connection on desktop, yielding timer loop on wasm32).
        // In-memory / demo libraries load fully right away so synchronous tests see all rows.
        #[cfg(target_arch = "wasm32")]
        let (load_everything, first_limit) = (false, WASM_FIRST_PAGE_ITEMS);
        #[cfg(not(target_arch = "wasm32"))]
        let (load_everything, first_limit) = if !self.background_reads_ok()
            || self.sorts_by_plugin_column()
        {
            (true, ITEM_PAGE_SIZE)
        } else {
            // The first page reaches beyond what is on screen, or whoever is further down would lose the place.
            let on_screen = if self.shows_list_of_this_view() { self.list_rows_used.get() } else { 0 };
            (false, FIRST_PAGE_ITEMS + on_screen as i64)
        };
        let opts = self.build_list_options(first_limit, 0);
        let group_mode = self
            .group_by
            .api_key()
            .map_or(list_load::ListGroupMode::None, list_load::ListGroupMode::Sql);
        ItemsQuery::List {
            opts,
            group_mode,
            load_everything,
            known: None,
            fetch_first_detail: self.list_load.select_first_after_query,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shows_list_of_this_view(&self) -> bool {
        self.list_load.shown.as_ref().is_some_and(|shown| (shown.library, &shown.view) == (self.library_id, &self.view))
    }

    /// [`Self::items_query`] for a search or another order. Where the list goes to the selected item, which can be
    /// anywhere, it loads everything. That takes a quarter of a second for 12,000 items: not for the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    fn reordered_items_query(&self) -> ItemsQuery {
        let mut query = self.items_query();
        if let ItemsQuery::List { load_everything, .. } = &mut query {
            *load_everything |= self.shows_list_of_this_view()
                && self.primary_selected.is_some()
                && matches!(self.filter_query.trim(), search if search.is_empty() || self.list_load.shown.as_ref().is_some_and(|shown| shown.search == search));
        }
        query
    }

    /// Toggle `(library_id, view)` in the multi-view union selection (Ctrl/Cmd+Click).
    pub fn toggle_select_view(
        &mut self,
        library_id: i64,
        view: LibraryView,
        cx: &mut Context<Self>,
    ) {
        let target = (library_id, view.clone());
        if self.selected_views.is_empty() {
            let current = (self.library_id, self.view.clone());
            if current != target {
                self.selected_views.push(current);
                self.selected_views.push(target);
            }
        } else if let Some(pos) = self.selected_views.iter().position(|v| *v == target) {
            self.selected_views.remove(pos);
            if self.selected_views.len() == 1 {
                let (only_lib, only_view) = self.selected_views.remove(0);
                self.library_id = only_lib;
                self.view = only_view;
            }
        } else {
            self.selected_views.push(target);
        }
        self.active_tab = ActiveTab::Library;
        self.sync_reader_page_registry(cx);
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Select an inclusive contiguous range of views between `anchor` and `target` in `ordered`
    /// (Shift+Click).
    pub fn range_select_views(
        &mut self,
        library_id: i64,
        anchor: LibraryView,
        target: LibraryView,
        ordered: &[LibraryView],
        cx: &mut Context<Self>,
    ) {
        let Some(a) = ordered.iter().position(|v| *v == anchor) else {
            self.toggle_select_view(library_id, target, cx);
            return;
        };
        let Some(b) = ordered.iter().position(|v| *v == target) else {
            self.toggle_select_view(library_id, target, cx);
            return;
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        self.selected_views = ordered[lo..=hi]
            .iter()
            .map(|v| (library_id, v.clone()))
            .collect();
        self.library_id = library_id;
        self.view = target;
        self.active_tab = ActiveTab::Library;
        self.sync_reader_page_registry(cx);
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Select all sibling collections sharing `parent_key` inside `library_id`.
    pub fn select_all_views_in_parent(
        &mut self,
        library_id: i64,
        parent_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let views: Vec<(i64, LibraryView)> = self
            .collections
            .iter()
            .filter(|c| c.parent_key.as_deref() == parent_key)
            .map(|c| (library_id, LibraryView::Collection(c.key.clone())))
            .collect();
        if views.is_empty() {
            return;
        }
        self.selected_views = views;
        if self.selected_views.len() == 1 {
            let (lib, v) = self.selected_views.remove(0);
            self.library_id = lib;
            self.view = v;
        }
        self.active_tab = ActiveTab::Library;
        self.sync_reader_page_registry(cx);
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Clear any multi-collection / multi-library union selection and return to the active single view.
    pub fn clear_multi_view_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selected_views.is_empty() {
            self.selected_views.clear();
            self.reload_items_async_or_sync(cx);
            cx.notify();
        }
    }

    /// Run the active list query off the UI thread on file-backed desktop libraries, or
    /// synchronously on `:memory:`, demo, and browser libraries (with cooperative page
    /// hydration on `wasm32`).
    pub(super) fn reload_items_async_or_sync(&mut self, cx: &mut Context<Self>) {
        self.clear_pending_library_reload();
        if self.is_semantic_results_mode() {
            // A list that is still loading is not the results.
            self.list_load.begin_list_load();
            let text = self.filter_query.clone();
            self.run_hybrid_semantic_search(&text, cx);
        } else if self.async_ui_ops_ok() {
            let generation = self.list_load.begin_list_load();
            self.wait_for_results(cx);
            self.spawn_filter_query(generation, Duration::ZERO, false, cx);
        } else {
            self.reload_changed_items_sync();
            #[cfg(target_arch = "wasm32")]
            self.spawn_wasm_hydration_if_needed(cx);
        }
    }

    /// On `wasm32`, incrementally hydrate pages beyond the first 200 items across yielding
    /// event-loop turns so large browser libraries never freeze the tab.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn spawn_wasm_hydration_if_needed(&mut self, cx: &mut Context<Self>) {
        if (self.items.len() as i64) >= self.total_items {
            return;
        }
        let load_gen = self.list_load.generation;
        if self.list_load.wasm_hydration_gen == load_gen {
            return;
        }
        let library_id = self.library_id;
        self.list_load.wasm_hydration_gen = load_gen;
        let mut opts = self.build_list_options(WASM_HYDRATE_PAGE_SIZE, self.items.len() as i64);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(Duration::ZERO).await;
                let keep_going = this
                    .update(cx, |st, cx| {
                        if !st.list_load.is_current(load_gen) || st.library_id != library_id {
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
                                    st.reconcile_selection();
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

    /// The list now waits for results. If they take long, it shows that, too.
    pub(super) fn wait_for_results(&mut self, cx: &mut Context<Self>) {
        if self.search_pending {
            return;
        }
        self.search_pending = true;
        self.search_slow = false;
        self.search_waits = self.search_waits.wrapping_add(1);
        let wait = self.search_waits;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(SEARCH_IS_SLOW).await;
            let _ = this.update(cx, |st, cx| {
                if st.search_pending && st.search_waits == wait {
                    st.search_slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The results are so slow that the list shows it.
    pub fn search_is_slow(&self) -> bool {
        self.search_pending && self.search_slow
    }

    /// Nothing is listed because the rows are still to come, and not because the last search found nothing.
    pub fn awaits_first_rows(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        let found_nothing = false;
        #[cfg(not(target_arch = "wasm32"))]
        let found_nothing = !self.search_slow && self.shows_list_of_this_view();
        self.search_pending && self.items.is_empty() && !found_nothing
    }

    /// How long typing must pause before the text is searched. The normal mode reads on another thread and is cheap.
    /// All fields and tags take three to four times as long.
    fn typing_pause(&self) -> Duration {
        match self.qmode {
            QuickSearchMode::TitleCreatorYear if self.background_reads_ok() => Duration::ZERO,
            _ => FILTER_QUERY_DEBOUNCE,
        }
    }

    /// The search box changed to `q`. The text is kept at once; the list follows after [`Self::typing_pause`].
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
        self.clear_pending_library_reload();
        self.filter_query = q;
        let generation = self.list_load.begin_typed_search();
        self.wait_for_results(cx);
        self.spawn_filter_query(generation, self.typing_pause(), true, cx);
        if !was_pending {
            // The clear button appears; later keystrokes change nothing else.
            cx.notify();
        }
    }

    /// Enter in the search box: run the waiting search now instead of after the pause.
    pub fn flush_filter_query(&mut self, cx: &mut Context<Self>) {
        if !self.search_pending {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.list_load.running_search.as_ref().is_some_and(|search| self.list_load.is_current(search.generation)) {
            return;
        }
        let generation = self.list_load.begin_typed_search();
        self.spawn_filter_query(generation, Duration::ZERO, true, cx);
    }

    /// Wait `delay`, then run the query for `generation` (unless a newer one replaced it) and
    /// apply its result (unless one replaced it meanwhile). A `typed` query waits for the typed query that still
    /// runs, and then runs only if it is the newest.
    fn spawn_filter_query(&mut self, mut generation: u64, delay: Duration, typed: bool, cx: &mut Context<Self>) {
        self.outdate_semantic_search();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let job = this
                    .update(cx, |st, cx| st.start_filter_query(generation, typed, cx))
                    .ok()
                    .flatten();
                let Some(job) = job else {
                    return;
                };
                let result = job.await;
                let waiting = this.update(cx, |st, cx| {
                    st.apply_filter_query(generation, result, cx);
                    #[cfg(not(target_arch = "wasm32"))]
                    if typed {
                        st.list_load.running_search = None;
                        return st.list_load.waiting_search.take();
                    }
                    None
                });
                let Ok(Some(newest)) = waiting else {
                    return;
                };
                generation = newest;
            }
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
        typed: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Option<list_load::ListLoadOutcome>>> {
        if !self.list_load.is_current(generation) {
            return None;
        }
        if typed && self.list_load.running_search.is_some() {
            self.list_load.waiting_search = Some(generation);
            return None;
        }
        self.filter_query_runs += 1;
        if self.is_semantic_results_mode() {
            let text = self.filter_query.clone();
            self.run_hybrid_semantic_search(&text, cx);
            return None;
        }
        if !self.background_reads_ok() {
            self.reload_changed_items_sync();
            cx.notify();
            return None;
        }
        let req = self.build_list_load_request(generation, self.reordered_items_query(), false, true);
        let db_path = req.db_path.clone();
        let stop = Arc::new(AtomicBool::new(false));
        if typed {
            self.list_load.running_search = Some(list_load::RunningSearch { generation, stop: Arc::clone(&stop) });
        }
        Some(cx.background_spawn(async move {
            let db = RusqliteBackend::open_readonly(&db_path).ok()?;
            db.stop_when(stop).ok()?;
            Some(list_load::execute_list_load(&db, req))
        }))
    }

    #[cfg(target_arch = "wasm32")]
    fn start_filter_query(
        &mut self,
        generation: u64,
        _typed: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Option<list_load::ListLoadOutcome>>> {
        if !self.list_load.is_current(generation) {
            return None;
        }
        self.filter_query_runs += 1;
        if self.is_semantic_results_mode() {
            let text = self.filter_query.clone();
            self.run_hybrid_semantic_search(&text, cx);
            return None;
        }
        self.reload_changed_items_sync();
        self.spawn_wasm_hydration_if_needed(cx);
        cx.notify();
        None
    }

    /// Store a finished background query through the unified [`AppState::apply_list_load`] path.
    /// Does nothing when `generation` is not the newest request, so a slow, outdated result never
    /// replaces a newer one. `None` means the read-only connection could not be opened: the query
    /// runs here instead.
    fn apply_filter_query(
        &mut self,
        generation: u64,
        outcome: Option<list_load::ListLoadOutcome>,
        cx: &mut Context<Self>,
    ) {
        if !self.list_load.is_current(generation) {
            return;
        }
        match outcome {
            Some(outcome) => {
                if !self.apply_list_load(outcome) {
                    return;
                }
            }
            None => self.reload_changed_items_sync(),
        }
        cx.notify();
    }
}

/// The keys the list shows.
fn listed_keys(items: &[ItemSummary]) -> HashSet<&str> {
    items.iter().map(|item| item.key.as_str()).collect()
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

    /// Is the list showing semantic & hybrid search hits instead of items?
    pub fn is_semantic_results_mode(&self) -> bool {
        self.qmode == QuickSearchMode::Semantic && !self.filter_query.trim().is_empty()
    }

    /// Does the list show the results of a full-text or semantic search? [`Self::items`] are then these results, the
    /// best one first. They are not grouped, and their files and notes are not shown.
    pub fn ranked_results_shown(&self) -> bool {
        self.fulltext_results_shown() || self.is_semantic_results_mode()
    }

    /// What Delete and Shift+Delete may act on: the selected items that the list shows right
    /// now. A selection the search, tag filter or view has hidden never reaches the Trash.
    pub fn delete_target_keys(&self) -> Vec<String> {
        delete_targets(&self.selected_keys, self.primary_selected.as_deref(), &listed_keys(&self.items))
    }

    /// After the list changed, drop selected items it no longer shows. A list that is still
    /// loading page by page is left alone until its last page arrives (`drain_bg_hydration`).
    pub(super) fn reconcile_selection(&mut self) {
        if (self.items.len() as i64) < self.total_items {
            return;
        }
        if self.selected_keys.is_empty() && self.primary_selected.is_none() {
            return;
        }
        let primary_before = self.primary_selected.clone();
        let changed = {
            let selected: HashSet<&str> =
                self.selected_keys.iter().chain(&self.primary_selected).map(String::as_str).collect();
            let listed = self.items.iter().map(|item| item.key.as_str()).filter(|key| selected.contains(key)).collect();
            prune_selection(&mut self.selected_keys, &mut self.primary_selected, &listed)
        };
        if changed {
            self.selection_pruned(primary_before);
        }
    }

    /// Takes the listed items that `hidden` names out of the selection.
    pub fn deselect_items(&mut self, hidden: impl Fn(&ItemSummary) -> bool, cx: &mut Context<Self>) {
        let primary_before = self.primary_selected.clone();
        let changed = {
            let hidden: HashSet<&str> =
                self.items.iter().filter(|item| hidden(item)).map(|item| item.key.as_str()).collect();
            let kept: Vec<String> = self
                .selected_keys
                .iter()
                .chain(&self.primary_selected)
                .filter(|key| !hidden.contains(key.as_str()))
                .cloned()
                .collect();
            let kept = kept.iter().map(String::as_str).collect();
            prune_selection(&mut self.selected_keys, &mut self.primary_selected, &kept)
        };
        if changed {
            self.selection_pruned(primary_before);
            cx.notify();
        }
    }

    fn selection_pruned(&mut self, primary_before: Option<String>) {
        self.focus_index = self.focus_index.min(self.items.len().saturating_sub(1));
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
