use std::rc::Rc;

use gpui::{
    App, Div, FontWeight, Hsla, InteractiveElement, ParentElement, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use zn_ui_theme::{ThemeTokens, WhenExt, icon, parse_hex_color, with_alpha};

use crate::pdf_engine::{PageAppearance, PdfDocumentData, ReaderAnnotation, TextWord};

/// Structured reflowed content block extracted from PDF text layers for scholarly Reading View.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReflowBlock {
    Heading {
        page_index: usize,
        level: u8,
        text: String,
    },
    Paragraph {
        page_index: usize,
        text: String,
        inline_citations: Vec<usize>,
    },
    FigureCallout {
        page_index: usize,
        label: String,
        caption: String,
    },
    ReferenceListItem {
        page_index: usize,
        index: usize,
        text: String,
    },
}

/// Typography and column-measure preferences for Reading View.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingViewOptions {
    /// `"Source Serif 4"` | `"Literata"` | `"Inter"`
    pub font_family: String,
    /// Body font size in pixels (default `17.0`, clamped to `14.0..=22.0`).
    pub font_size: f32,
    /// Reading column maximum width in pixels (default `720.0`, presets `620.0` / `720.0` / `860.0`).
    pub max_width: f32,
}

impl Default for ReadingViewOptions {
    fn default() -> Self {
        Self {
            font_family: "Literata".to_owned(),
            font_size: 17.0,
            max_width: 720.0,
        }
    }
}

impl ReadingViewOptions {
    pub const MIN_FONT_SIZE: f32 = 14.0;
    pub const MAX_FONT_SIZE: f32 = 22.0;
    pub const MEASURE_NARROW: f32 = 620.0;
    pub const MEASURE_MEDIUM: f32 = 720.0;
    pub const MEASURE_WIDE: f32 = 860.0;

    pub fn clamped_font_size(&self) -> f32 {
        self.font_size
            .clamp(Self::MIN_FONT_SIZE, Self::MAX_FONT_SIZE)
    }

    pub fn clamped_max_width(&self) -> f32 {
        self.max_width.clamp(560.0, 960.0)
    }
}

/// Interactive actions emitted by Reading View typography controls, citation chips, and page links.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadingViewAction {
    SetFont(String),
    SetFontSize(f32),
    SetMeasure(f32),
    ClickCitation(usize),
    JumpToPdfPage(usize),
}

// ------------------------------------------------------------------------------------------------
// Multi-column layout detection & scholarly reflow block extraction
// ------------------------------------------------------------------------------------------------

const LEFT_COL_MAX_X: f32 = 0.48;
const RIGHT_COL_MIN_X: f32 = 0.52;
const MIN_GUTTER_GAP: f32 = 0.025;

#[derive(Debug, Clone)]
struct VisualRow<'a> {
    y: f32,
    h: f32,
    words: Vec<&'a TextWord>,
}

#[derive(Debug, Clone)]
struct FlowLine {
    text: String,
    y: f32,
    h: f32,
    x_start: f32,
    x_end: f32,
    force_break: bool,
}

fn median_f32(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

fn group_words_into_visual_rows<'a>(words: &'a [TextWord]) -> Vec<VisualRow<'a>> {
    if words.is_empty() {
        return Vec::new();
    }

    let mut ordered: Vec<&'a TextWord> = words.iter().collect();
    ordered.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut rows: Vec<VisualRow<'a>> = Vec::new();
    for w in ordered {
        let wh = w.h.max(0.008);
        if let Some(last) = rows.last_mut() {
            let tol = last.h.max(wh) * 0.55;
            if (w.y - last.y).abs() <= tol {
                last.words.push(w);
                last.h = last.h.max(wh);
                continue;
            }
        }
        rows.push(VisualRow {
            y: w.y,
            h: wh,
            words: vec![w],
        });
    }

    for row in &mut rows {
        row.words.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    rows
}

fn word_crosses_gutter(w: &TextWord) -> bool {
    let x0 = w.x;
    let x1 = w.x + w.w;
    x0 < RIGHT_COL_MIN_X && x1 > LEFT_COL_MAX_X
}

fn row_is_full_width_across_gutter(row: &VisualRow<'_>) -> bool {
    if row.words.iter().any(|w| word_crosses_gutter(w)) {
        return true;
    }
    let max_left_end = row
        .words
        .iter()
        .filter(|w| w.x < LEFT_COL_MAX_X)
        .map(|w| w.x + w.w)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_right_start = row
        .words
        .iter()
        .filter(|w| w.x >= LEFT_COL_MAX_X)
        .map(|w| w.x)
        .fold(f32::INFINITY, f32::min);

    if max_left_end.is_finite() && min_right_start.is_finite() {
        (min_right_start - max_left_end) < MIN_GUTTER_GAP
    } else {
        false
    }
}

fn row_has_left_words(row: &VisualRow<'_>) -> bool {
    row.words
        .iter()
        .any(|w| w.x < LEFT_COL_MAX_X && (w.x + w.w) <= 0.51)
}

fn row_has_right_words(row: &VisualRow<'_>) -> bool {
    row.words.iter().any(|w| w.x > RIGHT_COL_MIN_X)
}

/// Detect whether a page's extracted words follow a 2-column academic layout
/// (words split across left half `x < 0.48` and right half `x > 0.52` with a clean vertical gutter).
pub fn detect_two_column_layout(words: &[TextWord]) -> bool {
    if words.len() < 4 {
        return false;
    }
    let rows = group_words_into_visual_rows(words);
    if rows.len() < 2 {
        return false;
    }

    // Find the body band bounded by the first and last non-crossing column-candidate rows.
    let first_col_row = rows.iter().position(|r| !row_is_full_width_across_gutter(r));
    let last_col_row = rows
        .iter()
        .rposition(|r| !row_is_full_width_across_gutter(r));
    let (Some(start), Some(end)) = (first_col_row, last_col_row) else {
        return false;
    };
    if end <= start {
        return false;
    }

    let body_rows = &rows[start..=end];
    let mut left_words = 0usize;
    let mut right_words = 0usize;
    let mut left_rows = 0usize;
    let mut right_rows = 0usize;
    let mut dual_rows = 0usize;
    let mut clean_rows = 0usize;
    let mut crossing_rows = 0usize;

    for row in body_rows {
        if row_is_full_width_across_gutter(row) {
            crossing_rows += 1;
            continue;
        }
        clean_rows += 1;
        let has_l = row_has_left_words(row);
        let has_r = row_has_right_words(row);
        if has_l {
            left_rows += 1;
        }
        if has_r {
            right_rows += 1;
        }
        if has_l && has_r {
            dual_rows += 1;
        }
        for w in &row.words {
            if w.x < LEFT_COL_MAX_X && (w.x + w.w) <= 0.51 {
                left_words += 1;
            } else if w.x > RIGHT_COL_MIN_X {
                right_words += 1;
            }
        }
    }

    left_words >= 2
        && right_words >= 2
        && clean_rows >= 2
        && crossing_rows * 4 <= body_rows.len()
        && (dual_rows >= 1 || (left_rows >= 2 && right_rows >= 2))
}

fn words_subset_to_flow_lines(words: &[&TextWord], first_force_break: bool) -> Vec<FlowLine> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&TextWord> = words.to_vec();
    sorted.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut rows: Vec<VisualRow<'_>> = Vec::new();
    for w in sorted {
        let wh = w.h.max(0.008);
        if let Some(last) = rows.last_mut() {
            if (w.y - last.y).abs() <= last.h.max(wh) * 0.55 {
                last.words.push(w);
                last.h = last.h.max(wh);
                continue;
            }
        }
        rows.push(VisualRow {
            y: w.y,
            h: wh,
            words: vec![w],
        });
    }

    let mut lines = Vec::with_capacity(rows.len());
    for (idx, mut row) in rows.into_iter().enumerate() {
        row.words.sort_by(|a, b| a.x.total_cmp(&b.x));
        let x_start = row.words.first().map_or(0.0, |w| w.x);
        let x_end = row.words.last().map_or(0.0, |w| w.x + w.w);
        let text = row
            .words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        lines.push(FlowLine {
            text: trimmed.to_owned(),
            y: row.y,
            h: row.h,
            x_start,
            x_end,
            force_break: idx == 0 && first_force_break,
        });
    }
    lines
}

fn build_ordered_flow_lines(words: &[TextWord]) -> (Vec<FlowLine>, bool) {
    if words.is_empty() {
        return (Vec::new(), false);
    }

    let is_two_col = detect_two_column_layout(words);
    if !is_two_col {
        let refs: Vec<&TextWord> = words.iter().collect();
        return (words_subset_to_flow_lines(&refs, false), false);
    }

    let rows = group_words_into_visual_rows(words);
    let mut out_lines: Vec<FlowLine> = Vec::new();
    let mut left_buf: Vec<&TextWord> = Vec::new();
    let mut right_buf: Vec<&TextWord> = Vec::new();

    let flush_columns = |left_buf: &mut Vec<&TextWord>,
                         right_buf: &mut Vec<&TextWord>,
                         out: &mut Vec<FlowLine>| {
        if !left_buf.is_empty() {
            let mut left_lines = words_subset_to_flow_lines(left_buf, !out.is_empty());
            out.append(&mut left_lines);
            left_buf.clear();
        }
        if !right_buf.is_empty() {
            let mut right_lines = words_subset_to_flow_lines(right_buf, !out.is_empty());
            out.append(&mut right_lines);
            right_buf.clear();
        }
    };

    for row in rows {
        if row_is_full_width_across_gutter(&row) {
            flush_columns(&mut left_buf, &mut right_buf, &mut out_lines);
            let mut span_lines = words_subset_to_flow_lines(&row.words, !out_lines.is_empty());
            out_lines.append(&mut span_lines);
        } else {
            for w in row.words {
                let center_x = w.x + w.w * 0.5;
                if w.x < LEFT_COL_MAX_X && center_x <= 0.50 {
                    left_buf.push(w);
                } else {
                    right_buf.push(w);
                }
            }
        }
    }
    flush_columns(&mut left_buf, &mut right_buf, &mut out_lines);

    (out_lines, true)
}

fn is_page_number_furniture(line: &FlowLine) -> bool {
    if line.y > 0.06 && line.y < 0.93 {
        return false;
    }
    let clean = line
        .text
        .trim()
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | '·' | ' '));
    !clean.is_empty() && clean.len() <= 5 && clean.chars().all(|c| c.is_ascii_digit())
}

fn is_references_heading(text: &str) -> bool {
    let trimmed = text.trim();
    let stripped = strip_leading_section_number(trimmed)
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches(':')
        .to_ascii_lowercase();
    matches!(
        stripped.as_str(),
        "references" | "bibliography" | "works cited" | "literature cited" | "reference list"
    )
}

fn is_post_references_heading(text: &str) -> bool {
    let trimmed = text.trim();
    let stripped = strip_leading_section_number(trimmed)
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    stripped.starts_with("appendix")
        || stripped.starts_with("supplementary")
        || stripped.starts_with("supporting information")
}

fn strip_leading_section_number(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b' ' {
        return None;
    }
    Some(text[i..].trim_start())
}

fn detect_heading_level(
    text: &str,
    h: f32,
    body_h: f32,
    page_index: usize,
    in_references: bool,
) -> Option<u8> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 140 {
        return None;
    }
    // Never classify Figure/Table callouts or bracketed/parenthesized citation entries as headings.
    if parse_figure_callout(trimmed).is_some() {
        return None;
    }
    if in_references && parse_explicit_reference_prefix(trimmed).is_some() {
        return None;
    }
    if (trimmed.starts_with('[') || trimmed.starts_with('('))
        && parse_explicit_reference_prefix(trimmed).is_some()
    {
        return None;
    }

    let ratio = if body_h > 0.0 { h / body_h } else { 1.0 };

    // Explicit canonical section headings even when font size matches body text (e.g., bold same-size).
    let lower_core = strip_leading_section_number(trimmed)
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches(':')
        .to_ascii_lowercase();
    let is_canonical_section = matches!(
        lower_core.as_str(),
        "abstract"
            | "introduction"
            | "background"
            | "related work"
            | "methods"
            | "methodology"
            | "materials and methods"
            | "experiments"
            | "experimental setup"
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
            | "works cited"
            | "appendix"
    );

    let numbered_depth = if let Some(rest) = strip_leading_section_number(trimmed) {
        let prefix = trimmed[..trimmed.len() - rest.len()].trim();
        let dots = prefix.trim_end_matches('.').matches('.').count();
        let looks_like_title = !rest.is_empty()
            && rest.len() <= 96
            && !rest.ends_with('.')
            && rest
                .chars()
                .next()
                .is_some_and(|c| c.is_uppercase() || c.is_ascii_digit());
        if looks_like_title {
            Some((dots as u8 + 1).min(3))
        } else {
            None
        }
    } else {
        None
    };

    if ratio >= 1.42 {
        return Some(1);
    }
    if ratio >= 1.16 {
        if let Some(depth) = numbered_depth {
            return Some(depth);
        }
        return Some(if page_index == 0 && ratio >= 1.30 {
            1
        } else {
            2
        });
    }
    if is_canonical_section && trimmed.len() <= 72 {
        return Some(numbered_depth.unwrap_or(1));
    }
    if let Some(depth) = numbered_depth {
        if ratio >= 1.05 {
            return Some(depth);
        }
    }
    None
}

/// Parse `"Figure N. ..."`, `"Fig. N: ..."`, or `"Table N. ..."` captions into `(label, caption)`.
pub fn parse_figure_callout(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();

    let (canonical_kind, rest_after_kind) = if let Some(r) = lower.strip_prefix("figure ") {
        ("Figure", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("fig. ") {
        ("Figure", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("fig ") {
        ("Figure", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("table ") {
        ("Table", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("tbl. ") {
        ("Table", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("tbl ") {
        ("Table", &trimmed[trimmed.len() - r.len()..])
    } else {
        return None;
    };

    let after_kind = rest_after_kind.trim_start();
    let mut num_end = 0usize;
    let bytes = after_kind.as_bytes();
    // Allow optional supplementary prefix like `S1` or `A2`.
    if bytes.len() >= 2
        && matches!(bytes[0], b'S' | b's' | b'A' | b'a')
        && bytes[1].is_ascii_digit()
    {
        num_end = 1;
    }
    let digits_start = num_end;
    while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
        num_end += 1;
    }
    if num_end == digits_start {
        return None;
    }
    // Optional `.N` or sub-figure letter like `1a` / `2.1`
    if num_end + 1 < bytes.len() && bytes[num_end] == b'.' && bytes[num_end + 1].is_ascii_digit() {
        num_end += 1;
        while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
            num_end += 1;
        }
    } else if num_end < bytes.len() && bytes[num_end].is_ascii_alphabetic() {
        // Ensure a single sub-letter followed by punctuation/space, not a word.
        let next = bytes.get(num_end + 1).copied();
        if next.is_none_or(|b| matches!(b, b'.' | b':' | b' ' | b'-')) {
            num_end += 1;
        }
    }

    let number = &after_kind[..num_end];
    let remainder = &after_kind[num_end..];

    let has_explicit_delim = remainder
        .trim_start()
        .starts_with(|c: char| matches!(c, '.' | ':' | '-' | '–' | '—' | '|'));

    let caption = if has_explicit_delim {
        remainder
            .trim_start()
            .trim_start_matches(|c: char| matches!(c, '.' | ':' | '-' | '–' | '—' | '|'))
            .trim()
            .to_owned()
    } else if remainder.is_empty() {
        String::new()
    } else if remainder.starts_with(' ') {
        let cap = remainder.trim();
        // Avoid misclassifying running prose like `"Figure 1 shows that..."`.
        let starts_title_like = cap.chars().next().is_some_and(|c| c.is_uppercase());
        if starts_title_like && trimmed.len() <= 320 {
            cap.to_owned()
        } else {
            return None;
        }
    } else {
        return None;
    };

    Some((format!("{canonical_kind} {number}"), caption))
}

fn parse_explicit_reference_prefix(text: &str) -> Option<(usize, String)> {
    let trimmed = text.trim();
    // `[12] Author...`
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            let num_str = rest[..close].trim();
            if !num_str.is_empty() && num_str.len() <= 4 && num_str.chars().all(|c| c.is_ascii_digit())
            {
                if let Ok(idx) = num_str.parse::<usize>() {
                    if idx >= 1 {
                        let body = rest[close + 1..].trim();
                        if !body.is_empty() {
                            return Some((idx, body.to_owned()));
                        }
                    }
                }
            }
        }
    }
    // `(12) Author...`
    if let Some(rest) = trimmed.strip_prefix('(') {
        if let Some(close) = rest.find(')') {
            let num_str = rest[..close].trim();
            if !num_str.is_empty() && num_str.len() <= 4 && num_str.chars().all(|c| c.is_ascii_digit())
            {
                if let Ok(idx) = num_str.parse::<usize>() {
                    if idx >= 1 {
                        let body = rest[close + 1..].trim();
                        if !body.is_empty() {
                            return Some((idx, body.to_owned()));
                        }
                    }
                }
            }
        }
    }
    // `12. Author...` (distinguish from section headings via length or author punctuation)
    let bytes = trimmed.as_bytes();
    let mut digits = 0usize;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0 && digits <= 4 && bytes.get(digits) == Some(&b'.') && bytes.get(digits + 1) == Some(&b' ') {
        if let Ok(idx) = trimmed[..digits].parse::<usize>() {
            let body = trimmed[digits + 2..].trim();
            if idx >= 1 && !body.is_empty() {
                return Some((idx, body.to_owned()));
            }
        }
    }
    None
}

/// Extract numeric bracketed inline citations (`[1]`, `[3, 5]`, `[2-4]`) in first-appearance order.
pub fn extract_inline_citations(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = text[i + 1..].find(']') {
                let inner = &text[i + 1..i + 1 + rel_end];
                if !inner.is_empty() && inner.len() <= 48 {
                    if let Some(nums) = parse_citation_bracket_contents(inner) {
                        for n in nums {
                            if !out.contains(&n) {
                                out.push(n);
                            }
                        }
                    }
                }
                i = i + 2 + rel_end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn parse_citation_bracket_contents(inner: &str) -> Option<Vec<usize>> {
    let mut parsed = Vec::new();
    for part in inner.split([',', ';']) {
        let token = part.trim();
        if token.is_empty() {
            return None;
        }
        // Range like `2-4` or `2–4`
        if let Some((a_str, b_str)) = split_range_token(token) {
            let a = parse_citation_number(a_str)?;
            let b = parse_citation_number(b_str)?;
            if b < a || (b - a) > 20 {
                return None;
            }
            for n in a..=b {
                parsed.push(n);
            }
        } else {
            parsed.push(parse_citation_number(token)?);
        }
    }
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn split_range_token(token: &str) -> Option<(&str, &str)> {
    for sep in ['-', '–', '—'] {
        if let Some((a, b)) = token.split_once(sep) {
            return Some((a.trim(), b.trim()));
        }
    }
    None
}

fn parse_citation_number(s: &str) -> Option<usize> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = s.parse::<usize>().ok()?;
    if (1..=500).contains(&n) {
        Some(n)
    } else {
        None
    }
}

fn join_hyphenated_line(target: &mut String, next_line: &str) {
    let next_trimmed = next_line.trim();
    if next_trimmed.is_empty() {
        return;
    }
    if !target.is_empty() {
        if target.ends_with('-') && !target.ends_with("--") {
            let next_starts_lower = next_trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_lowercase());
            if next_starts_lower {
                target.pop();
            } else {
                target.push(' ');
            }
        } else {
            target.push(' ');
        }
    }
    target.push_str(next_trimmed);
}

fn push_classified_block(
    page_index: usize,
    text: String,
    heading_level: Option<u8>,
    in_references: &mut bool,
    next_ref_index: &mut usize,
    out: &mut Vec<ReflowBlock>,
) {
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }

    if let Some(level) = heading_level {
        if is_references_heading(clean) {
            *in_references = true;
            out.push(ReflowBlock::Heading {
                page_index,
                level: 1,
                text: clean.to_owned(),
            });
            return;
        }
        if *in_references && is_post_references_heading(clean) {
            *in_references = false;
        }
        out.push(ReflowBlock::Heading {
            page_index,
            level,
            text: clean.to_owned(),
        });
        return;
    }

    if is_references_heading(clean) {
        *in_references = true;
        out.push(ReflowBlock::Heading {
            page_index,
            level: 1,
            text: clean.to_owned(),
        });
        return;
    }

    if let Some((label, caption)) = parse_figure_callout(clean) {
        out.push(ReflowBlock::FigureCallout {
            page_index,
            label,
            caption,
        });
        return;
    }

    if *in_references {
        if let Some((idx, body)) = parse_explicit_reference_prefix(clean) {
            *next_ref_index = idx + 1;
            out.push(ReflowBlock::ReferenceListItem {
                page_index,
                index: idx,
                text: body,
            });
        } else {
            let idx = *next_ref_index;
            *next_ref_index += 1;
            out.push(ReflowBlock::ReferenceListItem {
                page_index,
                index: idx,
                text: clean.to_owned(),
            });
        }
        return;
    }

    let inline_citations = extract_inline_citations(clean);
    out.push(ReflowBlock::Paragraph {
        page_index,
        text: clean.to_owned(),
        inline_citations,
    });
}

fn build_blocks_for_page_internal(
    doc: &PdfDocumentData,
    page_index: usize,
    in_references: &mut bool,
    next_ref_index: &mut usize,
    out: &mut Vec<ReflowBlock>,
) {
    let words = doc
        .page_words
        .get(page_index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if words.is_empty() {
        let raw = doc
            .page_texts
            .get(page_index)
            .map(String::as_str)
            .unwrap_or("");
        for chunk in raw.split("\n\n") {
            let trimmed = chunk.trim();
            if trimmed.is_empty() {
                continue;
            }
            if *in_references {
                for line in trimmed.lines() {
                    let l = line.trim();
                    if !l.is_empty() {
                        push_classified_block(
                            page_index,
                            l.to_owned(),
                            None,
                            in_references,
                            next_ref_index,
                            out,
                        );
                    }
                }
            } else {
                let single_line = !trimmed.contains('\n');
                let heading = if single_line {
                    detect_heading_level(trimmed, 0.015, 0.015, page_index, *in_references)
                } else {
                    None
                };
                let normalized = trimmed
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                push_classified_block(
                    page_index,
                    normalized,
                    heading,
                    in_references,
                    next_ref_index,
                    out,
                );
            }
        }
        return;
    }

    let (flow_lines, _) = build_ordered_flow_lines(words);
    if flow_lines.is_empty() {
        return;
    }

    let mut heights: Vec<f32> = flow_lines.iter().map(|l| l.h).collect();
    let body_h = median_f32(&mut heights).unwrap_or(0.015).max(0.008);

    let mut cur_text = String::new();
    let mut cur_heading_level: Option<u8> = None;
    let mut prev_bottom = 0.0f32;
    let mut prev_x_start = 0.0f32;
    let mut prev_x_end = 0.0f32;

    for line in &flow_lines {
        if is_page_number_furniture(line) {
            continue;
        }

        let line_heading =
            detect_heading_level(&line.text, line.h, body_h, page_index, *in_references);
        let starts_figure = parse_figure_callout(&line.text).is_some();
        let starts_ref = *in_references && parse_explicit_reference_prefix(&line.text).is_some();
        let vertical_gap = if cur_text.is_empty() {
            0.0
        } else {
            line.y - prev_bottom
        };
        let is_indent_break = !cur_text.is_empty()
            && vertical_gap >= -body_h * 0.2
            && (line.x_start - prev_x_start) > 0.018
            && prev_x_end < 0.86;
        let is_y_jump_break = !cur_text.is_empty()
            && (vertical_gap > body_h * 1.10 || vertical_gap < -body_h * 2.0);

        let should_flush = !cur_text.is_empty()
            && (line.force_break
                || is_y_jump_break
                || is_indent_break
                || starts_figure
                || starts_ref
                || line_heading.is_some()
                || (cur_heading_level.is_some() && line_heading != cur_heading_level));

        if should_flush {
            let text = std::mem::take(&mut cur_text);
            let h_lvl = cur_heading_level.take();
            push_classified_block(
                page_index,
                text,
                h_lvl,
                in_references,
                next_ref_index,
                out,
            );
        }

        if cur_text.is_empty() {
            cur_heading_level = line_heading;
        }
        join_hyphenated_line(&mut cur_text, &line.text);
        prev_bottom = line.y + line.h;
        prev_x_start = line.x_start;
        prev_x_end = line.x_end;
    }

    if !cur_text.trim().is_empty() {
        push_classified_block(
            page_index,
            cur_text,
            cur_heading_level,
            in_references,
            next_ref_index,
            out,
        );
    }
}

/// Extract structured scholarly reflow blocks across every page of `doc`,
/// automatically detecting 2-column pages and ordering left column before right column.
pub fn build_structured_blocks(doc: &PdfDocumentData) -> Vec<ReflowBlock> {
    let mut out = Vec::new();
    let mut in_references = false;
    let mut next_ref_index = 1usize;

    for page_index in 0..doc.page_count() {
        build_blocks_for_page_internal(
            doc,
            page_index,
            &mut in_references,
            &mut next_ref_index,
            &mut out,
        );
    }
    out
}

/// Extract structured scholarly reflow blocks for a single page of `doc`.
pub fn build_structured_blocks_for_page(
    doc: &PdfDocumentData,
    page_index: usize,
) -> Vec<ReflowBlock> {
    if page_index >= doc.page_count() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut in_references = false;
    let mut next_ref_index = 1usize;
    build_blocks_for_page_internal(
        doc,
        page_index,
        &mut in_references,
        &mut next_ref_index,
        &mut out,
    );
    out
}

// ------------------------------------------------------------------------------------------------
// Scholarly Reading View renderer (GPUI 0.2.2)
// ------------------------------------------------------------------------------------------------

/// Render the Quiet Paper scholarly reflow Reading View with typography controls,
/// multi-column reflowed prose, clickable citation chips, Figure/Table callouts, and References.
pub fn render_reading_view(
    title: &str,
    doc: Option<&PdfDocumentData>,
    annotations: &[ReaderAnnotation],
    appearance: PageAppearance,
    current_page: usize,
    options: &ReadingViewOptions,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    on_action: impl Fn(ReadingViewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let dispatch: Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)> = Rc::new(on_action);

    let paper_bg = appearance.paper_color();
    let ink = appearance.reading_text_color();
    let muted_ink = appearance.reading_muted_color();
    let rule_color = match appearance {
        PageAppearance::Dark => with_alpha(ink, 0.14),
        PageAppearance::Sepia => with_alpha(ink, 0.16),
        PageAppearance::Normal => theme.border_soft,
    };
    let canvas_bg: Hsla = match appearance {
        PageAppearance::Dark => rgb(0x111113).into(),
        PageAppearance::Sepia => rgb(0xEAE0C8).into(),
        PageAppearance::Normal => theme.muted,
    };
    let pill_track_bg = match appearance {
        PageAppearance::Dark => with_alpha(ink, 0.08),
        PageAppearance::Sepia => with_alpha(ink, 0.07),
        PageAppearance::Normal => theme.muted,
    };
    let active_pill_bg = match appearance {
        PageAppearance::Dark => with_alpha(ink, 0.18),
        PageAppearance::Sepia => rgb(0xFCF8EE).into(),
        PageAppearance::Normal => theme.background,
    };
    let hover_bg = with_alpha(ink, 0.08);
    let callout_bg = match appearance {
        PageAppearance::Dark => with_alpha(ink, 0.05),
        PageAppearance::Sepia => with_alpha(ink, 0.055),
        PageAppearance::Normal => theme.card,
    };
    let cite_bg = match appearance {
        PageAppearance::Dark => with_alpha(theme.primary, 0.22),
        PageAppearance::Sepia => with_alpha(theme.primary, 0.13),
        PageAppearance::Normal => theme.primary_soft,
    };
    let cite_hover_bg = with_alpha(theme.primary, 0.24);
    let cite_border = with_alpha(theme.primary, 0.30);

    let blocks = doc.map(build_structured_blocks).unwrap_or_default();
    let page_count = doc.map_or(0, PdfDocumentData::page_count);
    let has_two_col = doc.is_some_and(|d| {
        d.page_words
            .iter()
            .any(|words| detect_two_column_layout(words))
    });

    let font_size = options.clamped_font_size();
    let max_width = options.clamped_max_width();
    let line_height = (font_size * 1.65).round();
    let body_font = SharedString::from(options.font_family.clone());

    let typography_bar = render_typography_bar(
        options,
        current_page,
        ink,
        muted_ink,
        rule_color,
        pill_track_bg,
        active_pill_bg,
        hover_bg,
        theme,
        &dispatch,
    );

    let mut article = div()
        .flex()
        .flex_col()
        .w_full()
        .max_w(px(max_width))
        .rounded(px(12.))
        .bg(paper_bg)
        .shadow(theme.raised_shadow())
        .px(px(44.))
        .py(px(32.))
        .gap(px(16.));

    // Top compact Quiet Paper typography bar + document title header
    let meta_text = if has_two_col {
        format!(
            "Reading view · {} page{} · 2-column reflow",
            page_count,
            if page_count == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "Reading view · {} page{}",
            page_count,
            if page_count == 1 { "" } else { "s" }
        )
    };

    article = article.child(
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(14.))
            .pb(px(16.))
            .border_b_1()
            .border_color(rule_color)
            .child(typography_bar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_ink)
                            .child(meta_text),
                    )
                    .child(
                        div()
                            .font_family(SharedString::from("Source Serif 4"))
                            .text_size(px(24.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child(title.to_owned()),
                    ),
            ),
    );

    if blocks.is_empty() {
        article = article.child(
            div()
                .py(px(20.))
                .font_family(body_font.clone())
                .text_size(px(font_size))
                .line_height(px(line_height))
                .text_color(muted_ink)
                .child("No extractable text was found in this document. Switch back to PDF view to inspect scanned pages or vector graphics."),
        );
    } else {
        let mut last_page: Option<usize> = None;
        let mut references_section_started = false;
        let mut refs_container: Option<Div> = None;

        for (block_idx, block) in blocks.into_iter().enumerate() {
            let block_page = match &block {
                ReflowBlock::Heading { page_index, .. }
                | ReflowBlock::Paragraph { page_index, .. }
                | ReflowBlock::FigureCallout { page_index, .. }
                | ReflowBlock::ReferenceListItem { page_index, .. } => *page_index,
            };

            let is_ref_item = matches!(block, ReflowBlock::ReferenceListItem { .. });
            if !is_ref_item {
                if let Some(rc) = refs_container.take() {
                    article = article.child(rc);
                }
            }

            if !is_ref_item && last_page.is_some_and(|p| p != block_page) {
                let jump_cb = Rc::clone(&dispatch);
                article = article.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .pt(px(8.))
                        .child(div().flex_1().h(px(1.)).bg(rule_color))
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "reading-page-jump-{block_page}-{block_idx}"
                                )))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.))
                                .px(px(8.))
                                .py(px(2.))
                                .rounded_full()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    jump_cb(ReadingViewAction::JumpToPdfPage(block_page), window, cx);
                                })
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted_ink)
                                .child(format!("Page {}", block_page + 1)),
                        )
                        .child(div().flex_1().h(px(1.)).bg(rule_color)),
                );
            }
            last_page = Some(block_page);

            match block {
                ReflowBlock::Heading {
                    page_index: _,
                    level,
                    text,
                } => {
                    if is_references_heading(&text) {
                        references_section_started = true;
                        article = article.child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .pt(px(14.))
                                .border_t_1()
                                .border_color(rule_color)
                                .child(
                                    div()
                                        .font_family(SharedString::from("Source Serif 4"))
                                        .text_size(px(font_size + 4.0))
                                        .line_height(px((font_size + 4.0) * 1.3))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ink)
                                        .child(text),
                                ),
                        );
                    } else {
                        let (size_delta, top_pad, weight) = match level {
                            1 => (4.5, 10.0, FontWeight::SEMIBOLD),
                            2 => (2.5, 6.0, FontWeight::SEMIBOLD),
                            _ => (1.0, 4.0, FontWeight::MEDIUM),
                        };
                        let h_size = font_size + size_delta;
                        article = article.child(
                            div()
                                .pt(px(top_pad))
                                .font_family(SharedString::from("Source Serif 4"))
                                .text_size(px(h_size))
                                .line_height(px((h_size * 1.35).round()))
                                .font_weight(weight)
                                .text_color(ink)
                                .child(text),
                        );
                    }
                }
                ReflowBlock::Paragraph {
                    page_index: _,
                    text,
                    inline_citations,
                } => {
                    let mut para_wrap = div().flex().flex_col().w_full().gap(px(6.)).child(
                        div()
                            .font_family(body_font.clone())
                            .text_size(px(font_size))
                            .line_height(px(line_height))
                            .text_color(ink)
                            .child(text),
                    );

                    if !inline_citations.is_empty() {
                        let mut chips = div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(5.));
                        for (cite_pos, cite_idx) in inline_citations.into_iter().enumerate() {
                            let cb = Rc::clone(&dispatch);
                            chips = chips.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "reading-cite-{block_idx}-{cite_pos}-{cite_idx}"
                                    )))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .h(px(20.))
                                    .px(px(6.))
                                    .rounded(px(5.))
                                    .bg(cite_bg)
                                    .border_1()
                                    .border_color(cite_border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(cite_hover_bg))
                                    .on_click(move |_, window, cx| {
                                        cb(ReadingViewAction::ClickCitation(cite_idx), window, cx);
                                    })
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary)
                                    .child(format!("[{cite_idx}]")),
                            );
                        }
                        para_wrap = para_wrap.child(chips);
                    }

                    article = article.child(para_wrap);
                }
                ReflowBlock::FigureCallout {
                    page_index,
                    label,
                    caption,
                } => {
                    let is_table = label.to_ascii_lowercase().starts_with("table");
                    let icon_name = if is_table { "table" } else { "image" };
                    let jump_cb = Rc::clone(&dispatch);
                    let mut card_body = div()
                        .flex()
                        .flex_1()
                        .flex_col()
                        .min_w_0()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(icon(icon_name, 14., theme.primary))
                                        .child(
                                            div()
                                                .text_size(px(12.5 * theme.scale))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ink)
                                                .child(label),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "reading-fig-jump-{block_idx}"
                                        )))
                                        .flex()
                                        .flex_none()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.))
                                        .h(px(24.))
                                        .px(px(8.))
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(rule_color)
                                        .bg(paper_bg)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(move |_, window, cx| {
                                            jump_cb(
                                                ReadingViewAction::JumpToPdfPage(page_index),
                                                window,
                                                cx,
                                            );
                                        })
                                        .text_size(px(11. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary)
                                        .whitespace_nowrap()
                                        .child(format!("View on page {}", page_index + 1)),
                                ),
                        );

                    if !caption.trim().is_empty() {
                        card_body = card_body.child(
                            div()
                                .font_family(body_font.clone())
                                .text_size(px((font_size - 2.0).max(12.5)))
                                .line_height(px(((font_size - 2.0).max(12.5) * 1.55).round()))
                                .text_color(muted_ink)
                                .child(caption),
                        );
                    }

                    article = article.child(
                        div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .gap(px(12.))
                            .p(px(14.))
                            .rounded(px(8.))
                            .bg(callout_bg)
                            .border_1()
                            .border_color(rule_color)
                            .child(div().w(px(3.)).flex_none().rounded_full().bg(theme.primary))
                            .child(card_body),
                    );
                }
                ReflowBlock::ReferenceListItem {
                    page_index,
                    index,
                    text,
                } => {
                    let container = refs_container.get_or_insert_with(|| {
                        let mut c = div().flex().flex_col().w_full().gap(px(8.));
                        if !references_section_started {
                            references_section_started = true;
                            c = c.pt(px(14.)).border_t_1().border_color(rule_color).child(
                                div()
                                    .font_family(SharedString::from("Source Serif 4"))
                                    .text_size(px(font_size + 3.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ink)
                                    .child("References"),
                            );
                        }
                        c
                    });

                    let cite_cb = Rc::clone(&dispatch);
                    let page_cb = Rc::clone(&dispatch);
                    let ref_size = (font_size - 2.5).max(12.0);
                    let ref_lh = (ref_size * 1.52).round();

                    let row = div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .w_full()
                        .gap(px(10.))
                        .child(
                            div()
                                .id(SharedString::from(format!("reading-ref-cite-{block_idx}")))
                                .flex()
                                .flex_none()
                                .min_w(px(30.))
                                .h(px(20.))
                                .mt(px(2.))
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .bg(cite_bg)
                                .cursor_pointer()
                                .hover(move |s| s.bg(cite_hover_bg))
                                .on_click(move |_, window, cx| {
                                    cite_cb(ReadingViewAction::ClickCitation(index), window, cx);
                                })
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.primary)
                                .child(format!("[{index}]")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(body_font.clone())
                                .text_size(px(ref_size))
                                .line_height(px(ref_lh))
                                .text_color(ink)
                                .child(text),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("reading-ref-page-{block_idx}")))
                                .flex()
                                .flex_none()
                                .px(px(5.))
                                .py(px(1.))
                                .mt(px(2.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    page_cb(
                                        ReadingViewAction::JumpToPdfPage(page_index),
                                        window,
                                        cx,
                                    );
                                })
                                .text_size(px(10.5 * theme.scale))
                                .text_color(muted_ink)
                                .whitespace_nowrap()
                                .child(format!("p. {}", page_index + 1)),
                        );

                    *container = std::mem::replace(container, div()).child(row);
                }
            }
        }

        if let Some(rc) = refs_container.take() {
            article = article.child(rc);
        }
    }

    // Reader Annotations summary at bottom
    if !annotations.is_empty() {
        let mut notes_block = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(8.))
            .pt(px(16.))
            .border_t_1()
            .border_color(rule_color)
            .child(
                div()
                    .font_family(SharedString::from("Source Serif 4"))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ink)
                    .child(format!("Reader Annotations ({})", annotations.len())),
            );

        for (ann_idx, ann) in annotations.iter().enumerate() {
            let dot = parse_hex_color(&ann.color).unwrap_or(theme.amber);
            let quote = ann.text.clone().filter(|t| !t.trim().is_empty());
            let page_index = ann.page_index;
            let jump_cb = Rc::clone(&dispatch);

            let mut body = div().flex().flex_1().flex_col().min_w_0().gap(px(4.));
            if let Some(q) = quote {
                body = body.child(
                    div()
                        .font_family(SharedString::from("Literata"))
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(ink)
                        .child(format!("“{q}”")),
                );
            }
            if !ann.comment.trim().is_empty() {
                body = body.child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .text_color(muted_ink)
                        .child(ann.comment.clone()),
                );
            }
            if !ann.tags.is_empty() {
                let mut tag_row = div().flex().flex_row().flex_wrap().gap(px(4.)).pt(px(2.));
                for t in &ann.tags {
                    tag_row = tag_row.child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(with_alpha(ink, 0.08))
                            .text_size(px(10. * theme.scale))
                            .text_color(muted_ink)
                            .child(t.clone()),
                    );
                }
                body = body.child(tag_row);
            }

            notes_block = notes_block.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(with_alpha(dot, 0.10))
                    .child(div().w(px(3.)).flex_none().rounded_full().bg(dot))
                    .child(body)
                    .child(
                        div()
                            .id(SharedString::from(format!("reading-ann-page-{ann_idx}")))
                            .flex()
                            .flex_none()
                            .h(px(20.))
                            .items_center()
                            .px(px(6.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(move |_, window, cx| {
                                jump_cb(ReadingViewAction::JumpToPdfPage(page_index), window, cx);
                            })
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_ink)
                            .whitespace_nowrap()
                            .child(format!("p. {}", page_index + 1)),
                    ),
            );
        }
        article = article.child(notes_block);
    }

    let scroll_canvas = div()
        .id("reader-reading-canvas")
        .flex()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .items_center()
        .py(px(24.))
        .px(px(24.))
        .child(article);

    div()
        .flex()
        .flex_1()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .bg(canvas_bg)
        .child(scroll_canvas)
}

#[allow(clippy::too_many_arguments)]
fn render_typography_bar(
    options: &ReadingViewOptions,
    current_page: usize,
    ink: Hsla,
    muted_ink: Hsla,
    rule_color: Hsla,
    pill_track_bg: Hsla,
    active_pill_bg: Hsla,
    hover_bg: Hsla,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> Div {
    let font_size = options.clamped_font_size();
    let max_width = options.clamped_max_width();

    // Font family segmented control: Serif | Literata | Sans
    let font_choices: [(&str, &str, &str); 3] = [
        ("reading-font-serif", "Serif", "Source Serif 4"),
        ("reading-font-literata", "Literata", "Literata"),
        ("reading-font-sans", "Sans", "Inter"),
    ];
    let mut font_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .rounded(px(7.))
        .bg(pill_track_bg)
        .p(px(2.))
        .gap(px(2.));
    for (id, label, family) in font_choices {
        let active = options.font_family.eq_ignore_ascii_case(family);
        let cb = Rc::clone(dispatch);
        let target_family = family.to_owned();
        font_group = font_group.child(
            div()
                .id(id)
                .flex()
                .flex_none()
                .h(px(24.))
                .items_center()
                .justify_center()
                .px(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(active_pill_bg).shadow(theme.sm_shadow()))
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |_, window, cx| {
                    cb(ReadingViewAction::SetFont(target_family.clone()), window, cx);
                })
                .text_size(px(11. * theme.scale))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { ink } else { muted_ink })
                .whitespace_nowrap()
                .child(label),
        );
    }

    // Font size controls: A- | size | A+
    let dec_cb = Rc::clone(dispatch);
    let inc_cb = Rc::clone(dispatch);
    let dec_size = (font_size - 1.0).max(ReadingViewOptions::MIN_FONT_SIZE);
    let inc_size = (font_size + 1.0).min(ReadingViewOptions::MAX_FONT_SIZE);

    let size_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .child(
            div()
                .id("reading-font-dec")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(26.))
                .px(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(rule_color)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    dec_cb(ReadingViewAction::SetFontSize(dec_size), window, cx);
                })
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .child("A-"),
        )
        .child(
            div()
                .px(px(3.))
                .text_size(px(10.5 * theme.scale))
                .text_color(muted_ink)
                .whitespace_nowrap()
                .child(format!("{}pt", font_size.round() as u32)),
        )
        .child(
            div()
                .id("reading-font-inc")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(26.))
                .px(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(rule_color)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    inc_cb(ReadingViewAction::SetFontSize(inc_size), window, cx);
                })
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .child("A+"),
        );

    // Measure segmented control: Narrow | Medium | Wide
    let measure_choices: [(&str, &str, f32); 3] = [
        ("reading-measure-narrow", "Narrow", ReadingViewOptions::MEASURE_NARROW),
        ("reading-measure-medium", "Medium", ReadingViewOptions::MEASURE_MEDIUM),
        ("reading-measure-wide", "Wide", ReadingViewOptions::MEASURE_WIDE),
    ];
    let mut measure_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .rounded(px(7.))
        .bg(pill_track_bg)
        .p(px(2.))
        .gap(px(2.));
    for (id, label, width_px) in measure_choices {
        let active = (max_width - width_px).abs() < 45.0;
        let cb = Rc::clone(dispatch);
        measure_group = measure_group.child(
            div()
                .id(id)
                .flex()
                .flex_none()
                .h(px(24.))
                .items_center()
                .justify_center()
                .px(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(active_pill_bg).shadow(theme.sm_shadow()))
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |_, window, cx| {
                    cb(ReadingViewAction::SetMeasure(width_px), window, cx);
                })
                .text_size(px(11. * theme.scale))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { ink } else { muted_ink })
                .whitespace_nowrap()
                .child(label),
        );
    }

    // Back to PDF button
    let back_cb = Rc::clone(dispatch);
    let back_btn = div()
        .id("reading-back-to-pdf")
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .h(px(26.))
        .px(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(rule_color)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            back_cb(ReadingViewAction::JumpToPdfPage(current_page), window, cx);
        })
        .child(icon("arrow-left", 12.5, ink))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .whitespace_nowrap()
                .child("Back to PDF"),
        );

    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(font_group)
                .child(size_group)
                .child(measure_group),
        )
        .child(back_btn)
}
