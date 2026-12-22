//! Per-block rich text element for `<richtext>`: lays out and paints one block's
//! text, selection, caret and IME marked range, and writes its layout into a
//! shared cache the editor uses for hit-testing and caret navigation.
//!
//! Ported from Quiet.md's `src/editor/text.rs` (MIT, (c) 2026 s1dashu) via the GPUIX fork. Dropped: button/file/doc-link/reminder
//! geometry, KaTeX layout, Feishu theme branches, CJK quote-font substitution,
//! letter spacing, find marks, syntax highlight, single-line field scrolling.
//!
//! # Public API
//!
//! Styling inputs (plain data, filled by the view from the theme):
//! - [`TextStyleSpec`]: families, size, line height, colours.
//! - [`BlockTextSpec`]: per-block scale/weight/mono/italic/wrap
//!   (`BlockTextSpec::body()`, `::heading(level)`, `::code()`).
//! - [`Align`]: Left / Center / Right.
//!
//! Element: [`RichTextElement`] (a gpui `Element`; build with
//! `RichTextElement::new(id, text, style, block, cache)` then set the pub fields
//! `align, placeholder, placeholder_color, selection, caret, caret_row_end,
//! marked, show_caret, fit_content`).
//!
//! Layout cache (written in prepaint): [`LayoutCache`] =
//! `Rc<RefCell<HashMap<BlockId, TextLayout>>>`. [`TextLayout`] methods:
//! `position_for(offset)`, `position_at_row_end(offset)`, `caret_for(point) ->
//! (offset, at_row_end)`, `index_for(point)`, `index_in_row(row, x)`,
//! `caret_in_row(row, x)`, `row_for(offset)` (row of an offset),
//! `row_index_for_caret(offset, at_row_end)`, `row_count()`, `row_range(row)`,
//! `row_wraps(row)`, `starts_row(offset)`, `rows_per_line()`, `rects_for(range)`,
//! `atom_at(point)`, `atom_bounds(offset)`; fields `bounds`, `rows`, `lines`,
//! `line_height`, `atoms`.
//!
//! Free functions: [`hit_test`]`(cache, point, candidates) -> Option<(Pos, bool)>`,
//! [`atom_at`]`(cache, point) -> Option<(BlockId, usize, AtomKind)>`,
//! [`build_runs`], [`wrap_spaced`], [`parse_css_color`].
//!
//! Atoms (U+FFFC with `Marks.inline`) are painted as chips (citation label,
//! maths source in mono, image placeholder with alt, grey chip for others).
//!
//! Sub/superscript: stock GPUI has no per-run font size, so the scripted text is
//! shaped at full size but hidden, its glyph advances are scaled to 0.75
//! (`adjust_line`), and the text is painted again as a small separate line raised
//! or lowered from the baseline (the overlay in `Prepaint::scripts`). Lines with
//! right-to-left text keep scripts at full size.
//!
//! Rows of different heights (inline maths and images): stock `WrappedLine::paint`
//! steps every row by one line height, so such blocks paint the line once per
//! row, each time clipped to its row (`paint_rows`).
//!
//! Right-to-left wrapping: the platform returns a right-to-left line's glyphs in
//! visual order, so a line with such text is not wrapped from its shaped glyphs:
//! `wrap_bidi` picks the breaks in reading order, shapes every row on its own and
//! lays the rows end to end (`adjust_bidi_line`). Rows are then consecutive byte
//! ranges, each drawn in its own visual order.
//!
//! Direction: stock GPUI has no forced direction. A block whose `dir` differs
//! from its text's first strong letter gets a directional mark in the shaped
//! string only; `TextLayout::pre` maps offsets back.
#![allow(dead_code)]

use crate::bidi;
use crate::images::ImageStore;
use gpui::*;
use std::sync::Arc;
use zn_richtext::editor::core::Pos;
use zn_richtext::model::{AnnotationKind, BlockId, InlineKind, Marks, RichText, Script};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Styling inputs
// ---------------------------------------------------------------------------

/// Theme-derived styling shared by every block. Filled by the view.
#[derive(Clone)]
pub struct TextStyleSpec {
    pub font_family: SharedString,
    pub mono_family: SharedString,
    /// Body font size in px.
    pub font_size: f32,
    /// Body line height in px.
    pub line_height: f32,
    pub color: Hsla,
    pub link_color: Hsla,
    pub selection: Hsla,
    pub caret: Hsla,
    /// Inline code chip background.
    pub code_bg: Hsla,
    /// Placeholder text, grey atom chips' label.
    pub muted: Hsla,
    /// Default annotation (highlight) background when its attrs have no colour.
    pub annotation_bg: Hsla,
    /// Atom chip background (citation, maths, other).
    pub chip_bg: Hsla,
    /// Atom chip label colour.
    pub chip_fg: Hsla,
}

impl Default for TextStyleSpec {
    fn default() -> Self {
        TextStyleSpec {
            font_family: ".SystemUIFont".into(),
            mono_family: "monospace".into(),
            font_size: 15.,
            line_height: 22.,
            color: hsla(0., 0., 0.1, 1.),
            link_color: hsla(0.6, 0.8, 0.45, 1.),
            selection: hsla(0.6, 0.8, 0.5, 0.25),
            caret: hsla(0.6, 0.8, 0.45, 1.),
            code_bg: hsla(0., 0., 0.5, 0.15),
            muted: hsla(0., 0., 0.5, 1.),
            annotation_bg: hsla(0.14, 1., 0.5, 0.4),
            chip_bg: hsla(0., 0., 0.5, 0.15),
            chip_fg: hsla(0., 0., 0.25, 1.),
        }
    }
}

/// Per-block text styling: headings scale the body size, code blocks go mono.
#[derive(Clone)]
pub struct BlockTextSpec {
    /// Multiplies `font_size`.
    pub size_scale: f32,
    /// Multiplies `line_height`.
    pub line_scale: f32,
    pub weight: FontWeight,
    /// The whole block is monospace (code block, display maths).
    pub mono: bool,
    pub italic: bool,
    pub wrap: bool,
}

impl BlockTextSpec {
    pub fn body() -> Self {
        BlockTextSpec { size_scale: 1., line_scale: 1., weight: FontWeight::NORMAL, mono: false, italic: false, wrap: true }
    }

    /// Heading level 1..=6.
    pub fn heading(level: u8) -> Self {
        let s = match level {
            1 => 1.8,
            2 => 1.5,
            3 => 1.25,
            4 => 1.1,
            5 => 1.0,
            _ => 0.9,
        };
        BlockTextSpec { size_scale: s, line_scale: if s > 1. { s } else { 1. }, weight: FontWeight::BOLD, ..Self::body() }
    }

    /// Code blocks: mono, no wrapping.
    pub fn code() -> Self {
        BlockTextSpec { size_scale: 0.9, line_scale: 0.95, mono: true, wrap: false, ..Self::body() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Parse a free CSS colour string; `None` when unparsable.
pub fn parse_css_color(s: &str) -> Option<Hsla> {
    crate::color::parse(s)
}

// ---------------------------------------------------------------------------
// Layout results
// ---------------------------------------------------------------------------

/// One visual (wrapped) row of a block.
#[derive(Clone, Debug)]
pub struct Row {
    /// Byte range in the block text.
    pub range: Range<usize>,
    /// Index of the hard line (split on `\n`).
    pub hard: usize,
    /// Top of the row relative to the element origin.
    pub y: Pixels,
    /// Row height: the line height, or more when an atom sticks out.
    pub h: Pixels,
    /// Offset of the text line box (`line_height` tall) inside the row.
    pub base_dy: Pixels,
    /// x of the row start inside the unwrapped hard-line layout.
    pub x0: Pixels,
    /// x of the row end there.
    pub x1: Pixels,
    /// Horizontal offset from alignment.
    pub align_dx: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomKind {
    Citation,
    Math,
    Image,
    Other,
}

/// An atom's clickable box in window coordinates.
#[derive(Clone, Copy, Debug)]
pub struct AtomHit {
    /// Byte offset of its U+FFFC in the block text.
    pub offset: usize,
    pub kind: AtomKind,
    pub bounds: Bounds<Pixels>,
}

pub struct TextLayout {
    pub bounds: Bounds<Pixels>,
    pub lines: Vec<(usize, WrappedLine)>,
    /// Bytes of shaping mark in front of each line (0 or 3): line-local index = block offset - start + pre.
    pub pre: Vec<usize>,
    pub rows: Vec<Row>,
    pub line_height: Pixels,
    /// Laid out as code (monospace).
    pub mono: bool,
    pub atoms: Vec<AtomHit>,
    pub dir: bidi::Dir,
}

impl TextLayout {
    /// Wrapped rows per hard line.
    pub fn rows_per_line(&self) -> Vec<usize> {
        let mut v = vec![0; self.rows.last().map_or(0, |r| r.hard + 1)];
        for r in &self.rows {
            v[r.hard] += 1;
        }
        v
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn row_range(&self, ri: usize) -> Range<usize> {
        self.rows.get(ri).map_or(0..0, |r| r.range.clone())
    }

    /// The row containing `index` (a wrap boundary belongs to the row below).
    pub fn row_for(&self, index: usize) -> usize {
        for (i, r) in self.rows.iter().enumerate() {
            let last_of_hard = self.rows.get(i + 1).is_none_or(|n| n.hard != r.hard);
            if index >= r.range.start && (index < r.range.end || (last_of_hard && index == r.range.end)) {
                return i;
            }
        }
        self.rows.len().saturating_sub(1)
    }

    /// Caret position (top-left of the caret) in window coordinates.
    pub fn position_for(&self, index: usize) -> Point<Pixels> {
        self.position_in_row(self.row_for(index), index)
    }

    /// Caret position at a wrap boundary, drawn at the end of the row above
    /// instead of the start of the row below.
    pub fn position_at_row_end(&self, index: usize) -> Point<Pixels> {
        self.position_in_row(self.row_ending_at(index).unwrap_or_else(|| self.row_for(index)), index)
    }

    pub fn position_in_row(&self, ri: usize, index: usize) -> Point<Pixels> {
        let Some(r) = self.rows.get(ri) else { return self.bounds.origin };
        let x = self.x_in_row(r, index) - r.x0 + r.align_dx;
        point(self.bounds.left() + x, self.bounds.top() + r.y + r.base_dy)
    }

    /// x of the caret before block offset `index` in the hard-line layout of
    /// row `r`. Right-to-left glyphs come in visual order (see `bidi`).
    fn x_in_row(&self, r: &Row, index: usize) -> Pixels {
        let (start, line) = &self.lines[r.hard];
        let i = index.saturating_sub(*start) + self.pre[r.hard];
        let l = &line.unwrapped_layout;
        if bidi::has_rtl(&line.text) {
            if let Some(x) = bidi::x_for_index(l, &line.text, r.x0..r.x1, i) {
                return x;
            }
        }
        l.x_for_index(i)
    }

    /// Left edge of the atom at block offset `index` in row `r`: its stand-in
    /// glyph. The caret before an atom in right-to-left text sits on its right
    /// edge, so `x_in_row` would put the chip past its glyph.
    fn atom_x(&self, r: &Row, index: usize) -> Pixels {
        let (start, line) = &self.lines[r.hard];
        let i = index.saturating_sub(*start) + self.pre[r.hard];
        let l = &line.unwrapped_layout;
        let glyph = l.runs.iter().flat_map(|run| run.glyphs.iter()).find(|g| g.index == i && g.position.x >= r.x0 && g.position.x < r.x1.max(r.x0 + px(0.01)));
        match glyph {
            Some(g) if bidi::has_rtl(&line.text) => g.position.x,
            _ => self.x_in_row(r, index),
        }
    }

    /// Row `ri` is followed by another row of the same hard line.
    pub fn row_wraps(&self, ri: usize) -> bool {
        matches!((self.rows.get(ri), self.rows.get(ri + 1)), (Some(r), Some(n)) if r.hard == n.hard)
    }

    fn row_ending_at(&self, index: usize) -> Option<usize> {
        (0..self.rows.len()).find(|&ri| self.row_wraps(ri) && self.rows[ri].range.end == index)
    }

    /// Row the caret is drawn in; `at_row_end` when it was placed at the end
    /// of a wrapped row.
    pub fn row_index_for_caret(&self, index: usize, at_row_end: bool) -> usize {
        match at_row_end.then(|| self.row_ending_at(index)).flatten() {
            Some(ri) => ri,
            None => self.row_for(index),
        }
    }

    /// `index` starts a wrapped row, so the caret may move to the end of the
    /// row above instead.
    pub fn starts_row(&self, index: usize) -> bool {
        (1..self.rows.len()).any(|ri| self.rows[ri].range.start == index && self.rows[ri - 1].hard == self.rows[ri].hard)
    }

    /// The atom whose box contains a window-space point.
    pub fn atom_at(&self, p: Point<Pixels>) -> Option<AtomHit> {
        self.atoms.iter().find(|a| a.bounds.contains(&p)).copied()
    }

    /// Byte offset of the Math atom under a point (compat with Quiet's `equation_at`).
    pub fn equation_at(&self, p: Point<Pixels>) -> Option<usize> {
        self.atoms.iter().find(|a| a.kind == AtomKind::Math && a.bounds.contains(&p)).map(|a| a.offset)
    }

    pub fn equation_bounds(&self, ix: usize) -> Option<Bounds<Pixels>> {
        self.atom_bounds(ix)
    }

    pub fn atom_bounds(&self, offset: usize) -> Option<Bounds<Pixels>> {
        self.atoms.iter().find(|a| a.offset == offset).map(|a| a.bounds)
    }

    /// Closest text index for a window-space point.
    pub fn index_for(&self, p: Point<Pixels>) -> usize {
        self.caret_for(p).0
    }

    /// Closest text index for a window-space point, and whether it is the end
    /// of the row (the caret is drawn there, not at the next row's start).
    pub fn caret_for(&self, p: Point<Pixels>) -> (usize, bool) {
        if self.rows.is_empty() {
            return (0, false);
        }
        let local_y = p.y - self.bounds.top();
        let ri = if local_y < px(0.) {
            0
        } else {
            self.rows.iter().position(|r| local_y < r.y + r.h).unwrap_or(self.rows.len() - 1)
        };
        self.caret_in_row(ri, p.x)
    }

    pub fn index_in_row(&self, ri: usize, window_x: Pixels) -> usize {
        self.caret_in_row(ri, window_x).0
    }

    /// Closest text index in row `ri`, and whether it sits at the row's end.
    pub fn caret_in_row(&self, ri: usize, window_x: Pixels) -> (usize, bool) {
        let Some(r) = self.rows.get(ri) else { return (0, false) };
        let (start, line) = &self.lines[r.hard];
        let pre = self.pre[r.hard];
        let x = window_x - self.bounds.left() - r.align_dx + r.x0;
        let l = &line.unwrapped_layout;
        let rtl = if bidi::has_rtl(&line.text) { bidi::index_for_x(l, &line.text, r.x0..r.x1, x) } else { None };
        let ix = (start + rtl.unwrap_or_else(|| l.closest_index_for_x(x.max(px(0.)))).saturating_sub(pre)).clamp(r.range.start, r.range.end);
        (ix, self.row_wraps(ri) && ix == r.range.end)
    }

    /// Rectangles covering `range` (window coords), one per row.
    pub fn rects_for(&self, range: Range<usize>) -> Vec<Bounds<Pixels>> {
        let mut out = vec![];
        for (ri, r) in self.rows.iter().enumerate() {
            let a = range.start.max(r.range.start);
            let b = range.end.min(r.range.end);
            let last_of_hard = self.rows.get(ri + 1).is_none_or(|n| n.hard != r.hard);
            // An empty row fully inside the range still shows a sliver.
            if a > b || (a == b && !(range.start <= r.range.start && range.end > r.range.end)) {
                continue;
            }
            let (start, line) = &self.lines[r.hard];
            let pre = self.pre[r.hard];
            let (la, lb) = (a - start + pre, b - start + pre);
            let top = self.bounds.top() + r.y + r.base_dy;
            let rect = |xa: Pixels, xb: Pixels| {
                let (xa, xb) = (xa - r.x0 + r.align_dx, xb - r.x0 + r.align_dx);
                Bounds::from_corners(point(self.bounds.left() + xa, top), point(self.bounds.left() + xb, top + self.line_height))
            };
            if bidi::has_rtl(&line.text) {
                let l = &line.unwrapped_layout;
                let mut parts = bidi::ranges_for(l, &line.text, r.x0..r.x1, la..lb);
                if parts.is_empty() {
                    let x = self.x_in_row(r, a);
                    parts.push((x, x));
                }
                if range.end > r.range.end && last_of_hard {
                    if self.dir.is_rtl(&line.text) {
                        let first = parts.iter_mut().min_by(|p, q| f32::from(p.0).total_cmp(&f32::from(q.0))).unwrap();
                        first.0 -= px(5.);
                    } else {
                        let last = parts.iter_mut().max_by(|p, q| f32::from(p.1).total_cmp(&f32::from(q.1))).unwrap();
                        last.1 += px(5.);
                    }
                }
                out.extend(parts.into_iter().map(|(xa, xb)| rect(xa, xb)));
                continue;
            }
            let xa = line.unwrapped_layout.x_for_index(la);
            let mut xb = line.unwrapped_layout.x_for_index(lb);
            if range.end > r.range.end && last_of_hard {
                xb += px(5.);
            }
            out.push(rect(xa, xb));
        }
        out
    }
}

/// Each wrapped row's first byte and left x in the hard line's layout (see
/// `bidi::row_starts` for right-to-left rows).
fn row_starts(line: &WrappedLine) -> Vec<(usize, Pixels)> {
    bidi::row_starts(&line.unwrapped_layout, line.wrap_boundaries(), &line.text)
}

pub type LayoutCache = Rc<RefCell<HashMap<BlockId, TextLayout>>>;

// ---------------------------------------------------------------------------
// Element
// ---------------------------------------------------------------------------

pub struct RichTextElement {
    pub id: BlockId,
    pub text: RichText,
    pub style: TextStyleSpec,
    pub block: BlockTextSpec,
    pub align: Align,
    /// Paragraph direction (`dir` attr of the block); `Auto` follows the first strong character.
    pub dir: bidi::Dir,
    pub placeholder: Option<SharedString>,
    pub placeholder_color: Option<Hsla>,
    pub selection: Option<Range<usize>>,
    pub caret: Option<usize>,
    /// The caret sits at the end of a wrapped row: draw it there rather than
    /// at the start of the row below (both are the same text offset).
    pub caret_row_end: bool,
    pub marked: Option<Range<usize>>,
    pub cache: LayoutCache,
    pub citation_labels: CitationLabels,
    pub show_caret: bool,
    /// Unwrapped text as wide as its longest line (at least the parent), for a
    /// horizontal scroller around it (code blocks).
    pub fit_content: bool,
    /// Decoded pictures of image atoms (shared by the editor's blocks).
    pub images: ImageStore,
}

impl RichTextElement {
    pub fn new(id: BlockId, text: RichText, style: TextStyleSpec, block: BlockTextSpec, cache: LayoutCache) -> Self {
        RichTextElement {
            id,
            text,
            style,
            block,
            align: Align::Left,
            dir: bidi::Dir::Auto,
            placeholder: None,
            placeholder_color: None,
            selection: None,
            caret: None,
            caret_row_end: false,
            marked: None,
            cache,
            citation_labels: Default::default(),
            show_caret: false,
            fit_content: false,
            images: Default::default(),
        }
    }

    fn font_size(&self) -> f32 {
        self.style.font_size * self.block.size_scale
    }

    fn line_height(&self) -> f32 {
        self.style.line_height * self.block.line_scale
    }
}

pub struct Prepared {
    lines: Vec<(usize, WrappedLine)>,
    pre: Vec<usize>,
    wrap_width: Option<Pixels>,
    line_height: Pixels,
    /// (height, base_dy) of every row, in order.
    rows: Vec<(Pixels, Pixels)>,
    height: Pixels,
    /// The longest line, the width of a `fit_content` element.
    width: Pixels,
    atoms: Vec<Rc<AtomGeom>>,
}

/// An inline box is `vertical-align: middle`: its centre sits this far (in em)
/// above the baseline.
const BOX_MIDDLE: f32 = 0.375;

/// Sub/superscript font scale and baseline shift (em of the block font).
/// Like the Zotero note editor's `vertical-align: super/sub; font-size: 75%`.
const SCRIPT_SCALE: f32 = 0.75;
/// Baseline raised by this much (em of the block font) for superscript...
const SUP_RAISE: f32 = 0.35;
/// ...and lowered by this much for subscript.
const SUB_LOWER: f32 = 0.15;

/// An atom's box inside its line. Coordinates are relative to the box's left
/// edge and, for centre-based boxes, the vertical centre; for `ext` boxes the
/// top of the line box.
pub struct AtomGeom {
    /// Byte offset of its U+FFFC.
    ix: usize,
    kind: AtomKind,
    /// Advance in the line.
    adv: f32,
    /// Layout height.
    box_h: f32,
    /// The clickable box: x, y, w, h.
    view: [f32; 4],
    /// Row extents `(top, bottom)` relative to the line box top, for chips
    /// that sit on the line box instead of the vertical centre.
    ext: Option<[f32; 2]>,
    body: AtomBody,
}

enum AtomBody {
    /// Rounded chip with a centred label.
    Chip { line: ShapedLine, bg: Hsla, text_x: f32 },
    /// Placeholder box with the alt text in the corner.
    Image { line: Option<ShapedLine>, bg: Hsla, pic: Option<Arc<RenderImage>> },
}

enum AtomSrc {
    Citation(String),
    Math(String),
    Image { w: Option<f32>, h: Option<f32>, alt: String, pic: Option<Arc<RenderImage>> },
    Other,
}

pub type CitationLabels = std::rc::Rc<HashMap<String, String>>;

fn atom_src(kind: &InlineKind, labels: &HashMap<String, String>) -> AtomSrc {
    let num = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim_end_matches("px").parse().ok()))).map(|x| x as f32)
    };
    match kind {
        InlineKind::Citation(a) => {
            let by_id = a.get("nodeID").and_then(|n| n.as_str()).and_then(|id| labels.get(id)).map(String::as_str);
            let text = a.get("text").and_then(|t| t.as_str());
            AtomSrc::Citation(by_id.or(text).filter(|t| !t.is_empty()).unwrap_or("[citation]").to_string())
        }
        InlineKind::Math(src) => AtomSrc::Math(src.clone()),
        InlineKind::Image(a) => AtomSrc::Image {
            w: num(a, "width").filter(|w| *w > 0.),
            h: num(a, "height").filter(|h| *h > 0.),
            alt: a.get("alt").and_then(|t| t.as_str()).unwrap_or("").to_string(),
            pic: None,
        },
        InlineKind::Other(_) => AtomSrc::Other,
    }
}

/// Shaped in place of an atom's U+FFFC: same UTF-8 length, a glyph of the text
/// font (so the line's ascent is unchanged).
const ATOM_STAND_IN: &str = "\u{2013}";

fn atom_geom(ix: usize, src: &AtomSrc, spec: &RichTextElement, row_w: f32, window: &mut Window) -> AtomGeom {
    let fs = spec.font_size();
    let lh = spec.line_height();
    let style = &spec.style;
    let shape = |text: String, size: f32, mono: bool, color: Hsla, window: &mut Window| {
        let font = Font {
            family: if mono { style.mono_family.clone() } else { style.font_family.clone() },
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        let text: String = text.chars().filter(|c| *c != '\n').take(200).collect();
        let run = TextRun { len: text.len(), font, color, background_color: None, underline: None, strikethrough: None };
        window.text_system().shape_line(text.into(), px(size), &[run], None)
    };
    let chip = |label: String, mono: bool, color: Hsla, window: &mut Window| {
        let size = fs * 0.9;
        let line = shape(label, size, mono, color, window);
        let pad = 4.;
        let w = (f32::from(line.width) + pad * 2.).min(row_w.max(pad * 2. + 8.));
        AtomGeom {
            ix,
            kind: AtomKind::Other,
            adv: w + 2.,
            box_h: lh,
            view: [1., 1., w, lh - 2.],
            ext: Some([0., lh]),
            body: AtomBody::Chip { line, bg: style.chip_bg, text_x: pad },
        }
    };
    match src {
        AtomSrc::Citation(label) => AtomGeom { kind: AtomKind::Citation, ..chip(label.clone(), false, style.link_color, window) },
        AtomSrc::Math(latex) => AtomGeom { kind: AtomKind::Math, ..chip(latex.clone(), true, style.chip_fg, window) },
        AtomSrc::Other => AtomGeom { kind: AtomKind::Other, ..chip("?".into(), false, style.muted, window) },
        AtomSrc::Image { w, h, alt, pic } => {
            let cap = (row_w - 2.).max(16.);
            let natural = pic
                .as_ref()
                .map(|p| {
                    let s = p.size(0);
                    (s.width.0 as f32, s.height.0 as f32)
                })
                .filter(|(nw, nh)| *nw > 0. && *nh > 0.);
            let (mut bw, mut bh) = match (*w, *h, natural) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some((nw, nh))) => (w, w * nh / nw),
                (None, Some(h), Some((nw, nh))) => (h * nw / nh, h),
                (None, None, Some((nw, nh))) => (nw, nh),
                (w, h, None) => (w.unwrap_or(120.), h.unwrap_or(80.)),
            };
            if bw > cap {
                bh *= cap / bw;
                bw = cap;
            }
            let line = (!alt.is_empty() && pic.is_none()).then(|| shape(alt.clone(), fs * 0.85, false, style.muted, window));
            AtomGeom {
                ix,
                kind: AtomKind::Image,
                adv: bw + 2.,
                box_h: bh,
                view: [1., -bh / 2., bw, bh],
                ext: None,
                body: AtomBody::Image { line, bg: style.chip_bg, pic: pic.clone() },
            }
        }
    }
}

/// GPUI strikethrough is painted manually (see `paint_strikes`).
fn font_for(style: &TextStyleSpec, block: &BlockTextSpec, m: &Marks) -> Font {
    let mono = block.mono || m.code;
    Font {
        family: if mono { style.mono_family.clone() } else { style.font_family.clone() },
        features: FontFeatures::default(),
        fallbacks: None,
        weight: if m.bold && block.weight.0 < FontWeight::BOLD.0 { FontWeight::BOLD } else { block.weight },
        style: if m.italic || block.italic { FontStyle::Italic } else { FontStyle::Normal },
    }
}

fn span_color(style: &TextStyleSpec, m: &Marks) -> Hsla {
    if m.link.is_some() {
        return style.link_color;
    }
    m.text_color.as_ref().and_then(|c| parse_css_color(&c.0)).unwrap_or(style.color)
}

fn annotation_color(m: &Marks) -> Option<Hsla> {
    let a = m.annotation.as_ref()?;
    a.attrs.get("color").and_then(|c| c.as_str()).and_then(parse_css_color)
}

/// The run's background: free `bg_color`, else the annotation highlight.
fn span_background(style: &TextStyleSpec, m: &Marks) -> Option<Hsla> {
    if let Some(c) = m.bg_color.as_ref().and_then(|c| parse_css_color(&c.0)) {
        return Some(c);
    }
    match &m.annotation {
        Some(a) if a.kind == AnnotationKind::Highlight => Some(annotation_color(m).unwrap_or(style.annotation_bg)),
        _ => None,
    }
}

fn span_underline(style: &TextStyleSpec, m: &Marks, color: Hsla, in_marked: bool) -> Option<UnderlineStyle> {
    let line = |thickness: f32, color: Hsla| Some(UnderlineStyle { thickness: px(thickness), color: Some(color), wavy: false });
    if matches!(&m.annotation, Some(a) if a.kind == AnnotationKind::Underline) {
        return line(2., annotation_color(m).unwrap_or(style.annotation_bg.opacity(1.)));
    }
    if m.underline {
        let c = m.underline_attrs.as_ref().and_then(|a| a.get("color")).and_then(|c| c.as_str()).and_then(parse_css_color);
        return line(1., c.unwrap_or(color));
    }
    if m.link.is_some() || in_marked {
        return line(1., color);
    }
    None
}

/// The sub/superscript runs (not atoms) to draw as a small overlay line:
/// byte range, script. Empty on lines with right-to-left text, which keep
/// scripts at full size.
pub fn script_spans(text: &RichText) -> Vec<(Range<usize>, Script)> {
    if bidi::has_rtl(&text.text) {
        return vec![];
    }
    text.spans().filter_map(|(r, m)| m.script.filter(|_| m.inline.is_none()).map(|s| (r, s))).collect()
}

/// Baseline raise of a script, in em of the block font (negative lowers).
fn script_raise(s: Script) -> f32 {
    match s {
        Script::Sup => SUP_RAISE,
        Script::Sub => -SUB_LOWER,
    }
}

/// Cut the text into gpui runs: one per mark run, split at the marked (IME)
/// range. Atoms are made transparent (a stand-in glyph is shaped, a chip is
/// painted instead).
pub fn build_runs(text: &RichText, style: &TextStyleSpec, block: &BlockTextSpec, marked: Option<&Range<usize>>) -> Vec<TextRun> {
    let mut runs = vec![];
    let scripted = !bidi::has_rtl(&text.text);
    for (range, m) in text.spans() {
        let mut cuts = vec![range.start, range.end];
        if let Some(mr) = marked {
            cuts.push(mr.start.clamp(range.start, range.end));
            cuts.push(mr.end.clamp(range.start, range.end));
        }
        cuts.sort();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            let color = span_color(style, m);
            let in_marked = marked.is_some_and(|mr| mr.start <= a && b <= mr.end && mr.start < mr.end);
            let underline = span_underline(style, m, color, in_marked);
            // Scripts are painted again as a small overlay (see the module docs).
            let hidden = m.inline.is_some() || (scripted && m.script.is_some());
            runs.push(TextRun {
                len: b - a,
                font: font_for(style, block, m),
                color: if hidden { transparent_black() } else { color },
                background_color: span_background(style, m),
                underline: if m.inline.is_some() { None } else { underline },
                // Painted by `paint_strikes`.
                strikethrough: None,
            });
        }
    }
    runs
}

pub struct PlacedAtom {
    origin: Point<Pixels>,
    view: Bounds<Pixels>,
    hitbox: Hitbox,
    geom: Rc<AtomGeom>,
}

pub struct Prepaint {
    placed: Vec<PlacedAtom>,
    /// Sub/superscript text, shaped small, with the window point to paint it at.
    scripts: Vec<(ShapedLine, Point<Pixels>)>,
}

impl Element for RichTextElement {
    type RequestLayoutState = Rc<RefCell<Option<Prepared>>>;
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state: Rc<RefCell<Option<Prepared>>> = Rc::new(RefCell::new(None));
        let font_size = px(self.font_size());
        let line_height = px(self.line_height());
        let mut atom_list: Vec<(usize, AtomSrc)> = vec![];
        let (text, runs) = if self.text.is_empty() {
            match &self.placeholder {
                Some(ph) => {
                    let mut style = self.style.clone();
                    style.color = self.placeholder_color.unwrap_or(self.style.muted);
                    let rt = RichText::plain(ph.to_string());
                    (ph.clone(), build_runs(&rt, &style, &self.block, None))
                }
                None => (SharedString::default(), vec![]),
            }
        } else {
            let runs = build_runs(&self.text, &self.style, &self.block, self.marked.as_ref());
            let mut text = self.text.text.clone();
            for (r, m) in self.text.spans() {
                let Some(kind) = m.inline.as_ref() else { continue };
                for (i, _) in self.text.text[r.clone()].char_indices() {
                    let mut src = atom_src(kind, &self.citation_labels);
                    if let (AtomSrc::Image { pic, .. }, InlineKind::Image(attrs)) = (&mut src, kind) {
                        *pic = self.images.borrow_mut().get(attrs, cx);
                    }
                    atom_list.push((r.start + i, src));
                }
            }
            for (ix, _) in &atom_list {
                text.replace_range(*ix..*ix + 3, ATOM_STAND_IN);
            }
            (SharedString::from(text), runs)
        };
        let (text, runs, pre) = with_shaping_marks(text, runs, self.dir);
        let scripts = if self.text.is_empty() { vec![] } else { script_spans(&self.text) };
        let wrap = self.block.wrap;
        let fit = self.fit_content && !wrap;
        let mut style = Style::default();
        if fit {
            style.min_size.width = relative(1.).into();
            style.flex_shrink = 0.;
        } else {
            style.size.width = relative(1.).into()
        }
        let fs = self.font_size();
        // The geometry closure needs `self`'s style; clone what it reads.
        let proto = RichTextElement {
            id: self.id,
            text: RichText::default(),
            style: self.style.clone(),
            block: self.block.clone(),
            align: self.align,
            dir: self.dir,
            placeholder: None,
            placeholder_color: None,
            selection: None,
            caret: None,
            caret_row_end: false,
            marked: None,
            cache: self.cache.clone(),
            citation_labels: Default::default(),
            show_caret: false,
            fit_content: false,
            images: Default::default(),
        };
        let st = state.clone();
        let layout_id = window.request_measured_layout(style, move |known, available, window, _cx| {
            let wrap_width = if wrap {
                known.width.or(match available.width {
                    AvailableSpace::Definite(x) => Some(x),
                    _ => None,
                })
            } else {
                None
            };
            if let Some(p) = st.borrow().as_ref() {
                if p.wrap_width == wrap_width {
                    return size(known.width.unwrap_or(if fit { p.width } else { px(0.) }), p.height);
                }
            }
            // Always shape unwrapped and wrap with `wrap_spaced` (CJK rules).
            let mut lines = window.text_system().shape_text(text.clone(), font_size, &runs, None, None).unwrap_or_default();
            let row_w = wrap_width.or(known.width).map_or(f32::INFINITY, f32::from);
            let atoms: Vec<Rc<AtomGeom>> = atom_list.iter().map(|(ix, src)| Rc::new(atom_geom(*ix, src, &proto, row_w, window))).collect();
            let mut start = 0;
            // Start of the hard line in the shaped string (which has the marks).
            let mut shaped_start = 0;
            let mut out = vec![];
            let mut pres = vec![];
            let mut rows = vec![];
            let mut h = px(0.);
            let mut w = px(0.);
            for (li, mut l) in lines.drain(..).enumerate() {
                let pre = pre.get(li).copied().unwrap_or(0);
                // `len` counts the shaping mark; block offsets do not.
                let len = l.len() - pre;
                let line_atoms: Vec<&AtomGeom> = atoms.iter().map(|e| &**e).filter(|e| e.ix >= start && e.ix < start + len).collect();
                let line_scripts: Vec<Range<usize>> = scripts
                    .iter()
                    .filter(|(r, _)| r.start >= start && r.end <= start + len)
                    .map(|(r, _)| r.start - start + pre..r.end - start + pre)
                    .collect();
                let shaped_len = l.len();
                if bidi::has_rtl(&l.text) {
                    // Scripts stay full size on such lines (`script_spans`).
                    let line_runs = slice_runs(&runs, shaped_start, shaped_start + shaped_len);
                    adjust_bidi_line(&mut l, &line_atoms, start, pre, wrap_width, &line_runs, font_size, window);
                } else {
                    adjust_line(&mut l, &line_atoms, &line_scripts, start, pre, wrap_width);
                }
                shaped_start += shaped_len + 1;
                let layout = &l.unwrapped_layout;
                let base = (line_height - layout.ascent - layout.descent) / 2. + layout.ascent;
                let mut cuts: Vec<usize> = row_starts(&l).into_iter().map(|r| r.0).collect();
                cuts.push(len + pre + 1);
                for c in cuts.windows(2) {
                    let (mut top, mut bottom) = (px(0.), line_height);
                    for e in line_atoms.iter().filter(|e| e.ix - start + pre >= c[0] && e.ix - start + pre < c[1]) {
                        if let Some([t, b]) = e.ext {
                            top = top.min(px(t));
                            bottom = bottom.max(px(b));
                            continue;
                        }
                        let mid = base - px(BOX_MIDDLE * fs);
                        top = top.min(mid - px(e.box_h / 2.));
                        bottom = bottom.max(mid + px(e.box_h / 2.));
                    }
                    rows.push((bottom - top, -top));
                    h += bottom - top;
                }
                w = w.max(l.width());
                out.push((start, l));
                pres.push(pre);
                start += len + 1;
            }
            if out.is_empty() {
                h = line_height;
            }
            *st.borrow_mut() = Some(Prepared { lines: out, pre: pres, wrap_width, line_height, rows, height: h, width: w, atoms });
            size(known.width.unwrap_or(w), h)
        });
        (layout_id, state)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let Some(p) = state.borrow_mut().take() else { return Prepaint { placed: vec![], scripts: vec![] } };
        let lh = p.line_height;
        let mut rows = vec![];
        let mut y = px(0.);
        let showing_placeholder = self.text.is_empty();
        let mut heights = p.rows.iter();
        for (hi, (start, line)) in p.lines.iter().enumerate() {
            let layout = &line.unwrapped_layout;
            let pre = p.pre[hi];
            let mut bounds_ix = row_starts(line);
            bounds_ix.push((line.len(), layout.width));
            // A line that reads right to left keeps the default (left)
            // alignment against the right edge.
            let align = if self.align == Align::Left && self.dir.is_rtl(&line.text) { Align::Right } else { self.align };
            for w in bounds_ix.windows(2) {
                let (a, xa) = w[0];
                let (b, xb) = w[1];
                let width = xb - xa;
                let align_dx = match align {
                    Align::Left => px(0.),
                    Align::Center => ((bounds.size.width - width) / 2.).max(px(0.)),
                    Align::Right => (bounds.size.width - width).max(px(0.)),
                };
                let (ra, rb) = if showing_placeholder { (0, 0) } else { (start + a.saturating_sub(pre), start + b.saturating_sub(pre)) };
                let (h, base_dy) = heights.next().copied().unwrap_or((lh, px(0.)));
                rows.push(Row { range: ra..rb, hard: hi, y, h, base_dy, x0: xa, x1: xb, align_dx });
                y += h;
            }
        }
        let mut layout = TextLayout { bounds, lines: p.lines, pre: p.pre, rows, line_height: lh, mono: self.block.mono, atoms: vec![], dir: self.dir };
        let mut placed = vec![];
        for e in p.atoms {
            let ri = layout.row_for(e.ix);
            let Some(r) = layout.rows.get(ri) else { continue };
            let l = &layout.lines[r.hard].1.unwrapped_layout;
            let x = layout.atom_x(r, e.ix) - r.x0 + r.align_dx;
            let base = (lh - l.ascent - l.descent) / 2. + l.ascent;
            let line_top = bounds.top() + r.y + r.base_dy;
            let origin = point(bounds.left() + x, if e.ext.is_some() { line_top } else { line_top + base - px(BOX_MIDDLE * self.font_size()) });
            let [vx, vy, vw, vh] = e.view;
            let view = Bounds::new(point(origin.x + px(vx), origin.y + px(vy)), size(px(vw), px(vh)));
            layout.atoms.push(AtomHit { offset: e.ix, kind: e.kind, bounds: view });
            let hitbox = window.insert_hitbox(view, HitboxBehavior::Normal);
            placed.push(PlacedAtom { origin, view, hitbox, geom: e });
        }
        let scripts = self.place_scripts(&layout, window);
        self.cache.borrow_mut().insert(self.id, layout);
        Prepaint { placed, scripts }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cache = self.cache.borrow();
        let Some(layout) = cache.get(&self.id) else { return };
        let lh = layout.line_height;
        let gpui_align = |line: &WrappedLine| match self.align {
            Align::Left if self.dir.is_rtl(&line.text) => TextAlign::Right,
            Align::Left => TextAlign::Left,
            Align::Center => TextAlign::Center,
            Align::Right => TextAlign::Right,
        };
        // Inline code chips behind the text.
        if !self.text.is_empty() && !self.block.mono {
            for (range, m) in self.text.spans() {
                if !m.code || m.inline.is_some() {
                    continue;
                }
                for r in layout.rects_for(range) {
                    let inset = ((r.size.height - px(self.font_size() * 1.32)) / 2.).max(px(0.));
                    let r = Bounds::from_corners(point(r.left() - px(2.), r.top() + inset), point(r.right() + px(2.), r.bottom() - inset));
                    window.paint_quad(fill(r, self.style.code_bg).corner_radii(px(3.)));
                }
            }
        }
        // Run backgrounds sit below the selection; glyphs above both.
        let dx = px(0.);
        let o = point(bounds.left() + dx, bounds.top());
        for (hi, (_, line)) in layout.lines.iter().enumerate() {
            let tops: Vec<Pixels> = layout.rows.iter().filter(|r| r.hard == hi).map(|r| r.y + r.base_dy).collect();
            paint_rows(line, o, lh, &tops, gpui_align(line), bounds, true, window, cx);
        }
        // Atom chips, then the selection over them.
        for a in prepaint.placed.iter() {
            let hovered = a.hitbox.is_hovered(window);
            match &a.geom.body {
                AtomBody::Image { pic: Some(pic), .. } => {
                    let _ = window.paint_image(a.view, a.view, Corners::all(px(3.)), pic.clone(), 0, false);
                }
                AtomBody::Chip { bg, .. } | AtomBody::Image { bg, .. } => {
                    let bg = if hovered { bg.opacity((bg.a * 1.6).min(1.)) } else { *bg };
                    window.paint_quad(fill(a.view, bg).corner_radii(px(4.)));
                }
            }
        }
        if let Some(sel) = &self.selection {
            let rects = if self.text.is_empty() {
                vec![Bounds::new(bounds.origin, size(px(5.), lh))]
            } else {
                layout.rects_for(sel.clone())
            };
            for r in rects {
                window.paint_quad(fill(r, self.style.selection));
            }
        }
        for (hi, (_, line)) in layout.lines.iter().enumerate() {
            let tops: Vec<Pixels> = layout.rows.iter().filter(|r| r.hard == hi).map(|r| r.y + r.base_dy).collect();
            paint_rows(line, o, lh, &tops, gpui_align(line), bounds, false, window, cx);
        }
        for a in prepaint.placed.iter() {
            let v = a.view;
            match &a.geom.body {
                AtomBody::Chip { line, text_x, .. } => {
                    let clip = Bounds::new(point(v.left() + px(*text_x), v.top()), size((v.size.width - px(text_x * 2.)).max(px(0.)), v.size.height));
                    let top = v.top() + (v.size.height - (line.ascent + line.descent)) / 2.;
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        let _ = line.paint(point(v.left() + px(*text_x), top), line.ascent + line.descent, TextAlign::Left, None, window, cx);
                    });
                }
                AtomBody::Image { line: Some(line), pic: None, .. } => {
                    let clip = Bounds::new(v.origin, v.size);
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        let _ = line.paint(point(v.left() + px(6.), v.top() + px(4.)), line.ascent + line.descent, TextAlign::Left, None, window, cx);
                    });
                }
                AtomBody::Image { .. } => {}
            }
        }
        for (line, at) in &prepaint.scripts {
            let _ = line.paint(*at, line.ascent + line.descent, TextAlign::Left, None, window, cx);
        }
        self.listen_atoms(&prepaint.placed, window);
        if !self.text.is_empty() {
            self.paint_strikes(layout, window);
        }
        if let (true, Some(c)) = (self.show_caret, self.caret) {
            let p = if self.text.is_empty() {
                let rtl = self.dir.is_rtl(&self.placeholder_dir_text());
                let dx = match self.align {
                    Align::Left if rtl => bounds.size.width - px(2.),
                    Align::Left => px(0.),
                    Align::Center => bounds.size.width / 2.,
                    Align::Right => bounds.size.width - px(2.),
                };
                point(bounds.left() + dx, bounds.top())
            } else if self.caret_row_end {
                layout.position_at_row_end(c)
            } else {
                layout.position_for(c)
            };
            // The caret: 2px wide, the font's ascent + descent tall.
            let font_h = px(self.font_size() * 1.18);
            let top = p.y + (lh - font_h) / 2.;
            window.paint_quad(fill(Bounds::new(point(p.x, top), size(px(2.), font_h)), self.style.caret).corner_radii(px(1.)));
        }
    }
}

/// Paints a hard line whose wrapped rows sit at `tops` (relative to `origin`).
/// Stock GPUI steps rows by one line height, so rows that differ in height are
/// painted one at a time, shifted into place and clipped to their own line box.
#[allow(clippy::too_many_arguments)]
fn paint_rows(line: &WrappedLine, origin: Point<Pixels>, lh: Pixels, tops: &[Pixels], align: TextAlign, bounds: Bounds<Pixels>, background: bool, window: &mut Window, cx: &mut App) {
    let mut paint = |o: Point<Pixels>, window: &mut Window| {
        let _ = if background { line.paint_background(o, lh, align, Some(bounds), window, cx) } else { line.paint(o, lh, align, Some(bounds), window, cx) };
    };
    let uniform = tops.iter().enumerate().all(|(k, t)| (f32::from(*t - tops[0]) - k as f32 * f32::from(lh)).abs() < 0.01);
    if uniform {
        paint(point(origin.x, origin.y + tops.first().copied().unwrap_or_default()), window);
        return;
    }
    for (k, top) in tops.iter().enumerate() {
        let o = point(origin.x, origin.y + *top - lh * k as f32);
        let clip = Bounds::new(point(bounds.left(), origin.y + *top), size(bounds.size.width, lh));
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| paint(o, window));
    }
}

impl RichTextElement {
    /// Shapes each sub/superscript run, per wrapped row, at the small size and
    /// finds where to paint it: the text's own baseline, raised or lowered.
    fn place_scripts(&self, layout: &TextLayout, window: &mut Window) -> Vec<(ShapedLine, Point<Pixels>)> {
        let mut out = vec![];
        if self.text.is_empty() {
            return out;
        }
        let fs = self.font_size();
        let small = px(fs * SCRIPT_SCALE);
        for (range, script) in script_spans(&self.text) {
            let Some(m) = self.text.spans().find(|(r, _)| r.start == range.start).map(|(_, m)| m.clone()) else { continue };
            for (ri, r) in layout.rows.iter().enumerate() {
                let (a, b) = (range.start.max(r.range.start), range.end.min(r.range.end));
                if a >= b {
                    continue;
                }
                let piece: String = self.text.text[a..b].chars().filter(|c| *c != '\n').collect();
                if piece.is_empty() {
                    continue;
                }
                let run = TextRun { len: piece.len(), font: font_for(&self.style, &self.block, &m), color: span_color(&self.style, &m), background_color: None, underline: None, strikethrough: None };
                let shaped = window.text_system().shape_line(piece.into(), small, &[run], None);
                let l = &layout.lines[r.hard].1.unwrapped_layout;
                let base = (layout.line_height - l.ascent - l.descent) / 2. + l.ascent;
                let line_top = layout.bounds.top() + r.y + r.base_dy;
                let x = layout.position_in_row(ri, a).x;
                let y = line_top + base - px(fs * script_raise(script)) - shaped.ascent;
                out.push((shaped, point(x, y)));
            }
        }
        out
    }

    /// Text that decides the direction of an empty block: its placeholder.
    fn placeholder_dir_text(&self) -> String {
        self.placeholder.as_ref().map(|p| p.to_string()).unwrap_or_default()
    }

    /// Pointer cursor and hover repaints for atoms.
    fn listen_atoms(&self, placed: &[PlacedAtom], window: &mut Window) {
        if placed.is_empty() {
            return;
        }
        let hits: Vec<(Hitbox, bool)> = placed.iter().map(|e| (e.hitbox.clone(), e.hitbox.is_hovered(window))).collect();
        for (h, _) in &hits {
            window.set_cursor_style(CursorStyle::PointingHand, h);
        }
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, _| {
            if phase == DispatchPhase::Bubble && hits.iter().any(|(h, was)| h.is_hovered(window) != *was) {
                window.refresh();
            }
        });
    }

    /// GPUI's own strikethrough sits low on the glyphs: draw it through the
    /// middle of the glyph box instead.
    fn paint_strikes(&self, layout: &TextLayout, window: &mut Window) {
        let font_h = self.font_size() * 1.3;
        for (range, m) in self.text.spans() {
            if !m.strike || m.inline.is_some() {
                continue;
            }
            let color = span_color(&self.style, m);
            for r in layout.rects_for(range) {
                let top = r.top() + (r.size.height - px(font_h)) / 2. + px(font_h * 0.5 - 0.5);
                window.paint_quad(fill(Bounds::new(point(r.left(), top), size(r.size.width, px(1.))), color));
            }
        }
    }
}

/// Puts a directional mark in front of every hard line whose forced direction
/// differs from its first strong letter (see `bidi::Dir::shaping_mark`). Only
/// the shaped string gets the marks; the returned vector is the mark's byte
/// length per line (0 when none) so offsets map back.
fn with_shaping_marks(text: SharedString, runs: Vec<TextRun>, dir: bidi::Dir) -> (SharedString, Vec<TextRun>, Vec<usize>) {
    let lines: Vec<&str> = text.split('\n').collect();
    let marks: Vec<Option<char>> = lines.iter().map(|l| dir.shaping_mark(l)).collect();
    if runs.is_empty() || marks.iter().all(Option::is_none) {
        let n = lines.len();
        return (text, runs, vec![0; n]);
    }
    let mut starts = vec![];
    let mut at = 0;
    for l in &lines {
        starts.push(at);
        at += l.len() + 1;
    }
    let mut out = String::with_capacity(text.len() + 3 * lines.len());
    for (l, m) in lines.iter().zip(&marks) {
        if let Some(m) = m {
            out.push(*m);
        }
        out.push_str(l);
        out.push('\n');
    }
    out.pop();
    // Runs: split at each line start and add a transparent run for the mark.
    let mut new_runs = vec![];
    let mut pos = 0;
    let mut next_line = 0;
    let mut iter = runs.into_iter();
    let mut cur = iter.next();
    while let Some(mut run) = cur.take() {
        while next_line < starts.len() && starts[next_line] == pos {
            if marks[next_line].is_some() {
                let mut m = run.clone();
                m.len = 3;
                m.color = transparent_black();
                m.underline = None;
                m.strikethrough = None;
                m.background_color = None;
                new_runs.push(m);
            }
            next_line += 1;
        }
        let end = pos + run.len;
        match starts.get(next_line).copied().filter(|s| *s < end) {
            Some(cut) => {
                let mut head = run.clone();
                head.len = cut - pos;
                run.len = end - cut;
                new_runs.push(head);
                pos = cut;
                cur = Some(run);
            }
            None => {
                pos = end;
                new_runs.push(run);
                cur = iter.next();
            }
        }
    }
    // A trailing empty line has no run of its own: borrow the last one's font.
    if let (true, Some(last)) = (next_line < starts.len(), new_runs.last().cloned()) {
        for m in &marks[next_line..] {
            if m.is_some() {
                new_runs.push(TextRun { len: 3, color: transparent_black(), background_color: None, underline: None, strikethrough: None, ..last.clone() });
            }
        }
    }
    let pre = marks.iter().map(|m| m.map_or(0, char::len_utf8)).collect();
    (SharedString::from(out), new_runs, pre)
}

/// GPUI shapes an atom as one stand-in glyph: shift the glyphs of an unwrapped
/// line so each atom takes its box's advance, and squeeze sub/superscript runs
/// to their small advance (`scripts`, line-local byte ranges), then redo the
/// wrapping on the adjusted positions with `wrap_spaced`. `pre` is the length
/// of the shaping mark in front of the line. Byte order must run left to
/// right here, so lines with right-to-left text use `adjust_bidi_line`.
fn adjust_line(line: &mut WrappedLine, atoms: &[&AtomGeom], scripts: &[Range<usize>], start: usize, pre: usize, wrap_width: Option<Pixels>) {
    if atoms.is_empty() && scripts.is_empty() && wrap_width.is_none() {
        return;
    }
    let text = line.text.clone();
    let src = line.unwrapped_layout.clone();
    let x_at = |ix: usize| src.runs.iter().flat_map(|r| r.glyphs.iter()).find(|g| g.index >= ix).map_or(src.width, |g| g.position.x);
    // Extra width added in front of each byte offset.
    let mut shift = vec![px(0.); text.len() + 1];
    let mut acc = px(0.);
    for (i, ch) in text.char_indices() {
        let script = scripts.iter().find(|r| r.contains(&i));
        shift[i] = acc + script.map_or(px(0.), |r| (x_at(i) - x_at(r.start)) * (SCRIPT_SCALE - 1.));
        let end = i + ch.len_utf8();
        if let Some(e) = atoms.iter().find(|e| e.ix - start + pre == i) {
            acc += px(e.adv) - (x_at(end) - x_at(i));
        }
        if let Some(r) = script.filter(|r| end >= r.end) {
            acc += (x_at(r.end) - x_at(r.start)) * (SCRIPT_SCALE - 1.);
        }
    }
    shift[text.len()] = acc;
    let runs = src
        .runs
        .iter()
        .map(|r| {
            let glyphs = r
                .glyphs
                .iter()
                .map(|g| {
                    let mut g = g.clone();
                    g.position.x += shift[g.index.min(text.len())];
                    g
                })
                .collect();
            shaped_run(r.font_id, glyphs)
        })
        .collect();
    let layout = LineLayout { font_size: src.font_size, width: src.width + acc, ascent: src.ascent, descent: src.descent, runs, len: src.len };
    let marks: Vec<(usize, bool)> = atoms.iter().map(|e| (e.ix - start + pre, false)).collect();
    let wraps = wrap_width.map(|w| wrap_spaced(&text, &layout, w, &marks)).unwrap_or_default();
    let wrapped: &mut std::sync::Arc<WrappedLineLayout> = line;
    *wrapped = std::sync::Arc::new(WrappedLineLayout { unwrapped_layout: std::sync::Arc::new(layout), wrap_boundaries: wraps.into(), wrap_width });
}

/// The text runs covering bytes `start..end` of `runs`, cut to that range.
fn slice_runs(runs: &[TextRun], start: usize, end: usize) -> Vec<TextRun> {
    let mut out = vec![];
    let mut pos = 0;
    for r in runs {
        let (lo, hi) = (pos.max(start), (pos + r.len).min(end));
        if lo < hi {
            out.push(TextRun { len: hi - lo, ..r.clone() });
        }
        pos += r.len;
        if pos >= end {
            break;
        }
    }
    out
}

/// `adjust_line` for a hard line with right-to-left text. The platform shapes
/// such a line in visual order, so wrapping the shaped glyphs would put the end
/// of the paragraph on its first row. Instead the rows are chosen in reading
/// order (`wrap_bidi`), each row is shaped on its own so the platform orders
/// its glyphs, and the rows are laid end to end with a wrap boundary on each
/// row's leftmost glyph, as `paint_rows` and `bidi` expect. `runs` are the text
/// runs of the shaped line.
#[allow(clippy::too_many_arguments)]
fn adjust_bidi_line(line: &mut WrappedLine, atoms: &[&AtomGeom], start: usize, pre: usize, wrap_width: Option<Pixels>, runs: &[TextRun], font_size: Pixels, window: &mut Window) {
    if atoms.is_empty() && wrap_width.is_none() {
        return;
    }
    let text = line.text.clone();
    let atoms: Vec<(usize, Pixels)> = atoms.iter().map(|e| (e.ix - start + pre, px(e.adv))).collect();
    let (layout, wraps) = wrap_bidi(&text, &line.unwrapped_layout, &atoms, wrap_width, |row, mark| {
        let mut s = String::with_capacity(row.len() + 3);
        s.extend(mark);
        s.push_str(&text[row.clone()]);
        let mut row_runs = slice_runs(runs, row.start, row.end);
        if let (Some(m), Some(first)) = (mark, row_runs.first().cloned()) {
            row_runs.insert(0, TextRun { len: m.len_utf8(), color: transparent_black(), background_color: None, underline: None, strikethrough: None, ..first });
        }
        window.text_system().layout_line(SharedString::from(s), font_size, &row_runs, None)
    });
    let wrapped: &mut std::sync::Arc<WrappedLineLayout> = line;
    *wrapped = std::sync::Arc::new(WrappedLineLayout { unwrapped_layout: std::sync::Arc::new(layout), wrap_boundaries: wraps.into(), wrap_width });
}

/// Lays out a hard line that contains right-to-left text in reading order.
///
/// `visual` is the line shaped whole, as the platform returns it: glyphs in
/// visual order, so a right-to-left run has its byte indices running
/// backwards. Each byte cluster's advance is taken from it and the breaks are
/// chosen in byte order with `wrap_spaced` (same rules as other text). Every row
/// is then shaped on its own by `shape(range, mark)`, which returns the layout of
/// `mark` (if any) followed by `text[range]`, indices relative to that string;
/// `mark` keeps the row in the paragraph's direction when its own first strong
/// letter would pick the other one. Rows are laid end to end, each with its
/// glyphs in the order drawn, and a wrap boundary sits on each later row's first
/// (leftmost) glyph. A row's trailing spaces get no width, so they hang past
/// the edge the row is aligned to, as in a browser.
///
/// `atoms` (line-local index, advance) widen their stand-in glyph, in the
/// order the glyphs are drawn. Without a break the line keeps its glyphs.
pub(crate) fn wrap_bidi(
    text: &str,
    visual: &LineLayout,
    atoms: &[(usize, Pixels)],
    wrap_width: Option<Pixels>,
    mut shape: impl FnMut(Range<usize>, Option<char>) -> std::sync::Arc<LineLayout>,
) -> (LineLayout, Vec<WrapBoundary>) {
    let breaks = wrap_width.map(|w| logical_breaks(text, visual, atoms, w)).unwrap_or_default();
    let mut out = LineLayout { font_size: visual.font_size, width: px(0.), ascent: visual.ascent, descent: visual.descent, runs: vec![], len: visual.len };
    if breaks.is_empty() {
        let (runs, width) = relay(visual, 0, 0, usize::MAX, atoms);
        out.runs = runs;
        out.width = width;
        return (out, vec![]);
    }
    let para_rtl = bidi::rtl_line(text);
    let mut wraps = vec![];
    let starts: Vec<usize> = std::iter::once(0).chain(breaks).collect();
    for (k, &a) in starts.iter().enumerate() {
        let b = starts.get(k + 1).copied().unwrap_or(text.len());
        if a >= b {
            continue;
        }
        let hang = a + text[a..b].trim_end().len();
        // A row of spaces alone shapes with its own direction.
        let probe = if hang > a { &text[a..hang] } else { &text[a..b] };
        let mark = (bidi::rtl_line(probe) != para_rtl).then_some(if para_rtl { '\u{200F}' } else { '\u{200E}' });
        let shaped = shape(a..b, mark);
        let skip = mark.map_or(0, char::len_utf8);
        let (runs, width) = relay(&shaped, a, skip, if hang > a { hang } else { b }, atoms);
        if k > 0 && !runs.is_empty() {
            wraps.push(WrapBoundary { run_ix: out.runs.len(), glyph_ix: 0 });
        }
        let dx = out.width;
        out.runs.extend(runs.into_iter().map(|mut r| {
            let mut glyphs = std::mem::take(&mut r.glyphs).into_vec();
            for g in &mut glyphs {
                g.position.x += dx;
            }
            r.glyphs = ShapedGlyphs::from_vec(glyphs);
            r
        }));
        out.width += width;
        out.ascent = out.ascent.max(shaped.ascent);
        out.descent = out.descent.max(shaped.descent);
    }
    (out, wraps)
}

/// One run of a shaped line. The only place a [`ShapedRun`] is built.
pub(crate) fn shaped_run(font_id: FontId, glyphs: Vec<ShapedGlyph>) -> ShapedRun {
    ShapedRun { font_id, glyphs: ShapedGlyphs::from_vec(glyphs) }
}

/// Break offsets for `wrap_spaced` with the glyphs of `visual` put back in
/// byte order: each byte cluster at its advance in the shaped line (an atom at
/// its box's advance).
fn logical_breaks(text: &str, visual: &LineLayout, atoms: &[(usize, Pixels)], width: Pixels) -> Vec<usize> {
    let Some(font_id) = visual.runs.first().map(|r| r.font_id) else { return vec![] };
    let mut glyphs: Vec<(usize, Pixels)> = visual.runs.iter().flat_map(|r| r.glyphs.iter()).map(|g| (g.index, g.position.x)).collect();
    glyphs.sort_by(|a, b| f32::from(a.1).total_cmp(&f32::from(b.1)));
    let mut adv: std::collections::BTreeMap<usize, Pixels> = Default::default();
    for (k, &(ix, x)) in glyphs.iter().enumerate() {
        let next = glyphs.get(k + 1).map_or(visual.width, |g| g.1);
        *adv.entry(ix).or_insert(px(0.)) += next - x;
    }
    for &(ix, a) in atoms {
        if let Some(v) = adv.get_mut(&ix) {
            *v = a;
        }
    }
    let mut x = px(0.);
    let logical: Vec<ShapedGlyph> = adv
        .iter()
        .map(|(&index, &a)| {
            let g = ShapedGlyph { id: GlyphId(0), position: point(x, px(0.)), index, is_emoji: false };
            x += a;
            g
        })
        .collect();
    let layout = LineLayout {
        font_size: visual.font_size,
        width: x,
        ascent: visual.ascent,
        descent: visual.descent,
        runs: vec![shaped_run(font_id, logical)],
        len: visual.len,
    };
    let marks: Vec<(usize, bool)> = atoms.iter().map(|a| (a.0, false)).collect();
    wrap_spaced(text, &layout, width, &marks).iter().map(|b| layout.runs[0].glyphs[b.glyph_ix].index).collect()
}

/// The glyphs of `layout` in the order drawn, laid again from x = 0: glyphs of
/// bytes below `skip` (a direction mark) are dropped, the rest move to index
/// `index - skip + base`; an atom takes its box's advance and glyphs at or
/// past `hang` (trailing spaces) take none. Returns the non-empty runs and the
/// width.
fn relay(layout: &LineLayout, base: usize, skip: usize, hang: usize, atoms: &[(usize, Pixels)]) -> (Vec<ShapedRun>, Pixels) {
    let flat: Vec<&ShapedGlyph> = layout.runs.iter().flat_map(|r| r.glyphs.iter()).collect();
    let mut runs = vec![];
    let mut x = px(0.);
    let mut k = 0;
    for r in &layout.runs {
        let mut glyphs = vec![];
        for g in &r.glyphs {
            let natural = flat.get(k + 1).map_or(layout.width, |n| n.position.x) - g.position.x;
            k += 1;
            if g.index < skip {
                continue;
            }
            let index = g.index - skip + base;
            let a = if index >= hang {
                px(0.)
            } else {
                atoms.iter().find(|e| e.0 == index).map_or(natural, |e| e.1)
            };
            glyphs.push(ShapedGlyph { position: point(x, g.position.y), index, ..g.clone() });
            x += a;
        }
        if !glyphs.is_empty() {
            runs.push(shaped_run(r.font_id, glyphs));
        }
    }
    (runs, x)
}

// ---------------------------------------------------------------------------
// Wrapping rules
// ---------------------------------------------------------------------------

fn is_cjk(ch: char) -> bool {
    (('\u{2E80}'..='\u{9FFF}').contains(&ch) || ('\u{F900}'..='\u{FFEF}').contains(&ch)) && !is_hangul(ch)
}

/// Korean puts spaces between words, so Hangul wraps by word like Latin.
fn is_hangul(ch: char) -> bool {
    matches!(ch, '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{A960}'..='\u{A97F}' | '\u{AC00}'..='\u{D7FF}' | '\u{FFA0}'..='\u{FFDC}')
}

/// A line may break before `ch`: after a space, or next to CJK ideographs
/// and kana, keeping closing punctuation with what precedes it.
fn can_break(prev: char, ch: char) -> bool {
    if ch.is_whitespace() {
        false
    } else if prev.is_whitespace() {
        true
    } else {
        (is_cjk(ch) || is_cjk(prev)) && !no_break_before(ch) && !no_break_after(prev)
    }
}

fn no_break_before(ch: char) -> bool {
    "，。、；：！？）」』】》〉’”…·,.;:!?)]}%".contains(ch)
}

fn no_break_after(ch: char) -> bool {
    "（「『【《〈‘“([{".contains(ch)
}

/// Greedy line breaking close to the browser's: after spaces and around CJK
/// characters, keeping closing punctuation with what precedes it. Atoms
/// (`eqs`: offset, always-break flag) can break on both sides; flagged ones
/// always do.
pub fn wrap_spaced(text: &str, layout: &LineLayout, width: Pixels, eqs: &[(usize, bool)]) -> Vec<WrapBoundary> {
    let glyphs: Vec<(usize, usize, usize, Pixels)> = layout
        .runs
        .iter()
        .enumerate()
        .flat_map(|(ri, r)| r.glyphs.iter().enumerate().map(move |(gi, g)| (ri, gi, g.index, g.position.x)))
        .collect();
    let mut out = vec![];
    let mut row_start = 0;
    let mut last_break: Option<usize> = None;
    for k in 0..glyphs.len() {
        let ix = glyphs[k].2;
        let ch = text[ix..].chars().next().unwrap_or(' ');
        if k > row_start && glyphs[k - 1].2 != ix {
            let prev = text[..ix].chars().next_back().unwrap_or(' ');
            let prev_ix = glyphs[k - 1].2;
            let eq_here = eqs.iter().find(|e| e.0 == ix);
            let eq_prev = eqs.iter().find(|e| e.0 == prev_ix);
            if eq_here.is_some_and(|e| e.1) || eq_prev.is_some_and(|e| e.1) {
                out.push(WrapBoundary { run_ix: glyphs[k].0, glyph_ix: glyphs[k].1 });
                row_start = k;
                last_break = None;
                continue;
            }
            let breakable = if eq_here.is_some() || eq_prev.is_some() { !ch.is_whitespace() && !no_break_before(ch) } else { can_break(prev, ch) };
            if breakable {
                last_break = Some(k);
            }
        }
        let end = glyphs.get(k + 1).map(|g| g.3).unwrap_or(layout.width);
        if k > row_start && !ch.is_whitespace() && end - glyphs[row_start].3 > width {
            let b = last_break.filter(|&b| b > row_start).unwrap_or(k);
            out.push(WrapBoundary { run_ix: glyphs[b].0, glyph_ix: glyphs[b].1 });
            row_start = b;
            last_break = None;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Cache queries
// ---------------------------------------------------------------------------

/// Closest block (among `candidates`, in document order irrelevant) to a
/// window-space point, with the caret position inside it.
pub fn hit_test(cache: &LayoutCache, p: Point<Pixels>, candidates: &[BlockId]) -> Option<(Pos, bool)> {
    let cache = cache.borrow();
    let mut best: Option<(f32, f32, BlockId)> = None;
    for id in candidates {
        let Some(l) = cache.get(id) else { continue };
        let b = l.bounds;
        let dy = if p.y < b.top() {
            f32::from(b.top() - p.y)
        } else if p.y > b.bottom() {
            f32::from(p.y - b.bottom())
        } else {
            0.
        };
        let dx = if p.x < b.left() {
            f32::from(b.left() - p.x)
        } else if p.x > b.right() {
            f32::from(p.x - b.right())
        } else {
            0.
        };
        let better = match best {
            None => true,
            Some((by, bx, _)) => dy < by || (dy == by && dx < bx),
        };
        if better {
            best = Some((dy, dx, *id));
        }
    }
    let (_, _, id) = best?;
    let l = cache.get(&id)?;
    let (offset, at_row_end) = l.caret_for(p);
    Some((Pos::new(id, offset), at_row_end))
}

/// The atom under a window-space point in any cached block: block, byte offset
/// of its U+FFFC, and kind (the view maps a citation hit to its attrs).
pub fn atom_at(cache: &LayoutCache, p: Point<Pixels>) -> Option<(BlockId, usize, AtomKind)> {
    cache.borrow().iter().find_map(|(id, l)| l.atom_at(p).map(|a| (*id, a.offset, a.kind)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use zn_richtext::model::{ColorName, Run};
    fn j(s: &str) -> serde_json::Value {
        serde_json::from_str(s).unwrap()
    }
    use std::sync::Arc;

    fn rt(parts: Vec<(&str, Marks)>) -> RichText {
        let mut t = RichText::default();
        for (s, m) in parts {
            t.push(s, m);
        }
        t
    }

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
    fn hangul_wraps_by_word_and_chinese_by_character() {
        let breaks = |text: &str| {
            let c: Vec<char> = text.chars().collect();
            (1..c.len()).filter(|&i| can_break(c[i - 1], c[i])).collect::<Vec<_>>()
        };
        assert_eq!(breaks("한국어 문서를 편집합니다"), [4, 8]);
        assert_eq!(breaks("你好世界"), [1, 2, 3]);
        assert_eq!(breaks("中文。한국어"), [1, 3]);
        assert_eq!(breaks("Hello world"), [6]);
    }

    #[test]
    fn wrap_spaced_breaks_after_space() {
        // "ab cd": 10px per glyph, width 40 -> break before "cd".
        let text = "ab cd";
        let l = layout(&[(0, 0.), (1, 10.), (2, 20.), (3, 30.), (4, 40.)], 50., text.len());
        let w = wrap_spaced(text, &l, px(40.), &[]);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].glyph_ix, 3);
    }

    /// `wrap_bidi` over the test shaper (10px per character, visual order).
    fn wrap_visual(text: &str, atoms: &[(usize, Pixels)], width: Option<f32>) -> (LineLayout, Vec<WrapBoundary>) {
        use crate::test_shaping::shape_visual;
        let shape = |r: Range<usize>, m: Option<char>| {
            let s: String = m.into_iter().chain(text[r].chars()).collect();
            Arc::new(shape_visual(&s, 10.))
        };
        wrap_bidi(text, &shape_visual(text, 10.), atoms, width.map(px), shape)
    }

    fn glyph_xs(l: &LineLayout) -> Vec<(usize, f32)> {
        l.runs.iter().flat_map(|r| r.glyphs.iter()).map(|g| (g.index, f32::from(g.position.x))).collect()
    }

    #[test]
    fn rtl_paragraph_wraps_in_reading_order() {
        use crate::test_shaping::rows_drawn;
        // Three Arabic words of three letters (2 bytes each); one word per row.
        let text = "ابت ثجح خدذ";
        let (l, wraps) = wrap_visual(text, &[], Some(35.));
        // The first row holds the start of the text, each row drawn right to
        // left with its trailing space hanging at the left.
        assert_eq!(rows_drawn(&l, &wraps), [vec![6, 4, 2, 0], vec![13, 11, 9, 7], vec![18, 16, 14]]);
        let starts: Vec<f32> = wraps.iter().map(|b| f32::from(l.runs[b.run_ix].glyphs[b.glyph_ix].position.x)).collect();
        assert_eq!(starts, [30., 60.]);
        assert_eq!(f32::from(l.width), 90.);
        let rows = bidi::rows(&l, &wraps, text);
        assert_eq!(rows.iter().map(|r| r.start..r.end).collect::<Vec<_>>(), [0..7, 7..14, 14..20]);
        // Carets step right to left through every row, and clicks find them again.
        for r in &rows {
            let letters: Vec<usize> = (r.start..r.end).filter(|i| text.is_char_boundary(*i) && !text[*i..].starts_with(' ')).collect();
            let xs: Vec<f32> = letters.iter().map(|&i| f32::from(bidi::caret_x(&l, text, r, i))).collect();
            assert!(xs.windows(2).all(|w| w[0] > w[1]), "{xs:?}");
            assert_eq!(xs[0], 30.);
            for (&i, &x) in letters.iter().zip(&xs) {
                assert_eq!(bidi::caret_index(&l, text, r, px(x - 2.)), i, "caret {i} in row {r:?}");
            }
        }
    }

    #[test]
    fn latin_word_inside_rtl_paragraph_keeps_its_order() {
        use crate::test_shaping::rows_drawn;
        // The middle row starts with a Latin word: it is still a right-to-left
        // row (shaped behind a mark that is then dropped), "abc" left to right.
        let text = "ابت abc ثجح";
        let (l, wraps) = wrap_visual(text, &[], Some(35.));
        assert_eq!(rows_drawn(&l, &wraps), [vec![6, 4, 2, 0], vec![10, 7, 8, 9], vec![15, 13, 11]]);
        assert_eq!(f32::from(l.width), 90.);
        let rows = bidi::rows(&l, &wraps, text);
        assert_eq!(rows.iter().map(|r| r.start..r.end).collect::<Vec<_>>(), [0..7, 7..11, 11..17]);
        assert_eq!(f32::from(bidi::caret_x(&l, text, &rows[1], 7)), 0.);
        assert_eq!(f32::from(bidi::caret_x(&l, text, &rows[1], 9)), 20.);
        // A row that fits keeps the platform's mixed order.
        let (one, none) = wrap_visual(text, &[], Some(500.));
        assert!(none.is_empty());
        assert_eq!(glyph_xs(&one), glyph_xs(&crate::test_shaping::shape_visual(text, 10.)));
    }

    #[test]
    fn rtl_paragraph_with_ltr_base_and_atoms() {
        // A left-to-right paragraph with an Arabic word wraps in reading order too.
        let text = "ab ابت cd";
        let (l, wraps) = wrap_visual(text, &[], Some(35.));
        assert_eq!(crate::test_shaping::rows_drawn(&l, &wraps), [vec![0, 1, 2], vec![7, 5, 3, 9], vec![10, 11]]);
        // An atom (its stand-in "–") takes its box's advance where it is drawn.
        let text = "ابت–ثج";
        let (l, wraps) = wrap_visual(text, &[(6, px(50.))], None);
        assert!(wraps.is_empty());
        assert_eq!(glyph_xs(&l), [(11, 0.), (9, 10.), (6, 20.), (4, 70.), (2, 80.), (0, 90.)]);
        assert_eq!(f32::from(l.width), 100.);
    }

    #[test]
    fn runs_cover_text_and_carry_marks() {
        let style = TextStyleSpec::default();
        let bold = Marks { bold: true, ..Default::default() };
        let link = Marks { link: Some("https://x".into()), ..Default::default() };
        let colored = Marks { text_color: Some(ColorName("#ff0000".into())), bg_color: Some(ColorName("nonsense".into())), strike: true, ..Default::default() };
        let t = rt(vec![("aa", bold), ("bb", link), ("cc", colored), ("dd", Marks::default())]);
        let runs = build_runs(&t, &style, &BlockTextSpec::body(), None);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), t.len());
        assert_eq!(runs[0].font.weight, FontWeight::BOLD);
        assert_eq!(runs[1].color, style.link_color);
        assert!(runs[1].underline.is_some());
        assert_eq!(runs[2].color, parse_css_color("#ff0000").unwrap());
        assert!(runs[2].background_color.is_none(), "unparsable bg is ignored");
        assert!(runs[3].underline.is_none());
    }

    #[test]
    fn marked_range_splits_runs_and_underlines() {
        let t = RichText::plain("hello");
        let runs = build_runs(&t, &TextStyleSpec::default(), &BlockTextSpec::body(), Some(&(1..3)));
        assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), [1, 2, 2]);
        assert!(runs[1].underline.is_some() && runs[0].underline.is_none());
    }

    #[test]
    fn annotation_and_script_and_code() {
        use zn_richtext::model::Annotation;
        let style = TextStyleSpec::default();
        let hl = Marks { annotation: Some(Annotation { kind: AnnotationKind::Highlight, id: 1, attrs: Arc::new(j(r##"{"color": "#ffd400"}"##)), marks: None }), ..Default::default() };
        let hl_default = Marks { annotation: Some(Annotation { kind: AnnotationKind::Highlight, id: 2, attrs: Arc::new(j(r##"{}"##)), marks: None }), ..Default::default() };
        let ul = Marks { annotation: Some(Annotation { kind: AnnotationKind::Underline, id: 3, attrs: Arc::new(j(r##"{"color": "#00ff00"}"##)), marks: None }), ..Default::default() };
        let sup = Marks { script: Some(Script::Sup), ..Default::default() };
        let code = Marks { code: true, ..Default::default() };
        let t = rt(vec![("a", hl), ("b", hl_default), ("c", ul), ("d", sup), ("e", code)]);
        let runs = build_runs(&t, &style, &BlockTextSpec::body(), None);
        assert_eq!(runs[0].background_color, parse_css_color("#ffd400"));
        assert_eq!(runs[1].background_color, Some(style.annotation_bg));
        assert_eq!(runs[2].underline.as_ref().unwrap().color, parse_css_color("#00ff00"));
        assert_eq!(runs[4].font.family, style.mono_family);
        // Scripts are hidden in the main line (drawn again as an overlay), plain runs are not.
        assert_eq!(runs[3].color, transparent_black());
        assert_ne!(runs[0].color, transparent_black());
        let sp = script_spans(&t);
        assert_eq!(sp, vec![(3..4, Script::Sup)]);
        assert!(script_spans(&RichText::plain("x")).is_empty());
        // Right-to-left lines keep scripts at full size.
        let rtl = rt(vec![("\u{627}", Marks::default()), ("2", sup_marks())]);
        assert!(script_spans(&rtl).is_empty());
        assert!(script_raise(Script::Sup) > 0. && script_raise(Script::Sub) < 0.);
    }

    fn sup_marks() -> Marks {
        Marks { script: Some(Script::Sup), ..Default::default() }
    }

    #[test]
    fn shaping_marks_are_added_only_to_the_shaped_string() {
        let style = TextStyleSpec::default();
        let t = rt(vec![("ab", Marks { bold: true, ..Default::default() }), ("c\nde", Marks::default())]);
        let runs = build_runs(&t, &style, &BlockTextSpec::body(), None);
        // Auto never adds marks.
        let (text, same, pre) = with_shaping_marks(SharedString::from(t.text.clone()), runs.clone(), bidi::Dir::Auto);
        assert_eq!((text.as_ref(), same.len(), pre), ("abc\nde", runs.len(), vec![0, 0]));
        // A forced right-to-left paragraph of Latin text marks each line; runs still cover the string.
        let (text, runs2, pre) = with_shaping_marks(SharedString::from(t.text.clone()), runs, bidi::Dir::Rtl);
        assert_eq!(pre, vec![3, 3]);
        assert_eq!(text.as_ref(), "\u{200F}abc\n\u{200F}de");
        assert_eq!(runs2.iter().map(|r| r.len).sum::<usize>(), text.len());
        // Text that is already right to left needs none.
        let a = SharedString::from("\u{627}\u{628}");
        let r = build_runs(&RichText::plain(a.to_string()), &style, &BlockTextSpec::body(), None);
        assert_eq!(with_shaping_marks(a, r, bidi::Dir::Rtl).2, vec![0]);
    }

    #[test]
    fn atom_sources() {
        let cit = InlineKind::Citation(Arc::new(j(r##"{"text": "(Smith 2020)"}"##)));
        assert!(matches!(atom_src(&cit, &Default::default()), AtomSrc::Citation(s) if s == "(Smith 2020)"));
        let cit2 = InlineKind::Citation(Arc::new(j(r##"{}"##)));
        assert!(matches!(atom_src(&cit2, &Default::default()), AtomSrc::Citation(s) if s == "[citation]"));
        let img = InlineKind::Image(Arc::new(j(r##"{"width": 300, "height": "50", "alt": "x"}"##)));
        assert!(matches!(atom_src(&img, &Default::default()), AtomSrc::Image { w: Some(w), h: Some(h), .. } if w == 300. && h == 50.));
        // A label supplied by the host, by node id, wins over the stored text.
        let labels: HashMap<String, String> = [("N1".to_string(), "Smith 2020".to_string())].into();
        let named = InlineKind::Citation(Arc::new(j(r##"{"nodeID": "N1", "text": "old"}"##)));
        assert!(matches!(atom_src(&named, &labels), AtomSrc::Citation(s) if s == "Smith 2020"));
        let _ = Run { len: 0, marks: Marks::default() };
    }
}
