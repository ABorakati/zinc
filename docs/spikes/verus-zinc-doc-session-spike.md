# Verus Formal Verification Spike Design for `ZincDocSession`

- **Status**: Authored (`docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs`); awaiting first execution with `verus` (`0.2026.12.06.d8ac11a`, not installed locally)
- **Proof file**: `docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs`
- **Mirrors**: [`docs/spikes/verus-zn-sync-spike.md`](verus-zn-sync-spike.md) (`docs/spikes/verus-zn-sync/sync_state_machine.rs`)
- **Run command (once authored)**: `verus docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs` (zero crate dependencies, `vstd::prelude::*`)

## 1. Theorem-to-Production Mapping

Each theorem models one unbounded state-machine invariant across `citeproc-rs`'s persistent document session (`C:\Users\abora\citeproc-rs\crates\citeproc\src\zinc.rs`) and Zinc's host session wrapper (`gpui-rs/crates/zn-cite-runtime/src/cite_session.rs`). Engine rendering (`Engine`, `Style`, CSL XML, Unicode collation, `serde_json::Value`) is intentionally abstracted out as uninterpreted operations so Z3 proves the state-transition logic over arbitrary document sizes and edit sequences in milliseconds.

| # | Verus Spec / Theorem | Production Source (`file:line`) | Invariant Proved (Unbounded) |
|---|---|---|---|
| **1** | `SessionModel::inv()` + `lemma_valid_edit_preserves_cluster_subsets` | `citeproc-rs/crates/citeproc/src/zinc.rs:1272-1298` (`SessionInner`), `L1310-L1432` (`update_citation`), `L1434-L1490` (`remove_citations`), `L1629-L1651` (`prune_omitted_from_order`, `remove_single_citation`) | For arbitrary unbounded `citations`, `active_clusters`, `unsorted_cluster_ids`, `last_rendered`, `known_ids`, and `order`: (a) `unsorted_cluster_ids ⊆ active_clusters ⊆ citations.dom()`, (b) `last_rendered.dom() ⊆ active_clusters`, (c) `order` has unique IDs with `order_ids ⊆ citations.dom()`, and (d) `c ∈ active_clusters` iff `c ∈ citations` and at least one item ID of `c` is in `known_ids`. |
| **2** | `lemma_invalid_order_leaves_state_unchanged` | `citeproc-rs/crates/citeproc/src/zinc.rs:1318-1337` (`update_citation` order validation), `L1440-L1456` (`remove_citations` order validation) | Rejecting duplicate IDs, unknown IDs, missing `target_id` (on update), or retained removed IDs (on remove) strictly preserves the entire `SessionModel` (`after == before`) — no partial mutation of `citations`, `active_clusters`, `unsorted_cluster_ids`, `order`, `known_ids`, or `bibliography_active`. |
| **3** | `lemma_unsorted_engine_iff_needed` | `citeproc-rs/crates/citeproc/src/zinc.rs:1300-1306` (`need_unsorted_engine`, `uses_unsorted_engine`), `L1372-L1376`, `L1395-L1400`, `L1464-L1466`, `L1514-L1519` | After every valid `open`, `update_citation`, `remove_citations`, or `update_items`: `unsorted_engine_present ⟺ (style_has_sort ∧ ¬unsorted_cluster_ids.is_empty())`. Removing or flipping the last `unsorted: true` cluster always drops the secondary engine; adding the first activates it. |
| **4** | `lemma_bibliography_active_monotonic` & `lemma_uncited_sync_excludes_cited_and_unknown` | `citeproc-rs/crates/citeproc/src/zinc.rs:1289-1295`, `L1390-L1392`, `L1479-L1481`, `L1509-L1511`, `L1538-L1541`, `L1552-L1560`, `L1670-L1685` (`sync_uncited`) | Once `bibliography_active` becomes `true` (via `open(want_bib=true)`, any edit with `want_bib=true`, `set_uncited`, or `bibliography()` with non-empty `raw_uncited` and a style bibliography), no transition resets it to `false`. Whenever `sync_uncited` runs, `applied_uncited` contains only IDs in `known_ids \ cited_ids` (and is empty whenever `!(bibliography_active ∧ style_has_bibliography)`). |
| **5** | `lemma_panic_poison_is_irreversible` & `lemma_rs_session_failed_monotone` | `citeproc-rs/crates/citeproc/src/zinc.rs:1104-1109`, `L1168-L1181`, `L1217-L1231` (`with_inner`); `gpui-rs/crates/zn-cite-runtime/src/cite_session.rs:376`, `L753`, `L874`, `L962`, `L1037`, `L1101`, `L1125`, `L1270`, `L1307` (`guard.failed`) | Both `ZincDocSession::inner == None` and `RsSession::failed == true` are absorbing states: a normal `Err` leaves `inner == Some(_)` intact; a panic sets `inner = None` permanently; once `fallback_rs_to_full` or `reopen_rs` sets `failed = true`, no subsequent step on that `RsSession` can ever transition back to `failed = false` or invoke the dead session. |
| **6** | `lemma_dirty_bib_never_serves_stale_cache` & `lemma_registry_lru_bounded` | `gpui-rs/crates/zn-cite-runtime/src/cite_session.rs:373`, `L670`, `L1215-L1227` (`rs_bibliography`), `L1476-L1479`; `L424-L470` (`SessionRegistry`) | `rs_bibliography` serves cached `(bibliography, bibliography_detail)` **only** when `!bibliography_dirty`; any edit with `want_bibliography == false` marks `bibliography_dirty = true` until a fresh `bibliography()` call or `want_bibliography == true` succeeds. In `SessionRegistry`, `tick` is strictly monotone and `|entries| ≤ 2 * DEFAULT_SESSION_CAP` holds after every `insert`, `touch`, and `remove`. |

## 2. Abstract Verus State Model

Mirroring `docs/spikes/verus-zn-sync/sync_state_machine.rs`, all string IDs (`citationID`, item ID, session key) map to `u64` and dynamic collections map to ghost `Set` / `Map` / `Seq`:

```rust
pub struct CitationRec {
    pub items: Set<u64>,
    pub unsorted: bool,
}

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

pub enum PoisonedSession {
    Live(SessionModel),
    Poisoned,
}

pub struct HostSessionState {
    pub inner: PoisonedSession,
    pub bibliography_dirty: bool,
    pub failed: bool,
    pub cached_bib_version: u64,
    pub live_doc_version: u64,
}
```

### Core Inductive Step Folding (matching `apply_pull_batch`)

Define `enum DocOp` (`UpdateCitation`, `RemoveCitations`, `UpdateItems`, `SetUncited`, `FetchBibliography`, `InjectNormalErr`, `InjectPanic`, `FallbackToFull`) and a recursive `apply_doc_ops(s: HostSessionState, ops: Seq<DocOp>) -> HostSessionState` (`decreases ops.len()`). Prove by structural induction over arbitrary-length `Seq<DocOp>` that:
- `SessionModel::inv()` holds for every reachable `Live(m)` state.
- `Poisoned` and `failed == true` are irreversible absorbing states.
- `cached_bib_version == live_doc_version` whenever `!bibliography_dirty && !failed`.

## 3. Out of Scope (Kept in Differential & Fuzz Tests)

- **CSL formatting correctness & `citeproc-js` ≡ `citeproc-rs` byte parity**: handled by `gpui-rs/crates/zn-cite-runtime/tests/citeproc_parity.rs` and `session_equivalence.rs` / `rs_session_equivalence.rs`.
- **Actual `Engine` diff computation, `unsorted_engine` output equivalence, and note-number resolution formatting**: too coupled to `citeproc-db`, XML styles, and Unicode collation for practical Z3 proofs.
- **Mutex interleaving / OS thread scheduling**: `RsSession` already serializes per-document access under one `Mutex<RsSession>`, and the proof models the post-lock transition plus `guard.failed` check directly. If concurrency across `SessionRegistry` + `RsSession` ever grows more complex, a tiny `tla-ts` or TLA+ model of `open`/`update`/`fallback`/`close` interleavings complements the Verus proof.

## 4. Implementation & CI Rollout Plan

1. **Author standalone proof**: Create `docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs` covering Theorems 1–6 above, verifying locally with the pinned Verus version from `.github/workflows/verify.yml` (`0.2026.12.06.d8ac11a`).
2. **Wire into CI**: Add `docs/spikes/verus-zinc-doc-session/**` and `gpui-rs/crates/zn-cite-runtime/src/cite_session.rs` to `.github/workflows/verify.yml`'s `paths:` triggers and run `verus --time docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs` inside the existing `verus` job (expected < 1 s total alongside `sync_state_machine.rs`).
3. **Optional production tie-in (later)**: Only if drift becomes a real risk, extract the pure order-validation helper and `bibliography_dirty` transition guard into a small dependency-free kernel shared with `cite_session.rs` / `zinc.rs`. Do **not** wrap `citeproc::Engine` or `serde_json` in `verus!{}`.
4. **Mutation & parity safety net**: Keep `cargo-mutants` on `zn-cite-runtime` (in `.github/workflows/verify.yml`) and `citeproc_parity.rs` / `rs_session_equivalence.rs` (in `.github/workflows/gpui-rs.yml`) as the execution-level guards alongside the proof.
