//! Tables with a caption and level rules: which words stand in which cell.
//!
//! The rules and the caption say where a table is, the empty strips between the words where its
//! columns are. Every cell keeps the words it is made of.
//!
//! A wrong table destroys running text, a missed one leaves the page as it is. So wherever a word
//! does not fit there is no table.

use crate::pdf_engine::TextWord;

/// A line of a page that begins a caption, in parts of the page.
pub(crate) struct Caption {
    /// Its label ("Table 2") if it is the caption of a table.
    pub table: Option<String>,
    pub x: (f32, f32),
    pub y: (f32, f32),
}

pub(crate) struct FoundTable {
    pub label: String,
    /// The words of every cell, row by row, the header first.
    pub cells: Vec<Vec<Vec<usize>>>,
    /// Top and bottom, in parts of the page.
    pub y: (f32, f32),
}

/// More words than this are no table that anybody reads.
const MOST_WORDS: usize = 1500;
/// So many level lines on a page are a drawing.
const MOST_RULES: usize = 1500;

/// Nobody puts more captions on a page.
const MOST_CAPTIONS: usize = 24;

/// A level line in points: left end, right end, height on the page.
type Rule = [f32; 3];

/// The tables of a page. `size` is that of the page in points.
pub(crate) fn find(
    words: &[TextWord],
    rules: &[Rule],
    captions: &[Caption],
    size: (f32, f32),
) -> Vec<FoundTable> {
    let mut found = Vec::new();
    if !(2..=MOST_RULES).contains(&rules.len())
        || captions.len() > MOST_CAPTIONS
        || captions.iter().all(|c| c.table.is_none())
    {
        return found;
    }
    let rules = whole_rules(rules);
    let mut taken = vec![false; words.len()];
    for (at, caption) in captions.iter().enumerate() {
        let Some(label) = &caption.table else {
            continue;
        };
        let mut whole = [true; 2];
        for (below, frame) in frames(&rules, captions, at, size) {
            // A frame that is a table in part only leaves the rest of it in the text.
            if !whole[usize::from(below)] {
                continue;
            }
            let inside = words_in(words, &frame, size);
            if inside.len() > MOST_WORDS || inside.iter().any(|&i| taken[i]) {
                continue;
            }
            let mut frame = frame;
            let mut read = read(words, &inside, &frame, size);
            // A header can have a rule in it from edge to edge.
            if matches!(read, Err(No::Uncertain)) && frame.rules.len() > 3 {
                frame.head = 2;
                read = self::read(words, &inside, &frame, size);
            }
            whole[usize::from(below)] = matches!(read, Err(No::RunningText));
            if let Ok(cells) = read {
                inside.iter().for_each(|&i| taken[i] = true);
                found.push(FoundTable {
                    label: label.clone(),
                    cells,
                    y: (frame.rules[0] / size.1, frame.rules[frame.rules.len() - 1] / size.1),
                });
                break;
            }
        }
    }
    found
}

/// Rules drawn cell by cell, as one.
fn whole_rules(rules: &[Rule]) -> Vec<Rule> {
    let mut sorted = rules.to_vec();
    sorted.sort_by(|a, b| a[2].total_cmp(&b[2]).then(a[0].total_cmp(&b[0])));
    let mut out: Vec<Rule> = Vec::new();
    for level in sorted.chunk_by(|a, b| b[2] - a[2] <= 1.0) {
        let mut level = level.to_vec();
        level.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let mut open: Option<Rule> = None;
        for rule in level {
            match &mut open {
                Some(whole) if rule[0] <= whole[1] + 2.0 => whole[1] = whole[1].max(rule[1]),
                _ => {
                    out.extend(open.take());
                    open = Some(rule);
                }
            }
        }
        out.extend(open);
    }
    out.sort_by(|a, b| a[2].total_cmp(&b[2]));
    out
}

/// A part of the page between rules of one width.
struct Frame {
    /// Its left and right edge.
    x: (f32, f32),
    /// The heights of the rules, from the top.
    rules: Vec<f32>,
    /// The number of the rule under the header; the first one when there is none.
    head: usize,
    /// The heights of shorter rules between them: under a heading over several columns.
    short: Vec<f32>,
}

impl Frame {
    fn body_top(&self) -> f32 {
        self.rules[self.head]
    }
}

/// The parts of the page that can be the table of a caption, the likely ones first.
fn frames(rules: &[Rule], captions: &[Caption], at: usize, size: (f32, f32)) -> Vec<(bool, Frame)> {
    /// As far from its caption as a table begins, in points: a long caption is between.
    const BELOW: f32 = 150.0;
    const ABOVE: f32 = 40.0;
    let place = |c: &Caption| {
        let (x, y) = (c.x, c.y);
        ([x.0 * size.0, x.1 * size.0], [y.0 * size.1, y.1 * size.1])
    };
    let (own_x, own_y) = place(&captions[at]);
    let meets = |rule: &Rule, x: [f32; 2]| rule[0] < x[1] && rule[1] > x[0];
    let mut out: Vec<(f32, bool, Frame)> = Vec::new();
    for below in [true, false] {
        let away = |rule: &Rule| if below { rule[2] - own_y[1] } else { own_y[0] - rule[2] };
        let ahead = (rules.iter()).filter(|r| away(r) > -2.0 && r[1] - r[0] >= 60.0 && meets(r, own_x));
        let mut ahead: Vec<&Rule> = ahead.collect();
        ahead.sort_by(|a, b| away(a).total_cmp(&away(b)));
        let Some(first) = ahead.first().filter(|r| away(r) <= if below { BELOW } else { ABOVE }) else {
            continue;
        };
        let alike = |r: &Rule| (r[0] - first[0]).abs() <= 4.0 && (r[1] - first[1]).abs() <= 4.0;
        // The table ends before the next caption.
        let end = (captions.iter().enumerate())
            .filter(|(i, c)| *i != at && meets(first, place(c).0))
            .map(|(_, c)| if below { place(c).1[0] - own_y[1] } else { own_y[0] - place(c).1[1] })
            .filter(|away| *away > 0.0)
            .fold(f32::MAX, f32::min);
        let mut heights: Vec<f32> = (ahead.iter())
            .filter(|r| alike(r) && away(r) < end)
            .map(|r| r[2])
            .collect();
        // A rule on the far side of the last one belongs to something else, so the longest
        // stretch comes first and shorter ones after it.
        for _ in 0..6 {
            if heights.len() < 2 {
                break;
            }
            // The caption of another table right behind it has the better claim.
            let last = heights[heights.len() - 1];
            let claimed = captions.iter().enumerate().any(|(i, c)| {
                let (x, y) = place(c);
                let near = if below { y[0] - last } else { last - y[1] };
                i != at && c.table.is_some() && meets(first, x) && (-2.0..away(first)).contains(&near)
            });
            if !claimed {
                let mut rules = heights.clone();
                rules.sort_by(f32::total_cmp);
                // A double line is one.
                rules.dedup_by(|b, a| *b - *a < 4.0);
                if rules.len() < 2 {
                    break;
                }
                let (top, bottom) = (rules[0], rules[rules.len() - 1]);
                let short = (ahead.iter())
                    .filter(|r| !alike(r) && r[2] > top + 1.0 && r[2] < bottom - 1.0)
                    .map(|r| r[2])
                    .collect();
                let head = usize::from(rules.len() > 2);
                out.push((away(first), below, Frame { x: (first[0], first[1]), rules, head, short }));
            }
            heights.pop();
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, below, frame)| (below, frame)).collect()
}

/// The words between the rules of a frame.
fn words_in(words: &[TextWord], frame: &Frame, size: (f32, f32)) -> Vec<usize> {
    let (top, bottom) = (frame.rules[0], frame.rules[frame.rules.len() - 1]);
    (words.iter().enumerate())
        .filter(|(_, w)| {
            let (x, y) = ((w.x + w.w / 2.0) * size.0, (w.y + w.h / 2.0) * size.1);
            !w.style.hidden && x > frame.x.0 - 3.0 && x < frame.x.1 + 3.0 && y > top && y < bottom
        })
        .map(|(i, _)| i)
        .collect()
}

/// Why there is no table.
#[derive(Clone, Copy, PartialEq, Eq)]
enum No {
    /// Lines of text as wide as the table: a note under it, or the text between two tables.
    RunningText,
    Uncertain,
}

/// The cells between the rules of a frame, or nothing when they are not certainly a table.
fn read(
    words: &[TextWord],
    inside: &[usize],
    frame: &Frame,
    size: (f32, f32),
) -> Result<Vec<Vec<Vec<usize>>>, No> {
    if inside.len() < 6 || inside.iter().any(|&i| words[i].vertical) {
        return Err(No::Uncertain);
    }
    let mut heights: Vec<f32> = inside.iter().map(|&i| words[i].h * size.1).collect();
    heights.sort_by(f32::total_cmp);
    let em = heights[heights.len() / 2];
    let whole = pieces(words, inside, em, size, &[], 0.0);
    let channels = channels(words, &whole, frame, em, size);
    let pieces = pieces(words, inside, em, size, &channels, frame.body_top());
    if has_running_text(&pieces, frame, em) {
        return Err(No::RunningText);
    }
    let grid = Grid::new(&pieces, frame, &channels).ok_or(No::Uncertain)?;
    let rows = grid.whole_rows(words, frame);
    let filled = |row: &Vec<Vec<usize>>| row.iter().filter(|cell| !cell.is_empty()).count();
    let columns = rows[0].len();
    let certain = columns >= 2
        && rows.len() >= 2
        && rows.iter().filter(|row| filled(row) >= 2).count() * 2 >= rows.len()
        && (0..columns).all(|c| rows.iter().filter(|row| !row[c].is_empty()).count() >= 2)
        // Nothing may be lost, and nothing be there twice.
        && rows.iter().flatten().map(Vec::len).sum::<usize>() == inside.len();
    certain.then_some(rows).ok_or(No::Uncertain)
}

/// Words with no more than a word space between them, and their place in points.
struct Piece {
    words: Vec<usize>,
    x: (f32, f32),
    y: (f32, f32),
}

impl Piece {
    fn middle(&self) -> f32 {
        (self.y.0 + self.y.1) / 2.0
    }

    fn on_line_of(&self, other: &Piece) -> bool {
        let shared = self.y.1.min(other.y.1) - self.y.0.max(other.y.0);
        shared > 0.5 * (self.y.1 - self.y.0).min(other.y.1 - other.y.0)
    }
}

fn pieces(
    words: &[TextWord],
    inside: &[usize],
    em: f32,
    size: (f32, f32),
    channels: &[(f32, f32)],
    body_top: f32,
) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for &i in inside {
        let word = &words[i];
        let x = (word.x * size.0, (word.x + word.w) * size.0);
        let y = (word.y * size.1, (word.y + word.h) * size.1);
        if let Some(piece) = out.last_mut() {
            let gap = x.0 - piece.x.1;
            let line = piece.words.last().map(|&last| words[last].line);
            let divided = y.1 > body_top && channels.iter().any(|c| c.0.max(piece.x.1) + 0.1 < c.1.min(x.0));
            if line == Some(word.line) && gap < em * 0.33 && gap > -em * 0.5 && !divided {
                piece.words.push(i);
                piece.x = (piece.x.0.min(x.0), piece.x.1.max(x.1));
                // The place of the largest word: signs above and below do not count.
                if y.1 - y.0 > piece.y.1 - piece.y.0 {
                    piece.y = y;
                }
                continue;
            }
        }
        out.push(Piece { words: vec![i], x, y });
    }
    out
}

/// Pieces in rows and columns.
struct Grid<'a> {
    pieces: &'a [Piece],
    rows: Vec<Vec<Vec<usize>>>,
}

impl<'a> Grid<'a> {
    /// The lines as rows, with the columns between the channels. Nothing when a word does not
    /// fit.
    fn new(pieces: &'a [Piece], frame: &Frame, channels: &[(f32, f32)]) -> Option<Self> {
        if channels.is_empty() {
            return None;
        }
        let body_top = frame.body_top();
        let starts = std::iter::once(f32::MIN).chain(channels.iter().map(|c| c.1));
        let ends = channels.iter().map(|c| c.0).chain([f32::MAX]);
        let columns: Vec<(f32, f32)> = starts.zip(ends).collect();
        let mut rows = Vec::new();
        for line in lines_of(pieces) {
            let mut row = vec![Vec::new(); columns.len()];
            let alone = line.len() == 1;
            for p in line {
                let (left, right) = pieces[p].x;
                let mut over = (0..columns.len())
                    .filter(|&c| columns[c].0 < right - 0.1 && columns[c].1 > left + 0.1);
                let column = match (over.next(), over.next()) {
                    (Some(column), None) => column,
                    // In the room between two columns, as headings can be: the nearer one.
                    (None, _) => channels.iter().filter(|c| c.0 + c.1 < left + right).count(),
                    // A heading over several columns, or over the rows of a group.
                    (Some(first), _) if alone || pieces[p].middle() < body_top => first,
                    _ => return None,
                };
                row[column].push(p);
            }
            rows.push(row);
        }
        let grid = Self { pieces, rows };
        grid.has_one_text_per_cell(body_top).then_some(grid)
    }

    /// Two pieces far apart in a cell are the texts of two columns that were not told apart.
    fn has_one_text_per_cell(&self, body_top: f32) -> bool {
        let is_mixed = |cell: &&Vec<usize>| {
            let mut pieces: Vec<&Piece> = cell.iter().map(|&p| &self.pieces[p]).collect();
            pieces.sort_by(|a, b| a.x.0.total_cmp(&b.x.0));
            pieces.iter().enumerate().any(|(at, a)| {
                let next = pieces[at + 1..].iter().find(|b| a.on_line_of(b));
                next.is_some_and(|b| b.x.0 - a.x.1 > (a.y.1 - a.y.0).max(b.y.1 - b.y.0))
            })
        };
        let cells = || {
            let filled = self.rows.iter().flatten().filter(|cell| !cell.is_empty());
            filled.filter(|cell| self.pieces[cell[0]].middle() > body_top)
        };
        cells().filter(is_mixed).count() * 20 <= cells().count()
    }

    /// The words of the cells, with the lines of one row put together.
    fn whole_rows(self, words: &[TextWord], frame: &Frame) -> Vec<Vec<Vec<usize>>> {
        let pieces = self.pieces;
        let middle = |row: &Vec<Vec<usize>>| {
            let of_row = row.iter().flatten().map(|&p| pieces[p].middle());
            of_row.clone().sum::<f32>() / of_row.count().max(1) as f32
        };
        // The part between two rules that a row is in.
        let part = |row: &Vec<Vec<usize>>| frame.rules.iter().filter(|y| **y < middle(row)).count();
        let head = frame.head;
        let last = frame.rules.len() - 1;
        // With a rule after every row the rules say what a row is.
        let ruled = last >= head + 3 && {
            let part = &part;
            let lines_in = |n: usize| self.rows.iter().filter(move |row| part(row) == n);
            let filled = |row: &&Vec<Vec<usize>>| row.iter().filter(|c| !c.is_empty()).count();
            (head + 1..=last).all(|n| {
                let numbers = |c: usize| {
                    let whole = |p: &usize| is_whole_number(words, &pieces[*p]);
                    lines_in(n).filter(|row| row[c].iter().any(whole)).count()
                };
                let columns = self.rows[0].len();
                lines_in(n).filter(|row| filled(row) == columns).count() < 2
                    && (0..columns).filter(|&c| numbers(c) > 1).count() < 2
            })
        };
        let is_number = |cell: &[usize]| {
            let text: String = (cell.iter().flat_map(|&p| &pieces[p].words))
                .map(|&i| words[i].text.as_str())
                .collect();
            let digits = text.chars().filter(char::is_ascii_digit).count();
            digits * 2 >= text.chars().filter(|c| c.is_alphanumeric()).count()
        };
        // A heading over several columns does not go on in the line under it.
        let mut starts: Vec<f32> = vec![f32::MAX; self.rows[0].len()];
        for row in self.rows.iter().filter(|row| part(row) > head) {
            for (cell, start) in row.iter().zip(&mut starts) {
                *start = cell.iter().map(|&p| pieces[p].x.0).fold(*start, f32::min);
            }
        }
        let is_over_several = |row: &Vec<Vec<usize>>| {
            row.iter().flatten().any(|&p| {
                let (left, right) = pieces[p].x;
                starts.iter().filter(|start| **start > left && **start < right).count() > 1
            })
        };
        let mut out: Vec<Vec<Vec<usize>>> = Vec::new();
        let mut before: Option<(usize, f32, bool)> = None;
        for row in self.rows {
            let (part, at) = (part(&row), middle(&row));
            let goes_on = before.zip(out.last()).is_some_and(|((part_before, above, over_several), last)| {
                let divided = frame.short.iter().any(|y| *y > above && *y < at);
                part == part_before
                    && !divided
                    && if (1..=head).contains(&part) {
                        !over_several
                    } else {
                        // The second line of a text: nothing in the first column, no numbers.
                        ruled
                            || row[0].is_empty()
                                && row.iter().zip(last).all(|(cell, above)| {
                                    let more = || !is_number(cell) || is_unfinished(words, pieces, above);
                                    cell.is_empty() || !above.is_empty() && more()
                                })
                    }
            });
            before = Some((part, at, is_over_several(&row)));
            match out.last_mut() {
                Some(last) if goes_on => {
                    last.iter_mut().zip(row).for_each(|(cell, more)| cell.extend(more));
                }
                _ => out.push(row),
            }
        }
        let words_of = |cell: Vec<usize>| {
            cell.into_iter().flat_map(|p| pieces[p].words.iter().copied()).collect()
        };
        out.into_iter().map(|row| row.into_iter().map(words_of).collect()).collect()
    }
}

/// Whether a piece is a number that ends where it does: not the first line of "(1.2 to".
fn is_whole_number(words: &[TextWord], piece: &Piece) -> bool {
    let mut open = 0i32;
    let mut digits = 0usize;
    let mut letters = 0usize;
    for c in piece.words.iter().flat_map(|&i| words[i].text.chars()) {
        match c {
            '(' | '[' => open += 1,
            ')' | ']' => open -= 1,
            _ if c.is_ascii_digit() => digits += 1,
            _ if c.is_alphabetic() => letters += 1,
            _ => {}
        }
    }
    open == 0 && digits > letters
}

/// Whether lines of text as wide as the table are in it, but for one: that is a heading.
fn has_running_text(pieces: &[Piece], frame: &Frame, em: f32) -> bool {
    let width = frame.x.1 - frame.x.0;
    let is_text = |line: &Vec<usize>| {
        let mut end = pieces[line[0]].x.1;
        let word_spaces = line.iter().all(|&p| {
            let gap = pieces[p].x.0 - end;
            end = end.max(pieces[p].x.1);
            gap < em * 0.8
        });
        let left = pieces[line[0]].x.0;
        word_spaces && left < frame.x.0 + 0.1 * width && end - left > 0.5 * width
    };
    let lines = lines_of(pieces);
    lines.last().is_some_and(is_text) || lines.iter().filter(|line| is_text(line)).count() > 1
}

/// The pieces of every line, from the top.
fn lines_of(pieces: &[Piece]) -> Vec<Vec<usize>> {
    let height = |p: usize| pieces[p].y.1 - pieces[p].y.0;
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by(|&a, &b| pieces[a].middle().total_cmp(&pieces[b].middle()));
    let mut lines: Vec<Vec<usize>> = Vec::new();
    for p in order {
        let on = lines.iter_mut().rev().take(3).find(|line| {
            let tall = line.iter().copied().max_by(|&a, &b| height(a).total_cmp(&height(b)));
            tall.is_some_and(|tall| pieces[tall].on_line_of(&pieces[p]))
        });
        match on {
            Some(line) => line.push(p),
            None => lines.push(vec![p]),
        }
    }
    for line in &mut lines {
        line.sort_by(|&a, &b| pieces[a].x.0.total_cmp(&pieces[b].x.0));
    }
    lines
}

/// The room between the columns: no word of the rows reaches into it, and in most rows it is
/// wider than a word space.
fn channels(
    words: &[TextWord],
    pieces: &[Piece],
    frame: &Frame,
    em: f32,
    size: (f32, f32),
) -> Vec<(f32, f32)> {
    let body_top = frame.body_top();
    let lines: Vec<Vec<(f32, f32)>> = (lines_of(pieces).iter())
        .filter(|line| line.len() > 1 && pieces[line[0]].middle() > body_top)
        .map(|line| {
            let words = line.iter().flat_map(|&p| &pieces[p].words).map(|&i| &words[i]);
            let mut x: Vec<(f32, f32)> =
                words.map(|w| (w.x * size.0, (w.x + w.w) * size.0)).collect();
            x.sort_by(|a, b| a.0.total_cmp(&b.0));
            x
        })
        .collect();
    let mut all: Vec<(f32, f32)> = lines.iter().flatten().copied().collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    let mut end = f32::MAX;
    for (left, right) in all {
        if left > end + em * 0.3 {
            let (mut both, mut wide) = (0, 0);
            for line in &lines {
                let before = line.iter().map(|x| x.1).filter(|x| *x <= end).fold(f32::MIN, f32::max);
                let after = line.iter().map(|x| x.0).filter(|x| *x >= left).fold(f32::MAX, f32::min);
                if before > f32::MIN && after < f32::MAX {
                    both += 1;
                    wide += usize::from(after - before >= em * 0.6);
                }
            }
            if wide * 3 > both * 2 {
                out.push((end, left));
            }
        }
        end = if end == f32::MAX { right } else { end.max(right) };
    }
    out
}

/// Whether the text of a cell ends in the middle: after a comma, or in brackets.
fn is_unfinished(words: &[TextWord], pieces: &[Piece], cell: &[usize]) -> bool {
    let chars = || {
        let words_of = cell.iter().flat_map(|&p| &pieces[p].words);
        words_of.flat_map(|&i| words[i].text.chars())
    };
    let open = chars().filter(|c| matches!(c, '(' | '[' | '（')).count();
    let closed = chars().filter(|c| matches!(c, ')' | ']' | '）')).count();
    open > closed || chars().last().is_some_and(|c| matches!(c, ',' | '，' | ';' | '；'))
}

#[cfg(test)]
mod tests {
    use crate::paper_markdown::{PaperLineKind, PaperMarkdown, build_paper_markdown};
    use crate::pdf_engine::PdfDocumentData;
    use crate::test_pdf::pdf_with_pages;

    fn text(x: f32, y: f32, text: &str) -> String {
        format!("BT /F1 10 Tf {x} {y} Td ({text}) Tj ET\n")
    }

    fn rule(y: f32) -> String {
        format!("0.5 w 72 {y} m 372 {y} l S\n")
    }

    /// Lines of cells at 80, 180 and 280 points, from `y` down.
    fn rows(y: f32, rows: &[[&str; 3]]) -> String {
        let cells = rows.iter().enumerate().flat_map(|(at, row)| {
            let place = move |c: usize| (80.0 + 100.0 * c as f32, y - 14.0 * at as f32);
            row.iter().enumerate().map(move |(c, cell)| text(place(c).0, place(c).1, cell))
        });
        cells.collect()
    }

    const ROWS: [[&str; 3]; 4] = [
        ["Well", "Depth", "Level"],
        ["North", "12.5 m", "3.41"],
        ["South", "", "2.17"],
        ["Harbour", "48 m", "0.96"],
    ];

    fn three_line_table(y: f32) -> String {
        [rule(y), rows(y - 12.0, &ROWS[..1]), rule(y - 17.0), rows(y - 29.0, &ROWS[1..]), rule(y - 62.0)]
            .concat()
    }

    fn read(content: &str) -> (PdfDocumentData, PaperMarkdown) {
        let bytes = pdf_with_pages(&[content.to_owned()], &[]);
        let doc = PdfDocumentData::from_bytes(bytes).expect("open");
        let paper = build_paper_markdown(&doc);
        (doc, paper)
    }

    fn table_rows(paper: &PaperMarkdown) -> Vec<&str> {
        let rows = paper.lines.iter().filter(|l| l.kind == PaperLineKind::Table);
        rows.map(|l| l.markdown.as_str()).filter(|m| m.starts_with('|') && !m.contains("---")).collect()
    }

    /// Every word of the page is in the paper's text once.
    fn assert_each_word_once(doc: &PdfDocumentData, paper: &PaperMarkdown) {
        let mut page: Vec<&str> = doc.page_words[0].iter().map(|w| w.text.as_str()).collect();
        let lines = paper.lines.iter().filter(|l| !l.markdown.contains("---"));
        let mut read: Vec<&str> = lines
            .flat_map(|l| l.text.split(|c: char| c.is_whitespace() || matches!(c, '|' | '[' | ']')))
            .filter(|word| !word.is_empty())
            .collect();
        page.sort_unstable();
        read.sort_unstable();
        assert_eq!(page, read);
    }

    #[test]
    fn a_table_between_rules_keeps_every_word_and_its_rows_know_their_place() {
        let before = "The wells were measured twice a day in the whole summer of that year";
        let content = [
            text(72.0, 700.0, before),
            text(72.0, 670.0, "Table 1 Levels of the wells"),
            three_line_table(660.0),
            text(72.0, 560.0, "All levels are lower than in the years before this one was read"),
        ]
        .concat();
        let (doc, paper) = read(&content);
        assert_eq!(
            table_rows(&paper),
            [
                "| Well | Depth | Level |",
                "| North | 12.5 m | 3.41 |",
                "| South |  | 2.17 |",
                "| Harbour | 48 m | 0.96 |",
            ]
        );
        assert_each_word_once(&doc, &paper);
        let row = paper.lines.iter().find(|l| l.markdown.contains("South")).expect("row");
        let words: Vec<&str> = (row.words.iter())
            .map(|w| doc.page_words[0][w.word_index as usize].text.as_str())
            .collect();
        assert_eq!(words, ["South", "2.17"]);
        assert!(paper.lines.iter().all(|l| paper.table_hint(l).is_none()));
    }

    #[test]
    fn text_between_two_tables_of_one_width_stays_text() {
        let between = "Between the tables the text goes on over the whole width of it";
        let content = [
            text(72.0, 720.0, "Table 1 Levels in spring"),
            three_line_table(710.0),
            text(72.0, 630.0, between),
            text(72.0, 616.0, "and says what the wells were like in the time after the spring"),
            rule(600.0),
            rows(588.0, &[["East", "West", "Sum"]]),
            rule(583.0),
            rows(571.0, &[["11.2", "31.5", "42.7"], ["16.4", "10.1", "26.5"]]),
            rule(550.0),
        ]
        .concat();
        let (doc, paper) = read(&content);
        assert_eq!(table_rows(&paper).len(), 4 + 3, "{:?}", table_rows(&paper));
        let line = paper.lines.iter().find(|l| l.text.contains("Between the tables")).expect("text");
        assert_eq!(line.kind, PaperLineKind::Text);
        assert_each_word_once(&doc, &paper);
    }

    #[test]
    fn a_table_with_a_word_across_its_columns_is_left_and_the_assistant_told() {
        let content = [
            text(72.0, 670.0, "Table 1 Levels of the wells"),
            rule(660.0),
            rows(648.0, &ROWS[..1]),
            rule(643.0),
            rows(631.0, &ROWS[1..]),
            text(80.0, 589.0, "Mole"),
            text(150.0, 589.0, "not-measured-because-the-harbour-was-closed"),
            rule(582.0),
        ]
        .concat();
        let (doc, paper) = read(&content);
        assert_each_word_once(&doc, &paper);
        let hints: Vec<String> = paper.lines.iter().filter_map(|l| paper.table_hint(l)).collect();
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert!(hints[0].contains("Table 1") || hints[0].contains("page 1"), "{hints:?}");
        assert!(paper.lines.iter().all(|l| !l.text.contains("Zinc:")), "the paper's text is its own");
    }

    #[test]
    fn aligned_text_without_a_caption_is_a_table_only_between_rules() {
        let grid = rows(648.0, &ROWS);
        assert!(table_rows(&read(&grid).1).is_empty());
        let ruled = [rule(660.0), grid, rule(601.0)].concat();
        assert_eq!(table_rows(&read(&ruled).1).len(), 4);
    }
}
