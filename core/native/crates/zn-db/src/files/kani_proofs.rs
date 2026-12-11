//! Kani proofs for the ZotMoov-style path pattern engine in `zotmoov.rs`.
//!
//! Hooked from `zotmoov.rs` so the proofs can see its private helpers.
//! Run: `cargo kani --manifest-path core/native/Cargo.toml -p zn-db`
//!
//! Harnesses named `bug_*` carry `#[kani::should_panic]`: they PASS while the bug they
//! document still exists, and start FAILING when the production code is fixed (then drop
//! the attribute so they become regression proofs).

use super::*;

/// Characters that must never appear in a single path component.
fn is_illegal(c: char) -> bool {
    matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) <= 0x1f || c == '\x7f'
}

/// Windows device name, including the `NUL.txt` form (stem = text before the first dot).
fn is_reserved_dot_aware(s: &str) -> bool {
    is_windows_reserved_stem(s.split('.').next().unwrap_or(""))
}

/// A string of up to `N` arbitrary Unicode scalar values.
fn any_string<const N: usize>() -> String {
    let len: usize = kani::any();
    kani::assume(len <= N);
    let mut s = String::new();
    let mut i = 0;
    while i < len {
        s.push(kani::any::<char>());
        i += 1;
    }
    s
}

/// A string of up to `N` characters drawn from `alphabet`.
fn string_from<const N: usize>(alphabet: &[char]) -> String {
    let len: usize = kani::any();
    kani::assume(len <= N);
    let mut s = String::new();
    let mut i = 0;
    while i < len {
        let k: usize = kani::any();
        kani::assume(k < alphabet.len());
        s.push(alphabet[k]);
        i += 1;
    }
    s
}

/// Everything a single folder or file-name component must satisfy to be safe to join under a
/// base folder on Windows and Linux (apart from the dotted reserved-name form, see `bug_*`).
fn assert_safe_component(s: &str) {
    assert!(s != "." && s != "..");
    assert!(!s.chars().any(is_illegal));
    assert!(s == s.trim());
    assert!(!s.ends_with('.'));
    assert!(!s.starts_with('.'));
    assert!(!is_windows_reserved_stem(s));
}

fn adversarial_meta() -> PatternMeta {
    PatternMeta {
        author: "..".to_owned(),
        year: " . ".to_owned(),
        title: "CON".to_owned(),
        publication: ":*?<>|".to_owned(),
        item_type: "a/b\\c".to_owned(),
        collection_path: Some(vec!["..".to_owned(), "x".to_owned(), "NUL".to_owned()]),
        ..PatternMeta::default()
    }
}

// ---------------------------------------------------------------- clean_segment

/// Any input, any `max >= 5`: no panic, safe component, length bound, no separators.
/// (`max >= 5` because the `_` prefix on a reserved name adds one char to a 4-char stem; see
/// `bug_clean_segment_reserved_prefix_exceeds_max`.)
#[kani::proof]
#[kani::unwind(16)]
fn clean_segment_is_safe_component() {
    let s = any_string::<3>();
    let max: usize = kani::any();
    kani::assume((5..=8).contains(&max));
    let out = clean_segment(&s, max);
    assert_safe_component(&out);
    assert!(out.chars().count() <= max);
}

/// Output is already clean: applying `clean_segment` again changes nothing.
#[kani::proof]
#[kani::unwind(16)]
fn clean_segment_is_idempotent() {
    let s = any_string::<3>();
    let max: usize = kani::any();
    kani::assume((5..=8).contains(&max));
    let once = clean_segment(&s, max);
    let twice = clean_segment(&once, max);
    assert_eq!(once, twice);
}

/// Truncation lands on a char boundary and re-trims: structured input with long, mixed-width
/// text forces the `max`-cut path (the symbolic harnesses above rarely reach it).
#[kani::proof]
#[kani::unwind(16)]
fn clean_segment_truncation_cuts_on_char_boundary() {
    let alphabet = ['a', ' ', '.', '\u{e9}', '\u{1f600}', '\u{301}', 'c'];
    let s = string_from::<7>(&alphabet);
    let max: usize = kani::any();
    kani::assume((5..=6).contains(&max));
    let out = clean_segment(&s, max);
    // `out` being a `String` already proves UTF-8 validity; check the trims after the cut.
    assert!(out.chars().count() <= max);
    assert!(out == out.trim());
    assert!(!out.ends_with('.'));
}

/// BUG (low): the reserved-name guard only looks at the whole segment, so `NUL.txt`,
/// `con.pdf` and `Aux.Report` pass through. On Windows these are device names, so a file or
/// folder called that cannot be created. `storage::safe_filename` already handles the dotted
/// form (`is_windows_reserved_filename`); `clean_segment` and `sanitize_file_name` do not.
#[kani::proof]
#[kani::unwind(16)]
#[kani::should_panic]
fn bug_clean_segment_dotted_reserved_name() {
    let out = clean_segment("NUL.txt", 80);
    assert!(!is_reserved_dot_aware(&out));
}

/// BUG (latent, not reachable with the production `max` of 80/150): with `max < 5` a
/// reserved stem that survives truncation gets a `_` prefix and ends up `max + 1` chars long,
/// and a second pass truncates it again (not idempotent).
#[kani::proof]
#[kani::unwind(16)]
#[kani::should_panic]
fn bug_clean_segment_reserved_prefix_exceeds_max() {
    let out = clean_segment("com1x", 4);
    assert!(out.chars().count() <= 4);
}

// ---------------------------------------------------------------- sanitize_file_name / base_name_for

#[kani::proof]
#[kani::unwind(16)]
fn sanitize_file_name_is_safe_and_idempotent() {
    let s = any_string::<3>();
    let out = sanitize_file_name(&s, false);
    assert_safe_component(&out);
    assert_eq!(sanitize_file_name(&out, false), out);
}

/// `keep_dots = true` is only an intermediate form (it may be `..`), but it must still be free
/// of separators/illegal characters and trimmed.
#[kani::proof]
#[kani::unwind(16)]
fn sanitize_file_name_keep_dots_has_no_illegal_chars() {
    let s = any_string::<3>();
    let out = sanitize_file_name(&s, true);
    assert!(!out.chars().any(is_illegal));
    assert!(out == out.trim());
    assert!(!is_windows_reserved_stem(&out));
}

#[kani::proof]
#[kani::unwind(12)]
fn truncate_word_boundary_respects_max() {
    let alphabet = ['a', ' ', '\u{e9}', '\u{1f600}', '.'];
    let s = string_from::<6>(&alphabet);
    let max: usize = kani::any();
    kani::assume(max <= 6);
    let out = truncate_word_boundary(&s, max);
    if s.chars().count() > max {
        assert!(out.chars().count() <= max);
        assert!(out == out.trim());
    } else {
        assert_eq!(out, s);
    }
}

/// `base_name_for` never panics and, when it returns a name, that name is a safe component.
#[kani::proof]
#[kani::unwind(12)]
fn base_name_for_is_safe_component() {
    let alphabet = ['a', ' ', '.', '/', ':', '\u{e9}', '\u{1f600}'];
    let cs = string_from::<3>(&alphabet);
    let title = string_from::<3>(&alphabet);
    let year: Option<i64> = if kani::any() { Some(kani::any()) } else { None };
    let cs_opt = if kani::any() { Some(cs.as_str()) } else { None };
    let t_opt = if kani::any() { Some(title.as_str()) } else { None };
    if let Some(name) = base_name_for(cs_opt, year, t_opt) {
        assert!(!name.is_empty());
        assert_safe_component(&name);
    }
}

// ---------------------------------------------------------------- pattern engine

/// The top-level splitter loses no bytes: pieces plus one separator byte between each pair
/// rebuild the input length, and there is always at least one piece.
#[kani::proof]
#[kani::unwind(10)]
fn split_top_partitions_input() {
    let alphabet = ['{', '}', '/', '\\', 'a', '\u{e9}'];
    let p = string_from::<6>(&alphabet);
    let pieces = split_top(&p);
    assert!(!pieces.is_empty());
    let total: usize = pieces.iter().map(String::len).sum();
    assert_eq!(total + (pieces.len() - 1), p.len());
}

/// Group evaluation and pipe normalisation slice by byte index; they must never panic on
/// multibyte text next to `%`, `|`, `-`.
#[kani::proof]
#[kani::unwind(12)]
fn eval_group_never_panics_on_multibyte() {
    let alphabet = ['%', 'a', 'y', 't', '|', '\u{e9}', '\u{1f600}', '-', ' '];
    let inner = string_from::<6>(&alphabet);
    let m = adversarial_meta();
    let _ = normalize_group_pipes(&inner);
    let _ = eval_group(&inner, &m, "undefined");
}

#[kani::proof]
#[kani::unwind(12)]
fn replace_segment_never_panics_on_multibyte() {
    let alphabet = ['{', '}', '%', 'a', 't', 'c', '|', '\u{e9}', '\u{1f600}', '-'];
    let seg = string_from::<6>(&alphabet);
    let m = adversarial_meta();
    let _ = replace_segment(&seg, &m, "undefined");
}

/// End to end: whatever the pattern, every folder name `expand_pattern` returns is a single
/// non-empty safe component, so `base.join(seg)` can neither escape `base` (no `..`, no
/// separator, no drive or absolute prefix) nor name a Windows device. Metadata is adversarial.
/// Diacritic stripping is off here; see `bug_expand_pattern_strip_diacritics_*`.
#[kani::proof]
#[kani::unwind(14)]
fn expand_pattern_segments_stay_inside_base() {
    let alphabet = ['{', '}', '%', 'a', 't', 'c', 'y', '/', '\\', '|', '-', '.', ':'];
    let pattern = string_from::<6>(&alphabet);
    let m = adversarial_meta();
    let opts = PatternOptions { undefined_str: None, strip_diacritics: false };
    for seg in expand_pattern(&pattern, &m, &opts) {
        assert!(!seg.is_empty());
        assert_safe_component(&seg);
        assert!(seg.chars().count() <= 80);
    }
}

/// Same with attacker-controlled field text (symbolic chars) in one placeholder.
#[kani::proof]
#[kani::unwind(16)]
fn expand_pattern_symbolic_metadata_stays_inside_base() {
    let mut m = PatternMeta::default();
    m.title = any_string::<3>();
    let opts = PatternOptions { undefined_str: None, strip_diacritics: false };
    for seg in expand_pattern("{%t}/{%t}", &m, &opts) {
        assert!(!seg.is_empty());
        assert_safe_component(&seg);
    }
}

/// BUG (medium): `expand_pattern` strips diacritics AFTER `clean_segment`, so characters that
/// were protecting the segment disappear and the cleaned guarantees break. With
/// `strip_diacritics` on, a title of `U+0301 .. U+0301` (two combining accents around two
/// dots; `clean_segment` keeps it because it neither starts nor ends with a dot) becomes the
/// folder name `..`. `storage_target_for_with` only rejects a result outside the storage folder,
/// so `a/{%t}` resolves back to the storage root unnoticed, and `{%t}` alone climbs one level
/// (the guard catches that one).
#[kani::proof]
#[kani::unwind(24)]
#[kani::should_panic]
fn bug_expand_pattern_strip_diacritics_yields_dotdot() {
    let mut m = PatternMeta::default();
    m.title = "\u{301}..\u{301}".to_owned();
    let opts = PatternOptions { undefined_str: None, strip_diacritics: true };
    for seg in expand_pattern("{%t}", &m, &opts) {
        assert!(seg != ".." && seg != ".");
    }
}

/// BUG (low): same cause, reserved name. `C\u{d3}N` (CÓN) is not reserved when cleaned, but
/// after stripping it is `CON`.
#[kani::proof]
#[kani::unwind(24)]
#[kani::should_panic]
fn bug_expand_pattern_strip_diacritics_yields_reserved_name() {
    let mut m = PatternMeta::default();
    m.title = "C\u{d3}N".to_owned();
    let opts = PatternOptions { undefined_str: None, strip_diacritics: true };
    for seg in expand_pattern("{%t}", &m, &opts) {
        assert!(!is_windows_reserved_stem(&seg));
    }
}

/// BUG (low): same cause, trailing space. `x U+0301` keeps its inner space through
/// `clean_segment` (the accent is the last char) and ends with a space once stripped; Windows
/// silently drops that space, so the planned and the real folder differ.
#[kani::proof]
#[kani::unwind(24)]
#[kani::should_panic]
fn bug_expand_pattern_strip_diacritics_yields_trailing_space() {
    let mut m = PatternMeta::default();
    m.title = "x \u{301}".to_owned();
    let opts = PatternOptions { undefined_str: None, strip_diacritics: true };
    for seg in expand_pattern("{%t}", &m, &opts) {
        assert!(seg == seg.trim());
    }
}
