//! Page layout: group words into lines, drop running headers, footers, page numbers and
//! margin stamps, and find headings, displayed equations and paragraph breaks.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::symbols::{is_math_char, is_relation_or_big_operator};

/// A word as the PDF reader extracted it.
pub trait PlacedWord {
    /// The word's text.
    fn text(&self) -> &str;
    /// Top-left box `(x, y, w, h)` in page units from 0 to 1.
    fn rect(&self) -> (f32, f32, f32, f32);
    /// Line number on its page (words on one line share it).
    fn line(&self) -> u32;
    /// True when the word came from rotated vertical text (e.g., 90/270-degree margin stamp).
    fn is_vertical(&self) -> bool {
        false
    }
}

/// A line of words produced by external layout analysis (e.g. XY-Cut++).
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutLine {
    /// Original indices into the page's `words: &[W]` slice, in reading order.
    pub word_indices: Vec<usize>,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Optional pre-assembled line text; if empty, joined from `word_indices`.
    pub text: String,
    /// True when layout analysis detected a structural region/sidebar break before this line.
    pub force_break: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    Body,
    /// Running header or footer, page number, line number or margin stamp: never read.
    Furniture,
    Heading,
    Equation,
}

#[derive(Debug, Clone)]
pub(crate) struct Line {
    pub page: usize,
    /// Original word indices on the page, in reading order (may be non-contiguous).
    pub words: Vec<usize>,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
    pub kind: LineKind,
    /// Equation number at the right of a displayed equation, as printed ("(3.2)").
    pub label: Option<String>,
    /// A new paragraph starts with this line.
    pub para_before: bool,
    /// Layout analysis detected a structural region/sidebar break before this line.
    pub force_break: bool,
}

impl Line {
    fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }
    fn ends_sentence(&self) -> bool {
        let t = self.text.trim_end_matches(['"', '”', '’', ')', ']']);
        t.ends_with(['.', '?', '!', ':'])
    }
    /// Ends with a full stop (or ? or !), not a colon.
    fn ends_full_stop(&self) -> bool {
        let t = self.text.trim_end_matches(['"', '”', '’', ')', ']']);
        t.ends_with(['.', '?', '!'])
    }
}

/// A word set on a raised or lowered baseline (a subscript or superscript) right after the
/// line so far: the PDF starts a new line for it, but it is part of the same printed line.
fn continues_line(l: &Line, x: f32, y: f32, h: f32) -> bool {
    let overlap = l.y1.min(y + h) - l.y0.max(y);
    let shorter = h.min(l.y1 - l.y0).max(1e-4);
    overlap >= shorter * 0.3 && x >= l.x0 && x - l.x1 <= 0.02
}

/// Group a page's non-vertical words into lines.
fn page_lines<W: PlacedWord>(page: usize, words: &[W]) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if w.is_vertical() {
            continue;
        }
        let (x, y, ww, hh) = w.rect();
        let same = lines.last().is_some_and(|l| {
            l.words
                .first()
                .and_then(|&first| words.get(first))
                .is_some_and(|fw| fw.line() == w.line())
                || continues_line(l, x, y, hh)
        });
        if same {
            if let Some(l) = lines.last_mut() {
                l.words.push(i);
                l.x0 = l.x0.min(x);
                l.y0 = l.y0.min(y);
                l.x1 = l.x1.max(x + ww);
                l.y1 = l.y1.max(y + hh);
                l.text.push(' ');
                l.text.push_str(w.text());
            }
        } else {
            lines.push(Line {
                page,
                words: vec![i],
                x0: x,
                y0: y,
                x1: x + ww,
                y1: y + hh,
                text: w.text().to_owned(),
                kind: LineKind::Body,
                label: None,
                para_before: false,
                force_break: false,
            });
        }
    }
    lines
}

/// Text with digits folded, so "Page 3" and "Page 4" share one key.
fn furniture_key(text: &str) -> String {
    let mut key = String::with_capacity(text.len());
    let mut last_hash = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_digit() {
            if !last_hash {
                key.push('#');
            }
            last_hash = true;
        } else if c.is_whitespace() {
            if !key.ends_with(' ') {
                key.push(' ');
            }
            last_hash = false;
        } else {
            key.push(c);
            last_hash = false;
        }
    }
    key.trim().to_owned()
}

fn is_page_number(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    let t = t.strip_prefix("page").map(str::trim).unwrap_or(&t);
    let parts: Vec<&str> = t
        .split(|c: char| c.is_whitespace() || c == '/')
        .filter(|p| !p.is_empty() && *p != "of")
        .collect();
    !parts.is_empty()
        && parts.len() <= 2
        && parts.iter().all(|p| {
            p.chars().all(|c| c.is_ascii_digit())
                || (p.len() <= 6 && p.chars().all(|c| matches!(c, 'i' | 'v' | 'x' | 'l' | 'c')))
        })
}

const TOP_ZONE: f32 = 0.085;
const BOTTOM_ZONE: f32 = 0.915;

fn in_margin_zone(l: &Line) -> bool {
    l.y1 < TOP_ZONE || l.y0 > BOTTOM_ZONE
}

pub(crate) fn layout_line_in_margin_zone(l: &LayoutLine) -> bool {
    l.y1 < TOP_ZONE || l.y0 > BOTTOM_ZONE
}

pub(crate) fn join_layout_line_text<W: PlacedWord>(words: &[W], indices: &[usize]) -> String {
    let mut cap = 0usize;
    let mut count = 0usize;
    for &idx in indices {
        if let Some(w) = words.get(idx) {
            cap += w.text().len();
            count += 1;
        }
    }
    if count > 1 {
        cap += count - 1;
    }
    let mut joined = String::with_capacity(cap);
    let mut first = true;
    for &idx in indices {
        if let Some(w) = words.get(idx) {
            if !first {
                joined.push(' ');
            }
            joined.push_str(w.text());
            first = false;
        }
    }
    joined
}

/// Mark running headers and footers, page numbers, line numbers and margin stamps
/// on `lines[..own]`, using all `lines` (which may include nearby margin lines) to detect
/// repeating headers and footers.
fn mark_furniture(lines: &mut [Line], own: usize, page_count: usize) {
    let mut pages_with_key: HashMap<String, HashSet<usize>> = HashMap::new();
    for l in lines.iter().filter(|l| in_margin_zone(l)) {
        pages_with_key
            .entry(furniture_key(&l.text))
            .or_default()
            .insert(l.page);
    }
    for l in &mut lines[..own] {
        let in_margin = in_margin_zone(l);
        let digits_only = l.text.chars().all(|c| c.is_ascii_digit() || c.is_whitespace());
        let repeated = page_count >= 2
            && in_margin
            && pages_with_key
                .get(&furniture_key(&l.text))
                .is_some_and(|p| p.len() >= 2);
        let page_number = in_margin && is_page_number(&l.text);
        let line_number = digits_only && (l.x1 < 0.1 || l.x0 > 0.9);
        if repeated || page_number || line_number {
            l.kind = LineKind::Furniture;
            continue;
        }
        let lower = l.text.to_lowercase();
        let stamp = lower.starts_with("arxiv:")
            || (in_margin && lower.contains("downloaded from"));
        if stamp {
            l.kind = LineKind::Furniture;
        }
    }
}

/// Short words that stay in a displayed equation without making it prose.
const MATH_WORDS: &[&str] = &[
    "sin", "cos", "tan", "log", "ln", "exp", "lim", "max", "min", "sup", "inf", "det", "dim", "ker",
    "deg", "mod", "gcd", "arg", "sgn", "tr", "for", "and", "if", "where", "with", "all", "otherwise",
    "or", "when",
];

/// Short words of running text: a line with several of them is prose with mathematics in it,
/// not a displayed equation ("We may set n = p and rewrite").
pub(crate) const PROSE_WORDS: &[&str] = &[
    "we", "may", "set", "let", "be", "is", "as", "at", "by", "in", "of", "on", "to", "so", "the",
    "then", "have", "has", "are", "it", "its", "any", "each", "now", "get", "can", "one", "an",
    "not", "but", "see", "use", "our", "us", "was", "who", "how", "why", "two", "per", "via",
];

fn is_equation_label(word: &str) -> bool {
    let Some(inner) = word.strip_prefix('(').and_then(|w| w.strip_suffix(')')) else {
        return false;
    };
    let inner = inner.trim_start_matches(|c: char| c.is_ascii_uppercase());
    !inner.is_empty()
        && inner.chars().next().is_some_and(|c| c.is_ascii_digit())
        && inner
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c.is_ascii_lowercase() || c == '′')
        && inner.len() <= 8
}

/// Is this line a displayed equation? Returns the equation number when it has one.
fn equation_line(text: &str) -> Option<Option<String>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let (label, body) = match words.split_last() {
        Some((last, rest)) if is_equation_label(last) && !rest.is_empty() => {
            (Some(last.trim_matches(['(', ')']).to_owned()), rest)
        }
        _ => (None, &words[..]),
    };
    let body_text = body.join(" ");
    let math_chars = body_text.chars().filter(|c| is_math_char(*c)).count();
    if math_chars == 0 {
        return None;
    }
    let has_relation = body_text.chars().any(is_relation_or_big_operator);
    let prose_words = body
        .iter()
        .map(|w| w.trim_matches(|c: char| !c.is_alphabetic()))
        .filter(|w| {
            let lower = w.to_lowercase();
            w.chars().all(|c| c.is_ascii_alphabetic())
                && ((w.chars().count() >= 4 && !MATH_WORDS.contains(&lower.as_str()))
                    || PROSE_WORDS.contains(&lower.as_str()))
        })
        .count();
    let letters = body_text.chars().filter(|c| c.is_alphabetic()).count().max(1);
    let dense = math_chars * 3 >= letters;
    let is_eq = (has_relation && prose_words <= 1 && (dense || body.len() <= 8))
        || (label.is_some() && prose_words <= 2);
    is_eq.then_some(label)
}

const HEADING_WORDS: &[&str] = &[
    "abstract",
    "introduction",
    "background",
    "methods",
    "materials and methods",
    "results",
    "discussion",
    "conclusion",
    "conclusions",
    "acknowledgements",
    "acknowledgments",
    "references",
    "bibliography",
    "appendix",
    "keywords",
    "contents",
    "summary",
    "related work",
    "preliminaries",
    "notation",
    "proof",
];

fn is_section_number(word: &str) -> bool {
    let w = word.trim_end_matches('.');
    if w.is_empty() || w.len() > 8 {
        return false;
    }
    let numeric = w.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let lettered = w.len() == 1 && w.chars().all(|c| c.is_ascii_uppercase()) && word.ends_with('.');
    let appendix = w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && w.len() >= 3
        && w[1..].starts_with('.')
        && w[2..].split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let roman = word.ends_with('.')
        && w.len() <= 5
        && w.chars().all(|c| matches!(c, 'I' | 'V' | 'X'));
    numeric || lettered || appendix || roman
}

fn heading_line(text: &str, width_ratio: f32) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() || words.len() > 12 || text.ends_with([',', ';']) {
        return false;
    }
    let lower = text.trim().trim_end_matches(['.', ':']).to_lowercase();
    let after_number = match words.first() {
        Some(first) if is_section_number(first) && words.len() >= 2 => words[1..].join(" "),
        _ => String::new(),
    };
    if HEADING_WORDS.contains(&lower.as_str())
        || HEADING_WORDS.contains(&after_number.trim_end_matches(['.', ':']).to_lowercase().as_str())
    {
        return true;
    }
    if text.ends_with('.') || width_ratio > 0.75 {
        return false;
    }
    let numbered = !after_number.is_empty()
        && after_number.chars().next().is_some_and(char::is_uppercase)
        && !after_number.ends_with(['.', ':']);
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    let all_caps = letters.len() >= 4 && letters.iter().all(|c| c.is_uppercase());
    numbered || all_caps
}

fn median(mut v: Vec<f32>) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

/// Local window of up to 6 lines on each side of `i`, bounded by `force_break` region boundaries.
fn region_window(lines: &[Line], i: usize) -> Range<usize> {
    let min_lo = i.saturating_sub(6);
    let mut lo = i;
    while lo > min_lo && !lines[lo].force_break {
        lo -= 1;
    }
    let max_hi = (i + 7).min(lines.len());
    let mut hi = i + 1;
    while hi < max_hi && !lines[hi].force_break {
        hi += 1;
    }
    lo..hi
}

/// Classify lines on one page and mark paragraph starts.
fn mark_structure(lines: &mut [Line]) {
    let body_heights: Vec<f32> = lines
        .iter()
        .filter(|l| l.kind == LineKind::Body && l.words.len() >= 3)
        .map(Line::height)
        .collect();
    let lh = median(body_heights).unwrap_or(0.012).max(0.004);
    let steps: Vec<f32> = lines
        .windows(2)
        .filter(|w| {
            w[0].kind == LineKind::Body
                && w[1].kind == LineKind::Body
                && !w[1].force_break
        })
        .map(|w| w[1].y0 - w[0].y0)
        .filter(|d| *d > lh * 0.5 && *d < lh * 3.0)
        .collect();
    let step = median(steps).unwrap_or(lh * 1.25);
    let widest = lines
        .iter()
        .filter(|l| l.kind == LineKind::Body)
        .map(|l| l.x1 - l.x0)
        .fold(0.0f32, f32::max)
        .max(0.05);

    // Local column width per line (bounded by region breaks and column x0), falling back to `widest`
    // for isolated/centered lines so multi-column and sidebar headings use their column's width.
    let n = lines.len();
    let col_widths: Vec<f32> = (0..n)
        .map(|i| {
            let win = region_window(lines, i);
            let x0 = lines[i].x0;
            let other_max = (win.start..win.end)
                .filter(|&j| {
                    j != i
                        && lines[j].kind == LineKind::Body
                        && (lines[j].x0 - x0).abs() < 0.12
                })
                .map(|j| lines[j].x1 - lines[j].x0)
                .fold(0.0f32, f32::max);
            if other_max > 0.0 {
                other_max.max(lines[i].x1 - x0).max(0.05)
            } else {
                widest
            }
        })
        .collect();

    for (l, &col_w) in lines.iter_mut().zip(&col_widths) {
        if l.kind != LineKind::Body {
            continue;
        }
        if let Some(label) = equation_line(&l.text) {
            l.kind = LineKind::Equation;
            l.label = label;
        } else if heading_line(&l.text, (l.x1 - l.x0) / col_w) {
            l.kind = LineKind::Heading;
        }
    }

    // Right edge of the column each line sits in, from full-looking lines nearby in the same region.
    let right_edges: Vec<f32> = (0..n)
        .map(|i| {
            let win = region_window(lines, i);
            lines[win]
                .iter()
                .filter(|o| o.kind == LineKind::Body && (o.x0 - lines[i].x0).abs() < 0.12)
                .map(|o| o.x1)
                .fold(lines[i].x1, f32::max)
        })
        .collect();

    let mut prev: Option<usize> = None;
    let mut pending_force_break = false;
    for i in 0..n {
        if lines[i].force_break {
            pending_force_break = true;
        }
        if lines[i].kind == LineKind::Furniture {
            continue;
        }
        let force_break = std::mem::take(&mut pending_force_break);
        let Some(p) = prev else {
            lines[i].para_before = force_break;
            prev = Some(i);
            continue;
        };
        let a = &lines[p];
        let b = &lines[i];
        // A displayed equation inside a sentence ("we have" ... "where") stays in its
        // paragraph; headings, and anything after a sentence ends, start a new one.
        let maths_turn = matches!(
            (a.kind, b.kind),
            (LineKind::Body, LineKind::Equation)
                | (LineKind::Equation, LineKind::Body)
                | (LineKind::Equation, LineKind::Equation)
        );
        let new_block = (a.kind != b.kind && !(maths_turn && !a.ends_full_stop()))
            || matches!(b.kind, LineKind::Heading)
            || matches!(a.kind, LineKind::Heading)
            || (b.kind == LineKind::Equation && a.label.is_some());
        let gap = b.y0 - a.y0;
        let big_gap = gap > step * 1.7;
        let column_jump = gap < -lh;
        let short = right_edges[p] - a.x1 > 0.06;
        let indented = b.x0 > a.x0 + 0.012 && !column_jump;
        let para = force_break
            || new_block
            || (a.ends_sentence() && (short || indented || big_gap))
            || (big_gap && !column_jump && !a.text.ends_with(['-', ',']));
        lines[i].para_before = para;
        prev = Some(i);
    }
}

/// One page's lines, classified. `nearby` are the words of pages around it (before and
/// after), used only to recognise running headers and footers that repeat from page to page.
pub(crate) fn analyse_page<W: PlacedWord>(page: usize, words: &[W], nearby: &[&[W]]) -> Vec<Line> {
    let mut all = page_lines(page, words);
    let own = all.len();
    for (k, other) in nearby.iter().enumerate() {
        // Stand-in page numbers: they only need to differ from `page` and from each other.
        let stand_in = usize::MAX - k;
        all.extend(page_lines(stand_in, other).into_iter().filter(in_margin_zone));
    }
    mark_furniture(&mut all, own, 1 + nearby.len());
    all.truncate(own);
    mark_structure(&mut all);
    all
}

/// Classify pre-analyzed layout lines (e.g. from XY-Cut++) on one page.
/// `nearby_lines` are the layout lines of pages around it, used only to recognise running headers
/// and footers that repeat from page to page.
pub(crate) fn analyse_analyzed_page<W: PlacedWord>(
    page: usize,
    words: &[W],
    lines: &[LayoutLine],
    nearby_lines: &[&[LayoutLine]],
) -> Vec<Line> {
    let mut all = Vec::with_capacity(lines.len());
    for l in lines {
        if l.word_indices.is_empty() {
            continue;
        }
        let mut valid_words = Vec::with_capacity(l.word_indices.len());
        for &idx in &l.word_indices {
            if idx < words.len() {
                valid_words.push(idx);
            }
        }
        if valid_words.is_empty() {
            continue;
        }
        let text = if !l.text.is_empty() {
            l.text.clone()
        } else {
            join_layout_line_text(words, &valid_words)
        };
        all.push(Line {
            page,
            words: valid_words,
            x0: l.x0,
            y0: l.y0,
            x1: l.x1,
            y1: l.y1,
            text,
            kind: LineKind::Body,
            label: None,
            para_before: false,
            force_break: l.force_break,
        });
    }
    let own = all.len();
    for (k, other) in nearby_lines.iter().enumerate() {
        let stand_in = usize::MAX - k;
        for l in *other {
            if layout_line_in_margin_zone(l) && !l.text.is_empty() {
                all.push(Line {
                    page: stand_in,
                    words: Vec::new(),
                    x0: l.x0,
                    y0: l.y0,
                    x1: l.x1,
                    y1: l.y1,
                    text: l.text.clone(),
                    kind: LineKind::Body,
                    label: None,
                    para_before: false,
                    force_break: false,
                });
            }
        }
    }
    mark_furniture(&mut all, own, 1 + nearby_lines.len());
    all.truncate(own);
    mark_structure(&mut all);
    all
}

/// Whether the first line of a page starts a new paragraph, given the last line read before
/// it: a page turn starts one only when the last line closed one (or the new page begins with a
/// structural region break).
pub(crate) fn mark_page_turn(last: Option<&Line>, lines: &mut [Line]) {
    if let Some(last) = last {
        let mut saw_force_break = false;
        for first in lines.iter_mut() {
            if first.force_break {
                saw_force_break = true;
            }
            if first.kind == LineKind::Furniture {
                continue;
            }
            let short_end = last.x1 < 0.6 && last.ends_sentence();
            first.para_before = saw_force_break
                || first.kind != LineKind::Body
                || last.kind != LineKind::Body
                || short_end;
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_numbers_and_keys() {
        assert!(is_page_number("12"));
        assert!(is_page_number("Page 3 of 10"));
        assert!(is_page_number("iv"));
        assert!(!is_page_number("Results"));
        assert_eq!(furniture_key("Journal of X 12 (2020) 34"), "journal of x # (#) #");
    }

    #[test]
    fn equations_are_found() {
        assert_eq!(equation_line("E = mc² (1)"), Some(Some("1".into())));
        assert_eq!(equation_line("f(x) = ∑ aₙ xⁿ (2.3)"), Some(Some("2.3".into())));
        assert_eq!(equation_line("a ≤ b + c"), Some(None));
        assert_eq!(equation_line("We show that the bound holds = for all"), None);
        assert_eq!(equation_line("The results in (3) are good."), None);
    }

    #[test]
    fn headings_are_found() {
        assert!(heading_line("1 Introduction", 0.3));
        assert!(heading_line("2.3 Proof of the main theorem", 0.5));
        assert!(heading_line("References", 0.2));
        assert!(heading_line("ACKNOWLEDGEMENTS", 0.3));
        assert!(heading_line("A.1 Extra lemmas", 0.3));
        assert!(!heading_line("We prove the theorem in two steps.", 0.5));
        assert!(!heading_line("1 2 3", 0.1));
    }
}
