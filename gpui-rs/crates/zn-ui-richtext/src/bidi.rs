// Ported from Quiet.md (https://github.com/s1dashu/quiet-md, MIT, (c) 2026 s1dashu), src/editor/bidi.rs,
// via the GPUIX fork. The script and first-strong tests come from zn_ui_theme::bidi.
//! Caret geometry for lines that contain right-to-left scripts. GPUI's
//! `x_for_index` and `closest_index_for_x` assume glyphs run left to right in
//! byte order; the platform returns right-to-left glyphs in visual order with
//! their byte indices running backwards, so those answers land on the wrong
//! side of a word. Lines without such scripts keep GPUI's answers.

#![allow(dead_code)]

use gpui::{LineLayout, Pixels, WrapBoundary};
use std::collections::HashMap;
use std::ops::Range;

/// A strong right-to-left character (shared with the rest of the app).
pub fn is_rtl(c: char) -> bool {
    zn_ui_theme::bidi::is_rtl_char(c)
}

pub fn has_rtl(text: &str) -> bool {
    text.chars().any(is_rtl)
}

/// The line reads right to left: its first strong character belongs to such a script.
pub fn rtl_line(text: &str) -> bool {
    zn_ui_theme::is_rtl(text)
}

/// Paragraph base direction, like HTML's `dir` attribute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dir {
    Ltr,
    Rtl,
    /// From the first strong character of the paragraph; left to right when
    /// it has none (HTML `dir=auto`).
    #[default]
    Auto,
}

impl Dir {
    /// `"ltr"`, `"rtl"` or `"auto"`; anything else is `None`.
    pub fn parse(s: &str) -> Option<Dir> {
        match s {
            "ltr" => Some(Dir::Ltr),
            "rtl" => Some(Dir::Rtl),
            "auto" => Some(Dir::Auto),
            _ => None,
        }
    }

    /// The mark to put in front of a shaped line so the platform picks this
    /// direction, when the text's own first strong letter would pick the other
    /// one. It is added to the shaped string only; see `text.rs` for the mapping.
    pub fn shaping_mark(self, text: &str) -> Option<char> {
        match self {
            Dir::Auto => None,
            d if d.is_rtl(text) == rtl_line(text) => None,
            Dir::Rtl => Some('\u{200F}'),
            Dir::Ltr => Some('\u{200E}'),
        }
    }

    /// The paragraph `text` reads right to left.
    pub fn is_rtl(self, text: &str) -> bool {
        match self {
            Dir::Ltr => false,
            Dir::Rtl => true,
            Dir::Auto => rtl_line(text),
        }
    }
}

/// Arrow keys follow the paragraph's reading direction (the choice Quiet.md's
/// editor makes): in a right-to-left paragraph Right moves backwards through
/// the text and Left forwards. Inside a run of the opposite direction the
/// caret still steps one character per press in that logical direction rather
/// than jumping to the visually adjacent glyph. Returns whether the key moves
/// forward in logical (byte) order.
pub fn moves_forward(right_key: bool, rtl_paragraph: bool) -> bool {
    right_key != rtl_paragraph
}

/// First byte and left x of each wrapped row of a line, from its wrap
/// boundaries. A wrapped line with right-to-left text is laid out row by row
/// in reading order (`text::wrap_bidi`), so its rows are consecutive byte
/// ranges; the leftmost glyph of a right-to-left row is its last character,
/// so there the row starts at the smallest byte offset drawn in it.
pub fn row_starts(layout: &LineLayout, wraps: &[WrapBoundary], text: &str) -> Vec<(usize, Pixels)> {
    let mut out = vec![(0, Pixels::ZERO)];
    for b in wraps {
        let g = &layout.runs[b.run_ix].glyphs[b.glyph_ix];
        out.push((g.index, g.position.x));
    }
    if out.len() > 1 && has_rtl(text) {
        let mut pending = wraps.iter().peekable();
        let mut row = 0;
        for (run_ix, run) in layout.runs.iter().enumerate() {
            for (glyph_ix, g) in run.glyphs.iter().enumerate() {
                if pending.peek().is_some_and(|b| b.run_ix == run_ix && b.glyph_ix == glyph_ix) {
                    pending.next();
                    row += 1;
                }
                if row > 0 {
                    out[row].0 = out[row].0.min(g.index);
                }
            }
        }
    }
    out
}

/// One wrapped row of a line: bytes `start..end`, drawn between `x0` and `x1`
/// of the unwrapped layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub start: usize,
    pub end: usize,
    pub x0: Pixels,
    pub x1: Pixels,
}

impl Row {
    pub fn width(&self) -> Pixels {
        self.x1 - self.x0
    }
}

/// The wrapped rows of a line (one row when it does not wrap).
pub fn rows(layout: &LineLayout, wraps: &[WrapBoundary], text: &str) -> Vec<Row> {
    let mut starts = row_starts(layout, wraps, text);
    starts.push((text.len(), layout.width));
    starts.windows(2).map(|w| Row { start: w[0].0, end: w[1].0, x0: w[0].1, x1: w[1].1 }).collect()
}

/// The row a caret at byte `index` is drawn in. A caret at a wrap boundary
/// stays at the end of the row above, as GPUI's `position_for_index` does.
pub fn row_for_index(rows: &[Row], index: usize) -> usize {
    rows.iter().position(|r| index <= r.end).unwrap_or(rows.len().saturating_sub(1))
}

/// x of the caret at byte `index` in `row`, relative to the row's left edge.
pub fn caret_x(layout: &LineLayout, text: &str, row: &Row, index: usize) -> Pixels {
    let x = if has_rtl(text) {
        x_for_index(layout, text, row.x0..row.x1, index).unwrap_or_else(|| layout.x_for_index(index))
    } else {
        layout.x_for_index(index)
    };
    x.clamp(row.x0, row.x1.max(row.x0)) - row.x0
}

/// Byte offset of the caret stop in `row` nearest to `x`, relative to the
/// row's left edge.
pub fn caret_index(layout: &LineLayout, text: &str, row: &Row, x: Pixels) -> usize {
    let x = x + row.x0;
    let ix = if has_rtl(text) {
        index_for_x(layout, text, row.x0..row.x1, x)
    } else {
        None
    };
    ix.unwrap_or_else(|| layout.closest_index_for_x(x.clamp(row.x0, row.x1.max(row.x0)))).clamp(row.start, row.end)
}

/// Extents of `range` in `row`, relative to the row's left edge. A selection
/// that crosses a change of direction gives several pieces. `range` is
/// clipped to the row; an empty clip gives no piece.
pub fn selection_pieces(layout: &LineLayout, text: &str, row: &Row, range: Range<usize>) -> Vec<(Pixels, Pixels)> {
    let (a, b) = (range.start.max(row.start), range.end.min(row.end));
    if a >= b {
        return vec![];
    }
    if has_rtl(text) {
        let mut parts = ranges_for(layout, text, row.x0..row.x1, a..b);
        for p in &mut parts {
            p.0 -= row.x0;
            p.1 -= row.x0;
        }
        return parts;
    }
    vec![(caret_x(layout, text, row, a), caret_x(layout, text, row, b))]
}

/// One glyph cluster: bytes `ix..end`, drawn between `x0` and `x1`.
#[derive(Clone, Debug)]
struct Cluster {
    ix: usize,
    end: usize,
    x0: Pixels,
    x1: Pixels,
    rtl: bool,
}

/// The clusters drawn in `span` (one wrapped row), left to right.
fn clusters(layout: &LineLayout, text: &str, span: &Range<Pixels>) -> Vec<Cluster> {
    let glyphs: Vec<(usize, Pixels)> = layout.runs.iter().flat_map(|r| r.glyphs.iter()).map(|g| (g.index, g.position.x)).collect();
    let mut starts: Vec<usize> = glyphs.iter().map(|g| g.0).collect();
    starts.sort_unstable();
    starts.dedup();
    let end_of = |ix: usize| starts.get(starts.partition_point(|&s| s <= ix)).copied().unwrap_or(text.len());
    let mut out: Vec<Cluster> = vec![];
    for (i, &(ix, x)) in glyphs.iter().enumerate() {
        let next = glyphs.get(i + 1).map_or(layout.width, |g| g.1);
        let (x0, x1) = (x, next.max(x));
        // Marks and multi-glyph clusters join their base.
        if let Some(last) = out.last_mut().filter(|c| c.ix == ix) {
            last.x0 = last.x0.min(x0);
            last.x1 = last.x1.max(x1);
            continue;
        }
        out.push(Cluster { ix, end: end_of(ix), x0, x1, rtl: false });
    }
    out.retain(|c| c.x0 >= span.start && c.x0 < span.end);
    // A cluster reads right to left when the next character in the text sits
    // to its left (or the previous one to its right); a cluster alone in its
    // direction falls back to its own script, then to the line's.
    let at: HashMap<usize, usize> = out.iter().enumerate().map(|(k, c)| (c.ix, k)).collect();
    let ending: HashMap<usize, usize> = out.iter().enumerate().map(|(k, c)| (c.end, k)).collect();
    let line_rtl = rtl_line(text);
    for k in 0..out.len() {
        let (next, prev) = (at.get(&out[k].end).copied(), ending.get(&out[k].ix).copied());
        out[k].rtl = if next == Some(k + 1) || prev.is_some_and(|p| p + 1 == k) {
            false
        } else if next.is_some_and(|n| n + 1 == k) || prev == Some(k + 1) {
            true
        } else {
            match text[out[k].ix..].chars().next() {
                Some(c) if is_rtl(c) => true,
                Some(c) if c.is_alphabetic() => false,
                _ => line_rtl,
            }
        };
    }
    out
}

/// x of the caret before byte `index`, among the clusters in `span`: the
/// leading edge of the cluster that starts there (its right edge when it
/// reads right to left), or the trailing edge of the last one at the end.
pub fn x_for_index(layout: &LineLayout, text: &str, span: Range<Pixels>, index: usize) -> Option<Pixels> {
    let cs = clusters(layout, text, &span);
    if let Some(c) = cs.iter().find(|c| c.ix <= index && index < c.end) {
        // Inside a ligature (لا): share its width out.
        let f = (index - c.ix) as f32 / (c.end - c.ix) as f32;
        let w = c.x1 - c.x0;
        return Some(if c.rtl { c.x1 - w * f } else { c.x0 + w * f });
    }
    if let Some(c) = cs.iter().filter(|c| c.ix > index).min_by_key(|c| c.ix) {
        return Some(if c.rtl { c.x1 } else { c.x0 });
    }
    cs.iter().max_by_key(|c| c.end).map(|c| if c.rtl { c.x0 } else { c.x1 })
}

/// Byte offset of the caret stop nearest to `x` in `span`.
pub fn index_for_x(layout: &LineLayout, text: &str, span: Range<Pixels>, x: Pixels) -> Option<usize> {
    let cs = clusters(layout, text, &span);
    let dist = |c: &Cluster| if x < c.x0 { c.x0 - x } else if x >= c.x1 { x - c.x1 } else { Pixels::ZERO };
    let c = cs.iter().min_by(|a, b| dist(a).partial_cmp(&dist(b)).unwrap_or(std::cmp::Ordering::Equal))?;
    let left_half = x < c.x0 + (c.x1 - c.x0) / 2.;
    Some(if left_half != c.rtl { c.ix } else { c.end })
}

/// Horizontal extents of `range` in `span`: a selection that crosses a change
/// of direction covers separate pieces of the row.
pub fn ranges_for(layout: &LineLayout, text: &str, span: Range<Pixels>, range: Range<usize>) -> Vec<(Pixels, Pixels)> {
    let mut out: Vec<(Pixels, Pixels)> = vec![];
    let mut joined = false;
    for c in clusters(layout, text, &span) {
        if c.ix >= range.start && c.ix < range.end {
            match out.last_mut() {
                Some(last) if joined => last.1 = c.x1,
                _ => out.push((c.x0, c.x1)),
            }
            joined = true;
        } else {
            joined = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::shaped_run;
    use core::prelude::v1::test;
    use gpui::{FontId, GlyphId, ShapedGlyph, point, px};

    /// A layout with one 10pt glyph per (byte index, x), in the given order.
    fn layout(glyphs: &[(usize, f32)], width: f32, len: usize) -> LineLayout {
        let glyphs = glyphs
            .iter()
            .map(|&(index, x)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(x), px(0.)),
                index,
                is_emoji: false,
            })
            .collect();
        LineLayout {
            font_size: px(16.),
            width: px(width),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![shaped_run(FontId(0), glyphs)],
            len,
        }
    }

    #[test]
    fn dir_parse_and_shaping_marks() {
        assert_eq!(Dir::parse("rtl"), Some(Dir::Rtl));
        assert_eq!(Dir::parse("sideways"), None);
        // A mark is only needed when the forced direction differs from the text's own.
        assert_eq!(Dir::Rtl.shaping_mark("Hello"), Some('\u{200F}'));
        assert_eq!(Dir::Rtl.shaping_mark("\u{627}"), None);
        assert_eq!(Dir::Ltr.shaping_mark("\u{627}"), Some('\u{200E}'));
        assert_eq!(Dir::Ltr.shaping_mark("abc"), None);
        assert_eq!(Dir::Auto.shaping_mark("abc"), None);
    }

    #[test]
    fn paragraph_direction_is_the_first_strong_character() {
        assert!(!rtl_line("12 (Hello) \u{627}"));
        assert!(rtl_line("12 (\u{627}) Hello"));
        // The marks GPUI puts in front of a forced line are strong.
        assert!(rtl_line("\u{200F}Hello"));
        assert!(!rtl_line("\u{200E}\u{627}"));
        // A forced direction wins over the text, `auto` does not.
        assert!(Dir::Rtl.is_rtl("Hello"));
        assert!(!Dir::Ltr.is_rtl("\u{627}"));
        assert!(Dir::Auto.is_rtl("\u{627}"));
    }

    #[test]
    fn arabic_caret_runs_right_to_left() {
        // "ابت": three 2-byte letters, drawn right to left.
        let text = "ابت";
        let l = layout(&[(4, 0.), (2, 10.), (0, 20.)], 30., text.len());
        let all = px(0.)..px(30.);
        let xs: Vec<f32> = (0..=6).step_by(2).map(|i| f32::from(x_for_index(&l, text, all.clone(), i).unwrap())).collect();
        assert_eq!(xs, [30., 20., 10., 0.]);
        assert_eq!(index_for_x(&l, text, all.clone(), px(28.)), Some(0));
        assert_eq!(index_for_x(&l, text, all.clone(), px(22.)), Some(2));
        assert_eq!(index_for_x(&l, text, all.clone(), px(-5.)), Some(6));
        assert_eq!(ranges_for(&l, text, all, 2..6), [(px(0.), px(20.))]);
    }

    #[test]
    fn latin_inside_arabic() {
        // "اب ab": the Latin word sits at the left end of a right-to-left line.
        let text = "اب ab";
        let l = layout(&[(5, 0.), (6, 10.), (4, 20.), (2, 30.), (0, 40.)], 50., text.len());
        let all = px(0.)..px(50.);
        assert!(rtl_line(text));
        assert_eq!(x_for_index(&l, text, all.clone(), 0), Some(px(50.)));
        assert_eq!(x_for_index(&l, text, all.clone(), 5), Some(px(0.)));
        assert_eq!(x_for_index(&l, text, all.clone(), 6), Some(px(10.)));
        // The end of the line is after "b", at its right edge.
        assert_eq!(x_for_index(&l, text, all.clone(), 7), Some(px(20.)));
        // Selecting "ب a" covers two pieces of the row.
        assert_eq!(ranges_for(&l, text, all, 2..6), [(px(0.), px(10.)), (px(20.), px(40.))]);
    }

    #[test]
    fn row_span_limits_the_clusters() {
        // Two rows of a wrapped right-to-left line, laid end to end.
        let text = "ابتث";
        let l = layout(&[(2, 0.), (0, 10.), (6, 20.), (4, 30.)], 40., text.len());
        assert_eq!(x_for_index(&l, text, px(0.)..px(20.), 0), Some(px(20.)));
        assert_eq!(x_for_index(&l, text, px(0.)..px(20.), 4), Some(px(0.)));
        assert_eq!(x_for_index(&l, text, px(20.)..px(40.), 4), Some(px(40.)));
    }

    #[test]
    fn dir_resolution() {
        assert_eq!(Dir::parse("rtl"), Some(Dir::Rtl));
        assert_eq!(Dir::parse("bogus"), None);
        assert!(Dir::Auto.is_rtl("123 مرحبا"));
        assert!(!Dir::Auto.is_rtl("hello مرحبا"));
        assert!(!Dir::Auto.is_rtl("123 ..."));
        assert!(!Dir::Auto.is_rtl(""));
        assert!(Dir::Rtl.is_rtl("abc"));
        assert!(!Dir::Ltr.is_rtl("مرحبا"));
    }

    #[test]
    fn arrows_follow_the_paragraph_direction() {
        assert!(moves_forward(true, false));
        assert!(!moves_forward(false, false));
        assert!(!moves_forward(true, true));
        assert!(moves_forward(false, true));
    }

    #[test]
    fn rows_of_a_wrapped_rtl_line() {
        // "ابت ثجح" shaped as the platform returns it (visual order, indices
        // descending), then wrapped in reading order: the first row holds the
        // first word, each row drawn right to left.
        let text = "ابت ثجح";
        let visual = crate::test_shaping::shape_visual(text, 10.);
        assert_eq!(visual.runs[0].glyphs[0].index, 11, "the platform draws the last letter first");
        let shape = |r: Range<usize>, m: Option<char>| {
            let s: String = m.into_iter().chain(text[r].chars()).collect();
            std::sync::Arc::new(crate::test_shaping::shape_visual(&s, 10.))
        };
        let (l, wraps) = crate::text::wrap_bidi(text, &visual, &[], Some(px(35.)), shape);
        let rows = rows(&l, &wraps, text);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].start, rows[0].end), (0, 7));
        assert_eq!((rows[1].start, rows[1].end), (7, 13));
        assert_eq!((f32::from(rows[0].width()), f32::from(rows[1].width())), (30., 30.));
        // Row 1 reads ا ب ت from the right; its trailing space hangs at the left.
        assert_eq!(f32::from(caret_x(&l, text, &rows[0], 0)), 30.);
        assert_eq!(f32::from(caret_x(&l, text, &rows[0], 2)), 20.);
        assert_eq!(f32::from(caret_x(&l, text, &rows[0], 6)), 0.);
        // Row 2 is "ثجح" in byte order 7..13; its caret x is relative to the row.
        assert_eq!(f32::from(caret_x(&l, text, &rows[1], 7)), 30.);
        assert_eq!(f32::from(caret_x(&l, text, &rows[1], 13)), 0.);
        assert_eq!(row_for_index(&rows, 7), 0);
        assert_eq!(row_for_index(&rows, 9), 1);
        assert_eq!(caret_index(&l, text, &rows[1], px(2.)), 13);
        assert_eq!(caret_index(&l, text, &rows[1], px(28.)), 7);
    }

    #[test]
    fn ltr_line_uses_gpui_geometry() {
        let text = "abcd";
        let l = layout(&[(0, 0.), (1, 10.), (2, 20.), (3, 30.)], 40., text.len());
        let rows = rows(&l, &[], text);
        assert_eq!(f32::from(caret_x(&l, text, &rows[0], 2)), 20.);
        assert_eq!(caret_index(&l, text, &rows[0], px(26.)), 3);
        assert_eq!(caret_index(&l, text, &rows[0], px(500.)), 4);
        assert_eq!(selection_pieces(&l, text, &rows[0], 1..3), [(px(10.), px(30.))]);
        assert!(selection_pieces(&l, text, &rows[0], 2..2).is_empty());
    }

    #[test]
    fn mixed_selection_gives_several_pieces() {
        let text = "اب ab";
        let l = layout(&[(5, 0.), (6, 10.), (4, 20.), (2, 30.), (0, 40.)], 50., text.len());
        let rows = rows(&l, &[], text);
        assert_eq!(selection_pieces(&l, text, &rows[0], 2..6), [(px(0.), px(10.)), (px(20.), px(40.))]);
        // Clipped to the row.
        assert_eq!(selection_pieces(&l, text, &rows[0], 0..100), [(px(0.), px(50.))]);
    }
}
