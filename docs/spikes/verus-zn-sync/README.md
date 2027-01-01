# Verus proofs for zn-sync

Standalone proofs. None builds Zinc.

- `sync_state_machine.rs`: attachment conflicts, retries, push completion, summaries.
- `three_way.rs`: the rules that keep Zinc and zotero.org in step.
- `folders.rs`: folder deletion, membership and return across the three libraries.
- `convergence.rs`, `restore.rs`, `attachments.rs`, `isolation.rs`: see their sections.
- `groups.rs`: My Library and any number of groups, the order of a run, rights.
- `triggers.rs`: what starts a sync, reports by zotero.org, the live connection.
- `copies.rs`: copying a paper between My Library and groups, merging and overwriting.
- `copy_rules.rs`: what merging and overwriting decide. **Proves the code itself, not a model.**

## `three_way.rs`: proven

A. The merge (`merge.rs`), for one plain field and for one member of a set:

- One side changed: the merge has that change. Both made the same change: no conflict.
- Both changed a field differently: a conflict, and the preferred side's value. No
  conflict for collections, for items both have in the trash, or for `lastRead`.
- Set members are decided one by one. An addition or removal by either side survives.
- The patch sends only changed fields, and brings the server to the local value.
- `base_after` infers from matching values which sent version the server has. It
  does not identify which request arrived.

B. Push and pull, one object with one field, for traces of any length, with a stop
possible between any two steps and requests that arrive late.

Safety (nothing goes wrong):

- While Zinc and the server differ, a queue entry exists or the next pull lists the object.
- Nothing queued and the known version current: both values are equal.
- A request changes the server only when Zinc has read all that is on it.
- With nothing unread on the server, only the person changes the value in Zinc.
- The latest edit survives until someone else changes the field, if Zinc had read
  all that was on the server when the person made it.
- A change made only by someone else is taken over. Two different changes are
  recorded as a conflict.

Progress (the sync finishes): with no new edits and no faults, one pull and one push
end with an empty queue and equal values.

C. Creating and deleting one object that only Zinc touches:

- What was deleted here and is still on the server stays queued, and the push does
  not drop it, wherever Zinc stopped.
- One push after a deletion leaves nothing on the server.
- A deleted object stays deleted here, **if the deletion is dated after the
  server's copy** (see the first limit below).

## Limits found (each is a proof in the file)

- A new object is created, accepted and deleted within one second, and the answer
  is lost: the dates are equal, the pull takes the server's copy, and the object is
  here again.
- A lost answer plus another person setting the old value back looks like "never
  arrived". Zinc keeps its value and asks nothing.
- A value that another person sets, equal to one Zinc sent and never delivered,
  looks like Zinc's own.
- A request that the server applies after a later one can undo an edit.
- An edit that returns to the base value, made while another person's change is
  unread, gives way to that change without a question.
- An automatic tag is dropped when the other side adds the manual tag of that name.

## Assumed, not proven

SQLite's atomic commit and durability, the disk, Windows, the published behaviour
of zotero.org and Zotero, one zotero.org sync at a time (the window keeps to that:
`triggers.rs`, B1), and that the Rust code does what the model does.
`core/native/crates/zn-sync/tests/three_way` tests that last link.

## Outside `three_way.rs`

- Zotero on this computer and its queue.
- Deletions by another person, and the pull's handling of erased objects.
- `preview` in `sync/link.rs` withdrawing a change that Zotero gave up.
- In C, a write request that arrives after Zinc gave up on it.
- Batches of several objects, files. The proofs are about one library. `groups.rs`
  carries them over to My Library and each group of a run.
- In B, new and erased objects. In C, other people.
- Changes queued before `pristine` existed, and items that `upsert_item` skips.

## `folders.rs`: what holds

These are proofs about a model, **not** the Rust or SQL. All three unrestricted
claims have counterexamples. Z means Zinc, D means desktop Zotero, W means
zotero.org. A queue is specific to its destination.

- `only_named_unqueued_rows_can_fall` / `any_pull_order`: at any depth and in
  any order of committed deletes, a folder survives in Z if each batch omits
  it or its change is still queued for that source. A stop cannot undo the cut
  that detaches it, since the cut and delete share a transaction.
- `child_deletion_is_announced`: when both erases enter the plan with the
  child's sequence number first, W lists the child even if the push stops
  between batches. The model does not assume the two keys share a request.
- `incoming_move_out_before_erase`: for a previously unqueued child moved
  into a locally deleted parent, Z remembers the old parent before detaching.
  An accepted move before the erase saves the child. A stale header changes nothing.
- `keep_before_item_apply` / `ready_through_retries` / `next_eligible_write`:
  for a named, kept folder, Z queues the member before applying incoming papers.
  For an existing paper with a baseline if already queued, the next eligible
  accepted write restores membership despite any sequence of the modeled retries.
- `return_is_union`: a successful same-version list adds all listed top-level
  papers present after item updates. It does not subtract separate removals.
  A version mismatch restarts the attempt. A date tie keeps the local deletion.
- `desktop_return_requests_reread`: accepting a desktop return schedules a
  full read and removes the folder from matching desktop comparison copies.
  That transaction does not itself restore the paper.

### Fixed cases and remaining limits

Paths below start at `core/native/crates/zn-sync/src`. These are model traces.

- `preview_move_precedes_delete` / `failed_move_holds_parent`: the preflight
  finds a child moved out by desktop preview. An accepted move saves it.
  A failed move blocks the **direct** parent's erase (`websync/push.rs:1028-1052,1318`).
- `unlisted_child_and_members_return`: a newly probed, missing descendant
  still under the deleted folder here gets a new upload and member patches
  together, provided Zinc owns the upload (`websync/pull.rs:767-775,1704-1707`).
- `desktop_first_restores_even_without_folder_news`: both queues drop the
  comparison membership and a durable marker requests W's papers even after
  a stop. Repeating a committed insertion is harmless without intervening edits
  (`sync/apply.rs:503-508`, `websync/pull.rs:2290-2313,2360`).

New boundaries:

1. P contains C contains G. Z moves G out and deletes P with C. W refuses
   G's move inside a successful POST. The filter drops C but still sees C in
   the original erase set, so it sends P. W silently erases C and G
   (`websync/push.rs:1162,1312-1320`, `limit_blocked_child_does_not_block_grandparent`).
2. Z moves C out of P before W deletes P alone. W silently loses C and its
   memberships. The recursive query no longer sees C locally. Z retains the
   stale version and does not queue the unchanged paper (`websync/pull.rs:2163-2178,
   2286-2287`, `limit_child_already_moved_out`).
3. Shared account, C already known to D. W deletes P alone. Z discovers C
   missing and clears its web version, but forgets only P's desktop base.
   The next push therefore excludes C as desktop-owned (`websync/pull.rs:771-775,
   2332-2336`, `sync/link.rs:78-85`, `websync/push.rs:194-201`,
   `limit_shared_unlisted_waits_for_desktop`). This is not proof of permanent loss.

Intentional limits: D creates a paper offline, Z previews it and keeps a
deleted folder, but D sends the paper (`limit_desktop_creates`). Z separately
removes a paper before deleting its folder. If W renames the folder, Z accepts
its return and restores the paper too (`limit_separate_removal_undone`).

### Scope

The model follows an arbitrary ancestry path, a pair of ranked erases and one
paper–folder edge. The history proofs quantify over all lengths, not all Rust
operations. Each counterexample needs only one order. A queued edit is not
the same as a historical edit. In particular a preview can bypass the web queue.
`Retry` covers stops, replay, an item still outside the folder arriving,
other-field edits, sent notes, refusals and a stop after folder acceptance.
It excludes a new membership decision, another folder deletion and late writes
after acceptance. Web apply commits together. Desktop preparation and later
chunks can commit separately. A stop retains committed rows, not a partial
transaction. The return proof takes the post-item rows as input.

Assume the documented server cascades, deletion lists, unchanged item versions
on removal, complete top-key responses, version checks, successful SQL and
trigger effects, and child-first sequence numbers for a fresh cascade. The
proofs do not derive these from the schema. They do not prove the full preview
merge, all queue transitions, arbitrary concurrent database writes, retry
scheduling, or convergence. Shared means matching account IDs and a followed
library. The other connected case uses D without a web account. Different
active account IDs are refused (`sync/link.rs:281-294`).

### Which tests can the proofs replace?

None today. Keep the following groups (**0 s** proof-backed savings each).
Line numbers below refer to `tests/three_way/` and `src/websync/merge.rs`.

- `main.rs:920,970` — keep both random histories: real triggers, competing edits,
  three-way propagation and final queue drain exceed either proof.
- `main.rs:1024,1042` — keep preview withdrawal and all four move cases:
  they check actual suppression, routing and membership.
- `main.rs:1058,1078` — keep missing-parent notes and file resend: different objects and storage.
- `main.rs:1097-1147` — keep first meeting, stale database, deletion and account isolation: real identity and version filters.
- `faults.rs:320,350,379` — keep both fault sweeps and the case runner: statement order, first-use tables, full disks and HTTP are assumptions.
- `faults.rs:421,449,470` — keep revert, create/delete and refusal: which writes actually commit or clear notes is the question.
- `faults.rs:504,530` — keep victim and kill test: process death and database recovery are not modeled.
- `faults.rs:555,562` — keep both random fault histories: multiple failures and actual queue interaction are not proven.
- `merge.rs:546,578,593,673,715,763` — keep type conversion, field choices, trash, missing bases and collections: concrete conflict copies and metadata matter.
- `merge.rs:614,650,663,697,731,743` — keep sets, manual tags, child moves, clearing, equality and files: JSON normalization and special fields matter.
- `merge.rs:781` — keep patch reconstruction: wire blanks, parent changes and omitted fields go beyond abstract values.

### Production merge verification: proposed boundary only

Verus cannot verify these functions unchanged: `serde_json::Map` and `Value`
lack the required specifications here. Trusting them would leave JSON
normalization and conversion unproven.

Extract one allocation-free **production-called** module, not another model.
Use a field-kind enum, optional normalized value IDs (missing differs from no
base), and booleans for policy facts. Keep the existing JSON loops as adapters.

- `reconcile` (53,97): choose type and field source plus conflict bit. Return
  a combine action for sets, with one Boolean membership decision per key.
- `same_version` (206,302): fold normalized field comparisons, including exact
  file metadata and ignored fields, over the union of keys.
- `patch` (216): return omit, copy or a typed blank, including the child exception.
- `base_after` (452): choose the initial snapshot, then fold matching scalar
  changes or three membership bits per sent version.

Prove the same executable functions the adapters call. Keep tests for key
enumeration, type conversion, text/date equality, tag precedence and encoding.
Kani can check bounded Rust inputs, not arbitrary maps by a finite unwind.

For a faster local pass only, use the existing defaults and keep full sweeps
scheduled. This is sampling, not a proof that fewer seeds or fault points suffice.
`ZN_SYNC_SEEDS` includes both endpoints and runs each seed in both account modes.
`ZN_SYNC_PART` controls the main statement sweep, not `ZN_SYNC_ALL`.

Approximate savings **per quick pass**, assuming cost scales with seed count
and the reported counts are seed numbers before the two account modes:

- `main.rs:970` — seeds 1–40 instead of 6,400: about 557 s of 561 s saved.
  Keep 1–25 for `:920` (no separate timing supplied).
- `faults.rs:320` — keep all request and disk cases. The default checks SQL
  points 0, 37, 74, … for each fault. At most 390 s of 401 s saved if almost
  all cost is SQL. For full coverage run `ZN_SYNC_PART=0/8` through `7/8`
  across eight runs, plus `ZN_SYNC_ALL=1` for the other statement loops.
- `faults.rs:562` — seeds 1–6 instead of 1,600: about 653 s of 655 s saved.
- `faults.rs:555` — seeds 1–6 instead of 1,600: about 487 s of 489 s saved.

## `convergence.rs`: quiescent progress

For one title, a folder (absence or name), and its membership, Zinc connects
the other two libraries in direct mode. In shared mode the server connects them.
A completed exchange consumes its pending changes. If both ends changed,
the proof allows any valid merge result. It proves agreement, not edit preservation.

- Every productive exchange decreases `4 × incoming + 2 × outgoing + final observation`,
  counted at the connecting library. A quiet round stays quiet.
- In either route order, a fair round decreases this measure unless already done.
  At most 13 such rounds give three equal values and no pending changes, including
  the shared desktop note. This is a bound on the abstraction, not HTTP calls.
- Absence of faults alone does not suffice: edit Zinc, sync the web, leave desktop writing
  disabled. Every desktop push returns without draining the queue (`sync/api.rs:469-480`).

Assume every difference has a pending change or preview, complete pair exchanges
including any needed re-fetch and eligible writes, and final delivery of the
current synced desktop row (`sync/link.rs:163-172`). Both routes must run.
A round excludes new edits and further unsynced previews. These are obligations
on the implementation, not consequences of the proof. In particular a silent
cascade, a stale version or an undelivered preview can break the assumptions.

## `restore.rs`: one restore and the sync backup gate

Assume exclusive access, fresh paths, a complete standalone input, atomic
renames, durable completed operations and no torn writes. Stops during
preparation leave the active library untouched. With a readable plan and a
successful retry, calling `restore_if_asked` directly finishes every swap
prefix, including a stop during rollback. A failed forward rename followed
by successful undo returns the original. The model distinguishes the old
database, shared memory and write-ahead log (WAL). It does not verify SQLite,
damaged input, stale scratch files, or power-loss directory durability.

Counterexamples, `zn-db/src/library_copies.rs` unless stated:

- Remove request (191), save plan (241), move old database aside (286),
  stop before installing (290). `restore_is_asked` (156-158) sees no request.
  `zn-ui-state/src/backend.rs:986-995` skips recovery and reaches open (1013)
  without either database at the active path. The helper test calls it directly.
- Fail install (290), then fail the undo rename of the database (301).
  Undo ignores the error and removes the plan (304). The old file is aside,
  not active. A failed undo of a required log can also split the old parts.
- If opening the old file fails (228-237) and its WAL remains, install succeeds,
  then marker removal fails (293). Undo (243,298-302) puts the old WAL beside
  the chosen database. This proves path mixing, not that SQLite accepts the log.

A nonempty file with no recent copy must pass space, copy, flush and rename
before a guarded pull (`zn-services/src/sync_service.rs:564-572`,
`zn-ui-state/src/backend/zotero_local_sync.rs:803-805`). But a folder-only
library skips the backup (111), and a truncated recent copy still passes by
name and age (66-93,115-119). A push-only worker tick with pending writes
can skip the gate entirely (`zotero_local_sync.rs:803-813`). This concerns
the Zinc backup, not the separate backup of Zotero's file.

## `attachments.rs`: after the reconcile decision

With stable, usable sources, a download retains the server copy, an upload
retains the local file and a conflict download preserves the local original.
A desktop handover points to a complete file at every stop if the writer
reports a completed placement and the source does not change. Atomic PDF
replacement preserves a usable copy for valid input. On annotation commit
failure, either the original or its backup survives even if undo fails.

Limits (one attachment, distinct scratch names, process stops, no power-loss
guarantees, no proof of archive completeness or annotation/file consistency):

- (Now refused by `is_whole_pdf` when the file lacks a start or an end.) A changed remote PDF is broken but matches its recorded checksum. With
  one good local copy, reconciliation calls `websync/service.rs:895,463,389`.
  `zn-db/src/files/storage.rs:3429` truncates the target. Stop there or finish
  writing bad bytes. Neither copy works. With a good server only local access fails.
- Stage A (`zotero_db/writer.rs:2394`), edit the source to B, commit the new
  path, unlink the source (`sync/build.rs:656-666,700-703`). The only B is
  lost. This requires a concurrent edit and does not destroy A.
- (Now refused by `is_whole_pdf`.) Submit `%PDF-abc` as the only PDF's replacement. It passed the length and
  prefix test (`zn-db/src/files/replace.rs:122-126`). Rename at 420 destroys
  the usable file. With annotations, commit and cleanup at 443-446 remove
  its backup too. A matching signature does not imply readable content.

## `isolation.rs`: one type and key

A live foreign row survives the direct write, delete and version guards.
Annotation ownership comes from its attachment. This assumes valid parent
links and does not cover other side effects of a batch. The following are
distinct model results (`zn-sync/src/websync/pull.rs`):

- Personal K at version 10, group K at 7: the group fetch is skipped
  (1908-1928,2140-2152). At 11 it is fetched but the live collision guard
  skips the content (388-399). A skipped fetch is not an overwrite.
- Delete personal K locally, leaving the queued deletion. A group deletion
  of K sees no live owner, clears that queue (590-597,1511-1545) and forgets
  the personal version (2368-2376). A surviving deletion queue also suffices
  for the version-recording predicate (1814-1820), regardless of its owner.
- Queue a rename of personal folder F containing A. Group deletion of F
  prepares personal A for resend before checking the owner of F
  (1696,1705,802-820). The folder survives but the member queue changes.

Since the app syncs groups, it can reach these cases. They need one key in two
libraries. Keys are random (33^8), so for two libraries with 12,000 objects each
the chance of a single shared key is about 1 in 10,000. Without one, none of
this happens: `groups.rs`, A1.

## `groups.rs`: groups

A. Libraries side by side, for any number of libraries and any interleaving of their
committed steps, with stops and failures between any two:

- A1 `each_library_ends_as_if_it_synced_alone`: papers, queue, versions, retry list
  and zotero.org's side of a library are the same as if only its own steps had run.
  So a failure in one library neither changes nor loses anything of another, and
  the proofs of `three_way.rs` hold for each library of a run.
- A2: a library without steps, such as a group that was left, keeps everything.
- What is sent to a library is an object of that library.

B. The order of a run (`run_full_zotero_sync_with_progress`):

- B1: while no group ends with `CoreError::Io`, every group has its turn, and
  exactly the ones that failed are named.
- B2: a group that others keep changing during all four attempts to read it does not
  stop the others, and it is named.

C. Rights and membership:

- C1: Zinc concludes from the record of a group what zotero.org allows. Files go
  nowhere that papers may not go.
- C2: a sync goes by the rights of the moment, after any changes of the group, the
  key and the membership, and after syncs that stopped half-way.
- C3: a change starts a sync exactly when that sync may send it.
- C4: a group that the person may not edit is never written to.
- C5: a group that is left and joined again is as it was, with what waited to be
  sent. The next pull lists all that others changed or deleted meanwhile.

Limits found (each is a proof in the file, line numbers as of this change):

- `limit_a_waiting_change_stays_unseen`: a change that waits when the person loses the
  right to edit is neither sent nor dropped, and nothing says so.
- `limit_my_library_comes_first`: when My Library fails, no group is tried.

Assumed: no key in two libraries; the queue triggers find the library of a row,
which holds because `erase_items_in_tx` removes tags, folders and files before the
paper (a bare `DELETE FROM items` in a group would queue them for My Library);
zotero.org raises the version of a group with every change of settings and members.

Outside: files, Zotero on this computer, a change of account, storage notices,
the list of groups when it cannot be read (then no group is tried, and it is named),
and `web_link_path`, which `pull_once` notes for all libraries at once.

`three_libraries_at_once` and `a_waiting_change_can_be_reached` show with concrete traces
that the preconditions can be met.

Tests of the link to the code: `tests/three_way/groups.rs` runs random histories of
three libraries with faults, together and alone, and compares (A1).
`a_change_waits_until_the_person_may_edit_the_group_again` in
`zn-services/tests/extension_sync_e2e/web_sync.rs` covers C2 to C5.

## `triggers.rs`: what starts a sync

A and B. The timer, a change here, coming back, reports, "Sync now", pauses asked for by
zotero.org, and endings of any kind, in any order:

- B1 `one_sync_at_a_time`: the window never runs two.
- B2 `the_next_sync_always_comes`: no trigger puts the plan off. The next sync comes at
  most 5 minutes after one that worked, 30 minutes after any other, or when a
  pause ends (at most a day).
- B3: the rule about the last minute changes nothing in that plan.
- B4: a report during a sync is kept and starts the next one if it is still news.
- B5, B6: without news nothing starts before the 5 minutes are over. A sync that
  leaves a change behind each time slows down to the pace of the timer.

C. Reports and versions:

- C1: a report is compared with the library it names. A sync covers all libraries.
- C2, C3: Zinc's own changes are no news, and an uploaded file brings one more sync.
  With `n` libraries at most `n` syncs change anything on zotero.org, so reports
  and syncs cannot go round, also when some groups fail every time.
- C4: a change by someone else is never taken for Zinc's own.

D. The live connection:

- D1, D2: waits between 10 seconds and half an hour, doubling until a connection lasts.
- D3: a dead connection is given up after two minutes.
- D4: of reports nobody has read yet, the last one of each library stays.
- D5: a new connection is followed by a sync within a minute if the last one worked.

Limits found (each is a proof in the file). In all of them the next regular sync
brings the change, 5 minutes after the last one:

- `limit_coming_back_during_a_sync_is_forgotten`.
- `limit_an_older_report_hides_a_newer_one`: reports of one library that arrive out of
  order (`live_updates.rs:111`).
- `limit_an_answer_older_than_the_report`, `limit_an_unknown_group_is_not_heard`.

`limit_a_long_sync_holds_everything_up` has no such bound: files are part of a sync,
so during hours of downloads no change goes out or comes in.

Assumed: the window goes on polling; a sync ends; `Instant` never goes back (the clock
of the computer may); zotero.org answers with what it has reported, in order; a pull
leaves nothing to send. The proofs say nothing about how soon the timers of the
system fire.

Outside: `POST /api/websync/now` of the local HTTP interface, which starts a sync next
to the one of the window (B1 is about the window), changes of settings and account, a
refused key (no live connection until there is another key; the timer goes on), and
the turns with Zotero on this computer. That turn ends when files begin
(`web_sync.rs:866`), but with WebDAV My Library is sent once more after the files
(`sync_service.rs:889-896`). Whether that can do harm is not known.

`one_evening` and `the_assumptions_can_be_met` show that the preconditions can be met.

Tests of the link: `no_sync_starts_next_to_a_running_one` and
`no_mix_of_triggers_puts_the_next_sync_off` in `automatic.rs`, beside the tests that were
there, and `after_an_upload_one_more_sync_knows_every_version` in `web_sync.rs` of
`zn-services`. The waits of the live connection are not tested.

## `copies.rs`: copying between libraries

One paper and its copy, for any number of runs, with failures and stops between any two
committed steps, and edits by people between runs:

- A1 `at_most_one_copy`: there is never a second copy, and the one there is has its link.
- A2 `nothing_is_lost`: each file and note of the copy stays, at least in the trash.
- A3 `the_old_pieces_go_last`: at any moment the copy has all its old files and notes in
  place, or all of the original. An overwrite never leaves a paper with neither PDF.
- A4 `trying_again_finishes`: one more run without a fault completes a copy that stopped.
- B1 to B3: a merge empties no field, replaces only what differs and was chosen, removes no
  tag, and doing it twice is the same as once.

C shows with the earlier order of steps why the link comes first and the trash is one
transaction: each of them was a fault that `stops.rs` found.

Limit: when Zinc stops between adding the new version of a note or file and trashing the old
one, the next merge leaves both (`limit_the_old_version_can_stay`). Outside the model, a file
that was stored just before a stop keeps its file name as its title.

Assumed: one copy at a time, no edits of these two papers meanwhile, atomic transactions.
Outside: the content of files, annotations, collections, papers copied more than once by other
programs, and the sync afterwards, for which `groups.rs` and `three_way.rs` hold.

Test of the link to the code: `zn-connector/src/additems/copy_to_library/stops.rs` fails or stops
a copy, a merge and an overwrite at their statements, checks A1 to A3, tries again and compares
with an undisturbed run (A4). `ZN_COPY_ALL=1` takes every statement instead of every third.

## `copy_rules.rs`: the code that decides

Verus reads `zn-connector/src/additems/copy_to_library/rules.rs`, the file that Zinc is built
from. The contracts stand at the functions, behind `cfg(verus_keep_ghost)`, so Zinc does not
depend on Verus. Proven for every input:

- `merge_takes_original`: a merge empties no field, fills empty ones, and replaces a value
  only when the person chose that.
- `piece_act`: what the copy has is not added again, what it lacks is added, and something is
  replaced only by an overwrite or by choice.
- `goes_to_trash`: a merge trashes only what has a new one in its place. What the original
  still has stays, which an earlier version got wrong. Notes that were not ticked stay, and so
  do files when one of the original could not be copied.

Not proven: that the callers in `existing.rs` pass the right facts (whether two files are equal,
what was chosen) and carry out the answer. They use SQLite, files and JSON, which Verus cannot
look into. The tests beside the code cover that.

## Run

Use the Verus release and Rust toolchain that `.github/workflows/verify.yml` pins
(job `verus`). The release has a `-x86-win.zip` for Windows.

```
verus docs/spikes/verus-zn-sync/three_way.rs
verus docs/spikes/verus-zn-sync/folders.rs
verus docs/spikes/verus-zn-sync/convergence.rs
verus docs/spikes/verus-zn-sync/restore.rs
verus docs/spikes/verus-zn-sync/attachments.rs
verus docs/spikes/verus-zn-sync/isolation.rs
verus docs/spikes/verus-zn-sync/groups.rs
verus docs/spikes/verus-zn-sync/triggers.rs
verus docs/spikes/verus-zn-sync/copies.rs
verus docs/spikes/verus-zn-sync/copy_rules.rs
```
