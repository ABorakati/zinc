//! Which words of a PDF page a mouse drag selects.
//!
//! Like other PDF readers, a drag selects everything between its two ends in reading order: to the
//! end of the first line, all lines between, and the start of the last line, also when it ends in
//! another column. Words come from `PdfDocumentData::page_words`, whose lines are in reading order.

use std::ops::Range;

use crate::pdf_engine::{NormalizedRect, TextWord};

/// Page heights are longer than page widths; this makes distances in page units comparable.
const PAGE_ASPECT: f32 = 1.35;

/// A press and release closer together than this (in page units) is a click, not a drag.
pub(crate) const CLICK_DISTANCE: f32 = 0.01;

/// Which way the text of a selection runs on the page. Sideways text is turned upright first, so
/// that everything below works on lines that run across and follow each other downwards.
#[derive(Clone, Copy, PartialEq)]
enum Turn {
    Upright,
    /// Turned to the left, like the arXiv stamp.
    BottomToTop,
    /// Turned to the right.
    TopToBottom,
}

impl Turn {
    fn of(words: &[TextWord], sideways: bool) -> Self {
        if !sideways {
            return Self::Upright;
        }
        let tops: Vec<f32> = words.iter().filter(|w| w.vertical).map(|w| w.y).collect();
        let down = tops.windows(2).filter(|y| y[1] > y[0]).count();
        if down * 2 > tops.len() {
            Self::TopToBottom
        } else {
            Self::BottomToTop
        }
    }

    fn point(self, (x, y): (f32, f32)) -> (f32, f32) {
        let y = y * PAGE_ASPECT;
        match self {
            Self::Upright => (x, y),
            Self::BottomToTop => (-y, x),
            Self::TopToBottom => (y, -x),
        }
    }

    fn area(self, w: &TextWord) -> Area {
        let a = self.point((w.x, w.y));
        let b = self.point((w.x + w.w, w.y + w.h));
        Area {
            x0: a.0.min(b.0),
            y0: a.1.min(b.1),
            x1: a.0.max(b.0),
            y1: a.1.max(b.1),
        }
    }
}

#[derive(Clone, Copy)]
struct Area {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Area {
    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    fn x_distance(&self, x: f32) -> f32 {
        (self.x0 - x).max(x - self.x1).max(0.0)
    }

    fn y_distance(&self, y: f32) -> f32 {
        (self.y0 - y).max(y - self.y1).max(0.0)
    }

    fn distance(&self, (x, y): (f32, f32)) -> f32 {
        self.x_distance(x).hypot(self.y_distance(y))
    }

    fn shares_column(&self, other: &Area) -> bool {
        self.x0 < other.x1 && self.x1 > other.x0
    }

    /// Whether `line` lies in this area: beside or between the lines that span it.
    fn covers_line(&self, line: &Area) -> bool {
        let middle = (line.y0 + line.y1) / 2.0;
        self.shares_column(line) && self.y0 < middle && middle < self.y1
    }
}

struct Line {
    /// Positions in [`PageText::words`].
    words: Range<usize>,
    area: Area,
    right_to_left: bool,
}

/// Lines that follow each other down one column.
struct Block {
    lines: Range<usize>,
    area: Area,
    /// The area as wide as the column: blank space beside a short heading belongs to the heading.
    zone: Area,
}

/// The upright words of a page, or its sideways ones, in reading order.
struct PageText<'a> {
    turn: Turn,
    words: Vec<(Area, &'a TextWord)>,
    lines: Vec<Line>,
    blocks: Vec<Block>,
}

impl<'a> PageText<'a> {
    fn new(page_words: &'a [TextWord], sideways: bool) -> Self {
        let turn = Turn::of(page_words, sideways);
        let mut words: Vec<(Area, &TextWord)> = page_words
            .iter()
            .filter(|w| w.vertical == sideways)
            .map(|w| (turn.area(w), w))
            .collect();
        let mut lines: Vec<Line> = Vec::new();
        for i in 0..words.len() {
            let area = words[i].0;
            if let Some(line) = lines.last_mut()
                && continues_line(words[i - 1], words[i])
            {
                line.words.end = i + 1;
                line.area = line.area.union(area);
            } else {
                lines.push(Line {
                    words: i..i + 1,
                    area,
                    right_to_left: false,
                });
            }
        }
        for line in &mut lines {
            let line_words = &mut words[line.words.clone()];
            line.right_to_left = is_right_to_left(line_words);
            if line.right_to_left {
                // Many PDFs hold these words in the order they have on the page, from the left.
                line_words.sort_by(|a, b| b.0.x1.total_cmp(&a.0.x1));
            }
        }
        let blocks = blocks(&lines);
        Self {
            turn,
            words,
            lines,
            blocks,
        }
    }

    /// The block a point belongs to. `from` is the block the drag started in: a drag that ends
    /// just outside its column, in the gap to the next one, stays in that column.
    fn block_at(&self, at: (f32, f32), from: Option<&Block>) -> Option<&Block> {
        let at = self.turn.point(at);
        // Blank space belongs to the column around it. Where columns overlap, the line decides.
        let nearest_line = |b: &Block| {
            self.lines[b.lines.clone()]
                .iter()
                .map(|l| l.area.distance(at))
                .fold(f32::INFINITY, f32::min)
        };
        let distance = |b: &Block| {
            let distance = b.zone.distance(at);
            match from {
                Some(from) if distance > 0.0 && b.zone.shares_column(&from.zone) => {
                    let height = self.lines[from.lines.start].area.height();
                    (distance - height * 2.0).max(f32::EPSILON)
                }
                _ => distance,
            }
        };
        self.blocks.iter().min_by(|a, b| {
            (distance(a).total_cmp(&distance(b)))
                .then_with(|| nearest_line(a).total_cmp(&nearest_line(b)))
        })
    }

    fn caret_in(&self, block: &Block, at: (f32, f32)) -> Option<Caret> {
        let at = self.turn.point(at);
        let line = self.lines[block.lines.clone()].iter().min_by(|a, b| {
            (a.area.y_distance(at.1).total_cmp(&b.area.y_distance(at.1)))
                .then_with(|| a.area.x_distance(at.0).total_cmp(&b.area.x_distance(at.0)))
        })?;
        let word = line.words.clone().min_by(|&a, &b| {
            let distance = |i: usize| self.words[i].0.x_distance(at.0);
            distance(a).total_cmp(&distance(b))
        })?;
        let area = self.words[word].0;
        if area.x_distance(at.0) == 0.0 {
            return Some(Caret {
                from: word,
                to: word + 1,
            });
        }
        let after = (at.0 > area.x1) != line.right_to_left;
        let edge = word + usize::from(after);
        Some(Caret {
            from: edge,
            to: edge,
        })
    }
}

/// Whether `word` stands on the same line as `prev`, the word before it.
fn continues_line((prev, a): (Area, &TextWord), (word, b): (Area, &TextWord)) -> bool {
    let overlap = prev.y1.min(word.y1) - prev.y0.max(word.y0);
    if a.vertical {
        // The line numbers of sideways text count its letters.
        return overlap > prev.height().min(word.height()) * 0.5;
    }
    // A raised or lowered character has a line number of its own.
    let height = prev.height().max(word.height());
    let gap = (word.x0 - prev.x1) / height;
    a.line == b.line || (overlap > 0.0 && (-0.5..1.0).contains(&gap))
}

/// Whether most words of a line are Hebrew, Arabic or in a related script.
fn is_right_to_left(words: &[(Area, &TextWord)]) -> bool {
    let is_rtl = |c: char| {
        matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}')
            && c.is_alphabetic()
    };
    let (mut rtl, mut ltr) = (0, 0);
    for (_, w) in words {
        if w.text.chars().any(is_rtl) {
            rtl += 1;
        } else if w.text.chars().any(char::is_alphabetic) {
            ltr += 1;
        }
    }
    rtl > ltr
}

fn blocks(lines: &[Line]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(block) = out.last_mut() {
            let (prev, area) = (&lines[i - 1].area, &line.area);
            let height = prev.height().max(area.height());
            let below = area.y0 > prev.y0 && area.y0 - prev.y1 < height * 1.5;
            if below && block.area.shares_column(area) {
                let joined = block.area.union(*area);
                // A heading over two columns stays out of the first one: together they would
                // cover the second.
                let members = block.lines.start..i + 1;
                let covers_other = (lines.iter().enumerate())
                    .any(|(j, l)| !members.contains(&j) && joined.covers_line(&l.area));
                if !covers_other {
                    block.lines.end = i + 1;
                    block.area = joined;
                    continue;
                }
            }
        }
        out.push(Block {
            lines: i..i + 1,
            area: line.area,
            zone: line.area,
        });
    }
    for i in 0..out.len() {
        let mut zone = out[i].area;
        for near in [i.checked_sub(1), Some(i + 1)] {
            let Some(near) = near.and_then(|n| out.get(n)).map(|b| b.area) else {
                continue;
            };
            let wide = Area {
                x0: zone.x0.min(near.x0),
                x1: zone.x1.max(near.x1),
                ..zone
            };
            // Not over the other column: a title is as wide as both.
            let covers_other = (lines.iter().enumerate())
                .any(|(j, l)| !out[i].lines.contains(&j) && wide.covers_line(&l.area));
            if zone.shares_column(&near) && !covers_other {
                zone = wide;
            }
        }
        out[i].zone = zone;
    }
    out
}

/// Where a point falls in the text: the first word a selection from here on takes, and the end of
/// the words a selection up to here takes. On a word both take it; between two words neither does.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Caret {
    from: usize,
    to: usize,
}

/// The word under a point, with a little room above and below.
fn word_at(words: &[TextWord], (x, y): (f32, f32)) -> Option<&TextWord> {
    const PAD: f32 = 0.004;
    words.iter().find(|w| {
        (w.x..=w.x + w.w).contains(&x) && (w.y - PAD..=w.y + w.h + PAD).contains(&y)
    })
}

/// The words a drag from `anchor` to `focus` (page fractions, either order) selects.
fn words_between(
    words: &[TextWord],
    anchor: (f32, f32),
    focus: (f32, f32),
) -> Vec<&TextWord> {
    let pressed = word_at(words, anchor);
    let moved = (focus.0 - anchor.0).hypot(focus.1 - anchor.1);
    if moved < CLICK_DISTANCE && pressed.is_none() && word_at(words, focus).is_none() {
        return Vec::new();
    }
    // A margin stamp takes no part in selecting the text beside it, unless the drag starts on it.
    let sideways = pressed.map_or_else(|| words.iter().all(|w| w.vertical), |w| w.vertical);
    let text = PageText::new(words, sideways);
    let from = text.block_at(anchor, None);
    let to = text.block_at(focus, from);
    let (Some(a), Some(b)) = (
        from.and_then(|block| text.caret_in(block, anchor)),
        to.and_then(|block| text.caret_in(block, focus)),
    ) else {
        return Vec::new();
    };
    let (first, last) = if (a.from, a.to) <= (b.from, b.to) {
        (a, b)
    } else {
        (b, a)
    };
    let selected = text.words.get(first.from..last.to).unwrap_or_default();
    selected.iter().map(|(_, w)| *w).collect()
}

/// The marked rectangles and the text of a drag. A page without any text gives the dragged area.
pub(crate) fn compute_word_selection(
    words: &[TextWord],
    anchor: (f32, f32),
    focus: (f32, f32),
) -> (Vec<NormalizedRect>, String) {
    if words.is_empty() {
        let (x0, x1) = (anchor.0.min(focus.0), anchor.0.max(focus.0));
        let (y0, y1) = (anchor.1.min(focus.1), anchor.1.max(focus.1));
        if (x1 - x0) > 0.015 && (y1 - y0) > 0.008 {
            let area = NormalizedRect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            };
            return (
                vec![area],
                zn_i18n::t(zn_i18n::MsgId::ReaderSelectedRegion).to_string(),
            );
        }
        return (Vec::new(), String::new());
    }
    let selected = words_between(words, anchor, focus);
    let text = selected
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    (crate::reader_view::merge_words_to_rects(&selected), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two columns of three lines with four words each (`a11`..`a34`, then `b11`..`b34`). The last
    /// line of the left column has one word only.
    fn page() -> Vec<TextWord> {
        let mut out = Vec::new();
        let mut line = 0;
        for (col, x0) in [("a", 0.10), ("b", 0.55)] {
            for row in 0..3 {
                let n = if col == "a" && row == 2 { 1 } else { 4 };
                for i in 0..n {
                    out.push(TextWord {
                        text: format!("{col}{}{}", row + 1, i + 1),
                        x: x0 + i as f32 * 0.09,
                        y: 0.30 + row as f32 * 0.015,
                        w: 0.08,
                        h: 0.011,
                        line,
                        vertical: false,
                    });
                }
                line += 1;
            }
        }
        out
    }

    fn center(words: &[TextWord], text: &str) -> (f32, f32) {
        let w = words.iter().find(|w| w.text == text).expect("word");
        (w.x + w.w / 2.0, w.y + w.h / 2.0)
    }

    fn select(from: &str, to: &str) -> String {
        let words = page();
        let (a, b) = (center(&words, from), center(&words, to));
        let forward = compute_word_selection(&words, a, b).1;
        assert_eq!(forward, compute_word_selection(&words, b, a).1, "both ways");
        forward
    }

    #[test]
    fn a_drag_within_a_line_takes_the_words_between() {
        assert_eq!(select("a12", "a13"), "a12 a13");
        assert_eq!(select("a12", "a12"), "a12");
    }

    #[test]
    fn a_drag_to_the_next_line_takes_the_rest_of_the_first_and_the_start_of_the_second() {
        assert_eq!(select("a12", "a23"), "a12 a13 a14 a21 a22 a23");
        // Also when the drag ends further left than it began.
        assert_eq!(select("a13", "a21"), "a13 a14 a21");
        let words = page();
        let (rects, _) =
            compute_word_selection(&words, center(&words, "a13"), center(&words, "a21"));
        assert_eq!(rects.len(), 2, "one rectangle for each line");
    }

    #[test]
    fn a_drag_into_the_next_column_follows_the_reading_order() {
        // Downwards, sideways and upwards on the page.
        assert_eq!(select("a24", "b31"), "a24 a31 b11 b12 b13 b14 b21 b22 b23 b24 b31");
        assert_eq!(select("a24", "b21"), "a24 a31 b11 b12 b13 b14 b21");
        assert_eq!(select("a31", "b12"), "a31 b11 b12");
    }

    #[test]
    fn blank_space_belongs_to_the_nearest_line_of_its_column() {
        let words = page();
        let from = center(&words, "a22");
        // Right of the short last line, near the other column.
        let end = (0.46, words[8].y + 0.005);
        assert_eq!(compute_word_selection(&words, from, end).1, "a22 a23 a24 a31");
        // Below the column, and in the left margin beside its second line.
        assert_eq!(compute_word_selection(&words, from, (0.3, 0.6)).1, "a22 a23 a24 a31");
        let margin = (0.02, center(&words, "a21").1);
        assert_eq!(
            compute_word_selection(&words, center(&words, "a13"), margin).1,
            "a13 a14"
        );
        // A click on blank space selects nothing.
        assert!(compute_word_selection(&words, end, end).0.is_empty());
        assert!(compute_word_selection(&words, margin, margin).0.is_empty());
    }

    #[test]
    fn a_margin_stamp_is_left_out() {
        let mut words = page();
        words.insert(
            6,
            TextWord {
                text: "stamp".into(),
                x: 0.02,
                y: 0.2,
                w: 0.02,
                h: 0.4,
                line: 99,
                vertical: true,
            },
        );
        let text = compute_word_selection(&words, center(&words, "a13"), center(&words, "a24")).1;
        assert_eq!(text, "a13 a14 a21 a22 a23 a24");
    }

    fn word(text: &str, (x, y, w, h): (f32, f32, f32, f32), line: u32) -> TextWord {
        TextWord {
            text: text.into(),
            x,
            y,
            w,
            h,
            line,
            vertical: false,
        }
    }

    #[test]
    fn a_heading_over_two_columns_does_not_join_the_first() {
        let line = |text, y, line| word(text, (0.10, y, 0.80, 0.011), line);
        // Above both columns, and below them.
        let mut words = vec![line("above", 0.285, 90)];
        words.extend(page());
        words.push(line("below", 0.345, 91));
        let select = |a, b| compute_word_selection(&words, a, b).1;
        let at = |text| center(&words, text);
        assert_eq!(select(at("b12"), at("b21")), "b12 b13 b14 b21");
        // Between two lines of the right column.
        let between = (at("b13").0, 0.313);
        assert_eq!(select(at("b12"), between), "b12 b13");
        // The heading itself still leads into the text, and the text into the last line.
        assert_eq!(select(at("above"), at("a12")), "above a11 a12");
        assert_eq!(select(at("b33"), at("below")), "b33 b34 below");
    }

    #[test]
    fn a_drag_past_the_end_of_a_short_heading_stays_on_its_line() {
        // "2 Methods" with a gap under it, above each column in turn.
        for (col, x) in [("a", 0.10), ("b", 0.55)] {
            let mut words = page();
            let heading = vec![
                word("2", (x, 0.270, 0.01, 0.011), 80),
                word("Methods", (x + 0.02, 0.270, 0.08, 0.011), 80),
            ];
            let first = words.iter().position(|w| w.text.starts_with(col)).unwrap();
            words.splice(first..first, heading);
            let start = center(&words, "2");
            for past in [0.12, 0.2, 0.3] {
                let end = (x + past, start.1);
                let text = compute_word_selection(&words, start, end).1;
                assert_eq!(text, "2 Methods", "column {col}, {past} from its start");
            }
            // On the text below, the drag goes on into it.
            let below = center(&words, &format!("{col}12"));
            let text = compute_word_selection(&words, start, below).1;
            assert_eq!(text, format!("2 Methods {col}11 {col}12"));
        }
    }

    #[test]
    fn a_drag_into_the_gap_between_columns_stays_in_its_column() {
        // The columns of `page` end at 0.45 and start at 0.55; bring them 0.03 apart.
        let mut words = page();
        for w in words.iter_mut().filter(|w| w.text.starts_with('b')) {
            w.x -= 0.07;
        }
        let row = |text| center(&words, text).1;
        for gap in [0.455, 0.465, 0.475] {
            let to_the_left = (gap, row("b11"));
            let text = compute_word_selection(&words, center(&words, "b22"), to_the_left).1;
            assert_eq!(text, "b11 b12 b13 b14 b21 b22", "from the right column to {gap}");
            let to_the_right = (gap, row("a21"));
            let text = compute_word_selection(&words, center(&words, "a12"), to_the_right).1;
            assert_eq!(text, "a12 a13 a14 a21 a22 a23 a24", "from the left column to {gap}");
        }
        // Over the other column itself, the drag goes there.
        let text = compute_word_selection(&words, center(&words, "a31"), center(&words, "b12")).1;
        assert_eq!(text, "a31 b11 b12");
    }

    #[test]
    fn a_click_needs_a_word_under_the_pointer() {
        let words = page();
        let under = (center(&words, "b32").0, 0.8);
        assert!(compute_word_selection(&words, under, under).0.is_empty());
        let near = (under.0 + 0.005, under.1);
        assert!(compute_word_selection(&words, under, near).0.is_empty());
        // A drag from there still selects.
        let end = center(&words, "b31");
        assert_eq!(compute_word_selection(&words, under, end).1, "b31 b32");
        let on = center(&words, "b32");
        assert_eq!(compute_word_selection(&words, on, on).1, "b32");
    }

    /// Two lines of three words, turned to the left or to the right.
    fn sideways(to_the_left: bool) -> Vec<TextWord> {
        let mut out = Vec::new();
        for row in 0..2 {
            for i in 0..3 {
                let (x, y) = (0.2 + row as f32 * 0.03, 0.3 + i as f32 * 0.1);
                let mut w = word(
                    &format!("s{}{}", row + 1, i + 1),
                    (x, y, 0.02, 0.08),
                    // Each has a line number of its own.
                    100 + row * 3 + i,
                );
                w.vertical = true;
                if to_the_left {
                    w.y = 0.8 - w.y;
                } else {
                    w.x = 0.5 - w.x;
                }
                out.push(w);
            }
        }
        out
    }

    #[test]
    fn sideways_words_can_be_selected() {
        for to_the_left in [true, false] {
            let words = sideways(to_the_left);
            let at = |text| center(&words, text);
            let text = compute_word_selection(&words, at("s12"), at("s21")).1;
            assert_eq!(text, "s12 s13 s21");
            let back = compute_word_selection(&words, at("s22"), at("s13")).1;
            assert_eq!(back, "s13 s21 s22");
            // The page has no other text, so blank space beside it leads there too.
            let blank = (0.6, at("s12").1);
            assert!(!compute_word_selection(&words, blank, at("s12")).0.is_empty());

            // Beside upright text, only a drag that starts on a sideways word selects them.
            let mut mixed = page();
            mixed.extend(words.iter().cloned().map(|mut w| {
                w.y += 0.35;
                w
            }));
            let at = |text| center(&mixed, text);
            let from_sideways = compute_word_selection(&mixed, at("s12"), at("s13")).1;
            assert_eq!(from_sideways, "s12 s13");
            let from_upright = compute_word_selection(&mixed, at("a23"), at("s12")).1;
            assert!(!from_upright.contains('s'), "{from_upright}");
        }
    }

    #[test]
    fn right_to_left_lines_run_from_the_right() {
        // Two lines, whose words a PDF holds either in reading order or from the left.
        for from_the_left in [false, true] {
            let mut words = Vec::new();
            for (row, texts) in [["אחת", "שתיים", "שלוש"], ["ארבע", "חמש", "שש"]].iter().enumerate() {
                let mut line: Vec<TextWord> = (texts.iter().enumerate())
                    .map(|(i, t)| {
                        let at = (0.7 - i as f32 * 0.1, 0.3 + row as f32 * 0.015, 0.08, 0.011);
                        word(t, at, row as u32)
                    })
                    .collect();
                if from_the_left {
                    line.reverse();
                }
                words.extend(line);
            }
            let at = |text| center(&words, text);
            let text = compute_word_selection(&words, at("שתיים"), at("ארבע")).1;
            assert_eq!(text, "שתיים שלוש ארבע");
            // The end of the first line is on its left, and its start on its right.
            let y = at("אחת").1;
            let left = compute_word_selection(&words, at("שתיים"), (0.3, y)).1;
            assert_eq!(left, "שתיים שלוש");
            let right = compute_word_selection(&words, at("שתיים"), (0.9, y)).1;
            assert_eq!(right, "אחת שתיים");
        }
    }

    #[test]
    fn a_raised_character_does_not_split_a_column() {
        let mut words = vec![
            word("one", (0.10, 0.300, 0.35, 0.011), 0),
            word("two", (0.10, 0.315, 0.15, 0.011), 1),
            word("3", (0.252, 0.311, 0.006, 0.006), 2),
            word("four", (0.262, 0.315, 0.18, 0.011), 3),
            word("five", (0.10, 0.330, 0.08, 0.011), 4),
        ];
        words.push(word("next", (0.55, 0.300, 0.35, 0.011), 5));
        let end = (0.44, 0.335);
        let text = compute_word_selection(&words, center(&words, "one"), end).1;
        assert_eq!(text, "one two 3 four five");
    }

    #[test]
    fn a_page_without_text_selects_the_dragged_area() {
        let (rects, text) = compute_word_selection(&[], (0.5, 0.5), (0.2, 0.1));
        assert_eq!((rects.len(), text.as_str()), (1, "Selected region"));
    }
}
