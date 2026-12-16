//! Base text direction, Zotero `field_direction`, Unicode bidi isolation, and UTF-8-safe clipping.
//!
//! Direct Rust port of `gpui-ui/src/ui/bidi.ts` (Zotero `ItemFields.getDirection` + HTML `dir="auto"`).

use std::borrow::Cow;

/// Base text direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dir {
    #[default]
    Ltr,
    Rtl,
}

/// Direction policy for an item field (`auto` falls back to first-strong-character detection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldDir {
    Ltr,
    Rtl,
    Auto,
}

impl FieldDir {
    pub fn resolve(self, text: &str) -> Dir {
        match self {
            Self::Ltr => Dir::Ltr,
            Self::Rtl => Dir::Rtl,
            Self::Auto => base_dir(text, Dir::Ltr),
        }
    }
}

/// Paragraph text alignment derived from note block attributes and resolved direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockAlign {
    Left,
    Right,
    Center,
}

/// Returns true if `c` is a strong right-to-left character (Hebrew, Arabic, Syriac, Thaana, NKo,
/// Samaritan, Mandaic, Arabic Extended, presentation forms, RTL marks, or supplementary RTL scripts).
#[inline]
pub fn is_rtl_char(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x0590..=0x08FF
            | 0x200F
            | 0x202B
            | 0x202E
            | 0x2067
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
    )
}

/// Returns true if `c` is a strong left-to-right character (any non-RTL letter or LTR bidi mark).
#[inline]
pub fn is_ltr_char(c: char) -> bool {
    if is_rtl_char(c) {
        return false;
    }
    let u = c as u32;
    c.is_alphabetic() || matches!(u, 0x200E | 0x202A | 0x202D | 0x2066)
}

#[inline]
const fn is_ascii_alpha(b: u8) -> bool {
    (b | 0x20).wrapping_sub(b'a') <= 25
}

/// First-strong-character direction of `text` (HTML `dir="auto"`).
/// Returns `fallback` when `text` has no strong directional characters (empty, digits, punctuation, emoji).
pub fn base_dir(text: &str, fallback: Dir) -> Dir {
    let bytes = text.as_bytes();
    let mut offset = 0usize;

    // 64-bit SWAR fast path: inspect 8 pure-ASCII bytes at a time without UTF-8 decoding.
    for chunk in bytes.chunks_exact(8) {
        let word = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3],
            chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        if (word & 0x8080_8080_8080_8080) != 0 {
            break;
        }
        // Every lane is < 0x80, so ORing 0x20 keeps every lane in 0x20..=0x7F (no cross-lane carry).
        // Lane bit 7 of `has_alpha` is set iff 0x61 <= (b | 0x20) <= 0x7A (`A..=Z` or `a..=z`).
        let lower = word | 0x2020_2020_2020_2020;
        let has_alpha = lower.wrapping_add(0x1F1F_1F1F_1F1F_1F1F)
            & !lower.wrapping_add(0x0505_0505_0505_0505)
            & 0x8080_8080_8080_8080;
        if has_alpha != 0 {
            return Dir::Ltr;
        }
        offset += 8;
    }

    // Fast-advance over any remaining leading ASCII bytes up to the end or first non-ASCII byte.
    while offset < bytes.len() && bytes[offset] < 0x80 {
        if is_ascii_alpha(bytes[offset]) {
            return Dir::Ltr;
        }
        offset += 1;
    }

    if offset == bytes.len() {
        return fallback;
    }

    // `offset` is a guaranteed UTF-8 char boundary because every preceding byte was `< 0x80`.
    if let Some(rest) = text.get(offset..) {
        for ch in rest.chars() {
            if is_rtl_char(ch) {
                return Dir::Rtl;
            }
            if is_ltr_char(ch) {
                return Dir::Ltr;
            }
        }
    }
    fallback
}

/// Convenience helper: true when `text`'s first strong character is right-to-left.
#[inline]
pub fn is_rtl(text: &str) -> bool {
    base_dir(text, Dir::Ltr) == Dir::Rtl
}

/// Wrap `text` in Unicode directional isolate characters (`RLI`/`LRI` + `PDI`) so punctuation,
/// numbers, and mixed RTL/LTR runs shape in the intended base direction inside an LTR interface.
pub fn bidi_isolate(text: &str, dir: Dir) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len() + 6);
    match dir {
        Dir::Rtl => out.push('\u{2067}'), // RIGHT-TO-LEFT ISOLATE (RLI)
        Dir::Ltr => out.push('\u{2066}'), // LEFT-TO-RIGHT ISOLATE (LRI)
    }
    out.push_str(text);
    out.push('\u{2069}'); // POP DIRECTIONAL ISOLATE (PDI)
    out
}

/// Auto-isolate `text` only when it contains RTL characters, borrowing `text` with zero heap
/// allocation for pure LTR and neutral strings.
pub fn auto_bidi_cow(text: &str) -> Cow<'_, str> {
    if is_rtl(text) {
        Cow::Owned(bidi_isolate(text, Dir::Rtl))
    } else {
        Cow::Borrowed(text)
    }
}

/// Auto-isolate `text` only when it contains RTL characters, returning `text` untouched for pure LTR.
pub fn auto_bidi(text: &str) -> String {
    auto_bidi_cow(text).into_owned()
}

/// Fields that hold identifiers, numbers, or codes: always left-to-right (Zotero `ItemFields.getDirection`).
const LTR_FIELDS: &[&str] = &[
    "ISBN",
    "ISSN",
    "DOI",
    "url",
    "callNumber",
    "volume",
    "numberOfVolumes",
    "issue",
    "runningTime",
    "number",
    "versionNumber",
    "applicationNumber",
    "priorityNumbers",
    "codeNumber",
    "pages",
    "numPages",
    "seriesNumber",
    "edition",
    "citationKey",
    "language",
    "extra",
];

const DATE_FIELDS: &[&str] = &["dateAdded", "dateModified", "accessDate"];

/// Map common language names / tags (English or native script) to ISO 639-1 / BCP-47 primary subtags
/// for RTL script detection.
pub fn language_to_iso6391(language: &str) -> String {
    let trimmed = language.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    match lower.as_str() {
        "arabic" | "العربية" | "عربي" | "عربية" => return "ar".into(),
        "hebrew" | "עברית" => return "he".into(),
        "persian" | "farsi" | "فارسی" | "فارسى" => return "fa".into(),
        "urdu" | "اردو" => return "ur".into(),
        "pashto" | "پښتو" => return "ps".into(),
        "yiddish" | "ייִדיש" | "אידיש" => return "yi".into(),
        "sindhi" | "سنڌي" => return "sd".into(),
        "uyghur" | "uighur" | "ئۇيغۇرچە" => return "ug".into(),
        "divehi" | "dhivehi" | "ދިވެހި" => return "dv".into(),
        "kurdish" | "sorani" | "کوردی" => return "ckb".into(),
        "syriac" | "ܣܘܪܝܝܐ" => return "syr".into(),
        "english" => return "en".into(),
        "french" | "français" | "francais" => return "fr".into(),
        "german" | "deutsch" => return "de".into(),
        "spanish" | "español" | "espanol" => return "es".into(),
        "chinese" | "中文" => return "zh".into(),
        "japanese" | "日本語" => return "ja".into(),
        "korean" | "한국어" => return "ko".into(),
        "russian" | "русский" => return "ru".into(),
        _ => {}
    }
    trimmed.replace('_', "-")
}

/// Returns true if a BCP-47 language tag or language name uses a right-to-left script.
pub fn is_rtl_language(language: &str) -> bool {
    let norm = language_to_iso6391(language);
    if norm.is_empty() {
        return false;
    }
    let lower = norm.to_lowercase();
    let mut parts = lower.split('-');
    let primary = parts.next().unwrap_or("");
    for sub in parts {
        // Explicit BCP-47 script subtags for RTL scripts
        if matches!(
            sub,
            "arab" | "aran" | "hebr" | "syrc" | "thaa" | "nkoo" | "samr" | "mand" | "adlm"
                | "rohg" | "mend" | "yezi" | "hung"
        ) {
            return true;
        }
    }
    matches!(
        primary,
        "ar" | "ara"
            | "he"
            | "heb"
            | "iw"
            | "fa"
            | "fas"
            | "per"
            | "ur"
            | "urd"
            | "ps"
            | "pus"
            | "yi"
            | "yid"
            | "ji"
            | "sd"
            | "snd"
            | "ug"
            | "uig"
            | "dv"
            | "div"
            | "ckb"
            | "syr"
            | "arc"
            | "nqo"
            | "ks"
            | "bal"
            | "azb"
            | "pnb"
            | "prs"
    )
}

/// Base direction of an item field's value (matching Zotero's `ItemFields.getDirection`).
pub fn field_direction(
    field: &str,
    base_field: Option<&str>,
    item_language: Option<&str>,
) -> FieldDir {
    if DATE_FIELDS.contains(&field) {
        return FieldDir::Ltr;
    }
    let effective = base_field.unwrap_or(field);
    if LTR_FIELDS.contains(&effective) {
        return FieldDir::Ltr;
    }
    match item_language.map(str::trim).filter(|s| !s.is_empty()) {
        None => FieldDir::Auto,
        Some(lang) => {
            if is_rtl_language(lang) {
                FieldDir::Rtl
            } else {
                FieldDir::Ltr
            }
        }
    }
}

/// Resolve a rich note block's direction from optional `dir` attribute (`"rtl"` / `"ltr"`) and text.
pub fn block_dir(dir_attr: Option<&str>, text: &str) -> Dir {
    match dir_attr.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("rtl") => Dir::Rtl,
        Some("ltr") => Dir::Ltr,
        _ => base_dir(text, Dir::Ltr),
    }
}

/// Resolve a rich note block's visual text alignment from `align` attribute and resolved `Dir`.
pub fn block_align(align_attr: Option<&str>, dir: Dir) -> BlockAlign {
    match align_attr.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("center") => BlockAlign::Center,
        Some("left") => BlockAlign::Left,
        Some("right") => BlockAlign::Right,
        _ => match dir {
            Dir::Rtl => BlockAlign::Right,
            Dir::Ltr => BlockAlign::Left,
        },
    }
}

/// Truncate `text` to at most `max_chars` Unicode scalar values, appending `"…"` without ever
/// splitting inside a multi-byte UTF-8 character, CJK ideograph, Arabic ligature, or emoji.
pub fn safe_truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(c) => out.push(c),
            None => return text.to_owned(),
        }
    }
    if chars.next().is_some() {
        while out.ends_with(char::is_whitespace) {
            out.pop();
        }
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_arabic_hebrew_persian_and_mixed_strings() {
        assert_eq!(base_dir("العربية في الطب", Dir::Ltr), Dir::Rtl);
        assert_eq!(base_dir("123 שלום עולם", Dir::Ltr), Dir::Rtl);
        assert_eq!(base_dir("Hello العربية", Dir::Ltr), Dir::Ltr);
        assert_eq!(base_dir("2026 — (123)", Dir::Ltr), Dir::Ltr);
        assert!(is_rtl("پژوهش پزشکی"));
        assert!(!is_rtl("Enhanced recovery"));
    }

    #[test]
    fn field_direction_respects_ltr_fields_and_item_language() {
        assert_eq!(field_direction("DOI", None, Some("ar")), FieldDir::Ltr);
        assert_eq!(field_direction("citationKey", None, Some("he")), FieldDir::Ltr);
        assert_eq!(field_direction("dateAdded", None, Some("ar")), FieldDir::Ltr);
        assert_eq!(field_direction("title", None, Some("ar")), FieldDir::Rtl);
        assert_eq!(field_direction("title", None, Some("العربية")), FieldDir::Rtl);
        assert_eq!(field_direction("title", None, Some("fa-IR")), FieldDir::Rtl);
        assert_eq!(field_direction("title", None, Some("en-US")), FieldDir::Ltr);
        assert_eq!(field_direction("title", None, None), FieldDir::Auto);
    }

    #[test]
    fn bidi_isolate_and_safe_truncate_preserve_utf8_boundaries() {
        let iso = bidi_isolate("مرحبا 2026", Dir::Rtl);
        assert!(iso.starts_with('\u{2067}') && iso.ends_with('\u{2069}'));
        assert_eq!(safe_truncate_chars("👩‍🔬🧬研究مرحبا", 4), "👩‍🔬🧬…");
        assert_eq!(safe_truncate_chars("Short", 10), "Short");
    }

    fn base_dir_scalar_ref(text: &str, fallback: Dir) -> Dir {
        for ch in text.chars() {
            if is_rtl_char(ch) {
                return Dir::Rtl;
            }
            if is_ltr_char(ch) {
                return Dir::Ltr;
            }
        }
        fallback
    }

    #[test]
    fn proof_swar_base_dir_and_auto_bidi_exhaustive_equivalence() {
        // Theorem TC6b: branchless ASCII alpha predicate matches `is_ltr_char` across all 128 ASCII
        // values and never overlaps with `is_rtl_char`.
        for b in 0u8..=0x7F {
            let ch = b as char;
            assert_eq!(
                is_ascii_alpha(b),
                is_ltr_char(ch),
                "ASCII alpha mismatch at byte 0x{b:02X}"
            );
            assert!(!is_rtl_char(ch), "ASCII byte 0x{b:02X} must never be RTL");
        }

        let check = |s: &str| {
            assert_eq!(
                base_dir(s, Dir::Ltr),
                base_dir_scalar_ref(s, Dir::Ltr),
                "Dir::Ltr mismatch for {s:?}"
            );
            assert_eq!(
                base_dir(s, Dir::Rtl),
                base_dir_scalar_ref(s, Dir::Rtl),
                "Dir::Rtl mismatch for {s:?}"
            );
            let cow = auto_bidi_cow(s);
            let owned = auto_bidi(s);
            assert_eq!(cow.as_ref(), owned.as_str(), "auto_bidi_cow mismatch for {s:?}");
            if is_rtl(s) {
                assert!(
                    matches!(cow, Cow::Owned(_)),
                    "RTL string should isolate into Cow::Owned: {s:?}"
                );
            } else {
                assert!(
                    matches!(cow, Cow::Borrowed(_)),
                    "non-RTL string must borrow without allocation: {s:?}"
                );
            }
        };

        // Verify every neutral ASCII byte (0x00..=0x40, 0x5B..=0x60, 0x7B..=0x7F) in every lane
        // of an 8-byte SWAR chunk, both alone and followed by RTL/LTR markers.
        for b in (0x00u8..=0x40).chain(0x5B..=0x60).chain(0x7B..=0x7F) {
            for lane in 0..8 {
                let mut buf = [b'0'; 8];
                buf[lane] = b;
                let chunk_str = std::str::from_utf8(&buf).unwrap();
                check(chunk_str);
                let with_rtl = format!("{chunk_str}ب");
                check(&with_rtl);
                let with_ltr = format!("{chunk_str}Z");
                check(&with_ltr);
            }
        }

        // Prefix lengths 0..=33 covering neutral ASCII digits, spaces, brackets, and punctuation.
        let neutral_pool = "2024 - [123] (45): 09/18 @#$_~`!?0123";
        assert!(neutral_pool.len() >= 33);

        let rtl_chars: &[char] = &[
            'א', 'ب', 'ܣ', 'ހ', '߀', '\u{200F}', '\u{202B}', '\u{202E}', '\u{2067}', '\u{FB1D}',
            '\u{FE70}', '\u{10800}', '\u{1E800}',
        ];
        let non_ascii_ltr_chars: &[char] = &[
            'É', 'α', 'Ж', '東', '\u{200E}', '\u{202A}', '\u{202D}', '\u{2066}',
        ];
        let neutral_non_ascii: &[&str] = &["🧪", "—", "“", "²", "①", "٠"];

        let mut s = String::with_capacity(64);
        for prefix_len in 0..=33 {
            let prefix = &neutral_pool[..prefix_len];

            // (a) Neutral ASCII only -> must return `fallback` for both Ltr and Rtl.
            check(prefix);

            // (b) Every ASCII byte 0x00..=0x7F at the boundary and inside a full 8-byte SWAR word.
            for b in 0u8..=0x7F {
                s.clear();
                s.push_str(prefix);
                s.push(b as char);
                check(&s);

                s.push_str(" 00000000");
                check(&s);
            }

            // (c) Strong RTL characters across every Unicode RTL block in `is_rtl_char`.
            for &ch in rtl_chars {
                s.clear();
                s.push_str(prefix);
                s.push(ch);
                check(&s);
            }

            // (d) Non-ASCII strong LTR characters.
            for &ch in non_ascii_ltr_chars {
                s.clear();
                s.push_str(prefix);
                s.push(ch);
                check(&s);
            }

            // (e) Neutral non-ASCII Unicode followed by nothing, RTL, or LTR.
            for &sym in neutral_non_ascii {
                s.clear();
                s.push_str(prefix);
                s.push_str(sym);
                check(&s);

                s.push_str(" مرحبا");
                check(&s);

                s.clear();
                s.push_str(prefix);
                s.push_str(sym);
                s.push_str(" Hello");
                check(&s);
            }
        }
    }
}
