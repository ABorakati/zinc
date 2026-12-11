//! Concrete counterexamples found by the Kani proofs in `kani_proofs.rs` and
//! `kani_proofs_storage.rs`. Each test is `#[ignore]`d because it fails today; remove the
//! attribute when the matching bug is fixed.

use crate::files::storage::unique_name_with;
use crate::files::zotmoov::{PatternMeta, PatternOptions, clean_segment, expand_pattern};

fn title_meta(title: &str) -> PatternMeta {
    PatternMeta {
        title: title.to_owned(),
        ..PatternMeta::default()
    }
}

fn strip_opts() -> PatternOptions {
    PatternOptions {
        undefined_str: None,
        strip_diacritics: true,
    }
}

#[test]
#[ignore = "bug: strip_diacritics runs after clean_segment, so U+0301 .. U+0301 becomes the folder `..`"]
fn strip_diacritics_must_not_produce_dotdot_segment() {
    let segs = expand_pattern("{%t}", &title_meta("\u{301}..\u{301}"), &strip_opts());
    assert!(!segs.iter().any(|s| s == ".." || s == "."), "{segs:?}");
}

#[test]
#[ignore = "bug: strip_diacritics after clean_segment turns CÓN into the Windows device name CON"]
fn strip_diacritics_must_not_produce_reserved_name() {
    let segs = expand_pattern("{%t}", &title_meta("C\u{d3}N"), &strip_opts());
    assert!(!segs.iter().any(|s| s == "CON"), "{segs:?}");
}

#[test]
#[ignore = "bug: strip_diacritics after clean_segment leaves a trailing space (`x `)"]
fn strip_diacritics_must_not_leave_trailing_space() {
    let segs = expand_pattern("{%t}", &title_meta("x \u{301}"), &strip_opts());
    assert!(segs.iter().all(|s| s == s.trim()), "{segs:?}");
}

#[test]
#[ignore = "bug: clean_segment only rejects bare reserved stems; `NUL.txt` is a device name on Windows"]
fn clean_segment_must_not_return_dotted_reserved_name() {
    let out = clean_segment("NUL.txt", 80);
    assert_ne!(out.to_ascii_lowercase().split('.').next(), Some("nul"), "{out}");
}

#[test]
#[ignore = "bug: unique_name_with never checks its last candidate, so 998 collisions return an existing name"]
fn unique_name_with_result_must_not_exist_after_exhaustion() {
    let name = "paper.pdf";
    // Every name up to `paper (999).pdf` exists; `paper (1000).pdf` is free.
    let exists = |p: &str| !p.ends_with("paper (1000).pdf");
    let got = unique_name_with("/d", name, None, &exists);
    assert!(!exists(&format!("/d/{got}")), "returned an existing name: {got}");
}
