//! Verus: document writes and identity, not the engine invariants already in
//! doc_session_state_machine.rs. Models, not executable Rust or Word automation.
//! Assumes a stable snapshot, distinct client field handles, faithful writes to
//! those handles, correct parsing, string encoding, and engine output by ID.
//! A citation ID is not a field handle, an engine ID or a cited paper's ID.
//! No guarantees about formatting, item resolution, concurrent client edits,
//! other commands (unlink, convert, insert), missing IDs or machine overflow.
use vstd::prelude::*;
verus! {

// zn-zport/src/integration.rs:214-266,670-720,5207-5247. Prefix stripping
// accepts full and stripped Zotero wire forms. Unknown prefixes (e.g. ADDIN
// EN.CITE), token continuations and parse failures are Other. Authorship is
// not tested. Name is the parsed citationID, not the possibly rewritten ci.id.
pub type Name = Seq<nat>;
pub enum Code { Other, Bibl, Item(Name) }
pub struct Field {
    pub code: Code, pub text: int, pub metadata: int, pub locked: bool,
    pub authored_by_zinc: bool,
}
pub struct Write {
    pub handle: int, pub rendered: Option<int>, pub metadata: int,
    pub keep_edit: bool, pub refresh: bool, pub adjacent: bool,
    // Summary of the following item run: it reaches an unlocked non-adjacent
    // item before a locked item or the end (4432-4472). Only then delete.
    pub has_merge_target: bool, pub remove_empty_bibl: bool,
}

// Project the scan and both emission paths to one arbitrary field. No write
// (including code-only changes) to Other. 4407-4430, 4576-4693, 4936-4965.
// 2279-2316: dontUpdate protects text, not metadata. 2346-2376 clones the ID.
pub open spec fn apply(f: Field, w: Write) -> Option<Field> {
    match f.code {
        Code::Other => Some(f),
        Code::Bibl => if w.remove_empty_bibl { Some(Field { code: Code::Other, ..f }) }
            else { Some(Field { text: w.rendered.unwrap_or(f.text), metadata: w.metadata, ..f }) },
        Code::Item(_) => if w.refresh && !f.locked && w.adjacent && w.has_merge_target { None }
            else {
                let lock = f.locked || w.keep_edit;
                Some(Field { text: if lock { f.text } else { w.rendered.unwrap_or(f.text) },
                    locked: lock, metadata: w.metadata, ..f })
            },
    }
}

pub open spec fn run(h: int, initial: Field, writes: Seq<Write>) -> Option<Field>
    decreases writes.len(),
{
    if writes.len() == 0 { Some(initial) } else {
        let prev = run(h, initial, writes.drop_last());
        if writes.last().handle != h || prev.is_none() { prev }
        else { apply(prev.unwrap(), writes.last()) }
    }
}

// Any prefix, including a partial batch, repeated refresh or a stop.
pub proof fn frame(h: int, f: Field, ws: Seq<Write>)
    ensures ({
        let out = run(h, f, ws);
        &&& f.code == Code::Other ==> out == Some(f)
        &&& f.code is Item && out.is_some() ==> out.unwrap().code == f.code
        &&& f.code is Item && f.locked ==> out.is_some() && out.unwrap().locked && out.unwrap().text == f.text
        &&& (forall|i: int| 0 <= i < ws.len() ==> (#[trigger] ws[i]).handle != h) ==> out == Some(f)
    }),
    decreases ws.len(),
{
    if ws.len() > 0 {
        let prev = ws.drop_last();
        frame(h, f, prev);
        if forall|i: int| 0 <= i < ws.len() ==> (#[trigger] ws[i]).handle != h {
            assert(ws[ws.len() - 1].handle != h);
            assert forall|i: int| 0 <= i < prev.len() implies (#[trigger] prev[i]).handle != h by {
                assert(prev[i] == ws[i]);
            }
        }
    }
}

// A valid Zotero citation from another author gets new text on refresh, and
// an adjacent pair loses the first field's ID by design. The merge copies
// citation_items into the last field, not the first citationID (4462-4465).
pub proof fn ownership_and_merge_limits()
    ensures ({
        let a = Field { code: Code::Item(seq![1nat]), text: 1, metadata: 0,
            locked: false, authored_by_zinc: false };
        let b = Field { code: Code::Item(seq![2nat]), ..a };
        let w = Write { handle: 0, rendered: Some(2), metadata: 1, keep_edit: false,
            refresh: true, adjacent: false, has_merge_target: false, remove_empty_bibl: false };
        &&& !a.authored_by_zinc && apply(a, w).unwrap().text != a.text
        &&& apply(a, Write { adjacent: true, has_merge_target: true, ..w }).is_none()
        &&& apply(b, Write { handle: 1, ..w }).unwrap().code == b.code
    }),
{}

// zn-services/src/api_routes/integration.rs:1442-1518. A wire ID is the
// nonempty base plus ~decimal(field index) (zn-zport:5610). Model stripping
// exactly that suffix by projection. Encode name#n as name.push(n), including
// literal suffixes in the input names. Reserve ALL kept bases before allocation.
// Only citations with a known item participate. No global fresh-name oracle.
pub struct Wire { pub base: Name, pub index: nat }
pub open spec fn seek(base: Name, n: nat, busy: Set<Name>) -> nat
    decreases busy.len(),
{
    if busy.contains(base.push(n)) {
        seek(base, n + 1, busy.remove(base.push(n)))
    } else { n }
}

pub proof fn first_unused(base: Name, n: nat, busy: Set<Name>)
    ensures ({
        let k = seek(base, n, busy);
        &&& k >= n
        &&& !busy.contains(base.push(k))
        &&& forall|j: nat| n <= j < k ==> busy.contains(#[trigger] base.push(j))
    }),
    decreases busy.len(),
{
    if busy.contains(base.push(n)) {
        let rest = busy.remove(base.push(n));
        first_unused(base, n + 1, rest);
        let k = seek(base, n, busy);
        assert(base.push(k)[base.len() as int] != base.push(n)[base.len() as int]);
        assert forall|j: nat| n <= j < k implies busy.contains(#[trigger] base.push(j)) by {
            if j > n { assert(rest.contains(base.push(j))); }
        }
    }
}

pub open spec fn allocate(base: Name, bases: Set<Name>, used: Set<Name>) -> Name {
    if !used.contains(base) { base } else { base.push(seek(base, 2, bases.union(used))) }
}

// The reverse map abstracts id_pairs. Each iteration extends it without
// changing ANY earlier association, even if a real base looks like a suffix.
// 1537-1543,1574-1582: both output paths use that same pair to route results.
pub proof fn append_pair(w: Wire, bases: Set<Name>, pairs: Map<Name, Wire>, old: Name)
    requires bases.contains(w.base),
    ensures ({
        let key = allocate(w.base, bases, pairs.dom());
        let next = pairs.insert(key, w);
        &&& !pairs.contains_key(key)
        &&& next[key] == w
        &&& pairs.contains_key(old) ==> next[old] == pairs[old]
        &&& key == w.base || !bases.contains(key)
        &&& !pairs.contains_key(w.base) ==> key == w.base
    }),
{
    if pairs.contains_key(w.base) {
        first_unused(w.base, 2, bases.union(pairs.dom()));
    }
}

// Two snapshots with arbitrary index shifts, reorders and different reserved
// names. A first occurrence always gets its own base. Later duplicates need not.
pub proof fn stable_first(a: Wire, b: Wire, before: Set<Name>, after: Set<Name>,
    reserved1: Set<Name>, reserved2: Set<Name>)
    requires a.base == b.base, !before.contains(a.base), !after.contains(b.base),
    ensures allocate(a.base, reserved1, before) == allocate(b.base, reserved2, after),
{}

pub proof fn duplicate_can_change_engine_id()
    ensures ({
        let x = seq![1nat];
        let bases = set![x, x.push(2)];
        // A:x, B:x, C:x#2. Delete A. B keeps its stored x but goes x#3 -> x.
        &&& allocate(x, bases, set![x]) == x.push(3)
        &&& allocate(x, bases, Set::empty()) == x
        &&& x.push(3) != x
    }),
{
    let x = seq![1nat];
    let busy = set![x, x.push(2)].union(set![x]);
    assert(x.push(2)[1] != x.push(3)[1]);
    assert(!busy.remove(x.push(2)).contains(x.push(3)));
    reveal_with_fuel(seek, 2);
}

// zn-cite-runtime/src/cite_session.rs:1432-1475, AFTER successful validation.
// Project pre + edited + post onto an arbitrary engine ID. Context is the
// union of pre and post, disjoint from the edit, with positive note overrides.
pub struct Cluster { pub items: Seq<int>, pub unsorted: bool, pub note: nat }
pub open spec fn resolve(current: Map<Name, Cluster>, context: Map<Name, nat>,
    edit: Name, value: Cluster, id: Name) -> Option<Cluster> {
    if id == edit { Some(value) }
    else if context.contains_key(id) {
        let c = current[id];
        Some(if context[id] > 0 { Cluster { note: context[id], ..c } } else { c })
    } else { None }
}

pub proof fn update_by_identity(current: Map<Name, Cluster>, context: Map<Name, nat>,
    edit: Name, value: Cluster, id: Name)
    requires context.dom().subset_of(current.dom()), !context.contains_key(edit),
    ensures ({
        let next = resolve(current, context, edit, value, id);
        &&& id == edit ==> next == Some(value)
        &&& context.contains_key(id) ==> next.is_some() && next.unwrap().items == current[id].items
            && next.unwrap().unsorted == current[id].unsorted
            && (context[id] == 0 ==> next == Some(current[id]))
        &&& next.is_none() <==> id != edit && !context.contains_key(id)
    }),
{}

fn main() {}
} // verus!
