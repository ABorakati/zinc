//! Proofs for copying a paper between My Library and groups.
//!
//!   verus docs/spikes/verus-zn-sync/copies.rs
//!
//! Modelled code: `core/native/crates/zn-connector/src/additems/copy_to_library.rs` and
//! `copy_to_library/existing.rs`: `copy_top_level`, `link`, `copy_one`, `all_or_nothing`,
//! `update_pieces`, `update_fields`, `all_tags`.
//!
//! Sections: A one paper and its copy, B the fields of a merge, C why the order matters.
//!
//! ASSUMED, not proven here:
//!   - One copy runs at a time, and nobody edits these two papers while it runs.
//!   - A new key is not in use.
//!   - SQLite's transactions are atomic, and a file is stored before its row (`add_file_with`).
//!   - The Rust code does what this model does. That link is tested, not proven: `stops.rs`
//!     beside the code stops a copy, a merge and an overwrite at its statements and tries again.
//!
//! NOT in the model: the content of files, annotations, collections, what the options leave out,
//! a paper that was copied more than once by other programs, and the sync that follows.
use vstd::prelude::*;

verus! {

// ============================================================================
// A. One paper and its copy
// ============================================================================

/// A file, link or note of the copy. Equal `text`: equal content.
pub struct Piece {
    pub text: int,
    pub trashed: bool,
}

/// What a run holds in memory (`Copier::made`).
pub struct Run {
    pub made: Set<int>,
    pub made_paper: bool,
}

pub struct World {
    /// The content of the original's pieces.
    pub texts: Set<int>,
    /// The keys that `owl:sameAs` links the original to.
    pub links: Set<int>,
    /// The copies in the other library.
    pub papers: Set<int>,
    /// The pieces of the copy, by key.
    pub pieces: Map<int, Piece>,
    pub run: Option<Run>,
}

/// What is committed at once. Zinc can stop between any two.
pub enum Step {
    Start,
    /// `link`, before there is a copy.
    Link { key: int },
    /// `create_item` for the paper.
    Make { key: int },
    /// `copy_one` for a piece whose content the copy does not have.
    Add { key: int, text: int },
    /// The last transaction of `update_pieces`.
    Trash { keys: Set<int> },
    Finish,
    /// `all_or_nothing` after an error: the pieces one by one, then the paper.
    ErasePiece { key: int },
    ErasePaper,
    /// The process is gone, and with it what was in memory.
    Stop,
    /// A person edits between two runs.
    PersonAdds { key: int, text: int },
    PersonTrashes { key: int },
    PersonChangesOriginal { texts: Set<int> },
}

pub open spec fn live(w: World, text: int) -> bool {
    exists|k: int| #[trigger] w.pieces.contains_key(k) && !w.pieces[k].trashed && w.pieces[k].text == text
}

/// The copy has all that the original has.
pub open spec fn complete(w: World) -> bool {
    forall|t: int| #[trigger] w.texts.contains(t) ==> live(w, t)
}

pub open spec fn by_person(s: Step) -> bool {
    s is PersonAdds || s is PersonTrashes || s is PersonChangesOriginal
}

pub open spec fn can(w: World, s: Step) -> bool {
    match s {
        Step::Start => w.run is None,
        Step::Link { key } => w.run is Some && w.papers =~= Set::empty() && !w.links.contains(key),
        // `linked_copies` found none, and `link` has run for this key.
        Step::Make { key } => w.run is Some && w.papers =~= Set::empty() && w.links.contains(key),
        Step::Add { key, text } => w.run is Some && !(w.papers =~= Set::empty()) && w.texts.contains(text)
            && !w.pieces.contains_key(key) && !live(w, text),
        Step::Trash { keys } => w.run is Some && keys.subset_of(w.pieces.dom())
            && forall|t: int| #[trigger] w.texts.contains(t) ==> exists|k: int| #[trigger]
                w.pieces.contains_key(k) && !keys.contains(k) && !w.pieces[k].trashed && w.pieces[k].text == t,
        Step::Finish => w.run is Some,
        Step::ErasePiece { key } => w.run is Some && w.run->0.made.contains(key),
        Step::ErasePaper => w.run is Some && w.run->0.made_paper && w.run->0.made =~= Set::empty(),
        Step::Stop => true,
        Step::PersonAdds { key, text } => w.run is None && !(w.papers =~= Set::empty()) && !w.pieces.contains_key(key),
        Step::PersonTrashes { key } => w.run is None && w.pieces.contains_key(key),
        Step::PersonChangesOriginal { .. } => w.run is None,
    }
}

pub open spec fn next(w: World, s: Step) -> World {
    match s {
        Step::Start => World { run: Some(Run { made: Set::empty(), made_paper: false }), ..w },
        Step::Link { key } => World { links: w.links.insert(key), ..w },
        Step::Make { key } => World {
            papers: w.papers.insert(key),
            run: Some(Run { made_paper: true, ..w.run->0 }),
            ..w
        },
        Step::Add { key, text } => World {
            pieces: w.pieces.insert(key, Piece { text, trashed: false }),
            run: Some(Run { made: w.run->0.made.insert(key), ..w.run->0 }),
            ..w
        },
        Step::Trash { keys } => World {
            pieces: Map::new(
                w.pieces.dom(),
                |k: int| Piece { text: w.pieces[k].text, trashed: w.pieces[k].trashed || keys.contains(k) },
            ),
            run: None,
            ..w
        },
        Step::Finish | Step::Stop => World { run: None, ..w },
        Step::ErasePiece { key } => World {
            pieces: w.pieces.remove(key),
            run: Some(Run { made: w.run->0.made.remove(key), ..w.run->0 }),
            ..w
        },
        Step::ErasePaper => World { papers: Set::empty(), run: None, ..w },
        Step::PersonAdds { key, text } => World { pieces: w.pieces.insert(key, Piece { text, trashed: false }), ..w },
        Step::PersonTrashes { key } => World {
            pieces: w.pieces.insert(key, Piece { text: w.pieces[key].text, trashed: true }),
            ..w
        },
        Step::PersonChangesOriginal { texts } => World { texts, ..w },
    }
}

/// `to` follows from `from` by these steps, in this order.
pub open spec fn leads(from: World, steps: Seq<Step>, to: World) -> bool
    decreases steps.len(),
{
    if steps.len() == 0 {
        from == to
    } else {
        can(from, steps[0]) && leads(next(from, steps[0]), steps.skip(1), to)
    }
}

/// Before the first copy.
pub open spec fn nothing_copied(w: World) -> bool {
    w.papers =~= Set::empty() && w.pieces =~= Map::empty() && w.run is None
}

pub open spec fn sound(w: World) -> bool {
    &&& forall|a: int, b: int| #[trigger] w.papers.contains(a) && #[trigger] w.papers.contains(b) ==> a == b
    &&& w.papers.subset_of(w.links)
    &&& w.papers =~= Set::empty() ==> w.pieces.dom() =~= Set::empty()
    &&& w.run is Some ==> w.run->0.made.subset_of(w.pieces.dom())
    &&& w.run is Some && w.run->0.made_paper ==> w.pieces.dom().subset_of(w.run->0.made)
}

proof fn a_step_keeps_it_sound(w: World, s: Step)
    requires sound(w), can(w, s),
    ensures sound(next(w, s)),
{
    let n = next(w, s);
    match s {
        Step::Make { key } => {
            assert(n.papers.contains(key));
        }
        Step::Add { key, text } => {
            assert(n.pieces.dom() =~= w.pieces.dom().insert(key));
        }
        Step::Trash { keys } => {
            assert(n.pieces.dom() =~= w.pieces.dom());
        }
        Step::ErasePiece { key } => {
            assert(n.pieces.dom() =~= w.pieces.dom().remove(key));
        }
        Step::ErasePaper => {
            assert(w.pieces.dom() =~= Set::empty());
        }
        Step::PersonAdds { key, text } => {
            assert(n.pieces.dom() =~= w.pieces.dom().insert(key));
        }
        Step::PersonTrashes { key } => {
            assert(n.pieces.dom() =~= w.pieces.dom());
        }
        _ => {}
    }
}

proof fn always_sound(from: World, steps: Seq<Step>, to: World)
    requires sound(from), leads(from, steps, to),
    ensures sound(to),
    decreases steps.len(),
{
    if steps.len() > 0 {
        a_step_keeps_it_sound(from, steps[0]);
        always_sound(next(from, steps[0]), steps.skip(1), to);
    }
}

/// A1. However often Zinc copies, fails, stops and tries again, and whatever people edit in
/// between: there is never a second copy, and the one there is can be found by its link.
proof fn at_most_one_copy(from: World, steps: Seq<Step>, to: World)
    requires nothing_copied(from), leads(from, steps, to),
    ensures
        forall|a: int, b: int| to.papers.contains(a) && to.papers.contains(b) ==> a == b,
        forall|a: int| to.papers.contains(a) ==> to.links.contains(a),
{
    assert(from.pieces.dom() =~= Set::empty());
    always_sound(from, steps, to);
}

/// What was in the copy is there, at least in the trash, and no run regards it as its own.
pub open spec fn keeps(old: World, w: World) -> bool {
    &&& forall|k: int| #[trigger] old.pieces.contains_key(k) ==> w.pieces.contains_key(k)
        && w.pieces[k].text == old.pieces[k].text && !(w.run is Some && w.run->0.made.contains(k))
    &&& old.pieces.dom() =~= Set::empty() || !(w.run is Some && w.run->0.made_paper)
}

/// The old pieces are all in place, or the copy has all that the original has.
pub open spec fn old_or_new(old: World, w: World) -> bool {
    ||| forall|k: int| #[trigger] old.pieces.contains_key(k) && !old.pieces[k].trashed ==> w.pieces.contains_key(k)
        && !w.pieces[k].trashed
    ||| complete(w) && (w.run is Some ==> w.run->0.made =~= Set::empty())
}

proof fn a_step_keeps_the_old(old: World, w: World, s: Step)
    requires
        sound(w), can(w, s), !by_person(s), keeps(old, w), old_or_new(old, w),
        old.pieces.dom() =~= Set::empty() || !(w.papers =~= Set::empty()),
    ensures
        keeps(old, next(w, s)), old_or_new(old, next(w, s)),
        old.pieces.dom() =~= Set::empty() || !(next(w, s).papers =~= Set::empty()),
{
    let n = next(w, s);
    match s {
        Step::Trash { keys } => {
            assert forall|t: int| #[trigger] n.texts.contains(t) implies live(n, t) by {
                let k = choose|k: int| #[trigger] w.pieces.contains_key(k) && !keys.contains(k)
                    && !w.pieces[k].trashed && w.pieces[k].text == t;
                assert(n.pieces.contains_key(k) && !n.pieces[k].trashed && n.pieces[k].text == t);
            }
            assert(complete(n));
        }
        Step::Add { key, text } => {
            // Nothing is missing once the copy is complete, so then no step gets here.
            assert(!complete(w));
        }
        Step::Make { key } => {
            assert(n.papers.contains(key));
            assert(w.pieces.dom() =~= Set::empty());
            assert forall|k: int| old.pieces.contains_key(k) implies false by {
                assert(w.pieces.dom().contains(k));
            }
        }
        Step::ErasePaper => {
            assert(old.pieces.dom() =~= Set::empty());
            assert forall|k: int| old.pieces.contains_key(k) implies false by {
                assert(old.pieces.dom().contains(k));
            }
        }
        Step::ErasePiece { key } => {
            if complete(w) && w.run->0.made =~= Set::empty() {
                assert(false);
            }
        }
        _ => {
            assert(n.pieces == w.pieces && n.texts == w.texts);
            if complete(w) {
                assert forall|t: int| #[trigger] n.texts.contains(t) implies live(n, t) by {
                    assert(live(w, t));
                    let k = choose|k: int| #[trigger] w.pieces.contains_key(k) && !w.pieces[k].trashed
                        && w.pieces[k].text == t;
                    assert(n.pieces.contains_key(k));
                }
            }
        }
    }
}

proof fn many_steps_keep_the_old(old: World, from: World, steps: Seq<Step>, to: World)
    requires
        sound(from), leads(from, steps, to), keeps(old, from), old_or_new(old, from),
        old.pieces.dom() =~= Set::empty() || !(from.papers =~= Set::empty()),
        forall|i: int| 0 <= i < steps.len() ==> !by_person(#[trigger] steps[i]),
    ensures keeps(old, to), old_or_new(old, to),
    decreases steps.len(),
{
    if steps.len() > 0 {
        a_step_keeps_it_sound(from, steps[0]);
        a_step_keeps_the_old(old, from, steps[0]);
        assert forall|i: int| 0 <= i < steps.skip(1).len() implies !by_person(#[trigger] steps.skip(1)[i]) by {
            assert(steps.skip(1)[i] == steps[i + 1]);
        }
        many_steps_keep_the_old(old, next(from, steps[0]), steps.skip(1), to);
    }
}

/// A2. Zinc loses no file or note of the copy. At any moment, also after failures and stops, each
/// one that was there is there with its content, at least in the trash.
proof fn nothing_is_lost(from: World, steps: Seq<Step>, to: World)
    requires
        sound(from), from.run is None, leads(from, steps, to),
        forall|i: int| 0 <= i < steps.len() ==> !by_person(#[trigger] steps[i]),
    ensures
        forall|k: int| #[trigger] from.pieces.contains_key(k) ==> to.pieces.contains_key(k)
            && to.pieces[k].text == from.pieces[k].text,
{
    many_steps_keep_the_old(from, from, steps, to);
}

/// A3. At any moment the copy has all its old files and notes in place, or all of the original.
/// So an overwrite never leaves a paper with neither its old PDF nor the new one.
proof fn the_old_pieces_go_last(from: World, steps: Seq<Step>, to: World)
    requires
        sound(from), from.run is None, leads(from, steps, to),
        forall|i: int| 0 <= i < steps.len() ==> !by_person(#[trigger] steps[i]),
    ensures
        (forall|k: int| #[trigger] from.pieces.contains_key(k) && !from.pieces[k].trashed
            ==> to.pieces.contains_key(k) && !to.pieces[k].trashed) || complete(to),
{
    many_steps_keep_the_old(from, from, steps, to);
}

// Trying again finishes.

proof fn in_two_parts(a: World, first: Seq<Step>, b: World, second: Seq<Step>, c: World)
    requires leads(a, first, b), leads(b, second, c),
    ensures leads(a, first + second, c),
    decreases first.len(),
{
    if first.len() == 0 {
        assert(first + second =~= second);
    } else {
        in_two_parts(next(a, first[0]), first.skip(1), b, second, c);
        assert((first + second).skip(1) =~= first.skip(1) + second);
        assert((first + second)[0] == first[0]);
    }
}

proof fn one_step(w: World, s: Step)
    requires can(w, s),
    ensures leads(w, seq![s], next(w, s)),
{
    assert(seq![s].skip(1) =~= Seq::empty());
    assert(leads(next(w, s), seq![s].skip(1), next(w, s)));
}

proof fn a_new_key(used: Set<int>) -> (key: int)
    ensures !used.contains(key), forall|k: int| used.contains(k) ==> k < key,
    decreases used.len(),
{
    if used.len() == 0 {
        assert(used =~= Set::empty());
        0
    } else {
        let one = used.choose();
        let rest = a_new_key(used.remove(one));
        if one < rest { rest } else { one + 1 }
    }
}

pub open spec fn missing(w: World) -> Set<int> {
    w.texts.filter(|t: int| !live(w, t))
}

/// Adds what is missing, piece by piece.
proof fn adding_ends(w: World) -> (r: (Seq<Step>, World))
    requires sound(w), w.run is Some, !(w.papers =~= Set::empty()),
    ensures
        leads(w, r.0, r.1), sound(r.1), complete(r.1), r.1.run is Some, r.1.papers == w.papers,
        r.1.texts == w.texts, r.0.len() == missing(w).len(),
    decreases missing(w).len(),
{
    w.texts.lemma_len_filter(|t: int| !live(w, t));
    if missing(w).len() == 0 {
        assert(missing(w) =~= Set::empty());
        assert forall|t: int| #[trigger] w.texts.contains(t) implies live(w, t) by {
            assert(!missing(w).contains(t));
        }
        (Seq::empty(), w)
    } else {
        let text = missing(w).choose();
        assert(missing(w).contains(text));
        let key = a_new_key(w.pieces.dom());
        assert(!w.pieces.contains_key(key));
        let s = Step::Add { key, text };
        let n = next(w, s);
        a_step_keeps_it_sound(w, s);
        assert(missing(n) =~= missing(w).remove(text)) by {
            assert(n.pieces.contains_key(key) && n.pieces[key].text == text);
            assert forall|t: int| t != text implies live(n, t) == live(w, t) by {
                if live(w, t) {
                    let k = choose|k: int| #[trigger] w.pieces.contains_key(k) && !w.pieces[k].trashed
                        && w.pieces[k].text == t;
                    assert(n.pieces.contains_key(k) && n.pieces[k] == w.pieces[k]);
                }
                if live(n, t) {
                    let k = choose|k: int| #[trigger] n.pieces.contains_key(k) && !n.pieces[k].trashed
                        && n.pieces[k].text == t;
                    assert(w.pieces.contains_key(k) && n.pieces[k] == w.pieces[k]);
                }
            }
        }
        let (rest, end) = adding_ends(n);
        one_step(w, s);
        in_two_parts(w, seq![s], n, rest, end);
        (seq![s] + rest, end)
    }
}

/// A4. Wherever Zinc stopped, one more run without a fault ends with exactly one copy that has all
/// of the original. It takes at most one step for each missing piece, and four more.
proof fn trying_again_finishes(w: World, new: int) -> (r: (Seq<Step>, World))
    requires sound(w), w.run is None, !w.links.contains(new),
    ensures
        leads(w, r.0, r.1), complete(r.1), r.1.run is None, r.1.texts == w.texts,
        exists|k: int| r.1.papers =~= set![k],
        w.papers =~= Set::empty() || r.1.papers == w.papers,
        r.0.len() <= w.texts.len() + 4,
{
    let a = next(w, Step::Start);
    one_step(w, Step::Start);
    a_step_keeps_it_sound(w, Step::Start);
    let (first, b) = if w.papers =~= Set::empty() {
        let linked = next(a, Step::Link { key: new });
        one_step(a, Step::Link { key: new });
        a_step_keeps_it_sound(a, Step::Link { key: new });
        in_two_parts(w, seq![Step::Start], a, seq![Step::Link { key: new }], linked);
        let made = next(linked, Step::Make { key: new });
        one_step(linked, Step::Make { key: new });
        a_step_keeps_it_sound(linked, Step::Make { key: new });
        let two = seq![Step::Start] + seq![Step::Link { key: new }];
        in_two_parts(w, two, linked, seq![Step::Make { key: new }], made);
        assert(made.papers.contains(new));
        (two + seq![Step::Make { key: new }], made)
    } else {
        (seq![Step::Start], a)
    };
    let (adds, c) = adding_ends(b);
    in_two_parts(w, first, b, adds, c);
    b.texts.lemma_len_filter(|t: int| !live(b, t));
    let end = next(c, Step::Finish);
    one_step(c, Step::Finish);
    in_two_parts(w, first + adds, c, seq![Step::Finish], end);
    assert forall|t: int| #[trigger] end.texts.contains(t) implies live(end, t) by {
        assert(live(c, t));
        let k = choose|k: int| #[trigger] c.pieces.contains_key(k) && !c.pieces[k].trashed && c.pieces[k].text == t;
        assert(end.pieces.contains_key(k));
    }
    let only = end.papers.choose();
    assert(end.papers.contains(only)) by {
        if forall|k: int| !end.papers.contains(k) {
            assert(end.papers =~= Set::empty());
        }
    }
    assert(end.papers =~= set![only]);
    (first + adds + seq![Step::Finish], end)
}

/// A5. Merging a finished copy again adds nothing.
proof fn a_finished_copy_gets_nothing(w: World, key: int, text: int)
    requires complete(w),
    ensures !can(w, Step::Add { key, text }),
{
}

// ============================================================================
// B. The fields of a merge (`update_fields`, `differing_fields`, `all_tags`)
// ============================================================================

/// `None`: empty. `chosen`: the person chose the value of the original.
pub open spec fn merged(original: Option<int>, copy: Option<int>, chosen: bool) -> Option<int> {
    if original is Some && (copy is None || copy == original || chosen) { original } else { copy }
}

pub open spec fn differs(original: Option<int>, copy: Option<int>) -> bool {
    original is Some && copy is Some && original != copy
}

/// B1. A merge empties no field and makes nothing up. It replaces a value only if the two differ,
/// which the person sees, and the person chose so.
proof fn a_merge_replaces_only_what_was_chosen(original: Option<int>, copy: Option<int>, chosen: bool)
    ensures
        merged(original, copy, chosen) is None ==> original is None && copy is None,
        merged(original, copy, chosen) == original || merged(original, copy, chosen) == copy,
        copy is Some && merged(original, copy, chosen) != copy ==> chosen && differs(original, copy),
        copy is None ==> merged(original, copy, chosen) == original,
{
}

/// B2. Merging again with the same choices changes nothing, so a repeated or resumed merge is safe.
proof fn merging_twice_is_merging_once(original: Option<int>, copy: Option<int>, chosen: bool)
    ensures
        merged(original, merged(original, copy, chosen), chosen) == merged(original, copy, chosen),
        chosen ==> !differs(original, merged(original, copy, chosen)),
{
}

/// B3. A merge removes no tag of either side.
proof fn tags_of_both(original: Set<int>, copy: Set<int>)
    ensures
        original.subset_of(copy + original.difference(copy)),
        copy.subset_of(copy + original.difference(copy)),
        (copy + original.difference(copy)) =~= copy + original,
{
}

// ============================================================================
// C. Why the order matters, and a limit
// ============================================================================

/// With the link written after the content, as Zinc did it at first, one stop is enough for a
/// second copy: the first one is not linked, so the next run does not find it.
proof fn a_late_link_makes_two(links: Set<int>)
    requires !links.contains(1), !links.contains(2),
    ensures ({
        let after_stop = set![1int];
        let found = after_stop.intersect(links);
        let after_second = after_stop.insert(2);
        found =~= Set::empty() && after_second.contains(1) && after_second.contains(2)
    }),
{
}

/// With one transaction for each old piece, an error at the second one erases the new PDF when
/// the old one is in the trash already: the copy has neither. A3 forbids this state.
proof fn a_trash_in_parts_can_leave_neither()
    ensures ({
        let old = Map::<int, Piece>::empty().insert(1, Piece { text: 10, trashed: false });
        let added = old.insert(2, Piece { text: 20, trashed: false });
        let trashed = added.insert(1, Piece { text: 10, trashed: true });
        let erased = trashed.remove(2);
        forall|k: int| #[trigger] erased.contains_key(k) ==> erased[k].trashed
    }),
{
}

/// Limit: Zinc stops between adding the new version of a note and trashing the old one. The next
/// merge finds the new one there and asks nothing, so both stay. Nothing is lost.
proof fn limit_the_old_version_can_stay()
    ensures exists|w: World| #![auto] sound(w) && w.run is None && complete(w) && live(w, 10) && !w.texts.contains(10),
{
    let pieces = Map::<int, Piece>::empty().insert(1, Piece { text: 10, trashed: false }).insert(
        2,
        Piece { text: 20, trashed: false },
    );
    let before = World { texts: set![20int], links: set![7int], papers: set![7int], run: None,
        pieces: Map::<int, Piece>::empty().insert(1, Piece { text: 10, trashed: false }) };
    assert(before.papers.contains(7));
    assert(before.pieces.dom() =~= set![1int]);
    assert(sound(before));
    let started = next(before, Step::Start);
    a_step_keeps_it_sound(before, Step::Start);
    assert(!live(started, 20));
    a_step_keeps_it_sound(started, Step::Add { key: 2, text: 20 });
    let added = next(started, Step::Add { key: 2, text: 20 });
    a_step_keeps_it_sound(added, Step::Stop);
    let w = next(added, Step::Stop);
    assert(w.pieces.contains_key(1) && w.pieces[1].text == 10);
    assert(w.pieces.contains_key(2) && w.pieces[2].text == 20);
    assert(live(w, 10) && live(w, 20));
    assert(complete(w));
    assert(!w.texts.contains(10));
}

fn main() {
}

} // verus!
