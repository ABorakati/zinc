//! Full-text PDF search with 3-way hyphenated line-break matching, Latin
//! ligature expansion, Turkish/Greek Unicode case folding, and exact per-line
//! normalized highlight rectangles.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use zn_base::error::CoreResult;

use crate::pdf_hayro::{ExtractedPage, PdfExtractOptions, extract_structured_pages};

const MAX_HITS_CAP: usize = 5_000;
const SNIPPET_CONTEXT_WORDS: usize = 4;

/// Options controlling PDF text search behavior.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PdfSearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// `0` means unlimited (internally capped at `5_000`).
    pub max_hits: usize,
    pub password: Option<String>,
}

/// A single search hit with exact per-line highlight quads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfSearchHit {
    /// 1-based page number.
    pub page_number: u32,
    /// Merged per-line top-left normalized `[x, y, w, h]` highlight boxes (2+ rects when spanning a line wrap!).
    pub rects: Vec<[f32; 4]>,
    pub matched_text: String,
    pub snippet: String,
    /// Inclusive start, exclusive end indices into `ExtractedPage::words`.
    pub word_range: (usize, usize),
}

/// How an end-of-line hyphenated break is represented in the search haystack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BreakMode {
    /// `"self-\nattention"` -> `"selfattention"`
    Joined,
    /// `"self-\nattention"` -> `"self-attention"`
    Kept,
    /// `"self-\nattention"` -> `"self attention"`
    Spaced,
}

#[derive(Clone, Copy, Debug)]
struct CharOrigin {
    word_idx: usize,
    local_pos: u32,
    is_space: bool,
}

struct SearchView {
    text: String,
    byte_starts: Vec<usize>,
    origins: Vec<CharOrigin>,
}

impl SearchView {
    fn new() -> Self {
        Self {
            text: String::new(),
            byte_starts: Vec::new(),
            origins: Vec::new(),
        }
    }

    fn push_char(&mut self, ch: char, origin: CharOrigin) {
        self.byte_starts.push(self.text.len());
        self.text.push(ch);
        self.origins.push(origin);
    }

    fn push_normalized(&mut self, raw: &str, word_idx: usize, case_sensitive: bool) {
        let mut local_pos = 0u32;
        for ch in raw.chars() {
            let expanded = expand_and_fold_char(ch, case_sensitive);
            for out_ch in expanded.iter().copied().flatten() {
                self.push_char(
                    out_ch,
                    CharOrigin {
                        word_idx,
                        local_pos,
                        is_space: out_ch == ' ',
                    },
                );
            }
            local_pos = local_pos.saturating_add(1);
        }
    }
}

/// Expand Latin presentation ligatures, normalize hyphens/NBSP, strip soft
/// hyphens and combining dot above (`U+0307` from decomposed Turkish `İ`), and
/// apply Unicode case folding when `!case_sensitive`.
fn expand_and_fold_char(ch: char, case_sensitive: bool) -> [Option<char>; 3] {
    match ch {
        '\u{00AD}' | '\u{0307}' if !case_sensitive => [None, None, None],
        '\u{00AD}' => [None, None, None],
        '\u{FB00}' => [Some('f'), Some('f'), None],
        '\u{FB01}' => [Some('f'), Some('i'), None],
        '\u{FB02}' => [Some('f'), Some('l'), None],
        '\u{FB03}' => [Some('f'), Some('f'), Some('i')],
        '\u{FB04}' => [Some('f'), Some('f'), Some('l')],
        '\u{FB05}' | '\u{FB06}' => [Some('s'), Some('t'), None],
        '\u{2010}' => [Some('-'), None, None],
        '\u{00A0}' | '\t' | '\n' | '\r' => [Some(' '), None, None],
        '\u{0130}' if !case_sensitive => [Some('i'), None, None], // Turkish İ -> i
        '\u{0131}' if !case_sensitive => [Some('i'), None, None], // Turkish ı -> i
        '\u{03C2}' if !case_sensitive => [Some('\u{03C3}'), None, None], // Greek ς -> σ
        other => {
            if case_sensitive {
                [Some(other), None, None]
            } else {
                let mut out = [None, None, None];
                let mut i = 0;
                for lc in other.to_lowercase() {
                    // Drop combining dot above emitted by Rust std for Turkish İ / decomposed forms.
                    if lc == '\u{0307}' {
                        continue;
                    }
                    let folded = match lc {
                        '\u{03C2}' => '\u{03C3}',
                        '\u{0131}' => 'i',
                        c => c,
                    };
                    if i < 3 {
                        out[i] = Some(folded);
                        i += 1;
                    }
                }
                out
            }
        }
    }
}

fn normalize_query(query: &str, case_sensitive: bool) -> String {
    let mut out = String::with_capacity(query.len());
    let mut prev_space = true;
    for ch in query.chars() {
        for out_ch in expand_and_fold_char(ch, case_sensitive).iter().copied().flatten() {
            if out_ch.is_whitespace() {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                out.push(out_ch);
                prev_space = false;
            }
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// True if `prev` ends a word with a line-break hyphen continued by `next`.
fn is_hyphenated_break(prev_text: &str, prev_line: u32, next_text: &str, next_line: u32) -> bool {
    if prev_line == next_line {
        return false;
    }
    let Some(last) = prev_text.chars().last() else {
        return false;
    };
    if !matches!(last, '-' | '\u{2010}' | '\u{00AD}') {
        return false;
    }
    let before = &prev_text[..prev_text.len() - last.len_utf8()];
    let before_ok = before.chars().last().is_some_and(char::is_alphanumeric);
    let next_ok = next_text.chars().next().is_some_and(char::is_alphabetic);
    before_ok && next_ok
}

fn build_view(page: &ExtractedPage, mode: BreakMode, case_sensitive: bool) -> SearchView {
    let mut view = SearchView::new();
    let words = &page.words;
    for (i, word) in words.iter().enumerate() {
        let hyphen_break = i + 1 < words.len()
            && is_hyphenated_break(&word.text, word.line, &words[i + 1].text, words[i + 1].line);

        if hyphen_break {
            let last = word.text.chars().last().unwrap();
            let stem = &word.text[..word.text.len() - last.len_utf8()];
            match mode {
                BreakMode::Joined => {
                    view.push_normalized(stem, i, case_sensitive);
                }
                BreakMode::Kept => {
                    view.push_normalized(stem, i, case_sensitive);
                    let local_pos = stem.chars().count() as u32;
                    view.push_char(
                        '-',
                        CharOrigin {
                            word_idx: i,
                            local_pos,
                            is_space: false,
                        },
                    );
                }
                BreakMode::Spaced => {
                    view.push_normalized(stem, i, case_sensitive);
                    let local_pos = stem.chars().count() as u32;
                    view.push_char(
                        ' ',
                        CharOrigin {
                            word_idx: i,
                            local_pos,
                            is_space: true,
                        },
                    );
                }
            }
        } else {
            view.push_normalized(&word.text, i, case_sensitive);
            if i + 1 < words.len() {
                let local_pos = word.text.chars().count() as u32;
                view.push_char(
                    ' ',
                    CharOrigin {
                        word_idx: i,
                        local_pos,
                        is_space: true,
                    },
                );
            }
        }
    }
    view
}

/// Merge rectangles of words in `page.words[start..end]` into one normalized box per line.
fn merged_line_rects(page: &ExtractedPage, start: usize, end: usize) -> Vec<[f32; 4]> {
    let mut rects: Vec<(u32, f32, f32, f32, f32)> = Vec::new();
    for w in page.words.iter().take(end).skip(start) {
        let x0 = w.rect[0];
        let y0 = w.rect[1];
        let x1 = x0 + w.rect[2];
        let y1 = y0 + w.rect[3];
        if let Some(last) = rects.last_mut().filter(|r| r.0 == w.line) {
            last.1 = last.1.min(x0);
            last.2 = last.2.min(y0);
            last.3 = last.3.max(x1);
            last.4 = last.4.max(y1);
        } else {
            rects.push((w.line, x0, y0, x1, y1));
        }
    }
    rects
        .into_iter()
        .map(|(_, x0, y0, x1, y1)| [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)])
        .collect()
}

fn build_snippet(page: &ExtractedPage, start: usize, end: usize) -> String {
    let ctx_start = start.saturating_sub(SNIPPET_CONTEXT_WORDS);
    let ctx_end = end.saturating_add(SNIPPET_CONTEXT_WORDS).min(page.words.len());
    let mut out = String::new();
    for w in page.words.iter().take(ctx_end).skip(ctx_start) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

fn build_matched_text(page: &ExtractedPage, start: usize, end: usize) -> String {
    let mut out = String::new();
    for w in page.words.iter().take(end).skip(start) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

fn find_hits_in_view(
    page: &ExtractedPage,
    view: &SearchView,
    needle: &str,
    whole_word: bool,
    seen: &mut HashSet<(u32, usize, usize, u32, u32)>,
    out: &mut Vec<(usize, u32, PdfSearchHit)>,
    remaining: usize,
) {
    if remaining == 0 || needle.is_empty() || view.text.is_empty() {
        return;
    }
    let hay = view.text.as_str();
    let mut search_from = 0usize;
    let mut added = 0usize;

    while search_from < hay.len() && added < remaining {
        let Some(rel) = hay[search_from..].find(needle) else {
            break;
        };
        let byte_start = search_from + rel;
        let byte_end = byte_start + needle.len();
        search_from = byte_start + needle.len().max(1);

        if whole_word {
            let prev_alnum = hay[..byte_start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
            let next_alnum = hay[byte_end..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
            if prev_alnum || next_alnum {
                continue;
            }
        }

        let Ok(c_start) = view.byte_starts.binary_search(&byte_start) else {
            continue;
        };
        let c_end = view
            .byte_starts
            .binary_search(&byte_end)
            .unwrap_or_else(|idx| idx);
        if c_end <= c_start || c_end > view.origins.len() {
            continue;
        }

        // Trim any leading/trailing synthetic whitespace origin.
        let mut s = c_start;
        let mut e = c_end;
        while s < e && view.origins[s].is_space {
            s += 1;
        }
        while e > s && view.origins[e - 1].is_space {
            e -= 1;
        }
        if s >= e {
            continue;
        }

        let first = view.origins[s];
        let last = view.origins[e - 1];
        let w_start = first.word_idx;
        let w_end = last.word_idx.saturating_add(1).min(page.words.len());
        if w_start >= w_end {
            continue;
        }

        let dedup_key = (
            page.page_number,
            w_start,
            w_end,
            first.local_pos,
            last.local_pos,
        );
        if !seen.insert(dedup_key) {
            continue;
        }

        let hit = PdfSearchHit {
            page_number: page.page_number,
            rects: merged_line_rects(page, w_start, w_end),
            matched_text: build_matched_text(page, w_start, w_end),
            snippet: build_snippet(page, w_start, w_end),
            word_range: (w_start, w_end),
        };
        out.push((w_start, first.local_pos, hit));
        added += 1;
    }
}

/// Search pre-extracted structured pages with 3-way hyphenation (`Joined`,
/// `Kept`, `Spaced`), ligature expansion, and Turkish/Greek case folding.
pub fn search_extracted_pages(
    pages: &[ExtractedPage],
    query: &str,
    opts: &PdfSearchOptions,
) -> Vec<PdfSearchHit> {
    let needle = normalize_query(query, opts.case_sensitive);
    if needle.is_empty() {
        return Vec::new();
    }
    let cap = if opts.max_hits == 0 {
        MAX_HITS_CAP
    } else {
        opts.max_hits.min(MAX_HITS_CAP)
    };

    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for page in pages {
        if results.len() >= cap || page.words.is_empty() {
            continue;
        }
        let mut page_hits = Vec::new();
        let remaining = cap - results.len();
        for mode in [BreakMode::Kept, BreakMode::Joined, BreakMode::Spaced] {
            let view = build_view(page, mode, opts.case_sensitive);
            let max_for_mode = remaining.saturating_sub(page_hits.len());
            find_hits_in_view(
                page,
                &view,
                &needle,
                opts.whole_word,
                &mut seen,
                &mut page_hits,
                max_for_mode,
            );
            if page_hits.len() >= remaining {
                break;
            }
        }
        page_hits.sort_by_key(|&(w_start, local_pos, _)| (w_start, local_pos));
        for (_, _, hit) in page_hits {
            results.push(hit);
            if results.len() >= cap {
                break;
            }
        }
    }

    results
}

/// Extract structured pages from PDF bytes and search them.
pub fn search_pdf_bytes(
    bytes: &[u8],
    query: &str,
    opts: &PdfSearchOptions,
) -> CoreResult<Vec<PdfSearchHit>> {
    let extract_opts = PdfExtractOptions {
        password: opts.password.clone(),
        page_range: None,
        dehyphenate: false,
        skip_artifacts: true,
    };
    let pages = extract_structured_pages(bytes, &extract_opts)?;
    Ok(search_extracted_pages(&pages, query, opts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_hayro::ExtractedWord;

    fn word(text: &str, line: u32, x0: f32, y0: f32, x1: f32, y1: f32) -> ExtractedWord {
        ExtractedWord {
            text: text.to_owned(),
            rect: [x0, y0, x1 - x0, y1 - y0],
            line,
            bold: false,
            vertical: false,
        }
    }

    fn page(words: Vec<ExtractedWord>) -> ExtractedPage {
        ExtractedPage {
            page_number: 1,
            width_pt: 612.0,
            height_pt: 792.0,
            rotation: 0,
            text: String::new(),
            words,
            headings: Vec::new(),
        }
    }

    #[test]
    fn three_way_hyphenated_line_break_matches_all_forms_with_two_rects() {
        let p = page(vec![
            word("Modern", 0, 0.1, 0.1, 0.25, 0.13),
            word("self-", 0, 0.27, 0.1, 0.40, 0.13),
            word("attention", 1, 0.1, 0.15, 0.30, 0.18),
            word("layers", 1, 0.32, 0.15, 0.45, 0.18),
        ]);
        let opts = PdfSearchOptions::default();

        for q in ["self-attention", "selfattention", "self attention"] {
            let hits = search_extracted_pages(std::slice::from_ref(&p), q, &opts);
            assert_eq!(hits.len(), 1, "query {q:?} expected 1 hit, got {hits:?}");
            assert_eq!(hits[0].word_range, (1, 3), "query {q:?}");
            assert_eq!(
                hits[0].rects.len(),
                2,
                "query {q:?} must produce 2 per-line highlight rects"
            );
            assert!((hits[0].rects[0][1] - 0.1).abs() < 1e-5);
            assert!((hits[0].rects[1][1] - 0.15).abs() < 1e-5);
        }
    }

    #[test]
    fn expands_latin_ligatures_for_search() {
        let p = page(vec![
            word("\u{FB01}eld", 0, 0.1, 0.1, 0.22, 0.13),
            word("\u{FB02}ow", 0, 0.24, 0.1, 0.34, 0.13),
            word("o\u{FB03}ce", 0, 0.36, 0.1, 0.48, 0.13),
        ]);
        let opts = PdfSearchOptions::default();
        let hits = search_extracted_pages(std::slice::from_ref(&p), "field flow", &opts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].word_range, (0, 2));

        let hits2 = search_extracted_pages(std::slice::from_ref(&p), "office", &opts);
        assert_eq!(hits2.len(), 1);
        assert_eq!(hits2[0].word_range, (2, 3));
    }

    #[test]
    fn folds_greek_final_sigma_and_turkish_dotted_i() {
        let p = page(vec![
            word("λόγος", 0, 0.1, 0.1, 0.25, 0.13),
            word("İstanbul", 0, 0.27, 0.1, 0.45, 0.13),
            word("I\u{0307}zmir", 0, 0.47, 0.1, 0.60, 0.13),
        ]);
        let opts = PdfSearchOptions::default();

        // Greek final sigma <-> medial sigma & uppercase Sigma.
        assert_eq!(
            search_extracted_pages(std::slice::from_ref(&p), "λόγοσ", &opts).len(),
            1
        );
        assert_eq!(
            search_extracted_pages(std::slice::from_ref(&p), "ΛΌΓΟΣ", &opts).len(),
            1
        );

        // Turkish precomposed İ and decomposed I + combining dot above.
        let ist = search_extracted_pages(std::slice::from_ref(&p), "istanbul", &opts);
        assert_eq!(ist.len(), 1);
        assert_eq!(ist[0].word_range, (1, 2));

        let izm = search_extracted_pages(std::slice::from_ref(&p), "izmir", &opts);
        assert_eq!(izm.len(), 1);
        assert_eq!(izm[0].word_range, (2, 3));
    }

    #[test]
    fn respects_whole_word_and_case_sensitivity() {
        let p = page(vec![
            word("attention", 0, 0.1, 0.1, 0.25, 0.13),
            word("inattention", 0, 0.27, 0.1, 0.45, 0.13),
            word("Attention", 0, 0.47, 0.1, 0.62, 0.13),
        ]);

        let whole = PdfSearchOptions {
            whole_word: true,
            ..Default::default()
        };
        assert_eq!(
            search_extracted_pages(std::slice::from_ref(&p), "attention", &whole).len(),
            2
        );

        let exact = PdfSearchOptions {
            case_sensitive: true,
            whole_word: true,
            ..Default::default()
        };
        let hits = search_extracted_pages(std::slice::from_ref(&p), "Attention", &exact);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].word_range, (2, 3));
    }
}
