//! Kani proof harnesses and regression tests for `zn-bbt`.
//!
//! Included from `formula.rs` (not `lib.rs`) through a `#[path]` hook, so the harnesses are
//! descendants of `formula` and can reach its private helpers (`char_slice`, `postfix_start`, ...).
//!
//! Run: `cargo kani --manifest-path core/native/Cargo.toml -p zn-bbt` (add `--harness <name>`).
//! Strings are built from small alphabets that include multibyte characters, with bounded length.

#[cfg(kani)]
mod proofs {
    use crate::formula::*;
    use crate::text::*;

    // `formula::*` only re-exports public items, so pull the private helpers via `super::super`.
    use super::super::{char_slice, char_take, collapse_js_ws, len_test, postfix_start, EvalErr};

    /// Build a string of at most `N` chars drawn from `alphabet`.
    fn any_string<const N: usize>(alphabet: &[char]) -> String {
        let len: usize = kani::any();
        kani::assume(len <= N);
        let mut s = String::new();
        let mut k = 0;
        while k < len {
            let i: usize = kani::any();
            kani::assume(i < alphabet.len());
            s.push(alphabet[i]);
            k += 1;
        }
        s
    }

    const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

    // ------------------------------------------------------------ format_postfix: %(a)s

    /// `%(a)s` is bijective base-26: decoding the letters gives the index back (a, b, .., z, aa, ..).
    #[kani::proof]
    #[kani::unwind(15)]
    fn postfix_alpha_round_trips() {
        let n: u64 = kani::any();
        kani::assume(n <= MAX_SAFE_INT);
        let s = format_postfix("%(a)s", n as f64);
        assert!(!s.is_empty());
        let mut acc: u64 = 0;
        for c in s.chars() {
            assert!(c.is_ascii_lowercase());
            acc = acc * 26 + (c as u64 - 'a' as u64 + 1);
        }
        assert_eq!(acc - 1, n);
    }

    /// Order: a longer key is always larger and equal-length keys compare like the indices.
    #[kani::proof]
    #[kani::unwind(6)]
    fn postfix_alpha_is_monotonic() {
        let a: u32 = kani::any();
        let b: u32 = kani::any();
        kani::assume(a < b && b < 20_000);
        let sa = format_postfix("%(a)s", a as f64);
        let sb = format_postfix("%(a)s", b as f64);
        assert!(sa.len() < sb.len() || (sa.len() == sb.len() && sa < sb));
    }

    /// `%(A)s` is the upper-case spelling of `%(a)s`.
    #[kani::proof]
    #[kani::unwind(6)]
    fn postfix_upper_matches_lower() {
        let n: u32 = kani::any();
        kani::assume(n < 20_000);
        let lo = format_postfix("%(a)s", n as f64);
        let up = format_postfix("%(A)s", n as f64);
        assert_eq!(up, lo.to_ascii_uppercase());
    }

    /// Non-finite, negative and zero indices clamp to index 0 (`a`) and never panic.
    #[kani::proof]
    #[kani::unwind(3)]
    fn postfix_index_clamps() {
        let x: f64 = kani::any();
        let s = format_postfix("%(a)s", x);
        if !(x.is_finite() && x > 0.0) {
            assert_eq!(s, "a");
        }
    }

    // ------------------------------------------------------------ format_postfix: %(n)s / %(n)0Nd

    /// `%(n)s` is the 1-based decimal index and `%(n)0Wd` zero-pads to width W (capped at 16).
    #[kani::proof]
    #[kani::unwind(22)]
    fn postfix_number_padding() {
        let n: u32 = kani::any();
        kani::assume(n < 100_000);
        let w: u8 = kani::any();
        kani::assume(w < 20);
        let plain = format_postfix("%(n)s", n as f64);
        assert_eq!(plain, (n as u64 + 1).to_string());

        let mut t = String::from("%(n)0");
        t.push_str(&w.to_string());
        t.push('d');
        let padded = format_postfix(&t, n as f64);
        assert_eq!(padded.trim_start_matches('0'), plain);
        let width = (w as usize).min(16);
        assert!(padded.len() == plain.len().max(width));
    }

    // ------------------------------------------------------------ valid_postfix <-> format_postfix

    /// Prefix/suffix noise around a well-formed `%(k)s` placeholder never merges with it and
    /// distinct indices give distinct text, so duplicate keys cannot collide.
    #[kani::proof]
    #[kani::unwind(10)]
    fn postfix_placeholder_with_noise_is_injective() {
        let noise = ['%', '(', ')', 'a', 'n', 's', 'd', '0', 'é'];
        let pre = any_string::<2>(&noise);
        let suf = any_string::<2>(&noise);
        let kind: usize = kani::any();
        kani::assume(kind < 3);
        let mut t = pre;
        t.push_str(["%(a)s", "%(A)s", "%(n)s"][kind]);
        t.push_str(&suf);
        kani::assume(valid_postfix(&t));
        let i: u8 = kani::any();
        let j: u8 = kani::any();
        kani::assume(i < 30 && j < 30 && i != j);
        assert_ne!(format_postfix(&t, i as f64), format_postfix(&t, j as f64));
    }

    /// BUG (see `regressions::valid_postfix_accepts_unsubstituted_alpha_width`):
    /// `valid_postfix("%(a)3d")` is true but `format_postfix` only expands `%(n)Wd`, so every
    /// duplicate gets the same literal text. A valid template must separate two indices.
    #[kani::proof]
    #[kani::unwind(8)]
    #[kani::should_panic]
    fn bug_valid_postfix_template_must_vary_with_index() {
        let alphabet = ['%', '(', ')', 'a', 'A', 'n', 's', 'd', '3'];
        let t = any_string::<6>(&alphabet);
        kani::assume(valid_postfix(&t));
        assert_ne!(format_postfix(&t, 1.0), format_postfix(&t, 2.0));
    }

    // ------------------------------------------------------------ postfix_start

    fn any_letters<const N: usize>() -> String {
        any_string::<N>(&['a', 'z', 'A', 'Z', 'b'])
    }

    /// Up to 13 letters fit in `isize` for every input.
    #[kani::proof]
    #[kani::unwind(15)]
    fn postfix_start_short_input_does_not_overflow() {
        let s = any_letters::<13>();
        let _ = postfix_start(&s);
    }

    /// BUG: 14 letters overflow `isize` (`n * 26 + ..`): debug build panics, release wraps.
    /// The input is the user-controlled 2nd argument of `postfix()` / `infix()`.
    #[kani::proof]
    #[kani::unwind(16)]
    #[kani::should_panic]
    fn bug_postfix_start_overflows_on_long_input() {
        let s = any_letters::<14>();
        let _ = postfix_start(&s);
    }

    // ------------------------------------------------------------ substring / abbr helpers

    /// `.substring(start, len)` core: never panics (NaN, negative, huge, infinite start), never
    /// returns more than `len` chars, and the result is a contiguous run of the input.
    #[kani::proof]
    #[kani::unwind(8)]
    fn char_slice_bounded_and_contiguous() {
        let s = any_string::<4>(&['a', 'é', '€', '😀']);
        let start: f64 = kani::any();
        let has_len: bool = kani::any();
        let l: usize = kani::any();
        let len = if has_len { Some(l) } else { None };
        let r = char_slice(&s, start, len);
        let total = s.chars().count();
        assert!(r.chars().count() <= total);
        if let Some(l) = len {
            assert!(r.chars().count() <= l);
        }
        assert!(s.contains(r.as_str()));
    }

    /// `substring(1)` / `substring(1, n)` as called by the filter: start 1 is the identity.
    #[kani::proof]
    #[kani::unwind(8)]
    fn char_slice_start_one_is_prefix() {
        let s = any_string::<4>(&['a', 'é', '€', '😀']);
        let n: usize = kani::any();
        kani::assume(n <= 6);
        assert_eq!(char_slice(&s, 0.0, None), s);
        let r = char_slice(&s, 0.0, Some(n));
        assert!(s.starts_with(r.as_str()));
        assert_eq!(r.chars().count(), n.min(s.chars().count()));
    }

    /// `.abbr(n)` word truncation takes whole chars and never more than n.
    #[kani::proof]
    #[kani::unwind(8)]
    fn char_take_prefix_of_at_most_n() {
        let s = any_string::<5>(&['a', 'é', '€', '😀']);
        let n: usize = kani::any();
        let r = char_take(&s, n);
        assert!(r.chars().count() <= n);
        assert_eq!(r.chars().count(), n.min(s.chars().count()));
        assert!(s.starts_with(r.as_str()));
    }

    // ------------------------------------------------------------ whitespace / length filters

    /// `.condense(sep)`: no panic, collapses every whitespace run into one `sep`, and when `sep`
    /// holds no whitespace the filter is idempotent and leaves no JS whitespace behind.
    #[kani::proof]
    #[kani::unwind(10)]
    fn condense_is_idempotent_for_non_space_separator() {
        let s = any_string::<5>(&[' ', '\t', '\u{a0}', '\u{3000}', 'a', 'é']);
        let sep = any_string::<2>(&['-', 'x', '€']);
        let once = collapse_js_ws(&s, &sep);
        assert!(!once.chars().any(is_js_ws));
        assert_eq!(collapse_js_ws(&once, &sep), once);
    }

    /// `.len(rel, n)` keeps the input iff the comparison holds, for any `n` including NaN/inf.
    #[kani::proof]
    #[kani::unwind(8)]
    fn len_test_matches_comparison() {
        let s = any_string::<4>(&['a', 'é', ' ', MARK, '😀']);
        let n: f64 = kani::any();
        let l = s.chars().filter(|&c| !is_js_ws(c) && c != MARK).count() as f64;
        let kept = |rel: &str| matches!(&len_test(&s, rel, n), Ok(v) if *v == s);
        assert_eq!(kept("<"), l < n);
        assert_eq!(kept("<="), l <= n);
        assert_eq!(kept("=="), l == n);
        assert_eq!(kept("!="), l != n);
        assert_eq!(kept(">="), l >= n);
        assert_eq!(kept(">"), l > n);
        assert_ne!(kept("=="), kept("!="));
        assert!(matches!(len_test(&s, "~", n), Err(EvalErr::Formula(_))));
    }

    // ------------------------------------------------------------ text.rs

    /// `nopunct`: no panic, drops punctuation, and is idempotent for dash replacement `""` and `"-"`.
    #[kani::proof]
    #[kani::unwind(8)]
    fn nopunct_removes_punct_and_is_idempotent() {
        let s = any_string::<5>(&['a', 'é', '-', '–', '.', ',', '«', '€', ' ']);
        for dash in ["", "-"] {
            let once = nopunct(&s, dash);
            assert!(!once.chars().any(is_punct));
            assert_eq!(nopunct(&once, dash), once);
        }
        assert!(nopunct(&s, "").chars().all(|c| s.contains(c)));
    }

    /// Classification tables agree with each other for every Unicode scalar value.
    #[kani::proof]
    #[kani::unwind(20)]
    fn char_class_tables_are_consistent() {
        let c: char = kani::any();
        let (lu, ll, lt, ln) = (is_lu(c), is_ll(c), is_lt(c), is_ln(c));
        assert!(!(lu && ll) && !(lu && lt) && !(ll && lt));
        assert!(!(is_punct(c) && ln));
        assert!(!(is_js_ws(c) && ln));
        assert!(!(is_dash(c) && ln));
        assert!(!(is_dash(c) && is_js_ws(c)));
        if lu || ll || lt {
            assert!(ln);
        }
    }

    /// `decode_entities` never panics on odd/multibyte input (`&` windowing, byte slicing), is the
    /// identity without `&`, and never grows the text.
    #[kani::proof]
    #[kani::unwind(14)]
    fn decode_entities_total_and_shrinking() {
        let s = any_string::<8>(&['&', '#', 'x', ';', '1', 'D', '8', '0', 'a', 'é']);
        let out = decode_entities(&s);
        assert!(out.len() <= s.len());
        if !s.contains('&') {
            assert_eq!(out, s);
        }
    }

    /// `strip_html` never panics and never grows the text; no `<` means identity.
    #[kani::proof]
    #[kani::unwind(10)]
    fn strip_html_total_and_shrinking() {
        let s = any_string::<6>(&['<', '>', '&', 'a', ';', 'é', 'l', 't']);
        let out = strip_html(&s);
        assert!(out.len() <= s.len());
        if !s.contains('<') {
            assert_eq!(out, s);
        }
    }

    /// `title_words`: no panic on tag-ish multibyte input; words are non-empty, no JS whitespace.
    #[kani::proof]
    #[kani::unwind(12)]
    fn title_words_total() {
        let title = any_string::<6>(&['<', '>', '/', 'i', 'b', 'a', '1', ' ', '"', ':', 'é']);
        let skip = std::collections::HashSet::new();
        let o = TitleWordOptions { skip_words: &skip, nopunct: false, fold: false };
        for w in title_words(&title, &o) {
            assert!(!w.is_empty());
            assert!(!w.chars().any(is_js_ws));
        }
    }

    /// `transliterate`: any single scalar maps to ASCII or U+FFFD, and the result is a fixed point.
    #[kani::proof]
    #[kani::unwind(12)]
    fn transliterate_is_ascii_and_idempotent() {
        let c: char = kani::any();
        let s = c.to_string();
        for mode in [TranslitMode::Minimal, TranslitMode::German] {
            let t = transliterate(&s, mode);
            assert!(t.chars().all(|ch| ch.is_ascii() || ch == '\u{FFFD}'));
            assert_eq!(transliterate(&t, mode), t);
        }
    }

    /// Every `Citation Key:` line that `parse_extra` reads must be removed by
    /// `strip_citation_key_line`, otherwise a rewritten Extra carries two keys.
    /// BUG for the `Citation-Key: x` spelling (see `regressions`).
    #[kani::proof]
    #[kani::unwind(20)]
    #[kani::should_panic]
    fn bug_strip_citation_key_removes_what_parse_extra_reads() {
        let sep: usize = kani::any();
        kani::assume(sep < 4);
        let mut line = String::from("Citation");
        line.push_str(["", " ", "-", "  "][sep]);
        line.push_str("Key: v");
        if !parse_extra(Some(&line)).citation_key.is_empty() {
            assert!(strip_citation_key_line(&line).is_empty());
        }
    }
}

#[cfg(test)]
mod regressions {
    use crate::formula::*;
    use crate::text::*;

    #[test]
    #[ignore = "bug: valid_postfix accepts %(a)Wd / %(A)Wd but format_postfix never expands them"]
    fn valid_postfix_accepts_unsubstituted_alpha_width() {
        for t in ["%(a)3d", "%(A)03d"] {
            assert!(valid_postfix(t));
            assert_ne!(format_postfix(t, 1.0), format_postfix(t, 2.0), "{t}");
        }
    }

    #[test]
    #[ignore = "bug: postfix_start overflows isize for >= 14 letters (debug panic, release wraps)"]
    fn postfix_start_long_input_overflows() {
        // `postfix("%(a)s", "zzzzzzzzzzzzzz")` reaches postfix_start with 14 letters.
        let r = std::panic::catch_unwind(|| {
            let f = compile("auth.lower + postfix('%(a)s', 'zzzzzzzzzzzzzz') + year").unwrap();
            let cfg = formula_config_from_settings(&crate::types::BbtSettings::default());
            let item = serde_json::json!({
                "key": "X",
                "itemType": "book",
                "creators": [{ "creatorType": "author", "lastName": "Li" }],
                "date": "2000"
            });
            let _ = generate(&f, &item, &cfg);
        });
        assert!(r.is_ok());
    }

    #[test]
    #[ignore = "bug: parse_extra reads `Citation-Key: x` as the key but strip_citation_key_line keeps the line"]
    fn strip_citation_key_line_matches_parse_extra() {
        let line = "Citation-Key: v";
        assert_eq!(parse_extra(Some(line)).citation_key, "v");
        assert_eq!(strip_citation_key_line(line), "");
    }
}
