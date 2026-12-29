// Ported from Quiet.md (fdl_core), MIT, (c) 2026 s1dashu. See NOTICE.
//! GUI-independent editing operations on a [`Document`].
//!
//! Positions are `(block id, utf-8 byte offset)`. Every mutation goes through
//! [`Core`], which keeps the selection valid and records undo snapshots.


use crate::model::*;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::ops::Range;
use std::time::Duration;
use web_time::Instant;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pos {
    pub block: BlockId,
    pub offset: usize,
}

impl Pos {
    pub fn new(block: BlockId, offset: usize) -> Self {
        Pos { block, offset }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
}

impl Selection {
    pub fn caret(p: Pos) -> Self {
        Selection { anchor: p, head: p }
    }
    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Seg {
    Child(usize),
    Cell(usize, usize, usize),
}

pub type Path = Vec<Seg>;

/// A selectable stop in document order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Unit {
    pub id: BlockId,
    /// Text-bearing (caret can move inside) vs. atomic (divider, image, ...).
    pub text: bool,
    /// Table this unit lives in, if any (selection never crosses this boundary).
    pub scope: Option<BlockId>,
}

// ------------------------------------------------------------------ tree access

pub fn find_path(blocks: &[Block], id: BlockId) -> Option<Path> {
    for (i, b) in blocks.iter().enumerate() {
        if b.id == id {
            return Some(vec![Seg::Child(i)]);
        }
        if let Some(mut p) = find_path(&b.children, id) {
            p.insert(0, Seg::Child(i));
            // Child paths are relative to `b`; re-root below.
            return Some(p);
        }
        if let BlockKind::Table(t) = &b.kind {
            for (r, row) in t.rows.iter().enumerate() {
                for (c, cell) in row.iter().enumerate() {
                    if let Some(mut p) = find_path(&cell.blocks, id) {
                        let first = match p[0] {
                            Seg::Child(k) => Seg::Cell(r, c, k),
                            s => s,
                        };
                        p[0] = first;
                        p.insert(0, Seg::Child(i));
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

/// Paths of every block (table cells included), for bulk lookups that would
/// otherwise call `find_path` once per block.
pub fn path_index(blocks: &[Block]) -> HashMap<BlockId, Path> {
    fn walk(blocks: &[Block], base: &[Seg], seg: &dyn Fn(usize) -> Seg, out: &mut HashMap<BlockId, Path>) {
        for (i, b) in blocks.iter().enumerate() {
            let mut p = base.to_vec();
            p.push(seg(i));
            walk(&b.children, &p, &Seg::Child, out);
            if let BlockKind::Table(t) = &b.kind {
                for (r, row) in t.rows.iter().enumerate() {
                    for (c, cell) in row.iter().enumerate() {
                        walk(&cell.blocks, &p, &move |k| Seg::Cell(r, c, k), out);
                    }
                }
            }
            out.entry(b.id).or_insert(p);
        }
    }
    let mut out = HashMap::default();
    walk(blocks, &[], &Seg::Child, &mut out);
    out
}

/// Whether a block is one of `ids` or nested inside one of them.
fn inside_of(paths: HashMap<BlockId, Path>, ids: &[BlockId]) -> impl Fn(BlockId) -> bool + use<> {
    let set: HashSet<Path> = ids.iter().filter_map(|id| paths.get(id)).cloned().collect();
    move |id| paths.get(&id).is_some_and(|p| (1..=p.len()).any(|n| set.contains(&p[..n])))
}

/// Every block by id (table cells included).
pub fn block_index(doc: &Document) -> HashMap<BlockId, &Block> {
    fn walk<'a>(blocks: &'a [Block], out: &mut HashMap<BlockId, &'a Block>) {
        for b in blocks {
            out.entry(b.id).or_insert(b);
            walk(&b.children, out);
            if let BlockKind::Table(t) = &b.kind {
                t.rows.iter().flatten().for_each(|c| walk(&c.blocks, out));
            }
        }
    }
    let mut out = HashMap::default();
    walk(&doc.blocks, &mut out);
    out
}

/// Position of every unit in document order.
pub fn unit_positions(units: &[Unit]) -> HashMap<BlockId, usize> {
    units.iter().enumerate().map(|(i, u)| (u.id, i)).collect()
}

// A path is interpreted as: first seg indexes the root list; each following
// seg indexes into the previous block's children (Child) or table cell (Cell).

pub fn block_at<'a>(blocks: &'a [Block], path: &[Seg]) -> Option<&'a Block> {
    let Seg::Child(i) = path[0] else { return None };
    let mut b = blocks.get(i)?;
    for seg in &path[1..] {
        b = match *seg {
            Seg::Child(k) => b.children.get(k)?,
            Seg::Cell(r, c, k) => match &b.kind {
                BlockKind::Table(t) => t.rows.get(r)?.get(c)?.blocks.get(k)?,
                _ => return None,
            },
        };
    }
    Some(b)
}

pub fn block_at_mut<'a>(blocks: &'a mut [Block], path: &[Seg]) -> Option<&'a mut Block> {
    let Seg::Child(i) = path[0] else { return None };
    let mut b = blocks.get_mut(i)?;
    for seg in &path[1..] {
        b = match *seg {
            Seg::Child(k) => b.children.get_mut(k)?,
            Seg::Cell(r, c, k) => match &mut b.kind {
                BlockKind::Table(t) => t.rows.get_mut(r)?.get_mut(c)?.blocks.get_mut(k)?,
                _ => return None,
            },
        };
    }
    Some(b)
}

/// The list containing the block at `path`, and its index in that list.
pub fn siblings_at<'a>(blocks: &'a [Block], path: &[Seg]) -> Option<(&'a [Block], usize)> {
    let (last, outer) = path.split_last()?;
    if outer.is_empty() {
        let Seg::Child(i) = *last else { return None };
        return Some((blocks, i));
    }
    let parent = block_at(blocks, outer)?;
    match (*last, &parent.kind) {
        (Seg::Child(k), _) => Some((&parent.children, k)),
        (Seg::Cell(r, c, k), BlockKind::Table(t)) => Some((&t.rows.get(r)?.get(c)?.blocks, k)),
        _ => None,
    }
}

/// `siblings_at` for writing.
pub fn container_mut<'a>(blocks: &'a mut Vec<Block>, path: &[Seg]) -> Option<(&'a mut Vec<Block>, usize)> {
    if path.len() == 1 {
        let Seg::Child(i) = path[0] else { return None };
        return Some((blocks, i));
    }
    let parent = block_at_mut(blocks, &path[..path.len() - 1])?;
    match *path.last().unwrap() {
        Seg::Child(k) => Some((&mut parent.children, k)),
        Seg::Cell(r, c, k) => match &mut parent.kind {
            BlockKind::Table(t) => Some((&mut t.rows.get_mut(r)?.get_mut(c)?.blocks, k)),
            _ => None,
        },
    }
}

pub fn parent_path(path: &[Seg]) -> Option<&[Seg]> {
    if path.len() > 1 { Some(&path[..path.len() - 1]) } else { None }
}

/// Maximum nesting of text blocks below one container.
pub const MAX_NEST_DEPTH: usize = 16;

/// Nesting depth of the block at `path` counted from its nearest container
/// (document root or table cell).
fn nest_depth(path: &[Seg]) -> usize {
    path.iter().rev().take_while(|s| matches!(s, Seg::Child(_))).count()
}

fn seg_index(s: Seg) -> usize {
    match s {
        Seg::Child(i) | Seg::Cell(_, _, i) => i,
    }
}

fn with_index(s: Seg, i: usize) -> Seg {
    match s {
        Seg::Child(_) => Seg::Child(i),
        Seg::Cell(r, c, _) => Seg::Cell(r, c, i),
    }
}

pub fn units(doc: &Document) -> Vec<Unit> {
    let mut out = vec![];
    fn walk(blocks: &[Block], scope: Option<BlockId>, out: &mut Vec<Unit>) {
        for b in blocks {
            if let BlockKind::Table(t) = &b.kind {
                t.rows.iter().flatten().for_each(|cell| walk(&cell.blocks, Some(b.id), out));
            } else {
                if !b.kind.is_container() {
                    out.push(Unit { id: b.id, text: b.kind.has_text(), scope });
                }
                walk(&b.children, scope, out);
            }
        }
    }
    walk(&doc.blocks, None, &mut out);
    out
}

pub fn prev_grapheme(s: &str, offset: usize) -> usize {
    s[..offset].grapheme_indices(true).next_back().map(|(i, _)| i).unwrap_or(0)
}

pub fn next_grapheme(s: &str, offset: usize) -> usize {
    s[offset..].graphemes(true).next().map(|g| offset + g.len()).unwrap_or(s.len())
}

pub fn prev_word(s: &str, offset: usize) -> usize {
    let mut last = 0;
    for (i, w) in s.split_word_bound_indices() {
        if i >= offset {
            break;
        }
        if !w.trim().is_empty() {
            last = i;
        }
    }
    last
}

pub fn next_word(s: &str, offset: usize) -> usize {
    for (i, w) in s.split_word_bound_indices() {
        let end = i + w.len();
        if end > offset && !w.trim().is_empty() {
            return end;
        }
    }
    s.len()
}


pub fn word_at(s: &str, offset: usize) -> Range<usize> {
    for (i, w) in s.split_word_bound_indices() {
        if offset >= i && offset < i + w.len() {
            return i..i + w.len();
        }
    }
    offset..offset
}

// ------------------------------------------------------------------ core

#[derive(Clone)]
struct Snapshot {
    doc: Document,
    sel: Selection,
    /// Rough heap size of `doc`, for the undo budget.
    bytes: usize,
}

fn doc_bytes(doc: &Document) -> usize {
    let mut n = 0;
    doc.for_each_block(|b| n += std::mem::size_of::<Block>() + b.text.text.len() + b.text.runs.len() * std::mem::size_of::<Run>());
    n
}

/// The undo history keeps at most this many steps …
const UNDO_STEPS: usize = 500;
/// … and roughly this much memory (every step is a whole document), but
/// never fewer than `UNDO_MIN_STEPS` steps however long the document.
const UNDO_BYTES: usize = 256 << 20;
const UNDO_MIN_STEPS: usize = 20;

impl Snapshot {
    fn new(doc: Document, sel: Selection) -> Self {
        let bytes = doc_bytes(&doc);
        Snapshot { doc, sel, bytes }
    }
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Delete,
    /// Editing a maths atom's source.
    Math,
    Other,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockSel {
    pub anchor: BlockId,
    pub head: BlockId,
}

#[derive(Clone, Debug, PartialEq)]
enum Stop {
    Cell(BlockId, usize, usize),
    Block(BlockId),
    Root,
}

/// Whether the block at `outer` is the one at `inner` or one of its ancestors.
fn covers(outer: &[Seg], inner: &[Seg]) -> bool {
    outer.len() <= inner.len() && inner.starts_with(outer)
}

#[derive(Clone)]
pub struct Core {
    pub doc: Document,
    pub sel: Selection,
    /// Set while whole blocks are selected (Esc, ⌘A, ⇧↑ at a block edge).
    pub block_sel: Option<BlockSel>,
    /// Set while table cells are selected (a cell drag, a row / column bar
    /// click). The caret stays collapsed in the anchor cell meanwhile.
    pub cell_sel: Option<super::table_ops::CellSel>,
    /// Marks to apply to the next typed text (set by ⌘B etc. on a caret).
    pub pending_marks: Option<Marks>,
    undo: std::collections::VecDeque<std::sync::Arc<Snapshot>>,
    redo: Vec<std::sync::Arc<Snapshot>>,
    last_edit: Option<(EditKind, Instant, BlockId)>,
    pub dirty: bool,
    /// Bumped by every change to the document.
    pub generation: u64,
    /// `find_path` memo. Entries are checked against the tree on use, so
    /// edits never need to invalidate it; a stale entry triggers a rebuild.
    paths: RefCell<HashMap<BlockId, Path>>,
    /// Memo hits since the last rebuild.
    path_hits: Cell<u32>,
    /// Misses since the last rebuild, and how many it takes to rebuild.
    path_misses: Cell<(u32, u32)>,
    /// A message for the view to toast.
    pub notice: Option<&'static str>,
}

impl Core {
    pub fn new(doc: Document) -> Self {
        let first = units(&doc).first().map(|u| u.id).unwrap_or(BlockId(0));
        Core {
            doc,
            sel: Selection::caret(Pos::new(first, 0)),
            block_sel: None,
            cell_sel: None,
            pending_marks: None,
            undo: Default::default(),
            redo: vec![],
            last_edit: None,
            dirty: false,
            generation: 0,
            paths: Default::default(),
            path_hits: Cell::new(u32::MAX),
            path_misses: Cell::new((0, 1)),
            notice: None,
        }
    }

    // ---- lookup

    pub fn text_of(&self, id: BlockId) -> Option<&RichText> {
        let p = self.path(id)?;
        // Atomic blocks (divider, image, ...) have no caret text.
        block_at(&self.doc.blocks, &p).filter(|b| b.kind.has_text()).map(|b| &b.text)
    }

    /// Path of block `id` (cf. `find_path`), answered from the memo when
    /// its entry still points at the block.
    pub fn path(&self, id: BlockId) -> Option<Path> {
        let hit = self.paths.borrow().get(&id).filter(|p| block_at(&self.doc.blocks, p).is_some_and(|b| b.id == id)).cloned();
        if hit.is_some() {
            self.path_hits.set(self.path_hits.get().saturating_add(1));
            return hit;
        }
        // A rebuild costs many searches. When the last one went stale before
        // it paid off (a loop restructuring the tree at every step), search
        // directly for a while, backing off further each time.
        let (misses, need) = self.path_misses.get();
        if misses + 1 < need {
            self.path_misses.set((misses + 1, need));
            return find_path(&self.doc.blocks, id);
        }
        let need = if self.path_hits.get() < 64 { (need * 2).min(1 << 16) } else { 1 };
        self.path_misses.set((0, need));
        *self.paths.borrow_mut() = path_index(&self.doc.blocks);
        self.path_hits.set(0);
        self.paths.borrow().get(&id).cloned()
    }

    pub fn text_mut(&mut self, id: BlockId) -> Option<&mut RichText> {
        let p = self.path(id)?;
        block_at_mut(&mut self.doc.blocks, &p).filter(|b| b.kind.has_text()).map(|b| &mut b.text)
    }

    pub fn block(&self, id: BlockId) -> Option<&Block> {
        let p = self.path(id)?;
        block_at(&self.doc.blocks, &p)
    }

    pub fn block_mut(&mut self, id: BlockId) -> Option<&mut Block> {
        self.generation += 1;
        let p = self.path(id)?;
        block_at_mut(&mut self.doc.blocks, &p)
    }

    pub fn parent_of(&self, id: BlockId) -> Option<&Block> {
        let p = self.path(id)?;
        let pp = parent_path(&p)?;
        block_at(&self.doc.blocks, pp)
    }

    pub fn is_in_table(&self, id: BlockId) -> bool {
        self.path(id).is_some_and(|p| p.iter().any(|s| matches!(s, Seg::Cell(..))))
    }

    pub fn units(&self) -> Vec<Unit> {
        units(&self.doc)
    }

    fn unit_index(&self, units: &[Unit], id: BlockId) -> Option<usize> {
        units.iter().position(|u| u.id == id)
    }

    pub fn len_of(&self, id: BlockId) -> usize {
        self.text_of(id).map(|t| t.len()).unwrap_or(0)
    }

    /// (start, end) of the selection in document order.
    pub fn ordered(&self) -> (Pos, Pos) {
        let s = self.sel;
        if s.anchor.block == s.head.block {
            if s.anchor.offset <= s.head.offset { (s.anchor, s.head) } else { (s.head, s.anchor) }
        } else {
            self.ordered_in(&self.units())
        }
    }

    /// `ordered` with the units already at hand.
    pub fn ordered_in(&self, us: &[Unit]) -> (Pos, Pos) {
        let s = self.sel;
        if s.anchor.block == s.head.block {
            return self.ordered();
        }
        let a = self.unit_index(us, s.anchor.block).unwrap_or(0);
        let h = self.unit_index(us, s.head.block).unwrap_or(0);
        if a <= h { (s.anchor, s.head) } else { (s.head, s.anchor) }
    }

    /// Selected byte range inside block `id`, if the selection touches it.
    pub fn range_in(&self, id: BlockId, units: &[Unit]) -> Option<Range<usize>> {
        let (s, e) = self.ordered_in(units);
        if s.block == e.block {
            return (s.block == id).then_some(s.offset..e.offset);
        }
        let si = self.unit_index(units, s.block)?;
        let ei = self.unit_index(units, e.block)?;
        let i = self.unit_index(units, id)?;
        if i < si || i > ei {
            return None;
        }
        let len = self.len_of(id);
        let a = if i == si { s.offset } else { 0 };
        let b = if i == ei { e.offset } else { len };
        Some(a..b)
    }

    /// Atomic blocks fully covered by the selection (rendered as selected).
    pub fn atomic_selected(&self, id: BlockId, units: &[Unit]) -> bool {
        let (s, e) = self.ordered_in(units);
        if s.block == id && e.block == id {
            return true;
        }
        let (Some(si), Some(ei), Some(i)) =
            (self.unit_index(units, s.block), self.unit_index(units, e.block), self.unit_index(units, id))
        else {
            return false;
        };
        si != ei && i >= si && i <= ei
    }

    pub fn selected_text(&self) -> String {
        let us = self.units();
        let (s, e) = self.ordered_in(&us);
        let si = self.unit_index(&us, s.block).unwrap_or(0);
        let ei = self.unit_index(&us, e.block).unwrap_or(0);
        let index = block_index(&self.doc);
        let mut out = String::new();
        for u in us[si..=ei.max(si)].iter().filter(|u| u.text) {
            let Some(t) = index.get(&u.id).map(|b| &b.text) else { continue };
            let a = if u.id == s.block { s.offset } else { 0 };
            let b = if u.id == e.block { e.offset } else { t.len() };
            if !out.is_empty() {
                out.push('\n');
            }
            // Maths as their LaTeX source: copied text keeps them.
            out.push_str(&t.slice(a.min(b)..b).plain_text());
        }
        out
    }

    // ---- undo

    /// Record a snapshot before mutating. Consecutive typing in the same block
    /// coalesces into one undo step while each keystroke follows the previous
    /// one within 700 ms (the window slides).
    pub fn checkpoint(&mut self, kind: EditKind) {
        self.generation += 1;
        let now = Instant::now();
        let block = self.sel.head.block;
        let coalesce = matches!(
            self.last_edit,
            Some((k, t, b)) if k == kind && kind != EditKind::Other && b == block
                && (kind == EditKind::Math || now.duration_since(t) < Duration::from_millis(700))
        );
        if !coalesce {
            self.push_undo(Snapshot::new(self.doc.clone(), self.sel));
        }
        self.last_edit = Some((kind, now, block));
        self.redo.clear();
        self.dirty = true;
    }


    pub fn break_coalescing(&mut self) {
        self.last_edit = None;
    }

    fn push_undo(&mut self, s: Snapshot) {
        self.undo.push_back(std::sync::Arc::new(s));
        let mut total: usize = self.undo.iter().map(|s| s.bytes).sum();
        while self.undo.len() > UNDO_STEPS || (total > UNDO_BYTES && self.undo.len() > UNDO_MIN_STEPS) {
            let Some(old) = self.undo.pop_front() else { break };
            total -= old.bytes;
        }
    }


    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop_back() else { return false };
        self.generation += 1;
        let doc = s.doc.clone();
        self.redo.push(std::sync::Arc::new(Snapshot::new(std::mem::replace(&mut self.doc, doc), self.sel)));
        self.sel = s.sel;
        self.block_sel = None;
        self.cell_sel = None;
        self.last_edit = None;
        self.dirty = true;
        self.fix_selection();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        self.generation += 1;
        let doc = s.doc.clone();
        let back = Snapshot::new(std::mem::replace(&mut self.doc, doc), self.sel);
        self.push_undo(back);
        self.sel = s.sel;
        self.block_sel = None;
        self.cell_sel = None;
        self.last_edit = None;
        self.dirty = true;
        self.fix_selection();
        true
    }

    /// Clamp the selection to existing blocks / valid char boundaries.
    pub fn fix_selection(&mut self) {
        let us = self.units();
        let fix = |core: &Core, p: Pos| -> Pos {
            match core.text_of(p.block) {
                Some(t) => {
                    let mut o = p.offset.min(t.len());
                    while !t.text.is_char_boundary(o) {
                        o -= 1;
                    }
                    Pos::new(p.block, o)
                }
                None if us.iter().any(|u| u.id == p.block) => Pos::new(p.block, 0),
                None => Pos::new(us.first().map(|u| u.id).unwrap_or(BlockId(0)), 0),
            }
        };
        self.sel = Selection { anchor: fix(self, self.sel.anchor), head: fix(self, self.sel.head) };
    }

    // ---- primitive mutations (no checkpoint)

    fn ensure_non_empty(&mut self) {
        if self.doc.blocks.is_empty() {
            self.doc.blocks.push(Block::text(""));
        }
    }

    /// Remove a block; its children are lifted into its place.
    fn remove_lift(&mut self, id: BlockId) {
        let Some(p) = self.path(id) else { return };
        let Some((list, i)) = container_mut(&mut self.doc.blocks, &p) else { return };
        let b = list.remove(i);
        let kids = b.children;
        for (k, c) in kids.into_iter().enumerate() {
            list.insert(i + k, c);
        }
    }

    fn remove_subtree(&mut self, id: BlockId) -> Option<Block> {
        let p = self.path(id)?;
        let (list, i) = container_mut(&mut self.doc.blocks, &p)?;
        Some(list.remove(i))
    }

    pub fn insert_after(&mut self, id: BlockId, b: Block) {
        let Some(p) = self.path(id) else { return };
        if let Some((list, i)) = container_mut(&mut self.doc.blocks, &p) {
            list.insert(i + 1, b);
        }
    }

    /// `blocks` in order right after `id` .
    fn insert_all_after(&mut self, id: BlockId, blocks: Vec<Block>) {
        let mut anchor = id;
        for b in blocks {
            let next = b.id;
            self.insert_after(anchor, b);
            anchor = next;
        }
    }

    fn insert_before(&mut self, id: BlockId, b: Block) {
        let Some(p) = self.path(id) else { return };
        if let Some((list, i)) = container_mut(&mut self.doc.blocks, &p) {
            list.insert(i, b);
        }
    }

    /// Drop empty containers left behind after deletions/moves.
    fn normalize(&mut self) {
        fn walk(list: &mut Vec<Block>) {
            for b in list.iter_mut() {
                walk(&mut b.children);
                if let BlockKind::Table(t) = &mut b.kind {
                    for row in &mut t.rows {
                        for cell in row {
                            walk(&mut cell.blocks);
                            if cell.blocks.is_empty() && !cell.is_covered() {
                                cell.blocks.push(Block::text(""));
                            }
                        }
                    }
                }
            }
            list.retain(|b| !(matches!(b.kind, BlockKind::Quote) && b.children.is_empty()));
        }
        walk(&mut self.doc.blocks);
        self.ensure_non_empty();
    }

    /// Delete the current selection (if any). Returns the collapsed caret.
    fn delete_selection_inner(&mut self) -> Pos {
        let (s, e) = self.ordered();
        if s == e {
            return s;
        }
        if s.block == e.block {
            if let Some(t) = self.text_mut(s.block) {
                t.replace(s.offset..e.offset, &RichText::default());
            } else {
                // Atomic block selected on its own.
                return self.delete_atomic(s.block);
            }
            self.sel = Selection::caret(s);
            return s;
        }
        let us = self.units();
        let si = self.unit_index(&us, s.block).unwrap_or(0);
        let ei = self.unit_index(&us, e.block).unwrap_or(0);
        let start_unit = us[si];
        let end_unit = us[ei];
        // Tail of the end block survives and joins the start block.
        let tail = if end_unit.text {
            self.text_of(e.block).map(|t| t.slice(e.offset..t.len())).unwrap_or_default()
        } else {
            RichText::default()
        };
        let middle: Vec<BlockId> = us[si + 1..ei].iter().map(|u| u.id).collect();
        if start_unit.text {
            let tail = if self.is_code(s.block) { RichText::plain(tail.plain_text()) } else { tail };
            if let Some(t) = self.text_mut(s.block) {
                let len = t.len();
                t.replace(s.offset..len, &tail);
            }
            for id in middle.iter().rev() {
                self.remove_lift(*id);
            }
            // Children of the end block move under the start block when
            // it can hold them; otherwise they follow it.
            let kids = self.block_mut(e.block).map(|b| std::mem::take(&mut b.children)).unwrap_or_default();
            self.remove_lift(e.block);
            match self.block_mut(s.block) {
                Some(b) if b.kind.nests() => {
                    let mut kids = kids;
                    kids.append(&mut b.children);
                    b.children = kids;
                }
                _ => self.insert_all_after(s.block, kids),
            }
            self.normalize();
            self.sel = Selection::caret(s);
            s
        } else {
            // Selection starts on an atomic block: remove everything up to the end.
            for id in middle.iter().rev() {
                self.remove_lift(*id);
            }
            if end_unit.text {
                if let Some(t) = self.text_mut(e.block) {
                    t.replace(0..e.offset, &RichText::default());
                }
                self.remove_subtree(s.block);
                self.normalize();
                let p = Pos::new(e.block, 0);
                self.sel = Selection::caret(p);
                p
            } else {
                self.remove_subtree(e.block);
                self.delete_atomic(s.block)
            }
        }
    }

    /// Remove an atomic block, putting the caret on a neighbor (or a fresh paragraph).
    fn delete_atomic(&mut self, id: BlockId) -> Pos {
        let us = self.units();
        let i = self.unit_index(&us, id).unwrap_or(0);
        let p = self.path(id);
        let Some(p) = p else { return self.sel.head };
        let in_scope = us[i].scope;
        let next = us.get(i + 1).filter(|u| u.text && u.scope == in_scope).map(|u| u.id);
        let prev = us.get(i.wrapping_sub(1)).filter(|u| u.text && u.scope == in_scope).map(|u| u.id);
        let (list, k) = container_mut(&mut self.doc.blocks, &p).unwrap();
        let pos = if let Some(n) = next.or(prev) {
            list.remove(k);
            if Some(n) == next { Pos::new(n, 0) } else { Pos::new(n, self.len_of(n)) }
        } else {
            let nb = Block::text("");
            let nid = nb.id;
            list[k] = nb;
            Pos::new(nid, 0)
        };
        self.normalize();
        self.sel = Selection::caret(pos);
        pos
    }

    // ---- public editing commands

    pub fn delete_selection(&mut self) {
        if !self.sel.is_collapsed() {
            self.checkpoint(EditKind::Other);
            self.delete_selection_inner();
        }
    }

    /// Insert text at the selection. `\n` in a text block is a soft break.
    pub fn insert_text(&mut self, s: &str) {
        let s = &s.replace(ATOM, "");
        self.checkpoint(EditKind::Typing);
        let mut p = self.delete_selection_inner();
        if self.text_of(p.block).is_none() {
            // Caret on an atomic block: typing goes into a new paragraph below.
            let b = Block::text("");
            let id = b.id;
            self.insert_after(p.block, b);
            p = Pos::new(id, 0);
        }
        let marks = match self.pending_marks.take() {
            Some(m) => m,
            None => self.text_of(p.block).map(|t| t.marks_at(p.offset)).unwrap_or_default(),
        };
        let marks = if self.is_code(p.block) { Marks::default() } else { marks };
        if let Some(t) = self.text_mut(p.block) {
            t.insert_plain(p.offset, s, marks);
        }
        self.sel = Selection::caret(Pos::new(p.block, p.offset + s.len()));
    }

    /// Replace `range` in the caret block (IME / input handler path).
    pub fn replace_in_block(&mut self, id: BlockId, range: Range<usize>, s: &str) {
        let s = &s.replace(ATOM, "");
        self.checkpoint(EditKind::Typing);
        let marks = self.text_of(id).map(|t| t.marks_at(range.start)).unwrap_or_default();
        let marks = self.pending_marks.take().unwrap_or(marks);
        let marks = if self.is_code(id) { Marks::default() } else { marks };
        if let Some(t) = self.text_mut(id) {
            let mut ins = RichText::default();
            ins.push(s, marks);
            t.replace(range.start..range.end.min(t.len()), &ins);
        }
        self.sel = Selection::caret(Pos::new(id, range.start + s.len()));
    }

    /// Insert inline maths at the caret; returns its position.
    pub fn insert_math(&mut self, src: &str) -> Option<Pos> {
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        let p = self.delete_selection_inner();
        if self.is_code(p.block) || self.text_of(p.block).is_none() {
            return None;
        }
        let marks = Marks { inline: Some(InlineKind::Math(src.to_string())), ..Marks::default() };
        let mut ins = RichText::default();
        ins.push(ATOM, marks);
        self.text_mut(p.block)?.replace(p.offset..p.offset, &ins);
        self.sel = Selection::caret(Pos::new(p.block, p.offset + ATOM.len()));
        Some(p)
    }

    /// The inline atom at `p`.
    pub fn object_at(&self, p: Pos) -> Option<&InlineKind> {
        let t = self.text_of(p.block)?;
        let (_, m) = t.spans().find(|(r, _)| r.start <= p.offset && p.offset < r.end)?;
        m.inline.as_ref()
    }

    /// The LaTeX source of the maths atom at `p`.
    pub fn math_source(&self, p: Pos) -> Option<&str> {
        match self.object_at(p)? {
            InlineKind::Math(src) => Some(src),
            _ => None,
        }
    }

    /// Replace the source of the maths atom at `p`; live edits coalesce into
    /// one undo step.
    pub fn set_math_source(&mut self, p: Pos, src: &str) {
        if self.math_source(p).is_none_or(|old| old == src) {
            return;
        }
        let keep = self.sel;
        self.sel = Selection::caret(p);
        self.checkpoint(EditKind::Math);
        self.sel = keep;
        let atom = Marks { inline: Some(InlineKind::Math(src.to_string())), ..Marks::default() };
        if let Some(t) = self.text_mut(p.block) {
            t.update_marks(p.offset..p.offset + ATOM.len(), |m| *m = atom.clone());
        }
    }

    pub fn is_code(&self, id: BlockId) -> bool {
        self.block(id).is_some_and(|b| b.kind.is_literal())
    }

    pub fn kind_of(&self, id: BlockId) -> Option<&BlockKind> {
        self.block(id).map(|b| &b.kind)
    }

    /// Enter.
    pub fn enter(&mut self) {
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        let p = self.delete_selection_inner();
        let Some(block) = self.block(p.block).cloned().filter(|b| b.kind.has_text()) else {
            // Atomic: add a paragraph after it.
            let b = Block::text("");
            let id = b.id;
            self.insert_after(p.block, b);
            self.sel = Selection::caret(Pos::new(id, 0));
            return;
        };
        if block.kind.is_literal() {
            // The new line keeps the current line's indentation.
            let before = &block.text.text[..p.offset];
            let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
            let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let ins = format!("\n{indent}");
            self.text_mut(p.block).unwrap().insert_plain(p.offset, &ins, Marks::default());
            self.sel = Selection::caret(Pos::new(p.block, p.offset + ins.len()));
            return;
        }
        let empty = block.text.is_empty();
        // Empty list item: outdent if nested, otherwise turn into text.
        if empty && block.kind.is_list() {
            if self.parent_is_text_block(p.block) {
                self.outdent_one(p.block);
            } else {
                self.turn_one(p.block, BlockKind::Text);
            }
            self.sel = Selection::caret(Pos::new(p.block, 0));
            return;
        }
        // Empty last paragraph inside a quote exits the container.
        if empty && matches!(block.kind, BlockKind::Text) && block.children.is_empty() {
            if let Some(parent) = self.parent_of(p.block).cloned() {
                if matches!(parent.kind, BlockKind::Quote) && parent.children.last().map(|c| c.id) == Some(p.block) && parent.children.len() > 1 {
                    let b = self.remove_subtree(p.block).unwrap();
                    self.insert_after(parent.id, b);
                    self.sel = Selection::caret(Pos::new(p.block, 0));
                    return;
                }
            }
            if self.parent_is_text_block(p.block) {
                self.outdent_one(p.block);
                self.sel = Selection::caret(Pos::new(p.block, 0));
                return;
            }
        }
        let new_kind = match &block.kind {
            BlockKind::Heading { .. } => BlockKind::Text,
            k => k.clone().reset_for_split(),
        };
        if p.offset == 0 && !empty {
            // Caret at start: push an empty block of the same kind above.
            let mut nb = Block::new(new_kind, RichText::default());
            nb.attrs = split_attrs(&block, &nb.kind);
            self.insert_before(p.block, nb);
            self.sel = Selection::caret(Pos::new(p.block, 0));
            return;
        }
        let tail = self.text_mut(p.block).unwrap().split_off(p.offset);
        let kind = if tail.is_empty() { new_kind } else { block.kind.clone().reset_for_split() };
        let mut nb = Block::new(kind, tail);
        nb.attrs = split_attrs(&block, &nb.kind);
        let nid = nb.id;
        if block.children.is_empty() {
            self.insert_after(p.block, nb);
        } else {
            // New item becomes the first child, like an outliner.
            self.block_mut(p.block).unwrap().children.insert(0, nb);
        }
        self.sel = Selection::caret(Pos::new(nid, 0));
    }

    fn parent_is_text_block(&self, id: BlockId) -> bool {
        self.parent_of(id).is_some_and(|p| p.kind.has_text())
    }

    /// Backspace.
    pub fn backspace(&mut self) {
        if !self.sel.is_collapsed() {
            self.checkpoint(EditKind::Delete);
            self.delete_selection_inner();
            return;
        }
        let p = self.sel.head;
        if p.offset > 0 {
            self.checkpoint(EditKind::Delete);
            let t = self.text_mut(p.block).unwrap();
            let start = prev_grapheme(&t.text, p.offset);
            t.replace(start..p.offset, &RichText::default());
            self.sel = Selection::caret(Pos::new(p.block, start));
            return;
        }
        let Some(block) = self.block(p.block).cloned().filter(|b| b.kind.has_text()) else {
            self.checkpoint(EditKind::Other);
            self.delete_atomic(p.block);
            return;
        };
        // Nothing to merge into: a plain paragraph opening the document stays.
        if matches!(block.kind, BlockKind::Text)
            && !self.parent_is_text_block(p.block)
            && !self.first_in_quote(p.block)
            && self.units().first().is_some_and(|u| u.id == p.block)
        {
            return;
        }
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        match block.kind {
            BlockKind::Text => {}
            _ if block.kind.is_literal() => {
                if block.text.is_empty() {
                    self.block_mut(p.block).unwrap().kind = BlockKind::Text;
                }
                return;
            }
            _ => {
                // Non-text block at offset 0 first degrades to a paragraph.
                self.turn_one(p.block, BlockKind::Text);
                return;
            }
        }
        // Indented paragraph: outdent.
        if self.parent_is_text_block(p.block) {
            self.outdent_one(p.block);
            return;
        }
        // First paragraph in a quote: lift it out.
        if self.first_in_quote(p.block) {
            let parent = self.parent_of(p.block).unwrap().id;
            let b = self.remove_subtree(p.block).unwrap();
            self.insert_before(parent, b);
            self.normalize();
            return;
        }
        self.merge_into_previous(p.block);
    }

    fn first_in_quote(&self, id: BlockId) -> bool {
        self.parent_of(id).is_some_and(|q| matches!(q.kind, BlockKind::Quote) && q.children.first().map(|c| c.id) == Some(id))
    }

    fn merge_into_previous(&mut self, id: BlockId) {
        let us = self.units();
        let Some(i) = self.unit_index(&us, id) else { return };
        if i == 0 {
            return;
        }
        let cur = us[i];
        let prev = us[i - 1];
        // Backspace never leaves a cell. An empty first line goes
        // when a paragraph follows it in the cell, which takes the caret.
        // Once the cell is empty the table gets selected, so holding
        // Backspace inside it ends up removing the table.
        if let Some((mut p, r, c)) = self.path(id).and_then(|p| match p.last() {
            Some(&Seg::Cell(r, c, 0)) => Some((p, r, c)),
            _ => None,
        }) {
            if self.len_of(id) == 0 && self.block(id).is_some_and(|b| b.children.is_empty() && matches!(b.kind, BlockKind::Text)) {
                let table = self.table_scope_at(&p);
                *p.last_mut().unwrap() = Seg::Cell(r, c, 1);
                match block_at(&self.doc.blocks, &p).map(|b| (b.id, b.kind.has_text())) {
                    Some((next, true)) => {
                        self.remove_subtree(id);
                        self.normalize();
                        self.sel = Selection::caret(Pos::new(next, 0));
                    }
                    Some(_) => {}
                    None => {
                        if let Some(t) = table {
                            self.select_block(t);
                        }
                    }
                }
            }
            return;
        }
        if prev.scope != cur.scope {
            // Previous unit is a cell of a table right before this block:
            // an empty paragraph disappears, then the table gets selected so
            // the next Backspace removes it.
            if let Some(t) = self.enclosing_table_in(prev.id, cur.scope) {
                if self.len_of(id) == 0 && self.block(id).is_some_and(|b| b.children.is_empty() && matches!(b.kind, BlockKind::Text)) {
                    self.remove_subtree(id);
                    self.normalize();
                    self.sel = Selection::caret(Pos::new(prev.id, self.len_of(prev.id)));
                } else {
                    self.sel = Selection::caret(Pos::new(id, 0));
                }
                self.select_block(t);
            }
            return;
        }
        if !prev.text {
            // Previous is atomic (divider, image...): an empty paragraph just
            // disappears, otherwise the atomic block is removed.
            if self.len_of(id) == 0 && self.block(id).is_some_and(|b| b.children.is_empty()) {
                self.remove_subtree(id);
                self.normalize();
                self.sel = Selection::caret(Pos::new(prev.id, 0));
            } else {
                self.remove_subtree(prev.id);
                self.normalize();
                self.sel = Selection::caret(Pos::new(id, 0));
            }
            return;
        }
        if self.is_code(prev.id) {
            // Don't merge text into code; just move the caret.
            self.sel = Selection::caret(Pos::new(prev.id, self.len_of(prev.id)));
            return;
        }
        let text = self.text_of(id).cloned().unwrap_or_default();
        let kids = self.block_mut(id).map(|b| std::mem::take(&mut b.children)).unwrap_or_default();
        let at = self.len_of(prev.id);
        self.text_mut(prev.id).unwrap().append(&text);
        self.remove_subtree(id);
        match self.block_mut(prev.id) {
            Some(pb) if pb.kind.nests() => pb.children.extend(kids),
            _ => self.insert_all_after(prev.id, kids),
        }
        self.normalize();
        self.sel = Selection::caret(Pos::new(prev.id, at));
    }

    /// Forward delete.
    pub fn delete_forward(&mut self) {
        if !self.sel.is_collapsed() {
            self.checkpoint(EditKind::Delete);
            self.delete_selection_inner();
            return;
        }
        let p = self.sel.head;
        let Some(len) = self.text_of(p.block).map(|t| t.len()) else {
            self.checkpoint(EditKind::Other);
            self.delete_atomic(p.block);
            return;
        };
        if p.offset < len {
            self.checkpoint(EditKind::Delete);
            let t = self.text_mut(p.block).unwrap();
            let end = next_grapheme(&t.text, p.offset);
            t.replace(p.offset..end, &RichText::default());
            return;
        }
        let us = self.units();
        let Some(i) = self.unit_index(&us, p.block) else { return };
        let Some(next) = us.get(i + 1).copied() else { return };
        if next.scope != us[i].scope {
            // A table follows: select it, so the next Delete removes it.
            if let Some(t) = self.enclosing_table_in(next.id, us[i].scope) {
                self.checkpoint(EditKind::Other);
                if len == 0
                    && self.block(p.block).is_some_and(|b| b.children.is_empty() && matches!(b.kind, BlockKind::Text))
                {
                    self.remove_subtree(p.block);
                    self.normalize();
                    self.sel = Selection::caret(Pos::new(next.id, 0));
                }
                self.select_block(t);
            }
            return;
        }
        // Nor does Delete pull the next cell in.
        if self.path(next.id).is_some_and(|q| matches!(q.last(), Some(Seg::Cell(_, _, 0)))) {
            return;
        }
        self.checkpoint(EditKind::Other);
        if !next.text {
            self.remove_subtree(next.id);
            self.normalize();
            self.sel = Selection::caret(p);
            return;
        }
        if self.is_code(next.id) || self.is_code(p.block) {
            return;
        }
        self.merge_into_previous(next.id);
        self.sel = Selection::caret(p);
    }

    /// Delete to start of the visual line is GUI-dependent; this deletes to block start.
    pub fn delete_to_start(&mut self) {
        let p = self.sel.head;
        if self.sel.is_collapsed() && p.offset > 0 {
            self.sel.anchor = Pos::new(p.block, 0);
        }
        self.backspace();
    }

    pub fn delete_word_back(&mut self) {
        let p = self.sel.head;
        if self.sel.is_collapsed() && p.offset > 0 {
            let t = &self.text_of(p.block).unwrap().text;
            self.sel.anchor = Pos::new(p.block, prev_word(t, p.offset));
        }
        self.backspace();
    }

    // ---- indentation

    /// Blocks touched by the selection that are "top-most" (no ancestor also selected).
    pub fn selected_blocks(&self) -> Vec<BlockId> {
        if self.block_sel.is_some() {
            return self.block_sel_ids();
        }
        if self.cell_sel.is_some() {
            return self.cell_blocks();
        }
        let us = self.units();
        let (s, e) = self.ordered_in(&us);
        let si = self.unit_index(&us, s.block).unwrap_or(0);
        let ei = self.unit_index(&us, e.block).unwrap_or(0);
        let ids: Vec<BlockId> = us[si..=ei].iter().map(|u| u.id).collect();
        self.topmost_in(&ids, &path_index(&self.doc.blocks))
    }

    pub fn indent(&mut self) {
        let ids = self.selected_blocks();
        if ids.is_empty() {
            return;
        }
        self.checkpoint(EditKind::Other);
        for id in ids {
            self.indent_one(id);
        }
    }

    /// Whether Tab would nest `id` under its previous sibling.
    pub fn can_indent(&self, id: BlockId) -> bool {
        let Some(p) = self.path(id) else { return false };
        let i = seg_index(*p.last().unwrap());
        if i == 0 {
            return false;
        }
        let mut prev_path = p.clone();
        *prev_path.last_mut().unwrap() = with_index(*p.last().unwrap(), i - 1);
        let Some(prev) = block_at(&self.doc.blocks, &prev_path) else { return false };
        let can_parent = prev.kind.nests();
        can_parent && nest_depth(&p) < MAX_NEST_DEPTH
    }

    /// Whether Shift+Tab would lift `id` out of its parent.
    pub fn can_outdent(&self, id: BlockId) -> bool {
        let Some(p) = self.path(id) else { return false };
        let Some(pp) = parent_path(&p) else { return false };
        let Some(parent) = block_at(&self.doc.blocks, pp) else { return false };
        parent.kind.has_text() && !matches!(p.last(), Some(Seg::Cell(..)))
    }

    fn indent_one(&mut self, id: BlockId) -> bool {
        let Some(p) = self.path(id) else { return false };
        let i = seg_index(*p.last().unwrap());
        if i == 0 {
            return false;
        }
        let mut prev_path = p.clone();
        *prev_path.last_mut().unwrap() = with_index(*p.last().unwrap(), i - 1);
        let Some(prev) = block_at(&self.doc.blocks, &prev_path) else { return false };
        if !prev.kind.nests() || nest_depth(&p) >= MAX_NEST_DEPTH {
            return false;
        }
        let b = self.remove_subtree(id).unwrap();
        let prev = block_at_mut(&mut self.doc.blocks, &prev_path).unwrap();
        prev.children.push(b);
        true
    }

    pub fn outdent(&mut self) {
        let ids = self.selected_blocks();
        if ids.is_empty() {
            return;
        }
        self.checkpoint(EditKind::Other);
        for id in ids.into_iter().rev() {
            self.outdent_one(id);
        }
    }

    /// Move a nested block after its parent; following siblings become its children.
    fn outdent_one(&mut self, id: BlockId) -> bool {
        let Some(p) = self.path(id) else { return false };
        let Some(pp) = parent_path(&p) else { return false };
        let Some(parent) = block_at(&self.doc.blocks, pp) else { return false };
        if !parent.kind.has_text() || matches!(p.last(), Some(Seg::Cell(..))) {
            return false;
        }
        let parent_id = parent.id;
        let i = seg_index(*p.last().unwrap());
        let pb = block_at_mut(&mut self.doc.blocks, pp).unwrap();
        let mut b = pb.children.remove(i);
        let following: Vec<Block> = pb.children.drain(i..).collect();
        // They stay below it: as its children, or after it when it can't hold any (code).
        let id = b.id;
        if b.kind.nests() {
            b.children.extend(following);
            self.insert_after(parent_id, b);
        } else {
            self.insert_after(parent_id, b);
            self.insert_all_after(id, following);
        }
        true
    }


    // ---- block kind changes

    pub fn turn_into(&mut self, ids: &[BlockId], kind: BlockKind) {
        if ids.is_empty() {
            return;
        }
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        if matches!(kind, BlockKind::Quote) {
            self.wrap_blocks(ids, kind);
        } else {
            for id in ids {
                self.turn_one(*id, kind.clone());
            }
        }
        self.normalize();
        self.fix_selection();
    }

    /// Keyboard turn-into toggles: when every target already has the kind,
    /// it goes back to plain text (or leaves the quote).
    pub fn toggle_turn_into(&mut self, ids: &[BlockId], kind: BlockKind) {
        let same = |k: &BlockKind| match (k, &kind) {
            (BlockKind::Heading { level: a, .. }, BlockKind::Heading { level: b, .. }) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        };
        let already = !ids.is_empty()
            && ids.iter().all(|id| match kind {
                BlockKind::Quote => self.parent_of(*id).is_some_and(|p| matches!(p.kind, BlockKind::Quote)),
                _ => self.kind_of(*id).is_some_and(same),
            });
        if !already {
            self.turn_into(ids, kind);
        } else if matches!(kind, BlockKind::Quote) {
            self.checkpoint(EditKind::Other);
            for id in ids {
                self.lift_out_of_container(*id);
            }
            self.normalize();
            self.fix_selection();
        } else {
            self.turn_into(ids, BlockKind::Text);
        }
    }


    /// Wrap runs of adjacent sibling blocks into one quote each.
    fn wrap_blocks(&mut self, ids: &[BlockId], kind: BlockKind) {
        // Blocks already inside a quote stay put.
        let ids: Vec<BlockId> = ids
            .iter()
            .copied()
            .filter(|id| !self.parent_of(*id).is_some_and(|p| matches!(p.kind, BlockKind::Quote)))
            .filter(|id| !self.kind_of(*id).is_some_and(|k| matches!(k, BlockKind::Quote | BlockKind::Table(_))))
            .collect();
        let mut groups: Vec<Vec<BlockId>> = vec![];
        let mut last: Option<Path> = None;
        for id in ids {
            let Some(p) = self.path(id) else { continue };
            let adjacent = last.as_ref().is_some_and(|l| {
                l.len() == p.len()
                    && l[..l.len() - 1] == p[..p.len() - 1]
                    && seg_index(*l.last().unwrap()) + 1 == seg_index(*p.last().unwrap())
            });
            if adjacent {
                groups.last_mut().unwrap().push(id);
            } else {
                groups.push(vec![id]);
            }
            last = Some(p);
        }
        for g in groups {
            let p = self.path(g[0]).unwrap();
            let (list, i) = container_mut(&mut self.doc.blocks, &p).unwrap();
            let inner: Vec<Block> = list.drain(i..i + g.len()).collect();
            list.insert(i, Block::new(kind.clone(), RichText::default()).with_children(inner));
        }
    }

    /// Move a block out of its quote, splitting the container when
    /// the block sits in the middle.
    fn lift_out_of_container(&mut self, id: BlockId) {
        let Some(parent) = self.parent_of(id).cloned() else { return };
        if !matches!(parent.kind, BlockKind::Quote) {
            return;
        }
        let i = parent.children.iter().position(|c| c.id == id).unwrap();
        let pp = self.path(parent.id).unwrap();
        let (list, k) = container_mut(&mut self.doc.blocks, &pp).unwrap();
        let mut before = list.remove(k);
        let kind = before.kind.clone();
        let mut after_kids = before.children.split_off(i);
        let me = after_kids.remove(0);
        let mut at = k;
        if !before.children.is_empty() {
            list.insert(at, before);
            at += 1;
        }
        list.insert(at, me);
        if !after_kids.is_empty() {
            let mut rest = Block::new(kind, RichText::default());
            rest.children = after_kids;
            list.insert(at + 1, rest);
        }
    }

    fn turn_one(&mut self, id: BlockId, kind: BlockKind) {
        // Turning a block inside a quote into plain text keeps it there.
        let Some(b) = self.block_mut(id) else { return };
        if !b.kind.has_text() {
            return;
        }
        if kind.is_literal() {
            b.text = RichText::plain(b.text.plain_text());
        }
        b.kind = kind;
        // Only list items can hold children: for any other kind they follow it.
        if !b.kind.nests() {
            let kids = std::mem::take(&mut b.children);
            self.insert_all_after(id, kids);
        }
    }

    /// Insert a new block after the caret block (or replace it when it's an
    /// empty paragraph), returning its id.
    pub fn insert_block(&mut self, b: Block) -> BlockId {
        self.checkpoint(EditKind::Other);
        let id = b.id;
        let at = self.sel.head.block;
        let replace = self.block(at).is_some_and(|x| matches!(x.kind, BlockKind::Text) && x.text.is_empty() && x.children.is_empty());
        if replace {
            let p = self.path(at).unwrap();
            let (list, i) = container_mut(&mut self.doc.blocks, &p).unwrap();
            list[i] = b;
        } else {
            self.insert_after(at, b);
        }
        id
    }

    /// Make sure something editable follows `id` (used after inserting atomic blocks).
    pub fn ensure_paragraph_after(&mut self, id: BlockId) -> BlockId {
        let us = self.units();
        let i = self.unit_index(&us, id);
        if let Some((i, n)) = i.and_then(|i| Some((i, us.get(i + 1)?))) {
            if n.text && n.scope == us[i].scope {
                return n.id;
            }
        }
        // For tables the next unit is a cell; check the block after the table instead.
        let b = Block::text("");
        let nid = b.id;
        self.insert_after(id, b);
        nid
    }


    pub fn delete_block(&mut self, id: BlockId) {
        self.checkpoint(EditKind::Other);
        let us = self.units();
        let i = self.unit_index(&us, id).unwrap_or(0);
        self.remove_subtree(id);
        self.normalize();
        let us2 = self.units();
        let target = us2.get(i.min(us2.len() - 1).max(1)).or(us2.last()).map(|u| u.id).unwrap_or(BlockId(0));
        self.sel = Selection::caret(Pos::new(target, 0));
    }


    // ---- marks

    /// The non-empty selected ranges of blocks that take marks.
    fn mark_targets(&self) -> Vec<(BlockId, Range<usize>)> {
        let us = self.units();
        us.iter()
            .filter(|u| u.text && !self.is_code(u.id))
            .filter_map(|u| self.range_in(u.id, &us).map(|r| (u.id, r)))
            .filter(|(_, r)| !r.is_empty())
            .collect()
    }

    /// The marks the next typed character gets while the selection is a caret.
    fn caret_marks(&self) -> Marks {
        let p = self.sel.head;
        self.pending_marks.clone().unwrap_or_else(|| self.text_of(p.block).map(|t| t.marks_at(p.offset)).unwrap_or_default())
    }

    /// Whether `get` holds for the caret's typing marks, or for every selected character.
    pub fn selection_has(&self, get: impl Fn(&Marks) -> bool) -> bool {
        if self.sel.is_collapsed() {
            return get(&self.caret_marks());
        }
        let targets = self.mark_targets();
        !targets.is_empty() && targets.iter().all(|(id, r)| self.text_of(*id).unwrap().all_marks(r.clone(), &get))
    }

    /// The value `get` returns for the caret's typing marks, or for the
    /// selection when it is the same everywhere (`None`: mixed).
    pub fn selection_value<T: PartialEq>(&self, get: impl Fn(&Marks) -> T) -> Option<T> {
        if self.sel.is_collapsed() {
            return Some(get(&self.caret_marks()));
        }
        let mut found: Option<T> = None;
        for (id, r) in self.mark_targets() {
            for (span, m) in self.text_of(id).unwrap().spans().filter(|(s, _)| s.start < r.end && s.end > r.start) {
                let _ = span;
                let v = get(m);
                match &found {
                    Some(f) if *f != v => return None,
                    _ => found = Some(v),
                }
            }
        }
        found
    }

    pub fn toggle_mark(&mut self, get: fn(&Marks) -> bool, set: fn(&mut Marks, bool)) {
        if self.sel.is_collapsed() {
            let mut m = self.caret_marks();
            let v = get(&m);
            set(&mut m, !v);
            self.pending_marks = Some(m);
            return;
        }
        let all = self.selection_has(get);
        self.apply_marks(|m| set(m, !all));
    }

    /// Apply a mark mutation to the selection (colours, links); on a caret it
    /// changes what the next typed text gets.
    pub fn apply_marks(&mut self, f: impl Fn(&mut Marks)) {
        if self.sel.is_collapsed() {
            let mut m = self.caret_marks();
            f(&mut m);
            self.pending_marks = Some(m);
            return;
        }
        let targets = self.mark_targets();
        if targets.is_empty() {
            return;
        }
        self.checkpoint(EditKind::Other);
        for (id, r) in targets {
            self.text_mut(id).unwrap().update_marks(r, &f);
        }
    }

    // ---- block selection 

    pub fn in_block_mode(&self) -> bool {
        self.block_sel.is_some()
    }

    pub fn clear_block_sel(&mut self) {
        self.block_sel = None;
    }

    /// Enter block-selection mode on a single block (Esc, handle click).
    pub fn select_block(&mut self, id: BlockId) {
        if self.block(id).is_none() {
            return;
        }
        self.block_sel = Some(BlockSel { anchor: id, head: id });
        self.cell_sel = None;
    }

    fn select_range(&mut self, anchor: BlockId, head: BlockId) {
        self.block_sel = Some(BlockSel { anchor, head });
        self.cell_sel = None;
    }

    /// Blocks in document order, table cells included.
    pub fn block_order(&self) -> Vec<BlockId> {
        let mut out = vec![];
        self.doc.for_each_block(|b| out.push(b.id));
        out
    }

    /// Nearest enclosing table, if any (block navigation stays inside it).
    /// Tab / Shift+Tab inside a table: caret to the end of the next / previous
    /// cell; Tab in the last cell appends a row. False outside tables.
    /// ↑/↓ out of a table cell: the stop in the cell above / below, same
    /// column, or the first stop past the table. `None` when `us[i]` is in no
    /// table or the step stays inside its cell; `Some(None)` when nothing
    /// follows the table.
    pub fn cell_vertical(&self, us: &[Unit], i: usize, down: bool) -> Option<Option<usize>> {
        let p = self.path(us[i].id)?;
        let ci = p.iter().rposition(|s| matches!(s, Seg::Cell(..)))?;
        let Seg::Cell(r, c, _) = p[ci] else { return None };
        let BlockKind::Table(t) = &block_at(&self.doc.blocks, &p[..ci])?.kind else { return None };
        // In this table, and in cell `rc` when one is given.
        let inside = |id: BlockId, rc: Option<(usize, usize)>| {
            self.path(id).is_some_and(|q| q.len() > ci && q[..ci] == p[..ci] && matches!(q[ci], Seg::Cell(qr, qc, _) if rc.is_none_or(|x| x == (qr, qc))))
        };
        let next = if down { Some(i + 1) } else { i.checked_sub(1) };
        if next.and_then(|n| us.get(n)).is_some_and(|u| inside(u.id, Some((r, c)))) {
            return None;
        }
        let tr = if down { Some(r + (t.rows[r][c].rowspan as usize).max(1)).filter(|&x| x < t.rows.len()) } else { r.checked_sub(1) };
        let mut order: Box<dyn Iterator<Item = usize>> = if down { Box::new(i + 1..us.len()) } else { Box::new((0..i).rev()) };
        Some(match tr {
            Some(tr) => {
                let to = t.origin(tr, c);
                order.find(|&k| inside(us[k].id, Some(to)))
            }
            None => order.find(|&k| !inside(us[k].id, None)),
        })
    }

    pub fn cell_step(&mut self, forward: bool) -> bool {
        let h = self.sel.head;
        let Some(p) = self.path(h.block) else { return false };
        let Some(i) = p.iter().rposition(|s| matches!(s, Seg::Cell(..))) else { return false };
        let Seg::Cell(r, c, _) = p[i] else { return false };
        let tpath = p[..i].to_vec();
        let Some(BlockKind::Table(t)) = block_at(&self.doc.blocks, &tpath).map(|b| &b.kind) else { return false };
        let cells: Vec<(usize, usize)> = t.cells().map(|(ri, ci, _)| (ri, ci)).collect();
        let Some(k) = cells.iter().position(|x| *x == (r, c)) else { return false };
        let target = if forward { cells.get(k + 1).copied() } else { k.checked_sub(1).map(|j| cells[j]) };
        let (tr, tc) = match target {
            Some(x) => x,
            None if forward => {
                self.checkpoint(EditKind::Other);
                let Some(Block { kind: BlockKind::Table(t), .. }) = block_at_mut(&mut self.doc.blocks, &tpath) else { return false };
                let n = t.rows.len();
                t.insert_row(n);
                (n, 0)
            }
            None => return true,
        };
        let Some(BlockKind::Table(t)) = block_at(&self.doc.blocks, &tpath).map(|b| &b.kind) else { return false };
        // The cell's last stop: its last block may be a container.
        let ids: Vec<BlockId> = t.rows[tr][tc].blocks.iter().map(|b| b.id).collect();
        let inside = inside_of(path_index(&self.doc.blocks), &ids);
        let Some(last) = units(&self.doc).into_iter().rev().find(|u| inside(u.id)).map(|u| u.id) else { return true };
        self.break_coalescing();
        self.sel = Selection::caret(Pos::new(last, self.len_of(last)));
        true
    }

    fn table_scope(&self, id: BlockId) -> Option<BlockId> {
        self.table_scope_at(&self.path(id)?)
    }

    fn table_scope_at(&self, p: &[Seg]) -> Option<BlockId> {
        let i = p.iter().rposition(|s| matches!(s, Seg::Cell(..)))?;
        block_at(&self.doc.blocks, &p[..i]).map(|b| b.id)
    }

    /// The table that holds `id` in its cells and itself sits in `scope`
    /// (the editing scope of a neighbouring block).
    fn enclosing_table_in(&self, id: BlockId, scope: Option<BlockId>) -> Option<BlockId> {
        let mut t = self.table_scope(id);
        while let Some(tid) = t {
            let outer = self.table_scope(tid);
            if outer == scope {
                return Some(tid);
            }
            t = outer;
        }
        None
    }

    /// `ids` without the blocks nested inside another of them.
    fn topmost_in(&self, ids: &[BlockId], paths: &HashMap<BlockId, Path>) -> Vec<BlockId> {
        let set: HashSet<&[Seg]> = ids.iter().filter_map(|id| paths.get(id)).map(|p| p.as_slice()).collect();
        ids.iter()
            .filter(|id| paths.get(id).is_some_and(|p| !(1..p.len()).any(|n| set.contains(&p[..n]))))
            .copied()
            .collect()
    }

    /// The selected blocks in document order, top-most only.
    pub fn block_sel_ids(&self) -> Vec<BlockId> {
        let Some(bs) = self.block_sel else { return vec![] };
        let all = self.block_order();
        let (Some(a), Some(h)) = (all.iter().position(|x| *x == bs.anchor), all.iter().position(|x| *x == bs.head)) else {
            return vec![];
        };
        self.topmost_in(&all[a.min(h)..=a.max(h)], &path_index(&self.doc.blocks))
    }

    /// ↑ / ↓ (and ⌃P / ⌃N) in block mode. `extend` is Shift.
    /// ↓ past the last block focuses the trailing empty line, adding one if
    /// needed (the only way out of a final code block or table).
    pub fn trailing_line(&mut self) -> BlockId {
        if let Some(last) = self.doc.blocks.last().filter(|l| matches!(l.kind, BlockKind::Text) && l.text.is_empty() && l.children.is_empty()) {
            return last.id;
        }
        self.checkpoint(EditKind::Other);
        let b = Block::text("");
        let id = b.id;
        self.doc.blocks.push(b);
        id
    }

    pub fn block_sel_move(&mut self, down: bool, extend: bool) {
        let Some(bs) = self.block_sel else { return };
        let scope = self.table_scope(bs.head);
        let paths = path_index(&self.doc.blocks);
        let vis: Vec<BlockId> = self
            .block_order()
            .into_iter()
            .filter(|id| paths.get(id).and_then(|p| self.table_scope_at(p)) == scope)
            .collect();
        let Some(i) = vis.iter().position(|x| *x == bs.head) else { return };
        // Moving collapses onto the edge of the current range first.
        let ids = self.block_sel_ids();
        let next = if down {
            // Skip descendants of the selection when stepping down.
            let last = if extend { bs.head } else { *ids.last().unwrap_or(&bs.head) };
            let lp = paths.get(&last).cloned().unwrap_or_default();
            let li = vis.iter().position(|x| *x == last).unwrap_or(i);
            vis[li + 1..].iter().copied().find(|id| paths.get(id).is_some_and(|p| extend || !covers(&lp, p)))
        } else {
            let first = if extend { bs.head } else { *ids.first().unwrap_or(&bs.head) };
            let fi = vis.iter().position(|x| *x == first).unwrap_or(i);
            fi.checked_sub(1).map(|k| vis[k])
        };
        match next {
            Some(n) if extend => self.select_range(bs.anchor, n),
            Some(n) => self.select_block(n),
            None if down && !extend && scope.is_none() => {
                let id = self.trailing_line();
                self.block_sel = None;
                self.sel = Selection::caret(Pos::new(id, 0));
            }
            None => {}
        }
    }

    /// ← selects the parent; → selects the first child.
    pub fn block_sel_horizontal(&mut self, right: bool) {
        let Some(bs) = self.block_sel else { return };
        let target = if right { self.block(bs.head).and_then(|b| b.children.first()).map(|c| c.id) } else { self.parent_of(bs.head).map(|p| p.id) };
        if let Some(t) = target {
            self.select_block(t);
        }
    }

    /// ⌘⇧↑ / ⌘⇧↓: select from the current top-level block (within the
    /// enclosing cell or quote) to the start / end.
    pub fn block_sel_to_edge(&mut self, down: bool) {
        let cur = self.block_sel.map(|b| b.head).unwrap_or(self.sel.head.block);
        let Some(p) = self.path(cur) else { return };
        // Container boundary: the deepest cell / quote ancestor.
        let mut base = 0;
        for n in (1..p.len()).rev() {
            if matches!(p[n], Seg::Cell(..)) {
                base = n;
                break;
            }
            let anc = block_at(&self.doc.blocks, &p[..n]).unwrap();
            if matches!(anc.kind, BlockKind::Quote) {
                base = n;
                break;
            }
        }
        let top = block_at(&self.doc.blocks, &p[..=base]).unwrap().id;
        let siblings: Vec<BlockId> = match parent_path(&p[..=base]) {
            None => self.doc.blocks.iter().map(|b| b.id).collect(),
            Some(pp) => {
                let parent = block_at(&self.doc.blocks, pp).unwrap();
                match (p[base], &parent.kind) {
                    (Seg::Cell(r, c, _), BlockKind::Table(t)) => t.rows[r][c].blocks.iter().map(|b| b.id).collect(),
                    _ => parent.children.iter().map(|b| b.id).collect(),
                }
            }
        };
        let edge = if down { *siblings.last().unwrap() } else { siblings[0] };
        self.select_range(top, edge);
    }

    /// Shift+↑ at the start of a block / Shift+↓ at its end: switch from a
    /// text selection to selecting blocks.
    pub fn extend_into_blocks(&mut self, down: bool) {
        let id = self.sel.head.block;
        self.select_block(id);
        self.block_sel_move(down, true);
    }

    /// Backspace / Delete in block mode.
    pub fn delete_selected_blocks(&mut self) {
        let ids = self.block_sel_ids();
        if ids.is_empty() {
            return;
        }
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        let us = self.units();
        let inside = inside_of(path_index(&self.doc.blocks), &ids);
        let first_unit = us.iter().position(|u| inside(u.id));
        let prev = first_unit.and_then(|i| us[..i].iter().rev().find(|u| !inside(u.id)));
        for id in ids.iter().rev() {
            self.remove_subtree(*id);
        }
        self.normalize();
        self.block_sel = None;
        match prev.copied() {
            Some(u) if u.text => self.sel = Selection::caret(Pos::new(u.id, self.len_of(u.id))),
            Some(u) => {
                self.sel = Selection::caret(Pos::new(u.id, 0));
                self.select_block(u.id);
            }
            None => {
                let first = self.doc.blocks[0].id;
                self.caret_to_start(first);
            }
        }
        self.fix_selection();
    }

    fn caret_to_start(&mut self, id: BlockId) {
        let us = self.units();
        let inside = inside_of(path_index(&self.doc.blocks), &[id]);
        let target = us.iter().find(|u| inside(u.id)).map(|u| u.id).unwrap_or(id);
        self.sel = Selection::caret(Pos::new(target, 0));
    }

    /// Enter in block mode: caret to the end of the last selected text block,
    /// or a new paragraph after the selection.
    pub fn enter_from_block_sel(&mut self) {
        let ids = self.block_sel_ids();
        let Some(last) = ids.last().copied() else { return };
        self.block_sel = None;
        let us = self.units();
        let inside = inside_of(path_index(&self.doc.blocks), &ids);
        let target = us.iter().rev().find(|u| u.text && inside(u.id));
        if let Some(u) = target {
            self.sel = Selection::caret(Pos::new(u.id, self.len_of(u.id)));
        } else {
            self.checkpoint(EditKind::Other);
            let b = Block::text("");
            let id = b.id;
            self.insert_after(last, b);
            self.sel = Selection::caret(Pos::new(id, 0));
        }
    }

    /// ⌘A: block text → enclosing cell / table → whole document.
    pub fn select_all(&mut self) {
        if self.block_sel.is_none() {
            let (s, e) = self.ordered();
            if s.block == e.block && self.text_of(s.block).is_some() {
                let len = self.len_of(s.block);
                if len > 0 && !(s.offset == 0 && e.offset == len) {
                    self.sel = Selection { anchor: Pos::new(s.block, 0), head: Pos::new(s.block, len) };
                    return;
                }
            }
        }
        let current: Vec<BlockId> = if self.block_sel.is_some() {
            self.block_sel_ids()
        } else {
            let (s, e) = self.ordered();
            if s.block == e.block {
                vec![s.block]
            } else {
                self.selected_blocks()
            }
        };
        let paths = path_index(&self.doc.blocks);
        let chains: Vec<Vec<Stop>> = current.iter().filter_map(|id| paths.get(id)).map(|p| self.stop_chain(p)).collect();
        let candidates: Vec<Stop> = match chains.first() {
            Some(c) => c.iter().filter(|s| chains.iter().all(|o| o.contains(s))).cloned().collect(),
            None => vec![Stop::Root],
        };
        for stop in candidates {
            let content = self.stop_content(&stop);
            if content != current && !content.is_empty() {
                self.select_range(content[0], *content.last().unwrap());
                return;
            }
        }
    }

    /// Select-all stops from the block at `path` outward: tables, table
    /// cells, then the document root. Quotes are passed through.
    fn stop_chain(&self, path: &[Seg]) -> Vec<Stop> {
        let mut out = vec![];
        for n in (1..=path.len()).rev() {
            let b = block_at(&self.doc.blocks, &path[..n]).unwrap();
            if matches!(b.kind, BlockKind::Table(_)) {
                out.push(Stop::Block(b.id));
            }
            if let (true, Seg::Cell(r, c, _)) = (n >= 2, path[n - 1]) {
                let t = block_at(&self.doc.blocks, &path[..n - 1]).unwrap().id;
                out.push(Stop::Cell(t, r, c));
            }
        }
        out.push(Stop::Root);
        out
    }

    fn stop_content(&self, s: &Stop) -> Vec<BlockId> {
        match *s {
            Stop::Root => self.doc.blocks.iter().map(|b| b.id).collect(),
            Stop::Block(id) => vec![id],
            Stop::Cell(t, r, c) => match self.block(t).map(|b| &b.kind) {
                Some(BlockKind::Table(tb)) => tb.rows[r][c].blocks.iter().map(|b| b.id).collect(),
                _ => vec![],
            },
        }
    }

    // ---- Markdown-style shortcuts 

    /// Blocks in which live Markdown conversion runs: text, headings and lists.
    fn markdown_enabled(&self, id: BlockId) -> bool {
        self.kind_of(id).is_some_and(|k| matches!(k, BlockKind::Text | BlockKind::Heading { .. } | BlockKind::Bullet | BlockKind::Ordered { .. }))
    }

    fn parent_kind_is(&self, id: BlockId, f: fn(&BlockKind) -> bool) -> bool {
        self.parent_of(id).is_some_and(|p| f(&p.kind))
    }

    /// Line-start trigger for `prefix` (text before the caret, trigger
    /// character included). `enter` is true when the trigger is Enter.
    fn block_trigger(&self, id: BlockId, prefix: &str, enter: bool) -> Option<BlockKind> {
        let cur = self.kind_of(id)?;
        let in_cell = self.is_in_table(id);
        let in_quote = self.parent_kind_is(id, |k| matches!(k, BlockKind::Quote));
        let code = |lang: &str| (!lang.contains(char::is_whitespace)).then_some(BlockKind::Code);
        if enter {
            return prefix.strip_prefix("```").and_then(code);
        }
        let body = prefix.strip_suffix(' ')?;
        match body {
            "-" | "*" | "+" => return Some(BlockKind::Bullet),
            ">" | "|" | "》" if !in_cell && !in_quote => return Some(BlockKind::Quote),
            _ => {}
        }
        if !body.is_empty() && body.len() <= 6 && body.bytes().all(|c| c == b'#') {
            let level = body.len() as u8;
            if matches!(cur, BlockKind::Heading { level: l } if *l == level) {
                return None;
            }
            return Some(BlockKind::Heading { level });
        }
        let num = body.strip_suffix('.').or_else(|| body.strip_suffix('。')).filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
        if let Some(num) = num {
            if matches!(cur, BlockKind::Heading { .. }) {
                return None;
            }
            return Some(BlockKind::Ordered { seq: num.parse().ok().filter(|n| *n != 1) });
        }
        if let Some(lang) = body.strip_prefix("```") {
            return code(lang);
        }
        None
    }

    /// Called right after a space was typed.
    pub fn markdown_block_shortcut(&mut self) -> bool {
        self.markdown_block_trigger(false)
    }

    /// Called on Enter before splitting ("```lang" + Enter makes a code block).
    pub fn markdown_enter_shortcut(&mut self) -> bool {
        self.markdown_divider() || self.markdown_block_trigger(true)
    }

    fn markdown_block_trigger(&mut self, enter: bool) -> bool {
        let p = self.sel.head;
        if !self.sel.is_collapsed() || !self.markdown_enabled(p.block) {
            return false;
        }
        let prefix = self.text_of(p.block).unwrap().text[..p.offset].to_string();
        let Some(kind) = self.block_trigger(p.block, &prefix, enter) else { return false };
        // The trigger character was its own undo step; the conversion is
        // another, so the first ⌘Z restores the literal prefix.
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        let t = self.text_mut(p.block).unwrap();
        t.replace(0..p.offset, &RichText::default());
        if matches!(kind, BlockKind::Quote) {
            self.wrap_blocks(&[p.block], kind);
        } else {
            self.turn_one(p.block, kind);
        }
        self.normalize();
        self.sel = Selection::caret(Pos::new(p.block, 0));
        true
    }

    /// `---` (on the third dash) and `***` (on space or Enter) at the start of
    /// a line become a divider; text after the caret moves below it.
    pub fn markdown_divider(&mut self) -> bool {
        let p = self.sel.head;
        if !self.sel.is_collapsed() || !self.markdown_enabled(p.block) || self.is_in_table(p.block) {
            return false;
        }
        let text = &self.text_of(p.block).unwrap().text;
        if !matches!(text[..p.offset].trim_end_matches(' '), "---" | "***") {
            return false;
        }
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        let tail = self.text_mut(p.block).unwrap().split_off(p.offset);
        let id = p.block;
        let path = self.path(id).unwrap();
        let (list, i) = container_mut(&mut self.doc.blocks, &path).unwrap();
        let old = std::mem::replace(&mut list[i], Block::new(BlockKind::Divider, RichText::default()));
        let nb = Block::new(BlockKind::Text, tail);
        let nid = nb.id;
        list.insert(i + 1, nb);
        list.splice(i + 2..i + 2, old.children);
        self.sel = Selection::caret(Pos::new(nid, 0));
        true
    }

    /// An address followed by a typed space becomes a link, see [`linked_address`].
    pub fn autolink(&mut self) -> bool {
        let p = self.sel.head;
        if !self.sel.is_collapsed() || !self.markdown_enabled(p.block) {
            return false;
        }
        let Some(t) = self.text_of(p.block) else { return false };
        let Some(before) = t.text[..p.offset].strip_suffix(' ') else { return false };
        let end = before.len();
        self.link_last_word(p.block, end)
    }

    /// As [`Self::autolink`], for an address that ends at the caret (Enter).
    pub fn autolink_at_caret(&mut self) -> bool {
        let p = self.sel.head;
        self.sel.is_collapsed() && self.markdown_enabled(p.block) && self.link_last_word(p.block, p.offset)
    }

    /// Link the word of `block` that ends at `end`, if it is an address.
    fn link_last_word(&mut self, block: BlockId, end: usize) -> bool {
        let Some(t) = self.text_of(block) else { return false };
        let before = &t.text[..end];
        // the end of the last white space char, which may take more than one byte (NBSP, U+2028)
        let start = before.char_indices().rfind(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
        self.link_addresses(block, start..end)
    }

    /// Link every address in `range` of `block`, as an undo step of its own.
    fn link_addresses(&mut self, block: BlockId, range: Range<usize>) -> bool {
        let Some(mut t) = self.text_of(block).cloned() else { return false };
        if !link_addresses_in(&mut t, range) {
            return false;
        }
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        *self.text_mut(block).unwrap() = t;
        true
    }

    /// Inline Markdown, run after each typed character: the closing delimiter
    /// turns `**x**`, `__x__`, `*x*`, `_x_`, `***x***`, `~~x~~`, `~x~`
    /// (underline) and `` `x` `` into marks, in a fixed priority order.
    pub fn markdown_inline_shortcut(&mut self) -> bool {
        let p = self.sel.head;
        if !self.sel.is_collapsed() || !self.markdown_enabled(p.block) {
            return false;
        }
        let Some(t) = self.text_of(p.block) else { return false };
        let before = &t.text[..p.offset];
        let after = &t.text[p.offset..];
        type Setter = fn(&mut Marks);
        // (delimiter, mark, needs whitespace/line boundary on both sides)
        let rules: [(&str, Setter, bool); 9] = [
            ("***", |m| { m.bold = true; m.italic = true }, false),
            ("___", |m| { m.bold = true; m.italic = true }, true),
            ("**", |m| m.bold = true, false),
            ("__", |m| m.bold = true, true),
            ("*", |m| m.italic = true, false),
            ("_", |m| m.italic = true, true),
            ("~~", |m| m.strike = true, false),
            ("~", |m| m.underline = true, true),
            ("`", |m| m.code = true, false),
        ];
        let boundary = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || "，。；：！？、）】》”’".contains(c));
        // `$x$` and `$$x$$` become an inline equation.
        for delim in ["$$", "$"] {
            if !before.ends_with(delim) || t.slice(0..p.offset).runs.last().is_some_and(|r| r.marks.code) {
                continue;
            }
            let inner_end = before.len() - delim.len();
            let Some(open) = before[..inner_end].rfind(delim) else { continue };
            let inner = &before[open + delim.len()..inner_end];
            // `$5` is money, not maths.
            let money = delim == "$" && inner.starts_with(|c: char| c.is_ascii_digit());
            if money || inner.trim().is_empty()
                || inner.starts_with('$')
                || inner.ends_with('$')
                || inner.contains(ATOM)
                || before[..open].ends_with('$')
                || !boundary(before[..open].chars().next_back())
                || !boundary(after.chars().next())
                || t.slice(open..p.offset).runs.iter().any(|r| r.marks.code || r.marks.inline.is_some())
            {
                continue;
            }
            let marks = Marks { inline: Some(InlineKind::Math(inner.to_string())), ..Marks::default() };
            self.checkpoint(EditKind::Other);
            self.break_coalescing();
            let mut ins = RichText::default();
            ins.push(ATOM, marks);
            let t = self.text_mut(p.block).unwrap();
            t.replace(open..p.offset, &ins);
            self.sel = Selection::caret(Pos::new(p.block, open + ATOM.len()));
            return true;
        }
        for (delim, set, bounded) in rules {
            if !before.ends_with(delim) {
                continue;
            }
            let inner_end = before.len() - delim.len();
            let Some(open) = before[..inner_end].rfind(delim) else { continue };
            let inner = &before[open + delim.len()..inner_end];
            let dc = delim.chars().next().unwrap();
            if inner.is_empty() || inner.starts_with(char::is_whitespace) || inner.starts_with(dc) || inner.ends_with(dc) {
                continue;
            }
            // The delimiter run must be exactly this long on both ends.
            if before[..open].ends_with(dc) {
                continue;
            }
            if bounded && !(boundary(before[..open].chars().next_back()) && boundary(after.chars().next())) {
                continue;
            }
            if dc != '`' && t.slice(open..inner_end).runs.iter().any(|r| r.marks.code) {
                continue;
            }
            let mut core_inner = t.slice(open + delim.len()..inner_end);
            if core_inner.runs.iter().all(|r| {
                let mut m = r.marks.clone();
                set(&mut m);
                m == r.marks
            }) {
                // Already formatted this way: leave the text alone.
                continue;
            }
            let len = core_inner.len();
            core_inner.update_marks(0..len, set);
            self.checkpoint(EditKind::Other);
            self.break_coalescing();
            let t = self.text_mut(p.block).unwrap();
            t.replace(open..p.offset, &core_inner);
            let end = open + len;
            self.sel = Selection::caret(Pos::new(p.block, end));
            // Typing after the converted span continues unformatted.
            let mut m = self.text_of(p.block).unwrap().marks_at(end);
            m.bold = false;
            m.italic = false;
            m.underline = false;
            m.strike = false;
            m.code = false;
            self.pending_marks = Some(m);
            return true;
        }
        false
    }

    // ---- paste

    /// Paste blocks at the caret. The first pasted paragraph joins the text
    /// before the caret and the text after the caret joins the last one.
    pub fn paste_blocks(&mut self, blocks: Vec<Block>) {
        if blocks.is_empty() {
            return;
        }
        // One table pasted into a table fills its cells.
        if self.paste_table_matrix(&blocks) {
            return;
        }
        self.checkpoint(EditKind::Other);
        self.break_coalescing();
        let p = self.delete_selection_inner();
        let mut blocks: Vec<Block> = blocks.iter().map(|b| b.fresh_ids()).collect();
        let is_plain = |b: &Block| matches!(b.kind, BlockKind::Text) && b.children.is_empty();
        if self.is_code(p.block) {
            // Flattened to plain lines, two spaces per nesting level.
            fn flat(blocks: &[Block], depth: usize, out: &mut Vec<String>) {
                for b in blocks {
                    if b.kind.has_text() {
                        for line in b.text.plain_text().split('\n') {
                            out.push(format!("{}{line}", "  ".repeat(depth)));
                        }
                    }
                    if let BlockKind::Table(t) = &b.kind {
                        for (_, _, c) in t.cells() {
                            flat(&c.blocks, depth, out);
                        }
                    }
                    let nested = b.kind.has_text() && !b.kind.is_container();
                    flat(&b.children, depth + nested as usize, out);
                }
            }
            let mut lines = vec![];
            flat(&blocks, 0, &mut lines);
            let text = lines.join("\n");
            let t = self.text_mut(p.block).unwrap();
            t.insert_plain(p.offset, &text, Marks::default());
            self.sel = Selection::caret(Pos::new(p.block, p.offset + text.len()));
            return;
        }
        if self.is_in_table(p.block) {
            let n = blocks.len();
            blocks.retain(|b| !matches!(b.kind, BlockKind::Table(_)));
            if blocks.len() < n {
                self.notice = Some("Tables can't be pasted here");
            }
            if blocks.is_empty() {
                return;
            }
        }
        let Some(cur) = self.block(p.block).cloned().filter(|b| b.kind.has_text()) else {
            // Caret on an atomic block: insert after it.
            let mut prev = p.block;
            let last = blocks.last().unwrap().id;
            for b in blocks {
                let id = b.id;
                self.insert_after(prev, b);
                prev = id;
            }
            self.normalize();
            self.caret_to_end_of(last);
            return;
        };
        let tail = self.text_mut(p.block).unwrap().split_off(p.offset);
        // First block merges into the head.
        let mut caret = Pos::new(p.block, p.offset);
        if is_plain(&blocks[0]) {
            let first = blocks.remove(0);
            let t = self.text_mut(p.block).unwrap();
            t.append(&first.text);
            caret = Pos::new(p.block, t.len());
        }
        let mut prev = p.block;
        let mut last_inserted = None;
        let head_empty = self.len_of(p.block) == 0;
        for b in blocks {
            let id = b.id;
            self.insert_after(prev, b);
            prev = id;
            last_inserted = Some(id);
        }
        if let Some(last) = last_inserted {
            let last_is_text = self.block(last).is_some_and(|b| b.kind.has_text() && !matches!(b.kind, BlockKind::Code { .. }));
            if last_is_text {
                let len = self.len_of(last);
                self.text_mut(last).unwrap().append(&tail);
                caret = Pos::new(last, len);
                // Pasting a non-text first block into an empty paragraph replaces it.
                if head_empty && matches!(cur.kind, BlockKind::Text) && cur.children.is_empty() {
                    self.remove_subtree(p.block);
                }
            } else {
                if !tail.is_empty() {
                    let nb = Block::new(cur.kind.clone().reset_for_split(), tail);
                    self.insert_after(last, nb);
                }
                if head_empty && matches!(cur.kind, BlockKind::Text) && cur.children.is_empty() {
                    self.remove_subtree(p.block);
                }
                self.normalize();
                self.caret_to_end_of(last);
                return;
            }
        } else {
            self.text_mut(p.block).unwrap().append(&tail);
        }
        self.normalize();
        self.sel = Selection::caret(caret);
    }

    /// Put the caret at the end of the last text unit inside block `id`
    /// (or on it when atomic).
    pub fn caret_to_end_of(&mut self, id: BlockId) {
        let us = units(&self.doc);
        let inside = inside_of(path_index(&self.doc.blocks), &[id]);
        let target = us.iter().rev().find(|u| u.id == id || inside(u.id)).map(|u| u.id).unwrap_or(id);
        let len = self.len_of(target);
        self.sel = Selection::caret(Pos::new(target, len));
    }

    /// Paste plain text: newlines create paragraphs (or stay literal in code).
    pub fn paste_text(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        if !s.contains('\n') || self.is_code(self.sel.head.block) {
            self.break_coalescing();
            self.insert_text(&s);
            self.break_coalescing();
            let p = self.sel.head;
            if self.markdown_enabled(p.block) {
                // `insert_text` can leave characters out, so the start is only as far back as the text goes.
                let start = p.offset.saturating_sub(s.len());
                if self.text_of(p.block).is_some_and(|t| t.text.is_char_boundary(start)) {
                    self.link_addresses(p.block, start..p.offset);
                }
            }
            return;
        }
        let blocks: Vec<Block> = s
            .split('\n')
            .map(|line| {
                let mut block = Block::text(line);
                let len = block.text.len();
                link_addresses_in(&mut block.text, 0..len);
                block
            })
            .collect();
        self.paste_blocks(blocks);
    }


    /// Selected content as blocks (for internal copy).
    pub fn selected_blocks_content(&self) -> Vec<Block> {
        let index = block_index(&self.doc);
        if self.block_sel.is_some() {
            return self.block_sel_ids().iter().filter_map(|id| index.get(id).map(|b| (*b).clone())).collect();
        }
        let us = self.units();
        let pos = unit_positions(&us);
        let (s, e) = self.ordered_in(&us);
        let mut out = vec![];
        if s.block == e.block {
            if let Some(t) = self.text_of(s.block) {
                out.push(Block::new(BlockKind::Text, t.slice(s.offset..e.offset)));
            } else if let Some(b) = self.block(s.block) {
                out.push(b.clone());
            }
            return out;
        }
        let (si, ei) = (pos.get(&s.block).copied().unwrap_or(0), pos.get(&e.block).copied().unwrap_or(0));
        // Selected part of a block's own text (cf. `range_in`).
        let range = |id: BlockId, len: usize| {
            let i = *pos.get(&id)?;
            (si..=ei).contains(&i).then_some((if i == si { s.offset } else { 0 })..(if i == ei { e.offset } else { len }))
        };
        for id in self.selected_blocks() {
            let Some(b) = index.get(&id) else { continue };
            let mut b = (*b).clone();
            if let Some(r) = range(id, b.text.len()) {
                b.text = b.text.slice(r);
            }
            // Trim children that fall after the selection end.
            prune_after(&mut b, e, &pos);
            out.push(b);
        }
        out
    }
}


/// Where in `word` there is an address (`http(s)://…`, `www.…`, `zinc://…`, `zotero://…`) without the
/// punctuation around it, and where it leads.
fn linked_address(word: &str) -> Option<(Range<usize>, String)> {
    let start = word.len() - word.trim_start_matches(|c: char| "([{<'\"“‘（".contains(c)).len();
    let word = &word[start..];
    let word = word.trim_end_matches(|c: char| ".,;:!?)]}'\"。，；：！？）】、".contains(c));
    let lower = word.to_ascii_lowercase();
    let rest = ["https://", "http://", "www.", "zinc://", "zotero://"].iter().find_map(|s| lower.strip_prefix(s))?;
    if rest.len() < 2 || !rest.contains(|c: char| c.is_alphanumeric()) {
        return None;
    }
    let href = if lower.starts_with("www.") { format!("https://{word}") } else { word.to_string() };
    Some((start..start + word.len(), href))
}

/// Link the addresses in `range`, except in code, objects and text that is a link already.
fn link_addresses_in(t: &mut RichText, range: Range<usize>) -> bool {
    let mut found = vec![];
    let mut start = range.start;
    for word in t.text[range].split_inclusive(char::is_whitespace) {
        if let Some((address, href)) = linked_address(word.trim_end_matches(char::is_whitespace)) {
            found.push((start + address.start..start + address.end, href));
        }
        start += word.len();
    }
    found.retain(|(r, _)| !t.slice(r.clone()).runs.iter().any(|r| r.marks.link.is_some() || r.marks.code || r.marks.inline.is_some()));
    for (r, href) in &found {
        t.update_marks(r.clone(), |m| {
            m.link = Some(href.clone());
            m.link_attrs = None;
        });
    }
    !found.is_empty()
}

fn prune_after(b: &mut Block, end: Pos, pos: &HashMap<BlockId, usize>) {
    let ei = pos.get(&end.block).copied().unwrap_or(usize::MAX);
    fn walk(list: &mut Vec<Block>, ei: usize, end: Pos, pos: &HashMap<BlockId, usize>) {
        list.retain(|c| pos.get(&c.id).is_none_or(|i| *i <= ei));
        for c in list.iter_mut() {
            if c.id == end.block {
                c.text = c.text.slice(0..end.offset.min(c.text.len()));
            }
            walk(&mut c.children, ei, end, pos);
        }
    }
    walk(&mut b.children, ei, end, pos);
}

/// Ordered list numbering: number for each Ordered block given its siblings.
pub fn ordered_number(siblings: &[Block], index: usize) -> u32 {
    let mut n = 0u32;
    let mut i = index as isize;
    // Walk back to the start of the run of ordered items.
    while i >= 0 {
        match siblings[i as usize].kind {
            BlockKind::Ordered { seq } => {
                if let Some(s) = seq {
                    return s.saturating_add(n);
                }
                n += 1;
            }
            _ => break,
        }
        i -= 1;
    }
    n
}


/// Marker text for an ordered item at nesting `depth` (1. → a. → i.).
pub fn ordered_marker(n: u32, depth: usize) -> String {
    match depth % 3 {
        0 => format!("{n}."),
        1 => format!("{}.", alpha(n)),
        _ => format!("{}.", roman(n)),
    }
}

fn alpha(mut n: u32) -> String {
    let mut s = vec![];
    while n > 0 {
        n -= 1;
        s.push((b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    s.iter().rev().collect()
}

fn roman(mut n: u32) -> String {
    const T: [(u32, &str); 13] = [
        (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"),
        (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
    ];
    let mut s = String::new();
    for (v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}


/// Attrs for the block made by splitting `from`: indent, alignment and
/// direction carry over; a heading's `id` must stay unique.
fn split_attrs(from: &Block, kind: &BlockKind) -> Option<Value> {
    let mut a = from.attrs.clone()?;
    if let Some(o) = a.as_object_mut() {
        o.remove("id");
        o.remove("list");
        if matches!(kind, BlockKind::Text) {
            o.remove("level");
        }
    }
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::testutil::{doc, dump, dump_text};

    fn id(c: &Core, n: usize) -> BlockId {
        c.units()[n].id
    }

    fn at(c: &mut Core, n: usize, offset: usize) {
        c.sel = Selection::caret(Pos::new(id(c, n), offset));
    }

    fn typed(c: &mut Core, s: &str) {
        for ch in s.chars() {
            c.insert_text(&ch.to_string());
            if ch == ' ' {
                c.markdown_block_shortcut();
            }
            if ch == '-' || ch == ' ' {
                c.markdown_divider();
            }
            c.markdown_inline_shortcut();
        }
    }

    #[test]
    fn enter_splits_and_backspace_merges() {
        let mut c = doc("p hello world");
        at(&mut c, 0, 5);
        c.enter();
        assert_eq!(dump(&c), "p hello\np  world\n");
        c.backspace();
        assert_eq!(dump(&c), "p hello world\n");
        assert_eq!(c.sel.head, Pos::new(id(&c, 0), 5));
    }

    #[test]
    fn backspace_at_document_start_is_a_noop() {
        let mut c = doc("p abc");
        at(&mut c, 0, 0);
        c.backspace();
        c.delete_to_start();
        assert_eq!(dump(&c), "p abc\n");
        assert!(!c.can_undo());
        // A formatted first block first becomes a paragraph.
        let mut c = doc("h1 a");
        at(&mut c, 0, 0);
        c.backspace();
        assert_eq!(dump(&c), "p a\n");
    }

    #[test]
    fn list_enter_on_empty_exits() {
        let mut c = doc("ul a");
        at(&mut c, 0, 1);
        c.enter();
        assert_eq!(dump(&c), "ul a\nul \n");
        c.enter();
        assert_eq!(dump(&c), "ul a\np \n");
    }

    #[test]
    fn enter_in_list_with_children_adds_first_child_and_heading_resets() {
        let mut c = doc("ul a\n  ul kid");
        at(&mut c, 0, 1);
        c.enter();
        assert_eq!(dump(&c), "ul a\n  ul \n  ul kid\n");
        let mut c = doc("h2 title");
        at(&mut c, 0, 5);
        c.enter();
        assert_eq!(dump(&c), "h2 title\np \n");
    }

    #[test]
    fn code_enter_keeps_indent_and_down_leaves_last_block() {
        let mut c = doc("code def f():\\n    x");
        let b = id(&c, 0);
        c.sel = Selection::caret(Pos::new(b, c.len_of(b)));
        c.enter();
        c.insert_text("y");
        assert_eq!(c.text_of(b).unwrap().text, "def f():\n    x\n    y");
        let t = c.trailing_line();
        assert_ne!(t, b);
        assert_eq!(c.trailing_line(), t);
        assert_eq!(dump(&c), "code def f():\\n    x\\n    y\np \n");
    }

    #[test]
    fn code_and_math_blocks_take_no_marks_or_atoms() {
        let mut c = doc("p a\ncode b");
        c.sel = Selection { anchor: Pos::new(id(&c, 0), 0), head: Pos::new(id(&c, 1), 1) };
        c.toggle_mark(|m| m.bold, |m, v| m.bold = v);
        assert_eq!(dump(&c), "p <b>a</b>\ncode b\n");
        at(&mut c, 1, 0);
        assert!(c.insert_math("x").is_none());
        c.turn_into(&[id(&c, 0)], BlockKind::Math);
        assert_eq!(dump(&c), "math a\ncode b\n");
    }

    #[test]
    fn backspace_stays_inside_table_cells() {
        let src = "p ab\ntable\n  | x | ;; y |";
        let mut c = doc(src);
        // Start of the first cell: nothing happens, however often.
        at(&mut c, 1, 0);
        c.backspace();
        c.backspace();
        assert_eq!(dump(&c), dump(&doc(src)));
        assert!(!c.in_block_mode());
        // An empty first line of a cell goes; the next one takes the caret.
        at(&mut c, 2, 0);
        c.backspace();
        assert_eq!(c.sel.head, Pos::new(id(&c, 2), 0));
        assert_eq!(dump(&c), "p ab\ntable\n  | x | y |\n");
        // Then it stays put too.
        c.backspace();
        assert_eq!(dump(&c), "p ab\ntable\n  | x | y |\n");
        assert!(!c.in_block_mode());
        // Delete at the end of a cell doesn't pull the next one in.
        at(&mut c, 1, 1);
        c.delete_forward();
        assert_eq!(dump(&c), "p ab\ntable\n  | x | y |\n");
    }

    #[test]
    fn backspace_in_empty_cell_selects_then_deletes_table() {
        let mut c = doc("p ab\ntable\n  | x |  |\np cd");
        at(&mut c, 2, 0);
        c.backspace();
        assert!(c.in_block_mode());
        assert!(dump(&c).contains("table"));
        c.delete_selected_blocks();
        assert_eq!(dump(&c), "p ab\np cd\n");
    }

    #[test]
    fn backspace_after_table_selects_then_deletes_it() {
        let mut c = doc("p ab\ntable\n  | x |  |\np ");
        let last = c.units().last().unwrap().id;
        c.sel = Selection::caret(Pos::new(last, 0));
        // The empty line goes, the table is selected.
        c.backspace();
        assert!(c.in_block_mode());
        assert_eq!(dump(&c), "p ab\ntable\n  | x |  |\n");
        c.delete_selected_blocks();
        assert_eq!(dump(&c), "p ab\n");
        assert_eq!(c.sel.head, Pos::new(id(&c, 0), 2));
        c.backspace();
        assert_eq!(dump(&c), "p a\n");
        // A non-empty line after the table stays; only the table is selected.
        let mut c = doc("table\n  | x |\np keep");
        at(&mut c, 1, 0);
        c.backspace();
        assert!(c.in_block_mode());
        c.delete_selected_blocks();
        assert_eq!(dump(&c), "p keep\n");
    }

    #[test]
    fn delete_before_table_selects_it() {
        let mut c = doc("p ab\ntable\n  | x |");
        at(&mut c, 0, 2);
        c.delete_forward();
        assert!(c.in_block_mode());
        c.delete_selected_blocks();
        assert_eq!(dump(&c), "p ab\n");
    }

    #[test]
    fn tab_steps_through_table_cells() {
        let mut c = doc("table\n  |  |  |\np ");
        at(&mut c, 0, 0);
        c.insert_text("a");
        assert!(c.cell_step(true));
        c.insert_text("b");
        assert!(c.cell_step(true));
        c.insert_text("c");
        assert!(c.cell_step(false));
        assert!(c.cell_step(false));
        c.insert_text("X");
        assert_eq!(dump(&c), "table\n  | aX | b |\n  | c |  |\np \n");
        let p = c.units().last().unwrap().id;
        c.sel = Selection::caret(Pos::new(p, 0));
        assert!(!c.cell_step(true));
    }

    #[test]
    fn up_down_keep_the_table_column() {
        let c = doc("p before\ntable\n  | A1 | B1 | C1 |\n  | A2 | B2 | C2 |\n  | A3 | B3 | C3 |\np after");
        let us = c.units();
        let pos = |name: &str| us.iter().position(|u| c.text_of(u.id).is_some_and(|t| t.text == name)).unwrap();
        let name = |k: Option<usize>| k.map(|k| c.text_of(us[k].id).unwrap().text.clone());
        assert_eq!(name(c.cell_vertical(&us, pos("B2"), false).unwrap()).as_deref(), Some("B1"));
        assert_eq!(name(c.cell_vertical(&us, pos("B2"), true).unwrap()).as_deref(), Some("B3"));
        assert_eq!(name(c.cell_vertical(&us, pos("C1"), false).unwrap()).as_deref(), Some("before"));
        assert_eq!(name(c.cell_vertical(&us, pos("A3"), true).unwrap()).as_deref(), Some("after"));
        assert_eq!(c.cell_vertical(&us, pos("before"), true), None);
        let c = doc("table\n  | a | b |");
        assert_eq!(c.cell_vertical(&c.units(), 0, true), Some(None));
        // A cell holding two paragraphs steps between them first.
        let c = doc("table\n  | x ;; y |\n  | z |");
        let us = c.units();
        assert_eq!(c.cell_vertical(&us, 0, true), None);
        assert_eq!(c.cell_vertical(&us, 1, true), Some(Some(2)));
        assert_eq!(c.cell_vertical(&us, 2, false), Some(Some(1)));
    }

    #[test]
    fn typed_url_becomes_link() {
        let mut c = doc("p ");
        at(&mut c, 0, 0);
        c.insert_text("见 www.a.com/x).");
        c.insert_text(" ");
        assert!(c.autolink());
        c.insert_text("https:// ");
        assert!(!c.autolink());
        assert_eq!(dump(&c), "p 见 <a>www.a.com/x</a>). https:// \n");
        assert_eq!(c.text_of(id(&c, 0)).unwrap().runs.iter().find_map(|r| r.marks.link.clone()).as_deref(), Some("https://www.a.com/x"));
    }

    #[test]
    fn pasted_addresses_become_links() {
        let links = |c: &Core| -> Vec<(String, String)> {
            c.doc.blocks.iter().flat_map(|b| b.text.spans().filter_map(|(r, m)| Some((b.text.text[r].to_string(), m.link.clone()?)))).collect()
        };
        let item = "zinc://select/library/items/ABCD1234";
        let own = |s: &str| (s.to_string(), s.to_string());
        let mut c = doc("p see ");
        at(&mut c, 0, 4);
        c.paste_text(item);
        assert_eq!(links(&c), [own(item)]);
        // The link and the paste are two steps, so that the text can stay plain.
        c.undo();
        assert_eq!((links(&c).len(), dump(&c)), (0, format!("p see {item}\n")));

        let mut c = doc("p ");
        at(&mut c, 0, 0);
        c.paste_text("é (www.a.com/x), and zotero://select/library/items/ABCD1234.");
        assert_eq!(links(&c), [("www.a.com/x".into(), "https://www.a.com/x".into()), own("zotero://select/library/items/ABCD1234")]);

        let mut c = doc("p ");
        at(&mut c, 0, 0);
        c.paste_text("https://a.example/1\nno link\nzinc:// javascript://x\nhttps://a.example/2");
        assert_eq!(links(&c), [own("https://a.example/1"), own("https://a.example/2")]);

        let mut c = doc("p https://a.example");
        let b = id(&c, 0);
        c.sel = Selection::caret(Pos::new(b, 17));
        assert!(c.autolink_at_caret() && !c.autolink_at_caret());
        assert_eq!(links(&c), [own("https://a.example")]);
    }

    #[test]
    fn typing_does_not_extend_links_code_annotations_or_atoms() {
        let ann = Annotation { kind: AnnotationKind::Highlight, id: 1, attrs: std::sync::Arc::new(serde_json::json!({ "annotation": {} })), marks: None };
        let mut c = doc("p ab");
        let b = id(&c, 0);
        let mut t = RichText::default();
        t.push("a", Marks { link: Some("u".into()), ..Marks::default() });
        t.push("b", Marks { code: true, ..Marks::default() });
        t.push("c", Marks { annotation: Some(ann.clone()), ..Marks::default() });
        t.push(ATOM, Marks { inline: Some(InlineKind::Math("x".into())), ..Marks::default() });
        c.block_mut(b).unwrap().text = t;
        for off in [1, 2, 3, 6] {
            c.sel = Selection::caret(Pos::new(b, off));
            c.pending_marks = None;
            c.insert_text("z");
            let t = c.text_of(b).unwrap();
            let m = t.marks_at(off + 1);
            assert!(m.link.is_none() && !m.code && m.annotation.is_none() && m.inline.is_none(), "offset {off}: {m:?}");
            c.undo();
        }
        // Strictly inside an annotation or a link, typing continues it.
        c.sel = Selection::caret(Pos::new(b, 3));
        c.block_mut(b).unwrap().text.replace(3..3, &RichText::plain("q"));
        assert_eq!(c.text_of(b).unwrap().marks_at(2).link.as_deref(), None);
    }

    /// Found by the differential fuzzer: a URL after a multi-byte white space char (NBSP, U+2028) panicked on a byte offset.
    #[test]
    fn autolink_after_a_multibyte_space() {
        for sep in ['\u{a0}', '\u{2028}', '\u{3000}', ' '] {
            let mut c = doc(&format!("p see{sep}www.example.com"));
            let b = id(&c, 0);
            let len = c.text_of(b).unwrap().len();
            c.sel = Selection::caret(Pos::new(b, len));
            c.insert_text(" ");
            assert!(c.autolink(), "separator {sep:?}");
            let t = c.text_of(b).unwrap();
            let linked: Vec<_> = t.spans().filter(|(_, m)| m.link.is_some()).map(|(r, _)| &t.text[r]).collect();
            assert_eq!(linked, ["www.example.com"], "separator {sep:?}");
        }
    }

    #[test]
    fn markdown_shortcuts() {
        let mut c = doc("p ");
        at(&mut c, 0, 0);
        for ch in ["#", "#", " "] {
            c.insert_text(ch);
        }
        assert!(c.markdown_block_shortcut());
        assert_eq!(dump(&c), "h2 \n");
        c.insert_text("a**b*");
        assert!(!c.markdown_inline_shortcut());
        c.insert_text("*");
        assert!(c.markdown_inline_shortcut());
        assert_eq!(dump(&c), "h2 a<b>b</b>\n");
        c.undo();
        assert_eq!(c.text_of(id(&c, 0)).unwrap().text, "a**b**");
    }

    #[test]
    fn markdown_block_triggers() {
        let cases = [
            ("- ", "ul \n"),
            ("+ ", "ul \n"),
            ("3. ", "ol3 \n"),
            ("1。 ", "ol \n"),
            ("> ", "quote\n  p \n"),
            ("```rust ", "code \n"),
            ("###### ", "h6 \n"),
            ("####### ", "p ####### \n"),
            ("--- ", "hr\np  \n"),
            ("*** ", "hr\np \n"),
            ("[x] ", "p [x] \n"),
        ];
        for (input, want) in cases {
            let mut c = doc("p ");
            at(&mut c, 0, 0);
            typed(&mut c, input);
            assert_eq!(dump(&c), want, "{input:?}");
        }
        // Triggers also convert list items; "1. " on a heading stays literal.
        let mut c = doc("ul ");
        at(&mut c, 0, 0);
        typed(&mut c, "## ");
        assert_eq!(dump(&c), "h2 \n");
        typed(&mut c, "1. ");
        assert_eq!(dump(&c), "h2 1. \n");
    }

    #[test]
    fn markdown_inline_rules() {
        let cases = [
            ("a __b__ ", "p a <b>b</b> \n"),
            ("a_b_c", "p a_b_c\n"),
            ("_i_", "p <i>i</i>\n"),
            ("***x***", "p <b><i>x</i></b>\n"),
            ("~~s~~", "p <s>s</s>\n"),
            ("~u~", "p <u>u</u>\n"),
            ("`c`", "p <c>c</c>\n"),
            ("a * x*", "p a * x*\n"),
        ];
        for (input, want) in cases {
            let mut c = doc("p ");
            at(&mut c, 0, 0);
            typed(&mut c, input);
            assert_eq!(dump(&c), want, "{input:?}");
        }
    }

    #[test]
    fn markdown_maths() {
        for (typed_text, src) in [("x $a^2$", Some("a^2")), ("x $$b$$", Some("b")), ("x$a$", None), ("$ $", None), ("price: $5", None)] {
            let mut c = doc("p ");
            at(&mut c, 0, 0);
            typed(&mut c, typed_text);
            let b = id(&c, 0);
            let t = c.text_of(b).unwrap().text.clone();
            match src {
                Some(src) => {
                    let at = t.rfind(ATOM).unwrap();
                    assert_eq!(c.math_source(Pos::new(b, at)), Some(src), "{typed_text}");
                    assert_eq!(c.sel.head.offset, t.len());
                }
                None => assert!(!t.contains(ATOM), "{typed_text}"),
            }
        }
    }

    #[test]
    fn math_edits_coalesce() {
        let mut c = doc("p ab");
        at(&mut c, 0, 1);
        let p = c.insert_math("").unwrap();
        c.break_coalescing();
        for s in ["x", "x^", "x^2"] {
            c.set_math_source(p, s);
        }
        assert_eq!(c.math_source(p), Some("x^2"));
        c.undo();
        assert_eq!(c.math_source(p), Some(""));
        c.undo();
        assert_eq!(c.text_of(id(&c, 0)).unwrap().text, "ab");
    }

    #[test]
    fn tab_indents_under_previous() {
        let mut c = doc("ul a\nul b\nul c");
        at(&mut c, 1, 0);
        c.indent();
        assert_eq!(dump(&c), "ul a\n  ul b\nul c\n");
        c.outdent();
        assert_eq!(dump(&c), "ul a\nul b\nul c\n");
        // Paragraphs have no children in the note schema.
        let mut c = doc("p a\np b");
        at(&mut c, 1, 0);
        c.indent();
        assert_eq!(dump(&c), "p a\np b\n");
    }

    #[test]
    fn turning_a_list_item_with_children_into_text_keeps_the_children() {
        let mut c = doc("ul a\n  ul b");
        let a = id(&c, 0);
        c.turn_into(&[a], BlockKind::Text);
        assert_eq!(dump(&c), "p a\nul b\n");
    }

    #[test]
    fn cross_block_delete() {
        let mut c = doc("p abc\nhr\nh1 def");
        c.sel = Selection { anchor: Pos::new(id(&c, 0), 1), head: Pos::new(id(&c, 2), 2) };
        c.backspace();
        assert_eq!(dump(&c), "p af\n");
    }

    #[test]
    fn ordered_numbering() {
        let c = doc("ol a\nol b\np x\nol5 c\nol d");
        let bl = &c.doc.blocks;
        assert_eq!(ordered_number(bl, 1), 2);
        assert_eq!(ordered_number(bl, 4), 6);
        assert_eq!(ordered_marker(3, 1), "c.");
        assert_eq!(ordered_marker(4, 2), "iv.");
    }

    #[test]
    fn paste_multiline() {
        let mut c = doc("p xy");
        at(&mut c, 0, 1);
        c.paste_text("1\n2\n3");
        assert_eq!(dump(&c), "p x1\np 2\np 3y\n");
        assert_eq!(c.sel.head.offset, 1);
    }

    #[test]
    fn paste_blocks_into_code_flattens() {
        let mut c = doc("code ");
        at(&mut c, 0, 0);
        let src = crate::editor::testutil::parse("ul a\n  ul b\np c");
        c.paste_blocks(src.blocks);
        assert_eq!(c.text_of(id(&c, 0)).unwrap().text, "a\n  b\nc");
    }

    #[test]
    fn paste_table_into_table() {
        let mut c = doc("table\n  | 1 | 2 |");
        at(&mut c, 0, 0);
        let src = crate::editor::testutil::parse("table\n  | a | b |\n  | c | d |");
        c.paste_blocks(src.blocks);
        assert_eq!(dump(&c), "table\n  | a | b |\n  | c | d |\n");
        assert!(c.cell_sel.is_some());
        // Anything else with a table drops it, with a notice.
        let mut c = doc("table\n  | 1 |");
        at(&mut c, 0, 1);
        let src = crate::editor::testutil::parse("p p\ntable\n  | a |");
        c.paste_blocks(src.blocks);
        assert!(c.notice.is_some());
        assert_eq!(c.text_of(id(&c, 0)).unwrap().text, "1p");
    }

    #[test]
    fn toggle_turn_into_quote() {
        let mut c = doc("p a\np b");
        let ids = [id(&c, 0), id(&c, 1)];
        c.toggle_turn_into(&ids, BlockKind::Quote);
        assert_eq!(dump(&c), "quote\n  p a\n  p b\n");
        c.toggle_turn_into(&ids, BlockKind::Quote);
        assert_eq!(dump(&c), "p a\np b\n");
    }

    #[test]
    fn enter_on_an_empty_last_quote_line_leaves_the_quote() {
        let mut c = doc("quote\n  p a\n  p ");
        at(&mut c, 1, 0);
        c.enter();
        assert_eq!(dump(&c), "quote\n  p a\np \n");
    }

    #[test]
    fn block_selection() {
        let mut c = doc("p a\nul b\n  ul c\np d");
        let (a, b, cc, d) = (id(&c, 0), id(&c, 1), id(&c, 2), id(&c, 3));
        c.select_block(a);
        c.block_sel_move(true, false);
        assert_eq!(c.block_sel_ids(), vec![b]);
        // Plain down from a parent skips over its children.
        c.block_sel_move(true, false);
        assert_eq!(c.block_sel_ids(), vec![d]);
        c.block_sel_move(false, true);
        assert_eq!(c.block_sel_ids(), vec![cc, d]);
        c.block_sel_horizontal(false);
        assert_eq!(c.block_sel_ids(), vec![b]);
        c.select_range(a, cc);
        assert_eq!(c.block_sel_ids(), vec![a, b]);
        c.delete_selected_blocks();
        assert_eq!(dump(&c), "p d\n");
        assert_eq!(c.sel.head, Pos::new(d, 0));
    }

    #[test]
    fn selected_text_keeps_maths() {
        let mut c = doc("p ab");
        let b = id(&c, 0);
        at(&mut c, 0, 1);
        let p = c.insert_math("X_t").unwrap();
        c.sel = Selection { anchor: Pos::new(b, 0), head: Pos::new(b, p.offset + ATOM.len() + 1) };
        assert_eq!(c.selected_text(), "aX_tb");
    }

    #[test]
    fn select_all_escalates() {
        let mut c = doc("p x\nquote\n  p ab");
        let (x, ab) = (id(&c, 0), id(&c, 1));
        let quote = c.doc.blocks[1].id;
        at(&mut c, 1, 1);
        c.select_all();
        assert_eq!(c.selected_text(), "ab");
        c.select_all();
        assert_eq!(c.block_sel_ids(), vec![x, quote]);
        let _ = ab;
    }

    #[test]
    fn block_mode_enter() {
        let mut c = doc("p ab\nhr");
        let (ab, hr) = (id(&c, 0), id(&c, 1));
        c.select_range(ab, hr);
        c.enter_from_block_sel();
        assert_eq!(c.sel.head, Pos::new(ab, 2));
        c.select_block(hr);
        c.enter_from_block_sel();
        assert_eq!(c.units().len(), 3);
    }

    #[test]
    fn marks_apply_to_selection_and_report_back() {
        let mut c = doc("p hello world");
        let b = id(&c, 0);
        c.sel = Selection { anchor: Pos::new(b, 0), head: Pos::new(b, 5) };
        c.toggle_mark(|m| m.bold, |m, v| m.bold = v);
        assert_eq!(dump(&c), "p <b>hello</b> world\n");
        assert!(c.selection_has(|m| m.bold));
        c.sel = Selection { anchor: Pos::new(b, 0), head: Pos::new(b, 8) };
        assert!(!c.selection_has(|m| m.bold));
        c.toggle_mark(|m| m.bold, |m, v| m.bold = v);
        assert_eq!(dump(&c), "p <b>hello wo</b>rld\n");
        // A caret toggles what the next typed text gets.
        c.sel = Selection::caret(Pos::new(b, 11));
        c.toggle_mark(|m| m.italic, |m, v| m.italic = v);
        c.insert_text("!");
        assert_eq!(dump(&c), "p <b>hello wo</b>rld<i>!</i>\n");
    }

    #[test]
    fn typing_coalesces_into_one_undo_step() {
        let mut c = doc("p ");
        at(&mut c, 0, 0);
        for ch in ["a", "b", "c"] {
            c.insert_text(ch);
        }
        c.enter();
        c.insert_text("d");
        assert!(c.undo());
        assert_eq!(dump(&c), "p abc\np \n");
        assert!(c.undo() && c.undo());
        assert_eq!(dump(&c), "p \n");
        assert!(!c.undo());
        assert!(c.redo());
    }

    #[test]
    fn undo_history_is_bounded() {
        let mut c = doc("p a");
        for _ in 0..UNDO_STEPS + 10 {
            c.checkpoint(EditKind::Other);
        }
        assert_eq!(c.undo.len(), UNDO_STEPS);
        // Huge steps: memory wins, down to the minimum.
        for _ in 0..UNDO_MIN_STEPS + 5 {
            c.push_undo(Snapshot { doc: Document::default(), sel: c.sel, bytes: UNDO_BYTES / 4 });
        }
        assert_eq!(c.undo.len(), UNDO_MIN_STEPS);
        assert!(c.undo());
    }

    #[test]
    fn words_are_moved_past_whole_words() {
        let s = "rename this file";
        assert_eq!(next_word(s, 0), 6);
        assert_eq!(next_word(s, 6), 11);
        assert_eq!(prev_word(s, 11), 7);
        assert_eq!(prev_word(s, 6), 0);
        assert_eq!(next_word("rename  this", 6), 12);
        assert_eq!(prev_word("  this", 6), 2);
        assert_eq!(next_word("中文标题", 0), 3);
        assert_eq!(prev_word("中文标题", 12), 9);
        assert_eq!(word_at("ab cd", 4), 3..5);
    }

    #[test]
    fn dump_text_marks() {
        let mut t = RichText::plain("ab");
        t.update_marks(0..1, |m| m.bold = true);
        assert_eq!(dump_text(&t), "<b>a</b>b");
    }
}
