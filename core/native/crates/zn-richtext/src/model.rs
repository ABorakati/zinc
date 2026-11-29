// Ported from Quiet.md (fdl_core), MIT, (c) 2026 s1dashu. See NOTICE.
//! In-memory document model: blocks of flat rich text with U+FFFC inline
//! atoms, mirroring Zotero's note schema closely enough to round-trip it.

use serde_json::Value;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u64);

impl BlockId {
    /// A fresh id; deliberately not `Default`, which would read as a fixed value.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        BlockId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// The object replacement character standing for an inline atom.
pub const ATOM: &str = "\u{fffc}";

/// A CSS colour string exactly as the note stores it (`#ff666680`, `red`, ...).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ColorName(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Sub,
    Sup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationKind {
    Highlight,
    Underline,
}

/// A Zotero annotation (`highlight` / `underline_annotation`): a wrapper
/// around editable text, so a mark. `id` is per source node, which keeps two
/// adjacent annotations with equal attrs apart; `attrs` is written back as is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotation {
    pub kind: AnnotationKind,
    pub id: u32,
    pub attrs: Arc<Value>,
    /// The marks of the annotation node itself (`<strong><span class="highlight">` is a highlight
    /// node carrying `strong`, not a highlight around bold text), written back on the node as read.
    pub marks: Option<Arc<Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// The underline mark's attrs object (`color`), written back as is.
    pub underline_attrs: Option<Arc<Value>>,
    pub strike: bool,
    pub code: bool,
    pub script: Option<Script>,
    /// The link's `href`; `link_attrs` is the whole mark attrs object (`title`, ...).
    pub link: Option<String>,
    pub link_attrs: Option<Arc<Value>>,
    pub text_color: Option<ColorName>,
    pub bg_color: Option<ColorName>,
    pub annotation: Option<Annotation>,
    /// Inline atom (citation, image, math, unknown node). Each atom is one
    /// U+FFFC in the text.
    pub inline: Option<InlineKind>,
}

/// An inline atom. The `Value`s are the node's attrs (`Other`: the whole
/// node) and are written back untouched. Equality is by value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineKind {
    Citation(Arc<Value>),
    /// LaTeX source.
    Math(String),
    Image(Arc<Value>),
    Other(Arc<Value>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub len: usize,
    pub marks: Marks,
}

/// Plain text plus a run-length list of marks. `runs` always covers `text`
/// exactly (sum of lens == text.len()), with no zero-length runs and adjacent
/// runs having different marks. A `\n` is a hard break.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichText {
    pub text: String,
    pub runs: Vec<Run>,
}

impl RichText {
    /// The text with maths replaced by their LaTeX source and other atoms dropped.
    pub fn plain_text(&self) -> String {
        if !self.text.contains(ATOM) {
            return self.text.clone();
        }
        let mut out = String::with_capacity(self.text.len());
        for (r, m) in self.spans() {
            match &m.inline {
                Some(InlineKind::Math(src)) => (0..self.text[r].chars().count()).for_each(|_| out.push_str(src)),
                Some(_) => {}
                None => out.push_str(&self.text[r]),
            }
        }
        out
    }

    pub fn plain(s: impl Into<String>) -> Self {
        let text: String = s.into();
        let runs = if text.is_empty() {
            vec![]
        } else {
            vec![Run { len: text.len(), marks: Marks::default() }]
        };
        RichText { text, runs }
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn push(&mut self, s: &str, marks: Marks) {
        if s.is_empty() {
            return;
        }
        self.text.push_str(s);
        match self.runs.last_mut() {
            Some(last) if last.marks == marks => last.len += s.len(),
            _ => self.runs.push(Run { len: s.len(), marks }),
        }
    }

    pub fn append(&mut self, other: &RichText) {
        let mut off = 0;
        for run in &other.runs {
            self.push(&other.text[off..off + run.len], run.marks.clone());
            off += run.len;
        }
    }

    /// Iterate `(range, marks)` for every run.
    pub fn spans(&self) -> impl Iterator<Item = (Range<usize>, &Marks)> {
        let mut off = 0;
        self.runs.iter().map(move |r| {
            let range = off..off + r.len;
            off += r.len;
            (range, &r.marks)
        })
    }

    pub fn marks_at(&self, offset: usize) -> Marks {
        // Marks that typing at `offset` should inherit: the run ending at or
        // containing offset (prefer the left side, like most editors).
        let mut last = Marks::default();
        for (range, marks) in self.spans() {
            if range.start < offset && offset < range.end {
                // Strictly inside a run: links and inline code extend too.
                return Marks { inline: None, ..marks.clone() };
            }
            if range.start < offset && offset == range.end {
                return typing_marks(marks);
            }
            if range.start >= offset {
                if offset == 0 {
                    return typing_marks(marks);
                }
                break;
            }
            last = marks.clone();
        }
        typing_marks(&last)
    }

    /// `range` clamped to the text and moved back onto character
    /// boundaries, so a stale offset can't panic in a string slice.
    fn clamp(&self, range: Range<usize>) -> Range<usize> {
        debug_assert!(self.text.is_char_boundary(range.start.min(self.len())) && self.text.is_char_boundary(range.end.min(self.len())), "{range:?} in {:?}", self.text);
        let e = self.text.floor_char_boundary(range.end);
        self.text.floor_char_boundary(range.start).min(e)..e
    }

    pub fn slice(&self, range: Range<usize>) -> RichText {
        let range = self.clamp(range);
        let mut out = RichText::default();
        for (r, marks) in self.spans() {
            let s = r.start.max(range.start);
            let e = r.end.min(range.end);
            if s < e {
                out.push(&self.text[s..e], marks.clone());
            }
        }
        out
    }

    pub fn replace(&mut self, range: Range<usize>, insert: &RichText) {
        let mut out = self.slice(0..range.start);
        out.append(insert);
        out.append(&self.slice(range.end..self.len()));
        *self = out;
    }

    pub fn insert_plain(&mut self, offset: usize, s: &str, marks: Marks) {
        let mut ins = RichText::default();
        ins.push(s, marks);
        self.replace(offset..offset, &ins);
    }

    pub fn split_off(&mut self, offset: usize) -> RichText {
        let tail = self.slice(offset..self.len());
        *self = self.slice(0..offset);
        tail
    }

    /// Apply `f` to marks of every run overlapping `range`.
    pub fn update_marks(&mut self, range: Range<usize>, f: impl Fn(&mut Marks)) {
        let range = self.clamp(range);
        if range.is_empty() {
            return;
        }
        let mut out = RichText::default();
        for (r, marks) in self.spans() {
            let a = r.start;
            let b = r.end;
            let s = a.max(range.start).min(b);
            let e = b.min(range.end).max(s);
            out.push(&self.text[a..s], marks.clone());
            let mut m = marks.clone();
            f(&mut m);
            out.push(&self.text[s..e], m);
            out.push(&self.text[e..b], marks.clone());
        }
        *self = out;
    }

    /// True if every char in range satisfies predicate.
    pub fn all_marks(&self, range: Range<usize>, f: impl Fn(&Marks) -> bool) -> bool {
        if range.is_empty() {
            return f(&self.marks_at(range.start));
        }
        self.spans()
            .filter(|(r, _)| r.start < range.end && r.end > range.start)
            .all(|(_, m)| f(m))
    }
}

/// Marks inherited by newly typed text: links, code, annotations and atoms
/// don't extend.
fn typing_marks(m: &Marks) -> Marks {
    Marks { link: None, link_attrs: None, code: false, annotation: None, inline: None, ..m.clone() }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableCell {
    pub blocks: Vec<Block>,
    pub bg: Option<ColorName>,
    /// The cell node's attrs as read (`colwidth`, ...), written back with
    /// `colspan`, `rowspan` and `background` taken from the fields.
    pub attrs: Option<Value>,
    pub colspan: u32,
    pub rowspan: u32,
    /// `Some(is_th)` when the cell was read with a type its position does not give (a `table_header` in a body
    /// row, a `table_cell` in the header row or column); `None` follows `header_rows` / `header_col`.
    pub header: Option<bool>,
}

impl TableCell {
    pub fn empty() -> Self {
        TableCell {
            blocks: vec![Block::text("")],
            bg: None,
            attrs: None,
            colspan: 1,
            rowspan: 1,
            header: None,
        }
    }

    /// A grid slot hidden under a merged cell (spans 0 × 0, no content).
    pub fn covered() -> Self {
        TableCell { blocks: vec![], bg: None, attrs: None, colspan: 0, rowspan: 0, header: None }
    }

    pub fn is_covered(&self) -> bool {
        self.colspan == 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub col_widths: Vec<f32>,
    pub header_rows: usize,
    /// The first column is a header column (标题列).
    pub header_col: bool,
    /// A full rows × columns grid; slots hidden under a merged cell hold
    /// [`TableCell::covered`] (DocxXML simply omits them).
    pub rows: Vec<Vec<TableCell>>,
}

impl Table {
    pub const DEFAULT_WIDTH: f32 = 100.;
    pub const MIN_WIDTH: f32 = 50.;

    pub fn ncols(&self) -> usize {
        self.col_widths.len()
    }

    /// The visible cell whose span covers slot `(r, c)`.
    pub fn origin(&self, r: usize, c: usize) -> (usize, usize) {
        for or in (0..=r).rev() {
            for oc in (0..=c).rev() {
                let cell = &self.rows[or][oc];
                if !cell.is_covered() && or + cell.rowspan as usize > r && oc + cell.colspan as usize > c {
                    return (or, oc);
                }
            }
        }
        (r, c)
    }

    /// Visible cells in reading order.
    pub fn cells(&self) -> impl Iterator<Item = (usize, usize, &TableCell)> {
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(r, row)| row.iter().enumerate().map(move |(c, cell)| (r, c, cell)))
            .filter(|(_, _, cell)| !cell.is_covered())
    }

    /// Make the grid rectangular and every span fit: rows padded to the column
    /// count, spans clipped to the grid, and orphaned covered slots revived.
    pub fn repair(&mut self) {
        let n = self.rows.iter().map(|r| r.len()).max().unwrap_or(0).max(self.col_widths.len()).max(1);
        self.col_widths.resize(n, Self::DEFAULT_WIDTH);
        if self.rows.is_empty() {
            self.rows.push(vec![]);
        }
        for row in &mut self.rows {
            row.resize_with(n, TableCell::empty);
        }
        let nrows = self.rows.len();
        let mut owned = vec![vec![false; n]; nrows];
        for r in 0..nrows {
            for c in 0..n {
                if owned[r][c] {
                    if !self.rows[r][c].is_covered() {
                        self.rows[r][c] = TableCell::covered();
                    }
                    continue;
                }
                let cell = &mut self.rows[r][c];
                if cell.is_covered() {
                    *cell = TableCell::empty();
                }
                let mut cs = (cell.colspan.max(1) as usize).min(n - c);
                // A span may not run into a slot an earlier cell already owns.
                if let Some(k) = (1..cs).find(|k| owned[r][c + k]) {
                    cs = k;
                }
                let rs = (cell.rowspan.max(1) as usize).min(nrows - r);
                let rs = (1..rs).find(|k| (c..c + cs).any(|x| owned[r + k][x])).unwrap_or(rs);
                cell.colspan = cs as u32;
                cell.rowspan = rs as u32;
                for row in owned.iter_mut().skip(r).take(rs) {
                    row[c..c + cs].iter_mut().for_each(|o| *o = true);
                }
            }
        }
        self.header_rows = self.header_rows.min(nrows);
    }

    /// Visible cells as `(top, left, rowspan, colspan, cell)`.
    fn take_cells(&mut self) -> Vec<(usize, usize, usize, usize, TableCell)> {
        let mut out = vec![];
        for (r, row) in std::mem::take(&mut self.rows).into_iter().enumerate() {
            for (c, cell) in row.into_iter().enumerate() {
                if !cell.is_covered() {
                    out.push((r, c, cell.rowspan as usize, cell.colspan as usize, cell));
                }
            }
        }
        out
    }

    /// Lays cells out on an `nrows × ncols` grid; free slots get empty cells.
    fn put_cells(&mut self, nrows: usize, cells: Vec<(usize, usize, usize, usize, TableCell)>) {
        let n = self.col_widths.len();
        let mut rows: Vec<Vec<Option<TableCell>>> = (0..nrows).map(|_| (0..n).map(|_| None).collect()).collect();
        for (r, c, rs, cs, mut cell) in cells {
            if rs == 0 || cs == 0 || r >= nrows || c >= n {
                continue;
            }
            cell.rowspan = rs as u32;
            cell.colspan = cs as u32;
            for row in rows.iter_mut().skip(r).take(rs) {
                for slot in row.iter_mut().skip(c).take(cs) {
                    *slot = Some(TableCell::covered());
                }
            }
            rows[r][c] = Some(cell);
        }
        self.rows = rows.into_iter().map(|row| row.into_iter().map(|c| c.unwrap_or_else(TableCell::empty)).collect()).collect();
        self.repair();
    }

    /// A new empty row before row `at`; cells merged across that boundary grow.
    pub fn insert_row(&mut self, at: usize) {
        let nrows = self.rows.len() + 1;
        let cells = self.take_cells().into_iter().map(|(r, c, rs, cs, cell)| {
            let (top, end) = (r + (r >= at) as usize, r + rs + (r + rs > at) as usize);
            (top, c, end - top, cs, cell)
        });
        let cells = cells.collect();
        self.put_cells(nrows, cells);
    }

    /// A new empty column before column `at` (default width).
    pub fn insert_col(&mut self, at: usize) {
        let at = at.min(self.col_widths.len());
        let nrows = self.rows.len();
        let cells = self.take_cells().into_iter().map(|(r, c, rs, cs, cell)| {
            let (left, end) = (c + (c >= at) as usize, c + cs + (c + cs > at) as usize);
            (r, left, rs, end - left, cell)
        });
        let cells = cells.collect();
        self.col_widths.insert(at, Self::DEFAULT_WIDTH);
        self.put_cells(nrows, cells);
    }

    /// Removes rows `range`; merged cells shrink, and one that started in
    /// the range moves (with its content) to the first row after it.
    pub fn delete_rows(&mut self, range: std::ops::Range<usize>) {
        let (a, b) = (range.start, range.end.min(self.rows.len()));
        if a >= b {
            return;
        }
        let f = |x: usize| if x <= a { x } else if x >= b { x - (b - a) } else { a };
        let nrows = self.rows.len() - (b - a);
        let cells = self.take_cells().into_iter().map(|(r, c, rs, cs, cell)| {
            let (top, end) = (f(r), f(r + rs));
            (top, c, end.saturating_sub(top), cs, cell)
        });
        let cells = cells.collect();
        self.put_cells(nrows, cells);
    }

    pub fn delete_cols(&mut self, range: std::ops::Range<usize>) {
        let (a, b) = (range.start, range.end.min(self.col_widths.len()));
        if a >= b {
            return;
        }
        let f = |x: usize| if x <= a { x } else if x >= b { x - (b - a) } else { a };
        let nrows = self.rows.len();
        let cells = self.take_cells().into_iter().map(|(r, c, rs, cs, cell)| {
            let (left, end) = (f(c), f(c + cs));
            (r, left, rs, end.saturating_sub(left), cell)
        });
        let cells = cells.collect();
        self.col_widths.drain(a..b);
        self.put_cells(nrows, cells);
    }

    /// Moves rows `range` before row `to` (numbered as before the move, not
    /// inside the range). Callers keep merged cells whole: none may cross
    /// the range's edges or boundary `to`.
    pub fn move_rows(&mut self, range: std::ops::Range<usize>, to: usize) {
        let order = reordered(self.rows.len(), range, to);
        self.rows = permute(std::mem::take(&mut self.rows), &order);
        self.repair();
    }

    pub fn move_cols(&mut self, range: std::ops::Range<usize>, to: usize) {
        let order = reordered(self.col_widths.len(), range, to);
        self.col_widths = order.iter().map(|&i| self.col_widths[i]).collect();
        for row in &mut self.rows {
            *row = permute(std::mem::take(row), &order);
        }
        self.repair();
    }

    /// The smallest rectangle holding `r` that no merged cell crosses.
    pub fn expand(&self, mut r: CellRange) -> CellRange {
        loop {
            let mut grown = r;
            for row in r.top..=r.bottom {
                for col in r.left..=r.right {
                    let (or, oc) = self.origin(row, col);
                    let cell = &self.rows[or][oc];
                    grown.top = grown.top.min(or);
                    grown.left = grown.left.min(oc);
                    grown.bottom = grown.bottom.max(or + cell.rowspan.max(1) as usize - 1);
                    grown.right = grown.right.max(oc + cell.colspan.max(1) as usize - 1);
                }
            }
            if grown == r {
                return r;
            }
            r = grown;
        }
    }

    /// Visible cells inside `r` (reading order).
    pub fn cells_in(&self, r: CellRange) -> Vec<(usize, usize)> {
        self.cells().filter(|(row, col, _)| r.contains(*row, *col)).map(|(row, col, _)| (row, col)).collect()
    }

    /// Merges `r` into its top-left cell, which takes every non-empty
    /// cell's content in reading order.
    pub fn merge(&mut self, r: CellRange) {
        let r = self.expand(r);
        let cells = self.cells_in(r);
        if cells.len() < 2 {
            return;
        }
        let mut blocks = vec![];
        for &(row, col) in &cells {
            let cell = std::mem::replace(&mut self.rows[row][col], TableCell::covered());
            let empty = cell.blocks.iter().all(|b| b.text.is_empty() && b.children.is_empty() && b.kind.has_text());
            if !empty {
                blocks.extend(cell.blocks);
            }
            if (row, col) == (r.top, r.left) {
                self.rows[row][col] = TableCell { blocks: vec![], ..cell };
            }
        }
        let origin = &mut self.rows[r.top][r.left];
        if blocks.is_empty() {
            blocks.push(Block::text(""));
        }
        origin.blocks = blocks;
        origin.rowspan = (r.bottom - r.top + 1) as u32;
        origin.colspan = (r.right - r.left + 1) as u32;
    }

    /// Splits the merged cell at `(r, c)`; its content stays in the first slot.
    pub fn unmerge(&mut self, r: usize, c: usize) {
        let cell = &mut self.rows[r][c];
        let (rs, cs) = (cell.rowspan as usize, cell.colspan as usize);
        cell.rowspan = 1;
        cell.colspan = 1;
        for row in self.rows.iter_mut().skip(r).take(rs) {
            for slot in row.iter_mut().skip(c).take(cs) {
                if slot.is_covered() {
                    *slot = TableCell::empty();
                }
            }
        }
    }

}

/// The old index of each of `n` lines after `range` moves before `to`.
fn reordered(n: usize, range: std::ops::Range<usize>, to: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).filter(|i| !range.contains(i)).collect();
    let at = order.iter().filter(|&&i| i < to).count();
    order.splice(at..at, range);
    order
}

fn permute<T>(v: Vec<T>, order: &[usize]) -> Vec<T> {
    let mut old: Vec<Option<T>> = v.into_iter().map(Some).collect();
    order.iter().filter_map(|&i| old.get_mut(i)?.take()).collect()
}

/// An inclusive rectangle of grid slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRange {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

impl CellRange {
    pub fn span(a: (usize, usize), b: (usize, usize)) -> Self {
        CellRange { top: a.0.min(b.0), left: a.1.min(b.1), bottom: a.0.max(b.0), right: a.1.max(b.1) }
    }

    pub fn contains(&self, r: usize, c: usize) -> bool {
        (self.top..=self.bottom).contains(&r) && (self.left..=self.right).contains(&c)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    Text,
    Heading { level: u8 },
    Bullet,
    /// `seq` restarts the numbering at that number (the first item of an
    /// `orderedList` always has one); `None` continues the previous item.
    Ordered { seq: Option<u32> },
    Code,
    /// Display maths; the block text is the LaTeX.
    Math,
    /// Container: its children are the quoted blocks.
    Quote,
    Divider,
    Table(Table),
    /// A node we don't model, kept verbatim.
    Raw(Value),
}

impl BlockKind {
    /// Blocks that own a rich-text line that the caret can enter.
    pub fn has_text(&self) -> bool {
        matches!(
            self,
            BlockKind::Text | BlockKind::Heading { .. } | BlockKind::Bullet | BlockKind::Ordered { .. } | BlockKind::Code | BlockKind::Math
        )
    }

    /// Source text: no marks, no atoms.
    pub fn is_literal(&self) -> bool {
        matches!(self, BlockKind::Code | BlockKind::Math)
    }

    /// Container blocks whose children are rendered inside them.
    pub fn is_container(&self) -> bool {
        matches!(self, BlockKind::Quote)
    }

    /// Blocks that take indented children (Tab, list items only: a
    /// paragraph with children has no ProseMirror form).
    pub fn nests(&self) -> bool {
        self.is_list()
    }

    pub fn is_list(&self) -> bool {
        matches!(self, BlockKind::Bullet | BlockKind::Ordered { .. })
    }

    /// Kind for the second half when a block is split in the middle.
    pub fn reset_for_split(self) -> BlockKind {
        match self {
            BlockKind::Ordered { .. } => BlockKind::Ordered { seq: None },
            k => k,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: BlockId,
    pub kind: BlockKind,
    pub text: RichText,
    /// The source node's attrs, kept verbatim (see `pm.rs` for the shape per kind).
    pub attrs: Option<Value>,
    pub children: Vec<Block>,
}

impl Block {
    pub fn new(kind: BlockKind, text: RichText) -> Self {
        Block { id: BlockId::new(), kind, text, attrs: None, children: vec![] }
    }

    pub fn text(s: &str) -> Self {
        Block::new(BlockKind::Text, RichText::plain(s))
    }

    pub fn with_children(mut self, children: Vec<Block>) -> Self {
        self.children = children;
        self
    }

    /// Deep clone with fresh ids (used for paste).
    pub fn fresh_ids(&self) -> Block {
        let mut b = self.clone();
        fn walk(b: &mut Block) {
            b.id = BlockId::new();
            b.children.iter_mut().for_each(walk);
            if let BlockKind::Table(t) = &mut b.kind {
                t.rows.iter_mut().flatten().flat_map(|c| c.blocks.iter_mut()).for_each(walk);
            }
        }
        walk(&mut b);
        b
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub blocks: Vec<Block>,
}

impl Default for Document {
    fn default() -> Self {
        Document { blocks: vec![Block::text("")] }
    }
}

impl Document {
    /// Plain text of the whole document (for search and snippets).
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        self.for_each_block(|b| {
            if !b.text.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&b.text.plain_text());
            }
        });
        out
    }

    /// Visit every block in document order, including table cells.
    pub fn for_each_block(&self, mut f: impl FnMut(&Block)) {
        fn walk(blocks: &[Block], f: &mut dyn FnMut(&Block)) {
            for b in blocks {
                f(b);
                walk(&b.children, f);
                if let BlockKind::Table(t) = &b.kind {
                    t.rows.iter().flatten().for_each(|cell| walk(&cell.blocks, f));
                }
            }
        }
        walk(&self.blocks, &mut f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_text_replace_and_marks() {
        let mut t = RichText::plain("hello world");
        t.update_marks(0..5, |m| m.bold = true);
        assert_eq!(t.runs.len(), 2);
        assert!(t.all_marks(0..5, |m| m.bold));
        t.replace(5..6, &RichText::plain(", "));
        assert_eq!(t.text, "hello, world");
        assert_eq!(t.runs.len(), 2);
        let tail = t.split_off(7);
        assert_eq!(tail.text, "world");
        assert_eq!(t.text, "hello, ");
        assert!(t.marks_at(3).bold);
        assert!(!t.marks_at(7).bold);
        assert!(t.marks_at(5).bold);
    }

    fn grid(nr: usize, nc: usize) -> Table {
        let rows = (0..nr)
            .map(|r| (0..nc).map(|c| TableCell { blocks: vec![Block::text(&format!("{r}{c}"))], ..TableCell::empty() }).collect())
            .collect();
        Table { col_widths: vec![100.; nc], header_rows: 0, header_col: false, rows }
    }

    fn text(t: &Table, r: usize, c: usize) -> String {
        t.rows[r][c].blocks.iter().map(|b| b.text.text.clone()).collect::<Vec<_>>().join("+")
    }

    #[test]
    fn table_merge_insert_delete() {
        let mut t = grid(3, 3);
        t.merge(CellRange::span((0, 0), (1, 1)));
        assert_eq!((t.rows[0][0].rowspan, t.rows[0][0].colspan), (2, 2));
        assert_eq!(text(&t, 0, 0), "00+01+10+11");
        assert!(t.rows[1][1].is_covered());
        assert_eq!(t.origin(1, 1), (0, 0));
        // A range touching a merged cell grows to hold all of it.
        assert_eq!(t.expand(CellRange::span((1, 1), (1, 2))), CellRange::span((0, 0), (1, 2)));
        // Inserting inside the merge stretches it; at its edge it doesn't.
        t.insert_row(1);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[0][0].rowspan, 3);
        assert!(!t.rows[1][2].is_covered());
        t.insert_col(0);
        assert_eq!(t.ncols(), 4);
        assert_eq!(t.rows[0][1].colspan, 2);
        // Deleting the merge's first row moves it down a row.
        t.delete_rows(0..1);
        assert_eq!(t.rows[0][1].rowspan, 2);
        assert_eq!(text(&t, 0, 1), "00+01+10+11");
        t.delete_cols(1..2);
        assert_eq!(t.rows[0][1].colspan, 1);
        t.unmerge(0, 1);
        assert_eq!(t.cells().count(), 9);
    }
}
