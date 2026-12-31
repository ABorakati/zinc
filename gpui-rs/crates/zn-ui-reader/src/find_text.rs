//! The text the reader's Find searches, one page at a time.
//!
//! Each page keeps one lowercased copy of its words joined by single spaces, the same words in
//! the document's own spelling, and each word's place on the page. A search is then one plain
//! substring scan per page, and every hit comes back with its highlight boxes and a sentence of
//! context in the document's own spelling, with the matched part marked.
//!
//! Building a page's text costs about as much as one search of it, so the reader builds each
//! page once and keeps it while Find is in use.

use std::ops::Range;

use crate::pdf_engine::{NormalizedRect, SearchMatch, TextWord};
use crate::rtl;
use crate::spacing::has_space_between;

/// Most matches one search keeps: past this the counter shows "2000+".
pub const MAX_FIND_MATCHES: usize = 2000;

/// Words of context kept before a match, when its sentence starts earlier still.
const WORDS_BEFORE: usize = 9;
/// Words of context kept after a match, when its sentence ends later still.
const WORDS_AFTER: usize = 18;
/// Longest context, in bytes; longer runs (broken text layers) are cut around the match.
const MAX_CONTEXT_BYTES: usize = 360;

/// Expand Latin presentation ligatures (`ﬀ–ﬆ`), drop Arabic and Hebrew vowel signs, the letter
/// stretcher `ـ` and invisible joiners, write the Persian and Arabic forms of kaf and yeh alike,
/// drop soft hyphens (`\u{00AD}`) and combining
/// dot-above (`\u{0307}` after Turkish `İ`), and fold Turkish/Greek variants (`İ`/`ı` -> `i`,
/// `ς`/`Σ` -> `σ`) into `out`.
fn push_folded_char(c: char, out: &mut String) {
    match c {
        '\u{00AD}' | '\u{0307}' | '\u{0640}' | '\u{200C}'..='\u{200F}' => {}
        c if rtl::is_mark(c) => {}
        'ك' => out.push('ک'),
        'ي' | 'ى' => out.push('ی'),
        '\u{FB00}' => out.push_str("ff"),
        '\u{FB01}' => out.push_str("fi"),
        '\u{FB02}' => out.push_str("fl"),
        '\u{FB03}' => out.push_str("ffi"),
        '\u{FB04}' => out.push_str("ffl"),
        '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
        'İ' | 'ı' => out.push('i'),
        'ς' | 'Σ' => out.push('σ'),
        other => {
            for lc in other.to_lowercase() {
                if lc != '\u{0307}' {
                    out.push(lc);
                }
            }
        }
    }
}

fn is_line_wrap_hyphen(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    chars.len() >= 2
        && matches!(chars.last(), Some('-' | '\u{2010}' | '\u{2011}'))
        && chars[chars.len() - 2].is_alphabetic()
}

/// Turn what was typed into the text searched for: runs of spaces become one space, Latin
/// ligatures expand, soft hyphens strip, and Turkish/Greek characters fold cleanly.
pub fn normalize_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut before = "";
    for token in raw.split_whitespace() {
        if !before.is_empty() && has_space_between(before, token) {
            out.push(' ');
        }
        before = token;
        for c in token.chars() {
            push_folded_char(c, &mut out);
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Span {
    /// Byte range of the word in [`PageFindText::lower`].
    lower: (u32, u32),
    /// Byte range of the word in [`PageFindText::orig`].
    orig: (u32, u32),
    /// Where the word sits on the page (normalized, top-left), with its line number. `None` for
    /// text that came without positions.
    rect: Option<(NormalizedRect, u32)>,
    /// Index of this word in `PdfDocumentData::page_words[page]`, when built from extracted words.
    word_index: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JoinViewMode {
    /// Standard space-separated words (`"self- attention"` -> also exposes `"self attention"` via `DeHyphenSpaced`).
    AsWrittenSpaced,
    /// End-of-line hyphen glued directly to next line's first word (`"self-attention"`).
    HyphenKept,
    /// End-of-line hyphen stripped and joined (`"selfattention"` / `"transplantation"`).
    HyphenJoined,
    /// End-of-line hyphen replaced by space (`"self attention"`).
    HyphenSpaced,
}

struct SearchView {
    lower: String,
    /// `(lower_start, lower_end)` per span in `PageFindText::spans`.
    bounds: Vec<(u32, u32)>,
}

/// One page's searchable text (with 3-way hyphenated line-break views & ligature folding).
pub struct PageFindText {
    lower: String,
    orig: String,
    spans: Vec<Span>,
    extra_views: Vec<SearchView>,
}

impl PageFindText {
    /// Build from a page's words, keeping where each one is so hits can be highlighted.
    /// `None` when the page has no text.
    pub fn from_words(words: &[TextWord]) -> Option<Self> {
        let mut out = Self::with_capacity(words.len());
        for (idx, w) in words.iter().enumerate() {
            out.push_word(
                &w.text,
                Some((
                    NormalizedRect {
                        x: w.x,
                        y: w.y,
                        w: w.w,
                        h: w.h,
                    },
                    w.line,
                )),
                Some(idx as u32),
            );
        }
        out.build_hyphen_views();
        (!out.spans.is_empty()).then_some(out)
    }

    /// Build from plain text with no positions (hits jump to the page but draw no boxes).
    /// `None` when the text is empty.
    pub fn from_plain(text: &str) -> Option<Self> {
        let mut out = Self::with_capacity(text.len() / 6);
        for (line_idx, line) in text.lines().enumerate() {
            for word in line.split_whitespace() {
                out.push_word_on_line(word, None, None, Some(line_idx as u32));
            }
        }
        out.build_hyphen_views();
        (!out.spans.is_empty()).then_some(out)
    }

    fn with_capacity(words: usize) -> Self {
        Self {
            lower: String::with_capacity(words * 7),
            orig: String::with_capacity(words * 7),
            spans: Vec::with_capacity(words),
            extra_views: Vec::new(),
        }
    }

    fn push_word(
        &mut self,
        text: &str,
        rect: Option<(NormalizedRect, u32)>,
        word_index: Option<u32>,
    ) {
        let line_hint = rect.map(|(_, ln)| ln);
        self.push_word_on_line(text, rect, word_index, line_hint);
    }

    fn push_word_on_line(
        &mut self,
        text: &str,
        rect: Option<(NormalizedRect, u32)>,
        word_index: Option<u32>,
        _line_hint: Option<u32>,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.spans.is_empty() && has_space_between(&self.orig, trimmed) {
            self.lower.push(' ');
            self.orig.push(' ');
        }
        let lo_start = self.lower.len();
        for c in trimmed.chars() {
            push_folded_char(c, &mut self.lower);
        }
        let or_start = self.orig.len();
        self.orig.push_str(trimmed);
        self.spans.push(Span {
            lower: (lo_start as u32, self.lower.len() as u32),
            orig: (or_start as u32, self.orig.len() as u32),
            rect,
            word_index,
        });
    }

    fn build_hyphen_views(&mut self) {
        let has_wrap_hyphen = self.spans.windows(2).any(|pair| {
            let w0 = &self.orig[pair[0].orig.0 as usize..pair[0].orig.1 as usize];
            let next_is_new_line = match (pair[0].rect, pair[1].rect) {
                (Some((_, l0)), Some((_, l1))) => l1 != l0,
                _ => true,
            };
            next_is_new_line && is_line_wrap_hyphen(w0)
        });
        if !has_wrap_hyphen {
            return;
        }
        for mode in [
            JoinViewMode::HyphenKept,
            JoinViewMode::HyphenJoined,
            JoinViewMode::HyphenSpaced,
        ] {
            if mode == JoinViewMode::AsWrittenSpaced {
                continue;
            }
            let mut lower = String::with_capacity(self.lower.len());
            let mut bounds = Vec::with_capacity(self.spans.len());
            let mut glue_prev = false;
            for (i, sp) in self.spans.iter().enumerate() {
                let spaced = i > 0 && self.spans[i - 1].orig.1 < sp.orig.0;
                if spaced && !glue_prev {
                    lower.push(' ');
                }
                let raw_orig = &self.orig[sp.orig.0 as usize..sp.orig.1 as usize];
                let wraps_to_next = i + 1 < self.spans.len() && {
                    let next_sp = &self.spans[i + 1];
                    let diff_line = match (sp.rect, next_sp.rect) {
                        (Some((_, l0)), Some((_, l1))) => l1 != l0,
                        _ => true,
                    };
                    diff_line && is_line_wrap_hyphen(raw_orig)
                };
                let start = lower.len() as u32;
                let base_lower = &self.lower[sp.lower.0 as usize..sp.lower.1 as usize];
                if wraps_to_next {
                    let stripped = base_lower.trim_end_matches(['-', '\u{2010}', '\u{2011}']);
                    match mode {
                        JoinViewMode::HyphenKept => {
                            lower.push_str(stripped);
                            lower.push('-');
                            glue_prev = true;
                        }
                        JoinViewMode::HyphenJoined => {
                            lower.push_str(stripped);
                            glue_prev = true;
                        }
                        JoinViewMode::HyphenSpaced => {
                            lower.push_str(stripped);
                            glue_prev = false;
                        }
                        JoinViewMode::AsWrittenSpaced => unreachable!(),
                    }
                } else {
                    lower.push_str(base_lower);
                    glue_prev = false;
                }
                bounds.push((start, lower.len() as u32));
            }
            self.extra_views.push(SearchView { lower, bounds });
        }
    }

    /// Append to `out` every place `needle` (from [`normalize_query`]) occurs on this page, in
    /// reading order, stopping once `out` holds `limit` matches.
    pub fn search(&self, page: usize, needle: &str, out: &mut Vec<SearchMatch>, limit: usize) {
        if needle.is_empty() || out.len() >= limit {
            return;
        }
        if self.extra_views.is_empty() {
            let mut from = 0usize;
            while out.len() < limit && from < self.lower.len() {
                let Some(rel) = self.lower[from..].find(needle) else {
                    break;
                };
                let start = from + rel;
                let end = start + needle.len();
                from = end;

                let first = self.spans.partition_point(|s| s.lower.1 as usize <= start);
                if first >= self.spans.len() {
                    break;
                }
                let last = self
                    .spans
                    .partition_point(|s| (s.lower.0 as usize) < end)
                    .saturating_sub(1)
                    .max(first);

                let rects = self.match_rects(first, last, start, end);
                let (snippet, snippet_match) = self.context(first, last, start, end);
                let word_range = match (self.spans[first].word_index, self.spans[last].word_index) {
                    (Some(w0), Some(w1)) => Some(w0..(w1.saturating_add(1))),
                    _ => None,
                };
                out.push(SearchMatch {
                    page,
                    rects,
                    snippet,
                    snippet_match,
                    word_range,
                });
            }
            return;
        }

        // Multi-view 3-way hyphen search: collect hits across primary + hyphen views and
        // deduplicate by covered `(first, last, start_char_in_first)` in reading order.
        let mut candidates: Vec<(usize, usize, SearchMatch)> = Vec::new();
        let mut seen_spans: std::collections::HashSet<(usize, usize)> =
            std::collections::HashSet::new();

        self.collect_view_hits(
            page,
            needle,
            &self.lower,
            None,
            &mut seen_spans,
            &mut candidates,
        );
        for view in &self.extra_views {
            self.collect_view_hits(
                page,
                needle,
                &view.lower,
                Some(&view.bounds),
                &mut seen_spans,
                &mut candidates,
            );
        }
        candidates.sort_by_key(|(first, last, _)| (*first, *last));
        for (_, _, hit) in candidates {
            if out.len() >= limit {
                break;
            }
            out.push(hit);
        }
    }

    fn collect_view_hits(
        &self,
        page: usize,
        needle: &str,
        view_lower: &str,
        custom_bounds: Option<&[(u32, u32)]>,
        seen_spans: &mut std::collections::HashSet<(usize, usize)>,
        candidates: &mut Vec<(usize, usize, SearchMatch)>,
    ) {
        let span_len = self.spans.len();
        let bound_of = |idx: usize| -> (u32, u32) {
            match custom_bounds {
                Some(b) => b[idx],
                None => self.spans[idx].lower,
            }
        };
        let mut from = 0usize;
        while from < view_lower.len() {
            let Some(rel) = view_lower[from..].find(needle) else {
                break;
            };
            let start = from + rel;
            let end = start + needle.len();
            from = end;

            let mut first = 0usize;
            while first < span_len && (bound_of(first).1 as usize) <= start {
                first += 1;
            }
            if first >= span_len {
                break;
            }
            let mut last = first;
            while last + 1 < span_len && (bound_of(last + 1).0 as usize) < end {
                last += 1;
            }
            if !seen_spans.insert((first, last)) {
                continue;
            }

            let rects = self.match_rects_with_view(first, last, start, end, view_lower, &bound_of);
            // Map start/end back into primary `self.lower` offsets for `context()`.
            let p_start = (self.spans[first].lower.0 as usize)
                .saturating_add(start.saturating_sub(bound_of(first).0 as usize))
                .min(self.spans[first].lower.1 as usize);
            let p_end = if end >= bound_of(last).1 as usize {
                self.spans[last].lower.1 as usize
            } else {
                (self.spans[last].lower.0 as usize)
                    .saturating_add(end.saturating_sub(bound_of(last).0 as usize))
                    .min(self.spans[last].lower.1 as usize)
            };
            let (snippet, snippet_match) = self.context(first, last, p_start, p_end);
            let word_range = match (self.spans[first].word_index, self.spans[last].word_index) {
                (Some(w0), Some(w1)) => Some(w0..(w1.saturating_add(1))),
                _ => None,
            };
            candidates.push((
                first,
                last,
                SearchMatch {
                    page,
                    rects,
                    snippet,
                    snippet_match,
                    word_range,
                },
            ));
        }
    }

    /// One highlight box per line the match covers, cut to the matched letters at both ends.
    fn match_rects(
        &self,
        first: usize,
        last: usize,
        start: usize,
        end: usize,
    ) -> Vec<NormalizedRect> {
        self.match_rects_with_view(first, last, start, end, &self.lower, &|idx| {
            self.spans[idx].lower
        })
    }

    fn match_rects_with_view(
        &self,
        first: usize,
        last: usize,
        start: usize,
        end: usize,
        view_lower: &str,
        bound_of: &dyn Fn(usize) -> (u32, u32),
    ) -> Vec<NormalizedRect> {
        let mut rects: Vec<NormalizedRect> = Vec::new();
        let mut cur_line: Option<(u32, NormalizedRect)> = None;
        for (idx, sp) in self.spans[first..=last].iter().enumerate() {
            let Some((w, line)) = sp.rect else {
                continue;
            };
            let (b0, b1) = bound_of(first + idx);
            let (ws, we) = (b0 as usize, b1 as usize);
            let word = &view_lower[ws..we];
            let total = word.chars().count().max(1) as f32;
            let ov_start = start.max(ws) - ws;
            let ov_end = end.min(we) - ws;
            let c0 = if word.is_char_boundary(ov_start) {
                word[..ov_start].chars().count() as f32
            } else {
                0.0
            };
            let c1 = if word.is_char_boundary(ov_end) {
                word[..ov_end].chars().count() as f32
            } else {
                total
            };
            let f0 = (c0 / total).clamp(0.0, 1.0);
            let f1 = (c1 / total).clamp(f0, 1.0);
            // The first letter of a word from right to left stands at its right end.
            let from_left = if rtl::has_rtl(word) { 1.0 - f1 } else { f0 };
            let x = (w.x + w.w * from_left).clamp(0.0, 1.0);
            let width = (w.w * (f1 - f0)).max(0.004).min(1.0 - x);
            let y = w.y.clamp(0.0, 1.0);
            let h = w.h.max(0.008).min(1.0 - y);

            match cur_line.as_mut() {
                Some((ln, r)) if *ln == line => {
                    let x2 = (r.x + r.w).max(x + width);
                    let y1 = r.y.min(y);
                    let y2 = (r.y + r.h).max(y + h);
                    r.x = r.x.min(x);
                    r.y = y1;
                    r.w = (x2 - r.x).max(0.004);
                    r.h = (y2 - y1).max(0.008);
                }
                _ => {
                    if let Some((_, done)) = cur_line.take() {
                        rects.push(done);
                    }
                    cur_line = Some((line, NormalizedRect { x, y, w: width, h }));
                }
            }
        }
        if let Some((_, done)) = cur_line {
            rects.push(done);
        }
        rects
    }

    /// The match's sentence (or a window of words around it when the sentence is long), in the
    /// document's own spelling, and the byte range of the matched text inside it.
    fn context(
        &self,
        first: usize,
        last: usize,
        start: usize,
        end: usize,
    ) -> (String, Range<usize>) {
        let word = |i: usize| {
            let s = &self.spans[i];
            &self.orig[s.orig.0 as usize..s.orig.1 as usize]
        };

        // Back to the start of the sentence, at most WORDS_BEFORE words.
        let mut a = first;
        while a > 0 && first - a < WORDS_BEFORE && !ends_sentence(word(a - 1)) {
            a -= 1;
        }
        // On to the end of the sentence, at most WORDS_AFTER words.
        let mut b = last;
        while b + 1 < self.spans.len() && b - last < WORDS_AFTER && !ends_sentence(word(b)) {
            b += 1;
        }

        let mut base = self.spans[a].orig.0 as usize;
        let mut stop = self.spans[b].orig.1 as usize;
        let m_start = self.orig_offset(first, start, false);
        let m_end = self.orig_offset(last, end, true).max(m_start);

        // Keep runaway "words" (no spaces in a broken text layer) to a readable length.
        if stop - base > MAX_CONTEXT_BYTES {
            base = floor_boundary(
                &self.orig,
                base.max(m_start.saturating_sub(MAX_CONTEXT_BYTES / 3)),
            );
            stop = ceil_boundary(
                &self.orig,
                stop.min(m_end + MAX_CONTEXT_BYTES * 2 / 3).max(m_end),
            );
        }

        let lead = base > 0
            && !(base == self.spans[a].orig.0 as usize && (a == 0 || ends_sentence(word(a - 1))));
        let trail = stop < self.orig.len()
            && !(stop == self.spans[b].orig.1 as usize && ends_sentence(word(b)));

        let mut snippet = String::with_capacity(stop - base + 8);
        if lead {
            snippet.push('…');
        }
        let offset = snippet.len();
        snippet.push_str(&self.orig[base..stop]);
        if trail {
            snippet.push('…');
        }
        let range = (m_start - base + offset)..(m_end - base + offset);
        (snippet, range)
    }

    /// The byte in [`Self::orig`] that matches byte `lower_off` of [`Self::lower`] inside word
    /// `span`. When lowercasing changed the word's letter count, falls back to the word's start
    /// (`at_end == false`) or end (`at_end == true`).
    fn orig_offset(&self, span: usize, lower_off: usize, at_end: bool) -> usize {
        let s = &self.spans[span];
        let (ls, le) = (s.lower.0 as usize, s.lower.1 as usize);
        let (os, oe) = (s.orig.0 as usize, s.orig.1 as usize);
        if lower_off <= ls {
            return os;
        }
        if lower_off >= le {
            return oe;
        }
        let lw = &self.lower[ls..le];
        let ow = &self.orig[os..oe];
        let rel = lower_off - ls;
        if !lw.is_char_boundary(rel) || lw.chars().count() != ow.chars().count() {
            return if at_end { oe } else { os };
        }
        let chars = lw[..rel].chars().count();
        os + ow.char_indices().nth(chars).map_or(ow.len(), |(i, _)| i)
    }
}

/// Whether `word` ends a sentence: it ends in `.`, `?` or `!` (before any closing quote or
/// bracket) and is not a common abbreviation such as "e.g.", "Fig." or "et al.".
fn ends_sentence(word: &str) -> bool {
    let core = word.trim_end_matches(['"', '\'', ')', ']', '}', '”', '’', '»']);
    let Some(last) = core.chars().last() else {
        return false;
    };
    match last {
        '?' | '!' | '؟' | '۔' => true,
        '.' => {
            let stem = core.trim_end_matches('.');
            if stem.is_empty() || stem.contains('.') {
                // "...", "e.g.", "i.e.", "U.S."
                return stem.is_empty() && core.len() >= 3;
            }
            let letters = stem.chars().filter(|c| c.is_alphabetic()).count();
            let first_upper = stem.chars().next().is_some_and(char::is_uppercase);
            if first_upper && letters <= 3 && stem.chars().all(char::is_alphabetic) {
                // "Fig.", "Eq.", "Dr.", "A."
                return false;
            }
            let lower = stem.to_lowercase();
            !matches!(
                lower.as_str(),
                "al" | "vs"
                    | "cf"
                    | "eq"
                    | "eqs"
                    | "fig"
                    | "figs"
                    | "ref"
                    | "refs"
                    | "no"
                    | "nos"
                    | "vol"
                    | "pp"
                    | "p"
                    | "ch"
                    | "sec"
                    | "approx"
                    | "resp"
                    | "ca"
                    | "viz"
                    | "ibid"
                    | "op"
                    | "cit"
                    | "ed"
                    | "eds"
                    | "thm"
                    | "prop"
                    | "lem"
                    | "cor"
                    | "def"
                    | "rem"
                    | "ex"
            )
        }
        _ => false,
    }
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<TextWord> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, t)| TextWord {
                text: t.to_owned(),
                x: (i % 10) as f32 * 0.09,
                y: (i / 10) as f32 * 0.03,
                w: 0.08,
                h: 0.02,
                line: (i / 10) as u32,
                vertical: false,
                style: Default::default(),
            })
            .collect()
    }

    fn find(text: &str, query: &str) -> Vec<SearchMatch> {
        let page = PageFindText::from_words(&words(text)).expect("page has text");
        let mut out = Vec::new();
        page.search(0, &normalize_query(query), &mut out, MAX_FIND_MATCHES);
        out
    }

    fn marked(m: &SearchMatch) -> &str {
        &m.snippet[m.snippet_match.clone()]
    }

    #[test]
    fn context_is_the_matches_sentence_in_the_documents_own_spelling() {
        let hits = find(
            "Earlier work failed. The Riemann Hypothesis remains open today. Later text follows.",
            "riemann",
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].snippet,
            "The Riemann Hypothesis remains open today."
        );
        assert_eq!(marked(&hits[0]), "Riemann");
        assert_eq!(hits[0].rects.len(), 1);
    }

    #[test]
    fn partial_words_and_phrases_mark_exactly_the_matched_letters() {
        let hits = find(
            "We study perioperative care and Enhanced  Recovery after surgery.",
            "PERIOPER",
        );
        assert_eq!(marked(&hits[0]), "perioper");

        let phrase = find(
            "We study perioperative care and Enhanced Recovery after surgery.",
            "enhanced   recovery",
        );
        assert_eq!(phrase.len(), 1);
        assert_eq!(marked(&phrase[0]), "Enhanced Recovery");
    }

    #[test]
    fn long_sentences_are_cut_with_ellipses_around_the_match() {
        let long: Vec<String> = (0..60).map(|i| format!("w{i}")).collect();
        let text = format!("{} target {}", long[..30].join(" "), long[30..].join(" "));
        let hits = find(&text, "target");
        let m = &hits[0];
        assert!(
            m.snippet.starts_with('…') && m.snippet.ends_with('…'),
            "{}",
            m.snippet
        );
        assert_eq!(marked(m), "target");
        assert!(m.snippet.split_whitespace().count() <= WORDS_BEFORE + WORDS_AFTER + 1);
    }

    #[test]
    fn abbreviations_do_not_end_the_sentence() {
        let hits = find(
            "Done. In Fig. 3 Smith et al. prove the bound, e.g. here.",
            "bound",
        );
        assert_eq!(
            hits[0].snippet,
            "In Fig. 3 Smith et al. prove the bound, e.g. here."
        );
    }

    #[test]
    fn every_occurrence_is_found_in_order_and_the_limit_is_kept() {
        let text = "x ".repeat(50);
        let hits = find(&text, "x");
        assert_eq!(hits.len(), 50);
        let page = PageFindText::from_words(&words(&text)).unwrap();
        let mut out = Vec::new();
        page.search(3, "x", &mut out, 7);
        assert_eq!(out.len(), 7);
        assert!(out.iter().all(|m| m.page == 3));
    }

    #[test]
    fn case_changes_that_alter_length_still_mark_the_whole_word() {
        // "İ" lowercases to two characters, so letter positions no longer line up.
        let hits = find("Visit İstanbul now.", "stanbul");
        assert_eq!(hits.len(), 1);
        assert!(marked(&hits[0]).contains("stanbul"));
    }

    #[test]
    fn plain_text_pages_match_without_boxes() {
        let page = PageFindText::from_plain("Line one.\nSecond line here.").unwrap();
        let mut out = Vec::new();
        page.search(2, "second", &mut out, 10);
        assert_eq!(out.len(), 1);
        assert!(out[0].rects.is_empty());
        assert_eq!(out[0].snippet, "Second line here.");
        assert_eq!(marked(&out[0]), "Second");
    }

    #[test]
    fn three_way_hyphenated_line_break_and_ligatures_match_across_lines() {
        let w = vec![
            TextWord {
                text: "Modern".into(),
                x: 0.10,
                y: 0.10,
                w: 0.12,
                h: 0.02,
                line: 0,
                vertical: false,
                style: Default::default(),
            },
            TextWord {
                text: "self-".into(),
                x: 0.24,
                y: 0.10,
                w: 0.10,
                h: 0.02,
                line: 0,
                vertical: false,
                style: Default::default(),
            },
            TextWord {
                text: "attention".into(),
                x: 0.10,
                y: 0.14,
                w: 0.16,
                h: 0.02,
                line: 1,
                vertical: false,
                style: Default::default(),
            },
            TextWord {
                text: "ﬁelds".into(),
                x: 0.28,
                y: 0.14,
                w: 0.10,
                h: 0.02,
                line: 1,
                vertical: false,
                style: Default::default(),
            },
        ];
        let page = PageFindText::from_words(&w).unwrap();
        for q in ["self-attention", "selfattention", "self attention"] {
            let mut hits = Vec::new();
            page.search(0, &normalize_query(q), &mut hits, 10);
            assert_eq!(hits.len(), 1, "query {q:?} should match hyphen wrap");
            assert_eq!(hits[0].rects.len(), 2, "query {q:?} should highlight both lines");
        }
        let mut lig_hits = Vec::new();
        page.search(0, &normalize_query("fields"), &mut lig_hits, 10);
        assert_eq!(lig_hits.len(), 1);
    }
}
