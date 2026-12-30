//! Proofs for the sync of My Library and any number of groups with zotero.org.
//!
//!   verus docs/spikes/verus-zn-sync/groups.rs
//!
//! Modelled code. `P` is `core/native/crates/zn-sync/src/websync`, `S` is
//! `gpui-rs/crates/zn-services/src/sync_service.rs`:
//!   P/pull.rs     `attempt`, `apply_changes`, `collides`, `delete_remote`, `forget_versions`
//!   P/push.rs     `read_groups`, `build_push`, `push_once`, `note_accepted`, `complete_push`
//!   P/library.rs  `web_versions`, `set_web_versions`
//!   P/service.rs  `group_permissions`, `set_key`, `discover_groups`, `group_libraries`
//!   S             `run_full_zotero_sync_with_progress`, `SyncRun::sync_entries`
//!   `queue_triggers` in `zn-db/src/migrations/mod.rs`, `mark_groups_removed` in
//!   `zn-db/src/db/libraries.rs`, and `unsent_changes` in
//!   `zn-ui-state/src/backend/web_sync/automatic.rs`.
//!
//! Sections: A libraries side by side, B the order of a run, C rights and membership.
//!
//! What a sync does to one object is proven in `three_way.rs`, for one library. A1
//! says that the other libraries make no difference to it. So those proofs hold
//! for each library of a run, whatever happens in the others.
//!
//! ASSUMED, not proven here:
//!   - No key is used in two libraries. `isolation.rs` shows what happens if one is.
//!   - A row, a queue entry and a version are found by type and key, as in the
//!     schema. An `int` key stands for both.
//!   - Whoever changes a row in Zinc gives its queue entry the library of the row.
//!     The triggers do that while the row still exists. `erase_items_in_tx` removes
//!     tags, folders and files before the item for this reason.
//!   - zotero.org gives each library its own version, which grows with every change,
//!     and raises the version of a group with every change of its settings and members.
//!   - The Rust code does what this model does. That link is tested, not proven:
//!     `core/native/crates/zn-sync/tests/three_way/groups.rs`.
//!
//! NOT in the model: attachment files, Zotero on this computer, notices about
//! storage space, a change of account, and `web_link_path` (`pull_once` notes the
//! path of linked files for all libraries at once, but only where none is noted).
use vstd::prelude::*;

verus! {

// ============================================================================
// A. Libraries side by side
// ============================================================================

/// One object in Zinc.
pub struct Slot {
    /// `items.library_id`, `collections.library_id`, or for an annotation the
    /// library of its attachment. `None`: there is no row.
    pub owner: Option<int>,
    pub data: int,
    /// `sync_outbox.library_id`.
    pub queued: Option<int>,
    /// `websync_versions`. It has no column for the library.
    pub known: Option<nat>,
}

/// One object on zotero.org. Version 0: it was never there. `None`: deleted.
pub struct There {
    pub data: Option<int>,
    pub version: nat,
}

/// `web_library_version` and `web_write_version` in `sync_state`, or `web_version` and
/// `web_write_version` in `libraries`. `retry` is `web_retry` or `web_retry_lib<id>`.
pub struct Marks {
    pub pull: nat,
    pub write: nat,
    pub retry: Set<int>,
}

pub struct World {
    pub here: spec_fn(int) -> Slot,
    pub marks: spec_fn(int) -> Marks,
    /// By library, then key: each library has its own prefix, `/users/<id>` or `/groups/<id>`.
    pub there: spec_fn(int, int) -> There,
    pub newest: spec_fn(int) -> nat,
    /// What a pull holds in memory: the objects as it read them, all at one library version.
    pub read: spec_fn(int, int) -> There,
    pub read_at: spec_fn(int) -> nat,
    /// What a push holds in memory (`PushPlan`), by library and key.
    pub plan: spec_fn(int, int) -> Planned,
}

pub enum Planned {
    No,
    Write(int),
    Erase,
}

/// What a merge gives, and whether something of it is still to be sent.
pub struct Merged {
    pub value: int,
    pub unsent: bool,
}

/// How `settle` decides. The proofs hold for every rule.
pub struct Rule {
    pub merge: spec_fn(int, int) -> Merged,
    /// An object that was deleted here and changed there stays deleted.
    pub deletion_stays: spec_fn(int) -> bool,
}

/// What is committed, sent or lost at once. A sync can stop between any two.
pub enum Act {
    /// Someone changes the object in Zinc. `None` deletes it.
    Edit { key: int, data: Option<int> },
    /// Someone changes it in this library on zotero.org.
    Elsewhere { key: int, data: Option<int> },
    /// The requests of `attempt`. It starts again when the library changes meanwhile.
    Read,
    /// The transaction of `apply_changes`. `failed` are the keys to fetch again.
    Apply { rule: Rule, failed: Set<int> },
    /// `forget_versions` for what zotero.org deleted.
    Forget,
    /// `set_retry` and `set_web_versions`.
    Settle { failed: Set<int> },
    /// `build_push`.
    Build,
    /// zotero.org takes a request, all of it or only these keys.
    Send { keys: Set<int> },
    /// `note_accepted` with the version in the answer, `forget_versions` after a deletion.
    Note { keys: Set<int>, version: nat },
    /// `complete_push`. An entry that is newer than the plan stays, so not all keys.
    Complete { keys: Set<int> },
    /// `set_web_versions` after an answer.
    Wrote { version: nat },
    /// The sync of this library stops or fails. What was only in memory is gone.
    Stop,
}

pub struct Step {
    pub lib: int,
    pub act: Act,
}

/// pull.rs `attempt`: listed since the last pull and newer than the known version, or to be tried again.
pub open spec fn listed(w: World, lib: int, k: int) -> bool {
    let t = (w.read)(lib, k);
    let known = (w.here)(k).known;
    t.version > (w.marks)(lib).pull && (t.data is None || known is None || known->0 < t.version)
        || (w.marks)(lib).retry.contains(k) && t.version > 0
}

/// `upsert_item`, `upsert_collection`, `upsert_annotation` with `settle`, and `delete_remote`.
pub open spec fn applied(s: Slot, lib: int, t: There, rule: Rule, k: int) -> Slot {
    if s.owner is Some && s.owner != Some(lib) {
        s  // `collides`
    } else {
        match t.data {
            Some(theirs) => if s.queued is None {
                Slot { owner: Some(lib), data: theirs, queued: None, known: Some(t.version) }
            } else if s.owner is Some {
                let m = (rule.merge)(s.data, theirs);
                Slot {
                    data: m.value,
                    queued: if m.unsent { s.queued } else { None },
                    known: Some(t.version),
                    ..s
                }
            } else if (rule.deletion_stays)(k) {
                Slot { known: Some(t.version), ..s }
            } else {
                Slot { owner: Some(lib), data: theirs, queued: None, known: Some(t.version) }
            },
            // Deleted there. What has unsent changes stays.
            None => if s.owner is Some && s.queued is Some { s } else {
                Slot { owner: None, queued: None, ..s }
            },
        }
    }
}

pub open spec fn here_after(w: World, lib: int, act: Act, k: int) -> Slot {
    let s = (w.here)(k);
    let t = (w.read)(lib, k);
    let plan = (w.plan)(lib, k);
    match act {
        // The queue entry gets the library of the row (`queue_triggers`).
        Act::Edit { key, data } => if k != key { s } else {
            match data {
                Some(v) => Slot { owner: Some(lib), data: v, queued: Some(lib), ..s },
                None => if s.owner is None { s } else {
                    Slot { owner: None, queued: s.owner, ..s }
                },
            }
        },
        Act::Apply { rule, failed } => if listed(w, lib, k) && !failed.contains(k) {
            applied(s, lib, t, rule, k)
        } else {
            s
        },
        Act::Forget => if listed(w, lib, k) && t.data is None
            && (s.owner is None || s.owner == Some(lib)) {
            Slot { known: None, ..s }
        } else {
            s
        },
        // By type and key alone, as in the SQL. Only the plan ties them to a library.
        Act::Note { keys, version } => if keys.contains(k) && !(plan is No) {
            Slot { known: if plan is Write { Some(version) } else { None }, ..s }
        } else {
            s
        },
        Act::Complete { keys } => if keys.contains(k) && !(plan is No) {
            Slot { queued: None, ..s }
        } else {
            s
        },
        _ => s,
    }
}

pub open spec fn there_after(w: World, lib: int, act: Act, l: int, k: int) -> There {
    let next = (w.newest)(lib) + 1;
    match act {
        Act::Elsewhere { key, data } => if l == lib && k == key {
            There { data, version: next }
        } else {
            (w.there)(l, k)
        },
        Act::Send { keys } => if l == lib && keys.contains(k) && !((w.plan)(lib, k) is No) {
            There { data: if let Planned::Write(v) = (w.plan)(lib, k) { Some(v) } else { None }, version: next }
        } else {
            (w.there)(l, k)
        },
        _ => (w.there)(l, k),
    }
}

/// `read_groups`: `WHERE library_id = ?`. `build_push` then reads the row by its key.
pub open spec fn planned(w: World, lib: int, k: int) -> Planned {
    let s = (w.here)(k);
    if s.queued != Some(lib) { Planned::No } else if s.owner is Some { Planned::Write(s.data) } else { Planned::Erase }
}

pub open spec fn step(w: World, s: Step) -> World {
    let (lib, act) = (s.lib, s.act);
    World {
        here: |k: int| here_after(w, lib, act, k),
        there: |l: int, k: int| there_after(w, lib, act, l, k),
        marks: |l: int| if l != lib { (w.marks)(l) } else {
            let m = (w.marks)(lib);
            match act {
                Act::Settle { failed } => Marks {
                    pull: (w.read_at)(lib),
                    write: (w.read_at)(lib),
                    retry: failed.filter(|k: int| listed(w, lib, k)),
                },
                Act::Wrote { version } => Marks { write: version, ..m },
                _ => m,
            }
        },
        newest: |l: int| if l == lib && (act is Elsewhere || act is Send) {
            (w.newest)(l) + 1
        } else {
            (w.newest)(l)
        },
        read: |l: int, k: int| if l != lib { (w.read)(l, k) } else {
            match act {
                Act::Read => (w.there)(l, k),
                Act::Stop => There { data: None, version: 0 },
                _ => (w.read)(l, k),
            }
        },
        read_at: |l: int| if l == lib && act is Read { (w.newest)(l) } else { (w.read_at)(l) },
        plan: |l: int, k: int| if l != lib { (w.plan)(l, k) } else {
            match act {
                Act::Build => planned(w, lib, k),
                Act::Stop => Planned::No,
                _ => (w.plan)(l, k),
            }
        },
    }
}

pub open spec fn run(w: World, steps: Seq<Step>) -> World
    decreases steps.len(),
{
    if steps.len() == 0 { w } else { step(run(w, steps.drop_last()), steps.last()) }
}

// ---- The one assumption: whose key it is -----------------------------------

/// A key that someone uses in a library, here or there, belongs to that library.
pub open spec fn own(home: spec_fn(int) -> int, s: Step) -> bool {
    match s.act {
        Act::Edit { key, .. } => home(key) == s.lib,
        Act::Elsewhere { key, .. } => home(key) == s.lib,
        _ => true,
    }
}

pub open spec fn all_own(home: spec_fn(int) -> int, steps: Seq<Step>) -> bool {
    forall|i: int| 0 <= i < steps.len() ==> own(home, #[trigger] steps[i])
}

/// Every trace of a key, in Zinc, in memory and on zotero.org, is in its own library.
pub open spec fn tidy(home: spec_fn(int) -> int, w: World) -> bool {
    &&& forall|k: int| (#[trigger] (w.here)(k)).owner is Some ==> (w.here)(k).owner == Some(home(k))
    &&& forall|k: int| (#[trigger] (w.here)(k)).queued is Some ==> (w.here)(k).queued == Some(home(k))
    &&& forall|l: int, k: int| (#[trigger] (w.there)(l, k)).version > 0 ==> home(k) == l
    &&& forall|l: int, k: int| (#[trigger] (w.read)(l, k)).version > 0 ==> home(k) == l
    &&& forall|l: int, k: int| !(#[trigger] (w.plan)(l, k) is No) ==> home(k) == l
}

pub proof fn tidy_stays(home: spec_fn(int) -> int, w: World, s: Step)
    requires
        tidy(home, w),
        own(home, s),
    ensures
        tidy(home, step(w, s)),
{
    let t = step(w, s);
    assert forall|k: int| (#[trigger] (t.here)(k)).owner is Some implies (t.here)(k).owner == Some(home(k)) by {
        assert((w.here)(k).owner is Some ==> (w.here)(k).owner == Some(home(k)));
        assert((w.read)(s.lib, k).version > 0 ==> home(k) == s.lib);
    }
    assert forall|k: int| (#[trigger] (t.here)(k)).queued is Some implies (t.here)(k).queued == Some(home(k)) by {
        assert((w.here)(k).queued is Some ==> (w.here)(k).queued == Some(home(k)));
        assert((w.here)(k).owner is Some ==> (w.here)(k).owner == Some(home(k)));
    }
    assert forall|l: int, k: int| (#[trigger] (t.there)(l, k)).version > 0 implies home(k) == l by {
        assert((w.there)(l, k).version > 0 ==> home(k) == l);
        assert(!((w.plan)(l, k) is No) ==> home(k) == l);
    }
    assert forall|l: int, k: int| (#[trigger] (t.read)(l, k)).version > 0 implies home(k) == l by {
        assert((w.there)(l, k).version > 0 ==> home(k) == l);
        assert((w.read)(l, k).version > 0 ==> home(k) == l);
    }
    assert forall|l: int, k: int| !(#[trigger] (t.plan)(l, k) is No) implies home(k) == l by {
        assert(!((w.plan)(l, k) is No) ==> home(k) == l);
        assert((w.here)(k).queued is Some ==> (w.here)(k).queued == Some(home(k)));
    }
}

pub proof fn tidy_after(home: spec_fn(int) -> int, w: World, steps: Seq<Step>)
    requires
        tidy(home, w),
        all_own(home, steps),
    ensures
        tidy(home, run(w, steps)),
    decreases steps.len(),
{
    if steps.len() > 0 {
        let rest = steps.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies own(home, #[trigger] rest[i]) by {
            assert(rest[i] == steps[i]);
        }
        tidy_after(home, w, rest);
        assert(own(home, steps[steps.len() - 1]));
        tidy_stays(home, run(w, rest), steps.last());
    }
}

/// What is sent to a library is an object of that library, as it is there.
pub proof fn a_push_carries_only_its_own_library(home: spec_fn(int) -> int, w: World, lib: int, k: int)
    requires
        tidy(home, w),
        !(planned(w, lib, k) is No),
    ensures
        home(k) == lib,
        (w.here)(k).owner is Some ==> (w.here)(k).owner == Some(lib),
{
    assert((w.here)(k).queued == Some(lib));
}

// ---- A1. The other libraries make no difference ----------------------------

/// The two worlds have the same library `m`: its objects here and there, its
/// queue, its versions, and what a push of it holds.
pub open spec fn same(home: spec_fn(int) -> int, a: World, b: World, m: int) -> bool {
    &&& forall|k: int| home(k) == m ==> #[trigger] (a.here)(k) == (b.here)(k)
    &&& forall|k: int| home(k) == m ==> #[trigger] (a.there)(m, k) == (b.there)(m, k)
    &&& (a.marks)(m) == (b.marks)(m)
    &&& (a.newest)(m) == (b.newest)(m)
    &&& forall|k: int| home(k) == m ==> #[trigger] (a.read)(m, k) == (b.read)(m, k)
    &&& (a.read_at)(m) == (b.read_at)(m)
    &&& forall|k: int| home(k) == m ==> #[trigger] (a.plan)(m, k) == (b.plan)(m, k)
}

/// The steps of one library, in their order.
pub open spec fn only(steps: Seq<Step>, m: int) -> Seq<Step>
    decreases steps.len(),
{
    if steps.len() == 0 {
        steps
    } else {
        let rest = only(steps.drop_last(), m);
        if steps.last().lib == m { rest.push(steps.last()) } else { rest }
    }
}

proof fn another_library_is_not_touched(home: spec_fn(int) -> int, w: World, s: Step, m: int)
    requires
        tidy(home, w),
        own(home, s),
        s.lib != m,
    ensures
        same(home, step(w, s), w, m),
{
    let t = step(w, s);
    assert forall|k: int| home(k) == m implies #[trigger] (t.here)(k) == (w.here)(k) by {
        assert(!((w.read)(s.lib, k).version > 0));
        assert((w.plan)(s.lib, k) is No);
    }
}

proof fn its_own_steps_do_the_same(home: spec_fn(int) -> int, a: World, b: World, s: Step)
    requires
        tidy(home, a),
        tidy(home, b),
        same(home, a, b, s.lib),
    ensures
        same(home, step(a, s), step(b, s), s.lib),
{
    let m = s.lib;
    let (x, y) = (step(a, s), step(b, s));
    assert forall|k: int| #[trigger] listed(a, m, k) == listed(b, m, k) by {
        if home(k) == m {
            assert((a.here)(k) == (b.here)(k));
            assert((a.read)(m, k) == (b.read)(m, k));
        } else {
            assert((a.read)(m, k).version == 0);
            assert((b.read)(m, k).version == 0);
        }
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.here)(k) == (y.here)(k) by {
        assert((a.here)(k) == (b.here)(k));
        assert((a.read)(m, k) == (b.read)(m, k));
        assert((a.plan)(m, k) == (b.plan)(m, k));
        assert(listed(a, m, k) == listed(b, m, k));
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.read)(m, k) == (y.read)(m, k) by {
        assert((a.there)(m, k) == (b.there)(m, k));
        assert((a.read)(m, k) == (b.read)(m, k));
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.there)(m, k) == (y.there)(m, k) by {
        assert((a.there)(m, k) == (b.there)(m, k));
        assert((a.plan)(m, k) == (b.plan)(m, k));
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.plan)(m, k) == (y.plan)(m, k) by {
        assert((a.here)(k) == (b.here)(k));
        assert((a.plan)(m, k) == (b.plan)(m, k));
    }
    if let Act::Settle { failed } = s.act {
        let f = failed.filter(|k: int| listed(a, m, k));
        let g = failed.filter(|k: int| listed(b, m, k));
        assert forall|k: int| f.contains(k) == g.contains(k) by {
            assert(listed(a, m, k) == listed(b, m, k));
        }
        assert(f =~= g);
    }
}

/// A1. After any steps of any number of libraries, in any order, with stops and
/// failures anywhere, each library is as if it had been the only one.
pub proof fn each_library_ends_as_if_it_synced_alone(
    home: spec_fn(int) -> int,
    w: World,
    alone: World,
    steps: Seq<Step>,
    m: int,
)
    requires
        tidy(home, w),
        tidy(home, alone),
        same(home, w, alone, m),
        all_own(home, steps),
    ensures
        same(home, run(w, steps), run(alone, only(steps, m)), m),
        all_own(home, only(steps, m)),
        tidy(home, run(w, steps)),
        tidy(home, run(alone, only(steps, m))),
    decreases steps.len(),
{
    if steps.len() > 0 {
        let rest = steps.drop_last();
        let s = steps.last();
        assert forall|i: int| 0 <= i < rest.len() implies own(home, #[trigger] rest[i]) by {
            assert(rest[i] == steps[i]);
        }
        assert(own(home, steps[steps.len() - 1]));
        each_library_ends_as_if_it_synced_alone(home, w, alone, rest, m);
        let (a, b) = (run(w, rest), run(alone, only(rest, m)));
        tidy_stays(home, a, s);
        if s.lib == m {
            its_own_steps_do_the_same(home, a, b, s);
            tidy_stays(home, b, s);
            let mine = only(rest, m).push(s);
            assert(mine.drop_last() =~= only(rest, m));
            assert forall|i: int| 0 <= i < mine.len() implies own(home, #[trigger] mine[i]) by {
                if i < only(rest, m).len() {
                    assert(mine[i] == only(rest, m)[i]);
                }
            }
        } else {
            another_library_is_not_touched(home, a, s, m);
            let t = step(a, s);
            assert forall|k: int| home(k) == m implies #[trigger] (t.here)(k) == (b.here)(k) by {
                assert((t.here)(k) == (a.here)(k));
                assert((a.here)(k) == (b.here)(k));
            }
            assert forall|k: int| home(k) == m implies #[trigger] (t.there)(m, k) == (b.there)(m, k) by {
                assert((t.there)(m, k) == (a.there)(m, k));
                assert((a.there)(m, k) == (b.there)(m, k));
            }
            assert forall|k: int| home(k) == m implies #[trigger] (t.read)(m, k) == (b.read)(m, k) by {
                assert((t.read)(m, k) == (a.read)(m, k));
                assert((a.read)(m, k) == (b.read)(m, k));
            }
            assert forall|k: int| home(k) == m implies #[trigger] (t.plan)(m, k) == (b.plan)(m, k) by {
                assert((t.plan)(m, k) == (a.plan)(m, k));
                assert((a.plan)(m, k) == (b.plan)(m, k));
            }
        }
    }
}

/// Two histories that differ only in the other libraries, for example because one
/// of them failed halfway, give this library the same end.
pub proof fn a_failure_in_another_library_changes_nothing(
    home: spec_fn(int) -> int,
    w: World,
    well: Seq<Step>,
    failed: Seq<Step>,
    m: int,
)
    requires
        tidy(home, w),
        all_own(home, well),
        all_own(home, failed),
        only(well, m) == only(failed, m),
    ensures
        same(home, run(w, well), run(w, failed), m),
{
    each_library_ends_as_if_it_synced_alone(home, w, w, well, m);
    each_library_ends_as_if_it_synced_alone(home, w, w, failed, m);
    let (x, y, z) = (run(w, well), run(w, failed), run(w, only(well, m)));
    assert forall|k: int| home(k) == m implies #[trigger] (x.here)(k) == (y.here)(k) by {
        assert((x.here)(k) == (z.here)(k));
        assert((y.here)(k) == (z.here)(k));
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.there)(m, k) == (y.there)(m, k) by {
        assert((x.there)(m, k) == (z.there)(m, k));
        assert((y.there)(m, k) == (z.there)(m, k));
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.read)(m, k) == (y.read)(m, k) by {
        assert((x.read)(m, k) == (z.read)(m, k));
        assert((y.read)(m, k) == (z.read)(m, k));
    }
    assert forall|k: int| home(k) == m implies #[trigger] (x.plan)(m, k) == (y.plan)(m, k) by {
        assert((x.plan)(m, k) == (z.plan)(m, k));
        assert((y.plan)(m, k) == (z.plan)(m, k));
    }
}

proof fn no_steps_of_its_own(steps: Seq<Step>, m: int)
    requires
        forall|i: int| 0 <= i < steps.len() ==> (#[trigger] steps[i]).lib != m,
    ensures
        only(steps, m).len() == 0,
    decreases steps.len(),
{
    if steps.len() > 0 {
        let rest = steps.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies (#[trigger] rest[i]).lib != m by {
            assert(rest[i] == steps[i]);
        }
        no_steps_of_its_own(rest, m);
        assert(steps[steps.len() - 1].lib != m);
    }
}

/// A2. A library that takes no part, such as a group that the person has left, keeps
/// its papers, its queue and its versions, whatever the others do.
pub proof fn a_library_that_takes_no_part_keeps_everything(
    home: spec_fn(int) -> int,
    w: World,
    steps: Seq<Step>,
    m: int,
)
    requires
        tidy(home, w),
        all_own(home, steps),
        forall|i: int| 0 <= i < steps.len() ==> (#[trigger] steps[i]).lib != m,
    ensures
        same(home, run(w, steps), w, m),
{
    no_steps_of_its_own(steps, m);
    each_library_ends_as_if_it_synced_alone(home, w, w, steps, m);
}

// ---- A trace of three libraries --------------------------------------------

pub open spec fn nothing_yet() -> World {
    World {
        here: |k: int| Slot { owner: None, data: 0, queued: None, known: None },
        marks: |l: int| Marks { pull: 0, write: 0, retry: Set::empty() },
        there: |l: int, k: int| There { data: None, version: 0 },
        newest: |l: int| 0,
        read: |l: int, k: int| There { data: None, version: 0 },
        read_at: |l: int| 0,
        plan: |l: int, k: int| Planned::No,
    }
}

/// Key 25 belongs to library 2, and so on.
pub open spec fn by_tens() -> spec_fn(int) -> int {
    |k: int| k / 10
}

/// Library 2 is read, stops before it notes the version, and library 3 sends a
/// paper meanwhile. Library 1 takes no part. The assumptions above can be met.
pub proof fn three_libraries_at_once()
    ensures
        tidy(by_tens(), nothing_yet()),
        ({
            let keep = Rule {
                merge: |a: int, b: int| Merged { value: b, unsent: false },
                deletion_stays: |k: int| true,
            };
            let steps = seq![
                Step { lib: 2, act: Act::Elsewhere { key: 25, data: Some(7) } },
                Step { lib: 3, act: Act::Edit { key: 31, data: Some(8) } },
                Step { lib: 2, act: Act::Read },
                Step { lib: 2, act: Act::Apply { rule: keep, failed: Set::empty() } },
                Step { lib: 3, act: Act::Build },
                Step { lib: 2, act: Act::Stop },
                Step { lib: 3, act: Act::Send { keys: set![31int] } },
                Step { lib: 3, act: Act::Note { keys: set![31int], version: 1 } },
                Step { lib: 3, act: Act::Complete { keys: set![31int] } },
                Step { lib: 3, act: Act::Wrote { version: 1 } },
            ];
            let w = run(nothing_yet(), steps);
            &&& all_own(by_tens(), steps)
            &&& (w.here)(25) == (Slot { owner: Some(2), data: 7, queued: None, known: Some(1) })
            &&& (w.marks)(2).pull == 0
            &&& (w.there)(3, 31) == (There { data: Some(8), version: 1 })
            &&& (w.there)(2, 31).version == 0
            &&& (w.here)(31) == (Slot { owner: Some(3), data: 8, queued: None, known: Some(1) })
            &&& (w.marks)(3).write == 1
            &&& (w.marks)(1) == (nothing_yet().marks)(1)
        }),
{
    let keep = Rule {
        merge: |a: int, b: int| Merged { value: b, unsent: false },
        deletion_stays: |k: int| true,
    };
    let n = nothing_yet();
    let steps = seq![
        Step { lib: 2, act: Act::Elsewhere { key: 25, data: Some(7) } },
        Step { lib: 3, act: Act::Edit { key: 31, data: Some(8) } },
        Step { lib: 2, act: Act::Read },
        Step { lib: 2, act: Act::Apply { rule: keep, failed: Set::empty() } },
        Step { lib: 3, act: Act::Build },
        Step { lib: 2, act: Act::Stop },
        Step { lib: 3, act: Act::Send { keys: set![31int] } },
        Step { lib: 3, act: Act::Note { keys: set![31int], version: 1 } },
        Step { lib: 3, act: Act::Complete { keys: set![31int] } },
        Step { lib: 3, act: Act::Wrote { version: 1 } },
    ];
    reveal_with_fuel(run, 11);
    assert(steps.drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().last() == steps[0]);
    assert(steps.drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().last() == steps[1]);
    assert(steps.drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().last() == steps[2]);
    assert(steps.drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().last() == steps[3]);
    assert(steps.drop_last().drop_last().drop_last().drop_last().drop_last().last() == steps[4]);
    assert(steps.drop_last().drop_last().drop_last().drop_last().last() == steps[5]);
    assert(steps.drop_last().drop_last().drop_last().last() == steps[6]);
    assert(steps.drop_last().drop_last().last() == steps[7]);
    assert(steps.drop_last().last() == steps[8]);
    assert(steps.last() == steps[9]);
}

// ============================================================================
// B. The order of a run (`run_full_zotero_sync_with_progress`)
// ============================================================================

/// How `sync_entries` ends for one library.
pub enum Outcome {
    Synced,
    /// Any error but `CoreError::Io`, such as a refusal by zotero.org.
    Refused,
    /// `CoreError::Io`: "without a connection, the other groups would fail too".
    Lost,
}

pub struct Report {
    pub tried: Seq<int>,
    /// The files of these are synced afterwards.
    pub synced: Seq<int>,
    /// `group_errors`, which the person sees.
    pub named: Seq<int>,
}

/// The loop over `group_libraries`, which come by name.
pub open spec fn over_groups(groups: Seq<int>, ends: spec_fn(int) -> Outcome) -> Report
    decreases groups.len(),
{
    if groups.len() == 0 {
        Report { tried: seq![], synced: seq![], named: seq![] }
    } else {
        let g = groups[0];
        match ends(g) {
            Outcome::Lost => Report { tried: seq![g], synced: seq![], named: seq![g] },
            how => {
                let r = over_groups(groups.drop_first(), ends);
                let ok = how is Synced;
                Report {
                    tried: seq![g] + r.tried,
                    synced: if ok { seq![g] + r.synced } else { r.synced },
                    named: if ok { r.named } else { seq![g] + r.named },
                }
            },
        }
    }
}

/// The whole run: an error of My Library ends it (`sync_entries(&my_library, ..)?`).
pub open spec fn whole_run(mine: Outcome, groups: Seq<int>, ends: spec_fn(int) -> Outcome) -> Option<Report> {
    if mine is Synced { Some(over_groups(groups, ends)) } else { None }
}

/// B1. While no group ends with `Io`, every group has its turn, and exactly the ones that
/// failed are named.
pub proof fn a_refused_group_stops_no_other(groups: Seq<int>, ends: spec_fn(int) -> Outcome)
    requires
        forall|i: int| 0 <= i < groups.len() ==> !(ends(#[trigger] groups[i]) is Lost),
    ensures
        over_groups(groups, ends).tried == groups,
        forall|g: int| #[trigger] over_groups(groups, ends).synced.contains(g)
            <==> groups.contains(g) && ends(g) is Synced,
        forall|g: int| #[trigger] over_groups(groups, ends).named.contains(g)
            <==> groups.contains(g) && ends(g) is Refused,
    decreases groups.len(),
{
    let r = over_groups(groups, ends);
    if groups.len() > 0 {
        let g0 = groups[0];
        let rest = groups.drop_first();
        assert forall|i: int| 0 <= i < rest.len() implies !(ends(#[trigger] rest[i]) is Lost) by {
            assert(rest[i] == groups[i + 1]);
        }
        a_refused_group_stops_no_other(rest, ends);
        let q = over_groups(rest, ends);
        assert(!(ends(groups[0]) is Lost));
        assert(seq![g0] + rest =~= groups);
        assert forall|g: int| groups.contains(g) <==> g == g0 || rest.contains(g) by {
            if rest.contains(g) {
                let i = choose|i: int| 0 <= i < rest.len() && rest[i] == g;
                assert(groups[i + 1] == g);
            }
            if groups.contains(g) && g != g0 {
                let i = choose|i: int| 0 <= i < groups.len() && groups[i] == g;
                assert(rest[i - 1] == g);
            }
        }
        in_front(g0, q.synced);
        in_front(g0, q.named);
    } else {
        assert(r.tried =~= groups);
    }
}

proof fn in_front(g0: int, s: Seq<int>)
    ensures
        forall|g: int| #[trigger] (seq![g0] + s).contains(g) <==> g == g0 || s.contains(g),
{
    let t = seq![g0] + s;
    assert(t[0] == g0);
    assert forall|g: int| #[trigger] t.contains(g) <==> g == g0 || s.contains(g) by {
        if s.contains(g) {
            let i = choose|i: int| 0 <= i < s.len() && s[i] == g;
            assert(t[i + 1] == g);
        }
        if t.contains(g) && g != g0 {
            let i = choose|i: int| 0 <= i < t.len() && t[i] == g;
            assert(s[i - 1] == g);
        }
    }
}

/// `pull_once`: four attempts (`MAX_RESTARTS`). An attempt is void when the library
/// changes while it is read, and after the fourth the error is `CoreError::Io`.
pub open spec fn pull_ends(changed_during: spec_fn(int) -> bool) -> Outcome {
    if changed_during(0) && changed_during(1) && changed_during(2) && changed_during(3) {
        Outcome::Lost
    } else {
        Outcome::Synced
    }
}

/// LIMIT of B1: the connection is fine, but others keep saving into one group. All
/// groups after it are left out, and only the busy one is named.
pub proof fn limit_a_busy_group_stops_the_ones_after_it(
    before: Seq<int>,
    busy: int,
    after: Seq<int>,
    ends: spec_fn(int) -> Outcome,
    changed_during: spec_fn(int) -> bool,
)
    requires
        ends(busy) == pull_ends(changed_during),
        forall|i: int| #[trigger] changed_during(i),
        forall|i: int| 0 <= i < before.len() ==> !(ends(#[trigger] before[i]) is Lost),
    ensures
        over_groups(before + seq![busy] + after, ends).tried == before + seq![busy],
        over_groups(before + seq![busy] + after, ends).named.last() == busy,
    decreases before.len(),
{
    let all = before + seq![busy] + after;
    if before.len() == 0 {
        assert(all[0] == busy);
        assert(before + seq![busy] =~= seq![busy]);
    } else {
        let rest = before.drop_first();
        assert forall|i: int| 0 <= i < rest.len() implies !(ends(#[trigger] rest[i]) is Lost) by {
            assert(rest[i] == before[i + 1]);
        }
        limit_a_busy_group_stops_the_ones_after_it(rest, busy, after, ends, changed_during);
        assert(all.drop_first() =~= rest + seq![busy] + after);
        assert(all[0] == before[0]);
        assert(!(ends(before[0]) is Lost));
        assert(seq![before[0]] + (rest + seq![busy]) =~= before + seq![busy]);
        some_group_is_named(rest, busy, after, ends);
    }
}

proof fn some_group_is_named(before: Seq<int>, busy: int, after: Seq<int>, ends: spec_fn(int) -> Outcome)
    requires
        ends(busy) is Lost,
    ensures
        over_groups(before + seq![busy] + after, ends).named.len() > 0,
    decreases before.len(),
{
    let all = before + seq![busy] + after;
    if before.len() == 0 {
        assert(all[0] == busy);
    } else {
        assert(all.drop_first() =~= before.drop_first() + seq![busy] + after);
        some_group_is_named(before.drop_first(), busy, after, ends);
    }
}

/// The same in every later run, for as long as the group stays busy: the order is
/// always by name, so the groups after it never have a turn.
pub proof fn limit_the_same_groups_wait_every_time(
    busy: int,
    after: Seq<int>,
    ends: spec_fn(nat, int) -> Outcome,
    n: nat,
    j: int,
)
    requires
        forall|n: nat| #[trigger] ends(n, busy) is Lost,
        0 <= j < after.len(),
        after[j] != busy,
    ensures
        ({
            let r = over_groups(seq![busy] + after, |g: int| ends(n, g));
            !r.tried.contains(after[j]) && !r.named.contains(after[j])
        }),
{
    let all = seq![busy] + after;
    assert(all[0] == busy);
    assert(ends(n, busy) is Lost);
}

/// LIMIT: when My Library fails, for whatever reason, no group is tried.
pub proof fn limit_my_library_comes_first(mine: Outcome, groups: Seq<int>, ends: spec_fn(int) -> Outcome)
    requires
        !(mine is Synced),
    ensures
        whole_run(mine, groups, ends) is None,
{
}

// ============================================================================
// C. Rights and membership
// ============================================================================

pub enum Who {
    Members,
    Admins,
    Nobody,
}

/// What zotero.org says about a group.
pub struct GroupRecord {
    pub owner: int,
    pub admins: Set<int>,
    /// Left out of some answers.
    pub members: Option<Set<int>>,
    pub library_editing: Who,
    pub file_editing: Who,
}

/// What the API key may do: for this group, for all groups, and with files.
pub struct Key {
    pub this_group: Option<bool>,
    pub all_groups: Option<bool>,
    pub files: bool,
}

pub struct Rights {
    pub editable: bool,
    pub files_editable: bool,
}

pub open spec fn key_writes(key: Key) -> bool {
    match (key.this_group, key.all_groups) {
        (Some(w), _) => w,
        (None, Some(w)) => w,
        (None, None) => false,
    }
}

/// service.rs `group_permissions`.
pub open spec fn group_permissions(g: GroupRecord, user: int, key: Key) -> Rights {
    let admin = g.owner == user || g.admins.contains(user);
    let member = admin || match g.members { None => true, Some(m) => m.contains(user) };
    let editable = key_writes(key) && (admin || g.library_editing is Members && member);
    let files = match g.file_editing {
        Who::Members => member,
        Who::Admins => admin,
        Who::Nobody => false,
    };
    Rights { editable, files_editable: editable && files && key.files }
}

/// The rule of zotero.org.
pub open spec fn zotero_lets(g: GroupRecord, user: int, key: Key) -> bool {
    let admin = g.owner == user || g.admins.contains(user);
    key_writes(key) && (admin || g.library_editing is Members && g.members is Some && g.members->0.contains(user))
}

/// C1. From a complete record Zinc concludes exactly what zotero.org allows. Files
/// go nowhere that papers may not go.
pub proof fn zinc_knows_what_it_may_do(g: GroupRecord, user: int, key: Key)
    ensures
        g.members is Some ==> group_permissions(g, user, key).editable == zotero_lets(g, user, key),
        group_permissions(g, user, key).files_editable ==> group_permissions(g, user, key).editable && key.files,
        !key_writes(key) ==> !group_permissions(g, user, key).editable,
{
}

// ---- The stored rights stay current -----------------------------------------

/// The settings of a group and the access of the key are numbers here.
pub struct Known {
    /// On zotero.org.
    pub settings: int,
    pub version: nat,
    pub access: int,
    pub member: bool,
    /// `libraries.group_version` and `removed`, and `web_groups_access` in `sync_state`.
    pub here_version: nat,
    pub removed: bool,
    pub here_access: int,
    /// What `editable` and `files_editable` were computed from.
    pub from: (int, int),
}

pub enum Event {
    SettingsChange(int),
    KeyChange(int),
    Leaves,
    Joins,
    /// `set_key`, at the start of every sync. It saves the access of the key, and then sets
    /// `group_version` to 0 if that changed, in a second statement.
    SetKey { stops_between: bool },
    /// `discover_groups`.
    Discover,
}

pub open spec fn known_after(s: Known, e: Event) -> Known {
    match e {
        Event::SettingsChange(v) => Known { settings: v, version: s.version + 1, ..s },
        Event::KeyChange(a) => Known { access: a, ..s },
        Event::Leaves => Known { member: false, version: s.version + 1, ..s },
        Event::Joins => Known { member: true, version: s.version + 1, ..s },
        Event::SetKey { stops_between } => Known {
            here_access: s.access,
            here_version: if s.here_access != s.access && !stops_between { 0 } else { s.here_version },
            ..s
        },
        Event::Discover => if !s.member {
            Known { removed: true, ..s }
        } else if s.removed || s.here_version < s.version {
            Known { here_version: s.version, removed: false, from: (s.settings, s.here_access), ..s }
        } else {
            s
        },
    }
}

pub open spec fn known_run(s: Known, events: Seq<Event>) -> Known
    decreases events.len(),
{
    if events.len() == 0 { s } else { known_after(known_run(s, events.drop_last()), events.last()) }
}

/// A version that equals the one on zotero.org vouches for the rights.
pub open spec fn vouched(s: Known) -> bool {
    &&& 0 < s.version
    &&& s.here_version <= s.version
    &&& s.here_version == s.version ==> s.from == (s.settings, s.here_access)
}

pub proof fn vouched_after(s: Known, events: Seq<Event>)
    requires
        vouched(s),
        forall|i: int| 0 <= i < events.len() ==> #[trigger] events[i] != (Event::SetKey { stops_between: true }),
    ensures
        vouched(known_run(s, events)),
    decreases events.len(),
{
    if events.len() > 0 {
        let rest = events.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies #[trigger] rest[i] != (Event::SetKey { stops_between: true }) by {
            assert(rest[i] == events[i]);
        }
        vouched_after(s, rest);
        assert(events[events.len() - 1] != (Event::SetKey { stops_between: true }));
    }
}

/// C2. After any changes of the group, the key and the membership, a sync that gets
/// as far as the groups goes by the rights of that moment.
pub proof fn every_sync_goes_by_the_current_rights(s: Known, events: Seq<Event>)
    requires
        vouched(s),
        forall|i: int| 0 <= i < events.len() ==> #[trigger] events[i] != (Event::SetKey { stops_between: true }),
    ensures
        ({
            let t = known_run(s, events);
            let u = known_after(known_after(t, Event::SetKey { stops_between: false }), Event::Discover);
            u.removed == !t.member && (t.member ==> u.from == (t.settings, t.access))
        }),
{
    vouched_after(s, events);
}

/// `n` syncs without a change on zotero.org.
pub open spec fn more_syncs(s: Known, n: nat) -> Known
    decreases n,
{
    if n == 0 { s } else {
        known_after(known_after(more_syncs(s, (n - 1) as nat), Event::SetKey { stops_between: false }), Event::Discover)
    }
}

/// LIMIT of C2: Zinc stops, or the library is locked, between the two statements of
/// `set_key` after the key got other rights. The old rights stay, however often Zinc
/// syncs, until the group or the key changes again.
pub proof fn limit_a_stop_keeps_the_old_rights(settings: int, old: int, new: int, n: nat)
    requires
        old != new,
    ensures
        ({
            let s = Known {
                settings, version: 1, access: new, member: true, here_version: 1, removed: false,
                here_access: old, from: (settings, old),
            };
            let t = more_syncs(known_after(s, Event::SetKey { stops_between: true }), n);
            vouched(s) && t.member && !t.removed && t.from == (settings, old)
        }),
    decreases n,
{
    if n > 0 {
        limit_a_stop_keeps_the_old_rights(settings, old, new, (n - 1) as nat);
        let s = Known {
            settings, version: 1, access: new, member: true, here_version: 1, removed: false,
            here_access: old, from: (settings, old),
        };
        still_the_old_rights(known_after(s, Event::SetKey { stops_between: true }), (n - 1) as nat);
        still_the_old_rights(known_after(s, Event::SetKey { stops_between: true }), n);
    }
}

proof fn still_the_old_rights(s: Known, n: nat)
    requires
        s.member && !s.removed,
        s.here_version == s.version,
        s.here_access == s.access,
    ensures
        more_syncs(s, n) == s,
    decreases n,
{
    if n > 0 {
        still_the_old_rights(s, (n - 1) as nat);
    }
}

// ---- What the rights do to the queue ----------------------------------------

/// The libraries a sync sends to: `can_write`, and `cfg.push && group.editable` for those
/// of `group_libraries`, which leaves out the ones that are `removed`.
pub open spec fn sends_to(lib: int, push: bool, key_may_write: bool, editable: bool, removed: bool) -> bool {
    if lib == 1 { push && key_may_write } else { !removed && push && editable }
}

/// The libraries whose changes start a sync (`unsent_changes`, asked only while `push` is on).
pub open spec fn counts_for(lib: int, push: bool, key_may_write: bool, editable: bool, removed: bool) -> bool {
    push && editable && !removed && (lib != 1 || key_may_write)
}

/// C3. A change starts a sync exactly when that sync may send it. My Library is always
/// editable and never removed.
pub proof fn only_what_can_be_sent_starts_a_sync(lib: int, push: bool, key_may_write: bool, editable: bool, removed: bool)
    requires
        lib == 1 ==> editable && !removed,
    ensures
        counts_for(lib, push, key_may_write, editable, removed)
            == sends_to(lib, push, key_may_write, editable, removed),
{
}

/// The steps of a group in which the person may not edit: a sync without `push_once`,
/// changes by others, and stops.
pub open spec fn only_reads(act: Act) -> bool {
    act is Read || act is Apply || act is Forget || act is Settle || act is Stop
}

/// C4. A group that Zinc only reads is never changed by it.
pub proof fn nothing_reaches_a_group_without_the_right(w: World, steps: Seq<Step>, lib: int, k: int)
    requires
        forall|i: int| 0 <= i < steps.len() && (#[trigger] steps[i]).lib == lib ==> only_reads(steps[i].act),
    ensures
        (run(w, steps).there)(lib, k) == (w.there)(lib, k),
        (run(w, steps).newest)(lib) == (w.newest)(lib),
    decreases steps.len(),
{
    if steps.len() > 0 {
        let rest = steps.drop_last();
        assert forall|i: int| 0 <= i < rest.len() && (#[trigger] rest[i]).lib == lib implies only_reads(rest[i].act) by {
            assert(rest[i] == steps[i]);
        }
        nothing_reaches_a_group_without_the_right(w, rest, lib, k);
        assert(steps[steps.len() - 1].lib == lib ==> only_reads(steps[steps.len() - 1].act));
    }
}

/// Zinc knows this version of the object, and need not fetch it again.
pub open spec fn up_to_date(w: World, lib: int, k: int) -> bool {
    &&& (w.there)(lib, k).data is Some
    &&& (w.here)(k).known == Some((w.there)(lib, k).version)
    &&& (w.read)(lib, k) == (w.there)(lib, k) || (w.read)(lib, k).version == 0
    &&& !(w.marks)(lib).retry.contains(k)
}

/// LIMIT: a change that was still waiting when the person lost the right to edit is
/// not sent and not dropped, for any number of syncs. Zinc and zotero.org stay different.
/// Nothing in the run says so: it counts as synced (`over_groups`), and `rejected_writes`
/// counts only what was sent.
pub proof fn limit_a_waiting_change_stays_unseen(w: World, steps: Seq<Step>, lib: int, k: int)
    requires
        (w.here)(k).owner == Some(lib),
        (w.here)(k).queued == Some(lib),
        (w.there)(lib, k).data != Some((w.here)(k).data),
        up_to_date(w, lib, k),
        forall|i: int| 0 <= i < steps.len() ==> (#[trigger] steps[i]).lib == lib && only_reads(steps[i].act),
    ensures
        (run(w, steps).here)(k) == (w.here)(k),
        (run(w, steps).there)(lib, k).data != Some((run(w, steps).here)(k).data),
        up_to_date(run(w, steps), lib, k),
    decreases steps.len(),
{
    if steps.len() > 0 {
        let rest = steps.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies (#[trigger] rest[i]).lib == lib && only_reads(rest[i].act) by {
            assert(rest[i] == steps[i]);
        }
        limit_a_waiting_change_stays_unseen(w, rest, lib, k);
        let before = run(w, rest);
        let s = steps[steps.len() - 1];
        assert(s == steps.last());
        assert(!listed(before, lib, k));
    }
}

/// zotero.org's version of a library is at least that of every object in it, and of
/// what Zinc has read.
pub open spec fn versions_grow(w: World, lib: int) -> bool {
    &&& (w.marks)(lib).pull <= (w.newest)(lib)
    &&& (w.read_at)(lib) <= (w.newest)(lib)
    &&& forall|k: int| (#[trigger] (w.there)(lib, k)).version <= (w.newest)(lib)
}

pub proof fn versions_keep_growing(w: World, s: Step, lib: int)
    requires
        versions_grow(w, lib),
    ensures
        versions_grow(step(w, s), lib),
{
    let t = step(w, s);
    assert forall|k: int| (#[trigger] (t.there)(lib, k)).version <= (t.newest)(lib) by {
        assert((w.there)(lib, k).version <= (w.newest)(lib));
    }
}

/// C5. The person leaves a group, others go on changing it (`away`), and the person
/// joins again. All that was here is as it was, also what was waiting to be sent, and
/// everything that others changed or deleted meanwhile is on the next pull's list.
pub proof fn a_group_that_is_joined_again_misses_nothing(
    home: spec_fn(int) -> int,
    w: World,
    away: Seq<Step>,
    lib: int,
    k: int,
)
    requires
        tidy(home, w),
        all_own(home, away),
        versions_grow(w, lib),
        home(k) == lib,
        (w.here)(k).known is Some ==> (w.here)(k).known->0 <= (w.newest)(lib),
        forall|i: int| 0 <= i < away.len() && (#[trigger] away[i]).lib == lib ==> away[i].act is Elsewhere,
    ensures
        ({
            let t = run(w, away);
            &&& (t.here)(k) == (w.here)(k)
            &&& (t.marks)(lib) == (w.marks)(lib)
            &&& versions_grow(t, lib)
            &&& (t.newest)(lib) >= (w.newest)(lib)
            &&& (t.there)(lib, k) == (w.there)(lib, k) || (t.there)(lib, k).version > (w.newest)(lib)
                && listed(step(t, Step { lib, act: Act::Read }), lib, k)
        }),
    decreases away.len(),
{
    if away.len() > 0 {
        let rest = away.drop_last();
        assert forall|i: int| 0 <= i < rest.len() && (#[trigger] rest[i]).lib == lib implies rest[i].act is Elsewhere by {
            assert(rest[i] == away[i]);
        }
        assert forall|i: int| 0 <= i < rest.len() implies own(home, #[trigger] rest[i]) by {
            assert(rest[i] == away[i]);
        }
        a_group_that_is_joined_again_misses_nothing(home, w, rest, lib, k);
        tidy_after(home, w, rest);
        let (before, s) = (run(w, rest), away[away.len() - 1]);
        assert(s == away.last());
        versions_keep_growing(before, s, lib);
        if s.lib != lib {
            another_library_is_not_touched(home, before, s, lib);
        }
    }
}

/// The assumptions of C5 and of the limit above can be met: a paper of library 2 is read, and then
/// changed in Zinc.
pub proof fn a_waiting_change_can_be_reached()
    ensures
        ({
            let keep = Rule {
                merge: |a: int, b: int| Merged { value: b, unsent: false },
                deletion_stays: |k: int| true,
            };
            let steps = seq![
                Step { lib: 2, act: Act::Elsewhere { key: 25, data: Some(7) } },
                Step { lib: 2, act: Act::Read },
                Step { lib: 2, act: Act::Apply { rule: keep, failed: Set::empty() } },
                Step { lib: 2, act: Act::Settle { failed: Set::empty() } },
                Step { lib: 2, act: Act::Edit { key: 25, data: Some(8) } },
            ];
            let w = run(nothing_yet(), steps);
            &&& all_own(by_tens(), steps)
            &&& tidy(by_tens(), w)
            &&& (w.here)(25) == (Slot { owner: Some(2), data: 8, queued: Some(2), known: Some(1) })
            &&& (w.there)(2, 25) == (There { data: Some(7), version: 1 })
            &&& up_to_date(w, 2, 25)
            &&& versions_grow(w, 2)
            &&& (w.marks)(2).pull == 1
        }),
{
    let keep = Rule {
        merge: |a: int, b: int| Merged { value: b, unsent: false },
        deletion_stays: |k: int| true,
    };
    let steps = seq![
        Step { lib: 2, act: Act::Elsewhere { key: 25, data: Some(7) } },
        Step { lib: 2, act: Act::Read },
        Step { lib: 2, act: Act::Apply { rule: keep, failed: Set::empty() } },
        Step { lib: 2, act: Act::Settle { failed: Set::empty() } },
        Step { lib: 2, act: Act::Edit { key: 25, data: Some(8) } },
    ];
    reveal_with_fuel(run, 6);
    assert(steps.last() == steps[4]);
    assert(steps.drop_last().last() == steps[3]);
    assert(steps.drop_last().drop_last().last() == steps[2]);
    assert(steps.drop_last().drop_last().drop_last().last() == steps[1]);
    assert(steps.drop_last().drop_last().drop_last().drop_last().last() == steps[0]);
    tidy_after(by_tens(), nothing_yet(), steps);
}

fn main() {}

} // verus!
