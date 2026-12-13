//! Loss-minimizing round-trip `.bib` parser and surgical merger.
//!
//! Preserves `@preamble`, `@string`, `@comment`, `% ...` line comments, whitespace,
//! untouched entries byte-for-byte, and unknown/custom fields (such as `bdsk-url-1`,
//! `file`, `groups`, `eprint`, `archiveprefix`, `keywords`, and BibTeX macros).

use std::collections::{HashMap, HashSet};

/// A contiguous segment of a `.bib` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BibSegment {
    /// Comments, `@preamble`, `@string`, `@comment`, and interstitial whitespace preserved verbatim.
    Verbatim(String),
    /// A regular bibliographic entry (`@type{citekey, ...}` or `@type(citekey, ...)`).
    Entry(LiveBibEntry),
}

/// A parsed Bib(La)TeX entry retaining its exact original text and raw field values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBibEntry {
    /// Lowercase entry type (e.g. `"article"`, `"book"`, `"inproceedings"`).
    pub entry_type: String,
    /// Trimmed original citation key.
    pub citekey: String,
    /// Exact original BibTeX text of this entry (`@type{key, ...}`).
    pub raw_source: String,
    /// Parsed lowercase field name + raw value expression in source order.
    pub fields: Vec<(String, String)>,
}

/// A parsed `.bib` document whose segments concatenate back to the exact input text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveBibDocument {
    pub segments: Vec<BibSegment>,
}

impl LiveBibDocument {
    /// Concatenates all segments losslessly (`parse_live_bib(s).serialize() == s`).
    pub fn serialize(&self) -> String {
        let cap: usize = self
            .segments
            .iter()
            .map(|seg| match seg {
                BibSegment::Verbatim(s) => s.len(),
                BibSegment::Entry(e) => e.raw_source.len(),
            })
            .sum();
        let mut out = String::with_capacity(cap);
        for seg in &self.segments {
            match seg {
                BibSegment::Verbatim(s) => out.push_str(s),
                BibSegment::Entry(e) => out.push_str(&e.raw_source),
            }
        }
        out
    }

    /// Iterates over all parsed regular entries in document order.
    pub fn entries(&self) -> impl Iterator<Item = &LiveBibEntry> {
        self.segments.iter().filter_map(|seg| match seg {
            BibSegment::Entry(e) => Some(e),
            BibSegment::Verbatim(_) => None,
        })
    }
}

/// Fast FNV-1a 64-bit content fingerprint with zero cryptographic overhead.
pub fn content_fingerprint(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[inline]
fn next_char_len(s: &str, pos: usize) -> usize {
    let b = s.as_bytes();
    if pos >= b.len() {
        return 0;
    }
    if b[pos] < 0x80 {
        1
    } else {
        s[pos..].chars().next().map_or(1, char::len_utf8)
    }
}

fn skip_ws(s: &str, mut pos: usize) -> usize {
    let b = s.as_bytes();
    while pos < b.len() {
        if b[pos] < 0x80 {
            if matches!(b[pos], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                pos += 1;
            } else {
                break;
            }
        } else {
            let Some(ch) = s[pos..].chars().next() else {
                break;
            };
            if ch.is_whitespace() || ch == '\u{feff}' {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    pos
}

/// Skips whitespace and `% ...` line comments inside an entry body.
fn skip_ws_and_line_comments(s: &str, mut pos: usize) -> usize {
    let b = s.as_bytes();
    loop {
        pos = skip_ws(s, pos);
        if pos < b.len() && b[pos] == b'%' {
            while pos < b.len() && b[pos] != b'\n' {
                pos += next_char_len(s, pos);
            }
            if pos < b.len() && b[pos] == b'\n' {
                pos += 1;
            }
            continue;
        }
        return pos;
    }
}

/// Scans a balanced `{...}` or `(...)` block starting at `open_pos`, returning the byte offset
/// immediately after the matching closing delimiter.
fn scan_balanced_block(s: &str, open_pos: usize, track_quotes: bool) -> Option<usize> {
    let b = s.as_bytes();
    let n = b.len();
    if open_pos >= n {
        return None;
    }
    let open = b[open_pos];
    if open != b'{' && open != b'(' {
        return None;
    }

    let mut p = open_pos + 1;
    let mut brace_depth: usize = if open == b'{' { 1 } else { 0 };
    let mut paren_depth: usize = if open == b'(' { 1 } else { 0 };
    let mut in_quote = false;
    let mut quote_brace_depth: usize = 0;

    while p < n {
        let c = b[p];
        if c == b'\\' {
            p += 1;
            if p < n {
                p += next_char_len(s, p);
            }
            continue;
        }
        if track_quotes && in_quote {
            if c == b'{' {
                quote_brace_depth += 1;
            } else if c == b'}' {
                quote_brace_depth = quote_brace_depth.saturating_sub(1);
            } else if c == b'"' && quote_brace_depth == 0 {
                in_quote = false;
            }
            p += next_char_len(s, p);
            continue;
        }

        if open == b'{' {
            if c == b'{' {
                brace_depth += 1;
            } else if c == b'}' {
                brace_depth -= 1;
                if brace_depth == 0 {
                    return Some(p + 1);
                }
            } else if track_quotes && c == b'"' && brace_depth == 1 {
                in_quote = true;
                quote_brace_depth = 0;
            }
        } else if brace_depth == 0 {
            if c == b'(' {
                paren_depth += 1;
            } else if c == b')' {
                paren_depth -= 1;
                if paren_depth == 0 {
                    return Some(p + 1);
                }
            } else if c == b'{' {
                brace_depth += 1;
            } else if track_quotes && c == b'"' {
                in_quote = true;
                quote_brace_depth = 0;
            }
        } else if c == b'{' {
            brace_depth += 1;
        } else if c == b'}' {
            brace_depth -= 1;
        }

        p += next_char_len(s, p);
    }

    None
}

/// Parses the body inside `@type{ ... }` or `@type( ... )` into `(citekey, fields)`.
fn parse_entry_inner(inner: &str) -> Option<(String, Vec<(String, String)>)> {
    let b = inner.as_bytes();
    let n = b.len();
    let mut p = skip_ws(inner, 0);
    let key_start = p;
    while p < n {
        let c = b[p];
        if c < 0x80 {
            if matches!(
                c,
                b',' | b' '
                    | b'\t'
                    | b'\n'
                    | b'\r'
                    | 0x0b
                    | 0x0c
                    | b'{'
                    | b'}'
                    | b'('
                    | b')'
                    | b'"'
                    | b'='
            ) {
                break;
            }
            p += 1;
        } else {
            let Some(ch) = inner[p..].chars().next() else {
                break;
            };
            if ch.is_whitespace() || ch == '\u{feff}' {
                break;
            }
            p += ch.len_utf8();
        }
    }
    let citekey = inner[key_start..p].trim().to_owned();
    if citekey.is_empty() {
        return None;
    }

    p = skip_ws_and_line_comments(inner, p);
    if p < n {
        if b[p] != b',' {
            return None;
        }
        p += 1;
    }

    let mut fields = Vec::new();
    loop {
        p = skip_ws_and_line_comments(inner, p);
        while p < n && b[p] == b',' {
            p += 1;
            p = skip_ws_and_line_comments(inner, p);
        }
        if p >= n {
            break;
        }

        let name_start = p;
        while p < n {
            let c = b[p];
            if c < 0x80 {
                if matches!(
                    c,
                    b' ' | b'\t'
                        | b'\n'
                        | b'\r'
                        | 0x0b
                        | 0x0c
                        | b'='
                        | b','
                        | b'{'
                        | b'}'
                        | b'('
                        | b')'
                        | b'"'
                ) {
                    break;
                }
                p += 1;
            } else {
                let Some(ch) = inner[p..].chars().next() else {
                    break;
                };
                if ch.is_whitespace() || ch == '\u{feff}' {
                    break;
                }
                p += ch.len_utf8();
            }
        }
        if p == name_start {
            break;
        }
        let field_name = inner[name_start..p].to_ascii_lowercase();

        p = skip_ws_and_line_comments(inner, p);
        if p >= n || b[p] != b'=' {
            break;
        }
        p += 1;
        p = skip_ws_and_line_comments(inner, p);
        if p >= n {
            break;
        }

        let val_start = p;
        let mut depth: usize = 0;
        let mut in_quote = false;
        let mut quote_brace_depth: usize = 0;
        while p < n {
            let c = b[p];
            if c == b'\\' {
                p += 1;
                if p < n {
                    p += next_char_len(inner, p);
                }
                continue;
            }
            if in_quote {
                if c == b'{' {
                    quote_brace_depth += 1;
                } else if c == b'}' {
                    quote_brace_depth = quote_brace_depth.saturating_sub(1);
                } else if c == b'"' && quote_brace_depth == 0 {
                    in_quote = false;
                }
                p += next_char_len(inner, p);
                continue;
            }
            if depth == 0 && c == b',' {
                break;
            }
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth = depth.saturating_sub(1);
            } else if c == b'"' && depth == 0 {
                in_quote = true;
                quote_brace_depth = 0;
            }
            p += next_char_len(inner, p);
        }

        let raw_val = inner[val_start..p].trim().to_owned();
        if !raw_val.is_empty() {
            fields.push((field_name, raw_val));
        }

        if p < n && b[p] == b',' {
            p += 1;
        }
    }

    Some((citekey, fields))
}

/// Fast single-pass O(N) scanner preserving comments, `@preamble`, `@string`, `@comment`,
/// and whitespace as `BibSegment::Verbatim`, and regular entries as `BibSegment::Entry`.
pub fn parse_live_bib(input: &str) -> LiveBibDocument {
    let b = input.as_bytes();
    let n = b.len();
    let mut segments = Vec::new();
    let mut verbatim_start: usize = 0;
    let mut i: usize = 0;
    let mut unclosed_blocks: usize = 0;

    while i < n {
        let c = b[i];
        if c == b'%' {
            // Skip `% ...` line comments at top level so commented-out `@article{...}` stays verbatim.
            while i < n && b[i] != b'\n' {
                i += next_char_len(input, i);
            }
            if i < n && b[i] == b'\n' {
                i += 1;
            }
            continue;
        }
        if c != b'@' {
            i += next_char_len(input, i);
            continue;
        }

        let at = i;
        let type_start = skip_ws(input, at + 1);
        let mut p = type_start;
        while p < n && b[p].is_ascii_alphabetic() {
            p += 1;
        }
        if p == type_start || p - type_start > 64 {
            i = at + 1;
            continue;
        }
        let entry_type = input[type_start..p].to_ascii_lowercase();
        let open_pos = skip_ws(input, p);
        if open_pos >= n || (b[open_pos] != b'{' && b[open_pos] != b'(') {
            i = at + 1;
            continue;
        }

        let is_directive = matches!(entry_type.as_str(), "comment" | "preamble" | "string");
        let track_quotes = entry_type != "comment";
        let Some(end_pos) = scan_balanced_block(input, open_pos, track_quotes) else {
            unclosed_blocks += 1;
            if unclosed_blocks > 32 {
                break;
            }
            i = at + 1;
            continue;
        };

        if is_directive {
            // Keep `@comment`, `@preamble`, and `@string` intact inside the active verbatim span.
            i = end_pos;
            continue;
        }

        let inner = &input[open_pos + 1..end_pos - 1];
        let Some((citekey, fields)) = parse_entry_inner(inner) else {
            i = end_pos;
            continue;
        };

        if at > verbatim_start {
            segments.push(BibSegment::Verbatim(input[verbatim_start..at].to_owned()));
        }
        segments.push(BibSegment::Entry(LiveBibEntry {
            entry_type,
            citekey,
            raw_source: input[at..end_pos].to_owned(),
            fields,
        }));
        verbatim_start = end_pos;
        i = end_pos;
    }

    if verbatim_start < n {
        segments.push(BibSegment::Verbatim(input[verbatim_start..].to_owned()));
    }

    LiveBibDocument { segments }
}

fn is_single_balanced_braced(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 2 || b[0] != b'{' || b[b.len() - 1] != b'}' {
        return false;
    }
    scan_balanced_block(s, 0, false) == Some(b.len())
}

fn is_single_balanced_quoted(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 2 || b[0] != b'"' || b[b.len() - 1] != b'"' {
        return false;
    }
    let mut p = 1;
    let mut depth: usize = 0;
    while p < b.len() {
        let c = b[p];
        if c == b'\\' {
            p += 1;
            if p < b.len() {
                p += next_char_len(s, p);
            }
            continue;
        }
        if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            if depth == 0 {
                return false;
            }
            depth -= 1;
        } else if c == b'"' && depth == 0 {
            return p == b.len() - 1;
        }
        p += next_char_len(s, p);
    }
    false
}

fn is_bare_bibtex_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

/// Returns `true` when `raw` is already a valid BibTeX field value expression
/// (`{...}`, `"..."`, bare macro/number, or `#`-concatenation of those).
fn is_valid_raw_bibtex_value(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let b = s.as_bytes();
    let n = b.len();
    let mut start = 0usize;
    let mut p = 0usize;
    let mut depth = 0usize;
    let mut in_quote = false;
    let mut quote_brace_depth = 0usize;
    let mut atom_count = 0usize;

    while p <= n {
        let at_split = if p == n {
            true
        } else {
            let c = b[p];
            if c == b'\\' {
                p += 1;
                if p < n {
                    p += next_char_len(s, p);
                }
                continue;
            }
            if in_quote {
                if c == b'{' {
                    quote_brace_depth += 1;
                } else if c == b'}' {
                    quote_brace_depth = quote_brace_depth.saturating_sub(1);
                } else if c == b'"' && quote_brace_depth == 0 {
                    in_quote = false;
                }
                p += next_char_len(s, p);
                continue;
            }
            if c == b'{' {
                depth += 1;
                p += 1;
                continue;
            }
            if c == b'}' {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                p += 1;
                continue;
            }
            if c == b'"' && depth == 0 {
                in_quote = true;
                quote_brace_depth = 0;
                p += 1;
                continue;
            }
            depth == 0 && c == b'#'
        };

        if at_split {
            let atom = s[start..p].trim();
            if !(is_single_balanced_braced(atom)
                || is_single_balanced_quoted(atom)
                || is_bare_bibtex_token(atom))
            {
                return false;
            }
            atom_count += 1;
            if p == n {
                break;
            }
            p += 1;
            start = p;
        } else {
            p += next_char_len(s, p);
        }
    }

    !in_quote && depth == 0 && atom_count > 0
}

fn format_preserved_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_valid_raw_bibtex_value(trimmed) {
        trimmed.to_owned()
    } else {
        format!("{{{trimmed}}}")
    }
}

fn detect_entry_indent(body: &str) -> &str {
    for line in body.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "}" || trimmed == ")" {
            continue;
        }
        let ws_len = line.len() - line.trim_start_matches([' ', '\t']).len();
        if ws_len > 0 {
            return &line[..ws_len];
        }
    }
    "  "
}

/// Re-inserts any field from `original_fields` whose lowercase key is not already present
/// in `formatted_entry`, right before the entry's closing delimiter.
pub fn inject_preserved_fields(
    formatted_entry: &str,
    original_fields: &[(String, String)],
) -> String {
    if original_fields.is_empty() {
        return formatted_entry.to_owned();
    }

    let parsed = parse_live_bib(formatted_entry);
    let present: HashSet<String> = parsed
        .entries()
        .next()
        .map(|entry| entry.fields.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();

    let mut seen_injected: HashSet<String> = HashSet::new();
    let mut to_inject: Vec<(String, &str)> = Vec::new();
    for (raw_key, raw_val) in original_fields {
        let key = raw_key.trim().to_ascii_lowercase();
        if key.is_empty() || present.contains(&key) || !seen_injected.insert(key.clone()) {
            continue;
        }
        to_inject.push((key, raw_val.as_str()));
    }
    if to_inject.is_empty() {
        return formatted_entry.to_owned();
    }

    let open_delim = formatted_entry.bytes().find(|&c| c == b'{' || c == b'(');
    let close_char = match open_delim {
        Some(b'(') => ')',
        Some(b'{') => '}',
        _ => return formatted_entry.to_owned(),
    };
    let Some(close_idx) = formatted_entry.rfind(close_char) else {
        return formatted_entry.to_owned();
    };

    let nl = if formatted_entry.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let before_close = &formatted_entry[..close_idx];
    let after_close = &formatted_entry[close_idx..];
    let indent = detect_entry_indent(before_close);
    let trimmed_body = before_close.trim_end();
    let had_trailing_comma = trimmed_body.ends_with(',');
    let needs_comma =
        !had_trailing_comma && !trimmed_body.ends_with('{') && !trimmed_body.ends_with('(');

    let mut out = String::with_capacity(formatted_entry.len() + to_inject.len() * 32);
    out.push_str(trimmed_body);
    if needs_comma {
        out.push(',');
    }
    for (idx, (key, raw_val)) in to_inject.iter().enumerate() {
        out.push_str(nl);
        out.push_str(indent);
        out.push_str(key);
        out.push_str(" = ");
        out.push_str(&format_preserved_value(raw_val));
        if idx + 1 < to_inject.len() || had_trailing_comma {
            out.push(',');
        }
    }
    out.push_str(nl);
    out.push_str(after_close);
    out
}

fn is_ascii_ws_only(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn ends_with_blank_line(s: &str) -> bool {
    s.ends_with("\n\n") || s.ends_with("\r\n\r\n")
}

fn strip_leading_newlines(mut s: &str) -> &str {
    loop {
        if let Some(rest) = s.strip_prefix("\r\n") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('\n') {
            s = rest;
        } else {
            return s;
        }
    }
}

fn trim_trailing_blank_lines(out: &mut String, nl: &str) {
    if is_ascii_ws_only(out) {
        out.clear();
        return;
    }
    let trimmed_len = out.trim_end_matches(['\r', '\n']).len();
    if trimmed_len < out.len() {
        out.truncate(trimmed_len);
        out.push_str(nl);
    }
}

/// Surgically merges freshly rendered entries into an existing `LiveBibDocument`.
///
/// - Every `BibSegment::Verbatim` is preserved intact.
/// - Untouched entries (`is_unchanged_from_baseline == true`) are emitted byte-for-byte verbatim.
/// - Edited entries are formatted with [`inject_preserved_fields`] so custom/unknown fields survive.
/// - Removed entries are either kept verbatim (`!delete_removed`) or omitted cleanly without
///   leaving triple blank lines (`delete_removed`).
/// - New entries not present in `existing` are appended at the end separated by blank lines.
pub fn merge_live_bib(
    existing: &LiveBibDocument,
    rendered_entries: &[(String, String, bool)],
    delete_removed: bool,
) -> String {
    let mut by_key: HashMap<&str, (&str, bool)> = HashMap::with_capacity(rendered_entries.len());
    for (citekey, formatted, is_unchanged) in rendered_entries {
        by_key
            .entry(citekey.as_str())
            .or_insert((formatted.as_str(), *is_unchanged));
    }

    let uses_crlf = existing.segments.iter().any(|seg| match seg {
        BibSegment::Verbatim(s) => s.contains("\r\n"),
        BibSegment::Entry(e) => e.raw_source.contains("\r\n"),
    });
    let nl = if uses_crlf { "\r\n" } else { "\n" };

    let mut emitted: HashSet<&str> = HashSet::with_capacity(rendered_entries.len());
    let mut out = String::new();
    let mut just_deleted = false;

    for seg in &existing.segments {
        match seg {
            BibSegment::Verbatim(text) => {
                if just_deleted {
                    if is_ascii_ws_only(text) {
                        continue;
                    }
                    if out.is_empty() || ends_with_blank_line(&out) {
                        out.push_str(strip_leading_newlines(text));
                    } else {
                        out.push_str(text);
                    }
                    just_deleted = false;
                } else {
                    out.push_str(text);
                }
            }
            BibSegment::Entry(entry) => {
                if let Some(&(formatted, is_unchanged)) = by_key.get(entry.citekey.as_str()) {
                    if just_deleted && !out.is_empty() {
                        if !ends_with_blank_line(&out) {
                            if out.ends_with('\n') {
                                out.push_str(nl);
                            } else {
                                out.push_str(nl);
                                out.push_str(nl);
                            }
                        }
                    }
                    just_deleted = false;
                    emitted.insert(entry.citekey.as_str());
                    if is_unchanged {
                        out.push_str(&entry.raw_source);
                    } else {
                        let clean_formatted = formatted.trim_end_matches(['\r', '\n']);
                        out.push_str(&inject_preserved_fields(clean_formatted, &entry.fields));
                    }
                } else if !delete_removed {
                    if just_deleted && !out.is_empty() && !ends_with_blank_line(&out) {
                        if out.ends_with('\n') {
                            out.push_str(nl);
                        } else {
                            out.push_str(nl);
                            out.push_str(nl);
                        }
                    }
                    just_deleted = false;
                    out.push_str(&entry.raw_source);
                } else {
                    just_deleted = true;
                }
            }
        }
    }

    let mut appended_any = false;
    for (citekey, formatted, _) in rendered_entries {
        if !emitted.insert(citekey.as_str()) {
            continue;
        }
        if !out.is_empty() {
            if !ends_with_blank_line(&out) {
                if out.ends_with('\n') {
                    out.push_str(nl);
                } else {
                    out.push_str(nl);
                    out.push_str(nl);
                }
            }
        }
        out.push_str(formatted.trim_end_matches(['\r', '\n']));
        appended_any = true;
        just_deleted = false;
    }

    if appended_any && !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    } else if just_deleted {
        trim_trailing_blank_lines(&mut out, nl);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_serialize_is_byte_identical_with_comments_preamble_and_strings() {
        let source = concat!(
            "% Top-level file comment\n",
            "% @article{commentedOut, title = {Must not parse}}\n\n",
            "@preamble{\"\\newcommand{\\noop}[1]{}\"}\n\n",
            "@string{JMLR = \"Journal of Machine Learning Research\"}\n\n",
            "@comment{jabref-meta: databaseType:bibtex;}\n\n",
            "@article{smith2020,\n",
            "  title = {Deep {Learning} with \"Quoted\" Braces},\n",
            "  author = \"Ann Smith and Bob Jones\",\n",
            "  journal = JMLR # \" Supplement\",\n",
            "  year = 2020,\n",
            "  bdsk-url-1 = {https://example.com/paper.pdf}\n",
            "}\n\n",
            "@book(knuth1984,\n",
            "  author = \"Donald E. \\\"TeX\\\" Knuth\",\n",
            "  title = {The {TeX}book (1st ed.)},\n",
            "  year = 1984\n",
            ")\n\n",
            "% Trailing comment without final newline"
        );

        let doc = parse_live_bib(source);
        assert_eq!(doc.serialize(), source);

        let entries: Vec<&LiveBibEntry> = doc.entries().collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].entry_type, "article");
        assert_eq!(entries[0].citekey, "smith2020");
        assert!(
            entries[0]
                .fields
                .iter()
                .any(|(k, v)| k == "journal" && v == "JMLR # \" Supplement\"")
        );
        assert!(
            entries[0]
                .fields
                .iter()
                .any(|(k, v)| k == "bdsk-url-1" && v == "{https://example.com/paper.pdf}")
        );

        assert_eq!(entries[1].entry_type, "book");
        assert_eq!(entries[1].citekey, "knuth1984");
        assert!(
            entries[1]
                .fields
                .iter()
                .any(|(k, v)| k == "author" && v == "\"Donald E. \\\"TeX\\\" Knuth\"")
        );

        assert_eq!(
            content_fingerprint(source.as_bytes()),
            content_fingerprint(doc.serialize().as_bytes())
        );
    }

    #[test]
    fn merge_live_bib_keeps_untouched_entries_verbatim_and_preserves_custom_fields() {
        let source = concat!(
            "% Curated reading list\n",
            "@string{NAT = {Nature}}\n\n",
            "@article{untouched2020,\n",
            "\tTITLE = {Exact Original Formatting},\n",
            "\tjournal = NAT,\n",
            "\tyear = 2020,\n",
            "}\n\n",
            "@article{edited2021,\n",
            "  title = {Old Title},\n",
            "  author = {Doe, Jane},\n",
            "  year = 2021,\n",
            "  bdsk-url-1 = {https://example.com/custom},\n",
            "  groups = {ReadingList},\n",
            "  file = {:papers/doe2021.pdf:PDF}\n",
            "}\n"
        );

        let doc = parse_live_bib(source);
        let updated_entry = concat!(
            "@article{edited2021,\n",
            "  title = {New Title},\n",
            "  author = {Doe, Jane},\n",
            "  year = 2021\n",
            "}"
        );

        let merged = merge_live_bib(
            &doc,
            &[
                ("untouched2020".to_owned(), String::new(), true),
                ("edited2021".to_owned(), updated_entry.to_owned(), false),
            ],
            true,
        );

        assert!(merged.contains("% Curated reading list\n@string{NAT = {Nature}}\n\n"));
        assert!(
            merged.contains(
                "@article{untouched2020,\n\tTITLE = {Exact Original Formatting},\n\tjournal = NAT,\n\tyear = 2020,\n}"
            ),
            "untouched entry must be byte-for-byte verbatim: {merged}"
        );
        assert!(merged.contains("title = {New Title}"), "{merged}");
        assert!(
            merged.contains("bdsk-url-1 = {https://example.com/custom}"),
            "{merged}"
        );
        assert!(merged.contains("groups = {ReadingList}"), "{merged}");
        assert!(
            merged.contains("file = {:papers/doe2021.pdf:PDF}"),
            "{merged}"
        );
        assert!(!merged.contains("Old Title"), "{merged}");
    }

    #[test]
    fn merge_live_bib_appends_new_and_deletes_removed_cleanly() {
        let source = concat!(
            "% Header\n\n",
            "@article{first2020,\n",
            "  title = {First}\n",
            "}\n\n",
            "@article{removed2021,\n",
            "  title = {Removed}\n",
            "}\n\n",
            "@article{last2022,\n",
            "  title = {Last}\n",
            "}\n"
        );
        let doc = parse_live_bib(source);
        let added = "@article{added2024,\n  title = {Added}\n}";

        let merged = merge_live_bib(
            &doc,
            &[
                ("first2020".to_owned(), String::new(), true),
                ("last2022".to_owned(), String::new(), true),
                ("added2024".to_owned(), added.to_owned(), false),
            ],
            true,
        );

        assert!(merged.contains("% Header\n\n"));
        assert!(merged.contains("@article{first2020,"));
        assert!(!merged.contains("removed2021"), "{merged}");
        assert!(merged.contains("@article{last2022,"));
        assert!(merged.contains("@article{added2024,\n  title = {Added}\n}\n"));
        assert!(
            !merged.contains("\n\n\n"),
            "must never leave triple blank lines: {merged:?}"
        );

        // With delete_removed = false, removed2021 stays verbatim.
        let kept = merge_live_bib(
            &doc,
            &[
                ("first2020".to_owned(), String::new(), true),
                ("last2022".to_owned(), String::new(), true),
            ],
            false,
        );
        assert!(kept.contains("@article{removed2021,"), "{kept}");
        assert_eq!(kept, source);
    }
}
