//! BCP-47 locale normalisation, fallback chain resolution, OS preferred language detection,
//! and locale-specific font fallback families.

/// Canonical built-in English tag.
pub const ENGLISH_LOCALE: &str = "en";

/// Normalise a BCP-47 or POSIX locale tag (`zh_CN.UTF-8` -> `zh-Hans-CN`, `en_US` -> `en-US`,
/// `iw` -> `he`). Returns `None` for empty, `"C"`, `"POSIX"`, or malformed tags.
pub fn normalize_locale_tag(raw: &str) -> Option<String> {
    let trimmed = raw.split(['.', '@']).next().unwrap_or("").trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("c")
        || trimmed.eq_ignore_ascii_case("posix")
    {
        return None;
    }

    let replaced = trimmed.replace('_', "-");
    let parts: Vec<&str> = replaced.split('-').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }

    let raw_lang = parts[0];
    if !(2..=8).contains(&raw_lang.len()) || !raw_lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut lang = raw_lang.to_ascii_lowercase();
    if lang == "iw" {
        lang = "he".to_owned();
    } else if lang == "in" {
        lang = "id".to_owned();
    }

    let mut script: Option<String> = None;
    let mut region: Option<String> = None;
    let mut variants: Vec<String> = Vec::new();

    for &sub in &parts[1..] {
        if !(1..=8).contains(&sub.len()) || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        if script.is_none()
            && region.is_none()
            && sub.len() == 4
            && sub.bytes().all(|b| b.is_ascii_alphabetic())
        {
            let mut s = String::with_capacity(4);
            for (idx, b) in sub.bytes().enumerate() {
                s.push(if idx == 0 {
                    b.to_ascii_uppercase() as char
                } else {
                    b.to_ascii_lowercase() as char
                });
            }
            script = Some(s);
        } else if region.is_none()
            && ((sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()))
                || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit())))
        {
            region = Some(sub.to_ascii_uppercase());
        } else {
            variants.push(sub.to_ascii_lowercase());
        }
    }

    // Add likely script for Chinese so `zh-CN` / `zh-SG` -> `zh-Hans-CN` and `zh-TW` / `zh-HK` -> `zh-Hant-TW`.
    if lang == "zh" && script.is_none() {
        script = match region.as_deref() {
            Some("TW" | "HK" | "MO") => Some("Hant".to_owned()),
            Some("CN" | "SG" | "MY") => Some("Hans".to_owned()),
            _ => None,
        };
    }

    let mut out = lang;
    if let Some(sc) = script {
        out.push('-');
        out.push_str(&sc);
    }
    if let Some(reg) = region {
        out.push('-');
        out.push_str(&reg);
    }
    for v in variants {
        out.push('-');
        out.push_str(&v);
    }
    Some(out)
}

/// Returns the ordered fallback chain for a single locale tag, from most specific to `"en"`.
///
/// Examples:
/// - `"zh-Hans-CN"` -> `["zh-Hans-CN", "zh-Hans", "zh", "en"]`
/// - `"zh-CN"` -> `["zh-Hans-CN", "zh-Hans", "zh", "en"]`
/// - `"ar-EG"` -> `["ar-EG", "ar", "en"]`
/// - `"en-US"` -> `["en-US", "en"]`
pub fn fallback_chain(tag: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let Some(norm) = normalize_locale_tag(tag) else {
        chain.push(ENGLISH_LOCALE.to_owned());
        return chain;
    };

    let mut cur = norm.as_str();
    loop {
        if !chain.iter().any(|existing: &String| existing.eq_ignore_ascii_case(cur)) {
            chain.push(cur.to_owned());
        }
        match cur.rfind('-') {
            Some(pos) => cur = &cur[..pos],
            None => break,
        }
    }

    // Bare `zh` prefers `zh-Hans` if a pack exists for it before falling back to `en`.
    if norm.eq_ignore_ascii_case("zh")
        && !chain.iter().any(|s| s.eq_ignore_ascii_case("zh-Hans"))
    {
        chain.push("zh-Hans".to_owned());
    }

    if !chain.iter().any(|s| s.eq_ignore_ascii_case(ENGLISH_LOCALE)) {
        chain.push(ENGLISH_LOCALE.to_owned());
    }
    chain
}

/// Given an ordered list of preferred languages (e.g. from OS preferences) and the list of
/// available installed locale tags (always implicitly including `"en"`), return the best match.
///
/// Walks the preferred list in order so `["fr-FR", "zh-CN", "en-US"]` with installed
/// `["en", "zh-Hans", "ar"]` selects `"zh-Hans"` rather than stopping at the first unsupported
/// language and prematurely dropping to English.
pub fn resolve_preferred_locale<S: AsRef<str>, A: AsRef<str>>(
    preferred: &[S],
    available: &[A],
) -> String {
    for pref in preferred {
        let Some(norm) = normalize_locale_tag(pref.as_ref()) else {
            continue;
        };
        let chain = fallback_chain(&norm);
        // Check every non-English candidate in this preference's chain first; only accept English
        // here if the user explicitly prefers English ahead of a later installed language.
        let pref_is_english = norm.eq_ignore_ascii_case("en")
            || norm
                .get(..3)
                .is_some_and(|p| p.eq_ignore_ascii_case("en-"));

        for candidate in &chain {
            if candidate.eq_ignore_ascii_case(ENGLISH_LOCALE) && !pref_is_english {
                break;
            }
            if candidate.eq_ignore_ascii_case(ENGLISH_LOCALE) {
                return ENGLISH_LOCALE.to_owned();
            }
            if let Some(matched) = available
                .iter()
                .find(|avail| avail.as_ref().eq_ignore_ascii_case(candidate))
            {
                return matched.as_ref().to_owned();
            }
        }
    }
    ENGLISH_LOCALE.to_owned()
}

/// Returns whether `tag` is a known right-to-left language/script tag.
pub fn is_rtl_tag(tag: &str) -> bool {
    let norm = normalize_locale_tag(tag).unwrap_or_else(|| tag.to_owned());
    if norm.eq_ignore_ascii_case("qps-rtl") {
        return true;
    }
    let lower = norm.to_ascii_lowercase();
    let mut parts = lower.split('-');
    let primary = parts.next().unwrap_or("");
    for sub in parts {
        if matches!(
            sub,
            "arab" | "aran" | "hebr" | "syrc" | "thaa" | "nkoo" | "samr" | "mand" | "adlm"
                | "rohg"
        ) {
            return true;
        }
    }
    matches!(
        primary,
        "ar" | "he" | "fa" | "ur" | "ps" | "yi" | "sd" | "ug" | "dv" | "ckb" | "syr" | "nqo"
    )
}

/// Platform-appropriate system font fallbacks for the active UI locale.
///
/// Returns an empty slice for English (`en`) and Latin locales so English users take the
/// exact unmodified GPUI font resolution path. For CJK locales, picks the right Han variant
/// (`zh-Hans`, `zh-Hant`, `ja`, `ko`) using operating system fonts without bundling any CJK TTF.
/// On `wasm32`, returns CSS font names used by `gpui_platform_web`'s Canvas 2D CJK fallback.
pub fn fallback_font_families(locale: &str) -> &'static [&'static str] {
    let norm = normalize_locale_tag(locale).unwrap_or_default();
    let lower = norm.to_ascii_lowercase();

    if lower.starts_with("zh-hant")
        || lower.starts_with("zh-tw")
        || lower.starts_with("zh-hk")
        || lower.starts_with("zh-mo")
    {
        #[cfg(target_arch = "wasm32")]
        return &[
            "PingFang TC",
            "Microsoft JhengHei UI",
            "Noto Sans CJK TC",
            "sans-serif",
        ];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
        return &["Microsoft JhengHei UI", "Microsoft JhengHei", "PMingLiU"];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        return &["PingFang TC", "Hiragino Sans CNS", "Heiti TC"];
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(target_os = "windows"),
            not(target_os = "macos")
        ))]
        return &[
            "Noto Sans CJK TC",
            "Noto Sans CJK HK",
            "Source Han Sans TC",
            "Droid Sans Fallback",
        ];
    }

    if lower == "zh" || lower.starts_with("zh-") {
        #[cfg(target_arch = "wasm32")]
        return &[
            "PingFang SC",
            "Microsoft YaHei UI",
            "Noto Sans CJK SC",
            "sans-serif",
        ];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
        return &["Microsoft YaHei UI", "Microsoft YaHei", "DengXian", "SimHei"];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        return &["PingFang SC", "Hiragino Sans GB", "Heiti SC"];
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(target_os = "windows"),
            not(target_os = "macos")
        ))]
        return &[
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
            "Droid Sans Fallback",
        ];
    }

    if lower == "ja" || lower.starts_with("ja-") {
        #[cfg(target_arch = "wasm32")]
        return &[
            "Hiragino Sans",
            "Yu Gothic UI",
            "Noto Sans CJK JP",
            "sans-serif",
        ];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
        return &["Yu Gothic UI", "Meiryo UI", "Meiryo"];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        return &["Hiragino Sans", "Hiragino Kaku Gothic ProN"];
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(target_os = "windows"),
            not(target_os = "macos")
        ))]
        return &["Noto Sans CJK JP", "Source Han Sans JP", "IPAGothic"];
    }

    if lower == "ko" || lower.starts_with("ko-") {
        #[cfg(target_arch = "wasm32")]
        return &[
            "Apple SD Gothic Neo",
            "Malgun Gothic",
            "Noto Sans CJK KR",
            "sans-serif",
        ];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
        return &["Malgun Gothic"];
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        return &["Apple SD Gothic Neo"];
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(target_os = "windows"),
            not(target_os = "macos")
        ))]
        return &["Noto Sans CJK KR", "Source Han Sans KR", "NanumGothic"];
    }

    if lower == "ar" || lower.starts_with("ar-") || lower == "fa" || lower.starts_with("fa-")
        || lower == "ur" || lower.starts_with("ur-")
    {
        return &["Noto Sans Arabic"];
    }

    if lower == "he" || lower.starts_with("he-") || lower == "yi" || lower.starts_with("yi-") {
        return &["Noto Sans Hebrew"];
    }

    &[]
}

/// Detect the operating system or browser's ordered list of preferred UI languages.
///
/// Respects `ZN_LOCALE` (colon- or comma-separated) if set, which also allows manual testing.
pub fn detect_os_languages() -> Vec<String> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(override_val) = std::env::var("ZN_LOCALE") {
        let tags: Vec<String> = override_val
            .split([':', ','])
            .filter_map(normalize_locale_tag)
            .collect();
        if !tags.is_empty() {
            return tags;
        }
    }

    detect_platform_languages()
}

#[cfg(target_arch = "wasm32")]
fn detect_platform_languages() -> Vec<String> {
    let mut out = Vec::new();
    let Some(win) = web_sys::window() else {
        return out;
    };
    let nav = win.navigator();
    let langs = nav.languages();
    for idx in 0..langs.length() {
        if let Some(tag) = langs.get(idx).as_string().and_then(|s| normalize_locale_tag(&s)) {
            if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&tag)) {
                out.push(tag);
            }
        }
    }
    if out.is_empty() {
        if let Some(tag) = nav.language().and_then(|s| normalize_locale_tag(&s)) {
            out.push(tag);
        }
    }
    out
}

#[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
fn detect_platform_languages() -> Vec<String> {
    const MUI_LANGUAGE_NAME: u32 = 0x8;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            dw_flags: u32,
            pul_num_languages: *mut u32,
            pwsz_languages_buffer: *mut u16,
            pcch_languages_buffer: *mut u32,
        ) -> i32;
    }

    let mut num_langs: u32 = 0;
    let mut buf_len: u32 = 0;
    // SAFETY: Querying required buffer length with a null output buffer per Win32 docs.
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            std::ptr::null_mut(),
            &mut buf_len,
        )
    };
    if ok == 0 || buf_len == 0 || buf_len > 65_536 {
        return Vec::new();
    }

    let mut buf = vec![0u16; buf_len as usize];
    // SAFETY: `buf` is allocated with `buf_len` UTF-16 code units as returned above.
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            buf.as_mut_ptr(),
            &mut buf_len,
        )
    };
    if ok == 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    for slice in buf.split(|&c| c == 0) {
        if slice.is_empty() {
            break;
        }
        let raw = String::from_utf16_lossy(slice);
        if let Some(tag) = normalize_locale_tag(&raw) {
            if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&tag)) {
                out.push(tag);
            }
        }
    }
    out
}

#[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
fn detect_platform_languages() -> Vec<String> {
    use std::ffi::{CStr, c_char, c_void};

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> *const c_void;
        fn CFArrayGetCount(the_array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *const c_void;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    let mut out = Vec::new();
    // SAFETY: `CFLocaleCopyPreferredLanguages` returns an owned `CFArrayRef` of `CFStringRef`
    // (or null on failure), released below with `CFRelease`.
    unsafe {
        let arr = CFLocaleCopyPreferredLanguages();
        if arr.is_null() {
            return out;
        }
        let count = CFArrayGetCount(arr).clamp(0, 64);
        let mut cbuf = [0 as c_char; 128];
        for i in 0..count {
            let cf_str = CFArrayGetValueAtIndex(arr, i);
            if cf_str.is_null() {
                continue;
            }
            if CFStringGetCString(
                cf_str,
                cbuf.as_mut_ptr(),
                cbuf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            ) != 0
            {
                if let Ok(raw) = CStr::from_ptr(cbuf.as_ptr()).to_str() {
                    if let Some(tag) = normalize_locale_tag(raw) {
                        if !out
                            .iter()
                            .any(|existing: &String| existing.eq_ignore_ascii_case(&tag))
                        {
                            out.push(tag);
                        }
                    }
                }
            }
        }
        CFRelease(arr);
    }
    out
}

#[cfg(all(
    not(target_arch = "wasm32"),
    not(target_os = "windows"),
    not(target_os = "macos")
))]
fn detect_platform_languages() -> Vec<String> {
    parse_unix_locale_env(
        std::env::var("LANGUAGE").ok().as_deref(),
        std::env::var("LC_ALL").ok().as_deref(),
        std::env::var("LC_MESSAGES").ok().as_deref(),
        std::env::var("LANG").ok().as_deref(),
    )
}

/// Pure helper for parsing POSIX/GNU locale environment variables in priority order.
pub fn parse_unix_locale_env(
    language: Option<&str>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |raw: &str| {
        if let Some(tag) = normalize_locale_tag(raw) {
            if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&tag)) {
                out.push(tag);
            }
        }
    };

    if let Some(list) = language {
        for entry in list.split(':') {
            push_unique(entry);
        }
    }
    for single in [lc_all, lc_messages, lang].into_iter().flatten() {
        push_unique(single);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_bcp47_and_posix_tags() {
        assert_eq!(normalize_locale_tag("zh_CN.UTF-8").as_deref(), Some("zh-Hans-CN"));
        assert_eq!(normalize_locale_tag("zh-TW").as_deref(), Some("zh-Hant-TW"));
        assert_eq!(normalize_locale_tag("zh-Hans").as_deref(), Some("zh-Hans"));
        assert_eq!(normalize_locale_tag("ar_EG.UTF-8").as_deref(), Some("ar-EG"));
        assert_eq!(normalize_locale_tag("iw_IL").as_deref(), Some("he-IL"));
        assert_eq!(normalize_locale_tag("C.UTF-8"), None);
        assert_eq!(normalize_locale_tag("POSIX"), None);
        assert_eq!(normalize_locale_tag(""), None);
    }

    #[test]
    fn fallback_chain_handles_script_and_region() {
        assert_eq!(
            fallback_chain("zh-Hans-CN"),
            vec!["zh-Hans-CN", "zh-Hans", "zh", "en"]
        );
        assert_eq!(
            fallback_chain("zh-CN"),
            vec!["zh-Hans-CN", "zh-Hans", "zh", "en"]
        );
        assert_eq!(fallback_chain("ar-SA"), vec!["ar-SA", "ar", "en"]);
        assert_eq!(fallback_chain("en-GB"), vec!["en-GB", "en"]);
    }

    #[test]
    fn resolves_ordered_preference_list() {
        let installed = ["en", "zh-Hans", "ar"];
        // Skips unsupported French and picks second preference Chinese.
        assert_eq!(
            resolve_preferred_locale(&["fr-FR", "zh-CN", "en-US"], &installed),
            "zh-Hans"
        );
        // Respects explicit English preference ahead of Arabic.
        assert_eq!(
            resolve_preferred_locale(&["en-GB", "ar-EG"], &installed),
            "en"
        );
        // Matches Arabic regional variant.
        assert_eq!(
            resolve_preferred_locale(&["ar-SA", "en-US"], &installed),
            "ar"
        );
        // Falls back to English when nothing matches.
        assert_eq!(
            resolve_preferred_locale(&["de-DE", "es-ES"], &installed),
            "en"
        );
    }

    #[test]
    fn parses_unix_language_priority_list() {
        let langs = parse_unix_locale_env(
            Some("fr_FR:ar_EG:en_US"),
            None,
            Some("zh_CN.UTF-8"),
            Some("C.UTF-8"),
        );
        assert_eq!(langs, vec!["fr-FR", "ar-EG", "en-US", "zh-Hans-CN"]);
    }

    #[test]
    fn font_fallbacks_pick_distinct_han_variants() {
        assert!(fallback_font_families("en").is_empty());
        assert_ne!(
            fallback_font_families("zh-Hans"),
            fallback_font_families("zh-Hant")
        );
        assert_ne!(
            fallback_font_families("zh-Hans"),
            fallback_font_families("ja")
        );
        assert_ne!(
            fallback_font_families("zh-Hans"),
            fallback_font_families("ko")
        );
        assert!(!fallback_font_families("ar").is_empty());
    }
}
