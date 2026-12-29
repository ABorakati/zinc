//! Fail-closed Markdown, citation, link, display-text, and image security policy.
//!
//! Untrusted plugin and agent output must never:
//! - parse raw HTML blocks or inline HTML tags,
//! - trigger HTTP, filesystem, or inline `data:` image loads/decodes,
//! - open arbitrary external URLs (`App::open_url` is never invoked),
//! - spoof UI labels/reviews with control or bidi override characters, or
//! - emit citation activation events for malformed or broker-untrusted keys.

use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use gpui::{ClickEvent, MouseButton};

use crate::contract::{
    ChatSourceSpec, SafeCitationTarget, TrustedCitations, is_valid_citation_locator,
    is_valid_item_key,
};

/// Maximum blockquote nesting depth preserved when sanitizing untrusted Markdown.
const MAX_BLOCKQUOTE_DEPTH: usize = 32;

/// Validates a citation URI strictly.
///
/// Only `cite:<8-char uppercase ASCII alphanumeric item key>` with an optional
/// `#<locator>` matching [`is_valid_citation_locator`] (`L120`, `L120-L124`,
/// `fig=2`, `fig=S1`, `tbl=1`, `p=4`) is accepted. Every other scheme (`http:`,
/// `https:`, `file:`, `javascript:`, `data:`, relative paths, whitespace,
/// control characters, or overlong strings) is rejected.
pub fn parse_safe_citation_uri(raw: &str) -> Option<SafeCitationTarget> {
    if raw.len() > 64
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }
    let rest = raw.strip_prefix("cite:")?;
    let (item_key, locator) = match rest.split_once('#') {
        Some((k, frag)) => (k, Some(frag)),
        None => (rest, None),
    };
    if !is_valid_item_key(item_key) {
        return None;
    }
    let validated_locator = match locator {
        None => None,
        Some(frag) => {
            if !is_valid_citation_locator(frag) {
                return None;
            }
            Some(frag.to_owned())
        }
    };
    Some(SafeCitationTarget {
        item_key: item_key.to_owned(),
        locator: validated_locator,
    })
}

/// Validates that `raw` is both a syntactically safe `cite:` URI AND approved
/// by the broker-supplied [`TrustedCitations`] allowlist.
pub fn parse_trusted_citation_uri(
    raw: &str,
    trusted: &TrustedCitations,
) -> Option<SafeCitationTarget> {
    let target = parse_safe_citation_uri(raw)?;
    trusted.allows(&target).then_some(target)
}

/// Validates that a structured source entry has a syntactically safe key/locator
/// AND belongs to the broker-supplied [`TrustedCitations`] allowlist.
pub fn validate_trusted_source(
    source: &ChatSourceSpec,
    trusted: &TrustedCitations,
) -> Option<SafeCitationTarget> {
    let target = source.to_safe_target()?;
    trusted.allows(&target).then_some(target)
}

/// Strips control characters and Unicode bidi override/isolate code points from
/// untrusted display strings (titles, snippets, proposal previews, rationales),
/// bounding output length on a UTF-8 character boundary.
pub fn sanitize_display_text(raw: &str, max_bytes: usize, allow_newlines: bool) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    let mut truncated = false;
    for ch in raw.chars() {
        let is_bidi_or_format = matches!(
            ch,
            '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{061C}'
                | '\u{FEFF}'
        );
        if is_bidi_or_format {
            continue;
        }
        if ch.is_control() {
            if allow_newlines && matches!(ch, '\n' | '\t') {
                // Keep readable whitespace in multiline previews.
            } else {
                continue;
            }
        }
        if out.len() + ch.len_utf8() > max_bytes {
            truncated = true;
            break;
        }
        out.push(ch);
    }
    if truncated && out.len() + '…'.len_utf8() <= max_bytes {
        out.push('…');
    } else if truncated {
        while out.len() + '…'.len_utf8() > max_bytes && !out.is_empty() {
            out.pop();
        }
        if out.len() + '…'.len_utf8() <= max_bytes {
            out.push('…');
        }
    }
    out
}

/// Returns `true` only for intentional primary activation clicks/taps/keys.
/// Secondary/middle clicks never emit citation activation events.
pub fn is_primary_activation(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => click.up.button == MouseButton::Left,
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

/// Bounded diagnostic record of image URIs blocked by policy.
#[derive(Clone)]
pub struct BlockedImageLog {
    max_entries: usize,
    total_blocked: Arc<AtomicUsize>,
    samples: Arc<Mutex<Vec<String>>>,
}

impl BlockedImageLog {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            total_blocked: Arc::new(AtomicUsize::new(0)),
            samples: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn record(&self, uri: &str) {
        self.total_blocked.fetch_add(1, Ordering::Relaxed);
        if self.max_entries == 0 {
            return;
        }
        let mut guard = self.samples.lock().unwrap_or_else(|p| p.into_inner());
        if guard.len() < self.max_entries && !guard.iter().any(|existing| existing == uri) {
            guard.push(uri.to_owned());
        }
    }

    pub fn total_blocked(&self) -> usize {
        self.total_blocked.load(Ordering::Relaxed)
    }

    pub fn samples(&self) -> Vec<String> {
        self.samples
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

/// Sanitizes untrusted Markdown before passing it to Ely's `MarkdownRenderer`:
/// - Strips control and bidi override characters (keeps `\n`, `\t`).
/// - Outside fenced code blocks, escapes raw `<` so raw HTML tags (`<script>`,
///   `<img>`, `<a>`, `<iframe>`) and autolinks (`<https://...>`) render as inert text.
/// - Strips all Markdown images `![alt](url)` and logs every blocked URI into
///   `blocked_images`.
/// - Resolves reference links (`[ref]: url`) and inline links (`[label](url)`):
///   only broker-trusted `cite:<KEY>[#p=<PAGE>]` targets remain clickable links;
///   every other URL is flattened to its plain label text.
/// - Caps blockquote nesting at [`MAX_BLOCKQUOTE_DEPTH`].
pub fn sanitize_untrusted_markdown(
    raw: &str,
    trusted: &TrustedCitations,
    blocked_images: &BlockedImageLog,
) -> String {
    let cleaned = sanitize_display_text(raw, raw.len().saturating_add(16), true);

    // First pass: collect reference link definitions so `[text][ref]` resolves safely.
    let mut ref_defs: BTreeMap<String, String> = BTreeMap::new();
    let mut body_lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    for line in cleaned.split('\n') {
        let trimmed_start = line.trim_start();
        if let Some((ch, count)) = fence_marker(trimmed_start) {
            if !in_fence {
                in_fence = true;
                fence_char = ch;
                fence_len = count;
            } else if ch == fence_char && count >= fence_len {
                in_fence = false;
            }
            body_lines.push(line.to_owned());
            continue;
        }
        if !in_fence && let Some((label, url)) = parse_ref_def(trimmed_start) {
            ref_defs.insert(label.to_ascii_lowercase(), url.to_owned());
            continue;
        }
        body_lines.push(line.to_owned());
    }

    // Second pass: sanitize lines outside fenced code blocks and closed display math blocks.
    let mut out = String::with_capacity(cleaned.len());
    in_fence = false;
    let mut math_block_close: Option<&'static str> = None;
    for (idx, line) in body_lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed_start = line.trim_start();
        if math_block_close.is_none()
            && let Some((ch, count)) = fence_marker(trimmed_start)
        {
            if !in_fence {
                in_fence = true;
                fence_char = ch;
                fence_len = count;
            } else if ch == fence_char && count >= fence_len {
                in_fence = false;
            }
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        if let Some(close_tok) = math_block_close {
            out.push_str(line);
            if line_closes_math_block(trimmed_start, close_tok) {
                math_block_close = None;
            }
            continue;
        }
        if let Some(close_tok) = line_opens_closed_math_block(&body_lines, idx) {
            math_block_close = Some(close_tok);
            out.push_str(line);
            continue;
        }

        let capped = cap_blockquote_depth(line, MAX_BLOCKQUOTE_DEPTH);
        let sanitized = sanitize_inline_markdown(&capped, trusted, &ref_defs, blocked_images);
        out.push_str(&sanitized);
    }

    out
}

/// Strips optional blockquote markers (`> `) and leading spaces from a line.
fn strip_quote_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
        } else {
            return trimmed;
        }
    }
}

/// Returns the closing token (`"$$"` or `"\\]"`) when `body_lines[idx]` opens a multi-line
/// display math block that actually closes before EOF or a fenced code block.
fn line_opens_closed_math_block(body_lines: &[String], idx: usize) -> Option<&'static str> {
    let trimmed = strip_quote_prefix(&body_lines[idx]);
    let (open_tok, close_tok) = if trimmed.starts_with("$$") {
        ("$$", "$$")
    } else if trimmed.starts_with("\\[") {
        ("\\[", "\\]")
    } else {
        return None;
    };
    let rest = &trimmed[open_tok.len()..];
    // Single-line `$$...$$` or `\[...\]` is handled inline, not as a multi-line block.
    if find_unescaped_token(rest, close_tok).is_some() {
        return None;
    }
    for future in &body_lines[idx + 1..] {
        let f_trimmed = strip_quote_prefix(future);
        if fence_marker(f_trimmed).is_some() {
            return None;
        }
        if line_closes_math_block(f_trimmed, close_tok) {
            return Some(close_tok);
        }
    }
    None
}

fn line_closes_math_block(trimmed_start: &str, close_tok: &str) -> bool {
    let stripped = strip_quote_prefix(trimmed_start);
    find_unescaped_token(stripped, close_tok).is_some()
}

fn find_unescaped_token(s: &str, tok: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let tbytes = tok.as_bytes();
    let mut i = 0;
    while i + tbytes.len() <= bytes.len() {
        if bytes[i] == b'\\' {
            if tok.starts_with('\\') && &bytes[i..i + tbytes.len()] == tbytes {
                return Some(i);
            }
            i += 2;
            continue;
        }
        if &bytes[i..i + tbytes.len()] == tbytes {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Finds the closing byte offset (exclusive) of a `\( ... \)` or `\[ ... \]` math span starting at
/// `start` (where `s[start..]` begins with `\(` or `\[`). Stops at blank lines if `same_paragraph`
/// is true and never crosses fenced code lines.
pub(crate) fn find_bracket_math_end(
    s: &str,
    start: usize,
    close_second: u8,
    same_paragraph: bool,
) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start + 2;
    let mut has_non_ws = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            if same_paragraph && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                return None;
            }
            let next_line = strip_quote_prefix(&s[i + 1..]);
            if fence_marker(next_line).is_some() {
                return None;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] == close_second {
                return has_non_ws.then_some(i + 2);
            }
            // Skip escaped pair (e.g. `\\`, `\)`, `\]`, `\$`) so `\\]` is not a closer.
            has_non_ws = true;
            i += 2;
            continue;
        }
        if !b.is_ascii_whitespace() {
            has_non_ws = true;
        }
        i += 1;
    }
    None
}

/// Returns `true` when the text inside `$...$` starting with an ASCII digit looks like a currency
/// amount in prose (e.g. `$100 per patient ($p`) rather than a mathematical expression.
pub(crate) fn looks_like_currency_span(inner: &str) -> bool {
    let bytes = inner.as_bytes();
    let Some(&first) = bytes.first() else {
        return true;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    // Ending with an opening delimiter or range punctuation (e.g. `100 per patient (` or `10-`)
    // means the closing `$` belongs to a following price or formula, not this number.
    if let Some(last_ch) = inner.chars().next_back()
        && matches!(
            last_ch,
            '(' | '[' | '-' | '\u{2013}' | '\u{2014}' | '/' | ',' | ';' | ':'
        )
    {
        return true;
    }
    let has_ws = bytes.iter().any(u8::is_ascii_whitespace);
    if !has_ws {
        return false;
    }
    let has_math_syntax = inner.chars().any(|c| {
        matches!(
            c,
            '\\' | '^'
                | '_'
                | '='
                | '<'
                | '>'
                | '+'
                | '*'
                | '{'
                | '}'
                | '|'
                | '~'
                | '\u{00D7}'
                | '\u{00B1}'
                | '\u{2264}'
                | '\u{2265}'
                | '\u{2248}'
                | '\u{2260}'
        )
    });
    if !has_math_syntax {
        return true;
    }
    // Reject prose containing two or more plain multi-letter words (e.g. `million to`).
    let mut consecutive_words = 0usize;
    for tok in inner.split_whitespace() {
        let word = tok.trim_matches(|c: char| !c.is_ascii_alphabetic());
        if word.len() >= 2 && tok.bytes().all(|b| b.is_ascii_alphabetic() || matches!(b, b',' | b'.' | b';' | b':' | b'(' | b')' | b'-')) {
            consecutive_words += 1;
            if consecutive_words >= 2 {
                return true;
            }
        } else {
            consecutive_words = 0;
        }
    }
    false
}

/// Finds the closing byte offset (exclusive) of a single-dollar `$ ... $` inline math span
/// starting at `start` (where `s.as_bytes()[start] == b'$'` and `start + 1` is not `$`).
/// Returns `None` for currency prices, unclosed spans, or spans crossing blank lines/code.
pub(crate) fn find_inline_dollar_math_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let next = *bytes.get(start + 1)?;
    if next == b'$' || next.is_ascii_whitespace() {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                return None;
            }
            let next_line = strip_quote_prefix(&s[i + 1..]);
            if fence_marker(next_line).is_some() {
                return None;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'`' {
            return None;
        }
        if b == b'$' {
            // Double `$$` inside cannot close a single-dollar math span.
            if bytes.get(i + 1) == Some(&b'$') {
                return None;
            }
            // Closing `$` cannot follow whitespace (e.g. `$10 to $20` or `$50 and $p`).
            if bytes[i - 1].is_ascii_whitespace() {
                return None;
            }
            // Pandoc/GitHub rule: closing `$` followed immediately by a digit is currency
            // (e.g. `$10-$20`, `$450 ($320`).
            if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return None;
            }
            let inner = &s[start + 1..i];
            if inner.is_empty() || looks_like_currency_span(inner) {
                return None;
            }
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Finds the closing byte offset (exclusive) of a `$$ ... $$` display math span starting at
/// `start`. Stops before fenced code blocks.
pub(crate) fn find_display_dollar_math_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'$') || bytes.get(start + 1) != Some(&b'$') {
        return None;
    }
    let mut i = start + 2;
    let mut has_non_ws = false;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            let next_line = strip_quote_prefix(&s[i + 1..]);
            if fence_marker(next_line).is_some() {
                return None;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            has_non_ws = true;
            i += 2;
            continue;
        }
        if b == b'$' && bytes[i + 1] == b'$' {
            return has_non_ws.then_some(i + 2);
        }
        if !b.is_ascii_whitespace() {
            has_non_ws = true;
        }
        i += 1;
    }
    None
}

pub(crate) fn fence_marker(trimmed_start: &str) -> Option<(char, usize)> {
    let ch = trimmed_start.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed_start.chars().take_while(|&c| c == ch).count();
    (count >= 3).then_some((ch, count))
}

fn parse_ref_def(trimmed_start: &str) -> Option<(&str, &str)> {
    let rest = trimmed_start.strip_prefix('[')?;
    let close = rest.find("]:")?;
    let label = rest[..close].trim();
    if label.is_empty() {
        return None;
    }
    let after = rest[close + 2..].trim();
    let url = after.split_whitespace().next()?;
    let url = url.trim_matches(|c| c == '<' || c == '>');
    (!url.is_empty()).then_some((label, url))
}

fn cap_blockquote_depth(line: &str, max_depth: usize) -> String {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut depth = 0;
    let mut out = String::with_capacity(line.len());
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'>' {
            depth += 1;
            if depth <= max_depth {
                out.push('>');
            }
            i += 1;
            if i < bytes.len() && bytes[i] == b' ' {
                if depth <= max_depth {
                    out.push(' ');
                }
                i += 1;
            }
        } else if b == b' ' && depth == 0 {
            out.push(' ');
            i += 1;
        } else {
            break;
        }
    }
    out.push_str(&line[i..]);
    out
}

fn sanitize_inline_markdown(
    line: &str,
    trusted: &TrustedCitations,
    ref_defs: &BTreeMap<String, String>,
    blocked_images: &BlockedImageLog,
) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut i = 0;
    let mut in_code_span = false;

    while i < chars.len() {
        let (byte_pos, ch) = chars[i];
        if ch == '`' {
            in_code_span = !in_code_span;
            out.push(ch);
            i += 1;
            continue;
        }
        if in_code_span {
            out.push(ch);
            i += 1;
            continue;
        }

        // Preserve closed math spans so `<` inside formulas like `$a < b$` stays intact.
        if ch == '\\' && i + 1 < chars.len() {
            let next_ch = chars[i + 1].1;
            if next_ch == '\\' || next_ch == '$' {
                out.push('\\');
                out.push(next_ch);
                i += 2;
                continue;
            }
            if matches!(next_ch, '(' | '[') {
                let close_second = if next_ch == '(' { b')' } else { b']' };
                if let Some(end) = find_bracket_math_end(line, byte_pos, close_second, true) {
                    out.push_str(&line[byte_pos..end]);
                    while i < chars.len() && chars[i].0 < end {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        if ch == '$' {
            let is_display = i + 1 < chars.len() && chars[i + 1].1 == '$';
            let math_end = if is_display {
                find_display_dollar_math_end(line, byte_pos)
            } else {
                find_inline_dollar_math_end(line, byte_pos)
            };
            if let Some(end) = math_end {
                out.push_str(&line[byte_pos..end]);
                while i < chars.len() && chars[i].0 < end {
                    i += 1;
                }
                continue;
            }
        }

        // Neutralize raw HTML tags and autolinks completely.
        if ch == '<' {
            out.push('\\');
            out.push('<');
            i += 1;
            continue;
        }

        // Image: `![alt](url)` or `![alt][ref]` -> drop image and record blocked URI.
        if ch == '!' && i + 1 < chars.len() && chars[i + 1].1 == '[' {
            let rest = &line[byte_pos + 2..];
            if let Some((alt, url, consumed)) = parse_link_or_image_tail(rest, ref_defs) {
                blocked_images.record(url.trim());
                if !alt.is_empty() {
                    out.push_str(alt);
                }
                let advance_to = byte_pos + 2 + consumed;
                while i < chars.len() && chars[i].0 < advance_to {
                    i += 1;
                }
                continue;
            }
        }

        // Link: `[label](url)` or `[label][ref]` -> keep only trusted cite: targets.
        if ch == '[' {
            let rest = &line[byte_pos + 1..];
            if let Some((label, url, consumed)) = parse_link_or_image_tail(rest, ref_defs) {
                if let Some(target) = parse_trusted_citation_uri(url.trim(), trusted) {
                    out.push('[');
                    out.push_str(label);
                    out.push_str("](");
                    out.push_str(&target.canonical_uri());
                    out.push(')');
                } else {
                    out.push_str(label);
                }
                let advance_to = byte_pos + 1 + consumed;
                while i < chars.len() && chars[i].0 < advance_to {
                    i += 1;
                }
                continue;
            }
        }

        out.push(ch);
        i += 1;
    }

    out
}

/// Parses `label](url)` or `label][ref]` starting immediately after `[`.
fn parse_link_or_image_tail<'a>(
    rest: &'a str,
    ref_defs: &'a BTreeMap<String, String>,
) -> Option<(&'a str, &'a str, usize)> {
    let close_bracket = rest.find(']')?;
    let label = &rest[..close_bracket];
    let after_label = &rest[close_bracket + 1..];
    if let Some(url_rest) = after_label.strip_prefix('(') {
        let close_paren = url_rest.find(')')?;
        let raw_target = url_rest[..close_paren].trim();
        // Strip optional markdown title `"..."` after URL.
        let url = raw_target.split_whitespace().next().unwrap_or("");
        let url = url.trim_matches(|c| c == '<' || c == '>');
        let consumed = close_bracket + 1 + 1 + close_paren + 1;
        return Some((label, url, consumed));
    }
    if let Some(ref_rest) = after_label.strip_prefix('[') {
        let close_ref = ref_rest.find(']')?;
        let ref_key = ref_rest[..close_ref].trim();
        let key = if ref_key.is_empty() { label } else { ref_key };
        let url = ref_defs
            .get(&key.to_ascii_lowercase())
            .map(String::as_str)
            .unwrap_or("");
        let consumed = close_bracket + 1 + 1 + close_ref + 1;
        return Some((label, url, consumed));
    }
    None
}

/// One parsed inline segment of a sanitized assistant message line/paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineMessageSegment {
    Text(String),
    Citation {
        target: SafeCitationTarget,
        label: String,
    },
}

/// Splits a single already-sanitized paragraph (outside fenced code blocks)
/// into alternating plain text and trusted `cite:` link segments so the sidebar
/// can render inline citation chips and hover cards.
pub fn split_inline_citations(
    paragraph: &str,
    trusted: &TrustedCitations,
) -> Vec<InlineMessageSegment> {
    let mut segments = Vec::new();
    let mut buf = String::new();
    let bytes = paragraph.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            buf.push_str(&paragraph[start..i]);
            continue;
        }
        if bytes[i] == b'[' {
            let rest = &paragraph[i + 1..];
            let empty_refs = BTreeMap::new();
            if let Some((label, url, consumed)) = parse_link_or_image_tail(rest, &empty_refs)
                && let Some(target) = parse_trusted_citation_uri(url.trim(), trusted)
            {
                if !buf.is_empty() {
                    segments.push(InlineMessageSegment::Text(std::mem::take(&mut buf)));
                }
                segments.push(InlineMessageSegment::Citation {
                    target,
                    label: label.to_owned(),
                });
                i += 1 + consumed;
                continue;
            }
        }
        let ch = paragraph[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        segments.push(InlineMessageSegment::Text(buf));
    }
    segments
}
