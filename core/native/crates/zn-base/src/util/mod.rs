pub mod base64;
pub mod library_location;
pub mod netguard;
pub mod os_open;
pub mod platform_dirs;
pub mod safe_path;
pub mod sha256;
pub mod taskpane_cors;
pub mod venue;
pub mod version;
pub mod visible_text;

/// ECMAScript `\s` whitespace predicate.
#[inline]
pub fn is_js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}' | '\u{000A}' | '\u{000B}' | '\u{000C}' | '\u{000D}' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

/// ECMAScript `String.prototype.trim()`
#[inline]
pub fn js_trim(s: &str) -> &str { s.trim_matches(is_js_whitespace) }

/// Formats epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ` (matching `new Date().toISOString().replace(/\.\d{3}Z$/, "Z")`).
pub fn format_iso_utc(ms: i64) -> String {
    let total_secs = ms.div_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}
