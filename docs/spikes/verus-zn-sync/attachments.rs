//! Byte safety after the reconcile decision. `good` means usable contents,
//! not merely a path, successful write, checksum match or PDF signature.
use vstd::prelude::*;
verus! {

pub struct Files { pub local: bool, pub remote: bool, pub extra: bool }
pub open spec fn safe(f: Files) -> bool { f.local || f.remote || f.extra }

// service.rs:384-389,455-473,558-585,894-918 and webdav_files.rs:122-136.
// Stage 0 covers all earlier failures, 1 truncation, 2 completed write.
// Later path/base SQL doesn't write bytes. Conflict targets are distinct.
pub open spec fn download(f: Files, checked: bool, conflict: bool, n: nat) -> Files {
    if !checked || n == 0 { f } else {
        let good = n >= 2 && f.remote;
        if conflict { Files { extra: good, ..f } } else { Files { local: good, ..f } }
    }
}

// service.rs:603-715,724-764. Neither sending nor registering edits the source.
pub open spec fn upload(f: Files, registered: bool) -> Files {
    if registered { Files { remote: f.local, ..f } } else { f }
}

pub proof fn transfer_preserves_source(f: Files, checked: bool, conflict: bool, n: nat, registered: bool)
    ensures f.remote ==> safe(download(f, checked, conflict, n)),
        f.local ==> safe(upload(f, registered)),
        conflict ==> download(f, checked, conflict, n).local == f.local,
        !checked ==> download(f, checked, conflict, n) == f,
{
}

// NativeFs::write_bytes is std::fs::write, not a rename. No PDF parser
// runs on the server bytes. The remote can be faithfully stored but broken.
pub proof fn limit_direct_write()
    ensures ({
        let f = Files { local: true, remote: false, extra: false };
        !safe(download(f, true, false, 1)) && !safe(download(f, true, false, 2))
            && !download(Files { remote: true, ..f }, true, false, 1).local
    }),
{
}

// writer.rs:2394,2411 then sync/build.rs:656-666,691-703. Stopping before
// successful placement, failed writer result, SQL rollback, or a failed
// unlink leaves the source. A stage file alone is not a usable destination.
pub struct Handoff { pub source: Option<int>, pub dest: Option<int>, pub points_to_dest: bool }
pub open spec fn handoff(copied: int, current: int, n: nat, ok: bool, own: bool, same: bool) -> Handoff {
    let placed = ok && n >= 2;
    let committed = placed && n >= 3;
    let remove = committed && n >= 4 && own && !same;
    Handoff { source: if remove { None } else { Some(current) },
        dest: if placed { Some(copied) } else { None }, points_to_dest: committed }
}

pub proof fn stable_handoff(x: int, n: nat, ok: bool, own: bool, same: bool)
    ensures ({
        let r = handoff(x, x, n, ok, own, same);
        (if r.points_to_dest { r.dest } else { r.source }) == Some(x)
            && ((!own || same) ==> r.source == Some(x))
    }),
{
}

pub proof fn limit_edit_after_stage(old: int, edit: int)
    requires old != edit,
    ensures ({
        let r = handoff(old, edit, 4, true, true, false);
        r.source is None && r.dest != Some(edit)
    }),
{
}

// replace.rs:251-304,406-465. Initially the active PDF is usable. Atomic
// swap, optional annotation transaction, best-effort undo after commit error.
pub open spec fn replace(length: nat, signature: bool, usable: bool, annotations: bool,
    n: nat, commit: bool, undo: bool) -> Files {
    let accepted = length >= 8 && signature;
    let swapped = accepted && n >= 2;
    let restored = swapped && annotations && n >= 3 && !commit && undo;
    let removed = annotations && n >= 4 && commit;
    Files { local: !swapped || usable || restored, remote: false,
        extra: accepted && annotations && n >= 1 && !removed && !restored }
}

pub proof fn valid_replacement(length: nat, sig: bool, ann: bool, n: nat, commit: bool, undo: bool)
    ensures safe(replace(length, sig, true, ann, n, commit, undo)),
        safe(replace(length, sig, false, true, n, false, undo)),
{
}

pub proof fn limit_header_is_not_a_pdf()
    ensures !safe(replace(8, true, false, false, 2, true, false)),
        !safe(replace(8, true, false, true, 4, true, false)),
{
}
fn main() {}
}
