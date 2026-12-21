//! HTML entity decoding/escaping, URL sanitization, simple-note inspection,
//! and single-pass plain-text + title extraction for Zotero/Zinc notes.

/// Maximum length (in Unicode scalar values) of an extracted note title,
/// matching `Zotero.Utilities.Item.noteToTitle` and `zn-db`.
pub const MAX_NOTE_TITLE_CHARS: usize = 120;

/// Decode a single HTML entity body (the slice between `&` and `;`).
///
/// Supports decimal (`#123`), hexadecimal (`#x1F600` / `#X1f600`), and common
/// named HTML entities. Invalid/out-of-range numeric code points map to U+FFFD.
pub fn decode_entity_body(body: &str) -> Option<char> {
    if let Some(rest) = body.strip_prefix('#') {
        let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()
        } else {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            rest.parse::<u32>().ok()
        };
        let cp = match code {
            Some(0) | None => '\u{FFFD}',
            Some(n) if n <= 0x10_FFFF => char::from_u32(n).unwrap_or('\u{FFFD}'),
            Some(_) => '\u{FFFD}',
        };
        return Some(cp);
    }

    match body {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" => Some('\''),
        "nbsp" | "NBSP" => Some(' '),
        "ndash" => Some('\u{2013}'),
        "mdash" => Some('\u{2014}'),
        "hellip" => Some('\u{2026}'),
        "copy" | "COPY" => Some('\u{00A9}'),
        "reg" | "REG" => Some('\u{00AE}'),
        "trade" => Some('\u{2122}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "bull" => Some('\u{2022}'),
        "middot" => Some('\u{00B7}'),
        "times" => Some('\u{00D7}'),
        "divide" => Some('\u{00F7}'),
        "plusmn" => Some('\u{00B1}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        "deg" => Some('\u{00B0}'),
        "sect" => Some('\u{00A7}'),
        "para" => Some('\u{00B6}'),
        "euro" => Some('\u{20AC}'),
        "pound" => Some('\u{00A3}'),
        "yen" => Some('\u{00A5}'),
        "cent" => Some('\u{00A2}'),
        "larr" => Some('\u{2190}'),
        "uarr" => Some('\u{2191}'),
        "rarr" => Some('\u{2192}'),
        "darr" => Some('\u{2193}'),
        "harr" => Some('\u{2194}'),
        "ne" => Some('\u{2260}'),
        "le" => Some('\u{2264}'),
        "ge" => Some('\u{2265}'),
        "ensp" | "emsp" | "thinsp" => Some(' '),
        _ => {
            // Case-insensitive fallback for common named entities
            if body.eq_ignore_ascii_case("amp") {
                Some('&')
            } else if body.eq_ignore_ascii_case("lt") {
                Some('<')
            } else if body.eq_ignore_ascii_case("gt") {
                Some('>')
            } else if body.eq_ignore_ascii_case("quot") {
                Some('"')
            } else if body.eq_ignore_ascii_case("apos") {
                Some('\'')
            } else if body.eq_ignore_ascii_case("nbsp") {
                Some(' ')
            } else {
                None
            }
        }
    }
}

/// Decode HTML entities in a single pass (never double-unescapes `&amp;lt;`).
pub fn decode_html_entities(input: &str) -> String {
    let bytes = input.as_bytes();
    if !bytes.contains(&b'&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        // Scan up to 32 ASCII bytes for ';'
        let max_end = (i + 34).min(bytes.len());
        let mut semi = None;
        let mut j = i + 1;
        while j < max_end {
            let b = bytes[j];
            if b == b';' {
                semi = Some(j);
                break;
            }
            if !(b.is_ascii_alphanumeric() || (j == i + 1 && b == b'#')) {
                break;
            }
            j += 1;
        }
        if let Some(end) = semi {
            let body = &input[i + 1..end];
            if let Some(ch) = decode_entity_body(body) {
                out.push_str(&input[last..i]);
                out.push(ch);
                i = end + 1;
                last = i;
                continue;
            }
        }
        i += 1;
    }

    if last == 0 {
        return input.to_owned();
    }
    out.push_str(&input[last..]);
    out
}

/// Escape text for HTML text nodes (`&`, `<`, `>`).
///
/// Quotes (`"`, `'`) are kept literal in text nodes, matching Zotero's editor
/// and `gpui-ui/src/itempane/noteHtml.ts`.
pub fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    push_escaped_html_text(&mut out, input);
    out
}

/// Append HTML-text-escaped `input` into `out`.
pub fn push_escaped_html_text(out: &mut String, input: &str) {
    let bytes = input.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let rep = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            _ => continue,
        };
        out.push_str(&input[last..i]);
        out.push_str(rep);
        last = i + 1;
    }
    out.push_str(&input[last..]);
}

/// Escape text for double-quoted HTML attribute values (`&`, `<`, `>`, `"`, `'`).
pub fn escape_html_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    push_escaped_html_attr(&mut out, input);
    out
}

/// Append HTML-attribute-escaped `input` into `out`.
pub fn push_escaped_html_attr(out: &mut String, input: &str) {
    let bytes = input.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let rep = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => continue,
        };
        out.push_str(&input[last..i]);
        out.push_str(rep);
        last = i + 1;
    }
    out.push_str(&input[last..]);
}

enum SchemeScan<'a> {
    /// No scheme separator `:` appeared before `/`, `?`, or `#` (relative URL, anchor, or query).
    Relative,
    /// Protocol-relative (`//host`, `/\host`) or leading-backslash URL.
    ProtocolRelative,
    /// Malformed scheme prefix (e.g. empty scheme before `:`).
    Invalid,
    /// Scheme found before `/`, `?`, or `#`; `buf[..len]` is ASCII-lowercased.
    Scheme {
        buf: [u8; 16],
        len: usize,
        overflow: bool,
        after_colon: &'a [u8],
    },
}

#[inline]
fn is_ignorable_url_byte(b: u8) -> bool {
    b <= 0x20 || b == 0x7f
}

#[inline]
fn trim_url(url: &str) -> &str {
    url.trim_matches(|c: char| c.is_whitespace() || c.is_control() || c == '\u{FEFF}')
}

/// Zero-allocation byte scan for a URL scheme before any `/`, `?`, or `#`,
/// ignoring embedded ASCII control/whitespace bytes that browsers skip when
/// parsing schemes (e.g. `java\tscript:`).
fn scan_scheme(bytes: &[u8]) -> SchemeScan<'_> {
    let mut buf = [0u8; 16];
    let mut len = 0usize;
    let mut overflow = false;
    let mut saw_first = false;

    for (i, &b) in bytes.iter().enumerate() {
        if is_ignorable_url_byte(b) {
            continue;
        }
        if !saw_first {
            saw_first = true;
            if b == b'\\' {
                return SchemeScan::ProtocolRelative;
            }
            if b == b'/' {
                for &next in &bytes[i + 1..] {
                    if is_ignorable_url_byte(next) {
                        continue;
                    }
                    return if next == b'/' || next == b'\\' {
                        SchemeScan::ProtocolRelative
                    } else {
                        SchemeScan::Relative
                    };
                }
                return SchemeScan::Relative;
            }
        }
        match b {
            b':' => {
                if len == 0 && !overflow {
                    return SchemeScan::Invalid;
                }
                return SchemeScan::Scheme {
                    buf,
                    len,
                    overflow,
                    after_colon: &bytes[i + 1..],
                };
            }
            b'/' | b'?' | b'#' => return SchemeScan::Relative,
            _ if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') => {
                if len < buf.len() {
                    buf[len] = b.to_ascii_lowercase();
                    len += 1;
                } else {
                    overflow = true;
                }
            }
            _ => return SchemeScan::Relative,
        }
    }
    SchemeScan::Relative
}

#[inline]
fn is_safe_data_image_mime(after_colon: &[u8]) -> bool {
    let mut mime = [0u8; 24];
    let mut len = 0usize;
    let mut saw_delim = false;
    for &b in after_colon {
        if is_ignorable_url_byte(b) {
            continue;
        }
        if b == b';' || b == b',' {
            saw_delim = true;
            break;
        }
        if len == mime.len() {
            return false;
        }
        mime[len] = b.to_ascii_lowercase();
        len += 1;
    }
    if !saw_delim {
        return false;
    }
    matches!(
        &mime[..len],
        b"image/png"
            | b"image/jpeg"
            | b"image/jpg"
            | b"image/gif"
            | b"image/webp"
            | b"image/avif"
            | b"image/bmp"
            | b"image/x-icon"
    )
}

/// Check whether a URL is safe for `<a href="...">` using a strict allowlist.
///
/// Permits relative URLs (excluding protocol-relative `//`), fragments, queries,
/// and the schemes `http`, `https`, `mailto`, `tel`, `zotero`, and `zinc`
/// (ASCII case-insensitive, stripping obfuscating control/whitespace characters).
#[inline]
pub fn is_safe_href(url: &str) -> bool {
    let trimmed = trim_url(url);
    if trimmed.is_empty() {
        return false;
    }
    match scan_scheme(trimmed.as_bytes()) {
        SchemeScan::Relative => true,
        SchemeScan::ProtocolRelative | SchemeScan::Invalid => false,
        SchemeScan::Scheme {
            buf,
            len,
            overflow,
            ..
        } => {
            !overflow
                && matches!(
                    &buf[..len],
                    b"http" | b"https" | b"mailto" | b"tel" | b"zotero" | b"zinc"
                )
        }
    }
}

/// Check whether a URL is safe for `<img src="...">` using a strict allowlist.
///
/// Permits relative URLs (excluding protocol-relative `//`), `http`, `https`,
/// and non-SVG raster `data:image/*` URIs (`png`, `jpeg`, `jpg`, `gif`, `webp`,
/// `avif`, `bmp`, `x-icon`). Rejects `data:image/svg+xml`, `zotero://`,
/// `zinc://`, `chrome:`, `resource:`, `file:`, `javascript:`, and all others.
#[inline]
pub fn is_safe_img_src(url: &str) -> bool {
    let trimmed = trim_url(url);
    if trimmed.is_empty() {
        return false;
    }
    match scan_scheme(trimmed.as_bytes()) {
        SchemeScan::Relative => true,
        SchemeScan::ProtocolRelative | SchemeScan::Invalid => false,
        SchemeScan::Scheme {
            buf,
            len,
            overflow,
            after_colon,
        } => {
            if overflow {
                return false;
            }
            match &buf[..len] {
                b"http" | b"https" => true,
                b"data" => is_safe_data_image_mime(after_colon),
                _ => false,
            }
        }
    }
}

/// Returns `true` if `html` only uses simple tags and attributes that survive
/// an HTML <-> Markdown roundtrip without losing Zotero annotations, citations,
/// images, styles, or sub/superscripts.
///
/// Mirrors `isSimpleNoteHtml` in `gpui-ui/src/itempane/noteHtml.ts`.
pub fn is_simple_note_html(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip HTML comments
        if bytes[i..].starts_with(b"<!--") {
            if let Some(end) = find_bytes(&bytes[i + 4..], b"-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        let Some(gt_rel) = find_tag_end(&bytes[i + 1..]) else {
            break;
        };
        let tag_end = i + 1 + gt_rel;
        let inner = html[i + 1..tag_end].trim();
        i = tag_end + 1;

        if inner.is_empty() || inner.starts_with('!') || inner.starts_with('?') {
            continue;
        }
        if let Some(closing) = inner.strip_prefix('/') {
            let name = closing
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if !name.is_empty() && !is_void_tag_ascii(name) {
                depth = depth.saturating_sub(1);
            }
            continue;
        }

        let self_closing = inner.ends_with('/');
        let inner = inner.trim_end_matches('/').trim_end();
        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        let tag = inner[..name_end].to_ascii_lowercase();
        let attr_str = inner[name_end..].trim();

        let ok_tag = matches!(
            tag.as_str(),
            "p" | "br"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "strong"
                | "b"
                | "em"
                | "i"
                | "s"
                | "strike"
                | "del"
                | "code"
                | "pre"
                | "a"
                | "ul"
                | "ol"
                | "li"
                | "blockquote"
                | "hr"
                | "div"
        );
        if !ok_tag {
            return false;
        }
        let is_top = depth == 0;
        if tag == "div" && !is_top {
            return false;
        }

        for (attr_name, _) in parse_raw_attributes(attr_str) {
            let allowed = match tag.as_str() {
                "a" => attr_name == "href",
                "ol" => attr_name == "start",
                "div" if is_top => attr_name == "data-schema-version" || attr_name == "class",
                _ => false,
            };
            if !allowed {
                return false;
            }
        }

        if !self_closing && !is_void_tag_ascii(&tag) {
            depth += 1;
        }
    }
    true
}

/// Extract Zotero's single top-level `<div ...>...</div>` wrapper if present.
///
/// Mirrors `noteWrapper` in `gpui-ui/src/itempane/noteHtml.ts`.
pub fn note_wrapper(html: &str) -> (&str, &str) {
    let trimmed = html.trim();
    if trimmed.len() < 11 {
        return ("", "");
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 5 || !bytes[..4].eq_ignore_ascii_case(b"<div") {
        return ("", "");
    }
    if !matches!(bytes[4], b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/') {
        return ("", "");
    }
    let Some(gt_rel) = find_tag_end(&bytes[4..]) else {
        return ("", "");
    };
    let open_end = 4 + gt_rel + 1;
    let open_tag = &trimmed[..open_end];
    if open_tag.ends_with("/>") {
        return ("", "");
    }
    if !trimmed.as_bytes()[trimmed.len().saturating_sub(6)..].eq_ignore_ascii_case(b"</div>") {
        return ("", "");
    }
    // Verify the opening <div> is not closed before the final </div>
    let mut depth = 1usize;
    let mut i = open_end;
    let end_limit = trimmed.len() - 6;
    while i < end_limit {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            if let Some(end) = find_bytes(&bytes[i + 4..], b"-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        let Some(end_rel) = find_tag_end(&bytes[i + 1..]) else {
            break;
        };
        let tag_body = trimmed[i + 1..i + 1 + end_rel].trim();
        i = i + 1 + end_rel + 1;
        if let Some(close) = tag_body.strip_prefix('/') {
            let name = close.trim();
            if name.eq_ignore_ascii_case("div") {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    // Closed before the end -> multiple top-level divs
                    return ("", "");
                }
            }
        } else if !tag_body.ends_with('/') {
            let name_end = tag_body
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(tag_body.len());
            if tag_body[..name_end].eq_ignore_ascii_case("div") {
                depth += 1;
            }
        }
    }
    if depth == 1 {
        (open_tag, "</div>")
    } else {
        ("", "")
    }
}

/// Fast single-pass extraction of `(plain_text, title)` from note HTML for bulk
/// note indexing.
///
/// - Strips `<script>...</script>`, `<style>...</style>`, HTML comments, tags,
///   and NUL bytes.
/// - Decodes HTML entities in a single pass.
/// - Collapses whitespace to single ASCII spaces in both `plain_text` and `title`.
/// - `title` is the first non-empty line/block (with `<br>` treated as space),
///   capped at [`MAX_NOTE_TITLE_CHARS`] (120) Unicode scalar values.
pub fn note_plain_text_and_title(html: &str) -> (String, String) {
    if html.is_empty() {
        return (String::new(), String::new());
    }

    let bytes = html.as_bytes();
    let mut plain = String::with_capacity(html.len().min(4096));
    let mut plain_in_ws = true;

    let mut title = String::with_capacity(MAX_NOTE_TITLE_CHARS.min(html.len()));
    let mut title_chars = 0usize;
    let mut title_in_ws = true;
    let mut title_done = false;

    let mut i = 0usize;

    let push_plain_space = |plain: &mut String, plain_in_ws: &mut bool| {
        if !*plain_in_ws {
            plain.push(' ');
            *plain_in_ws = true;
        }
    };

    let push_title_space =
        |title: &mut String, title_chars: &mut usize, title_in_ws: &mut bool, title_done: &mut bool| {
            if !*title_done && !*title_in_ws {
                if *title_chars < MAX_NOTE_TITLE_CHARS {
                    title.push(' ');
                    *title_chars += 1;
                    *title_in_ws = true;
                } else {
                    *title_done = true;
                }
            }
        };

    let push_char = |ch: char,
                     plain: &mut String,
                     plain_in_ws: &mut bool,
                     title: &mut String,
                     title_chars: &mut usize,
                     title_in_ws: &mut bool,
                     title_done: &mut bool| {
        if ch == '\0' {
            return;
        }
        if ch == '\n' || ch == '\r' {
            push_plain_space(plain, plain_in_ws);
            if !*title_done && !title.is_empty() {
                *title_done = true;
            }
            return;
        }
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            push_plain_space(plain, plain_in_ws);
            push_title_space(title, title_chars, title_in_ws, title_done);
            return;
        }
        plain.push(ch);
        *plain_in_ws = false;
        if !*title_done {
            if *title_chars < MAX_NOTE_TITLE_CHARS {
                title.push(ch);
                *title_chars += 1;
                *title_in_ws = false;
            } else {
                *title_done = true;
            }
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' {
            // HTML comment <!-- ... -->
            if bytes[i..].starts_with(b"<!--") {
                if let Some(end) = find_bytes(&bytes[i + 4..], b"-->") {
                    i = i + 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }

            // Skip <script>...</script> and <style>...</style> blocks
            if let Some(skip_end) = skip_raw_block(bytes, i) {
                push_plain_space(&mut plain, &mut plain_in_ws);
                i = skip_end;
                continue;
            }

            // Regular HTML tag
            if let Some(gt_rel) = find_tag_end(&bytes[i + 1..]) {
                let tag_body = html[i + 1..i + 1 + gt_rel].trim();
                i = i + 1 + gt_rel + 1;

                let is_closing = tag_body.starts_with('/');
                let name_slice = tag_body.trim_start_matches('/').trim_end_matches('/');
                let name_end = name_slice
                    .find(|c: char| c.is_ascii_whitespace() || c == '/')
                    .unwrap_or(name_slice.len());
                let name = &name_slice[..name_end];

                if name.eq_ignore_ascii_case("br") {
                    push_plain_space(&mut plain, &mut plain_in_ws);
                    push_title_space(
                        &mut title,
                        &mut title_chars,
                        &mut title_in_ws,
                        &mut title_done,
                    );
                } else if is_block_boundary_tag(name) {
                    push_plain_space(&mut plain, &mut plain_in_ws);
                    if is_closing && !title_done && !title.is_empty() {
                        title_done = true;
                    } else if !is_closing && name.eq_ignore_ascii_case("hr") && !title.is_empty() {
                        title_done = true;
                    }
                }
                continue;
            }
        }

        if b == b'&' {
            let max_end = (i + 34).min(bytes.len());
            let mut semi = None;
            let mut j = i + 1;
            while j < max_end {
                let c = bytes[j];
                if c == b';' {
                    semi = Some(j);
                    break;
                }
                if !(c.is_ascii_alphanumeric() || (j == i + 1 && c == b'#')) {
                    break;
                }
                j += 1;
            }
            if let Some(end) = semi {
                let body = &html[i + 1..end];
                if let Some(ch) = decode_entity_body(body) {
                    push_char(
                        ch,
                        &mut plain,
                        &mut plain_in_ws,
                        &mut title,
                        &mut title_chars,
                        &mut title_in_ws,
                        &mut title_done,
                    );
                    i = end + 1;
                    continue;
                }
            }
        }

        if b < 0x80 {
            push_char(
                b as char,
                &mut plain,
                &mut plain_in_ws,
                &mut title,
                &mut title_chars,
                &mut title_in_ws,
                &mut title_done,
            );
            i += 1;
        } else {
            let ch = html[i..].chars().next().unwrap();
            push_char(
                ch,
                &mut plain,
                &mut plain_in_ws,
                &mut title,
                &mut title_chars,
                &mut title_in_ws,
                &mut title_done,
            );
            i += ch.len_utf8();
        }
    }

    if plain.ends_with(' ') {
        plain.pop();
    }
    if title.ends_with(' ') {
        title.pop();
    }
    (plain, title)
}

/// Find the closing `>` of a tag, skipping over quoted attribute values.
pub(crate) fn find_tag_end(bytes: &[u8]) -> Option<usize> {
    let mut quote: u8 = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

/// Find first occurrence of `needle` inside `haystack`.
pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// If `bytes[start..]` begins a `<script`, `<style`, `<noscript`, or
/// `<template` opening tag, return the byte offset immediately after its
/// matching closing tag (or `bytes.len()` if unclosed).
pub(crate) fn skip_raw_block(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'<' {
        return None;
    }
    let rest = &bytes[start + 1..];
    let (tag_len, close_tag): (usize, &[u8]) =
        if rest.len() >= 6 && rest[..6].eq_ignore_ascii_case(b"script") {
            (6, b"</script")
        } else if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"style") {
            (5, b"</style")
        } else if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case(b"noscript") {
            (8, b"</noscript")
        } else if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case(b"template") {
            (8, b"</template")
        } else {
            return None;
        };

    // Ensure tag name boundary
    if rest.len() > tag_len
        && !matches!(
            rest[tag_len],
            b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/'
        )
    {
        return None;
    }

    let Some(open_gt) = find_tag_end(rest) else {
        return Some(bytes.len());
    };
    let open_end = start + 1 + open_gt + 1;
    // Self-closing <script ... />
    if open_gt > 0 && rest[open_gt - 1] == b'/' {
        return Some(open_end);
    }

    let mut j = open_end;
    while j + close_tag.len() <= bytes.len() {
        if bytes[j] == b'<'
            && bytes[j + 1] == b'/'
            && bytes[j..j + close_tag.len()].eq_ignore_ascii_case(close_tag)
        {
            let after = j + close_tag.len();
            if after < bytes.len() {
                if let Some(rel_gt) = bytes[after..].iter().position(|&b| b == b'>') {
                    // Only accept whitespace between tag name and '>'
                    if bytes[after..after + rel_gt]
                        .iter()
                        .all(|b| b.is_ascii_whitespace())
                    {
                        return Some(after + rel_gt + 1);
                    }
                }
            }
        }
        j += 1;
    }
    Some(bytes.len())
}

pub(crate) fn is_void_tag_ascii(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("br")
        || tag.eq_ignore_ascii_case("hr")
        || tag.eq_ignore_ascii_case("img")
        || tag.eq_ignore_ascii_case("input")
        || tag.eq_ignore_ascii_case("meta")
        || tag.eq_ignore_ascii_case("link")
        || tag.eq_ignore_ascii_case("wbr")
        || tag.eq_ignore_ascii_case("area")
        || tag.eq_ignore_ascii_case("base")
        || tag.eq_ignore_ascii_case("col")
        || tag.eq_ignore_ascii_case("embed")
        || tag.eq_ignore_ascii_case("param")
        || tag.eq_ignore_ascii_case("source")
        || tag.eq_ignore_ascii_case("track")
}

fn is_block_boundary_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("p")
        || tag.eq_ignore_ascii_case("div")
        || tag.eq_ignore_ascii_case("h1")
        || tag.eq_ignore_ascii_case("h2")
        || tag.eq_ignore_ascii_case("h3")
        || tag.eq_ignore_ascii_case("h4")
        || tag.eq_ignore_ascii_case("h5")
        || tag.eq_ignore_ascii_case("h6")
        || tag.eq_ignore_ascii_case("li")
        || tag.eq_ignore_ascii_case("ul")
        || tag.eq_ignore_ascii_case("ol")
        || tag.eq_ignore_ascii_case("blockquote")
        || tag.eq_ignore_ascii_case("pre")
        || tag.eq_ignore_ascii_case("hr")
        || tag.eq_ignore_ascii_case("tr")
        || tag.eq_ignore_ascii_case("td")
        || tag.eq_ignore_ascii_case("th")
        || tag.eq_ignore_ascii_case("table")
        || tag.eq_ignore_ascii_case("thead")
        || tag.eq_ignore_ascii_case("tbody")
        || tag.eq_ignore_ascii_case("tfoot")
        || tag.eq_ignore_ascii_case("section")
        || tag.eq_ignore_ascii_case("article")
        || tag.eq_ignore_ascii_case("header")
        || tag.eq_ignore_ascii_case("footer")
        || tag.eq_ignore_ascii_case("details")
        || tag.eq_ignore_ascii_case("summary")
        || tag.eq_ignore_ascii_case("dt")
        || tag.eq_ignore_ascii_case("dd")
}

/// Parse HTML attribute pairs `(lowercase_name, decoded_value)` from the
/// attribute portion of an opening tag.
pub(crate) fn parse_raw_attributes(attr_str: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = attr_str.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let name = attr_str[name_start..i].to_ascii_lowercase();

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let raw = &attr_str[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                decode_html_entities(raw)
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                decode_html_entities(&attr_str[val_start..i])
            }
        } else {
            String::new()
        };

        attrs.push((name, value));
    }
    attrs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn href_allowlist_accepts_safe_urls_and_rejects_disallowed_schemes() {
        for ok in [
            "http://example.com",
            "HTTPS://example.org/paper?a=1#top",
            "mailto:author@example.org",
            "tel:+1-555-0100",
            "zotero://select/library/items/ABCD1234",
            "ZINC://open/item/ABCD1234",
            "/relative/path",
            "relative/path.html",
            "./sibling.html",
            "../parent.html",
            "#section-2",
            "?page=3",
            "/",
            "  https://example.com  ",
        ] {
            assert!(is_safe_href(ok), "expected is_safe_href to allow {ok:?}");
        }

        for bad in [
            "",
            "   \t\n\u{FEFF}",
            "javascript:alert(1)",
            "JaVa\tScRiPt:alert(1)",
            "\x01\x02java\nscript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>alert(1)</script>",
            "data:image/png;base64,iVBORw0KGgo=",
            "file:///etc/passwd",
            "ChRoMe://settings",
            "chrome-extension://abcdef",
            "resource://gre/modules",
            "ms-msdt:/id PCWDiagnostic",
            "smb://server/share/file",
            "ftp://example.com/file",
            "//evil.example/path",
            "/\\evil.example/path",
            "\\evil.example\\path",
            "  / /evil.example/path",
            "://missing-scheme",
            "abcdefghijklmnopqr://too-long",
        ] {
            assert!(!is_safe_href(bad), "expected is_safe_href to reject {bad:?}");
        }
    }

    #[test]
    fn img_src_allowlist_accepts_safe_images_and_rejects_svg_and_app_schemes() {
        for ok in [
            "http://example.com/a.png",
            "HTTPS://cdn.example.org/fig.webp",
            "/images/fig.png",
            "images/fig.jpg",
            "./fig.png",
            "?asset=1",
            "data:image/png;base64,AAAA",
            "DATA:IMAGE/JPEG;base64,AAAA",
            "data:image/jpg;base64,AAAA",
            "data:image/gif;base64,AAAA",
            "data:image/webp;base64,AAAA",
            "data:image/avif;base64,AAAA",
            "data:image/bmp;base64,AAAA",
            "data:image/x-icon;base64,AAAA",
            "data:\timage/png;base64,AAAA",
            "data:image/png,rawbytes",
        ] {
            assert!(is_safe_img_src(ok), "expected is_safe_img_src to allow {ok:?}");
        }

        for bad in [
            "",
            "   ",
            "zotero://select/library/items/ABCD1234",
            "zinc://open/item/ABCD1234",
            "mailto:author@example.org",
            "tel:+123456",
            "ChRoMe://settings/icon.png",
            "resource://gre/chrome/icon.png",
            "file:///etc/passwd",
            "ms-msdt:/id",
            "smb://server/share/img.png",
            "ftp://example.com/img.png",
            "javascript:alert(1)",
            "java\tscript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>alert(1)</script>",
            "data:image/svg+xml,<svg onload=alert(1)>",
            "data:image/SVG+XML;base64,AAAA",
            "data:\timage/svg+xml,<svg>",
            "data:image/svg%2bxml,<svg>",
            "data:image/png+svg;base64,AAAA",
            "data:image/png",
            "//evil.example/tracker.png",
            "/\\evil.example/tracker.png",
            "\\evil.example\\tracker.png",
            "://missing-scheme",
        ] {
            assert!(
                !is_safe_img_src(bad),
                "expected is_safe_img_src to reject {bad:?}"
            );
        }
    }
}
