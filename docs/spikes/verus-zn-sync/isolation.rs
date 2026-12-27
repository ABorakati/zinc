//! One (type,key) slot. The owner tags on queue and version are provenance
//! for the specification. SQL does not use them in the lookups below.
use vstd::prelude::*;
verus! {
pub struct Slot {
    pub owner: Option<int>, pub data: int, pub queued_by: Option<int>,
    pub version: Option<nat>, pub learned_from: Option<int>,
}

// pull.rs:388,1358-1382,1890. For annotations owner is the attachment's
// library from the join. Missing or foreign parents fail the upsert.
pub open spec fn collides(s: Slot, lib: int) -> bool {
    s.owner is Some && s.owner != Some(lib)
}
pub open spec fn store(s: Slot, lib: int, data: int, parent_ok: bool) -> Slot {
    if collides(s, lib) || !parent_ok { s }
    else { Slot { owner: Some(lib), data, ..s } }
}

// Version bookkeeping is separate from saving content. An absent row with
// an outstanding deletion can also have its version recorded (1814-1820).
pub open spec fn record(s: Slot, lib: int, v: nat) -> Slot {
    let here = match s.owner { Some(id) => id == lib, None => s.queued_by is Some };
    if here { Slot { version: Some(v), learned_from: Some(lib), ..s } } else { s }
}

pub open spec fn forget(s: Slot, lib: int) -> Slot {
    if s.owner is None || s.owner == Some(lib) {
        Slot { version: None, learned_from: None, ..s }
    } else { s }
}

// Ordinary item or folder, no dependent item blocking deletion. Project
// the outbox and version effects of delete_remote followed by to_forget.
pub open spec fn erase(s: Slot, lib: int) -> Slot {
    let r = if collides(s, lib) || (s.queued_by is Some && s.owner is Some) { s }
        else { Slot { owner: None, queued_by: None, ..s } };
    forget(r, lib)
}

pub proof fn foreign_live_row_is_guarded(s: Slot, lib: int, x: int, parent_ok: bool, v: nat)
    requires s.owner is Some, s.owner != Some(lib),
    ensures store(s, lib, x, parent_ok) == s, record(s, lib, v) == s,
        erase(s, lib) == s, forget(s, lib) == s,
{
}

// known_versions is keyed by type and key, not library. A retry can
// force a fetch independently. This models normal version discovery.
pub open spec fn fetch(s: Slot, incoming: nat) -> bool {
    s.version is None || s.version->Some_0 < incoming
}
pub open spec fn personal() -> Slot {
    Slot { owner: Some(1), data: 42, queued_by: None, version: Some(10), learned_from: Some(1) }
}
pub proof fn limit_version_shadows_group()
    ensures !fetch(personal(), 7), fetch(personal(), 11),
        store(personal(), 2, 99, true) == personal(),
{
}

pub open spec fn deleted_personal() -> Slot {
    Slot { owner: None, queued_by: Some(1), ..personal() }
}
pub proof fn limit_other_delete_consumes_tombstone()
    ensures erase(deleted_personal(), 2).queued_by is None,
        erase(deleted_personal(), 2).version is None,
        record(deleted_personal(), 2, 11).learned_from == Some(2),
{
}

// keep_members runs before delete_remote's collision check. An unqueued
// member gets remember() for its own library. An existing baseline gets
// rewritten to exclude this folder. Only the member queue is projected.
pub struct Member { pub owner: int, pub queued: bool, pub base_contains: bool }
pub open spec fn prepare(f: Slot, item: Member) -> Member {
    if f.queued_by is Some { Member { queued: true, base_contains: false, ..item } }
    else { item }
}
pub proof fn limit_foreign_member_prepared()
    ensures ({
        let f = Slot { queued_by: Some(1), ..personal() };
        let item = Member { owner: 1, queued: false, base_contains: true };
        let r = prepare(f, item);
        erase(f, 2) == f && r.owner != 2 && r.queued && !r.base_contains
    }),
{
}
fn main() {}
}
