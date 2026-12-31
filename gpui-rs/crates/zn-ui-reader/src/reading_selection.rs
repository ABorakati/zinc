//! Text selection model for the Reading View.
//!
//! Reading View text is laid out by GPUI, not by the PDF engine, so a selection there is a pair of
//! `(block, byte offset)` positions into the text blocks the view painted. This module holds that
//! model, the helpers that turn a drag or a click into a word / sentence range, the merge of a
//! live selection into a block's existing highlights, and the mapping from selected text back to
//! the PDF word boxes so the annotation is stored in Zotero's rectangle format.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{HighlightStyle, Hsla, TextLayout};

use crate::pdf_engine::{NormalizedRect, TextWord};

/// One painted, selectable block of Reading View text (paragraph, reference entry, or figure
/// caption).
#[derive(Clone)]
pub struct ReadingTextBlock {
    /// Stable id of the block: its position in the document's reading order.
    pub block_idx: usize,
    /// 0-based PDF page the block starts on.
    pub page_index: usize,
    /// Text exactly as painted, so byte offsets from the text layout index into it directly.
    pub text: String,
    /// Layout of the block from the latest paint, for mapping pointer positions to offsets.
    pub layout: TextLayout,
}

/// Blocks painted by the Reading View, ordered by `block_idx`. Only the blocks the virtualized
/// view has mounted are present, plus any it mounted earlier for the same document.
pub type ReadingBlockRegistry = Rc<RefCell<Vec<ReadingTextBlock>>>;

/// Record a painted block, replacing the earlier entry with the same `block_idx`.
pub fn register_block(
    registry: &ReadingBlockRegistry,
    block_idx: usize,
    page_index: usize,
    text: &str,
    layout: &TextLayout,
) {
    let mut blocks = registry.borrow_mut();
    match blocks.binary_search_by_key(&block_idx, |b| b.block_idx) {
        Ok(i) => {
            if let Some(block) = blocks.get_mut(i) {
                block.page_index = page_index;
                if block.text != text {
                    block.text = text.to_owned();
                }
                block.layout = layout.clone();
            }
        }
        Err(i) => blocks.insert(
            i,
            ReadingTextBlock {
                block_idx,
                page_index,
                text: text.to_owned(),
                layout: layout.clone(),
            },
        ),
    }
}

/// A selection in the Reading View: an anchor where the drag started and a focus where it is now.
/// The focus may come before the anchor (a backwards drag).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingSelection {
    pub anchor_block: usize,
    pub anchor_offset: usize,
    pub focus_block: usize,
    pub focus_offset: usize,
    /// The mouse button is still down.
    pub dragging: bool,
    /// Window position of the latest pointer event, where the floating bar is anchored.
    pub anchor_window_pos: (f32, f32),
}

impl ReadingSelection {
    /// `((block, offset), (block, offset))` with the earlier position first.
    pub fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        let anchor = (self.anchor_block, self.anchor_offset);
        let focus = (self.focus_block, self.focus_offset);
        if anchor <= focus {
            (anchor, focus)
        } else {
            (focus, anchor)
        }
    }

    /// The anchor and the focus are the same place.
    pub fn is_empty(&self) -> bool {
        self.anchor_block == self.focus_block && self.anchor_offset == self.focus_offset
    }

    /// Selected byte range of block `block_idx`, whose text is `text_len` bytes long. The first
    /// block of a multi-block selection runs from its start offset to the end of the text, the
    /// last one from the start of the text to its end offset, and blocks between are whole.
    pub fn range_for_block(&self, block_idx: usize, text_len: usize) -> Option<Range<usize>> {
        let ((first_block, first_offset), (last_block, last_offset)) = self.ordered();
        if block_idx < first_block || block_idx > last_block {
            return None;
        }
        let start = if block_idx == first_block {
            first_offset
        } else {
            0
        };
        let end = if block_idx == last_block {
            last_offset
        } else {
            text_len
        };
        let start = start.min(text_len);
        let end = end.min(text_len);
        (start < end).then_some(start..end)
    }

    /// Selected text and the page of the first selected block. Pieces from different blocks are
    /// joined with `"\n"`. Offsets are moved back to the previous character boundary, so
    /// multibyte text never panics. Blocks missing from `blocks` contribute nothing.
    pub fn extract_text(&self, blocks: &[ReadingTextBlock]) -> Option<(usize, String)> {
        let ((first_block, first_offset), (last_block, last_offset)) = self.ordered();
        let mut picked: Vec<&ReadingTextBlock> = blocks
            .iter()
            .filter(|b| (first_block..=last_block).contains(&b.block_idx))
            .collect();
        picked.sort_by_key(|b| b.block_idx);

        let mut first_page: Option<usize> = None;
        let mut parts: Vec<&str> = Vec::new();
        for block in picked {
            let start = if block.block_idx == first_block {
                first_offset
            } else {
                0
            };
            let end = if block.block_idx == last_block {
                last_offset
            } else {
                block.text.len()
            };
            let start = snap_to_char_boundary(&block.text, start);
            let end = snap_to_char_boundary(&block.text, end);
            if start >= end {
                continue;
            }
            let Some(piece) = block.text.get(start..end) else {
                continue;
            };
            if piece.trim().is_empty() {
                continue;
            }
            first_page.get_or_insert(block.page_index);
            parts.push(piece);
        }
        Some((first_page?, parts.join("\n")))
    }
}

/// Largest character boundary of `text` that is at or before `byte_idx` (clamped to the length).
pub fn snap_to_char_boundary(text: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Characters that join the letters on both sides of them into one word.
fn is_word_joiner(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}' | '-' | '\u{2010}' | '\u{2011}')
}

fn is_word_char_at(chars: &[(usize, char)], i: usize) -> bool {
    let Some(&(_, c)) = chars.get(i) else {
        return false;
    };
    if c.is_alphanumeric() {
        return true;
    }
    if !is_word_joiner(c) || i == 0 {
        return false;
    }
    let before = chars.get(i - 1).is_some_and(|&(_, p)| p.is_alphanumeric());
    let after = chars.get(i + 1).is_some_and(|&(_, n)| n.is_alphanumeric());
    before && after
}

/// Byte range of the word at `byte_offset`, for a double click. Letters and digits of any script
/// make a word; an apostrophe or hyphen between two of them stays inside it. A position just
/// after a word (on the space that follows) selects that word.
pub fn word_bounds_at(text: &str, byte_offset: usize) -> Option<Range<usize>> {
    if text.is_empty() {
        return None;
    }
    let offset = snap_to_char_boundary(text, byte_offset);
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut idx = match chars.binary_search_by_key(&offset, |&(b, _)| b) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    idx = idx.min(chars.len() - 1);
    if !is_word_char_at(&chars, idx) {
        if idx > 0 && is_word_char_at(&chars, idx - 1) {
            idx -= 1;
        } else {
            return None;
        }
    }
    let mut first = idx;
    while first > 0 && is_word_char_at(&chars, first - 1) {
        first -= 1;
    }
    let mut last = idx;
    while is_word_char_at(&chars, last + 1) {
        last += 1;
    }
    let &(start, _) = chars.get(first)?;
    let &(last_start, last_char) = chars.get(last)?;
    Some(start..last_start + last_char.len_utf8())
}

fn is_sentence_terminator(c: char) -> bool {
    matches!(
        c,
        '.' | '!' | '?' | '\u{2026}' | '\u{3002}' | '\u{FF01}' | '\u{FF1F}'
    )
}

fn is_cjk_terminator(c: char) -> bool {
    matches!(c, '\u{3002}' | '\u{FF01}' | '\u{FF1F}')
}

fn is_closing_punct(c: char) -> bool {
    matches!(
        c,
        ')' | ']'
            | '}'
            | '"'
            | '\''
            | '\u{201D}'
            | '\u{2019}'
            | '\u{BB}'
            | '\u{300D}'
            | '\u{300F}'
            | '\u{FF09}'
    )
}

fn starts_new_sentence(next: char) -> bool {
    next.is_uppercase()
        || matches!(next, '"' | '\u{201C}' | '\u{2018}' | '(' | '[')
        || (next.is_alphabetic() && !next.is_lowercase())
}

/// The text before a period ends in a word that does not end a sentence ("Fig", "et al", "J").
fn ends_with_abbreviation(before_period: &str) -> bool {
    const ABBREVIATIONS: &[&str] = &[
        "fig", "figs", "eq", "eqs", "al", "e.g", "i.e", "vs", "cf", "et", "no", "nos", "ref",
        "refs", "sec", "secs", "tab", "dr", "mr", "mrs", "ms", "prof", "approx",
    ];
    let word = before_period
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '\u{201C}' | '"'))
        .next()
        .unwrap_or("");
    let mut letters = word.chars();
    if let (Some(only), None) = (letters.next(), letters.next())
        && only.is_alphabetic()
    {
        return true;
    }
    let lower = word.to_lowercase();
    ABBREVIATIONS.contains(&lower.as_str())
}

/// Byte offsets where a sentence starts, in increasing order. Always begins with `0`.
fn sentence_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        if !is_sentence_terminator(c) {
            i += 1;
            continue;
        }
        let mut after_marks = i + 1;
        while after_marks < chars.len()
            && (is_sentence_terminator(chars[after_marks].1)
                || is_closing_punct(chars[after_marks].1))
        {
            after_marks += 1;
        }
        let mut next_char = after_marks;
        while next_char < chars.len() && chars[next_char].1.is_whitespace() {
            next_char += 1;
        }
        if let Some(&(next_pos, next)) = chars.get(next_char) {
            let spaced = next_char > after_marks;
            let boundary = if is_cjk_terminator(c) {
                true
            } else {
                spaced
                    && starts_new_sentence(next)
                    && !(c == '.' && ends_with_abbreviation(text.get(..pos).unwrap_or("")))
            };
            if boundary {
                starts.push(next_pos);
            }
        }
        i = next_char.max(i + 1);
    }
    starts
}

/// Byte range of the sentence around `byte_offset`, for a single click with the Highlight or
/// Underline tool. A block with no sentence punctuation is one sentence, so the whole block is
/// returned. Returns `None` for blank text.
pub fn sentence_range_at(text: &str, byte_offset: usize) -> Option<Range<usize>> {
    if text.trim().is_empty() {
        return None;
    }
    let offset = snap_to_char_boundary(text, byte_offset);
    let starts = sentence_starts(text);
    let idx = starts.partition_point(|&s| s <= offset).saturating_sub(1);
    let seg_start = *starts.get(idx)?;
    let seg_end = starts.get(idx + 1).copied().unwrap_or(text.len());
    let segment = text.get(seg_start..seg_end)?;
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lead = segment.len() - segment.trim_start().len();
    Some(seg_start + lead..seg_start + lead + trimmed.len())
}

/// Drop spans that are empty, out of bounds, or off a character boundary, sort the rest, and cut
/// any overlap, so the result is safe to hand to `StyledText::with_highlights`.
fn sanitize_spans(
    mut spans: Vec<(Range<usize>, HighlightStyle)>,
    text: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    spans.retain(|(r, _)| {
        r.start < r.end
            && r.end <= text.len()
            && text.is_char_boundary(r.start)
            && text.is_char_boundary(r.end)
    });
    spans.sort_by_key(|(r, _)| (r.start, r.end));
    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(spans.len());
    let mut covered_to = 0usize;
    for (r, style) in spans {
        let start = r.start.max(covered_to);
        if start < r.end {
            covered_to = r.end;
            out.push((start..r.end, style));
        }
    }
    out
}

/// Lay the live selection over a block's existing highlights (annotations, citations, find
/// matches). Spans that cross the selection edges are split. The selected part keeps the span's
/// text color, underline, and weight but gets `selection_bg`, and selected text with no span gets
/// a plain `selection_bg` span. The result is sorted, non-empty, non-overlapping, and on
/// character boundaries.
pub fn merge_selection_highlight(
    existing: Vec<(Range<usize>, HighlightStyle)>,
    selection: Range<usize>,
    selection_bg: Hsla,
    text: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let start = snap_to_char_boundary(text, selection.start);
    let end = snap_to_char_boundary(text, selection.end);
    if start >= end {
        return existing;
    }

    let plain = HighlightStyle {
        background_color: Some(selection_bg),
        ..Default::default()
    };
    let spans = sanitize_spans(existing, text);
    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(spans.len() + 3);
    // First selected byte not yet covered by an emitted span.
    let mut cursor = start;
    for (range, style) in spans {
        if range.end <= start {
            out.push((range, style));
        } else if range.start >= end {
            if cursor < end {
                out.push((cursor..end, plain));
                cursor = end;
            }
            out.push((range, style));
        } else {
            if range.start < start {
                out.push((range.start..start, style));
            }
            let overlap_start = range.start.max(start);
            let overlap_end = range.end.min(end);
            if cursor < overlap_start {
                out.push((cursor..overlap_start, plain));
            }
            let mut selected = style;
            selected.background_color = Some(selection_bg);
            out.push((overlap_start..overlap_end, selected));
            cursor = overlap_end;
            if range.end > end {
                out.push((end..range.end, style));
            }
        }
    }
    if cursor < end {
        out.push((cursor..end, plain));
    }
    out
}

/// Rectangles used when the selected text cannot be found among the page's words. They sit where
/// body text usually is, so the annotation still has a valid, non-empty position.
pub fn fallback_selection_rects() -> Vec<NormalizedRect> {
    vec![NormalizedRect {
        x: 0.12,
        y: 0.20,
        w: 0.68,
        h: 0.024,
    }]
}

/// Lowercase letters and digits of `s`, with everything else removed.
fn normalize_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// First run of consecutive words, starting at or after index `from`, whose normalized text put
/// together is exactly `needle`. Returns the first and last word index. Joining the words before
/// comparing makes a hyphen or line break that splits one word in the PDF still match.
fn find_word_run(words: &[String], needle: &str, from: usize) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    for first in from..words.len() {
        let head = &words[first];
        if head.is_empty() || !needle.starts_with(head.as_str()) {
            continue;
        }
        let mut matched = head.len();
        let mut last = first;
        while matched < needle.len() {
            last += 1;
            let Some(next) = words.get(last) else {
                break;
            };
            if next.is_empty() {
                continue;
            }
            let Some(rest) = needle.get(matched..) else {
                break;
            };
            if !rest.starts_with(next.as_str()) {
                break;
            }
            matched += next.len();
        }
        if matched == needle.len() {
            return Some((first, last));
        }
    }
    None
}

/// Boxes for `words`, one per line, with the same line grouping the PDF view uses for selections.
pub(crate) fn words_to_line_rects(words: &[&TextWord]) -> Vec<NormalizedRect> {
    let mut rects: Vec<NormalizedRect> = Vec::new();
    let mut current: Option<(u32, NormalizedRect)> = None;
    for w in words {
        match current.as_mut() {
            Some((line, r)) if *line == w.line => {
                let x2 = (r.x + r.w).max(w.x + w.w);
                let y1 = r.y.min(w.y);
                let y2 = (r.y + r.h).max(w.y + w.h);
                r.x = r.x.min(w.x);
                r.y = y1;
                r.w = (x2 - r.x).max(0.004);
                r.h = (y2 - y1).max(0.008);
            }
            _ => {
                if let Some((_, finished)) = current.take() {
                    rects.push(finished);
                }
                current = Some((
                    w.line,
                    NormalizedRect {
                        x: w.x,
                        y: w.y,
                        w: w.w.max(0.004),
                        h: w.h.max(0.008),
                    },
                ));
            }
        }
    }
    if let Some((_, finished)) = current {
        rects.push(finished);
    }
    rects
}

/// Number of leading and trailing words used to find the two ends of a selection that does not
/// match as a whole.
const END_MATCH_TOKENS: usize = 4;

/// Locate `selected_text` among the PDF words of one page and return one box per line it spans.
/// Matching ignores case, punctuation, and where the PDF broke words, so a selection from the
/// Reading View's reflowed text still lands on the right words. Returns `None` when the text is
/// not on the page.
pub fn pdf_rects_for_selection(
    page_words: &[TextWord],
    selected_text: &str,
) -> Option<Vec<NormalizedRect>> {
    if page_words.is_empty() {
        return None;
    }
    let tokens: Vec<String> = selected_text
        .split(|c: char| !c.is_alphanumeric())
        .map(normalize_token)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let words: Vec<String> = page_words
        .iter()
        .map(|w| normalize_token(&w.text))
        .collect();
    let needle: String = tokens.concat();

    let run = find_word_run(&words, &needle, 0)
        .or_else(|| find_inner_run(&words, &tokens))
        .or_else(|| find_end_anchored_run(&words, &tokens))
        .or_else(|| {
            // A fragment of one word: the first word that contains it.
            (tokens.len() == 1)
                .then(|| words.iter().position(|w| w.contains(needle.as_str())))
                .flatten()
                .map(|i| (i, i))
        })?;

    let picked: Vec<&TextWord> = page_words.get(run.0..=run.1)?.iter().collect();
    let rects = words_to_line_rects(&picked);
    (!rects.is_empty()).then_some(rects)
}

/// The selection with its first and last tokens left out, extended by the neighbouring word when
/// that word ends (or starts) with the left-out token. Handles a drag that starts or stops in the
/// middle of a word.
fn find_inner_run(words: &[String], tokens: &[String]) -> Option<(usize, usize)> {
    if tokens.len() < 3 {
        return None;
    }
    let inner: String = tokens.get(1..tokens.len() - 1)?.concat();
    let (mut first, mut last) = find_word_run(words, &inner, 0)?;
    let head = tokens.first()?;
    let tail = tokens.last()?;
    if first > 0
        && words
            .get(first - 1)
            .is_some_and(|w| w.ends_with(head.as_str()))
    {
        first -= 1;
    }
    if words
        .get(last + 1)
        .is_some_and(|w| w.starts_with(tail.as_str()))
    {
        last += 1;
    }
    Some((first, last))
}

/// Find where the first few and the last few tokens appear, and take everything between. For
/// selections whose middle differs from the page words (a stray figure label, an OCR slip).
fn find_end_anchored_run(words: &[String], tokens: &[String]) -> Option<(usize, usize)> {
    if tokens.len() < 2 {
        return None;
    }
    let head: String = tokens
        .iter()
        .take(END_MATCH_TOKENS)
        .map(String::as_str)
        .collect();
    let tail_from = tokens.len().saturating_sub(END_MATCH_TOKENS);
    let tail: String = tokens
        .get(tail_from..)?
        .iter()
        .map(String::as_str)
        .collect();
    let (first, head_last) = find_word_run(words, &head, 0)?;
    let (_, last) = find_word_run(words, &tail, first)?;
    if last < head_last {
        return None;
    }
    // The two ends must be about as far apart as the selection is long.
    let span = last.checked_sub(first)? + 1;
    (span <= tokens.len() * 2 + 12).then_some((first, last))
}

/// Boxes for `selected_text` on a page: one per line of the matching PDF words, or
/// [`fallback_selection_rects`] when `page_words` is empty or nothing matches. The result is never
/// empty, so every annotation stores a valid position.
pub fn match_selection_to_pdf_rects(
    page_words: &[TextWord],
    selected_text: &str,
) -> Vec<NormalizedRect> {
    pdf_rects_for_selection(page_words, selected_text).unwrap_or_else(fallback_selection_rects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{UnderlineStyle, hsla, px};

    fn block(idx: usize, page: usize, text: &str) -> ReadingTextBlock {
        ReadingTextBlock {
            block_idx: idx,
            page_index: page,
            text: text.to_owned(),
            layout: TextLayout::default(),
        }
    }

    fn selection(a: (usize, usize), f: (usize, usize)) -> ReadingSelection {
        ReadingSelection {
            anchor_block: a.0,
            anchor_offset: a.1,
            focus_block: f.0,
            focus_offset: f.1,
            dragging: false,
            anchor_window_pos: (0.0, 0.0),
        }
    }

    fn word(text: &str, x: f32, y: f32, line: u32) -> TextWord {
        TextWord {
            text: text.to_owned(),
            x,
            y,
            w: 0.05,
            h: 0.012,
            line,
            vertical: false,
            style: Default::default(),
        }
    }

    fn selected_bg() -> Hsla {
        hsla(0.6, 0.8, 0.5, 0.28)
    }

    fn assert_valid_highlights(spans: &[(Range<usize>, HighlightStyle)], text: &str) {
        let mut prev_end = 0usize;
        for (r, _) in spans {
            assert!(r.start < r.end, "empty span {r:?}");
            assert!(r.start >= prev_end, "overlapping or unsorted span {r:?}");
            assert!(r.end <= text.len(), "span {r:?} past end of text");
            assert!(
                text.is_char_boundary(r.start),
                "span start {r:?} splits a char"
            );
            assert!(text.is_char_boundary(r.end), "span end {r:?} splits a char");
            prev_end = r.end;
        }
    }

    #[test]
    fn range_for_block_handles_single_and_multi_block_drags() {
        let forward = selection((1, 3), (3, 4));
        assert_eq!(forward.range_for_block(0, 10), None);
        assert_eq!(forward.range_for_block(1, 10), Some(3..10));
        assert_eq!(forward.range_for_block(2, 8), Some(0..8));
        assert_eq!(forward.range_for_block(3, 10), Some(0..4));
        assert_eq!(forward.range_for_block(4, 10), None);

        let backward = selection((3, 4), (1, 3));
        assert_eq!(backward.ordered(), ((1, 3), (3, 4)));
        for idx in 0..5 {
            assert_eq!(
                backward.range_for_block(idx, 10),
                forward.range_for_block(idx, 10)
            );
        }

        let single = selection((2, 7), (2, 2));
        assert_eq!(single.range_for_block(2, 20), Some(2..7));
        assert!(selection((2, 5), (2, 5)).is_empty());
        assert_eq!(selection((2, 5), (2, 5)).range_for_block(2, 20), None);
        assert!(!single.is_empty());
        // Offsets past the end of a block are clamped to its text.
        assert_eq!(selection((0, 2), (0, 99)).range_for_block(0, 6), Some(2..6));
    }

    #[test]
    fn extract_text_joins_blocks_in_reading_order() {
        let blocks = vec![
            block(4, 2, "Alpha beta gamma."),
            block(5, 2, "Delta epsilon."),
            block(6, 3, "Zeta eta theta."),
        ];
        let forward = selection((4, 6), (6, 4));
        let (page, text) = forward.extract_text(&blocks).expect("selection has text");
        assert_eq!(page, 2);
        assert_eq!(text, "beta gamma.\nDelta epsilon.\nZeta");

        let backward = selection((6, 4), (4, 6));
        assert_eq!(backward.extract_text(&blocks), Some((2, text)));

        let one = selection((5, 6), (5, 13));
        assert_eq!(one.extract_text(&blocks), Some((2, "epsilon".to_owned())));

        assert_eq!(selection((4, 3), (4, 3)).extract_text(&blocks), None);
        // A block that is not in the registry (scrolled away) contributes nothing.
        let gap = selection((4, 6), (6, 4));
        let without_middle = vec![blocks[0].clone(), blocks[2].clone()];
        assert_eq!(
            gap.extract_text(&without_middle),
            Some((2, "beta gamma.\nZeta".to_owned()))
        );
    }

    #[test]
    fn offsets_inside_multibyte_characters_snap_back_to_a_boundary() {
        let text = "naïve 日本語 😀 end";
        let i_umlaut = text.find('ï').expect("has ï");
        assert_eq!(snap_to_char_boundary(text, i_umlaut + 1), i_umlaut);
        let cjk = text.find('本').expect("has CJK");
        assert_eq!(snap_to_char_boundary(text, cjk + 2), cjk);
        let emoji = text.find('😀').expect("has emoji");
        for inside in 1..4 {
            assert_eq!(snap_to_char_boundary(text, emoji + inside), emoji);
        }
        assert_eq!(snap_to_char_boundary(text, 10_000), text.len());
        assert_eq!(snap_to_char_boundary("", 3), 0);

        let blocks = vec![block(0, 0, text)];
        let (_, got) = selection((0, i_umlaut + 1), (0, emoji + 2))
            .extract_text(&blocks)
            .expect("text selected");
        assert_eq!(got, "ïve 日本語 ");
    }

    #[test]
    fn word_bounds_select_whole_words_in_any_script() {
        let text = "The don't-stop well-known 日本語 test.";
        let at = |needle: &str, extra: usize| text.find(needle).expect("present") + extra;
        let slice = |r: Range<usize>| text[r].to_owned();

        assert_eq!(
            slice(word_bounds_at(text, at("The", 1)).expect("word")),
            "The"
        );
        assert_eq!(
            slice(word_bounds_at(text, at("don't", 2)).expect("word")),
            "don't-stop"
        );
        assert_eq!(
            slice(word_bounds_at(text, at("known", 0)).expect("word")),
            "well-known"
        );
        assert_eq!(
            slice(word_bounds_at(text, at("日本語", 3)).expect("word")),
            "日本語"
        );
        // Just after a word (on the space) still selects that word; punctuation stays out.
        assert_eq!(
            slice(word_bounds_at(text, at("The", 3)).expect("word")),
            "The"
        );
        assert_eq!(
            slice(word_bounds_at(text, text.len()).expect("word")),
            "test"
        );
        // A byte inside a multibyte character does not panic.
        assert!(word_bounds_at(text, at("日本語", 1)).is_some());
        assert_eq!(word_bounds_at("", 0), None);
        assert_eq!(word_bounds_at("  - ", 1), None);
    }

    #[test]
    fn sentence_range_selects_the_sentence_or_the_whole_block() {
        let text = "We tested 120 patients. Fig. 2 shows the result (p<0.05)! Is it robust? Yes.";
        let sentence = |needle: &str| {
            let at = text.find(needle).expect("present");
            text[sentence_range_at(text, at).expect("sentence")].to_owned()
        };
        assert_eq!(sentence("patients"), "We tested 120 patients.");
        // "Fig." does not end a sentence.
        assert_eq!(sentence("shows"), "Fig. 2 shows the result (p<0.05)!");
        assert_eq!(sentence("robust"), "Is it robust?");
        assert_eq!(sentence("Yes"), "Yes.");

        let plain = "  no punctuation here at all  ";
        let r = sentence_range_at(plain, 5).expect("whole block");
        assert_eq!(&plain[r], "no punctuation here at all");
        assert_eq!(sentence_range_at("   ", 1), None);
        assert_eq!(sentence_range_at("", 0), None);

        let cjk = "第一句。第二句。";
        let second = cjk.find("第二").expect("present");
        assert_eq!(
            &cjk[sentence_range_at(cjk, second + 1).expect("sentence")],
            "第二句。"
        );
        // An offset inside a multibyte char does not panic.
        assert!(sentence_range_at(cjk, 1).is_some());
    }

    #[test]
    fn merge_selection_splits_existing_spans_and_keeps_their_styling() {
        let text = "alpha beta gamma delta epsilon";
        let cite = HighlightStyle {
            color: Some(hsla(0.1, 0.5, 0.5, 1.0)),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            }),
            ..Default::default()
        };
        let annotation = HighlightStyle {
            background_color: Some(hsla(0.15, 0.9, 0.5, 0.3)),
            ..Default::default()
        };
        let find = HighlightStyle {
            background_color: Some(hsla(0.12, 0.9, 0.6, 0.45)),
            ..Default::default()
        };
        let existing = vec![(0..5, annotation), (6..10, cite), (17..22, find)];
        // From the middle of "alpha" to the middle of "delta".
        let merged = merge_selection_highlight(existing, 2..19, selected_bg(), text);
        assert_valid_highlights(&merged, text);

        let covering = |pos: usize| {
            merged
                .iter()
                .find(|(r, _)| r.contains(&pos))
                .map(|(_, s)| *s)
        };
        // Everything selected has the selection background.
        for pos in 2..19 {
            let style = covering(pos).expect("selected byte is covered");
            assert_eq!(style.background_color, Some(selected_bg()), "byte {pos}");
        }
        // The unselected rest of "alpha" keeps its annotation background.
        assert_eq!(
            covering(0).expect("covered").background_color,
            annotation.background_color
        );
        // The citation keeps its color and underline under the selection.
        let under_cite = covering(7).expect("covered");
        assert_eq!(under_cite.color, cite.color);
        assert_eq!(under_cite.underline, cite.underline);
        // The find match is cut at the selection end and keeps its own background after it.
        assert_eq!(
            covering(20).expect("covered").background_color,
            find.background_color
        );
        // Nothing outside the selection and the old spans is painted.
        assert!(covering(3).is_some() && covering(23).is_none());
    }

    #[test]
    fn merge_selection_clamps_to_char_boundaries_and_ignores_empty_ranges() {
        let text = "日本語のテキスト";
        let existing = vec![(0..9, HighlightStyle::default())];
        let merged = merge_selection_highlight(existing.clone(), 1..11, selected_bg(), text);
        assert_valid_highlights(&merged, text);
        assert!(!merged.is_empty());
        // 1 and 11 are inside characters, so the selection is 0..9 after snapping back.
        assert_eq!(merged.first().map(|(r, _)| r.clone()), Some(0..9));

        let unchanged = merge_selection_highlight(existing.clone(), 4..4, selected_bg(), text);
        assert_eq!(unchanged, existing);
        let backwards = merge_selection_highlight(existing.clone(), 9..3, selected_bg(), text);
        assert_eq!(backwards, existing);

        let past_end = merge_selection_highlight(Vec::new(), 9..500, selected_bg(), text);
        assert_valid_highlights(&past_end, text);
        assert_eq!(past_end.last().map(|(r, _)| r.end), Some(text.len()));
    }

    #[test]
    fn merge_selection_repairs_unsorted_or_overlapping_input() {
        let text = "one two three four";
        let existing = vec![
            (8..13, HighlightStyle::default()),
            (0..7, HighlightStyle::default()),
            (4..10, HighlightStyle::default()),
            (50..60, HighlightStyle::default()),
            (3..3, HighlightStyle::default()),
        ];
        let merged = merge_selection_highlight(existing, 2..15, selected_bg(), text);
        assert_valid_highlights(&merged, text);
        assert!(merged.iter().any(|(r, _)| r.contains(&14)));
    }

    #[test]
    fn match_selection_finds_a_single_line() {
        let words = vec![
            word("The", 0.10, 0.20, 0),
            word("pooled", 0.16, 0.20, 0),
            word("sensitivity", 0.22, 0.20, 0),
            word("reached", 0.30, 0.20, 0),
            word("0.93,", 0.36, 0.20, 0),
            word("overall.", 0.42, 0.20, 0),
        ];
        let rects = match_selection_to_pdf_rects(&words, "Pooled sensitivity reached 0.93");
        assert_eq!(rects.len(), 1);
        let r = rects[0];
        assert!(
            (r.x - 0.16).abs() < 1e-4,
            "starts at the first selected word: {r:?}"
        );
        assert!(
            (r.x + r.w - 0.41).abs() < 1e-4,
            "ends at the last selected word: {r:?}"
        );
        assert!((r.y - 0.20).abs() < 1e-4);
    }

    #[test]
    fn match_selection_gives_one_rect_per_line() {
        let words = vec![
            word("before", 0.10, 0.20, 0),
            word("alpha", 0.60, 0.20, 0),
            word("beta", 0.70, 0.20, 0),
            word("gamma", 0.10, 0.23, 1),
            word("delta", 0.20, 0.23, 1),
            word("epsilon", 0.10, 0.26, 2),
            word("zeta", 0.20, 0.26, 2),
            word("after", 0.30, 0.26, 2),
        ];
        let rects = match_selection_to_pdf_rects(&words, "alpha beta\ngamma delta epsilon");
        assert_eq!(rects.len(), 3, "one rect per line: {rects:?}");
        assert!(rects[0].y < rects[1].y && rects[1].y < rects[2].y);
        assert!((rects[0].x - 0.60).abs() < 1e-4);
        assert!((rects[2].x - 0.10).abs() < 1e-4);
        assert!(
            rects[2].w < 0.1,
            "the last line stops at the last selected word"
        );
    }

    #[test]
    fn match_selection_ignores_pdf_hyphenation_and_line_breaks() {
        let words = vec![
            word("a", 0.10, 0.20, 0),
            word("prospective", 0.14, 0.20, 0),
            word("multi-", 0.30, 0.20, 0),
            word("centre", 0.10, 0.23, 1),
            word("calibra-", 0.20, 0.23, 1),
            word("tion", 0.10, 0.26, 2),
            word("study", 0.20, 0.26, 2),
        ];
        // The Reading View joins "multi-" + "centre" and re-joins "calibra-tion".
        for selected in [
            "prospective multicentre calibration study",
            "Prospective multi-centre calibration study",
        ] {
            let rects = match_selection_to_pdf_rects(&words, selected);
            assert_eq!(rects.len(), 3, "{selected}: {rects:?}");
            assert!((rects[0].x - 0.14).abs() < 1e-4, "{selected}: {rects:?}");
        }
    }

    #[test]
    fn match_selection_finds_a_selection_that_starts_inside_a_word() {
        let words = vec![
            word("intro", 0.10, 0.20, 0),
            word("calibration", 0.20, 0.20, 0),
            word("across", 0.30, 0.20, 0),
            word("many", 0.40, 0.20, 0),
            word("centres", 0.50, 0.20, 0),
        ];
        let rects = match_selection_to_pdf_rects(&words, "bration across many cent");
        assert_eq!(rects.len(), 1);
        assert!((rects[0].x - 0.20).abs() < 1e-4, "{rects:?}");
        assert!((rects[0].x + rects[0].w - 0.55).abs() < 1e-4, "{rects:?}");
        let fragment = match_selection_to_pdf_rects(&words, "ibrat");
        assert!((fragment[0].x - 0.20).abs() < 1e-4);
    }

    #[test]
    fn match_selection_falls_back_to_a_valid_rect() {
        let expected = fallback_selection_rects();
        assert_eq!(expected.len(), 1);
        assert_eq!(
            match_selection_to_pdf_rects(&[], "anything at all"),
            expected
        );

        let words = vec![
            word("completely", 0.1, 0.2, 0),
            word("different", 0.2, 0.2, 0),
        ];
        assert_eq!(
            match_selection_to_pdf_rects(&words, "not on this page"),
            expected
        );
        assert_eq!(match_selection_to_pdf_rects(&words, "   ...  "), expected);
        assert_eq!(pdf_rects_for_selection(&words, "not on this page"), None);
        for r in expected {
            assert!(r.w > 0.0 && r.h > 0.0 && r.x + r.w <= 1.0 && r.y + r.h <= 1.0);
        }
    }

    #[test]
    fn register_block_replaces_by_block_idx_and_stays_sorted() {
        let registry: ReadingBlockRegistry = Rc::default();
        let layout = TextLayout::default();
        register_block(&registry, 5, 1, "five", &layout);
        register_block(&registry, 2, 0, "two", &layout);
        register_block(&registry, 5, 1, "five again", &layout);
        let blocks = registry.borrow();
        let ids: Vec<usize> = blocks.iter().map(|b| b.block_idx).collect();
        assert_eq!(ids, vec![2, 5]);
        assert_eq!(blocks[1].text, "five again");
    }

    #[test]
    fn proof_snap_to_char_boundary_idempotence_monotonicity_and_multibyte_safety() {
        let samples = [
            "",
            "Hello, Zinc! 12345",
            "naïve résumé привет العربية",
            "“日本語”—「中文」…–",
            "😀🧬🚀𝔘𝑛𝕏",
            "aï中😀bБ—🚀cع“𝕏",
        ];

        // Confirm the corpus exercises all 1-, 2-, 3-, and 4-byte UTF-8 encodings.
        let mut seen_widths = [false; 5];
        for s in samples {
            for ch in s.chars() {
                seen_widths[ch.len_utf8()] = true;
            }
        }
        assert!(
            seen_widths[1] && seen_widths[2] && seen_widths[3] && seen_widths[4],
            "corpus must cover 1-, 2-, 3-, and 4-byte UTF-8 characters"
        );

        for s in samples {
            let max_i = s.len() + 8;
            let snapped: Vec<usize> = (0..=max_i)
                .map(|i| snap_to_char_boundary(s, i))
                .collect();

            for (i, &si) in snapped.iter().enumerate() {
                assert!(
                    s.is_char_boundary(si),
                    "snap({s:?}, {i}) = {si} is not a char boundary"
                );
                let clamped = i.min(s.len());
                assert!(
                    si <= clamped,
                    "snap({s:?}, {i}) = {si} exceeds i.min(len) = {clamped}"
                );
                // Maximality: no char boundary exists strictly between `si` and `i.min(s.len())`.
                for k in (si + 1)..=clamped {
                    assert!(
                        !s.is_char_boundary(k),
                        "snap({s:?}, {i}) = {si} skipped closer boundary {k}"
                    );
                }
                if i <= s.len() && s.is_char_boundary(i) {
                    assert_eq!(si, i, "valid boundary must be a fixed point");
                }
                // Idempotence: snap(s, snap(s, i)) == snap(s, i).
                assert_eq!(
                    snap_to_char_boundary(s, si),
                    si,
                    "snap must be idempotent for {s:?} at {i}"
                );
            }

            // Monotonicity: i <= j ==> snap(s, i) <= snap(s, j).
            for i in 0..=max_i {
                for j in i..=max_i {
                    assert!(
                        snapped[i] <= snapped[j],
                        "monotonicity violated for {s:?}: snap({i})={} > snap({j})={}",
                        snapped[i],
                        snapped[j]
                    );
                }
            }
        }
    }

    #[test]
    fn proof_reading_selection_reversal_symmetry_and_block_partition() {
        // Multi-block document with non-contiguous block_idx values, mixed 1/2/3/4-byte UTF-8
        // characters, and an interior whitespace-only block; presented unsorted to also prove
        // `extract_text` sorts by `block_idx`.
        let sorted_blocks = vec![
            block(2, 0, "naïve αβ"),
            block(5, 1, "日本語—テスト"),
            block(9, 2, "   "),
            block(14, 3, "😀𝕏 end"),
        ];
        let unsorted_blocks = vec![
            sorted_blocks[3].clone(),
            sorted_blocks[0].clone(),
            sorted_blocks[2].clone(),
            sorted_blocks[1].clone(),
        ];

        // Build endpoints spanning present blocks, missing gap blocks, mid-codepoint offsets,
        // exact char boundaries, block ends, and past-the-end offsets.
        let mut endpoints: Vec<(usize, usize)> = vec![(0, 0), (6, 2), (20, 4)];
        for b in &sorted_blocks {
            let len = b.text.len();
            for off in [0, 1, 2, 3, 4, len / 2, len.saturating_sub(1), len, len + 5] {
                endpoints.push((b.block_idx, off));
            }
        }
        endpoints.sort_unstable();
        endpoints.dedup();

        for &a in &endpoints {
            for &f in &endpoints {
                let fwd = selection(a, f);
                let rev = selection(f, a);

                // Reversal symmetry of `ordered()`.
                let ordered = fwd.ordered();
                assert_eq!(ordered, rev.ordered(), "ordered symmetry for {a:?} <-> {f:?}");
                assert!(ordered.0 <= ordered.1);

                // Reversal symmetry, order-invariance, and mid-codepoint panic freedom of `extract_text`.
                let fwd_text = fwd.extract_text(&unsorted_blocks);
                let rev_text = rev.extract_text(&unsorted_blocks);
                assert_eq!(
                    fwd_text, rev_text,
                    "extract_text reversal symmetry for {a:?} <-> {f:?}"
                );
                assert_eq!(
                    fwd_text,
                    fwd.extract_text(&sorted_blocks),
                    "extract_text must not depend on input block slice order"
                );
                if a == f {
                    assert!(fwd.is_empty());
                    assert_eq!(fwd_text, None);
                }
                if let Some((page, ref text)) = fwd_text {
                    assert!(!text.trim().is_empty());
                    let expected_first_page = sorted_blocks
                        .iter()
                        .find_map(|b| {
                            let r = fwd.range_for_block(b.block_idx, b.text.len())?;
                            let s = snap_to_char_boundary(&b.text, r.start);
                            let e = snap_to_char_boundary(&b.text, r.end);
                            (s < e && !b.text[s..e].trim().is_empty()).then_some(b.page_index)
                        })
                        .expect("non-empty extract_text must have a contributing block");
                    assert_eq!(page, expected_first_page);
                }

                // `range_for_block` symmetry, non-emptiness, bounds, and partition invariants.
                let ((first_b, _), (last_b, _)) = ordered;
                for b in &sorted_blocks {
                    let len = b.text.len();
                    let r_fwd = fwd.range_for_block(b.block_idx, len);
                    let r_rev = rev.range_for_block(b.block_idx, len);
                    assert_eq!(r_fwd, r_rev);

                    if b.block_idx < first_b || b.block_idx > last_b {
                        assert_eq!(r_fwd, None);
                    } else if let Some(r) = r_fwd {
                        assert!(r.start < r.end && r.end <= len);
                        if b.block_idx > first_b && b.block_idx < last_b {
                            assert_eq!(r, 0..len);
                        } else if first_b < last_b && b.block_idx == first_b {
                            assert_eq!(r.end, len);
                        } else if first_b < last_b && b.block_idx == last_b {
                            assert_eq!(r.start, 0);
                        }
                    } else if b.block_idx > first_b && b.block_idx < last_b {
                        assert_eq!(len, 0, "non-empty interior block must have a range");
                    }
                }
            }
        }

        // Range inclusion monotonicity: for a <= f1 <= f2, extending the focus monotonically
        // widens `range_for_block` on every block.
        let ordered_pts: Vec<(usize, usize)> = vec![
            (2, 0),
            (2, 3),
            (2, 10),
            (5, 0),
            (5, 4),
            (9, 1),
            (14, 0),
            (14, 5),
            (14, 20),
        ];
        for i in 0..ordered_pts.len() {
            for j in i..ordered_pts.len() {
                for k in j..ordered_pts.len() {
                    let s1 = selection(ordered_pts[i], ordered_pts[j]);
                    let s2 = selection(ordered_pts[i], ordered_pts[k]);
                    for b in &sorted_blocks {
                        let r1 = s1.range_for_block(b.block_idx, b.text.len());
                        let r2 = s2.range_for_block(b.block_idx, b.text.len());
                        if let Some(inner) = r1 {
                            let outer = r2.expect("extending focus must preserve selected block");
                            assert!(
                                outer.start <= inner.start && inner.end <= outer.end,
                                "non-monotonic range for block {}: {inner:?} not in {outer:?}",
                                b.block_idx
                            );
                        }
                    }
                }
            }
        }
    }
}
