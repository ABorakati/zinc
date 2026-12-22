pub mod base64;
pub mod library_location;
pub mod netguard;
pub mod os_open;
pub mod platform_dirs;
pub mod sha256;
pub mod taskpane_cors;
pub mod venue;
pub mod version;

/// ECMAScript `\s` whitespace predicate.
#[inline]
pub fn is_js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}' | '\u{000A}' | '\u{000B}' | '\u{000C}' | '\u{000D}' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

/// ECMAScript `String.prototype.trim()`
#[inline]
pub fn js_trim(s: &str) -> &str { s.trim_matches(is_js_whitespace) }

