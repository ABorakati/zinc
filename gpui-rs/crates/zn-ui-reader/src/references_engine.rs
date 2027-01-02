//! Pure-Rust References, Cited-By, and Figures/Tables extraction & library-matching engine.

use std::collections::{HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
use anyhow::{Result, bail};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use ureq::Agent;
#[cfg(not(target_arch = "wasm32"))]
use ureq::http::{Method, Request as HttpCrateRequest};
use zn_connector::references::ids::{item_doi, normalize_doi, normalize_title, word_overlap};
use zn_connector::references::parse::{parse_entry, split_entries};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::references::sources::{
    RefCore, USER_AGENT, crossref_ref_to_core, oa_work_to_ref, short_oa_id,
};
use zn_db::db::items::ItemSummary;
use zn_ui_theme::bidi::safe_truncate_chars;

use crate::pdf_engine::{NormalizedRect, PdfDocumentData, TextWord};

#[cfg(not(target_arch = "wasm32"))]
const OPENALEX_API: &str = "https://api.openalex.org";
#[cfg(not(target_arch = "wasm32"))]
const CROSSREF_API: &str = "https://api.crossref.org";
#[cfg(not(target_arch = "wasm32"))]
const OA_SELECT: &str =
    "id,doi,title,authorships,publication_year,primary_location,open_access,cited_by_count";
#[cfg(not(target_arch = "wasm32"))]
const MAX_HTTP_BODY_BYTES: u64 = 4 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_EXTRACTED_REFS: usize = 200;

/// A bibliographic reference extracted from the PDF or fetched online (Crossref / OpenAlex).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedReference {
    /// 1-based display index (`[1]`, `[2]`, ...).
    pub index: usize,
    pub raw: String,
    pub title: String,
    pub authors: Vec<String>,
    pub year: Option<String>,
    pub venue: Option<String>,
    pub doi: Option<String>,
    pub url: Option<String>,
    /// 0-based page index where this reference appears in the PDF bibliography.
    pub page_index: Option<usize>,
    /// Normalized top-left bounding box of the entry on `page_index`.
    pub rect: Option<NormalizedRect>,
    /// Matched item key in the user's Zinc library, if present.
    pub in_library_key: Option<String>,
    /// Origin of this entry: `"pdf"`, `"crossref"`, or `"openalex"`.
    pub source: String,
}

/// A scholarly work that cites the currently open document.
#[derive(Debug, Clone, PartialEq)]
pub struct CitedByEntry {
    pub title: String,
    pub authors: Vec<String>,
    pub year: Option<String>,
    pub venue: Option<String>,
    pub doi: Option<String>,
    pub citation_count: Option<u64>,
    pub in_library_key: Option<String>,
}

/// A figure or table caption detected inside the PDF.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedFigure {
    /// Display label such as `"Figure 1"` or `"Table 1"`.
    pub id: String,
    /// `"figure"` or `"table"`.
    pub kind: String,
    pub number: usize,
    pub caption: String,
    pub page_index: usize,
    pub rect: NormalizedRect,
}

/// Aggregated structural analysis for the Reader right-hand Inspector panel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReaderDocumentAnalysis {
    pub references: Vec<ExtractedReference>,
    pub cited_by: Vec<CitedByEntry>,
    pub figures: Vec<ExtractedFigure>,
}

// ------------------------------------------------------------------------------------------------
// Internal page-line representation
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PageLine {
    page_index: usize,
    text: String,
    rect: Option<NormalizedRect>,
    word_count: usize,
    max_word_gap: f32,
}

fn collect_document_lines(doc: &PdfDocumentData) -> Vec<PageLine> {
    let page_count = doc.page_words.len().max(doc.page_texts.len());
    let mut out = Vec::new();
    for page_index in 0..page_count {
        let words = doc.words(page_index);
        if !words.is_empty() {
            out.extend(words_to_page_lines(page_index, words));
        } else if let Some(text) = doc.page_texts.get(page_index) {
            for raw_line in text.lines() {
                let trimmed = raw_line.trim();
                if !trimmed.is_empty() {
                    out.push(PageLine {
                        page_index,
                        text: trimmed.to_owned(),
                        rect: None,
                        word_count: trimmed.split_whitespace().count(),
                        max_word_gap: 0.0,
                    });
                }
            }
        }
    }
    out
}

fn words_to_page_lines(page_index: usize, words: &[TextWord]) -> Vec<PageLine> {
    let mut lines: Vec<PageLine> = Vec::new();
    let mut cur_line_id: Option<u32> = None;
    let mut cur_text = String::new();
    let mut cur_spans: Vec<(f32, f32)> = Vec::new();
    let mut x0 = f32::MAX;
    let mut y0 = f32::MAX;
    let mut x1 = f32::MIN;
    let mut y1 = f32::MIN;

    let flush = |lines: &mut Vec<PageLine>,
                 cur_text: &mut String,
                 cur_spans: &mut Vec<(f32, f32)>,
                 x0: &mut f32,
                 y0: &mut f32,
                 x1: &mut f32,
                 y1: &mut f32| {
        let trimmed = cur_text.trim();
        if !trimmed.is_empty() && *x0 <= *x1 && *y0 <= *y1 {
            cur_spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let max_word_gap = cur_spans
                .windows(2)
                .map(|w| (w[1].0 - w[0].1).max(0.0))
                .fold(0.0f32, f32::max);
            lines.push(PageLine {
                page_index,
                text: trimmed.to_owned(),
                rect: Some(NormalizedRect {
                    x: x0.clamp(0.0, 1.0),
                    y: y0.clamp(0.0, 1.0),
                    w: (*x1 - *x0).clamp(0.004, 1.0),
                    h: (*y1 - *y0).clamp(0.006, 1.0),
                }),
                word_count: cur_spans.len(),
                max_word_gap,
            });
        }
        cur_text.clear();
        cur_spans.clear();
        *x0 = f32::MAX;
        *y0 = f32::MAX;
        *x1 = f32::MIN;
        *y1 = f32::MIN;
    };

    for w in words {
        if cur_line_id != Some(w.line) {
            flush(
                &mut lines,
                &mut cur_text,
                &mut cur_spans,
                &mut x0,
                &mut y0,
                &mut x1,
                &mut y1,
            );
            cur_line_id = Some(w.line);
        }
        let token = w.text.trim();
        if token.is_empty() {
            continue;
        }
        crate::spacing::push_word(&mut cur_text, token);
        cur_spans.push((w.x, w.x + w.w));
        x0 = x0.min(w.x);
        y0 = y0.min(w.y);
        x1 = x1.max(w.x + w.w);
        y1 = y1.max(w.y + w.h);
    }
    flush(
        &mut lines,
        &mut cur_text,
        &mut cur_spans,
        &mut x0,
        &mut y0,
        &mut x1,
        &mut y1,
    );
    lines
}

fn union_rect(a: Option<NormalizedRect>, b: Option<NormalizedRect>) -> Option<NormalizedRect> {
    match (a, b) {
        (Some(ra), Some(rb)) => {
            let x0 = ra.x.min(rb.x);
            let y0 = ra.y.min(rb.y);
            let x1 = (ra.x + ra.w).max(rb.x + rb.w);
            let y1 = (ra.y + ra.h).max(rb.y + rb.h);
            Some(NormalizedRect {
                x: x0.clamp(0.0, 1.0),
                y: y0.clamp(0.0, 1.0),
                w: (x1 - x0).clamp(0.004, 1.0),
                h: (y1 - y0).clamp(0.006, 1.0),
            })
        }
        (Some(ra), None) => Some(ra),
        (None, Some(rb)) => Some(rb),
        (None, None) => None,
    }
}

fn join_wrapped_lines(lines: &[&str]) -> String {
    let mut out = String::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(line);
        } else {
            let bytes = out.as_bytes();
            let hyphen_join = bytes.len() >= 2
                && bytes[bytes.len() - 1] == b'-'
                && bytes[bytes.len() - 2].is_ascii_lowercase()
                && line.as_bytes().first().is_some_and(u8::is_ascii_lowercase);
            if hyphen_join {
                out.pop();
                out.push_str(line);
            } else {
                out.push(' ');
                out.push_str(line);
            }
        }
    }
    collapse_ws(&out)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------------------------------------
// Reference extraction from PDF
// ------------------------------------------------------------------------------------------------

fn is_references_heading(line: &str) -> bool {
    let mut s = line.trim();
    // Optional leading section numbering like "5. References", "IV. Bibliography", "7) Works Cited".
    let bytes = s.as_bytes();
    let mut d = 0usize;
    while d < 2 && d < bytes.len() && bytes[d].is_ascii_digit() {
        d += 1;
    }
    if d > 0 {
        let mut after = d;
        if after < bytes.len() && matches!(bytes[after], b'.' | b')') {
            after += 1;
        }
        let rest = s[after..].trim_start();
        if rest.len() < s[after..].len() {
            s = rest;
        }
    }

    const HEADINGS: &[&str] = &[
        "references and notes",
        "references list",
        "reference list",
        "literature cited",
        "works cited",
        "bibliography",
        "references",
        "reference",
    ];
    let lower = s.to_ascii_lowercase();
    for h in HEADINGS {
        if let Some(tail) = lower.strip_prefix(h) {
            let tail = tail.trim().trim_start_matches(':').trim();
            if tail.is_empty() {
                return true;
            }
        }
    }
    false
}

fn is_section_end_heading(line: &str) -> bool {
    let s = line.trim();
    let lower = s.to_ascii_lowercase();
    const END_PREFIXES: &[&str] = &[
        "supplementary information",
        "supplementary material",
        "supplementary data",
        "supporting information",
        "author contributions",
        "author contribution",
        "conflicts of interest",
        "conflict of interest",
        "acknowledgements",
        "acknowledgement",
        "acknowledgments",
        "acknowledgment",
        "figure legends",
        "appendices",
        "appendix",
        "funding",
    ];
    for p in END_PREFIXES {
        if let Some(tail) = lower.strip_prefix(p) {
            let boundary_ok = tail
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            if boundary_ok && tail.len() <= 40 {
                return true;
            }
        }
    }
    false
}

fn is_page_number_noise(line: &str) -> bool {
    let mut s = line.trim();
    if s.len() >= 4 && s.as_bytes()[..4].eq_ignore_ascii_case(b"page") {
        let rest = s[4..].trim_start();
        if rest.len() < s[4..].len() {
            s = rest;
        }
    }
    !s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Match leading `[1]`, `(1)`, `1.`, or `1)` followed by non-whitespace reference content.
fn strip_numbered_prefix(line: &str) -> Option<(u32, &str)> {
    let s = line.trim_start();
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }

    let (num_str, after) = if b[0] == b'[' {
        let mut d = 1usize;
        while d < b.len() && d <= 3 && b[d].is_ascii_digit() {
            d += 1;
        }
        if d == 1 || d >= b.len() || b[d] != b']' {
            return None;
        }
        (&s[1..d], &s[d + 1..])
    } else if b[0] == b'(' {
        let mut d = 1usize;
        while d < b.len() && d <= 3 && b[d].is_ascii_digit() {
            d += 1;
        }
        if d == 1 || d >= b.len() || b[d] != b')' {
            return None;
        }
        (&s[1..d], &s[d + 1..])
    } else if b[0].is_ascii_digit() {
        let mut d = 0usize;
        while d < b.len() && d < 3 && b[d].is_ascii_digit() {
            d += 1;
        }
        if d >= b.len() || !matches!(b[d], b'.' | b')') {
            return None;
        }
        (&s[..d], &s[d + 1..])
    } else {
        return None;
    };

    let rest = after.trim_start();
    if rest.is_empty() {
        return None;
    }
    let n: u32 = num_str.parse().ok()?;
    if n == 0 {
        return None;
    }
    Some((n, rest))
}

struct RawReferenceChunk {
    raw: String,
    page_index: Option<usize>,
    rect: Option<NormalizedRect>,
}

fn split_numbered_page_lines(lines: &[&PageLine]) -> Option<Vec<RawReferenceChunk>> {
    let mut starts: Vec<(usize, u32)> = Vec::new();
    let mut expect = 1u32;
    for (idx, line) in lines.iter().enumerate() {
        let Some((n, _)) = strip_numbered_prefix(&line.text) else {
            continue;
        };
        if n == expect || (!starts.is_empty() && n > expect && n <= expect + 2) {
            starts.push((idx, n));
            expect = n + 1;
        }
    }
    if starts.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(starts.len());
    for s in 0..starts.len() {
        let from = starts[s].0;
        let to = if s + 1 < starts.len() {
            starts[s + 1].0
        } else {
            lines.len()
        };
        let first_page = lines[from].page_index;
        let mut chunk_rect: Option<NormalizedRect> = None;
        let mut text_parts: Vec<&str> = Vec::with_capacity(to - from);
        for (offset, pl) in lines[from..to].iter().enumerate() {
            if offset == 0 {
                let (_, stripped) = strip_numbered_prefix(&pl.text).unwrap_or((0, pl.text.as_str()));
                text_parts.push(stripped);
            } else {
                text_parts.push(pl.text.as_str());
            }
            if pl.page_index == first_page {
                chunk_rect = union_rect(chunk_rect, pl.rect);
            }
        }
        let raw = join_wrapped_lines(&text_parts);
        if raw.len() > 15 {
            out.push(RawReferenceChunk {
                raw,
                page_index: Some(first_page),
                rect: chunk_rect,
            });
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn locate_chunk_in_lines(
    raw: &str,
    lines: &[&PageLine],
    search_from: usize,
) -> (Option<usize>, Option<NormalizedRect>, usize) {
    let norm_raw = normalize_title(raw);
    let tokens: Vec<&str> = norm_raw
        .split_whitespace()
        .filter(|t| t.len() >= 4)
        .take(5)
        .collect();
    if tokens.is_empty() {
        return (None, None, search_from);
    }

    let mut best_start: Option<usize> = None;
    for idx in search_from..lines.len() {
        let norm_line = normalize_title(&lines[idx].text);
        let hits = tokens.iter().filter(|t| norm_line.contains(**t)).count();
        if hits >= 2 || (tokens.len() == 1 && hits == 1) {
            best_start = Some(idx);
            break;
        }
    }
    let Some(start_idx) = best_start else {
        return (None, None, search_from);
    };

    let page_index = lines[start_idx].page_index;
    let mut rect = lines[start_idx].rect;
    let mut end_idx = start_idx + 1;
    // Extend rect across immediately following wrapped lines whose significant tokens appear in `raw`.
    while end_idx < lines.len() && end_idx < start_idx + 6 {
        if lines[end_idx].page_index != page_index {
            break;
        }
        let next_norm = normalize_title(&lines[end_idx].text);
        let next_tokens: Vec<&str> = next_norm
            .split_whitespace()
            .filter(|t| t.len() >= 4)
            .take(4)
            .collect();
        if next_tokens.is_empty() {
            break;
        }
        let matched = next_tokens.iter().filter(|t| norm_raw.contains(**t)).count();
        if matched * 2 >= next_tokens.len() {
            rect = union_rect(rect, lines[end_idx].rect);
            end_idx += 1;
        } else {
            break;
        }
    }

    (Some(page_index), rect, start_idx + 1)
}

/// Extract bibliographic references from the PDF's `References` / `Bibliography` / `Works Cited` section.
pub fn extract_references_from_pdf(doc: &PdfDocumentData) -> Vec<ExtractedReference> {
    let all_lines = collect_document_lines(doc);
    if all_lines.is_empty() {
        return Vec::new();
    }

    // Locate the last References / Bibliography heading that has content following it.
    let mut heading_idx: Option<usize> = None;
    for (idx, line) in all_lines.iter().enumerate() {
        if is_references_heading(&line.text) {
            let remaining_chars: usize = all_lines[idx + 1..]
                .iter()
                .map(|l| l.text.len())
                .sum();
            if remaining_chars > 30 {
                heading_idx = Some(idx);
            }
        }
    }
    let Some(start_heading) = heading_idx else {
        return Vec::new();
    };

    // Slice lines until an optional trailing non-reference heading (e.g., Appendix / Acknowledgments).
    let mut section_lines: Vec<&PageLine> = Vec::new();
    let mut accumulated_chars = 0usize;
    for line in &all_lines[start_heading + 1..] {
        if is_page_number_noise(&line.text) {
            continue;
        }
        if accumulated_chars > 200 && is_section_end_heading(&line.text) {
            break;
        }
        accumulated_chars += line.text.len() + 1;
        section_lines.push(line);
    }
    if section_lines.is_empty() {
        return Vec::new();
    }

    let section_text = section_lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let numbered_chunks = split_numbered_page_lines(&section_lines);
    let connector_entries = split_entries(&section_text);

    // Prefer our line-aware numbered chunks when they cover the list (preserving exact rects),
    // unless `zn_connector::references::parse::split_entries` found more entries (e.g., inline
    // numbered or author-year bibliography).
    let chunks: Vec<RawReferenceChunk> = match numbered_chunks {
        Some(nc) if nc.len() >= connector_entries.len() => nc,
        _ => {
            let mut cursor = 0usize;
            connector_entries
                .into_iter()
                .filter(|raw| raw.trim().len() > 15)
                .map(|raw| {
                    let (page_index, rect, next_cursor) =
                        locate_chunk_in_lines(&raw, &section_lines, cursor);
                    cursor = next_cursor;
                    RawReferenceChunk {
                        raw,
                        page_index,
                        rect,
                    }
                })
                .collect()
        }
    };

    chunks
        .into_iter()
        .take(MAX_EXTRACTED_REFS)
        .enumerate()
        .map(|(i, chunk)| {
            parse_reference_chunk(i + 1, chunk.raw, chunk.page_index, chunk.rect, "pdf")
        })
        .collect()
}

fn extract_first_url(raw: &str) -> Option<String> {
    for scheme in ["https://", "http://"] {
        if let Some(pos) = raw.find(scheme) {
            let tail = &raw[pos..];
            let end = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '\''))
                .unwrap_or(tail.len());
            let mut url = tail[..end]
                .trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ')' | ']'))
                .to_owned();
            if url.len() > scheme.len() + 3 {
                // Keep balanced parentheses in URLs if needed.
                if url.ends_with(')') && url.matches('(').count() < url.matches(')').count() {
                    url.pop();
                }
                return Some(url);
            }
        }
    }
    None
}

fn find_fallback_year(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    // Prefer parenthesized `(YYYY)` first.
    for i in 0..bytes.len().saturating_sub(5) {
        if bytes[i] == b'('
            && ((bytes[i + 1] == b'1' && bytes[i + 2] == b'9')
                || (bytes[i + 1] == b'2' && bytes[i + 2] == b'0'))
            && bytes[i + 3].is_ascii_digit()
            && bytes[i + 4].is_ascii_digit()
            && (bytes[i + 5] == b')'
                || (i + 6 < bytes.len()
                    && bytes[i + 5].is_ascii_lowercase()
                    && bytes[i + 6] == b')'))
        {
            return Some(raw[i + 1..i + 5].to_owned());
        }
    }
    // Otherwise match standalone 4-digit year `19xx` or `20xx`.
    for i in 0..bytes.len().saturating_sub(3) {
        if ((bytes[i] == b'1' && bytes[i + 1] == b'9')
            || (bytes[i] == b'2' && bytes[i + 1] == b'0'))
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
        {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_alphanumeric();
            if prev_ok && next_ok {
                return Some(raw[i..i + 4].to_owned());
            }
        }
    }
    None
}

fn extract_quoted_title(raw: &str) -> Option<String> {
    for (open, close) in [('"', '"'), ('\u{201C}', '\u{201D}')] {
        if let Some(start) = raw.find(open) {
            let after = &raw[start + open.len_utf8()..];
            if let Some(end) = after.find(close) {
                let candidate = after[..end].trim().trim_end_matches(['.', ',']);
                if candidate.len() >= 10 && candidate.len() <= 350 {
                    return Some(candidate.to_owned());
                }
            }
        }
    }
    None
}

fn extract_fallback_authors(raw: &str) -> Vec<String> {
    // Take prefix before `(YYYY)` or first `. ` sentence boundary.
    let prefix = if let Some(paren_idx) = raw.find('(') {
        let rest = &raw[paren_idx + 1..];
        if rest.len() >= 4
            && rest.as_bytes()[..4].iter().all(u8::is_ascii_digit)
            && paren_idx > 2
        {
            &raw[..paren_idx]
        } else {
            raw.split(". ").next().unwrap_or("")
        }
    } else {
        raw.split(". ").next().unwrap_or("")
    };

    let cleaned = prefix
        .trim()
        .trim_end_matches(['.', ',', ';'])
        .replace(" et al.", "")
        .replace(" et al", "")
        .replace(" and ", ", ")
        .replace(" & ", ", ");

    let mut authors: Vec<String> = Vec::new();
    for part in cleaned.split(',') {
        let p = part.trim().trim_matches('.');
        if p.len() >= 2
            && p.len() <= 60
            && p.chars().any(char::is_alphabetic)
            && !p.chars().all(|c| c.is_ascii_digit())
        {
            authors.push(p.to_owned());
        }
    }
    // Re-join `"Surname, Initials"` pairs when every odd element looks like short initials.
    if authors.len() >= 2
        && authors
            .iter()
            .skip(1)
            .step_by(2)
            .all(|s| s.len() <= 5 && s.chars().any(char::is_uppercase))
    {
        let mut paired = Vec::new();
        let mut iter = authors.into_iter();
        while let Some(surname) = iter.next() {
            if let Some(init) = iter.next() {
                paired.push(format!("{surname}, {init}"));
            } else {
                paired.push(surname);
            }
        }
        authors = paired;
    }
    authors.truncate(6);
    authors
}

fn extract_venue(raw: &str, title: &str) -> Option<String> {
    if title.is_empty() {
        return None;
    }
    let pos = raw.find(title)?;
    let after = raw[pos + title.len()..]
        .trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '.' | ',' | '"' | '\u{201D}' | '\'' | ':')
        });
    if after.is_empty() {
        return None;
    }

    // Strip trailing DOI / URL fragments.
    let mut cleaned = after;
    for marker in ["https://", "http://", "doi:", "DOI:"] {
        if let Some(idx) = cleaned.find(marker) {
            cleaned = &cleaned[..idx];
        }
    }
    if let Some(idx) = cleaned.find("10.") {
        if normalize_doi(&cleaned[idx..]).is_some() {
            cleaned = &cleaned[..idx];
        }
    }

    // Take the leading segment up to year/volume/page punctuation.
    let candidate = cleaned
        .split([';', '('])
        .next()
        .unwrap_or(cleaned)
        .trim();

    // Trim trailing `. 2020`, `, 2020`, `, 12`, `: 100-110`, etc.
    let mut parts: Vec<&str> = Vec::new();
    for seg in candidate.split([',', '.']) {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let starts_numeric = s.as_bytes().first().is_some_and(u8::is_ascii_digit);
        if starts_numeric && !parts.is_empty() {
            break;
        }
        if !starts_numeric {
            parts.push(s);
            if parts.len() >= 2 && s.len() >= 4 {
                break;
            }
        }
    }
    let venue = parts.join(". ").trim_matches(['.', ',', ';', ':', ' ']).to_owned();
    if venue.len() >= 3 && venue.len() <= 140 && venue.chars().any(char::is_alphabetic) {
        Some(venue)
    } else {
        None
    }
}

fn parse_reference_chunk(
    index: usize,
    raw: String,
    page_index: Option<usize>,
    rect: Option<NormalizedRect>,
    source: &str,
) -> ExtractedReference {
    let parsed = parse_entry(&raw);

    let doi = parsed.doi.or_else(|| normalize_doi(&raw));
    let url = extract_first_url(&raw).or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));
    let year = parsed
        .year
        .map(|y| y.to_string())
        .or_else(|| find_fallback_year(&raw));

    let authors = parsed
        .authors
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| extract_fallback_authors(&raw));

    let title = parsed
        .title
        .filter(|t| !t.trim().is_empty())
        .or_else(|| extract_quoted_title(&raw))
        .unwrap_or_else(|| safe_truncate_chars(raw.trim(), 180));

    let venue = extract_venue(&raw, &title);

    ExtractedReference {
        index,
        raw,
        title,
        authors,
        year,
        venue,
        doi,
        url,
        page_index,
        rect,
        in_library_key: None,
        source: source.to_owned(),
    }
}

// ------------------------------------------------------------------------------------------------
// Figures & Tables extraction
// ------------------------------------------------------------------------------------------------

fn parse_figure_caption_start(line: &str) -> Option<(&'static str, usize, &str)> {
    let s = line.trim();
    let lower = s.to_ascii_lowercase();

    let (kind, rest) = if lower.starts_with("figure") {
        ("figure", &s[6..])
    } else if lower.starts_with("fig.") {
        ("figure", &s[4..])
    } else if lower.starts_with("fig") {
        ("figure", &s[3..])
    } else if lower.starts_with("table") {
        ("table", &s[5..])
    } else if lower.starts_with("tab.") {
        ("table", &s[4..])
    } else {
        return None;
    };

    // Must be separated from the prefix by whitespace (or optional dot already consumed).
    let after_ws = rest.trim_start();
    if after_ws.len() == rest.len() && !s.to_ascii_lowercase().starts_with("fig.") && !s.to_ascii_lowercase().starts_with("tab.") {
        return None;
    }

    // Parse leading digits for the figure/table number.
    let num_len = after_ws
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    if num_len == 0 || num_len > 3 {
        return None;
    }
    let number: usize = after_ws[..num_len].parse().ok()?;
    if number == 0 {
        return None;
    }

    let after_num = &after_ws[num_len..];
    let after_num_trimmed = after_num.trim_start();
    // Optional sub-letter like "1a" isn't a caption delimiter unless followed by separator.
    let mut chars = after_num.chars();
    let first = chars.next();
    let trimmed_first = after_num_trimmed.chars().next();
    let has_explicit_sep = matches!(
        trimmed_first,
        Some(':' | '.' | '-' | '\u{2013}' | '\u{2014}' | '|')
    ) && (first == trimmed_first || matches!(first, Some(c) if c.is_whitespace()));

    let caption_tail = if has_explicit_sep {
        after_num_trimmed[trimmed_first.unwrap().len_utf8()..].trim_start()
    } else if matches!(first, Some(c) if c.is_whitespace()) {
        let trimmed = after_num.trim_start();
        // Reject running prose sentences like "Figure 1 shows..." or "Table 2 summarizes..."
        let first_word = trimmed
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();
        const PROSE_VERBS: &[&str] = &[
            "shows",
            "show",
            "illustrates",
            "presents",
            "summarizes",
            "demonstrates",
            "compares",
            "depicts",
            "displays",
            "reports",
            "lists",
            "provides",
            "contains",
            "is",
            "was",
            "are",
            "were",
            "in",
            "and",
            "to",
            "for",
            "of",
            "on",
            "at",
            "by",
            "with",
            "from",
            "as",
            "that",
            "which",
        ];
        if first_word.is_empty() || PROSE_VERBS.contains(&first_word.as_str()) {
            return None;
        }
        trimmed
    } else if first.is_none() {
        ""
    } else {
        return None;
    };

    Some((kind, number, caption_tail))
}

fn median_f32_slice(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

fn estimate_document_body_height(all_lines: &[PageLine]) -> f32 {
    let mut prose_hs: Vec<f32> = all_lines
        .iter()
        .filter_map(|l| {
            let r = l.rect?;
            if r.h > 0.005
                && r.y >= 0.06
                && (r.y + r.h) <= 0.94
                && l.word_count >= 5
                && l.max_word_gap <= 0.048
                && r.w >= 0.27
            {
                Some(r.h)
            } else {
                None
            }
        })
        .collect();
    if let Some(m) = median_f32_slice(&mut prose_hs) {
        return m;
    }
    let mut all_hs: Vec<f32> = all_lines
        .iter()
        .filter_map(|l| l.rect.map(|r| r.h).filter(|&h| h > 0.005))
        .collect();
    median_f32_slice(&mut all_hs).unwrap_or(0.014)
}

fn is_heading_barrier(text: &str, rect: NormalizedRect, body_h: f32) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 110 {
        return false;
    }
    if rect.h >= body_h * 1.18 && trimmed.split_whitespace().count() <= 14 {
        return true;
    }
    let lower = trimmed
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' ')
        .trim_end_matches(':')
        .to_ascii_lowercase();
    let canonical = matches!(
        lower.as_str(),
        "abstract"
            | "introduction"
            | "background"
            | "related work"
            | "methods"
            | "methodology"
            | "materials and methods"
            | "experiments"
            | "results"
            | "evaluation"
            | "discussion"
            | "conclusion"
            | "conclusions"
            | "limitations"
            | "acknowledgments"
            | "acknowledgements"
            | "references"
            | "bibliography"
            | "appendix"
    );
    canonical && rect.h >= body_h * 0.90
}

fn compute_figure_region(
    kind: &str,
    caption_rect: Option<NormalizedRect>,
    caption_range: std::ops::Range<usize>,
    page_index: usize,
    all_lines: &[PageLine],
    all_caption_line_indices: &HashSet<usize>,
    body_h: f32,
) -> NormalizedRect {
    let Some(base_rect) = caption_rect else {
        return NormalizedRect {
            x: 0.04,
            y: 0.06,
            w: 0.92,
            h: 0.45,
        };
    };

    let page_lines: Vec<(usize, &PageLine, NormalizedRect)> = all_lines
        .iter()
        .enumerate()
        .filter(|(idx, l)| l.page_index == page_index && !caption_range.contains(idx))
        .filter_map(|(idx, l)| l.rect.map(|r| (idx, l, r)))
        .collect();

    // Classify body prose lines on this page without mistaking figure labels or table rows for prose.
    let core_prose: Vec<bool> = page_lines
        .iter()
        .map(|(idx, l, r)| {
            !all_caption_line_indices.contains(idx)
                && r.y >= 0.06
                && (r.y + r.h) <= 0.94
                && r.h >= body_h * 0.86
                && l.max_word_gap <= 0.048
                && l.word_count >= 5
                && r.w >= 0.27
        })
        .collect();

    let mut is_prose = vec![false; page_lines.len()];
    for (k, (_, l, r)) in page_lines.iter().enumerate() {
        if !core_prose[k] {
            continue;
        }
        let has_para_neighbor = page_lines.iter().enumerate().any(|(m, (_, _, other))| {
            if m == k || !core_prose[m] {
                return false;
            }
            let same_margin = (r.x - other.x).abs() <= 0.035;
            let vgap = if other.y >= r.y {
                other.y - (r.y + r.h)
            } else {
                r.y - (other.y + other.h)
            };
            same_margin && vgap >= -body_h * 0.5 && vgap <= body_h * 2.4
        });
        let standalone_sentence = l.word_count >= 8
            && r.w >= 0.35
            && (r.x <= 0.16 || (0.48..=0.56).contains(&r.x))
            && l.text
                .trim_end()
                .ends_with(|c: char| matches!(c, '.' | '?' | '!' | ':' | ']' | ')'));
        if has_para_neighbor || standalone_sentence {
            is_prose[k] = true;
        }
    }

    // Include short trailing final lines of confirmed body paragraphs.
    for k in 0..page_lines.len() {
        if is_prose[k] || all_caption_line_indices.contains(&page_lines[k].0) {
            continue;
        }
        let (_, l, r) = page_lines[k];
        if r.y < 0.06 || (r.y + r.h) > 0.94 || r.h < body_h * 0.86 || l.max_word_gap > 0.048 {
            continue;
        }
        let follows_prose = page_lines.iter().enumerate().any(|(m, (_, _, prev))| {
            if !is_prose[m] {
                return false;
            }
            let vgap = r.y - (prev.y + prev.h);
            (r.x - prev.x).abs() <= 0.035 && vgap >= -body_h * 0.3 && vgap <= body_h * 2.2
        });
        if follows_prose {
            is_prose[k] = true;
        }
    }

    // Decide whether this figure/table spans the full page width or a single column in a 2-col layout.
    let cap_left = base_rect.x;
    let cap_right = base_rect.x + base_rect.w;
    let (probe_y0, probe_y1) = if kind == "figure" {
        if base_rect.y < 0.16 {
            (base_rect.y, 0.94)
        } else {
            (0.06, base_rect.y + base_rect.h)
        }
    } else if base_rect.y > 0.82 {
        (0.06, base_rect.y + base_rect.h)
    } else {
        (base_rect.y, 0.94)
    };

    let mut band_left = 0.02f32;
    let mut band_right = 0.98f32;

    if cap_right <= 0.515 {
        let mut right_opp_count = 0usize;
        let mut min_right_x = 1.0f32;
        for (k, (idx, _, r)) in page_lines.iter().enumerate() {
            let is_opp_content = is_prose[k] || all_caption_line_indices.contains(idx);
            if is_opp_content && r.x >= 0.49 && (r.y + r.h) >= probe_y0 && r.y <= probe_y1 {
                right_opp_count += 1;
                min_right_x = min_right_x.min(r.x);
            }
        }
        if right_opp_count >= 2 {
            band_right = (min_right_x - 0.01)
                .max(cap_right + 0.015)
                .clamp(0.45, 0.56);
        }
    } else if cap_left >= 0.485 {
        let mut left_opp_count = 0usize;
        let mut max_left_x1 = 0.0f32;
        for (k, (idx, _, r)) in page_lines.iter().enumerate() {
            let is_opp_content = is_prose[k] || all_caption_line_indices.contains(idx);
            if is_opp_content
                && (r.x + r.w) <= 0.51
                && (r.y + r.h) >= probe_y0
                && r.y <= probe_y1
            {
                left_opp_count += 1;
                max_left_x1 = max_left_x1.max(r.x + r.w);
            }
        }
        if left_opp_count >= 2 {
            band_left = (max_left_x1 + 0.01)
                .min(cap_left - 0.015)
                .clamp(0.44, 0.55);
        }
    }

    band_left = band_left.min((cap_left - 0.01).max(0.01)).clamp(0.01, 0.94);
    band_right = band_right
        .max((cap_right + 0.01).min(0.99))
        .max(band_left + 0.05)
        .min(0.99);

    // Find nearest vertical barriers (running headers/footers, body prose, headings, other captions).
    let mut top_barrier = 0.02f32;
    let mut bottom_barrier = 0.98f32;

    for (k, (idx, l, r)) in page_lines.iter().enumerate() {
        let overlaps_x = (r.x + r.w) > (band_left + 0.02) && r.x < (band_right - 0.02);
        if !overlaps_x {
            continue;
        }
        let is_top_furniture = r.y < 0.06;
        let is_bottom_furniture = (r.y + r.h) > 0.94;
        let is_barrier = is_top_furniture
            || is_bottom_furniture
            || all_caption_line_indices.contains(idx)
            || is_prose[k]
            || is_heading_barrier(&l.text, *r, body_h);
        if !is_barrier {
            continue;
        }
        let line_bottom = r.y + r.h;
        if line_bottom <= base_rect.y + 0.008 {
            top_barrier = top_barrier.max(line_bottom);
        } else if r.y >= base_rect.y + base_rect.h - 0.008 {
            bottom_barrier = bottom_barrier.min(r.y);
        }
    }

    // `max` and `min` instead of `clamp`, which panics when a caption at the very edge of the page puts the lower
    // limit above the upper one.
    let avail_top = (top_barrier + 0.006).max(0.015).min(base_rect.y);
    let avail_bottom = (bottom_barrier - 0.006).min(0.985).max(base_rect.y + base_rect.h);
    let space_above = (base_rect.y - avail_top).max(0.0);
    let space_below = (avail_bottom - (base_rect.y + base_rect.h)).max(0.0);

    let (top, bottom) = if kind == "figure" {
        if space_above < 0.07 && space_below > space_above + 0.08 {
            // Top-captioned figure: graphic sits below the caption.
            let t = (base_rect.y - 0.012).max(avail_top);
            (t, avail_bottom)
        } else {
            // Standard figure: graphic sits above the caption.
            let t = if space_above < 0.04 {
                (base_rect.y - 0.30).max(0.02).min(base_rect.y)
            } else {
                avail_top
            };
            let b = (base_rect.y + base_rect.h + 0.012).min(avail_bottom);
            (t, b)
        }
    } else if space_below < 0.07 && space_above > space_below + 0.08 {
        // Bottom-captioned table: table sits above the caption.
        let b = (base_rect.y + base_rect.h + 0.012).min(avail_bottom);
        (avail_top, b)
    } else {
        // Standard table: table sits below the caption.
        let t = (base_rect.y - 0.012).max(avail_top);
        let b = if space_below < 0.04 {
            (base_rect.y + base_rect.h + 0.25).min(0.98).max(base_rect.y + base_rect.h)
        } else {
            avail_bottom
        };
        (t, b)
    };

    let top = top.clamp(0.0, 0.95);
    NormalizedRect {
        x: band_left,
        y: top,
        w: (band_right - band_left).max(0.05),
        h: (bottom - top).clamp(0.05, 0.98),
    }
}

/// Scan the PDF for `Figure N` / `Fig. N` / `Table N` captions and bounding boxes.
pub fn extract_figures_from_pdf(doc: &PdfDocumentData) -> Vec<ExtractedFigure> {
    let all_lines = collect_document_lines(doc);
    let body_h = estimate_document_body_height(&all_lines);

    struct RawCaption {
        id: String,
        kind: String,
        number: usize,
        caption: String,
        page_index: usize,
        caption_rect: Option<NormalizedRect>,
        line_start: usize,
        line_end: usize,
    }

    let mut raw_captions: Vec<RawCaption> = Vec::new();
    let mut all_caption_line_indices: HashSet<usize> = HashSet::new();
    let mut seen: HashSet<(String, usize)> = HashSet::new();

    let mut i = 0usize;
    while i < all_lines.len() {
        let line = &all_lines[i];
        let Some((kind, number, first_tail)) = parse_figure_caption_start(&line.text) else {
            i += 1;
            continue;
        };

        let mut caption_parts: Vec<&str> = Vec::new();
        if !first_tail.is_empty() {
            caption_parts.push(first_tail);
        }
        let mut caption_rect = line.rect;
        let mut last_rect = line.rect;
        let mut j = i + 1;

        // Collect immediate continuation lines belonging to this caption on the same page.
        while j < all_lines.len() && j <= i + 4 {
            let next = &all_lines[j];
            if next.page_index != line.page_index
                || is_page_number_noise(&next.text)
                || is_references_heading(&next.text)
                || parse_figure_caption_start(&next.text).is_some()
            {
                break;
            }
            if let (Some(prev_r), Some(next_r)) = (last_rect, next.rect) {
                let gap = next_r.y - (prev_r.y + prev_r.h);
                let max_gap = (prev_r.h * 2.2).max(0.025);
                if gap < -0.01 || gap > max_gap {
                    break;
                }
            }
            caption_parts.push(next.text.as_str());
            caption_rect = union_rect(caption_rect, next.rect);
            last_rect = next.rect;
            j += 1;
            if caption_parts.iter().map(|p| p.len()).sum::<usize>() > 360 {
                break;
            }
        }

        let caption = join_wrapped_lines(&caption_parts);
        let label_prefix = if kind == "table" { "Table" } else { "Figure" };
        let id = format!("{label_prefix} {number}");
        let final_caption = if caption.is_empty() {
            line.text.clone()
        } else {
            caption
        };

        for idx in i..j {
            all_caption_line_indices.insert(idx);
        }

        if seen.insert((kind.to_owned(), number)) {
            raw_captions.push(RawCaption {
                id,
                kind: kind.to_owned(),
                number,
                caption: final_caption,
                page_index: line.page_index,
                caption_rect,
                line_start: i,
                line_end: j,
            });
        }

        i = j;
    }

    raw_captions
        .into_iter()
        .map(|raw| {
            let rect = compute_figure_region(
                &raw.kind,
                raw.caption_rect,
                raw.line_start..raw.line_end,
                raw.page_index,
                &all_lines,
                &all_caption_line_indices,
                body_h,
            );
            ExtractedFigure {
                id: raw.id,
                kind: raw.kind,
                number: raw.number,
                caption: raw.caption,
                page_index: raw.page_index,
                rect,
            }
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------
// Library matching
// ------------------------------------------------------------------------------------------------

fn extract_item_summary_doi(item: &ItemSummary) -> Option<String> {
    let fields = item.fields.as_ref()?;
    if let Some(d) = item_doi(fields) {
        return Some(d);
    }
    fields
        .get("doi")
        .and_then(Value::as_str)
        .and_then(normalize_doi)
}

/// Match extracted references against the user's library by case-insensitive DOI or
/// normalized title (>= 20 chars) + optional year.
pub fn match_references_to_library(
    refs: &mut [ExtractedReference],
    library_items: &[ItemSummary],
) {
    let mut by_doi: HashMap<String, String> = HashMap::new();
    let mut by_title: Vec<(String, Option<String>, String)> = Vec::new();

    for item in library_items {
        if let Some(doi) = extract_item_summary_doi(item) {
            by_doi.entry(doi).or_insert_with(|| item.key.clone());
        }
        let norm = normalize_title(&item.title);
        if norm.len() >= 20 {
            let yr = item.year.map(|y| y.to_string());
            by_title.push((norm, yr, item.key.clone()));
        }
    }

    for r in refs.iter_mut() {
        if let Some(norm_doi) = r.doi.as_deref().and_then(normalize_doi) {
            if let Some(key) = by_doi.get(&norm_doi) {
                r.in_library_key = Some(key.clone());
                continue;
            }
        }

        let norm_ref_title = normalize_title(&r.title);
        if norm_ref_title.len() < 20 {
            continue;
        }

        for (item_norm, item_year, key) in &by_title {
            let year_ok = match (r.year.as_deref(), item_year.as_deref()) {
                (Some(ry), Some(iy)) => ry.trim() == iy.trim(),
                _ => true,
            };
            if !year_ok {
                continue;
            }
            let title_match = *item_norm == norm_ref_title
                || (word_overlap(&norm_ref_title, item_norm) >= 0.85
                    && word_overlap(item_norm, &norm_ref_title) >= 0.85);
            if title_match {
                r.in_library_key = Some(key.clone());
                break;
            }
        }
    }
}

/// Match `CitedByEntry` rows against the user's library using the same DOI / title+year rules.
pub fn match_cited_by_to_library(entries: &mut [CitedByEntry], library_items: &[ItemSummary]) {
    let mut by_doi: HashMap<String, String> = HashMap::new();
    let mut by_title: Vec<(String, Option<String>, String)> = Vec::new();

    for item in library_items {
        if let Some(doi) = extract_item_summary_doi(item) {
            by_doi.entry(doi).or_insert_with(|| item.key.clone());
        }
        let norm = normalize_title(&item.title);
        if norm.len() >= 20 {
            by_title.push((norm, item.year.map(|y| y.to_string()), item.key.clone()));
        }
    }

    for c in entries.iter_mut() {
        if let Some(norm_doi) = c.doi.as_deref().and_then(normalize_doi) {
            if let Some(key) = by_doi.get(&norm_doi) {
                c.in_library_key = Some(key.clone());
                continue;
            }
        }
        let norm_title = normalize_title(&c.title);
        if norm_title.len() < 20 {
            continue;
        }
        for (item_norm, item_year, key) in &by_title {
            let year_ok = match (c.year.as_deref(), item_year.as_deref()) {
                (Some(cy), Some(iy)) => cy.trim() == iy.trim(),
                _ => true,
            };
            if year_ok
                && (*item_norm == norm_title
                    || (word_overlap(&norm_title, item_norm) >= 0.85
                        && word_overlap(item_norm, &norm_title) >= 0.85))
            {
                c.in_library_key = Some(key.clone());
                break;
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Demo Cited-By & Online OpenAlex / Crossref fetchers
// ------------------------------------------------------------------------------------------------

/// Provides 3 realistic citing papers for the built-in sample manuscript.
pub fn demo_cited_by_for_title(title: &str) -> Vec<CitedByEntry> {
    let topic = if title.trim().is_empty() {
        "Enhanced Recovery After Surgery Protocols"
    } else {
        title.trim()
    };
    vec![
        CitedByEntry {
            title: format!(
                "Multicentre Implementation of {topic}: Prospective Adherence and 90-Day Outcomes"
            ),
            authors: vec!["Nakamura H".into(), "Patel R".into(), "Lindqvist E".into()],
            year: Some("2026".into()),
            venue: Some("Annals of Surgery".into()),
            doi: Some("10.1097/sla.0000000000006219".into()),
            citation_count: Some(18),
            in_library_key: None,
        },
        CitedByEntry {
            title: "Opioid-Sparing Multimodal Analgesia in Major Hepatic Resection: A Randomized Trial"
                .into(),
            authors: vec!["Okafor C".into(), "Sorensen M".into()],
            year: Some("2025".into()),
            venue: Some("British Journal of Surgery".into()),
            doi: Some("10.1093/bjs/znaf142".into()),
            citation_count: Some(42),
            in_library_key: None,
        },
        CitedByEntry {
            title: "Prehabilitation and Early Mobilization in Orthotopic Liver Transplantation Cohorts"
                .into(),
            authors: vec![
                "Alvarez S".into(),
                "Chen W".into(),
                "Kowalski D".into(),
                "Bhattacharya A".into(),
            ],
            year: Some("2025".into()),
            venue: Some("Liver Transplantation".into()),
            doi: Some("10.1097/lvt.0000000000000412".into()),
            citation_count: Some(27),
            in_library_key: None,
        },
    ]
}

/// Provides 3 realistic related-work records for offline demo mode and headless tests.
pub fn demo_related_works_for_title(title: &str) -> Vec<CitedByEntry> {
    let topic = if title.trim().is_empty() {
        "Enhanced Recovery After Surgery Protocols"
    } else {
        title.trim()
    };
    vec![
        CitedByEntry {
            title: format!("Systematic Review and Meta-Analysis of {topic}"),
            authors: vec!["Ferraro L".into(), "Desai P".into(), "Houghton J".into()],
            year: Some("2024".into()),
            venue: Some("The Lancet Gastroenterology & Hepatology".into()),
            doi: Some("10.1016/s2468-1253(24)00188-4".into()),
            citation_count: Some(134),
            in_library_key: None,
        },
        CitedByEntry {
            title: "Comparative Effectiveness of Standardized Perioperative Care Pathways: A Stepped-Wedge Trial"
                .into(),
            authors: vec!["Benson K".into(), "Takahashi Y".into(), "Moreau C".into()],
            year: Some("2023".into()),
            venue: Some("JAMA Surgery".into()),
            doi: Some("10.1001/jamasurg.2023.4182".into()),
            citation_count: Some(89),
            in_library_key: None,
        },
        CitedByEntry {
            title: "Machine-Learning Risk Stratification for Postoperative Complications in High-Volume Centres"
                .into(),
            authors: vec![
                "Ramesh N".into(),
                "Vogel T".into(),
                "Osei K".into(),
                "Park H".into(),
            ],
            year: Some("2025".into()),
            venue: Some("Nature Medicine".into()),
            doi: Some("10.1038/s41591-025-03104-x".into()),
            citation_count: Some(56),
            in_library_key: None,
        },
    ]
}

/// Extract, normalize, validate, deduplicate, and cap OpenAlex `related_works` IDs.
///
/// Accepts full OpenAlex URLs (`https://openalex.org/W...`, `http://openalex.org/W...`)
/// or bare `W...` IDs. Strictly rejects any value that is not ASCII `'W'` followed by
/// one or more ASCII digits so untrusted values cannot inject OpenAlex filter parameters.
pub fn parse_openalex_related_ids(work_json: &Value, max: usize) -> Vec<String> {
    if max == 0 {
        return Vec::new();
    }
    let Some(arr) = work_json.get("related_works").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in arr {
        let Some(raw) = entry.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        let candidate = trimmed
            .strip_prefix("https://openalex.org/")
            .or_else(|| trimmed.strip_prefix("http://openalex.org/"))
            .unwrap_or(trimmed);
        let bytes = candidate.as_bytes();
        if bytes.len() < 2 || bytes[0] != b'W' || !bytes[1..].iter().all(u8::is_ascii_digit) {
            continue;
        }
        if seen.insert(candidate.to_owned()) {
            out.push(candidate.to_owned());
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

/// Percent-encode a DOI for safe embedding in Crossref and OpenAlex API URLs.
///
/// Encodes every byte outside RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`),
/// including `/`, `;`, `(`, `)`, `<`, `>`, `#`, `?`, `%`, spaces, and UTF-8 bytes, so complex SICI
/// or multi-slash DOIs never produce malformed URLs or truncated paths.
pub fn percent_encode_doi(doi: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let trimmed = doi.trim();
    let mut out = String::with_capacity(trimmed.len() + 16);
    for &byte in trimmed.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn crossref_work_url(doi: &str) -> String {
    format!("{CROSSREF_API}/works/{}", percent_encode_doi(doi))
}

#[cfg(not(target_arch = "wasm32"))]
fn openalex_work_url(doi: &str, select: &str) -> String {
    format!(
        "{OPENALEX_API}/works/doi:{}?select={select}",
        percent_encode_doi(doi)
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn build_http_agent() -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(5)
        .max_redirects_will_error(false)
        .timeout_global(Some(HTTP_TIMEOUT))
        .build();
    Agent::new_with_config(config)
}

#[cfg(not(target_arch = "wasm32"))]
fn http_get_json(agent: &Agent, url: &str) -> Result<Value> {
    let req = HttpCrateRequest::builder()
        .method(Method::GET)
        .uri(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .body(())
        .context("failed to build HTTP GET request")?;
    let resp = agent
        .run(req)
        .with_context(|| format!("HTTP GET failed for {url}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        bail!("HTTP {status} from {url}");
    }
    let body = resp
        .into_body()
        .with_config()
        .limit(MAX_HTTP_BODY_BYTES)
        .read_to_vec()
        .context("failed reading HTTP response body")?;
    serde_json::from_slice(&body).context("failed decoding JSON response")
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_openalex_entries(page: &Value) -> Vec<CitedByEntry> {
    let Some(results) = page.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    results
        .iter()
        .filter_map(|w| {
            let core = oa_work_to_ref(w);
            let title = core.title.filter(|t| !t.trim().is_empty())?;
            Some(CitedByEntry {
                title,
                authors: core.authors.unwrap_or_default(),
                year: core.year.map(|y| y.to_string()),
                venue: core.venue,
                doi: core.doi,
                citation_count: core
                    .cited_by_count
                    .and_then(|c| u64::try_from(c).ok()),
                in_library_key: None,
            })
        })
        .collect()
}

/// Fetch works citing `doi` from OpenAlex (`ureq` with a 5-second timeout).
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_openalex_cited_by(doi: &str) -> Result<Vec<CitedByEntry>> {
    let Some(clean_doi) = normalize_doi(doi) else {
        bail!("invalid DOI: {doi}");
    };
    let agent = build_http_agent();
    let work_url = openalex_work_url(&clean_doi, "id,cited_by_count");
    let work = http_get_json(&agent, &work_url)?;
    let Some(oa_id) = work.get("id").and_then(Value::as_str).map(short_oa_id) else {
        return Ok(Vec::new());
    };
    if oa_id.is_empty() {
        return Ok(Vec::new());
    }

    let cites_url = format!(
        "{OPENALEX_API}/works?filter=cites:{oa_id}&sort=cited_by_count:desc&per-page=25&select={OA_SELECT}"
    );
    let page = http_get_json(&agent, &cites_url)?;
    Ok(parse_openalex_entries(&page))
}

/// Browser/WASM stub: synchronous `ureq` OpenAlex lookup is disabled on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn fetch_openalex_cited_by(_doi: &str) -> Result<Vec<CitedByEntry>> {
    bail!("Online OpenAlex lookup is unavailable in the browser build")
}

/// Fetch works related to `doi` from OpenAlex in one batched request (`ureq`, 5s timeout).
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_openalex_related_works(doi: &str) -> Result<Vec<CitedByEntry>> {
    let Some(clean_doi) = normalize_doi(doi) else {
        bail!("invalid DOI: {doi}");
    };
    let agent = build_http_agent();
    let work_url = openalex_work_url(&clean_doi, "id,related_works,cited_by_count");
    let work_json = http_get_json(&agent, &work_url)?;
    let ids = parse_openalex_related_ids(&work_json, 15);
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let related_url = format!(
        "{OPENALEX_API}/works?filter=openalex:{}&sort=cited_by_count:desc&per-page=15&select={OA_SELECT}",
        ids.join("|")
    );
    let page = http_get_json(&agent, &related_url)?;
    Ok(parse_openalex_entries(&page))
}

/// Browser/WASM stub: synchronous `ureq` OpenAlex lookup is disabled on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn fetch_openalex_related_works(_doi: &str) -> Result<Vec<CitedByEntry>> {
    Ok(Vec::new())
}

#[cfg(not(target_arch = "wasm32"))]
fn ref_core_to_extracted(index: usize, core: RefCore, source: &str) -> ExtractedReference {
    let raw = core.raw.clone().unwrap_or_else(|| {
        let mut parts = Vec::new();
        if let Some(ref authors) = core.authors {
            if !authors.is_empty() {
                parts.push(authors.join(", "));
            }
        }
        if let Some(y) = core.year {
            parts.push(format!("({y})"));
        }
        if let Some(ref t) = core.title {
            parts.push(t.clone());
        }
        if let Some(ref v) = core.venue {
            parts.push(v.clone());
        }
        parts.join(". ")
    });
    let title = core
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            if raw.is_empty() {
                format!("Reference {index}")
            } else {
                raw.clone()
            }
        });
    let url = core
        .url
        .or_else(|| core.doi.as_ref().map(|d| format!("https://doi.org/{d}")));
    ExtractedReference {
        index,
        raw,
        title,
        authors: core.authors.unwrap_or_default(),
        year: core.year.map(|y| y.to_string()),
        venue: core.venue,
        doi: core.doi,
        url,
        page_index: None,
        rect: None,
        in_library_key: None,
        source: source.to_owned(),
    }
}

/// Fetch bibliographic references for `doi` from Crossref, falling back to OpenAlex.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_online_references(doi: &str) -> Result<Vec<ExtractedReference>> {
    let Some(clean_doi) = normalize_doi(doi) else {
        bail!("invalid DOI: {doi}");
    };
    let agent = build_http_agent();

    // 1. Crossref works endpoint.
    let cr_url = crossref_work_url(&clean_doi);
    if let Ok(cr_json) = http_get_json(&agent, &cr_url) {
        if let Some(refs) = cr_json
            .get("message")
            .and_then(|m| m.get("reference"))
            .and_then(Value::as_array)
        {
            if !refs.is_empty() {
                let out: Vec<ExtractedReference> = refs
                    .iter()
                    .take(MAX_EXTRACTED_REFS)
                    .enumerate()
                    .map(|(i, r)| ref_core_to_extracted(i + 1, crossref_ref_to_core(r), "crossref"))
                    .collect();
                return Ok(out);
            }
        }
    }

    // 2. Fallback to OpenAlex referenced_works.
    let oa_work_url = openalex_work_url(&clean_doi, "id,referenced_works");
    let work = http_get_json(&agent, &oa_work_url)?;
    let ids: Vec<String> = work
        .get("referenced_works")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| short_oa_id(s).to_owned())
                .filter(|s| !s.is_empty())
                .take(MAX_EXTRACTED_REFS)
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut by_id: HashMap<String, Value> = HashMap::new();
    for chunk in ids.chunks(50) {
        let joined = chunk.join("|");
        let batch_url = format!(
            "{OPENALEX_API}/works?filter=openalex_id:{joined}&per-page=50&select={OA_SELECT}"
        );
        if let Ok(page) = http_get_json(&agent, &batch_url) {
            if let Some(results) = page.get("results").and_then(Value::as_array) {
                for w in results {
                    if let Some(id) = w.get("id").and_then(Value::as_str) {
                        by_id.insert(short_oa_id(id).to_owned(), w.clone());
                    }
                }
            }
        }
    }

    let out = ids
        .into_iter()
        .enumerate()
        .map(|(i, id)| match by_id.get(&id) {
            Some(w) => ref_core_to_extracted(i + 1, oa_work_to_ref(w), "openalex"),
            None => ref_core_to_extracted(
                i + 1,
                RefCore {
                    url: Some(format!("https://openalex.org/{id}")),
                    ..Default::default()
                },
                "openalex",
            ),
        })
        .collect();
    Ok(out)
}

/// Browser/WASM stub: synchronous `ureq` Crossref/OpenAlex lookup is disabled on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn fetch_online_references(_doi: &str) -> Result<Vec<ExtractedReference>> {
    bail!("Online Crossref/OpenAlex lookup is unavailable in the browser build")
}

// ------------------------------------------------------------------------------------------------
// BibTeX formatting
// ------------------------------------------------------------------------------------------------

fn bibtex_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('{', "\\{")
        .replace('}', "\\}")
        .replace('&', "\\&")
        .replace('%', "\\%")
}

fn bibtex_citekey(r: &ExtractedReference) -> String {
    let author_slug: String = r
        .authors
        .first()
        .map(|a| {
            let surname = a
                .split(',')
                .next()
                .unwrap_or(a)
                .split_whitespace()
                .next()
                .unwrap_or("ref");
            surname
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect()
        })
        .filter(|s: &String| !s.is_empty())
        .unwrap_or_else(|| "ref".to_owned());

    let year_slug = r
        .year
        .as_deref()
        .map(|y| {
            y.chars()
                .filter(char::is_ascii_digit)
                .take(4)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| r.index.to_string());

    const STOP: &[&str] = &["the", "and", "for", "with", "from", "into", "over", "under"];
    let word_slug: String = r
        .title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| w.to_ascii_lowercase())
        .find(|w| w.len() >= 3 && !STOP.contains(&w.as_str()))
        .unwrap_or_default();

    format!("{author_slug}{year_slug}{word_slug}")
}

/// Format an `ExtractedReference` as a clean `@article{...}` BibTeX entry.
pub fn reference_to_bibtex(r: &ExtractedReference) -> String {
    let key = bibtex_citekey(r);
    let mut lines = Vec::with_capacity(8);
    lines.push(format!("@article{{{key},"));

    if !r.authors.is_empty() {
        let authors = r
            .authors
            .iter()
            .map(|a| bibtex_escape(a.trim()))
            .collect::<Vec<_>>()
            .join(" and ");
        lines.push(format!("  author = {{{authors}}},"));
    }

    let title = if r.title.trim().is_empty() {
        r.raw.trim()
    } else {
        r.title.trim()
    };
    lines.push(format!("  title = {{{}}},", bibtex_escape(title)));

    if let Some(ref venue) = r.venue {
        if !venue.trim().is_empty() {
            lines.push(format!("  journal = {{{}}},", bibtex_escape(venue.trim())));
        }
    }
    if let Some(ref year) = r.year {
        if !year.trim().is_empty() {
            lines.push(format!("  year = {{{}}},", bibtex_escape(year.trim())));
        }
    }
    if let Some(ref doi) = r.doi {
        if !doi.trim().is_empty() {
            lines.push(format!("  doi = {{{}}},", bibtex_escape(doi.trim())));
        }
    }
    if let Some(ref url) = r.url {
        if !url.trim().is_empty() {
            lines.push(format!("  url = {{{}}},", bibtex_escape(url.trim())));
        }
    }

    // Strip trailing comma on the last field line for strict BibTeX cleanliness.
    if lines.len() > 1 {
        if let Some(last) = lines.last_mut() {
            if last.ends_with(',') {
                last.pop();
            }
        }
    }
    lines.push("}".to_owned());
    lines.join("\n")
}

// ------------------------------------------------------------------------------------------------
// Unit tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Map, json};

    use super::*;

    #[test]
    fn a_caption_at_the_edge_of_the_page_has_a_region() {
        const H: f32 = 0.012;
        let line = |y: f32| PageLine {
            page_index: 0,
            text: "A line of text beside the caption".to_owned(),
            rect: Some(NormalizedRect { x: 0.1, y, w: 0.8, h: H }),
            word_count: 7,
            max_word_gap: 0.01,
        };
        // Alone on the page, and with a line of text right beside the caption.
        for (x, y, beside) in [
            (0.1, 0.012, 0.03),
            (0.1, 0.0, 0.03),
            (0.97, 0.012, 0.03),
            (0.1, 0.975, 0.955),
            (0.1, 0.985, 0.965),
            (0.97, 0.985, 0.965),
        ] {
            for kind in ["figure", "table"] {
                for lines in [vec![], vec![line(beside)]] {
                    let caption = NormalizedRect { x, y, w: 0.02, h: H };
                    // The caption is not one of `lines`.
                    let r = compute_figure_region(kind, Some(caption), 9..10, 0, &lines, &HashSet::new(), H);
                    let case = format!("{kind} at {x}, {y}, {} lines: {r:?}", lines.len());
                    assert!(r.y <= y && r.y + r.h >= y + H - 1e-4, "the caption is in the region, {case}");
                    assert!(r.y >= 0.0 && r.y + r.h <= 1.0 + 1e-4, "the region is on the page, {case}");
                }
            }
        }
    }

    #[test]
    fn a_figure_below_a_caption_at_the_top_ends_above_the_text() {
        let text = PageLine {
            page_index: 0,
            text: "The text of the page goes on below the figure.".to_owned(),
            rect: Some(NormalizedRect { x: 0.1, y: 0.3, w: 0.8, h: 0.012 }),
            word_count: 10,
            max_word_gap: 0.01,
        };
        let caption = NormalizedRect { x: 0.1, y: 0.0, w: 0.5, h: 0.012 };
        let r = compute_figure_region("figure", Some(caption), 9..10, 0, &[text], &HashSet::new(), 0.012);
        assert!((r.y + r.h) <= 0.3, "{r:?}");
    }

    fn make_words_for_lines(lines: &[&str]) -> Vec<TextWord> {
        let mut words = Vec::new();
        for (line_idx, text) in lines.iter().enumerate() {
            let y = 0.08 + (line_idx as f32) * 0.025;
            let mut x = 0.10f32;
            for tok in text.split_whitespace() {
                let w = (tok.len() as f32 * 0.009).clamp(0.015, 0.25);
                words.push(TextWord {
                    text: tok.to_owned(),
                    x,
                    y,
                    w,
                    h: 0.016,
                    line: line_idx as u32,
                    vertical: false,
                    style: Default::default(),
                });
                x += w + 0.008;
            }
        }
        words
    }

    fn make_doc(pages: &[Vec<&str>]) -> PdfDocumentData {
        let page_words: Vec<Vec<TextWord>> = pages.iter().map(|p| make_words_for_lines(p)).collect();
        let page_texts: Vec<String> = pages.iter().map(|p| p.join("\n")).collect();
        let page_dims = vec![(612.0, 792.0); pages.len()];
        PdfDocumentData {
            bytes: Arc::new(Vec::new()),
            is_demo: false,
            page_dims,
            page_labels: Vec::new(),
            page_words,
            page_texts,
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        }
    }

    #[test]
    fn extracts_numbered_references_with_page_and_rect() {
        let doc = make_doc(&[
            vec![
                "1. Introduction",
                "This paper studies pure-Rust document pipelines.",
            ],
            vec![
                "References",
                "[1] Smith J, Jones AB. Liver transplant outcomes in the modern era.",
                "Lancet. 2019;393(10):100-9. doi:10.1016/S0140-6736(19)30001-1.",
                "[2] Lee K, Park S. Machine-learning prediction of graft failure.",
                "J Hepatol. 2020;73:1-10. https://doi.org/10.1016/j.jhep.2020.01.001",
                "[3] Chen L (2022). Incremental PDF annotation engines. DocEng, 14, 22-35.",
            ],
        ]);

        let refs = extract_references_from_pdf(&doc);
        assert_eq!(refs.len(), 3);

        assert_eq!(refs[0].index, 1);
        assert_eq!(refs[0].page_index, Some(1));
        assert!(refs[0].rect.is_some());
        assert_eq!(refs[0].year.as_deref(), Some("2019"));
        assert_eq!(
            refs[0].doi.as_deref(),
            Some("10.1016/s0140-6736(19)30001-1")
        );
        assert!(refs[0].title.contains("Liver transplant outcomes"));
        assert_eq!(refs[0].source, "pdf");

        assert_eq!(refs[1].index, 2);
        assert_eq!(refs[1].year.as_deref(), Some("2020"));
        assert_eq!(
            refs[1].doi.as_deref(),
            Some("10.1016/j.jhep.2020.01.001")
        );

        assert_eq!(refs[2].index, 3);
        assert_eq!(refs[2].year.as_deref(), Some("2022"));
        assert!(refs[2].title.contains("Incremental PDF annotation engines"));
    }

    #[test]
    fn extracts_unnumbered_author_year_references() {
        let doc = make_doc(&[vec![
            "Discussion",
            "We conclude with our bibliography.",
            "Bibliography",
            "Anderson, J., & Brown, K. (2018). Surgical outcomes after liver resection. Journal of Surgery, 12(3), 45-60.",
            "Clark, P. (2020). Predicting graft survival with neural networks. Transplantation, 104, 1-10. https://doi.org/10.1097/TP.0000000000003000",
        ]]);

        let refs = extract_references_from_pdf(&doc);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].year.as_deref(), Some("2018"));
        assert!(refs[0].title.contains("Surgical outcomes"));
        assert_eq!(refs[1].doi.as_deref(), Some("10.1097/tp.0000000000003000"));
        assert_eq!(refs[1].page_index, Some(0));
    }

    #[test]
    fn extracts_figures_and_tables_with_expanded_rects() {
        let doc = make_doc(&[
            vec![
                "Results",
                "Figure 1 shows the overall pipeline latency across benchmarks.",
                "Figure 1: Background Rasterization & Recoloring Flow",
                "showing BGRA8 texture upload latency across zoom steps.",
            ],
            vec![
                "Benchmarks",
                "Table 1. Comparison of CPU and GPU rasterization throughput",
                "measured on 300-DPI scholarly PDF pages.",
                "Fig. 2 — Memory footprint under 60fps continuous scrolling.",
            ],
        ]);

        let figs = extract_figures_from_pdf(&doc);
        assert_eq!(figs.len(), 3);

        assert_eq!(figs[0].id, "Figure 1");
        assert_eq!(figs[0].kind, "figure");
        assert_eq!(figs[0].number, 1);
        assert_eq!(figs[0].page_index, 0);
        assert!(figs[0].caption.contains("Background Rasterization"));
        assert!(figs[0].caption.contains("BGRA8 texture upload"));

        assert_eq!(figs[1].id, "Table 1");
        assert_eq!(figs[1].kind, "table");
        assert_eq!(figs[1].page_index, 1);
        assert!(figs[1].caption.contains("Comparison of CPU"));

        assert_eq!(figs[2].id, "Figure 2");
        assert_eq!(figs[2].kind, "figure");
        assert_eq!(figs[2].number, 2);
        assert_eq!(figs[2].page_index, 1);
    }

    #[test]
    fn figure_region_captures_full_tall_and_wide_figures_without_cropping() {
        // Build a synthetic page with a short centered caption at y=0.72 and a tall full-width
        // figure spanning y=0.08..0.70 (only a running header at y=0.03 above it).
        let mut words = Vec::new();
        let mut push_line = |line: u32, y: f32, h: f32, x_start: f32, tokens: &[&str]| {
            let mut x = x_start;
            for tok in tokens {
                let w = (tok.len() as f32 * 0.0085).max(0.012);
                words.push(TextWord {
                    text: (*tok).to_owned(),
                    x,
                    y,
                    w,
                    h,
                    line,
                    vertical: false,
                    style: Default::default(),
                });
                x += w + 0.008;
            }
        };

        // Running header
        push_line(0, 0.03, 0.011, 0.10, &["Journal", "of", "Medicine"]);
        // Small axis label inside tall figure near top-left
        push_line(1, 0.12, 0.010, 0.08, &["100%"]);
        // Short centered caption far below top of figure
        push_line(2, 0.72, 0.013, 0.34, &["Figure", "1:", "Model", "overview."]);
        // Two-line body paragraph below caption
        push_line(
            3,
            0.78,
            0.014,
            0.10,
            &["This", "paragraph", "discusses", "the", "main", "experimental", "findings", "in", "detail."],
        );
        push_line(
            4,
            0.80,
            0.014,
            0.10,
            &["Additional", "controls", "confirm", "that", "effect", "sizes", "remain", "consistent."],
        );

        let doc = PdfDocumentData {
            bytes: Arc::new(Vec::new()),
            is_demo: false,
            page_dims: vec![(612.0, 792.0)],
            page_labels: Vec::new(),
            page_words: vec![words],
            page_texts: vec![String::new()],
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        };

        let figs = extract_figures_from_pdf(&doc);
        assert_eq!(figs.len(), 1);
        let r = figs[0].rect;
        // Must expand all the way up past the 0.18 old cap to just below the running header (~0.047)
        assert!(r.y < 0.08, "tall figure top should not be cropped: {r:?}");
        // Must span full page width, not just the narrow centered caption (0.34..0.55)
        assert!(r.x < 0.05 && (r.x + r.w) > 0.95, "wide figure sides should not be cropped: {r:?}");
        // Must include the caption without bleeding into the paragraph below (y=0.78)
        assert!(r.y + r.h >= 0.73 && r.y + r.h < 0.78, "bottom should include caption only: {r:?}");

        // Demo PDF Figure 1 must cover the entire 4-box diagram (x=72..540 -> 0.118..0.882)
        let demo = PdfDocumentData::load(None, "Demo");
        let demo_figs = extract_figures_from_pdf(&demo);
        let fig1 = demo_figs
            .iter()
            .find(|f| f.id == "Figure 1")
            .expect("demo PDF should contain Figure 1");
        assert!(
            fig1.rect.x <= 0.11 && (fig1.rect.x + fig1.rect.w) >= 0.89,
            "demo Figure 1 must cover full width including rightmost box: {:?}",
            fig1.rect
        );
    }

    #[test]
    fn matches_references_to_library_by_doi_and_title_year() {
        let mut doi_fields = Map::new();
        doi_fields.insert("DOI".into(), json!("10.1016/S0140-6736(19)30001-1"));

        let library = vec![
            ItemSummary {
                key: "ITEM_DOI".into(),
                item_type: "journalArticle".into(),
                title: "Different Stored Title".into(),
                creators_summary: "Smith et al.".into(),
                year: Some(2019),
                publication: Some("Lancet".into()),
                date_added: "2025-01-01T00:00:00Z".into(),
                primary_attachment: None,
                attachment_count: 1,
                note_count: 0,
                fields: Some(doi_fields),
                creators: None,
                tags: None,
            },
            ItemSummary {
                key: "ITEM_TITLE".into(),
                item_type: "journalArticle".into(),
                title: "Predicting Graft Survival with Neural Networks".into(),
                creators_summary: "Clark".into(),
                year: Some(2020),
                publication: Some("Transplantation".into()),
                date_added: "2025-01-02T00:00:00Z".into(),
                primary_attachment: None,
                attachment_count: 0,
                note_count: 0,
                fields: None,
                creators: None,
                tags: None,
            },
        ];

        let mut refs = vec![
            ExtractedReference {
                index: 1,
                raw: "Smith (2019)".into(),
                title: "Liver transplant outcomes".into(),
                authors: vec!["Smith J".into()],
                year: Some("2019".into()),
                venue: Some("Lancet".into()),
                doi: Some("10.1016/s0140-6736(19)30001-1".into()),
                url: None,
                page_index: Some(0),
                rect: None,
                in_library_key: None,
                source: "pdf".into(),
            },
            ExtractedReference {
                index: 2,
                raw: "Clark (2020)".into(),
                title: "Predicting graft survival with neural networks!".into(),
                authors: vec!["Clark P".into()],
                year: Some("2020".into()),
                venue: Some("Transplantation".into()),
                doi: None,
                url: None,
                page_index: Some(0),
                rect: None,
                in_library_key: None,
                source: "pdf".into(),
            },
            ExtractedReference {
                index: 3,
                raw: "Clark (2015) wrong year".into(),
                title: "Predicting graft survival with neural networks".into(),
                authors: vec!["Clark P".into()],
                year: Some("2015".into()),
                venue: None,
                doi: None,
                url: None,
                page_index: Some(0),
                rect: None,
                in_library_key: None,
                source: "pdf".into(),
            },
        ];

        match_references_to_library(&mut refs, &library);
        assert_eq!(refs[0].in_library_key.as_deref(), Some("ITEM_DOI"));
        assert_eq!(refs[1].in_library_key.as_deref(), Some("ITEM_TITLE"));
        assert_eq!(refs[2].in_library_key, None);
    }

    #[test]
    fn formats_reference_to_clean_bibtex() {
        let r = ExtractedReference {
            index: 1,
            raw: "Raw".into(),
            title: "Quiet Paper & Pure-Rust PDF Rendering".into(),
            authors: vec!["Nakamura H".into(), "Patel R".into()],
            year: Some("2026".into()),
            venue: Some("ACM DocEng".into()),
            doi: Some("10.1145/3681204.3681219".into()),
            url: Some("https://doi.org/10.1145/3681204.3681219".into()),
            page_index: Some(2),
            rect: None,
            in_library_key: None,
            source: "pdf".into(),
        };

        let bib = reference_to_bibtex(&r);
        assert!(bib.starts_with("@article{nakamura2026quiet,"));
        assert!(bib.contains("author = {Nakamura H and Patel R},"));
        assert!(bib.contains("title = {Quiet Paper \\& Pure-Rust PDF Rendering},"));
        assert!(bib.contains("journal = {ACM DocEng},"));
        assert!(bib.contains("year = {2026},"));
        assert!(bib.contains("doi = {10.1145/3681204.3681219},"));
        assert!(bib.ends_with("\n}"));
    }

    #[test]
    fn demo_cited_by_returns_three_entries() {
        let entries = demo_cited_by_for_title("Quiet Paper Demo");
        assert_eq!(entries.len(), 3);
        assert!(entries.iter().all(|e| !e.title.is_empty() && !e.authors.is_empty()));
    }

    #[test]
    fn demo_related_works_returns_three_realistic_entries() {
        let entries = demo_related_works_for_title("Liver Graft Survival");
        assert_eq!(entries.len(), 3);
        assert!(entries[0].title.contains("Liver Graft Survival"));
        assert!(entries.iter().all(|e| {
            !e.title.is_empty()
                && !e.authors.is_empty()
                && e.year.as_deref().is_some_and(|y| !y.is_empty())
                && e.venue.as_deref().is_some_and(|v| !v.is_empty())
                && e.doi.as_deref().is_some_and(|d| d.starts_with("10."))
                && e.citation_count.is_some()
                && e.in_library_key.is_none()
        }));

        let fallback = demo_related_works_for_title("   ");
        assert_eq!(fallback.len(), 3);
        assert!(
            fallback[0]
                .title
                .contains("Enhanced Recovery After Surgery Protocols")
        );
    }

    #[test]
    fn parse_openalex_related_ids_normalizes_dedups_caps_and_rejects_injection() {
        let work = json!({
            "related_works": [
                "https://openalex.org/W2741809807",
                "http://openalex.org/W12345",
                "W2741809807",
                "  https://openalex.org/W999999  ",
                "W2741809807|W999",
                "W123,filter=x",
                "https://openalex.org/W123?per-page=100",
                "https://openalex.org/W123&sort=title",
                "w54321",
                "A12345",
                "W",
                "",
                12345,
                null,
                "W44444",
                "W55555"
            ]
        });

        assert_eq!(
            parse_openalex_related_ids(&work, 4),
            vec!["W2741809807", "W12345", "W999999", "W44444"]
        );
        assert_eq!(
            parse_openalex_related_ids(&work, 10),
            vec!["W2741809807", "W12345", "W999999", "W44444", "W55555"]
        );
        assert!(parse_openalex_related_ids(&work, 0).is_empty());
        assert!(parse_openalex_related_ids(&json!({}), 15).is_empty());
        assert!(parse_openalex_related_ids(&json!({"related_works": "W123"}), 15).is_empty());
    }

    #[test]
    fn percent_encodes_complex_sici_and_special_char_dois() {
        let sici = "10.1002/(SICI)1097-0142(19990515)85:10<2105::AID-CNCR2>3.0.CO;2-A";
        let enc = percent_encode_doi(sici);
        assert_eq!(
            enc,
            "10.1002%2F%28SICI%291097-0142%2819990515%2985%3A10%3C2105%3A%3AAID-CNCR2%3E3.0.CO%3B2-A"
        );
        assert!(!enc.contains('/'));
        assert!(!enc.contains(';'));
        assert!(!enc.contains('('));
        assert!(!enc.contains(')'));
        assert!(!enc.contains('<'));
        assert!(!enc.contains('>'));

        let tricky = "10.1000/a/b;c?q=1#frag 50%";
        let enc_tricky = percent_encode_doi(tricky);
        assert_eq!(
            enc_tricky,
            "10.1000%2Fa%2Fb%3Bc%3Fq%3D1%23frag%2050%25"
        );
        assert!(!enc_tricky.contains('?'));
        assert!(!enc_tricky.contains('#'));
        assert!(!enc_tricky.contains(' '));

        // Verify built Crossref & OpenAlex URLs are valid HTTP URIs with no unencoded special chars.
        let cr_url = crossref_work_url(sici);
        let oa_url = openalex_work_url(tricky, "id,referenced_works");
        assert!(
            HttpCrateRequest::builder().uri(&cr_url).body(()).is_ok(),
            "Crossref URL must parse cleanly: {cr_url}"
        );
        assert!(
            HttpCrateRequest::builder().uri(&oa_url).body(()).is_ok(),
            "OpenAlex URL must parse cleanly: {oa_url}"
        );
        assert!(oa_url.ends_with("?select=id,referenced_works"));
    }
}
