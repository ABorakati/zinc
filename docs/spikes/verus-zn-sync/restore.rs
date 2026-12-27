//! zn-db/src/library_copies.rs:182-305. One restore, fresh aside path,
//! atomic renames, exclusive access. A stop preserves the preceding prefix.
use vstd::prelude::*;
verus! {

// Bits track where the old parts are, not whether they originally existed.
// Optional absent parts can skip the same transitions. The old WAL may
// be essential when open_file failed and the checkpoint was skipped.
pub struct Disk {
    pub shm_aside: bool, pub wal_aside: bool, pub db_aside: bool,
    pub installed: bool, pub incoming: bool, pub plan: bool, pub request: bool,
}

// At entry to restore(), restore_if_asked already consumed the request.
pub open spec fn start() -> Disk {
    Disk { shm_aside: false, wal_aside: false, db_aside: false,
        installed: false, incoming: false, plan: false, request: false }
}

// Before publishing the plan the original stays untouched. Partial input
// and partial plan are not visible under the committed names.
pub open spec fn save(s: Disk) -> Disk { Disk { incoming: true, plan: true, ..s } }

// Swap::finish. Existing parts only. n successful operations followed by
// a stop, or by failure of the next operation. n=5 includes plan removal.
pub open spec fn finish(s: Disk, n: nat) -> Disk {
    if !s.incoming { Disk { plan: s.plan && n == 0, ..s } }
    else { Disk { shm_aside: s.shm_aside || n >= 1, wal_aside: s.wal_aside || n >= 2,
        db_aside: s.db_aside || n >= 3, installed: n >= 4, incoming: n < 4,
        plan: n < 5, ..s } }
}

// undo ignores failures and skips occupied destinations. Bits in failed
// also allow a stop during undo (the suffix has not run yet).
pub open spec fn undo(s: Disk, failed: Set<int>, cleared: bool) -> Disk {
    Disk { shm_aside: s.shm_aside && failed.contains(0),
        wal_aside: s.wal_aside && failed.contains(1),
        db_aside: s.db_aside && (s.installed || failed.contains(2)),
        plan: s.plan && !cleared, incoming: s.incoming && !cleared, ..s }
}

pub open spec fn intact(s: Disk, needs_log: bool) -> bool {
    let old_complete = !needs_log || s.db_aside == s.wal_aside;
    let chosen = s.installed && s.db_aside && s.shm_aside && s.wal_aside;
    old_complete && (chosen || (!s.installed && !s.db_aside))
}

// The helper tests call vs the gate in zn-ui-state/src/backend.rs:986.
pub open spec fn restart(s: Disk, desktop_gate: bool) -> Disk {
    if (!desktop_gate || s.request) && s.plan { finish(s, 5) } else { s }
}

pub proof fn helper_recovers_each_stop(n: nat, needs_log: bool)
    ensures intact(start(), needs_log), ({
        let r = restart(finish(save(start()), n), false);
        intact(r, needs_log) && r.installed && r.db_aside && !r.plan && !r.incoming
    }),
{
}

pub proof fn failed_rename_with_successful_undo(n: nat, needs_log: bool)
    requires n < 4,
    ensures undo(finish(save(start()), n), Set::empty(), true) == start(),
        intact(undo(finish(save(start()), n), Set::empty(), true), needs_log),
{
}

pub proof fn stop_during_rollback(n: nat, skipped: Set<int>, needs_log: bool)
    requires n < 4,
    ensures intact(restart(undo(finish(save(start()), n), skipped, false), false), needs_log),
{
}

pub proof fn limit_startup_skips_plan()
    ensures ({
        let s = restart(finish(save(start()), 3), true);
        s.plan && s.incoming && s.db_aside && !s.installed && !intact(s, false)
    }),
{
}

pub proof fn limit_rollback_rename_fails()
    ensures ({
        let r = restart(undo(finish(save(start()), 3), set![2int], true), false);
        !r.plan && r.db_aside && !r.installed && !intact(r, false)
    }),
{
}

// If removal of the plan fails AFTER install, undo sees no active WAL,
// so it moves the old WAL back beside the chosen database. This requires
// a retained sidecar (e.g. open_file failed), not the healthy folded case.
pub proof fn limit_marker_failure_restores_wrong_log()
    ensures ({
        let r = undo(finish(save(start()), 4), Set::empty(), false);
        r.installed && r.db_aside && !r.wal_aside && !intact(r, true)
    }),
{
}

// copy_before_sync:111-145. Start = enter the protected metadata operation,
// not API authentication. A recent name is trusted by age alone.
pub struct Backup {
    pub file: bool, pub items: bool, pub recent: bool, pub usable: bool,
    pub room: bool, pub vacuum: bool, pub flush: bool, pub rename: bool,
}
pub open spec fn published(b: Backup) -> bool { b.room && b.vacuum && b.flush && b.rename }
pub open spec fn allowed(b: Backup) -> bool {
    if !b.file || !b.items || b.recent { true } else { published(b) }
}
pub proof fn guarded_sync(b: Backup)
    requires b.file, b.items, b.recent ==> b.usable,
    ensures allowed(b) ==> b.usable || published(b),
        !b.recent && !published(b) ==> !allowed(b),
{
}

pub open spec fn worker(b: Backup, pull_due: bool, push_due: bool) -> bool {
    (!pull_due || allowed(b)) && push_due
}
pub proof fn limit_no_backup()
    ensures ({
        let b = Backup { file: true, items: true, recent: false, usable: false,
            room: false, vacuum: false, flush: false, rename: false };
        !allowed(b) && worker(b, false, true)
            && allowed(Backup { items: false, ..b }) && allowed(Backup { recent: true, ..b })
    }),
{
}
fn main() {}
}
