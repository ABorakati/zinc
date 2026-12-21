// SPDX-License-Identifier: Apache-2.0
// Clean-room HTML web-snapshot charset decoder, lexical HTML/XHTML tokenizer,
// CSS sanitizer, and hardened HTML sanitizer (zero external regex/HTML crates).

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};

/// Default strict Content-Security-Policy injected into sanitized web snapshots.
pub const SNAPSHOT_CSP: &str = "default-src 'none'; img-src data: blob: https: http:; style-src 'unsafe-inline' data: blob:; font-src data: blob:;";

/// A parsed HTML/XHTML start-tag attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlAttribute {
    pub name: String,
    pub value: String,
    pub has_value: bool,
}

/// Lexical token emitted by [`tokenize_html`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlToken {
    Text(String),
    Comment(String),
    Doctype(String),
    Cdata(String),
    Pi(String),
    StartTag {
        name: String,
        lower_name: String,
        attrs: Vec<HtmlAttribute>,
        self_closing: bool,
        raw: String,
    },
    EndTag {
        name: String,
        lower_name: String,
        raw: String,
    },
}

/// Result of decoding raw web-snapshot bytes into UTF-8 text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecodedSnapshot {
    pub html: String,
    pub charset: String,
}

/// Options controlling [`sanitize_snapshot_html`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotSanitizeOptions {
    /// Override the default strict [`SNAPSHOT_CSP`] injected into `<head>`.
    pub csp: Option<String>,
    /// Optional extra CSS injected at the end of `<head>` (e.g. reader theme overrides).
    pub extra_css: Option<String>,
}

/// Sanitized snapshot HTML along with extracted metadata and security counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSanitizeResult {
    pub html: String,
    pub title: Option<String>,
    pub canonical_url: Option<String>,
    pub stripped_scripts: usize,
    pub stripped_handlers: usize,
    pub blocked_urls: usize,
}

fn is_raw_text_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title" | "xmp")
}

/// Elements dropped along with their entire subtree.
pub(crate) fn is_drop_subtree_tag(tag: &str) -> bool {
    matches!(tag, "script" | "iframe" | "frameset" | "object" | "applet")
}

/// Standalone void/container tags dropped without dropping following siblings.
pub(crate) fn is_drop_tag_only(tag: &str) -> bool {
    matches!(tag, "base" | "embed" | "frame")
}

fn is_url_attr(attr: &str) -> bool {
    matches!(
        attr,
        "href"
            | "src"
            | "xlink:href"
            | "action"
            | "formaction"
            | "poster"
            | "data"
            | "background"
            | "cite"
    )
}

fn is_nav_url_tag(tag: &str) -> bool {
    matches!(tag, "a" | "area" | "form" | "button" | "input")
}

pub(crate) fn is_event_handler_attr(lower_attr: &str) -> bool {
    let bytes = lower_attr.as_bytes();
    bytes.len() >= 2
        && bytes[0] == b'o'
        && bytes[1] == b'n'
        && bytes[2..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'_' | b'.')
}

fn is_html_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn lookup_core_named_entity(lower_name: &str) -> Option<&'static str> {
    match lower_name {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "nbsp" => Some("\u{00a0}"),
        "colon" => Some(":"),
        "tab" => Some("\t"),
        "newline" => Some("\n"),
        _ => None,
    }
}

fn lookup_semicolon_named_entity(lower_name: &str) -> Option<&'static str> {
    match lower_name {
        "mdash" => Some("\u{2014}"),
        "ndash" => Some("\u{2013}"),
        "hellip" => Some("\u{2026}"),
        "lsquo" => Some("\u{2018}"),
        "rsquo" => Some("\u{2019}"),
        "ldquo" => Some("\u{201c}"),
        "rdquo" => Some("\u{201d}"),
        "copy" => Some("\u{00a9}"),
        "reg" => Some("\u{00ae}"),
        "trade" => Some("\u{2122}"),
        _ => None,
    }
}

/// Decodes common HTML/XML named and numeric character references (including
/// entity-obfuscated numeric/core sequences without trailing semicolons).
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        if bytes[i] == b'&' {
            let start = i;
            let mut j = i + 1;
            if j < len && bytes[j] == b'#' {
                j += 1;
                let (radix, digit_start) = if j < len && (bytes[j] == b'x' || bytes[j] == b'X') {
                    j += 1;
                    (16u32, j)
                } else {
                    (10u32, j)
                };
                while j < len
                    && ((radix == 16 && bytes[j].is_ascii_hexdigit())
                        || (radix == 10 && bytes[j].is_ascii_digit()))
                {
                    j += 1;
                }
                if j > digit_start {
                    let digits = &input[digit_start..j];
                    let end = if j < len && bytes[j] == b';' { j + 1 } else { j };
                    if let Ok(code) = u32::from_str_radix(digits, radix)
                        && let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                            i = end;
                            continue;
                        }
                }
            } else if j < len && bytes[j].is_ascii_alphabetic() {
                let name_start = j;
                while j < len && bytes[j].is_ascii_alphanumeric() {
                    j += 1;
                }
                let has_semi = j < len && bytes[j] == b';';
                let end = if has_semi { j + 1 } else { j };
                if j > name_start + 1 {
                    let lower = input[name_start..j].to_ascii_lowercase();
                    if let Some(decoded) = lookup_core_named_entity(&lower)
                        .or_else(|| has_semi.then(|| lookup_semicolon_named_entity(&lower)).flatten())
                    {
                        out.push_str(decoded);
                        i = end;
                        continue;
                    }
                }
            }
            out.push('&');
            i = start + 1;
            continue;
        }

        // Copy UTF-8 chunk up to next '&' (both start and end are guaranteed char boundaries).
        let next_amp = bytes[i..]
            .iter()
            .position(|&b| b == b'&')
            .map(|rel| i + rel)
            .unwrap_or(len);
        out.push_str(&input[i..next_amp]);
        i = next_amp;
    }

    out
}

/// Escapes text for safe inclusion inside a double-quoted HTML attribute value.
pub fn escape_html_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes text for safe inclusion inside HTML text nodes.
pub fn escape_html_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Copies a text token into sanitized HTML. A `<` in it is literal text, but dropping the
/// token next to it (a comment, a `<base>`) would join it to what follows and start a tag.
pub(crate) fn push_text(out: &mut String, text: &str) {
    for (i, piece) in text.split('<').enumerate() {
        if i > 0 {
            out.push_str("&lt;");
        }
        out.push_str(piece);
    }
}

/// Copies CSS into a `<style>` element. Inside `<svg>` or `<math>` a browser reads `<style>`
/// content as markup, so a `<` that could open a tag is written as a CSS escape.
pub(crate) fn push_css(out: &mut String, css: &str) {
    for (i, piece) in css.split('<').enumerate() {
        if i > 0 {
            if piece.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/') {
                out.push_str("\\3c ");
            } else {
                out.push('<');
            }
        }
        out.push_str(piece);
    }
}

/// Writes `</name>`. The source text of an end tag is not copied: it can hold quoted
/// "attributes" that a browser reads past the `>` where the tokenizer stopped.
pub(crate) fn push_end_tag(out: &mut String, name: &str) {
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

/// Extracts a URI scheme prefix (`^[A-Za-z][A-Za-z0-9+.-]*:`) if present.
pub(crate) fn extract_url_scheme(compact: &str) -> Option<&str> {
    let bytes = compact.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b':' {
            return Some(&compact[..i]);
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')) {
            return None;
        }
        i += 1;
    }
    None
}

fn is_safe_data_mime(compact: &str) -> bool {
    let Some(rest) = compact.get(5..) else {
        return false;
    };
    let rest_bytes = rest.as_bytes();
    let delim = rest_bytes
        .iter()
        .position(|&b| b == b';' || b == b',')
        .unwrap_or(rest_bytes.len());
    if delim == rest_bytes.len() {
        return false;
    }
    let mime = rest[..delim].trim().to_ascii_lowercase();
    if let Some(sub) = mime.strip_prefix("image/") {
        return matches!(
            sub,
            "png"
                | "jpeg"
                | "jpg"
                | "gif"
                | "webp"
                | "avif"
                | "bmp"
                | "x-icon"
                | "vnd.microsoft.icon"
                | "svg+xml"
        );
    }
    if let Some(sub) = mime.strip_prefix("font/") {
        return is_mime_token(sub);
    }
    if let Some(sub) = mime.strip_prefix("audio/") {
        return is_mime_token(sub);
    }
    if let Some(sub) = mime.strip_prefix("video/") {
        return is_mime_token(sub);
    }
    if mime == "text/css" {
        return true;
    }
    if let Some(sub) = mime.strip_prefix("application/") {
        if sub == "vnd.ms-fontobject" {
            return true;
        }
        if let Some(tail) = sub.strip_prefix("font-").or_else(|| sub.strip_prefix("x-font-")) {
            return is_mime_token(tail);
        }
    }
    false
}

fn is_mime_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

/// Checks whether a URL is safe for the given lowercase HTML tag and attribute context.
///
/// Decodes HTML entities and strips ASCII control/whitespace bytes before inspecting
/// the URL scheme, defeating obfuscated `javascript:`, `vbscript:`, and `data:text/html` payloads.
pub fn is_safe_url(raw_url: &str, tag_name: &str, attr_name: &str) -> bool {
    let decoded = decode_html_entities(raw_url);
    let compact: String = decoded.chars().filter(|&ch| (ch as u32) > 0x20).collect();
    if compact.is_empty() {
        return true;
    }

    let Some(scheme_raw) = extract_url_scheme(&compact) else {
        return true;
    };

    let scheme = scheme_raw.to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" | "mailto" | "tel" => true,
        "blob" => !is_nav_url_tag(tag_name),
        "data" => {
            if is_nav_url_tag(tag_name) || attr_name == "action" || attr_name == "formaction" {
                return false;
            }
            is_safe_data_mime(&compact)
        }
        _ => false,
    }
}

fn sanitize_srcset(raw_srcset: &str, tag_name: &str) -> (String, usize) {
    // Recombine commas that belong inside `data:<mime>;base64,<payload>` entries.
    let mut entries: Vec<String> = Vec::new();
    for piece in raw_srcset.split(',') {
        let should_append = entries.last().is_some_and(|prev| {
            let t = prev.trim_start();
            t.len() >= 5 && t[..5].eq_ignore_ascii_case("data:") && !prev.contains(',')
        });
        if should_append {
            if let Some(last) = entries.last_mut() {
                last.push(',');
                last.push_str(piece);
            }
        } else {
            entries.push(piece.to_owned());
        }
    }

    let mut kept: Vec<String> = Vec::new();
    let mut blocked = 0usize;
    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let url_part = trimmed.split_whitespace().next().unwrap_or("");
        if is_safe_url(url_part, tag_name, "srcset") {
            kept.push(trimmed.to_owned());
        } else {
            blocked += 1;
        }
    }
    (kept.join(", "), blocked)
}

fn starts_with_ascii_ci(haystack: &str, needle: &str) -> bool {
    haystack.len() >= needle.len()
        && haystack.is_char_boundary(needle.len())
        && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn is_dangerous_css_url(inner: &str) -> bool {
    let compact: String = decode_html_entities(inner)
        .chars()
        .filter(|&ch| (ch as u32) > 0x20)
        .collect();
    let lower = compact.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("livescript:")
        || lower.starts_with("mocha:")
        || lower.starts_with("file:")
        || lower.starts_with("chrome:")
        || lower.starts_with("chrome-extension:")
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("data:")
        && (rest.starts_with("text/html") || rest.starts_with("application/xhtml")) {
            return true;
        }
    false
}

/// Strips legacy CSS script-execution vectors (`expression()`, `-moz-binding`, `behavior`,
/// dangerous `url(...)`, and unsafe `@import` rules).
pub fn sanitize_css_text(css: &str) -> String {
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        let rest = &css[i..];

        // 1. `expression(...)`
        if starts_with_ascii_ci(rest, "expression") {
            let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_');
            if !prev_ident {
                let mut j = i + "expression".len();
                while j < len && is_html_ws(bytes[j]) {
                    j += 1;
                }
                if j < len && bytes[j] == b'(' {
                    let mut depth = 1usize;
                    j += 1;
                    while j < len && depth > 0 {
                        match bytes[j] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    out.push_str("none");
                    i = j;
                    continue;
                }
            }
        }

        // 2. `-moz-binding: ...` or `behavior: ...`
        let binding_len = if starts_with_ascii_ci(rest, "-moz-binding") {
            Some("-moz-binding".len())
        } else if starts_with_ascii_ci(rest, "behavior") {
            Some("behavior".len())
        } else {
            None
        };
        if let Some(prop_len) = binding_len {
            let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_');
            if !prev_ident {
                let mut j = i + prop_len;
                while j < len && is_html_ws(bytes[j]) {
                    j += 1;
                }
                if j < len && bytes[j] == b':' {
                    j += 1;
                    while j < len && !matches!(bytes[j], b';' | b'{' | b'}') {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
            }
        }

        // 3. `@import` with `javascript:` / `vbscript:`
        if starts_with_ascii_ci(rest, "@import") {
            let j = i + "@import".len();
            if j < len && is_html_ws(bytes[j]) {
                let stmt_end = bytes[j..]
                    .iter()
                    .position(|&b| b == b';')
                    .map(|rel| j + rel + 1)
                    .unwrap_or(len);
                let stmt_body = &css[j..stmt_end];
                let compact: String = stmt_body
                    .chars()
                    .filter(|&ch| (ch as u32) > 0x20 && ch != '"' && ch != '\'')
                    .collect();
                let lower = compact.to_ascii_lowercase();
                let stripped = lower.strip_prefix("url(").unwrap_or(&lower);
                if stripped.starts_with("javascript:") || stripped.starts_with("vbscript:") {
                    i = stmt_end;
                    continue;
                }
            }
        }

        // 4. `url(...)`
        if starts_with_ascii_ci(rest, "url(") {
            let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_');
            if !prev_ident {
                let mut j = i + 4;
                while j < len && is_html_ws(bytes[j]) {
                    j += 1;
                }
                let (inner_start, inner_end, close_pos) = if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    let mut k = val_start;
                    while k < len && bytes[k] != quote {
                        if bytes[k] == b'\\' && k + 1 < len {
                            k += 2;
                        } else {
                            k += 1;
                        }
                    }
                    let val_end = k;
                    if k < len && bytes[k] == quote {
                        k += 1;
                    }
                    while k < len && is_html_ws(bytes[k]) {
                        k += 1;
                    }
                    let end = if k < len && bytes[k] == b')' { k + 1 } else { k };
                    (val_start, val_end, end)
                } else {
                    let val_start = j;
                    let mut k = j;
                    while k < len && bytes[k] != b')' {
                        k += 1;
                    }
                    let val_end = k;
                    let end = if k < len && bytes[k] == b')' { k + 1 } else { k };
                    (val_start, val_end, end)
                };

                let inner = &css[inner_start..inner_end];
                if is_dangerous_css_url(inner) {
                    out.push_str("url()");
                } else {
                    out.push_str(&css[i..close_pos]);
                }
                i = close_pos;
                continue;
            }
        }

        // Advance one UTF-8 scalar value.
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn parse_tag_attributes(input: &str, start_pos: usize) -> (Vec<HtmlAttribute>, bool, usize) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut pos = start_pos;
    let mut attrs = Vec::new();

    while pos < len {
        while pos < len && is_html_ws(bytes[pos]) {
            pos += 1;
        }
        if pos >= len {
            break;
        }

        let b = bytes[pos];
        if b == b'>' {
            return (attrs, false, pos + 1);
        }
        if b == b'/' {
            if pos + 1 < len && bytes[pos + 1] == b'>' {
                return (attrs, true, pos + 2);
            }
            // Stray '/' separator inside tag (e.g. `<img/onerror=alert(1)>`).
            pos += 1;
            continue;
        }

        // Read attribute name (advance by full UTF-8 chars so non-ASCII attr names stay safe).
        let name_start = pos;
        while pos < len {
            let c = bytes[pos];
            if is_html_ws(c) || c == b'=' || c == b'>' || c == b'/' {
                break;
            }
            if c < 0x80 {
                pos += 1;
            } else if let Some(ch) = input[pos..].chars().next() {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if pos == name_start {
            if let Some(ch) = input[pos..].chars().next() {
                pos += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        let name = input[name_start..pos].to_owned();

        while pos < len && is_html_ws(bytes[pos]) {
            pos += 1;
        }

        let mut value = String::new();
        let mut has_value = false;
        if pos < len && bytes[pos] == b'=' {
            has_value = true;
            pos += 1;
            while pos < len && is_html_ws(bytes[pos]) {
                pos += 1;
            }
            if pos < len {
                let quote = bytes[pos];
                if quote == b'"' || quote == b'\'' {
                    pos += 1;
                    let val_start = pos;
                    if let Some(rel_close) = bytes[pos..].iter().position(|&c| c == quote) {
                        let close_idx = pos + rel_close;
                        value = decode_html_entities(&input[val_start..close_idx]);
                        pos = close_idx + 1;
                    } else {
                        value = decode_html_entities(&input[val_start..]);
                        pos = len;
                    }
                } else {
                    let val_start = pos;
                    while pos < len {
                        let c = bytes[pos];
                        if is_html_ws(c) || c == b'>' {
                            break;
                        }
                        if c < 0x80 {
                            pos += 1;
                        } else if let Some(ch) = input[pos..].chars().next() {
                            pos += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    value = decode_html_entities(&input[val_start..pos]);
                }
            }
        }

        attrs.push(HtmlAttribute {
            name,
            value,
            has_value,
        });
    }

    (attrs, false, len)
}

fn find_raw_text_end_tag(input: &str, from: usize, lower_tag: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let tag_bytes = lower_tag.as_bytes();
    let mut pos = from;
    while pos + 2 + tag_bytes.len() <= bytes.len() {
        let rel = bytes[pos..].iter().position(|&b| b == b'<')?;
        let lt = pos + rel;
        if lt + 2 + tag_bytes.len() <= bytes.len() && bytes[lt + 1] == b'/' {
            let name_start = lt + 2;
            let name_end = name_start + tag_bytes.len();
            if bytes[name_start..name_end].eq_ignore_ascii_case(tag_bytes) {
                let next_ok = bytes
                    .get(name_end)
                    .is_some_and(|&b| is_html_ws(b) || b == b'/' || b == b'>');
                if next_ok {
                    return Some(lt);
                }
            }
        }
        pos = lt + 1;
    }
    None
}

/// Clean-room lexical tokenizer for HTML and XHTML documents.
///
/// Handles quoted `>` inside attributes, comments, CDATA, processing instructions,
/// DOCTYPE declarations, raw-text elements (`<script>`, `<style>`, `<title>`, `<textarea>`),
/// and `<tag/attr=...>` quirks while remaining 100% UTF-8 safe.
pub fn tokenize_html(input: &str) -> Vec<HtmlToken> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut pos = 0;

    while pos < len {
        let Some(rel_lt) = bytes[pos..].iter().position(|&b| b == b'<') else {
            if pos < len {
                tokens.push(HtmlToken::Text(input[pos..].to_owned()));
            }
            break;
        };
        let lt = pos + rel_lt;
        if lt > pos {
            tokens.push(HtmlToken::Text(input[pos..lt].to_owned()));
        }

        let rest = &input[lt..];

        // Comment <!-- ... -->
        if rest.starts_with("<!--") {
            let end = input[lt + 4..]
                .find("-->")
                .map(|rel| lt + 4 + rel + 3)
                .unwrap_or(len);
            tokens.push(HtmlToken::Comment(input[lt..end].to_owned()));
            pos = end;
            continue;
        }

        // CDATA <![CDATA[ ... ]]>
        if rest.starts_with("<![CDATA[") {
            let end = input[lt + 9..]
                .find("]]>")
                .map(|rel| lt + 9 + rel + 3)
                .unwrap_or(len);
            tokens.push(HtmlToken::Cdata(input[lt..end].to_owned()));
            pos = end;
            continue;
        }

        // Processing instruction <? ... ?>
        if rest.starts_with("<?") {
            let end = input[lt + 2..]
                .find("?>")
                .map(|rel| lt + 2 + rel + 2)
                .unwrap_or(len);
            tokens.push(HtmlToken::Pi(input[lt..end].to_owned()));
            pos = end;
            continue;
        }

        // DOCTYPE / declaration <! ... >
        if rest.starts_with("<!") {
            let mut cursor = lt + 2;
            let mut bracket_depth = 0usize;
            let mut quote = 0u8;
            while cursor < len {
                let b = bytes[cursor];
                if quote != 0 {
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'[' {
                    bracket_depth += 1;
                } else if b == b']' && bracket_depth > 0 {
                    bracket_depth -= 1;
                } else if b == b'>' && bracket_depth == 0 {
                    cursor += 1;
                    break;
                }
                if b < 0x80 {
                    cursor += 1;
                } else if let Some(ch) = input[cursor..].chars().next() {
                    cursor += ch.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(HtmlToken::Doctype(input[lt..cursor].to_owned()));
            pos = cursor;
            continue;
        }

        // End tag </name ...>
        if rest.starts_with("</") {
            let name_start = lt + 2;
            if name_start < len && bytes[name_start].is_ascii_alphabetic() {
                let mut cursor = name_start;
                while cursor < len && is_tag_name_byte(bytes[cursor]) {
                    cursor += 1;
                }
                let name = input[name_start..cursor].to_owned();
                let lower_name = name.to_ascii_lowercase();
                let end = bytes[cursor..]
                    .iter()
                    .position(|&b| b == b'>')
                    .map(|rel| cursor + rel + 1)
                    .unwrap_or(len);
                tokens.push(HtmlToken::EndTag {
                    name,
                    lower_name,
                    raw: input[lt..end].to_owned(),
                });
                pos = end;
                continue;
            }
            // Bogus comment `</ ...>`
            let end = bytes[lt + 2..]
                .iter()
                .position(|&b| b == b'>')
                .map(|rel| lt + 2 + rel + 1)
                .unwrap_or(len);
            tokens.push(HtmlToken::Comment(input[lt..end].to_owned()));
            pos = end;
            continue;
        }

        // Start tag <name ...>
        let name_start = lt + 1;
        if name_start < len && bytes[name_start].is_ascii_alphabetic() {
            let mut cursor = name_start;
            while cursor < len && is_tag_name_byte(bytes[cursor]) {
                cursor += 1;
            }
            let name = input[name_start..cursor].to_owned();
            let lower_name = name.to_ascii_lowercase();
            let (attrs, self_closing, end_pos) = parse_tag_attributes(input, cursor);
            tokens.push(HtmlToken::StartTag {
                name,
                lower_name: lower_name.clone(),
                attrs,
                self_closing,
                raw: input[lt..end_pos].to_owned(),
            });
            pos = end_pos;

            if !self_closing && is_raw_text_tag(&lower_name) {
                match find_raw_text_end_tag(input, pos, &lower_name) {
                    None => {
                        if pos < len {
                            tokens.push(HtmlToken::Text(input[pos..].to_owned()));
                        }
                        pos = len;
                    }
                    Some(close_lt) => {
                        if close_lt > pos {
                            tokens.push(HtmlToken::Text(input[pos..close_lt].to_owned()));
                        }
                        let after_name = close_lt + 2 + lower_name.len();
                        let close_end = bytes[after_name..]
                            .iter()
                            .position(|&b| b == b'>')
                            .map(|rel| after_name + rel + 1)
                            .unwrap_or(len);
                        let end_name = input[close_lt + 2..after_name].to_owned();
                        tokens.push(HtmlToken::EndTag {
                            name: end_name,
                            lower_name,
                            raw: input[close_lt..close_end].to_owned(),
                        });
                        pos = close_end;
                    }
                }
            }
            continue;
        }

        // Literal '<' in text
        tokens.push(HtmlToken::Text("<".to_owned()));
        pos = lt + 1;
    }

    tokens
}

/// Reconstructs an HTML start tag string from its name and attributes.
pub fn serialize_start_tag(name: &str, attrs: &[HtmlAttribute], self_closing: bool) -> String {
    let mut out = String::with_capacity(name.len() + 16);
    out.push('<');
    out.push_str(name);
    for attr in attrs {
        out.push(' ');
        out.push_str(&attr.name);
        if attr.has_value {
            out.push_str("=\"");
            out.push_str(&escape_html_attr(&attr.value));
            out.push('"');
        }
    }
    if self_closing {
        out.push_str(" />");
    } else {
        out.push('>');
    }
    out
}

fn extract_charset_param(header: &str) -> Option<String> {
    let bytes = header.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i + 7 <= len {
        if bytes[i..i + 7].eq_ignore_ascii_case(b"charset") {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-');
            if prev_ok {
                let mut j = i + 7;
                while j < len && is_html_ws(bytes[j]) {
                    j += 1;
                }
                if j < len && bytes[j] == b'=' {
                    j += 1;
                    while j < len && is_html_ws(bytes[j]) {
                        j += 1;
                    }
                    if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        j += 1;
                    }
                    let start = j;
                    while j < len
                        && (bytes[j].is_ascii_alphanumeric()
                            || matches!(bytes[j], b'.' | b'_' | b'-'))
                    {
                        j += 1;
                    }
                    if j > start {
                        return Some(header[start..j].to_ascii_lowercase());
                    }
                }
            }
        }
        if bytes[i] < 0x80 {
            i += 1;
        } else if let Some(ch) = header[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    None
}

fn prescan_meta_charset(bytes: &[u8]) -> Option<String> {
    let head_len = bytes.len().min(4096);
    let head_latin1: String = bytes[..head_len].iter().map(|&b| b as char).collect();
    let tokens = tokenize_html(&head_latin1);
    for token in tokens {
        if let HtmlToken::StartTag {
            lower_name, attrs, ..
        } = token
        {
            if lower_name != "meta" {
                continue;
            }
            if let Some(cs) = attrs
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("charset") && a.has_value)
            {
                let trimmed = cs.value.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_ascii_lowercase());
                }
            }
            let is_ct = attrs.iter().any(|a| {
                a.name.eq_ignore_ascii_case("http-equiv")
                    && a.value.trim().eq_ignore_ascii_case("content-type")
            });
            if is_ct
                && let Some(content) = attrs
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case("content") && a.has_value)
                    && let Some(cs) = extract_charset_param(&content.value) {
                        return Some(cs);
                    }
        }
    }
    None
}

/// The encoding a charset label names: the WHATWG labels, plus a few spellings pages also use.
fn encoding_for_label(label: &str) -> Option<&'static Encoding> {
    let label = match label {
        "latin-1" => "latin1",
        "latin9" => "iso-8859-15",
        "utf16le" => "utf-16le",
        "utf16be" => "utf-16be",
        other => other,
    };
    // Without the "replacement" encoding, which would turn the whole page into one U+FFFD.
    Encoding::for_label_no_replacement(label.as_bytes())
}

/// Detects character encoding from BOM, HTTP `Content-Type` header, or `<meta>`
/// charset declarations in the first 4 KiB, and decodes the snapshot bytes to UTF-8.
pub fn decode_snapshot_bytes(bytes: &[u8], content_type_header: Option<&str>) -> DecodedSnapshot {
    // 1. BOM detection
    let mut detected: Option<String> = if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        Some("utf-8".to_owned())
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        Some("utf-16le".to_owned())
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        Some("utf-16be".to_owned())
    } else {
        None
    };

    // 2. Content-Type header charset
    if detected.is_none()
        && let Some(ct) = content_type_header {
            detected = extract_charset_param(ct);
        }

    // 3. HTML `<meta>` prescan (first 4096 bytes)
    if detected.is_none() {
        detected = prescan_meta_charset(bytes);
    }

    let known = detected.and_then(|label| encoding_for_label(&label).map(|enc| (enc, label)));
    let (encoding, label) = match known {
        Some((encoding, label)) => (encoding, Some(label)),
        None => (UTF_8, None),
    };
    let (html, _had_errors) = encoding.decode_with_bom_removal(bytes);
    // UTF names are reported canonically; other charsets as the page spelled them.
    let charset = match label {
        Some(label) if ![UTF_8, UTF_16LE, UTF_16BE].contains(&encoding) => label,
        _ => encoding.name().to_ascii_lowercase(),
    };
    DecodedSnapshot {
        html: html.into_owned(),
        charset,
    }
}

pub(crate) fn insert_after_html_open_tag(html: &str, head_block: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i + 5 <= len {
        if bytes[i] == b'<' && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"html") {
            let next_ok = bytes
                .get(i + 5)
                .is_some_and(|&b| is_html_ws(b) || b == b'>' || b == b'/');
            if next_ok {
                let mut cursor = i + 5;
                let mut quote = 0u8;
                while cursor < len {
                    let b = bytes[cursor];
                    if quote != 0 {
                        if b == quote {
                            quote = 0;
                        }
                    } else if b == b'"' || b == b'\'' {
                        quote = b;
                    } else if b == b'>' {
                        let insert_at = cursor + 1;
                        let mut out = String::with_capacity(html.len() + head_block.len() + 2);
                        out.push_str(&html[..insert_at]);
                        out.push('\n');
                        out.push_str(head_block);
                        out.push('\n');
                        out.push_str(&html[insert_at..]);
                        return Some(out);
                    }
                    if b < 0x80 {
                        cursor += 1;
                    } else if let Some(ch) = html[cursor..].chars().next() {
                        cursor += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }
        }
        if bytes[i] < 0x80 {
            i += 1;
        } else if let Some(ch) = html[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    None
}

pub(crate) fn insert_before_head_close_tag(html: &str, snippet: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let needle = b"</head>";
    if bytes.len() < needle.len() {
        return None;
    }
    for i in 0..=bytes.len() - needle.len() {
        if bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            let mut out = String::with_capacity(html.len() + snippet.len());
            out.push_str(&html[..i]);
            out.push_str(snippet);
            out.push_str(&html[i..]);
            return Some(out);
        }
    }
    None
}

/// Sanitizes an archived HTML web snapshot for safe sandboxed rendering.
///
/// - Strips `<script>`, `<iframe>`, `<frame>`, `<frameset>`, `<object>`, `<embed>`, `<applet>`, `<base>`
/// - Strips `<meta http-equiv="refresh|content-security-policy|content-security-policy-report-only|set-cookie">`
/// - Keeps `<noscript>` content while sanitizing everything inside it
/// - Strips all `on*` event handler attributes and `srcdoc`
/// - Neutralizes obfuscated `javascript:`, `vbscript:`, and unsafe `data:` URLs
/// - Strips CSS `expression()`, `-moz-binding`, `behavior`, and unsafe `url(...)` / `@import`
/// - Injects a strict Content-Security-Policy `<meta>` tag in `<head>`
pub fn sanitize_snapshot_html(
    raw_html: &str,
    options: &SnapshotSanitizeOptions,
) -> SnapshotSanitizeResult {
    let csp = options.csp.as_deref().unwrap_or(SNAPSHOT_CSP);
    let tokens = tokenize_html(raw_html);

    let mut out = String::with_capacity(raw_html.len() + 256);
    let mut stripped_scripts = 0usize;
    let mut stripped_handlers = 0usize;
    let mut blocked_urls = 0usize;
    let mut title: Option<String> = None;
    let mut canonical_url: Option<String> = None;

    let mut drop_tag_name: Option<String> = None;
    let mut drop_depth = 0usize;
    let mut in_style = false;
    let mut in_title = false;
    let mut title_buffer = String::new();
    let mut csp_injected = false;
    let mut has_head = false;
    let mut has_html = false;
    let mut has_doctype = false;

    let csp_meta_tag = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
        escape_html_attr(csp)
    );
    let extra_style_tag = options
        .extra_css
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|css| format!("<style data-zinc-reader-style=\"1\">{css}</style>"))
        .unwrap_or_default();

    for token in tokens {
        // Skip everything inside dropped subtrees (`<script>`, `<iframe>`, etc.).
        if let Some(ref dropping) = drop_tag_name {
            match &token {
                HtmlToken::StartTag {
                    lower_name,
                    self_closing,
                    ..
                } if lower_name == dropping && !self_closing => {
                    drop_depth += 1;
                }
                HtmlToken::EndTag { lower_name, .. } if lower_name == dropping => {
                    drop_depth = drop_depth.saturating_sub(1);
                    if drop_depth == 0 {
                        drop_tag_name = None;
                    }
                }
                _ => {}
            }
            continue;
        }

        match token {
            // Only a real doctype, ending where a browser ends it: any other `<!…>` is a
            // comment to a browser, over at the first `>`.
            HtmlToken::Doctype(raw) => {
                if starts_with_ascii_ci(&raw, "<!doctype") {
                    has_doctype = true;
                    if raw.find('>') == Some(raw.len() - 1) {
                        out.push_str(&raw);
                    } else {
                        out.push_str("<!DOCTYPE html>");
                    }
                }
            }
            HtmlToken::Comment(_) | HtmlToken::Cdata(_) | HtmlToken::Pi(_) => {
                // Drop comments (a browser ends `<!-->` earlier than the tokenizer does),
                // XML processing instructions and raw CDATA inside HTML snapshots.
            }
            HtmlToken::Text(raw) => {
                if in_title {
                    title_buffer.push_str(&raw);
                    push_text(&mut out, &raw);
                } else if in_style {
                    push_css(&mut out, &sanitize_css_text(&raw));
                } else {
                    push_text(&mut out, &raw);
                }
            }
            HtmlToken::EndTag {
                name, lower_name, ..
            } => {
                if is_drop_subtree_tag(&lower_name) || is_drop_tag_only(&lower_name) {
                    continue;
                }
                if lower_name == "style" {
                    in_style = false;
                } else if lower_name == "title" {
                    in_title = false;
                    let decoded_title = decode_html_entities(&title_buffer).trim().to_owned();
                    if !decoded_title.is_empty() && title.is_none() {
                        title = Some(decoded_title);
                    }
                } else if lower_name == "head" && !extra_style_tag.is_empty() {
                    out.push_str(&extra_style_tag);
                }
                push_end_tag(&mut out, &name);
            }
            HtmlToken::StartTag {
                name,
                lower_name,
                attrs,
                self_closing,
                ..
            } => {
                if is_drop_subtree_tag(&lower_name) {
                    if lower_name == "script" {
                        stripped_scripts += 1;
                    }
                    if !self_closing {
                        drop_tag_name = Some(lower_name);
                        drop_depth = 1;
                    }
                    continue;
                }

                if is_drop_tag_only(&lower_name) {
                    continue;
                }

                // Filter dangerous `<meta http-equiv="...">` directives.
                if lower_name == "meta"
                    && let Some(http_equiv_attr) =
                        attrs.iter().find(|a| a.name.eq_ignore_ascii_case("http-equiv"))
                    {
                        let equiv = decode_html_entities(&http_equiv_attr.value)
                            .trim()
                            .to_ascii_lowercase();
                        if matches!(
                            equiv.as_str(),
                            "refresh"
                                | "content-security-policy"
                                | "content-security-policy-report-only"
                                | "set-cookie"
                        ) {
                            blocked_urls += 1;
                            continue;
                        }
                    }

                // Capture canonical URL from `<link rel="canonical" href="http(s)://...">`.
                if lower_name == "link" && canonical_url.is_none() {
                    let is_canonical = attrs.iter().any(|a| {
                        a.name.eq_ignore_ascii_case("rel")
                            && a.value.trim().eq_ignore_ascii_case("canonical")
                    });
                    if is_canonical
                        && let Some(href_attr) =
                            attrs.iter().find(|a| a.name.eq_ignore_ascii_case("href"))
                        {
                            let decoded = decode_html_entities(&href_attr.value).trim().to_owned();
                            if starts_with_ascii_ci(&decoded, "http://")
                                || starts_with_ascii_ci(&decoded, "https://")
                            {
                                canonical_url = Some(decoded);
                            }
                        }
                }

                // Sanitize attributes
                let mut clean_attrs: Vec<HtmlAttribute> = Vec::with_capacity(attrs.len() + 2);
                let mut has_external_anchor = false;
                let mut has_target = false;
                let mut has_rel = false;

                for attr in attrs {
                    let lower_attr = attr.name.to_ascii_lowercase();

                    if is_event_handler_attr(&lower_attr) || lower_attr == "srcdoc" {
                        stripped_handlers += 1;
                        continue;
                    }

                    if lower_attr == "style" && attr.has_value {
                        clean_attrs.push(HtmlAttribute {
                            name: attr.name,
                            value: sanitize_css_text(&attr.value),
                            has_value: true,
                        });
                        continue;
                    }

                    if lower_attr == "srcset" && attr.has_value {
                        let (cleaned, blocked) = sanitize_srcset(&attr.value, &lower_name);
                        blocked_urls += blocked;
                        if !cleaned.is_empty() {
                            clean_attrs.push(HtmlAttribute {
                                name: attr.name,
                                value: cleaned,
                                has_value: true,
                            });
                        }
                        continue;
                    }

                    if is_url_attr(&lower_attr) && attr.has_value {
                        if !is_safe_url(&attr.value, &lower_name, &lower_attr) {
                            blocked_urls += 1;
                            continue;
                        }
                        if lower_name == "a" && lower_attr == "href" {
                            let decoded_href = decode_html_entities(&attr.value);
                            let trimmed = decoded_href.trim();
                            if starts_with_ascii_ci(trimmed, "http://")
                                || starts_with_ascii_ci(trimmed, "https://")
                            {
                                has_external_anchor = true;
                            }
                        }
                    }

                    if lower_attr == "target" {
                        has_target = true;
                    }
                    if lower_attr == "rel" {
                        has_rel = true;
                    }
                    clean_attrs.push(attr);
                }

                if has_external_anchor {
                    if !has_target {
                        clean_attrs.push(HtmlAttribute {
                            name: "target".to_owned(),
                            value: "_blank".to_owned(),
                            has_value: true,
                        });
                    }
                    if !has_rel {
                        clean_attrs.push(HtmlAttribute {
                            name: "rel".to_owned(),
                            value: "noopener noreferrer".to_owned(),
                            has_value: true,
                        });
                    }
                }

                if lower_name == "html" {
                    has_html = true;
                }
                if lower_name == "style" && !self_closing {
                    in_style = true;
                }
                if lower_name == "title" && !self_closing {
                    in_title = true;
                    title_buffer.clear();
                }

                out.push_str(&serialize_start_tag(&name, &clean_attrs, self_closing));

                if lower_name == "head" && !self_closing {
                    has_head = true;
                    if !csp_injected {
                        out.push('\n');
                        out.push_str(&csp_meta_tag);
                        csp_injected = true;
                    }
                }
            }
        }
    }

    // Ensure a strict CSP `<meta>` tag is ALWAYS present even for fragments without `<head>`.
    let html = if !csp_injected {
        let head_block = format!("<head>{csp_meta_tag}{extra_style_tag}</head>");
        if has_html {
            insert_after_html_open_tag(&out, &head_block)
                .unwrap_or_else(|| format!("{head_block}{out}"))
        } else {
            let prefix = if has_doctype { "" } else { "<!DOCTYPE html>\n" };
            format!("{prefix}<html>{head_block}<body>{out}</body></html>")
        }
    } else if !has_head && !extra_style_tag.is_empty() {
        insert_before_head_close_tag(&out, &extra_style_tag).unwrap_or(out)
    } else {
        out
    };

    SnapshotSanitizeResult {
        html,
        title,
        canonical_url,
        stripped_scripts,
        stripped_handlers,
        blocked_urls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_html_entities_and_escape_helpers() {
        assert_eq!(
            decode_html_entities("A &amp; B &lt;C&gt; &quot;D&quot; &apos;E&apos;"),
            "A & B <C> \"D\" 'E'"
        );
        assert_eq!(
            decode_html_entities("a&mdash;b&ndash;c&hellip;&copy;&reg;&trade;"),
            "a\u{2014}b\u{2013}c\u{2026}\u{00a9}\u{00ae}\u{2122}"
        );
        // Semicolon-less core & numeric entity obfuscation (used in XSS URL bypasses)
        assert_eq!(decode_html_entities("&#x6a&#97vascript&colon;alert(1)"), "javascript:alert(1)");
        assert_eq!(decode_html_entities("a&amp b&lt c&gt d&colon/e"), "a& b< c> d:/e");
        // Invalid / out-of-range numeric entity left untouched
        assert_eq!(decode_html_entities("&#x110000; &unknown;"), "&#x110000; &unknown;");

        assert_eq!(escape_html_attr(r#"a & "b" <c>"#), "a &amp; &quot;b&quot; &lt;c&gt;");
        assert_eq!(escape_html_text(r#"a & "b" <c>"#), "a &amp; \"b\" &lt;c&gt;");
    }

    #[test]
    fn is_safe_url_enforces_scheme_and_context_rules() {
        // Safe navigation & relative URLs
        for safe in [
            "",
            "#section",
            "/relative/path",
            "https://example.org/paper",
            "http://localhost:23120/api",
            "mailto:ada@example.org",
            "tel:+15551234",
        ] {
            assert!(is_safe_url(safe, "a", "href"), "expected safe: {safe}");
        }

        // blob: allowed on media/img, blocked on nav tags
        assert!(is_safe_url("blob:https://example.org/123", "img", "src"));
        assert!(!is_safe_url("blob:https://example.org/123", "a", "href"));
        assert!(!is_safe_url("blob:https://example.org/123", "form", "action"));

        // data: allowed for safe media/font/css MIME on non-nav elements, blocked on nav or html/js
        assert!(is_safe_url("data:image/png;base64,AAAA", "img", "src"));
        assert!(is_safe_url("data:image/svg+xml;base64,AAAA", "img", "src"));
        assert!(is_safe_url("data:font/woff2;base64,AAAA", "link", "href"));
        assert!(is_safe_url("data:audio/mpeg;base64,AAAA", "audio", "src"));
        assert!(is_safe_url("data:video/mp4;base64,AAAA", "video", "src"));
        assert!(is_safe_url("data:text/css;base64,AAAA", "link", "href"));
        assert!(is_safe_url("data:application/vnd.ms-fontobject;base64,AAAA", "link", "href"));
        assert!(is_safe_url("data:application/font-woff;base64,AAAA", "link", "href"));
        assert!(!is_safe_url("data:image/png;base64,AAAA", "a", "href"));
        assert!(!is_safe_url("data:text/html,<script>alert(1)</script>", "img", "src"));
        assert!(!is_safe_url("data:application/javascript,alert(1)", "img", "src"));
        assert!(!is_safe_url("data:image/png", "img", "src")); // missing comma/semicolon

        // Obfuscated and dangerous schemes blocked
        for bad in [
            "javascript:alert(1)",
            "  JaVa\tScRiPt:alert(1)",
            "&#x6a;avascript:alert(1)",
            "vbscript:msgbox(1)",
            "file:///etc/passwd",
            "chrome-extension://abc/page.html",
        ] {
            assert!(!is_safe_url(bad, "a", "href"), "expected blocked: {bad}");
        }
    }

    #[test]
    fn sanitize_css_text_neutralizes_vectors_while_preserving_safe_rules() {
        let css = r#"
          @import url("safe.css");
          @import url("javascript:alert(1)");
          @import 'vbscript:msgbox(1)';
          .a { width: expression(alert(1 + (2))); my-expression(1); }
          .b { -moz-binding: url("xbl.xml"); behavior: url("evil.htc"); color: #333; }
          .c { background: url("javascript:alert(2)"); }
          .d { background: url('data:text/html;base64,AAAA'); }
          .e { background: url(file:///etc/passwd); }
          .f { background: url("data:image/png;base64,AAAA"); }
          .g { background: url(images/paper.png); }
        "#;
        let out = sanitize_css_text(css);
        assert!(out.contains(r#"@import url("safe.css");"#));
        assert!(out.contains("width: none;"));
        assert!(out.contains("my-expression(1)"));
        assert!(out.contains("color: #333;"));
        assert!(out.contains(r#"url("data:image/png;base64,AAAA")"#));
        assert!(out.contains("url(images/paper.png)"));
        for forbidden in [
            "javascript:",
            "vbscript:",
            "alert(",
            "-moz-binding",
            "behavior:",
            "data:text/html",
            "file:///",
        ] {
            assert!(
                !out.to_ascii_lowercase().contains(forbidden),
                "forbidden {forbidden:?} survived sanitize_css_text:\n{out}"
            );
        }
    }

    #[test]
    fn decode_snapshot_bytes_handles_utf16be_iso8859_15_meta_http_equiv_and_precedence() {
        // UTF-16BE BOM
        let mut utf16be = vec![0xFE, 0xFF];
        for cu in "<p>Hi€</p>".encode_utf16() {
            utf16be.extend_from_slice(&cu.to_be_bytes());
        }
        let d_be = decode_snapshot_bytes(&utf16be, Some("text/html; charset=iso-8859-1"));
        // BOM wins over Content-Type header
        assert_eq!(d_be.charset, "utf-16be");
        assert_eq!(d_be.html, "<p>Hi€</p>");

        // ISO-8859-15 / latin9 special characters (0xA4 -> €, 0xBC -> Œ, 0xBD -> œ)
        let latin9 = b"<p>\xa4 \xbc \xbd</p>";
        let d_l9 = decode_snapshot_bytes(latin9, Some("text/html; charset=iso-8859-15"));
        assert_eq!(d_l9.charset, "iso-8859-15");
        assert_eq!(d_l9.html, "<p>€ Œ œ</p>");

        // `<meta http-equiv="Content-Type" content="text/html; charset=windows-1252">`
        let meta_equiv = b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1252\"></head><body>\x80</body></html>";
        let d_equiv = decode_snapshot_bytes(meta_equiv, None);
        assert_eq!(d_equiv.charset, "windows-1252");
        assert!(d_equiv.html.contains('€'));

        // Unknown charset falls back to utf-8
        let d_unknown = decode_snapshot_bytes("ok 日本語".as_bytes(), Some("text/html; charset=x-unknown-999"));
        assert_eq!(d_unknown.charset, "utf-8");
        assert_eq!(d_unknown.html, "ok 日本語");
    }

    #[test]
    fn decode_snapshot_bytes_decodes_shift_jis_gbk_and_windows_1251_pages() {
        let sjis = b"<meta charset=\"Shift_JIS\"><p>\x93\xfa\x96\x7b\x8c\xea</p>";
        let decoded = decode_snapshot_bytes(sjis, None);
        assert_eq!(decoded.charset, "shift_jis");
        assert!(decoded.html.ends_with("<p>日本語</p>"), "{}", decoded.html);

        let gbk = decode_snapshot_bytes(b"<p>\xd6\xd0\xce\xc4</p>", Some("text/html; charset=GBK"));
        assert_eq!(gbk.html, "<p>中文</p>");

        let cyrillic = b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1251\"><p>\xcf\xf0\xe8\xe2\xe5\xf2</p>";
        let decoded = decode_snapshot_bytes(cyrillic, None);
        assert!(decoded.html.ends_with("<p>Привет</p>"), "{}", decoded.html);
    }

    #[test]
    fn tokenize_html_handles_quoted_gt_raw_text_doctype_subset_and_bogus_comments() {
        let input = r#"<!DOCTYPE html [<!ENTITY x ">">]><?xml version="1.0"?><!-- c --><a title="1 > 0" data-日本語="✓">a < b</a></ bogus><script>if (a < b) { "</scriptx>"; }</script><textarea>unclosed"#;
        let tokens = tokenize_html(input);

        assert!(matches!(&tokens[0], HtmlToken::Doctype(d) if d.contains("ENTITY")));
        assert!(matches!(&tokens[1], HtmlToken::Pi(_)));
        assert!(matches!(&tokens[2], HtmlToken::Comment(_)));
        assert!(matches!(
            &tokens[3],
            HtmlToken::StartTag { lower_name, attrs, .. }
            if lower_name == "a"
                && attrs.iter().any(|a| a.name == "title" && a.value == "1 > 0")
                && attrs.iter().any(|a| a.name == "data-日本語" && a.value == "✓")
        ));
        // Raw-text `<script>` keeps body as a single text token until real `</script>`
        assert!(tokens.iter().any(|t| matches!(t, HtmlToken::Text(s) if s.contains("</scriptx>"))));
        // Unclosed `<textarea>` preserves trailing text to EOF
        assert!(tokens.iter().any(|t| matches!(t, HtmlToken::Text(s) if s == "unclosed")));
    }

    #[test]
    fn sanitize_snapshot_html_options_nested_iframes_self_closing_script_and_canonical_guard() {
        let html = r#"<html lang="en">
<body>
  <link rel="canonical" href="javascript:alert(1)">
  <script/>
  <p>After self-closing script</p>
  <iframe><iframe>inner</iframe>outer</iframe>
  <p>After nested iframes</p>
  <a href="https://example.org" target="_self" rel="author">Preserved attrs</a>
  <meta http-equiv="Content-Security-Policy-Report-Only" content="default-src *">
  <meta http-equiv="set-cookie" content="sid=evil">
</body>
</html>"#;

        let res = sanitize_snapshot_html(
            html,
            &SnapshotSanitizeOptions {
                csp: Some("default-src 'none';".to_owned()),
                extra_css: Some("body { margin: 0; }".to_owned()),
            },
        );
        assert_eq!(res.canonical_url, None);
        assert_eq!(res.stripped_scripts, 1);
        assert!(res.html.contains("content=\"default-src 'none';\""));
        assert!(res.html.contains("body { margin: 0; }"));
        assert!(res.html.contains("After self-closing script"));
        assert!(res.html.contains("After nested iframes"));
        assert!(!res.html.contains("inner"));
        assert!(!res.html.contains("outer"));
        assert!(!res.html.to_ascii_lowercase().contains("set-cookie"));
        assert!(!res.html.to_ascii_lowercase().contains("report-only"));
        // Existing target/rel on external anchor are preserved without duplicating
        assert!(res.html.contains("target=\"_self\""));
        assert!(res.html.contains("rel=\"author\""));
        assert!(!res.html.contains("target=\"_blank\""));
    }
}
