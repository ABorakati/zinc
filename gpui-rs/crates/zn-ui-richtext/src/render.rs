// Ported from Quiet.md (editor/render.rs), MIT, (c) 2026 s1dashu, via the GPUIX fork.
//! Block tree to a plain div column: paragraphs, headings, nested lists with
//! bullets and numbers, quotes with a left rule, code and display-maths
//! chips, dividers, tables, and a grey chip for blocks we do not model.
//!
//! No virtualisation: notes are short, which keeps hit-testing and caret
//! reveal simple.

use std::collections::HashSet;

use gpui::{canvas, div, prelude::*, px, relative, AnyElement, Div, ElementId, Hsla, SharedString};
use zn_richtext::editor::core::{ordered_marker, ordered_number, Unit};
use zn_richtext::model::{Block, BlockId, BlockKind, CellRange, RichText, Table, TableCell};

use crate::bidi::Dir;
use crate::editor::{BoundsMap, RichTextEditor};
use crate::table_ui::CellBoundsMap;
use crate::text::{Align, BlockTextSpec, RichTextElement, TextStyleSpec};

const LIST_INDENT: f32 = 24.;
const MARKER_W: f32 = 24.;
const BLOCK_GAP: f32 = 6.;

#[derive(Clone, Copy, Default)]
struct Env {
    /// List nesting depth (bullet shape, number style).
    depth: usize,
    quote: bool,
    cell: bool,
    header: bool,
}

/// The whole document column.
pub fn content(s: &RichTextEditor, focused: bool, caret_on: bool) -> AnyElement {
    let r = R::new(s, focused, caret_on);
    div()
        .w_full()
        .px(px(12.))
        .pt(px(8.))
        .pb(px(40.))
        .child(r.blocks(&s.core.doc.blocks, Env::default()))
        .into_any_element()
}

struct R<'a> {
    s: &'a RichTextEditor,
    units: Vec<Unit>,
    style: TextStyleSpec,
    focused: bool,
    caret_on: bool,
    /// The document is one empty paragraph: show the placeholder.
    only_empty: bool,
    selected: HashSet<BlockId>,
    /// The table and cells selected by a drag or a row / column bar.
    picked: Option<(BlockId, CellRange)>,
}

fn text_style(s: &RichTextEditor) -> TextStyleSpec {
    let t = &s.theme;
    TextStyleSpec {
        font_family: t.font_sans.clone(),
        mono_family: t.font_mono.clone(),
        font_size: t.font_size,
        line_height: t.line_height,
        color: t.text,
        link_color: t.link,
        selection: t.selection,
        caret: t.caret,
        code_bg: t.code_bg,
        muted: t.muted,
        chip_bg: t.code_bg,
        chip_fg: t.text,
        ..Default::default()
    }
}

impl<'a> R<'a> {
    fn new(s: &'a RichTextEditor, focused: bool, caret_on: bool) -> Self {
        let blocks = &s.core.doc.blocks;
        let only_empty = matches!(blocks.as_slice(), [b] if b.kind == BlockKind::Text && b.text.is_empty() && b.children.is_empty());
        let selected = if s.core.in_block_mode() { s.core.block_sel_ids().into_iter().collect() } else { HashSet::new() };
        let picked = s.core.cell_range();
        R { s, units: s.core.units(), style: text_style(s), focused, caret_on, only_empty, selected, picked }
    }

    /// Paragraph direction of a block: its `dir` attr ("rtl"/"ltr"), else the
    /// first strong character. A container (quote) takes its first child's.
    fn attr_dir(b: &Block) -> Dir {
        b.attrs.as_ref().and_then(|a| a["dir"].as_str()).and_then(Dir::parse).unwrap_or(Dir::Auto)
    }

    fn block_dir(b: &Block) -> Dir {
        match Self::attr_dir(b) {
            Dir::Auto => {}
            d => return d,
        }
        if b.kind.has_text() {
            return if Dir::Auto.is_rtl(&b.text.text) { Dir::Rtl } else { Dir::Ltr };
        }
        b.children.first().map_or(Dir::Ltr, Self::block_dir)
    }

    fn block_rtl(b: &Block) -> bool {
        Self::block_dir(b) == Dir::Rtl
    }

    fn blocks(&self, list: &[Block], env: Env) -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(if env.cell { 2. } else { BLOCK_GAP }))
            .children(list.iter().enumerate().map(|(i, b)| self.block(b, list, i, env)))
    }

    fn block(&self, b: &Block, siblings: &[Block], idx: usize, env: Env) -> AnyElement {
        let content: AnyElement = match &b.kind {
            BlockKind::Text | BlockKind::Heading { .. } => self.text_block(b, env),
            BlockKind::Bullet | BlockKind::Ordered { .. } => self.list_item(b, siblings, idx, env),
            BlockKind::Code => self.literal_block(b, BlockTextSpec::code(), false),
            BlockKind::Math => self.literal_block(b, BlockTextSpec { wrap: true, ..BlockTextSpec::code() }, true),
            BlockKind::Quote => {
                let env = Env { quote: true, ..env };
                let rtl = Self::block_rtl(b);
                let rule = div().absolute().top_0().bottom_0().w(px(3.)).rounded_full().bg(self.s.theme.muted.opacity(0.5));
                // The rule sits on the side the text starts from.
                div()
                    .relative()
                    .when(rtl, |d| d.pr(px(14.)))
                    .when(!rtl, |d| d.pl(px(14.)))
                    .child(if rtl { rule.right_0() } else { rule.left_0() })
                    .child(self.blocks(&b.children, env))
                    .into_any_element()
            }
            BlockKind::Divider => {
                let ring = self.atomic_caret(b.id);
                div()
                    .h(px(17.))
                    .flex()
                    .items_center()
                    .when(ring, |d| d.border_2().border_color(self.s.theme.accent).rounded(px(self.s.theme.radius_sm)))
                    .child(div().h(px(1.)).w_full().bg(self.s.theme.border))
                    .into_any_element()
            }
            BlockKind::Table(t) => self.table(b, t, env),
            BlockKind::Raw(_) => div()
                .px(px(12.))
                .py(px(6.))
                .rounded(px(self.s.theme.radius_md))
                .bg(self.s.theme.code_bg)
                .text_size(px(13.))
                .text_color(self.s.theme.muted)
                .when(self.atomic_caret(b.id), |d| d.border_2().border_color(self.s.theme.accent))
                .child("Unsupported content")
                .into_any_element(),
        };
        let selected = self.selected.contains(&b.id);
        div()
            .relative()
            .w_full()
            .child(content)
            .child(record_bounds(b.id, self.s.block_bounds.clone()))
            .when(selected, |d| {
                d.child(div().absolute().top_0().left(px(-2.)).right(px(-2.)).bottom_0().rounded(px(self.s.theme.radius_sm)).bg(self.s.theme.selection))
            })
            .into_any_element()
    }

    /// The caret rests on an atomic block (divider, unsupported content).
    fn atomic_caret(&self, id: BlockId) -> bool {
        let core = &self.s.core;
        self.focused && !core.in_block_mode() && core.sel.is_collapsed() && core.sel.head.block == id
    }

    fn children_of(&self, b: &Block, env: Env) -> Div {
        if b.children.is_empty() {
            return div();
        }
        let nested = self.blocks(&b.children, Env { depth: env.depth + 1, ..env });
        let d = div().mt(px(BLOCK_GAP));
        let d = if Self::block_rtl(b) { d.pr(px(LIST_INDENT)) } else { d.pl(px(LIST_INDENT)) };
        d.child(nested)
    }

    /// One block's text as a `RichTextElement` with selection, caret and IME state.
    fn text_el(&self, b: &Block, spec: BlockTextSpec, env: Env, placeholder: Option<SharedString>) -> RichTextElement {
        let core = &self.s.core;
        let id = b.id;
        let block_mode = core.in_block_mode();
        let sel = core.sel;
        let mut style = self.style.clone();
        if env.quote {
            style.color = style.muted;
        }
        let mut el = RichTextElement::new(id, b.text.clone(), style, spec, self.s.cache.clone());
        el.citation_labels = self.s.citation_labels.clone();
        el.images = self.s.images.clone();
        el.align = match b.attrs.as_ref().and_then(|a| a["align"].as_str()) {
            Some("center") => Align::Center,
            Some("right") => Align::Right,
            _ => Align::Left,
        };
        el.dir = Self::attr_dir(b);
        el.selection = if block_mode || sel.is_collapsed() { None } else { core.range_in(id, &self.units) };
        let caret_here = !block_mode && core.cell_sel.is_none() && sel.head.block == id && sel.is_collapsed();
        el.caret = caret_here.then_some(sel.head.offset);
        el.caret_row_end = caret_here && self.s.caret_row_end == Some((id, sel.head.offset));
        el.marked = self.s.marked.as_ref().filter(|(m, _)| *m == id).map(|(_, r)| r.clone());
        el.show_caret = caret_here && self.focused && self.caret_on && !self.s.read_only;
        el.placeholder_color = Some(self.s.theme.muted);
        el.placeholder = placeholder;
        el
    }

    fn body_spec(&self, b: &Block, env: Env) -> BlockTextSpec {
        let mut spec = match b.kind {
            BlockKind::Heading { level } => BlockTextSpec::heading(level.clamp(1, 6)),
            _ => BlockTextSpec::body(),
        };
        if env.header {
            spec.weight = gpui::FontWeight::BOLD;
        }
        spec
    }

    fn text_block(&self, b: &Block, env: Env) -> AnyElement {
        let placeholder = (self.only_empty && !self.s.placeholder.is_empty()).then(|| self.s.placeholder.clone());
        let el = self.text_el(b, self.body_spec(b, env), env, placeholder);
        let heading = matches!(b.kind, BlockKind::Heading { .. });
        // Zotero's `indent` attribute is a count of 30px steps.
        let indent = b.attrs.as_ref().and_then(|a| a["indent"].as_u64()).unwrap_or(0) as f32 * 30.;
        let rtl = Self::block_rtl(b);
        div()
            .when(heading, |d| d.pt(px(6.)))
            .when(rtl, |d| d.pr(px(indent)))
            .when(!rtl, |d| d.pl(px(indent)))
            .child(el)
            .child(self.children_of(b, env))
            .into_any_element()
    }

    fn list_item(&self, b: &Block, siblings: &[Block], idx: usize, env: Env) -> AnyElement {
        let line = self.style.line_height;
        let color = self.s.theme.text;
        let marker: AnyElement = match b.kind {
            BlockKind::Bullet => {
                let dot = div().size(px(5.5)).flex_none();
                let dot = match env.depth % 3 {
                    0 => dot.rounded_full().bg(color),
                    1 => dot.rounded_full().border_1().border_color(color),
                    _ => dot.size(px(5.)).bg(color),
                };
                div().w(px(MARKER_W)).h(px(line)).flex_none().flex().items_center().justify_center().child(dot).into_any_element()
            }
            _ => div()
                .w(px(MARKER_W))
                .flex_none()
                .h(px(line))
                .flex()
                .items_center()
                .justify_end()
                .when(Self::block_rtl(b), |d| d.justify_start().pl(px(6.)))
                .when(!Self::block_rtl(b), |d| d.pr(px(6.)))
                .whitespace_nowrap()
                .text_size(px(self.style.font_size))
                .text_color(color)
                .child(ordered_marker(ordered_number(siblings, idx), env.depth))
                .into_any_element(),
        };
        let el = self.text_el(b, self.body_spec(b, env), env, None);
        div()
            // The marker leads the text: on the right for a right-to-left item.
            .child(
                div()
                    .flex()
                    .when(Self::block_rtl(b), |d| d.flex_row_reverse())
                    .child(marker)
                    .child(div().flex_1().min_w_0().child(el)),
            )
            .child(self.children_of(b, env))
            .into_any_element()
    }

    /// Code and display maths: monospace on a tinted background. Code does not
    /// wrap and scrolls sideways.
    fn literal_block(&self, b: &Block, spec: BlockTextSpec, math: bool) -> AnyElement {
        let placeholder = b.text.is_empty().then(|| SharedString::from(if math { "LaTeX" } else { "Code" }));
        let mut el = self.text_el(b, spec, Env::default(), placeholder);
        // Code and LaTeX are always left to right.
        el.dir = Dir::Ltr;
        el.fit_content = !math;
        let frame = div().w_full().rounded(px(self.s.theme.radius_md)).bg(self.s.theme.code_bg).px(px(12.)).py(px(8.));
        if math {
            frame.child(el).into_any_element()
        } else {
            frame
                .child(div().id(ElementId::NamedInteger("rt-code".into(), b.id.0)).w_full().overflow_x_scroll().child(el))
                .into_any_element()
        }
    }

    fn table(&self, b: &Block, t: &Table, env: Env) -> AnyElement {
        let border: Hsla = self.s.theme.border;
        let plan = table_plan(t);
        let width = |w: Width, d: Div| match w {
            Width::Frac(f) => d.w(relative(f)).flex_none(),
            Width::Px(p) => d.w(px(p)).flex_none(),
        };
        let picked = self.picked.filter(|(id, _)| *id == b.id).map(|(_, r)| r);
        let table_id = b.id;
        let rows = plan.iter().map(|row| {
            div().flex().w_full().children(row.iter().map(|slot| match *slot {
                Slot::Spacer(w) => width(w, div().border_r_1().border_b_1().border_color(border)).into_any_element(),
                Slot::Cell { r, c, width: w, header } => {
                    let cell: &TableCell = &t.rows[r][c];
                    let bg = cell
                        .bg
                        .as_ref()
                        .and_then(|c| crate::color::parse(&c.0))
                        .or_else(|| header.then_some(self.s.theme.code_bg));
                    let env = Env { cell: true, header, depth: 0, ..env };
                    let chosen = picked.is_some_and(|p| p.contains(r, c));
                    width(w, div().relative())
                        .min_w_0()
                        .border_r_1()
                        .border_b_1()
                        .border_color(border)
                        .px(px(8.))
                        .py(px(5.))
                        .when_some(bg, |d, bg| d.bg(bg))
                        .child(self.blocks(&cell.blocks, env))
                        .child(record_cell(table_id, r, c, self.s.cell_bounds.clone()))
                        .when(chosen, |d| d.child(div().absolute().top_0().left_0().size_full().bg(self.s.theme.selection)))
                        .into_any_element()
                }
            }))
        });
        div()
            .id(ElementId::NamedInteger("rt-table".into(), b.id.0))
            .w_full()
            .overflow_x_scroll()
            .child(div().min_w_full().flex().flex_col().border_t_1().border_l_1().border_color(border).children(rows))
            .into_any_element()
    }
}

/// Records a table cell's painted box (for dragging a selection across cells).
fn record_cell(table: BlockId, r: usize, c: usize, map: CellBoundsMap) -> impl IntoElement {
    canvas(
        move |b, _, _| {
            map.borrow_mut().insert((table, r, c), b);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Records a block's painted box (for hit-testing atomic blocks and block
/// selection reveal).
fn record_bounds(id: BlockId, map: BoundsMap) -> impl IntoElement {
    canvas(
        move |b, _, _| {
            map.borrow_mut().insert(id, b);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

// ---------------------------------------------------------------- table plan

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    /// A fraction of the table (equal column split).
    Frac(f32),
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slot {
    Cell { r: usize, c: usize, width: Width, header: bool },
    /// The slot of a column covered by a cell spanning down from a row above.
    Spacer(Width),
}

/// Flex-row layout of a table: one entry per rendered cell, covered slots
/// skipped. Column widths are `Table.col_widths` in px, or an equal split when
/// none was set (every width at the default).
pub fn table_plan(t: &Table) -> Vec<Vec<Slot>> {
    let ncols = t.col_widths.len().max(1);
    let equal = t.col_widths.iter().all(|w| (*w - Table::DEFAULT_WIDTH).abs() < 0.5);
    let span = |c: usize, n: usize| -> Width {
        let n = n.max(1).min(ncols.saturating_sub(c).max(1));
        if equal {
            Width::Frac(n as f32 / ncols as f32)
        } else {
            Width::Px((c..c + n).map(|k| t.col_widths.get(k).copied().unwrap_or(Table::DEFAULT_WIDTH)).sum())
        }
    };
    t.rows
        .iter()
        .enumerate()
        .map(|(r, row)| {
            let mut out = vec![];
            for (c, cell) in row.iter().enumerate() {
                if !cell.is_covered() {
                    let header = r < t.header_rows || (t.header_col && c == 0);
                    out.push(Slot::Cell { r, c, width: span(c, cell.colspan as usize), header });
                } else {
                    let (or, oc) = t.origin(r, c);
                    // Only the first column of a span from above gets a spacer
                    // (the origin's width covers all its columns).
                    if or < r && oc == c {
                        out.push(Slot::Spacer(span(c, t.rows[or][oc].colspan as usize)));
                    }
                }
            }
            out
        })
        .collect()
}

// Keep `RichText` referenced for doc links.
#[allow(dead_code)]
type _Text = RichText;

#[cfg(test)]
mod tests {
    use super::*;

    fn table(widths: &[f32], rows: usize) -> Table {
        Table {
            col_widths: widths.to_vec(),
            header_rows: 1,
            header_col: false,
            rows: (0..rows).map(|_| widths.iter().map(|_| TableCell::empty()).collect()).collect(),
        }
    }

    #[test]
    fn default_widths_split_equally() {
        let t = table(&[100., 100., 100., 100.], 2);
        let plan = table_plan(&t);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].len(), 4);
        assert_eq!(plan[0][0], Slot::Cell { r: 0, c: 0, width: Width::Frac(0.25), header: true });
        assert_eq!(plan[1][3], Slot::Cell { r: 1, c: 3, width: Width::Frac(0.25), header: false });
    }

    #[test]
    fn explicit_widths_are_pixels_and_spans_add_up() {
        let mut t = table(&[80., 120., 60.], 2);
        t.rows[1][0].colspan = 2;
        t.rows[1][1] = TableCell::covered();
        let plan = table_plan(&t);
        assert_eq!(plan[0][1], Slot::Cell { r: 0, c: 1, width: Width::Px(120.), header: true });
        // The covered slot is skipped; the spanning cell is 80 + 120 wide.
        assert_eq!(plan[1].len(), 2);
        assert_eq!(plan[1][0], Slot::Cell { r: 1, c: 0, width: Width::Px(200.), header: false });
    }

    #[test]
    fn rowspan_leaves_a_spacer_in_the_rows_below() {
        let mut t = table(&[100., 100., 100.], 3);
        t.rows[0][1].rowspan = 2;
        t.rows[1][1] = TableCell::covered();
        let plan = table_plan(&t);
        assert_eq!(plan[1].len(), 3);
        assert_eq!(plan[1][1], Slot::Spacer(Width::Frac(1. / 3.)));
        assert_eq!(plan[2].len(), 3);
    }

    #[test]
    fn header_column() {
        let mut t = table(&[100., 100.], 2);
        t.header_rows = 0;
        t.header_col = true;
        let plan = table_plan(&t);
        assert!(matches!(plan[1][0], Slot::Cell { header: true, .. }));
        assert!(matches!(plan[1][1], Slot::Cell { header: false, .. }));
    }

    #[test]
    fn block_direction_from_attr_then_first_strong_letter() {
        let rtl = Block::text("مرحبا");
        assert_eq!(R::block_dir(&rtl), Dir::Rtl);
        assert_eq!(R::attr_dir(&rtl), Dir::Auto);
        let mut forced = Block::text("hello");
        forced.attrs = Some(serde_json::json!({ "dir": "rtl" }));
        assert_eq!(R::block_dir(&forced), Dir::Rtl);
        let mut ltr = Block::text("مرحبا");
        ltr.attrs = Some(serde_json::json!({ "dir": "ltr" }));
        assert_eq!(R::block_dir(&ltr), Dir::Ltr);
        // A quote takes its first child's direction; an empty block is LTR.
        let mut quote = Block::new(BlockKind::Quote, RichText::default());
        quote.children = vec![Block::text("123 שלום")];
        assert_eq!(R::block_dir(&quote), Dir::Rtl);
        assert_eq!(R::block_dir(&Block::text("")), Dir::Ltr);
    }
}
