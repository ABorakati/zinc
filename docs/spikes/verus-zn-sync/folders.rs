//! Folder safety and counterexamples. Run `verus docs/spikes/verus-zn-sync/folders.rs`.
//! Standalone projections of zn-sync, not verification of Rust or SQLite. See README.md.
//! Z = Zinc, D = desktop Zotero, W = zotero.org. A bit can represent one edge
//! (child under parent, paper in folder). No bound on the number of other edges.
use vstd::prelude::*;

verus! {

// A. delete_remote (websync/pull.rs and sync/apply.rs). Follow the unique
// path from the named root to an arbitrary existing descendant. `named` is
// the apply batch, not the closure of server-side cascades. Read the outbox
// for the source of this deletion, not the union of the two outboxes.
pub struct Batch {
    pub named: Set<int>,
    pub web_queue: Set<int>,
    pub desktop_queue: Set<int>,
    pub from_web: bool,
}

pub open spec fn goes(b: Batch, k: int) -> bool {
    b.named.contains(k) && !(if b.from_web { b.web_queue } else { b.desktop_queue }).contains(k)
}

// keep_subcollections scans the original recursive query, even after it cuts
// an edge. SQLite can reach the last row iff every edge remains connected.
pub open spec fn cut(b: Batch, root: int, parent: int, child: int) -> bool {
    !goes(b, child) && (parent == root || goes(b, parent))
}

pub open spec fn cascades(b: Batch, path: Seq<int>) -> bool
    recommends path.len() > 0,
    decreases path.len(),
{
    if path.len() <= 1 {
        goes(b, path[0])
    } else {
        cascades(b, path.drop_last())
            && !cut(b, path[0], path[path.len() - 2], path.last())
    }
}

pub proof fn only_named_unqueued_rows_can_fall(b: Batch, path: Seq<int>)
    requires path.len() > 0,
    ensures cascades(b, path) ==> goes(b, path.last()),
    decreases path.len(),
{
    if path.len() > 1 {
        only_named_unqueued_rows_can_fall(b, path.drop_last());
        assert(path.drop_last().last() == path[path.len() - 2]);
    }
}

// One observation per committed delete that could reach k. Other transactions
// can change either queue and the entire ancestry. A stop or rollback has no
// path. This is survival against cascades, not against an explicit local erase.
pub struct Attempt {
    pub batch: Batch,
    pub path: Seq<int>,
}

pub open spec fn survives(h: Seq<Attempt>) -> bool
    decreases h.len(),
{
    h.len() == 0 || (survives(h.drop_last()) && (h.last().path.len() == 0
        || !cascades(h.last().batch, h.last().path)))
}

pub proof fn any_pull_order(h: Seq<Attempt>, k: int)
    requires forall|i: int| 0 <= i < h.len() ==> (#[trigger] h[i]).path.len() == 0
        || (h[i].path.last() == k && !goes(h[i].batch, k)),
    ensures survives(h),
    decreases h.len(),
{
    if h.len() > 0 {
        let rest = h.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies (#[trigger] rest[i]).path.len() == 0
            || (rest[i].path.last() == k && !goes(rest[i].batch, k)) by {
            assert(rest[i] == h[i]);
        }
        any_pull_order(rest, k);
        let a = h.last();
        if a.path.len() > 0 {
            only_named_unqueued_rows_can_fall(a.batch, a.path);
        }
    }
}

// B. Outbound deletes. Project build_push's (rank, max_seq) sort onto two
// collections of equal rank. Only an erase of a still-live row makes news.
// A pair can straddle a batch boundary. A lost reply does not undo news.
pub struct Tree {
    pub parent: bool,
    pub child: bool,
    pub inside: bool,
    pub paper: bool,
    pub child_listed: bool,
    pub version: nat,
}

pub open spec fn tree() -> Tree {
    Tree { parent: true, child: true, inside: true, paper: true, child_listed: false, version: 1 }
}

pub open spec fn erase(t: Tree, parent: bool, header: nat) -> Tree {
    if header != t.version || !(if parent { t.parent } else { t.child }) { t }
    else {
        let lost = !parent || t.inside;
        Tree { parent: t.parent && !parent, child: t.child && !lost,
            inside: false, paper: t.paper && !lost,
            child_listed: t.child_listed || !parent, version: t.version + 1 }
    }
}

pub open spec fn erase_pair(child_seq: nat, parent_seq: nat, stop_after_first: bool) -> Tree {
    let parent_first = parent_seq < child_seq;
    let t = erase(tree(), parent_first, 1);
    if stop_after_first { t } else { erase(t, !parent_first, t.version) }
}

pub proof fn child_deletion_is_announced(child_seq: nat, parent_seq: nat, stop: bool)
    requires child_seq < parent_seq,
    ensures
        erase_pair(child_seq, parent_seq, stop).child_listed,
        !erase_pair(child_seq, parent_seq, stop).child,
        erase_pair(child_seq, parent_seq, stop).parent == stop,
{
}

// take_out_of_deleted runs after collection upserts, before setting a missing
// parent to NULL. remember captures the still-attached value unless queued.
// A shared desktop import deliberately skips this call. The web path never does.
pub struct Move {
    pub inside: bool,
    pub queued: bool,
    pub pristine: Option<bool>,
}

pub open spec fn orphan(m: Move, parent_queued: bool, shared_desktop: bool) -> Move {
    let remember = m.inside && parent_queued && !m.queued && !shared_desktop;
    Move { inside: false, queued: m.queued || remember,
        pristine: if remember { Some(m.inside) } else { m.pristine } }
}

// folders_there / is_in_there: one committed child lookup before planning.
// rewrite changes the parent in pristine and sent. With no pristine,
// remember also queues the live child. The parent bit suffices for the patch.
pub open spec fn discover(m: Move, found: bool) -> Move {
    if !found { m } else {
        Move { queued: m.queued || m.pristine is None, pristine: Some(true), ..m }
    }
}

// push.rs:1162,1312-1320. `planned` is the ORIGINAL erase set.
pub open spec fn permits(found: bool, moved: bool, planned: bool) -> bool {
    !found || moved || planned
}

pub open spec fn push_parent(t: Tree, local: Move, header: nat, failed: bool, stop: bool) -> Tree {
    let found = t.child && t.inside;
    let m = discover(local, found);
    let send = m.queued && m.pristine != Some(m.inside);
    if header != t.version { t } else {
        let after = if send && !failed {
            Tree { inside: m.inside, version: t.version + 1, ..t }
        } else { t };
        if stop || !permits(found, send && !failed, false) { after }
        else { erase(after, true, after.version) }
    }
}


pub proof fn incoming_move_out_before_erase(header: nat, stop: bool)
    ensures ({
        let m = orphan(Move { inside: true, queued: false, pristine: None }, true, false);
        let t = push_parent(tree(), m, header, false, stop);
        t.child && t.paper && (header == 1 && !stop ==> !t.parent && !t.inside)
    }),
{
}

pub proof fn failed_move_holds_parent()
    ensures ({
        let m = orphan(Move { inside: true, queued: false, pristine: None }, true, false);
        let t = push_parent(tree(), m, 1, true, false);
        m.queued && t == tree()
    }),
{
}

// P contains C contains G on W. Z moved G out, then deleted P and C.
// The failed G upsert blocks C, but P still sees C in `erased`.
// Project the server cascade on the P -> G ancestor relation.
pub proof fn limit_blocked_child_does_not_block_grandparent()
    ensures ({
        let delete_c = permits(true, false, false);
        let delete_p = permits(true, false, true);
        let w = if delete_p { erase(tree(), true, 1) } else { tree() };
        !delete_c && delete_p && !w.child && !w.child_listed
    }),
{
}

// sync/link.rs:71,141. One established object, no competing Z edits, no
// prior preview. For one unsynced change the merge base is ours. For a
// withdrawn preview, synced with the known version, Apply is quiet too.
pub open spec fn shared(desktop: Option<int>, web: Option<int>, followed: bool) -> bool {
    desktop is Some && desktop == web && followed
}

pub open spec fn merge_bit(base: bool, ours: bool, theirs: bool) -> bool {
    if ours == base { theirs } else { ours }
}

pub open spec fn read_desktop(ours: bool, theirs: bool, same_account: bool, synced: bool, current: bool) -> Move {
    let apply = !same_account || !synced || current;
    let merged = if apply { merge_bit(ours, ours, theirs) } else { ours };
    Move { inside: merged, queued: !same_account && merged != ours,
        pristine: if !same_account && merged != ours { Some(ours) } else { None } }
}

// D moves C out, Z reads D, then Z deletes now-empty P before D syncs.
// The server has not moved C. This is not a stale library write.
pub open spec fn preview_then_delete(same_account: bool) -> Tree {
    let d = Tree { inside: false, ..tree() };
    let z = read_desktop(tree().inside, d.inside, same_account, false, true);
    if z.inside { tree() } else { push_parent(tree(), z, 1, false, false) }
}

pub proof fn preview_move_precedes_delete(account: int, desktop: Option<int>)
    ensures ({
        let t = preview_then_delete(shared(desktop, Some(account), true));
        !t.parent && t.child && !t.inside && t.paper
    }),
{
}

// C. keep_members, send_members, settle, push. Projection on one existing
// top-level paper and one folder. A sent row projects to a bool. Duplicate
// rows don't matter for patch or for majority against an absent membership.
pub struct Paper {
    pub here: bool,
    pub queued: bool,
    pub pristine: Option<bool>,
    pub sent: Set<bool>,
}

pub open spec fn clean(member: bool) -> Paper {
    Paper { here: member, queued: false, pristine: None, sent: Set::empty() }
}

pub open spec fn outside(p: Paper) -> Paper {
    Paper { pristine: if p.pristine is Some { Some(false) } else { None },
        sent: if p.sent.contains(true) { p.sent.remove(true).insert(false) } else { p.sent }, ..p }
}

pub open spec fn keep_members(p: Paper, named: bool, folder_queued: bool) -> Paper {
    if !named || !folder_queued || !p.here { p }
    else if p.queued { outside(p) }
    else { Paper { queued: true, pristine: Some(false), ..clean(p.here) } }
}

// If the other side also edited this paper it arrives without the folder.
// majority(base, sent, false) = base && sent. Without a base or sent
// row, reconcile unites the sets. Other fields can also keep a row queued.
pub open spec fn settle_absent(p: Paper, other_dirty: bool) -> Paper {
    if !p.queued { clean(false) } else {
        let base = !p.sent.contains(false) && (p.pristine == Some(true)
            || (p.pristine is None && p.sent.contains(true)));
        let here = merge_bit(base, p.here, false);
        if here || other_dirty {
            Paper { queued: true, pristine: Some(false), ..clean(here) }
        } else { clean(false) }
    }
}

// Web: one transaction. Desktop: the preparation is a separate transaction
// (apply.rs:1290), so both the prefix and the full result matter.
pub open spec fn pull_paper(p: Paper, named: bool, folder_queued: bool, changed: bool, dirty: bool) -> Paper {
    let before_items = keep_members(p, named, folder_queued);
    if changed { settle_absent(before_items, dirty) } else { before_items }
}

// push.rs:1067-1112. No pristine means a full write. A difference in
// another member can cause a whole-set patch. With a preview, set_to_send
// combines ours with the remembered server set, not the shown set.
pub open spec fn send(p: Paper, there: bool, eligible: bool, shown_base: Option<bool>, other_diff: bool) -> bool {
    let names = p.pristine != Some(p.here) || p.sent.contains(!p.here) || other_diff;
    if !eligible || !p.queued || !names { there }
    else if p.pristine is Some && shown_base is Some {
        merge_bit(p.pristine->Some_0, p.here, shown_base->Some_0)
    } else { p.here }
}

// A receipt is not needed to survive a stop. The outbox and the adjusted
// pristine row persist. An accepted member write already met the obligation.
pub open spec fn ready(p: Paper) -> bool {
    p.here && p.queued && p.pristine != Some(true)
}

pub proof fn keep_before_item_apply(p: Paper, changed: bool, dirty: bool)
    requires p.here,
    ensures
        ready(pull_paper(p, true, true, false, false)),
        ready(pull_paper(p, true, true, changed, dirty)),
{
}

pub enum Retry {
    Stop,             // also rollback, stale header or a refused request
    PrepareAgain,     // replay of the deletion, or the desktop prefix
    ApplyItem(bool),  // a new version still outside the folder
    EditOther,        // trigger on another field of the queued paper
    NoteSent,         // item request prepared, not yet accepted
    ForgetSent,       // definite refusal
    FolderAccepted,   // stop possible before the item batch
}

pub open spec fn retry(p: Paper, a: Retry) -> Paper {
    match a {
        Retry::Stop | Retry::FolderAccepted => p,
        Retry::PrepareAgain => pull_paper(p, true, true, false, false),
        Retry::ApplyItem(dirty) => settle_absent(p, dirty),
        Retry::EditOther => Paper { queued: true,
            pristine: if p.queued { p.pristine } else { Some(p.here) }, ..p },
        Retry::NoteSent => Paper { sent: p.sent.insert(p.here), ..p },
        Retry::ForgetSent => Paper { sent: p.sent.remove(p.here), ..p },
    }
}

pub open spec fn run(p: Paper, h: Seq<Retry>) -> Paper
    decreases h.len(),
{
    if h.len() == 0 { p } else { retry(run(p, h.drop_last()), h.last()) }
}

pub proof fn ready_through_retries(p: Paper, h: Seq<Retry>)
    requires ready(p), p.pristine == Some(false),
    ensures ready(run(p, h)), run(p, h).pristine == Some(false),
    decreases h.len(),
{
    if h.len() > 0 {
        ready_through_retries(p, h.drop_last());
        let q = run(p, h.drop_last());
        match h.last() {
            Retry::PrepareAgain => { keep_before_item_apply(q, false, false); },
            _ => {},
        }
    }
}

pub proof fn next_eligible_write(p: Paper, h: Seq<Retry>, shown: Option<bool>, other: bool)
    requires p.here, p.queued ==> p.pristine is Some,
    ensures send(run(pull_paper(p, true, true, false, false), h), false, true, shown, other),
{
    keep_before_item_apply(p, false, false);
    ready_through_retries(pull_paper(p, true, true, false, false), h);
}

// attempt:2163-2178,2286. Only newly inserted keys enter `inside`.
// send_again runs in the apply transaction, before applying papers.
pub struct Resend {
    pub queued: bool,
    pub known: bool,
    pub paper: Paper,
}

pub open spec fn missing(below: bool, named: bool, already_requested: bool, returned: bool) -> bool {
    below && !named && !already_requested && !returned
}

pub open spec fn resend(p: Paper, unlisted: bool, commit: bool) -> Resend {
    if commit && unlisted {
        Resend { queued: true, known: false, paper: keep_members(p, true, true) }
    } else { Resend { queued: false, known: true, paper: p } }
}

pub proof fn unlisted_child_and_members_return(p: Paper, h: Seq<Retry>, same: bool, desktop_base: bool)
    requires p.here, p.queued ==> p.pristine is Some, !same || !desktop_base,
    ensures ({
        let w = erase(tree(), true, 1);
        let b = Batch { named: set![0int], web_queue: Set::empty(), desktop_queue: Set::empty(), from_web: true };
        let r = resend(p, missing(true, w.child_listed, false, w.child), true);
        !w.child && !cascades(b, seq![0int, 1int]) && r.queued && !r.known
            && eligible(same, desktop_base, r.known) && send(run(r.paper, h), w.paper, true, None, false)
    }),
        resend(p, true, false) == resend(p, false, true),
{
    let b = Batch { named: set![0int], web_queue: Set::empty(), desktop_queue: Set::empty(), from_web: true };
    only_named_unqueued_rows_can_fall(b, seq![0int, 1int]);
    next_eligible_write(p, h, None, false);
}

// forget_in_zotero visits named keys only. A prior desktop baseline for C
// therefore survives send_again's deletion of C's web version.
pub proof fn limit_shared_unlisted_waits_for_desktop()
    ensures ({
        let r = resend(clean(true), missing(true, false, false, false), true);
        r.queued && !eligible(true, true, r.known)
    }),
{
}

pub proof fn limit_child_already_moved_out()
    ensures ({
        let w = erase(tree(), true, 1);
        let r = resend(clean(true), missing(false, w.child_listed, false, w.child), true);
        !w.child && r.known && !r.paper.queued && !send(r.paper, w.paper, true, None, false)
    }),
{
}

// Even for a named, kept folder: D has a new unsynced paper already shown
// in Z. The web pull forgets D's *folder* base, not the paper's. read_groups
// reserves creation of the paper for D (link.rs:78, push.rs:194).
pub open spec fn eligible(same_account: bool, desktop_base: bool, known_web_version: bool) -> bool {
    !(same_account && desktop_base && !known_web_version)
}

// preview on a missing row (link.rs:149-157) installs pristine without a
// web outbox entry. The normal desktop apply also records zotero_base.
pub open spec fn preview_new(member: bool, synced: bool, version: nat) -> Paper {
    if synced || version > 0 { clean(false) }
    else { Paper { pristine: Some(member), ..clean(member) } }
}

// is_new_there removes base, pristine and sent, NOT the upsert entry.
// forget_versions removes the web version separately before the next push.
pub open spec fn kept_folder(queued: bool, named: bool) -> Move {
    let m = Move { inside: false, queued, pristine: Some(false) };
    if named && queued { Move { pristine: None, ..m } } else { m }
}

pub open spec fn recreated(m: Move, allowed: bool) -> bool {
    allowed && m.queued && m.pristine is None
}

pub proof fn limit_desktop_creates(account: int)
    ensures ({
        let same = shared(Some(account), Some(account), true);
        let z = preview_new(true, false, 0);
        let f = kept_folder(true, true);
        let p = pull_paper(z, true, f.queued, false, false);
        recreated(f, eligible(same, false, false)) && p.here && p.queued
            && !send(p, false, eligible(same, true, false), None, false)
    }),
{
}

// D. Return of a locally deleted folder. Only an incoming changed folder
// is considered. The web list is fetched BEFORE settle. A version mismatch
// restarts the attempt. 404 continues without a list. A successful list is
// applied AFTER item upserts and before deletes, as INSERT OR IGNORE.
pub struct Local {
    pub folder: bool,
    pub queued: bool,
    pub paper: Paper,
    pub read_all: bool,
    pub web_back: bool,
}

pub open spec fn deleted_here(z: Local) -> bool { z.queued && !z.folder }

pub open spec fn remove_paper(p: Paper) -> Paper {
    Paper { here: false, queued: true,
        pristine: if p.queued { p.pristine } else { Some(p.here) }, ..p }
}

pub open spec fn delete_here(z: Local) -> Local {
    Local { folder: false, queued: true,
        paper: if z.paper.here { remove_paper(z.paper) } else { z.paper }, ..z }
}

pub open spec fn fetch(z: Local, changed: bool, found: bool, member: bool) -> bool {
    (z.web_back || (changed && deleted_here(z))) && found && member
}

pub open spec fn restore(z: Local, web: bool, accepted: bool) -> Local {
    if !accepted { z } else {
        let back = !web && deleted_here(z);
        Local { folder: true, queued: false, read_all: z.read_all || back,
            web_back: z.web_back || back,
            paper: if back && z.paper.pristine == Some(true) { outside(z.paper) } else { z.paper } }
    }
}

pub open spec fn insert_members(z: Local, listed: bool, top_level_here: bool) -> Local {
    if z.folder && listed && top_level_here {
        Local { paper: Paper { here: true, ..z.paper }, ..z }
    } else { z }
}

pub open spec fn web_return(z: Local, member: bool, found: bool, same_version: bool,
    deleted_at: int, pull_time: int, after_items: Paper, top: bool) -> Local {
    let listed = fetch(z, true, found, member);
    if found && (z.web_back || deleted_here(z)) && !same_version { z } else {
        let r = restore(z, true, !deleted_here(z) || deleted_at < pull_time);
        insert_members(Local { paper: after_items, ..r }, listed, top)
    }
}

pub proof fn return_is_union(z: Local, member: bool, after_items: Paper, top: bool, d: int, now: int)
    requires deleted_here(z), d < now,
    ensures ({
        let r = web_return(z, member, true, true, d, now, after_items, top);
        r.folder && r.paper.here == (after_items.here || (member && top))
    }),
        web_return(z, member, true, false, d, now, after_items, top) == z,
        !web_return(z, member, true, true, now, now, after_items, top).folder,
{
}

pub proof fn desktop_return_requests_reread(z: Local)
    requires deleted_here(z), z.paper.pristine == Some(true),
    ensures ({
        let r = restore(z, false, true);
        r.folder && r.read_all && r.paper.pristine == Some(false) && r.paper.here == z.paper.here
    }),
{
}

// No item version changed. The independent removal and the cascade give
// the same projected input to the fetch and INSERT. The later unchanged
// patch cannot tell the server about the person's separate removal either.
pub open spec fn initial() -> Local {
    Local { folder: true, queued: false, paper: clean(true), read_all: false, web_back: false }
}

pub open spec fn returned(separate: bool) -> Local {
    let z = initial();
    let z = if separate { Local { paper: remove_paper(z.paper), ..z } } else { z };
    let z = delete_here(z);
    web_return(z, true, true, true, 1, 2, z.paper, true)
}

pub proof fn limit_separate_removal_undone()
    ensures returned(true) == returned(false), returned(true).folder, returned(true).paper.here,
        send(returned(true).paper, true, true, None, false),
{
}

// Both peers rename the same folder to the same new name, not the
// paper. D is offline from W. D's newer rename wins over Z's deletion.
// Both comparison copies are rewritten. The durable marker survives a
// stop before the web apply or after it but before set_state(None).
pub open spec fn desktop_first() -> Local {
    let web = delete_here(initial());
    let desktop = restore(web, false, true);
    Local { queued: web.queued, paper: outside(web.paper), ..desktop }
}

pub open spec fn replay_back(z: Local, stop_before_clear: bool) -> Local {
    let r = insert_members(z, fetch(z, false, true, true), true);
    if stop_before_clear { r } else { Local { web_back: false, ..r } }
}

pub proof fn desktop_first_restores_even_without_folder_news(stop: bool)
    ensures ({
        let z = desktop_first();
        let r = replay_back(z, stop);
        z.web_back && z.read_all && z.paper.pristine == Some(false)
            && web_return(z, true, true, false, 1, 3, z.paper, true) == z
            && r.paper.here && send(r.paper, true, true, None, false)
            && replay_back(r, false) == replay_back(z, false)
            && !replay_back(r, false).web_back
    }),
{
}

fn main() {}
} // verus!
