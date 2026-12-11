//! Kani proofs for the storage-side name fitting and collision suffixes in `storage.rs`.
//!
//! Hooked from `storage.rs` so the proofs can see the private `fit_name`.
//! Run: `cargo kani --manifest-path core/native/Cargo.toml -p zn-db`
//!
//! `bug_*` harnesses carry `#[kani::should_panic]`: they PASS while the documented bug exists
//! and start FAILING once it is fixed (then drop the attribute).

use super::*;

/// BUG (medium on Linux/macOS): `fit_name` measures the file name in chars against a 250 budget,
/// but Linux ext4/btrfs/xfs and macOS APFS limit one name component to 255 BYTES. A planned
/// name of 100 four-byte chars (emoji, CJK Extension B) plus `.pdf` is 404 bytes, fits the
/// char budget, comes back unchanged, and `open` fails with ENAMETOOLONG. The same holds for
/// ~85 three-byte CJK chars. The pattern path (`sanitize_file_name`) has no length cap of its own
/// and `clean_segment(_, 150)` is also in chars.
#[kani::proof]
#[kani::unwind(110)]
#[kani::should_panic]
fn bug_fit_name_exceeds_255_bytes() {
    let name = format!("{}.pdf", "\u{1f600}".repeat(100));
    let out = fit_name("", &name);
    assert!(out.len() <= 255);
}

/// BUG (low): `fit_name` keeps the "extension" `path_extname(name)` verbatim, which is everything
/// after the last dot. A name without a real extension but with a dot in the title (`Intro to
/// v1.2 and a very long tail...`) has a huge "extension", `keep` floors at 8, and the result is
/// longer than the room it was meant to fit (here room = 29, result = 37 chars).
#[kani::proof]
#[kani::unwind(260)]
#[kani::should_panic]
fn bug_fit_name_long_dotted_tail_overflows_room() {
    let dir = "d".repeat(220);
    let room = 250isize - 220 - 1; // 29
    let name = "ab.cdefghijklmnopqrstuvwxyz0123"; // 31 chars, ext is 29 chars
    let out = fit_name(&dir, name);
    assert!(out.chars().count() as isize <= room);
}

/// `fit_name` never panics and, for short directories and ASCII text with a real extension,
/// keeps the extension and never exceeds the room.
#[kani::proof]
#[kani::unwind(40)]
fn fit_name_keeps_real_extension_within_room() {
    let n: usize = kani::any();
    kani::assume((30..=34).contains(&n));
    let dir = "d".repeat(200); // room = 49
    let mut name = String::new();
    let mut i = 0;
    while i < n {
        let c: u8 = kani::any();
        kani::assume(c.is_ascii_lowercase() || c == b' ');
        name.push(c as char);
        i += 1;
    }
    name.push_str(".pdf");
    let room = 250isize - (dir.chars().count() as isize) - 1;
    let out = fit_name(&dir, &name);
    assert!(out.chars().count() as isize <= room.max(name.chars().count() as isize));
    assert!(out.ends_with(".pdf"));
}

/// Collision-suffix uniqueness: if the first `k` candidates exist and the rest are free, the
/// result is the first free candidate (`stem (k+1).ext`, or the name itself for `k == 0`), so
/// it never names a file that exists and differs from every earlier candidate. Names are
/// multibyte, dotless or start with a dot.
#[kani::proof]
#[kani::unwind(8)]
fn unique_name_with_returns_first_free_candidate() {
    let alphabet = ['a', '.', '\u{e9}', '\u{1f600}'];
    let len: usize = kani::any();
    kani::assume(len >= 1 && len <= 4);
    let mut name = String::new();
    let mut i = 0;
    while i < len {
        let k: usize = kani::any();
        kani::assume(k < alphabet.len());
        name.push(alphabet[k]);
        i += 1;
    }
    let taken_count: usize = kani::any();
    kani::assume(taken_count <= 3);
    let calls = std::cell::Cell::new(0usize);
    let last_answer = std::cell::Cell::new(false);
    let exists = |_: &str| {
        let n = calls.get();
        calls.set(n + 1);
        let used = n < taken_count;
        last_answer.set(used);
        used
    };
    let got = unique_name_with("d", &name, None, &exists);
    // Exactly one probe per candidate, and the last probe (the returned name) was free.
    assert_eq!(calls.get(), taken_count + 1);
    assert!(!last_answer.get());
    if taken_count == 0 {
        assert_eq!(got, name);
    } else {
        let ext = path_extname(&name);
        let stem = &name[..name.len() - ext.len()];
        assert_eq!(got, format!("{stem} ({}){ext}", taken_count + 1));
        assert_ne!(got, name);
    }
}

/// The collision suffix is built from the stem and extension of the input: whatever name comes
/// in (multibyte, dotless, leading dot), the slice `name[..len - ext.len()]` stays on a char
/// boundary and `stem + ext` rebuilds the name.
#[kani::proof]
#[kani::unwind(12)]
fn collision_stem_and_ext_rebuild_name() {
    let alphabet = ['a', '.', '\u{e9}', '\u{1f600}', 'p', ' '];
    let len: usize = kani::any();
    kani::assume(len <= 6);
    let mut name = String::new();
    let mut i = 0;
    while i < len {
        let k: usize = kani::any();
        kani::assume(k < alphabet.len());
        name.push(alphabet[k]);
        i += 1;
    }
    let ext = path_extname(&name);
    let stem = &name[..name.len() - ext.len()];
    assert_eq!(format!("{stem}{ext}"), name);
    assert!(ext.is_empty() || ext.starts_with('.'));
}
