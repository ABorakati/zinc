//! Pure-Rust streaming HTML full-text PDF link scraper, candidate scorer, and
//! response sniffer for Find Full Text.
//!
//! Designed to run without any DOM tree allocation (`O(n)` single-pass byte scanner),
//! with zero `unsafe` code, and full `wasm32-unknown-unknown` compatibility.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use zn_base::util::netguard::ParsedUrl;

use crate::references::ids::normalize_doi;

/// Standard PDF header magic bytes (`%PDF-`).
pub const PDF_MAGIC: &[u8] = b"%PDF-";

/// Maximum prefix length scanned for `%PDF-` magic bytes (per ISO 32000-1 / PDF spec).
pub const PDF_MAGIC_SCAN_LIMIT: usize = 1024;

/// Maximum prefix of an HTML response scanned for challenge/login/paywall sniffing.
pub const SNIFF_HTML_SCAN_LIMIT: usize = 64 * 1024;

/// Cap on accumulated inner text per `<a>` element to prevent unbounded buffering on malformed HTML.
const MAX_ANCHOR_TEXT_BYTES: usize = 512;

/// Cap on accumulated `<title>` text.
const MAX_TITLE_BYTES: usize = 256;

/// Cap on distinct accepted candidates, rejected candidates, and full-text HTML URLs kept
/// per page, so a hostile page with thousands of links cannot grow state without bound.
const MAX_CANDIDATES: usize = 200;

/// True for hosts a scraped link must never point at: loopback / private / link-local
/// addresses, `.local`-style names, and dotless intranet names. Callers that fetch must
/// still re-check the resolved IP per hop (DNS can map a public name to a private address).
fn is_private_candidate_host(hostname: &str) -> bool {
    let h = hostname.trim_matches(|c| c == '[' || c == ']');
    zn_base::util::netguard::is_private_host(h)
        || (!h.contains('.') && !h.contains(':'))
        || [".lan", ".home.arpa", ".corp", ".intranet", ".localdomain"]
            .iter()
            .any(|s| h.to_ascii_lowercase().ends_with(s))
}

// ============================================================================
// Public Types
// ============================================================================

/// Provenance of an extracted PDF candidate URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    CitationPdfUrl,
    BepressCitationPdfUrl,
    WkhealthPdfUrl,
    EprintsDocumentUrl,
    LinkAlternatePdf,
    Anchor,
    Embedded,
}

impl CandidateSource {
    /// Tie-breaking source priority (higher is more authoritative).
    pub const fn priority(self) -> u8 {
        match self {
            Self::CitationPdfUrl => 7,
            Self::BepressCitationPdfUrl => 6,
            Self::WkhealthPdfUrl => 6,
            Self::EprintsDocumentUrl => 5,
            Self::LinkAlternatePdf => 4,
            Self::Anchor => 3,
            Self::Embedded => 2,
        }
    }

    pub const fn is_authoritative_meta(self) -> bool {
        matches!(
            self,
            Self::CitationPdfUrl
                | Self::BepressCitationPdfUrl
                | Self::WkhealthPdfUrl
                | Self::EprintsDocumentUrl
                | Self::LinkAlternatePdf
        )
    }
}

/// A scored PDF candidate extracted from a publisher landing page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfCandidate {
    pub url: String,
    pub score: i32,
    pub source: CandidateSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub signals: Vec<String>,
}

/// Extracted scholarly `<meta>` and `<link rel="canonical">` metadata from a landing page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_pdf_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_fulltext_html_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eprints_document_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wkhealth_pdf_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bepress_citation_pdf_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prism_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dc_identifiers: Vec<String>,
}

/// Complete output of [`extract_pdf_candidates`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrapeResult {
    /// Ranked PDF candidates (highest score first), excluding rejected supplementary/cover/erratum/SI links.
    pub candidates: Vec<PdfCandidate>,
    /// PDF-like links demoted/rejected because of supplementary, cover, erratum, SI, or similar signals.
    pub rejected: Vec<PdfCandidate>,
    /// Resolved full-text HTML URLs (e.g. from `citation_fulltext_html_url`).
    pub fulltext_html_urls: Vec<String>,
    /// Extracted normalized DOI (from `citation_doi`, `prism.doi`, `DC.identifier`, etc.), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    /// Structured metadata collected from `<meta>`, `<link>`, and `<title>`.
    pub meta: PageMeta,
}

/// Top-level classification of a fetched response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SniffKind {
    Pdf,
    Html,
    Challenge,
    Login,
    Paywall,
    Empty,
    Other,
}

/// Specific access gate detected inside an HTML response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateKind {
    Cloudflare,
    BotChallenge,
    Shibboleth,
    Ezproxy,
    Login,
    Paywall,
}

/// Classification result of [`sniff_pdf_or_html`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SniffResult {
    pub kind: SniffKind,
    pub is_pdf: bool,
    pub is_html: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub signals: Vec<String>,
}

// ============================================================================
// HTML Entity Decoding & URL Resolution
// ============================================================================

/// Decode HTML named and numeric character entities (e.g. `&amp;`, `&quot;`, `&#38;`, `&#x2F;`).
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
                if let Some(ch) = decode_single_entity(entity) {
                    out.push(ch);
                    i += 1 + rel + 1;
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

fn decode_single_entity(entity: &str) -> Option<char> {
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

    match entity.to_ascii_lowercase().as_str() {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "ndash" => Some('\u{2013}'),
        "mdash" => Some('\u{2014}'),
        "hellip" => Some('\u{2026}'),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "middot" => Some('\u{00B7}'),
        "bull" => Some('\u{2022}'),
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

/// Resolve a raw HTML attribute URL against `base_url`:
/// unescapes HTML entities, resolves `//host/path`, `/abs/path`, `rel/path`, and `?query`,
/// strips `#fragment`, and enforces `http://` or `https://` scheme.
pub fn resolve_candidate_url(raw_href: &str, base_url: &str) -> Option<String> {
    let base_parsed = ParsedUrl::parse(base_url).ok();
    resolve_with_parsed_base(raw_href, base_parsed.as_ref())
}

fn resolve_with_parsed_base(raw_href: &str, base: Option<&ParsedUrl>) -> Option<String> {
    let decoded = decode_html_entities(raw_href);
    let trimmed = decoded.trim_matches(|c: char| c <= ' ');
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    let mut resolved = match base {
        Some(b) => b.resolve(trimmed).ok()?,
        None => ParsedUrl::parse(trimmed).ok()?,
    };

    if resolved.scheme != "http" && resolved.scheme != "https" {
        return None;
    }
    if resolved.hostname.is_empty() {
        return None;
    }
    resolved.fragment = None;
    Some(resolved.href())
}

// ============================================================================
// Streaming HTML Tag & Attribute Scanner
// ============================================================================

/// Collect attributes from `&html[start..]` up to the closing `>`, returning
/// `(next_byte_offset, is_self_closing)`. When `attrs` is `Some`, attribute
/// `(name, value)` slices are pushed without copying.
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
fn find_attr<'a>(attrs: &[(&'a str, &'a str)], target: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target))
        .map(|(_, v)| *v)
}

#[inline]
fn has_attr(attrs: &[(&str, &str)], target: &str) -> bool {
    attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case(target))
}

/// Skip raw-text element body (`<script>`, `<style>`, `<template>`) until its matching closing tag.
fn skip_raw_text_element(html: &str, start: usize, tag_lower: &str) -> usize {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let tag_bytes = tag_lower.as_bytes();
    let mut pos = start;

    while pos + 2 + tag_bytes.len() <= len {
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'<') else {
            return len;
        };
        let lt = pos + rel;
        if lt + 2 + tag_bytes.len() <= len
            && bytes[lt + 1] == b'/'
            && bytes[lt + 2..lt + 2 + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
        {
            let after = lt + 2 + tag_bytes.len();
            if after == len || bytes[after] == b'>' || bytes[after].is_ascii_whitespace() {
                if let Some(gt_rel) = bytes[after..].iter().position(|&b| b == b'>') {
                    return after + gt_rel + 1;
                }
                return len;
            }
        }
        pos = lt + 1;
    }

    len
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

/// Append text to a bounded buffer, respecting UTF-8 character boundaries.
fn push_capped(buf: &mut String, text: &str, max_bytes: usize) {
    if buf.len() >= max_bytes || text.is_empty() {
        return;
    }
    let remaining = max_bytes - buf.len();
    if text.len() <= remaining {
        buf.push_str(text);
    } else {
        let mut cut = remaining;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        buf.push_str(&text[..cut]);
    }
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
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

fn is_inline_formatting_tag(tag_name: &str) -> bool {
    tag_name.eq_ignore_ascii_case("em")
        || tag_name.eq_ignore_ascii_case("strong")
        || tag_name.eq_ignore_ascii_case("b")
        || tag_name.eq_ignore_ascii_case("i")
        || tag_name.eq_ignore_ascii_case("u")
        || tag_name.eq_ignore_ascii_case("small")
        || tag_name.eq_ignore_ascii_case("sub")
        || tag_name.eq_ignore_ascii_case("sup")
        || tag_name.eq_ignore_ascii_case("mark")
}

// ============================================================================
// Candidate Scoring & Rejection Heuristics
// ============================================================================

/// Case-insensitive word-boundary match where both `haystack_lower` and `needle_lower` are lowercased.
fn contains_word(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() || needle_lower.len() > haystack_lower.len() {
        return false;
    }
    haystack_lower.match_indices(needle_lower).any(|(idx, _)| {
        let before_ok = idx == 0
            || haystack_lower[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let after_idx = idx + needle_lower.len();
        let after_ok = after_idx == haystack_lower.len()
            || haystack_lower[after_idx..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
        before_ok && after_ok
    })
}

/// Split a URL path/query into lowercase alphanumeric tokens (any other byte is a separator).
fn url_tokens(path_and_query: &str) -> Vec<&str> {
    path_and_query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Token without trailing ASCII digits (`moesm12` -> `moesm`, `suppl1` -> `suppl`).
fn strip_trailing_digits(tok: &str) -> &str {
    tok.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// True when any token (ignoring trailing digits) equals one of `words`.
fn tokens_have_any(tokens: &[&str], words: &[&str]) -> bool {
    tokens.iter().any(|t| words.contains(&strip_trailing_digits(t)))
}

/// True when `seq` appears as consecutive tokens.
fn tokens_have_seq(tokens: &[&str], seq: &[&str]) -> bool {
    tokens.windows(seq.len()).any(|w| w == seq)
}

/// Detect Elsevier-style multimedia supplementary component filenames such as `mmc1.pdf`, `mmc12.pdf`.
fn has_elsevier_mmc_pdf(url_lower: &str) -> bool {
    let bytes = url_lower.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = url_lower[from..].find("mmc") {
        let idx = from + rel;
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if before_ok {
            let mut j = idx + 3;
            let digits_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > digits_start && url_lower[j..].starts_with(".pdf") {
                return true;
            }
        }
        from = idx + 3;
    }
    false
}

/// Return a rejection category if anchor text / label / URL indicates supplementary, cover,
/// erratum, SI, or other non-article material.
fn detect_rejection_reason(text_lower: &str, url_lower: &str) -> Option<&'static str> {
    // Text-based rejections
    if text_lower.contains("supplementary")
        || text_lower.contains("supplemental")
        || contains_word(text_lower, "supplement")
        || text_lower.contains("supporting information")
        || text_lower.contains("supporting info")
        || text_lower.contains("supporting data")
        || text_lower.contains("supporting file")
        || text_lower.contains("supporting material")
        || text_lower.contains("extended data")
        || text_lower.contains("additional file")
    {
        return Some("supplementary");
    }
    if contains_word(text_lower, "cover")
        || text_lower.contains("front cover")
        || text_lower.contains("back cover")
    {
        return Some("cover");
    }
    if text_lower.contains("erratum")
        || text_lower.contains("corrigendum")
        || text_lower.contains("retraction")
        || contains_word(text_lower, "addendum")
    {
        return Some("erratum");
    }
    if contains_word(text_lower, "si") {
        return Some("si");
    }
    if contains_word(text_lower, "appendix")
        || text_lower.contains("peer review")
        || text_lower.contains("review history")
        || text_lower.contains("reporting summary")
        || text_lower.contains("source data")
        || text_lower.contains("graphical abstract")
        || text_lower.contains("author checklist")
        || text_lower.contains("adobe reader")
        || text_lower.contains("get adobe")
    {
        return Some("non_article");
    }

    // URL path/query-based rejections: whole-token matching, so `/pdf/supply-chain.pdf`
    // or `/coverage.pdf` are not mistaken for supplementary / cover material.
    let path_and_query = url_path_and_query_lower(url_lower);
    let tokens = url_tokens(path_and_query);
    if tokens_have_any(
        &tokens,
        &[
            "supplementary", "supplemental", "supplement", "suppl", "supp", "supporting",
            "supinfo", "moesm",
        ],
    ) || tokens_have_seq(&tokens, &["extended", "data"])
        || has_elsevier_mmc_pdf(path_and_query)
    {
        return Some("supplementary");
    }
    if tokens_have_any(&tokens, &["cover"]) {
        return Some("cover");
    }
    if tokens_have_any(&tokens, &["erratum", "corrigendum", "retraction"]) {
        return Some("erratum");
    }
    if tokens_have_any(&tokens, &["si"]) {
        return Some("si");
    }
    if tokens_have_seq(&tokens, &["peer", "review"])
        || tokens_have_seq(&tokens, &["reporting", "summary"])
        || tokens_have_seq(&tokens, &["source", "data"])
        || tokens_have_any(&tokens, &["appendix"])
    {
        return Some("non_article");
    }

    None
}

fn url_path_and_query_lower(url_lower: &str) -> &str {
    if let Some(scheme_pos) = url_lower.find("://") {
        let after_scheme = &url_lower[scheme_pos + 3..];
        if let Some(slash) = after_scheme.find('/') {
            return &after_scheme[slash..];
        }
        return "";
    }
    url_lower
}

fn url_path_lower(url_lower: &str) -> &str {
    let pq = url_path_and_query_lower(url_lower);
    match pq.find('?') {
        Some(q) => &pq[..q],
        None => pq,
    }
}

fn url_query_lower(url_lower: &str) -> &str {
    let pq = url_path_and_query_lower(url_lower);
    match pq.find('?') {
        Some(q) => &pq[q + 1..],
        None => "",
    }
}

fn is_pdf_like_url(url_lower: &str) -> bool {
    let path = url_path_lower(url_lower);
    let query = url_query_lower(url_lower);
    path.ends_with(".pdf")
        || path.contains("/pdf/")
        || path.ends_with("/pdf")
        || path.contains("pdfdirect")
        || path.contains("/epdf/")
        || path.ends_with("/epdf")
        || path.contains("/pdfft")
        || path.contains("/download")
        || query.contains("download=1")
        || query.contains("download=true")
        || query.contains("format=pdf")
        || query.contains("type=pdf")
        || query.contains("pdf=1")
}

fn score_url_signals(
    url_lower: &str,
    mime_type: Option<&str>,
    has_download_attr: bool,
    signals: &mut Vec<String>,
) -> i32 {
    let path = url_path_lower(url_lower);
    let query = url_query_lower(url_lower);
    let mut score = 0i32;

    let is_pdf_html_wrapper = path.ends_with(".pdf+html") || path.contains(".pdf+html");

    if path.ends_with(".pdf") {
        score += 50;
        signals.push("url:.pdf".to_owned());
    } else if path.contains("pdfdirect") || query.contains("pdfdirect") {
        score += 50;
        signals.push("url:pdfdirect".to_owned());
    } else if path.contains("/pdf/") || path.ends_with("/pdf") {
        score += 48;
        signals.push("url:/pdf/".to_owned());
    } else if path.contains("/pdfft") {
        score += 45;
        signals.push("url:/pdfft".to_owned());
    } else if path.contains("/epdf/") || path.ends_with("/epdf") {
        score += 35;
        signals.push("url:/epdf/".to_owned());
    } else if is_pdf_html_wrapper {
        score += 25;
        signals.push("url:.pdf+html".to_owned());
    } else if path.contains("/download") {
        score += 35;
        signals.push("url:/download".to_owned());
    } else if path.contains("/stamp/stamp.jsp") && query.contains("arnumber=") {
        score += 35;
        signals.push("url:ieee_stamp".to_owned());
    } else if path.contains(".pdf/") || query.contains(".pdf") {
        score += 35;
        signals.push("url:.pdf_in_url".to_owned());
    }

    if query.contains("download=1") || query.contains("download=true") {
        score += if score == 0 { 35 } else { 8 };
        signals.push("query:download=1".to_owned());
    } else if query.contains("format=pdf")
        || query.contains("type=pdf")
        || query.contains("output=pdf")
        || query.contains("file=pdf")
        || query.contains("pdf=1")
    {
        score += if score == 0 { 35 } else { 8 };
        signals.push("query:pdf_param".to_owned());
    }

    if let Some(mt) = mime_type {
        let mt_core = mt.split(';').next().unwrap_or("").trim();
        if mt_core.eq_ignore_ascii_case("application/pdf")
            || mt_core.eq_ignore_ascii_case("application/x-pdf")
        {
            score += if score == 0 { 45 } else { 10 };
            signals.push("attr:type=application/pdf".to_owned());
        }
    }

    if has_download_attr {
        score += if score == 0 { 15 } else { 5 };
        signals.push("attr:download".to_owned());
    }

    if score == 0
        && (path.contains("getpdf")
            || path.contains("viewpdf")
            || path.contains("downloadpdf")
            || path.contains("fullpdf")
            || path.contains("articlepdf"))
    {
        score += 30;
        signals.push("url:pdf_action".to_owned());
    }

    score
}

fn score_anchor_text(text_lower: &str, url_score: i32, signals: &mut Vec<String>) -> i32 {
    if text_lower.is_empty() {
        return 0;
    }

    const STRONG_PHRASES: &[&str] = &[
        "download pdf",
        "full text pdf",
        "full-text pdf",
        "view pdf",
        "read pdf",
        "article pdf",
        "get pdf",
        "open pdf",
        "pdf download",
        "pdf full text",
        "pdf full-text",
        "download full text pdf",
        "download full-text pdf",
        "download article pdf",
    ];

    for &phrase in STRONG_PHRASES {
        if text_lower.contains(phrase) {
            signals.push(format!("text:{phrase}"));
            return if url_score > 0 { 32 } else { 42 };
        }
    }

    if text_lower.contains("download full text")
        || text_lower.contains("download full-text")
        || text_lower.contains("download article")
    {
        signals.push("text:download_fulltext".to_owned());
        return if url_score > 0 { 22 } else { 0 };
    }

    if contains_word(text_lower, "pdf") {
        // Guard against "PDF help", "PDF reader", "PDF FAQ" when URL has no PDF signal.
        let is_help_link = text_lower.contains("help")
            || text_lower.contains("reader")
            || text_lower.contains("acrobat")
            || text_lower.contains("plugin")
            || text_lower.contains("faq")
            || text_lower.contains("guide")
            || text_lower.contains("instructions");
        if is_help_link {
            return 0;
        }
        signals.push("text:pdf".to_owned());
        return if url_score > 0 { 18 } else { 20 };
    }

    if url_score > 0 && (text_lower.contains("full text") || text_lower.contains("full-text")) {
        signals.push("text:full_text".to_owned());
        return 10;
    }

    0
}

fn same_origin_bonus(resolved_url: &str, base: Option<&ParsedUrl>) -> i32 {
    let Some(b) = base else {
        return 0;
    };
    let Ok(u) = ParsedUrl::parse(resolved_url) else {
        return 0;
    };
    if u.hostname.eq_ignore_ascii_case(&b.hostname) {
        5
    } else {
        0
    }
}

// ============================================================================
// Streaming HTML Scraper Implementation
// ============================================================================

struct PendingAnchor {
    href: String,
    title: String,
    aria_label: String,
    data_track: String,
    mime_type: String,
    has_download: bool,
    text: String,
}

struct CandidateRecord {
    candidate: PdfCandidate,
    order: usize,
    corroborated: bool,
}

struct ScraperState {
    base_url: Option<ParsedUrl>,
    meta: PageMeta,
    fulltext_html_urls: Vec<String>,
    fulltext_html_seen: HashSet<String>,
    accepted: HashMap<String, CandidateRecord>,
    rejected: HashMap<String, CandidateRecord>,
    next_order: usize,
    doi_from_explicit_tag: bool,
}

impl ScraperState {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: ParsedUrl::parse(base_url).ok(),
            meta: PageMeta::default(),
            fulltext_html_urls: Vec::new(),
            fulltext_html_seen: HashSet::new(),
            accepted: HashMap::new(),
            rejected: HashMap::new(),
            next_order: 0,
            doi_from_explicit_tag: false,
        }
    }

    fn record_doi(&mut self, raw: &str, explicit: bool) {
        if self.doi_from_explicit_tag && !explicit {
            return;
        }
        if let Some(doi) = normalize_doi(raw) {
            if explicit || self.meta.doi.is_none() {
                self.meta.doi = Some(doi);
                if explicit {
                    self.doi_from_explicit_tag = true;
                }
            }
        }
    }

    /// True when `url` points at a private/loopback/link-local/intranet host, unless the
    /// page being scraped itself lives on that exact host.
    fn is_blocked_target(&self, url: &str) -> bool {
        let Ok(parsed) = ParsedUrl::parse(url) else {
            return true;
        };
        if let Some(base) = &self.base_url
            && base.hostname == parsed.hostname
        {
            return false;
        }
        is_private_candidate_host(&parsed.hostname)
    }

    fn push_fulltext_html(&mut self, url: String) {
        if self.is_blocked_target(&url) {
            return;
        }
        if self.meta.citation_fulltext_html_url.is_none() {
            self.meta.citation_fulltext_html_url = Some(url.clone());
        }
        if self.fulltext_html_urls.len() < MAX_CANDIDATES
            && self.fulltext_html_seen.insert(url.clone())
        {
            self.fulltext_html_urls.push(url);
        }
    }

    fn add_accepted(&mut self, cand: PdfCandidate) {
        if self.is_blocked_target(&cand.url) {
            return;
        }
        if self.accepted.len() >= MAX_CANDIDATES && !self.accepted.contains_key(&cand.url) {
            return;
        }
        let url = cand.url.clone();
        // If an authoritative source later promotes a previously rejected URL, move it out of rejected.
        self.rejected.remove(&url);

        if let Some(existing) = self.accepted.get_mut(&url) {
            let new_is_better_source = cand.source.priority() > existing.candidate.source.priority();
            let different_kind = existing.candidate.source != cand.source;
            if cand.score > existing.candidate.score {
                existing.candidate.score = cand.score;
            }
            if new_is_better_source {
                existing.candidate.source = cand.source;
            }
            if existing.candidate.label.is_none() && cand.label.is_some() {
                existing.candidate.label = cand.label;
            }
            for sig in cand.signals {
                if !existing.candidate.signals.contains(&sig) {
                    existing.candidate.signals.push(sig);
                }
            }
            if different_kind && !existing.corroborated {
                existing.corroborated = true;
                existing.candidate.score += 5;
                existing.candidate.signals.push("corroborated".to_owned());
            }
        } else {
            let order = self.next_order;
            self.next_order += 1;
            self.accepted.insert(
                url,
                CandidateRecord {
                    candidate: cand,
                    order,
                    corroborated: false,
                },
            );
        }
    }

    fn add_rejected(&mut self, cand: PdfCandidate) {
        if self.is_blocked_target(&cand.url) {
            return;
        }
        if self.rejected.len() >= MAX_CANDIDATES && !self.rejected.contains_key(&cand.url) {
            return;
        }
        let url = cand.url.clone();
        // Never demote a URL already confirmed as an accepted candidate.
        if self.accepted.contains_key(&url) {
            return;
        }
        if let Some(existing) = self.rejected.get_mut(&url) {
            if cand.score > existing.candidate.score {
                existing.candidate.score = cand.score;
            }
            if existing.candidate.label.is_none() && cand.label.is_some() {
                existing.candidate.label = cand.label;
            }
            for sig in cand.signals {
                if !existing.candidate.signals.contains(&sig) {
                    existing.candidate.signals.push(sig);
                }
            }
        } else {
            let order = self.next_order;
            self.next_order += 1;
            self.rejected.insert(
                url,
                CandidateRecord {
                    candidate: cand,
                    order,
                    corroborated: false,
                },
            );
        }
    }

    fn handle_meta(&mut self, attrs: &[(&str, &str)]) {
        let name_raw = find_attr(attrs, "name").or_else(|| find_attr(attrs, "property"));
        let Some(name_raw) = name_raw else {
            return;
        };
        let Some(content_raw) = find_attr(attrs, "content") else {
            return;
        };
        let name = name_raw.trim().to_ascii_lowercase();
        let content_decoded = decode_html_entities(content_raw);
        let content = content_decoded.trim();
        if content.is_empty() {
            return;
        }

        match name.as_str() {
            "citation_pdf_url" => {
                if let Some(url) = resolve_with_parsed_base(content_raw, self.base_url.as_ref()) {
                    if self.meta.citation_pdf_url.is_none() {
                        self.meta.citation_pdf_url = Some(url.clone());
                    }
                    self.add_accepted(PdfCandidate {
                        url,
                        score: 100,
                        source: CandidateSource::CitationPdfUrl,
                        label: None,
                        signals: vec!["meta:citation_pdf_url".to_owned()],
                    });
                }
            }
            "bepress_citation_pdf_url" => {
                if let Some(url) = resolve_with_parsed_base(content_raw, self.base_url.as_ref()) {
                    if self.meta.bepress_citation_pdf_url.is_none() {
                        self.meta.bepress_citation_pdf_url = Some(url.clone());
                    }
                    self.add_accepted(PdfCandidate {
                        url,
                        score: 95,
                        source: CandidateSource::BepressCitationPdfUrl,
                        label: None,
                        signals: vec!["meta:bepress_citation_pdf_url".to_owned()],
                    });
                }
            }
            "wkhealth_pdf_url" => {
                if let Some(url) = resolve_with_parsed_base(content_raw, self.base_url.as_ref()) {
                    if self.meta.wkhealth_pdf_url.is_none() {
                        self.meta.wkhealth_pdf_url = Some(url.clone());
                    }
                    self.add_accepted(PdfCandidate {
                        url,
                        score: 95,
                        source: CandidateSource::WkhealthPdfUrl,
                        label: None,
                        signals: vec!["meta:wkhealth_pdf_url".to_owned()],
                    });
                }
            }
            "eprints.document_url" => {
                if let Some(url) = resolve_with_parsed_base(content_raw, self.base_url.as_ref()) {
                    if self.meta.eprints_document_url.is_none() {
                        self.meta.eprints_document_url = Some(url.clone());
                    }
                    let lower = url.to_ascii_lowercase();
                    let score = if is_pdf_like_url(&lower) { 92 } else { 78 };
                    let mut signals = vec!["meta:eprints.document_url".to_owned()];
                    if let Some(reason) = detect_rejection_reason("", &lower) {
                        signals.push(format!("rejected:{reason}"));
                        self.add_rejected(PdfCandidate {
                            url,
                            score: score - 80,
                            source: CandidateSource::EprintsDocumentUrl,
                            label: None,
                            signals,
                        });
                    } else {
                        self.add_accepted(PdfCandidate {
                            url,
                            score,
                            source: CandidateSource::EprintsDocumentUrl,
                            label: None,
                            signals,
                        });
                    }
                }
            }
            "citation_fulltext_html_url" => {
                if let Some(url) = resolve_with_parsed_base(content_raw, self.base_url.as_ref()) {
                    self.push_fulltext_html(url);
                }
            }
            "prism.url" => {
                if let Some(url) = resolve_with_parsed_base(content_raw, self.base_url.as_ref()) {
                    if self.meta.prism_url.is_none() {
                        self.meta.prism_url = Some(url.clone());
                    }
                    if self.meta.canonical_url.is_none() {
                        self.meta.canonical_url = Some(url);
                    }
                }
            }
            "dc.identifier" => {
                self.meta.dc_identifiers.push(content.to_owned());
                let scheme_is_doi = find_attr(attrs, "scheme")
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("doi"));
                self.record_doi(content, scheme_is_doi);
            }
            "dc.identifier.doi" | "citation_doi" | "prism.doi" | "bepress_citation_doi" => {
                if name == "dc.identifier.doi" {
                    self.meta.dc_identifiers.push(content.to_owned());
                }
                self.record_doi(content, true);
            }
            "citation_title" => {
                if self.meta.title.is_none() {
                    let clean = collapse_whitespace(content);
                    if !clean.is_empty() {
                        self.meta.title = Some(clean);
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_link(&mut self, attrs: &[(&str, &str)]) {
        let Some(href_raw) = find_attr(attrs, "href") else {
            return;
        };
        let Some(rel_raw) = find_attr(attrs, "rel") else {
            return;
        };

        let mut is_alternate = false;
        let mut is_canonical = false;
        for tok in rel_raw.split_ascii_whitespace() {
            if tok.eq_ignore_ascii_case("alternate") {
                is_alternate = true;
            } else if tok.eq_ignore_ascii_case("canonical") {
                is_canonical = true;
            }
        }

        if is_canonical
            && self.meta.canonical_url.is_none()
            && let Some(url) = resolve_with_parsed_base(href_raw, self.base_url.as_ref())
        {
            self.meta.canonical_url = Some(url);
        }

        if !is_alternate {
            return;
        }
        let Some(mime_raw) = find_attr(attrs, "type") else {
            return;
        };
        let mime_core = mime_raw.split(';').next().unwrap_or("").trim();
        if !mime_core.eq_ignore_ascii_case("application/pdf")
            && !mime_core.eq_ignore_ascii_case("application/x-pdf")
        {
            return;
        }

        let Some(url) = resolve_with_parsed_base(href_raw, self.base_url.as_ref()) else {
            return;
        };
        let title_decoded = find_attr(attrs, "title")
            .map(|t| collapse_whitespace(&decode_html_entities(t)))
            .filter(|s| !s.is_empty());
        let text_lower = title_decoded
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let url_lower = url.to_ascii_lowercase();

        let mut signals = vec!["link:alternate_pdf".to_owned()];
        if let Some(reason) = detect_rejection_reason(&text_lower, &url_lower) {
            signals.push(format!("rejected:{reason}"));
            self.add_rejected(PdfCandidate {
                url,
                score: 10,
                source: CandidateSource::LinkAlternatePdf,
                label: title_decoded,
                signals,
            });
        } else {
            let bonus = same_origin_bonus(&url, self.base_url.as_ref());
            self.add_accepted(PdfCandidate {
                url,
                score: 90 + bonus,
                source: CandidateSource::LinkAlternatePdf,
                label: title_decoded,
                signals,
            });
        }
    }

    fn handle_embedded(&mut self, tag_name: &str, attrs: &[(&str, &str)]) {
        let raw_url = if tag_name.eq_ignore_ascii_case("object") {
            find_attr(attrs, "data")
        } else {
            find_attr(attrs, "src")
        };
        let Some(raw_url) = raw_url else {
            return;
        };
        let mime_type = find_attr(attrs, "type");
        let Some(url) = resolve_with_parsed_base(raw_url, self.base_url.as_ref()) else {
            return;
        };

        let url_lower = url.to_ascii_lowercase();
        let is_pdf_mime = mime_type.is_some_and(|m| {
            let core = m.split(';').next().unwrap_or("").trim();
            core.eq_ignore_ascii_case("application/pdf")
                || core.eq_ignore_ascii_case("application/x-pdf")
        });
        let path_lower = url_path_lower(&url_lower);
        let looks_like_pdf =
            is_pdf_mime || path_lower.ends_with(".pdf") || path_lower.contains("/pdf/");
        if !looks_like_pdf {
            return;
        }

        let mut signals = vec![format!("embedded:{}", tag_name.to_ascii_lowercase())];
        if is_pdf_mime {
            signals.push("attr:type=application/pdf".to_owned());
        }
        if let Some(reason) = detect_rejection_reason("", &url_lower) {
            signals.push(format!("rejected:{reason}"));
            self.add_rejected(PdfCandidate {
                url,
                score: -20,
                source: CandidateSource::Embedded,
                label: None,
                signals,
            });
            return;
        }

        let base_score = if is_pdf_mime { 68 } else { 58 };
        let bonus = same_origin_bonus(&url, self.base_url.as_ref());
        self.add_accepted(PdfCandidate {
            url,
            score: base_score + bonus,
            source: CandidateSource::Embedded,
            label: None,
            signals,
        });
    }

    fn finish_anchor(&mut self, anchor: PendingAnchor) {
        let Some(url) = resolve_with_parsed_base(&anchor.href, self.base_url.as_ref()) else {
            return;
        };

        let text_clean = collapse_whitespace(&decode_html_entities(&anchor.text));
        let aria_clean = collapse_whitespace(&decode_html_entities(&anchor.aria_label));
        let title_clean = collapse_whitespace(&decode_html_entities(&anchor.title));
        let track_clean = collapse_whitespace(&decode_html_entities(&anchor.data_track));

        // Combine all descriptive text for keyword matching.
        let mut combined = String::with_capacity(
            text_clean.len() + aria_clean.len() + title_clean.len() + track_clean.len() + 3,
        );
        for part in [&text_clean, &aria_clean, &title_clean, &track_clean] {
            if !part.is_empty() {
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(part);
            }
        }

        let label = if !text_clean.is_empty() {
            Some(text_clean)
        } else if !aria_clean.is_empty() {
            Some(aria_clean)
        } else if !title_clean.is_empty() {
            Some(title_clean)
        } else {
            None
        };

        let url_lower = url.to_ascii_lowercase();
        let combined_lower = combined.to_ascii_lowercase();
        let mime = if anchor.mime_type.is_empty() {
            None
        } else {
            Some(anchor.mime_type.as_str())
        };

        let mut signals = Vec::new();
        let url_score = score_url_signals(&url_lower, mime, anchor.has_download, &mut signals);
        let text_score = score_anchor_text(&combined_lower, url_score, &mut signals);

        // Ignore links with no PDF signal at all.
        if url_score == 0 && text_score == 0 {
            return;
        }

        // Ignore generic `/download` links that don't mention PDF and have no PDF URL/type signal
        // (e.g., "Download RIS", "Download BibTeX", "Download Citation").
        if url_score > 0
            && text_score == 0
            && !url_path_lower(&url_lower).ends_with(".pdf")
            && !url_path_lower(&url_lower).contains("/pdf/")
            && !url_path_lower(&url_lower).ends_with("/pdf")
            && !url_path_lower(&url_lower).contains("pdfdirect")
            && !url_path_lower(&url_lower).contains("/epdf/")
            && !url_path_lower(&url_lower).contains("/pdfft")
            && !url_query_lower(&url_lower).contains("pdf")
            && mime.is_none()
        {
            if combined_lower.contains("citation")
                || combined_lower.contains("bibtex")
                || contains_word(&combined_lower, "ris")
                || combined_lower.contains("endnote")
                || contains_word(&combined_lower, "xml")
                || contains_word(&combined_lower, "csv")
                || combined_lower.contains("epub")
                || combined_lower.contains("powerpoint")
                || contains_word(&combined_lower, "ppt")
                || combined_lower.contains("figure")
            {
                return;
            }
        }

        let bonus = same_origin_bonus(&url, self.base_url.as_ref());
        let total = url_score + text_score + bonus;

        if let Some(reason) = detect_rejection_reason(&combined_lower, &url_lower) {
            signals.push(format!("rejected:{reason}"));
            self.add_rejected(PdfCandidate {
                url,
                score: total - 80,
                source: CandidateSource::Anchor,
                label,
                signals,
            });
            return;
        }

        self.add_accepted(PdfCandidate {
            url,
            score: total,
            source: CandidateSource::Anchor,
            label,
            signals,
        });
    }

    fn into_result(self) -> ScrapeResult {
        let mut accepted: Vec<CandidateRecord> = self.accepted.into_values().collect();
        accepted.sort_by(|a, b| {
            b.candidate
                .score
                .cmp(&a.candidate.score)
                .then_with(|| b.candidate.source.priority().cmp(&a.candidate.source.priority()))
                .then_with(|| a.order.cmp(&b.order))
        });

        let mut rejected: Vec<CandidateRecord> = self.rejected.into_values().collect();
        rejected.sort_by(|a, b| {
            b.candidate
                .score
                .cmp(&a.candidate.score)
                .then_with(|| a.order.cmp(&b.order))
        });

        let doi = self.meta.doi.clone();
        ScrapeResult {
            candidates: accepted.into_iter().map(|r| r.candidate).collect(),
            rejected: rejected.into_iter().map(|r| r.candidate).collect(),
            fulltext_html_urls: self.fulltext_html_urls,
            doi,
            meta: self.meta,
        }
    }
}

/// Stream-scan an HTML landing page without allocating a DOM tree, extracting and ranking
/// full-text PDF candidates, metadata, and DOI.
pub fn extract_pdf_candidates(html: &str, base_url: &str) -> ScrapeResult {
    let mut state = ScraperState::new(base_url);
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let mut attrs: Vec<(&str, &str)> = Vec::with_capacity(12);
    let mut pending_anchor: Option<PendingAnchor> = None;
    let mut in_title = false;
    let mut title_captured = false;
    let mut title_buf = String::new();
    let mut svg_depth = 0usize;
    let mut base_tag_seen = false;

    while i < len {
        // Consume text up to next `<`.
        let next_lt = bytes[i..]
            .iter()
            .position(|&b| b == b'<')
            .map_or(len, |rel| i + rel);

        if next_lt > i && svg_depth == 0 {
            let chunk = &html[i..next_lt];
            if in_title && !title_captured {
                push_capped(&mut title_buf, chunk, MAX_TITLE_BYTES);
            }
            if let Some(ref mut a) = pending_anchor {
                push_capped(&mut a.text, chunk, MAX_ANCHOR_TEXT_BYTES);
            }
        }
        i = next_lt;
        if i >= len {
            break;
        }

        // Now `bytes[i] == b'<'`.
        if i + 1 >= len {
            break;
        }

        // HTML comment `<!-- ... -->`
        if bytes[i..].starts_with(b"<!--") {
            match find_subslice(&bytes[i + 4..], b"-->") {
                Some(rel) => {
                    i = i + 4 + rel + 3;
                    continue;
                }
                None => break,
            }
        }

        // CDATA `<![CDATA[ ... ]]>`
        if bytes[i..].starts_with(b"<![CDATA[") {
            match find_subslice(&bytes[i + 9..], b"]]>") {
                Some(rel) => {
                    i = i + 9 + rel + 3;
                    continue;
                }
                None => break,
            }
        }

        // DOCTYPE or processing instruction `<!...>` / `<?...>`
        if bytes[i + 1] == b'!' || bytes[i + 1] == b'?' {
            match bytes[i + 2..].iter().position(|&b| b == b'>') {
                Some(rel) => {
                    i = i + 2 + rel + 1;
                    continue;
                }
                None => break,
            }
        }

        // Closing tag `</name ...>`
        if bytes[i + 1] == b'/' {
            let name_start = i + 2;
            let mut name_end = name_start;
            while name_end < len
                && (bytes[name_end].is_ascii_alphanumeric()
                    || matches!(bytes[name_end], b'-' | b':' | b'_'))
            {
                name_end += 1;
            }
            let close_name = &html[name_start..name_end];
            let next_pos = match bytes[name_end..].iter().position(|&b| b == b'>') {
                Some(rel) => name_end + rel + 1,
                None => len,
            };

            if close_name.eq_ignore_ascii_case("svg") {
                svg_depth = svg_depth.saturating_sub(1);
            } else if close_name.eq_ignore_ascii_case("title") {
                if in_title {
                    in_title = false;
                    title_captured = true;
                    let clean = collapse_whitespace(&decode_html_entities(&title_buf));
                    if !clean.is_empty() && state.meta.title.is_none() {
                        state.meta.title = Some(clean);
                    }
                }
            } else if close_name.eq_ignore_ascii_case("a") {
                if let Some(a) = pending_anchor.take() {
                    state.finish_anchor(a);
                }
            } else if let Some(ref mut a) = pending_anchor
                && svg_depth == 0
                && !is_inline_formatting_tag(close_name)
                && !a.text.is_empty()
                && !a.text.ends_with(char::is_whitespace)
            {
                push_capped(&mut a.text, " ", MAX_ANCHOR_TEXT_BYTES);
            }

            i = next_pos;
            continue;
        }

        // Opening tag `<name ...>`
        if bytes[i + 1].is_ascii_alphabetic() {
            let name_start = i + 1;
            let mut name_end = name_start;
            while name_end < len
                && (bytes[name_end].is_ascii_alphanumeric()
                    || matches!(bytes[name_end], b'-' | b':' | b'_'))
            {
                name_end += 1;
            }
            let tag_name = &html[name_start..name_end];

            // Raw-text elements: skip contents completely.
            if tag_name.eq_ignore_ascii_case("script")
                || tag_name.eq_ignore_ascii_case("style")
                || tag_name.eq_ignore_ascii_case("template")
            {
                let (after_open, self_closing) = scan_tag_attrs(html, name_end, None);
                if self_closing {
                    i = after_open;
                } else {
                    let lower = tag_name.to_ascii_lowercase();
                    i = skip_raw_text_element(html, after_open, &lower);
                }
                continue;
            }

            if tag_name.eq_ignore_ascii_case("svg") {
                let (after_open, self_closing) = scan_tag_attrs(html, name_end, None);
                if !self_closing {
                    svg_depth += 1;
                }
                i = after_open;
                continue;
            }

            if tag_name.eq_ignore_ascii_case("title") {
                let (after_open, self_closing) = scan_tag_attrs(html, name_end, None);
                if !self_closing && !title_captured && svg_depth == 0 {
                    in_title = true;
                }
                i = after_open;
                continue;
            }

            let want_attrs = tag_name.eq_ignore_ascii_case("meta")
                || tag_name.eq_ignore_ascii_case("link")
                || tag_name.eq_ignore_ascii_case("a")
                || tag_name.eq_ignore_ascii_case("base")
                || tag_name.eq_ignore_ascii_case("iframe")
                || tag_name.eq_ignore_ascii_case("embed")
                || tag_name.eq_ignore_ascii_case("object")
                || (pending_anchor.is_some() && tag_name.eq_ignore_ascii_case("img"));

            let (after_open, self_closing) = if want_attrs {
                scan_tag_attrs(html, name_end, Some(&mut attrs))
            } else {
                scan_tag_attrs(html, name_end, None)
            };

            if svg_depth == 0 {
                if tag_name.eq_ignore_ascii_case("meta") {
                    state.handle_meta(&attrs);
                } else if tag_name.eq_ignore_ascii_case("link") {
                    state.handle_link(&attrs);
                } else if tag_name.eq_ignore_ascii_case("base") && !base_tag_seen {
                    if let Some(href) = find_attr(&attrs, "href")
                        && let Some(resolved) =
                            resolve_with_parsed_base(href, state.base_url.as_ref())
                        && let Ok(parsed) = ParsedUrl::parse(&resolved)
                    {
                        state.base_url = Some(parsed);
                        base_tag_seen = true;
                    }
                } else if tag_name.eq_ignore_ascii_case("a") {
                    // HTML does not allow nested `<a>`; close any unclosed prior `<a>`.
                    if let Some(prev) = pending_anchor.take() {
                        state.finish_anchor(prev);
                    }
                    if let Some(href) = find_attr(&attrs, "href") {
                        let anchor = PendingAnchor {
                            href: href.to_owned(),
                            title: find_attr(&attrs, "title").unwrap_or("").to_owned(),
                            aria_label: find_attr(&attrs, "aria-label").unwrap_or("").to_owned(),
                            data_track: find_attr(&attrs, "data-track-action")
                                .unwrap_or("")
                                .to_owned(),
                            mime_type: find_attr(&attrs, "type").unwrap_or("").to_owned(),
                            has_download: has_attr(&attrs, "download"),
                            text: String::new(),
                        };
                        if self_closing {
                            state.finish_anchor(anchor);
                        } else {
                            pending_anchor = Some(anchor);
                        }
                    }
                } else if tag_name.eq_ignore_ascii_case("iframe")
                    || tag_name.eq_ignore_ascii_case("embed")
                    || tag_name.eq_ignore_ascii_case("object")
                {
                    state.handle_embedded(tag_name, &attrs);
                } else if tag_name.eq_ignore_ascii_case("img")
                    && let Some(ref mut a) = pending_anchor
                    && let Some(alt) = find_attr(&attrs, "alt")
                    && !alt.trim().is_empty()
                {
                    if !a.text.is_empty() && !a.text.ends_with(char::is_whitespace) {
                        push_capped(&mut a.text, " ", MAX_ANCHOR_TEXT_BYTES);
                    }
                    push_capped(&mut a.text, alt, MAX_ANCHOR_TEXT_BYTES);
                } else if let Some(ref mut a) = pending_anchor
                    && !is_inline_formatting_tag(tag_name)
                    && !a.text.is_empty()
                    && !a.text.ends_with(char::is_whitespace)
                {
                    push_capped(&mut a.text, " ", MAX_ANCHOR_TEXT_BYTES);
                }
            }

            i = after_open;
            continue;
        }

        // Literal `<` not starting a tag (e.g., `x < 5` in prose).
        if svg_depth == 0 {
            if in_title && !title_captured {
                push_capped(&mut title_buf, "<", MAX_TITLE_BYTES);
            }
            if let Some(ref mut a) = pending_anchor {
                push_capped(&mut a.text, "<", MAX_ANCHOR_TEXT_BYTES);
            }
        }
        i += 1;
    }

    if let Some(a) = pending_anchor.take() {
        state.finish_anchor(a);
    }

    state.into_result()
}

/// Coarse JSON helper wrapping [`extract_pdf_candidates`] for N-API / Wasm boundaries.
pub fn extract_pdf_candidates_json(html: &str, base_url: &str) -> String {
    serde_json::to_string(&extract_pdf_candidates(html, base_url)).unwrap_or_else(|_| {
        r#"{"candidates":[],"rejected":[],"fulltext_html_urls":[],"meta":{}}"#.to_owned()
    })
}

// ============================================================================
// Fast PDF Magic-Byte & HTML Paywall / Login / Challenge Sniffer
// ============================================================================

fn extract_pdf_version(bytes: &[u8], magic_pos: usize) -> Option<String> {
    let v_start = magic_pos + PDF_MAGIC.len();
    if v_start + 3 <= bytes.len()
        && bytes[v_start].is_ascii_digit()
        && bytes[v_start + 1] == b'.'
        && bytes[v_start + 2].is_ascii_digit()
    {
        std::str::from_utf8(&bytes[v_start..v_start + 3])
            .ok()
            .map(str::to_owned)
    } else {
        None
    }
}

fn strip_utf8_bom_and_ws(bytes: &[u8]) -> &[u8] {
    let mut b = bytes;
    if b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        b = &b[3..];
    }
    while let Some(&first) = b.first() {
        if first.is_ascii_whitespace() {
            b = &b[1..];
        } else {
            break;
        }
    }
    b
}

fn starts_with_ignore_ascii_case(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn looks_like_html_bytes(bytes: &[u8]) -> bool {
    let b = strip_utf8_bom_and_ws(bytes);
    if !b.starts_with(b"<") {
        return false;
    }
    const HTML_PREFIXES: &[&[u8]] = &[
        b"<!doctype",
        b"<html",
        b"<head",
        b"<title",
        b"<meta",
        b"<body",
        b"<script",
        b"<div",
        b"<form",
        b"<frameset",
        b"<iframe",
        b"<!--",
    ];
    if HTML_PREFIXES
        .iter()
        .any(|p| starts_with_ignore_ascii_case(b, p))
    {
        return true;
    }
    if starts_with_ignore_ascii_case(b, b"<?xml") {
        let head_len = b.len().min(1024);
        let head_str = String::from_utf8_lossy(&b[..head_len]).to_ascii_lowercase();
        return head_str.contains("<html") || head_str.contains("xhtml");
    }
    false
}

fn looks_like_html_document_prefix(prefix: &[u8]) -> bool {
    let b = strip_utf8_bom_and_ws(prefix);
    starts_with_ignore_ascii_case(b, b"<!doctype")
        || starts_with_ignore_ascii_case(b, b"<html")
}

fn is_html_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let core = ct.split(';').next().unwrap_or("").trim();
    core.eq_ignore_ascii_case("text/html") || core.eq_ignore_ascii_case("application/xhtml+xml")
}

fn is_pdf_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let core = ct.split(';').next().unwrap_or("").trim();
    core.eq_ignore_ascii_case("application/pdf") || core.eq_ignore_ascii_case("application/x-pdf")
}

/// Fast single-pass extraction of `<title>`, presence of password `<input>`, and scholarly meta hints
/// from an HTML prefix without building a DOM tree.
fn scan_html_sniff_hints(html: &str) -> (Option<String>, bool, bool) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut title: Option<String> = None;
    let mut has_password_input = false;
    let mut has_citation_meta = false;
    let mut attrs: Vec<(&str, &str)> = Vec::with_capacity(8);

    while i < len {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        i += rel;
        if i + 1 >= len {
            break;
        }
        if bytes[i..].starts_with(b"<!--") {
            match find_subslice(&bytes[i + 4..], b"-->") {
                Some(r) => {
                    i = i + 4 + r + 3;
                    continue;
                }
                None => break,
            }
        }
        if !bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            continue;
        }

        let name_start = i + 1;
        let mut name_end = name_start;
        while name_end < len
            && (bytes[name_end].is_ascii_alphanumeric()
                || matches!(bytes[name_end], b'-' | b':' | b'_'))
        {
            name_end += 1;
        }
        let tag_name = &html[name_start..name_end];

        if tag_name.eq_ignore_ascii_case("script") || tag_name.eq_ignore_ascii_case("style") {
            let (after_open, self_closing) = scan_tag_attrs(html, name_end, None);
            if self_closing {
                i = after_open;
            } else {
                let lower = tag_name.to_ascii_lowercase();
                i = skip_raw_text_element(html, after_open, &lower);
            }
            continue;
        }

        if tag_name.eq_ignore_ascii_case("title") && title.is_none() {
            let (after_open, self_closing) = scan_tag_attrs(html, name_end, None);
            if !self_closing {
                let close_end = skip_raw_text_element(html, after_open, "title");
                let text_end = bytes[after_open..close_end]
                    .iter()
                    .position(|&b| b == b'<')
                    .map_or(close_end, |r| after_open + r);
                let mut raw = String::new();
                push_capped(&mut raw, &html[after_open..text_end], MAX_TITLE_BYTES);
                let clean = collapse_whitespace(&decode_html_entities(&raw));
                if !clean.is_empty() {
                    title = Some(clean);
                }
                i = close_end;
                continue;
            }
            i = after_open;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("input") {
            let (after_open, _) = scan_tag_attrs(html, name_end, Some(&mut attrs));
            if let Some(ty) = find_attr(&attrs, "type")
                && ty.trim().eq_ignore_ascii_case("password")
            {
                has_password_input = true;
            }
            i = after_open;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("meta") {
            let (after_open, _) = scan_tag_attrs(html, name_end, Some(&mut attrs));
            if let Some(name) = find_attr(&attrs, "name") {
                let n = name.trim();
                if n.eq_ignore_ascii_case("citation_pdf_url")
                    || n.eq_ignore_ascii_case("citation_title")
                    || n.eq_ignore_ascii_case("citation_doi")
                {
                    has_citation_meta = true;
                }
            }
            i = after_open;
            continue;
        }

        let (after_open, _) = scan_tag_attrs(html, name_end, None);
        i = after_open;
    }

    (title, has_password_input, has_citation_meta)
}

/// Fast PDF magic-byte and HTML challenge / login / paywall sniffer.
///
/// - Detects `%PDF-` magic anywhere within the first [`PDF_MAGIC_SCAN_LIMIT`] (1024) bytes.
/// - Detects Cloudflare / bot-challenge, Shibboleth / SAML, EZproxy, generic login, and
///   publisher paywall HTML responses cleanly.
pub fn sniff_pdf_or_html(bytes: &[u8], content_type: Option<&str>) -> SniffResult {
    if bytes.is_empty() {
        return SniffResult {
            kind: SniffKind::Empty,
            is_pdf: false,
            is_html: false,
            pdf_offset: None,
            pdf_version: None,
            gate: None,
            title: None,
            signals: vec!["empty_body".to_owned()],
        };
    }

    // 1. `%PDF-` magic, only at the start of the body (after an optional BOM / whitespace).
    //    A `%PDF-` buried in the first KiB of arbitrary bytes is not accepted as a PDF.
    let magic_window = &bytes[..bytes.len().min(PDF_MAGIC_SCAN_LIMIT)];
    let magic_start = strip_utf8_bom_and_ws(magic_window);
    if magic_start.starts_with(PDF_MAGIC) {
        let offset = magic_window.len() - magic_start.len();
        let version = extract_pdf_version(bytes, offset);
        let mut signals = vec!["magic:%PDF-".to_owned()];
        if offset > 0 {
            signals.push(format!("pdf_offset:{offset}"));
        }
        if is_pdf_content_type(content_type) {
            signals.push("content_type:application/pdf".to_owned());
        }
        return SniffResult {
            kind: SniffKind::Pdf,
            is_pdf: true,
            is_html: false,
            pdf_offset: Some(offset),
            pdf_version: version,
            gate: None,
            title: None,
            signals,
        };
    }

    // 2. Check if this looks like an HTML document.
    let ct_html = is_html_content_type(content_type);
    let body_html = looks_like_html_bytes(bytes);
    if !ct_html && !body_html {
        let mut signals = Vec::new();
        if is_pdf_content_type(content_type) {
            signals.push("content_type:pdf_missing_magic".to_owned());
        } else if let Some(ct) = content_type {
            let core = ct.split(';').next().unwrap_or("").trim();
            if !core.is_empty() {
                signals.push(format!("content_type:{}", core.to_ascii_lowercase()));
            }
        }
        return SniffResult {
            kind: SniffKind::Other,
            is_pdf: false,
            is_html: false,
            pdf_offset: None,
            pdf_version: None,
            gate: None,
            title: None,
            signals,
        };
    }

    // 3. Classify HTML prefix (bounded to 64 KiB).
    let scan_slice = &bytes[..bytes.len().min(SNIFF_HTML_SCAN_LIMIT)];
    let html_cow = String::from_utf8_lossy(scan_slice);
    let html_str: &str = html_cow.as_ref();
    let (title, has_password_input, has_citation_meta) = scan_html_sniff_hints(html_str);
    let lower = html_str.to_ascii_lowercase();
    let title_lower = title.as_deref().unwrap_or("").to_ascii_lowercase();

    let mut signals = Vec::new();
    if is_pdf_content_type(content_type) {
        signals.push("content_type:pdf_but_html_body".to_owned());
    }

    // 3a. Cloudflare / WAF bot challenge
    let cf_hard = lower.contains("_cf_chl_opt")
        || lower.contains("cf_chl_opt")
        || lower.contains("cdn-cgi/challenge-platform")
        || lower.contains("cf-browser-verification")
        || lower.contains("cf-challenge-running")
        || lower.contains("cf-turnstile")
        || lower.contains("challenges.cloudflare.com")
        || title_lower.contains("attention required! | cloudflare")
        || lower.contains("ddos protection by cloudflare");
    let cf_moment = (title_lower.contains("just a moment") || title_lower.contains("attention required"))
        && (lower.contains("cloudflare")
            || lower.contains("cf-ray")
            || lower.contains("enable javascript and cookies")
            || lower.contains("checking your browser"));
    if cf_hard || cf_moment {
        if cf_hard {
            signals.push("cloudflare:challenge_marker".to_owned());
        }
        if cf_moment {
            signals.push("cloudflare:just_a_moment".to_owned());
        }
        return SniffResult {
            kind: SniffKind::Challenge,
            is_pdf: false,
            is_html: true,
            pdf_offset: None,
            pdf_version: None,
            gate: Some(GateKind::Cloudflare),
            title,
            signals,
        };
    }

    let other_bot_challenge = lower.contains("px-captcha")
        || lower.contains("geo.captcha-delivery.com")
        || lower.contains("datadome")
        || (lower.contains("incapsula") && lower.contains("incident_id"))
        || (lower.contains("verify you are human")
            && (lower.contains("captcha") || lower.contains("turnstile") || lower.contains("challenge")));
    if other_bot_challenge {
        signals.push("bot_challenge:captcha".to_owned());
        return SniffResult {
            kind: SniffKind::Challenge,
            is_pdf: false,
            is_html: true,
            pdf_offset: None,
            pdf_version: None,
            gate: Some(GateKind::BotChallenge),
            title,
            signals,
        };
    }

    // 3b. EZproxy login / session page
    let ezproxy_marker = lower.contains("ezproxy")
        && (has_password_input
            || lower.contains("login")
            || lower.contains("qurl=")
            || lower.contains("sign in")
            || lower.contains("log in")
            || lower.contains("authenticate")
            || lower.contains("/connect?session=")
            || lower.contains("oclc"));
    let ezproxy_qurl = lower.contains("login?qurl=")
        || (has_password_input && lower.contains("name=\"qurl\""))
        || (has_password_input && lower.contains("name='qurl'"));
    if ezproxy_marker || ezproxy_qurl {
        signals.push("ezproxy:login".to_owned());
        if has_password_input {
            signals.push("form:password".to_owned());
        }
        return SniffResult {
            kind: SniffKind::Login,
            is_pdf: false,
            is_html: true,
            pdf_offset: None,
            pdf_version: None,
            gate: Some(GateKind::Ezproxy),
            title,
            signals,
        };
    }

    // 3c. Shibboleth / SAML / OpenAthens SSO login page
    let shibboleth_marker = lower.contains("shibboleth")
        || lower.contains("/idp/profile/saml2")
        || lower.contains("samlrequest")
        || lower.contains("samlresponse")
        || lower.contains("shibboleth.sso")
        || lower.contains("urn:oasis:names:tc:saml")
        || (lower.contains("j_username") && lower.contains("j_password"))
        || (lower.contains("openathens")
            && (has_password_input
                || title_lower.contains("openathens")
                || title_lower.contains("sign in")
                || lower.contains("idp")))
        || (lower.contains("idpselect") && lower.contains("institution"));
    if shibboleth_marker {
        signals.push("shibboleth:sso".to_owned());
        if has_password_input {
            signals.push("form:password".to_owned());
        }
        return SniffResult {
            kind: SniffKind::Login,
            is_pdf: false,
            is_html: true,
            pdf_offset: None,
            pdf_version: None,
            gate: Some(GateKind::Shibboleth),
            title,
            signals,
        };
    }

    // 3d. Generic login / sign-in page
    let login_title = title_lower.contains("sign in")
        || title_lower.contains("log in")
        || title_lower.contains("login")
        || title_lower.contains("single sign-on")
        || title_lower.contains("central authentication")
        || title_lower.contains("institutional access")
        || title_lower.contains("webauth");
    let login_context = login_title
        || lower.contains("sign in")
        || lower.contains("log in")
        || lower.contains("login")
        || lower.contains("username")
        || lower.contains("authenticate")
        || lower.contains("single sign-on")
        || lower.contains("duo security");
    if !has_citation_meta && ((has_password_input && login_context) || login_title) {
        if has_password_input {
            signals.push("form:password".to_owned());
        }
        if login_title {
            signals.push("title:login".to_owned());
        }
        return SniffResult {
            kind: SniffKind::Login,
            is_pdf: false,
            is_html: true,
            pdf_offset: None,
            pdf_version: None,
            gate: Some(GateKind::Login),
            title,
            signals,
        };
    }

    // 3e. Paywall / subscription / not-entitled page
    const PAYWALL_PHRASES: &[(&str, &str)] = &[
        ("purchase pdf", "paywall:purchase_pdf"),
        ("buy this article", "paywall:buy_article"),
        ("buy article", "paywall:buy_article"),
        ("purchase this article", "paywall:purchase_article"),
        ("rent this article", "paywall:rent_article"),
        ("rent or buy", "paywall:rent_or_buy"),
        ("purchase access", "paywall:purchase_access"),
        ("purchase instant access", "paywall:purchase_access"),
        ("subscribe to read", "paywall:subscribe_to_read"),
        ("subscription required", "paywall:subscription_required"),
        ("institutional subscription required", "paywall:subscription_required"),
        ("you do not have access", "paywall:no_access"),
        ("you don't have access", "paywall:no_access"),
        ("do not have access to this", "paywall:no_access"),
        ("full access requires", "paywall:full_access_requires"),
        ("access denied", "paywall:access_denied"),
        ("article purchase", "paywall:article_purchase"),
        ("get full access", "paywall:get_full_access"),
        ("sign in to download", "paywall:signin_to_download"),
        ("log in to download", "paywall:login_to_download"),
        ("login to view full text", "paywall:login_to_view"),
        ("sign in to continue reading", "paywall:signin_to_continue"),
        ("behind a paywall", "paywall:explicit"),
    ];

    for &(phrase, sig) in PAYWALL_PHRASES {
        if lower.contains(phrase) {
            signals.push(sig.to_owned());
        }
    }

    let compound_paywall = (lower.contains("get access")
        || lower.contains("access through your institution")
        || lower.contains("check access"))
        && (lower.contains("buy or subscribe")
            || lower.contains("subscribe")
            || lower.contains("purchase")
            || lower.contains("access options")
            || lower.contains("institutional login"));
    if compound_paywall {
        signals.push("paywall:access_gate".to_owned());
    }

    // An article page that advertises citation meta (e.g. `citation_pdf_url`) is a landing
    // page with a PDF link, not a gate, even if it shows "buy / subscribe" prompts.
    if !has_citation_meta
        && signals.iter().any(|s| s.starts_with("paywall:"))
    {
        return SniffResult {
            kind: SniffKind::Paywall,
            is_pdf: false,
            is_html: true,
            pdf_offset: None,
            pdf_version: None,
            gate: Some(GateKind::Paywall),
            title,
            signals,
        };
    }

    // 3f. Regular HTML document
    signals.push("html".to_owned());
    SniffResult {
        kind: SniffKind::Html,
        is_pdf: false,
        is_html: true,
        pdf_offset: None,
        pdf_version: None,
        gate: None,
        title,
        signals,
    }
}

/// Coarse JSON helper wrapping [`sniff_pdf_or_html`] for N-API / Wasm boundaries.
pub fn sniff_response_json(bytes: &[u8], content_type: Option<&str>) -> String {
    serde_json::to_string(&sniff_pdf_or_html(bytes, content_type)).unwrap_or_else(|_| {
        r#"{"kind":"other","is_pdf":false,"is_html":false,"signals":[]}"#.to_owned()
    })
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nature_landing_page_extracts_meta_doi_and_rejects_supplementary() {
        let html = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <title>Quantum error correction below threshold | Nature</title>
  <meta name="citation_title" content="Quantum error correction below threshold" />
  <meta name="citation_pdf_url" content="https://www.nature.com/articles/s41586-024-08449-y.pdf" />
  <meta name="citation_fulltext_html_url" content="https://www.nature.com/articles/s41586-024-08449-y" />
  <meta name="prism.url" content="https://www.nature.com/articles/s41586-024-08449-y" />
  <meta name="DC.identifier" content="doi:10.1038/s41586-024-08449-y" />
  <meta name="DC.identifier" content="urn:issn:0028-0836" />
</head>
<body>
  <a data-track-action="download pdf" href="/articles/s41586-024-08449-y.pdf">
    <svg><title>PDF icon</title></svg>
    <span>Download PDF</span>
  </a>
  <a href="https://static-content.springer.com/esm/art%3A10.1038%2Fs41586-024-08449-y/MediaObjects/41586_2024_8449_MOESM1_ESM.pdf">
    Supplementary Information
  </a>
  <a href="/articles/s41586-024-08449-y_cover.pdf">Front Cover PDF</a>
  <a href="/articles/s41586-024-08449-y_erratum.pdf">Author Correction / Erratum</a>
  <a href="/articles/s41586-024-08449-y_SI.pdf">Download SI</a>
</body>
</html>"#;

        let res = extract_pdf_candidates(
            html,
            "https://www.nature.com/articles/s41586-024-08449-y",
        );
        assert_eq!(res.doi.as_deref(), Some("10.1038/s41586-024-08449-y"));
        assert_eq!(
            res.meta.prism_url.as_deref(),
            Some("https://www.nature.com/articles/s41586-024-08449-y")
        );
        assert_eq!(
            res.fulltext_html_urls,
            vec!["https://www.nature.com/articles/s41586-024-08449-y"]
        );
        assert_eq!(res.candidates.len(), 1);
        assert_eq!(
            res.candidates[0].url,
            "https://www.nature.com/articles/s41586-024-08449-y.pdf"
        );
        assert_eq!(res.candidates[0].source, CandidateSource::CitationPdfUrl);
        assert_eq!(res.candidates[0].label.as_deref(), Some("Download PDF"));
        assert!(res.candidates[0].score >= 105);

        // Supplementary, cover, erratum, and SI PDFs are demoted into `rejected`.
        assert_eq!(res.rejected.len(), 4);
        assert!(
            res.rejected
                .iter()
                .all(|c| c.signals.iter().any(|s| s.starts_with("rejected:")))
        );
    }

    #[test]
    fn elsevier_sciencedirect_pdfft_ranks_above_mmc_supplementary() {
        let html = r#"<html><head>
  <meta name="citation_doi" content="10.1016/j.cell.2024.01.001">
</head><body>
  <a href="/science/article/pii/S0092867424000011/pdfft?md5=abc&amp;pid=1-s2.0-S0092867424000011-main.pdf#page=1">
    View PDF
  </a>
  <a href="https://ars.els-cdn.com/content/image/1-s2.0-S0092867424000011-mmc1.pdf">
    Download Acrobat PDF file (1MB)
  </a>
</body></html>"#;

        let res = extract_pdf_candidates(
            html,
            "https://www.sciencedirect.com/science/article/pii/S0092867424000011",
        );
        assert_eq!(res.doi.as_deref(), Some("10.1016/j.cell.2024.01.001"));
        assert_eq!(res.candidates.len(), 1);
        assert_eq!(
            res.candidates[0].url,
            "https://www.sciencedirect.com/science/article/pii/S0092867424000011/pdfft?md5=abc&pid=1-s2.0-S0092867424000011-main.pdf"
        );
        assert_eq!(res.rejected.len(), 1);
        assert!(res.rejected[0].url.ends_with("-mmc1.pdf"));
    }

    #[test]
    fn springer_and_wiley_ranking_prefers_direct_pdf_over_epdf() {
        let springer_html = r#"<html><head>
  <meta content="https://link.springer.com/content/pdf/10.1007/s00134-023-07001-2.pdf" name="citation_pdf_url">
  <link rel="alternate" type="application/pdf" href="/content/pdf/10.1007/s00134-023-07001-2.pdf">
</head><body>
  <a href="/content/pdf/10.1007/s00134-023-07001-2.pdf">Download PDF</a>
</body></html>"#;
        let springer = extract_pdf_candidates(
            springer_html,
            "https://link.springer.com/article/10.1007/s00134-023-07001-2",
        );
        assert_eq!(springer.candidates.len(), 1);
        assert_eq!(
            springer.candidates[0].url,
            "https://link.springer.com/content/pdf/10.1007/s00134-023-07001-2.pdf"
        );
        assert_eq!(
            springer.candidates[0].source,
            CandidateSource::CitationPdfUrl
        );

        // Wiley page with both `/doi/epdf/` and `/doi/pdfdirect/`
        let wiley_html = r#"<html><body>
  <a href="/doi/epdf/10.1002/anie.202300001">PDF</a>
  <a href="/doi/pdfdirect/10.1002/anie.202300001?download=true">Full Text PDF</a>
</body></html>"#;
        let wiley = extract_pdf_candidates(
            wiley_html,
            "https://onlinelibrary.wiley.com/doi/10.1002/anie.202300001",
        );
        assert_eq!(wiley.candidates.len(), 2);
        assert_eq!(
            wiley.candidates[0].url,
            "https://onlinelibrary.wiley.com/doi/pdfdirect/10.1002/anie.202300001?download=true"
        );
        assert!(wiley.candidates[0].score > wiley.candidates[1].score);
    }

    #[test]
    fn ieee_arxiv_and_pmc_landing_pages() {
        // IEEE Xplore stamp wrapper with embedded iframe PDF
        let ieee_html = r#"<html><head>
  <meta name="citation_pdf_url" content="https://ieeexplore.ieee.org/stamp/stamp.jsp?tp=&amp;arnumber=9123456">
</head><body>
  <iframe src="//ieeexplore.ieee.org/ielx7/12/9000001/09123456.pdf?tp=&amp;arnumber=9123456"></iframe>
</body></html>"#;
        let ieee = extract_pdf_candidates(
            ieee_html,
            "https://ieeexplore.ieee.org/document/9123456",
        );
        assert_eq!(ieee.candidates.len(), 2);
        assert_eq!(
            ieee.candidates[0].url,
            "https://ieeexplore.ieee.org/stamp/stamp.jsp?tp=&arnumber=9123456"
        );
        assert_eq!(
            ieee.candidates[1].url,
            "https://ieeexplore.ieee.org/ielx7/12/9000001/09123456.pdf?tp=&arnumber=9123456"
        );
        assert_eq!(ieee.candidates[1].source, CandidateSource::Embedded);

        // arXiv abstract page
        let arxiv_html = r#"<html><head>
  <meta name="citation_pdf_url" content="https://arxiv.org/pdf/2301.00001">
</head><body>
  <a href="/pdf/2301.00001">View PDF</a>
  <a href="/src/2301.00001">Download Source</a>
</body></html>"#;
        let arxiv = extract_pdf_candidates(arxiv_html, "https://arxiv.org/abs/2301.00001");
        assert_eq!(arxiv.candidates.len(), 1);
        assert_eq!(arxiv.candidates[0].url, "https://arxiv.org/pdf/2301.00001");

        // PMC article page with relative `pdf/main.pdf` and `<link rel="alternate">`
        let pmc_html = r#"<html><head>
  <link rel="alternate nofollow" type="application/pdf; charset=binary" href="/articles/PMC10000001/pdf/main.pdf">
</head><body>
  <a href="pdf/main.pdf#view=FitH">Full Text PDF</a>
</body></html>"#;
        let pmc = extract_pdf_candidates(
            pmc_html,
            "https://pmc.ncbi.nlm.nih.gov/articles/PMC10000001/",
        );
        assert_eq!(pmc.candidates.len(), 1);
        assert_eq!(
            pmc.candidates[0].url,
            "https://pmc.ncbi.nlm.nih.gov/articles/PMC10000001/pdf/main.pdf"
        );
        assert_eq!(
            pmc.candidates[0].source,
            CandidateSource::LinkAlternatePdf
        );
    }

    #[test]
    fn repository_meta_tags_eprints_wkhealth_bepress_and_comments_ignored() {
        let html = r#"<html><head>
  <!-- <meta name="citation_pdf_url" content="https://evil.example/commented.pdf"> -->
  <script>var s = '<a href="/fake.pdf">Download PDF</a>';</script>
  <meta name="eprints.document_url" content="https://eprints.uni.edu/42/1/paper.pdf">
  <meta name="wkhealth_pdf_url" content="/fulltext/2025/article.pdf?download=1&amp;lang=en">
  <meta name="bepress_citation_pdf_url" content="https://digitalcommons.uni.edu/cgi/viewcontent.cgi?article=1001&amp;context=etd">
  <meta name="DC.identifier" scheme="DOI" content="10.5555/repo.2025.42">
</head><body></body></html>"#;

        let res = extract_pdf_candidates(html, "https://journals.lww.com/nephrology/pages/default.aspx");
        assert_eq!(res.doi.as_deref(), Some("10.5555/repo.2025.42"));
        assert_eq!(
            res.meta.eprints_document_url.as_deref(),
            Some("https://eprints.uni.edu/42/1/paper.pdf")
        );
        assert_eq!(
            res.meta.wkhealth_pdf_url.as_deref(),
            Some("https://journals.lww.com/fulltext/2025/article.pdf?download=1&lang=en")
        );
        assert_eq!(
            res.meta.bepress_citation_pdf_url.as_deref(),
            Some("https://digitalcommons.uni.edu/cgi/viewcontent.cgi?article=1001&context=etd")
        );
        // Commented meta and script-embedded fake anchor must NOT be extracted.
        assert_eq!(res.candidates.len(), 3);
        assert!(!res.candidates.iter().any(|c| c.url.contains("commented.pdf")));
        assert!(!res.candidates.iter().any(|c| c.url.contains("fake.pdf")));
    }

    #[test]
    fn relative_url_resolution_and_entity_decoding() {
        let base = "https://journal.example.org/vol10/issue2/article.html";
        assert_eq!(
            resolve_candidate_url("//cdn.example.org/files/1.pdf#page=3", base).as_deref(),
            Some("https://cdn.example.org/files/1.pdf")
        );
        assert_eq!(
            resolve_candidate_url("/abs/path/paper.pdf?a=1&amp;b=2#top", base).as_deref(),
            Some("https://journal.example.org/abs/path/paper.pdf?a=1&b=2")
        );
        assert_eq!(
            resolve_candidate_url("rel/paper.pdf", base).as_deref(),
            Some("https://journal.example.org/vol10/issue2/rel/paper.pdf")
        );
        assert_eq!(
            resolve_candidate_url("../pdf/paper.pdf", base).as_deref(),
            Some("https://journal.example.org/vol10/pdf/paper.pdf")
        );
        assert_eq!(
            resolve_candidate_url("?download=1&#x26;format=pdf", base).as_deref(),
            Some("https://journal.example.org/vol10/issue2/article.html?download=1&format=pdf")
        );
        assert_eq!(resolve_candidate_url("#references", base), None);
        assert_eq!(resolve_candidate_url("javascript:void(0)", base), None);
        assert_eq!(resolve_candidate_url("mailto:a@b.org", base), None);

        assert_eq!(
            decode_html_entities("Download&nbsp;PDF &amp; &#x27;Full&#39; &lt;Text&gt; &unknown; a&b=1"),
            "Download PDF & 'Full' <Text> &unknown; a&b=1"
        );
    }

    #[test]
    fn si_word_boundary_does_not_reject_normal_words() {
        let html = r#"<html><body>
  <a href="/university/analysis/decision-paper.pdf">Download PDF - Single Site Analysis</a>
  <a href="/files/paper-si.pdf">Download SI (PDF)</a>
</body></html>"#;
        let res = extract_pdf_candidates(html, "https://example.edu/article/1");
        assert_eq!(res.candidates.len(), 1);
        assert_eq!(
            res.candidates[0].url,
            "https://example.edu/university/analysis/decision-paper.pdf"
        );
        assert_eq!(res.rejected.len(), 1);
        assert_eq!(res.rejected[0].url, "https://example.edu/files/paper-si.pdf");
    }

    #[test]
    fn sniff_pdf_magic_at_zero_and_with_leading_prefix() {
        let direct = sniff_pdf_or_html(b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n", Some("application/pdf"));
        assert_eq!(direct.kind, SniffKind::Pdf);
        assert!(direct.is_pdf);
        assert!(!direct.is_html);
        assert_eq!(direct.pdf_offset, Some(0));
        assert_eq!(direct.pdf_version.as_deref(), Some("1.7"));

        // Leading BOM + garbage prefix within 1024 bytes
        let mut prefixed = vec![0xEF, 0xBB, 0xBF];
        prefixed.extend_from_slice(&[b' '; 200]);
        prefixed.extend_from_slice(b"%PDF-2.0\n...");
        let res = sniff_pdf_or_html(&prefixed, None);
        assert_eq!(res.kind, SniffKind::Pdf);
        assert!(res.is_pdf);
        assert_eq!(res.pdf_offset, Some(203));
        assert_eq!(res.pdf_version.as_deref(), Some("2.0"));

        // Beyond 1024 bytes is NOT treated as PDF magic
        let mut too_late = vec![0u8; 1030];
        too_late.extend_from_slice(b"%PDF-1.4\n");
        let late = sniff_pdf_or_html(&too_late, Some("application/octet-stream"));
        assert_eq!(late.kind, SniffKind::Other);
        assert!(!late.is_pdf);

        // HTML page merely mentioning %PDF- in body is NOT misclassified as PDF
        let html_mention = b"<!DOCTYPE html><html><head><title>PDF Spec</title></head><body>Headers start with %PDF-1.7</body></html>";
        let mention = sniff_pdf_or_html(html_mention, Some("text/html"));
        assert_eq!(mention.kind, SniffKind::Html);
        assert!(!mention.is_pdf);
        assert!(mention.is_html);
    }

    #[test]
    fn sniff_detects_cloudflare_shibboleth_ezproxy_login_and_paywall() {
        // Cloudflare challenge
        let cf = br#"<!DOCTYPE html><html><head><title>Just a moment...</title></head>
        <body><div id="cf-browser-verification">Checking your browser before accessing...</div>
        <script>window._cf_chl_opt = { cType: 'managed' };</script></body></html>"#;
        let cf_res = sniff_pdf_or_html(cf, Some("text/html; charset=UTF-8"));
        assert_eq!(cf_res.kind, SniffKind::Challenge);
        assert_eq!(cf_res.gate, Some(GateKind::Cloudflare));
        assert_eq!(cf_res.title.as_deref(), Some("Just a moment..."));

        // Shibboleth IdP
        let shib = br#"<!DOCTYPE html><html><head><title>Web Login Service</title></head>
        <body><form action="/idp/profile/SAML2/Redirect/SSO?execution=e1s1" method="post">
        <input name="j_username" type="text"><input name="j_password" type="password">
        </form></body></html>"#;
        let shib_res = sniff_pdf_or_html(shib, Some("text/html"));
        assert_eq!(shib_res.kind, SniffKind::Login);
        assert_eq!(shib_res.gate, Some(GateKind::Shibboleth));

        // EZproxy login
        let ez = br#"<html><head><title>University Library EZproxy Login</title></head>
        <body><form action="/login" method="post">
        <input type="hidden" name="qurl" value="https://www.nature.com/articles/1">
        <input name="user" type="text"><input name="pass" type="password">
        </form></body></html>"#;
        let ez_res = sniff_pdf_or_html(ez, Some("text/html"));
        assert_eq!(ez_res.kind, SniffKind::Login);
        assert_eq!(ez_res.gate, Some(GateKind::Ezproxy));

        // Generic login
        let login = br#"<html><head><title>Sign In - Publisher</title></head>
        <body><form><input type="email"><input type="password"></form></body></html>"#;
        let login_res = sniff_pdf_or_html(login, Some("text/html"));
        assert_eq!(login_res.kind, SniffKind::Login);
        assert_eq!(login_res.gate, Some(GateKind::Login));

        // Paywall page (even when server mislabels content-type as application/pdf!)
        let paywall = br#"<!DOCTYPE html><html><head><title>Article Access</title></head>
        <body><h1>Get Access</h1><p>You do not have access to this article. Purchase PDF for $39.95.</p></body></html>"#;
        let pw_res = sniff_pdf_or_html(paywall, Some("application/pdf"));
        assert_eq!(pw_res.kind, SniffKind::Paywall);
        assert_eq!(pw_res.gate, Some(GateKind::Paywall));
        assert!(pw_res.is_html);
        assert!(!pw_res.is_pdf);

        // Plain open-access landing HTML page (with top-nav "Sign in" link, no password form)
        let oa = br#"<!DOCTYPE html><html><head><title>Attention Is All You Need</title>
        <meta name="citation_pdf_url" content="https://arxiv.org/pdf/1706.03762"></head>
        <body><nav><a href="/login">Sign in</a></nav><main>Open access abstract.</main></body></html>"#;
        let oa_res = sniff_pdf_or_html(oa, Some("text/html"));
        assert_eq!(oa_res.kind, SniffKind::Html);
        assert_eq!(oa_res.gate, None);
        assert!(oa_res.is_html);
    }

    #[test]
    fn json_helpers_roundtrip_cleanly() {
        let html = r#"<meta name="citation_pdf_url" content="/paper.pdf"><meta name="DC.identifier" content="10.1000/test">"#;
        let cand_json = extract_pdf_candidates_json(html, "https://example.org/art/1");
        let parsed: ScrapeResult = serde_json::from_str(&cand_json).unwrap();
        assert_eq!(parsed.candidates.len(), 1);
        assert_eq!(parsed.candidates[0].url, "https://example.org/paper.pdf");
        assert_eq!(parsed.doi.as_deref(), Some("10.1000/test"));

        let sniff_json = sniff_response_json(b"%PDF-1.5\n...", Some("application/pdf"));
        let sniffed: SniffResult = serde_json::from_str(&sniff_json).unwrap();
        assert_eq!(sniffed.kind, SniffKind::Pdf);
        assert_eq!(sniffed.pdf_version.as_deref(), Some("1.5"));

        let empty_json = sniff_response_json(b"", None);
        let empty: SniffResult = serde_json::from_str(&empty_json).unwrap();
        assert_eq!(empty.kind, SniffKind::Empty);
    }

    #[test]
    fn fuzz_malformed_html_and_utf8_boundaries_never_panic() {
        let cases = [
            "",
            "<",
            "<!-- unclosed comment",
            "<![CDATA[ unclosed",
            "<meta name=\"citation_pdf_url\" content=\"unterminated",
            "<a href=\"/a.pdf\">🦀 Café 日本語 <b>Download</b>",
            "<a href=/paper.pdf>PDF</a><a href=",
            "<script>var x = '<<<>>>';",
            "x < 5 && y > 3",
            "<base href=\"https://cdn.example.org/dir/\"><a href=\"doc.pdf\">View PDF</a>",
        ];
        for case in cases {
            let _ = extract_pdf_candidates(case, "https://example.org/page");
            let _ = sniff_pdf_or_html(case.as_bytes(), Some("text/html"));
        }
        // Verify `<base href>` resolution worked on the last case
        let base_res = extract_pdf_candidates(cases[9], "https://example.org/page");
        assert_eq!(base_res.candidates.len(), 1);
        assert_eq!(base_res.candidates[0].url, "https://cdn.example.org/dir/doc.pdf");
    }

    #[test]
    fn url_rejection_uses_token_boundaries() {
        assert_eq!(detect_rejection_reason("download pdf", "https://x.org/pdf/supply-chain.pdf"), None);
        assert_eq!(detect_rejection_reason("download pdf", "https://x.org/coverage-report.pdf"), None);
        assert_eq!(
            detect_rejection_reason("download", "https://x.org/a/41586_2020_moesm1_esm.pdf"),
            Some("supplementary")
        );
        assert_eq!(detect_rejection_reason("download", "https://x.org/a_suppl1.pdf"), Some("supplementary"));
        assert_eq!(detect_rejection_reason("download", "https://x.org/a/cover.pdf"), Some("cover"));
        assert_eq!(detect_rejection_reason("download", "https://x.org/a-peer-review.pdf"), Some("non_article"));
    }

    #[test]
    fn non_pdf_link_text_with_crisis_is_not_ris() {
        let html = r#"<a href="/download/crisis-data">crisis data</a><a href="/download/9">Download RIS</a>"#;
        let res = extract_pdf_candidates(html, "https://example.org/page");
        let all: Vec<&str> = res.candidates.iter().chain(res.rejected.iter()).map(|c| c.url.as_str()).collect();
        assert!(all.iter().any(|u| u.ends_with("/crisis-data")), "{all:?}");
        assert!(!all.iter().any(|u| u.ends_with("/download/9")), "{all:?}");
    }

    #[test]
    fn pdf_magic_must_be_at_start_and_citation_meta_beats_paywall() {
        let mut buried = vec![0u8; 100];
        buried.extend_from_slice(b"%PDF-1.4 hidden in binary junk");
        let r = sniff_pdf_or_html(&buried, Some("application/octet-stream"));
        assert!(!r.is_pdf);
        let r = sniff_pdf_or_html(b"\xEF\xBB\xBF \n%PDF-1.7\n", None);
        assert!(r.is_pdf);

        let html = r#"<html><head><title>Article</title>
<meta name="citation_title" content="T"><meta name="citation_pdf_url" content="https://example.org/a.pdf">
</head><body>Buy this article. Subscribe to read.</body></html>"#;
        let r = sniff_pdf_or_html(html.as_bytes(), Some("text/html"));
        assert_eq!(r.gate, None);
        assert_eq!(r.kind, SniffKind::Html);
    }

    #[test]
    fn private_host_candidates_are_dropped_and_counts_capped() {
        let html = r#"<meta name="citation_pdf_url" content="http://127.0.0.1:8080/a.pdf">
<a href="http://192.168.1.5/b.pdf">PDF</a><a href="http://intranet/c.pdf">PDF</a>
<a href="http://169.254.169.254/d.pdf">PDF</a><a href="https://example.org/ok.pdf">PDF</a>"#;
        let res = extract_pdf_candidates(html, "https://example.org/page");
        let urls: Vec<&str> = res.candidates.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(urls, vec!["https://example.org/ok.pdf"]);

        let mut many = String::new();
        for i in 0..500 {
            many.push_str(&format!("<a href=\"https://example.org/p{i}.pdf\">PDF</a>"));
        }
        let res = extract_pdf_candidates(&many, "https://example.org/page");
        assert_eq!(res.candidates.len(), MAX_CANDIDATES);
    }
}
