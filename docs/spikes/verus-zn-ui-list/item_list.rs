//! Proofs for the item list: what is on screen after any mix of changes, searches, other
//! orders and loads that finish late.
//!
//!   verus docs/spikes/verus-zn-ui-list/item_list.rs
//!
//! Modelled code. `U` is `gpui-rs/crates/zn-ui-state/src/backend`:
//!   U/list_load.rs        `ListLoadState`, `begin_list_load`, `begin_typed_search`, `known_rows`,
//!                         `known_rows_are_of_use`, `items_changed`, `in_order`, `apply_list_load`,
//!                         `show_ranked_rows`, `show_semantic_results`, `rows_were_read`,
//!                         `reload_changed`, `reload_all_changed_async`, `load_remaining_rows`,
//!                         `spawn_background_hydration`, `drain_bg_hydration`
//!   U/filter_query.rs     `read_what_changed`, `parents_of`, `run_items_query`,
//!                         `spawn_filter_query`, `start_filter_query`, `apply_filter_query`
//!   U/semantic_search.rs  `outdate_semantic_search`, `run_hybrid_semantic_search`
//!   U/../backend.rs       `hide_items`, `set_items_deleted`
//!
//! Sections: A the library, B the list and its loads, C what always holds, D the claims,
//! E wrong rules and what they do.
//!
//! The README says what is ASSUMED and what is NOT in the model.
use vstd::prelude::*;

verus! {

// ============================================================================
// A. The library
// ============================================================================

pub type Key = int;

pub enum Kind {
    /// The view in its order, also with a search of the titles or fields.
    List,
    Fulltext,
    Semantic,
}

/// All that decides which papers the list shows, and in which order.
pub struct Query {
    pub library: int,
    pub kind: Kind,
    /// The search box is not empty.
    pub searching: bool,
    /// The view, the tags, the text, the order.
    pub rest: int,
}

pub open spec fn is_query(q: Query) -> bool {
    !(q.kind is List) ==> q.searching
}

/// The library as it is committed. Keys are unique over all libraries (`items.key`).
pub struct World {
    /// What the row of an item shows, as a number that differs when the row does. An item
    /// that is erased has none. One in the Trash has.
    pub version: Map<Key, int>,
    /// The item that a file or note belongs to.
    pub parent: Map<Key, Key>,
    pub lists: spec_fn(Query) -> Seq<Key>,
}

pub open spec fn is_world(w: World) -> bool {
    forall|q: Query, i: int| 0 <= i < (w.lists)(q).len() ==> w.version.dom().contains(#[trigger] (w.lists)(q)[i])
}

pub open spec fn parent_of(w: World, x: Key) -> Option<Key> {
    if w.parent.dom().contains(x) { Some(w.parent[x]) } else { None }
}

pub open spec fn version_of(w: World, k: Key) -> Option<int> {
    if w.version.dom().contains(k) { Some(w.version[k]) } else { None }
}

/// `k` is one of these keys, or a file or note among them belongs to it.
pub open spec fn covers(keys: Set<Key>, w: World, k: Key) -> bool {
    keys.contains(k) || exists|x: Key| keys.contains(x) && #[trigger] parent_of(w, x) == Some(k)
}

/// A write names each item whose row it changes, or the file or note that it changes. When one
/// of these leaves its item, the write names that item too (`delete_permanently`).
pub open spec fn is_write(w: World, t: World, touched: Set<Key>) -> bool {
    &&& is_world(t)
    &&& forall|k: Key| #[trigger] version_of(t, k) != version_of(w, k) ==> covers(touched, t, k)
    &&& forall|x: Key| #[trigger] parent_of(t, x) != parent_of(w, x) ==> touched.contains(x)
        && (parent_of(w, x) is Some ==> touched.contains(parent_of(w, x)->0))
}

// ============================================================================
// B. The list and its loads
// ============================================================================

pub struct Row {
    pub key: Key,
    pub version: int,
    /// The fields that were read.
    pub fields: Set<int>,
    /// The library whose list it was read for.
    pub library: int,
}

pub open spec fn row_of(w: World, k: Key, q: Query, fields: Set<int>) -> Row {
    Row { key: k, version: w.version[k], fields, library: q.library }
}

pub open spec fn has(rows: Seq<Row>, k: Key) -> bool {
    exists|i: int| 0 <= i < rows.len() && (#[trigger] rows[i]).key == k
}

pub open spec fn last_of(rows: Seq<Row>, k: Key) -> Option<Row>
    decreases rows.len(),
{
    if rows.len() == 0 { None }
    else if rows.last().key == k { Some(rows.last()) }
    else { last_of(rows.drop_last(), k) }
}

/// `items[at]` in `in_order`: what comes later in `known.chain(read)` replaces what was there.
pub open spec fn chosen(known: Seq<Row>, read: Map<Key, Row>, k: Key) -> Option<Row> {
    if read.dom().contains(k) { Some(read[k]) } else { last_of(known, k) }
}

pub open spec fn in_order(keys: Seq<Key>, known: Seq<Row>, read: Map<Key, Row>) -> Seq<Row>
    decreases keys.len(),
{
    if keys.len() == 0 { Seq::empty() } else {
        let rest = in_order(keys.drop_last(), known, read);
        match chosen(known, read, keys.last()) {
            Some(row) => rest.push(row),
            None => rest,
        }
    }
}

/// The second result of `in_order`.
pub open spec fn others(keys: Seq<Key>, known: Seq<Row>) -> Seq<Row> {
    known.filter(|r: Row| !keys.contains(r.key))
}

/// `hide_items`.
pub open spec fn without(rows: Seq<Row>, gone: Set<Key>) -> Seq<Row> {
    rows.filter(|r: Row| !gone.contains(r.key))
}

/// `ChangedItems`. `None` in the code is `These` without keys.
pub enum Changed {
    These(Set<Key>),
    Any,
}

pub struct Shown {
    pub library: int,
    pub fields: Set<int>,
}

pub struct Known {
    pub keys: Set<Key>,
    pub changed: Set<Key>,
}

pub enum Answer {
    /// `LoadedRows::Order`.
    Order { keys: Seq<Key>, read: Map<Key, Row> },
    /// `LoadedRows::First`.
    First { rows: Seq<Row>, total: nat },
    /// The results of a full-text search.
    Ranked { rows: Seq<Row> },
}

/// Each step reads the library at another moment: a connection that is not in a
/// transaction sees what was committed in between.
pub enum Stage {
    /// Its request is not built yet: typing has not paused, or the task has not started.
    Waits,
    Asked { known: Option<Known> },
    /// `parents_of` is through: these rows in memory can stay.
    Kept { usable: Set<Key> },
    /// The keys are read.
    Listed { usable: Set<Key>, keys: Seq<Key> },
    Done { answer: Answer },
}

pub struct Load {
    pub query: Query,
    pub fields: Set<int>,
    pub stage: Stage,
}

pub enum SearchStage {
    Asked,
    Listed { keys: Seq<Key> },
    Done { rows: Seq<Row> },
}

/// A semantic search. It has a counter of its own, `query_gen`.
pub struct Search {
    pub query: Query,
    pub fields: Set<int>,
    /// The list generation when it began. Only for the proof.
    pub since: nat,
    pub stage: SearchStage,
}

pub struct Page {
    pub offset: nat,
    pub rows: Seq<Row>,
    pub total: nat,
}

/// The thread that reads the rest after a first page, and what it sent that is not shown yet.
pub struct Hydration {
    pub fields: Set<int>,
    /// How many rows, from the first one on, are on screen or on their way.
    pub sent: nat,
    pub done: bool,
    pub pages: Seq<Page>,
}

pub struct App {
    pub world: World,
    /// Keys of writes that the list has not been told of. Only for the proof.
    pub untold: Set<Key>,
    /// Something was written since the last load began. Only for the proof.
    pub written: bool,
    pub query: Query,
    /// `chosen_fields`.
    pub fields: Set<int>,
    /// `list_load.generation`.
    pub turn: nat,
    /// Every list load that has not ended, by its generation.
    pub loads: Map<nat, Load>,
    /// `semantic.query_gen`.
    pub search_turn: nat,
    pub searches: Map<nat, Search>,
    /// A reload wants the semantic search to run again at the next look (`poll_service_events`).
    pub search_waits: bool,
    pub hydration: Option<Hydration>,
    pub items: Seq<Row>,
    pub total: nat,
    pub hidden: Seq<Row>,
    pub changed: Changed,
    pub shown: Option<Shown>,
    /// The generation that the rows on screen were asked for in. Only for the proof.
    pub from: nat,
}

/// The rules of the code that section E replaces by wrong ones.
pub struct Rules {
    /// `is_current`, and the same for `query_gen`.
    pub checks_turn: bool,
    /// `rows_were_read` keeps `changed` while there are hidden rows.
    pub keeps_changed: bool,
    /// `known_rows_are_of_use`.
    pub asks_library: bool,
    pub asks_fields: bool,
    pub heeds_any: bool,
    /// `reload_changed_items_sync` outdates a semantic search and has it run again.
    pub searches_again: bool,
}

pub open spec fn real() -> Rules {
    Rules { checks_turn: true, keeps_changed: true, asks_library: true, asks_fields: true, heeds_any: true, searches_again: true }
}

pub open spec fn memory(a: App) -> Seq<Row> {
    a.hidden + a.items
}

pub open spec fn known_rows_are_of_use(rules: Rules, a: App) -> bool {
    &&& rules.heeds_any ==> !(a.changed is Any)
    &&& a.shown is Some
    &&& rules.asks_library ==> a.shown->0.library == a.query.library
    &&& rules.asks_fields ==> a.shown->0.fields == a.fields
}

pub open spec fn known_rows(rules: Rules, a: App) -> Option<Known> {
    if a.hydration is None && a.items.len() == a.total && known_rows_are_of_use(rules, a) {
        Some(Known {
            keys: memory(a).map_values(|r: Row| r.key).to_set(),
            changed: if a.changed is These { a.changed->These_0 } else { Set::empty() },
        })
    } else {
        None
    }
}

pub open spec fn rows_were_read(rules: Rules, a: App, from: nat) -> App {
    App {
        changed: if a.hidden.len() == 0 || !rules.keeps_changed { Changed::These(Set::empty()) } else { a.changed },
        shown: Some(Shown { library: a.query.library, fields: a.fields }),
        from,
        ..a
    }
}

pub open spec fn show_ranked_rows(rules: Rules, a: App, rows: Seq<Row>, from: nat) -> App {
    let hidden = if !known_rows_are_of_use(rules, a) { Seq::empty() }
        else if a.hidden.len() == 0 { a.items }
        else { a.hidden };
    rows_were_read(rules, App { hidden, items: rows, total: rows.len(), ..a }, from)
}

pub open spec fn spawn_background_hydration(a: App, keep_shown: bool) -> App {
    App {
        hydration: Some(Hydration {
            fields: a.fields, sent: if keep_shown { a.items.len() } else { 0 }, done: false, pages: Seq::empty(),
        }),
        ..a
    }
}

pub open spec fn apply_list_load(rules: Rules, a: App, answer: Answer, from: nat) -> App {
    let b = App { hydration: None, ..a };
    match answer {
        Answer::Ranked { rows } => show_ranked_rows(rules, b, rows, from),
        Answer::First { rows, total } => {
            let c = rows_were_read(rules, App { items: rows, total, hidden: Seq::empty(), ..b }, from);
            if rows.len() < total { spawn_background_hydration(c, true) } else { c }
        },
        Answer::Order { keys, read } => {
            let items = in_order(keys, memory(b), read);
            let hidden = if b.query.searching { others(keys, memory(b)) } else { Seq::empty() };
            rows_were_read(rules, App { items, total: items.len(), hidden, ..b }, from)
        },
    }
}

/// `items_changed`.
pub open spec fn items_changed(changed: Changed, news: Changed) -> Changed {
    match (changed, news) {
        (Changed::These(old), Changed::These(new)) => Changed::These(old.union(new)),
        _ => Changed::Any,
    }
}

pub open spec fn run_semantic_search(a: App) -> App {
    let turn = a.search_turn + 1;
    let search = Search { query: a.query, fields: a.fields, since: a.turn, stage: SearchStage::Asked };
    App { search_turn: turn, searches: a.searches.insert(turn, search), search_waits: false, ..a }
}

pub open spec fn with_stage(a: App, turn: nat, stage: Stage) -> App {
    App { loads: a.loads.insert(turn, Load { stage, ..a.loads[turn] }), ..a }
}

/// The request of `build_list_load_request`.
pub open spec fn built(rules: Rules, a: App, turn: nat) -> App {
    let load = Load { query: a.query, fields: a.fields, stage: Stage::Asked { known: known_rows(rules, a) } };
    App { loads: a.loads.insert(turn, load), ..a }
}

pub enum Event {
    /// Someone writes: the person, a sync, a plugin, another program.
    Write { world: World, touched: Set<Key> },
    /// The list loads: after a change (`news`), for another query, or both. `gone` is for
    /// `hide_items`, `clear` for `set_view`. `later`: the request is built in `Start`
    /// (`spawn_filter_query`). `again`: a semantic search runs again at once (`reload_changed`,
    /// `reload_items_async_or_sync`), and not at the next look (`reload_changed_items_sync`).
    Begin { news: Changed, query: Query, fields: Set<int>, gone: Set<Key>, clear: bool, later: bool, again: bool },
    /// A column or a line of the cards is switched off. The list does not load for that.
    DropFields { left: Set<int> },
    /// `poll_service_events`, which runs a semantic search that waits.
    Look,
    /// `start_filter_query`.
    Start { turn: nat },
    /// The steps of a list load on its thread.
    ReadParents { turn: nat },
    ReadKeys { turn: nat },
    ReadRows { turn: nat },
    /// A first page of `n` rows, or all of them.
    ReadFirst { turn: nat, n: nat },
    /// `apply_list_load`.
    Finish { turn: nat },
    /// The steps of a semantic search.
    SearchKeys { turn: nat },
    SearchRows { turn: nat },
    SearchFinish { turn: nat },
    /// The thread of the hydration reads `n` more rows, or starts again from the first one.
    ReadPage { n: nat, restart: bool },
    /// `drain_bg_hydration` takes one page, or learns that the thread has ended.
    ShowPage,
    HydrationEnds,
    /// `items_changed` without a load.
    OnlyTell { keys: Set<Key> },
}

/// `list_items_with_keys`, asked for the rows that are not `usable`.
pub open spec fn rows_but(w: World, keys: Seq<Key>, usable: Set<Key>, q: Query, fields: Set<int>) -> Map<Key, Row> {
    Map::new(
        keys.to_set().filter(|k: Key| w.version.dom().contains(k) && !usable.contains(k)),
        |k: Key| row_of(w, k, q, fields),
    )
}

pub open spec fn page_of(w: World, q: Query, fields: Set<int>, from: nat, n: nat) -> Seq<Row> {
    Seq::new(n, |i: int| row_of(w, (w.lists)(q)[from + i], q, fields))
}

pub open spec fn begun(rules: Rules, a: App, e: Event) -> App {
    match e {
        Event::Begin { news, query, fields, gone, clear, later, again } => {
            let items = if clear { Seq::empty() } else { without(a.items, gone) };
            let b = App {
                query, fields, items,
                total: if clear { 0 } else if a.total >= a.items.len() { (a.total - a.items.len() + items.len()) as nat } else { a.total },
                changed: items_changed(a.changed, news),
                untold: match news {
                    Changed::These(keys) => a.untold.difference(keys),
                    Changed::Any => Set::empty(),
                },
                written: false,
                turn: a.turn + 1,
                hydration: None,
                ..a
            };
            if later {
                let load = Load { query, fields, stage: Stage::Waits };
                App { loads: b.loads.insert(b.turn, load), search_turn: b.search_turn + 1, ..b }
            } else if !(query.kind is Semantic) {
                built(rules, b, b.turn)
            } else if again {
                run_semantic_search(b)
            } else if rules.searches_again {
                App { search_turn: b.search_turn + 1, search_waits: true, ..b }
            } else {
                b
            }
        },
        _ => a,
    }
}

/// A step of the load that has this turn. It goes on when it is outdated.
pub open spec fn load_after(rules: Rules, a: App, turn: nat, e: Event) -> App {
    let load = a.loads[turn];
    let (q, f, w) = (load.query, load.fields, a.world);
    match (e, load.stage) {
        (Event::Start { .. }, Stage::Waits) => {
            let b = App { loads: a.loads.remove(turn), ..a };
            if turn != a.turn { b }
            else if a.query.kind is Semantic { run_semantic_search(b) }
            else { built(rules, a, turn) }
        },
        (Event::ReadParents { .. }, Stage::Asked { known: Some(known) }) => if q.kind is List {
            with_stage(a, turn, Stage::Kept { usable: known.keys.filter(|k: Key| !covers(known.changed, w, k)) })
        } else { a },
        (Event::ReadKeys { .. }, Stage::Kept { usable }) => with_stage(a, turn, Stage::Listed { usable, keys: (w.lists)(q) }),
        (Event::ReadKeys { .. }, Stage::Asked { .. }) => if q.kind is Fulltext {
            with_stage(a, turn, Stage::Listed { usable: Set::empty(), keys: (w.lists)(q) })
        } else { a },
        (Event::ReadRows { .. }, Stage::Listed { usable, keys }) => {
            let answer = if q.kind is List {
                Answer::Order { keys, read: rows_but(w, keys, usable, q, f) }
            } else {
                Answer::Ranked { rows: in_order(keys, Seq::empty(), rows_but(w, keys, Set::empty(), q, f)) }
            };
            with_stage(a, turn, Stage::Done { answer })
        },
        // Also when so many rows are missing that a first page shows sooner.
        (Event::ReadFirst { n, .. }, Stage::Asked { .. }) | (Event::ReadFirst { n, .. }, Stage::Listed { .. }) => {
            let total = (w.lists)(q).len();
            if q.kind is List && n <= total {
                with_stage(a, turn, Stage::Done { answer: Answer::First { rows: page_of(w, q, f, 0, n), total } })
            } else { a }
        },
        (Event::Finish { .. }, Stage::Done { answer }) => {
            let b = App { loads: a.loads.remove(turn), ..a };
            if rules.checks_turn && turn != a.turn || q.library != a.query.library { b }
            else { apply_list_load(rules, b, answer, turn) }
        },
        _ => a,
    }
}

pub open spec fn search_after(rules: Rules, a: App, turn: nat, e: Event) -> App {
    let s = a.searches[turn];
    let w = a.world;
    match (e, s.stage) {
        (Event::SearchKeys { .. }, SearchStage::Asked) => App {
            searches: a.searches.insert(turn, Search { stage: SearchStage::Listed { keys: (w.lists)(s.query) }, ..s }), ..a
        },
        (Event::SearchRows { .. }, SearchStage::Listed { keys }) => {
            let rows = in_order(keys, Seq::empty(), rows_but(w, keys, Set::empty(), s.query, s.fields));
            App { searches: a.searches.insert(turn, Search { stage: SearchStage::Done { rows }, ..s }), ..a }
        },
        (Event::SearchFinish { .. }, SearchStage::Done { rows }) => {
            let b = App { searches: a.searches.remove(turn), ..a };
            if rules.checks_turn && turn != a.search_turn || !(a.query.kind is Semantic) { b }
            else { show_ranked_rows(rules, b, rows, s.since) }
        },
        _ => a,
    }
}

pub open spec fn hydration_after(a: App, h: Hydration, e: Event) -> App {
    let list = (a.world.lists)(a.query);
    match e {
        Event::ReadPage { n, restart } => {
            let offset = if restart { 0 } else { h.sent };
            if h.done || offset + n > list.len() || !restart && h.sent == 0 { a } else {
                let page = Page { offset, rows: page_of(a.world, a.query, h.fields, offset, n), total: list.len() };
                let sent = offset + n;
                App { hydration: Some(Hydration { pages: h.pages.push(page), sent, done: sent == list.len(), ..h }), ..a }
            }
        },
        Event::ShowPage => if h.pages.len() == 0 { a } else {
            let page = h.pages[0];
            let b = App { hydration: Some(Hydration { pages: h.pages.subrange(1, h.pages.len() as int), ..h }), total: page.total, ..a };
            if page.offset == 0 { App { items: page.rows, ..b } }
            else if page.offset == a.items.len() { App { items: a.items + page.rows, ..b } }
            else { spawn_background_hydration(a, false) }
        },
        Event::HydrationEnds => if h.done && h.pages.len() == 0 { App { hydration: None, ..a } } else { a },
        _ => a,
    }
}

pub open spec fn after(rules: Rules, a: App, e: Event) -> App {
    match e {
        Event::Write { world, touched } => App { world, untold: a.untold.union(touched), written: true, ..a },
        Event::Begin { .. } => begun(rules, a, e),
        Event::Look => if search_is_due(a) { run_semantic_search(a) } else { App { search_waits: false, ..a } },
        Event::DropFields { left } => App { fields: a.fields.intersect(left), ..a },
        Event::OnlyTell { keys } => App {
            changed: items_changed(a.changed, Changed::These(keys)), untold: a.untold.difference(keys), ..a
        },
        Event::Start { turn } | Event::ReadParents { turn } | Event::ReadKeys { turn } | Event::ReadRows { turn }
        | Event::ReadFirst { turn, .. } | Event::Finish { turn } =>
            if a.loads.dom().contains(turn) { load_after(rules, a, turn, e) } else { a },
        Event::SearchKeys { turn } | Event::SearchRows { turn } | Event::SearchFinish { turn } =>
            if a.searches.dom().contains(turn) { search_after(rules, a, turn, e) } else { a },
        Event::ReadPage { .. } | Event::ShowPage | Event::HydrationEnds =>
            if a.hydration is Some { hydration_after(a, a.hydration->0, e) } else { a },
    }
}

/// What the callers keep to.
pub open spec fn is_allowed(a: App, e: Event) -> bool {
    match e {
        Event::Write { world, touched } => is_write(a.world, world, touched),
        Event::Begin { query, .. } => is_query(query),
        Event::OnlyTell { .. } => false,
        _ => true,
    }
}

pub open spec fn history(rules: Rules, a: App, events: Seq<Event>) -> App
    decreases events.len(),
{
    if events.len() == 0 { a } else { after(rules, history(rules, a, events.drop_last()), events.last()) }
}

pub open spec fn all_allowed(a: App, events: Seq<Event>) -> bool
    decreases events.len(),
{
    events.len() == 0 || all_allowed(a, events.drop_last())
        && is_allowed(history(real(), a, events.drop_last()), events.last())
}

/// Before the first load.
pub open spec fn zinc_starts(world: World, query: Query, fields: Set<int>) -> App {
    App {
        world, untold: Set::empty(), written: false, query, fields, turn: 0, loads: Map::empty(), search_turn: 0,
        searches: Map::empty(), search_waits: false, hydration: None, items: Seq::empty(), total: 0, hidden: Seq::empty(),
        changed: Changed::These(Set::empty()), shown: None, from: 0,
    }
}

pub open spec fn list_is_loading(a: App) -> bool {
    a.loads.dom().contains(a.turn)
}

pub open spec fn search_is_running(a: App) -> bool {
    a.searches.dom().contains(a.search_turn) && a.query.kind is Semantic
}

pub open spec fn search_is_due(a: App) -> bool {
    a.search_waits && a.query.kind is Semantic
}

pub open spec fn nothing_pending(a: App) -> bool {
    !list_is_loading(a) && !search_is_running(a) && !search_is_due(a) && a.hydration is None
}

/// The list has been told of each write.
pub open spec fn all_told(a: App) -> bool {
    !a.written && a.untold =~= Set::<Key>::empty()
}

pub open spec fn list_of(a: App) -> Seq<Key> {
    (a.world.lists)(a.query)
}

pub open spec fn is_row_now(a: App, r: Row) -> bool {
    version_of(a.world, r.key) == Some(r.version) && r.library == a.query.library && a.fields.subset_of(r.fields)
}

/// The list is what the library says: the same papers in the same order, as they are now.
pub open spec fn is_right(a: App) -> bool {
    &&& a.items.len() == list_of(a).len()
    &&& forall|i: int| 0 <= i < a.items.len() ==> (#[trigger] a.items[i]).key == list_of(a)[i] && is_row_now(a, a.items[i])
}

// ============================================================================
// C. What always holds
// ============================================================================

/// A row is as the item is now, or one of `keys` says that it may not be.
pub open spec fn row_ok(w: World, keys: Set<Key>, library: int, fields: Set<int>, r: Row) -> bool {
    &&& version_of(w, r.key) == Some(r.version) || covers(keys, w, r.key)
    &&& r.library == library
    &&& fields.subset_of(r.fields)
}

pub open spec fn rows_ok(w: World, keys: Set<Key>, library: int, fields: Set<int>, rows: Seq<Row>) -> bool {
    forall|r: Row| #[trigger] rows.contains(r) ==> row_ok(w, keys, library, fields, r)
}

pub open spec fn keys_are(rows: Seq<Row>, keys: Seq<Key>) -> bool {
    &&& rows.len() == keys.len()
    &&& forall|i: int| 0 <= i < rows.len() ==> (#[trigger] rows[i]).key == keys[i]
}

pub open spec fn in_memory(a: App, r: Row) -> bool {
    a.hidden.contains(r) || a.items.contains(r)
}

pub open spec fn memory_has(a: App, k: Key) -> bool {
    exists|r: Row| #[trigger] in_memory(a, r) && r.key == k
}

/// What may have changed since the rows in memory were read.
pub open spec fn suspects(a: App) -> Set<Key> {
    a.changed->These_0.union(a.untold)
}

pub open spec fn memory_ok(a: App) -> bool {
    a.changed is These && a.shown is Some ==> forall|r: Row| #[trigger] in_memory(a, r)
        ==> row_ok(a.world, suspects(a), a.shown->0.library, a.shown->0.fields, r)
}

/// The rows in memory are still those that the request counted on.
pub open spec fn memory_is_as_asked(a: App, l: Load) -> bool {
    a.changed is These && a.shown == Some(Shown { library: l.query.library, fields: l.fields })
}

pub open spec fn can_stay(a: App, r: Row) -> bool {
    version_of(a.world, r.key) == Some(r.version) || covers(a.untold, a.world, r.key)
}

pub open spec fn usable_ok(a: App, usable: Set<Key>) -> bool {
    &&& forall|k: Key| #[trigger] usable.contains(k) ==> memory_has(a, k)
    &&& forall|r: Row| #[trigger] in_memory(a, r) && usable.contains(r.key) ==> can_stay(a, r)
}

pub open spec fn keys_ok(a: App, keys: Seq<Key>) -> bool {
    &&& !a.written ==> keys == list_of(a)
    &&& forall|k: Key| #[trigger] keys.contains(k) ==> a.world.version.dom().contains(k) || covers(a.untold, a.world, k)
}

pub open spec fn fresh_ok(a: App, fields: Set<int>, rows: Seq<Row>) -> bool {
    rows_ok(a.world, a.untold, a.query.library, fields, rows)
}

pub open spec fn answer_ok(a: App, l: Load, answer: Answer) -> bool {
    match answer {
        Answer::Order { keys, read } => {
            &&& l.query.kind is List
            &&& memory_is_as_asked(a, l)
            &&& forall|k: Key| #[trigger] read.dom().contains(k) ==> read[k].key == k
                && row_ok(a.world, a.untold, a.query.library, l.fields, read[k])
            &&& !a.written ==> keys == list_of(a)
                && forall|k: Key| #[trigger] keys.contains(k) ==> read.dom().contains(k) || memory_has(a, k)
            &&& forall|r: Row| #[trigger] in_memory(a, r) && keys.contains(r.key) && !read.dom().contains(r.key) ==> can_stay(a, r)
        },
        Answer::First { rows, total } => {
            &&& fresh_ok(a, l.fields, rows)
            &&& rows.len() <= total
            &&& !a.written ==> total == list_of(a).len() && keys_are(rows, list_of(a).take(rows.len() as int))
        },
        Answer::Ranked { rows } => fresh_ok(a, l.fields, rows) && (!a.written ==> keys_are(rows, list_of(a))),
    }
}

pub open spec fn load_ok(a: App, l: Load) -> bool {
    &&& l.query == a.query
    &&& a.fields.subset_of(l.fields)
    &&& !(l.stage is Waits) ==> !(a.query.kind is Semantic)
    &&& match l.stage {
        Stage::Waits => true,
        Stage::Asked { known } => known is Some ==> {
            &&& memory_is_as_asked(a, l)
            &&& a.changed->These_0 == known->0.changed
            &&& forall|k: Key| #[trigger] known->0.keys.contains(k) ==> memory_has(a, k)
        },
        Stage::Kept { usable } => a.query.kind is List && memory_is_as_asked(a, l) && usable_ok(a, usable),
        Stage::Listed { usable, keys } => keys_ok(a, keys)
            && (a.query.kind is List ==> memory_is_as_asked(a, l) && usable_ok(a, usable)),
        Stage::Done { answer } => answer_ok(a, l, answer),
    }
}

pub open spec fn search_ok(a: App, s: Search) -> bool {
    &&& s.query == a.query
    &&& a.fields.subset_of(s.fields)
    &&& s.since == a.turn
    &&& match s.stage {
        SearchStage::Asked => true,
        SearchStage::Listed { keys } => keys_ok(a, keys),
        SearchStage::Done { rows } => fresh_ok(a, s.fields, rows) && (!a.written ==> keys_are(rows, list_of(a))),
    }
}

pub open spec fn end_of(items: Seq<Row>, pages: Seq<Page>, i: int) -> nat {
    if i < 0 { items.len() } else { pages[i].offset + pages[i].rows.len() }
}

pub open spec fn hydration_ok(a: App, h: Hydration) -> bool {
    &&& a.shown->0.fields.subset_of(h.fields)
    &&& h.sent == end_of(a.items, h.pages, h.pages.len() - 1)
    // Each page starts the list again or follows what is there.
    &&& forall|i: int| 0 <= i < h.pages.len() ==> {
        &&& fresh_ok(a, a.shown->0.fields, (#[trigger] h.pages[i]).rows)
        &&& h.pages[i].offset == 0 || h.pages[i].offset == end_of(a.items, h.pages, i - 1)
    }
    &&& !a.written ==> {
        let list = list_of(a);
        &&& a.total == list.len()
        &&& h.done ==> h.sent == list.len()
        &&& a.items.len() <= list.len() && keys_are(a.items, list.take(a.items.len() as int))
        &&& forall|i: int| 0 <= i < h.pages.len() ==> {
            let p = #[trigger] h.pages[i];
            p.total == list.len() && p.offset + p.rows.len() <= list.len()
                && forall|j: int| 0 <= j < p.rows.len() ==> (#[trigger] p.rows[j]).key == list[p.offset + j]
        }
    }
}

/// The rows of the last load, which is over, or of its first pages.
pub open spec fn on_screen(a: App) -> bool {
    &&& a.changed is These
    &&& a.shown is Some && a.shown->0.library == a.query.library && a.fields.subset_of(a.shown->0.fields)
    &&& a.from == a.turn
    &&& fresh_ok(a, a.shown->0.fields, a.items)
    &&& match a.hydration {
        None => !a.written ==> keys_are(a.items, list_of(a)),
        Some(h) => hydration_ok(a, h),
    }
}

pub open spec fn sound(a: App) -> bool {
    &&& is_world(a.world)
    &&& is_query(a.query)
    &&& memory_ok(a)
    &&& a.from <= a.turn
    &&& forall|t: nat| #[trigger] a.loads.dom().contains(t) ==> 1 <= t <= a.turn
    &&& forall|t: nat| #[trigger] a.searches.dom().contains(t) ==> t <= a.search_turn
    &&& a.turn == 0 ==> a.hydration is None && !search_is_running(a) && !search_is_due(a)
    &&& list_is_loading(a) ==> a.hydration is None && load_ok(a, a.loads[a.turn])
    &&& list_is_loading(a) && search_is_running(a) ==> a.loads[a.turn].stage is Waits
    &&& search_is_running(a) ==> a.hydration is None && search_ok(a, a.searches[a.search_turn])
    &&& search_is_due(a) ==> a.hydration is None
    &&& !list_is_loading(a) && !search_is_running(a) && !search_is_due(a) && a.turn > 0 ==> on_screen(a)
}

proof fn last_of_is_there(rows: Seq<Row>, k: Key)
    ensures
        last_of(rows, k) is Some ==> rows.contains(last_of(rows, k)->0) && last_of(rows, k)->0.key == k,
        last_of(rows, k) is None ==> forall|r: Row| #[trigger] rows.contains(r) ==> r.key != k,
    decreases rows.len(),
{
    if rows.len() > 0 {
        let rest = rows.drop_last();
        last_of_is_there(rest, k);
        assert(rows[rows.len() - 1] == rows.last());
        if last_of(rest, k) is Some {
            let i = choose|i: int| 0 <= i < rest.len() && rest[i] == last_of(rest, k)->0;
            assert(rows[i] == rest[i]);
        }
        assert forall|r: Row| #[trigger] rows.contains(r) implies r == rows.last() || rest.contains(r) by {
            let i = choose|i: int| 0 <= i < rows.len() && rows[i] == r;
            if i < rest.len() {
                assert(rest[i] == r);
            }
        }
    }
}

proof fn in_order_is_in_order(keys: Seq<Key>, known: Seq<Row>, read: Map<Key, Row>)
    requires
        forall|k: Key| #[trigger] read.dom().contains(k) ==> read[k].key == k,
    ensures
        forall|r: Row| #[trigger] in_order(keys, known, read).contains(r) ==> keys.contains(r.key) && chosen(known, read, r.key) == Some(r),
        (forall|k: Key| #[trigger] keys.contains(k) ==> chosen(known, read, k) is Some) ==> keys_are(in_order(keys, known, read), keys),
    decreases keys.len(),
{
    if keys.len() > 0 {
        let rest = keys.drop_last();
        let k = keys.last();
        let before = in_order(rest, known, read);
        let now = in_order(keys, known, read);
        in_order_is_in_order(rest, known, read);
        last_of_is_there(known, k);
        assert(keys[keys.len() - 1] == k);
        assert forall|x: Key| #[trigger] rest.contains(x) implies keys.contains(x) by {
            let i = choose|i: int| 0 <= i < rest.len() && rest[i] == x;
            assert(keys[i] == x);
        }
        assert forall|r: Row| #[trigger] now.contains(r) implies keys.contains(r.key) && chosen(known, read, r.key) == Some(r) by {
            let i = choose|i: int| 0 <= i < now.len() && now[i] == r;
            if i < before.len() {
                assert(before[i] == r);
                assert(before.contains(r));
            }
        }
        if forall|x: Key| #[trigger] keys.contains(x) ==> chosen(known, read, x) is Some {
            assert(keys.contains(k));
            assert(now == before.push(chosen(known, read, k)->0));
        }
    }
}

proof fn memory_is_both(a: App)
    ensures
        forall|r: Row| #[trigger] memory(a).contains(r) <==> in_memory(a, r),
{
    let m = memory(a);
    assert forall|r: Row| #[trigger] m.contains(r) <==> in_memory(a, r) by {
        if m.contains(r) {
            let i = choose|i: int| 0 <= i < m.len() && m[i] == r;
            if i < a.hidden.len() { assert(a.hidden[i] == r); } else { assert(a.items[i - a.hidden.len()] == r); }
        }
        if a.hidden.contains(r) {
            let i = choose|i: int| 0 <= i < a.hidden.len() && a.hidden[i] == r;
            assert(m[i] == r);
        }
        if a.items.contains(r) {
            let i = choose|i: int| 0 <= i < a.items.len() && a.items[i] == r;
            assert(m[a.hidden.len() + i] == r);
        }
    }
}

proof fn kept_by_filter(rows: Seq<Row>, keep: spec_fn(Row) -> bool)
    ensures
        forall|r: Row| #[trigger] rows.filter(keep).contains(r) ==> rows.contains(r) && keep(r),
    decreases rows.len(),
{
    reveal(Seq::filter);
    if rows.len() > 0 {
        let rest = rows.drop_last();
        let (kept, before) = (rows.filter(keep), rest.filter(keep));
        kept_by_filter(rest, keep);
        assert(rows.contains(rows[rows.len() - 1]));
        assert forall|r: Row| #[trigger] kept.contains(r) implies rows.contains(r) && keep(r) by {
            let i = choose|i: int| 0 <= i < kept.len() && kept[i] == r;
            if i < before.len() {
                assert(before[i] == r && before.contains(r));
                let j = choose|j: int| 0 <= j < rest.len() && rest[j] == r;
                assert(rows[j] == r);
            }
        }
    }
}

/// What `keys` covers before a write, `keys` and the keys of the write cover after it.
proof fn covered_after_a_write(w: World, t: World, touched: Set<Key>, keys: Set<Key>)
    requires
        is_write(w, t, touched),
    ensures
        forall|k: Key| covers(keys, w, k) ==> #[trigger] covers(keys.union(touched), t, k),
        forall|k: Key| version_of(t, k) != version_of(w, k) ==> #[trigger] covers(keys.union(touched), t, k),
{
    let all = keys.union(touched);
    assert forall|k: Key| covers(keys, w, k) implies #[trigger] covers(all, t, k) by {
        if !keys.contains(k) {
            let x = choose|x: Key| keys.contains(x) && #[trigger] parent_of(w, x) == Some(k);
            if parent_of(t, x) == parent_of(w, x) {
                assert(all.contains(x) && parent_of(t, x) == Some(k));
            } else {
                assert(touched.contains(k));
            }
        }
    }
    assert forall|k: Key| version_of(t, k) != version_of(w, k) implies #[trigger] covers(all, t, k) by {
        assert(covers(touched, t, k));
        if !touched.contains(k) {
            let x = choose|x: Key| touched.contains(x) && #[trigger] parent_of(t, x) == Some(k);
            assert(all.contains(x) && parent_of(t, x) == Some(k));
        }
    }
}

proof fn more_keys_cover_more(w: World, fewer: Set<Key>, more: Set<Key>)
    requires
        fewer.subset_of(more),
    ensures
        forall|k: Key| covers(fewer, w, k) ==> #[trigger] covers(more, w, k),
{
    assert forall|k: Key| covers(fewer, w, k) implies #[trigger] covers(more, w, k) by {
        if !fewer.contains(k) {
            let x = choose|x: Key| fewer.contains(x) && #[trigger] parent_of(w, x) == Some(k);
            assert(more.contains(x) && parent_of(w, x) == Some(k));
        }
    }
}

proof fn sound_after_write(a: App, world: World, touched: Set<Key>)
    requires
        sound(a),
        is_write(a.world, world, touched),
    ensures
        sound(after(real(), a, Event::Write { world, touched })),
{
    let b = after(real(), a, Event::Write { world, touched });
    covered_after_a_write(a.world, world, touched, a.untold);
    assert forall|k: Key| #[trigger] a.world.version.dom().contains(k) implies world.version.dom().contains(k) || covers(b.untold, world, k) by {
        assert(version_of(a.world, k) is Some);
        if version_of(world, k) != version_of(a.world, k) {
            assert(covers(a.untold.union(touched), world, k));
        }
    }
    if a.changed is These {
        covered_after_a_write(a.world, world, touched, suspects(a));
        assert(suspects(b) =~= suspects(a).union(touched));
    }
    assert(forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r));
    assert(forall|k: Key| #[trigger] memory_has(a, k) ==> memory_has(b, k)) by {
        assert forall|k: Key| #[trigger] memory_has(a, k) implies memory_has(b, k) by {
            let r = choose|r: Row| #[trigger] in_memory(a, r) && r.key == k;
            assert(in_memory(b, r));
        }
    }
    assert(list_is_loading(b) == list_is_loading(a) && search_is_running(b) == search_is_running(a));
}

/// The request for a list finds the rows in memory as `memory_ok` says.
proof fn sound_when_built(a: App, turn: nat)
    requires
        is_world(a.world),
        is_query(a.query),
        memory_ok(a),
        a.hydration is None,
        a.turn == turn >= 1,
        a.from <= a.turn,
        !(a.query.kind is Semantic),
        forall|t: nat| #[trigger] a.loads.dom().contains(t) ==> 1 <= t <= a.turn,
        forall|t: nat| #[trigger] a.searches.dom().contains(t) ==> t <= a.search_turn,
    ensures
        sound(built(real(), a, turn)),
{
    let b = built(real(), a, turn);
    let known = known_rows(real(), a);
    if known is Some {
        memory_is_both(a);
        let keys = memory(a).map_values(|r: Row| r.key);
        assert forall|k: Key| #[trigger] known->0.keys.contains(k) implies memory_has(b, k) by {
            assert(keys.contains(k));
            let i = choose|i: int| 0 <= i < keys.len() && keys[i] == k;
            assert(memory(a).contains(memory(a)[i]));
            assert(in_memory(b, memory(a)[i]));
        }
    }
    assert(forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r));
}

proof fn sound_after_begin(a: App, e: Event)
    requires
        sound(a),
        e is Begin,
        is_allowed(a, e),
    ensures
        sound(after(real(), a, e)),
{
    if let Event::Begin { news, query, fields, gone, clear, later, again } = e {
        kept_by_filter(a.items, |r: Row| !gone.contains(r.key));
        // The same as `b` in `begun`.
        let b = App { loads: a.loads, search_turn: a.search_turn, searches: a.searches, search_waits: a.search_waits,
            ..begun(real(), a, Event::Begin { news, query: Query { kind: Kind::Semantic, searching: true, ..query }, fields, gone, clear, later: false, again: false }) };
        let b = App { query, ..b };
        assert(b.changed is These ==> a.changed is These && news is These);
        if b.changed is These {
            assert(suspects(a).subset_of(suspects(b)));
            more_keys_cover_more(a.world, suspects(a), suspects(b));
        }
        assert forall|r: Row| #[trigger] in_memory(b, r) implies in_memory(a, r) by {
            if clear { assert(b.items.len() == 0); }
        }
        assert(memory_ok(b));
        let c = after(real(), a, e);
        if later {
            assert(forall|r: Row| #[trigger] in_memory(c, r) <==> in_memory(b, r));
            assert(!c.searches.dom().contains(c.search_turn));
        } else if !(query.kind is Semantic) {
            sound_when_built(b, b.turn);
            assert(c == built(real(), b, b.turn));
        } else {
            assert(forall|r: Row| #[trigger] in_memory(c, r) <==> in_memory(b, r));
            assert(!c.loads.dom().contains(c.turn));
        }
    }
}

proof fn rows_read_are_right(a: App, q: Query, keys: Seq<Key>, usable: Set<Key>, fields: Set<int>)
    requires
        q.library == a.query.library,
    ensures
        ({
            let read = rows_but(a.world, keys, usable, q, fields);
            &&& forall|k: Key| #[trigger] read.dom().contains(k) <==> keys.contains(k) && a.world.version.dom().contains(k) && !usable.contains(k)
            &&& forall|k: Key| #[trigger] read.dom().contains(k) ==> read[k].key == k && row_ok(a.world, a.untold, a.query.library, fields, read[k])
        }),
{
    let read = rows_but(a.world, keys, usable, q, fields);
    assert forall|k: Key| #[trigger] read.dom().contains(k) <==> keys.contains(k) && a.world.version.dom().contains(k) && !usable.contains(k) by {
        assert(keys.to_set().contains(k) <==> keys.contains(k));
    }
}

/// Results of a full-text or semantic search: the hits, and then their rows.
proof fn ranked_rows_are_right(a: App, keys: Seq<Key>, fields: Set<int>)
    requires
        is_world(a.world),
        keys_ok(a, keys),
    ensures
        ({
            let rows = in_order(keys, Seq::empty(), rows_but(a.world, keys, Set::empty(), a.query, fields));
            fresh_ok(a, fields, rows) && (!a.written ==> keys_are(rows, list_of(a)))
        }),
{
    let read = rows_but(a.world, keys, Set::empty(), a.query, fields);
    rows_read_are_right(a, a.query, keys, Set::empty(), fields);
    in_order_is_in_order(keys, Seq::empty(), read);
    let rows = in_order(keys, Seq::empty(), read);
    assert forall|r: Row| #[trigger] rows.contains(r) implies row_ok(a.world, a.untold, a.query.library, fields, r) by {
        assert(chosen(Seq::empty(), read, r.key) == Some(r));
        assert(read.dom().contains(r.key));
    }
    if !a.written {
        assert forall|k: Key| #[trigger] keys.contains(k) implies chosen(Seq::empty(), read, k) is Some by {
            let i = choose|i: int| 0 <= i < keys.len() && keys[i] == k;
            assert(a.world.version.dom().contains((a.world.lists)(a.query)[i]));
            assert(read.dom().contains(k));
        }
    }
}

proof fn sound_after_reading(a: App, turn: nat, e: Event)
    requires
        sound(a),
        a.loads.dom().contains(turn),
        e is ReadParents || e is ReadKeys || e is ReadRows || e is ReadFirst,
    ensures
        sound(load_after(real(), a, turn, e)),
{
    let b = load_after(real(), a, turn, e);
    let (l, m) = (a.loads[turn], b.loads[turn]);
    assert(forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r));
    assert(forall|t: nat| t != turn && #[trigger] b.loads.dom().contains(t) ==> b.loads[t] == a.loads[t]);
    assert forall|k: Key| #[trigger] memory_has(a, k) implies memory_has(b, k) by {
        let r = choose|r: Row| #[trigger] in_memory(a, r) && r.key == k;
        assert(in_memory(b, r));
    }
    if turn == a.turn && b != a {
        assert(load_ok(a, l));
        match (e, l.stage) {
            (Event::ReadParents { .. }, Stage::Asked { known: Some(known) }) => {
                let usable = m.stage->Kept_usable;
                assert forall|r: Row| #[trigger] in_memory(b, r) && usable.contains(r.key) implies can_stay(b, r) by {
                    assert(in_memory(a, r));
                    let all = suspects(a);
                    if !(version_of(a.world, r.key) == Some(r.version)) {
                        assert(covers(all, a.world, r.key));
                        if !all.contains(r.key) {
                            let x = choose|x: Key| all.contains(x) && #[trigger] parent_of(a.world, x) == Some(r.key);
                            assert(a.untold.contains(x));
                        }
                    }
                }
            },
            (Event::ReadKeys { .. }, _) => {
                let keys = m.stage->Listed_keys;
                assert forall|k: Key| #[trigger] keys.contains(k) implies a.world.version.dom().contains(k) by {
                    let i = choose|i: int| 0 <= i < keys.len() && keys[i] == k;
                    assert(a.world.version.dom().contains((a.world.lists)(l.query)[i]));
                }
            },
            (Event::ReadRows { .. }, Stage::Listed { usable, keys }) => {
                if l.query.kind is List {
                    let read = rows_but(a.world, keys, usable, l.query, l.fields);
                    rows_read_are_right(a, l.query, keys, usable, l.fields);
                    assert forall|r: Row| #[trigger] in_memory(b, r) && keys.contains(r.key) && !read.dom().contains(r.key) implies can_stay(b, r) by {
                        assert(in_memory(a, r));
                    }
                    if !a.written {
                        assert forall|k: Key| #[trigger] keys.contains(k) implies read.dom().contains(k) || memory_has(b, k) by {
                            let i = choose|i: int| 0 <= i < keys.len() && keys[i] == k;
                            assert(a.world.version.dom().contains((a.world.lists)(a.query)[i]));
                        }
                    }
                } else {
                    ranked_rows_are_right(a, keys, l.fields);
                }
            },
            (Event::ReadFirst { n, .. }, _) => {
                page_is_right(a, l.fields, 0, n);
            },
            _ => {},
        }
    }
}

proof fn page_is_right(a: App, fields: Set<int>, from: nat, n: nat)
    requires
        is_world(a.world),
        from + n <= list_of(a).len(),
    ensures
        fresh_ok(a, fields, page_of(a.world, a.query, fields, from, n)),
{
    let rows = page_of(a.world, a.query, fields, from, n);
    assert forall|r: Row| #[trigger] rows.contains(r) implies row_ok(a.world, a.untold, a.query.library, fields, r) by {
        let i = choose|i: int| 0 <= i < rows.len() && rows[i] == r;
        assert(a.world.version.dom().contains((a.world.lists)(a.query)[from + i]));
    }
}

proof fn sound_after_ranked(a: App, rows: Seq<Row>, fields: Set<int>)
    requires
        is_world(a.world) && is_query(a.query) && memory_ok(a) && a.turn > 0 && a.hydration is None,
        forall|t: nat| #[trigger] a.loads.dom().contains(t) ==> 1 <= t <= a.turn,
        forall|t: nat| #[trigger] a.searches.dom().contains(t) ==> t <= a.search_turn,
        list_is_loading(a) ==> load_ok(a, a.loads[a.turn]) && a.loads[a.turn].stage is Waits,
        !search_is_running(a),
        a.fields.subset_of(fields),
        fresh_ok(a, fields, rows),
        !a.written ==> keys_are(rows, list_of(a)),
    ensures
        sound(show_ranked_rows(real(), a, rows, a.turn)),
{
    let b = show_ranked_rows(real(), a, rows, a.turn);
    more_keys_cover_more(a.world, a.untold, suspects(b));
    assert forall|r: Row| #[trigger] in_memory(b, r) implies row_ok(b.world, suspects(b), b.query.library, b.fields, r) by {
        if b.hidden.contains(r) {
            assert(in_memory(a, r));
        }
    }
}

proof fn sound_after_finish(a: App, turn: nat)
    requires
        sound(a),
        a.loads.dom().contains(turn),
    ensures
        sound(load_after(real(), a, turn, Event::Finish { turn })),
{
    let l = a.loads[turn];
    let b = App { loads: a.loads.remove(turn), ..a };
    let c = load_after(real(), a, turn, Event::Finish { turn });
    assert(forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r));
    if turn != a.turn {
        if l.stage is Done {
            sound_without_a_load(a, turn);
        }
    } else if l.stage is Done {
        match l.stage->answer {
            Answer::Ranked { rows } => sound_after_ranked(b, rows, l.fields),
            Answer::First { rows, total } => {
                if rows.len() == total && !a.written {
                    assert(list_of(a).take(rows.len() as int) =~= list_of(a));
                }
                more_keys_cover_more(a.world, a.untold, suspects(c));
            },
            Answer::Order { keys, read } => {
                let known = memory(b);
                memory_is_both(b);
                in_order_is_in_order(keys, known, read);
                assert forall|r: Row| #[trigger] c.items.contains(r) implies row_ok(a.world, a.untold, a.query.library, l.fields, r) by {
                    last_of_is_there(known, r.key);
                    if !read.dom().contains(r.key) {
                        assert(in_memory(a, r));
                    }
                }
                if !a.written {
                    assert forall|k: Key| #[trigger] keys.contains(k) implies chosen(known, read, k) is Some by {
                        last_of_is_there(known, k);
                        if !read.dom().contains(k) {
                            let r = choose|r: Row| #[trigger] in_memory(a, r) && r.key == k;
                            assert(known.contains(r));
                        }
                    }
                }
                kept_by_filter(known, |r: Row| !keys.contains(r.key));
                more_keys_cover_more(a.world, a.untold, suspects(c));
                assert forall|r: Row| #[trigger] in_memory(c, r) implies row_ok(c.world, suspects(c), c.query.library, c.fields, r) by {
                    if c.hidden.contains(r) {
                        assert(in_memory(a, r));
                    }
                }
            },
        }
    }
}

/// An outdated load can go, whatever it read.
proof fn sound_without_a_load(a: App, turn: nat)
    requires
        sound(a),
        turn != a.turn,
    ensures
        sound(App { loads: a.loads.remove(turn), ..a }),
{
    let b = App { loads: a.loads.remove(turn), ..a };
    assert(forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r));
    same_memory(a, b);
}

proof fn same_memory(a: App, b: App)
    requires
        a.items == b.items && a.hidden == b.hidden,
    ensures
        forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r),
        forall|k: Key| #[trigger] memory_has(b, k) <==> memory_has(a, k),
{
    assert(forall|r: Row| #[trigger] in_memory(b, r) <==> in_memory(a, r));
    assert forall|k: Key| #[trigger] memory_has(b, k) <==> memory_has(a, k) by {
        if memory_has(a, k) {
            let r = choose|r: Row| #[trigger] in_memory(a, r) && r.key == k;
            assert(in_memory(b, r));
        }
        if memory_has(b, k) {
            let r = choose|r: Row| #[trigger] in_memory(b, r) && r.key == k;
            assert(in_memory(a, r));
        }
    }
}

proof fn sound_after_start(a: App, turn: nat)
    requires
        sound(a),
        a.loads.dom().contains(turn),
    ensures
        sound(load_after(real(), a, turn, Event::Start { turn })),
{
    let b = App { loads: a.loads.remove(turn), ..a };
    let c = load_after(real(), a, turn, Event::Start { turn });
    same_memory(a, b);
    same_memory(a, c);
    if a.loads[turn].stage is Waits {
        if turn != a.turn {
            sound_without_a_load(a, turn);
        } else if !(a.query.kind is Semantic) {
            sound_when_built(a, turn);
        }
    }
}

proof fn sound_after_search(a: App, turn: nat, e: Event)
    requires
        sound(a),
        a.searches.dom().contains(turn),
        e is SearchKeys || e is SearchRows || e is SearchFinish,
    ensures
        sound(search_after(real(), a, turn, e)),
{
    let s = a.searches[turn];
    let b = search_after(real(), a, turn, e);
    if b != a && !(e is SearchFinish) {
        same_memory(a, b);
        if turn == a.search_turn && a.query.kind is Semantic {
            match (e, s.stage) {
                (Event::SearchKeys { .. }, _) => {
                    let keys = list_of(a);
                    assert forall|k: Key| #[trigger] keys.contains(k) implies a.world.version.dom().contains(k) by {
                        let i = choose|i: int| 0 <= i < keys.len() && keys[i] == k;
                        assert(a.world.version.dom().contains((a.world.lists)(a.query)[i]));
                    }
                },
                (_, SearchStage::Listed { keys }) => ranked_rows_are_right(a, keys, s.fields),
                _ => {},
            }
        }
    } else if s.stage is Done && e is SearchFinish {
        let c = App { searches: a.searches.remove(turn), ..a };
        same_memory(a, c);
        if turn == a.search_turn && a.query.kind is Semantic {
            sound_after_ranked(c, s.stage->rows, s.fields);
        }
    }
}

proof fn sound_after_hydration(a: App, e: Event)
    requires
        sound(a),
        a.hydration is Some,
        e is ReadPage || e is ShowPage || e is HydrationEnds,
    ensures
        sound(hydration_after(a, a.hydration->0, e)),
{
    let h = a.hydration->0;
    let b = hydration_after(a, h, e);
    let list = list_of(a);
    assert(on_screen(a));
    match e {
        Event::ReadPage { n, restart } => {
            same_memory(a, b);
            if b != a {
                let g = b.hydration->0;
                let offset = if restart { 0 } else { h.sent };
                page_is_right(a, h.fields, offset, n);
                assert forall|i: int| 0 <= i < g.pages.len() implies {
                    &&& fresh_ok(b, b.shown->0.fields, (#[trigger] g.pages[i]).rows)
                    &&& g.pages[i].offset == 0 || g.pages[i].offset == end_of(b.items, g.pages, i - 1)
                } by {
                    if i < h.pages.len() {
                        assert(g.pages[i] == h.pages[i]);
                    }
                    if i > 0 {
                        assert(g.pages[i - 1] == h.pages[i - 1]);
                    }
                }
            }
        },
        Event::ShowPage => if h.pages.len() > 0 {
            let p = h.pages[0];
            let g = b.hydration->0;
            assert(p.offset == 0 || p.offset == end_of(a.items, h.pages, -1));
            assert(b.items =~= if p.offset == 0 { p.rows } else { a.items + p.rows });
            assert(b.items.len() == p.offset + p.rows.len());
            assert forall|r: Row| #[trigger] b.items.contains(r) implies a.items.contains(r) || p.rows.contains(r) by {
                let i = choose|i: int| 0 <= i < b.items.len() && b.items[i] == r;
                if p.offset == 0 { assert(p.rows[i] == r); }
                else if i < a.items.len() { assert(a.items[i] == r); }
                else { assert(p.rows[i - a.items.len()] == r); }
            }
            assert(fresh_ok(b, b.shown->0.fields, b.items));
            more_keys_cover_more(a.world, a.untold, suspects(a));
            assert forall|r: Row| #[trigger] in_memory(b, r) implies row_ok(b.world, suspects(b), b.shown->0.library, b.shown->0.fields, r) by {
                if b.hidden.contains(r) { assert(in_memory(a, r)); }
            }
            assert forall|i: int| 0 <= i < g.pages.len() implies {
                &&& fresh_ok(b, b.shown->0.fields, (#[trigger] g.pages[i]).rows)
                &&& g.pages[i].offset == 0 || g.pages[i].offset == end_of(b.items, g.pages, i - 1)
            } by {
                assert(g.pages[i] == h.pages[i + 1]);
                if i > 0 { assert(g.pages[i - 1] == h.pages[i]); }
            }
            if !a.written {
                assert forall|i: int| 0 <= i < b.items.len() implies (#[trigger] b.items[i]).key == list[i] by {
                    if i >= p.offset { assert(p.rows[i - p.offset].key == list[p.offset + (i - p.offset)]); }
                    else { assert(a.items[i].key == list.take(a.items.len() as int)[i]); }
                }
                assert forall|i: int| 0 <= i < g.pages.len() implies {
                    let p = #[trigger] g.pages[i];
                    p.total == list.len() && p.offset + p.rows.len() <= list.len()
                        && forall|j: int| 0 <= j < p.rows.len() ==> (#[trigger] p.rows[j]).key == list[p.offset + j]
                } by {
                    assert(g.pages[i] == h.pages[i + 1]);
                }
            }
        },
        _ => {
            same_memory(a, b);
            if h.done && h.pages.len() == 0 && !a.written {
                assert(list.take(a.items.len() as int) =~= list);
            }
        },
    }
}

pub proof fn sound_after(a: App, e: Event)
    requires
        sound(a),
        is_allowed(a, e),
    ensures
        sound(after(real(), a, e)),
{
    let b = after(real(), a, e);
    match e {
        Event::Write { world, touched } => sound_after_write(a, world, touched),
        Event::Begin { .. } => sound_after_begin(a, e),
        Event::DropFields { .. } => {
            same_memory(a, b);
            if list_is_loading(a) { assert(load_ok(b, a.loads[a.turn])); }
        },
        Event::Start { turn } => if a.loads.dom().contains(turn) { sound_after_start(a, turn) },
        Event::ReadParents { turn } | Event::ReadKeys { turn } | Event::ReadRows { turn } | Event::ReadFirst { turn, .. } =>
            if a.loads.dom().contains(turn) { sound_after_reading(a, turn, e) },
        Event::Finish { turn } => if a.loads.dom().contains(turn) { sound_after_finish(a, turn) },
        Event::SearchKeys { turn } | Event::SearchRows { turn } | Event::SearchFinish { turn } =>
            if a.searches.dom().contains(turn) { sound_after_search(a, turn, e) },
        Event::ReadPage { .. } | Event::ShowPage | Event::HydrationEnds =>
            if a.hydration is Some { sound_after_hydration(a, e) },
        Event::Look => same_memory(a, b),
        Event::OnlyTell { .. } => {},
    }
}

pub proof fn sound_for_ever(a: App, events: Seq<Event>)
    requires
        sound(a),
        all_allowed(a, events),
    ensures
        sound(history(real(), a, events)),
    decreases events.len(),
{
    if events.len() > 0 {
        sound_for_ever(a, events.drop_last());
        sound_after(history(real(), a, events.drop_last()), events.last());
    }
}

// ============================================================================
// D. The claims
// ============================================================================

/// D1. An outdated result changes nothing on screen: not one of an older list load, not one of
/// an older semantic search, and neither replaces a newer one of the other kind. What does
/// reach the screen is what was asked for last.
pub proof fn an_outdated_result_never_replaces_a_newer_one(a: App, turn: nat)
    requires
        sound(a),
    ensures
        ({
            let b = after(real(), a, Event::Finish { turn });
            let c = after(real(), a, Event::SearchFinish { turn });
            &&& b.items != a.items || b.from != a.from ==> turn == a.turn && b.from == a.turn
            &&& c.items != a.items || c.from != a.from ==> turn == a.search_turn && c.from == a.turn
            &&& b.from >= a.from && c.from >= a.from
        }),
{
}

/// D1, the other half: a list load and a semantic search that may both still be shown never run
/// at the same time. Only a typed search can wait for the pause next to a semantic one.
pub proof fn one_result_is_awaited(a: App)
    requires
        sound(a),
    ensures
        list_is_loading(a) && search_is_running(a) ==> a.loads[a.turn].stage is Waits,
        list_is_loading(a) || search_is_running(a) ==> a.hydration is None,
{
}

/// D2. Whatever was written, searched and sorted, and in whatever order the loads ended: when
/// nothing is pending and the list was told of each write, it is what the library says.
pub proof fn the_list_is_what_the_library_says(world: World, query: Query, fields: Set<int>, events: Seq<Event>)
    requires
        is_world(world),
        is_query(query),
        all_allowed(zinc_starts(world, query, fields), events),
    ensures
        ({
            let a = history(real(), zinc_starts(world, query, fields), events);
            a.turn > 0 && nothing_pending(a) && all_told(a) ==> is_right(a)
        }),
{
    sound_at_the_start(world, query, fields);
    sound_for_ever(zinc_starts(world, query, fields), events);
    let a = history(real(), zinc_starts(world, query, fields), events);
    if a.turn > 0 && nothing_pending(a) && all_told(a) {
        right_when_settled(a);
    }
}

proof fn sound_at_the_start(world: World, query: Query, fields: Set<int>)
    requires
        is_world(world),
        is_query(query),
    ensures
        sound(zinc_starts(world, query, fields)),
{
}

pub proof fn right_when_settled(a: App)
    requires
        sound(a),
        a.turn > 0,
        nothing_pending(a),
        all_told(a),
    ensures
        is_right(a),
{
    assert forall|i: int| 0 <= i < a.items.len() implies (#[trigger] a.items[i]).key == list_of(a)[i] && is_row_now(a, a.items[i]) by {
        assert(a.items.contains(a.items[i]));
    }
}

/// D2 while the list does not know of a write yet: only rows that this write touched are old.
pub proof fn only_untold_rows_are_old(a: App, i: int)
    requires
        sound(a),
        a.turn > 0,
        nothing_pending(a),
        0 <= i < a.items.len(),
        !covers(a.untold, a.world, a.items[i].key),
    ensures
        is_row_now(a, a.items[i]),
{
    assert(a.items.contains(a.items[i]));
}

pub open spec fn lack(rows: Seq<Row>, k: Key) -> bool {
    forall|r: Row| #[trigger] rows.contains(r) ==> r.key != k
}

/// Neither the list nor anything that can still reach it has `k`. The hidden rows may have it.
pub open spec fn is_away(a: App, k: Key) -> bool {
    &&& lack(a.items, k)
    &&& list_is_loading(a) ==> match a.loads[a.turn].stage {
        Stage::Listed { keys, .. } => !keys.contains(k),
        Stage::Done { answer: Answer::Order { keys, .. } } => !keys.contains(k),
        Stage::Done { answer: Answer::First { rows, .. } } => lack(rows, k),
        Stage::Done { answer: Answer::Ranked { rows } } => lack(rows, k),
        _ => true,
    }
    &&& search_is_running(a) ==> match a.searches[a.search_turn].stage {
        SearchStage::Listed { keys } => !keys.contains(k),
        SearchStage::Done { rows } => lack(rows, k),
        _ => true,
    }
    &&& a.hydration is Some ==> forall|i: int| 0 <= i < a.hydration->0.pages.len() ==> lack((#[trigger] a.hydration->0.pages[i]).rows, k)
}

/// At no time after `a` does the library list `k` for what the list shows then.
pub open spec fn is_never_listed(a: App, events: Seq<Event>, k: Key) -> bool
    decreases events.len(),
{
    &&& !list_of(history(real(), a, events)).contains(k)
    &&& events.len() > 0 ==> is_never_listed(a, events.drop_last(), k)
}

proof fn a_page_lacks(a: App, fields: Set<int>, from: nat, n: nat, k: Key)
    requires
        !list_of(a).contains(k),
        from + n <= list_of(a).len(),
    ensures
        lack(page_of(a.world, a.query, fields, from, n), k),
{
    let rows = page_of(a.world, a.query, fields, from, n);
    assert forall|r: Row| #[trigger] rows.contains(r) implies r.key != k by {
        let i = choose|i: int| 0 <= i < rows.len() && rows[i] == r;
        assert(list_of(a).contains(list_of(a)[from + i]));
    }
}

proof fn away_after(a: App, e: Event, k: Key)
    requires
        sound(a),
        is_allowed(a, e),
        is_away(a, k),
        !list_of(a).contains(k),
    ensures
        is_away(after(real(), a, e), k),
{
    let b = after(real(), a, e);
    let w = a.world;
    match e {
        Event::Begin { gone, .. } => {
            kept_by_filter(a.items, |r: Row| !gone.contains(r.key));
        },
        Event::ReadRows { turn } => if a.loads.dom().contains(turn) {
            let l = a.loads[turn];
            if let Stage::Listed { usable, keys } = l.stage {
                rows_read_are_right(App { query: l.query, ..a }, l.query, keys, Set::empty(), l.fields);
                in_order_is_in_order(keys, Seq::empty(), rows_but(w, keys, Set::empty(), l.query, l.fields));
            }
        },
        Event::ReadFirst { turn, n } => if a.loads.dom().contains(turn) && turn == a.turn && n <= list_of(a).len() {
            a_page_lacks(a, a.loads[turn].fields, 0, n, k);
        },
        Event::Finish { turn } => if a.loads.dom().contains(turn) {
            if let Stage::Done { answer: Answer::Order { keys, read } } = a.loads[turn].stage {
                if turn == a.turn {
                    in_order_is_in_order(keys, memory(App { hydration: None, loads: a.loads.remove(turn), ..a }), read);
                }
            }
        },
        Event::SearchRows { turn } => if a.searches.dom().contains(turn) {
            let s = a.searches[turn];
            if let SearchStage::Listed { keys } = s.stage {
                rows_read_are_right(App { query: s.query, ..a }, s.query, keys, Set::empty(), s.fields);
                in_order_is_in_order(keys, Seq::empty(), rows_but(w, keys, Set::empty(), s.query, s.fields));
            }
        },
        Event::ReadPage { n, restart } => if a.hydration is Some {
            let h = a.hydration->0;
            let offset = if restart { 0 } else { h.sent };
            if b != a {
                a_page_lacks(a, h.fields, offset, n, k);
                assert forall|i: int| 0 <= i < b.hydration->0.pages.len() implies lack((#[trigger] b.hydration->0.pages[i]).rows, k) by {
                    if i < h.pages.len() { assert(b.hydration->0.pages[i] == h.pages[i]); }
                }
            }
        },
        Event::ShowPage => if a.hydration is Some && a.hydration->0.pages.len() > 0 {
            let h = a.hydration->0;
            let p = h.pages[0];
            assert(lack(p.rows, k));
            assert forall|r: Row| #[trigger] b.items.contains(r) implies r.key != k by {
                let i = choose|i: int| 0 <= i < b.items.len() && b.items[i] == r;
                if p.offset == 0 { assert(p.rows.contains(p.rows[i])); }
                else if p.offset == a.items.len() {
                    if i < a.items.len() { assert(a.items.contains(a.items[i])); }
                    else { assert(p.rows.contains(p.rows[i - a.items.len()])); }
                }
            }
            assert forall|i: int| 0 <= i < b.hydration->0.pages.len() implies lack((#[trigger] b.hydration->0.pages[i]).rows, k) by {
                if p.offset == 0 || p.offset == a.items.len() { assert(b.hydration->0.pages[i] == h.pages[i + 1]); }
            }
        },
        _ => {},
    }
}

/// D3. A deleted paper does not come back. `begin` is the load after the delete, which also hides
/// the paper. From then on it is never in the list, also not for a moment, while the library
/// does not list it again. `a` is any state, with any loads that read the paper before.
pub proof fn a_deleted_paper_does_not_come_back(a: App, begin: Event, events: Seq<Event>, k: Key)
    requires
        sound(a),
        begin is Begin,
        begin->gone.contains(k),
        is_allowed(a, begin),
        all_allowed(after(real(), a, begin), events),
        is_never_listed(after(real(), a, begin), events, k),
    ensures
        lack(history(real(), after(real(), a, begin), events).items, k),
        is_away(history(real(), after(real(), a, begin), events), k),
    decreases events.len(),
{
    let b = after(real(), a, begin);
    sound_after(a, begin);
    if events.len() == 0 {
        let gone = begin->gone;
        kept_by_filter(a.items, |r: Row| !gone.contains(r.key));
    } else {
        let rest = events.drop_last();
        a_deleted_paper_does_not_come_back(a, begin, rest, k);
        sound_for_ever(b, rest);
        reveal_with_fuel(is_never_listed, 2);
        away_after(history(real(), b, rest), events.last(), k);
    }
}

/// D3, the other half: when the delete is undone and the list is told, the paper is there again,
/// as it is now.
pub proof fn an_undone_delete_comes_back(a: App, k: Key)
    requires
        sound(a),
        a.turn > 0,
        nothing_pending(a),
        all_told(a),
        list_of(a).contains(k),
    ensures
        exists|i: int| 0 <= i < a.items.len() && (#[trigger] a.items[i]).key == k && is_row_now(a, a.items[i]),
{
    right_when_settled(a);
    let i = choose|i: int| 0 <= i < list_of(a).len() && list_of(a)[i] == k;
    assert(a.items[i].key == k);
}

/// D4. Rows are kept only when they were read for this library, with the fields that the list shows,
/// and when it is known what changed.
pub proof fn kept_rows_fit(a: App, r: Row)
    requires
        sound(a),
        known_rows(real(), a) is Some,
        in_memory(a, r),
    ensures
        a.changed is These,
        row_ok(a.world, suspects(a), a.query.library, a.fields, r),
{
}

/// D4 for a load on its way: what it puts on screen has all that, also when a column was switched off
/// meanwhile.
pub proof fn what_a_load_shows_fits(a: App, r: Row)
    requires
        sound(a),
        list_is_loading(a),
        a.loads[a.turn].stage is Done,
        after(real(), a, Event::Finish { turn: a.turn }).items.contains(r),
    ensures
        row_ok(a.world, a.untold, a.query.library, a.fields, r),
{
    sound_after(a, Event::Finish { turn: a.turn });
}

/// D4. After an unknown change, or for other fields or another library, the next load keeps no row.
pub proof fn then_every_row_is_read_again(a: App, begin: Event)
    requires
        sound(a),
        begin is Begin,
        begin->query.kind is List,
        begin->news is Any || a.changed is Any || a.shown is None
            || a.shown->0.library != begin->query.library || a.shown->0.fields != begin->fields,
    ensures
        ({
            let b = after(real(), a, begin);
            let c = after(real(), b, Event::Start { turn: b.turn });
            c.loads[c.turn].stage == (Stage::Asked { known: None })
        }),
{
}

/// The thread of the hydration is never out of step with the list: what would take an item out of
/// the list also ends the thread. So the branch `out_of_step` of `drain_bg_hydration` is not reached.
pub proof fn pages_always_follow(a: App)
    requires
        sound(a),
        a.hydration is Some,
        a.hydration->0.pages.len() > 0,
    ensures
        a.hydration->0.pages[0].offset == 0 || a.hydration->0.pages[0].offset == a.items.len(),
{
    let h = a.hydration->0;
    assert(h.pages[0].offset == 0 || h.pages[0].offset == end_of(a.items, h.pages, -1));
}

// ============================================================================
// E. Wrong rules and what they do
// ============================================================================
//
// Each claim sets one rule to a wrong one and shows a history after which the list is wrong,
// although nothing is pending and all is told. With the real rules the same history ends well.

/// Paper 1 and paper 2. Note 9 belongs to paper 1.
pub open spec fn library(version_of_1: int) -> World {
    World {
        version: map![1int => version_of_1, 2int => 0int, 9int => 0int],
        parent: map![9int => 1int],
        lists: |q: Query| if q.rest == 1 { seq![2int] } else if q.rest == 2 { seq![2int, 1int] } else if q.rest == 3 { seq![1int] } else { seq![1int, 2int] },
    }
}

pub open spec fn all_papers() -> Query { Query { library: 1, kind: Kind::List, searching: false, rest: 0 } }

pub open spec fn title_search() -> Query { Query { library: 1, kind: Kind::List, searching: true, rest: 1 } }

pub open spec fn other_order() -> Query { Query { library: 1, kind: Kind::List, searching: false, rest: 2 } }

pub open spec fn semantic_search() -> Query { Query { library: 1, kind: Kind::Semantic, searching: true, rest: 3 } }

pub open spec fn old_row(k: Key) -> Row { Row { key: k, version: 0, fields: Set::empty(), library: 1 } }

/// Both papers are on screen.
pub open spec fn both_shown() -> App {
    App {
        world: library(0), untold: Set::empty(), written: false, query: all_papers(), fields: Set::empty(), turn: 1,
        loads: Map::empty(), search_turn: 0, searches: Map::empty(), search_waits: false, hydration: None,
        items: seq![old_row(1), old_row(2)], total: 2, hidden: Seq::empty(),
        changed: Changed::These(Set::empty()), shown: Some(Shown { library: 1, fields: Set::empty() }), from: 1,
    }
}

/// A search found paper 2 and hides paper 1.
pub open spec fn one_hidden() -> App {
    App { query: title_search(), items: seq![old_row(2)], total: 1, hidden: seq![old_row(1)], ..both_shown() }
}

pub open spec fn none() -> Changed { Changed::These(Set::empty()) }

pub open spec fn paper_1() -> Changed { Changed::These(set![1int]) }

pub open spec fn begin(news: Changed, query: Query) -> Event {
    Event::Begin { news, query, fields: Set::empty(), gone: Set::empty(), clear: false, later: false, again: true }
}

/// A load that reads what changed, from its first step to the last.
pub open spec fn read_changed(rules: Rules, a: App) -> App {
    let t = a.turn;
    let b = after(rules, after(rules, after(rules, a, Event::ReadParents { turn: t }), Event::ReadKeys { turn: t }), Event::ReadRows { turn: t });
    after(rules, b, Event::Finish { turn: t })
}

/// A load that reads all rows.
pub open spec fn read_all(rules: Rules, a: App) -> App {
    let b = after(rules, a, Event::ReadFirst { turn: a.turn, n: list_of(a).len() });
    after(rules, b, Event::Finish { turn: a.turn })
}

proof fn is_a_library(v: int)
    ensures
        is_world(library(v)),
{
}

proof fn a_write_of_paper_1(v: int)
    ensures
        is_write(library(0), library(v), set![1int]),
{
    is_a_library(v);
    assert forall|k: Key| #[trigger] version_of(library(v), k) != version_of(library(0), k) implies covers(set![1int], library(v), k) by {
        assert(k == 1);
    }
}

proof fn the_examples_are_sound()
    ensures
        sound(both_shown()),
        sound(one_hidden()),
{
    is_a_library(0);
    let (a, b) = (both_shown(), one_hidden());
    assert forall|r: Row| #[trigger] a.items.contains(r) implies r == old_row(1) || r == old_row(2) by {}
    assert forall|r: Row| #[trigger] b.items.contains(r) implies r == old_row(2) by {}
    assert forall|r: Row| #[trigger] b.hidden.contains(r) implies r == old_row(1) by {}
}

proof fn sound_after_read_changed(a: App)
    requires
        sound(a),
    ensures
        sound(read_changed(real(), a)),
{
    let t = a.turn;
    sound_after(a, Event::ReadParents { turn: t });
    let b = after(real(), a, Event::ReadParents { turn: t });
    sound_after(b, Event::ReadKeys { turn: t });
    let c = after(real(), b, Event::ReadKeys { turn: t });
    sound_after(c, Event::ReadRows { turn: t });
    sound_after(after(real(), c, Event::ReadRows { turn: t }), Event::Finish { turn: t });
}

/// What `read_changed` comes to.
proof fn read_changed_shows(rules: Rules, a: App)
    requires
        a.loads.dom().contains(a.turn),
        a.loads[a.turn].query == a.query,
        a.query.kind is List,
        a.loads[a.turn].stage is Asked,
        a.loads[a.turn].stage->known is Some,
    ensures
        ({
            let l = a.loads[a.turn];
            let known = l.stage->known->0;
            let usable = known.keys.filter(|k: Key| !covers(known.changed, a.world, k));
            let answer = Answer::Order { keys: list_of(a), read: rows_but(a.world, list_of(a), usable, a.query, l.fields) };
            read_changed(rules, a) == apply_list_load(rules, App { loads: a.loads.remove(a.turn), ..a }, answer, a.turn)
        }),
{
    let t = a.turn;
    let b = after(rules, a, Event::ReadParents { turn: t });
    let c = after(rules, b, Event::ReadKeys { turn: t });
    let d = after(rules, c, Event::ReadRows { turn: t });
    assert(d.loads.remove(t) =~= a.loads.remove(t));
}

/// What `read_all` comes to.
proof fn read_all_shows(rules: Rules, a: App)
    requires
        a.loads.dom().contains(a.turn),
        a.loads[a.turn].query == a.query,
        a.query.kind is List,
        a.loads[a.turn].stage is Asked,
    ensures
        ({
            let (n, l) = (list_of(a).len(), a.loads[a.turn]);
            let answer = Answer::First { rows: page_of(a.world, a.query, l.fields, 0, n), total: n };
            read_all(rules, a) == apply_list_load(rules, App { loads: a.loads.remove(a.turn), ..a }, answer, a.turn)
        }),
{
    let b = after(rules, a, Event::ReadFirst { turn: a.turn, n: list_of(a).len() });
    assert(b.loads.remove(a.turn) =~= a.loads.remove(a.turn));
}

/// A semantic search from its first step to the last.
pub open spec fn search_all(rules: Rules, a: App) -> App {
    let t = a.search_turn;
    after(rules, after(rules, after(rules, a, Event::SearchKeys { turn: t }), Event::SearchRows { turn: t }), Event::SearchFinish { turn: t })
}

proof fn search_all_shows(rules: Rules, a: App)
    requires
        a.searches.dom().contains(a.search_turn),
        a.searches[a.search_turn].query == a.query,
        a.query.kind is Semantic,
        a.searches[a.search_turn].stage is Asked,
    ensures
        ({
            let s = a.searches[a.search_turn];
            let rows = in_order(list_of(a), Seq::empty(), rows_but(a.world, list_of(a), Set::empty(), a.query, s.fields));
            search_all(rules, a) == show_ranked_rows(rules, App { searches: a.searches.remove(a.search_turn), ..a }, rows, s.since)
        }),
{
    let t = a.search_turn;
    let b = after(rules, after(rules, a, Event::SearchKeys { turn: t }), Event::SearchRows { turn: t });
    assert(b.searches.remove(t) =~= a.searches.remove(t));
}

proof fn sound_after_all(a: App)
    requires
        sound(a),
    ensures
        sound(read_all(real(), a)),
        sound(search_all(real(), a)),
{
    hide(sound);
    hide(after);
    sound_after(a, Event::ReadFirst { turn: a.turn, n: list_of(a).len() });
    sound_after(after(real(), a, Event::ReadFirst { turn: a.turn, n: list_of(a).len() }), Event::Finish { turn: a.turn });
    let t = a.search_turn;
    let b = after(real(), a, Event::SearchKeys { turn: t });
    sound_after(a, Event::SearchKeys { turn: t });
    sound_after(b, Event::SearchRows { turn: t });
    sound_after(after(real(), b, Event::SearchRows { turn: t }), Event::SearchFinish { turn: t });
}

proof fn a_page_is_read(rules: Rules, a: App, n: nat)
    requires
        a.loads.dom().contains(a.turn),
        a.loads[a.turn].stage is Asked,
        a.loads[a.turn].query == a.query,
        a.query.kind is List,
        n <= list_of(a).len(),
    ensures
        after(rules, a, Event::ReadFirst { turn: a.turn, n }) == with_stage(a, a.turn, Stage::Done {
            answer: Answer::First { rows: page_of(a.world, a.query, a.loads[a.turn].fields, 0, n), total: list_of(a).len() },
        }),
{
}

proof fn a_page_is_shown(rules: Rules, a: App, rows: Seq<Row>, total: nat)
    requires
        a.loads.dom().contains(a.turn),
        a.loads[a.turn].stage == (Stage::Done { answer: Answer::First { rows, total } }),
        a.loads[a.turn].query == a.query,
    ensures
        after(rules, a, Event::Finish { turn: a.turn })
            == apply_list_load(rules, App { loads: a.loads.remove(a.turn), ..a }, Answer::First { rows, total }, a.turn),
{
}

/// A load that is outdated ends.
proof fn an_outdated_load_ends(rules: Rules, a: App, turn: nat, rows: Seq<Row>)
    requires
        a.loads.dom().contains(turn),
        a.loads[turn].stage == (Stage::Done { answer: Answer::First { rows, total: rows.len() } }),
        a.loads[turn].query.library == a.query.library,
        turn != a.turn,
        a.hydration is None,
    ensures
        ({
            let b = App { loads: a.loads.remove(turn), ..a };
            after(rules, a, Event::Finish { turn }) == if rules.checks_turn { b } else {
                rows_were_read(rules, App { items: rows, total: rows.len(), hidden: Seq::empty(), ..b }, turn)
            }
        }),
{
}

/// The old row of paper 1 is taken from memory when nothing says that it changed.
proof fn an_old_row_is_kept(rules: Rules, a: App)
    requires
        a.loads.dom().contains(a.turn),
        a.loads[a.turn].query == a.query,
        a.query.kind is List,
        a.loads[a.turn].stage is Asked,
        a.loads[a.turn].stage->known is Some,
        a.loads[a.turn].stage->known->0.keys.contains(1),
        !covers(a.loads[a.turn].stage->known->0.changed, a.world, 1),
        last_of(memory(a), 1) == Some(old_row(1)),
        list_of(a) == seq![1int, 2int],
    ensures
        ({
            let b = read_changed(rules, a);
            b.items.len() > 0 && b.items[0] == old_row(1) && b.loads == a.loads.remove(a.turn) && b.query == a.query
                && b.world == a.world && b.hydration is None && b.fields == a.fields && b.written == a.written
                && b.untold == a.untold && b.turn == a.turn && b.searches == a.searches && b.search_turn == a.search_turn
        }),
{
    read_changed_shows(rules, a);
    let known = a.loads[a.turn].stage->known->0;
    let usable = known.keys.filter(|k: Key| !covers(known.changed, a.world, k));
    let keys = list_of(a);
    let read = rows_but(a.world, keys, usable, a.query, a.loads[a.turn].fields);
    assert(usable.contains(1));
    assert(!read.dom().contains(1));
    reveal_with_fuel(in_order, 3);
    assert(keys.drop_last() =~= seq![1int]);
    assert(keys.drop_last().drop_last() =~= Seq::<int>::empty());
    let m = App { hydration: None, loads: a.loads.remove(a.turn), ..a };
    assert(memory(m) == memory(a));
}

proof fn has_key(a: App, at: int, k: Key)
    requires
        0 <= at < memory(a).len(),
        memory(a)[at].key == k,
    ensures
        memory(a).map_values(|r: Row| r.key).to_set().contains(k),
{
    let keys = memory(a).map_values(|r: Row| r.key);
    assert(keys[at] == k);
    assert(keys.contains(k));
}

/// E1. `changed` is cleared although rows are hidden. Paper 1 changes behind a search, the results
/// are read again, and when the search is cleared, paper 1 is shown as it was before.
pub proof fn wrong_to_forget_changes_behind_a_search()
    ensures
        ({
            let wrong = Rules { keeps_changed: false, ..real() };
            let a = search_is_cleared(wrong);
            let b = search_is_cleared(real());
            &&& nothing_pending(a) && all_told(a)
            &&& a.items[0].version == 0 && a.world.version[1] == 1 && !is_right(a)
            &&& nothing_pending(b) && all_told(b) && is_right(b)
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { keeps_changed: false, ..real() };
    results_again(wrong);
    let a = results_read_again(wrong);
    begin_keeps_all(wrong, a, begin(none(), all_papers()));
    let b = after(wrong, a, begin(none(), all_papers()));
    assert(memory(b)[0] == old_row(1));
    has_key(b, 0, 1);
    assert(memory(b).drop_last() =~= seq![old_row(1)]);
    assert(last_of(memory(b), 1) == Some(old_row(1))) by { reveal_with_fuel(last_of, 3); }
    assert(b.changed->These_0 =~= Set::<Key>::empty());
    an_old_row_is_kept(wrong, b);
    assert(b.untold =~= Set::<Key>::empty());
    with_the_real_rules_the_change_is_seen();
}

/// After paper 1 was written, before the list is told.
pub open spec fn paper_1_written(a: App) -> App {
    after(real(), a, Event::Write { world: library(1), touched: set![1int] })
}

proof fn what_was_written(a: App)
    requires
        a.untold == Set::<Key>::empty(),
    ensures
        paper_1_written(a) == (App { world: library(1), untold: set![1int], written: true, ..a }),
        forall|rules: Rules| #[trigger] after(rules, a, Event::Write { world: library(1), touched: set![1int] }) == paper_1_written(a),
        sound(a) && a.world == library(0) ==> sound(paper_1_written(a)),
{
    hide(sound);
    a_write_of_paper_1(1);
    assert(Set::<Key>::empty().union(set![1int]) =~= set![1int]);
    if sound(a) && a.world == library(0) {
        sound_after(a, Event::Write { world: library(1), touched: set![1int] });
    }
}

/// Paper 1 is changed behind the search, and the results are read again.
pub open spec fn results_read_again(rules: Rules) -> App {
    let a = paper_1_written(one_hidden());
    read_changed(rules, after(rules, a, begin(paper_1(), title_search())))
}

pub open spec fn search_is_cleared(rules: Rules) -> App {
    read_changed(rules, after(rules, results_read_again(rules), begin(none(), all_papers())))
}

proof fn results_again(rules: Rules)
    requires
        rules == real() || rules == (Rules { keeps_changed: false, ..real() }),
    ensures
        ({
            let b = results_read_again(rules);
            &&& b.hidden == seq![old_row(1)] && b.items.len() == 1 && b.total == 1 && b.items[0].key == 2
            &&& b.changed == Changed::These(if rules.keeps_changed { set![1int] } else { Set::empty() })
            &&& b.shown == one_hidden().shown && b.loads =~= Map::<nat, Load>::empty() && b.turn == 2
            &&& b.untold =~= Set::<Key>::empty() && !b.written && b.hydration is None && b.world == library(1)
            &&& b.searches == one_hidden().searches && b.search_turn == 0
        }),
{
    hide(sound);
    hide(after);
    let a = paper_1_written(one_hidden());
    what_was_written(one_hidden());
    begin_keeps_all(rules, a, begin(paper_1(), title_search()));
    let b = after(rules, a, begin(paper_1(), title_search()));
    assert(b.changed->These_0 =~= set![1int]);
    read_changed_shows(rules, b);
    one_row_in_order(b, rules);
    assert(b.loads.remove(2) =~= Map::<nat, Load>::empty());
}

proof fn with_the_real_rules_the_change_is_seen()
    ensures
        ({
            let b = search_is_cleared(real());
            nothing_pending(b) && all_told(b) && is_right(b)
        }),
{
    hide(sound);
    hide(after);
    the_examples_are_sound();
    what_was_written(one_hidden());
    let a = paper_1_written(one_hidden());
    sound_after(a, begin(paper_1(), title_search()));
    sound_after_read_changed(after(real(), a, begin(paper_1(), title_search())));
    results_again(real());
    let b = results_read_again(real());
    sound_after(b, begin(none(), all_papers()));
    begin_keeps_all(real(), b, begin(none(), all_papers()));
    let c = after(real(), b, begin(none(), all_papers()));
    sound_after_read_changed(c);
    read_changed_shows(real(), c);
    assert(c.untold =~= Set::<Key>::empty());
    right_when_settled(read_changed(real(), c));
}

/// What a `Begin` that takes nothing out of the list comes to.
proof fn begin_keeps_all(rules: Rules, a: App, e: Event)
    requires
        a.total == a.items.len(),
        e is Begin && e->gone == Set::<Key>::empty() && !e->clear && !e->later,
    ensures
        after(rules, a, e) == ({
            let b = told(a, e->news, e->query, e->fields);
            if !(e->query.kind is Semantic) { built(rules, b, b.turn) }
            else if e->again { run_semantic_search(b) }
            else if rules.searches_again { App { search_turn: b.search_turn + 1, search_waits: true, ..b } }
            else { b }
        }),
{
    let keep = |r: Row| !Set::<Key>::empty().contains(r.key);
    all_kept(a.items, keep);
    assert(without(a.items, Set::empty()) == a.items.filter(keep));
}

pub open spec fn told(a: App, news: Changed, query: Query, fields: Set<int>) -> App {
    App {
        query, fields, changed: items_changed(a.changed, news),
        untold: match news {
            Changed::These(keys) => a.untold.difference(keys),
            Changed::Any => Set::empty(),
        },
        written: false, turn: a.turn + 1, hydration: None, ..a
    }
}

proof fn all_kept(rows: Seq<Row>, keep: spec_fn(Row) -> bool)
    requires
        forall|r: Row| #[trigger] keep(r),
    ensures
        rows.filter(keep) == rows,
    decreases rows.len(),
{
    reveal(Seq::filter);
    if rows.len() > 0 {
        all_kept(rows.drop_last(), keep);
        assert(keep(rows.last()));
        assert(rows.drop_last().push(rows.last()) =~= rows);
    } else {
        assert(rows.filter(keep) =~= rows);
    }
}

/// The search of `one_hidden`, read again: paper 2 is found and paper 1 stays hidden as it was.
proof fn one_row_in_order(a: App, rules: Rules)
    requires
        a.hidden == seq![old_row(1)],
        a.items == seq![old_row(2)],
        a.total == 1,
        a.query == title_search(),
        a.world == library(1),
        a.loads.dom().contains(a.turn),
        a.loads[a.turn].query == a.query,
        a.loads[a.turn].stage is Asked,
        a.loads[a.turn].stage->known is Some,
    ensures
        ({
            let b = read_changed(rules, a);
            b.hidden == seq![old_row(1)] && b.items.len() == 1 && b.total == 1 && b.items[0].key == 2
        }),
{
    read_changed_shows(rules, a);
    let l = a.loads[a.turn];
    let known = l.stage->known->0;
    let usable = known.keys.filter(|k: Key| !covers(known.changed, a.world, k));
    let keys = list_of(a);
    let read = rows_but(a.world, keys, usable, a.query, l.fields);
    let m = memory(a);
    assert(keys == seq![2int]);
    assert(keys.to_set().contains(2)) by { assert(keys[0] == 2 && keys.contains(2)); }
    reveal_with_fuel(in_order, 2);
    reveal_with_fuel(last_of, 3);
    assert(m.last() == old_row(2));
    assert(keys.drop_last() =~= Seq::<int>::empty());
    assert(read.dom().contains(2) ==> read[2].key == 2);
    reveal_with_fuel(Seq::filter, 3);
    let other = |r: Row| !keys.contains(r.key);
    assert(m =~= seq![old_row(1), old_row(2)]);
    assert(m.drop_last() =~= seq![old_row(1)]);
    assert(m.drop_last().drop_last() =~= Seq::<Row>::empty());
    assert(!keys.contains(1)) by { assert(keys[0] == 2); }
    assert(other(old_row(1)) && !other(old_row(2)));
    assert(m.filter(other) =~= seq![old_row(1)]);
}

/// Another order is asked for and read, and not shown yet.
pub open spec fn order_is_read(rules: Rules) -> App {
    after(rules, after(rules, both_shown(), begin(Changed::Any, other_order())), Event::ReadFirst { turn: 2, n: 2 })
}

/// It is taken back, and the list is read and shown in the old order.
pub open spec fn order_is_taken_back(rules: Rules) -> App {
    read_all(rules, after(rules, order_is_read(rules), begin(none(), all_papers())))
}

/// Or a semantic search starts, and its results are shown.
pub open spec fn search_is_shown(rules: Rules) -> App {
    search_all(rules, after(rules, order_is_read(rules), begin(none(), semantic_search())))
}

pub open spec fn other_rows() -> Seq<Row> {
    page_of(library(0), other_order(), Set::empty(), 0, 2)
}

proof fn an_order_waits(rules: Rules)
    ensures
        order_is_read(rules) == (App {
            loads: Map::<nat, Load>::empty().insert(2, Load {
                query: other_order(), fields: Set::empty(), stage: Stage::Done { answer: Answer::First { rows: other_rows(), total: 2 } },
            }),
            turn: 2, query: other_order(), changed: Changed::Any, untold: Set::empty(), ..both_shown()
        }),
        sound(order_is_read(real())),
{
    hide(sound);
    hide(after);
    the_examples_are_sound();
    sound_after(both_shown(), begin(Changed::Any, other_order()));
    sound_after(after(real(), both_shown(), begin(Changed::Any, other_order())), Event::ReadFirst { turn: 2, n: 2 });
    begin_keeps_all(rules, both_shown(), begin(Changed::Any, other_order()));
    a_page_is_read(rules, after(rules, both_shown(), begin(Changed::Any, other_order())), 2);
    assert(order_is_read(rules).loads =~= Map::<nat, Load>::empty().insert(2, order_is_read(rules).loads[2]));
}

/// Whatever is shown, the load for the other order is still on its way. It ends last.
proof fn the_other_order_ends_last(rules: Rules, a: App)
    requires
        a.turn == 3,
        a.loads =~= order_is_read(rules).loads,
        !search_is_running(a) && !search_is_due(a) && a.hydration is None && !a.written,
        a.untold =~= Set::<Key>::empty(),
        a.query.library == 1,
        rules.checks_turn ==> rules == real() && sound(a),
    ensures
        ({
            let b = after(rules, a, Event::Finish { turn: 2 });
            &&& nothing_pending(b) && all_told(b) && b.query == a.query && b.world == a.world
            &&& if rules.checks_turn { is_right(b) } else { b.items == other_rows() && b.from == 2 && b.turn == 3 }
        }),
{
    hide(sound);
    hide(after);
    hide(is_right);
    an_order_waits(rules);
    an_outdated_load_ends(rules, a, 2, other_rows());
    if rules.checks_turn {
        sound_after(a, Event::Finish { turn: 2 });
        right_when_settled(after(rules, a, Event::Finish { turn: 2 }));
    }
}

/// E2. Results are not compared with the counter. Another order is chosen and taken back. The
/// load for it ends last, and the list has the order that nobody wants any more.
pub proof fn wrong_to_show_an_outdated_load()
    ensures
        ({
            let wrong = Rules { checks_turn: false, ..real() };
            let a = after(wrong, order_is_taken_back(wrong), Event::Finish { turn: 2 });
            let b = after(real(), order_is_taken_back(real()), Event::Finish { turn: 2 });
            &&& nothing_pending(a) && all_told(a) && a.items[0].key == 2 && !is_right(a) && a.from < a.turn
            &&& nothing_pending(b) && all_told(b) && is_right(b)
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { checks_turn: false, ..real() };
    taken_back(wrong);
    taken_back(real());
    the_other_order_ends_last(wrong, order_is_taken_back(wrong));
    the_other_order_ends_last(real(), order_is_taken_back(real()));
    assert(other_rows()[0].key == 2);
    let a = after(wrong, order_is_taken_back(wrong), Event::Finish { turn: 2 });
    assert(list_of(a)[0] == 1);
}

proof fn taken_back(rules: Rules)
    ensures
        ({
            let a = order_is_taken_back(rules);
            &&& a.turn == 3 && a.loads =~= order_is_read(rules).loads && a.query == all_papers() && a.world == library(0)
            &&& !search_is_running(a) && !search_is_due(a) && a.hydration is None && !a.written && a.untold =~= Set::<Key>::empty()
        }),
        sound(order_is_taken_back(real())),
{
    hide(sound);
    hide(after);
    an_order_waits(rules);
    an_order_waits(real());
    begin_keeps_all(rules, order_is_read(rules), begin(none(), all_papers()));
    read_all_shows(rules, after(rules, order_is_read(rules), begin(none(), all_papers())));
    sound_after(order_is_read(real()), begin(none(), all_papers()));
    sound_after_all(after(real(), order_is_read(real()), begin(none(), all_papers())));
}

/// E2 between the two kinds of results: the whole list, asked for before a semantic search, ends
/// after it and replaces its results.
pub proof fn wrong_to_show_an_outdated_load_over_a_search()
    ensures
        ({
            let wrong = Rules { checks_turn: false, ..real() };
            let a = after(wrong, search_is_shown(wrong), Event::Finish { turn: 2 });
            let b = after(real(), search_is_shown(real()), Event::Finish { turn: 2 });
            &&& nothing_pending(a) && all_told(a) && a.items.len() == 2 && !is_right(a) && a.from < a.turn
            &&& nothing_pending(b) && all_told(b) && is_right(b)
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { checks_turn: false, ..real() };
    search_shown(wrong);
    search_shown(real());
    the_other_order_ends_last(wrong, search_is_shown(wrong));
    the_other_order_ends_last(real(), search_is_shown(real()));
    let a = after(wrong, search_is_shown(wrong), Event::Finish { turn: 2 });
    assert(list_of(a).len() == 1);
}

proof fn search_shown(rules: Rules)
    ensures
        ({
            let a = search_is_shown(rules);
            &&& a.turn == 3 && a.loads =~= order_is_read(rules).loads && a.query == semantic_search() && a.world == library(0)
            &&& !search_is_running(a) && !search_is_due(a) && a.hydration is None && !a.written && a.untold =~= Set::<Key>::empty()
        }),
        sound(search_is_shown(real())),
{
    hide(sound);
    hide(after);
    an_order_waits(rules);
    an_order_waits(real());
    begin_keeps_all(rules, order_is_read(rules), begin(none(), semantic_search()));
    search_all_shows(rules, after(rules, order_is_read(rules), begin(none(), semantic_search())));
    sound_after(order_is_read(real()), begin(none(), semantic_search()));
    sound_after_all(after(real(), order_is_read(real()), begin(none(), semantic_search())));
}

proof fn six_steps(rules: Rules, a: App, e: Seq<Event>)
    requires
        e.len() == 6,
    ensures
        history(rules, a, e) == after(rules, after(rules, after(rules, after(rules, after(rules, after(rules, a, e[0]), e[1]), e[2]), e[3]), e[4]), e[5]),
{
    hide(after);
    reveal_with_fuel(history, 7);
}

/// What the three rules of `known_rows_are_of_use` are for, one after the other.
proof fn kept_when_not_asked(rules: Rules, a: App, e: Event)
    requires
        a.items == both_shown().items && a.hidden == both_shown().hidden && a.total == 2,
        a.changed == none() && a.shown == both_shown().shown && a.searches == both_shown().searches && a.loads == both_shown().loads,
        a.world == library(0) || a.world == library(1),
        e is Begin && !e->later && !e->clear && e->gone == Set::<Key>::empty(),
        e->query.kind is List && e->query.rest == 0,
        e->news is These ==> e->news == none() && a.untold == Set::<Key>::empty(),
        known_rows_are_of_use(rules, App { query: e->query, fields: e->fields, changed: items_changed(none(), e->news), ..a }),
    ensures
        ({
            let b = read_changed(rules, after(rules, a, e));
            &&& nothing_pending(b) && all_told(b) && b.query == e->query && b.fields == e->fields && b.world == a.world
            &&& b.items.len() > 0 && b.items[0] == old_row(1)
        }),
{
    hide(sound);
    hide(after);
    let b = after(rules, a, e);
    begin_keeps_all(rules, a, e);
    assert(memory(b) =~= seq![old_row(1), old_row(2)]);
    has_key(b, 0, 1);
    assert(memory(b).drop_last() =~= seq![old_row(1)]);
    assert(last_of(memory(b), 1) == Some(old_row(1))) by { reveal_with_fuel(last_of, 3); }
    assert(b.loads[b.turn].stage->known->0.changed =~= Set::<Key>::empty());
    an_old_row_is_kept(rules, b);
}

/// E3. After an unknown change (a sync), the rows in memory are used all the same.
pub proof fn wrong_to_keep_rows_after_an_unknown_change()
    ensures
        ({
            let wrong = Rules { heeds_any: false, ..real() };
            let a = after(wrong, after(wrong, both_shown(), Event::Write { world: library(1), touched: set![1int] }), begin(Changed::Any, all_papers()));
            let b = read_changed(wrong, a);
            nothing_pending(b) && all_told(b) && !is_right(b) && b.items[0].version == 0 && b.world.version[1] == 1
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { heeds_any: false, ..real() };
    what_was_written(both_shown());
    kept_when_not_asked(wrong, paper_1_written(both_shown()), begin(Changed::Any, all_papers()));
}

/// E4. A column is switched on, and the rows in memory are used although nobody read its field.
pub proof fn wrong_to_keep_rows_without_a_field()
    ensures
        ({
            let wrong = Rules { asks_fields: false, ..real() };
            let e = Event::Begin { news: none(), query: all_papers(), fields: set![7int], gone: Set::empty(), clear: false, later: false, again: true };
            let b = read_changed(wrong, after(wrong, both_shown(), e));
            nothing_pending(b) && all_told(b) && !is_right(b) && !b.items[0].fields.contains(7)
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { asks_fields: false, ..real() };
    let e = Event::Begin { news: none(), query: all_papers(), fields: set![7int], gone: Set::empty(), clear: false, later: false, again: true };
    kept_when_not_asked(wrong, both_shown(), e);
    assert(set![7int].contains(7));
}

/// E5. The rows of one library are used for another one.
pub proof fn wrong_to_keep_rows_of_another_library()
    ensures
        ({
            let wrong = Rules { asks_library: false, ..real() };
            let b = read_changed(wrong, after(wrong, both_shown(), begin(none(), Query { library: 2, ..all_papers() })));
            nothing_pending(b) && all_told(b) && !is_right(b) && b.items[0].library == 1
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { asks_library: false, ..real() };
    kept_when_not_asked(wrong, both_shown(), begin(none(), Query { library: 2, ..all_papers() }));
}

/// The library of the examples after note 9 is erased.
pub open spec fn without_the_note() -> World {
    World { version: map![1int => 1int, 2int => 0int], parent: Map::empty(), ..library(1) }
}

/// Note 9 went to the Trash while a search hides paper 1. The list was told.
pub open spec fn note_in_trash() -> App {
    App { world: library(1), changed: Changed::These(set![9int]), ..one_hidden() }
}

proof fn the_note_is_known()
    ensures
        sound(note_in_trash()),
{
    let a = note_in_trash();
    the_examples_are_sound();
    is_a_library(1);
    assert(parent_of(library(1), 9) == Some(1int));
    assert(suspects(a).contains(9));
    assert(covers(suspects(a), a.world, 1));
    assert forall|r: Row| #[trigger] a.items.contains(r) implies r == old_row(2) by {}
    assert forall|r: Row| #[trigger] a.hidden.contains(r) implies r == old_row(1) by {}
}

proof fn the_note_is_erased()
    ensures
        !is_write(library(1), without_the_note(), set![9int]),
        is_write(library(1), without_the_note(), set![9int, 1int]),
{
    let w = without_the_note();
    assert(parent_of(library(1), 9) == Some(1int) && parent_of(w, 9) is None);
    assert(!set![9int].contains(1));
    assert(is_world(w));
    assert forall|k: Key| #[trigger] version_of(w, k) != version_of(library(1), k) implies covers(set![9int, 1int], w, k) by {
        assert(k == 9);
    }
}

/// E6. Why `delete_permanently` asks for the parents before it erases. Note 9 went to the Trash
/// behind a search, which is known. Then it is erased, and only its own key is told. Nobody can
/// say any more whose note it was, so paper 1 keeps the old number of notes.
pub proof fn wrong_to_erase_a_note_without_its_paper()
    ensures
        ({
            let erased = Event::Write { world: without_the_note(), touched: set![9int] };
            let c = read_changed(real(), after(real(), after(real(), note_in_trash(), erased), begin(Changed::These(set![9int]), all_papers())));
            &&& sound(note_in_trash())
            &&& !is_write(library(1), without_the_note(), set![9int])
            &&& is_write(library(1), without_the_note(), set![9int, 1int])
            &&& nothing_pending(c) && all_told(c) && !is_right(c) && c.items[0].version == 0
        }),
{
    hide(sound);
    the_note_is_known();
    the_note_is_erased();
    let b = after(real(), note_in_trash(), Event::Write { world: without_the_note(), touched: set![9int] });
    begin_keeps_all(real(), b, begin(Changed::These(set![9int]), all_papers()));
    let c = after(real(), b, begin(Changed::These(set![9int]), all_papers()));
    assert(c.changed->These_0 =~= set![9int]);
    assert(c.untold =~= Set::<Key>::empty());
    assert(memory(c) =~= seq![old_row(1), old_row(2)]);
    has_key(c, 0, 1);
    assert(memory(c).drop_last() =~= seq![old_row(1)]);
    assert(last_of(memory(c), 1) == Some(old_row(1))) by { reveal_with_fuel(last_of, 3); }
    assert(!covers(c.changed->These_0, c.world, 1)) by {
        assert forall|x: Key| c.changed->These_0.contains(x) implies #[trigger] parent_of(c.world, x) != Some(1int) by {}
    }
    an_old_row_is_kept(real(), c);
}

/// A reload that does not run the semantic search itself (`reload_all_sync`).
pub open spec fn sync_reload(news: Changed) -> Event {
    Event::Begin { news, query: semantic_search(), fields: Set::empty(), gone: Set::empty(), clear: false, later: false, again: false }
}

/// A semantic search that has read its results.
pub open spec fn search_is_read() -> App {
    let a = after(real(), both_shown(), begin(none(), semantic_search()));
    after(real(), after(real(), a, Event::SearchKeys { turn: 1 }), Event::SearchRows { turn: 1 })
}

proof fn results_are_read(a: App)
    requires
        a.searches.dom().contains(a.search_turn),
        a.searches[a.search_turn].stage is Asked,
    ensures
        ({
            let t = a.search_turn;
            let s = a.searches[t];
            let keys = (a.world.lists)(s.query);
            let rows = in_order(keys, Seq::empty(), rows_but(a.world, keys, Set::empty(), s.query, s.fields));
            after(real(), after(real(), a, Event::SearchKeys { turn: t }), Event::SearchRows { turn: t })
                == (App { searches: a.searches.insert(t, Search { stage: SearchStage::Done { rows }, ..s }), ..a })
        }),
{
    let t = a.search_turn;
    let b = after(real(), a, Event::SearchKeys { turn: t });
    let c = after(real(), b, Event::SearchRows { turn: t });
    assert(c.searches =~= a.searches.insert(t, c.searches[t]));
}

proof fn paper_1_is_found()
    ensures
        in_order(seq![1int], Seq::empty(), rows_but(library(0), seq![1int], Set::empty(), semantic_search(), Set::empty())) == seq![old_row(1)],
{
    let keys = seq![1int];
    let read = rows_but(library(0), keys, Set::empty(), semantic_search(), Set::empty());
    assert(keys[0] == 1 && keys.contains(1) && keys.to_set().contains(1));
    assert(read.dom().contains(1));
    reveal_with_fuel(in_order, 2);
    assert(keys.drop_last() =~= Seq::<int>::empty());
    assert(in_order(keys, Seq::empty(), read) =~= seq![old_row(1)]);
}

proof fn a_search_is_read()
    ensures
        search_is_read() == (App {
            query: semantic_search(), turn: 2, search_turn: 1,
            searches: Map::<nat, Search>::empty().insert(1, Search {
                query: semantic_search(), fields: Set::empty(), since: 2, stage: SearchStage::Done { rows: seq![old_row(1)] },
            }),
            ..both_shown()
        }),
        sound(search_is_read()),
{
    hide(sound);
    hide(after);
    the_examples_are_sound();
    let e = begin(none(), semantic_search());
    begin_keeps_all(real(), both_shown(), e);
    let a = after(real(), both_shown(), e);
    let b = after(real(), a, Event::SearchKeys { turn: 1 });
    sound_after(both_shown(), e);
    sound_after(a, Event::SearchKeys { turn: 1 });
    sound_after(b, Event::SearchRows { turn: 1 });
    results_are_read(a);
    paper_1_is_found();
    assert(a.untold =~= Set::<Key>::empty());
    assert(a.changed->These_0 =~= Set::<Key>::empty());
    assert(list_of(a) == seq![1int]);
    assert(search_is_read().searches =~= Map::<nat, Search>::empty().insert(1, search_is_read().searches[1]));
}

/// Paper 1 changes before these results are shown, the list is told, and the search ends.
pub open spec fn change_behind_a_running_search(rules: Rules) -> App {
    after(rules, after(rules, paper_1_written(search_is_read()), sync_reload(Changed::Any)), Event::SearchFinish { turn: 1 })
}

/// E7. A reload neither outdates a running semantic search nor runs it again. The old results are
/// shown. They also end the time in which every row counts as unknown, so that after the search is
/// cleared, the whole list has the old paper 1 as well, through each later search and order.
pub proof fn wrong_to_leave_a_running_search_alone()
    ensures
        ({
            let wrong = Rules { searches_again: false, ..real() };
            let a = change_behind_a_running_search(wrong);
            let b = read_changed(wrong, after(wrong, a, begin(none(), all_papers())));
            let c = search_all(real(), after(real(), change_behind_a_running_search(real()), Event::Look));
            &&& nothing_pending(a) && all_told(a) && !is_right(a) && a.from < a.turn
            &&& nothing_pending(b) && all_told(b) && !is_right(b)
            &&& b.query == all_papers() && b.items[0].version == 0 && b.world.version[1] == 1
            &&& nothing_pending(c) && all_told(c) && is_right(c)
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { searches_again: false, ..real() };
    the_old_results_are_shown();
    let a = change_behind_a_running_search(wrong);
    let c = after(wrong, a, begin(none(), all_papers()));
    begin_keeps_all(wrong, a, begin(none(), all_papers()));
    assert(memory(c) =~= seq![old_row(1)]);
    has_key(c, 0, 1);
    assert(memory(c).last() == old_row(1));
    assert(c.changed->These_0 =~= Set::<Key>::empty());
    assert(c.untold =~= Set::<Key>::empty());
    an_old_row_is_kept(wrong, c);
    with_the_real_rules_it_runs_again();
}

proof fn the_old_results_are_shown()
    ensures
        ({
            let wrong = Rules { searches_again: false, ..real() };
            let a = change_behind_a_running_search(wrong);
            &&& a.items == seq![old_row(1)] && a.total == 1 && a.hidden == Seq::<Row>::empty() && a.changed == none() && a.shown == both_shown().shown
            &&& nothing_pending(a) && all_told(a) && !is_right(a) && a.from == 2 && a.turn == 3
            &&& a.loads == both_shown().loads && a.world == library(1) && a.query == semantic_search()
            &&& forall|t: nat| !(#[trigger] a.searches.dom().contains(t))
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { searches_again: false, ..real() };
    a_search_is_read();
    what_was_written(search_is_read());
    let a = paper_1_written(search_is_read());
    let b = after(wrong, a, sync_reload(Changed::Any));
    begin_keeps_all(wrong, a, sync_reload(Changed::Any));
    results_are_shown(wrong, b, seq![old_row(1)]);
    let c = after(wrong, b, Event::SearchFinish { turn: 1 });
    assert(c.items == seq![old_row(1)]);
    assert(c.items[0] == old_row(1));
}

proof fn results_are_shown(rules: Rules, a: App, rows: Seq<Row>)
    requires
        search_is_running(a),
        a.searches[a.search_turn].stage == (SearchStage::Done { rows }),
    ensures
        ({
            let t = a.search_turn;
            after(rules, a, Event::SearchFinish { turn: t })
                == show_ranked_rows(rules, App { searches: a.searches.remove(t), ..a }, rows, a.searches[t].since)
        }),
{
}

proof fn an_outdated_search_ends(a: App, turn: nat)
    requires
        a.searches.dom().contains(turn),
        a.searches[turn].stage is Done,
        turn != a.search_turn,
    ensures
        after(real(), a, Event::SearchFinish { turn }) == (App { searches: a.searches.remove(turn), ..a }),
{
}

proof fn a_search_that_waits_runs(a: App)
    requires
        search_is_due(a),
    ensures
        after(real(), a, Event::Look) == run_semantic_search(a),
{
}

proof fn with_the_real_rules_it_runs_again()
    ensures
        ({
            let c = search_all(real(), after(real(), change_behind_a_running_search(real()), Event::Look));
            nothing_pending(c) && all_told(c) && is_right(c)
        }),
{
    hide(sound);
    hide(after);
    a_search_is_read();
    what_was_written(search_is_read());
    let e = sync_reload(Changed::Any);
    let a = paper_1_written(search_is_read());
    let b = after(real(), a, e);
    begin_keeps_all(real(), a, e);
    an_outdated_search_ends(b, 1);
    sound_after(a, e);
    sound_after(b, Event::SearchFinish { turn: 1 });
    let c = after(real(), b, Event::SearchFinish { turn: 1 });
    a_search_that_waits_runs(c);
    let d = after(real(), c, Event::Look);
    sound_after(c, Event::Look);
    search_all_shows(real(), d);
    sound_after_all(d);
    assert(d.untold =~= Set::<Key>::empty());
    right_when_settled(search_all(real(), d));
}

proof fn a_typed_search_waits(rules: Rules, e: Event)
    requires
        e is Begin && e->later && e->query == semantic_search() && e->gone == Set::<Key>::empty() && !e->clear,
    ensures
        ({
            let a = after(rules, both_shown(), e);
            &&& a.items == both_shown().items && a.total == 2 && a.turn == 2 && a.search_turn == 1 && a.untold.subset_of(Set::empty())
            &&& a.searches == both_shown().searches && a.world == library(0) && !a.search_waits && a.hydration is None
            &&& a.loads == Map::<nat, Load>::empty().insert(2, a.loads[2]) && a.loads[2].stage is Waits
        }),
{
    hide(sound);
    all_kept(both_shown().items, |r: Row| !Set::<Key>::empty().contains(r.key));
    assert(without(both_shown().items, Set::empty()) == both_shown().items);
}

/// E8. The same while the person types a semantic search: the reload outdates the search that
/// waits for the pause, and none starts. The list stays as it was, and `search_pending` stays on.
pub proof fn wrong_to_lose_a_typed_search()
    ensures
        ({
            let wrong = Rules { searches_again: false, ..real() };
            let typed = Event::Begin {
                news: none(), query: semantic_search(), fields: Set::empty(), gone: Set::empty(), clear: false, later: true, again: true,
            };
            let a = after(wrong, after(wrong, after(wrong, both_shown(), typed), sync_reload(none())), Event::Start { turn: 2 });
            nothing_pending(a) && all_told(a) && !is_right(a) && a.items == both_shown().items
        }),
{
    hide(sound);
    hide(after);
    let wrong = Rules { searches_again: false, ..real() };
    let typed = Event::Begin {
        news: none(), query: semantic_search(), fields: Set::empty(), gone: Set::empty(), clear: false, later: true, again: true,
    };
    let b = after(wrong, both_shown(), typed);
    a_typed_search_waits(wrong, typed);
    begin_keeps_all(wrong, b, sync_reload(none()));
    let c = after(wrong, b, sync_reload(none()));
    assert(after(wrong, c, Event::Start { turn: 2 }) == (App { loads: c.loads.remove(2), ..c })) by { reveal(after); }
    assert(c.untold =~= Set::<Key>::empty());
    assert(list_of(c).len() == 1);
}

/// The list is read, paper 1 is written before that load ends, and the list is only told.
pub open spec fn told_during_a_load() -> App {
    let read = after(real(), after(real(), both_shown(), begin(Changed::Any, all_papers())), Event::ReadFirst { turn: 2, n: 2 });
    after(real(), after(real(), paper_1_written(read), Event::OnlyTell { keys: set![1int] }), Event::Finish { turn: 2 })
}

/// E9. `items_changed` without a load. A load that had read paper 1 before ends after it, and
/// `rows_were_read` forgets the change. Later loads keep the old row.
pub proof fn wrong_to_tell_a_change_without_a_load()
    ensures
        ({
            let b = read_changed(real(), after(real(), told_during_a_load(), begin(none(), all_papers())));
            nothing_pending(b) && all_told(b) && !is_right(b) && b.items[0].version == 0 && b.world.version[1] == 1
        }),
{
    hide(sound);
    hide(after);
    the_change_is_forgotten();
    kept_when_not_asked(real(), told_during_a_load(), begin(none(), all_papers()));
}

proof fn the_list_is_only_told(a: App)
    requires
        a.changed is Any,
        a.untold == set![1int],
    ensures
        after(real(), a, Event::OnlyTell { keys: set![1int] }) == (App { untold: Set::empty(), ..a }),
{
    assert(a.untold.difference(set![1int]) =~= Set::<Key>::empty());
}

proof fn the_change_is_forgotten()
    ensures
        ({
            let a = told_during_a_load();
            &&& a.items == both_shown().items && a.hidden == both_shown().hidden && a.total == 2 && a.changed == none()
            &&& a.shown == both_shown().shown && a.searches == both_shown().searches && a.loads == both_shown().loads
            &&& a.untold == Set::<Key>::empty() && a.world == library(1) && !a.search_waits
        }),
{
    hide(sound);
    hide(after);
    let e = begin(Changed::Any, all_papers());
    begin_keeps_all(real(), both_shown(), e);
    let a = after(real(), both_shown(), e);
    a_page_is_read(real(), a, 2);
    let read = after(real(), a, Event::ReadFirst { turn: 2, n: 2 });
    what_was_written(read);
    let b = paper_1_written(read);
    let c = after(real(), b, Event::OnlyTell { keys: set![1int] });
    the_list_is_only_told(b);
    let rows = page_of(library(0), all_papers(), Set::empty(), 0, 2);
    assert(rows =~= both_shown().items);
    a_page_is_shown(real(), c, rows, 2);
    assert(told_during_a_load().loads =~= both_shown().loads);
}

/// The assumptions of D2 can be met: Zinc starts, shows a first page, reads the rest in the
/// background, and is done.
pub proof fn one_morning()
    ensures
        ({
            let start = zinc_starts(library(0), all_papers(), Set::empty());
            let a = history(real(), start, morning());
            all_allowed(start, morning()) && a.turn == 1 && nothing_pending(a) && all_told(a) && a.items.len() == 2 && is_right(a)
        }),
{
    hide(sound);
    hide(after);
    hide(is_right);
    let start = zinc_starts(library(0), all_papers(), Set::empty());
    let e = morning();
    is_a_library(0);
    reveal_with_fuel(all_allowed, 7);
    six_steps(real(), start, e);
    begin_keeps_all(real(), start, e[0]);
    let a1 = after(real(), start, e[0]);
    a_page_is_read(real(), a1, 1);
    let a2 = after(real(), a1, e[1]);
    a_page_is_shown(real(), a2, page_of(library(0), all_papers(), Set::empty(), 0, 1), 2);
    let a3 = after(real(), a2, e[2]);
    assert(a3.untold =~= Set::<Key>::empty());
    the_rest_arrives(a3);
    the_list_is_what_the_library_says(library(0), all_papers(), Set::empty(), e);
}

pub open spec fn morning() -> Seq<Event> {
    seq![
        begin(none(), all_papers()),
        Event::ReadFirst { turn: 1, n: 1 },
        Event::Finish { turn: 1 },
        Event::ReadPage { n: 1, restart: false },
        Event::ShowPage,
        Event::HydrationEnds,
    ]
}

proof fn the_rest_arrives(a: App)
    requires
        a.hydration == Some(Hydration { fields: Set::empty(), sent: 1, done: false, pages: Seq::empty() }),
        a.items.len() == 1,
        a.world == library(0) && a.query == all_papers(),
    ensures
        ({
            let b = after(real(), after(real(), after(real(), a, Event::ReadPage { n: 1, restart: false }), Event::ShowPage), Event::HydrationEnds);
            b == App { hydration: None, items: b.items, total: 2, ..a } && b.items.len() == 2
        }),
{
    hide(sound);
    let b = after(real(), a, Event::ReadPage { n: 1, restart: false });
    assert(b.hydration->0.pages.len() == 1 && b.hydration->0.pages[0].offset == 1);
    let c = after(real(), b, Event::ShowPage);
    assert(c.hydration->0.pages.len() == 0);
}

fn main() {}

} // verus!
