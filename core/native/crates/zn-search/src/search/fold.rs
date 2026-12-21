//! High-performance accent-insensitive and typographic-character search folding.
//!
//! Provides zero-allocation [`Cow::Borrowed`] fast paths for lowercase-safe ASCII using
//! SIMD (`x86_64` SSE2 / `aarch64` NEON) and portable `u64` SWAR (including `wasm32-unknown-unknown`),
//! falling back to branchless ASCII lowercasing for uppercase-only ASCII and full Unicode NFKD +
//! combining-mark stripping + typographic/ligature/Latin folding for non-ASCII input.

use std::borrow::Cow;

use unicode_normalization::UnicodeNormalization;

/// Classification of a UTF-8 byte slice for the fast path of [`fold_search_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AsciiClass {
    /// Pure ASCII (`< 0x80`) with no uppercase letters `'A'..='Z'`.
    LowerSafe,
    /// Pure ASCII (`< 0x80`) containing at least one uppercase letter `'A'..='Z'`.
    HasUpper,
    /// Contains at least one non-ASCII byte (`>= 0x80`).
    NonAscii,
}

/// Scalar reference classifier used for tails and exhaustive SIMD/SWAR equivalence tests.
#[inline]
pub(crate) fn classify_ascii_scalar(bytes: &[u8]) -> AsciiClass {
    let mut has_upper = false;
    for &b in bytes {
        if b >= 0x80 {
            return AsciiClass::NonAscii;
        }
        if b.is_ascii_uppercase() {
            has_upper = true;
        }
    }
    if has_upper {
        AsciiClass::HasUpper
    } else {
        AsciiClass::LowerSafe
    }
}

/// Classify a single 8-byte word with SWAR:
/// returns `None` if any byte is non-ASCII (`>= 0x80`), or `Some(upper_mask)` where bit 7 of each
/// byte lane is set iff that byte is in `'A'..='Z'` (with zero inter-lane carries).
///
/// Proof for bytes guaranteed `< 0x80`:
/// - `b.wrapping_add(0x3F)` sets bit 7 iff `b >= 0x41` (`'A'`); max is `0x7F + 0x3F = 0xBE` (no carry).
/// - `b.wrapping_add(0x25)` sets bit 7 iff `b >= 0x5B` (`'['`); max is `0x7F + 0x25 = 0xA4` (no carry).
/// - Therefore `((w + 0x3F..) & !(w + 0x25..)) & 0x80..` has bit 7 set iff `'A' <= b <= 'Z'`.
/// - Because bitwise OR distributes over `& HIGH`, callers may OR raw `ge_a & !gt_z` words across
///   chunks and mask `& HIGH` once after the loop.
#[inline]
fn swar_upper_bits_u64(w: u64) -> Option<u64> {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const ADD_A: u64 = 0x3F3F_3F3F_3F3F_3F3F;
    const ADD_Z: u64 = 0x2525_2525_2525_2525;

    if (w & HIGH) != 0 {
        return None;
    }
    let ge_a = w.wrapping_add(ADD_A);
    let gt_z = w.wrapping_add(ADD_Z);
    Some(ge_a & !gt_z)
}

/// Portable `u64` SWAR classifier (used on `wasm32`, fallback targets, and tails).
#[inline]
pub(crate) fn classify_ascii_swar(bytes: &[u8]) -> AsciiClass {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let mut upper_acc = 0u64;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(chunk);
        match swar_upper_bits_u64(u64::from_ne_bytes(arr)) {
            Some(bits) => upper_acc |= bits,
            None => return AsciiClass::NonAscii,
        }
    }
    let has_upper = (upper_acc & HIGH) != 0;
    match classify_ascii_scalar(chunks.remainder()) {
        AsciiClass::NonAscii => AsciiClass::NonAscii,
        AsciiClass::HasUpper => AsciiClass::HasUpper,
        AsciiClass::LowerSafe => {
            if has_upper {
                AsciiClass::HasUpper
            } else {
                AsciiClass::LowerSafe
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline]
pub(crate) fn classify_ascii_fast(bytes: &[u8]) -> AsciiClass {
    use core::arch::x86_64::{
        _mm_and_si128, _mm_cmpgt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8, _mm_setzero_si128,
    };

    let mut has_upper = false;
    let mut chunks = bytes.chunks_exact(16);
    if chunks.len() > 0 {
        // SAFETY: Compiled only under `#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]`,
        // so SSE2 is statically enabled; these register-only intrinsics perform no memory access.
        let (at, bracket, mut any_upper) = unsafe {
            (
                _mm_set1_epi8(b'@' as i8),
                _mm_set1_epi8(b'[' as i8),
                _mm_setzero_si128(),
            )
        };
        for chunk in &mut chunks {
            // SAFETY: SSE2 is statically enabled by the enclosing `#[cfg(target_feature = "sse2")]`
            // gate. `chunks_exact(16)` guarantees `chunk.len() == 16`, so `chunk.as_ptr()` is valid
            // for reading 16 initialized bytes, and `_mm_loadu_si128` permits arbitrary alignment.
            let v = unsafe { _mm_loadu_si128(chunk.as_ptr().cast()) };
            // SAFETY: Enclosing `#[cfg(target_feature = "sse2")]` guarantees SSE2; register-only op.
            let non_ascii_mask = unsafe { _mm_movemask_epi8(v) };
            if non_ascii_mask != 0 {
                return AsciiClass::NonAscii;
            }
            // All bytes in `v` are guaranteed in `0x00..=0x7F`, so signed `epi8` comparisons
            // match unsigned byte order exactly. Each lane of `ge_a & le_z` is `0xFF` iff `'A'..='Z'`
            // and `0x00` otherwise, so OR-accumulating across chunks preserves the exact per-lane
            // uppercase presence for a single `_mm_movemask_epi8` reduction after the loop.
            // SAFETY: Enclosing `#[cfg(target_feature = "sse2")]` guarantees SSE2; register-only ops.
            unsafe {
                let ge_a = _mm_cmpgt_epi8(v, at);
                let le_z = _mm_cmpgt_epi8(bracket, v);
                any_upper = _mm_or_si128(any_upper, _mm_and_si128(ge_a, le_z));
            }
        }
        // SAFETY: Enclosing `#[cfg(target_feature = "sse2")]` guarantees SSE2; register-only op.
        has_upper = unsafe { _mm_movemask_epi8(any_upper) } != 0;
    }
    match classify_ascii_swar(chunks.remainder()) {
        AsciiClass::NonAscii => AsciiClass::NonAscii,
        AsciiClass::HasUpper => AsciiClass::HasUpper,
        AsciiClass::LowerSafe => {
            if has_upper {
                AsciiClass::HasUpper
            } else {
                AsciiClass::LowerSafe
            }
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
pub(crate) fn classify_ascii_fast(bytes: &[u8]) -> AsciiClass {
    use core::arch::aarch64::{
        vandq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8,
    };

    let mut has_upper = false;
    let mut chunks = bytes.chunks_exact(16);
    if chunks.len() > 0 {
        // SAFETY: Compiled only under `#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]`,
        // so NEON is statically enabled; these register-only intrinsics perform no memory access.
        let (hi, ch_a, ch_z, mut any_upper) = unsafe {
            (
                vdupq_n_u8(0x80),
                vdupq_n_u8(b'A'),
                vdupq_n_u8(b'Z'),
                vdupq_n_u8(0),
            )
        };
        for chunk in &mut chunks {
            // SAFETY: NEON is statically enabled by the enclosing `#[cfg(target_feature = "neon")]`
            // gate. `chunks_exact(16)` guarantees `chunk.len() == 16`, so `vld1q_u8` reads strictly
            // 16 initialized bytes with 1-byte (arbitrary) alignment.
            let v = unsafe { vld1q_u8(chunk.as_ptr()) };
            // SAFETY: Enclosing `#[cfg(target_feature = "neon")]` guarantees NEON; register-only ops.
            let non_ascii = unsafe { vmaxvq_u8(vcgeq_u8(v, hi)) };
            if non_ascii != 0 {
                return AsciiClass::NonAscii;
            }
            // Accumulate per-lane uppercase masks (`0xFF` iff `'A'..='Z'`) with 1-cycle `vorrq_u8`
            // and pay for a single horizontal `vmaxvq_u8` reduction after the loop.
            // SAFETY: Enclosing `#[cfg(target_feature = "neon")]` guarantees NEON; register-only ops.
            unsafe {
                let upper = vandq_u8(vcgeq_u8(v, ch_a), vcleq_u8(v, ch_z));
                any_upper = vorrq_u8(any_upper, upper);
            }
        }
        // SAFETY: Enclosing `#[cfg(target_feature = "neon")]` guarantees NEON; register-only op.
        has_upper = unsafe { vmaxvq_u8(any_upper) } != 0;
    }
    match classify_ascii_swar(chunks.remainder()) {
        AsciiClass::NonAscii => AsciiClass::NonAscii,
        AsciiClass::HasUpper => AsciiClass::HasUpper,
        AsciiClass::LowerSafe => {
            if has_upper {
                AsciiClass::HasUpper
            } else {
                AsciiClass::LowerSafe
            }
        }
    }
}

#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon"),
)))]
#[inline]
pub(crate) fn classify_ascii_fast(bytes: &[u8]) -> AsciiClass {
    classify_ascii_swar(bytes)
}

/// Returns `true` when `input` consists solely of lowercase-safe ASCII bytes
/// (no byte `>= 0x80` and no uppercase ASCII `'A'..='Z'`).
#[inline]
pub fn is_lowercase_safe_ascii(input: &str) -> bool {
    classify_ascii_fast(input.as_bytes()) == AsciiClass::LowerSafe
}

/// Returns `true` for Unicode combining diacritical marks (General Category `Mn`)
/// that should be stripped during accent-insensitive search folding.
///
/// Intentionally excludes Japanese kana voicing marks (`U+3099`, `U+309A`) so
/// `ばね` and `はね` (or `がん` and `かん`) remain distinct.
#[inline]
pub fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Returns `true` for CJK ideographs, Japanese kana, Korean Hangul, and Bopomofo.
#[inline]
pub fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{11FF}' // Hangul Jamo
            | '\u{3040}'..='\u{309F}' // Hiragana
            | '\u{30A0}'..='\u{30FF}' // Katakana
            | '\u{3100}'..='\u{312F}' // Bopomofo
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
            | '\u{20000}'..='\u{2CEAF}' // CJK Unified Ideographs Extensions B-F
            | '\u{30000}'..='\u{323AF}' // CJK Unified Ideographs Extensions G-I
    )
}

/// Returns `true` if `s` contains any CJK, kana, or Hangul character.
#[inline]
pub fn contains_cjk(s: &str) -> bool {
    if classify_ascii_fast(s.as_bytes()) != AsciiClass::NonAscii {
        return false;
    }
    s.chars().any(is_cjk_char)
}

/// Maps typographic punctuation and non-decomposing Latin letters to ASCII equivalents.
#[inline]
fn fold_special_char(ch: char) -> Option<&'static str> {
    match ch {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => Some("'"),
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => Some("\""),
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => Some("-"),
        'ß' | 'ẞ' => Some("ss"),
        'ø' | 'Ø' => Some("o"),
        'æ' | 'Æ' => Some("ae"),
        'œ' | 'Œ' => Some("oe"),
        'ł' | 'Ł' => Some("l"),
        'đ' | 'Đ' => Some("d"),
        _ => None,
    }
}

/// Returns `true` for precomposed scripts whose NFKD decomposition would split
/// semantically distinct characters (e.g., `ば` -> `は` + `U+3099`, Hangul -> Jamo).
#[inline]
fn preserve_precomposed(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}' // Hiragana & Katakana
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{3400}'..='\u{4DBF}' // CJK Ext A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{20000}'..='\u{2CEAF}' // CJK Ext B-F
            | '\u{30000}'..='\u{323AF}' // CJK Ext G-I
    )
}

#[inline]
fn fold_unicode_into(input: &str, out: &mut String) {
    for ch in input.chars() {
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
            continue;
        }
        if let Some(rep) = fold_special_char(ch) {
            out.push_str(rep);
            continue;
        }
        if is_combining_mark(ch) {
            continue;
        }
        if preserve_precomposed(ch) {
            out.push(ch);
            continue;
        }
        for d in std::iter::once(ch).nfkd() {
            if is_combining_mark(d) {
                continue;
            }
            if let Some(rep) = fold_special_char(d) {
                out.push_str(rep);
            } else {
                for lc in d.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
}

/// Fold `input` for accent-insensitive, case-insensitive, and typographic-normalized search.
///
/// - Lowercase-safe ASCII returns `Cow::Borrowed(input)` with **zero heap allocation**.
/// - Uppercase ASCII copies once and runs ASCII-only lowercasing without touching Unicode tables.
/// - Non-ASCII performs NFKD decomposition, strips combining diacritical marks (preserving kana
///   voicing marks), folds curly quotes/dashes and special Latin letters (`ß`, `ø`, `æ`, `œ`, `ł`,
///   `đ`), expands ligatures (`ﬁ`/`ﬂ`) and superscripts (`²`), and lowercases.
pub fn fold_search_text<'a>(input: &'a str) -> Cow<'a, str> {
    match classify_ascii_fast(input.as_bytes()) {
        AsciiClass::LowerSafe => Cow::Borrowed(input),
        AsciiClass::HasUpper => {
            let mut out = input.to_owned();
            out.make_ascii_lowercase();
            Cow::Owned(out)
        }
        AsciiClass::NonAscii => {
            let mut out = String::with_capacity(input.len());
            fold_unicode_into(input, &mut out);
            Cow::Owned(out)
        }
    }
}

/// Pure scalar reference implementation of [`fold_search_text`] used in equivalence tests.
#[cfg(test)]
pub(crate) fn fold_search_text_scalar_ref(input: &str) -> String {
    match classify_ascii_scalar(input.as_bytes()) {
        AsciiClass::LowerSafe => input.to_owned(),
        AsciiClass::HasUpper => {
            let mut out = input.to_owned();
            out.make_ascii_lowercase();
            out
        }
        AsciiClass::NonAscii => {
            let mut out = String::with_capacity(input.len());
            fold_unicode_into(input, &mut out);
            out
        }
    }
}

/// Returns `true` if `needle` appears in `haystack` after search folding.
pub fn fold_contains(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = fold_search_text(haystack);
    let n = fold_search_text(needle);
    memchr::memmem::find(h.as_bytes(), n.as_bytes()).is_some()
}

/// Contiguous full-phrase matcher for CJK text (and general folded phrases).
pub fn cjk_phrase_matches(haystack: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return true;
    }
    let h = fold_search_text(haystack);
    let p = fold_search_text(phrase);
    memchr::memmem::find(h.as_bytes(), p.as_bytes()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_fast_path_borrows_zero_alloc() {
        for s in [
            "",
            "a",
            "deep learning",
            "0123456789abcdef0123456789abcdef",
            "can't co-op 100% (test): [ok] {x}",
        ] {
            let folded = fold_search_text(s);
            assert!(
                matches!(folded, Cow::Borrowed(_)),
                "expected zero-alloc borrow for {s:?}"
            );
            assert_eq!(folded.as_ref(), s);
        }
    }

    #[test]
    fn uppercase_ascii_lowercases_without_unicode_folding() {
        for (input, expected) in [
            ("A", "a"),
            ("HELLO WORLD", "hello world"),
            ("MixedCase123_XYZ", "mixedcase123_xyz"),
            (
                "0123456789ABCDEFGHijklmnopqrstuvwxyz_0123456789",
                "0123456789abcdefghijklmnopqrstuvwxyz_0123456789",
            ),
        ] {
            let folded = fold_search_text(input);
            assert!(matches!(folded, Cow::Owned(_)));
            assert_eq!(folded.as_ref(), expected);
        }
    }

    #[test]
    fn folds_accents_typographic_chars_ligatures_superscripts_and_special_latin() {
        let cases = [
            ("café", "cafe"),
            ("Café", "cafe"),
            ("caf\u{0065}\u{0301}", "cafe"),
            ("fiancée", "fiancee"),
            ("naïve", "naive"),
            ("École", "ecole"),
            ("Müller", "muller"),
            ("Ångström", "angstrom"),
            ("can’t", "can't"),
            ("can‘t", "can't"),
            ("‚quote‛", "'quote'"),
            ("“quoted”", "\"quoted\""),
            ("„low‟", "\"low\""),
            ("co–op", "co-op"),
            ("co—op", "co-op"),
            ("a‐b‑c‒d−e", "a-b-c-d-e"),
            ("Straße", "strasse"),
            ("STRASSE", "strasse"),
            ("ẞ", "ss"),
            ("Søren", "soren"),
            ("Øresund", "oresund"),
            ("Æther", "aether"),
            ("æon", "aeon"),
            ("œuf", "oeuf"),
            ("Œuvre", "oeuvre"),
            ("Łódź", "lodz"),
            ("đuro", "duro"),
            ("Đuro", "duro"),
            ("ﬁlter", "filter"),
            ("ﬂow", "flow"),
            ("ﬃ", "ffi"),
            ("x² + y³", "x2 + y3"),
            ("日本語", "日本語"),
            ("ばね", "ばね"),
            ("はね", "はね"),
            ("がん", "がん"),
            ("かん", "かん"),
            ("ΚΥΜΑ", "κυμα"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                fold_search_text(input).as_ref(),
                expected,
                "fold mismatch for {input:?}"
            );
        }
    }

    #[test]
    fn fold_contains_and_cjk_phrase_matching() {
        assert!(fold_contains("café au lait", "cafe"));
        assert!(fold_contains("It can’t fail", "can't"));
        assert!(fold_contains("co–op study", "co-op"));
        assert!(fold_contains("My fiancée", "fiancee"));
        assert!(fold_contains("Berliner Straße", "strasse"));
        assert!(fold_contains("ﬁltered ﬂow", "filtered flow"));
        assert!(fold_contains("E = mc²", "mc2"));
        assert!(fold_contains("anything", ""));
        assert!(!fold_contains("", "a"));

        // Kana voicing stays distinct
        assert!(fold_contains("Signal ばね on wire", "ばね"));
        assert!(!fold_contains("Signal ばね on wire", "はね"));
        assert!(!fold_contains("Signal はね on wire", "ばね"));

        // CJK contiguous full-phrase matching
        assert!(contains_cjk("臨床研究データ"));
        assert!(contains_cjk("ばね"));
        assert!(!contains_cjk("plain ascii"));
        assert!(cjk_phrase_matches("臨床研究データ解析", "研究データ"));
        assert!(!cjk_phrase_matches("臨床 研究 データ", "研究データ"));
        assert!(cjk_phrase_matches("深度学习与医学影像", "深度学习"));
        assert!(!cjk_phrase_matches("深度 学习", "深度学习"));
    }

    #[test]
    fn proof_simd_and_swar_match_scalar_across_lengths_and_bytes() {
        // Exhaustive single-lane sweep across all 256 byte values in every lane of a 32-byte buffer.
        for pos in 0..32usize {
            for byte in 0u8..=255 {
                let mut buf = [b'a'; 32];
                buf[pos] = byte;
                let expected = classify_ascii_scalar(&buf);
                assert_eq!(
                    classify_ascii_swar(&buf),
                    expected,
                    "SWAR mismatch at pos={pos}, byte=0x{byte:02x}"
                );
                assert_eq!(
                    classify_ascii_fast(&buf),
                    expected,
                    "fast mismatch at pos={pos}, byte=0x{byte:02x}"
                );
            }
        }

        // Boundary carry-interaction check around ASCII uppercase and high bit.
        let boundary = [0x00u8, 0x2F, 0x40, 0x41, 0x5A, 0x5B, 0x61, 0x7A, 0x7F, 0x80, 0xFF];
        for len in 0..=64usize {
            // Lower-safe ASCII of every length 0..=64
            let lower: String = (0..len)
                .map(|i| (b'a' + (i as u8 % 26)) as char)
                .collect();
            assert_eq!(
                classify_ascii_swar(lower.as_bytes()),
                classify_ascii_scalar(lower.as_bytes())
            );
            assert_eq!(
                classify_ascii_fast(lower.as_bytes()),
                classify_ascii_scalar(lower.as_bytes())
            );
            let folded_lower = fold_search_text(&lower);
            assert!(matches!(folded_lower, Cow::Borrowed(_)));
            assert_eq!(folded_lower.as_ref(), fold_search_text_scalar_ref(&lower));

            // Single uppercase placed at every position for every length 1..=64
            for pos in 0..len {
                let mut s = lower.clone().into_bytes();
                s[pos] = b'A' + (pos as u8 % 26);
                let s_str = std::str::from_utf8(&s).unwrap();
                assert_eq!(classify_ascii_swar(&s), AsciiClass::HasUpper);
                assert_eq!(classify_ascii_fast(&s), AsciiClass::HasUpper);
                assert_eq!(
                    fold_search_text(s_str).as_ref(),
                    fold_search_text_scalar_ref(s_str)
                );
            }

            // Boundary byte placed at tail/start/middle
            if len > 0 {
                for &b in &boundary {
                    let mut buf = vec![b'x'; len];
                    buf[len - 1] = b;
                    let expected = classify_ascii_scalar(&buf);
                    assert_eq!(classify_ascii_swar(&buf), expected);
                    assert_eq!(classify_ascii_fast(&buf), expected);
                }
            }
        }

        // Mixed Unicode / ligature / typographic / CJK equivalence
        let mixed = [
            "café",
            "can’t co–op “ﬁancée” x² Straße Øresund Æon œuf Łódź Đuro",
            "日本語の臨床研究データとEnglish mixed",
            "0123456789abcdef0123456789ABCDEFcafé",
            "0123456789abcdef0123456789abcdef\u{0301}",
        ];
        for s in mixed {
            assert_eq!(
                fold_search_text(s).as_ref(),
                fold_search_text_scalar_ref(s),
                "equivalence mismatch for {s:?}"
            );
        }
    }

    #[test]
    fn proof_adjacent_lane_carry_isolation_and_unaligned_offsets() {
        // Pairwise adjacent-lane carry stress test across 8-byte (SWAR) and 16-byte (SIMD)
        // boundaries using boundary background fills (`0x40` '@', `0x5A` 'Z', `0x7F` DEL) where
        // any stray inter-lane +1 carry would immediately misclassify a neighbor.
        let critical = [
            0x00u8, 0x3F, 0x40, 0x41, 0x5A, 0x5B, 0x7E, 0x7F, 0x80, 0xFF,
        ];
        for &bg in &[0x40u8, 0x5A, 0x7F] {
            for pos in 0..31usize {
                for &a in &critical {
                    for &b in &critical {
                        let mut buf = [bg; 32];
                        buf[pos] = a;
                        buf[pos + 1] = b;
                        let expected = classify_ascii_scalar(&buf);
                        assert_eq!(
                            classify_ascii_swar(&buf),
                            expected,
                            "SWAR adjacent-lane mismatch bg=0x{bg:02x} pos={pos} pair=(0x{a:02x}, 0x{b:02x})"
                        );
                        assert_eq!(
                            classify_ascii_fast(&buf),
                            expected,
                            "fast adjacent-lane mismatch bg=0x{bg:02x} pos={pos} pair=(0x{a:02x}, 0x{b:02x})"
                        );
                    }
                }
            }
        }

        // Explicitly exercise every unaligned pointer offset 0..16 for SIMD/SWAR loads,
        // including hoisted-upper precedence when a later chunk or tail contains non-ASCII.
        let mut backing = [b'a'; 96];
        for offset in 0..16usize {
            for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 63, 64] {
                backing.fill(b'a');
                let slice = &mut backing[offset..offset + len];
                assert_eq!(classify_ascii_swar(slice), AsciiClass::LowerSafe);
                assert_eq!(classify_ascii_fast(slice), AsciiClass::LowerSafe);

                if len > 0 {
                    // Uppercase in first chunk / byte
                    slice[0] = b'Z';
                    assert_eq!(classify_ascii_swar(slice), AsciiClass::HasUpper);
                    assert_eq!(classify_ascii_fast(slice), AsciiClass::HasUpper);

                    // Non-ASCII at end must override earlier hoisted HasUpper
                    slice[len - 1] = 0xC3;
                    assert_eq!(classify_ascii_swar(slice), AsciiClass::NonAscii);
                    assert_eq!(classify_ascii_fast(slice), AsciiClass::NonAscii);

                    // Uppercase only at end
                    slice[0] = b'a';
                    slice[len - 1] = b'A';
                    assert_eq!(classify_ascii_swar(slice), AsciiClass::HasUpper);
                    assert_eq!(classify_ascii_fast(slice), AsciiClass::HasUpper);
                }
            }
        }
    }
}
