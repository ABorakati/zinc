//! Proofs of the rules that keep Zinc's library, Zotero's and zotero.org in step.
//!
//!   verus docs/spikes/verus-zn-sync/three_way.rs
//!
//! Modelled code, in `core/native/crates/zn-sync/src/websync/`:
//!   merge.rs  `reconcile`, `combine`, `patch`, `base_after`, `majority`
//!   pull.rs   `Queue` (with `note_sent`, `forget_sent`), `settle`, `attempt`, `apply_changes`
//!   push.rs   `push_once`, `note_accepted`, `complete_push`, `build_push` with `may_be_there`
//!   and the triggers of `zn-db/src/migrations/mod.rs` (`pristine_sql`).
//!
//! Sections: A the merge, B one field pushed and pulled, C creating and deleting.
//! B1-B4 are safety: they say what never goes wrong, not that a sync finishes.
//! `one_pull_and_one_push_finish` is the progress claim, without new edits or faults.
//!
//! ASSUMED, not proven here:
//!   - SQLite commits a transaction, triggers included, completely or not at all,
//!     and what it committed stays.
//!   - The disk keeps what was written to it, and Windows does what it documents.
//!   - zotero.org refuses a write whose object version is older than the object's,
//!     leaves fields that a write does not name, gives every change a higher
//!     version, and lists what changed since a library version. A request that it
//!     refuses, or an object that it lists under `failed`, is not applied. An old
//!     library version in the header refuses the whole request. Zotero on this
//!     computer behaves as its source says.
//!   - One zotero.org sync runs at a time. A pull does not run during a push.
//!   - Two values that `same` in merge.rs calls equal are one value here.
//!   - The Rust code does what this model does. That link is tested, not proven:
//!     `core/native/crates/zn-sync/tests/three_way`.
//!
//! Limits inside the model: a request that reaches zotero.org after Zinc gave up
//! on it can undo a later edit. An edit that returns to the base value, made while
//! another person's change is unread, is replaced by that change without a question.
//!
//! NOT in the model: Zotero on this computer and its queue, groups, batches of
//! several objects, files, changes queued before `pristine` existed, deletion by
//! another person, `preview` in `sync/link.rs` (it withdraws a change that Zotero
//! gave up), the library-wide `If-Unmodified-Since-Version` header (it only
//! refuses more), and `upsert_item` skipping an item that it cannot place or whose
//! date and version are already stored.

use vstd::prelude::*;

verus! {

// ============================================================================
// A. The merge (merge.rs). A value is an `int`; "absent" is one of the values.
// ============================================================================

pub enum Side {
    Local,
    Remote,
}

/// How `reconcile` treats a field that both sides changed differently.
pub enum Rule {
    /// A conflict; the preferred side's value is used.
    Ordinary,
    /// A collection, or an item that both sides have in the trash: no conflict.
    RemoteWins,
    /// `lastRead`: no conflict.
    LargerWins,
    /// `note` whose two texts read the same. Counts only without a base.
    SameNote,
}

pub struct Merged {
    pub value: int,
    pub conflict: bool,
}

/// One plain field, in the order of the branches in `reconcile`.
pub open spec fn merge_field(rule: Rule, base: Option<int>, ours: int, theirs: int, prefer: Side) -> Merged {
    if ours == theirs || base == Some(ours) {
        Merged { value: theirs, conflict: false }
    } else if base == Some(theirs) {
        Merged { value: ours, conflict: false }
    } else if (rule is SameNote && base is None) || rule is RemoteWins {
        Merged { value: theirs, conflict: false }
    } else if rule is LargerWins {
        Merged { value: if ours > theirs { ours } else { theirs }, conflict: false }
    } else {
        let value = match prefer {
            Side::Local => ours,
            Side::Remote => theirs,
        };
        Merged { value, conflict: true }
    }
}

/// A1. If only one side changed, the merge has that change. If neither did, nothing changes.
pub proof fn one_side_changed(rule: Rule, base: int, new: int, prefer: Side)
    ensures
        merge_field(rule, Some(base), new, base, prefer) == (Merged { value: new, conflict: false }),
        merge_field(rule, Some(base), base, new, prefer) == (Merged { value: new, conflict: false }),
        merge_field(rule, Some(base), base, base, prefer) == (Merged { value: base, conflict: false }),
{
}

/// A2. The same change on both sides is no conflict.
pub proof fn same_change(rule: Rule, base: Option<int>, new: int, prefer: Side)
    ensures
        merge_field(rule, base, new, new, prefer) == (Merged { value: new, conflict: false }),
{
}

/// A2. Different changes of an ordinary field are a conflict, decided for the preferred side.
pub proof fn different_changes(base: int, ours: int, theirs: int, prefer: Side)
    requires
        ours != base,
        theirs != base,
        ours != theirs,
    ensures
        merge_field(Rule::Ordinary, Some(base), ours, theirs, prefer).conflict,
        merge_field(Rule::Ordinary, Some(base), ours, theirs, prefer).value
            == (if prefer is Local { ours } else { theirs }),
{
}

/// A2, the exceptions: here different changes are no conflict.
pub proof fn different_changes_without_a_question(base: int, ours: int, theirs: int, prefer: Side)
    requires
        ours != base,
        theirs != base,
        ours != theirs,
    ensures
        merge_field(Rule::RemoteWins, Some(base), ours, theirs, prefer)
            == (Merged { value: theirs, conflict: false }),
        merge_field(Rule::LargerWins, Some(base), ours, theirs, prefer)
            == (Merged { value: if ours > theirs { ours } else { theirs }, conflict: false }),
{
}

// ---- Sets (collections, tags, relations) -----------------------------------

/// `combine`: what remote keeps, plus what local added.
pub open spec fn combine(base: Set<int>, local: Set<int>, remote: Set<int>) -> Set<int> {
    remote.filter(|m: int| local.contains(m) || !base.contains(m)).union(
        local.filter(|m: int| !remote.contains(m) && !base.contains(m)),
    )
}

/// A whole set field in `reconcile`: the shortcuts for one side, else `combine`.
pub open spec fn merge_set(base: Option<Set<int>>, local: Set<int>, remote: Set<int>) -> Set<int> {
    if local == remote || base == Some(local) {
        remote
    } else if base == Some(remote) {
        local
    } else {
        let old = match base {
            Some(old) => old,
            None => Set::empty(),
        };
        combine(old, local, remote)
    }
}

/// What should become of one member: the side that changed it wins.
pub open spec fn member(base: bool, local: bool, remote: bool) -> bool {
    if local != base { local } else { remote }
}

/// A3. Two sides cannot do opposite things to one member of a shared base.
pub proof fn no_opposite_changes(base: bool, local: bool, remote: bool)
    ensures
        !(local != base && remote != base && local != remote),
{
}

/// A1-A3 for sets: each member is decided by itself, and an addition or a removal
/// by either side survives. There is no conflict.
pub proof fn every_member_by_itself(base: Set<int>, local: Set<int>, remote: Set<int>, m: int)
    ensures
        merge_set(Some(base), local, remote).contains(m)
            == member(base.contains(m), local.contains(m), remote.contains(m)),
        local.contains(m) != base.contains(m)
            ==> merge_set(Some(base), local, remote).contains(m) == local.contains(m),
        remote.contains(m) != base.contains(m)
            ==> merge_set(Some(base), local, remote).contains(m) == remote.contains(m),
{
}

/// Without a base nothing can be removed: the result has the members of both.
pub proof fn without_a_base_both_are_kept(local: Set<int>, remote: Set<int>, m: int)
    ensures
        merge_set(None, local, remote).contains(m) == (local.contains(m) || remote.contains(m)),
{
}

/// The extra rule of `combine` for tags: when the manual tag of a name is kept,
/// the automatic tag of that name is dropped.
pub open spec fn manual_tag_wins(kept: Set<int>, manual: int, automatic: int) -> Set<int> {
    if kept.contains(manual) { kept.remove(automatic) } else { kept }
}

/// LIMIT of A3, as Zotero does it: tags of one name are not independent members.
/// Zinc adds the automatic tag, the other side the manual one; Zinc's addition is gone.
pub proof fn limit_automatic_tag_is_dropped(manual: int, automatic: int)
    requires
        manual != automatic,
    ensures
        !manual_tag_wins(
            merge_set(Some(Set::empty()), set![automatic], set![manual]),
            manual,
            automatic,
        ).contains(automatic),
{
    every_member_by_itself(Set::empty(), set![automatic], set![manual], manual);
}

// ---- What is sent -----------------------------------------------------------

/// `patch` for one field: named only if it differs from the base.
pub open spec fn patch(base: int, local: int) -> Option<int> {
    if local == base { None } else { Some(local) }
}

/// A server keeps the fields that a write does not name.
pub open spec fn written(server: int, change: Option<int>) -> int {
    match change {
        Some(value) => value,
        None => server,
    }
}

/// A4. The patch turns the base into the local version. On a server that changed
/// other fields, it keeps those.
pub proof fn patch_rebuilds_and_keeps(base: int, local: int, server: int)
    ensures
        written(base, patch(base, local)) == local,
        local == base ==> written(server, patch(base, local)) == server,
        local != base ==> written(server, patch(base, local)) == local,
{
}

/// `push_once`: patch(pristine, local) plus patch(sent, local) for every sent version.
pub open spec fn push_body(pristine: int, sent: Seq<int>, local: int) -> Option<int> {
    if local != pristine || exists|i: int| 0 <= i < sent.len() && #[trigger] sent[i] != local {
        Some(local)
    } else {
        None
    }
}

/// A4. Whichever of Zinc's versions the server has, the body brings it to the local one.
pub proof fn body_reaches_local(pristine: int, sent: Seq<int>, local: int, server: int)
    requires
        server == pristine || sent.contains(server),
    ensures
        written(server, push_body(pristine, sent, local)) == local,
{
}

/// A4. A field that neither the pristine version nor any sent one has otherwise is left alone.
pub proof fn body_keeps_other_fields(pristine: int, sent: Seq<int>, local: int, server: int)
    requires
        local == pristine,
        forall|i: int| 0 <= i < sent.len() ==> #[trigger] sent[i] == local,
    ensures
        written(server, push_body(pristine, sent, local)) == server,
{
}

// ---- base_after ------------------------------------------------------------

/// One sent version in `base_after`, for a plain field.
pub open spec fn base_step(base: int, sent: int, theirs: int) -> int {
    if sent != base && sent == theirs { theirs } else { base }
}

pub open spec fn base_after(pristine: int, sent: Seq<int>, theirs: int) -> int
    decreases sent.len(),
{
    if sent.len() == 0 {
        pristine
    } else {
        base_step(base_after(pristine, sent.drop_last(), theirs), sent.last(), theirs)
    }
}

/// A5. The result for any number of sent versions, in any order.
pub proof fn base_after_is(pristine: int, sent: Seq<int>, theirs: int)
    ensures
        base_after(pristine, sent, theirs) == (if sent.contains(theirs) { theirs } else { pristine }),
    decreases sent.len(),
{
    if sent.len() > 0 {
        let rest = sent.drop_last();
        base_after_is(pristine, rest, theirs);
        assert(sent =~= rest.push(sent.last()));
        if rest.contains(theirs) {
            let i = choose|i: int| 0 <= i < rest.len() && rest[i] == theirs;
            assert(sent[i] == theirs);
        }
        if sent.last() == theirs {
            assert(sent[sent.len() - 1] == theirs);
        }
        if sent.contains(theirs) && sent.last() != theirs {
            let i = choose|i: int| 0 <= i < sent.len() && sent[i] == theirs;
            assert(rest[i] == theirs);
        }
    }
}

/// A5. The other side has the version that arrived: that is the base. It has the
/// pristine version, so none arrived: that is the base. A new object (no pristine
/// version) starts from the first one sent.
pub proof fn base_after_finds_what_arrived(pristine: int, sent: Seq<int>, k: int)
    requires
        0 <= k < sent.len(),
    ensures
        base_after(pristine, sent, sent[k]) == sent[k],
        base_after(pristine, sent, pristine) == pristine,
        base_after(sent[0], sent.drop_first(), sent[k]) == sent[k],
{
    base_after_is(pristine, sent, sent[k]);
    base_after_is(pristine, sent, pristine);
    base_after_is(sent[0], sent.drop_first(), sent[k]);
    if k > 0 {
        assert(sent.drop_first()[k - 1] == sent[k]);
    }
}

/// `majority`: the members that at least two of three sets have.
pub open spec fn majority(a: Set<int>, b: Set<int>, c: Set<int>) -> Set<int> {
    a.intersect(b).union(a.intersect(c)).union(b.intersect(c))
}

pub open spec fn set_base_after(pristine: Set<int>, sent: Seq<Set<int>>, theirs: Set<int>) -> Set<int>
    decreases sent.len(),
{
    if sent.len() == 0 {
        pristine
    } else {
        let base = set_base_after(pristine, sent.drop_last(), theirs);
        if sent.last() == base { base } else { majority(base, sent.last(), theirs) }
    }
}

/// Some sent version has this member otherwise than the pristine one.
pub open spec fn was_changed(pristine: Set<int>, sent: Seq<Set<int>>, m: int) -> bool {
    exists|i: int| 0 <= i < sent.len() && (#[trigger] sent[i]).contains(m) != pristine.contains(m)
}

/// A5 for one member: theirs if any sent version changed it, else the pristine state.
pub proof fn set_base_after_member(pristine: Set<int>, sent: Seq<Set<int>>, theirs: Set<int>, m: int)
    ensures
        set_base_after(pristine, sent, theirs).contains(m) == (if was_changed(pristine, sent, m) {
            theirs.contains(m)
        } else {
            pristine.contains(m)
        }),
    decreases sent.len(),
{
    if sent.len() > 0 {
        let rest = sent.drop_last();
        set_base_after_member(pristine, rest, theirs, m);
        assert(sent[sent.len() - 1] == sent.last());
        if was_changed(pristine, rest, m) {
            let i = choose|i: int|
                0 <= i < rest.len() && (#[trigger] rest[i]).contains(m) != pristine.contains(m);
            assert(sent[i] == rest[i]);
        } else if was_changed(pristine, sent, m) {
            let i = choose|i: int|
                0 <= i < sent.len() && (#[trigger] sent[i]).contains(m) != pristine.contains(m);
            if i < sent.len() - 1 {
                assert(rest[i] == sent[i]);
            }
        }
    }
}

/// A5 for a whole set field: the same two results as for a plain field.
pub proof fn set_base_after_finds_what_arrived(pristine: Set<int>, sent: Seq<Set<int>>, k: int)
    requires
        0 <= k < sent.len(),
    ensures
        set_base_after(pristine, sent, sent[k]) == sent[k],
        set_base_after(pristine, sent, pristine) == pristine,
{
    assert forall|m: int| #[trigger] set_base_after(pristine, sent, sent[k]).contains(m)
        == sent[k].contains(m) by {
        set_base_after_member(pristine, sent, sent[k], m);
        if !was_changed(pristine, sent, m) {
            assert(sent[k].contains(m) == pristine.contains(m));
        }
    }
    assert forall|m: int| #[trigger] set_base_after(pristine, sent, pristine).contains(m)
        == pristine.contains(m) by {
        set_base_after_member(pristine, sent, pristine, m);
    }
    assert(set_base_after(pristine, sent, sent[k]) =~= sent[k]);
    assert(set_base_after(pristine, sent, pristine) =~= pristine);
}

/// A5 + A1. When the other side has only what Zinc had or sent, the merge keeps
/// Zinc's value and asks nothing: an edit that was undone here is not lost.
pub proof fn own_writes_never_win(
    rule: Rule,
    pristine: int,
    sent: Seq<int>,
    ours: int,
    theirs: int,
    prefer: Side,
)
    requires
        theirs == pristine || sent.contains(theirs),
    ensures
        merge_field(rule, Some(base_after(pristine, sent, theirs)), ours, theirs, prefer)
            == (Merged { value: ours, conflict: false }),
{
    base_after_is(pristine, sent, theirs);
}

/// LIMIT of A5: Zinc sent 1, it arrived, the answer was lost, someone set 0 again.
/// That looks like "never arrived": Zinc keeps 1 and asks nothing.
pub proof fn limit_setting_back_looks_like_never_arrived(prefer: Side)
    ensures
        merge_field(Rule::Ordinary, Some(base_after(0, seq![1int], 0)), 1, 0, prefer)
            == (Merged { value: 1, conflict: false }),
{
    base_after_is(0, seq![1int], 0);
}

/// LIMIT of A5: Zinc sent 1, it never arrived, the edit was undone here, someone
/// else set 1. That looks like Zinc's own write: Zinc's 0 wins and asks nothing.
pub proof fn limit_the_same_value_looks_like_our_own(prefer: Side)
    ensures
        merge_field(Rule::Ordinary, Some(base_after(0, seq![1int], 1)), 0, 1, prefer)
            == (Merged { value: 0, conflict: false }),
{
    assert(seq![1int][0] == 1);
    base_after_is(0, seq![1int], 1);
}

// ============================================================================
// B. One object with one plain field, between Zinc and zotero.org.
// ============================================================================

/// What a push holds in memory: the value and queue number it read, and the
/// object version it knew then.
pub struct Push {
    pub val: int,
    pub seq: nat,
    pub version: nat,
}

pub enum Reply {
    Written(nat),
    Unchanged,
    /// Refused for certain: 412, or listed under `failed`. Nothing was applied.
    Refused,
}

/// Where the sync is. All of this is lost when the program stops.
/// `added`: this attempt added the note of what it sends.
pub enum Mem {
    Idle,
    /// Push: the body was built. The flag says that it would name nothing.
    Built(Push, bool),
    /// `note_sent` has committed.
    Noted(Push, bool),
    /// The request is on its way.
    Waiting(Push, bool),
    Answered(Push, Reply, bool),
    /// `note_accepted` has committed, or the refused note is gone.
    Recorded(Push, bool),
    /// Pull: the object was read at `version`, the library being at `library`.
    Fetched { data: int, version: nat, library: nat },
    /// The one transaction of `apply_changes` has committed.
    Applied { library: nat },
}

pub struct St {
    // The database: survives a stop.
    pub here: int,
    /// The `sync_outbox` entry, as its `seq`.
    pub queued: Option<nat>,
    pub pristine: Option<int>,
    pub sent: Seq<int>,
    /// `websync_versions`
    pub known: nat,
    /// The library version of the last completed pull.
    pub since: nat,
    pub next_seq: nat,
    /// Rows of `sync_conflicts`.
    pub conflicts: nat,
    // zotero.org
    pub server: int,
    pub version: nat,
    pub library: nat,
    /// Every request ever sent as (value, version): one may arrive at any later time.
    pub flying: Set<(int, nat)>,
    pub mem: Mem,
    // Only for the proof; the code has nothing like these.
    /// The server changed by other hands (or by a request that Zinc no longer
    /// waited for) and Zinc has not read that version.
    pub unseen: bool,
    /// What the person last typed here, when Zinc had read all that was on the
    /// server, until someone else changes the field. Set from the action alone.
    pub intent: Option<int>,
}

pub enum Action {
    Edit(int),
    OtherEdit(int),
    /// Some other object of the library changes.
    OtherObject,
    Stop,
    Build { seq: nat },
    NothingNew,
    Note,
    Post,
    /// The awaited request reaches the server, which may refuse it for any reason.
    /// Its answer reaches Zinc or not (5xx, cut answer).
    Arrive { refuse: bool, unchanged: bool, answered: bool },
    NoAnswer,
    /// A request that Zinc gave up on (or a copy of one) reaches the server now.
    LateArrival { val: int, version: nat },
    Record,
    Complete,
    Fetch,
    PullNothing,
    Apply { rule: Rule, prefer: Side, keep: bool },
    RecordSince,
}

pub open spec fn enabled(s: St, a: Action) -> bool {
    match a {
        Action::Edit(_) | Action::OtherEdit(_) | Action::OtherObject | Action::Stop => true,
        // The queue number is read before the object, so it can be an older one.
        Action::Build { seq } => s.mem is Idle && s.queued is Some && seq <= s.queued->0,
        Action::NothingNew => s.mem is Built && s.mem->Built_1,
        Action::Note => s.mem is Built && !s.mem->Built_1,
        Action::Post => s.mem is Noted,
        Action::Arrive { .. } => s.mem is Waiting,
        Action::NoAnswer => s.mem is Waiting,
        Action::LateArrival { val, version } => s.flying.contains((val, version)) && version >= s.version,
        Action::Record => s.mem is Answered,
        Action::Complete => s.mem is Recorded,
        // What a pull reads: listed since `since`, and newer than the known version.
        Action::Fetch => s.mem is Idle && s.known < s.version && s.since < s.version,
        Action::PullNothing => s.mem is Idle && s.known >= s.version,
        Action::Apply { .. } => s.mem is Fetched,
        Action::RecordSince => s.mem is Applied,
    }
}

/// The server takes a new value.
pub open spec fn server_write(s: St, val: int) -> St {
    St { server: val, version: s.library + 1, library: s.library + 1, ..s }
}

/// Delete the queue entry up to `seq`; the trigger then drops `pristine` and `sent`.
pub open spec fn dequeue(s: St, seq: nat) -> St {
    if s.queued is Some && s.queued->0 <= seq {
        St { queued: None, pristine: None, sent: Seq::empty(), ..s }
    } else {
        s
    }
}

/// `settle` and the write of its result.
pub open spec fn settle(s: St, data: int, rule: Rule, prefer: Side, keep: bool) -> St {
    if s.queued is None {
        St { here: data, ..s }
    } else {
        let base = base_after(s.pristine->0, s.sent, data);
        let merge = merge_field(rule, Some(base), s.here, data, prefer);
        let merged = merge.value;
        let conflicts = if merge.conflict { s.conflicts + 1 } else { s.conflicts };
        // `keep`: a moved linked file is still to be sent.
        if merged != data || keep {
            St { here: merged, conflicts, pristine: Some(data), sent: Seq::empty(), ..s }
        } else {
            St { here: merged, conflicts, queued: None, pristine: None, sent: Seq::empty(), ..s }
        }
    }
}

pub open spec fn next(s: St, a: Action) -> St {
    match a {
        Action::Edit(v) => St {
            here: v,
            queued: Some(s.next_seq),
            next_seq: s.next_seq + 1,
            // The trigger stores the old value before the first unsent change.
            pristine: if s.queued is None { Some(s.here) } else { s.pristine },
            intent: if s.unseen { None } else { Some(v) },
            ..s
        },
        Action::OtherEdit(v) => St { unseen: true, intent: None, ..server_write(s, v) },
        Action::OtherObject => St { library: s.library + 1, ..s },
        Action::Stop => St { mem: Mem::Idle, ..s },
        Action::Build { seq } => {
            let nothing_new = s.pristine == Some(s.here)
                && forall|i: int| 0 <= i < s.sent.len() ==> #[trigger] s.sent[i] == s.here;
            St { mem: Mem::Built(Push { val: s.here, seq, version: s.known }, nothing_new), ..s }
        },
        Action::NothingNew => {
            let p = s.mem->Built_0;
            St { mem: Mem::Idle, ..dequeue(s, p.seq) }
        },
        Action::Note => {
            let p = s.mem->Built_0;
            let added = !s.sent.contains(p.val);
            let sent = if added { s.sent.push(p.val) } else { s.sent };
            St { sent, mem: Mem::Noted(p, added), ..s }
        },
        Action::Post => {
            let p = s.mem->Noted_0;
            St { flying: s.flying.insert((p.val, p.version)), mem: Mem::Waiting(p, s.mem->Noted_1), ..s }
        },
        Action::Arrive { refuse, unchanged, answered } => {
            let p = s.mem->Waiting_0;
            let (t, reply) = if refuse || p.version < s.version {
                (s, Reply::Refused)
            } else if unchanged && p.val == s.server {
                (s, Reply::Unchanged)
            } else {
                (server_write(s, p.val), Reply::Written(s.library + 1))
            };
            let mem = if answered { Mem::Answered(p, reply, s.mem->Waiting_1) } else { Mem::Idle };
            St { mem, ..t }
        },
        Action::NoAnswer => St { mem: Mem::Idle, ..s },
        Action::LateArrival { val, version } => St { unseen: true, intent: None, ..server_write(s, val) },
        Action::Record => {
            let p = s.mem->Answered_0;
            let taken = St { pristine: Some(p.val), sent: Seq::empty(), mem: Mem::Recorded(p, true), ..s };
            match s.mem->Answered_1 {
                Reply::Written(v) => St { known: v, ..taken },
                Reply::Unchanged => taken,
                // `forget_sent`: the note that this attempt added is the last one.
                Reply::Refused => St {
                    sent: if s.mem->Answered_2 { s.sent.drop_last() } else { s.sent },
                    mem: Mem::Recorded(p, false),
                    ..s
                },
            }
        },
        Action::Complete => {
            let p = s.mem->Recorded_0;
            if s.mem->Recorded_1 {
                St { mem: Mem::Idle, ..dequeue(s, p.seq) }
            } else {
                St { mem: Mem::Idle, ..s }
            }
        },
        Action::Fetch => St {
            mem: Mem::Fetched { data: s.server, version: s.version, library: s.library },
            ..s
        },
        Action::PullNothing => St { since: s.library, ..s },
        Action::Apply { rule, prefer, keep } => {
            let version = s.mem->Fetched_version;
            St {
                known: version,
                mem: Mem::Applied { library: s.mem->Fetched_library },
                unseen: if version == s.version { false } else { s.unseen },
                ..settle(s, s.mem->Fetched_data, rule, prefer, keep)
            }
        },
        Action::RecordSince => St { since: s.mem->Applied_library, mem: Mem::Idle, ..s },
    }
}

// ---- The invariant ---------------------------------------------------------

/// A push under way: the entry is still there, and if no edit came after the
/// one it read, the value here is still the one it holds.
pub open spec fn pushing(s: St, p: Push) -> bool {
    &&& s.queued is Some
    &&& p.seq < s.next_seq
    &&& s.queued->0 <= p.seq ==> s.here == p.val
}

/// The note of this attempt is the last one, and the others explain the server.
pub open spec fn removable(s: St, p: Push) -> bool {
    &&& s.sent.len() > 0
    &&& s.sent.last() == p.val
    &&& !s.sent.drop_last().contains(p.val)
    &&& !s.unseen && s.queued is Some
        ==> s.server == s.pristine->0 || s.sent.drop_last().contains(s.server)
}

pub open spec fn mem_inv(s: St) -> bool {
    match s.mem {
        Mem::Idle => true,
        Mem::Built(p, nothing_new) => {
            &&& pushing(s, p)
            &&& p.version == s.known
            &&& nothing_new ==> s.pristine == Some(p.val)
                && forall|i: int| 0 <= i < s.sent.len() ==> #[trigger] s.sent[i] == p.val
        },
        Mem::Noted(p, added) | Mem::Waiting(p, added) => {
            &&& pushing(s, p)
            &&& p.version == s.known
            &&& s.sent.contains(p.val)
            &&& added ==> removable(s, p)
        },
        Mem::Answered(p, reply, added) => {
            &&& pushing(s, p)
            &&& match reply {
                Reply::Written(v) => {
                    &&& s.since < v <= s.version
                    &&& v == s.version ==> !s.unseen
                    &&& !s.unseen ==> s.server == p.val
                },
                Reply::Unchanged => !s.unseen ==> s.server == p.val,
                Reply::Refused => added ==> removable(s, p),
            }
        },
        Mem::Recorded(p, accepted) => pushing(s, p) && (accepted && !s.unseen ==> s.server == p.val),
        Mem::Fetched { data, version, library } => {
            &&& s.known < version <= library <= s.library
            &&& s.since < version <= s.version
            &&& version == s.version ==> s.server == data
            &&& version != s.version ==> s.version > library && s.unseen
        },
        Mem::Applied { library } => {
            &&& library <= s.library
            &&& s.known < s.version ==> library < s.version
        },
    }
}

pub open spec fn inv(s: St) -> bool {
    &&& s.known <= s.version <= s.library
    &&& s.since <= s.library
    &&& s.queued is Some <==> s.pristine is Some
    &&& s.queued is None ==> s.sent.len() == 0
    &&& s.queued is Some ==> s.queued->0 < s.next_seq
    // A change that is newer than the known version is also newer than `since`.
    &&& s.known < s.version ==> s.since < s.version
    // What Zinc has not read is newer than the known version.
    &&& s.unseen ==> s.known < s.version
    &&& forall|v: int, k: nat| #[trigger] s.flying.contains((v, k))
        ==> k <= s.version && (k == s.version ==> !s.unseen)
    // With nothing unread, the server has only what Zinc gave it or had from it.
    &&& !s.unseen && s.queued is None ==> s.here == s.server
    &&& !s.unseen && s.queued is Some
        ==> s.server == s.pristine->0 || s.sent.contains(s.server)
    // What the person typed is what is here.
    &&& s.intent is Some ==> !s.unseen && s.here == s.intent->0
    &&& mem_inv(s)
}

/// Everything in step, nothing queued.
pub open spec fn init(value: int) -> St {
    St {
        here: value,
        queued: None,
        pristine: None,
        sent: Seq::empty(),
        known: 1,
        since: 1,
        next_seq: 0,
        conflicts: 0,
        server: value,
        version: 1,
        library: 1,
        flying: Set::empty(),
        mem: Mem::Idle,
        unseen: false,
        intent: None,
    }
}

pub proof fn init_holds(value: int)
    ensures
        inv(init(value)),
{
}

proof fn pushed_stays(s: Seq<int>, v: int)
    ensures
        s.push(v).contains(v),
        s.push(v).drop_last() == s,
        forall|x: int| s.contains(x) ==> #[trigger] s.push(v).contains(x),
{
    assert(s.push(v)[s.len() as int] == v);
    assert(s.push(v).drop_last() =~= s);
    assert forall|x: int| s.contains(x) implies #[trigger] s.push(v).contains(x) by {
        let i = choose|i: int| 0 <= i < s.len() && s[i] == x;
        assert(s.push(v)[i] == x);
    }
}

/// The invariant is kept by every step.
pub proof fn step_keeps(s: St, a: Action)
    requires
        inv(s),
        enabled(s, a),
    ensures
        inv(next(s, a)),
{
    match a {
        Action::Note => {
            pushed_stays(s.sent, s.mem->Built_0.val);
        },
        Action::NothingNew => {
            if !s.unseen && s.sent.contains(s.server) {
                let i = choose|i: int| 0 <= i < s.sent.len() && s.sent[i] == s.server;
                assert(s.sent[i] == s.mem->Built_0.val);
            }
        },
        Action::Apply { rule, prefer, keep } => {
            let data = s.mem->Fetched_data;
            if s.queued is Some {
                base_after_is(s.pristine->0, s.sent, data);
            }
        },
        _ => {},
    }
}

pub open spec fn run(s: St, actions: Seq<Action>) -> St
    decreases actions.len(),
{
    if actions.len() == 0 {
        s
    } else {
        next(run(s, actions.drop_last()), actions.last())
    }
}

/// Every action was possible when it was taken.
pub open spec fn possible(s: St, actions: Seq<Action>) -> bool
    decreases actions.len(),
{
    actions.len() == 0 || (possible(s, actions.drop_last()) && enabled(
        run(s, actions.drop_last()),
        actions.last(),
    ))
}

/// The invariant holds after traces of any length, from any state that has it.
pub proof fn every_trace(s: St, actions: Seq<Action>)
    requires
        inv(s),
        possible(s, actions),
    ensures
        inv(run(s, actions)),
    decreases actions.len(),
{
    if actions.len() > 0 {
        every_trace(s, actions.drop_last());
        step_keeps(run(s, actions.drop_last()), actions.last());
    }
}

// ---- Safety ----------------------------------------------------------------

/// B1. An edit made here is never forgotten: while the values differ, the queue
/// has an entry, or the next pull will list the object.
pub proof fn edit_not_forgotten(s: St)
    requires
        inv(s),
        s.here != s.server,
    ensures
        s.queued is Some || (s.known < s.version && s.since < s.version),
{
}

/// B2. Nothing queued and the known version current: both values are equal.
pub proof fn at_rest_both_are_equal(s: St)
    requires
        inv(s),
        s.queued is None,
        s.known == s.version,
    ensures
        s.here == s.server,
{
}

/// B3. A request of Zinc changes the server only when there is nothing on it that
/// Zinc has not read. This covers late and repeated requests.
pub proof fn unread_change_not_overwritten(s: St, a: Action)
    requires
        inv(s),
        enabled(s, a),
        !(a is OtherEdit),
        next(s, a).server != s.server,
    ensures
        !s.unseen,
{
}

/// B4. With nothing unread on the server, only the person changes the value here.
pub proof fn only_an_edit_changes_zinc(s: St, a: Action)
    requires
        inv(s),
        enabled(s, a),
        !s.unseen,
        !(a is Edit),
    ensures
        next(s, a).here == s.here,
{
    if a is Apply && s.queued is Some {
        base_after_is(s.pristine->0, s.sent, s.mem->Fetched_data);
    }
}

/// An edit is stored and queued, whatever the sync is doing.
pub proof fn edit_is_stored(s: St, v: int)
    ensures
        next(s, Action::Edit(v)).here == v,
        next(s, Action::Edit(v)).queued is Some,
{
}

/// Nobody edits the field, here or elsewhere, and no late request arrives.
pub open spec fn field_left_alone(a: Action) -> bool {
    !(a is Edit || a is OtherEdit || a is LateArrival)
}

/// The latest edit survives any later steps, and is what the server has once the
/// sync is at rest. For an edit made when Zinc had read all that was there.
pub proof fn latest_edit_survives(s: St, v: int, later: Seq<Action>)
    requires
        inv(s),
        !s.unseen,
        possible(next(s, Action::Edit(v)), later),
        forall|i: int| 0 <= i < later.len() ==> field_left_alone(#[trigger] later[i]),
    ensures
        inv(run(next(s, Action::Edit(v)), later)),
        run(next(s, Action::Edit(v)), later).intent == Some(v),
        run(next(s, Action::Edit(v)), later).here == v,
        ({
            let t = run(next(s, Action::Edit(v)), later);
            t.queued is None && t.known == t.version ==> t.server == v
        }),
    decreases later.len(),
{
    let start = next(s, Action::Edit(v));
    step_keeps(s, Action::Edit(v));
    every_trace(start, later);
    if later.len() > 0 {
        latest_edit_survives(s, v, later.drop_last());
        assert(field_left_alone(later[later.len() - 1]));
    }
}

/// A change made only by someone else is taken over: the value here still equals
/// the base, or nothing is queued.
pub proof fn other_change_is_taken(s: St, rule: Rule, prefer: Side, keep: bool)
    requires
        inv(s),
        s.mem is Fetched,
        s.queued is None || s.here == base_after(s.pristine->0, s.sent, s.mem->Fetched_data),
    ensures
        next(s, Action::Apply { rule, prefer, keep }).here == s.mem->Fetched_data,
        next(s, Action::Apply { rule, prefer, keep }).conflicts == s.conflicts,
{
}

/// Both sides changed the field differently: it is recorded, and the preferred
/// side's value is used.
pub proof fn both_changed_is_recorded(s: St, prefer: Side, keep: bool)
    requires
        inv(s),
        s.mem is Fetched,
        s.queued is Some,
        s.here != base_after(s.pristine->0, s.sent, s.mem->Fetched_data),
        s.mem->Fetched_data != base_after(s.pristine->0, s.sent, s.mem->Fetched_data),
        s.here != s.mem->Fetched_data,
    ensures
        next(s, Action::Apply { rule: Rule::Ordinary, prefer, keep }).conflicts == s.conflicts + 1,
        next(s, Action::Apply { rule: Rule::Ordinary, prefer, keep }).here
            == (if prefer is Local { s.here } else { s.mem->Fetched_data }),
{
}

// ---- Progress --------------------------------------------------------------

/// A pull with no other events.
pub open spec fn pulled(s: St, rule: Rule, prefer: Side, keep: bool) -> St {
    if s.known < s.version {
        next(next(next(s, Action::Fetch), Action::Apply { rule, prefer, keep }), Action::RecordSince)
    } else {
        next(s, Action::PullNothing)
    }
}

/// A push with no other events: the server accepts and the answer arrives.
pub open spec fn pushed(s: St) -> St {
    if s.queued is None {
        s
    } else {
        let built = next(s, Action::Build { seq: s.queued->0 });
        if built.mem->Built_1 {
            next(built, Action::NothingNew)
        } else {
            let waiting = next(next(built, Action::Note), Action::Post);
            let answered = next(
                waiting,
                Action::Arrive { refuse: false, unchanged: true, answered: true },
            );
            next(next(answered, Action::Record), Action::Complete)
        }
    }
}

/// One step of a trace: it must be possible when it is taken.
proof fn take(s: St, a: Action) -> (t: St)
    requires
        inv(s),
        enabled(s, a),
    ensures
        t == next(s, a),
        inv(t),
{
    step_keeps(s, a);
    next(s, a)
}

/// Progress: with no new edits and no faults, one pull and one push end with an
/// empty queue and equal values. Every step taken is possible (`take`).
pub proof fn one_pull_and_one_push_finish(s: St, rule: Rule, prefer: Side, keep: bool)
    requires
        inv(s),
        s.mem is Idle,
    ensures
        pushed(pulled(s, rule, prefer, keep)).queued is None,
        pushed(pulled(s, rule, prefer, keep)).here == pushed(pulled(s, rule, prefer, keep)).server,
        pushed(pulled(s, rule, prefer, keep)).known == pushed(pulled(s, rule, prefer, keep)).version,
{
    let mut t = s;
    if t.known < t.version {
        t = take(t, Action::Fetch);
        t = take(t, Action::Apply { rule, prefer, keep });
        t = take(t, Action::RecordSince);
    } else {
        t = take(t, Action::PullNothing);
    }
    assert(t == pulled(s, rule, prefer, keep));
    assert(t.mem is Idle && t.known == t.version && !t.unseen);
    let ghost after_pull = t;
    if t.queued is Some {
        t = take(t, Action::Build { seq: t.queued->0 });
        if t.mem->Built_1 {
            t = take(t, Action::NothingNew);
        } else {
            t = take(t, Action::Note);
            t = take(t, Action::Post);
            t = take(t, Action::Arrive { refuse: false, unchanged: true, answered: true });
            t = take(t, Action::Record);
            t = take(t, Action::Complete);
        }
    }
    assert(t == pushed(after_pull));
}

// ---- Traces ----------------------------------------------------------------

/// Edit 0 -> 1 here and send it; the server has it.
proof fn sent_and_arrived(answered: bool) -> (s: St)
    ensures
        inv(s),
        s.here == 1 && s.server == 1 && s.sent == seq![1int],
        s.queued == Some(0nat) && s.pristine == Some(0int) && s.next_seq == 1,
        s.known == 1 && s.since == 1 && s.version == 2 && s.library == 2,
        !s.unseen && s.conflicts == 0,
        answered ==> s.mem == Mem::Answered(Push { val: 1, seq: 0, version: 1 }, Reply::Written(2), true),
        !answered ==> s.mem == Mem::Idle,
{
    init_holds(0);
    let s = take(init(0), Action::Edit(1));
    let s = take(s, Action::Build { seq: 0 });
    let s = take(s, Action::Note);
    assert(s.sent =~= seq![1int]);
    let s = take(s, Action::Post);
    take(s, Action::Arrive { refuse: false, unchanged: false, answered })
}

/// The case that broke before: the edit arrives, the answer is lost, the edit is
/// undone here. The pull keeps 0 and the next push writes it to the server.
pub proof fn undo_after_a_lost_answer_reaches_the_server()
{
    let s = sent_and_arrived(false);
    let s = take(s, Action::Edit(0));
    let s = take(s, Action::Fetch);
    base_after_is(0, seq![1int], 1);
    assert(seq![1int][0] == 1);
    let s = take(s, Action::Apply { rule: Rule::Ordinary, prefer: Side::Remote, keep: false });
    assert(s.here == 0 && s.queued is Some && s.pristine == Some(1int));
    let s = take(s, Action::RecordSince);
    let s = take(s, Action::Build { seq: 1 });
    let s = take(s, Action::Note);
    let s = take(s, Action::Post);
    let s = take(s, Action::Arrive { refuse: false, unchanged: false, answered: true });
    assert(s.server == 0 && s.here == 0);
}

/// Zinc stops after `note_accepted`, before the queue is cleared. A later change
/// by someone else is taken over.
pub proof fn stop_after_the_answer_is_saved_keeps_the_other_change()
{
    let s = sent_and_arrived(true);
    let s = take(s, Action::Record);
    let s = take(s, Action::Stop);
    let s = take(s, Action::OtherEdit(0));
    let s = take(s, Action::Fetch);
    base_after_is(1, Seq::empty(), 0);
    let s = take(s, Action::Apply { rule: Rule::Ordinary, prefer: Side::Remote, keep: false });
    assert(s.here == 0 && s.queued is None);
}

/// HISTORICAL counterexample, fixed by `note_accepted`: the version was recorded
/// alone, and Zinc stopped. The state that this left breaks the invariant: someone
/// else's 0 then looks like "never arrived", and Zinc's 1 goes over it.
pub proof fn historical_counterexample_version_recorded_alone()
{
    let s = sent_and_arrived(true);
    let old = St { known: 2, mem: Mem::Idle, ..s };
    let s = next(next(old, Action::OtherEdit(0)), Action::Fetch);
    base_after_is(0, seq![1int], 0);
    let s = next(s, Action::Apply { rule: Rule::Ordinary, prefer: Side::Remote, keep: false });
    assert(s.here == 1 && s.queued is Some && s.conflicts == 0);
    let s = next(next(s, Action::RecordSince), Action::Build { seq: 0 });
    assert(!s.mem->Built_1);
    let s = next(next(s, Action::Note), Action::Post);
    let s = next(s, Action::Arrive { refuse: false, unchanged: false, answered: true });
    assert(s.server == 1);
}

/// LIMIT: another person's 2 is unread. The person here types 1, then 0 again,
/// which is the base: the pull takes 2 and records nothing.
pub proof fn limit_undo_while_a_change_is_unread()
{
    init_holds(0);
    let s = take(init(0), Action::OtherEdit(2));
    let s = take(s, Action::Edit(1));
    let s = take(s, Action::Edit(0));
    let s = take(s, Action::Fetch);
    base_after_is(0, Seq::empty(), 2);
    let s = take(s, Action::Apply { rule: Rule::Ordinary, prefer: Side::Local, keep: false });
    assert(s.here == 2 && s.conflicts == 0);
}

/// COUNTEREXAMPLE, needs a server that applies a request after a later one.
/// Zinc gives up on a write of 1, undoes to 0 and syncs that; then the first
/// request arrives, and the next pull undoes the undo.
pub proof fn counterexample_late_request()
{
    init_holds(0);
    let s = take(init(0), Action::Edit(1));
    let s = take(s, Action::Build { seq: 0 });
    let s = take(s, Action::Note);
    assert(s.sent =~= seq![1int]);
    let s = take(s, Action::Post);
    let s = take(s, Action::NoAnswer);
    let s = take(s, Action::Edit(0));
    assert(s.sent[0] == 1);
    let s = take(s, Action::Build { seq: 1 });
    let s = take(s, Action::Note);
    assert(s.sent.contains(0)) by {
        assert(s.sent =~= seq![1int, 0int]);
        assert(s.sent[1] == 0);
    }
    let s = take(s, Action::Post);
    let s = take(s, Action::Arrive { refuse: false, unchanged: true, answered: true });
    let s = take(s, Action::Record);
    let s = take(s, Action::Complete);
    assert(s.here == 0 && s.server == 0 && s.queued is None);
    assert(s.flying.contains((1int, 1nat)));
    let s = take(s, Action::LateArrival { val: 1, version: 1 });
    let s = take(s, Action::Fetch);
    let s = take(s, Action::Apply { rule: Rule::Ordinary, prefer: Side::Remote, keep: false });
    assert(s.here == 1 && s.queued is None);
}

// ============================================================================
// C. Creating and deleting one object that only Zinc touches.
//
// `build_push` drops a deletion only when `may_be_there` is false. Here a request
// arrives at once or never, and zotero.org does not answer "unchanged" for an
// object whose version Zinc does not have.
// ============================================================================

pub enum ExMem {
    Idle,
    Built(nat),
    /// The flag: this attempt added the note.
    Noted(nat, bool),
    /// Flags: accepted, added.
    Answered(nat, bool, bool),
    Recorded(nat, bool),
    Erasing(nat),
    Erased(nat),
    Forgotten(nat),
    Fetched,
}

pub struct Ex {
    /// The key was used.
    pub created: bool,
    pub here: bool,
    pub queued: Option<nat>,
    pub next_seq: nat,
    /// A row in `websync_versions`, in `sync_base`, in `sync_sent`.
    pub known: bool,
    pub base: bool,
    pub sent: bool,
    pub server: bool,
    pub mem: ExMem,
}

pub enum ExAction {
    Create,
    Change,
    Delete,
    Stop,
    Build { seq: nat },
    /// The body would name nothing: the entry is completed without a request.
    NothingNew,
    Note,
    Send { arrives: bool, answered: bool },
    /// `note_accepted`, or `forget_sent` after a refusal.
    Record,
    Complete,
    BuildErase { seq: nat },
    Drop { seq: nat },
    SendErase { arrives: bool, answered: bool },
    Forget,
    CompleteErase,
    Fetch,
    /// `later`: the deletion here is dated after the server's copy.
    Apply { keep: bool, later: bool },
}

pub open spec fn may_be_there(s: Ex) -> bool {
    s.base || s.known || s.sent
}

pub open spec fn ex_enabled(s: Ex, a: ExAction) -> bool {
    match a {
        ExAction::Create => !s.created,
        ExAction::Change | ExAction::Delete => s.here,
        ExAction::Stop => true,
        ExAction::Build { seq } => s.mem is Idle && s.here && s.queued is Some && seq <= s.queued->0,
        ExAction::NothingNew => s.mem is Built && s.known,
        ExAction::Note => s.mem is Built,
        ExAction::Send { .. } => s.mem is Noted,
        ExAction::Record => s.mem is Answered,
        ExAction::Complete => s.mem is Recorded,
        ExAction::BuildErase { seq } => s.mem is Idle && !s.here && s.queued is Some
            && seq <= s.queued->0 && may_be_there(s),
        ExAction::Drop { seq } => s.mem is Idle && !s.here && s.queued is Some
            && seq <= s.queued->0 && !may_be_there(s),
        ExAction::SendErase { .. } => s.mem is Erasing,
        ExAction::Forget => s.mem is Erased,
        ExAction::CompleteErase => s.mem is Forgotten,
        // More pulls than the code makes: any object that the server has.
        ExAction::Fetch => s.mem is Idle && s.server,
        ExAction::Apply { .. } => s.mem is Fetched,
    }
}

pub open spec fn ex_dequeue(s: Ex, seq: nat) -> Ex {
    if s.queued is Some && s.queued->0 <= seq {
        Ex { queued: None, sent: false, ..s }
    } else {
        s
    }
}

pub open spec fn ex_queue(s: Ex) -> Ex {
    Ex { queued: Some(s.next_seq), next_seq: s.next_seq + 1, ..s }
}

pub open spec fn ex_next(s: Ex, a: ExAction) -> Ex {
    match a {
        ExAction::Create => ex_queue(Ex { created: true, here: true, ..s }),
        ExAction::Change => ex_queue(s),
        ExAction::Delete => ex_queue(Ex { here: false, ..s }),
        ExAction::Stop => Ex { mem: ExMem::Idle, ..s },
        ExAction::Build { seq } => Ex { mem: ExMem::Built(seq), ..s },
        ExAction::NothingNew => Ex { base: true, mem: ExMem::Idle, ..ex_dequeue(s, s.mem->Built_0) },
        ExAction::Note => Ex { sent: true, mem: ExMem::Noted(s.mem->Built_0, !s.sent), ..s },
        ExAction::Send { arrives, answered } => {
            // An object that the server has is newer than a write with version 0.
            let accepted = arrives && !(s.server && !s.known);
            let mem = if answered {
                ExMem::Answered(s.mem->Noted_0, accepted, s.mem->Noted_1)
            } else {
                ExMem::Idle
            };
            Ex { server: s.server || accepted, mem, ..s }
        },
        ExAction::Record => {
            let (seq, accepted) = (s.mem->Answered_0, s.mem->Answered_1);
            Ex {
                known: s.known || accepted,
                sent: s.sent && !accepted && !s.mem->Answered_2,
                mem: ExMem::Recorded(seq, accepted),
                ..s
            }
        },
        ExAction::Complete => if s.mem->Recorded_1 {
            Ex { base: true, mem: ExMem::Idle, ..ex_dequeue(s, s.mem->Recorded_0) }
        } else {
            Ex { mem: ExMem::Idle, ..s }
        },
        ExAction::BuildErase { seq } => Ex { mem: ExMem::Erasing(seq), ..s },
        ExAction::Drop { seq } => ex_dequeue(s, seq),
        ExAction::SendErase { arrives, answered } => Ex {
            server: s.server && !arrives,
            mem: if arrives && answered { ExMem::Erased(s.mem->Erasing_0) } else { ExMem::Idle },
            ..s
        },
        ExAction::Forget => Ex { known: false, mem: ExMem::Forgotten(s.mem->Erased_0), ..s },
        ExAction::CompleteErase => Ex { base: false, mem: ExMem::Idle, ..ex_dequeue(s, s.mem->Forgotten_0) },
        ExAction::Fetch => Ex { mem: ExMem::Fetched, ..s },
        ExAction::Apply { keep, later } => {
            let read = Ex { known: true, base: true, mem: ExMem::Idle, ..s };
            if s.queued is None {
                Ex { here: true, ..read }
            } else if !s.here {
                if later {
                    read
                } else {
                    // `settle`: the server's copy wins and the object is here again.
                    Ex { here: true, queued: None, sent: false, ..read }
                }
            } else {
                Ex { queued: if keep { s.queued } else { None }, sent: false, ..read }
            }
        },
    }
}

pub open spec fn ex_pushing(s: Ex, seq: nat) -> bool {
    s.queued is Some && seq < s.next_seq && (!s.here ==> seq < s.queued->0)
}

pub open spec fn ex_inv(s: Ex) -> bool {
    &&& !s.created ==> !s.here && s.queued is None && !s.known && !s.base && !s.sent
        && !s.server && s.mem is Idle
    &&& s.queued is Some ==> s.queued->0 < s.next_seq
    // Zinc keeps a trace of whatever the server has, and a queue entry to delete it.
    &&& s.server ==> may_be_there(s)
    &&& s.server && !s.here ==> s.queued is Some
    &&& match s.mem {
        ExMem::Idle => true,
        ExMem::Built(q) => ex_pushing(s, q),
        ExMem::Noted(q, added) => ex_pushing(s, q) && s.sent && (added && s.server ==> s.base || s.known),
        ExMem::Answered(q, ok, added) => ex_pushing(s, q) && (!ok && added && s.server ==> s.base || s.known),
        ExMem::Recorded(q, ok) => ex_pushing(s, q),
        ExMem::Erasing(q) => !s.here && s.queued is Some && q < s.next_seq,
        ExMem::Erased(q) | ExMem::Forgotten(q) => !s.here && !s.server && s.queued is Some && q < s.next_seq,
        ExMem::Fetched => s.server,
    }
}

pub open spec fn ex_init() -> Ex {
    Ex {
        created: false,
        here: false,
        queued: None,
        next_seq: 0,
        known: false,
        base: false,
        sent: false,
        server: false,
        mem: ExMem::Idle,
    }
}

pub proof fn ex_step_keeps(s: Ex, a: ExAction)
    requires
        ex_inv(s),
        ex_enabled(s, a),
    ensures
        ex_inv(ex_next(s, a)),
{
}

pub open spec fn ex_run(actions: Seq<ExAction>) -> Ex
    decreases actions.len(),
{
    if actions.len() == 0 {
        ex_init()
    } else {
        ex_next(ex_run(actions.drop_last()), actions.last())
    }
}

pub open spec fn ex_possible(actions: Seq<ExAction>) -> bool
    decreases actions.len(),
{
    actions.len() == 0 || (ex_possible(actions.drop_last()) && ex_enabled(
        ex_run(actions.drop_last()),
        actions.last(),
    ))
}

pub proof fn ex_every_trace(actions: Seq<ExAction>)
    requires
        ex_possible(actions),
    ensures
        ex_inv(ex_run(actions)),
    decreases actions.len(),
{
    if actions.len() > 0 {
        ex_every_trace(actions.drop_last());
        ex_step_keeps(ex_run(actions.drop_last()), actions.last());
    }
}

/// C. What was deleted here and is still on the server has a queue entry, and
/// the next push does not drop it, wherever Zinc stopped.
pub proof fn deletion_is_not_dropped(s: Ex)
    requires
        ex_inv(s),
        s.server,
        !s.here,
    ensures
        s.queued is Some,
        may_be_there(s),
{
}

/// C. A deleted object stays deleted here, if the deletion is dated after the
/// server's copy.
pub proof fn deleted_stays_deleted(s: Ex, a: ExAction)
    requires
        ex_inv(s),
        s.created,
        !s.here,
        ex_enabled(s, a),
        a is Apply ==> a->later,
    ensures
        ex_next(s, a).created,
        !ex_next(s, a).here,
{
}

proof fn ex_take(s: Ex, a: ExAction) -> (t: Ex)
    requires
        ex_enabled(s, a),
    ensures
        t == ex_next(s, a),
{
    ex_next(s, a)
}

/// C. One push after a deletion leaves nothing on the server and nothing queued.
pub proof fn one_push_deletes(s: Ex) -> (t: Ex)
    requires
        ex_inv(s),
        s.mem is Idle,
        !s.here,
        s.queued is Some,
    ensures
        !t.server && !t.here && t.queued is None,
{
    let seq = s.queued->0;
    if may_be_there(s) {
        let t = ex_take(s, ExAction::BuildErase { seq });
        let t = ex_take(t, ExAction::SendErase { arrives: true, answered: true });
        let t = ex_take(t, ExAction::Forget);
        ex_take(t, ExAction::CompleteErase)
    } else {
        ex_take(s, ExAction::Drop { seq })
    }
}

/// HISTORICAL counterexample, fixed by `may_be_there`: the server accepted a new
/// object and Zinc stopped before `sync_base` was written. A push that looks at
/// `sync_base` alone drops the deletion.
pub proof fn historical_counterexample_drop_without_base_row()
{
    let s = ex_take(ex_init(), ExAction::Create);
    let s = ex_take(s, ExAction::Build { seq: 0 });
    let s = ex_take(s, ExAction::Note);
    let s = ex_take(s, ExAction::Send { arrives: true, answered: true });
    let s = ex_take(s, ExAction::Record);
    let s = ex_take(s, ExAction::Stop);
    let s = ex_take(s, ExAction::Delete);
    assert(s.server && !s.here && !s.base && may_be_there(s));
}

/// COUNTEREXAMPLE: the answer is lost and the deletion is not dated after the
/// server's copy (both dates have whole seconds). The pull brings the object back.
pub proof fn counterexample_deleted_in_the_same_second()
{
    let s = ex_take(ex_init(), ExAction::Create);
    let s = ex_take(s, ExAction::Build { seq: 0 });
    let s = ex_take(s, ExAction::Note);
    let s = ex_take(s, ExAction::Send { arrives: true, answered: false });
    let s = ex_take(s, ExAction::Delete);
    let s = ex_take(s, ExAction::Fetch);
    let s = ex_take(s, ExAction::Apply { keep: false, later: false });
    assert(s.server && s.here && s.queued is None);
}

fn main() {
}

} // verus!
