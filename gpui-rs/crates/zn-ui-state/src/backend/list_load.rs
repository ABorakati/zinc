//! Unified list loading pipeline, sidebar/tag/duplicate coordination, and bulk child loading.
//!
//! Every path that populates the item list — fast first paint, synchronous full reload,
//! asynchronous full reload, view/library switching, debounced quick search, and background
//! page hydration — runs through [`ListLoadRequest`], [`execute_list_load`], and
//! [`AppState::apply_list_load`], coordinated by a single monotonic `list_load.generation`
//! counter.

use zn_base::traits::SqlValue;
use zn_db::db::attachments::{FILE_NAME_COLUMN, is_agent_file, row_file_name};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::attachments::resolve_stored_path_with_base;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::items::list_items_to_end_together;

use super::*;

/// Maximum number of parent item keys bound into a single `json_each(?)` bulk-children query.
const CHILDREN_BULK_CHUNK_SIZE: usize = 1000;

/// Messages streamed from the desktop background hydration thread (`spawn_background_hydration`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) enum BgHydrateMsg {
    /// Full collection list with exact per-collection item counts hydrated off the UI thread.
    Collections {
        library_id: i64,
        load_gen: u64,
        collections: Vec<Collection>,
    },
    /// Exact group buckets of the view, sent first so group headers show correct counts while
    /// the rows are still arriving.
    Groups {
        library_id: i64,
        load_gen: u64,
        groups: Vec<ItemGroup>,
    },
    /// One page of rows of the view, starting at row `offset`.
    Page {
        library_id: i64,
        load_gen: u64,
        offset: usize,
        items: Vec<ItemSummary>,
        total: i64,
    },
}

/// Whose attachments and notes a list load reads again. The list keeps them for each open item.
pub(super) enum ChildrenToRead {
    /// Nobody's: a search changes none of them.
    None,
    /// For a load on the UI thread: of the selected item, and of each open item in the list that no longer has the
    /// number of attachments and notes given here.
    Changed(HashMap<String, usize>),
    /// Of all these open items. This also finds a new title or file, but looks for every file on the disk.
    All(Vec<String>),
}

/// Coordination state for list queries, sidebar reloads, on-demand tags, and duplicate scans.
#[derive(Default)]
pub(super) struct ListLoadState {
    /// Single monotonic generation counter covering every list load (sync, async, search,
    /// view switch, and page hydration on both desktop and `wasm32`).
    pub(super) generation: u64,
    /// Raised with every list load except a keystroke in the search box, which leaves the rows
    /// alone until its results arrive.
    rows_generation: u64,
    /// Monotonic generation counter for full sidebar snapshots (`reload_all_sync` /
    /// `reload_all_async` / fast first paint) so an older sidebar load never overwrites a newer one.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "async sidebar reloads are native-only")
    )]
    pub(super) sidebar_generation: u64,
    pub(super) shown: Option<ShownList>,
    /// What has changed in the library since the rows in memory were read.
    changed: ChangedItems,
    /// A reload without a `Context` outdated the results of the semantic search: the next poll searches again.
    pub(super) search_semantically_again: bool,
    /// The typed search that is being read now. There is never more than one.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) running_search: Option<RunningSearch>,
    /// The typed search that starts once the running one has ended: always the newest text.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) waiting_search: Option<u64>,
    /// Rows that a search took out of the list, so that they need not be read again without it.
    hidden_rows: Vec<ItemSummary>,
    /// The keys of the items in the list and of `hidden_rows`, and the [`AppState::items_revision`] they belong to.
    /// A search only moves rows between the two, so the next one need not collect the keys again.
    known_keys: std::cell::RefCell<Option<(u64, Arc<HashSet<String>>)>>,
    /// When `true`, the next finished list query selects the first returned row (view/library switch).
    pub(super) select_first_after_query: bool,
    #[cfg(target_arch = "wasm32")]
    pub(super) wasm_hydration_gen: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) bg_hydrate_rx: Option<mpsc::Receiver<BgHydrateMsg>>,
    /// Tells the running background load to stop (set when a newer list load supersedes it).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) bg_hydrate_cancel: Option<Arc<AtomicBool>>,
    /// True while collection counts loaded by fast first paint are still placeholders and have
    /// not yet been hydrated in the background or by a full sidebar reload.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) collections_counts_pending: bool,
    pub(super) tags_library_id: Option<i64>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) bg_tags_rx: Option<mpsc::Receiver<(i64, Vec<TagCount>, HashSet<String>)>>,
    pub(super) duplicates_loaded: bool,
    pub(super) duplicates_library_id: Option<i64>,
    pub(super) duplicates_generation: u64,
    /// Counts the changes that `set_item_children` and `note_children_change` make to `item_children`.
    children_revision: u64,
    /// The count at the last change of each item, so that a load that started earlier does not undo it.
    children_changed_at: HashMap<String, u64>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct RunningSearch {
    pub(super) generation: u64,
    pub(super) stop: Arc<AtomicBool>,
}

impl ListLoadState {
    /// Advance the single list generation counter and cancel any running background hydration.
    pub(super) fn begin_list_load(&mut self) -> u64 {
        self.rows_generation = self.rows_generation.wrapping_add(1);
        self.begin_typed_search()
    }

    /// [`Self::begin_list_load`] for a search that starts when typing pauses: outdates every
    /// running load, but the rows on screen stay as they are for now.
    pub(super) fn begin_typed_search(&mut self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.cancel_hydration();
            if let Some(search) = &self.running_search {
                search.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Advance the sidebar reload generation counter.
    pub(super) fn begin_sidebar_load(&mut self) -> u64 {
        self.sidebar_generation = self.sidebar_generation.wrapping_add(1);
        self.sidebar_generation
    }

    pub(super) fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn cancel_hydration(&mut self) {
        if let Some(flag) = self.bg_hydrate_cancel.take() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.bg_hydrate_rx = None;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn is_hydrating(&self) -> bool {
        self.bg_hydrate_rx.is_some()
    }
}

/// What the rows in memory are.
pub(super) struct ShownList {
    pub(super) library: i64,
    pub(super) view: LibraryView,
    pub(super) search: String,
    /// The fields that were read besides the usual ones.
    fields: Vec<&'static str>,
}

#[derive(Default)]
enum ChangedItems {
    #[default]
    None,
    /// These, or files and notes of theirs.
    These(HashSet<String>),
    Any,
}

/// The rows in memory, for a load that reads only the others.
pub(super) struct KnownRows {
    pub(super) keys: Arc<HashSet<String>>,
    pub(super) changed: Vec<String>,
}

/// Where each item of a view goes. Made on the thread that reads it, so that the UI thread only moves the rows.
pub(super) struct RowOrder {
    pub(super) first: Option<String>,
    places: HashMap<String, usize>,
}

impl RowOrder {
    pub(super) fn new(keys: Vec<String>) -> Self {
        let first = keys.first().cloned();
        Self { first, places: keys.into_iter().enumerate().map(|(at, key)| (key, at)).collect() }
    }
}

/// How group buckets should be computed for a [`filter_query::ItemsQuery::List`] request.
pub(super) enum ListGroupMode {
    /// No buckets: the list groups the items it has.
    None,
    /// Full SQL bucket counts across the whole view.
    Sql(&'static str),
}

/// Self-contained specification for one list load that can run either on the UI thread or
/// on a read-only background SQLite connection.
pub(super) struct ListLoadRequest {
    pub(super) generation: u64,
    pub(super) db_path: String,
    pub(super) library_id: i64,
    pub(super) query: filter_query::ItemsQuery,
    pub(super) select_first: bool,
    pub(super) primary_selected: Option<String>,
    pub(super) children_to_read: ChildrenToRead,
    children_revision: u64,
    pub(super) attachments_base_dir: Option<String>,
    /// Pre-fetch `primary_selected`'s `ItemDetail` on the same DB handle when not selecting row 0.
    pub(super) fetch_selected_detail: bool,
    /// Spawn background hydration when fewer rows than `total_items` were fetched in this request.
    pub(super) hydrate_remaining: bool,
}

/// Completed result of [`execute_list_load`], ready for [`AppState::apply_list_load`].
pub(super) struct ListLoadOutcome {
    pub(super) generation: u64,
    pub(super) db_path: String,
    pub(super) library_id: i64,
    pub(super) result: filter_query::ItemsQueryResult,
    pub(super) select_first: bool,
    pub(super) primary_selected: Option<String>,
    /// The attachments and notes that were read. `None` keeps all of them as they are.
    pub(super) children: Option<HashMap<String, Vec<ChildSummary>>>,
    children_revision: u64,
    pub(super) selected_detail_fetched: bool,
    pub(super) selected_detail: Option<ItemDetail>,
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "native background hydration flag")
    )]
    pub(super) hydrate_remaining: bool,
}

/// Run one [`ListLoadRequest`] against `db`. Pure with respect to `AppState`.
/// The items in `order`: from `read`, or else from `known`. Then the known ones that are not in it.
pub(super) fn in_order(
    order: &RowOrder,
    known: [Vec<ItemSummary>; 2],
    read: Vec<ItemSummary>,
) -> (Vec<ItemSummary>, Vec<ItemSummary>) {
    let count = known.iter().map(Vec::len).sum::<usize>() + read.len();
    // A large library has tens of megabytes of rows here: growing step by step would copy them several times.
    let mut others = Vec::with_capacity(count.saturating_sub(order.places.len()));
    let mut items: Vec<Option<ItemSummary>> = Vec::new();
    items.resize_with(order.places.len(), || None);
    for item in known.into_iter().flatten().chain(read) {
        if let Some(&at) = order.places.get(item.key.as_str()) {
            items[at] = Some(item);
        } else {
            others.push(item);
        }
    }
    (items.into_iter().flatten().collect(), others)
}

pub(super) fn execute_list_load(db: &dyn SqlBackend, request: ListLoadRequest) -> ListLoadOutcome {
    let (db_path, base_dir) = (request.db_path.as_str(), request.attachments_base_dir.as_deref());
    let mut result = filter_query::run_items_query(db, request.query, base_dir);
    if let filter_query::ItemsQueryResult::List { first_detail: Some(detail), .. } = &mut result {
        find_files_to_choose_from(db, db_path, base_dir, &mut detail.children);
    }
    let selected_detail_fetched = request.fetch_selected_detail && !request.select_first;
    let selected_detail = if selected_detail_fetched {
        request
            .primary_selected
            .as_deref()
            .and_then(|key| item_detail_in(db, key, base_dir))
            .map(|mut detail| {
                find_files_to_choose_from(db, db_path, base_dir, &mut detail.children);
                detail
            })
    } else {
        None
    };
    let read_children_of = match request.children_to_read {
        ChildrenToRead::None => None,
        ChildrenToRead::All(keys) => Some(keys),
        ChildrenToRead::Changed(mut known) => {
            let selected = request.primary_selected.as_ref().and_then(|key| known.remove_entry(key));
            let mut keys: Vec<String> = selected.into_iter().map(|(key, _)| key).collect();
            if let filter_query::ItemsQueryResult::List { loaded: Some(loaded), .. } = &result {
                keys.extend(loaded.read().iter().filter_map(|item| {
                    let now = usize::try_from(item.attachment_count + item.note_count).unwrap_or(0);
                    known.get(&item.key).is_some_and(|before| *before != now).then(|| item.key.clone())
                }));
            }
            Some(keys)
        }
    };
    let children = read_children_of
        .map(|keys| load_children_for_parents(db, db_path, &keys, base_dir));
    ListLoadOutcome {
        children,
        children_revision: request.children_revision,
        generation: request.generation,
        db_path: request.db_path,
        library_id: request.library_id,
        result,
        select_first: request.select_first,
        primary_selected: request.primary_selected,
        selected_detail_fetched,
        selected_detail,
        hydrate_remaining: request.hydrate_remaining,
    }
}

/// What [`load_remaining_rows`] hands over.
#[cfg(not(target_arch = "wasm32"))]
enum ListPart {
    Groups(Vec<ItemGroup>),
    /// Rows of the view from row `offset` on; from 0 they replace the rows on screen.
    Rows {
        offset: usize,
        items: Vec<ItemSummary>,
        total: i64,
    },
}

/// Snapshot of the rows already on screen before background continuation.
#[cfg(not(target_arch = "wasm32"))]
struct ShownPrefix {
    rows: usize,
    last_key: String,
    total: i64,
    /// SQLite `PRAGMA data_version` read on the same connection right before loading this prefix
    /// (`None` when the prefix came from a different connection).
    data_version: Option<i64>,
}

#[cfg(not(target_arch = "wasm32"))]
fn db_data_version(db: &dyn SqlBackend) -> Option<i64> {
    db.query_rows("PRAGMA data_version", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_i64("data_version")))
}

/// Load the rows that follow `shown`. Without `shown`, or when the library changed so that the
/// rest no longer follows it (or its total or connection data version shifted), load the groups
/// and all rows. `open` gives more connections to the same library. Stops when `send` returns
/// `false`.
#[cfg(not(target_arch = "wasm32"))]
fn load_remaining_rows(
    db: &dyn SqlBackend,
    mut opts: ListOptions,
    group_by: Option<&str>,
    mut shown: Option<ShownPrefix>,
    open: &(dyn Fn() -> zn_base::error::CoreResult<RusqliteBackend> + Sync),
    mut send: impl FnMut(ListPart) -> bool,
    cancelled: &impl Fn() -> bool,
) {
    const MAX_ATTEMPTS: usize = 3;
    // Once for `shown`, and twice in case the library changes during the load.
    // On the final attempt, load all rows from offset 0 in one consistent query so concurrent
    // writes cannot leave the list stuck at the first page.
    for attempt in 0..MAX_ATTEMPTS {
        if let Some(prefix) = shown.take()
            && (load_rows_after(db, &mut opts, &prefix, open, &mut send, cancelled) || cancelled())
        {
            return;
        }
        let version_before = db_data_version(db);
        if let Some(by) = group_by {
            let groups = list_item_groups(db, by, opts.dir.as_deref(), &opts)
                .map(|g| g.groups)
                .unwrap_or_default();
            if !send(ListPart::Groups(groups)) {
                return;
            }
        }
        if attempt + 1 == MAX_ATTEMPTS {
            load_all_rows_from_start(db, &mut opts, &mut send, cancelled);
            return;
        }
        opts.limit = Some(BG_HYDRATE_FIRST_BATCH_ITEMS);
        opts.offset = Some(0);
        let Ok(page) = list_items(db, &opts) else {
            return;
        };
        let (items, total) = (page.items, page.total);
        let rows = items.len();
        shown = items.last().map(|last| ShownPrefix {
            rows,
            last_key: last.key.clone(),
            total,
            data_version: version_before,
        });
        let done = rows as i64 >= total;
        if !send(ListPart::Rows {
            offset: 0,
            items,
            total,
        }) || done
        {
            return;
        }
    }
}

/// Load the rows after the first `shown.rows`, the last of which is `shown.last_key`. Returns
/// `false`, without flushing a trailing batch, when that item is no longer in this place, the
/// total or connection data version changed, or the query failed.
#[cfg(not(target_arch = "wasm32"))]
fn load_rows_after(
    db: &dyn SqlBackend,
    opts: &mut ListOptions,
    shown: &ShownPrefix,
    open: &(dyn Fn() -> zn_base::error::CoreResult<RusqliteBackend> + Sync),
    send: &mut impl FnMut(ListPart) -> bool,
    cancelled: &impl Fn() -> bool,
) -> bool {
    debug_assert!(shown.rows > 0);
    if let Some(expected_ver) = shown.data_version
        && db_data_version(db) != Some(expected_ver)
    {
        return false;
    }
    opts.offset = Some(shown.rows as i64 - 1);
    let mut follows = false;
    let mut offset = shown.rows;
    let mut batch: Vec<ItemSummary> = Vec::new();
    let mut total = 0;
    let res = list_items_to_end_together(db, opts, open, |page| {
        let mut items = page.items.into_iter();
        if !follows {
            if let Some(expected_ver) = shown.data_version
                && db_data_version(db) != Some(expected_ver)
            {
                return false;
            }
            follows = items.next().is_some_and(|item| item.key == shown.last_key)
                && page.total == shown.total;
            if !follows {
                return false;
            }
        }
        total = page.total;
        batch.extend(items);
        if batch.len() < BG_HYDRATE_BATCH_ITEMS {
            return !cancelled();
        }
        let start = offset;
        offset += batch.len();
        let items = std::mem::take(&mut batch);
        send(ListPart::Rows {
            offset: start,
            items,
            total,
        })
    });
    if res.is_err() {
        return false;
    }
    // An empty batch right after `shown.rows` says that nothing is left.
    if follows && !cancelled() && (!batch.is_empty() || offset == shown.rows) {
        send(ListPart::Rows {
            offset,
            items: batch,
            total,
        });
    }
    follows
}

/// Load every row from offset 0 in one `list_items_to_end` pass, sending the first page size
/// first so the list updates promptly.
#[cfg(not(target_arch = "wasm32"))]
fn load_all_rows_from_start(
    db: &dyn SqlBackend,
    opts: &mut ListOptions,
    send: &mut impl FnMut(ListPart) -> bool,
    cancelled: &impl Fn() -> bool,
) {
    opts.offset = Some(0);
    let mut offset = 0usize;
    let mut batch: Vec<ItemSummary> = Vec::new();
    let mut total = 0;
    let res = list_items_to_end(db, opts, |page| {
        total = page.total;
        batch.extend(page.items);
        let want = if offset == 0 {
            BG_HYDRATE_FIRST_BATCH_ITEMS as usize
        } else {
            BG_HYDRATE_BATCH_ITEMS
        };
        if batch.len() < want {
            return !cancelled();
        }
        let start = offset;
        offset += batch.len();
        let items = std::mem::take(&mut batch);
        send(ListPart::Rows {
            offset: start,
            items,
            total,
        })
    });
    if res.is_ok() && !cancelled() && (!batch.is_empty() || offset == 0) {
        send(ListPart::Rows {
            offset,
            items: batch,
            total,
        });
    }
}

struct SidebarLoadOptions {
    library_id: i64,
    with_collection_counts: bool,
    want_tags: bool,
    want_duplicates: bool,
}

struct SidebarLoadResult {
    library_id: i64,
    #[cfg(not(target_arch = "wasm32"))]
    with_collection_counts: bool,
    libraries: Vec<Library>,
    collections: Vec<Collection>,
    saved_searches: Vec<SavedSearchDef>,
    tags: Option<(Vec<TagCount>, HashSet<String>)>,
    tag_colors: HashMap<String, TagColor>,
    duplicate_groups: Option<Vec<DuplicateGroupUi>>,
}

/// Load sidebar metadata (libraries, collections, saved searches, tag colors, and optionally
/// full tags and duplicate groups) using a single shared implementation for fast first paint,
/// synchronous reload, and asynchronous reload.
fn load_sidebar_snapshot(db: &dyn SqlBackend, opts: &SidebarLoadOptions) -> SidebarLoadResult {
    let libraries = list_libraries(db, false).unwrap_or_default();
    let collections = if opts.with_collection_counts {
        list_collections(db, opts.library_id).unwrap_or_default()
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        {
            list_collections_without_counts(db, opts.library_id).unwrap_or_default()
        }
        #[cfg(target_arch = "wasm32")]
        {
            list_collections(db, opts.library_id).unwrap_or_default()
        }
    };
    let saved_searches: Vec<SavedSearchDef> = list_saved_searches(db)
        .unwrap_or_default()
        .into_iter()
        .map(saved_search_from_db)
        .collect();
    let tags = opts
        .want_tags
        .then(|| tag_visibility::list_tags_with_automatic(db, opts.library_id));
    let tag_colors: HashMap<String, TagColor> = get_tag_colors(db)
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.name.clone(), c))
        .collect();
    let duplicate_groups = opts.want_duplicates.then(|| {
        zn_services::detect_duplicate_sets(db, Some(opts.library_id))
            .unwrap_or_default()
            .into_iter()
            .map(|d| DuplicateGroupUi {
                id: d.id,
                keys: d.keys,
                title: d.title,
                reason: d.reason,
            })
            .collect::<Vec<_>>()
    });
    SidebarLoadResult {
        library_id: opts.library_id,
        #[cfg(not(target_arch = "wasm32"))]
        with_collection_counts: opts.with_collection_counts,
        libraries,
        collections,
        saved_searches,
        tags,
        tag_colors,
        duplicate_groups,
    }
}

/// Bulk-load non-deleted attachments and child notes for every key in `parent_keys` using
/// chunked `json_each(?)` SQL queries instead of one `get_item_detail` call per parent.
///
/// Every distinct key present in `parent_keys` is guaranteed an entry in the returned map
/// (empty `Vec` when a parent has no non-deleted children) so callers can cache misses cleanly.
pub fn load_children_for_parents(
    db: &dyn SqlBackend,
    db_path: &str,
    parent_keys: &[String],
    base_dir: Option<&str>,
) -> HashMap<String, Vec<ChildSummary>> {
    if parent_keys.is_empty() {
        return HashMap::new();
    }
    let mut unique: Vec<&str> = Vec::with_capacity(parent_keys.len());
    let mut out: HashMap<String, Vec<ChildSummary>> = HashMap::with_capacity(parent_keys.len());
    for key in parent_keys {
        if !out.contains_key(key.as_str()) {
            out.insert(key.clone(), Vec::new());
            unique.push(key.as_str());
        }
    }

    let sql = format!("SELECT i.parent_key, i.key, i.item_type, i.title, a.content_type, a.link_mode, a.path, {FILE_NAME_COLUMN},
            (SELECT count(*) FROM annotations an WHERE an.attachment_key = i.key) AS ann_count
         FROM json_each(?) j
         CROSS JOIN items i ON i.parent_key = j.value
         LEFT JOIN attachments a ON a.item_key = i.key
         WHERE i.item_type IN ('attachment', 'note') AND i.deleted = 0
         ORDER BY i.parent_key, i.date_added, i.key");

    for chunk in unique.chunks(CHILDREN_BULK_CHUNK_SIZE) {
        let Ok(keys_json) = serde_json::to_string(chunk) else {
            continue;
        };
        let Ok(rows) = db.query_rows(&sql, &[SqlValue::Text(keys_json)]) else {
            continue;
        };
        for row in rows {
            let Some(parent_key) = row.get_str("parent_key") else {
                continue;
            };
            let item_type = row.get_str("item_type").unwrap_or("").to_owned();
            #[cfg(not(target_arch = "wasm32"))]
            let has_file = {
                let resolved = resolve_stored_path_with_base(row.get_str("path"), base_dir);
                item_type == "attachment"
                    && resolved
                        .as_deref()
                        .is_some_and(|p| zn_db::db::attachments::file_exists(Some(p)))
            };
            #[cfg(target_arch = "wasm32")]
            let has_file = {
                let _ = base_dir;
                false
            };
            let child = ChildSummary {
                key: row.get_str("key").unwrap_or("").to_owned(),
                item_type,
                title: row.get_str("title").unwrap_or("").to_owned(),
                content_type: row.get_str("content_type").map(str::to_owned),
                link_mode: row.get_str("link_mode").map(str::to_owned),
                has_file,
                annotation_count: row.get_i64("ann_count").unwrap_or(0),
                agent_file: is_agent_file(row_file_name(&row)),
            };
            out.entry(parent_key.to_owned()).or_default().push(child);
        }
    }
    for children in out.values_mut() {
        find_files_to_choose_from(db, db_path, base_dir, children);
    }
    out
}

impl AppState {
    /// The attachments and notes of an item, oldest first, whether or not the list shows them.
    pub fn children_of(&self, key: &str) -> Vec<ChildSummary> {
        self.item_children.get(key).cloned().unwrap_or_else(|| {
            let base_dir = self.attachments_base_dir.as_deref();
            load_children_for_parents(&*self.db, &self.db_path, &[key.to_owned()], base_dir).remove(key).unwrap_or_default()
        })
    }

    /// Replace the attachments and notes that the list shows below an item.
    pub(super) fn set_item_children(&mut self, key: &str, mut children: Vec<ChildSummary>) {
        self.find_files(&mut children);
        self.item_children.insert(key.to_owned(), children);
        self.note_children_change(key);
    }

    /// Call this after each other change to `item_children`. A list load that started before it then keeps it.
    pub(super) fn note_children_change(&mut self, key: &str) {
        self.list_load.children_revision += 1;
        self.list_load.children_changed_at.insert(key.to_owned(), self.list_load.children_revision);
    }

    /// For a load on the UI thread, see [`ChildrenToRead::Changed`].
    fn changed_children(&self) -> ChildrenToRead {
        ChildrenToRead::Changed(
            self.expanded_items
                .iter()
                .map(|key| (key.clone(), self.item_children.get(key).map_or(usize::MAX, Vec::len)))
                .collect(),
        )
    }

    /// Construct a [`ListLoadRequest`] tagged with `generation` from current state.
    pub(super) fn build_list_load_request(
        &self,
        generation: u64,
        mut query: filter_query::ItemsQuery,
        fetch_selected_detail: bool,
        hydrate_remaining: bool,
    ) -> ListLoadRequest {
        if let filter_query::ItemsQuery::List { known, .. } = &mut query {
            *known = self.known_rows();
        }
        ListLoadRequest {
            generation,
            db_path: self.db_path.clone(),
            library_id: self.library_id,
            query,
            select_first: self.list_load.select_first_after_query,
            primary_selected: self.primary_selected.clone(),
            children_to_read: ChildrenToRead::None,
            children_revision: self.list_load.children_revision,
            attachments_base_dir: self.attachments_base_dir.clone(),
            fetch_selected_detail,
            hydrate_remaining,
        }
    }

    fn select_first_row(&mut self, detail: Option<ItemDetail>) {
        self.primary_selected = self.items.first().map(|item| item.key.clone());
        self.selected_keys = self.primary_selected.iter().cloned().collect();
        self.focus_index = 0;
        self.invalidate_selection_cache();
        match detail {
            Some(detail) => self.selected_detail = Some(detail),
            None => self.load_selected_detail_sync(),
        }
        self.sync_services_selection();
    }

    fn rows_were_read(&mut self) {
        // The hidden rows may still be as they were before.
        if self.list_load.hidden_rows.is_empty() {
            self.list_load.changed = ChangedItems::None;
        }
        self.list_load.shown = Some(ShownList {
            library: self.library_id,
            view: self.view.clone(),
            search: self.filter_query.trim().to_owned(),
            fields: self.chosen_fields().collect(),
        });
    }

    fn show_ranked_rows(&mut self, rows: Vec<ItemSummary>) {
        self.total_items = rows.len() as i64;
        let before = std::mem::replace(&mut self.items, rows);
        if !self.known_rows_are_of_use() {
            self.list_load.hidden_rows = Vec::new();
        } else if self.list_load.hidden_rows.is_empty() {
            self.list_load.hidden_rows = before;
        }
        self.groups.clear();
        self.rows_were_read();
    }

    pub(super) fn show_semantic_results(&mut self, found: semantic_search::SemanticResults) {
        self.hybrid_search_hits = found.hits;
        self.show_ranked_rows(found.rows);
        self.search_pending = false;
        if std::mem::take(&mut self.list_load.select_first_after_query) {
            self.select_first_row(None);
        } else {
            self.reconcile_selection();
        }
        self.bump_items_revision();
    }

    /// Are the rows in memory from this library, with the fields that the list shows, and is it known what changed?
    fn known_rows_are_of_use(&self) -> bool {
        !matches!(self.list_load.changed, ChangedItems::Any)
            && self.list_load.shown.as_ref().is_some_and(|shown| {
                shown.library == self.library_id && shown.fields.iter().copied().eq(self.chosen_fields())
            })
    }

    /// The rows in memory, unless some are still missing or any of them may have changed.
    fn known_rows(&self) -> Option<KnownRows> {
        let changed = match &self.list_load.changed {
            ChangedItems::None => Vec::new(),
            ChangedItems::These(keys) => keys.iter().cloned().collect(),
            ChangedItems::Any => return None,
        };
        let complete = !self.library_still_loading() && self.items.len() as i64 == self.total_items;
        if !complete || !self.known_rows_are_of_use() {
            return None;
        }
        let mut known = self.list_load.known_keys.borrow_mut();
        let keys = match &*known {
            Some((revision, keys)) if *revision == self.items_revision => Arc::clone(keys),
            _ => {
                let rows = self.items.iter().chain(&self.list_load.hidden_rows);
                let keys = Arc::new(rows.map(|item| item.key.clone()).collect());
                *known = Some((self.items_revision, Arc::clone(&keys)));
                keys
            }
        };
        Some(KnownRows { keys, changed })
    }

    /// Call this after a change to these items, or to files and notes with these keys, and then
    /// [`Self::reload_changed`] or another function that reloads: it reads only what changed.
    pub(super) fn items_changed<K: AsRef<str>>(&mut self, keys: impl IntoIterator<Item = K>) {
        let keys = keys.into_iter().map(|key| key.as_ref().to_owned());
        match &mut self.list_load.changed {
            ChangedItems::None => self.list_load.changed = ChangedItems::These(keys.collect()),
            ChangedItems::These(known) => known.extend(keys),
            ChangedItems::Any => {}
        }
    }

    /// New citation keys were made. They are in the rows only if the list shows them; else the rows are read again
    /// when it does.
    pub(super) fn citation_keys_changed(&mut self) -> bool {
        let shows_them = self.chosen_fields().any(|field| field == "citationKey");
        if !shows_them && let Some(shown) = &mut self.list_load.shown {
            shown.fields.retain(|field| *field != "citationKey");
        }
        shows_them
    }

    /// Single apply point for every list load (sync, async, search, view switch, and fast boot).
    ///
    /// Returns `false` without mutating state when `outcome` belongs to a superseded generation,
    /// or to a different database/library.
    pub(super) fn apply_list_load(&mut self, outcome: ListLoadOutcome) -> bool {
        if !self.list_load.is_current(outcome.generation)
            || outcome.db_path != self.db_path
            || outcome.library_id != self.library_id
        {
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.list_load.cancel_hydration();
        // The results of a semantic search come on their own, and it is not over before that.
        let semantic = matches!(outcome.result, filter_query::ItemsQueryResult::Semantic);
        if !semantic {
            self.search_pending = false;
            self.list_load.select_first_after_query = false;
        }

        if let Some(children) = outcome.children {
            // Closed items read their attachments and notes again when they are opened.
            self.item_children.retain(|key, _| self.expanded_items.contains(key));
            let changed_at = &mut self.list_load.children_changed_at;
            changed_at.retain(|_, at| *at > outcome.children_revision);
            self.item_children.extend(
                children
                    .into_iter()
                    .filter(|(key, _)| self.expanded_items.contains(key) && !changed_at.contains_key(key)),
            );
        }

        let mut first_detail_loaded: Option<ItemDetail> = None;
        let mut same_rows = false;
        match outcome.result {
            filter_query::ItemsQueryResult::Fulltext(found) => {
                if let Some((total, hits, rows)) = found {
                    self.fulltext_total = total;
                    self.fulltext_hits = hits;
                    self.show_ranked_rows(rows);
                }
            }
            filter_query::ItemsQueryResult::Semantic => {}
            filter_query::ItemsQueryResult::List {
                loaded,
                groups,
                first_detail,
            } => {
                self.fulltext_hits.clear();
                self.fulltext_total = 0;
                first_detail_loaded = first_detail;
                let rows_are_new = loaded.is_some();
                match loaded {
                    Some(filter_query::LoadedRows::First(items, total)) => {
                        self.total_items = total;
                        self.items = items;
                        self.list_load.hidden_rows = Vec::new();
                    }
                    Some(filter_query::LoadedRows::Order { order, read }) => {
                        same_rows = read.is_empty();
                        let hidden = std::mem::take(&mut self.list_load.hidden_rows);
                        let known = [hidden, std::mem::take(&mut self.items)];
                        let (items, others) = in_order(&order, known, read);
                        if !self.filter_query.trim().is_empty() {
                            self.list_load.hidden_rows = others;
                        } else {
                            same_rows &= others.is_empty();
                        }
                        self.items = items;
                        self.total_items = self.items.len() as i64;
                    }
                    None => {}
                }
                if rows_are_new {
                    // Without files and notes there is nothing to open, unless they came after this was read.
                    if !self.expanded_items.is_empty() {
                        for item in self.items.iter().filter(|item| item.attachment_count + item.note_count == 0) {
                            if !self.list_load.children_changed_at.contains_key(&item.key) {
                                self.expanded_items.remove(&item.key);
                            }
                        }
                    }
                    self.rows_were_read();
                }
                self.groups = groups;
                let first_before = self.items.first().map(|i| i.key.clone());
                self.sort_loaded_items_by_plugin_columns();
                if self.items.first().map(|i| &i.key) != first_before.as_ref() {
                    first_detail_loaded = None;
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if outcome.hydrate_remaining
                        && self.background_reads_ok()
                        && (self.items.len() as i64) < self.total_items
                    {
                        self.spawn_background_hydration(rows_are_new);
                    }
                }
            }
        }

        if outcome.select_first && !semantic {
            self.select_first_row(first_detail_loaded);
        } else {
            if !semantic {
                self.reconcile_selection();
                if let Some(primary) = self.primary_selected.as_deref()
                    && let Some(idx) = self.items.iter().position(|item| item.key == primary)
                {
                    self.focus_index = idx;
                }
            }
            if outcome.selected_detail_fetched {
                if self.primary_selected == outcome.primary_selected {
                    self.selected_detail = outcome.selected_detail;
                } else {
                    self.load_selected_detail_sync();
                }
            }
        }

        let before = self.items_revision;
        self.bump_items_revision();
        if same_rows
            && let Some((revision, _)) = self.list_load.known_keys.get_mut()
            && *revision == before
        {
            *revision = self.items_revision;
        }
        true
    }

    fn apply_sidebar_snapshot(&mut self, snap: SidebarLoadResult) {
        self.libraries = snap.libraries;
        if self.library_id == snap.library_id {
            self.collections = snap.collections;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.list_load.collections_counts_pending = !snap.with_collection_counts;
            }
            if self
                .collection_styles
                .sync_stamps(&self.collections, zn_ops::maintenance::now_ms())
            {
                let _ = self.collection_styles.save_atomic();
            }
        }
        // Preserve any in-memory-only fallback defs whose keys aren't in SQLite yet.
        let db_keys: HashSet<String> = snap.saved_searches.iter().map(|s| s.key.clone()).collect();
        let mut merged = snap.saved_searches;
        for existing in &self.saved_search_defs {
            if !db_keys.contains(&existing.key) && existing.key.starts_with("MEM") {
                merged.push(existing.clone());
            }
        }
        self.saved_search_defs = merged;
        self.saved_searches = self
            .saved_search_defs
            .iter()
            .map(|s| SavedSearchInfo {
                key: s.key.clone(),
                name: s.name.clone(),
            })
            .collect();
        self.tag_colors = snap.tag_colors;

        if self.library_id == snap.library_id {
            if let Some((tags, auto_only)) = snap.tags {
                self.tags = tags;
                self.auto_only_tags = auto_only;
                self.tags_loaded = true;
                self.tags_loading = false;
                self.list_load.tags_library_id = Some(snap.library_id);
            } else if !(self.tags_section_open || self.tags_loaded) {
                self.tags.clear();
                self.auto_only_tags.clear();
                self.tags_loaded = false;
                self.tags_loading = false;
                self.list_load.tags_library_id = None;
            }
            if let Some(groups) = snap.duplicate_groups {
                self.list_load.duplicates_generation =
                    self.list_load.duplicates_generation.wrapping_add(1);
                self.duplicates_loading = false;
                self.duplicate_count = groups.len() as i64;
                self.duplicate_groups = groups;
                self.list_load.duplicates_loaded = true;
                self.list_load.duplicates_library_id = Some(snap.library_id);
                trace_mark(
                    "on_demand_duplicates_ready",
                    &format!("count={}", self.duplicate_count),
                );
            } else {
                self.duplicates_loading = false;
                self.list_load.duplicates_loaded = false;
            }
        }
    }

    /// Minimal first-paint load: fetches libraries, collections without counts, saved searches,
    /// tag colors, and the first 60 visible items through the unified list pipeline without
    /// blocking on full tag enumeration (36k+ tags) or SQL group-bucket aggregation.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn reload_fast_first_paint_sync(&mut self) {
        let _span = TraceSpan::start("first_paint_query", "")
            .with_slow_warn(Duration::from_millis(50));
        self.list_load.begin_sidebar_load();
        let snap = {
            let _sidebar_span = TraceSpan::start("initial_sidebar_counts", "")
                .with_slow_warn(Duration::from_millis(50));
            load_sidebar_snapshot(
                &*self.db,
                &SidebarLoadOptions {
                    library_id: self.library_id,
                    with_collection_counts: false,
                    want_tags: false,
                    want_duplicates: false,
                },
            )
        };
        self.apply_sidebar_snapshot(snap);

        let _items_span = TraceSpan::start("initial_items_fast", "")
            .with_slow_warn(Duration::from_millis(50));
        let generation = self.list_load.begin_list_load();
        let opts = self.build_list_options(60, 0);
        let query = filter_query::ItemsQuery::List {
            opts,
            group_mode: ListGroupMode::None,
            load_everything: false,
            known: None,
            fetch_first_detail: false,
        };
        // `build_from_backend` explicitly spawns `spawn_background_hydration` right after this
        // so collection counts and exact group buckets always hydrate even on small libraries.
        let req = self.build_list_load_request(generation, query, false, false);
        let outcome = execute_list_load(&*self.db, req);
        self.apply_list_load(outcome);
    }

    pub fn reload_all_sync(&mut self) {
        self.clear_pending_library_reload();
        self.list_load.changed = ChangedItems::Any;
        self.reload_all_changed_sync();
    }

    /// [`Self::reload_all_sync`] after [`Self::items_changed`].
    pub(super) fn reload_all_changed_sync(&mut self) {
        self.list_load.begin_sidebar_load();
        let duplicates_active = matches!(self.view, LibraryView::Duplicates)
            || matches!(self.open_dialog, Some(ActiveDialog::DuplicateMerge));
        let snap = load_sidebar_snapshot(
            &*self.db,
            &SidebarLoadOptions {
                library_id: self.library_id,
                with_collection_counts: true,
                want_tags: self.tags_section_open || self.tags_loaded,
                want_duplicates: duplicates_active,
            },
        );
        self.apply_sidebar_snapshot(snap);
        self.reload_changed_items_sync();
    }

    /// Reload libraries, collections, saved searches, tags (if open), duplicates (if active),
    /// items, and selected item detail off the UI thread for file-backed libraries so background
    /// sync completion never stalls painting. Falls back to synchronous reload for in-memory,
    /// demo, and browser libraries.
    pub fn reload_all_async(&mut self, cx: &mut Context<Self>) {
        self.list_load.changed = ChangedItems::Any;
        self.reload_all_changed_async(cx);
    }

    /// [`Self::reload_all_async`] after [`Self::items_changed`].
    pub(super) fn reload_all_changed_async(&mut self, cx: &mut Context<Self>) {
        self.clear_pending_library_reload();
        #[cfg(target_arch = "wasm32")]
        {
            self.reload_all_changed_sync();
            self.load_selected_detail_sync();
            self.search_semantically_again(cx);
            self.spawn_wasm_hydration_if_needed(cx);
            cx.notify();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.background_reads_ok() {
                self.reload_all_changed_sync();
                self.load_selected_detail_sync();
                self.search_semantically_again(cx);
                cx.notify();
                return;
            }
            let sidebar_gen = self.list_load.begin_sidebar_load();
            let list_gen = self.list_load.begin_list_load();
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            let want_tags = self.tags_section_open || self.tags_loaded;
            let want_duplicates = matches!(self.view, LibraryView::Duplicates)
                || matches!(self.open_dialog, Some(ActiveDialog::DuplicateMerge));
            if want_duplicates {
                self.duplicates_loading = true;
            }
            let sidebar_opts = SidebarLoadOptions {
                library_id,
                with_collection_counts: true,
                want_tags,
                want_duplicates,
            };
            let mut list_req = self.build_list_load_request(list_gen, self.items_query(), true, true);
            list_req.children_to_read = ChildrenToRead::All(self.expanded_items.iter().cloned().collect());
            self.search_semantically_again(cx);

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                // The list first: that is where one looks.
                let path = db_path.clone();
                let read = cx.background_executor().spawn(async move {
                    let db = RusqliteBackend::open_readonly(&path).ok()?;
                    let list = execute_list_load(&db, list_req);
                    Some((db, list))
                });
                let Some((db, list)) = read.await else {
                    let _ = this.update(cx, |st, cx| {
                        if st.list_load.sidebar_generation != sidebar_gen {
                            return;
                        }
                        if st.list_load.is_current(list_gen) {
                            st.search_pending = false;
                            st.list_load.select_first_after_query = false;
                        }
                        st.duplicates_loading = false;
                        st.reload_all_sync();
                        st.load_selected_detail_sync();
                        cx.notify();
                    });
                    return;
                };
                let _ = this.update(cx, |st, cx| {
                    // Otherwise a newer load is on its way, and it knows about this change too.
                    if st.apply_list_load(list) {
                        cx.notify();
                    }
                });
                let sidebar = cx.background_executor().spawn(async move { load_sidebar_snapshot(&db, &sidebar_opts) }).await;
                let _ = this.update(cx, |st, cx| {
                    if st.list_load.sidebar_generation != sidebar_gen || st.db_path != db_path {
                        return;
                    }
                    let shown = st.shown_saved_search().cloned();
                    st.apply_sidebar_snapshot(sidebar);
                    if st.shown_saved_search() != shown.as_ref() {
                        st.reload_items_async_or_sync(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shown_saved_search(&self) -> Option<&SavedSearchDef> {
        let LibraryView::SavedSearch(key) = &self.view else { return None };
        self.saved_search_defs.iter().find(|search| search.key == *key)
    }

    /// The results of a semantic search are not read with the list.
    pub(super) fn search_semantically_again(&mut self, cx: &mut Context<Self>) {
        if self.is_semantic_results_mode() {
            let query = self.filter_query.clone();
            self.run_hybrid_semantic_search(&query, cx);
        }
    }

    /// Refresh the sidebar, the list and the open item after a write the user made. In the app
    /// the open item is read at once and the rest off the UI thread; headless states reload in
    /// place.
    pub(super) fn reload_after_write(&mut self, cx: &mut Context<Self>) {
        self.list_load.changed = ChangedItems::Any;
        self.reload_changed(cx);
    }

    /// [`Self::reload_after_write`] after [`Self::items_changed`].
    pub(super) fn reload_changed(&mut self, cx: &mut Context<Self>) {
        // Bump immediately so the item pane refreshes even before an async disk reload lands.
        self.item_pane_changed();
        if cfg!(target_arch = "wasm32") || self.async_ui_ops_ok() {
            self.load_selected_detail_sync();
            self.reload_all_changed_async(cx);
        } else {
            self.reload_all_changed_sync();
            self.load_selected_detail_sync();
            self.search_semantically_again(cx);
        }
        cx.notify();
    }

    /// Collapse or open a section of the item pane, and keep that for the next start.
    pub fn set_itempane_section_collapsed(&mut self, id: &str, collapsed: bool) {
        let changed = if collapsed {
            self.collapsed_itempane_sections.insert(id.to_owned())
        } else {
            self.collapsed_itempane_sections.remove(id)
        };
        if changed {
            self.save_prefs_now();
        }
    }

    /// Opens or closes the sidebar Tags section, triggering a lazy on-demand tag load
    /// only when the user opens it (never at startup).
    pub fn set_tags_section_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.tags_section_open = open;
        self.save_prefs_now();
        if open {
            self.ensure_tags_loaded_async();
        }
        cx.notify();
    }

    /// Loads tags strictly on demand when the Tags section is opened.
    /// Uses a 1-shot background read-only SQLite thread for disk libraries so expanding
    /// Tags never freezes the UI thread even on 36k+ tag libraries.
    pub fn ensure_tags_loaded_async(&mut self) {
        if self.tags_loaded && self.list_load.tags_library_id == Some(self.library_id) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            (self.tags, self.auto_only_tags) =
                tag_visibility::list_tags_with_automatic(&*self.db, self.library_id);
            self.tags_loaded = true;
            self.tags_loading = false;
            self.list_load.tags_library_id = Some(self.library_id);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.tags_loading && self.list_load.bg_tags_rx.is_some() {
                return;
            }
            if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
                (self.tags, self.auto_only_tags) =
                    tag_visibility::list_tags_with_automatic(&*self.db, self.library_id);
                self.tags_loaded = true;
                self.tags_loading = false;
                self.list_load.tags_library_id = Some(self.library_id);
                return;
            }
            let db_path = self.db_path.clone();
            let lib_id = self.library_id;
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("zn-bg-tags".into())
                .spawn(move || {
                    let _span = TraceSpan::start("on_demand_tags", "");
                    let Ok(ro_db) = RusqliteBackend::open_readonly(&db_path) else {
                        return;
                    };
                    if let Ok(tags) = list_tags(&ro_db, lib_id) {
                        let auto_only = tag_visibility::automatic_only_tags(&ro_db, lib_id, &tags);
                        let _ = tx.send((lib_id, tags, auto_only));
                    }
                });
            if spawned.is_ok() {
                self.tags_loading = true;
                self.list_load.bg_tags_rx = Some(rx);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn drain_bg_tags(&mut self) -> bool {
        let Some(rx) = self.list_load.bg_tags_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok((lib_id, tags, auto_only)) => {
                self.list_load.bg_tags_rx = None;
                self.tags_loading = false;
                if lib_id == self.library_id {
                    let count = tags.len();
                    self.tags = tags;
                    self.auto_only_tags = auto_only;
                    self.tags_loaded = true;
                    self.list_load.tags_library_id = Some(lib_id);
                    trace_mark("on_demand_tags_ready", &format!("count={count}"));
                    return true;
                }
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.list_load.bg_tags_rx = None;
                self.tags_loading = false;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    /// Synchronously recomputes duplicate groups and updates `duplicate_count` / `duplicate_groups`.
    pub fn refresh_duplicates(&mut self) {
        let _span = TraceSpan::start("on_demand_duplicates", "");
        self.list_load.duplicates_generation =
            self.list_load.duplicates_generation.wrapping_add(1);
        self.duplicates_loading = false;
        let dup_sets = zn_services::detect_duplicate_sets(&*self.db, Some(self.library_id))
            .unwrap_or_default();
        self.duplicate_count = dup_sets.len() as i64;
        self.duplicate_groups = dup_sets
            .into_iter()
            .map(|d| DuplicateGroupUi {
                id: d.id,
                keys: d.keys,
                title: d.title,
                reason: d.reason,
            })
            .collect();
        self.list_load.duplicates_loaded = true;
        self.list_load.duplicates_library_id = Some(self.library_id);
        trace_mark(
            "on_demand_duplicates_ready",
            &format!("count={}", self.duplicate_count),
        );
    }

    /// Recomputes duplicate groups off the UI thread on file-backed desktop libraries,
    /// falling back to synchronous [`Self::refresh_duplicates`] on `:memory:`, demo, and browser
    /// libraries.
    pub fn refresh_duplicates_async(&mut self, cx: &mut Context<Self>) {
        if !self.async_ui_ops_ok() {
            self.refresh_duplicates();
            cx.notify();
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.list_load.duplicates_generation =
                self.list_load.duplicates_generation.wrapping_add(1);
            let generation = self.list_load.duplicates_generation;
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            self.duplicates_loading = true;
            self.list_load.duplicates_library_id = Some(library_id);
            cx.notify();

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let _span = TraceSpan::start("on_demand_duplicates_async", "");
                        let ro_db = RusqliteBackend::open_readonly(&db_path).ok()?;
                        let dup_sets =
                            zn_services::detect_duplicate_sets(&ro_db, Some(library_id))
                                .unwrap_or_default();
                        let groups: Vec<DuplicateGroupUi> = dup_sets
                            .into_iter()
                            .map(|d| DuplicateGroupUi {
                                id: d.id,
                                keys: d.keys,
                                title: d.title,
                                reason: d.reason,
                            })
                            .collect();
                        Some((db_path, library_id, groups))
                    })
                    .await;

                let _ = this.update(cx, |st, cx| {
                    if st.list_load.duplicates_generation != generation {
                        return;
                    }
                    st.duplicates_loading = false;
                    if let Some((db_path, library_id, groups)) = loaded
                        && st.db_path == db_path
                        && st.library_id == library_id
                    {
                        st.duplicate_count = groups.len() as i64;
                        st.duplicate_groups = groups;
                        st.list_load.duplicates_loaded = true;
                        st.list_load.duplicates_library_id = Some(library_id);
                        trace_mark(
                            "on_demand_duplicates_ready",
                            &format!("count={}", st.duplicate_count),
                        );
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Ensures duplicate groups are populated for the current library strictly on demand
    /// (called only when the user opens Duplicates or Duplicate Merge).
    pub fn ensure_duplicates_loaded(&mut self) {
        if !self.list_load.duplicates_loaded
            || self.list_load.duplicates_library_id != Some(self.library_id)
        {
            self.refresh_duplicates();
        }
    }

    /// Non-blocking variant of [`Self::ensure_duplicates_loaded`] for interactive UI entry points.
    pub fn ensure_duplicates_loaded_async(&mut self, cx: &mut Context<Self>) {
        if self.list_load.duplicates_loaded
            && self.list_load.duplicates_library_id == Some(self.library_id)
        {
            return;
        }
        if self.duplicates_loading && self.list_load.duplicates_library_id == Some(self.library_id)
        {
            return;
        }
        self.refresh_duplicates_async(cx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn cancel_background_hydration(&mut self) {
        self.list_load.cancel_hydration();
    }

    /// Whether the rest of the list is still being read in the background.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn is_loading_list(&self) -> bool {
        self.list_load.is_hydrating()
    }

    /// Load the rest of the view on another thread. With `keep_shown` the rows and groups on
    /// screen are results of the current query and are not loaded again, and collection counts
    /// are skipped unless fast first paint left them pending.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn spawn_background_hydration(&mut self, keep_shown: bool) {
        use std::sync::atomic::Ordering;
        if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
            return;
        }
        // A newer load supersedes any load still running.
        self.list_load.cancel_hydration();
        self.bg_hydrate_batches = 0;
        let db_path = self.db_path.clone();
        let lib_id = self.library_id;
        let load_gen = self.list_load.generation;
        let need_collections = !keep_shown || self.list_load.collections_counts_pending;
        let shown = self
            .items
            .last()
            .filter(|_| keep_shown)
            .map(|last| ShownPrefix {
                rows: self.items.len(),
                last_key: last.key.clone(),
                total: self.total_items,
                data_version: None,
            });
        let list_opts = self.build_list_options(BG_HYDRATE_FIRST_BATCH_ITEMS, 0);
        let group_by_key = self.group_by.api_key();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_for_thread = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("zn-bg-hydrate".into())
            .spawn(move || {
                crate::first_picture::wait();
                let cancelled = || cancel_for_thread.load(Ordering::Relaxed);
                if cancelled() {
                    return;
                }
                let Ok(ro_db) = RusqliteBackend::open_readonly(&db_path) else {
                    return;
                };

                if need_collections {
                    let _span = TraceSpan::start("bg_collections_counts", "");
                    if let Ok(collections) = list_collections(&ro_db, lib_id) {
                        if cancelled()
                            || tx
                                .send(BgHydrateMsg::Collections {
                                    library_id: lib_id,
                                    load_gen,
                                    collections,
                                })
                                .is_err()
                        {
                            return;
                        }
                    }
                }

                let _span = TraceSpan::start("bg_items_groups", "");
                load_remaining_rows(
                    &ro_db,
                    list_opts,
                    group_by_key,
                    shown,
                    &|| RusqliteBackend::open_readonly(&db_path),
                    |part| {
                        let msg = match part {
                            ListPart::Groups(groups) => BgHydrateMsg::Groups {
                                library_id: lib_id,
                                load_gen,
                                groups,
                            },
                            ListPart::Rows {
                                offset,
                                items,
                                total,
                            } => BgHydrateMsg::Page {
                                library_id: lib_id,
                                load_gen,
                                offset,
                                items,
                                total,
                            },
                        };
                        !cancelled() && tx.send(msg).is_ok()
                    },
                    &cancelled,
                );
            });
        if spawned.is_ok() {
            self.list_load.bg_hydrate_rx = Some(rx);
            self.list_load.bg_hydrate_cancel = Some(cancel);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn drain_bg_hydration(&mut self) -> bool {
        let mut changed = false;
        let mut groups_changed = false;
        let mut items_changed = false;
        let mut disconnected = false;
        let mut out_of_step = false;
        if let Some(rx) = self.list_load.bg_hydrate_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(BgHydrateMsg::Collections {
                        library_id,
                        load_gen,
                        collections,
                    }) => {
                        if library_id == self.library_id && self.list_load.is_current(load_gen) {
                            self.collections = collections;
                            self.list_load.collections_counts_pending = false;
                            changed = true;
                        }
                    }
                    Ok(BgHydrateMsg::Groups {
                        library_id,
                        load_gen,
                        groups,
                    }) => {
                        if library_id == self.library_id && self.list_load.is_current(load_gen) {
                            self.groups = groups;
                            groups_changed = true;
                            changed = true;
                        }
                    }
                    Ok(BgHydrateMsg::Page {
                        library_id,
                        load_gen,
                        offset,
                        items,
                        total,
                    }) => {
                        if library_id == self.library_id && self.list_load.is_current(load_gen) {
                            if offset == 0 {
                                self.items = items;
                            } else if offset == self.items.len() {
                                self.items.extend(items);
                            } else {
                                // An item was deleted from the list meanwhile.
                                out_of_step = true;
                                break;
                            }
                            self.total_items = total;
                            self.bg_hydrate_batches += 1;
                            items_changed = true;
                            changed = true;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if changed {
            if items_changed || groups_changed {
                self.items_revision = self.items_revision.wrapping_add(1);
                // The last page is in: a selected item that the list does not hold is hidden.
                if items_changed {
                    self.reconcile_selection();
                }
            }
            if items_changed {
                trace_mark(
                    "bg_items_page",
                    &format!(
                        "loaded={} total={} batches={}",
                        self.items.len(),
                        self.total_items,
                        self.bg_hydrate_batches
                    ),
                );
            } else if groups_changed {
                trace_mark("bg_groups_ready", &format!("groups={}", self.groups.len()));
            }
        }
        if disconnected {
            self.list_load.bg_hydrate_rx = None;
            self.list_load.bg_hydrate_cancel = None;
            if !out_of_step {
                self.sort_loaded_items_by_plugin_columns();
            }
        }
        if out_of_step {
            self.list_load.cancel_hydration();
            self.spawn_background_hydration(false);
        }
        changed
    }

    /// Whether the item list is still being loaded in the background (startup hydration).
    pub(super) fn library_still_loading(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.list_load.is_hydrating()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    pub fn refresh_items(&mut self) {
        self.reload_items_sync();
    }

    pub fn reload_items_sync(&mut self) {
        self.clear_pending_library_reload();
        self.list_load.changed = ChangedItems::Any;
        self.reload_changed_items_sync();
    }

    /// [`Self::reload_items_sync`] for another order or search, or after [`Self::items_changed`].
    pub(super) fn reload_changed_items_sync(&mut self) {
        let generation = self.list_load.begin_list_load();
        if self.is_semantic_results_mode() {
            self.outdate_semantic_search();
            self.list_load.search_semantically_again = true;
        }
        let mut req = self.build_list_load_request(generation, self.items_query(), false, true);
        req.children_to_read = self.changed_children();
        let outcome = execute_list_load(&*self.db, req);
        self.apply_list_load(outcome);
    }

    /// Mark the item list's rows as changed (see [`AppState::items_revision`]).
    pub fn bump_items_revision(&mut self) {
        self.items_revision = self.items_revision.wrapping_add(1);
    }

    /// Changes whenever the item list's rows may have changed. Adds the number of list loads to
    /// [`AppState::items_revision`]; both only grow, so any change to either changes the sum.
    /// Typing in the search box does not change it, only the results do.
    pub fn list_rows_revision(&self) -> u64 {
        self.items_revision
            .wrapping_add(self.list_load.rows_generation)
    }

    pub(super) fn build_list_options(&self, limit: i64, offset: i64) -> ListOptions {
        self.build_list_options_for(self.library_id, &self.view, limit, offset)
    }

    /// The sort levels as the database applies them. It cannot sort by the columns of plugins (see `plugin_columns`).
    pub(super) fn db_sort_levels(&self) -> Vec<SortLevel> {
        let mut levels: Vec<SortLevel> =
            self.sort_levels.iter().filter(|level| !is_plugin_column_id(&level.key)).cloned().collect();
        // Hardly two items have the same time, so behind it no other level would change anything.
        if let [first, _, ..] = &mut levels[..]
            && matches!(self.group_by, GroupBy::DateAdded | GroupBy::DateModified)
            && self.group_by.api_key() == Some(first.key.as_str())
        {
            first.key.push_str("Month");
        }
        levels
    }

    pub(super) fn build_list_options_for(
        &self,
        library_id: i64,
        view: &LibraryView,
        limit: i64,
        offset: i64,
    ) -> ListOptions {
        let mut opts = ListOptions {
            library: Some(library_id),
            limit: Some(limit),
            offset: Some(offset),
            fields: vec![
                "DOI".into(),
                "url".into(),
                "volume".into(),
                "issue".into(),
                "pages".into(),
                "dateModified".into(),
                "citationKey".into(),
                "language".into(),
                "publisher".into(),
                "abstractNote".into(),
                "extra".into(),
            ],
            include: vec!["creators".into(), "tags".into()],
            ..Default::default()
        };
        for field in self.chosen_fields() {
            if !opts.fields.iter().any(|known| known == field) {
                opts.fields.push(field.to_owned());
            }
        }

        match view {
            LibraryView::MyLibrary => {}
            LibraryView::Unfiled => opts.unfiled = true,
            LibraryView::Publications => opts.publications = true,
            LibraryView::Trash => opts.trash = true,
            LibraryView::Duplicates => {}
            LibraryView::Collection(k) => opts.collection = Some(k.clone()),
            // The full compiled search (collections, notes, full text, dates, options) so
            // paging, sorting and totals come from SQL instead of a client-side filter.
            LibraryView::SavedSearch(k) => {
                let def = self.saved_search_defs.iter().find(|s| &s.key == k);
                saved_search_full::apply_view_filter(&*self.db, def, &mut opts);
            }
        }

        if let Some(ref tree) = self.active_advanced_search_tree {
            let saved_opts = self
                .active_advanced_search
                .as_ref()
                .map(|a| a.options)
                .unwrap_or_default();
            saved_search_full::apply_active_advanced_tree_filter(
                &*self.db,
                tree,
                self.active_advanced_search_level,
                saved_opts,
                &mut opts,
            );
        } else if let Some(ref adv) = self.active_advanced_search {
            saved_search_full::apply_active_advanced_filter(&*self.db, adv, &mut opts);
        }

        if !self.tag_filter.is_empty() {
            opts.tags = Some(self.tag_filter.clone());
        }
        // The other two do their own search, in what is left by the rest.
        if !self.filter_query.trim().is_empty()
            && !matches!(self.qmode, QuickSearchMode::Fulltext | QuickSearchMode::Semantic)
        {
            let used_structured = filter_query::apply_structured_quick_query(
                &*self.db,
                &self.filter_query,
                self.qmode,
                &mut opts,
            );
            if !used_structured {
                opts.q = Some(self.filter_query.trim().to_owned());
                opts.qmode = self.qmode.db_qmode().map(str::to_owned);
            }
        }
        let levels = self.db_sort_levels();
        let mut levels = levels.iter();
        if let Some(first) = levels.next() {
            opts.sort = Some(tag_columns::db_sort_key(&first.key));
            opts.dir = Some(first.dir.as_str().to_owned());
            let then = levels
                .map(|l| format!("{}:{}", tag_columns::db_sort_key(&l.key), l.dir.as_str()))
                .collect::<Vec<_>>()
                .join(",");
            if !then.is_empty() {
                opts.then = Some(then);
            }
        }
        opts
    }

    pub fn load_selected_detail_sync(&mut self) {
        if let Some(ref key) = self.primary_selected {
            let mut detail = item_detail_in(&*self.db, key, self.attachments_base_dir.as_deref());
            if let Some(detail) = &mut detail {
                self.find_files(&mut detail.children);
            }
            self.selected_detail = detail;
        } else {
            self.selected_detail = None;
        }
    }

    /// Push the active library/view/collection/item selection into `ServicesManager` so
    /// `GET /api/ui/selection` and `/connector/getSelectedCollection` always reflect live UI state.
    pub fn sync_services_selection(&self) {
        let (kind, collection_key, view_key) = match &self.view {
            LibraryView::MyLibrary => ("library", None, None),
            LibraryView::Unfiled => ("unfiled", None, None),
            LibraryView::Publications => ("publications", None, None),
            LibraryView::Trash => ("trash", None, None),
            LibraryView::Duplicates => ("duplicates", None, None),
            LibraryView::Collection(k) => ("collection", Some(k.as_str()), Some(k.as_str())),
            LibraryView::SavedSearch(k) => ("search", None, Some(k.as_str())),
        };
        let key = self.primary_selected.as_deref().or(view_key);
        self.services
            .set_ui_selection(kind, key, collection_key, self.library_id);
    }

    pub fn set_view(&mut self, view: LibraryView, cx: &mut Context<Self>) {
        self.clear_pending_library_reload();
        if let LibraryView::Collection(ref key) = view {
            self.record_recent_collection(key);
        }
        self.selected_views.clear();
        self.view = view;
        self.active_tab = ActiveTab::Library;
        self.sync_reader_page_registry(cx);
        if matches!(self.view, LibraryView::Duplicates) {
            self.ensure_duplicates_loaded_async(cx);
        }
        if self.async_ui_ops_ok() {
            self.items.clear();
            self.groups.clear();
            self.total_items = 0;
            self.fulltext_hits.clear();
            self.fulltext_total = 0;
            self.hybrid_search_hits.clear();
            self.bump_items_revision();
            self.selected_keys.clear();
            self.primary_selected = None;
            self.focus_index = 0;
            self.selected_detail = None;
            self.editing_field = None;
            self.editing_note_key = None;
            self.invalidate_selection_cache();
            self.sync_services_selection();
            self.list_load.select_first_after_query = true;
            self.reload_items_async_or_sync(cx);
            cx.notify();
            return;
        }
        self.reload_items_sync();
        if let Some(first) = self.items.first().map(|i| i.key.clone()) {
            self.selected_keys = vec![first.clone()];
            self.primary_selected = Some(first);
            self.focus_index = 0;
        } else {
            self.selected_keys.clear();
            self.primary_selected = None;
        }
        self.invalidate_selection_cache();
        self.load_selected_detail_sync();
        self.sync_services_selection();
        #[cfg(target_arch = "wasm32")]
        self.spawn_wasm_hydration_if_needed(cx);
        cx.notify();
    }

    /// Switch active library and view in one atomic transition, avoiding double reloads when
    /// navigating between My Library and group libraries.
    pub fn switch_library(&mut self, library_id: i64, view: LibraryView, cx: &mut Context<Self>) {
        self.clear_pending_library_reload();
        if self.library_id == library_id {
            self.set_view(view, cx);
            return;
        }
        self.library_id = library_id;
        if let LibraryView::Collection(ref key) = view {
            self.record_recent_collection(key);
        }
        self.selected_views.clear();
        self.view = view;
        self.active_tab = ActiveTab::Library;
        self.sync_reader_page_registry(cx);
        self.tag_filter.clear();
        self.filter_query.clear();
        self.active_advanced_search = None;
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level =
            zn_search::searches::types::SearchResultLevel::TopLevelItems;
        self.fulltext_hits.clear();
        self.fulltext_total = 0;
        self.hybrid_search_hits.clear();
        self.expanded_items.clear();
        self.item_children.clear();
        self.selected_keys.clear();
        self.primary_selected = None;
        self.focus_index = 0;
        self.selected_detail = None;
        self.editing_field = None;
        self.editing_note_key = None;
        self.invalidate_selection_cache();
        self.list_load.duplicates_loaded = false;
        self.list_load.duplicates_library_id = None;
        self.duplicates_loading = false;
        self.tags_loaded = false;
        self.tags_loading = false;
        self.list_load.tags_library_id = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.list_load.bg_tags_rx = None;
            self.list_load.cancel_hydration();
        }
        self.sync_services_selection();
        if self.async_ui_ops_ok() {
            self.items.clear();
            self.groups.clear();
            self.total_items = 0;
            self.collections.clear();
            self.tags.clear();
            self.auto_only_tags.clear();
            self.bump_items_revision();
            self.wait_for_results(cx);
            self.list_load.select_first_after_query = true;
            self.reload_all_async(cx);
            cx.notify();
        } else {
            self.reload_all_sync();
            if let Some(first) = self.items.first().map(|i| i.key.clone()) {
                self.selected_keys = vec![first.clone()];
                self.primary_selected = Some(first);
                self.focus_index = 0;
            }
            self.invalidate_selection_cache();
            self.load_selected_detail_sync();
            self.sync_services_selection();
            #[cfg(target_arch = "wasm32")]
            self.spawn_wasm_hydration_if_needed(cx);
            cx.notify();
        }
    }

    pub fn toggle_item_children(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.expanded_items.contains(key) {
            self.expanded_items.remove(key);
        } else {
            self.expanded_items.insert(key.to_owned());
            if !self.item_children.contains_key(key) {
                let loaded = load_children_for_parents(
                    &*self.db,
                    &self.db_path,
                    &[key.to_owned()],
                    self.attachments_base_dir.as_deref(),
                );
                if let Some(children) = loaded.into_values().next() {
                    self.set_item_children(key, children);
                }
            }
        }
        self.bump_items_revision();
        cx.notify();
    }

    /// Expand every listed parent item that has attachments or notes (`+` key), loading all
    /// uncached child rows in one bulk SQL batch (off the UI thread on file-backed desktop
    /// libraries) instead of one query per item.
    pub fn expand_all_item_children(&mut self, cx: &mut Context<Self>) {
        let mut expanded_changed = false;
        let mut missing: Vec<String> = Vec::new();
        for item in &self.items {
            if item.attachment_count + item.note_count == 0 {
                continue;
            }
            if self.expanded_items.insert(item.key.clone()) {
                expanded_changed = true;
            }
            if !self.item_children.contains_key(&item.key) {
                missing.push(item.key.clone());
            }
        }

        if missing.is_empty() {
            if expanded_changed {
                self.bump_items_revision();
                cx.notify();
            }
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        if self.async_ui_ops_ok() {
            if expanded_changed {
                self.bump_items_revision();
                cx.notify();
            }
            let generation = self.list_load.generation;
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            let base_dir = self.attachments_base_dir.clone();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let missing_bg = missing.clone();
                let db_path_bg = db_path.clone();
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let ro_db = RusqliteBackend::open_readonly(&db_path_bg).ok()?;
                        Some(load_children_for_parents(
                            &ro_db,
                            &db_path_bg,
                            &missing_bg,
                            base_dir.as_deref(),
                        ))
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    if !st.list_load.is_current(generation)
                        || st.db_path != db_path
                        || st.library_id != library_id
                    {
                        return;
                    }
                    let children_map = loaded.unwrap_or_else(|| {
                        load_children_for_parents(
                            &*st.db,
                            &st.db_path,
                            &missing,
                            st.attachments_base_dir.as_deref(),
                        )
                    });
                    let mut any_visible = false;
                    for (parent_key, children) in children_map {
                        if st.expanded_items.contains(&parent_key) {
                            any_visible = true;
                        }
                        st.item_children.entry(parent_key).or_insert(children);
                    }
                    if any_visible {
                        st.bump_items_revision();
                        cx.notify();
                    }
                });
            })
            .detach();
            return;
        }

        let loaded = load_children_for_parents(
            &*self.db,
            &self.db_path,
            &missing,
            self.attachments_base_dir.as_deref(),
        );
        self.item_children.extend(loaded);
        self.bump_items_revision();
        cx.notify();
    }

    /// Collapse all expanded parent rows (`-` key).
    pub fn collapse_all_item_children(&mut self, cx: &mut Context<Self>) {
        if !self.expanded_items.is_empty() {
            self.expanded_items.clear();
            self.bump_items_revision();
            cx.notify();
        }
    }

    /// Expand or collapse every listed parent item (`+` / `-` keys).
    pub fn set_all_items_expanded(&mut self, open: bool, cx: &mut Context<Self>) {
        if open {
            self.expand_all_item_children(cx);
        } else {
            self.collapse_all_item_children(cx);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zn_base::error::CoreResult;
    use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

    use super::*;

    struct CountingSqlBackend {
        inner: RusqliteBackend,
        queries: Arc<AtomicUsize>,
    }

    impl SqlBackend for CountingSqlBackend {
        fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
            self.queries.fetch_add(1, Ordering::Relaxed);
            self.inner.query_rows(sql, params)
        }

        fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
            self.inner.execute(sql, params)
        }

        fn execute_batch(&self, sql: &str) -> CoreResult<()> {
            self.inner.execute_batch(sql)
        }

        fn last_insert_rowid(&self) -> CoreResult<i64> {
            self.inner.last_insert_rowid()
        }
    }

    fn library_with_items(count: usize) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").expect("memory db");
        for n in 0..count {
            add_item(&db, &format!("ITEM{n:04}"), "2026-01-01");
        }
        db
    }

    fn add_item(db: &RusqliteBackend, key: &str, added: &str) {
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, data, date_added, date_modified, deleted, library_id)
             VALUES(?1, 'book', ?1, '', '{}', ?2, ?2, 0, 1)",
            &[SqlValue::Text(key.to_owned()), SqlValue::Text(added.to_owned())],
        )
        .expect("add an item");
    }

    fn keys_of(items: &[ItemSummary]) -> Vec<String> {
        items.iter().map(|i| i.key.clone()).collect()
    }

    /// The first 500 rows, then `change`, then the background load. Returns the keys on screen,
    /// the total, the offsets of the parts that arrived, and whether groups were loaded.
    fn first_rows_then_rest(
        db: &RusqliteBackend,
        change: impl FnOnce(&RusqliteBackend),
    ) -> (Vec<String>, i64, Vec<usize>, bool) {
        let opts = ListOptions {
            library: Some(1),
            limit: Some(FIRST_PAGE_ITEMS),
            ..Default::default()
        };
        let first = list_items(db, &opts).unwrap();
        let (mut keys, mut shown_total) = (keys_of(&first.items), first.total);
        change(db);
        let shown = Some(ShownPrefix {
            rows: keys.len(),
            last_key: keys.last().unwrap().clone(),
            total: first.total,
            data_version: None,
        });
        let (mut offsets, mut groups) = (Vec::new(), false);
        load_remaining_rows(
            db,
            opts,
            Some("itemType"),
            shown,
            &|| Err(zn_base::error::CoreError::Sql("one connection only".into())),
            |part| {
                match part {
                    ListPart::Groups(_) => groups = true,
                    ListPart::Rows {
                        offset,
                        items,
                        total,
                    } => {
                        keys.truncate(offset);
                        assert_eq!(keys.len(), offset);
                        keys.extend(keys_of(&items));
                        shown_total = total;
                        offsets.push(offset);
                    }
                }
                true
            },
            &|| false,
        );
        (keys, shown_total, offsets, groups)
    }

    fn all_keys(db: &RusqliteBackend) -> Vec<String> {
        let mut opts = ListOptions {
            library: Some(1),
            ..Default::default()
        };
        keys_of(&list_all_items(db, &mut opts).unwrap().0)
    }

    #[test]
    fn the_rest_of_the_list_follows_the_rows_on_screen() {
        let db = library_with_items(1700);
        let (keys, total, offsets, groups) = first_rows_then_rest(&db, |_| {});
        assert_eq!((keys, total), (all_keys(&db), 1700));
        assert_eq!(offsets, [500], "the first rows were loaded again");
        assert!(!groups, "the groups were loaded again");
    }

    #[test]
    fn a_library_that_changed_after_the_first_rows_is_loaded_from_the_start() {
        let db = library_with_items(1700);
        let (keys, total, ..) = first_rows_then_rest(&db, |db| add_item(db, "NEW", "2026-02-01"));
        assert_eq!(keys[0], "NEW");
        assert_eq!((keys, total), (all_keys(&db), 1701));

        let (keys, total, ..) = first_rows_then_rest(&db, |db| {
            db.execute("UPDATE items SET deleted = 1 WHERE key = 'NEW'", &[])
                .unwrap();
        });
        assert_eq!((keys, total), (all_keys(&db), 1700));

        // Everything after the first rows is gone.
        let kept = all_keys(&db)[..500].to_vec();
        let (keys, total, _, groups) = first_rows_then_rest(&db, |db| {
            db.execute(
                "UPDATE items SET deleted = 1 WHERE key NOT IN (SELECT value FROM json_each(?))",
                &[SqlValue::Text(serde_json::to_string(&kept).unwrap())],
            )
            .unwrap();
        });
        assert_eq!((keys, total), (kept, 500));
        assert!(groups, "groups must reload when total changed");
    }

    #[gpui::test]
    fn unified_list_load_rejects_stale_generation_and_preserves_newer_view(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            // Capture a load outcome for MyLibrary at the current generation.
            let stale_gen = st.list_load.begin_list_load();
            let req = st.build_list_load_request(
                stale_gen,
                st.items_query(),
                false,
                false,
            );
            let stale_outcome = execute_list_load(&*st.db, req);
            let my_lib_count = st.items.len();
            assert!(my_lib_count > 0);

            // Switch to Trash: bumps the single generation counter and loads Trash.
            st.set_view(LibraryView::Trash, cx);
            let trash_count = st.items.len();
            assert_ne!(trash_count, my_lib_count);

            // Applying the stale MyLibrary outcome must be rejected without mutating items.
            assert!(
                !st.apply_list_load(stale_outcome),
                "stale list load outcome must be rejected"
            );
            assert_eq!(st.items.len(), trash_count);
            assert_eq!(st.view, LibraryView::Trash);
        });
    }

    /// The keys below `parent`, as the list shows them.
    fn below(st: &AppState, parent: &str) -> Vec<String> {
        st.item_children[parent].iter().map(|c| c.key.clone()).collect()
    }

    fn add_link(st: &AppState, key: &str, parent: &str) {
        st.db
            .execute(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id)
                 VALUES(?1, 'attachment', ?2, ?1, '{}', '2026-01-01', '2026-01-01', 0, 1)",
                &[SqlValue::Text(key.to_owned()), SqlValue::Text(parent.to_owned())],
            )
            .expect("add an attachment");
    }

    /// The demo library with three items without attachments, two of them open.
    fn two_open_items(cx: &mut gpui::TestAppContext) -> gpui::Entity<AppState> {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            st.db.execute("DELETE FROM items", &[]).expect("empty the library");
            for key in ["ITEM0001", "ITEM0002", "ITEM0003"] {
                st.db
                    .execute(
                        "INSERT INTO items(key, item_type, title, data, date_added, date_modified, deleted, library_id)
                         VALUES(?1, 'book', ?1, '{}', '2026-01-01', '2026-01-01', 0, 1)",
                        &[SqlValue::Text(key.to_owned())],
                    )
                    .expect("add an item");
            }
            st.reload_items_sync();
            st.primary_selected = Some("ITEM0003".into());
            st.toggle_item_children("ITEM0001", cx);
            st.toggle_item_children("ITEM0002", cx);
        });
        state
    }

    #[gpui::test]
    fn a_list_load_does_not_undo_a_newer_change_below_an_item(cx: &mut gpui::TestAppContext) {
        let state = two_open_items(cx);
        state.update(cx, |st, _| {
            add_link(st, "LINK0001", "ITEM0001");
            add_link(st, "LINK0002", "ITEM0002");
            let generation = st.list_load.begin_list_load();
            let mut req = st.build_list_load_request(generation, st.items_query(), false, false);
            req.children_to_read = ChildrenToRead::All(st.expanded_items.iter().cloned().collect());
            let outcome = execute_list_load(&*st.db, req);

            // Something else adds an attachment before the load arrives.
            add_link(st, "LINK0003", "ITEM0001");
            let detail = get_item_detail(&*st.db, "ITEM0001").unwrap().unwrap();
            st.set_item_children("ITEM0001", detail.children);
            assert!(st.apply_list_load(outcome));
            assert_eq!(below(st, "ITEM0001"), ["LINK0001", "LINK0003"]);
            assert_eq!(below(st, "ITEM0002"), ["LINK0002"]);

            // The next load reads both again.
            add_link(st, "LINK0004", "ITEM0001");
            st.reload_items_sync();
            assert_eq!(below(st, "ITEM0001"), ["LINK0001", "LINK0003", "LINK0004"]);
        });
    }

    #[gpui::test]
    fn a_load_on_the_ui_thread_reads_only_the_children_that_changed(cx: &mut gpui::TestAppContext) {
        let state = two_open_items(cx);
        state.update(cx, |st, _| {
            let read = |st: &AppState, children_to_read| {
                let mut req = st.build_list_load_request(1, st.items_query(), false, false);
                req.children_to_read = children_to_read;
                let mut keys: Vec<String> =
                    execute_list_load(&*st.db, req).children?.into_keys().collect();
                keys.sort_unstable();
                Some(keys)
            };
            assert_eq!(read(st, st.changed_children()), Some(vec![]));
            add_link(st, "LINK0001", "ITEM0001");
            st.items_changed(["LINK0001"]);
            assert_eq!(read(st, st.changed_children()), Some(vec!["ITEM0001".to_owned()]));
            st.primary_selected = Some("ITEM0002".into());
            assert_eq!(read(st, st.changed_children()), Some(vec!["ITEM0001".into(), "ITEM0002".into()]));
            assert_eq!(read(st, ChildrenToRead::None), None, "a search reads none");
        });
    }

    #[gpui::test]
    fn bulk_expand_all_item_children_loads_all_parents_in_one_query(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let queries = Arc::new(AtomicUsize::new(0));
        let inner = RusqliteBackend::open_library(":memory:").expect("memory db");
        seed_demo_library(&inner, None);
        let counting = CountingSqlBackend {
            inner,
            queries: Arc::clone(&queries),
        };
        let state = cx.update(|cx| {
            cx.new(|_| {
                AppState::open_with_backend(Box::new(counting), ":memory:".into(), true, false)
                    .expect("state")
            })
        });

        state.update(cx, |st, cx| {
            let parents: Vec<String> = st
                .items
                .iter()
                .filter(|i| i.attachment_count + i.note_count > 0)
                .map(|i| i.key.clone())
                .collect();
            assert!(
                parents.len() >= 2,
                "demo library should have multiple items with children"
            );
            st.expanded_items.clear();
            st.item_children.clear();

            queries.store(0, Ordering::Relaxed);
            st.set_all_items_expanded(true, cx);
            let query_count = queries.load(Ordering::Relaxed);
            assert_eq!(
                query_count, 1,
                "expanding {} parents must execute 1 bulk query, not N+1",
                parents.len()
            );
            assert_eq!(st.expanded_items.len(), parents.len());
            for key in &parents {
                assert!(st.expanded_items.contains(key));
                assert!(
                    st.item_children.get(key).is_some_and(|c| !c.is_empty()),
                    "bulk load should populate children for {key}"
                );
            }

            // Second expand is a cached no-op (0 SQL queries).
            queries.store(0, Ordering::Relaxed);
            st.set_all_items_expanded(true, cx);
            assert_eq!(queries.load(Ordering::Relaxed), 0);

            // Collapse clears expanded set without touching SQL.
            st.set_all_items_expanded(false, cx);
            assert!(st.expanded_items.is_empty());
            assert_eq!(queries.load(Ordering::Relaxed), 0);
        });
    }
}
