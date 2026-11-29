// Ported from Quiet.md (fdl_core), MIT, (c) 2026 s1dashu. See NOTICE.
//! Random-edit generator shared by the unit fuzzer (`editor/fuzz_tests.rs`) and the `pm_bridge`
//! example (differential fuzzing against Zotero's note editor, `--features fuzz`): drives
//! [`Core`] the way the view does (a selection, then one editing command) and checks the model
//! invariants. Deterministic per seed.

use crate::commands;
use crate::editor::core::*;
use crate::editor::table_ops::{CellSel, CellSelKind};
use crate::model::*;
use crate::pm::{from_pm, to_pm};
use serde_json::Value;
use std::collections::HashSet;

const TEXTS: &[&str] = &["a", "中文", "😀", " ", "ab cd", "é", "👍🏽", "x"];
const PASTES: &[&str] = &["一\n二", "a\n\nb\nc", "\n", "😀\n中", "line"];
const COMMANDS: &[(&str, &str)] = &[
    ("toggleBold", "{}"),
    ("toggleItalic", "{}"),
    ("toggleUnderline", "{}"),
    ("toggleStrike", "{}"),
    ("toggleCode", "{}"),
    ("toggleSub", "{}"),
    ("toggleSup", "{}"),
    ("clearFormatting", "{}"),
    ("setTextColor", "{\"color\":\"#00f\"}"),
    ("setTextColor", "{\"color\":null}"),
    ("setBgColor", "{\"color\":\"#ffd40080\"}"),
    ("setLink", "{\"href\":\"https://b.example\"}"),
    ("setLink", "{\"href\":null}"),
    ("setBlock", "{\"type\":\"heading3\"}"),
    ("setBlock", "{\"type\":\"paragraph\"}"),
    ("setBlock", "{\"type\":\"code\"}"),
    ("setBlock", "{\"type\":\"math\"}"),
    ("toggleBulletList", "{}"),
    ("toggleOrderedList", "{}"),
    ("toggleQuote", "{}"),
    ("insertTable", "{\"rows\":2,\"cols\":2}"),
    ("insertMath", "{\"display\":true}"),
    ("insertMath", "{\"display\":false}"),
    ("insertHorizontalRule", "{}"),
];

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// A char-boundary offset in the unit's text (0 for atomic units).
fn offset_in(c: &Core, id: BlockId, rng: &mut Rng) -> usize {
    let Some(t) = c.text_of(id) else { return 0 };
    let mut o = rng.below(t.len() + 1);
    while !t.text.is_char_boundary(o) {
        o -= 1;
    }
    o
}

/// A caret or a range inside one scope, as mouse and keyboard produce.
fn random_selection(c: &mut Core, rng: &mut Rng) {
    let us = c.units();
    let a = *rng.pick(&us);
    let same: Vec<Unit> = us.iter().copied().filter(|u| u.scope == a.scope).collect();
    let b = if rng.chance(60) { a } else { *rng.pick(&same) };
    c.block_sel = None;
    c.cell_sel = None;
    let anchor = Pos::new(a.id, offset_in(c, a.id, rng));
    let head = Pos::new(b.id, offset_in(c, b.id, rng));
    c.sel = Selection { anchor, head };
    c.fix_selection();
}

fn random_kind(rng: &mut Rng) -> BlockKind {
    match rng.below(7) {
        0 => BlockKind::Text,
        1 => BlockKind::Heading { level: 1 + rng.below(6) as u8 },
        2 => BlockKind::Bullet,
        3 => BlockKind::Ordered { seq: None },
        4 => BlockKind::Math,
        5 => BlockKind::Quote,
        _ => BlockKind::Code,
    }
}

fn tables(doc: &Document) -> Vec<BlockId> {
    let mut out = vec![];
    doc.for_each_block(|b| {
        if matches!(b.kind, BlockKind::Table(_)) {
            out.push(b.id)
        }
    });
    out
}

/// One editing command; returns its name for the failure report.
/// One random selection plus one editing command; returns its name.
pub fn step(c: &mut Core, rng: &mut Rng) -> String {
    if rng.chance(70) {
        random_selection(c, rng);
    }
    if std::env::var("FDL_FUZZ_TRACE").is_ok() {
        eprintln!("  before: sel {:?} block_sel {:?}", c.sel, c.block_sel);
    }
    if c.block_sel.is_some() {
        return block_mode_step(c, rng);
    }
    let us = c.units();
    let any = |rng: &mut Rng| rng.pick(&us).id;
    match rng.below(24) {
        0..=2 => {
            let s = *rng.pick(TEXTS);
            c.insert_text(s);
            format!("insert_text({s:?})")
        }
        3 => {
            c.enter();
            "enter".into()
        }
        4 | 5 => {
            c.backspace();
            "backspace".into()
        }
        6 => {
            c.delete_forward();
            "delete_forward".into()
        }
        7 => {
            c.delete_word_back();
            "delete_word_back".into()
        }
        8 => {
            c.indent();
            "indent".into()
        }
        9 => {
            c.outdent();
            "outdent".into()
        }
        10 => {
            let ids = c.selected_blocks();
            let kind = random_kind(rng);
            let name = format!("turn_into({ids:?}, {kind:?})");
            c.turn_into(&ids, kind);
            name
        }
        11 | 12 => {
            let (name, args) = *rng.pick(COMMANDS);
            commands::run(c, name, &serde_json::from_str(args).unwrap());
            format!("command {name} {args}")
        }
        13 => {
            c.select_all();
            if rng.chance(50) {
                c.select_all();
            }
            if rng.chance(50) {
                c.delete_selected_blocks();
                return "select_all+delete_selected_blocks".into();
            }
            "select_all".into()
        }
        14 => {
            let id = any(rng);
            c.select_block(id);
            c.delete_selected_blocks();
            format!("delete_selected_blocks({id:?})")
        }
        15 => {
            let fwd = rng.chance(50);
            c.cell_step(fwd);
            format!("cell_step({fwd})")
        }
        16 => {
            let s = *rng.pick(PASTES);
            c.paste_text(s);
            format!("paste_text({s:?})")
        }
        17 => {
            c.undo();
            "undo".into()
        }
        18 => {
            c.redo();
            "redo".into()
        }
        19 => {
            // A copied slice pasted back, as the clipboard does.
            let blocks = c.selected_blocks_content();
            let name = format!("copy+paste({} blocks)", blocks.len());
            c.paste_blocks(blocks);
            name
        }
        20 => table_step(c, rng),
        21 => math_step(c, rng),
        22 => {
            let s = ["**b** ", "# ", "- ", "1. ", "> ", "`c`", "$x$", "www.a.com "][rng.below(8)];
            for ch in s.chars() {
                c.insert_text(&ch.to_string());
                c.markdown_block_shortcut();
                c.markdown_divider();
                c.markdown_inline_shortcut();
                c.autolink();
            }
            format!("typed({s:?})")
        }
        _ => {
            c.trailing_line();
            "trailing_line".into()
        }
    }
}

/// Block mode takes only block commands (the view ignores text ones).
fn block_mode_step(c: &mut Core, rng: &mut Rng) -> String {
    let ids = c.block_sel_ids();
    match rng.below(8) {
        0 | 1 => {
            c.delete_selected_blocks();
            format!("block mode: delete {ids:?}")
        }
        2 => {
            let down = rng.chance(50);
            c.block_sel_move(down, rng.chance(50));
            format!("block mode: move selection (down {down})")
        }
        3 => {
            let kind = random_kind(rng);
            let name = format!("block mode: turn_into({ids:?}, {kind:?})");
            c.turn_into(&ids, kind);
            name
        }
        4 => {
            c.select_all();
            "block mode: select_all".into()
        }
        5 => {
            c.undo();
            "block mode: undo".into()
        }
        _ => {
            // Paste and Enter leave block mode at the end of the selection.
            if let Some(&last) = ids.last() {
                c.clear_block_sel();
                c.caret_to_end_of(last);
            }
            let s = *rng.pick(PASTES);
            c.paste_text(s);
            format!("block mode: paste_text({s:?}) after {ids:?}")
        }
    }
}

fn table_step(c: &mut Core, rng: &mut Rng) -> String {
    let ts = tables(&c.doc);
    if ts.is_empty() {
        return "table: none".into();
    }
    let table = *rng.pick(&ts);
    let t = c.table(table).unwrap();
    let (nr, nc) = (t.rows.len(), t.ncols());
    let slot = |rng: &mut Rng| (rng.below(nr), rng.below(nc));
    let kind = *rng.pick(&[CellSelKind::Range, CellSelKind::Rows, CellSelKind::Cols]);
    let s = CellSel { table, anchor: slot(rng), head: slot(rng), kind };
    c.select_cells(s);
    let what = match rng.below(7) {
        0 => {
            c.table_merge();
            "merge"
        }
        1 => {
            c.table_unmerge();
            "unmerge"
        }
        2 => {
            c.table_delete_selected();
            "delete_selected"
        }
        3 => {
            let cols = rng.chance(50);
            c.table_insert(table, cols, rng.below(if cols { nc } else { nr } + 1));
            "insert"
        }
        4 => {
            c.table_move_selected(rng.below(nr.max(nc) + 1));
            "move_selected"
        }
        5 => {
            c.table_toggle_header_row(table);
            "toggle_header_row"
        }
        _ => {
            c.table_clear_cells();
            "clear_cells"
        }
    };
    format!("table_{what}({s:?})")
}

/// Inline maths: insert one at the caret, or edit the one under it.
fn math_step(c: &mut Core, rng: &mut Rng) -> String {
    let p = c.sel.head;
    if rng.chance(50) {
        c.insert_math(rng.pick(&["x^2", "a<b", ""]));
        "insert_math".into()
    } else {
        c.set_math_source(p, rng.pick(&["y", "\\frac{1}{2}", "x^2"]));
        format!("set_math_source({p:?})")
    }
}

// ------------------------------------------------------------------ invariants

fn check_text(t: &RichText, at: &str) -> Result<(), String> {
    let mut o = 0;
    for (i, r) in t.runs.iter().enumerate() {
        if r.len == 0 {
            return Err(format!("{at}: zero-length run {i} in {t:?}"));
        }
        o += r.len;
        if o > t.text.len() || !t.text.is_char_boundary(o) {
            return Err(format!("{at}: run {i} ends off a char boundary in {t:?}"));
        }
        if r.marks.inline.is_some() && t.text[o - r.len..o].chars().any(|ch| ch != '\u{FFFC}') || r.marks.inline.is_none() && t.text[o - r.len..o].contains('\u{FFFC}') {
            return Err(format!("{at}: object run {i} holds text in {t:?}"));
        }
        if i > 0 && t.runs[i - 1].marks == r.marks {
            return Err(format!("{at}: runs {} and {i} have the same marks in {t:?}", i - 1));
        }
    }
    if o != t.text.len() {
        return Err(format!("{at}: runs cover {o} of {} bytes in {t:?}", t.text.len()));
    }
    Ok(())
}

fn check_table(t: &Table, at: &str) -> Result<(), String> {
    let (nr, nc) = (t.rows.len(), t.ncols());
    if nr == 0 || nc == 0 {
        return Err(format!("{at}: empty table {nr}×{nc}"));
    }
    let mut count = vec![vec![0; nc]; nr];
    for (r, row) in t.rows.iter().enumerate() {
        if row.len() != nc {
            return Err(format!("{at}: row {r} has {} of {nc} cells", row.len()));
        }
        for (c, cell) in row.iter().enumerate() {
            if cell.is_covered() {
                if cell.rowspan != 0 || !cell.blocks.is_empty() {
                    return Err(format!("{at}: covered slot ({r},{c}) has content or a span"));
                }
                continue;
            }
            let (rs, cs) = (cell.rowspan as usize, cell.colspan as usize);
            if rs == 0 || r + rs > nr || c + cs > nc {
                return Err(format!("{at}: cell ({r},{c}) spans {rs}×{cs} outside {nr}×{nc}"));
            }
            if cell.blocks.is_empty() {
                return Err(format!("{at}: cell ({r},{c}) has no blocks"));
            }
            for row in count.iter_mut().skip(r).take(rs) {
                for n in row.iter_mut().skip(c).take(cs) {
                    *n += 1;
                }
            }
        }
    }
    for (r, row) in count.iter().enumerate() {
        for (c, n) in row.iter().enumerate() {
            if *n != 1 {
                return Err(format!("{at}: slot ({r},{c}) covered by {n} cells"));
            }
        }
    }
    Ok(())
}

fn check_blocks(blocks: &[Block], ids: &mut HashSet<BlockId>) -> Result<(), String> {
    for b in blocks {
        let at = format!("block {:?} ({:?})", b.id, std::mem::discriminant(&b.kind));
        if !ids.insert(b.id) {
            return Err(format!("{at}: duplicate id"));
        }
        check_text(&b.text, &at)?;
        if !b.kind.has_text() && !b.text.is_empty() {
            return Err(format!("{at}: text in a block without a caret line"));
        }
        if b.kind.is_literal() && b.text.runs.iter().any(|r| r.marks != Marks::default()) {
            return Err(format!("{at}: marks or inline atoms in source text"));
        }
        if matches!(b.kind, BlockKind::Heading { level: 0 | 7..=255 }) {
            return Err(format!("{at}: heading level out of range"));
        }
        if !b.children.is_empty() && !b.kind.nests() && !b.kind.is_container() {
            return Err(format!("{at}: children under a block that can't hold (or save) them"));
        }
        if matches!(b.kind, BlockKind::Quote) && b.children.is_empty() {
            return Err(format!("{at}: empty quote"));
        }
        if let BlockKind::Table(t) = &b.kind {
            check_table(t, &at)?;
            for (_, _, cell) in t.cells() {
                check_blocks(&cell.blocks, ids)?;
            }
        }
        check_blocks(&b.children, ids)?;
    }
    Ok(())
}

pub fn check(c: &Core) -> Result<(), String> {
    if c.doc.blocks.is_empty() {
        return Err("document has no blocks".into());
    }
    check_blocks(&c.doc.blocks, &mut HashSet::new())?;
    let us = c.units();
    if let Some(bs) = c.block_sel {
        // Block mode: the text selection is not shown; its ends are.
        for id in [bs.anchor, bs.head] {
            if c.block(id).is_none() {
                return Err(format!("block selection end {id:?} is gone"));
            }
        }
        return Ok(());
    }
    let (a, h) = (c.sel.anchor, c.sel.head);
    for p in [a, h] {
        let Some(u) = us.iter().find(|u| u.id == p.block) else {
            return Err(format!("selection end {p:?} is not a unit (selection {:?})", c.sel));
        };
        match c.text_of(p.block) {
            Some(t) if p.offset > t.len() || !t.text.is_char_boundary(p.offset) => {
                return Err(format!("selection end {p:?} is off the text {:?}", t.text));
            }
            None if u.text => return Err(format!("text unit {p:?} has no text")),
            _ => {}
        }
    }
    let scope = |id| us.iter().find(|u| u.id == id).map(|u| u.scope);
    if c.cell_sel.is_none() && scope(a.block) != scope(h.block) {
        return Err(format!("selection {a:?}..{h:?} crosses a table boundary"));
    }
    Ok(())
}

impl Rng {
    /// The generator the unit fuzzer and the bridge both seed from a plain `u64`.
    pub fn from_seed(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
}

/// Load `doc`, apply `steps` random edits, check the model invariants after each, and return the
/// document (ProseMirror JSON) with the name of every step. Same `(doc, seed, steps)`, same result.
pub fn edit(doc: &Value, seed: u64, steps: usize) -> Result<(Value, Vec<String>), String> {
    let mut c = Core::new(from_pm(doc).map_err(|e| e.to_string())?);
    let mut rng = Rng::from_seed(seed);
    let mut trace = Vec::with_capacity(steps);
    for i in 0..steps {
        trace.push(step(&mut c, &mut rng));
        check(&c).map_err(|e| format!("step {i} ({}): {e}", trace[i]))?;
    }
    Ok((to_pm(&c.doc), trace))
}
