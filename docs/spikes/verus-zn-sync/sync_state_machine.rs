//! Standalone Verus formal verification spike for `zn-sync`'s conflict, retry,
//! entity-scoped push completion, and summary-classification state machine.
//!
//! Run directly with the prebuilt Verus binary (zero external dependencies):
//!   verus docs/spikes/verus-zn-sync/sync_state_machine.rs
//!
//! Each section maps 1-to-1 to production invariants in:
//!   1. `core/native/crates/zn-sync/src/websync/service.rs` (`reconcile_files`)
//!   2. `core/native/crates/zn-sync/src/websync/pull.rs` (`safely`, `upsert_item`,
//!      `upsert_annotation`, `apply_changes`, `attempt`)
//!   3. `core/native/crates/zn-sync/src/websync/push.rs` (`complete_push`, `sub_plan`,
//!      `push_once`)
//!   4. `gpui-rs/crates/zn-services/src/sync_service.rs` (`FullSyncSummary`,
//!      `run_full_zotero_sync_with_http`)

use vstd::prelude::*;

verus! {

// ============================================================================
// 1. Attachment conflict safety (`zn-sync/src/websync/service.rs:702-790`)
// ============================================================================

/// Local attachment file metadata, actual content hash, and cached sync baseline.
///
/// Mirrors `FileBase { md5, mtime, size }` and the local file stat/hash inputs in
/// `reconcile_files` (`service.rs:268-272, 716-738`).
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct LocalFile {
    pub size: u64,
    pub mtime: u64,
    pub actual_hash: u64,
    pub cached_size: u64,
    pub cached_mtime: u64,
    pub last_synced_hash: u64,
}

/// Reconciliation decision for an attachment present both locally and remotely.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum AttachmentAction {
    /// Local and remote contents match; nothing to transfer.
    NoOp,
    /// Local content still equals `last_synced_hash` and remote moved; safe to download.
    OverwriteLocal,
    /// Local content changed and remote still equals `last_synced_hash`; upload local.
    UploadLocal,
    /// Both local and remote diverged from `last_synced_hash`; keep local intact and
    /// write remote to a `.conflict-<hash>` sidecar (`service.rs:771-789`).
    ConflictCopy,
}

/// Specification of the `(size, mtime)` fast-path hash check (`service.rs:722-738`).
///
/// The cached `(size, mtime)` pair is trusted ONLY when `remote_hash == last_synced_hash`.
/// Whenever `remote_hash != last_synced_hash`, we MUST hash the local file (`actual_hash`)
/// so a same-size local edit inside one filesystem mtime tick can never be overwritten.
pub open spec fn observe_local_hash_spec(file: LocalFile, remote_hash: u64) -> u64 {
    if file.mtime > 0
        && file.mtime == file.cached_mtime
        && file.size == file.cached_size
        && remote_hash == file.last_synced_hash
    {
        file.last_synced_hash
    } else {
        file.actual_hash
    }
}

/// Pure specification of the attachment reconciliation decision (`service.rs:740-789`).
pub open spec fn decide_attachment_sync_spec(
    file: LocalFile,
    remote_hash: u64,
) -> AttachmentAction {
    let local_hash = observe_local_hash_spec(file, remote_hash);
    if local_hash == remote_hash {
        AttachmentAction::NoOp
    } else {
        let local_changed = local_hash != file.last_synced_hash;
        let remote_changed = remote_hash != file.last_synced_hash;
        if remote_changed && !local_changed {
            AttachmentAction::OverwriteLocal
        } else if local_changed && !remote_changed {
            AttachmentAction::UploadLocal
        } else {
            AttachmentAction::ConflictCopy
        }
    }
}

/// Executable decision kernel verified over the entire `2^64` space of sizes,
/// mtimes, and content hashes.
///
/// **Theorem 1**:
/// - Whenever local and remote both diverge from `last_synced_hash` and differ
///   from each other, returns `AttachmentAction::ConflictCopy`.
/// - Whenever `actual_hash != last_synced_hash`, NEVER returns `OverwriteLocal`,
///   even if `size == cached_size && mtime == cached_mtime`.
/// - Whenever local matches `last_synced_hash` and remote moved, allows safe overwrite.
pub exec fn decide_attachment_sync(
    file: LocalFile,
    remote_hash: u64,
) -> (action: AttachmentAction)
    ensures
        action == decide_attachment_sync_spec(file, remote_hash),
        (file.actual_hash != file.last_synced_hash
            && remote_hash != file.last_synced_hash
            && file.actual_hash != remote_hash)
            ==> action == AttachmentAction::ConflictCopy,
        file.actual_hash != file.last_synced_hash
            ==> action != AttachmentAction::OverwriteLocal,
        (file.actual_hash == file.last_synced_hash
            && remote_hash != file.last_synced_hash)
            ==> action == AttachmentAction::OverwriteLocal,
{
    let local_hash = if file.mtime > 0
        && file.mtime == file.cached_mtime
        && file.size == file.cached_size
        && remote_hash == file.last_synced_hash
    {
        file.last_synced_hash
    } else {
        file.actual_hash
    };

    if local_hash == remote_hash {
        AttachmentAction::NoOp
    } else {
        let local_changed = local_hash != file.last_synced_hash;
        let remote_changed = remote_hash != file.last_synced_hash;
        if remote_changed && !local_changed {
            AttachmentAction::OverwriteLocal
        } else if local_changed && !remote_changed {
            AttachmentAction::UploadLocal
        } else {
            AttachmentAction::ConflictCopy
        }
    }
}

/// Explicit adversarial corollary for Theorem 1: a same-size local edit occurring
/// within the exact same filesystem `mtime` tick is NEVER overwritten by a remote update.
pub proof fn lemma_same_size_mtime_local_edit_never_overwritten(
    file: LocalFile,
    remote_hash: u64,
)
    requires
        file.mtime > 0,
        file.size == file.cached_size,
        file.mtime == file.cached_mtime,
        file.actual_hash != file.last_synced_hash,
        remote_hash != file.last_synced_hash,
        file.actual_hash != remote_hash,
    ensures
        decide_attachment_sync_spec(file, remote_hash) == AttachmentAction::ConflictCopy,
        decide_attachment_sync_spec(file, remote_hash) != AttachmentAction::OverwriteLocal,
{
}

// ============================================================================
// 2. Pull deferred-update retry preservation (`zn-sync/src/websync/pull.rs`)
// ============================================================================

/// Abstract state of a pull transaction and its persistent retry/version bookkeeping.
///
/// Mirrors:
/// - `websync_versions` (committed version tracking, `pull.rs:1853-1861`)
/// - `web_retry` (`ApplyCtx::deferred` -> `report.failed` -> `set_retry`,
///   `pull.rs:286-288, 1374-1396, 1872`)
/// - `items` table (`local_items: key -> version`)
pub struct PullState {
    pub committed_version: u64,
    pub retry_queue: Set<u64>,
    pub local_items: Map<u64, u64>,
}

/// Outcome of attempting to apply one remote upsert during `apply_changes`.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum PullOutcome {
    /// Upsert committed to SQLite; version may advance and key leaves `retry_queue`.
    Applied,
    /// Parent item or attachment is not yet present locally (`pull.rs:726-730, 967-978`).
    DeferredMissingParent,
    /// Savepoint write failed and was rolled back (`pull.rs:291-317`).
    DeferredRollback,
    /// Permanently invalid hierarchy (self-parent / grandchild / has-children, `pull.rs:751-754`).
    SkippedInvalidHierarchy,
}

/// One step in a pull batch.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct PullStep {
    pub key: u64,
    pub remote_version: u64,
    pub outcome: PullOutcome,
}

pub open spec fn max_u64(a: u64, b: u64) -> u64 {
    if a >= b { a } else { b }
}

pub open spec fn is_deferred_outcome(outcome: PullOutcome) -> bool {
    match outcome {
        PullOutcome::DeferredMissingParent | PullOutcome::DeferredRollback => true,
        PullOutcome::Applied | PullOutcome::SkippedInvalidHierarchy => false,
    }
}

pub open spec fn step_applies_key(step: PullStep, key: u64) -> bool {
    step.key == key && step.outcome == PullOutcome::Applied
}

/// Single-step transition for `apply_changes` + `attempt` version/retry update.
///
/// Crucially, `DeferredMissingParent | DeferredRollback` inserts `key` into
/// `retry_queue` and holds `committed_version` constant UNCONDITIONALLY — even
/// when `state.local_items.contains_key(key)` (an older local copy already exists).
pub open spec fn apply_pull_update(
    state: PullState,
    key: u64,
    remote_version: u64,
    outcome: PullOutcome,
) -> PullState {
    match outcome {
        PullOutcome::Applied => PullState {
            committed_version: max_u64(state.committed_version, remote_version),
            retry_queue: state.retry_queue.remove(key),
            local_items: state.local_items.insert(key, remote_version),
        },
        PullOutcome::DeferredMissingParent | PullOutcome::DeferredRollback => PullState {
            committed_version: state.committed_version,
            retry_queue: state.retry_queue.insert(key),
            local_items: state.local_items,
        },
        PullOutcome::SkippedInvalidHierarchy => PullState {
            committed_version: state.committed_version,
            retry_queue: state.retry_queue,
            local_items: state.local_items,
        },
    }
}

/// Multi-step fold of an unbounded sequence of pull updates.
pub open spec fn apply_pull_batch(initial: PullState, steps: Seq<PullStep>) -> PullState
    decreases steps.len(),
{
    if steps.len() == 0 {
        initial
    } else {
        let prev = apply_pull_batch(initial, steps.drop_last());
        let last = steps.last();
        apply_pull_update(prev, last.key, last.remote_version, last.outcome)
    }
}

/// **Theorem 2a (single-step)**: For ANY unbounded `local_items` map and `retry_queue`
/// set, a deferred update (`DeferredMissingParent` or `DeferredRollback`) is ALWAYS
/// inserted into `retry_queue`, `committed_version` NEVER advances, and any existing
/// older local copy remains untouched (preventing silent loss of reparented items,
/// `pull.rs:1374-1388, 2036-2134`).
pub proof fn lemma_deferred_update_never_lost_even_with_existing_local_copy(
    state: PullState,
    key: u64,
    remote_version: u64,
    outcome: PullOutcome,
)
    requires
        is_deferred_outcome(outcome),
    ensures
        apply_pull_update(state, key, remote_version, outcome).retry_queue.contains(key),
        apply_pull_update(state, key, remote_version, outcome).committed_version
            == state.committed_version,
        apply_pull_update(state, key, remote_version, outcome).local_items
            == state.local_items,
        state.local_items.contains_key(key) ==> (
            apply_pull_update(state, key, remote_version, outcome).retry_queue.contains(key)
                && apply_pull_update(state, key, remote_version, outcome).committed_version
                    == state.committed_version
                && apply_pull_update(state, key, remote_version, outcome).local_items[key]
                    == state.local_items[key]
        ),
{
}

/// **Theorem 2b (multi-step inductive invariant)**: Across an unbounded sequence of
/// pull steps, no queued retry key is EVER dropped until an `Applied` step for that
/// exact key succeeds.
pub proof fn lemma_retry_preservation_across_pull_batch(
    initial: PullState,
    steps: Seq<PullStep>,
    target_key: u64,
)
    requires
        initial.retry_queue.contains(target_key),
        forall|i: int| #![trigger steps[i]]
            0 <= i < steps.len() ==> !step_applies_key(steps[i], target_key),
    ensures
        apply_pull_batch(initial, steps).retry_queue.contains(target_key),
    decreases steps.len(),
{
    if steps.len() > 0 {
        let prefix = steps.drop_last();
        assert forall|i: int| #![trigger prefix[i]]
            0 <= i < prefix.len() implies !step_applies_key(prefix[i], target_key)
        by {
            assert(prefix[i] == steps[i]);
        };
        lemma_retry_preservation_across_pull_batch(initial, prefix, target_key);
        let last = steps.last();
        assert(last == steps[steps.len() - 1]);
        assert(!step_applies_key(last, target_key));
    }
}

/// **Theorem 2c (mid-batch deferral survival)**: If any step `defer_idx` in an
/// unbounded batch defers a key, and no later step applies that key, then the key
/// is guaranteed to be in `retry_queue` at the end of the batch.
pub proof fn lemma_deferred_key_survives_rest_of_batch(
    initial: PullState,
    steps: Seq<PullStep>,
    defer_idx: int,
)
    requires
        0 <= defer_idx < steps.len(),
        is_deferred_outcome(steps[defer_idx].outcome),
        forall|j: int| #![trigger steps[j]]
            defer_idx < j < steps.len() ==> !step_applies_key(steps[j], steps[defer_idx].key),
    ensures
        apply_pull_batch(initial, steps).retry_queue.contains(steps[defer_idx].key),
    decreases steps.len(),
{
    let target_key = steps[defer_idx].key;
    let prefix = steps.drop_last();
    let last = steps.last();
    if defer_idx == steps.len() - 1 {
        let prev = apply_pull_batch(initial, prefix);
        assert(last == steps[defer_idx]);
        lemma_deferred_update_never_lost_even_with_existing_local_copy(
            prev,
            last.key,
            last.remote_version,
            last.outcome,
        );
    } else {
        assert(0 <= defer_idx < prefix.len());
        assert(prefix[defer_idx] == steps[defer_idx]);
        assert forall|j: int| #![trigger prefix[j]]
            defer_idx < j < prefix.len() implies !step_applies_key(prefix[j], target_key)
        by {
            assert(prefix[j] == steps[j]);
        };
        lemma_deferred_key_survives_rest_of_batch(initial, prefix, defer_idx);
        assert(last == steps[steps.len() - 1]);
        assert(!step_applies_key(last, target_key));
    }
}

/// **Theorem 2d (version non-advancement across batch)**: A batch containing no
/// `Applied` steps leaves `committed_version` and `local_items` strictly unchanged.
pub proof fn lemma_all_deferred_batch_never_advances_version(
    initial: PullState,
    steps: Seq<PullStep>,
)
    requires
        forall|i: int| #![trigger steps[i]]
            0 <= i < steps.len() ==> steps[i].outcome != PullOutcome::Applied,
    ensures
        apply_pull_batch(initial, steps).committed_version == initial.committed_version,
        apply_pull_batch(initial, steps).local_items == initial.local_items,
    decreases steps.len(),
{
    if steps.len() > 0 {
        let prefix = steps.drop_last();
        assert forall|i: int| #![trigger prefix[i]]
            0 <= i < prefix.len() implies prefix[i].outcome != PullOutcome::Applied
        by {
            assert(prefix[i] == steps[i]);
        };
        lemma_all_deferred_batch_never_advances_version(initial, prefix);
        let last = steps.last();
        assert(last == steps[steps.len() - 1]);
        assert(last.outcome != PullOutcome::Applied);
    }
}

// ============================================================================
// 3. Entity-scoped push completion (`zn-sync/src/websync/push.rs`)
// ============================================================================

/// Zotero entity namespace (`pull.rs:30-34`). Collections and items draw their
/// 8-character keys from separate spaces, so keys alone can collide (`push.rs:77-79`).
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum EntityType {
    Collection,
    Item,
    Annotation,
}

/// Entity-scoped pending-change identifier, mirroring `WriteId = (EntityType, String)`
/// in `push.rs:79, 599-612, 663-670, 806-820`.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct EntityId {
    pub kind: EntityType,
    pub key: u64,
}

/// One entity completion result inside a push batch.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct PushStepResult {
    pub id: EntityId,
    pub succeeded: bool,
}

/// Completing an entity upload removes ONLY that exact `(EntityType, key)` from
/// `pending`; a failed/rejected upload leaves `pending` completely unchanged
/// (`push.rs:621-670`).
pub open spec fn complete_push_entity(
    pending: Set<EntityId>,
    id: EntityId,
    succeeded: bool,
) -> Set<EntityId> {
    if succeeded {
        pending.remove(id)
    } else {
        pending
    }
}

/// Multi-step fold for completing a batch of push results.
pub open spec fn complete_push_batch(
    pending: Set<EntityId>,
    results: Seq<PushStepResult>,
) -> Set<EntityId>
    decreases results.len(),
{
    if results.len() == 0 {
        pending
    } else {
        let prev = complete_push_batch(pending, results.drop_last());
        let last = results.last();
        complete_push_entity(prev, last.id, last.succeeded)
    }
}

/// **Theorem 3a**: For ALL keys `k: u64` and arbitrary unbounded `pending: Set<EntityId>`,
/// completing or failing a `Collection` upload with key `k` leaves
/// `pending.contains(EntityId { kind: Item, key: k })` strictly invariant, and vice versa.
pub proof fn lemma_collection_push_never_clears_same_key_item(
    pending: Set<EntityId>,
    k: u64,
    succeeded: bool,
)
    ensures
        complete_push_entity(
            pending,
            EntityId { kind: EntityType::Collection, key: k },
            succeeded,
        ).contains(EntityId { kind: EntityType::Item, key: k })
            <==> pending.contains(EntityId { kind: EntityType::Item, key: k }),
        complete_push_entity(
            pending,
            EntityId { kind: EntityType::Item, key: k },
            succeeded,
        ).contains(EntityId { kind: EntityType::Collection, key: k })
            <==> pending.contains(EntityId { kind: EntityType::Collection, key: k }),
        !succeeded ==> (
            complete_push_entity(
                pending,
                EntityId { kind: EntityType::Collection, key: k },
                succeeded,
            ).contains(EntityId { kind: EntityType::Collection, key: k })
                <==> pending.contains(EntityId { kind: EntityType::Collection, key: k })
        ),
{
    assert(EntityId { kind: EntityType::Collection, key: k }
        != EntityId { kind: EntityType::Item, key: k });
}

/// **Theorem 3b (general isolation)**: Completing any `EntityId` leaves every distinct
/// `EntityId` (different `kind` or different `key`) strictly invariant in `pending`.
pub proof fn lemma_push_completion_entity_isolation(
    pending: Set<EntityId>,
    completed: EntityId,
    other: EntityId,
    succeeded: bool,
)
    requires
        completed != other,
    ensures
        complete_push_entity(pending, completed, succeeded).contains(other)
            <==> pending.contains(other),
{
}

/// **Theorem 3c (batch-level isolation)**: Processing the entire `"collections"` push
/// phase (`push.rs:988`) — even across arbitrarily many collection keys — leaves
/// every pending `Item` in the outbox strictly invariant.
pub proof fn lemma_collection_batch_never_clears_any_item(
    pending: Set<EntityId>,
    results: Seq<PushStepResult>,
    k: u64,
)
    requires
        forall|i: int| #![trigger results[i]]
            0 <= i < results.len() ==> results[i].id.kind == EntityType::Collection,
    ensures
        complete_push_batch(pending, results).contains(
            EntityId { kind: EntityType::Item, key: k },
        ) <==> pending.contains(EntityId { kind: EntityType::Item, key: k }),
    decreases results.len(),
{
    if results.len() > 0 {
        let prefix = results.drop_last();
        assert forall|i: int| #![trigger prefix[i]]
            0 <= i < prefix.len() implies prefix[i].id.kind == EntityType::Collection
        by {
            assert(prefix[i] == results[i]);
        };
        lemma_collection_batch_never_clears_any_item(pending, prefix, k);
        let last = results.last();
        assert(last == results[results.len() - 1]);
        assert(last.id.kind == EntityType::Collection);
        assert(last.id != EntityId { kind: EntityType::Item, key: k });
    }
}

// ============================================================================
// 4. Rejected-write summary classification (`zn-services/src/sync_service.rs`)
// ============================================================================

/// High-level classification of a full sync cycle (`sync_service.rs:80-101, 492-494, 600-615`).
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum SyncOutcome {
    /// Transport succeeded and zero local writes were rejected ("Synced ...").
    CleanSuccess,
    /// Transport succeeded, but one or more per-item writes were rejected by zotero.org
    /// and kept queued ("Partially synced ...").
    PartialSuccess,
    /// Transport / authentication / precondition-retry failed (`Err(...)`).
    Failed,
}

/// Unbounded mathematical model of sync batch counters (arbitrary `nat` counts).
pub struct SpecSyncBatchStats {
    pub uploaded: nat,
    pub pulled: nat,
    pub rejected_writes: nat,
    pub transport_failed: bool,
}

/// Executable runtime counterpart of `SpecSyncBatchStats` using fixed-width `u64` counters.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct SyncBatchStats {
    pub uploaded: u64,
    pub pulled: u64,
    pub rejected_writes: u64,
    pub transport_failed: bool,
}

impl SyncBatchStats {
    pub open spec fn to_spec(self) -> SpecSyncBatchStats {
        SpecSyncBatchStats {
            uploaded: self.uploaded as nat,
            pulled: self.pulled as nat,
            rejected_writes: self.rejected_writes as nat,
            transport_failed: self.transport_failed,
        }
    }
}

/// Specification of sync outcome classification (`sync_service.rs:600-615`).
pub open spec fn classify_sync_outcome_spec(stats: SpecSyncBatchStats) -> SyncOutcome {
    if stats.transport_failed {
        SyncOutcome::Failed
    } else if stats.rejected_writes > 0 {
        SyncOutcome::PartialSuccess
    } else {
        SyncOutcome::CleanSuccess
    }
}

/// **Theorem 4a (executable)**: Verifies that rejected writes can NEVER surface as
/// `CleanSuccess`, and when transport succeeds with `rejected_writes > 0`, the outcome
/// is ALWAYS `PartialSuccess`.
pub exec fn classify_sync_outcome(stats: SyncBatchStats) -> (outcome: SyncOutcome)
    ensures
        outcome == classify_sync_outcome_spec(stats.to_spec()),
        stats.rejected_writes > 0 ==> outcome != SyncOutcome::CleanSuccess,
        !stats.transport_failed && stats.rejected_writes > 0
            ==> outcome == SyncOutcome::PartialSuccess,
        stats.transport_failed ==> outcome == SyncOutcome::Failed,
        !stats.transport_failed && stats.rejected_writes == 0
            ==> outcome == SyncOutcome::CleanSuccess,
{
    if stats.transport_failed {
        SyncOutcome::Failed
    } else if stats.rejected_writes > 0 {
        SyncOutcome::PartialSuccess
    } else {
        SyncOutcome::CleanSuccess
    }
}

/// **Theorem 4b (unbounded `nat`)**: Same guarantee over unbounded mathematical `nat`
/// counters, independent of integer width.
pub proof fn lemma_rejected_writes_never_clean_success_unbounded(stats: SpecSyncBatchStats)
    ensures
        stats.rejected_writes > 0
            ==> classify_sync_outcome_spec(stats) != SyncOutcome::CleanSuccess,
        !stats.transport_failed && stats.rejected_writes > 0
            ==> classify_sync_outcome_spec(stats) == SyncOutcome::PartialSuccess,
        stats.transport_failed
            ==> classify_sync_outcome_spec(stats) == SyncOutcome::Failed,
{
}

fn main() {}

} // verus!
