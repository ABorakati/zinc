//! Standalone Verus formal verification spike for `ZincDocSession` (citeproc-rs)
//! and Zinc's `RsSession` / `SessionRegistry` host wrapper.
//!
//! Run directly with the prebuilt Verus binary (zero external dependencies):
//!   verus docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs
//!
//! Mirrors `docs/spikes/verus-zn-sync/sync_state_machine.rs` (zero `unsafe`,
//! zero `assume`/`admit`, `vstd::prelude::*` only).
//!
//! Each section maps 1-to-1 to production invariants in:
//!   1. `citeproc-rs/crates/citeproc/src/zinc.rs:1272-1298, 1310-1490, 1629-1651`
//!      (cluster/order subset invariants & `active_clusters` membership)
//!   2. `citeproc-rs/crates/citeproc/src/zinc.rs:1318-1337, 1440-1456`
//!      (atomic rejection of invalid `order` before any mutation)
//!   3. `citeproc-rs/crates/citeproc/src/zinc.rs:1300-1306, 1372-1400, 1464-1466, 1514-1519`
//!      (lazy secondary `unsorted_engine` lifetime)
//!   4. `citeproc-rs/crates/citeproc/src/zinc.rs:1289-1295, 1390-1392, 1479-1481,
//!      1509-1511, 1538-1560, 1670-1685` (`bibliography_active` monotonicity & `sync_uncited`)
//!   5. `citeproc-rs/crates/citeproc/src/zinc.rs:1104-1109, 1168-1181, 1217-1231`
//!      & `gpui-rs/crates/zn-cite-runtime/src/cite_session.rs:376, 753, 1270, 1307`
//!      (irreversible panic poisoning & `RsSession::failed` monotonicity)
//!   6. `gpui-rs/crates/zn-cite-runtime/src/cite_session.rs:373, 670, 1215-1227, 1476-1479`
//!      & `L424-L470` (dirty bibliography cache guard & bounded `SessionRegistry` LRU)

use vstd::prelude::*;

verus! {

// ============================================================================
// 1. Core abstract session state (`citeproc-rs/crates/citeproc/src/zinc.rs`)
// ============================================================================

/// Stored raw citation record (`ZincDocCitationInput`), with string item IDs
/// abstracted to `u64`.
pub struct CitationRec {
    pub items: Set<u64>,
    pub unsorted: bool,
}

/// Abstract model of `SessionInner` (`zinc.rs:1272-1298`).
pub struct SessionModel {
    pub style_has_sort: bool,
    pub style_has_bibliography: bool,
    pub unsorted_engine_present: bool,
    pub known_ids: Set<u64>,
    pub citations: Map<u64, CitationRec>,
    pub active_clusters: Set<u64>,
    pub unsorted_cluster_ids: Set<u64>,
    pub order: Seq<u64>,
    pub raw_uncited: Set<u64>,
    pub bibliography_active: bool,
    pub applied_uncited: Set<u64>,
    pub last_rendered: Set<u64>,
}

/// Every citationID in `order` appears at most once (`validate_unique_citation_ids`).
pub open spec fn order_unique(order: Seq<u64>) -> bool {
    forall|i: int, j: int| #![trigger order[i], order[j]]
        0 <= i < j < order.len() ==> order[i] != order[j]
}

/// Whether `x` appears in `s`.
pub open spec fn seq_contains(s: Seq<u64>, x: u64) -> bool {
    exists|i: int| #![trigger s[i]]
        0 <= i < s.len() && s[i] == x
}

/// Every ID in `order` exists in `citations`.
pub open spec fn order_in_citations(
    order: Seq<u64>,
    citations: Map<u64, CitationRec>,
) -> bool {
    forall|i: int| #![trigger order[i]]
        0 <= i < order.len() ==> citations.contains_key(order[i])
}

/// A citation is active iff at least one of its item IDs is present in `known_ids`.
pub open spec fn is_active_spec(rec: CitationRec, known_ids: Set<u64>) -> bool {
    exists|item_id: u64| #![trigger rec.items.contains(item_id), known_ids.contains(item_id)]
        rec.items.contains(item_id) && known_ids.contains(item_id)
}

/// Mirrors `SessionInner::need_unsorted_engine` (`zinc.rs:1300-1302`).
pub open spec fn need_unsorted_engine(
    style_has_sort: bool,
    unsorted_cluster_ids: Set<u64>,
) -> bool {
    style_has_sort && !unsorted_cluster_ids.is_empty()
}

/// Set of known item IDs cited by at least one currently active cluster
/// (`SessionInner::current_cited_ids`, `zinc.rs:1653-1668`).
pub open spec fn cited_ids_of(
    citations: Map<u64, CitationRec>,
    active_clusters: Set<u64>,
    known_ids: Set<u64>,
) -> Set<u64> {
    Set::new(|item_id: u64|
        known_ids.contains(item_id)
        && exists|cid: u64| #![trigger active_clusters.contains(cid)]
            active_clusters.contains(cid)
            && citations.contains_key(cid)
            && citations[cid].items.contains(item_id)
    )
}

/// Pure specification of `filter_doc_uncited` called by `sync_uncited`
/// (`zinc.rs:1670-1685`).
pub open spec fn compute_applied_uncited(
    raw_uncited: Set<u64>,
    cited_ids: Set<u64>,
    known_ids: Set<u64>,
    enabled: bool,
) -> Set<u64> {
    if !enabled {
        Set::empty()
    } else {
        Set::new(|id: u64|
            raw_uncited.contains(id)
            && known_ids.contains(id)
            && !cited_ids.contains(id)
        )
    }
}

/// Set union helper written explicitly to stay self-contained across `vstd` releases.
pub open spec fn set_union(a: Set<u64>, b: Set<u64>) -> Set<u64> {
    Set::new(|x: u64| a.contains(x) || b.contains(x))
}

/// Recompute `active_clusters` from `citations` and `known_ids`.
pub open spec fn compute_active_clusters(
    citations: Map<u64, CitationRec>,
    known_ids: Set<u64>,
) -> Set<u64> {
    Set::new(|cid: u64|
        citations.contains_key(cid) && is_active_spec(citations[cid], known_ids)
    )
}

/// Recompute `unsorted_cluster_ids` from `citations` and `active_clusters`.
pub open spec fn compute_unsorted_clusters(
    citations: Map<u64, CitationRec>,
    active_clusters: Set<u64>,
) -> Set<u64> {
    Set::new(|cid: u64|
        active_clusters.contains(cid)
        && citations.contains_key(cid)
        && citations[cid].unsorted
    )
}

/// Retain only entries of `citations` whose key appears in `order`
/// (`prune_omitted_from_order`, `zinc.rs:1629-1639`).
pub open spec fn prune_citations_to_order(
    citations: Map<u64, CitationRec>,
    order: Seq<u64>,
) -> Map<u64, CitationRec> {
    Map::new(
        |cid: u64| citations.contains_key(cid) && seq_contains(order, cid),
        |cid: u64| citations[cid],
    )
}

/// Filter `last_rendered` down to surviving active clusters.
pub open spec fn restrict_rendered(
    last_rendered: Set<u64>,
    active_clusters: Set<u64>,
) -> Set<u64> {
    Set::new(|cid: u64| last_rendered.contains(cid) && active_clusters.contains(cid))
}

impl SessionModel {
    /// Core structural invariant of `SessionInner` (Theorems 1, 3, and 4).
    pub open spec fn inv(self) -> bool {
        &&& self.unsorted_cluster_ids.subset_of(self.active_clusters)
        &&& self.active_clusters.subset_of(self.citations.dom())
        &&& self.last_rendered.subset_of(self.active_clusters)
        &&& order_unique(self.order)
        &&& order_in_citations(self.order, self.citations)
        &&& (forall|cid: u64| #![trigger self.citations.contains_key(cid)]
            self.citations.contains_key(cid) ==> (
                self.active_clusters.contains(cid)
                    <==> is_active_spec(self.citations[cid], self.known_ids)
            ))
        &&& (forall|cid: u64| #![trigger self.unsorted_cluster_ids.contains(cid)]
            self.unsorted_cluster_ids.contains(cid) ==> (
                self.citations.contains_key(cid) && self.citations[cid].unsorted
            ))
        &&& (self.unsorted_engine_present
            <==> need_unsorted_engine(self.style_has_sort, self.unsorted_cluster_ids))
        &&& (forall|id: u64| #![trigger self.applied_uncited.contains(id)]
            self.applied_uncited.contains(id) ==> (
                self.bibliography_active
                && self.style_has_bibliography
                && self.known_ids.contains(id)
                && !cited_ids_of(
                    self.citations,
                    self.active_clusters,
                    self.known_ids,
                ).contains(id)
            ))
    }

    pub open spec fn sync_uncited_state(
        self,
        citations: Map<u64, CitationRec>,
        active_clusters: Set<u64>,
        known_ids: Set<u64>,
        raw_uncited: Set<u64>,
        bibliography_active: bool,
    ) -> Set<u64> {
        let enabled = bibliography_active && self.style_has_bibliography;
        let cited = cited_ids_of(citations, active_clusters, known_ids);
        compute_applied_uncited(raw_uncited, cited, known_ids, enabled)
    }
}

// ============================================================================
// 2. Order validation & atomic state transitions (`zinc.rs:1310-1560`)
// ============================================================================

/// Order validation for `update_citation` (`zinc.rs:1318-1337`).
pub open spec fn valid_update_order(
    existing: Map<u64, CitationRec>,
    target_id: u64,
    order: Seq<u64>,
) -> bool {
    &&& order_unique(order)
    &&& seq_contains(order, target_id)
    &&& (forall|i: int| #![trigger order[i]]
        0 <= i < order.len() ==> (
            order[i] == target_id || existing.contains_key(order[i])
        ))
}

/// Order validation for `remove_citations` (`zinc.rs:1440-1456`).
pub open spec fn valid_remove_order(
    existing: Map<u64, CitationRec>,
    removed_ids: Set<u64>,
    order: Seq<u64>,
) -> bool {
    &&& order_unique(order)
    &&& (forall|i: int| #![trigger order[i]]
        0 <= i < order.len() ==> (
            !removed_ids.contains(order[i]) && existing.contains_key(order[i])
        ))
}

/// Single step of `SessionModel`.
pub enum SessionOp {
    UpdateCitation {
        target_id: u64,
        rec: CitationRec,
        order: Seq<u64>,
        new_items: Set<u64>,
        want_bibliography: bool,
    },
    RemoveCitations {
        removed_ids: Set<u64>,
        order: Seq<u64>,
        want_bibliography: bool,
    },
    UpdateItems {
        new_items: Set<u64>,
        want_bibliography: bool,
    },
    SetUncited {
        uncited: Set<u64>,
        want_bibliography: bool,
    },
    FetchBibliography,
}

/// Single-step transition matching `SessionInner` (returns `m` unchanged on invalid order).
pub open spec fn step_session_model(m: SessionModel, op: SessionOp) -> SessionModel {
    match op {
        SessionOp::UpdateCitation {
            target_id,
            rec,
            order,
            new_items,
            want_bibliography,
        } => {
            if !valid_update_order(m.citations, target_id, order) {
                m
            } else {
                let known_ids = set_union(m.known_ids, new_items);
                let inserted = m.citations.insert(target_id, rec);
                let citations = prune_citations_to_order(inserted, order);
                let active = compute_active_clusters(citations, known_ids);
                let unsorted = compute_unsorted_clusters(citations, active);
                let bib_active = m.bibliography_active || want_bibliography;
                let applied_uncited = m.sync_uncited_state(
                    citations,
                    active,
                    known_ids,
                    m.raw_uncited,
                    bib_active,
                );
                SessionModel {
                    style_has_sort: m.style_has_sort,
                    style_has_bibliography: m.style_has_bibliography,
                    unsorted_engine_present: need_unsorted_engine(m.style_has_sort, unsorted),
                    known_ids,
                    citations,
                    active_clusters: active,
                    unsorted_cluster_ids: unsorted,
                    order,
                    raw_uncited: m.raw_uncited,
                    bibliography_active: bib_active,
                    applied_uncited,
                    last_rendered: restrict_rendered(m.last_rendered, active),
                }
            }
        }
        SessionOp::RemoveCitations {
            removed_ids,
            order,
            want_bibliography,
        } => {
            if !valid_remove_order(m.citations, removed_ids, order) {
                m
            } else {
                let citations = Map::new(
                    |cid: u64|
                        m.citations.contains_key(cid)
                        && !removed_ids.contains(cid)
                        && seq_contains(order, cid),
                    |cid: u64| m.citations[cid],
                );
                let active = compute_active_clusters(citations, m.known_ids);
                let unsorted = compute_unsorted_clusters(citations, active);
                let bib_active = m.bibliography_active || want_bibliography;
                let applied_uncited = m.sync_uncited_state(
                    citations,
                    active,
                    m.known_ids,
                    m.raw_uncited,
                    bib_active,
                );
                SessionModel {
                    style_has_sort: m.style_has_sort,
                    style_has_bibliography: m.style_has_bibliography,
                    unsorted_engine_present: need_unsorted_engine(m.style_has_sort, unsorted),
                    known_ids: m.known_ids,
                    citations,
                    active_clusters: active,
                    unsorted_cluster_ids: unsorted,
                    order,
                    raw_uncited: m.raw_uncited,
                    bibliography_active: bib_active,
                    applied_uncited,
                    last_rendered: restrict_rendered(m.last_rendered, active),
                }
            }
        }
        SessionOp::UpdateItems {
            new_items,
            want_bibliography,
        } => {
            let known_ids = set_union(m.known_ids, new_items);
            let active = compute_active_clusters(m.citations, known_ids);
            let unsorted = compute_unsorted_clusters(m.citations, active);
            let bib_active = m.bibliography_active || want_bibliography;
            let applied_uncited = m.sync_uncited_state(
                m.citations,
                active,
                known_ids,
                m.raw_uncited,
                bib_active,
            );
            SessionModel {
                style_has_sort: m.style_has_sort,
                style_has_bibliography: m.style_has_bibliography,
                unsorted_engine_present: need_unsorted_engine(m.style_has_sort, unsorted),
                known_ids,
                citations: m.citations,
                active_clusters: active,
                unsorted_cluster_ids: unsorted,
                order: m.order,
                raw_uncited: m.raw_uncited,
                bibliography_active: bib_active,
                applied_uncited,
                last_rendered: restrict_rendered(m.last_rendered, active),
            }
        }
        SessionOp::SetUncited {
            uncited,
            want_bibliography: _,
        } => {
            let bib_active = true;
            let applied_uncited = m.sync_uncited_state(
                m.citations,
                m.active_clusters,
                m.known_ids,
                uncited,
                bib_active,
            );
            SessionModel {
                style_has_sort: m.style_has_sort,
                style_has_bibliography: m.style_has_bibliography,
                unsorted_engine_present: m.unsorted_engine_present,
                known_ids: m.known_ids,
                citations: m.citations,
                active_clusters: m.active_clusters,
                unsorted_cluster_ids: m.unsorted_cluster_ids,
                order: m.order,
                raw_uncited: uncited,
                bibliography_active: bib_active,
                applied_uncited,
                last_rendered: m.last_rendered,
            }
        }
        SessionOp::FetchBibliography => {
            let activate = !m.bibliography_active
                && !m.raw_uncited.is_empty()
                && m.style_has_bibliography;
            let bib_active = m.bibliography_active || activate;
            let applied_uncited = if activate {
                m.sync_uncited_state(
                    m.citations,
                    m.active_clusters,
                    m.known_ids,
                    m.raw_uncited,
                    bib_active,
                )
            } else {
                m.applied_uncited
            };
            SessionModel {
                style_has_sort: m.style_has_sort,
                style_has_bibliography: m.style_has_bibliography,
                unsorted_engine_present: m.unsorted_engine_present,
                known_ids: m.known_ids,
                citations: m.citations,
                active_clusters: m.active_clusters,
                unsorted_cluster_ids: m.unsorted_cluster_ids,
                order: m.order,
                raw_uncited: m.raw_uncited,
                bibliography_active: bib_active,
                applied_uncited,
                last_rendered: m.last_rendered,
            }
        }
    }
}

/// **Theorem 1, 3, and 4 (single-step)**: Every `SessionOp` preserves `SessionModel::inv()`,
/// keeps `unsorted_engine_present <==> need_unsorted_engine(...)`, and keeps
/// `bibliography_active` monotone.
pub proof fn lemma_step_preserves_session_inv(m: SessionModel, op: SessionOp)
    requires
        m.inv(),
    ensures
        step_session_model(m, op).inv(),
        m.bibliography_active ==> step_session_model(m, op).bibliography_active,
{
    let after = step_session_model(m, op);
    match op {
        SessionOp::UpdateCitation {
            target_id,
            rec,
            order,
            new_items,
            want_bibliography,
        } => {
            if valid_update_order(m.citations, target_id, order) {
                assert forall|i: int| #![trigger order[i]]
                    0 <= i < order.len() implies after.citations.contains_key(order[i])
                by {
                    assert(seq_contains(order, order[i]));
                };
                assert(after.active_clusters.subset_of(after.citations.dom()));
                assert(after.unsorted_cluster_ids.subset_of(after.active_clusters));
                assert(after.last_rendered.subset_of(after.active_clusters));
            }
        }
        SessionOp::RemoveCitations {
            removed_ids,
            order,
            want_bibliography,
        } => {
            if valid_remove_order(m.citations, removed_ids, order) {
                assert forall|i: int| #![trigger order[i]]
                    0 <= i < order.len() implies after.citations.contains_key(order[i])
                by {
                    assert(seq_contains(order, order[i]));
                };
                assert(after.active_clusters.subset_of(after.citations.dom()));
                assert(after.unsorted_cluster_ids.subset_of(after.active_clusters));
                assert(after.last_rendered.subset_of(after.active_clusters));
            }
        }
        SessionOp::UpdateItems {
            new_items,
            want_bibliography,
        } => {
            assert(after.active_clusters.subset_of(after.citations.dom()));
            assert(after.unsorted_cluster_ids.subset_of(after.active_clusters));
            assert(after.last_rendered.subset_of(after.active_clusters));
        }
        SessionOp::SetUncited {
            uncited,
            want_bibliography,
        } => {
            assert(after.bibliography_active);
        }
        SessionOp::FetchBibliography => {
        }
    }
}

/// **Theorem 2 (atomic rejection)**: Invalid `order` on `update_citation` or
/// `remove_citations` leaves the entire `SessionModel` strictly unchanged.
pub proof fn lemma_invalid_order_leaves_state_unchanged(m: SessionModel, op: SessionOp)
    requires
        match op {
            SessionOp::UpdateCitation { target_id, rec: _, order, new_items: _, want_bibliography: _ } =>
                !valid_update_order(m.citations, target_id, order),
            SessionOp::RemoveCitations { removed_ids, order, want_bibliography: _ } =>
                !valid_remove_order(m.citations, removed_ids, order),
            _ => false,
        },
    ensures
        step_session_model(m, op) == m,
{
}

/// **Theorem 3 (explicit corollary)**: After any step preserving `inv()`, the
/// secondary unsorted engine exists iff the style sorts citations and at least
/// one active citation is marked `unsorted: true`.
pub proof fn lemma_unsorted_engine_iff_needed(m: SessionModel, op: SessionOp)
    requires
        m.inv(),
    ensures
        step_session_model(m, op).unsorted_engine_present
            <==> (step_session_model(m, op).style_has_sort
                && !step_session_model(m, op).unsorted_cluster_ids.is_empty()),
{
    lemma_step_preserves_session_inv(m, op);
}

/// **Theorem 4b (uncited exclusion)**: After any `sync_uncited` pass, `applied_uncited`
/// never contains an unknown or currently cited ID, and is empty whenever
/// `!(bibliography_active && style_has_bibliography)`.
pub proof fn lemma_uncited_sync_excludes_cited_and_unknown(
    raw_uncited: Set<u64>,
    cited_ids: Set<u64>,
    known_ids: Set<u64>,
    enabled: bool,
    id: u64,
)
    ensures
        compute_applied_uncited(raw_uncited, cited_ids, known_ids, enabled).contains(id)
            ==> (enabled && raw_uncited.contains(id) && known_ids.contains(id) && !cited_ids.contains(id)),
        !enabled ==> compute_applied_uncited(raw_uncited, cited_ids, known_ids, enabled).is_empty(),
{
    if !enabled {
        assert(compute_applied_uncited(raw_uncited, cited_ids, known_ids, enabled)
            =~= Set::<u64>::empty());
    }
}

// ============================================================================
// 3. Panic poisoning, `RsSession::failed`, and dirty-bibliography cache guard
//    (`zinc.rs:1104-1231`, `cite_session.rs:373-376, 670, 1215-1307, 1476-1479`)
// ============================================================================

/// Models `ZincDocSession::inner: Option<SessionInner>`.
pub enum PoisonedSession {
    Live(SessionModel),
    Poisoned,
}

/// Host wrapper state modeling `ZincDocSession` + `RsSession` metadata.
pub struct HostSessionState {
    pub inner: PoisonedSession,
    pub bibliography_dirty: bool,
    pub failed: bool,
    pub cached_bib_version: u64,
    pub live_doc_version: u64,
}

/// Operations on the host-wrapped persistent session.
pub enum DocOp {
    Session(SessionOp),
    InjectNormalErr,
    InjectPanic,
    FallbackToFull,
}

/// Whether `rs_bibliography` may serve the cached bibliography string without
/// calling `ZincDocSession::bibliography()`.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum BibCacheAction {
    ServeCached,
    Recompute,
}

pub open spec fn decide_bib_cache_action_spec(bibliography_dirty: bool) -> BibCacheAction {
    if !bibliography_dirty {
        BibCacheAction::ServeCached
    } else {
        BibCacheAction::Recompute
    }
}

/// Executable kernel mirroring `rs_bibliography` (`cite_session.rs:1215`).
pub exec fn decide_bib_cache_action(bibliography_dirty: bool) -> (action: BibCacheAction)
    ensures
        action == decide_bib_cache_action_spec(bibliography_dirty),
        bibliography_dirty ==> action != BibCacheAction::ServeCached,
        !bibliography_dirty ==> action == BibCacheAction::ServeCached,
{
    if !bibliography_dirty {
        BibCacheAction::ServeCached
    } else {
        BibCacheAction::Recompute
    }
}

/// Executable guard mirroring `if guard.failed` checks before every call into
/// `RsSession::session` (`cite_session.rs:753, 874, 962, 1037, 1101, 1125`).
pub exec fn can_use_rs_session(failed: bool) -> (ok: bool)
    ensures
        ok <==> !failed,
        failed ==> !ok,
{
    !failed
}

/// Core invariant connecting the host wrapper to `SessionModel`.
pub open spec fn host_inv(s: HostSessionState) -> bool {
    &&& (match s.inner {
        PoisonedSession::Live(m) => m.inv(),
        PoisonedSession::Poisoned => true,
    })
    &&& (!s.bibliography_dirty && !s.failed ==> s.cached_bib_version == s.live_doc_version)
}

pub open spec fn op_requests_bib(op: SessionOp) -> bool {
    match op {
        SessionOp::UpdateCitation { want_bibliography, .. } => want_bibliography,
        SessionOp::RemoveCitations { want_bibliography, .. } => want_bibliography,
        SessionOp::UpdateItems { want_bibliography, .. } => want_bibliography,
        SessionOp::SetUncited { want_bibliography, .. } => want_bibliography,
        SessionOp::FetchBibliography => true,
    }
}

pub open spec fn op_mutates_doc(op: SessionOp) -> bool {
    match op {
        SessionOp::FetchBibliography => false,
        _ => true,
    }
}

/// Single-step host transition (`u64` version counter stops advancing at `u64::MAX`
/// to avoid overflow in the abstract model).
pub open spec fn apply_doc_op(s: HostSessionState, op: DocOp) -> HostSessionState {
    if s.failed {
        // Once `guard.failed` is set, no caller touches the dead session again.
        s
    } else {
        match op {
            DocOp::FallbackToFull => HostSessionState {
                inner: s.inner,
                bibliography_dirty: s.bibliography_dirty,
                failed: true,
                cached_bib_version: s.cached_bib_version,
                live_doc_version: s.live_doc_version,
            },
            DocOp::InjectPanic => HostSessionState {
                inner: PoisonedSession::Poisoned,
                bibliography_dirty: s.bibliography_dirty,
                failed: s.failed,
                cached_bib_version: s.cached_bib_version,
                live_doc_version: s.live_doc_version,
            },
            DocOp::InjectNormalErr => s,
            DocOp::Session(sop) => match s.inner {
                PoisonedSession::Poisoned => s,
                PoisonedSession::Live(m) => {
                    let m_after = step_session_model(m, sop);
                    let changed = op_mutates_doc(sop) && m_after != m;
                    let next_ver = if changed && s.live_doc_version < u64::MAX {
                        (s.live_doc_version + 1) as u64
                    } else {
                        s.live_doc_version
                    };
                    if op_requests_bib(sop) {
                        HostSessionState {
                            inner: PoisonedSession::Live(m_after),
                            bibliography_dirty: false,
                            failed: false,
                            cached_bib_version: next_ver,
                            live_doc_version: next_ver,
                        }
                    } else {
                        HostSessionState {
                            inner: PoisonedSession::Live(m_after),
                            bibliography_dirty: if changed { true } else { s.bibliography_dirty },
                            failed: false,
                            cached_bib_version: s.cached_bib_version,
                            live_doc_version: next_ver,
                        }
                    }
                }
            },
        }
    }
}

/// Multi-step fold over an unbounded sequence of `DocOp`s.
pub open spec fn apply_doc_ops(
    initial: HostSessionState,
    ops: Seq<DocOp>,
) -> HostSessionState
    decreases ops.len(),
{
    if ops.len() == 0 {
        initial
    } else {
        let prev = apply_doc_ops(initial, ops.drop_last());
        apply_doc_op(prev, ops.last())
    }
}

/// **Theorem 5a (irreversible poisoning & failure monotonicity, single-step)**.
pub proof fn lemma_poison_and_failed_are_absorbing(s: HostSessionState, op: DocOp)
    ensures
        s.failed ==> apply_doc_op(s, op).failed,
        s.inner == PoisonedSession::Poisoned
            ==> apply_doc_op(s, op).inner == PoisonedSession::Poisoned,
        (match s.inner {
            PoisonedSession::Live(m) => match op {
                DocOp::InjectNormalErr => apply_doc_op(s, op).inner == PoisonedSession::Live(m),
                _ => true,
            },
            PoisonedSession::Poisoned => true,
        }),
{
}

/// **Theorem 5b & 6a (multi-step inductive invariant over arbitrary `Seq<DocOp>`)**:
/// - `host_inv` holds after every unbounded edit/error/panic/fallback sequence.
/// - `Poisoned` and `failed == true` remain true forever.
/// - Whenever `!bibliography_dirty && !failed`, the cached bibliography version
///   equals `live_doc_version` (never serves a stale bibliography).
pub proof fn lemma_host_inv_across_ops(initial: HostSessionState, ops: Seq<DocOp>)
    requires
        host_inv(initial),
    ensures
        host_inv(apply_doc_ops(initial, ops)),
        initial.failed ==> apply_doc_ops(initial, ops).failed,
        initial.inner == PoisonedSession::Poisoned
            ==> apply_doc_ops(initial, ops).inner == PoisonedSession::Poisoned,
    decreases ops.len(),
{
    if ops.len() > 0 {
        let prefix = ops.drop_last();
        lemma_host_inv_across_ops(initial, prefix);
        let prev = apply_doc_ops(initial, prefix);
        let last = ops.last();
        match last {
            DocOp::Session(sop) => {
                match prev.inner {
                    PoisonedSession::Live(m) => {
                        lemma_step_preserves_session_inv(m, sop);
                    }
                    PoisonedSession::Poisoned => {}
                }
            }
            DocOp::InjectNormalErr | DocOp::InjectPanic | DocOp::FallbackToFull => {}
        }
    }
}

// ============================================================================
// 4. `SessionRegistry` bounded LRU (`cite_session.rs:424-470`)
// ============================================================================

/// Executable eviction check mirroring `while r.entries.len() > DEFAULT_SESSION_CAP * 2`
/// (`cite_session.rs:442`), proved overflow-free for `cap <= u64::MAX / 2`.
pub exec fn registry_needs_evict(len: u64, cap: u64) -> (evict: bool)
    requires
        cap <= u64::MAX / 2,
    ensures
        evict <==> len > cap * 2,
{
    len > cap * 2
}

/// Abstract step for `SessionRegistry::insert` / `touch` / `remove`.
pub open spec fn registry_evict_once(len: nat, cap: nat) -> nat {
    if len > cap * 2 && len > 0 {
        (len - 1) as nat
    } else {
        len
    }
}

/// **Theorem 6b**: After inserting into a bounded registry (`len <= cap * 2`) and
/// running at most one eviction step, the registry remains within `cap * 2`.
pub proof fn lemma_registry_lru_bounded_after_insert(len: nat, cap: nat)
    requires
        len <= cap * 2,
    ensures
        registry_evict_once(len + 1, cap) <= cap * 2,
{
}

/// **Theorem 6c**: `SessionRegistry::tick` is strictly monotone on every non-saturating
/// `insert` or `touch`.
pub exec fn next_registry_tick(tick: u64) -> (next: u64)
    requires
        tick < u64::MAX,
    ensures
        next == tick + 1,
        next > tick,
{
    tick + 1
}

fn main() {}

} // verus!
