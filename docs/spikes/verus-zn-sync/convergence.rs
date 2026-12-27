//! Quiescent progress of completed syncs, not a proof of the merge or I/O.
//! Direct: Zinc is the hub. Shared: zotero.org is the hub. Desktop is
//! always the second endpoint. The additional shared Z-D link is read only.
use vstd::prelude::*;
verus! {

pub struct Value {
    pub title: int,
    pub folder: Option<int>, // absent or present with this name
    pub member: bool,
}

pub open spec fn valid(x: Value) -> bool { x.member ==> x.folder is Some }

// A notice means at least one changed object or pending row, even if the
// values now match. A preview isn't an outgoing Zinc change (link.rs:139).
pub struct Edge {
    pub data: Value,
    pub to_hub: bool,
    pub from_hub: bool,
}

pub struct State {
    pub shared: bool,
    pub hub: Value,
    pub first: Edge,   // direct: W, shared: Z
    pub desk: Edge,
    pub preview: bool,
    pub note: bool,    // shared zotero_outbox, NOT a writable route
}

pub open spec fn dirty(e: Edge) -> bool { e.to_hub || e.from_hub }

pub open spec fn covered(s: State) -> bool {
    valid(s.hub) && valid(s.first.data) && valid(s.desk.data)
    && (s.preview || s.note ==> s.shared)
    && (s.first.data != s.hub ==> dirty(s.first) || s.preview)
    && (s.desk.data != s.hub ==> dirty(s.desk))
}

pub open spec fn done(s: State) -> bool {
    s.first.data == s.hub && s.desk.data == s.hub
    && !dirty(s.first) && !dirty(s.desk) && !s.note && !s.preview
}

pub open spec fn bit(b: bool) -> nat { if b { 1 } else { 0 } }

// An endpoint upload can create one download and a desktop note. A
// download can create a note but no new independent endpoint edit.
pub open spec fn rank(s: State) -> nat {
    4 * (bit(s.first.to_hub) + bit(s.desk.to_hub))
        + 2 * (bit(s.first.from_hub) + bit(s.desk.from_hub))
        + bit(s.note || s.preview)
}

pub enum Route { First, Desktop, Observe }

// A completed, current pull followed by all eligible writes. The caller
// supplies ANY valid conflict result, including a merge of different fields.
// No conflict rule is needed for progress. In shared mode the uploaded value
// excludes preview-only changes. Observe handles a preview not yet withdrawn.
pub open spec fn pair(s: State, desktop: bool, merged: Value) -> State {
    let e = if desktop { s.desk } else { s.first };
    let other = if desktop { s.first } else { s.desk };
    if !dirty(e) { s } else {
        let v = if !e.to_hub { s.hub }
            else if e.from_hub || (!desktop && s.preview) { merged }
            else { e.data };
        let settled = Edge { data: v, to_hub: false, from_hub: false };
        let pending = Edge { from_hub: other.from_hub || v != s.hub, ..other };
        State { hub: v, first: if desktop { pending } else { settled },
            desk: if desktop { settled } else { pending },
            // sync/link.rs:163-172. An outstanding preview may still need
            // the current synced desktop row even after a web patch.
            preview: s.preview,
            note: s.note || (s.shared && !desktop && v != e.data), ..s }
    }
}

// `Observe` is delivery of the final synced D row at the known version,
// not a timer tick. Equal content clears the note. If Zotero withdrew its
// preview, Apply is quiet and creates no outbound change (link.rs:163-172).
pub open spec fn step(s: State, route: Route, merged: Value) -> State {
    match route {
        Route::First => pair(s, false, merged),
        Route::Desktop => pair(s, true, merged),
        Route::Observe => if s.shared && !dirty(s.first) && !dirty(s.desk) {
            State { first: Edge { data: s.desk.data, ..s.first }, note: false, preview: false, ..s }
        } else { s },
    }
}

pub proof fn every_productive_step_decreases(s: State, route: Route, merged: Value)
    requires covered(s), valid(merged),
    ensures ({
        let t = step(s, route, merged);
        covered(t) && (t == s || rank(t) < rank(s))
            && (done(s) ==> t == s) && (rank(s) == 0 <==> done(s))
    }),
{
    match route { Route::First => {}, Route::Desktop => {}, Route::Observe => {} }
}

// One fair round services both routes, in either order, and delivers the
// final observation if ready. Choices may change on every round.
pub open spec fn round(s: State, reverse: bool, a: Value, b: Value) -> State {
    let x = pair(s, reverse, a);
    let y = pair(x, !reverse, b);
    step(y, Route::Observe, b)
}

pub proof fn fair_round(s: State, reverse: bool, a: Value, b: Value)
    requires covered(s), valid(a), valid(b),
    ensures ({
        let t = round(s, reverse, a, b);
        covered(t) && (done(s) ==> t == s) && (!done(s) ==> rank(t) < rank(s))
    }),
{
    let x = pair(s, reverse, a);
    let y = pair(x, !reverse, b);
    every_productive_step_decreases(s, if reverse { Route::Desktop } else { Route::First }, a);
    every_productive_step_decreases(x, if reverse { Route::First } else { Route::Desktop }, b);
    every_productive_step_decreases(y, Route::Observe, b);
    if dirty(s.first) || dirty(s.desk) { assert(x != s || y != x); }
}

pub struct Round { pub reverse: bool, pub a: Value, pub b: Value }

pub open spec fn finishes(s: State, trace: Seq<Round>) -> bool
    decreases trace.len(),
{
    if trace.len() == 0 { done(s) } else {
        let r = trace[0];
        finishes(round(s, r.reverse, r.a, r.b), trace.drop_first())
    }
}

pub proof fn both_routes_converge(s: State, trace: Seq<Round>)
    requires covered(s), trace.len() >= rank(s),
        forall|i: int| 0 <= i < trace.len() ==> valid(#[trigger] trace[i].a) && valid(trace[i].b),
    ensures finishes(s, trace), rank(s) <= 13,
    decreases trace.len(),
{
    if trace.len() > 0 {
        let r = trace[0];
        fair_round(s, r.reverse, r.a, r.b);
        let tail = trace.drop_first();
        assert forall|i: int| 0 <= i < tail.len() implies valid(#[trigger] tail[i].a) && valid(tail[i].b) by {
            assert(tail[i] == trace[i + 1]);
        }
        both_routes_converge(round(s, r.reverse, r.a, r.b), tail);
    }
}

// sync/api.rs:469-480: a disabled or unwritable desktop route returns Ok
// without a write. Repeated successful web syncs cannot drain that outbox.
pub open spec fn blocked(s: State, writable: bool) -> State {
    let t = pair(s, false, s.hub);
    if writable { pair(t, true, t.hub) } else { t }
}

pub proof fn limit_no_fault_is_not_fairness(old: Value, new: Value)
    requires valid(old), valid(new), old != new,
    ensures ({
        let s = State { shared: false, hub: new,
            first: Edge { data: new, to_hub: false, from_hub: false },
            desk: Edge { data: old, to_hub: false, from_hub: true },
            note: false, preview: false };
        covered(s) && !done(s) && blocked(s, false) == s && done(blocked(s, true))
    }),
{
}
fn main() {}
}
