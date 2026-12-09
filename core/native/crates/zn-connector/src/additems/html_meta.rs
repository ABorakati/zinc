//! Clean-room native Rust web metadata & HTML extractor.
//!
//! Extracts structured bibliographic metadata from HTML pages across all major
//! scholarly and general web standards using a single-pass `O(n)` streaming scanner
//! (no DOM tree allocation, zero `unsafe`, `wasm32-unknown-unknown` clean):
//!
//! 1. **Highwire Press / Google Scholar / BEPress** (`citation_*`, `bepress_citation_*`)
//! 2. **PRISM** (`prism.*`)
//! 3. **Schema.org JSON-LD** (`<script type="application/ld+json">`, including `@graph` and arrays)
//! 4. **COinS** (`<span class="Z3988" title="...">`, OpenURL 1.0 & 0.1)
//! 5. **Dublin Core** (`DC.*`, `dcterms.*`, case-insensitive)
//! 6. **OpenGraph & Article/Book meta** (`og:*`, `article:*`, `book:*`, `twitter:*`)
//! 7. **Standard HTML fallbacks** (`<meta name="author|description|keywords">`, `<link rel="canonical">`, `<title>`, `<html lang>`)
//!
//! Also discovers alternate bibliographic export links (BibTeX, RIS, CSL-JSON) and
//! normalizes scholarly identifiers (DOI, PMID, PMCID, arXiv ID, ISBN, ISSN) so
//! Zinc's Crossref/PubMed/arXiv/ISBN resolvers can enrich sparse pages automatically.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zn_base::util::netguard::ParsedUrl;

use crate::additems::identifiers::{IdKind, ParsedId, find_arxiv_id, normalize_isbn};
use crate::references::ids::normalize_doi;
use crate::references::sources::compact_map;

const MAX_TITLE_BYTES: usize = 1024;
const MAX_JSONLD_BLOCKS: usize = 32;
const MAX_JSONLD_BYTES: usize = 2 * 1024 * 1024;
const MAX_COINS_BLOCKS: usize = 32;
const MAX_ALT_LINKS: usize = 32;
const MAX_KEYWORDS: usize = 64;
const MAX_META_TAGS: usize = 4096;

// ============================================================================
// Public Types
// ============================================================================

/// Alternate bibliographic metadata link discovered in HTML `<link rel="alternate">`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlternateBibLink {
    /// Resolved absolute HTTP(S) URL.
    pub url: String,
    /// Normalized MIME type (e.g. `"application/x-bibtex"`).
    pub media_type: String,
    /// Canonical short format name: `"bibtex"`, `"ris"`, or `"csl-json"`.
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Normalized scholarly identifiers extracted from a web page's metadata and URLs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedIdentifiers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pmid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pmcid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arxiv_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isbns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issn: Option<String>,
}

impl ExtractedIdentifiers {
    /// True if no scholarly identifier was found.
    pub fn is_empty(&self) -> bool {
        self.doi.is_none()
            && self.pmid.is_none()
            && self.pmcid.is_none()
            && self.arxiv_id.is_none()
            && self.isbns.is_empty()
            && self.issn.is_none()
    }

    /// Convert discovered resolvable identifiers into prioritized [`ParsedId`]s for
    /// Zinc's Crossref / PubMed / Europe PMC / arXiv / ISBN resolvers.
    pub fn to_parsed_ids(&self) -> Vec<ParsedId> {
        let mut out = Vec::new();
        if let Some(ref d) = self.doi {
            out.push(ParsedId {
                kind: IdKind::Doi,
                id: d.clone(),
                raw: d.clone(),
            });
        }
        if let Some(ref p) = self.pmid {
            out.push(ParsedId {
                kind: IdKind::Pmid,
                id: p.clone(),
                raw: p.clone(),
            });
        }
        if let Some(ref p) = self.pmcid {
            out.push(ParsedId {
                kind: IdKind::Pmcid,
                id: p.clone(),
                raw: p.clone(),
            });
        }
        if let Some(ref a) = self.arxiv_id {
            out.push(ParsedId {
                kind: IdKind::Arxiv,
                id: a.clone(),
                raw: a.clone(),
            });
        }
        for isbn in &self.isbns {
            if let Some(norm) = normalize_isbn(isbn) {
                out.push(ParsedId {
                    kind: IdKind::Isbn,
                    id: norm.clone(),
                    raw: isbn.clone(),
                });
            }
        }
        out
    }
}

/// Complete output of [`extract_html_metadata`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedPageMetadata {
    /// Zinc-compatible item JSON map (`itemType`, `title`, `creators`, `date`,
    /// `publicationTitle`, `volume`, `issue`, `pages`, `DOI`, `ISSN`, `ISBN`, `url`,
    /// `abstractNote`, `language`, `publisher`, `place`, `extra`, `tags`, `pdf_url`).
    pub item: Map<String, Value>,
    /// Normalized scholarly identifiers extracted from metadata, JSON-LD, COinS, or URLs.
    pub identifiers: ExtractedIdentifiers,
    /// Resolved direct PDF URL if advertised by the page (e.g. `citation_pdf_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_url: Option<String>,
    /// Resolved canonical URL (`<link rel="canonical">`, `citation_abstract_html_url`, `og:url`, or `page_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_url: Option<String>,
    /// Alternate bibliographic export links (`BibTeX`, `RIS`, `CSL-JSON`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternate_links: Vec<AlternateBibLink>,
    /// Metadata standards that contributed fields, in priority order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
}

// ============================================================================
// Internal Extraction Model
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum CreatorEntry {
    Person {
        creator_type: &'static str,
        first_name: String,
        last_name: String,
    },
    Single {
        creator_type: &'static str,
        name: String,
    },
}

impl CreatorEntry {
    fn to_json(&self) -> Value {
        match self {
            Self::Person {
                creator_type,
                first_name,
                last_name,
            } => json!({
                "creatorType": creator_type,
                "firstName": first_name,
                "lastName": last_name,
            }),
            Self::Single { creator_type, name } => json!({
                "creatorType": creator_type,
                "name": name,
            }),
        }
    }

    fn normalized_key(&self) -> String {
        match self {
            Self::Person {
                first_name,
                last_name,
                ..
            } => format!(
                "{}|{}",
                last_name.to_ascii_lowercase(),
                first_name.to_ascii_lowercase()
            ),
            Self::Single { name, .. } => name.to_ascii_lowercase(),
        }
    }
}

#[derive(Debug, Clone)]
struct SourceRecord {
    source_name: &'static str,
    item_type: Option<&'static str>,
    title: Option<String>,
    creators: Vec<CreatorEntry>,
    date: Option<String>,
    date_priority: u8,
    publication_title: Option<String>,
    journal_abbrev: Option<String>,
    conference_title: Option<String>,
    book_title: Option<String>,
    university: Option<String>,
    report_number: Option<String>,
    volume: Option<String>,
    issue: Option<String>,
    first_page: Option<String>,
    last_page: Option<String>,
    pages: Option<String>,
    doi: Option<String>,
    pmid: Option<String>,
    pmcid: Option<String>,
    arxiv_id: Option<String>,
    issn: Option<String>,
    isbns: Vec<String>,
    url: Option<String>,
    pdf_url: Option<String>,
    abstract_note: Option<String>,
    abstract_priority: u8,
    language: Option<String>,
    publisher: Option<String>,
    place: Option<String>,
    keywords: Vec<String>,
}

impl SourceRecord {
    fn new(source_name: &'static str) -> Self {
        Self {
            source_name,
            item_type: None,
            title: None,
            creators: Vec::new(),
            date: None,
            date_priority: 0,
            publication_title: None,
            journal_abbrev: None,
            conference_title: None,
            book_title: None,
            university: None,
            report_number: None,
            volume: None,
            issue: None,
            first_page: None,
            last_page: None,
            pages: None,
            doi: None,
            pmid: None,
            pmcid: None,
            arxiv_id: None,
            issn: None,
            isbns: Vec::new(),
            url: None,
            pdf_url: None,
            abstract_note: None,
            abstract_priority: 0,
            language: None,
            publisher: None,
            place: None,
            keywords: Vec::new(),
        }
    }

    fn has_any_data(&self) -> bool {
        self.item_type.is_some()
            || self.title.is_some()
            || !self.creators.is_empty()
            || self.date.is_some()
            || self.publication_title.is_some()
            || self.journal_abbrev.is_some()
            || self.conference_title.is_some()
            || self.book_title.is_some()
            || self.university.is_some()
            || self.volume.is_some()
            || self.issue.is_some()
            || self.first_page.is_some()
            || self.last_page.is_some()
            || self.pages.is_some()
            || self.doi.is_some()
            || self.pmid.is_some()
            || self.pmcid.is_some()
            || self.arxiv_id.is_some()
            || self.issn.is_some()
            || !self.isbns.is_empty()
            || self.url.is_some()
            || self.pdf_url.is_some()
            || self.abstract_note.is_some()
            || self.language.is_some()
            || self.publisher.is_some()
            || self.place.is_some()
            || !self.keywords.is_empty()
    }

    fn set_date(&mut self, value: Option<String>, priority: u8) {
        if let Some(v) = value
            && !v.is_empty()
            && priority > self.date_priority
        {
            self.date = Some(v);
            self.date_priority = priority;
        }
    }

    fn set_abstract(&mut self, value: Option<String>, priority: u8) {
        if let Some(v) = value
            && !v.is_empty()
            && priority > self.abstract_priority
        {
            self.abstract_note = Some(v);
            self.abstract_priority = priority;
        }
    }

    fn push_isbn(&mut self, raw: &str) {
        if let Some(isbn) = normalize_isbn_value(raw)
            && !self.isbns.contains(&isbn)
        {
            self.isbns.push(isbn);
        }
    }

    fn push_keyword(&mut self, raw: &str) {
        if self.keywords.len() >= MAX_KEYWORDS {
            return;
        }
        let cleaned = clean_text(raw);
        if cleaned.is_empty() {
            return;
        }
        let lower = cleaned.to_lowercase();
        if !self.keywords.iter().any(|k| k.to_lowercase() == lower) {
            self.keywords.push(cleaned);
        }
    }

    fn push_keywords_delimited(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let sep = if trimmed.contains(';') {
            ';'
        } else if trimmed.contains(',') {
            ','
        } else {
            self.push_keyword(trimmed);
            return;
        };
        for part in trimmed.split(sep) {
            self.push_keyword(part);
        }
    }
}

struct MetaTag {
    key: String,
    content: String,
    scheme: Option<String>,
}

// ============================================================================
// HTML Entity Decoding, Text Normalization & URL Resolution
// ============================================================================

/// Decode HTML named and numeric character references (`&amp;`, `&eacute;`, `&#8211;`, `&#x2014;`).
pub fn decode_html_entities(input: &str) -> String {
    if !input.as_bytes().contains(&b'&') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'&' {
            let search_end = (i + 16).min(len);
            if let Some(rel) = bytes[i + 1..search_end].iter().position(|&b| b == b';') {
                let entity = &input[i + 1..i + 1 + rel];
                if let Some(ch) = decode_entity(entity) {
                    out.push(ch);
                    i += rel + 2;
                    continue;
                }
            }
            out.push('&');
            i += 1;
        } else {
            let next_amp = bytes[i..]
                .iter()
                .position(|&b| b == b'&')
                .map_or(len, |rel| i + rel);
            out.push_str(&input[i..next_amp]);
            i = next_amp;
        }
    }
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    if entity.is_empty() {
        return None;
    }
    if let Some(rest) = entity.strip_prefix('#') {
        let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
            if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if rest.is_empty() || rest.len() > 7 || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            rest.parse::<u32>().ok()?
        };
        if code == 0 {
            return None;
        }
        if code == 0x00A0 {
            return Some(' ');
        }
        return char::from_u32(code);
    }

    // Case-sensitive entities first (e.g. Greek & Latin uppercase vs lowercase).
    if let Some(ch) = match entity {
        "Agrave" => Some('\u{00C0}'),
        "Aacute" => Some('\u{00C1}'),
        "Acirc" => Some('\u{00C2}'),
        "Atilde" => Some('\u{00C3}'),
        "Auml" => Some('\u{00C4}'),
        "Aring" => Some('\u{00C5}'),
        "AElig" => Some('\u{00C6}'),
        "Ccedil" => Some('\u{00C7}'),
        "Egrave" => Some('\u{00C8}'),
        "Eacute" => Some('\u{00C9}'),
        "Ecirc" => Some('\u{00CA}'),
        "Euml" => Some('\u{00CB}'),
        "Igrave" => Some('\u{00CC}'),
        "Iacute" => Some('\u{00CD}'),
        "Icirc" => Some('\u{00CE}'),
        "Iuml" => Some('\u{00CF}'),
        "Ntilde" => Some('\u{00D1}'),
        "Ograve" => Some('\u{00D2}'),
        "Oacute" => Some('\u{00D3}'),
        "Ocirc" => Some('\u{00D4}'),
        "Otilde" => Some('\u{00D5}'),
        "Ouml" => Some('\u{00D6}'),
        "Oslash" => Some('\u{00D8}'),
        "Ugrave" => Some('\u{00D9}'),
        "Uacute" => Some('\u{00DA}'),
        "Ucirc" => Some('\u{00DB}'),
        "Uuml" => Some('\u{00DC}'),
        "agrave" => Some('\u{00E0}'),
        "aacute" => Some('\u{00E1}'),
        "acirc" => Some('\u{00E2}'),
        "atilde" => Some('\u{00E3}'),
        "auml" => Some('\u{00E4}'),
        "aring" => Some('\u{00E5}'),
        "aelig" => Some('\u{00E6}'),
        "ccedil" => Some('\u{00E7}'),
        "egrave" => Some('\u{00E8}'),
        "eacute" => Some('\u{00E9}'),
        "ecirc" => Some('\u{00EA}'),
        "euml" => Some('\u{00EB}'),
        "igrave" => Some('\u{00EC}'),
        "iacute" => Some('\u{00ED}'),
        "icirc" => Some('\u{00EE}'),
        "iuml" => Some('\u{00EF}'),
        "ntilde" => Some('\u{00F1}'),
        "ograve" => Some('\u{00F2}'),
        "oacute" => Some('\u{00F3}'),
        "ocirc" => Some('\u{00F4}'),
        "otilde" => Some('\u{00F5}'),
        "ouml" => Some('\u{00F6}'),
        "oslash" => Some('\u{00F8}'),
        "ugrave" => Some('\u{00F9}'),
        "uacute" => Some('\u{00FA}'),
        "ucirc" => Some('\u{00FB}'),
        "uuml" => Some('\u{00FC}'),
        "yacute" => Some('\u{00FD}'),
        "yuml" => Some('\u{00FF}'),
        "szlig" => Some('\u{00DF}'),
        "Alpha" => Some('\u{0391}'),
        "Beta" => Some('\u{0392}'),
        "Gamma" => Some('\u{0393}'),
        "Delta" => Some('\u{0394}'),
        "Sigma" => Some('\u{03A3}'),
        "Omega" => Some('\u{03A9}'),
        "alpha" => Some('\u{03B1}'),
        "beta" => Some('\u{03B2}'),
        "gamma" => Some('\u{03B3}'),
        "delta" => Some('\u{03B4}'),
        "epsilon" => Some('\u{03B5}'),
        "kappa" => Some('\u{03BA}'),
        "lambda" => Some('\u{03BB}'),
        "mu" => Some('\u{03BC}'),
        "pi" => Some('\u{03C0}'),
        "sigma" => Some('\u{03C3}'),
        "tau" => Some('\u{03C4}'),
        "omega" => Some('\u{03C9}'),
        _ => None,
    } {
        return Some(ch);
    }

    match entity.to_ascii_lowercase().as_str() {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" | "ensp" | "emsp" | "thinsp" => Some(' '),
        "ndash" => Some('\u{2013}'),
        "mdash" => Some('\u{2014}'),
        "minus" => Some('\u{2212}'),
        "hellip" => Some('\u{2026}'),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "trade" => Some('\u{2122}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "middot" => Some('\u{00B7}'),
        "bull" => Some('\u{2022}'),
        "times" => Some('\u{00D7}'),
        "plusmn" => Some('\u{00B1}'),
        "deg" => Some('\u{00B0}'),
        "micro" => Some('\u{00B5}'),
        "rarr" => Some('\u{2192}'),
        "larr" => Some('\u{2190}'),
        "sol" => Some('/'),
        "colon" => Some(':'),
        "quest" => Some('?'),
        "equals" => Some('='),
        "num" => Some('#'),
        _ => None,
    }
}

/// Strip inline HTML tags (`<i>`, `<sub>`, `<sup>`, `<p>`, etc.), decode entities, and collapse whitespace.
fn clean_text(raw: &str) -> String {
    let decoded = decode_html_entities(raw);
    let stripped = if decoded.as_bytes().contains(&b'<') {
        strip_inline_tags(&decoded)
    } else {
        decoded
    };
    collapse_ws(&stripped)
}

fn strip_inline_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('>') {
            let tag_inner = &after[..close];
            let looks_like_tag = tag_inner
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'/' || b == b'!');
            if looks_like_tag {
                let is_block = tag_inner.starts_with('/')
                    || tag_inner
                        .split(|c: char| c.is_ascii_whitespace() || c == '/')
                        .next()
                        .is_some_and(|t| {
                            t.eq_ignore_ascii_case("p")
                                || t.eq_ignore_ascii_case("br")
                                || t.eq_ignore_ascii_case("div")
                                || t.eq_ignore_ascii_case("li")
                        });
                if is_block && !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push('<');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() || ch == '\u{00A0}' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn resolve_http_url(raw: &str, base: Option<&ParsedUrl>) -> Option<String> {
    let decoded = decode_html_entities(raw);
    let trimmed = decoded.trim_matches(|c: char| c <= ' ');
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let resolved = match base {
        Some(b) => b.resolve(trimmed).ok()?,
        None => ParsedUrl::parse(trimmed).ok()?,
    };
    if (resolved.scheme != "http" && resolved.scheme != "https") || resolved.hostname.is_empty() {
        return None;
    }
    Some(resolved.href())
}

// ============================================================================
// Identifier, Date & Author Normalization Helpers
// ============================================================================

fn normalize_pmid(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    let tail = if let Some(idx) = lower.find("pubmed.ncbi.nlm.nih.gov/") {
        &t[idx + "pubmed.ncbi.nlm.nih.gov/".len()..]
    } else if let Some(rest) = lower.strip_prefix("info:pmid/") {
        &t[t.len() - rest.len()..]
    } else if let Some(rest) = lower.strip_prefix("pmid:") {
        &t[t.len() - rest.len()..]
    } else if let Some(rest) = lower.strip_prefix("pubmed:") {
        &t[t.len() - rest.len()..]
    } else {
        t
    };
    let tail = tail.trim();
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    if (1..=10).contains(&digits.len()) {
        // Ensure no trailing non-separator garbage (like letters in an alphanumeric code).
        let after = &tail[digits.len()..];
        if after.is_empty()
            || after.starts_with('/')
            || after.starts_with('?')
            || after.starts_with('#')
            || after.starts_with(|c: char| c.is_whitespace())
        {
            return Some(digits);
        }
    }
    None
}

fn normalize_pmcid(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("pmc") {
        let idx = from + rel;
        let prev_ok = idx == 0
            || raw[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if prev_ok {
            let digits_start = idx + 3;
            let mut digits_end = digits_start;
            let b = raw.as_bytes();
            while digits_end < b.len() && b[digits_end].is_ascii_digit() {
                digits_end += 1;
            }
            if digits_end > digits_start {
                let next_ok = digits_end == b.len()
                    || raw[digits_end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
                if next_ok {
                    return Some(raw[idx..digits_end].to_ascii_uppercase());
                }
            }
        }
        from = idx + 3;
    }
    None
}

fn normalize_arxiv(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(found) = find_arxiv_id(t) {
        return Some(found);
    }
    let lower = t.to_ascii_lowercase();
    let stripped = if let Some(rest) = lower.strip_prefix("info:arxiv/") {
        &t[t.len() - rest.len()..]
    } else if let Some(rest) = lower.strip_prefix("arxiv:") {
        &t[t.len() - rest.len()..]
    } else {
        t
    }
    .trim();

    // Bare new-style: YYMM.NNNN[N][vN]
    let b = stripped.as_bytes();
    if b.len() >= 9
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'.'
        && b[5..9].iter().all(u8::is_ascii_digit)
    {
        let mut end = 9;
        if end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        let core = &stripped[..end];
        let rest = &stripped[end..];
        if rest.is_empty()
            || (rest.len() >= 2
                && matches!(rest.as_bytes()[0], b'v' | b'V')
                && rest.as_bytes()[1..].iter().all(u8::is_ascii_digit))
        {
            return Some(core.to_owned());
        }
    }

    // Bare old-style: archive[.XX]/NNNNNNN[vN]
    if let Some(slash) = stripped.find('/') {
        let prefix = &stripped[..slash];
        let suffix = &stripped[slash + 1..];
        if !prefix.is_empty()
            && prefix
                .bytes()
                .all(|c| c.is_ascii_alphabetic() || c == b'-' || c == b'.')
            && suffix.len() >= 7
            && suffix.as_bytes()[..7].iter().all(u8::is_ascii_digit)
        {
            let rest = &suffix[7..];
            if rest.is_empty()
                || (rest.len() >= 2
                    && matches!(rest.as_bytes()[0], b'v' | b'V')
                    && rest.as_bytes()[1..].iter().all(u8::is_ascii_digit))
            {
                return Some(format!("{prefix}/{}", &suffix[..7]));
            }
        }
    }

    None
}

fn normalize_isbn_value(raw: &str) -> Option<String> {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();
    let stripped = if let Some(r) = lower.strip_prefix("urn:isbn:") {
        &t[t.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("isbn-13:") {
        &t[t.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("isbn-10:") {
        &t[t.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("isbn:") {
        &t[t.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("isbn ") {
        &t[t.len() - r.len()..]
    } else {
        t
    };
    let clean: String = stripped
        .chars()
        .map(|c| match c {
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2212}' => '-',
            other => other,
        })
        .collect();
    normalize_isbn(clean.trim())
}

fn normalize_issn(raw: &str) -> Option<String> {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();
    let stripped = if let Some(r) = lower.strip_prefix("urn:issn:") {
        &t[t.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("issn:") {
        &t[t.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("eissn:") {
        &t[t.len() - r.len()..]
    } else {
        t
    }
    .trim();
    let compact: String = stripped
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'X' | 'x'))
        .collect();
    if compact.len() == 8
        && compact.as_bytes()[..7].iter().all(u8::is_ascii_digit)
    {
        let last = compact.as_bytes()[7].to_ascii_uppercase() as char;
        return Some(format!("{}-{}{}", &compact[..4], &compact[4..7], last));
    }
    None
}

fn normalize_doi_value(raw: &str) -> Option<String> {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();
    let stripped = if let Some(r) = lower.strip_prefix("info:doi/") {
        &t[t.len() - r.len()..]
    } else {
        t
    };
    normalize_doi(stripped)
}

fn month_number(m: &str) -> Option<&'static str> {
    let clean = m.trim().trim_end_matches('.');
    if clean.len() < 3 {
        return None;
    }
    let prefix: String = clean.chars().take(3).collect::<String>().to_ascii_lowercase();
    match prefix.as_str() {
        "jan" => Some("01"),
        "feb" => Some("02"),
        "mar" => Some("03"),
        "apr" => Some("04"),
        "may" => Some("05"),
        "jun" => Some("06"),
        "jul" => Some("07"),
        "aug" => Some("08"),
        "sep" => Some("09"),
        "oct" => Some("10"),
        "nov" => Some("11"),
        "dec" => Some("12"),
        _ => None,
    }
}

/// Normalize scholarly date formats (`2023/11/2`, `2023-11-02T12:00:00Z`, `November 2, 2023`) to
/// ISO-8601 `YYYY[-MM[-DD]]` when unambiguous, otherwise returning cleaned text.
fn normalize_date(raw: &str) -> Option<String> {
    let s = clean_text(raw);
    if s.is_empty() {
        return None;
    }
    let b = s.as_bytes();

    // Exact YYYY
    if b.len() == 4 && b.iter().all(u8::is_ascii_digit) {
        return Some(s);
    }

    // YYYY[-/.]M[M]([-/.]D[D])?(T... or space...)?
    if b.len() >= 6 && b[0..4].iter().all(u8::is_ascii_digit) && matches!(b[4], b'-' | b'/' | b'.')
    {
        let date_part = s.split(['T', ' ']).next().unwrap_or(&s);
        let segs: Vec<&str> = date_part.split(['-', '/', '.']).collect();
        if segs.len() >= 2
            && segs[0].len() == 4
            && segs[0].bytes().all(|c| c.is_ascii_digit())
            && (1..=2).contains(&segs[1].len())
            && segs[1].bytes().all(|c| c.is_ascii_digit())
        {
            if let Ok(mo) = segs[1].parse::<u32>()
                && (1..=12).contains(&mo)
            {
                if segs.len() >= 3
                    && (1..=2).contains(&segs[2].len())
                    && segs[2].bytes().all(|c| c.is_ascii_digit())
                    && let Ok(dy) = segs[2].parse::<u32>()
                    && (1..=31).contains(&dy)
                {
                    return Some(format!("{}-{mo:02}-{dy:02}", segs[0]));
                }
                return Some(format!("{}-{mo:02}", segs[0]));
            }
        }
    }

    // "Month DD, YYYY" or "DD Month YYYY" or "Month YYYY" or "YYYY Month DD"
    let tokens: Vec<&str> = s
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() == 2 {
        if let Some(mo) = month_number(tokens[0])
            && tokens[1].len() == 4
            && tokens[1].bytes().all(|c| c.is_ascii_digit())
        {
            return Some(format!("{}-{mo}", tokens[1]));
        }
        if tokens[0].len() == 4
            && tokens[0].bytes().all(|c| c.is_ascii_digit())
            && let Some(mo) = month_number(tokens[1])
        {
            return Some(format!("{}-{mo}", tokens[0]));
        }
    } else if tokens.len() == 3 {
        // Month DD YYYY
        if let Some(mo) = month_number(tokens[0])
            && (1..=2).contains(&tokens[1].len())
            && tokens[1].bytes().all(|c| c.is_ascii_digit())
            && tokens[2].len() == 4
            && tokens[2].bytes().all(|c| c.is_ascii_digit())
            && let Ok(dy) = tokens[1].parse::<u32>()
            && (1..=31).contains(&dy)
        {
            return Some(format!("{}-{mo}-{dy:02}", tokens[2]));
        }
        // DD Month YYYY
        if (1..=2).contains(&tokens[0].len())
            && tokens[0].bytes().all(|c| c.is_ascii_digit())
            && let Some(mo) = month_number(tokens[1])
            && tokens[2].len() == 4
            && tokens[2].bytes().all(|c| c.is_ascii_digit())
            && let Ok(dy) = tokens[0].parse::<u32>()
            && (1..=31).contains(&dy)
        {
            return Some(format!("{}-{mo}-{dy:02}", tokens[2]));
        }
        // YYYY Month DD
        if tokens[0].len() == 4
            && tokens[0].bytes().all(|c| c.is_ascii_digit())
            && let Some(mo) = month_number(tokens[1])
            && (1..=2).contains(&tokens[2].len())
            && tokens[2].bytes().all(|c| c.is_ascii_digit())
            && let Ok(dy) = tokens[2].parse::<u32>()
            && (1..=31).contains(&dy)
        {
            return Some(format!("{}-{mo}-{dy:02}", tokens[0]));
        }
    }

    Some(s)
}

fn parse_author_name(raw: &str, creator_type: &'static str) -> Option<CreatorEntry> {
    let cleaned = clean_text(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Skip bare URLs sometimes placed in `article:author` (e.g. Facebook profile links).
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }
    // Strip leading "By " / "by " byline prefix.
    let name = if trimmed.len() > 3 && trimmed[..3].eq_ignore_ascii_case("by ") {
        trimmed[3..].trim()
    } else {
        trimmed
    };
    if name.is_empty() {
        return None;
    }

    if let Some((last, rest)) = name.split_once(',') {
        let last_t = last.trim();
        let rest_t = rest.trim();
        if last_t.is_empty() {
            return None;
        }
        if rest_t.is_empty() {
            return Some(CreatorEntry::Single {
                creator_type,
                name: last_t.to_owned(),
            });
        }
        // Handle "Last, Jr., First" -> last="Last, Jr.", first="First"
        if let Some((mid, first)) = rest_t.split_once(',') {
            let mid_t = mid.trim();
            let first_t = first.trim();
            if !first_t.is_empty()
                && matches!(
                    mid_t.trim_end_matches('.').to_ascii_lowercase().as_str(),
                    "jr" | "sr" | "ii" | "iii" | "iv"
                )
            {
                return Some(CreatorEntry::Person {
                    creator_type,
                    first_name: first_t.to_owned(),
                    last_name: format!("{last_t}, {mid_t}"),
                });
            }
        }
        return Some(CreatorEntry::Person {
            creator_type,
            first_name: rest_t.to_owned(),
            last_name: last_t.to_owned(),
        });
    }

    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.len() < 2 {
        return Some(CreatorEntry::Single {
            creator_type,
            name: name.to_owned(),
        });
    }

    // Handle trailing generational suffix like "John Smith Jr."
    let last_idx = parts.len() - 1;
    if parts.len() >= 3
        && matches!(
            parts[last_idx].trim_end_matches('.').to_ascii_lowercase().as_str(),
            "jr" | "sr" | "ii" | "iii" | "iv"
        )
    {
        return Some(CreatorEntry::Person {
            creator_type,
            first_name: parts[..last_idx - 1].join(" "),
            last_name: format!("{} {}", parts[last_idx - 1], parts[last_idx]),
        });
    }

    Some(CreatorEntry::Person {
        creator_type,
        first_name: parts[..last_idx].join(" "),
        last_name: parts[last_idx].to_owned(),
    })
}

fn push_authors_list(target: &mut Vec<CreatorEntry>, raw: &str, creator_type: &'static str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.contains(';') {
        for part in trimmed.split(';') {
            if let Some(c) = parse_author_name(part, creator_type) {
                target.push(c);
            }
        }
    } else if let Some(c) = parse_author_name(trimmed, creator_type) {
        target.push(c);
    }
}

fn classify_and_record_identifier(rec: &mut SourceRecord, raw: &str, scheme_hint: Option<&str>, base: Option<&ParsedUrl>) {
    let val = clean_text(raw);
    if val.is_empty() {
        return;
    }
    let scheme = scheme_hint.map(|s| s.trim().to_ascii_lowercase());
    let val_lower = val.to_ascii_lowercase();

    match scheme.as_deref() {
        Some("doi") => {
            if rec.doi.is_none() {
                rec.doi = normalize_doi_value(&val);
            }
            return;
        }
        Some("pmid") | Some("pubmed") => {
            if rec.pmid.is_none() {
                rec.pmid = normalize_pmid(&val);
            }
            return;
        }
        Some("pmcid") | Some("pmc") => {
            if rec.pmcid.is_none() {
                rec.pmcid = normalize_pmcid(&val);
            }
            return;
        }
        Some("arxiv") => {
            if rec.arxiv_id.is_none() {
                rec.arxiv_id = normalize_arxiv(&val);
            }
            return;
        }
        Some("isbn") => {
            rec.push_isbn(&val);
            return;
        }
        Some("issn") | Some("eissn") => {
            if rec.issn.is_none() {
                rec.issn = normalize_issn(&val);
            }
            return;
        }
        _ => {}
    }

    // Heuristic detection when scheme is absent or generic (e.g. URI).
    if val_lower.contains("10.")
        && let Some(doi) = normalize_doi_value(&val)
    {
        if rec.doi.is_none() {
            rec.doi = Some(doi);
        }
        return;
    }
    if val_lower.contains("arxiv")
        && let Some(arx) = normalize_arxiv(&val)
    {
        if rec.arxiv_id.is_none() {
            rec.arxiv_id = Some(arx);
        }
        return;
    }
    if val_lower.starts_with("pmid:")
        || val_lower.starts_with("info:pmid/")
        || val_lower.contains("pubmed.ncbi.nlm.nih.gov/")
    {
        if rec.pmid.is_none() {
            rec.pmid = normalize_pmid(&val);
        }
        return;
    }
    if val_lower.contains("pmc")
        && let Some(pmc) = normalize_pmcid(&val)
    {
        if rec.pmcid.is_none() {
            rec.pmcid = Some(pmc);
        }
        return;
    }
    if (val_lower.starts_with("isbn") || val_lower.starts_with("urn:isbn:"))
        && let Some(isbn) = normalize_isbn_value(&val)
    {
        if !rec.isbns.contains(&isbn) {
            rec.isbns.push(isbn);
        }
        return;
    }
    if (val_lower.starts_with("issn") || val_lower.starts_with("urn:issn:"))
        && let Some(issn) = normalize_issn(&val)
    {
        if rec.issn.is_none() {
            rec.issn = Some(issn);
        }
        return;
    }
    // Bare ISBN-13 / hyphenated ISBN-10
    if let Some(isbn) = normalize_isbn_value(&val) {
        if !rec.isbns.contains(&isbn) {
            rec.isbns.push(isbn);
        }
        return;
    }
    // Bare ISSN (strictly 4 digits + hyphen + 3 digits + digit/X)
    if val.len() == 9
        && val.as_bytes()[4] == b'-'
        && let Some(issn) = normalize_issn(&val)
    {
        if rec.issn.is_none() {
            rec.issn = Some(issn);
        }
        return;
    }
    if (val_lower.starts_with("http://") || val_lower.starts_with("https://"))
        && rec.url.is_none()
    {
        rec.url = resolve_http_url(&val, base);
    }
}

fn extract_ids_from_url(url: &str, ids: &mut ExtractedIdentifiers) {
    let lower = url.to_ascii_lowercase();
    if ids.doi.is_none() && (lower.contains("doi.org/10.") || lower.contains("/doi/10.")) {
        ids.doi = normalize_doi(url);
    }
    if ids.pmid.is_none() && lower.contains("pubmed.ncbi.nlm.nih.gov/") {
        ids.pmid = normalize_pmid(url);
    }
    if ids.pmcid.is_none() && (lower.contains("/pmc/articles/pmc") || lower.contains("pmc.ncbi.nlm.nih.gov/articles/pmc")) {
        ids.pmcid = normalize_pmcid(url);
    }
    if ids.arxiv_id.is_none() && lower.contains("arxiv.org/") {
        ids.arxiv_id = find_arxiv_id(url);
    }
}

// ============================================================================
// Single-Pass Streaming HTML Scanner
// ============================================================================

struct ScannedHtml {
    metas: Vec<MetaTag>,
    jsonld_blocks: Vec<String>,
    coins_titles: Vec<String>,
    canonical_url: Option<String>,
    alt_links: Vec<AlternateBibLink>,
    link_pdf_url: Option<String>,
    html_title: Option<String>,
    html_lang: Option<String>,
    base_url: Option<ParsedUrl>,
}

fn scan_tag_attrs<'a>(
    html: &'a str,
    start: usize,
    mut attrs: Option<&mut Vec<(&'a str, &'a str)>>,
) -> (usize, bool) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = start;
    if let Some(ref mut list) = attrs {
        list.clear();
    }

    while pos < len {
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            return (len, false);
        }
        if bytes[pos] == b'>' {
            return (pos + 1, false);
        }
        if bytes[pos] == b'/' {
            if pos + 1 < len && bytes[pos + 1] == b'>' {
                return (pos + 2, true);
            }
            pos += 1;
            continue;
        }

        let name_start = pos;
        while pos < len
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        let name = &html[name_start..pos];

        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }

        let val = if pos < len && bytes[pos] == b'=' {
            pos += 1;
            while pos < len && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < len && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                let quote = bytes[pos];
                pos += 1;
                let val_start = pos;
                while pos < len && bytes[pos] != quote {
                    pos += 1;
                }
                let slice = &html[val_start..pos];
                if pos < len {
                    pos += 1;
                }
                slice
            } else {
                let val_start = pos;
                while pos < len && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                    pos += 1;
                }
                &html[val_start..pos]
            }
        } else {
            ""
        };

        if !name.is_empty()
            && let Some(ref mut list) = attrs
        {
            list.push((name, val));
        }
    }

    (len, false)
}

#[inline]
fn find_attr<'a>(attrs: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

fn find_closing_raw_tag(html: &str, start: usize, tag_lower: &str) -> (usize, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let tag_bytes = tag_lower.as_bytes();
    let mut pos = start;

    while pos + 2 + tag_bytes.len() <= len {
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'<') else {
            return (len, len);
        };
        let lt = pos + rel;
        if lt + 2 + tag_bytes.len() <= len
            && bytes[lt + 1] == b'/'
            && bytes[lt + 2..lt + 2 + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
        {
            let after = lt + 2 + tag_bytes.len();
            if after == len || bytes[after] == b'>' || bytes[after].is_ascii_whitespace() {
                let next_pos = bytes[after..]
                    .iter()
                    .position(|&b| b == b'>')
                    .map_or(len, |gt| after + gt + 1);
                return (lt, next_pos);
            }
        }
        pos = lt + 1;
    }

    (len, len)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn push_capped(buf: &mut String, text: &str, max_bytes: usize) {
    if buf.len() >= max_bytes || text.is_empty() {
        return;
    }
    let rem = max_bytes - buf.len();
    if text.len() <= rem {
        buf.push_str(text);
    } else {
        let mut cut = rem;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        buf.push_str(&text[..cut]);
    }
}

fn classify_alternate_bib_mime(raw_type: &str) -> Option<(&'static str, &'static str)> {
    let core = raw_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match core.as_str() {
        "application/x-bibtex" | "text/x-bibtex" | "application/bibtex" => {
            Some(("application/x-bibtex", "bibtex"))
        }
        "application/x-research-info-systems" | "application/x-ris" => {
            Some(("application/x-research-info-systems", "ris"))
        }
        "application/vnd.citationstyles.csl+json" | "application/csl+json" => {
            Some(("application/vnd.citationstyles.csl+json", "csl-json"))
        }
        _ => None,
    }
}

fn scan_html(html: &str, page_url: &str) -> ScannedHtml {
    let mut base_url = ParsedUrl::parse(page_url).ok();
    let mut metas = Vec::new();
    let mut jsonld_blocks = Vec::new();
    let mut coins_titles = Vec::new();
    let mut canonical_url: Option<String> = None;
    let mut alt_links = Vec::new();
    let mut seen_alt_urls = HashSet::new();
    let mut link_pdf_url: Option<String> = None;
    let mut html_title: Option<String> = None;
    let mut html_lang: Option<String> = None;
    let mut in_title = false;
    let mut title_buf = String::new();
    let mut saw_base = false;

    let mut attrs: Vec<(&str, &str)> = Vec::with_capacity(8);
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;

    while pos < len {
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'<') else {
            if in_title {
                push_capped(&mut title_buf, &html[pos..], MAX_TITLE_BYTES);
            }
            break;
        };

        let lt = pos + rel;
        if in_title && lt > pos {
            push_capped(&mut title_buf, &html[pos..lt], MAX_TITLE_BYTES);
        }

        if lt + 1 >= len {
            break;
        }

        // Comment: <!-- ... -->
        if bytes[lt..].starts_with(b"<!--") {
            let after = lt + 4;
            pos = match find_subslice(&bytes[after..], b"-->") {
                Some(end) => after + end + 3,
                None => len,
            };
            continue;
        }

        // Declaration / Processing instruction: <!DOCTYPE ...> or <?xml ...?>
        if bytes[lt + 1] == b'!' || bytes[lt + 1] == b'?' {
            pos = bytes[lt + 2..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(len, |gt| lt + 2 + gt + 1);
            continue;
        }

        // Closing tag
        if bytes[lt + 1] == b'/' {
            let name_start = lt + 2;
            let mut p = name_start;
            while p < len
                && !bytes[p].is_ascii_whitespace()
                && bytes[p] != b'>'
                && bytes[p] != b'/'
            {
                p += 1;
            }
            let close_name = &html[name_start..p];
            let next_pos = bytes[p..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(len, |gt| p + gt + 1);
            if in_title && close_name.eq_ignore_ascii_case("title") {
                in_title = false;
                let cleaned = clean_text(&title_buf);
                if !cleaned.is_empty() && html_title.is_none() {
                    html_title = Some(cleaned);
                }
                title_buf.clear();
            }
            pos = next_pos;
            continue;
        }

        // Must begin with ASCII letter to be an HTML element tag
        if !bytes[lt + 1].is_ascii_alphabetic() {
            if in_title {
                push_capped(&mut title_buf, "<", MAX_TITLE_BYTES);
            }
            pos = lt + 1;
            continue;
        }

        let name_start = lt + 1;
        let mut p = name_start;
        while p < len
            && !bytes[p].is_ascii_whitespace()
            && !matches!(bytes[p], b'>' | b'/')
        {
            p += 1;
        }
        let tag_name = &html[name_start..p];

        let wants_attrs = tag_name.eq_ignore_ascii_case("meta")
            || tag_name.eq_ignore_ascii_case("link")
            || tag_name.eq_ignore_ascii_case("script")
            || tag_name.eq_ignore_ascii_case("span")
            || tag_name.eq_ignore_ascii_case("base")
            || tag_name.eq_ignore_ascii_case("html");

        let (next_pos, is_self_closing) = if wants_attrs {
            scan_tag_attrs(html, p, Some(&mut attrs))
        } else {
            scan_tag_attrs(html, p, None)
        };

        if tag_name.eq_ignore_ascii_case("script") {
            let is_jsonld = find_attr(&attrs, "type").is_some_and(|t| {
                let core = t.split(';').next().unwrap_or("").trim();
                core.eq_ignore_ascii_case("application/ld+json")
            });
            if is_self_closing {
                pos = next_pos;
            } else {
                let (body_end, after_close) = find_closing_raw_tag(html, next_pos, "script");
                if is_jsonld && jsonld_blocks.len() < MAX_JSONLD_BLOCKS {
                    let body = html[next_pos..body_end].trim();
                    if !body.is_empty() && body.len() <= MAX_JSONLD_BYTES {
                        jsonld_blocks.push(body.to_owned());
                    }
                }
                pos = after_close;
            }
            continue;
        }

        if tag_name.eq_ignore_ascii_case("style") || tag_name.eq_ignore_ascii_case("textarea") {
            if is_self_closing {
                pos = next_pos;
            } else {
                let tag_lower = if tag_name.eq_ignore_ascii_case("style") {
                    "style"
                } else {
                    "textarea"
                };
                let (_, after_close) = find_closing_raw_tag(html, next_pos, tag_lower);
                pos = after_close;
            }
            continue;
        }

        if tag_name.eq_ignore_ascii_case("title") {
            if !is_self_closing && html_title.is_none() {
                in_title = true;
                title_buf.clear();
            }
            pos = next_pos;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("html") {
            if html_lang.is_none()
                && let Some(lang) = find_attr(&attrs, "lang").or_else(|| find_attr(&attrs, "xml:lang"))
            {
                let l = clean_text(lang);
                if !l.is_empty() {
                    html_lang = Some(l);
                }
            }
            pos = next_pos;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("base") {
            if !saw_base
                && let Some(href) = find_attr(&attrs, "href")
                && let Some(resolved) = resolve_http_url(href, base_url.as_ref())
                && let Ok(parsed) = ParsedUrl::parse(&resolved)
            {
                base_url = Some(parsed);
                saw_base = true;
            }
            pos = next_pos;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("meta") {
            if metas.len() < MAX_META_TAGS
                && let Some(content) = find_attr(&attrs, "content")
            {
                let key = find_attr(&attrs, "name")
                    .or_else(|| find_attr(&attrs, "property"))
                    .or_else(|| find_attr(&attrs, "itemprop"));
                if let Some(k) = key {
                    let kt = k.trim();
                    if !kt.is_empty() {
                        metas.push(MetaTag {
                            key: kt.to_owned(),
                            content: decode_html_entities(content),
                            scheme: find_attr(&attrs, "scheme").map(decode_html_entities),
                        });
                    }
                }
            }
            pos = next_pos;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("link") {
            if let Some(rel_attr) = find_attr(&attrs, "rel")
                && let Some(href) = find_attr(&attrs, "href")
            {
                let mut is_canonical = false;
                let mut is_alternate = false;
                for tok in rel_attr.split_ascii_whitespace() {
                    if tok.eq_ignore_ascii_case("canonical") {
                        is_canonical = true;
                    } else if tok.eq_ignore_ascii_case("alternate") {
                        is_alternate = true;
                    }
                }
                if is_canonical && canonical_url.is_none() {
                    canonical_url = resolve_http_url(href, base_url.as_ref());
                }
                if is_alternate
                    && let Some(mime) = find_attr(&attrs, "type")
                {
                    if let Some((norm_mime, fmt)) = classify_alternate_bib_mime(mime) {
                        if alt_links.len() < MAX_ALT_LINKS
                            && let Some(url) = resolve_http_url(href, base_url.as_ref())
                            && seen_alt_urls.insert(url.clone())
                        {
                            let title = find_attr(&attrs, "title")
                                .map(clean_text)
                                .filter(|s| !s.is_empty());
                            alt_links.push(AlternateBibLink {
                                url,
                                media_type: norm_mime.to_owned(),
                                format: fmt.to_owned(),
                                title,
                            });
                        }
                    } else {
                        let core = mime.split(';').next().unwrap_or("").trim();
                        if link_pdf_url.is_none()
                            && (core.eq_ignore_ascii_case("application/pdf")
                                || core.eq_ignore_ascii_case("application/x-pdf"))
                        {
                            link_pdf_url = resolve_http_url(href, base_url.as_ref());
                        }
                    }
                }
            }
            pos = next_pos;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("span") {
            if coins_titles.len() < MAX_COINS_BLOCKS
                && let Some(class_attr) = find_attr(&attrs, "class")
                && class_attr
                    .split_ascii_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case("z3988"))
                && let Some(title_attr) = find_attr(&attrs, "title")
            {
                let decoded = decode_html_entities(title_attr);
                let t = decoded.trim();
                if !t.is_empty() {
                    coins_titles.push(t.to_owned());
                }
            }
            pos = next_pos;
            continue;
        }

        pos = next_pos;
    }

    ScannedHtml {
        metas,
        jsonld_blocks,
        coins_titles,
        canonical_url,
        alt_links,
        link_pdf_url,
        html_title,
        html_lang,
        base_url,
    }
}

// ============================================================================
// Standard Parsers
// ============================================================================

fn extract_highwire(metas: &[MetaTag], base: Option<&ParsedUrl>) -> SourceRecord {
    let mut rec = SourceRecord::new("highwire");
    let mut singular_authors: Vec<CreatorEntry> = Vec::new();
    let mut plural_authors: Vec<CreatorEntry> = Vec::new();
    let mut editors: Vec<CreatorEntry> = Vec::new();

    for m in metas {
        let key_lower = m.key.to_ascii_lowercase();
        let key = key_lower
            .strip_prefix("bepress_")
            .unwrap_or(&key_lower);
        if !key.starts_with("citation_") {
            continue;
        }
        let val = m.content.trim();
        if val.is_empty() {
            continue;
        }

        match key {
            "citation_title" => {
                if rec.title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.title = Some(t);
                    }
                }
            }
            "citation_author" => {
                if let Some(c) = parse_author_name(val, "author") {
                    singular_authors.push(c);
                }
            }
            "citation_authors" => {
                push_authors_list(&mut plural_authors, val, "author");
            }
            "citation_editor" => {
                if let Some(c) = parse_author_name(val, "editor") {
                    editors.push(c);
                }
            }
            "citation_publication_date" => rec.set_date(normalize_date(val), 4),
            "citation_date" => rec.set_date(normalize_date(val), 3),
            "citation_online_date" => rec.set_date(normalize_date(val), 2),
            "citation_year" => rec.set_date(normalize_date(val), 1),
            "citation_journal_title" => {
                if rec.publication_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publication_title = Some(t);
                    }
                }
            }
            "citation_journal_abbrev" => {
                if rec.journal_abbrev.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.journal_abbrev = Some(t);
                    }
                }
            }
            "citation_conference_title" => {
                if rec.conference_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.conference_title = Some(t);
                    }
                }
            }
            "citation_book_title" => {
                if rec.book_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.book_title = Some(t);
                    }
                }
            }
            "citation_dissertation_institution" => {
                if rec.university.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.university = Some(t);
                    }
                }
            }
            "citation_technical_report_institution" => {
                if rec.publisher.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publisher = Some(t);
                    }
                }
                if rec.item_type.is_none() {
                    rec.item_type = Some("report");
                }
            }
            "citation_technical_report_number" => {
                if rec.report_number.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.report_number = Some(t);
                    }
                }
                if rec.item_type.is_none() {
                    rec.item_type = Some("report");
                }
            }
            "citation_volume" => {
                if rec.volume.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.volume = Some(t);
                    }
                }
            }
            "citation_issue" => {
                if rec.issue.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.issue = Some(t);
                    }
                }
            }
            "citation_firstpage" => {
                if rec.first_page.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.first_page = Some(t);
                    }
                }
            }
            "citation_lastpage" => {
                if rec.last_page.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.last_page = Some(t);
                    }
                }
            }
            "citation_doi" => {
                if rec.doi.is_none() {
                    rec.doi = normalize_doi_value(val);
                }
            }
            "citation_pmid" => {
                if rec.pmid.is_none() {
                    rec.pmid = normalize_pmid(val);
                }
            }
            "citation_pmcid" => {
                if rec.pmcid.is_none() {
                    rec.pmcid = normalize_pmcid(val);
                }
            }
            "citation_arxiv_id" => {
                if rec.arxiv_id.is_none() {
                    rec.arxiv_id = normalize_arxiv(val);
                }
            }
            "citation_issn" => {
                if rec.issn.is_none() {
                    rec.issn = normalize_issn(val);
                }
            }
            "citation_isbn" => {
                rec.push_isbn(val);
            }
            "citation_abstract" => {
                let t = clean_text(val);
                if !t.is_empty() {
                    rec.set_abstract(Some(t), 2);
                }
            }
            "citation_abstract_html_url" => {
                if let Some(u) = resolve_http_url(val, base) {
                    rec.url = Some(u);
                }
            }
            "citation_fulltext_html_url" => {
                if rec.url.is_none() {
                    rec.url = resolve_http_url(val, base);
                }
            }
            "citation_pdf_url" => {
                // Prefer standard citation_pdf_url over bepress_citation_pdf_url if both exist.
                if rec.pdf_url.is_none() || !key_lower.starts_with("bepress_") {
                    if let Some(u) = resolve_http_url(val, base) {
                        rec.pdf_url = Some(u);
                    }
                }
            }
            "citation_publisher" => {
                if rec.publisher.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publisher = Some(t);
                    }
                }
            }
            "citation_language" => {
                if rec.language.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.language = Some(t);
                    }
                }
            }
            "citation_keywords" => {
                rec.push_keywords_delimited(val);
            }
            _ => {}
        }
    }

    if !singular_authors.is_empty() {
        rec.creators = singular_authors;
    } else if !plural_authors.is_empty() {
        rec.creators = plural_authors;
    }
    rec.creators.extend(editors);

    // Infer item type from Highwire structural fields.
    if rec.university.is_some() {
        rec.item_type = Some("thesis");
    } else if rec.conference_title.is_some() {
        rec.item_type = Some("conferencePaper");
    } else if rec.book_title.is_some() {
        rec.item_type = Some("bookSection");
    } else if rec.publication_title.is_some() {
        rec.item_type = Some("journalArticle");
    } else if rec.arxiv_id.is_some() {
        rec.item_type = Some("preprint");
    } else if rec.item_type.is_none() {
        if !rec.isbns.is_empty() && rec.issn.is_none() {
            rec.item_type = Some("book");
        } else if rec.doi.is_some() || rec.pmid.is_some() || rec.volume.is_some() {
            rec.item_type = Some("journalArticle");
        }
    }

    rec
}

fn extract_prism(metas: &[MetaTag], base: Option<&ParsedUrl>) -> SourceRecord {
    let mut rec = SourceRecord::new("prism");

    for m in metas {
        let key_lower = m.key.to_ascii_lowercase();
        let rest = if let Some(r) = key_lower.strip_prefix("prism.") {
            r
        } else if let Some(r) = key_lower.strip_prefix("prism:") {
            r
        } else {
            continue;
        };
        let val = m.content.trim();
        if val.is_empty() {
            continue;
        }

        match rest {
            "doi" => {
                if rec.doi.is_none() {
                    rec.doi = normalize_doi_value(val);
                }
            }
            "title" => {
                if rec.title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.title = Some(t);
                    }
                }
            }
            "publicationname" => {
                if rec.publication_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publication_title = Some(t);
                    }
                }
            }
            "publicationdate" => rec.set_date(normalize_date(val), 3),
            "coverdate" => rec.set_date(normalize_date(val), 2),
            "coverdisplaydate" => rec.set_date(normalize_date(val), 1),
            "volume" => {
                if rec.volume.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.volume = Some(t);
                    }
                }
            }
            "number" | "issueidentifier" => {
                if rec.issue.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.issue = Some(t);
                    }
                }
            }
            "startingpage" => {
                if rec.first_page.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.first_page = Some(t);
                    }
                }
            }
            "endingpage" => {
                if rec.last_page.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.last_page = Some(t);
                    }
                }
            }
            "pagerange" => {
                if rec.pages.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.pages = Some(t);
                    }
                }
            }
            "issn" | "eissn" => {
                if rec.issn.is_none() {
                    rec.issn = normalize_issn(val);
                }
            }
            "isbn" => {
                rec.push_isbn(val);
            }
            "url" => {
                if rec.url.is_none() {
                    rec.url = resolve_http_url(val, base);
                }
            }
            "contenttype" | "genre" | "aggregationtype" => {
                if rec.item_type.is_none() {
                    let v = val.to_ascii_lowercase();
                    if v.contains("book") {
                        rec.item_type = Some("book");
                    } else if v.contains("journal") || v.contains("article") {
                        rec.item_type = Some("journalArticle");
                    } else if v.contains("magazine") {
                        rec.item_type = Some("magazineArticle");
                    } else if v.contains("newspaper") {
                        rec.item_type = Some("newspaperArticle");
                    }
                }
            }
            _ => {}
        }
    }

    if rec.item_type.is_none()
        && (rec.publication_title.is_some() || rec.issn.is_some() || rec.volume.is_some())
    {
        rec.item_type = Some("journalArticle");
    }

    rec
}

fn extract_dublin_core(metas: &[MetaTag], base: Option<&ParsedUrl>) -> SourceRecord {
    let mut rec = SourceRecord::new("dublin-core");

    for m in metas {
        let key_lower = m.key.to_ascii_lowercase();
        let rest = if let Some(r) = key_lower.strip_prefix("dc.") {
            r
        } else if let Some(r) = key_lower.strip_prefix("dc:") {
            r
        } else if let Some(r) = key_lower.strip_prefix("dcterms.") {
            r
        } else if let Some(r) = key_lower.strip_prefix("dcterms:") {
            r
        } else {
            continue;
        };
        let val = m.content.trim();
        if val.is_empty() {
            continue;
        }

        match rest {
            "title" => {
                if rec.title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.title = Some(t);
                    }
                }
            }
            "creator" => {
                if let Some(c) = parse_author_name(val, "author") {
                    rec.creators.push(c);
                }
            }
            "date.issued" | "issued" => rec.set_date(normalize_date(val), 4),
            "date" => rec.set_date(normalize_date(val), 3),
            "date.created" | "created" => rec.set_date(normalize_date(val), 2),
            "date.modified" | "modified" => rec.set_date(normalize_date(val), 1),
            "identifier" => {
                classify_and_record_identifier(&mut rec, val, m.scheme.as_deref(), base);
            }
            "identifier.doi" => {
                if rec.doi.is_none() {
                    rec.doi = normalize_doi_value(val);
                }
            }
            "identifier.issn" => {
                if rec.issn.is_none() {
                    rec.issn = normalize_issn(val);
                }
            }
            "identifier.isbn" => {
                rec.push_isbn(val);
            }
            "source" | "ispartof" | "relation.ispartof" => {
                if rec.publication_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publication_title = Some(t);
                    }
                }
            }
            "publisher" => {
                if rec.publisher.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publisher = Some(t);
                    }
                }
            }
            "abstract" => {
                let t = clean_text(val);
                if !t.is_empty() {
                    rec.set_abstract(Some(t), 2);
                }
            }
            "description" => {
                let t = clean_text(val);
                if !t.is_empty() {
                    rec.set_abstract(Some(t), 1);
                }
            }
            "subject" => {
                rec.push_keywords_delimited(val);
            }
            "language" => {
                if rec.language.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.language = Some(t);
                    }
                }
            }
            "type" => {
                if rec.item_type.is_none() {
                    rec.item_type = map_dc_type(val);
                }
            }
            "citation.volume" => {
                if rec.volume.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.volume = Some(t);
                    }
                }
            }
            "citation.issue" => {
                if rec.issue.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.issue = Some(t);
                    }
                }
            }
            "citation.spage" => {
                if rec.first_page.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.first_page = Some(t);
                    }
                }
            }
            "citation.epage" => {
                if rec.last_page.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.last_page = Some(t);
                    }
                }
            }
            _ => {}
        }
    }

    rec
}

fn map_dc_type(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("booksection") || lower.contains("book chapter") || lower.contains("chapter") {
        Some("bookSection")
    } else if lower.contains("conference") || lower.contains("proceedings") {
        Some("conferencePaper")
    } else if lower.contains("thesis") || lower.contains("dissertation") {
        Some("thesis")
    } else if lower.contains("preprint") {
        Some("preprint")
    } else if lower.contains("dataset") {
        Some("dataset")
    } else if lower.contains("software") {
        Some("computerProgram")
    } else if lower.contains("report") {
        Some("report")
    } else if lower.contains("book") || lower.contains("monograph") {
        Some("book")
    } else if lower.contains("article") || lower.contains("journal") || lower.contains("review") {
        Some("journalArticle")
    } else {
        None
    }
}

// ============================================================================
// Schema.org JSON-LD Extractor
// ============================================================================

fn parse_jsonld_block(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    // Tolerate common HTML comment / CDATA wrappers around JSON-LD.
    let mut cleaned = trimmed;
    for prefix in ["<!--", "/*<![CDATA[*/", "<![CDATA[", "//<![CDATA["] {
        if let Some(rest) = cleaned.strip_prefix(prefix) {
            cleaned = rest.trim();
        }
    }
    for suffix in ["-->", "/*]]>*/", "]]>", "//]]>"] {
        if let Some(rest) = cleaned.strip_suffix(suffix) {
            cleaned = rest.trim();
        }
    }
    serde_json::from_str::<Value>(cleaned).ok()
}

fn normalize_schema_type(raw: &str) -> &str {
    let s = raw.trim();
    let s = s
        .strip_prefix("https://schema.org/")
        .or_else(|| s.strip_prefix("http://schema.org/"))
        .or_else(|| s.strip_prefix("schema:"))
        .unwrap_or(s);
    s.rsplit('/').next().unwrap_or(s)
}

fn node_types(obj: &Map<String, Value>) -> Vec<&str> {
    match obj.get("@type") {
        Some(Value::String(s)) => vec![normalize_schema_type(s)],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(normalize_schema_type)
            .collect(),
        _ => Vec::new(),
    }
}

fn schema_type_rank_and_zinc(types: &[&str], obj: &Map<String, Value>) -> Option<(u8, &'static str)> {
    let mut best: Option<(u8, &'static str)> = None;
    let mut consider = |rank: u8, ztype: &'static str| {
        if best.is_none_or(|(br, _)| rank > br) {
            best = Some((rank, ztype));
        }
    };

    for &t in types {
        match t {
            "ScholarlyArticle" | "MedicalScholarlyArticle" => consider(100, "journalArticle"),
            "Thesis" => consider(95, "thesis"),
            "Chapter" => consider(92, "bookSection"),
            "Book" => consider(90, "book"),
            "Report" => consider(88, "report"),
            "Dataset" => consider(88, "dataset"),
            "SoftwareSourceCode" | "SoftwareApplication" => consider(88, "computerProgram"),
            "NewsArticle" | "ReportageNewsArticle" | "AnalysisNewsArticle" => {
                consider(80, "newspaperArticle")
            }
            "BlogPosting" => consider(80, "blogPost"),
            "Article" | "TechArticle" | "Review" => {
                let scholarly_signals = obj.contains_key("pageStart")
                    || obj.contains_key("pageEnd")
                    || obj.contains_key("pagination")
                    || obj.contains_key("volumeNumber")
                    || obj.contains_key("issueNumber")
                    || obj.contains_key("issn");
                if scholarly_signals {
                    consider(85, "journalArticle");
                } else {
                    consider(70, "magazineArticle");
                }
            }
            "WebPage" | "ItemPage" | "AboutPage" | "CollectionPage" | "ProfilePage" => {
                consider(30, "webpage");
            }
            _ => {}
        }
    }
    best
}

fn collect_jsonld_nodes<'a>(
    val: &'a Value,
    nodes: &mut Vec<&'a Map<String, Value>>,
    by_id: &mut HashMap<&'a str, &'a Map<String, Value>>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    match val {
        Value::Array(arr) => {
            for item in arr {
                collect_jsonld_nodes(item, nodes, by_id, depth + 1);
            }
        }
        Value::Object(map) => {
            if let Some(id) = map.get("@id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                by_id.entry(id).or_insert(map);
            }
            nodes.push(map);
            if let Some(graph) = map.get("@graph") {
                collect_jsonld_nodes(graph, nodes, by_id, depth + 1);
            }
            if let Some(main_ent) = map.get("mainEntity") {
                collect_jsonld_nodes(main_ent, nodes, by_id, depth + 1);
            }
        }
        _ => {}
    }
}

fn resolve_node<'a>(
    v: &'a Value,
    by_id: &HashMap<&'a str, &'a Map<String, Value>>,
) -> Option<&'a Map<String, Value>> {
    let obj = v.as_object()?;
    if obj.len() == 1
        && let Some(id) = obj.get("@id").and_then(Value::as_str)
        && let Some(target) = by_id.get(id)
    {
        return Some(*target);
    }
    Some(obj)
}

fn json_str_or_first(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = clean_text(s);
            (!t.is_empty()).then_some(t)
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Array(arr) => arr.iter().find_map(json_str_or_first),
        _ => None,
    }
}

fn extract_jsonld_creators(
    val: &Value,
    creator_type: &'static str,
    by_id: &HashMap<&str, &Map<String, Value>>,
    out: &mut Vec<CreatorEntry>,
) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                extract_jsonld_creators(item, creator_type, by_id, out);
            }
        }
        Value::String(s) => {
            if let Some(c) = parse_author_name(s, creator_type) {
                out.push(c);
            }
        }
        Value::Object(_) => {
            let Some(obj) = resolve_node(val, by_id) else {
                return;
            };
            let types = node_types(obj);
            let is_org = types.iter().any(|t| {
                matches!(
                    *t,
                    "Organization"
                        | "Corporation"
                        | "EducationalOrganization"
                        | "ResearchOrganization"
                        | "GovernmentOrganization"
                        | "NewsMediaOrganization"
                        | "NGO"
                )
            });
            let given = obj.get("givenName").and_then(json_str_or_first);
            let family = obj.get("familyName").and_then(json_str_or_first);
            if !is_org
                && let Some(fam) = family
            {
                out.push(CreatorEntry::Person {
                    creator_type,
                    first_name: given.unwrap_or_default(),
                    last_name: fam,
                });
                return;
            }
            if let Some(name) = obj
                .get("name")
                .or_else(|| obj.get("alternateName"))
                .and_then(json_str_or_first)
            {
                if is_org {
                    out.push(CreatorEntry::Single { creator_type, name });
                } else if let Some(c) = parse_author_name(&name, creator_type) {
                    out.push(c);
                }
            }
        }
        _ => {}
    }
}

fn extract_jsonld_identifiers(
    val: &Value,
    by_id: &HashMap<&str, &Map<String, Value>>,
    rec: &mut SourceRecord,
    base: Option<&ParsedUrl>,
) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                extract_jsonld_identifiers(item, by_id, rec, base);
            }
        }
        Value::String(s) => {
            classify_and_record_identifier(rec, s, None, base);
        }
        Value::Object(_) => {
            let Some(obj) = resolve_node(val, by_id) else {
                return;
            };
            let prop_id = obj
                .get("propertyID")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str);
            if let Some(value_str) = obj.get("value").and_then(json_str_or_first) {
                classify_and_record_identifier(rec, &value_str, prop_id, base);
            }
            if let Some(url_str) = obj.get("url").and_then(Value::as_str) {
                classify_and_record_identifier(rec, url_str, prop_id, base);
            }
        }
        _ => {}
    }
}

fn walk_jsonld_is_part_of(
    val: &Value,
    by_id: &HashMap<&str, &Map<String, Value>>,
    rec: &mut SourceRecord,
    item_type: &str,
    depth: usize,
) {
    if depth > 5 {
        return;
    }
    match val {
        Value::String(s) => {
            if rec.publication_title.is_none() {
                let t = clean_text(s);
                if !t.is_empty() {
                    rec.publication_title = Some(t);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_jsonld_is_part_of(item, by_id, rec, item_type, depth + 1);
            }
        }
        Value::Object(_) => {
            let Some(obj) = resolve_node(val, by_id) else {
                return;
            };
            let types = node_types(obj);
            if rec.issue.is_none()
                && let Some(iss) = obj.get("issueNumber").and_then(json_str_or_first)
            {
                rec.issue = Some(iss);
            }
            if rec.volume.is_none()
                && let Some(vol) = obj.get("volumeNumber").and_then(json_str_or_first)
            {
                rec.volume = Some(vol);
            }
            if rec.issn.is_none()
                && let Some(issn_val) = obj.get("issn")
            {
                if let Some(s) = json_str_or_first(issn_val) {
                    rec.issn = normalize_issn(&s);
                }
            }
            if let Some(isbn_val) = obj.get("isbn") {
                match isbn_val {
                    Value::String(s) => rec.push_isbn(s),
                    Value::Array(arr) => {
                        for x in arr {
                            if let Some(s) = x.as_str() {
                                rec.push_isbn(s);
                            }
                        }
                    }
                    _ => {}
                }
            }
            let is_vol_or_issue = types
                .iter()
                .any(|t| matches!(*t, "PublicationVolume" | "PublicationIssue"));
            let is_book = types.iter().any(|t| *t == "Book");
            if let Some(name) = obj.get("name").and_then(json_str_or_first) {
                if is_book || item_type == "bookSection" {
                    if rec.book_title.is_none() {
                        rec.book_title = Some(name);
                    }
                } else if !is_vol_or_issue && rec.publication_title.is_none() {
                    rec.publication_title = Some(name);
                }
            }
            if let Some(parent) = obj.get("isPartOf") {
                walk_jsonld_is_part_of(parent, by_id, rec, item_type, depth + 1);
            }
            // Fallback: if PublicationVolume had a name and no Periodical parent supplied one
            if is_vol_or_issue
                && rec.publication_title.is_none()
                && let Some(name) = obj.get("name").and_then(json_str_or_first)
                && !name.bytes().all(|b| b.is_ascii_digit())
            {
                rec.publication_title = Some(name);
            }
        }
        _ => {}
    }
}

fn extract_jsonld(blocks: &[String], base: Option<&ParsedUrl>) -> SourceRecord {
    let mut rec = SourceRecord::new("json-ld");
    let parsed_values: Vec<Value> = blocks.iter().filter_map(|b| parse_jsonld_block(b)).collect();
    if parsed_values.is_empty() {
        return rec;
    }

    let mut nodes: Vec<&Map<String, Value>> = Vec::new();
    let mut by_id: HashMap<&str, &Map<String, Value>> = HashMap::new();
    for val in &parsed_values {
        collect_jsonld_nodes(val, &mut nodes, &mut by_id, 0);
    }

    // Pick highest-ranked bibliographic entity (tie-break by document order).
    let mut best: Option<(u8, &'static str, &Map<String, Value>)> = None;
    for node in &nodes {
        let types = node_types(node);
        if let Some((rank, ztype)) = schema_type_rank_and_zinc(&types, node) {
            // Require at least a title/headline/name or identifier so empty stubs don't win.
            let has_content = node.contains_key("headline")
                || node.contains_key("name")
                || node.contains_key("identifier")
                || node.contains_key("author");
            if has_content && best.is_none_or(|(br, _, _)| rank > br) {
                best = Some((rank, ztype, *node));
            }
        }
    }

    let Some((_, item_type, obj)) = best else {
        return rec;
    };

    rec.item_type = Some(item_type);

    // Title
    rec.title = obj
        .get("headline")
        .and_then(json_str_or_first)
        .or_else(|| obj.get("name").and_then(json_str_or_first));

    // Creators (author, then creator if author empty, plus editor)
    if let Some(a) = obj.get("author") {
        extract_jsonld_creators(a, "author", &by_id, &mut rec.creators);
    }
    if rec.creators.is_empty()
        && let Some(c) = obj.get("creator")
    {
        extract_jsonld_creators(c, "author", &by_id, &mut rec.creators);
    }
    if let Some(e) = obj.get("editor") {
        extract_jsonld_creators(e, "editor", &by_id, &mut rec.creators);
    }

    // Date
    if let Some(d) = obj.get("datePublished").and_then(json_str_or_first) {
        rec.set_date(normalize_date(&d), 3);
    }
    if let Some(d) = obj.get("dateCreated").and_then(json_str_or_first) {
        rec.set_date(normalize_date(&d), 2);
    }
    if let Some(d) = obj.get("dateModified").and_then(json_str_or_first) {
        rec.set_date(normalize_date(&d), 1);
    }

    // Pages / volume / issue
    if let Some(v) = obj.get("volumeNumber").and_then(json_str_or_first) {
        rec.volume = Some(v);
    }
    if let Some(i) = obj.get("issueNumber").and_then(json_str_or_first) {
        rec.issue = Some(i);
    }
    if let Some(ps) = obj.get("pageStart").and_then(json_str_or_first) {
        rec.first_page = Some(ps);
    }
    if let Some(pe) = obj.get("pageEnd").and_then(json_str_or_first) {
        rec.last_page = Some(pe);
    }
    if let Some(pg) = obj.get("pagination").and_then(json_str_or_first) {
        rec.pages = Some(pg);
    }

    // isPartOf chain (Periodical / PublicationVolume / PublicationIssue / Book)
    if let Some(part_of) = obj.get("isPartOf") {
        walk_jsonld_is_part_of(part_of, &by_id, &mut rec, item_type, 0);
    }

    // Publisher & place
    if let Some(pub_val) = obj.get("publisher").or_else(|| obj.get("sourceOrganization")) {
        match pub_val {
            Value::String(s) => {
                let t = clean_text(s);
                if !t.is_empty() {
                    rec.publisher = Some(t);
                }
            }
            Value::Object(_) => {
                if let Some(pobj) = resolve_node(pub_val, &by_id) {
                    if let Some(name) = pobj.get("name").and_then(json_str_or_first) {
                        rec.publisher = Some(name);
                    }
                    if let Some(loc) = pobj.get("location").or_else(|| pobj.get("address")) {
                        let place = match loc {
                            Value::String(s) => Some(clean_text(s)),
                            Value::Object(_) => resolve_node(loc, &by_id).and_then(|lo| {
                                lo.get("addressLocality")
                                    .or_else(|| lo.get("name"))
                                    .and_then(json_str_or_first)
                            }),
                            _ => None,
                        };
                        if let Some(p) = place.filter(|s| !s.is_empty()) {
                            rec.place = Some(p);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Identifiers: identifier, sameAs, @id, isbn, issn
    if let Some(id_val) = obj.get("identifier") {
        extract_jsonld_identifiers(id_val, &by_id, &mut rec, base);
    }
    if let Some(same_as) = obj.get("sameAs") {
        extract_jsonld_identifiers(same_as, &by_id, &mut rec, base);
    }
    if let Some(at_id) = obj.get("@id").and_then(Value::as_str) {
        classify_and_record_identifier(&mut rec, at_id, None, base);
    }
    if let Some(isbn_val) = obj.get("isbn") {
        match isbn_val {
            Value::String(s) => rec.push_isbn(s),
            Value::Array(arr) => {
                for x in arr {
                    if let Some(s) = x.as_str() {
                        rec.push_isbn(s);
                    }
                }
            }
            _ => {}
        }
    }
    if rec.issn.is_none()
        && let Some(issn_val) = obj.get("issn")
        && let Some(s) = json_str_or_first(issn_val)
    {
        rec.issn = normalize_issn(&s);
    }

    // Abstract / description
    if let Some(abs) = obj.get("abstract").and_then(json_str_or_first) {
        rec.set_abstract(Some(abs), 2);
    }
    if let Some(desc) = obj.get("description").and_then(json_str_or_first) {
        rec.set_abstract(Some(desc), 1);
    }

    // Language
    if let Some(lang_val) = obj.get("inLanguage") {
        let lang = match lang_val {
            Value::String(s) => Some(clean_text(s)),
            Value::Object(_) => resolve_node(lang_val, &by_id).and_then(|lo| {
                lo.get("alternateName")
                    .or_else(|| lo.get("name"))
                    .and_then(json_str_or_first)
            }),
            Value::Array(arr) => arr.first().and_then(json_str_or_first),
            _ => None,
        };
        if let Some(l) = lang.filter(|s| !s.is_empty()) {
            rec.language = Some(l);
        }
    }

    // Keywords
    if let Some(kw) = obj.get("keywords") {
        match kw {
            Value::String(s) => rec.push_keywords_delimited(s),
            Value::Array(arr) => {
                for x in arr {
                    if let Some(s) = x.as_str() {
                        rec.push_keywords_delimited(s);
                    }
                }
            }
            _ => {}
        }
    }

    // URL (prefer explicit url or mainEntityOfPage)
    let jsonld_url = obj
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| match obj.get("mainEntityOfPage") {
            Some(Value::String(s)) => Some(s.as_str()),
            Some(Value::Object(m)) => m
                .get("@id")
                .or_else(|| m.get("url"))
                .and_then(Value::as_str),
            _ => None,
        });
    if let Some(u) = jsonld_url
        && let Some(resolved) = resolve_http_url(u, base)
    {
        rec.url = Some(resolved);
    }

    // PDF encoding / associatedMedia fallback
    for media_key in ["encoding", "associatedMedia"] {
        if rec.pdf_url.is_some() {
            break;
        }
        if let Some(media) = obj.get(media_key) {
            let items: Vec<&Value> = match media {
                Value::Array(arr) => arr.iter().collect(),
                other => vec![other],
            };
            for m in items {
                if let Some(mobj) = resolve_node(m, &by_id)
                    && mobj
                        .get("encodingFormat")
                        .and_then(Value::as_str)
                        .is_some_and(|f| f.to_ascii_lowercase().contains("pdf"))
                    && let Some(cu) = mobj
                        .get("contentUrl")
                        .or_else(|| mobj.get("url"))
                        .and_then(Value::as_str)
                    && let Some(resolved) = resolve_http_url(cu, base)
                {
                    rec.pdf_url = Some(resolved);
                    break;
                }
            }
        }
    }

    rec
}

// ============================================================================
// COinS (OpenURL 1.0 / 0.1) Extractor
// ============================================================================

fn form_url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_coins(coins_titles: &[String], base: Option<&ParsedUrl>) -> SourceRecord {
    let mut rec = SourceRecord::new("coins");
    // Use the first non-empty COinS ContextObject that yields metadata.
    for raw in coins_titles {
        let mut candidate = SourceRecord::new("coins");
        let mut aulast: Option<String> = None;
        let mut aufirst: Option<String> = None;
        let mut auinit: Option<String> = None;
        let mut auinit1: Option<String> = None;
        let mut auinitm: Option<String> = None;
        let mut au_list: Vec<CreatorEntry> = Vec::new();
        let mut aucorp_list: Vec<CreatorEntry> = Vec::new();
        let mut atitle: Option<String> = None;
        let mut btitle: Option<String> = None;
        let mut jtitle: Option<String> = None;
        let mut stitle: Option<String> = None;
        let mut generic_title: Option<String> = None;
        let mut val_fmt: Option<String> = None;

        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_k, raw_v) = match pair.split_once('=') {
                Some(kv) => kv,
                None => continue,
            };
            let k = form_url_decode(raw_k).trim().to_ascii_lowercase();
            let v = clean_text(&form_url_decode(raw_v));
            if v.is_empty() {
                continue;
            }

            if k == "rft_val_fmt" {
                val_fmt = Some(v.to_ascii_lowercase());
                continue;
            }
            if k == "rft_id" || k == "id" {
                classify_and_record_identifier(&mut candidate, &v, None, base);
                continue;
            }

            let field = k.strip_prefix("rft.").unwrap_or(&k);
            match field {
                "genre" => {
                    candidate.item_type = match v.to_ascii_lowercase().as_str() {
                        "article" | "journal" | "issue" => Some("journalArticle"),
                        "proceeding" | "conference" => Some("conferencePaper"),
                        "bookitem" => Some("bookSection"),
                        "book" => Some("book"),
                        "dissertation" => Some("thesis"),
                        "report" => Some("report"),
                        "preprint" => Some("preprint"),
                        _ => candidate.item_type,
                    };
                }
                "atitle" => {
                    if atitle.is_none() {
                        atitle = Some(v);
                    }
                }
                "btitle" => {
                    if btitle.is_none() {
                        btitle = Some(v);
                    }
                }
                "jtitle" => {
                    if jtitle.is_none() {
                        jtitle = Some(v);
                    }
                }
                "stitle" => {
                    if stitle.is_none() {
                        stitle = Some(v);
                    }
                }
                "title" => {
                    if generic_title.is_none() {
                        generic_title = Some(v);
                    }
                }
                "aulast" => {
                    if aulast.is_none() {
                        aulast = Some(v);
                    }
                }
                "aufirst" => {
                    if aufirst.is_none() {
                        aufirst = Some(v);
                    }
                }
                "auinit" => {
                    if auinit.is_none() {
                        auinit = Some(v);
                    }
                }
                "auinit1" => {
                    if auinit1.is_none() {
                        auinit1 = Some(v);
                    }
                }
                "auinitm" => {
                    if auinitm.is_none() {
                        auinitm = Some(v);
                    }
                }
                "au" => {
                    if let Some(c) = parse_author_name(&v, "author") {
                        au_list.push(c);
                    }
                }
                "aucorp" => {
                    aucorp_list.push(CreatorEntry::Single {
                        creator_type: "author",
                        name: v,
                    });
                }
                "date" => candidate.set_date(normalize_date(&v), 2),
                "volume" => {
                    if candidate.volume.is_none() {
                        candidate.volume = Some(v);
                    }
                }
                "issue" => {
                    if candidate.issue.is_none() {
                        candidate.issue = Some(v);
                    }
                }
                "spage" => {
                    if candidate.first_page.is_none() {
                        candidate.first_page = Some(v);
                    }
                }
                "epage" => {
                    if candidate.last_page.is_none() {
                        candidate.last_page = Some(v);
                    }
                }
                "pages" => {
                    if candidate.pages.is_none() {
                        candidate.pages = Some(v);
                    }
                }
                "issn" | "eissn" => {
                    if candidate.issn.is_none() {
                        candidate.issn = normalize_issn(&v);
                    }
                }
                "isbn" => {
                    candidate.push_isbn(&v);
                }
                "pub" => {
                    if candidate.publisher.is_none() {
                        candidate.publisher = Some(v);
                    }
                }
                "place" => {
                    if candidate.place.is_none() {
                        candidate.place = Some(v);
                    }
                }
                "inst" => {
                    if candidate.university.is_none() {
                        candidate.university = Some(v);
                    }
                }
                "language" => {
                    if candidate.language.is_none() {
                        candidate.language = Some(v);
                    }
                }
                "subject" => {
                    candidate.push_keywords_delimited(&v);
                }
                _ => {}
            }
        }

        // Infer item type from rft_val_fmt if genre wasn't set.
        if candidate.item_type.is_none()
            && let Some(ref fmt) = val_fmt
        {
            if fmt.contains("dissertation") {
                candidate.item_type = Some("thesis");
            } else if fmt.contains("book") {
                candidate.item_type = Some(if atitle.is_some() {
                    "bookSection"
                } else {
                    "book"
                });
            } else if fmt.contains("journal") {
                candidate.item_type = Some("journalArticle");
            }
        }

        // Assign title and container title according to COinS rules.
        if let Some(at) = atitle {
            candidate.title = Some(at);
            if candidate.item_type == Some("bookSection") {
                candidate.book_title = btitle.or(generic_title);
            } else if candidate.item_type == Some("conferencePaper") {
                candidate.conference_title = btitle.or(jtitle).or(generic_title);
            } else {
                candidate.publication_title = jtitle.or(generic_title).or(btitle);
                if let Some(st) = stitle {
                    if candidate.publication_title.is_none() {
                        candidate.publication_title = Some(st);
                    } else {
                        candidate.journal_abbrev = Some(st);
                    }
                }
            }
        } else if let Some(bt) = btitle {
            candidate.title = Some(bt);
        } else if let Some(gt) = generic_title {
            candidate.title = Some(gt);
        } else if let Some(jt) = jtitle {
            candidate.publication_title = Some(jt);
        }

        // Combine structured primary author (aulast + aufirst/auinit) with rft.au list,
        // avoiding duplication when rft.au repeats the primary author.
        let mut seen_keys = HashSet::new();
        if let Some(last) = aulast {
            let first = aufirst
                .or(auinit)
                .or_else(|| match (auinit1, auinitm) {
                    (Some(a), Some(b)) => Some(format!("{a} {b}")),
                    (Some(a), None) => Some(a),
                    _ => None,
                })
                .unwrap_or_default();
            let entry = CreatorEntry::Person {
                creator_type: "author",
                first_name: first,
                last_name: last,
            };
            seen_keys.insert(entry.normalized_key());
            candidate.creators.push(entry);
        }
        for c in au_list {
            if seen_keys.insert(c.normalized_key()) {
                candidate.creators.push(c);
            }
        }
        for c in aucorp_list {
            if seen_keys.insert(c.normalized_key()) {
                candidate.creators.push(c);
            }
        }

        if candidate.has_any_data() {
            rec = candidate;
            break;
        }
    }

    rec
}

// ============================================================================
// OpenGraph & Standard HTML Fallback Extractors
// ============================================================================

fn extract_opengraph(metas: &[MetaTag], base: Option<&ParsedUrl>) -> SourceRecord {
    let mut rec = SourceRecord::new("opengraph");
    let mut og_title: Option<String> = None;
    let mut twitter_title: Option<String> = None;
    let mut og_desc: Option<String> = None;
    let mut twitter_desc: Option<String> = None;

    for m in metas {
        let key = m.key.to_ascii_lowercase();
        let val = m.content.trim();
        if val.is_empty() {
            continue;
        }

        match key.as_str() {
            "og:title" => {
                if og_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        og_title = Some(t);
                    }
                }
            }
            "twitter:title" => {
                if twitter_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        twitter_title = Some(t);
                    }
                }
            }
            "og:site_name" => {
                if rec.publication_title.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.publication_title = Some(t);
                    }
                }
            }
            "og:description" => {
                if og_desc.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        og_desc = Some(t);
                    }
                }
            }
            "twitter:description" => {
                if twitter_desc.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        twitter_desc = Some(t);
                    }
                }
            }
            "og:type" => {
                if rec.item_type.is_none() {
                    let lower = val.to_ascii_lowercase();
                    rec.item_type = match lower.as_str() {
                        "book" | "books.book" => Some("book"),
                        "article" => Some("blogPost"),
                        "website" => Some("webpage"),
                        _ => None,
                    };
                }
            }
            "og:url" => {
                if rec.url.is_none() {
                    rec.url = resolve_http_url(val, base);
                }
            }
            "og:locale" => {
                if rec.language.is_none() {
                    let t = clean_text(val).replace('_', "-");
                    if !t.is_empty() {
                        rec.language = Some(t);
                    }
                }
            }
            "article:published_time" | "og:published_time" => {
                rec.set_date(normalize_date(val), 3);
            }
            "book:release_date" => {
                rec.set_date(normalize_date(val), 3);
            }
            "article:modified_time" => {
                rec.set_date(normalize_date(val), 1);
            }
            "article:author" | "book:author" => {
                if let Some(c) = parse_author_name(val, "author") {
                    rec.creators.push(c);
                }
            }
            "article:tag" | "book:tag" => {
                rec.push_keywords_delimited(val);
            }
            "book:isbn" => {
                rec.push_isbn(val);
            }
            _ => {}
        }
    }

    rec.title = og_title.or(twitter_title);
    if let Some(d) = og_desc.or(twitter_desc) {
        rec.set_abstract(Some(d), 1);
    }

    rec
}

fn extract_html_fallbacks(scanned: &ScannedHtml) -> SourceRecord {
    let mut rec = SourceRecord::new("html");

    for m in &scanned.metas {
        let key = m.key.to_ascii_lowercase();
        let val = m.content.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "author" | "byl" => {
                push_authors_list(&mut rec.creators, val, "author");
            }
            "description" => {
                let t = clean_text(val);
                if !t.is_empty() {
                    rec.set_abstract(Some(t), 1);
                }
            }
            "keywords" | "news_keywords" => {
                rec.push_keywords_delimited(val);
            }
            "language" | "content-language" => {
                if rec.language.is_none() {
                    let t = clean_text(val);
                    if !t.is_empty() {
                        rec.language = Some(t);
                    }
                }
            }
            "date" | "pubdate" | "publish-date" | "publish_date" | "pdate" => {
                rec.set_date(normalize_date(val), 1);
            }
            _ => {}
        }
    }

    if rec.title.is_none() {
        rec.title = scanned.html_title.clone();
    }
    if rec.language.is_none() {
        rec.language = scanned.html_lang.clone();
    }
    if rec.url.is_none() {
        rec.url = scanned.canonical_url.clone();
    }
    if rec.pdf_url.is_none() {
        rec.pdf_url = scanned.link_pdf_url.clone();
    }

    rec
}

// ============================================================================
// Priority Merging & Zinc Item JSON Construction
// ============================================================================

fn pick_first<'a, F>(records: &'a [SourceRecord], f: F) -> Option<&'a str>
where
    F: Fn(&'a SourceRecord) -> Option<&'a str>,
{
    records
        .iter()
        .find_map(|r| f(r).filter(|s| !s.is_empty()))
}

fn merge_pages(records: &[SourceRecord]) -> Option<String> {
    // First look for a single source that provides a complete page range or first+last.
    for r in records {
        match (r.first_page.as_deref(), r.last_page.as_deref()) {
            (Some(fp), Some(lp)) if !fp.is_empty() && !lp.is_empty() => {
                return Some(if fp == lp {
                    fp.to_owned()
                } else {
                    format!("{fp}-{lp}")
                });
            }
            _ => {}
        }
        if let Some(ref pg) = r.pages
            && !pg.is_empty()
        {
            return Some(pg.clone());
        }
    }
    // Cross-source fallback (e.g. Highwire firstpage + PRISM endingPage).
    let fp = pick_first(records, |r| r.first_page.as_deref());
    let lp = pick_first(records, |r| r.last_page.as_deref());
    match (fp, lp) {
        (Some(f), Some(l)) if f != l => Some(format!("{f}-{l}")),
        (Some(f), _) => Some(f.to_owned()),
        (None, Some(l)) => Some(l.to_owned()),
        (None, None) => None,
    }
}

fn pick_item_type(records: &[SourceRecord], identifiers: &ExtractedIdentifiers) -> &'static str {
    // Prefer any specific bibliographic type over generic "webpage".
    for r in records {
        if let Some(t) = r.item_type
            && t != "webpage"
        {
            return t;
        }
    }
    if identifiers.arxiv_id.is_some()
        && pick_first(records, |r| r.publication_title.as_deref()).is_none()
    {
        return "preprint";
    }
    if identifiers.doi.is_some() || identifiers.pmid.is_some() || identifiers.issn.is_some() {
        return "journalArticle";
    }
    if !identifiers.isbns.is_empty() {
        return "book";
    }
    "webpage"
}

fn insert_non_empty(map: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(v) = value
        && !v.is_empty()
    {
        map.insert(key.to_owned(), Value::String(v));
    }
}

/// Extract clean-room bibliographic metadata from raw HTML and its page URL.
///
/// Combines Highwire/Google Scholar/BEPress, PRISM, Schema.org JSON-LD, COinS,
/// Dublin Core, OpenGraph, and standard HTML fallbacks in priority order, producing
/// a Zinc-compatible item JSON object along with normalized identifiers, PDF URL,
/// canonical URL, and alternate BibTeX/RIS/CSL-JSON links.
pub fn extract_html_metadata(html: &str, page_url: &str) -> ExtractedPageMetadata {
    let scanned = scan_html(html, page_url);
    let base = scanned.base_url.as_ref();

    let records = [
        extract_highwire(&scanned.metas, base),
        extract_prism(&scanned.metas, base),
        extract_jsonld(&scanned.jsonld_blocks, base),
        extract_coins(&scanned.coins_titles, base),
        extract_dublin_core(&scanned.metas, base),
        extract_opengraph(&scanned.metas, base),
        extract_html_fallbacks(&scanned),
    ];

    let sources: Vec<String> = records
        .iter()
        .filter(|r| r.has_any_data())
        .map(|r| r.source_name.to_owned())
        .collect();

    // Canonical URL: <link rel="canonical"> > Highwire abstract URL > PRISM URL > JSON-LD URL > og:url > page_url
    let canonical_url = scanned
        .canonical_url
        .clone()
        .or_else(|| pick_first(&records, |r| r.url.as_deref()).map(str::to_owned))
        .or_else(|| resolve_http_url(page_url, None));

    // Normalized identifiers collected across all sources + canonical & page URLs.
    let mut identifiers = ExtractedIdentifiers {
        doi: pick_first(&records, |r| r.doi.as_deref()).map(str::to_owned),
        pmid: pick_first(&records, |r| r.pmid.as_deref()).map(str::to_owned),
        pmcid: pick_first(&records, |r| r.pmcid.as_deref()).map(str::to_owned),
        arxiv_id: pick_first(&records, |r| r.arxiv_id.as_deref()).map(str::to_owned),
        isbns: Vec::new(),
        issn: pick_first(&records, |r| r.issn.as_deref()).map(str::to_owned),
    };
    for r in &records {
        for isbn in &r.isbns {
            if !identifiers.isbns.contains(isbn) {
                identifiers.isbns.push(isbn.clone());
            }
        }
    }
    if let Some(ref cu) = canonical_url {
        extract_ids_from_url(cu, &mut identifiers);
    }
    if !page_url.is_empty() {
        extract_ids_from_url(page_url, &mut identifiers);
    }

    let item_type = pick_item_type(&records, &identifiers);
    let title = pick_first(&records, |r| r.title.as_deref()).map(str::to_owned);
    let creators: Vec<Value> = records
        .iter()
        .find(|r| !r.creators.is_empty())
        .map(|r| r.creators.iter().map(CreatorEntry::to_json).collect())
        .unwrap_or_default();
    let date = pick_first(&records, |r| r.date.as_deref()).map(str::to_owned);
    let publication_title =
        pick_first(&records, |r| r.publication_title.as_deref()).map(str::to_owned);
    let journal_abbrev = pick_first(&records, |r| r.journal_abbrev.as_deref()).map(str::to_owned);
    let conference_title =
        pick_first(&records, |r| r.conference_title.as_deref()).map(str::to_owned);
    let book_title = pick_first(&records, |r| r.book_title.as_deref()).map(str::to_owned);
    let university = pick_first(&records, |r| r.university.as_deref()).map(str::to_owned);
    let report_number = pick_first(&records, |r| r.report_number.as_deref()).map(str::to_owned);
    let volume = pick_first(&records, |r| r.volume.as_deref()).map(str::to_owned);
    let issue = pick_first(&records, |r| r.issue.as_deref()).map(str::to_owned);
    let pages = merge_pages(&records);
    let abstract_note = pick_first(&records, |r| r.abstract_note.as_deref()).map(str::to_owned);
    let language = pick_first(&records, |r| r.language.as_deref()).map(str::to_owned);
    let publisher = pick_first(&records, |r| r.publisher.as_deref()).map(str::to_owned);
    let place = pick_first(&records, |r| r.place.as_deref()).map(str::to_owned);
    let pdf_url = pick_first(&records, |r| r.pdf_url.as_deref()).map(str::to_owned);

    // Item URL prefers explicit metadata URL, then canonical URL, then page_url.
    let item_url = pick_first(&records, |r| r.url.as_deref())
        .map(str::to_owned)
        .or_else(|| canonical_url.clone())
        .or_else(|| {
            let trimmed = page_url.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });

    // Keywords -> Zinc automatic tags (`type: 1`), deduplicated case-insensitively.
    let mut tags = Vec::new();
    let mut seen_tags = HashSet::new();
    for r in &records {
        for kw in &r.keywords {
            if tags.len() >= MAX_KEYWORDS {
                break;
            }
            if seen_tags.insert(kw.to_lowercase()) {
                tags.push(json!({ "tag": kw, "type": 1 }));
            }
        }
    }

    // Extra lines for identifiers without dedicated Zotero fields.
    let mut extra_lines = Vec::new();
    if let Some(ref pmid) = identifiers.pmid {
        extra_lines.push(format!("PMID: {pmid}"));
    }
    if let Some(ref pmcid) = identifiers.pmcid {
        extra_lines.push(format!("PMCID: {pmcid}"));
    }
    if let Some(ref arxiv) = identifiers.arxiv_id {
        extra_lines.push(format!("arXiv:{arxiv}"));
    }
    let extra = if extra_lines.is_empty() {
        None
    } else {
        Some(extra_lines.join("\n"))
    };

    // Assemble Zinc item JSON map.
    let mut item = Map::new();
    item.insert("itemType".into(), Value::String(item_type.to_owned()));
    insert_non_empty(&mut item, "title", title);
    if !creators.is_empty() {
        item.insert("creators".into(), Value::Array(creators));
    }
    insert_non_empty(&mut item, "date", date);

    match item_type {
        "conferencePaper" => {
            insert_non_empty(
                &mut item,
                "proceedingsTitle",
                conference_title.clone().or_else(|| publication_title.clone()),
            );
            insert_non_empty(
                &mut item,
                "publicationTitle",
                publication_title.or(conference_title),
            );
        }
        "bookSection" => {
            insert_non_empty(
                &mut item,
                "bookTitle",
                book_title.clone().or_else(|| publication_title.clone()),
            );
            insert_non_empty(
                &mut item,
                "publicationTitle",
                publication_title.or(book_title),
            );
        }
        "thesis" => {
            insert_non_empty(&mut item, "university", university.or_else(|| publisher.clone()));
        }
        "preprint" => {
            if identifiers.arxiv_id.is_some() {
                insert_non_empty(&mut item, "repository", Some("arXiv".to_owned()));
                insert_non_empty(
                    &mut item,
                    "archiveID",
                    identifiers.arxiv_id.as_ref().map(|a| format!("arXiv:{a}")),
                );
            } else {
                insert_non_empty(
                    &mut item,
                    "repository",
                    publication_title.clone().or_else(|| publisher.clone()),
                );
            }
            insert_non_empty(&mut item, "publicationTitle", publication_title);
        }
        "report" => {
            insert_non_empty(&mut item, "institution", publisher.clone());
            insert_non_empty(&mut item, "reportNumber", report_number);
            insert_non_empty(&mut item, "publicationTitle", publication_title);
        }
        "dataset" => {
            insert_non_empty(
                &mut item,
                "repository",
                publisher.clone().or_else(|| publication_title.clone()),
            );
            insert_non_empty(&mut item, "publicationTitle", publication_title);
        }
        _ => {
            insert_non_empty(&mut item, "publicationTitle", publication_title);
            insert_non_empty(&mut item, "journalAbbreviation", journal_abbrev);
        }
    }

    insert_non_empty(&mut item, "volume", volume);
    insert_non_empty(&mut item, "issue", issue);
    insert_non_empty(&mut item, "pages", pages);
    insert_non_empty(&mut item, "DOI", identifiers.doi.clone());
    insert_non_empty(&mut item, "ISSN", identifiers.issn.clone());
    insert_non_empty(&mut item, "ISBN", identifiers.isbns.first().cloned());
    insert_non_empty(&mut item, "url", item_url);
    insert_non_empty(&mut item, "abstractNote", abstract_note);
    insert_non_empty(&mut item, "language", language);
    insert_non_empty(&mut item, "publisher", publisher);
    insert_non_empty(&mut item, "place", place);
    insert_non_empty(&mut item, "extra", extra);
    if !tags.is_empty() {
        item.insert("tags".into(), Value::Array(tags));
    }
    insert_non_empty(&mut item, "pdf_url", pdf_url.clone());

    ExtractedPageMetadata {
        item: compact_map(item),
        identifiers,
        pdf_url,
        canonical_url,
        alternate_links: scanned.alt_links,
        sources,
    }
}

/// Merge an authoritative API-enriched item (e.g. from Crossref, PubMed, arXiv, or ISBN lookup)
/// with metadata extracted directly from the web page HTML.
///
/// The enriched item takes precedence for core bibliographic fields, while page-derived fields
/// that APIs often omit (such as `abstractNote`, `pdf_url`, `extra` lines, `language`, `publisher`,
/// `place`, `ISSN`, `ISBN`, `url`, or `tags`) are preserved when absent from the enriched record.
pub fn merge_enriched_with_html(
    enriched: &Map<String, Value>,
    html_meta: &ExtractedPageMetadata,
) -> Map<String, Value> {
    let mut out = enriched.clone();
    let html = &html_meta.item;

    let is_missing = |map: &Map<String, Value>, key: &str| -> bool {
        match map.get(key) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            _ => false,
        }
    };

    for field in [
        "title",
        "creators",
        "date",
        "publicationTitle",
        "journalAbbreviation",
        "bookTitle",
        "proceedingsTitle",
        "university",
        "volume",
        "issue",
        "pages",
        "DOI",
        "ISSN",
        "ISBN",
        "url",
        "abstractNote",
        "language",
        "publisher",
        "place",
        "tags",
        "pdf_url",
    ] {
        if is_missing(&out, field)
            && let Some(v) = html.get(field)
        {
            out.insert(field.to_owned(), v.clone());
        }
    }

    // Merge extra lines without duplicates (e.g., keep HTML PMID/PMCID/arXiv alongside Crossref data).
    if let Some(html_extra) = html.get("extra").and_then(Value::as_str)
        && !html_extra.trim().is_empty()
    {
        let existing = out
            .get("extra")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let existing_lower = existing.to_ascii_lowercase();
        let mut merged_lines: Vec<String> = existing
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        for line in html_extra.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let key_prefix = line
                .split_once(':')
                .map(|(k, _)| format!("{}:", k.trim().to_ascii_lowercase()));
            let already_has = existing_lower.contains(&line.to_ascii_lowercase())
                || key_prefix
                    .as_deref()
                    .is_some_and(|kp| existing_lower.contains(kp));
            if !already_has {
                merged_lines.push(line.to_owned());
            }
        }
        if !merged_lines.is_empty() {
            out.insert("extra".into(), Value::String(merged_lines.join("\n")));
        }
    }

    compact_map(out)
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highwire_springer_nature_article() {
        let html = r#"<!doctype html>
<html lang="en">
<head>
  <title>Ignored Fallback Title | Nature</title>
  <link rel="canonical" href="https://www.nature.com/articles/s41586-021-03819-2" />
  <link rel="alternate" type="application/x-bibtex" title="BibTeX" href="/articles/s41586-021-03819-2.bib" />
  <link rel="alternate" type="application/x-research-info-systems; charset=utf-8" href="/articles/s41586-021-03819-2.ris" />
  <link rel="alternate" type="application/vnd.citationstyles.csl+json" href="https://www.nature.com/articles/s41586-021-03819-2.csl.json" />
  <meta name="citation_title" content="Highly accurate protein structure prediction with AlphaFold" />
  <meta name="citation_author" content="Jumper, John" />
  <meta name="citation_author" content="Evans, Richard" />
  <meta name="citation_author" content="Pritzel, Alexander" />
  <meta name="citation_author" content="Hassabis, Demis" />
  <meta name="citation_publication_date" content="2021/07/15" />
  <meta name="citation_online_date" content="2021/07/15" />
  <meta name="citation_journal_title" content="Nature" />
  <meta name="citation_journal_abbrev" content="Nature" />
  <meta name="citation_volume" content="596" />
  <meta name="citation_issue" content="7873" />
  <meta name="citation_firstpage" content="583" />
  <meta name="citation_lastpage" content="589" />
  <meta name="citation_doi" content="10.1038/s41586-021-03819-2" />
  <meta name="citation_pmid" content="34265844" />
  <meta name="citation_issn" content="1476-4687" />
  <meta name="citation_publisher" content="Nature Publishing Group" />
  <meta name="citation_language" content="en" />
  <meta name="citation_keywords" content="Machine learning; Protein folding; Structural biology" />
  <meta name="citation_abstract_html_url" content="https://www.nature.com/articles/s41586-021-03819-2" />
  <meta name="citation_pdf_url" content="/articles/s41586-021-03819-2.pdf" />
  <meta name="dc.title" content="Lower Priority DC Title" />
  <meta name="og:title" content="Lower Priority OG Title" />
  <meta name="og:description" content="Proteins are essential to life, and understanding their structure can facilitate a mechanistic understanding of their function." />
</head>
<body></body>
</html>"#;

        let res = extract_html_metadata(html, "https://www.nature.com/articles/s41586-021-03819-2");
        assert_eq!(res.item["itemType"], "journalArticle");
        assert_eq!(
            res.item["title"],
            "Highly accurate protein structure prediction with AlphaFold"
        );
        assert_eq!(res.item["publicationTitle"], "Nature");
        assert_eq!(res.item["date"], "2021-07-15");
        assert_eq!(res.item["volume"], "596");
        assert_eq!(res.item["issue"], "7873");
        assert_eq!(res.item["pages"], "583-589");
        assert_eq!(res.item["DOI"], "10.1038/s41586-021-03819-2");
        assert_eq!(res.item["ISSN"], "1476-4687");
        assert_eq!(res.item["publisher"], "Nature Publishing Group");
        assert_eq!(res.item["language"], "en");
        assert_eq!(res.item["extra"], "PMID: 34265844");
        assert_eq!(
            res.item["pdf_url"],
            "https://www.nature.com/articles/s41586-021-03819-2.pdf"
        );
        assert_eq!(
            res.pdf_url.as_deref(),
            Some("https://www.nature.com/articles/s41586-021-03819-2.pdf")
        );
        // Abstract falls through to og:description when citation_abstract is absent.
        assert_eq!(
            res.item["abstractNote"],
            "Proteins are essential to life, and understanding their structure can facilitate a mechanistic understanding of their function."
        );

        // Multi-author order preserved exactly.
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 4);
        assert_eq!(creators[0]["lastName"], "Jumper");
        assert_eq!(creators[0]["firstName"], "John");
        assert_eq!(creators[1]["lastName"], "Evans");
        assert_eq!(creators[2]["lastName"], "Pritzel");
        assert_eq!(creators[3]["lastName"], "Hassabis");

        // Alternate bibliographic links discovered and resolved.
        assert_eq!(res.alternate_links.len(), 3);
        assert_eq!(res.alternate_links[0].format, "bibtex");
        assert_eq!(
            res.alternate_links[0].url,
            "https://www.nature.com/articles/s41586-021-03819-2.bib"
        );
        assert_eq!(res.alternate_links[1].format, "ris");
        assert_eq!(res.alternate_links[2].format, "csl-json");

        // Identifiers extracted.
        assert_eq!(res.identifiers.doi.as_deref(), Some("10.1038/s41586-021-03819-2"));
        assert_eq!(res.identifiers.pmid.as_deref(), Some("34265844"));
        assert_eq!(res.identifiers.issn.as_deref(), Some("1476-4687"));

        // Tags
        let tags = res.item["tags"].as_array().unwrap();
        assert_eq!(tags.len(), 3);
        assert_eq!(tags[0]["tag"], "Machine learning");
        assert_eq!(tags[0]["type"], 1);
    }

    #[test]
    fn sciencedirect_jsonld_with_graph_and_nested_is_part_of() {
        let html = r##"<!doctype html>
<html>
<head>
  <title>ScienceDirect Article</title>
  <script type="application/ld+json">
  {
    "@context": "https://schema.org",
    "@graph": [
      {
        "@type": "WebPage",
        "@id": "https://www.sciencedirect.com/science/article/pii/S014067362300001X",
        "name": "WebPage Wrapper"
      },
      {
        "@type": "Person",
        "@id": "#author-1",
        "givenName": "María",
        "familyName": "García-López"
      },
      {
        "@type": "Organization",
        "@id": "#author-2",
        "name": "Global Surgery Collaborative"
      },
      {
        "@type": ["Article", "MedicalScholarlyArticle"],
        "headline": "Global surgical outcomes after emergency laparotomy",
        "author": [
          { "@id": "#author-1" },
          { "@id": "#author-2" }
        ],
        "datePublished": "2023-05-14T00:00:00Z",
        "identifier": [
          { "@type": "PropertyValue", "propertyID": "doi", "value": "10.1016/S0140-6736(23)00001-X" },
          { "@type": "PropertyValue", "propertyID": "pmid", "value": "37123456" }
        ],
        "pageStart": "1420",
        "pageEnd": "1432",
        "inLanguage": { "@type": "Language", "alternateName": "en" },
        "abstract": "Background: Emergency surgery carries high mortality worldwide.",
        "keywords": ["Surgery", "Laparotomy", "Global health"],
        "publisher": {
          "@type": "Organization",
          "name": "Elsevier",
          "location": { "@type": "Place", "name": "London" }
        },
        "isPartOf": {
          "@type": "PublicationIssue",
          "issueNumber": "10389",
          "isPartOf": {
            "@type": "PublicationVolume",
            "volumeNumber": "401",
            "isPartOf": {
              "@type": "Periodical",
              "name": "The Lancet",
              "issn": "0140-6736"
            }
          }
        },
        "encoding": {
          "@type": "MediaObject",
          "encodingFormat": "application/pdf",
          "contentUrl": "/science/article/pii/S014067362300001X/pdfft"
        }
      }
    ]
  }
  </script>
</head>
<body></body>
</html>"##;

        let res = extract_html_metadata(
            html,
            "https://www.sciencedirect.com/science/article/pii/S014067362300001X",
        );
        assert_eq!(res.item["itemType"], "journalArticle");
        assert_eq!(
            res.item["title"],
            "Global surgical outcomes after emergency laparotomy"
        );
        assert_eq!(res.item["publicationTitle"], "The Lancet");
        assert_eq!(res.item["volume"], "401");
        assert_eq!(res.item["issue"], "10389");
        assert_eq!(res.item["pages"], "1420-1432");
        assert_eq!(res.item["date"], "2023-05-14");
        assert_eq!(res.item["DOI"], "10.1016/s0140-6736(23)00001-x");
        assert_eq!(res.item["ISSN"], "0140-6736");
        assert_eq!(res.item["publisher"], "Elsevier");
        assert_eq!(res.item["place"], "London");
        assert_eq!(res.item["language"], "en");
        assert_eq!(res.item["extra"], "PMID: 37123456");
        assert_eq!(
            res.item["pdf_url"],
            "https://www.sciencedirect.com/science/article/pii/S014067362300001X/pdfft"
        );
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 2);
        assert_eq!(creators[0]["firstName"], "María");
        assert_eq!(creators[0]["lastName"], "García-López");
        assert_eq!(creators[1]["name"], "Global Surgery Collaborative");
        assert!(creators[1].get("lastName").is_none());
    }

    #[test]
    fn pubmed_and_pmc_meta_with_prism_and_dc() {
        let html = r#"<!doctype html>
<html>
<head>
  <meta name="citation_title" content="Liver transplantation outcomes in elderly recipients">
  <meta name="citation_authors" content="Smith, Jane A.; Patel, Raj; O'Connor, Liam">
  <meta name="citation_date" content="2023 Nov 2">
  <meta name="citation_pmid" content="37918273">
  <meta name="citation_pmcid" content="PMC10620001">
  <meta name="prism.publicationName" content="BMJ">
  <meta name="prism.volume" content="383">
  <meta name="prism.number" content="8402">
  <meta name="prism.startingPage" content="e078378">
  <meta name="prism.issn" content="1756-1833">
  <meta name="DC.identifier" scheme="DOI" content="10.1136/bmj-2023-078378">
  <meta name="DC.description" content="A cohort study evaluating post-transplant survival.">
  <meta name="DC.language" content="en">
</head>
</html>"#;

        let res = extract_html_metadata(html, "https://pubmed.ncbi.nlm.nih.gov/37918273/");
        assert_eq!(res.item["itemType"], "journalArticle");
        assert_eq!(
            res.item["title"],
            "Liver transplantation outcomes in elderly recipients"
        );
        assert_eq!(res.item["publicationTitle"], "BMJ");
        assert_eq!(res.item["volume"], "383");
        assert_eq!(res.item["issue"], "8402");
        assert_eq!(res.item["pages"], "e078378");
        assert_eq!(res.item["date"], "2023-11-02");
        assert_eq!(res.item["DOI"], "10.1136/bmj-2023-078378");
        assert_eq!(res.item["ISSN"], "1756-1833");
        assert_eq!(res.item["extra"], "PMID: 37918273\nPMCID: PMC10620001");
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 3);
        assert_eq!(creators[0]["lastName"], "Smith");
        assert_eq!(creators[0]["firstName"], "Jane A.");
        assert_eq!(creators[2]["lastName"], "O'Connor");
        assert_eq!(creators[2]["firstName"], "Liam");

        let parsed = res.identifiers.to_parsed_ids();
        assert_eq!(parsed[0].kind, IdKind::Doi);
        assert_eq!(parsed[1].kind, IdKind::Pmid);
        assert_eq!(parsed[2].kind, IdKind::Pmcid);
    }

    #[test]
    fn arxiv_preprint_page() {
        let html = r#"<!doctype html>
<html>
<head>
  <meta name="citation_title" content="Attention Is All You Need" />
  <meta name="citation_author" content="Vaswani, Ashish" />
  <meta name="citation_author" content="Shazeer, Noam" />
  <meta name="citation_date" content="2017/06/12" />
  <meta name="citation_online_date" content="2023/08/02" />
  <meta name="citation_pdf_url" content="https://arxiv.org/pdf/1706.03762" />
  <meta name="citation_arxiv_id" content="1706.03762v7" />
  <meta name="citation_abstract" content="The dominant sequence transduction models are based on complex recurrent or convolutional neural networks." />
</head>
</html>"#;

        let res = extract_html_metadata(html, "https://arxiv.org/abs/1706.03762v7");
        assert_eq!(res.item["itemType"], "preprint");
        assert_eq!(res.item["title"], "Attention Is All You Need");
        assert_eq!(res.item["date"], "2017-06-12");
        assert_eq!(res.item["repository"], "arXiv");
        assert_eq!(res.item["archiveID"], "arXiv:1706.03762");
        assert_eq!(res.item["extra"], "arXiv:1706.03762");
        assert_eq!(res.item["pdf_url"], "https://arxiv.org/pdf/1706.03762");
        assert_eq!(res.identifiers.arxiv_id.as_deref(), Some("1706.03762"));
    }

    #[test]
    fn wikipedia_coins_openurl_extraction() {
        let html = r#"<!doctype html>
<html>
<head><title>Citation Example</title></head>
<body>
  <span class="Z3988" title="ctx_ver=Z39.88-2004&amp;rft_val_fmt=info%3Aofi%2Ffmt%3Akev%3Amtx%3Ajournal&amp;rft.genre=article&amp;rft.jtitle=Journal+of+Machine+Learning+Research&amp;rft.atitle=Dropout%3A+A+Simple+Way+to+Prevent+Neural+Networks+from+Overfitting&amp;rft.aulast=Srivastava&amp;rft.aufirst=Nitish&amp;rft.au=Nitish+Srivastava&amp;rft.au=Geoffrey+Hinton&amp;rft.au=Alex+Krizhevsky&amp;rft.date=2014&amp;rft.volume=15&amp;rft.issue=56&amp;rft.spage=1929&amp;rft.epage=1958&amp;rft.issn=1533-7928&amp;rft_id=info%3Adoi%2F10.5555%2F2627435.2670313"></span>
</body>
</html>"#;

        let res = extract_html_metadata(html, "https://en.wikipedia.org/wiki/Dropout");
        assert_eq!(res.item["itemType"], "journalArticle");
        assert_eq!(
            res.item["title"],
            "Dropout: A Simple Way to Prevent Neural Networks from Overfitting"
        );
        assert_eq!(
            res.item["publicationTitle"],
            "Journal of Machine Learning Research"
        );
        assert_eq!(res.item["date"], "2014");
        assert_eq!(res.item["volume"], "15");
        assert_eq!(res.item["issue"], "56");
        assert_eq!(res.item["pages"], "1929-1958");
        assert_eq!(res.item["ISSN"], "1533-7928");
        assert_eq!(res.item["DOI"], "10.5555/2627435.2670313");
        // First author not duplicated between rft.aulast/aufirst and rft.au!
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 3);
        assert_eq!(creators[0]["lastName"], "Srivastava");
        assert_eq!(creators[1]["lastName"], "Hinton");
        assert_eq!(creators[2]["lastName"], "Krizhevsky");
    }

    #[test]
    fn news_and_blog_opengraph_fallback() {
        let html = r#"<!doctype html>
<html lang="en-GB">
<head>
  <title>Inside the Quantum Lab - Tech Chronicle</title>
  <meta property="og:type" content="article" />
  <meta property="og:title" content="Inside the Quantum Lab" />
  <meta property="og:site_name" content="Tech Chronicle" />
  <meta property="og:description" content="A tour of next-generation superconducting qubits." />
  <meta property="og:url" content="https://techchronicle.example/quantum-lab" />
  <meta property="article:published_time" content="2024-09-18T08:30:00Z" />
  <meta property="article:author" content="https://www.facebook.com/techchronicle" />
  <meta property="article:author" content="By Ada Lovelace" />
  <meta property="article:tag" content="Quantum computing" />
  <meta property="article:tag" content="Physics" />
</head>
</html>"#;

        let res = extract_html_metadata(html, "https://techchronicle.example/quantum-lab?utm=1");
        assert_eq!(res.item["itemType"], "blogPost");
        assert_eq!(res.item["title"], "Inside the Quantum Lab");
        assert_eq!(res.item["publicationTitle"], "Tech Chronicle");
        assert_eq!(res.item["date"], "2024-09-18");
        assert_eq!(res.item["url"], "https://techchronicle.example/quantum-lab");
        assert_eq!(res.item["language"], "en-GB");
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 1);
        assert_eq!(creators[0]["firstName"], "Ada");
        assert_eq!(creators[0]["lastName"], "Lovelace");
        let tags = res.item["tags"].as_array().unwrap();
        assert_eq!(tags.len(), 2);
    }

    #[test]
    fn malformed_html_jsonld_entities_and_attribute_order() {
        let html = r#"<!doctype html>
<html>
<head>
  <!-- <meta name="citation_title" content="COMMENTED OUT SHOULD BE IGNORED" /> -->
  <script>var fake = '<meta name="citation_title" content="JS STRING IGNORED">';</script>
  <script type="application/ld+json">{ invalid json, trailing comma: [1, 2,] }</script>
  <script type="application/ld+json">
  <!--
  {
    "@type": "Book",
    "name": "Caf&eacute; &amp; Quanta &#8212; Vol. 1",
    "author": "Erwin Schr&#246;dinger",
    "isbn": "0-13-468599-7"
  }
  -->
  </script>
  <meta content="0-13-468599-7" name=citation_isbn />
  <meta content='Caf&eacute; &amp; Quanta &#8212; Vol. 1' name='citation_title'>
  <meta content="Schr&ouml;dinger, Erwin" NAME="CITATION_AUTHOR">
  <link href='/canonical/book' REL='canonical'>
</head>
<body><title>Unclosed"#;

        let res = extract_html_metadata(html, "https://books.example/item/1");
        assert_eq!(res.item["itemType"], "book");
        assert_eq!(res.item["title"], "Café & Quanta \u{2014} Vol. 1");
        assert_eq!(res.item["ISBN"], "9780134685991");
        assert_eq!(res.canonical_url.as_deref(), Some("https://books.example/canonical/book"));
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators[0]["lastName"], "Schrödinger");
        assert_eq!(creators[0]["firstName"], "Erwin");
    }

    #[test]
    fn thesis_conference_and_book_chapter_types() {
        let thesis_html = r#"<meta name="citation_title" content="Formal Verification of Compilers">
            <meta name="citation_author" content="Xavier Leroy">
            <meta name="citation_dissertation_institution" content="Paris Diderot University">
            <meta name="citation_year" content="1992">"#;
        let thesis = extract_html_metadata(thesis_html, "https://uni.example/thesis/1");
        assert_eq!(thesis.item["itemType"], "thesis");
        assert_eq!(thesis.item["university"], "Paris Diderot University");
        assert_eq!(thesis.item["date"], "1992");

        let conf_html = r#"<meta name="citation_title" content="MapReduce: Simplified Data Processing">
            <meta name="citation_conference_title" content="OSDI 2004">
            <meta name="citation_firstpage" content="137">
            <meta name="citation_lastpage" content="150">"#;
        let conf = extract_html_metadata(conf_html, "https://conf.example/osdi04");
        assert_eq!(conf.item["itemType"], "conferencePaper");
        assert_eq!(conf.item["proceedingsTitle"], "OSDI 2004");
        assert_eq!(conf.item["pages"], "137-150");

        let chap_html = r#"<meta name="citation_title" content="Chapter 3: Concurrency">
            <meta name="citation_book_title" content="Systems Programming in Practice">
            <meta name="citation_isbn" content="978-0-13-468599-1">"#;
        let chap = extract_html_metadata(chap_html, "https://press.example/ch3");
        assert_eq!(chap.item["itemType"], "bookSection");
        assert_eq!(chap.item["bookTitle"], "Systems Programming in Practice");
        assert_eq!(chap.item["ISBN"], "9780134685991");
    }

    #[test]
    fn jsonld_dataset_and_software_types() {
        let ds_html = r#"<script type="application/ld+json">
        {"@type":"Dataset","name":"UK Biobank Imaging Cohort","creator":{"@type":"Organization","name":"UK Biobank"},"datePublished":"2022-01-10","identifier":"https://doi.org/10.5281/zenodo.123456"}
        </script>"#;
        let ds = extract_html_metadata(ds_html, "https://zenodo.org/records/123456");
        assert_eq!(ds.item["itemType"], "dataset");
        assert_eq!(ds.item["DOI"], "10.5281/zenodo.123456");
        assert_eq!(ds.item["creators"][0]["name"], "UK Biobank");

        let sw_html = r#"<script type="application/ld+json">
        {"@type":"SoftwareSourceCode","name":"Zinc Reference Manager","author":{"@type":"Person","name":"Jane Doe"},"datePublished":"2026-01-01"}
        </script>"#;
        let sw = extract_html_metadata(sw_html, "https://github.com/example/zinc");
        assert_eq!(sw.item["itemType"], "computerProgram");
        assert_eq!(sw.item["title"], "Zinc Reference Manager");
    }

    #[test]
    fn merge_enriched_preserves_pdf_and_abstract() {
        let html = r#"<meta name="citation_title" content="Sparse HTML Title">
            <meta name="citation_doi" content="10.1136/bmj-2023-078378">
            <meta name="citation_pmid" content="37918273">
            <meta name="citation_abstract" content="Detailed abstract from publisher HTML.">
            <meta name="citation_pdf_url" content="https://www.bmj.com/content/383/bmj-2023-078378.full.pdf">"#;
        let extracted = extract_html_metadata(html, "https://www.bmj.com/content/383/bmj-2023-078378");
        let enriched = json!({
            "itemType": "journalArticle",
            "title": "Authoritative Crossref Title",
            "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
            "publicationTitle": "BMJ",
            "volume": "383",
            "date": "2023-11-02",
            "DOI": "10.1136/bmj-2023-078378"
        })
        .as_object()
        .unwrap()
        .clone();

        let merged = merge_enriched_with_html(&enriched, &extracted);
        assert_eq!(merged["title"], "Authoritative Crossref Title");
        assert_eq!(merged["publicationTitle"], "BMJ");
        assert_eq!(merged["abstractNote"], "Detailed abstract from publisher HTML.");
        assert_eq!(
            merged["pdf_url"],
            "https://www.bmj.com/content/383/bmj-2023-078378.full.pdf"
        );
        assert_eq!(merged["extra"], "PMID: 37918273");
    }

    #[test]
    fn plain_html_fallbacks_and_base_href() {
        let html = r#"<!doctype html>
<html lang="fr">
<head>
  <base href="https://docs.example.org/guides/" />
  <title>Guide d&rsquo;architecture &amp; conception</title>
  <link rel="canonical" href="architecture.html" />
  <link rel="alternate" type="application/pdf" href="architecture.pdf" />
  <meta name="author" content="Marie Curie; Pierre Curie" />
  <meta name="description" content="Un guide complet sur la radioactivit&eacute;." />
  <meta name="keywords" content="physique, chimie, radioactivit&eacute;" />
  <meta name="date" content="1903-06-25" />
</head>
</html>"#;

        let res = extract_html_metadata(html, "https://docs.example.org/old/index.html");
        assert_eq!(res.item["itemType"], "webpage");
        assert_eq!(res.item["title"], "Guide d\u{2019}architecture & conception");
        assert_eq!(res.item["date"], "1903-06-25");
        assert_eq!(res.item["language"], "fr");
        assert_eq!(
            res.canonical_url.as_deref(),
            Some("https://docs.example.org/guides/architecture.html")
        );
        assert_eq!(
            res.pdf_url.as_deref(),
            Some("https://docs.example.org/guides/architecture.pdf")
        );
        assert_eq!(
            res.item["abstractNote"],
            "Un guide complet sur la radioactivité."
        );
        let creators = res.item["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 2);
        assert_eq!(creators[0]["lastName"], "Curie");
        assert_eq!(creators[0]["firstName"], "Marie");
        assert_eq!(creators[1]["firstName"], "Pierre");
    }

    #[test]
    fn coins_book_and_pmid_openurl() {
        let html = r#"<span class="Z3988" title="ctx_ver=Z39.88-2004&amp;rft_val_fmt=info%3Aofi%2Ffmt%3Akev%3Amtx%3Abook&amp;rft.genre=book&amp;rft.btitle=The+Art+of+Computer+Programming&amp;rft.aulast=Knuth&amp;rft.aufirst=Donald+E.&amp;rft.date=1997&amp;rft.pub=Addison-Wesley&amp;rft.place=Reading%2C+MA&amp;rft.isbn=0-201-89683-4&amp;rft_id=info%3Apmid%2F12345678"></span>"#;
        let res = extract_html_metadata(html, "https://catalog.example.org/book/1");
        assert_eq!(res.item["itemType"], "book");
        assert_eq!(res.item["title"], "The Art of Computer Programming");
        assert_eq!(res.item["publisher"], "Addison-Wesley");
        assert_eq!(res.item["place"], "Reading, MA");
        assert_eq!(res.item["ISBN"], "9780201896831");
        assert_eq!(res.identifiers.pmid.as_deref(), Some("12345678"));
        assert_eq!(res.item["extra"], "PMID: 12345678");
    }

    #[test]
    fn jsonld_top_level_array_and_dublin_core_case_insensitivity() {
        let html = r#"<!doctype html>
<html>
<head>
  <meta name="dcterms.title" content="DC Fallback Title">
  <meta name="DC.CREATOR" content="Turing, Alan">
  <meta name="dcterms.issued" content="1950">
  <meta name="DC.publisher" content="Oxford University Press">
  <script type="application/ld+json">
  [
    { "@type": "BreadcrumbList", "name": "Nav" },
    {
      "@type": "NewsArticle",
      "headline": "Computing Machinery Revisited",
      "author": [{ "@type": "Person", "name": "Grace Hopper" }],
      "datePublished": "2024-02-29T10:00:00+00:00",
      "sameAs": "https://doi.org/10.1093/mind/lix.236.433",
      "pagination": "433-460"
    }
  ]
  </script>
</head>
</html>"#;

        let res = extract_html_metadata(html, "https://news.example.org/computing");
        // JSON-LD has higher priority than Dublin Core for title, author, date, type
        assert_eq!(res.item["itemType"], "newspaperArticle");
        assert_eq!(res.item["title"], "Computing Machinery Revisited");
        assert_eq!(res.item["date"], "2024-02-29");
        assert_eq!(res.item["pages"], "433-460");
        assert_eq!(res.item["DOI"], "10.1093/mind/lix.236.433");
        assert_eq!(res.item["creators"][0]["lastName"], "Hopper");
        // Publisher falls through to Dublin Core because JSON-LD omitted it
        assert_eq!(res.item["publisher"], "Oxford University Press");
        assert_eq!(res.sources, vec!["json-ld", "dublin-core"]);
    }

    #[test]
    fn utf8_and_hostile_input_never_panics() {
        for input in [
            "",
            "\0\0\0",
            "🦀 café 日本語 <meta name=\"citation_title\" content=\"日本語タイトル\">",
            "<script type=\"application/ld+json\">",
            "<!-- unclosed comment",
            "<title>unclosed <b>title",
            "<meta name=a content=\"unclosed quote",
            "<span class=\"Z3988\" title=\"%ZZ%2&rft.atitle=+%E0%A4%A\">",
        ] {
            let _ = extract_html_metadata(input, "not-a-url");
        }
    }
}
