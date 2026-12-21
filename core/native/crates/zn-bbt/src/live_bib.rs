//! Loss-minimizing round-trip `.bib` parser and surgical merger.
//!
//! Preserves `@preamble`, `@string`, `@comment`, `% ...` line comments, whitespace,
//! untouched entries byte-for-byte, and unknown/custom fields (such as `bdsk-url-1`,
//! `file`, `groups`, `eprint`, `archiveprefix`, `keywords`, and BibTeX macros).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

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
    /// `%` comments inside the entry, each with the index in `fields` of the field it stands
    /// above (`fields.len()`: above the closing delimiter).
    pub comments: Vec<(usize, String)>,
}

/// A parsed `.bib` document whose segments concatenate back to the exact input text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveBibDocument {
    pub segments: Vec<BibSegment>,
    /// Some `@...` block did not parse as an entry (a missing brace, a half-written file), so
    /// an entry that seems to be gone may only be unreadable.
    pub has_unreadable_entry: bool,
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

/// Skips whitespace and `% ...` line comments inside an entry body, keeping each comment as
/// standing above field number `next_field`.
fn skip_ws_and_line_comments(
    s: &str,
    mut pos: usize,
    next_field: usize,
    comments: &mut Vec<(usize, String)>,
) -> usize {
    let b = s.as_bytes();
    loop {
        pos = skip_ws(s, pos);
        if pos < b.len() && b[pos] == b'%' {
            let start = pos;
            while pos < b.len() && b[pos] != b'\n' {
                pos += next_char_len(s, pos);
            }
            comments.push((next_field, s[start..pos].trim_end().to_owned()));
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

        // A comment line between the fields: its braces do not count.
        let between_fields = if open == b'{' {
            brace_depth == 1
        } else {
            brace_depth == 0 && paren_depth == 1
        };
        if c == b'%'
            && track_quotes
            && between_fields
            && s[..p].rsplit('\n').next().is_some_and(|l| l.trim().is_empty())
        {
            while p < n && b[p] != b'\n' {
                p += 1;
            }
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

type EntryBody = (String, Vec<(String, String)>, Vec<(usize, String)>);

/// Parses the body inside `@type{ ... }` or `@type( ... )` into `(citekey, fields, comments)`.
fn parse_entry_inner(inner: &str) -> Option<EntryBody> {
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

    let mut fields = Vec::new();
    let mut comments = Vec::new();
    p = skip_ws_and_line_comments(inner, p, 0, &mut comments);
    if p < n {
        if b[p] != b',' {
            return None;
        }
        p += 1;
    }

    loop {
        p = skip_ws_and_line_comments(inner, p, fields.len(), &mut comments);
        while p < n && b[p] == b',' {
            p += 1;
            p = skip_ws_and_line_comments(inner, p, fields.len(), &mut comments);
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

        p = skip_ws_and_line_comments(inner, p, fields.len(), &mut comments);
        if p >= n || b[p] != b'=' {
            break;
        }
        p += 1;
        p = skip_ws_and_line_comments(inner, p, fields.len(), &mut comments);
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
            // A comment after the last value, which has no comma, is not part of it.
            if depth == 0
                && (c == b',' || (c == b'%' && p > val_start && b[p - 1].is_ascii_whitespace()))
            {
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

    Some((citekey, fields, comments))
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
    let mut has_unreadable_entry = false;
    // An `@` that opens a line starts a block; elsewhere it may be an e-mail address.
    let opens_line = |at: usize| {
        input[..at]
            .rsplit('\n')
            .next()
            .is_some_and(|line| line.trim_start_matches('\u{feff}').trim().is_empty())
    };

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
            has_unreadable_entry |= opens_line(at);
            i = at + 1;
            continue;
        }

        let is_directive = matches!(entry_type.as_str(), "comment" | "preamble" | "string");
        let track_quotes = entry_type != "comment";
        let Some(end_pos) = scan_balanced_block(input, open_pos, track_quotes) else {
            has_unreadable_entry = true;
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
        let Some((citekey, fields, comments)) = parse_entry_inner(inner) else {
            has_unreadable_entry = true;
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
            comments,
        }));
        verbatim_start = end_pos;
        i = end_pos;
    }

    if verbatim_start < n {
        segments.push(BibSegment::Verbatim(input[verbatim_start..].to_owned()));
    }

    LiveBibDocument {
        segments,
        has_unreadable_entry,
    }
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

/// What Zinc and a `.bib` file last shared for one entry. It decides, field by field, whose
/// text the next write keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedEntry {
    pub entry_type: String,
    pub fields: BTreeMap<String, SyncedField>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedField {
    /// Zinc's value then, without braces, quotes and spacing.
    pub value: String,
    /// The file said this too (Zinc wrote it, read it, or found it equal). Only such a field
    /// is removed from the file when it is cleared in Zinc.
    pub held: bool,
}

fn plain_value(raw: &str) -> String {
    raw.replace(['{', '}', '"'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The name Zinc writes for data a file may spell `name`.
fn other_spelling(name: &str, value: &str) -> Option<&'static str> {
    Some(match name {
        "journal" => "journaltitle",
        "journaltitle" => "journal",
        "date" => "year",
        "year" | "month" => "date",
        "address" => "location",
        "location" => "address",
        "school" => "institution",
        "institution" => "school",
        "subtitle" => "title",
        "howpublished" if value.contains("://") => "url",
        _ => return None,
    })
}

/// What `entry` says for the field Zinc calls `name`, under that name or another spelling.
fn said<'a>(entry: &'a LiveBibEntry, name: &str) -> Option<&'a str> {
    entry
        .fields
        .iter()
        .find(|(k, _)| k == name)
        .or_else(|| {
            entry
                .fields
                .iter()
                .find(|(k, v)| other_spelling(k, v) == Some(name))
        })
        .map(|(_, v)| v.as_str())
}

impl SyncedEntry {
    fn of(rendered: &LiveBibEntry, mut held: impl FnMut(&str, &str) -> Option<bool>) -> Self {
        Self {
            entry_type: rendered.entry_type.clone(),
            fields: rendered
                .fields
                .iter()
                .filter_map(|(name, raw)| {
                    let value = plain_value(raw);
                    let held = held(name, &value)?;
                    Some((name.clone(), SyncedField { value, held }))
                })
                .collect(),
        }
    }

    /// `file` is exactly what Zinc wrote: every field in it is Zinc's.
    pub fn written(file: &LiveBibEntry) -> Self {
        Self::of(file, |_, _| Some(true))
    }

    /// `file` was there before Zinc linked it: its text stays while Zinc's value does not
    /// change, fields it lacks are added, and only equal values may later be removed.
    pub fn first_seen(rendered: &LiveBibEntry, file: &LiveBibEntry) -> Self {
        Self::of(rendered, |name, value| {
            said(file, name).map(|own| plain_value(own) == value)
        })
    }

    /// The library item was made from `file`: nothing is added until a value changes.
    pub fn imported(rendered: &LiveBibEntry, file: &LiveBibEntry) -> Self {
        Self::of(rendered, |name, _| Some(said(file, name).is_some()))
    }

    /// The file entry changed from `before` to `after` and the differences were read into the
    /// item, which now renders as `rendered`. Fields the file did not touch keep their state.
    pub fn reloaded(
        &mut self,
        rendered: &LiveBibEntry,
        before: &LiveBibEntry,
        after: &LiveBibEntry,
    ) {
        let touched = |name: &str| {
            said(before, name).map(plain_value) != said(after, name).map(plain_value)
        };
        if before.entry_type != after.entry_type {
            self.entry_type.clone_from(&rendered.entry_type);
        }
        self.fields.retain(|name, _| !touched(name));
        for (name, raw) in &rendered.fields {
            if touched(name) {
                let field = SyncedField {
                    value: plain_value(raw),
                    held: said(after, name).is_some(),
                };
                self.fields.insert(name.clone(), field);
            }
        }
    }
}

/// Writes Zinc's `rendered` entry over the file's `theirs`, field by field. No text means the
/// file's bytes already stand; the second value is what the two now share.
fn merge_entry(
    theirs: &LiveBibEntry,
    rendered: &LiveBibEntry,
    base: Option<&SyncedEntry>,
) -> (Option<String>, SyncedEntry) {
    let was = |name: &str| base.and_then(|b| b.fields.get(name));
    let own = |name: &str| {
        theirs
            .fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let mut changed = theirs.citekey != rendered.citekey;
    let mut lines: Vec<(&str, String)> =
        Vec::with_capacity(theirs.fields.len().max(rendered.fields.len()));
    let mut synced = SyncedEntry {
        entry_type: rendered.entry_type.clone(),
        fields: BTreeMap::new(),
    };

    for (name, raw) in &rendered.fields {
        let value = plain_value(raw);
        let text = own(name);
        let held = match was(name).filter(|b| b.value == value) {
            // Zinc has not changed it: the file's text stands, also where it left it out.
            Some(same) => {
                lines.extend(text.map(|t| (name.as_str(), format_preserved_value(t))));
                same.held || text.is_some_and(|t| plain_value(t) == value)
            }
            None => {
                changed |= text.is_none_or(|t| plain_value(t) != value);
                lines.push((name.as_str(), raw.clone()));
                true
            }
        };
        synced
            .fields
            .insert(name.clone(), SyncedField { value, held });
    }

    let mut seen: HashSet<&str> = rendered.fields.iter().map(|(k, _)| k.as_str()).collect();
    for (name, raw) in &theirs.fields {
        if !seen.insert(name) {
            continue;
        }
        // The file still says what Zinc had, and Zinc has dropped or rewritten that value.
        let cleared = was(name).is_some_and(|b| b.held);
        let respelled = other_spelling(name, raw).is_some_and(|zinc_name| {
            was(zinc_name).filter(|b| b.held).is_some_and(|b| {
                synced
                    .fields
                    .get(zinc_name)
                    .is_none_or(|now| now.value != b.value)
            })
        });
        if cleared || respelled {
            changed = true;
        } else {
            lines.push((name.as_str(), format_preserved_value(raw)));
        }
    }

    let entry_type = match base {
        Some(b) if b.entry_type == rendered.entry_type => &theirs.entry_type,
        _ => &rendered.entry_type,
    };
    changed |= *entry_type != theirs.entry_type;
    if !changed {
        return (None, synced);
    }

    let nl = if theirs.raw_source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indent = detect_entry_indent(&theirs.raw_source);
    let mut out = format!("@{entry_type}{{{},", rendered.citekey);
    for (i, (name, value)) in lines.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        for (at, comment) in &theirs.comments {
            if theirs.fields.get(*at).is_some_and(|(field, _)| field == name) {
                out.push_str(nl);
                out.push_str(indent);
                out.push_str(comment);
            }
        }
        out.push_str(nl);
        out.push_str(indent);
        out.push_str(name);
        out.push_str(" = ");
        out.push_str(value);
    }
    // Comments at the end, or above a field that is gone.
    for (at, comment) in &theirs.comments {
        let placed = theirs
            .fields
            .get(*at)
            .is_some_and(|(field, _)| lines.iter().any(|(name, _)| field == name));
        if !placed {
            out.push_str(nl);
            out.push_str(indent);
            out.push_str(comment);
        }
    }
    out.push_str(nl);
    out.push('}');
    (Some(out), synced)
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

/// One library item on its way into the file.
#[derive(Debug, Clone)]
pub struct RenderedEntry<'a> {
    pub citekey: String,
    /// The key the file has it under, when Zinc renamed it.
    pub previous_citekey: Option<String>,
    /// Zinc's entry text; `None` leaves the file's entry as it is.
    pub formatted: Option<String>,
    /// What the file and Zinc last shared for it.
    pub synced: Option<&'a SyncedEntry>,
}

/// The result of [`merge_live_bib`].
#[derive(Debug, Clone)]
pub struct MergedBib {
    pub text: String,
    /// By position of the rendered entries that had text: what the file and Zinc now share.
    pub synced: Vec<Option<SyncedEntry>>,
}

/// Surgically merges freshly rendered entries into an existing `LiveBibDocument`.
///
/// - Every `BibSegment::Verbatim` is preserved intact.
/// - `linked` are the citation keys Zinc tied to library items. Any other entry of the file
///   is the user's and is emitted byte-for-byte.
/// - A linked entry is rewritten field by field (see [`SyncedEntry`]), and stays
///   byte-for-byte when nothing differs.
/// - Linked entries with no rendering are either kept verbatim (`!delete_removed`) or omitted
///   cleanly without leaving triple blank lines (`delete_removed`).
/// - New entries are appended at the end separated by blank lines.
pub fn merge_live_bib(
    existing: &LiveBibDocument,
    rendered: &[RenderedEntry<'_>],
    linked: &HashSet<&str>,
    delete_removed: bool,
) -> MergedBib {
    let mut by_key: HashMap<&str, usize> = HashMap::with_capacity(rendered.len());
    for (i, r) in rendered.iter().enumerate() {
        let key = r.previous_citekey.as_deref().unwrap_or(&r.citekey);
        by_key.entry(key).or_insert(i);
    }

    let uses_crlf = existing.segments.iter().any(|seg| match seg {
        BibSegment::Verbatim(s) => s.contains("\r\n"),
        BibSegment::Entry(e) => e.raw_source.contains("\r\n"),
    });
    let nl = if uses_crlf { "\r\n" } else { "\n" };

    let mut synced: Vec<Option<SyncedEntry>> = vec![None; rendered.len()];
    let mut placed = vec![false; rendered.len()];
    let mut emitted: HashSet<&str> = HashSet::with_capacity(rendered.len());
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
                let key = entry.citekey.as_str();
                let is_linked = linked.contains(key);
                let hit = by_key
                    .get(key)
                    .copied()
                    .filter(|&i| is_linked && !placed[i]);
                if hit.is_none() && delete_removed && is_linked && !by_key.contains_key(key) {
                    just_deleted = true;
                    continue;
                }
                if just_deleted && !out.is_empty() && !ends_with_blank_line(&out) {
                    if !out.ends_with('\n') {
                        out.push_str(nl);
                    }
                    out.push_str(nl);
                }
                just_deleted = false;
                let rewritten = hit.and_then(|i| {
                    placed[i] = true;
                    emitted.insert(rendered[i].citekey.as_str());
                    let ours = parse_live_bib(rendered[i].formatted.as_deref()?);
                    let (text, state) =
                        merge_entry(entry, ours.entries().next()?, rendered[i].synced);
                    synced[i] = Some(state);
                    text
                });
                out.push_str(rewritten.as_deref().unwrap_or(&entry.raw_source));
            }
        }
    }

    let mut appended_any = false;
    for (i, r) in rendered.iter().enumerate() {
        if placed[i] || !emitted.insert(r.citekey.as_str()) {
            continue;
        }
        let Some(formatted) = &r.formatted else {
            continue;
        };
        let formatted = formatted.trim_end_matches(['\r', '\n']);
        synced[i] = parse_live_bib(formatted)
            .entries()
            .next()
            .map(SyncedEntry::written);
        if !out.is_empty() && !ends_with_blank_line(&out) {
            if !out.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(nl);
        }
        out.push_str(formatted);
        appended_any = true;
        just_deleted = false;
    }

    if appended_any && !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    } else if just_deleted {
        trim_trailing_blank_lines(&mut out, nl);
    }

    MergedBib { text: out, synced }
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
        let linked = HashSet::from(["untouched2020", "edited2021"]);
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
                rendered("untouched2020", None),
                rendered("edited2021", Some(updated_entry)),
            ],
            &linked,
            true,
        )
        .text;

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
        let linked = HashSet::from(["first2020", "removed2021", "last2022"]);

        let merged = merge_live_bib(
            &doc,
            &[
                rendered("first2020", None),
                rendered("last2022", None),
                rendered("added2024", Some(added)),
            ],
            &linked,
            true,
        )
        .text;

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
            &[rendered("first2020", None), rendered("last2022", None)],
            &linked,
            false,
        )
        .text;
        assert!(kept.contains("@article{removed2021,"), "{kept}");
        assert_eq!(kept, source);
    }

    fn rendered(citekey: &str, formatted: Option<&str>) -> RenderedEntry<'static> {
        RenderedEntry {
            citekey: citekey.to_owned(),
            previous_citekey: None,
            formatted: formatted.map(str::to_owned),
            synced: None,
        }
    }

    #[test]
    fn only_fields_the_file_and_zinc_shared_are_removed_when_cleared() {
        let file = "@article{a2021,\n  title = {Mine},\n  journal = {Old Journal},\n  abstract = {Hand written},\n  year = {2021},\n  bdsk-url-1 = {x}\n}\n";
        // The library item has another title, a DOI and no abstract.
        let item = "@article{a2021,\n  title = {Theirs},\n  journal = {Old Journal},\n  doi = {10.1/z},\n  year = {2021}\n}";
        let entry = |text: &str| {
            parse_live_bib(text)
                .entries()
                .next()
                .cloned()
                .expect("entry")
        };
        let linked = HashSet::from(["a2021"]);
        let write = |file: &str, formatted: &str, base: &SyncedEntry| {
            let mut ours = rendered("a2021", Some(formatted));
            ours.synced = Some(base);
            merge_live_bib(&parse_live_bib(file), &[ours], &linked, true)
        };

        let first = write(file, item, &SyncedEntry::first_seen(&entry(item), &entry(file)));
        for text in ["{Mine}", "Old Journal", "Hand written", "doi = {10.1/z}"] {
            assert!(first.text.contains(text), "{}", first.text);
        }

        // Title and journal cleared in Zinc: only the journal was ever shared.
        let base = first.synced[0].clone().expect("state");
        let cleared = "@article{a2021,\n  doi = {10.1/z},\n  year = {2021}\n}";
        let second = write(&first.text, cleared, &base);
        assert!(!second.text.contains("Old Journal"), "{}", second.text);
        for text in ["{Mine}", "Hand written", "bdsk-url-1 = {x}"] {
            assert!(second.text.contains(text), "{}", second.text);
        }
    }

    #[test]
    fn comment_lines_survive_a_rewrite_of_their_entry() {
        let file = "@article{c2020,\n  % about the title }\n  title = {Old},\n  % about the journal\n  journal = {J},\n  year = {2020}\n  % last words\n}\n";
        let doc = parse_live_bib(file);
        let base = SyncedEntry::written(doc.entries().next().expect("entry"));
        // Zinc renames the title and has no journal any more.
        let mut ours = rendered("c2020", Some("@article{c2020,\n  title = {New},\n  year = {2020}\n}"));
        ours.synced = Some(&base);

        let merged = merge_live_bib(&doc, &[ours], &HashSet::from(["c2020"]), true).text;

        assert_eq!(
            merged,
            "@article{c2020,\n  % about the title }\n  title = {New},\n  year = {2020}\n  % about the journal\n  % last words\n}\n"
        );
    }

    #[test]
    fn unfinished_entries_are_flagged_and_mail_addresses_are_not() {
        for broken in [
            "@article{a,\n  title = {One},\n\n@article{b,\n  title = {Two}\n}\n",
            "@article{a,\n  title = {Cut off",
            "@article",
        ] {
            assert!(parse_live_bib(broken).has_unreadable_entry, "{broken:?}");
        }
        let sound = "Ask me@example.com.\n@string{J = {Nature}}\n@article{a,\n  journal = J\n}\n";
        assert!(!parse_live_bib(sound).has_unreadable_entry);
    }
}
