//! Pure-Rust, clean-room Document Citation Scanner for Markdown / Plain text and RTF.
//!
//! Scans a document for scannable citation markers:
//! - Pandoc / Markdown syntax: `[@citekey]`, `[@key1, p. 12; -@key2]`
//! - Scannable curly-brace markers: `{Author, Year #key}`, `{prefix | Author, Year, p. 12 | suffix #key}`,
//!   or author-year fallback `{Author, Year}`
//! - Citation links in Markdown, `[(Smith, 2020)](...#zn-cite:v1:...)`, whose text is refreshed
//! - RTF-escaped markers: `\{Author, Year #key\}` and `[@citekey]` with full RTF escape/Unicode
//!   decoding and rich-text RTF output (`{\i ...}`, `{\b ...}`, `{\super ...}`, `\uNNNN?`)
//!
//! Resolves markers against Zinc library items, formats every cluster in document order through
//! `citeproc-rs` (full disambiguation, numeric renumbering, `ibid.` note styles, and sorted
//! bibliography generation), and emits a formatted copy without ever overwriting the source file.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zip::ZipArchive;

use crate::doc_scanner_ooxml::{
    preview_docx_bytes, preview_odt_bytes, scan_docx_bytes, scan_odt_bytes,
};
use crate::note_refresh::{
    AloneTexts, LinkEdit, NoteLink, NoteProblem, citation_links, link_edit, note_markdown,
};
use crate::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
    decode_html_entities,
};

/// Document format detected or requested for scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanDocumentKind {
    Markdown,
    Rtf,
    Docx,
    Odt,
}

impl ScanDocumentKind {
    /// Detect document kind from file path extension and leading text content.
    pub fn detect(path: Option<&Path>, content: &str) -> Self {
        if let Some(ext_kind) = Self::from_extension(path) {
            return ext_kind;
        }
        let trimmed = content.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with("{\\rtf") {
            Self::Rtf
        } else {
            Self::Markdown
        }
    }

    /// Detect document kind from file path extension and raw bytes (recognizing `.docx`, `.odt`,
    /// `.rtf`, and Markdown/plain text).
    pub fn detect_bytes(path: Option<&Path>, bytes: &[u8]) -> Self {
        if let Some(ext_kind) = Self::from_extension(path) {
            return ext_kind;
        }
        if (bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06"))
            && let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes))
        {
            if archive.by_name("word/document.xml").is_ok() {
                return Self::Docx;
            }
            if archive.by_name("content.xml").is_ok() {
                return Self::Odt;
            }
        }
        let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let first_non_ws = stripped
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(stripped.len());
        if stripped[first_non_ws..].starts_with(b"{\\rtf") {
            Self::Rtf
        } else {
            Self::Markdown
        }
    }

    fn from_extension(path: Option<&Path>) -> Option<Self> {
        let ext = path?.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("docx") {
            Some(Self::Docx)
        } else if ext.eq_ignore_ascii_case("odt") {
            Some(Self::Odt)
        } else if ext.eq_ignore_ascii_case("rtf") {
            Some(Self::Rtf)
        } else {
            None
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown / Plain Text",
            Self::Rtf => "Rich Text Format (RTF)",
            Self::Docx => "Word Document (.docx)",
            Self::Odt => "OpenDocument Text (.odt)",
        }
    }
}

/// Non-destructive default output path: `<stem> (cited).<ext>` in the same directory.
pub fn default_scanned_output_path(input: &Path) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new(""));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document");
    match input.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => parent.join(format!("{stem} (cited).{ext}")),
        _ => parent.join(format!("{stem} (cited)")),
    }
}

/// Options for scanning and formatting a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanDocumentOptions {
    pub style_id: String,
    pub locale: Option<String>,
    pub kind: Option<ScanDocumentKind>,
    pub include_bibliography: bool,
}

impl Default for ScanDocumentOptions {
    fn default() -> Self {
        Self {
            style_id: "apa".to_owned(),
            locale: None,
            kind: None,
            include_bibliography: true,
        }
    }
}

/// One parsed citation item inside a scanned cluster.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScannedCitationItem {
    pub citekey: Option<String>,
    pub author_hint: Option<String>,
    pub year_hint: Option<String>,
    pub locator: Option<String>,
    pub label: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub suppress_author: bool,
    pub raw_segment: String,
}

/// One detected citation marker span in the source document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedCluster {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub raw_marker: String,
    pub items: Vec<ScannedCitationItem>,
}

/// Diagnostic for an unmatched citation reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmatchedMarker {
    pub line: usize,
    pub raw_marker: String,
    pub query: String,
}

/// Per-cluster preview row displayed in the Document Citation Scanner UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanPreviewRow {
    pub line: usize,
    pub raw_marker: String,
    pub matched_keys: Vec<String>,
    pub matched_titles: Vec<String>,
    pub unmatched_queries: Vec<String>,
}

/// Result of scanning and formatting a Markdown or RTF document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanDocumentResult {
    pub kind: ScanDocumentKind,
    pub output: String,
    pub total_clusters: usize,
    pub matched_clusters: usize,
    /// Clusters with at least one resolved and at least one unresolved source. They are left
    /// unformatted in the output and are not counted in `matched_clusters`.
    pub partial_clusters: usize,
    pub unmatched_markers: Vec<UnmatchedMarker>,
    pub bibliography_inserted: bool,
    pub used_placeholder: bool,
    pub preview: Vec<ScanPreviewRow>,
}

/// Lightweight preview result produced before exporting the formatted document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanPreviewResult {
    pub kind: ScanDocumentKind,
    pub total_clusters: usize,
    pub matched_clusters: usize,
    /// Clusters with at least one resolved and at least one unresolved source.
    pub partial_clusters: usize,
    pub unmatched_markers: Vec<UnmatchedMarker>,
    pub preview: Vec<ScanPreviewRow>,
}

// -----------------------------------------------------------------------------
// Library Resolution Index
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct IndexedItem<'a> {
    pub(crate) item_key: String,
    pub(crate) preferred_citekey: String,
    pub(crate) title: String,
    pub(crate) value: &'a Value,
    first_surname_lower: String,
    all_surnames_lower: Vec<String>,
    pub(crate) year: String,
}

pub(crate) struct LibraryIndex<'a> {
    items: Vec<IndexedItem<'a>>,
    by_exact_key: HashMap<String, usize>,
    by_norm_key: HashMap<String, usize>,
}

impl<'a> LibraryIndex<'a> {
    pub(crate) fn build(library_items: &'a [Value]) -> Self {
        let mut items = Vec::with_capacity(library_items.len());
        let mut by_exact_key = HashMap::new();
        let mut by_norm_key = HashMap::new();

        for value in library_items {
            let item_key = value
                .get("key")
                .or_else(|| value.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_default()
                .to_owned();
            if item_key.is_empty() {
                continue;
            }
            let title = value
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let year = extract_year_from_item(value);
            let surnames = extract_surnames_lower(value);
            let first_surname_lower = surnames.first().cloned().unwrap_or_default();

            let idx = items.len();
            let mut candidate_keys = Vec::new();
            let mut preferred_citekey: Option<String> = None;
            if let Some(ck) = value
                .get("citationKey")
                .or_else(|| value.get("citation_key"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                preferred_citekey = Some(ck.to_owned());
                candidate_keys.push(ck.to_owned());
            }
            if let Some(extra) = value.get("extra").and_then(Value::as_str)
                && let Some(ck) = extract_citation_key_from_extra(extra)
            {
                if preferred_citekey.is_none() {
                    preferred_citekey = Some(ck.clone());
                }
                candidate_keys.push(ck);
            }
            if let Some(id) = value
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                candidate_keys.push(id.to_owned());
            }
            candidate_keys.push(item_key.clone());

            for key in candidate_keys {
                let lower = key.to_ascii_lowercase();
                by_exact_key.entry(lower.clone()).or_insert(idx);
                let norm = normalize_key(&lower);
                if !norm.is_empty() {
                    by_norm_key.entry(norm).or_insert(idx);
                }
            }

            let preferred_citekey = preferred_citekey.unwrap_or_else(|| item_key.clone());
            items.push(IndexedItem {
                item_key,
                preferred_citekey,
                title,
                value,
                first_surname_lower,
                all_surnames_lower: surnames,
                year,
            });
        }

        Self {
            items,
            by_exact_key,
            by_norm_key,
        }
    }

    /// The library item a marker names: by its key when it has one, else by author and year when
    /// exactly one item matches. The error is what to report for a marker left unformatted.
    pub(crate) fn resolve(&self, item: &ScannedCitationItem) -> Result<&IndexedItem<'a>, String> {
        if let Some(ck) = &item.citekey {
            // An explicit key that is not in the library never falls back to author and year:
            // that could cite a different work.
            return self.resolve_key(ck).ok_or_else(|| ck.clone());
        }

        let (Some(author_hint), Some(year_hint)) =
            (item.author_hint.as_deref(), item.year_hint.as_deref())
        else {
            return Err(item.raw_segment.clone());
        };
        let target_year = year_hint.trim();
        let target_surname = first_surname_token_lower(author_hint);
        if target_surname.is_empty() || target_year.is_empty() {
            return Err(item.raw_segment.clone());
        }
        // First-author matches win over matches on any author.
        let mut matches: Vec<&IndexedItem<'a>> = self
            .items
            .iter()
            .filter(|it| it.year == target_year && it.first_surname_lower == target_surname)
            .collect();
        if matches.is_empty() {
            matches = self
                .items
                .iter()
                .filter(|it| {
                    it.year == target_year
                        && it.all_surnames_lower.iter().any(|s| s == &target_surname)
                })
                .collect();
        }
        match matches.as_slice() {
            [only] => Ok(*only),
            [] => Err(item.raw_segment.clone()),
            several => Err(format!(
                "{} (ambiguous: {} library items match; add #citekey)",
                item.raw_segment,
                several.len()
            )),
        }
    }
}

impl<'a> LibraryIndex<'a> {
    /// The item an item key or citation key names, ignoring case, then punctuation.
    pub(crate) fn resolve_key(&self, key: &str) -> Option<&IndexedItem<'a>> {
        let lower = key.trim().to_ascii_lowercase();
        let found = self.by_exact_key.get(&lower).or_else(|| {
            let norm = normalize_key(&lower);
            self.by_norm_key.get(&norm).filter(|_| !norm.is_empty())
        });
        found.and_then(|&idx| self.items.get(idx))
    }
}

fn normalize_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn extract_citation_key_from_extra(extra: &str) -> Option<String> {
    for line in extra.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("citation key:")
            .or_else(|| lower.strip_prefix("tex.citationkey:"))
        {
            let offset = trimmed.len() - rest.len();
            let val = trimmed[offset..].trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn extract_year_from_item(item: &Value) -> String {
    if let Some(y) = item.get("year").and_then(Value::as_i64) {
        return y.to_string();
    }
    if let Some(y) = item.get("year").and_then(Value::as_str)
        && let Some(found) = find_four_digit_year(y)
    {
        return found.to_owned();
    }
    if let Some(d) = item.get("date").and_then(Value::as_str)
        && let Some(found) = find_four_digit_year(d)
    {
        return found.to_owned();
    }
    if let Some(parts) = item
        .get("issued")
        .and_then(|v| v.get("date-parts"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(y) = parts.as_i64() {
            return y.to_string();
        }
        if let Some(y) = parts.as_str()
            && let Some(found) = find_four_digit_year(y)
        {
            return found.to_owned();
        }
    }
    String::new()
}

fn extract_surnames_lower(item: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(creators) = item.get("creators").and_then(Value::as_array) {
        for c in creators {
            let surname = c
                .get("lastName")
                .or_else(|| c.get("name"))
                .or_else(|| c.get("family"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if !surname.is_empty() {
                out.push(surname.to_lowercase());
            }
        }
    }
    if out.is_empty()
        && let Some(authors) = item.get("author").and_then(Value::as_array)
    {
        for a in authors {
            let surname = a
                .get("family")
                .or_else(|| a.get("literal"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if !surname.is_empty() {
                out.push(surname.to_lowercase());
            }
        }
    }
    out
}

fn first_surname_token_lower(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_start_matches('-')
        .split(" et al")
        .next()
        .unwrap_or(raw)
        .split('&')
        .next()
        .unwrap_or(raw)
        .split(" and ")
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_end_matches([',', '.']);
    cleaned.to_lowercase()
}

fn find_four_digit_year(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    for i in 0..=bytes.len() - 4 {
        if bytes[i..i + 4].iter().all(u8::is_ascii_digit) {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if prev_ok && next_ok {
                let slice = &s[i..i + 4];
                if let Ok(n) = slice.parse::<u16>()
                    && (1400..=2100).contains(&n)
                {
                    return Some(slice);
                }
            }
        }
    }
    None
}

// -----------------------------------------------------------------------------
// Marker Parsing (Pandoc & Scannable Curly-Brace Syntax)
// -----------------------------------------------------------------------------

fn is_citekey_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | ':' | '-' | '.' | '+' | '/')
}

fn parse_locator_from_text(raw: &str) -> (Option<String>, Option<String>, Option<String>) {
    let trimmed = raw.trim().trim_start_matches(',').trim();
    if trimmed.is_empty() {
        return (None, None, None);
    }

    const PREFIX_MAP: &[(&str, &str)] = &[
        ("pp.", "page"),
        ("p.", "page"),
        ("chap.", "chapter"),
        ("ch.", "chapter"),
        ("sec.", "section"),
        ("fig.", "figure"),
        ("vol.", "volume"),
        ("no.", "issue"),
        ("para.", "paragraph"),
        ("ll.", "line"),
        ("l.", "line"),
        ("fol.", "folio"),
        ("pt.", "part"),
        ("bk.", "book"),
        ("col.", "column"),
        ("s.v.", "sub-verbo"),
        ("op.", "opus"),
        ("§", "section"),
        ("¶", "paragraph"),
    ];

    let lower = trimmed.to_ascii_lowercase();
    for &(prefix, label) in PREFIX_MAP {
        if lower.starts_with(prefix) {
            let after_prefix = &trimmed[prefix.len()..];
            let next_ok = after_prefix.is_empty()
                || after_prefix.starts_with(char::is_whitespace)
                || after_prefix.starts_with(|c: char| c.is_ascii_digit());
            if !next_ok {
                continue;
            }
            let rest = after_prefix.trim_start();
            // Consume locator value (digits, roman numerals, ranges, commas followed by digits).
            let mut end_idx = 0;
            for (idx, ch) in rest.char_indices() {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '–' | '—' | '.' | ':') {
                    end_idx = idx + ch.len_utf8();
                } else if ch == ',' {
                    // Allow comma if followed by whitespace + digit (e.g. "12, 15")
                    let lookahead = rest[idx + 1..].trim_start();
                    if lookahead.starts_with(|c: char| c.is_ascii_digit()) {
                        end_idx = idx + ch.len_utf8();
                    } else {
                        break;
                    }
                } else if ch.is_whitespace() {
                    let lookahead = rest[idx..].trim_start();
                    if end_idx > 0
                        && rest[..end_idx].ends_with(',')
                        && lookahead.starts_with(|c: char| c.is_ascii_digit())
                    {
                        end_idx = idx + ch.len_utf8();
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            let loc_val = rest[..end_idx].trim().trim_end_matches(['.', ',']).to_owned();
            if !loc_val.is_empty() {
                let rem = rest[end_idx..].trim();
                let suffix = if rem.is_empty() {
                    None
                } else {
                    Some(rem.to_owned())
                };
                return (Some(label.to_owned()), Some(loc_val), suffix);
            }
        }
    }

    (None, None, Some(trimmed.to_owned()))
}

/// Parse the inner text of a Pandoc citation bracket `[...]`.
/// Returns `None` if the bracket does not look like a citation cluster.
pub fn parse_pandoc_cluster_inner(inner: &str) -> Option<Vec<ScannedCitationItem>> {
    let trimmed = inner.trim();
    if trimmed.is_empty() || trimmed.starts_with('^') {
        return None;
    }

    let mut out = Vec::new();
    for raw_seg in trimmed.split(';') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        // Locate `@citekey` (optionally preceded by `-` for suppress-author) not preceded by alnum.
        let mut at_pos = None;
        for (idx, ch) in seg.char_indices() {
            if ch == '@' {
                let prev_char = seg[..idx].chars().next_back();
                let prev_ok = match prev_char {
                    None => true,
                    Some(c) if c.is_whitespace() || c == '-' => true,
                    _ => false,
                };
                if prev_ok {
                    // Check there's at least one key char after `@`
                    if seg[idx + 1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    {
                        at_pos = Some(idx);
                        break;
                    }
                }
            }
        }
        let at_idx = at_pos?;
        let mut before = seg[..at_idx].trim_end();
        let suppress_author = if let Some(stripped) = before.strip_suffix('-') {
            let valid_dash = stripped
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace);
            if valid_dash {
                before = stripped.trim_end();
                true
            } else {
                false
            }
        } else {
            false
        };
        let prefix = if before.is_empty() {
            None
        } else {
            Some(before.to_owned())
        };

        let after_at = &seg[at_idx + 1..];
        let mut key_end = 0;
        for (i, ch) in after_at.char_indices() {
            if is_citekey_char(ch) {
                key_end = i + ch.len_utf8();
            } else {
                break;
            }
        }
        let key_slice = after_at[..key_end].trim_end_matches(['.', ':', ',', ';']);
        if key_slice.is_empty() {
            return None;
        }
        let remainder = after_at[key_slice.len()..].trim();
        let (label, locator, suffix) = parse_locator_from_text(remainder);

        out.push(ScannedCitationItem {
            citekey: Some(key_slice.to_owned()),
            author_hint: None,
            year_hint: None,
            locator,
            label,
            prefix,
            suffix,
            suppress_author,
            raw_segment: seg.to_owned(),
        });
    }

    if out.is_empty() { None } else { Some(out) }
}

/// Parse the inner text of a scannable curly-brace marker `{...}`.
/// Supports:
/// - `{Author, Year #key}`
/// - `{prefix | Author, Year, p. 12 | suffix #key}`
/// - `{-Author, Year #key}`
/// - `{Author, Year}` (fallback author-year resolution)
/// - Multi-item clusters separated by `;`
pub fn parse_scannable_cluster_inner(inner: &str) -> Option<Vec<ScannedCitationItem>> {
    let trimmed = inner.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('{')
        || trimmed.ends_with('}')
        || trimmed.eq_ignore_ascii_case("BIBLIOGRAPHY")
    {
        return None;
    }

    let mut out = Vec::new();
    for raw_seg in trimmed.split(';') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }

        // Extract trailing `#citekey` or `@citekey` if present.
        let (body_part, citekey) = extract_scannable_key(seg);

        // Pipe-delimited form:
        // - 3 parts: `prefix | core | suffix`
        // - 2 parts: `prefix | core` (if part 2 has year/author) OR `core | suffix` (if part 1 has year)
        // - 1 part:  `core`
        let pipe_parts: Vec<&str> = body_part.split('|').map(str::trim).collect();
        let (prefix, core, pipe_suffix) = match pipe_parts.as_slice() {
            [a, b, c] => (
                non_empty(a),
                *b,
                non_empty(c),
            ),
            [a, b] => {
                if find_four_digit_year(b).is_some() || find_four_digit_year(a).is_none() {
                    (non_empty(a), *b, None)
                } else {
                    (None, *a, non_empty(b))
                }
            }
            [only] => (None, *only, None),
            _ => return None,
        };

        let core_trimmed = core.trim();
        let (suppress_author, core_body) = if let Some(rest) = core_trimmed.strip_prefix('-') {
            (true, rest.trim())
        } else {
            (false, core_trimmed)
        };

        let year_hint = find_four_digit_year(core_body).map(str::to_owned);
        let (author_hint, trailing_after_year) = if let Some(ref yr) = year_hint {
            if let Some(yr_pos) = core_body.find(yr.as_str()) {
                let auth = core_body[..yr_pos]
                    .trim()
                    .trim_end_matches(',')
                    .trim();
                let after = core_body[yr_pos + yr.len()..].trim();
                (non_empty(auth), after)
            } else {
                (non_empty(core_body), "")
            }
        } else {
            (non_empty(core_body), "")
        };

        // Guard against matching random `{...}` prose/JSON/LaTeX:
        // must have either an explicit `#key` OR both an author hint and a 4-digit year.
        if citekey.is_none() && (author_hint.is_none() || year_hint.is_none()) {
            return None;
        }

        let (label, locator, loc_suffix) = parse_locator_from_text(trailing_after_year);
        let suffix = match (loc_suffix, pipe_suffix) {
            (Some(a), Some(b)) => Some(format!("{a} {b}")),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        out.push(ScannedCitationItem {
            citekey,
            author_hint,
            year_hint,
            locator,
            label,
            prefix,
            suffix,
            suppress_author,
            raw_segment: seg.to_owned(),
        });
    }

    if out.is_empty() { None } else { Some(out) }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

fn extract_scannable_key(seg: &str) -> (&str, Option<String>) {
    // Look for the last `#key` or `@key` token separated by whitespace or start-of-string.
    let mut found: Option<(usize, usize)> = None;
    for (idx, ch) in seg.char_indices() {
        if matches!(ch, '#' | '@') {
            let prev_ok = seg[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || c == '|');
            if prev_ok {
                let after = &seg[idx + 1..];
                let mut key_end = 0;
                for (i, c) in after.char_indices() {
                    if is_citekey_char(c) {
                        key_end = i + c.len_utf8();
                    } else {
                        break;
                    }
                }
                let key = after[..key_end].trim_end_matches(['.', ',', ';']);
                if !key.is_empty() && after[key.len()..].trim().is_empty() {
                    found = Some((idx, idx + 1 + key.len()));
                }
            }
        }
    }
    if let Some((sigil_idx, key_end)) = found {
        let key = seg[sigil_idx + 1..key_end].to_owned();
        let before = seg[..sigil_idx].trim_end();
        (before, Some(key))
    } else {
        (seg, None)
    }
}

// -----------------------------------------------------------------------------
// Markdown / Plain Text Span Scanner
// -----------------------------------------------------------------------------

fn line_number_at(text: &str, byte_offset: usize) -> usize {
    text[..byte_offset.min(text.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1
}

/// Scan a Markdown or plain-text document for Pandoc (`[@key]`) and scannable (`{Author, Year #key}`)
/// citation markers, skipping fenced code blocks, inline code spans, and HTML comments.
pub fn parse_markdown_clusters(doc: &str) -> Vec<ScannedCluster> {
    let mut clusters = Vec::new();
    let bytes = doc.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_fence: Option<(u8, usize)> = None;

    while i < len {
        // Track fenced code blocks at start of line.
        let at_line_start = i == 0 || bytes[i - 1] == b'\n';
        if at_line_start {
            let mut j = i;
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j < len && (bytes[j] == b'`' || bytes[j] == b'~') {
                let ch = bytes[j];
                let mut count = 0;
                while j + count < len && bytes[j + count] == ch {
                    count += 1;
                }
                if count >= 3 {
                    match in_fence {
                        None => in_fence = Some((ch, count)),
                        Some((fch, fcount)) if fch == ch && count >= fcount => {
                            in_fence = None;
                        }
                        _ => {}
                    }
                    while i < len && bytes[i] != b'\n' {
                        i += 1;
                    }
                    if i < len {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        if in_fence.is_some() {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            continue;
        }

        // Skip HTML comments (`<!-- ... -->`)
        if doc[i..].starts_with("<!--") {
            if let Some(end_rel) = doc[i + 4..].find("-->") {
                i += 4 + end_rel + 3;
                continue;
            }
            break;
        }

        // Skip inline code spans (`` `...` ``)
        if bytes[i] == b'`' {
            let mut ticks = 0;
            while i + ticks < len && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            let delim = &doc[i..i + ticks];
            if let Some(end_rel) = doc[i + ticks..].find(delim) {
                i += ticks + end_rel + ticks;
                continue;
            }
            i += ticks;
            continue;
        }

        // Skip backslash escapes
        if bytes[i] == b'\\' && i + 1 < len {
            let next_ch_len = doc[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + next_ch_len;
            continue;
        }

        // Pandoc citation `[...]`
        if bytes[i] == b'[' {
            if let Some(close_rel) = find_closing_delim(&doc[i + 1..], b'[', b']') {
                let close = i + 1 + close_rel;
                // Do not treat Markdown links `[text](url)` as citations.
                let followed_by_paren = close + 1 < len && bytes[close + 1] == b'(';
                if !followed_by_paren {
                    let inner = &doc[i + 1..close];
                    if let Some(items) = parse_pandoc_cluster_inner(inner) {
                        clusters.push(ScannedCluster {
                            start: i,
                            end: close + 1,
                            line: line_number_at(doc, i),
                            raw_marker: doc[i..=close].to_owned(),
                            items,
                        });
                        i = close + 1;
                        continue;
                    }
                }
            }
            i += 1;
            continue;
        }

        // Scannable curly-brace marker `{...}` (skip double braces `{{...}}`)
        if bytes[i] == b'{' {
            if i + 1 < len && bytes[i + 1] == b'{' {
                if let Some(end_rel) = doc[i + 2..].find("}}") {
                    i += 2 + end_rel + 2;
                    continue;
                }
                i += 2;
                continue;
            }
            if let Some(close_rel) = find_closing_delim(&doc[i + 1..], b'{', b'}') {
                let close = i + 1 + close_rel;
                let inner = &doc[i + 1..close];
                if let Some(items) = parse_scannable_cluster_inner(inner) {
                    clusters.push(ScannedCluster {
                        start: i,
                        end: close + 1,
                        line: line_number_at(doc, i),
                        raw_marker: doc[i..=close].to_owned(),
                        items,
                    });
                    i = close + 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        let ch_len = doc[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    clusters
}

/// The clusters of a Markdown document that is exported as a formatted copy: the markers of
/// [`parse_markdown_clusters`] and the citation links, whose parts come by their cluster's start.
fn parse_markdown_document(doc: &str) -> (Vec<ScannedCluster>, HashMap<usize, Option<NoteLink>>) {
    let links = citation_links(doc);
    let mut link_parts = HashMap::with_capacity(links.len());
    let mut clusters = parse_markdown_clusters(doc);
    if links.is_empty() {
        return (clusters, link_parts);
    }
    clusters.retain(|c| !links.iter().any(|(link, _)| link.span.contains(&c.start)));
    clusters.extend(links.into_iter().map(|(citation, items)| {
        link_parts.insert(citation.span.start, citation.link);
        ScannedCluster {
            start: citation.span.start,
            end: citation.span.end,
            line: line_number_at(doc, citation.span.start),
            raw_marker: doc[citation.span].to_owned(),
            items,
        }
    }));
    clusters.sort_by_key(|c| c.start);
    (clusters, link_parts)
}

fn find_closing_delim(slice: &str, open: u8, close: u8) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' && (bytes[i + 1..].starts_with(b"\n") || bytes[i + 1..].starts_with(b"\r\n"))
        {
            // Stop at blank paragraph breaks.
            return None;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == open {
            depth += 1;
        } else if b == close {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
        i += 1;
    }
    None
}

// -----------------------------------------------------------------------------
// RTF Span Scanner, Unescaper & Rich-Text Emitter
// -----------------------------------------------------------------------------

const RTF_SKIP_DESTINATIONS: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "listtable",
    "listoverridetable",
    "revtbl",
    "rsidtbl",
    "generator",
    "themedata",
    "colorschememapping",
    "datastore",
    "latentstyles",
    "xmlnstbl",
    "mmathPr",
    "header",
    "footer",
    "headerl",
    "headerr",
    "headerf",
    "footerl",
    "footerr",
    "footerf",
];

/// Decode an RTF text fragment (such as the body of a citation marker) into plain UTF-8 text.
/// Handles `\{`, `\}`, `\\`, `\'hh` (Windows-1252), `\uN?` (Unicode), `\~`, `\_`, `\-`,
/// and strips inline formatting control words like `\i0`, `\cf1`, `\lang1033`.
pub fn unescape_rtf_text(rtf: &str) -> String {
    let bytes = rtf.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut uc_skip: usize = 1;

    while i < len {
        let b = bytes[i];
        if b == b'{' || b == b'}' {
            i += 1;
            continue;
        }
        if b == b'\r' || b == b'\n' {
            i += 1;
            continue;
        }
        if b != b'\\' {
            if let Some(ch) = rtf[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
            continue;
        }
        if i + 1 >= len {
            break;
        }
        let next = bytes[i + 1];
        match next {
            b'{' | b'}' | b'\\' => {
                out.push(next as char);
                i += 2;
            }
            b'~' => {
                out.push('\u{00A0}');
                i += 2;
            }
            b'_' => {
                out.push('-');
                i += 2;
            }
            b'-' => {
                i += 2;
            }
            b'\'' => {
                if i + 3 < len
                    && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 2..i + 4])
                    && let Ok(byte_val) = u8::from_str_radix(hex_str, 16)
                {
                    out.push(cp1252_to_char(byte_val));
                    i += 4;
                } else {
                    i += 2;
                }
            }
            c if c.is_ascii_alphabetic() => {
                let word_start = i + 1;
                let mut j = word_start;
                while j < len && bytes[j].is_ascii_alphabetic() {
                    j += 1;
                }
                let word = &rtf[word_start..j];
                let num_start = j;
                if j < len && bytes[j] == b'-' {
                    j += 1;
                }
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                let param = if j > num_start {
                    rtf[num_start..j].parse::<i32>().ok()
                } else {
                    None
                };
                if j < len && bytes[j] == b' ' {
                    j += 1;
                }
                match word {
                    "uc" => {
                        if let Some(n) = param
                            && n >= 0
                        {
                            uc_skip = n as usize;
                        }
                    }
                    "u" => {
                        if let Some(code_raw) = param {
                            let code_u16 = if code_raw < 0 {
                                (code_raw + 65536) as u16
                            } else {
                                code_raw as u16
                            };
                            if let Some(ch) = char::from_u32(u32::from(code_u16)) {
                                out.push(ch);
                            }
                            // Skip `\ucN` fallback character(s) (typically `?` or `\'hh`).
                            let mut skipped = 0;
                            while skipped < uc_skip && j < len {
                                if bytes[j] == b'\\' && j + 3 < len && bytes[j + 1] == b'\'' {
                                    j += 4;
                                } else if bytes[j] == b'\\' && j + 1 < len {
                                    j += 2;
                                } else {
                                    j += 1;
                                }
                                skipped += 1;
                            }
                        }
                    }
                    "endash" => out.push('\u{2013}'),
                    "emdash" => out.push('\u{2014}'),
                    "lquote" => out.push('\u{2018}'),
                    "rquote" => out.push('\u{2019}'),
                    "ldblquote" => out.push('\u{201C}'),
                    "rdblquote" => out.push('\u{201D}'),
                    "tab" => out.push('\t'),
                    _ => {}
                }
                i = j;
            }
            _ => {
                i += 2;
            }
        }
    }
    out
}

fn cp1252_to_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => char::from(other),
    }
}

/// Scan an RTF document for escaped curly-brace (`\{Author, Year #key\}`) and Pandoc (`[@key]`)
/// citation clusters while skipping RTF header/font/color/stylesheet destinations.
pub fn parse_rtf_clusters(rtf: &str) -> Vec<ScannedCluster> {
    let mut clusters = Vec::new();
    let bytes = rtf.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut depth: usize = 0;
    let mut skip_depth: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        if b == b'{' {
            depth += 1;
            if skip_depth.is_none() {
                // Peek destination control word right after `{`.
                let mut j = i + 1;
                while j < len && (bytes[j] == b'\r' || bytes[j] == b'\n' || bytes[j] == b' ') {
                    j += 1;
                }
                if j + 1 < len && bytes[j] == b'\\' {
                    if bytes[j + 1] == b'*' {
                        skip_depth = Some(depth);
                    } else if bytes[j + 1].is_ascii_alphabetic() {
                        let w_start = j + 1;
                        let mut w_end = w_start;
                        while w_end < len && bytes[w_end].is_ascii_alphabetic() {
                            w_end += 1;
                        }
                        let word = &rtf[w_start..w_end];
                        if RTF_SKIP_DESTINATIONS.contains(&word) {
                            skip_depth = Some(depth);
                        }
                    }
                }
            }
            i += 1;
            continue;
        }
        if b == b'}' {
            if skip_depth == Some(depth) {
                skip_depth = None;
            }
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if skip_depth.is_some() {
            if b == b'\\' && i + 1 < len {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        // RTF-escaped curly-brace citation marker `\{ ... \}`
        if b == b'\\' && i + 1 < len && bytes[i + 1] == b'{' {
            // Skip `\{\{BIBLIOGRAPHY\}\}` double braces
            if i + 3 < len && bytes[i + 2] == b'\\' && bytes[i + 3] == b'{' {
                i += 4;
                continue;
            }
            if let Some(end_excl) = find_rtf_escaped_close_brace(rtf, i + 2) {
                let inner_rtf = &rtf[i + 2..end_excl - 2];
                let decoded = unescape_rtf_text(inner_rtf);
                if let Some(items) = parse_scannable_cluster_inner(&decoded) {
                    clusters.push(ScannedCluster {
                        start: i,
                        end: end_excl,
                        line: line_number_at(rtf, i),
                        raw_marker: format!("{{{}}}", decoded.trim()),
                        items,
                    });
                    i = end_excl;
                    continue;
                }
            }
            i += 2;
            continue;
        }

        // Pandoc bracket marker `[ ... ]` inside RTF body text
        if b == b'[' {
            if let Some(close_idx) = find_rtf_close_bracket(rtf, i + 1) {
                let inner_rtf = &rtf[i + 1..close_idx];
                let decoded = unescape_rtf_text(inner_rtf);
                if let Some(items) = parse_pandoc_cluster_inner(&decoded) {
                    clusters.push(ScannedCluster {
                        start: i,
                        end: close_idx + 1,
                        line: line_number_at(rtf, i),
                        raw_marker: format!("[{}]", decoded.trim()),
                        items,
                    });
                    i = close_idx + 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        if b == b'\\' && i + 1 < len {
            let next = bytes[i + 1];
            if next.is_ascii_alphabetic() {
                let mut j = i + 1;
                while j < len && bytes[j].is_ascii_alphabetic() {
                    j += 1;
                }
                if j < len && bytes[j] == b'-' {
                    j += 1;
                }
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j < len && bytes[j] == b' ' {
                    j += 1;
                }
                i = j;
            } else if next == b'\'' && i + 3 < len {
                i += 4;
            } else {
                i += 2;
            }
            continue;
        }

        let ch_len = rtf[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    clusters
}

fn find_rtf_escaped_close_brace(rtf: &str, start: usize) -> Option<usize> {
    let bytes = rtf.as_bytes();
    let len = bytes.len();
    let mut i = start;
    while i < len {
        let b = bytes[i];
        if b == b'}' {
            // Don't cross an outer RTF group boundary.
            return None;
        }
        if b == b'\\' && i + 1 < len {
            if bytes[i + 1] == b'}' {
                return Some(i + 2);
            }
            if rtf[i..].starts_with("\\par")
                && !bytes.get(i + 4).is_some_and(u8::is_ascii_alphabetic)
            {
                return None;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn find_rtf_close_bracket(rtf: &str, start: usize) -> Option<usize> {
    let bytes = rtf.as_bytes();
    let len = bytes.len();
    let mut i = start;
    while i < len {
        let b = bytes[i];
        if b == b']' {
            return Some(i);
        }
        if b == b'}' {
            return None;
        }
        if b == b'\\' && i + 1 < len {
            if rtf[i..].starts_with("\\par")
                && !bytes.get(i + 4).is_some_and(u8::is_ascii_alphabetic)
            {
                return None;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

/// Escape plain text for RTF output (escaping `\`, `{`, `}` and encoding non-ASCII via `\uN?`).
pub fn escape_rtf_plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\line "),
            '\r' => {}
            '\t' => out.push_str("\\tab "),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut utf16_buf = [0u16; 2];
                for unit in c.encode_utf16(&mut utf16_buf) {
                    let signed = *unit as i16;
                    out.push_str(&format!("\\u{signed}?"));
                }
            }
        }
    }
    out
}

/// Convert `citeproc-rs` HTML (with `<i>`, `<em>`, `<b>`, `<strong>`, `<sup>`, `<sub>`,
/// small-caps `<span>`, and HTML entities) into valid RTF rich text.
pub fn html_to_rtf(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 32);
    let mut i = 0;
    let bytes = html.as_bytes();
    let mut span_stack: Vec<bool> = Vec::new(); // true if span opened an RTF group (e.g. \scaps)

    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(gt_rel) = html[i..].find('>')
        {
            let tag_raw = html[i + 1..i + gt_rel].trim();
            let lower = tag_raw.to_ascii_lowercase();
            let name = lower
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("");
            let is_close = lower.starts_with('/');

            match (name, is_close) {
                ("i" | "em", false) => out.push_str("{\\i "),
                ("i" | "em", true) => out.push('}'),
                ("b" | "strong", false) => out.push_str("{\\b "),
                ("b" | "strong", true) => out.push('}'),
                ("sup", false) => out.push_str("{\\super "),
                ("sup", true) => out.push('}'),
                ("sub", false) => out.push_str("{\\sub "),
                ("sub", true) => out.push('}'),
                ("u", false) => out.push_str("{\\ul "),
                ("u", true) => out.push('}'),
                ("br", false) => out.push_str("\\line "),
                ("span", false) => {
                    if lower.contains("small-caps") {
                        out.push_str("{\\scaps ");
                        span_stack.push(true);
                    } else if lower.contains("font-style:italic")
                        || lower.contains("font-style: italic")
                    {
                        out.push_str("{\\i ");
                        span_stack.push(true);
                    } else if lower.contains("font-weight:bold")
                        || lower.contains("font-weight: bold")
                    {
                        out.push_str("{\\b ");
                        span_stack.push(true);
                    } else {
                        span_stack.push(false);
                    }
                }
                ("span", true) if span_stack.pop() == Some(true) => {
                    out.push('}');
                }
                _ => {}
            }
            i += gt_rel + 1;
            continue;
        }

        // Accumulate plain text segment until next `<`
        let next_lt = html[i..].find('<').map_or(html.len(), |rel| i + rel);
        let decoded = decode_html_entities(&html[i..next_lt]);
        out.push_str(&escape_rtf_plain(&decoded));
        i = next_lt;
    }

    out
}

/// Convert `citeproc-rs` HTML into clean Markdown inline text (`*italic*`, `**bold**`, `<sup>...</sup>`).
pub fn html_to_markdown(html: &str) -> String {
    markdown_from_html(html, |text, out| out.push_str(text))
}

/// [`html_to_markdown`] with `push_text` appending the text between tags, so a caller can escape it.
pub(crate) fn markdown_from_html(html: &str, push_text: impl Fn(&str, &mut String)) -> String {
    // Emphasis opens right before its first letter and closes right after its last: Markdown
    // ignores marks with white space on the inner side. Nested tags count as one.
    fn open(mark: &str, depth: &mut usize, waiting: &mut String) {
        *depth += 1;
        if *depth == 1 {
            waiting.push_str(mark);
        }
    }
    fn close(mark: &str, depth: &mut usize, waiting: &mut String, out: &mut String) {
        if *depth == 0 {
            return;
        }
        *depth -= 1;
        if *depth > 0 {
            return;
        }
        if waiting.ends_with(mark) {
            waiting.truncate(waiting.len() - mark.len());
        } else {
            out.insert_str(out.trim_end().len(), mark);
        }
    }
    let (mut italic, mut bold) = (0, 0);
    let mut waiting = String::new();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(gt_rel) = html[i..].find('>')
        {
            let tag_raw = html[i + 1..i + gt_rel].trim();
            let lower = tag_raw.to_ascii_lowercase();
            let is_close = lower.starts_with('/');
            let name = lower
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("");
            match (name, is_close) {
                ("i" | "em", false) => open("*", &mut italic, &mut waiting),
                ("i" | "em", true) => close("*", &mut italic, &mut waiting, &mut out),
                ("b" | "strong", false) => open("**", &mut bold, &mut waiting),
                ("b" | "strong", true) => close("**", &mut bold, &mut waiting, &mut out),
                ("sup", false) => out.push_str("<sup>"),
                ("sup", true) => out.push_str("</sup>"),
                ("sub", false) => out.push_str("<sub>"),
                ("sub", true) => out.push_str("</sub>"),
                ("br", false) => out.push('\n'),
                // The number and the text of a list entry are separate blocks.
                ("div", _) if !out.is_empty() && !out.ends_with(char::is_whitespace) => {
                    out.push(' ');
                }
                _ => {}
            }
            i += gt_rel + 1;
            continue;
        }
        let next_lt = html[i..].find('<').map_or(html.len(), |rel| i + rel);
        let decoded = decode_html_entities(&html[i..next_lt]);
        let text = decoded.trim_start();
        out.push_str(&decoded[..decoded.len() - text.len()]);
        if !text.is_empty() {
            out.push_str(&waiting);
            waiting.clear();
            push_text(text, &mut out);
        }
        i = next_lt;
    }
    out.trim().to_owned()
}

// -----------------------------------------------------------------------------
// Document Scanning & Formatting Engine
// -----------------------------------------------------------------------------

fn preview_text_document(
    content: &str,
    library_items: &[Value],
    kind: ScanDocumentKind,
) -> ScanPreviewResult {
    let scanned = match kind {
        ScanDocumentKind::Markdown => parse_markdown_document(content).0,
        ScanDocumentKind::Rtf => parse_rtf_clusters(content),
        ScanDocumentKind::Docx | ScanDocumentKind::Odt => Vec::new(),
    };
    let index = LibraryIndex::build(library_items);

    let mut matched_clusters = 0usize;
    let mut partial_clusters = 0usize;
    let mut unmatched_markers = Vec::new();
    let mut preview = Vec::with_capacity(scanned.len());

    for cluster in &scanned {
        let mut matched_keys = Vec::new();
        let mut matched_titles = Vec::new();
        let mut unmatched_queries = Vec::new();

        for item in &cluster.items {
            match index.resolve(item) {
                Ok(found) => {
                    matched_keys.push(found.item_key.clone());
                    matched_titles.push(if found.title.is_empty() {
                        found.item_key.clone()
                    } else {
                        found.title.clone()
                    });
                }
                Err(query) => {
                    unmatched_queries.push(query.clone());
                    unmatched_markers.push(UnmatchedMarker {
                        line: cluster.line,
                        raw_marker: cluster.raw_marker.clone(),
                        query,
                    });
                }
            }
        }

        if !cluster.items.is_empty() && unmatched_queries.is_empty() {
            matched_clusters += 1;
        } else if !matched_keys.is_empty() {
            partial_clusters += 1;
        }
        preview.push(ScanPreviewRow {
            line: cluster.line,
            raw_marker: cluster.raw_marker.clone(),
            matched_keys,
            matched_titles,
            unmatched_queries,
        });
    }

    ScanPreviewResult {
        kind,
        total_clusters: scanned.len(),
        matched_clusters,
        partial_clusters,
        unmatched_markers,
        preview,
    }
}

/// Preview citations in raw document bytes (`.docx`, `.odt`, `.rtf`, or `.md`/`.txt`).
pub fn preview_document_bytes(
    path: Option<&Path>,
    bytes: &[u8],
    library_items: &[Value],
    options: &ScanDocumentOptions,
) -> Result<ScanPreviewResult> {
    let kind = options
        .kind
        .unwrap_or_else(|| ScanDocumentKind::detect_bytes(path, bytes));
    match kind {
        ScanDocumentKind::Docx => preview_docx_bytes(bytes, library_items),
        ScanDocumentKind::Odt => preview_odt_bytes(bytes, library_items),
        ScanDocumentKind::Markdown | ScanDocumentKind::Rtf => {
            let text = String::from_utf8_lossy(bytes);
            Ok(preview_text_document(&text, library_items, kind))
        }
    }
}

/// Scan and format raw document bytes (`.docx`, `.odt`, `.rtf`, or `.md`/`.txt`), returning the
/// formatted output bytes alongside the scan summary.
pub fn scan_document_bytes(
    path: Option<&Path>,
    bytes: &[u8],
    library_items: &[Value],
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<(Vec<u8>, ScanDocumentResult)> {
    let kind = options
        .kind
        .unwrap_or_else(|| ScanDocumentKind::detect_bytes(path, bytes));
    match kind {
        ScanDocumentKind::Docx => scan_docx_bytes(bytes, library_items, runtime, options),
        ScanDocumentKind::Odt => scan_odt_bytes(bytes, library_items, runtime, options),
        ScanDocumentKind::Markdown | ScanDocumentKind::Rtf => {
            let text = String::from_utf8_lossy(bytes);
            let mut effective = options.clone();
            effective.kind = Some(kind);
            let res = runtime.scan_and_format_document(&text, library_items, path, &effective)?;
            let out_bytes = res.output.as_bytes().to_vec();
            Ok((out_bytes, res))
        }
    }
}

/// Preview citations in a document file on disk (`.docx`, `.odt`, `.rtf`, or `.md`/`.txt`).
#[cfg(not(target_arch = "wasm32"))]
pub fn preview_document_file(
    path: &Path,
    library_items: &[Value],
    options: &ScanDocumentOptions,
) -> Result<ScanPreviewResult> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("failed to read document file {}", path.display()))?;
    preview_document_bytes(Some(path), &bytes, library_items, options)
}

/// Scan and format citations in a document file on disk (`.docx`, `.odt`, `.rtf`, or `.md`/`.txt`),
/// writing the formatted copy to `output` without modifying `input`.
#[cfg(not(target_arch = "wasm32"))]
pub fn scan_document_file(
    input: &Path,
    output: &Path,
    library_items: &[Value],
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<ScanDocumentResult> {
    let bytes = std::fs::read(input)
        .with_context(|| format!("failed to read document file {}", input.display()))?;
    let (out_bytes, res) =
        scan_document_bytes(Some(input), &bytes, library_items, runtime, options)?;
    std::fs::write(output, &out_bytes)
        .with_context(|| format!("failed to write formatted document {}", output.display()))?;
    Ok(res)
}

impl CiteRuntime {
    /// Preview citations found in a Markdown or RTF document against `library_items` without
    /// formatting or writing any files.
    pub fn preview_scan_document(
        &self,
        content: &str,
        library_items: &[Value],
        path: Option<&Path>,
        explicit_kind: Option<ScanDocumentKind>,
    ) -> ScanPreviewResult {
        let kind = explicit_kind.unwrap_or_else(|| ScanDocumentKind::detect(path, content));
        preview_text_document(content, library_items, kind)
    }

    /// Scan a Markdown or RTF document, resolve markers against `library_items`, format all
    /// matched clusters in document order through `citeproc-rs`, and insert/append the
    /// formatted bibliography.
    pub fn scan_and_format_document(
        &self,
        content: &str,
        library_items: &[Value],
        path: Option<&Path>,
        opts: &ScanDocumentOptions,
    ) -> Result<ScanDocumentResult> {
        let kind = opts
            .kind
            .unwrap_or_else(|| ScanDocumentKind::detect(path, content));
        let mut links = HashMap::new();
        let scanned = match kind {
            ScanDocumentKind::Markdown => {
                let (clusters, link_parts) = parse_markdown_document(content);
                links = link_parts;
                clusters
            }
            ScanDocumentKind::Rtf => parse_rtf_clusters(content),
            ScanDocumentKind::Docx | ScanDocumentKind::Odt => {
                return Err(anyhow!(
                    "{} files are binary archives; use scan_document_bytes or scan_document_file",
                    kind.label()
                ));
            }
        };
        let index = LibraryIndex::build(library_items);

        let style = self.style_summary(&opts.style_id, opts.locale.as_deref());
        let is_note_style = style.as_ref().is_ok_and(|s| s.class == "note");

        let mut cite_clusters: Vec<CiteCluster> = Vec::new();
        let mut cluster_to_span_idx: Vec<usize> = Vec::new();
        let mut referenced_keys: HashSet<String> = HashSet::new();
        let mut referenced_values: Vec<Value> = Vec::new();
        let mut unmatched_markers = Vec::new();
        let mut partial_clusters = 0usize;
        let mut preview = Vec::with_capacity(scanned.len());

        for (span_idx, cluster) in scanned.iter().enumerate() {
            let mut matched_keys = Vec::new();
            let mut matched_titles = Vec::new();
            let mut unmatched_queries = Vec::new();
            let mut csl_items = Vec::new();
            let mut resolved_values: HashMap<String, Value> = HashMap::new();

            for item in &cluster.items {
                match index.resolve(item) {
                    Ok(found) => {
                        matched_keys.push(found.item_key.clone());
                        matched_titles.push(if found.title.is_empty() {
                            found.item_key.clone()
                        } else {
                            found.title.clone()
                        });
                        resolved_values
                            .entry(found.item_key.clone())
                            .or_insert_with(|| found.value.clone());
                        csl_items.push(CiteClusterItem {
                            id: found.item_key.clone(),
                            locator: item.locator.clone(),
                            label: item.label.clone(),
                            prefix: item.prefix.clone(),
                            suffix: item.suffix.clone(),
                            suppress_author: item.suppress_author,
                            author_only: false,
                        });
                    }
                    Err(query) => {
                        unmatched_queries.push(query.clone());
                        unmatched_markers.push(UnmatchedMarker {
                            line: cluster.line,
                            raw_marker: cluster.raw_marker.clone(),
                            query,
                        });
                    }
                }
            }

            // A cluster with any unresolved item is left byte-for-byte in the document: replacing
            // it with only the resolved citations would silently delete the unresolved source.
            if !csl_items.is_empty() && unmatched_queries.is_empty() {
                for item in &csl_items {
                    if referenced_keys.insert(item.id.clone()) {
                        if let Some(found) = resolved_values.remove(&item.id) {
                            referenced_values.push(found);
                        }
                    }
                }
                let note_index = if is_note_style {
                    Some((cite_clusters.len() + 1) as u32)
                } else {
                    None
                };
                cite_clusters.push(CiteCluster {
                    id: format!("scan-{}", cite_clusters.len() + 1),
                    items: csl_items,
                    note_index,
                    unsorted: false,
                });
                cluster_to_span_idx.push(span_idx);
            } else if !matched_keys.is_empty() {
                partial_clusters += 1;
            }

            preview.push(ScanPreviewRow {
                line: cluster.line,
                raw_marker: cluster.raw_marker.clone(),
                matched_keys,
                matched_titles,
                unmatched_queries,
            });
        }

        let mut matched_clusters = cite_clusters.len();
        if cite_clusters.is_empty() {
            return Ok(ScanDocumentResult {
                kind,
                output: content.to_owned(),
                total_clusters: scanned.len(),
                matched_clusters: 0,
                partial_clusters,
                unmatched_markers,
                bibliography_inserted: false,
                used_placeholder: false,
                preview,
            });
        }

        let session_key = CiteSessionKey::new(
            "doc-scanner",
            &opts.style_id,
            opts.locale.as_deref(),
            CiteOutputFormat::Html,
        );
        let formatted = self.format_document_once(
            &session_key,
            CiteRuntimeEngine::CiteprocRs,
            &referenced_values,
            &cite_clusters,
            &[],
            opts.include_bibliography,
        )?;

        let formatted_citations = formatted.citations.unwrap_or_default();

        // Build replacement spans (back-to-front so byte offsets remain valid).
        let mut replacements: Vec<(usize, usize, String)> =
            Vec::with_capacity(cluster_to_span_idx.len());
        let mut alone = AloneTexts::with_limit(usize::MAX);
        for (cite_idx, &span_idx) in cluster_to_span_idx.iter().enumerate() {
            let span = &scanned[span_idx];
            let raw_html = formatted_citations
                .get(cite_idx)
                .map(String::as_str)
                .unwrap_or("");
            // A citation link follows the rules of a watched note: a text of the user's stays.
            if let Some(link) = links.get(&span.start) {
                let line = span.line;
                let problem = match link {
                    None => NoteProblem::UnusualLink { line },
                    Some(link) => {
                        let is_alone = || {
                            let locale = opts.locale.as_deref();
                            let items = &cite_clusters[cite_idx].items;
                            self.is_shown_alone(link.shown(), &opts.style_id, locale, &referenced_values, items, &mut alone)
                        };
                        match link_edit(content, link, &note_markdown(raw_html), is_alone) {
                            LinkEdit::UpToDate => continue,
                            LinkEdit::Write(text) => {
                                let range = link.range();
                                replacements.push((range.start, range.end, text));
                                continue;
                            }
                            LinkEdit::NotChecked => NoteProblem::NotCheckedYet { line },
                            LinkEdit::Edited => NoteProblem::EditedLink { line },
                            LinkEdit::Foreign => NoteProblem::ForeignLinkText {
                                line,
                                style: style.as_ref().map_or(&opts.style_id, |s| &s.title).clone(),
                            },
                        }
                    }
                };
                matched_clusters -= 1;
                unmatched_markers.push(UnmatchedMarker {
                    line,
                    raw_marker: span.raw_marker.clone(),
                    query: problem.to_string(),
                });
                continue;
            }
            let rendered = match kind {
                ScanDocumentKind::Markdown => html_to_markdown(raw_html),
                ScanDocumentKind::Rtf => html_to_rtf(raw_html),
                ScanDocumentKind::Docx | ScanDocumentKind::Odt => String::new(),
            };
            if !rendered.is_empty() {
                replacements.push((span.start, span.end, rendered));
            }
        }
        replacements.sort_by_key(|a| std::cmp::Reverse(a.0));

        let mut output = content.to_owned();
        for (start, end, replacement) in replacements {
            if start <= end
                && end <= output.len()
                && output.is_char_boundary(start)
                && output.is_char_boundary(end)
            {
                output.replace_range(start..end, &replacement);
            }
        }

        // Format and insert / append the bibliography if requested and non-empty.
        let mut bibliography_inserted = false;
        let mut used_placeholder = false;
        if opts.include_bibliography {
            let entries_html: Vec<String> = formatted
                .bibliography_detail
                .as_ref()
                .map(|d| d.entries.iter().map(|e| e.html.clone()).collect())
                .filter(|v: &Vec<String>| !v.is_empty())
                .or_else(|| {
                    formatted
                        .bibliography
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|b| vec![b.to_owned()])
                })
                .unwrap_or_default();

            if !entries_html.is_empty() {
                match kind {
                    ScanDocumentKind::Markdown => {
                        let bib_md = entries_html
                            .iter()
                            .map(|h| html_to_markdown(h))
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        if !bib_md.is_empty() {
                            if let Some(new_out) = replace_markdown_bib_placeholder(&output, &bib_md)
                            {
                                output = new_out;
                                used_placeholder = true;
                                bibliography_inserted = true;
                            } else {
                                if !output.ends_with('\n') {
                                    output.push('\n');
                                }
                                output.push_str("\n## References\n\n");
                                output.push_str(&bib_md);
                                output.push('\n');
                                bibliography_inserted = true;
                            }
                        }
                    }
                    ScanDocumentKind::Rtf => {
                        let bib_rtf = entries_html
                            .iter()
                            .map(|h| html_to_rtf(h))
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\\par\\pard ");
                        if !bib_rtf.is_empty() {
                            if let Some(new_out) = replace_rtf_bib_placeholder(&output, &bib_rtf) {
                                output = new_out;
                                used_placeholder = true;
                                bibliography_inserted = true;
                            } else if let Some(last_brace) = output.rfind('}') {
                                let block = format!(
                                    "\\par\\pard {{\\b References}}\\par\\pard {bib_rtf}\\par\n"
                                );
                                output.insert_str(last_brace, &block);
                                bibliography_inserted = true;
                            }
                        }
                    }
                    ScanDocumentKind::Docx | ScanDocumentKind::Odt => {}
                }
            }
        }

        Ok(ScanDocumentResult {
            kind,
            output,
            total_clusters: scanned.len(),
            matched_clusters,
            partial_clusters,
            unmatched_markers,
            bibliography_inserted,
            used_placeholder,
            preview,
        })
    }
}

fn replace_markdown_bib_placeholder(doc: &str, bib_md: &str) -> Option<String> {
    const PLACEHOLDERS: &[&str] = &["{{BIBLIOGRAPHY}}", "<!-- ZINC_BIBLIOGRAPHY -->"];
    for ph in PLACEHOLDERS {
        if let Some(idx) = doc.find(ph) {
            // A list Zinc filled in earlier ends at its own marker and is replaced as a whole.
            let after = &doc[idx + ph.len()..];
            let rest = after
                .find("<!-- /ZINC_BIBLIOGRAPHY")
                .filter(|&end| !after[..end].contains(ph))
                .and_then(|end| after[end..].split_once("-->"))
                .map_or(after, |(_, rest)| rest);
            let mut out = String::with_capacity(doc.len() + bib_md.len());
            out.push_str(&doc[..idx]);
            out.push_str(bib_md);
            out.push_str(rest);
            return Some(out);
        }
    }
    None
}

fn replace_rtf_bib_placeholder(doc: &str, bib_rtf: &str) -> Option<String> {
    const PLACEHOLDERS: &[&str] = &[
        "\\{\\{BIBLIOGRAPHY\\}\\}",
        "{{BIBLIOGRAPHY}}",
        "<!-- ZINC_BIBLIOGRAPHY -->",
    ];
    for ph in PLACEHOLDERS {
        if let Some(idx) = doc.find(ph) {
            let mut out = String::with_capacity(doc.len() + bib_rtf.len());
            out.push_str(&doc[..idx]);
            out.push_str(bib_rtf);
            out.push_str(&doc[idx + ph.len()..]);
            return Some(out);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_library() -> Vec<Value> {
        vec![
            json!({
                "key": "SMITH20A",
                "citationKey": "smith2020a",
                "itemType": "journalArticle",
                "title": "First study on hepatic resection",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }
                ],
                "publicationTitle": "The Lancet",
                "volume": "395",
                "pages": "100-110",
                "date": "2020"
            }),
            json!({
                "key": "SMITH20B",
                "citationKey": "smith2020b",
                "itemType": "journalArticle",
                "title": "Second study on hepatic resection",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }
                ],
                "publicationTitle": "BMJ",
                "volume": "370",
                "pages": "200-210",
                "date": "2020"
            }),
            json!({
                "key": "JONES21",
                "citationKey": "jones2021",
                "itemType": "book",
                "title": "Clinical Trial Design",
                "creators": [
                    { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
                ],
                "publisher": "Oxford University Press",
                "date": "2021"
            }),
        ]
    }

    #[test]
    fn markdown_parser_handles_pandoc_scannable_and_skips_code_blocks() {
        let md = "\
Intro [@smith2020a, p. 12; -@jones2021] and {Smith, 2020 #smith2020b}.
Fallback {Jones, 2021} and link [click here](https://example.com) and `[@ignored]`.

```markdown
[@also_ignored]
{Ignored, 2020 #smith2020a}
```

End {see | Smith, 2020, p. 105 | for details #smith2020a}.
";
        let clusters = parse_markdown_clusters(md);
        assert_eq!(clusters.len(), 4, "clusters: {clusters:#?}");

        assert_eq!(clusters[0].items.len(), 2);
        assert_eq!(clusters[0].items[0].citekey.as_deref(), Some("smith2020a"));
        assert_eq!(clusters[0].items[0].locator.as_deref(), Some("12"));
        assert_eq!(clusters[0].items[0].label.as_deref(), Some("page"));
        assert_eq!(clusters[0].items[1].citekey.as_deref(), Some("jones2021"));
        assert!(clusters[0].items[1].suppress_author);

        assert_eq!(clusters[1].items[0].citekey.as_deref(), Some("smith2020b"));
        assert_eq!(clusters[2].items[0].citekey, None);
        assert_eq!(clusters[2].items[0].author_hint.as_deref(), Some("Jones"));
        assert_eq!(clusters[2].items[0].year_hint.as_deref(), Some("2021"));

        assert_eq!(clusters[3].items[0].prefix.as_deref(), Some("see"));
        assert_eq!(clusters[3].items[0].locator.as_deref(), Some("105"));
        assert_eq!(clusters[3].items[0].suffix.as_deref(), Some("for details"));
    }

    #[test]
    fn author_date_disambiguation_and_bibliography_placeholder_replacement() {
        let rt = CiteRuntime::new();
        let lib = sample_library();
        let md = "\
First claim [@smith2020a]. Second claim {Smith, 2020 #smith2020b}. Fallback {Jones, 2021}.

### Custom Bibliography Heading

{{BIBLIOGRAPHY}}
";
        let res = rt
            .scan_and_format_document(
                md,
                &lib,
                Some(Path::new("draft.md")),
                &ScanDocumentOptions {
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    kind: None,
                    include_bibliography: true,
                },
            )
            .expect("scan apa markdown");

        assert_eq!(res.kind, ScanDocumentKind::Markdown);
        assert_eq!(res.total_clusters, 3);
        assert_eq!(res.matched_clusters, 3);
        assert!(res.unmatched_markers.is_empty());
        assert!(res.bibliography_inserted);
        assert!(res.used_placeholder);
        assert!(!res.output.contains("{{BIBLIOGRAPHY}}"));
        assert!(
            res.output.contains("2020a") && res.output.contains("2020b"),
            "expected APA year disambiguation: {}",
            res.output
        );
        assert!(
            res.output.contains("Jones, 2021"),
            "expected fallback author-year resolution: {}",
            res.output
        );
        assert!(
            res.output.contains("First study on hepatic resection")
                && res.output.contains("Clinical Trial Design"),
            "expected bibliography entries: {}",
            res.output
        );
    }

    #[test]
    fn numeric_vancouver_renumbering_and_unmatched_reporting() {
        let rt = CiteRuntime::new();
        let lib = sample_library();
        let md = "First [@jones2021]. Missing [@doesnotexist]. Second [@smith2020a]. Repeat [@jones2021].";

        let res = rt
            .scan_and_format_document(
                md,
                &lib,
                Some(Path::new("paper.md")),
                &ScanDocumentOptions {
                    style_id: "vancouver".into(),
                    locale: Some("en-US".into()),
                    kind: None,
                    include_bibliography: true,
                },
            )
            .expect("scan vancouver markdown");

        assert_eq!(res.total_clusters, 4);
        assert_eq!(res.matched_clusters, 3);
        assert_eq!(res.unmatched_markers.len(), 1);
        assert_eq!(res.unmatched_markers[0].query, "doesnotexist");
        // Unmatched marker stays intact in output so user never loses text.
        assert!(res.output.contains("[@doesnotexist]"));
        assert!(
            res.output.contains("(1)") && res.output.contains("(2)"),
            "expected Vancouver numbering: {}",
            res.output
        );
        assert!(res.output.contains("## References"));
    }

    #[test]
    fn note_style_emits_ibid_for_consecutive_same_item() {
        let rt = CiteRuntime::new();
        let lib = sample_library();
        let md = "Note one [@smith2020a, p. 101]. Note two [@smith2020a, p. 105].";

        let res = rt
            .scan_and_format_document(
                md,
                &lib,
                Some(Path::new("notes.md")),
                &ScanDocumentOptions {
                    style_id: "chicago-note-bibliography".into(),
                    locale: Some("en-US".into()),
                    kind: None,
                    include_bibliography: false,
                },
            )
            .expect("scan chicago note");

        assert_eq!(res.matched_clusters, 2);
        // Chicago 17/18 note style either emits Ibid. or shortened subsequent form (Smith, ...)
        assert!(
            res.output.contains("101") && res.output.contains("105"),
            "expected both locators formatted: {}",
            res.output
        );
        assert!(
            res.output.to_ascii_lowercase().contains("ibid")
                || res.output.contains("Smith, \"First Study")
                || res.output.contains("Smith,"),
            "expected subsequent/ibid note format: {}",
            res.output
        );
    }

    #[test]
    fn rtf_scanner_handles_escapes_unicode_italics_and_preserves_structure() {
        let rt = CiteRuntime::new();
        let lib = vec![json!({
            "key": "MULLER24",
            "citationKey": "muller2024",
            "itemType": "journalArticle",
            "title": "Études cliniques avancées",
            "creators": [
                { "creatorType": "author", "firstName": "Lukas", "lastName": "Müller" }
            ],
            "publicationTitle": "Annales de Chirurgie",
            "volume": "12",
            "pages": "45-60",
            "date": "2024"
        })];

        let rtf = "{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Times New Roman;}}\n\
\\pard Results \\{M\\u252?ller, \\cf1 2024 #muller2024\\} and [@muller2024, p. 48].\\par\n}";

        let res = rt
            .scan_and_format_document(
                rtf,
                &lib,
                Some(Path::new("manuscript.rtf")),
                &ScanDocumentOptions {
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    kind: None,
                    include_bibliography: true,
                },
            )
            .expect("scan rtf");

        assert_eq!(res.kind, ScanDocumentKind::Rtf);
        assert_eq!(res.total_clusters, 2);
        assert_eq!(res.matched_clusters, 2);
        assert!(res.bibliography_inserted);
        assert!(res.output.starts_with("{\\rtf1\\ansi\\deff0{\\fonttbl"));
        assert!(res.output.ends_with('}'));
        // Non-ASCII ü (U+00FC = 252) encoded via RTF \u252?
        assert!(
            res.output.contains("\\u252?"),
            "expected RTF Unicode escape for ü: {}",
            res.output
        );
        // Journal title in APA bibliography must be italicized with RTF {\i ...}
        assert!(
            res.output.contains("{\\i "),
            "expected RTF italics in bibliography: {}",
            res.output
        );
    }

    #[test]
    fn html_to_rtf_converts_formatting_tags_and_escapes() {
        let html = "<i>The Lancet</i>, <b>395</b><sup>2</sup> &amp; {test} — café";
        let rtf = html_to_rtf(html);
        assert_eq!(
            rtf,
            "{\\i The Lancet}, {\\b 395}{\\super 2} & \\{test\\} \\u8212? caf\\u233?"
        );
    }

    #[test]
    fn exporting_a_note_formats_its_citation_links_and_replaces_its_filled_list() {
        let note = "[@jones2021] and [\\[1\\]](#zn-cite:v1:smith2020a), \
                    [mine](#zn-cite:000000:v1:jones2021).\n\n\
                    <!-- ZINC_BIBLIOGRAPHY -->\n\nStale entry.\n\n<!-- /ZINC_BIBLIOGRAPHY 00000000 -->\n";
        let options = ScanDocumentOptions {
            style_id: "ieee".into(),
            ..ScanDocumentOptions::default()
        };
        let res = CiteRuntime::new()
            .scan_and_format_document(note, &sample_library(), Some(Path::new("n.md")), &options)
            .expect("scan note");
        assert_eq!((res.total_clusters, res.matched_clusters), (3, 2));
        assert_eq!(res.unmatched_markers.len(), 1);
        assert!(
            res.output.starts_with(
                "[1] and [\\[2\\]](#zn-cite:761503:v1:smith2020a), [mine](#zn-cite:000000:v1:jones2021).\n"
            ),
            "{}",
            res.output
        );
        assert!(res.output.contains("First study on hepatic resection"));
        assert!(!res.output.contains("Stale") && !res.output.contains("ZINC_BIBLIOGRAPHY"));
    }

    #[test]
    fn markdown_emphasis_marks_touch_the_words_they_enclose() {
        assert_eq!(
            html_to_markdown("<i><i>The Lancet</i> </i>395, <b> x </b><i> </i>end"),
            "*The Lancet* 395,  **x**  end"
        );
    }

    #[test]
    fn default_output_path_never_overwrites_source() {
        assert_eq!(
            default_scanned_output_path(Path::new("/tmp/manuscript.rtf")),
            PathBuf::from("/tmp/manuscript (cited).rtf")
        );
        assert_eq!(
            default_scanned_output_path(Path::new("/tmp/paper.md")),
            PathBuf::from("/tmp/paper (cited).md")
        );
    }

    fn scan_apa(rt: &CiteRuntime, doc: &str, path: &str) -> ScanDocumentResult {
        rt.scan_and_format_document(
            doc,
            &sample_library(),
            Some(Path::new(path)),
            &ScanDocumentOptions {
                style_id: "apa".into(),
                locale: Some("en-US".into()),
                kind: None,
                include_bibliography: true,
            },
        )
        .expect("scan document")
    }

    #[test]
    fn mixed_cluster_keeps_unresolved_source_in_either_order() {
        let rt = CiteRuntime::new();
        for marker in ["[@smith2020a; @missing]", "[@missing; @smith2020a]"] {
            let doc = format!("Claim {marker}.\n");
            let res = scan_apa(&rt, &doc, "mixed.md");
            assert_eq!(res.total_clusters, 1, "{marker}");
            assert_eq!(res.matched_clusters, 0, "partial cluster is not matched: {marker}");
            assert_eq!(res.partial_clusters, 1, "{marker}");
            assert_eq!(res.unmatched_markers.len(), 1, "{marker}");
            assert_eq!(res.unmatched_markers[0].query, "missing");
            assert_eq!(res.output, doc, "no citation text may be lost: {marker}");
            assert!(!res.bibliography_inserted);
            assert_eq!(res.preview[0].matched_keys.len(), 1);
            assert_eq!(res.preview[0].unmatched_queries, vec!["missing".to_owned()]);

            let preview = rt.preview_scan_document(
                &doc,
                &sample_library(),
                Some(Path::new("mixed.md")),
                None,
            );
            assert_eq!(preview.total_clusters, 1);
            assert_eq!(preview.matched_clusters, 0);
            assert_eq!(preview.partial_clusters, 1);
            assert_eq!(preview.unmatched_markers.len(), 1);
        }
    }

    #[test]
    fn fully_resolved_and_fully_unresolved_clusters_are_counted_exactly() {
        let rt = CiteRuntime::new();

        let ok = scan_apa(&rt, "Claim [@smith2020a; @jones2021].\n", "ok.md");
        assert_eq!(ok.matched_clusters, 1);
        assert_eq!(ok.partial_clusters, 0);
        assert!(ok.unmatched_markers.is_empty());
        assert!(!ok.output.contains('@'), "formatted: {}", ok.output);
        assert!(ok.bibliography_inserted);

        let doc = "Claim [@missing; @gone].\n";
        let none = scan_apa(&rt, doc, "none.md");
        assert_eq!(none.matched_clusters, 0);
        assert_eq!(none.partial_clusters, 0);
        assert_eq!(none.unmatched_markers.len(), 2);
        assert_eq!(none.output, doc);
    }

    #[test]
    fn mixed_cluster_stays_raw_next_to_formatted_clusters() {
        let rt = CiteRuntime::new();
        let res = scan_apa(
            &rt,
            "A [@jones2021]. B [@smith2020a; @missing]. C [@missing; @gone].\n",
            "doc.md",
        );
        assert_eq!(res.total_clusters, 3);
        assert_eq!(res.matched_clusters, 1);
        assert_eq!(res.partial_clusters, 1);
        assert_eq!(res.unmatched_markers.len(), 3);
        assert!(res.output.contains("B [@smith2020a; @missing]."), "{}", res.output);
        assert!(res.output.contains("C [@missing; @gone]."), "{}", res.output);
        assert!(!res.output.contains("[@jones2021]"), "{}", res.output);
        // Only the formatted cluster's source reaches the bibliography.
        assert!(res.output.contains("Clinical Trial Design"), "{}", res.output);
        assert!(!res.output.contains("First study on hepatic resection"), "{}", res.output);
    }

    #[test]
    fn mixed_cluster_is_preserved_in_rtf() {
        let rt = CiteRuntime::new();
        let rtf = "{\\rtf1\\ansi\\pard Claim [@smith2020a; @missing].\\par}";
        let res = scan_apa(&rt, rtf, "mixed.rtf");
        assert_eq!(res.kind, ScanDocumentKind::Rtf);
        assert_eq!(res.matched_clusters, 0);
        assert_eq!(res.partial_clusters, 1);
        assert_eq!(res.output, rtf);
    }

    #[test]
    fn markers_that_do_not_name_exactly_one_item_are_left_untouched() {
        let rt = CiteRuntime::new();
        // Two "Smith 2020" items, and a key the library does not have.
        for marker in ["{Smith, 2020}", "{Jones, 2021 #gone}"] {
            let doc = format!("Claim {marker}.\n");
            let res = scan_apa(&rt, &doc, "ambiguous.md");
            assert_eq!(res.matched_clusters, 0, "{marker}");
            assert_eq!(res.unmatched_markers.len(), 1, "{marker}");
            assert_eq!(res.output, doc, "{marker}");
        }
        let res = scan_apa(&rt, "Claim {Smith, 2020}.\n", "ambiguous.md");
        let query = &res.unmatched_markers[0].query;
        assert!(query.contains("2 library items"), "{query}");
    }

    #[test]
    fn replaces_html_comment_and_rtf_bibliography_placeholders() {
        let rt = CiteRuntime::new();
        let lib = sample_library();

        let md = "Text [@smith2020a].\n\n<!-- ZINC_BIBLIOGRAPHY -->\n";
        let md_res = rt
            .scan_and_format_document(
                md,
                &lib,
                Some(Path::new("a.md")),
                &ScanDocumentOptions {
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    kind: None,
                    include_bibliography: true,
                },
            )
            .expect("scan html comment placeholder");
        assert!(md_res.used_placeholder);
        assert!(md_res.bibliography_inserted);
        assert!(!md_res.output.contains("<!-- ZINC_BIBLIOGRAPHY -->"));
        assert!(md_res.output.contains("First study on hepatic resection"));

        let rtf = "{\\rtf1\\ansi\\pard Claim \\{Smith, 2020 #smith2020a\\}.\\par \\{\\{BIBLIOGRAPHY\\}\\}\\par}";
        let rtf_res = rt
            .scan_and_format_document(
                rtf,
                &lib,
                Some(Path::new("a.rtf")),
                &ScanDocumentOptions {
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    kind: None,
                    include_bibliography: true,
                },
            )
            .expect("scan rtf placeholder");
        assert!(rtf_res.used_placeholder);
        assert!(rtf_res.bibliography_inserted);
        assert!(!rtf_res.output.contains("\\{\\{BIBLIOGRAPHY\\}\\}"));
        assert!(rtf_res.output.contains("First study on hepatic resection"));
    }

    #[test]
    fn detect_bytes_distinguishes_docx_odt_rtf_and_markdown() {
        assert_eq!(
            ScanDocumentKind::detect(Some(Path::new("paper.docx")), ""),
            ScanDocumentKind::Docx
        );
        assert_eq!(
            ScanDocumentKind::detect(Some(Path::new("paper.odt")), ""),
            ScanDocumentKind::Odt
        );
        assert_eq!(
            ScanDocumentKind::detect_bytes(None, b"{\\rtf1\\ansi Hello}"),
            ScanDocumentKind::Rtf
        );
        assert_eq!(
            ScanDocumentKind::detect_bytes(None, b"# Heading\n\nText [@smith2020a]."),
            ScanDocumentKind::Markdown
        );
        assert_eq!(ScanDocumentKind::Docx.label(), "Word Document (.docx)");
        assert_eq!(ScanDocumentKind::Odt.label(), "OpenDocument Text (.odt)");
    }
}
