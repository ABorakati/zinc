//! HTML-to-plain-text extraction for full-text indexing and search.
//!
//! Mirrors `stripHtml` in `core/src/search.ts` and the post-strip cleanup in
//! `core/src/extract/index.ts`.

/// Decode a numeric code point, falling back to U+FFFD for out-of-range or
/// surrogate values (matching `codePointChar` in `core/src/entity.ts`, with
/// U+FFFD for UTF-16 surrogates which cannot be represented in UTF-8).
#[inline]
fn code_point_char(n: u32) -> char {
    char::from_u32(n).unwrap_or('\u{FFFD}')
}

#[inline]
fn is_js_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

/// Strip `<script>...</script>` and `<style>...</style>` blocks (case-insensitive),
/// replacing each matched block with a single ASCII space.
///
/// Mirrors `.replace(/<(script|style)[\s\S]*?<\/\1>/gi, " ")`.
fn strip_script_and_style(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut last = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &bytes[i + 1..];
        let close_tag: &[u8] = if rest.len() >= 6 && rest[..6].eq_ignore_ascii_case(b"script") {
            b"</script>"
        } else if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"style") {
            b"</style>"
        } else {
            i += 1;
            continue;
        };

        let search_start = i + 1 + (close_tag.len() - 3);
        let mut found = None;
        if search_start + close_tag.len() <= bytes.len() {
            let mut j = search_start;
            while j + close_tag.len() <= bytes.len() {
                if bytes[j] == b'<'
                    && bytes[j + 1] == b'/'
                    && bytes[j..j + close_tag.len()].eq_ignore_ascii_case(close_tag)
                {
                    found = Some(j + close_tag.len());
                    break;
                }
                j += 1;
            }
        }

        if let Some(end) = found {
            out.push_str(&html[last..i]);
            out.push(' ');
            last = end;
            i = end;
        } else {
            i += 1;
        }
    }

    if last == 0 {
        return html.to_owned();
    }
    out.push_str(&html[last..]);
    out
}

/// Strip all `<[^>]*>` tags, replacing each tag with a single ASCII space.
fn strip_tags(s: &str) -> String {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'<') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>') {
            let end = i + 1 + rel_end + 1;
            out.push_str(&s[last..i]);
            out.push(' ');
            last = end;
            i = end;
        } else {
            break;
        }
    }
    if last == 0 {
        return s.to_owned();
    }
    out.push_str(&s[last..]);
    out
}

/// Decode `&nbsp;`, `&lt;`, `&gt;`, `&quot;`, and `&#(\d+);` in a single pass,
/// leaving `&amp;` for a subsequent pass to preserve exact JS replacement order
/// (so `&amp;lt;` becomes `&lt;`, while `&#38;amp;` becomes `&`).
fn decode_non_amp_entities(s: &str) -> (String, bool) {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'&') {
        return (s.to_owned(), false);
    }
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    let mut i = 0usize;
    let mut saw_amp = false;

    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        let rest = &bytes[i..];
        if rest.starts_with(b"&nbsp;") {
            out.push_str(&s[last..i]);
            out.push(' ');
            i += 6;
            last = i;
        } else if rest.starts_with(b"&lt;") {
            out.push_str(&s[last..i]);
            out.push('<');
            i += 4;
            last = i;
        } else if rest.starts_with(b"&gt;") {
            out.push_str(&s[last..i]);
            out.push('>');
            i += 4;
            last = i;
        } else if rest.starts_with(b"&quot;") {
            out.push_str(&s[last..i]);
            out.push('"');
            i += 6;
            last = i;
        } else if rest.starts_with(b"&#") {
            let mut j = 2usize;
            while j < rest.len() && rest[j].is_ascii_digit() {
                j += 1;
            }
            if j > 2 && j < rest.len() && rest[j] == b';' {
                out.push_str(&s[last..i]);
                let digits = &s[i + 2..i + j];
                let cp = digits
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n <= 0x10_FFFF)
                    .map(code_point_char)
                    .unwrap_or('\u{FFFD}');
                if cp == '&' {
                    saw_amp = true;
                }
                out.push(cp);
                i += j + 1;
                last = i;
            } else {
                saw_amp = true;
                i += 1;
            }
        } else {
            saw_amp = true;
            i += 1;
        }
    }

    if last == 0 {
        return (s.to_owned(), saw_amp);
    }
    out.push_str(&s[last..]);
    (out, saw_amp)
}

/// Replace `&amp;` with `&` and collapse all JS whitespace (`\s+`) to single ASCII
/// spaces, trimming leading and trailing whitespace.
fn decode_amp_and_collapse_ws(s: &str, may_have_amp: bool) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut in_ws = true; // skip leading whitespace
    let mut i = 0usize;

    while i < bytes.len() {
        if may_have_amp && bytes[i] == b'&' && bytes[i..].starts_with(b"&amp;") {
            out.push('&');
            in_ws = false;
            i += 5;
            continue;
        }

        let b = bytes[i];
        if b < 0x80 {
            let ch = b as char;
            if ch.is_ascii_whitespace() {
                if !in_ws {
                    out.push(' ');
                    in_ws = true;
                }
            } else {
                out.push(ch);
                in_ws = false;
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next().unwrap();
            if is_js_ws(ch) {
                if !in_ws {
                    out.push(' ');
                    in_ws = true;
                }
            } else {
                out.push(ch);
                in_ws = false;
            }
            i += ch.len_utf8();
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Strip HTML markup and decode basic entities to normalized plain text.
///
/// Exact Rust port of `stripHtml` in `core/src/search.ts`.
pub fn strip_html(html: &str) -> String {
    if html.is_empty() {
        return String::new();
    }
    let no_scripts = strip_script_and_style(html);
    let no_tags = strip_tags(&no_scripts);
    let (decoded, may_have_amp) = decode_non_amp_entities(&no_tags);
    decode_amp_and_collapse_ws(&decoded, may_have_amp)
}

/// Extract plain text from an HTML attachment for full-text indexing.
///
/// Mirrors `stripHtml` followed by the NUL-byte removal and trimming in
/// `core/src/extract/index.ts`, with an optional `max_chars` cap (counted in
/// Unicode scalar values).
pub fn extract_html_text(html: &str, max_chars: Option<usize>) -> String {
    let mut text = strip_html(html);
    if text.contains('\0') {
        text.retain(|c| c != '\0');
        text = text.trim().to_owned();
    }
    if let Some(limit) = max_chars {
        if let Some((byte_idx, _)) = text.char_indices().nth(limit) {
            text.truncate(byte_idx);
        }
    }
    text
}

/// JSON wrapper for `extract_html_text`, returning `{"text":...,"chars":...}`.
pub fn extract_html_text_json(html: &str, max_chars: Option<usize>) -> String {
    let text = extract_html_text(html, max_chars);
    let chars = text.chars().count();
    serde_json::json!({
        "text": text,
        "chars": chars,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_matches_search_test_cases() {
        assert_eq!(strip_html("<p>a&nbsp;<b>b</b> &amp; c</p>"), "a b & c");
        assert_eq!(
            strip_html("<html><head><style>p{}</style></head><body><p>Axolotl <b>regeneration</b> study</p></body></html>"),
            "Axolotl regeneration study"
        );
    }

    #[test]
    fn strips_script_and_style_case_insensitively() {
        assert_eq!(
            strip_html("Hello <SCRIPT type=\"text/javascript\">alert('x');</script> <Style>body { color: red; }</STYLE> World"),
            "Hello World"
        );
        // Mismatched closing tag must not close <script> early
        assert_eq!(
            strip_html("A <script>x</style>y</script> B"),
            "A B"
        );
        // Unclosed <script> still lets <[^>]*> strip the opening tag
        assert_eq!(
            strip_html("A <script>unclosed <style>gone</style> end"),
            "A unclosed end"
        );
    }

    #[test]
    fn decodes_entities_in_exact_ts_order() {
        // &amp; is decoded after &lt;/&gt;/&quot;/&#...; so &amp;lt; stays &lt;
        assert_eq!(strip_html("&amp;lt;b&amp;gt;"), "&lt;b&gt;");
        assert_eq!(strip_html("&lt;b&gt; &quot;hi&quot; &amp;"), "<b> \"hi\" &");
        // Numeric entities decoded before &amp;
        assert_eq!(strip_html("&#65;&#66; &#x41; &#38;amp;"), "AB &#x41; &");
        assert_eq!(strip_html("&#38;&#97;mp;"), "&");
        // Invalid / out-of-range numeric entities -> U+FFFD
        assert_eq!(strip_html("&#99999999;"), "\u{FFFD}");
        assert_eq!(strip_html("&#55296;"), "\u{FFFD}");
        assert_eq!(strip_html("&#;"), "&#;");
    }

    #[test]
    fn collapses_unicode_and_bom_whitespace() {
        assert_eq!(
            strip_html("\u{FEFF}  <p>foo</p>\n\t\u{00A0}bar \u{2003} baz  "),
            "foo bar baz"
        );
        assert_eq!(strip_html("   \t\n  "), "");
        assert_eq!(strip_html(""), "");
    }

    #[test]
    fn unclosed_angle_bracket_and_utf8_safety() {
        assert_eq!(strip_html("a < b & c"), "a < b & c");
        assert_eq!(strip_html("a < b & c > d"), "a d");
        assert_eq!(strip_html("café <br> naïve &amp; résumé — 日本語"), "café naïve & résumé — 日本語");
        assert_eq!(strip_html("<p title=\"日本語\">漢字</p>"), "漢字");
    }

    #[test]
    fn extract_html_text_removes_nul_and_truncates_safely() {
        assert_eq!(extract_html_text("<p>a&#0;b\0c</p>", None), "abc");
        assert_eq!(extract_html_text("<p>café 日本語</p>", Some(6)), "café 日");
        assert_eq!(extract_html_text("<p>hi</p>", Some(0)), "");
        assert_eq!(extract_html_text("<p>hi</p>", Some(100)), "hi");
    }

    #[test]
    fn extract_html_text_json_serializes_cleanly() {
        let json = extract_html_text_json("<p>Hello <b>world</b></p>", None);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["text"], "Hello world");
        assert_eq!(v["chars"], 11);
    }
}
