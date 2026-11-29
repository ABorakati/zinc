//! ProseMirror JSON (Zotero's note-editor schema) <-> [`Document`].
//!
//! Attrs objects are kept verbatim: blocks store their node's attrs in
//! `Block.attrs` (list items: the paragraph's attrs plus the list's under
//! `"list"`), inline atoms and annotations store theirs in `Arc<Value>`.
//! Nodes and marks Zotero's schema does not know become `BlockKind::Raw` /
//! `InlineKind::Other`; unknown marks are dropped.

use crate::model::*;
use serde_json::{json, Map, Value};
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid ProseMirror document: {}", self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

static NEXT_ANNOTATION: AtomicU32 = AtomicU32::new(1);

fn err<T>(msg: &str) -> Result<T> {
    Err(Error(msg.to_string()))
}

fn kind_of(n: &Value) -> &str {
    n["type"].as_str().unwrap_or("")
}

fn content(n: &Value) -> &[Value] {
    n["content"].as_array().map_or(&[], |v| v.as_slice())
}

// ------------------------------------------------------------------ reading

pub fn from_pm(doc: &Value) -> Result<Document> {
    if kind_of(doc) != "doc" {
        return err("root is not a doc");
    }
    let mut blocks = vec![];
    for n in content(doc) {
        read_block(n, &mut blocks)?;
    }
    if blocks.is_empty() {
        return Ok(Document::default());
    }
    Ok(Document { blocks })
}

fn read_blocks(nodes: &[Value]) -> Result<Vec<Block>> {
    let mut out = vec![];
    for n in nodes {
        read_block(n, &mut out)?;
    }
    Ok(out)
}

fn read_block(n: &Value, out: &mut Vec<Block>) -> Result<()> {
    let attrs = n.get("attrs").filter(|a| a.is_object()).cloned();
    let mut b = match kind_of(n) {
        "paragraph" => Block::new(BlockKind::Text, read_inline(content(n))?),
        "heading" => {
            let level = attrs.as_ref().and_then(|a| a["level"].as_u64()).unwrap_or(1).clamp(1, 6) as u8;
            Block::new(BlockKind::Heading { level }, read_inline(content(n))?)
        }
        "blockquote" => Block::new(BlockKind::Quote, RichText::default()).with_children(read_blocks(content(n))?),
        // A code block's text can carry marks in Zotero (colours, links, bold from pasted highlighted code), a display maths's
        // text a colour from a styled ancestor; the model's source text cannot, so such a block is kept verbatim like an unknown node.
        "codeBlock" | "math_display" if content(n).iter().any(|c| c.get("marks").and_then(|m| m.as_array()).is_some_and(|m| !m.is_empty())) => {
            Block::new(BlockKind::Raw(n.clone()), RichText::default())
        }
        "codeBlock" => Block::new(BlockKind::Code, RichText::plain(literal_text(n))),
        "math_display" => Block::new(BlockKind::Math, RichText::plain(literal_text(n))),
        "horizontalRule" => Block::new(BlockKind::Divider, RichText::default()),
        "bulletList" | "orderedList" => return read_list(n, out),
        "table" => Block::new(BlockKind::Table(read_table(n)?), RichText::default()),
        _ => Block::new(BlockKind::Raw(n.clone()), RichText::default()),
    };
    if !matches!(b.kind, BlockKind::Raw(_)) {
        b.attrs = attrs;
    }
    out.push(b);
    Ok(())
}

/// The text of a code or display-maths node (hard breaks as newlines).
fn literal_text(n: &Value) -> String {
    content(n).iter().map(|c| if kind_of(c) == "hardBreak" { "\n" } else { c["text"].as_str().unwrap_or("") }).collect()
}

fn read_list(n: &Value, out: &mut Vec<Block>) -> Result<()> {
    let ordered = kind_of(n) == "orderedList";
    let list_attrs = n.get("attrs").filter(|a| a.is_object()).cloned();
    let order = list_attrs.as_ref().and_then(|a| a["order"].as_u64()).filter(|n| *n <= u32::MAX as u64).unwrap_or(1) as u32;
    for (i, item) in content(n).iter().enumerate() {
        let kind = if !ordered {
            BlockKind::Bullet
        } else {
            BlockKind::Ordered { seq: (i == 0).then_some(order) }
        };
        let rest = content(item);
        let (first, rest) = match rest.split_first() {
            Some((f, r)) if kind_of(f) == "paragraph" => (Some(f), r),
            _ => (None, rest),
        };
        let mut attrs = first.and_then(|f| f["attrs"].as_object().cloned()).unwrap_or_default();
        if first.is_none() {
            attrs.insert("noPara".into(), Value::Bool(true));
        }
        if i == 0 {
            if let Some(la) = &list_attrs {
                attrs.insert("list".into(), la.clone());
            }
        }
        let text = match first {
            Some(f) => read_inline(content(f))?,
            None => RichText::default(),
        };
        let mut b = Block::new(kind, text).with_children(read_blocks(rest)?);
        b.attrs = (!attrs.is_empty()).then_some(Value::Object(attrs));
        out.push(b);
    }
    Ok(())
}

fn read_table(n: &Value) -> Result<Table> {
    let mut slots: Vec<Vec<Option<(TableCell, bool)>>> = vec![];
    let mut widths: Vec<Option<f32>> = vec![];
    for (r, row) in content(n).iter().enumerate() {
        if slots.len() <= r {
            slots.resize_with(r + 1, Vec::new);
        }
        let mut c = 0;
        for cell in content(row) {
            while slots[r].get(c).is_some_and(|s| s.is_some()) {
                c += 1;
            }
            let attrs = cell.get("attrs").filter(|a| a.is_object()).cloned();
            let span = |k: &str| attrs.as_ref().and_then(|a| a[k].as_u64()).unwrap_or(1).max(1) as usize;
            let (cs, rs) = (span("colspan"), span("rowspan"));
            let blocks = read_blocks(content(cell))?;
            let tc = TableCell {
                blocks: if blocks.is_empty() { vec![Block::text("")] } else { blocks },
                bg: attrs.as_ref().and_then(|a| a["background"].as_str()).map(|s| ColorName(s.into())),
                colspan: cs as u32,
                rowspan: rs as u32,
                attrs: attrs.clone(),
                header: None,
            };
            if let Some(w) = attrs.as_ref().and_then(|a| a["colwidth"].as_array()) {
                for (k, w) in w.iter().enumerate() {
                    if widths.len() <= c + k {
                        widths.resize(c + k + 1, None);
                    }
                    // 0 is "unknown" in prosemirror-tables: it does not override a width another cell gave
                    if let Some(w) = w.as_f64().filter(|w| *w != 0.0) {
                        widths[c + k] = Some(w as f32);
                    }
                }
            }
            if slots.len() < r + rs {
                slots.resize_with(r + rs, Vec::new);
            }
            for rr in r..r + rs {
                if slots[rr].len() < c + cs {
                    slots[rr].resize_with(c + cs, || None);
                }
                for cc in c..c + cs {
                    slots[rr][cc] = Some((TableCell::covered(), false));
                }
            }
            slots[r][c] = Some((tc, kind_of(cell) == "table_header"));
            c += cs;
        }
    }
    let ncols = slots.iter().map(|r| r.len()).max().unwrap_or(0).max(1);
    let is_head = |s: &Option<(TableCell, bool)>| s.as_ref().is_some_and(|(c, h)| *h || c.is_covered());
    let origin_head = |s: &Option<(TableCell, bool)>| s.as_ref().is_some_and(|(c, h)| !c.is_covered() && *h);
    let header_rows = slots.iter().take_while(|row| row.iter().any(origin_head) && row.iter().all(is_head)).count();
    let header_col = !slots.is_empty() && slots.iter().all(|row| row.first().is_some_and(|s| is_head(s)));
    let col_widths = (0..ncols).map(|c| widths.get(c).copied().flatten().unwrap_or(Table::DEFAULT_WIDTH)).collect();
    let rows = slots
        .into_iter()
        .enumerate()
        .map(|(r, row)| {
            row.into_iter()
                .enumerate()
                .map(|(c, s)| {
                    s.map_or_else(TableCell::empty, |(mut cell, th)| {
                        // A cell whose type its position does not give keeps the type it was read with.
                        let by_position = r < header_rows || (header_col && c == 0);
                        cell.header = (!cell.is_covered() && th != by_position).then_some(th);
                        cell
                    })
                })
                .collect()
        })
        .collect();
    let mut t = Table { col_widths, header_rows, header_col, rows };
    t.repair();
    Ok(t)
}

fn read_marks(n: &Value) -> Marks {
    let mut m = Marks::default();
    for mk in n["marks"].as_array().map_or(&[][..], |v| v.as_slice()) {
        let attrs = mk.get("attrs").filter(|a| a.is_object());
        let s = |k: &str| attrs.and_then(|a| a[k].as_str()).map(String::from);
        match kind_of(mk) {
            "strong" => m.bold = true,
            "em" => m.italic = true,
            "underline" => {
                m.underline = true;
                m.underline_attrs = attrs.map(|a| Arc::new(a.clone()));
            }
            "strike" => m.strike = true,
            "code" => m.code = true,
            "subsup" => m.script = Some(if s("type").as_deref() == Some("sup") { Script::Sup } else { Script::Sub }),
            "textColor" => m.text_color = s("color").map(ColorName),
            "backgroundColor" => m.bg_color = s("color").map(ColorName),
            "link" => {
                m.link = Some(s("href").unwrap_or_default());
                m.link_attrs = attrs.map(|a| Arc::new(a.clone()));
            }
            _ => {}
        }
    }
    m
}

fn read_inline(nodes: &[Value]) -> Result<RichText> {
    let mut t = RichText::default();
    for n in nodes {
        read_inline_node(n, None, &mut t)?;
    }
    Ok(t)
}

fn read_inline_node(n: &Value, wrapper: Option<&Annotation>, out: &mut RichText) -> Result<()> {
    let mut marks = read_marks(n);
    marks.annotation = wrapper.cloned();
    match kind_of(n) {
        "text" => match n["text"].as_str() {
            Some(s) => out.push(s, marks),
            None => return err("text node without text"),
        },
        "hardBreak" => out.push("\n", marks),
        // An annotation with no text has nothing to carry the annotation mark: keep the node as an atom.
        "highlight" | "underline_annotation" if content(n).is_empty() => {
            marks.annotation = None;
            marks.inline = Some(InlineKind::Other(Arc::new(n.clone())));
            out.push(ATOM, marks);
        }
        "highlight" | "underline_annotation" => {
            let kind = if kind_of(n) == "highlight" { AnnotationKind::Highlight } else { AnnotationKind::Underline };
            let id = NEXT_ANNOTATION.fetch_add(1, Ordering::Relaxed);
            let outer = n.get("marks").filter(|m| m.as_array().is_some_and(|m| !m.is_empty())).map(|m| Arc::new(m.clone()));
            let a = Annotation { kind, id, attrs: Arc::new(n.get("attrs").cloned().unwrap_or(Value::Null)), marks: outer };
            for c in content(n) {
                read_inline_node(c, Some(&a), out)?;
            }
        }
        k => {
            marks.annotation = None;
            marks.inline = Some(match k {
                "citation" => InlineKind::Citation(Arc::new(n["attrs"].clone())),
                "image" => InlineKind::Image(Arc::new(n["attrs"].clone())),
                "math_inline" => InlineKind::Math(literal_text(n)),
                _ => InlineKind::Other(Arc::new(n.clone())),
            });
            out.push(ATOM, marks);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ writing

pub fn to_pm(doc: &Document) -> Value {
    json!({ "type": "doc", "content": write_blocks(&doc.blocks) })
}

/// A block's attrs object: the stored one without keys that belong to other
/// kinds, with the schema's keys defaulted to null and `set` applied.
fn attrs_of(b: &Block, keys: &[&str], set: &[(&str, Value)]) -> Option<Value> {
    if keys.is_empty() && set.is_empty() && b.attrs.is_none() {
        return None;
    }
    let mut o: Map<String, Value> = b.attrs.as_ref().and_then(|a| a.as_object().cloned()).unwrap_or_default();
    for k in ["list", "noPara"] {
        o.remove(k);
    }
    if !keys.contains(&"level") {
        o.remove("level");
    }
    if !keys.contains(&"id") {
        o.remove("id");
    }
    for k in keys {
        o.entry(*k).or_insert(Value::Null);
    }
    for (k, v) in set {
        o.insert((*k).into(), v.clone());
    }
    // A block turned into another kind (paragraph to code block, to display maths) still carries the old kind's attrs.
    o.retain(|k, _| keys.contains(&k.as_str()) || set.iter().any(|(s, _)| s == k));
    (!o.is_empty() || !keys.is_empty()).then_some(Value::Object(o))
}

fn node(ty: &str, attrs: Option<Value>, content: Vec<Value>) -> Value {
    let mut o = Map::new();
    o.insert("type".into(), ty.into());
    if let Some(a) = attrs {
        o.insert("attrs".into(), a);
    }
    if !content.is_empty() {
        o.insert("content".into(), Value::Array(content));
    }
    Value::Object(o)
}

const PARA: [&str; 3] = ["indent", "align", "dir"];

fn write_blocks(blocks: &[Block]) -> Vec<Value> {
    let mut out = vec![];
    let mut i = 0;
    while i < blocks.len() {
        let b = &blocks[i];
        match &b.kind {
            BlockKind::Bullet | BlockKind::Ordered { .. } => {
                let start = i;
                i += 1;
                while i < blocks.len() && continues_list(&blocks[start], &blocks[i]) {
                    i += 1;
                }
                out.push(write_list(&blocks[start..i]));
            }
            _ => {
                out.push(write_block(b));
                // Only list items and quotes carry children in the model; keep any others.
                if !b.kind.is_container() {
                    out.extend(write_blocks(&b.children));
                }
                i += 1;
            }
        }
    }
    out
}

/// Whether `b` is another item of the list `first` starts. The first item
/// of a source list carries the list's attrs under `"list"`, which also
/// keeps two adjacent lists of one kind apart.
fn continues_list(first: &Block, b: &Block) -> bool {
    let starts = b.attrs.as_ref().is_some_and(|a| a.get("list").is_some());
    match (&first.kind, &b.kind) {
        (BlockKind::Bullet, BlockKind::Bullet) => !starts,
        (BlockKind::Ordered { .. }, BlockKind::Ordered { seq }) => seq.is_none() && !starts,
        _ => false,
    }
}

fn write_list(items: &[Block]) -> Value {
    let list_attrs = items[0].attrs.as_ref().and_then(|a| a.get("list")).cloned();
    let la = |dir_only: bool, order: Option<u32>| {
        let mut o = list_attrs.as_ref().and_then(|a| a.as_object().cloned()).unwrap_or_default();
        // a list kind changed by an edit (ordered to bullet) leaves the other kind's attrs behind
        o.retain(|k, _| k == "dir" || (!dir_only && k == "order"));
        o.entry("dir").or_insert(Value::Null);
        if !dir_only {
            // An `order` the model cannot count from (negative, fractional, NaN as null) is kept as read while the list
            // starts where it did.
            let odd = o.get("order").is_some_and(|v| v.as_u64().is_none_or(|n| n > u32::MAX as u64));
            if !(odd && order.unwrap_or(1) == 1) {
                o.insert("order".into(), order.unwrap_or(1).into());
            }
        }
        Value::Object(o)
    };
    let lis = items.iter().map(|b| {
        let mut c = vec![];
        if !(b.text.is_empty() && !b.children.is_empty() && b.attrs.as_ref().is_some_and(|a| a["noPara"] == true)) {
            c.push(write_para(b));
        }
        c.extend(write_blocks(&b.children));
        node("listItem", None, c)
    });
    match items[0].kind {
        BlockKind::Ordered { seq } => node("orderedList", Some(la(false, seq)), lis.collect()),
        _ => node("bulletList", Some(la(true, None)), lis.collect()),
    }
}

fn write_para(b: &Block) -> Value {
    node("paragraph", attrs_of(b, &PARA, &[]), write_inline(&b.text))
}

fn write_block(b: &Block) -> Value {
    match &b.kind {
        BlockKind::Text => write_para(b),
        // Zotero's heading holds text, breaks, citations and annotations, not images or inline maths (its own
        // `setBlockType` refuses to turn such a paragraph into a heading): keep the content, as a paragraph.
        BlockKind::Heading { .. } if b.text.runs.iter().any(|r| matches!(r.marks.inline, Some(InlineKind::Image(_) | InlineKind::Math(_)))) => write_para(b),
        BlockKind::Heading { level } => {
            let attrs = attrs_of(b, &["indent", "align", "dir", "id", "level"], &[("level", (*level).into())]);
            node("heading", attrs, write_inline(&b.text))
        }
        BlockKind::Quote => node("blockquote", attrs_of(b, &[], &[]), write_blocks(&b.children)),
        BlockKind::Code => node("codeBlock", attrs_of(b, &["dir", "indent"], &[]), literal_nodes(&b.text)),
        BlockKind::Math => node("math_display", attrs_of(b, &[], &[]), literal_nodes(&b.text)),
        BlockKind::Divider => node("horizontalRule", attrs_of(b, &[], &[]), vec![]),
        BlockKind::Table(t) => node("table", attrs_of(b, &[], &[]), write_table(t)),
        BlockKind::Raw(v) => v.clone(),
        BlockKind::Bullet | BlockKind::Ordered { .. } => unreachable!("lists are grouped by write_blocks"),
    }
}

fn literal_nodes(t: &RichText) -> Vec<Value> {
    if t.text.is_empty() {
        vec![]
    } else {
        vec![json!({ "type": "text", "text": t.text })]
    }
}

fn num(w: f32) -> Value {
    if w.fract() == 0.0 {
        (w as u64).into()
    } else {
        json!(w)
    }
}

fn write_table(t: &Table) -> Vec<Value> {
    // A column whose width is known (some cell read with a non-zero entry for it) is written into every new cell that spans it:
    // prosemirror-tables keeps the cells of a column in agreement (its `fixTables` copies the width to a cell that lacks it).
    let mut sized = vec![false; t.ncols()];
    for (c, cell) in t.rows.iter().flat_map(|row| row.iter().enumerate()).filter(|(_, c)| !c.is_covered()) {
        if let Some(w) = cell.attrs.as_ref().and_then(|a| a["colwidth"].as_array()) {
            for (k, w) in w.iter().enumerate() {
                if let Some(s) = sized.get_mut(c + k) {
                    *s |= w.as_f64().is_some_and(|w| w != 0.0);
                }
            }
        }
    }
    // The width `read_table` settled on for each column (the last cell with a non-zero entry wins). Cells of a column can disagree
    // in a note (prosemirror-tables only repairs some of that); while the column still has that width, each cell keeps its own entry.
    let mut chosen: Vec<Option<f32>> = vec![None; t.ncols()];
    for (c, cell) in t.rows.iter().flat_map(|row| row.iter().enumerate()).filter(|(_, c)| !c.is_covered()) {
        if let Some(w) = cell.attrs.as_ref().and_then(|a| a["colwidth"].as_array()) {
            for (k, w) in w.iter().enumerate() {
                if let (Some(s), Some(w)) = (chosen.get_mut(c + k), w.as_f64().filter(|w| *w != 0.0)) {
                    *s = Some(w as f32);
                }
            }
        }
    }
    let mut rows = vec![];
    for (r, row) in t.rows.iter().enumerate() {
        let mut cells = vec![];
        for (c, cell) in row.iter().enumerate().filter(|(_, c)| !c.is_covered()) {
            let mut a: Map<String, Value> = cell.attrs.as_ref().and_then(|a| a.as_object().cloned()).unwrap_or_default();
            let (cs, rs) = (cell.colspan, cell.rowspan);
            a.insert("colspan".into(), cs.into());
            a.insert("rowspan".into(), rs.into());
            a.insert("background".into(), cell.bg.as_ref().map_or(Value::Null, |c| c.0.clone().into()));
            let span = c..c + cs as usize;
            let read = a.get("colwidth").and_then(|w| w.as_array()).cloned();
            // A cell as read keeps a 0 ("unknown") entry as a 0; a cell made by an edit (no attrs as read) takes its columns' widths.
            let widths: Vec<Value> = span
                .clone()
                .enumerate()
                .filter_map(|(i, k)| t.col_widths.get(k).map(|w| (i, k, w)))
                .map(|(i, k, w)| match &read {
                    Some(r) if r.get(i).and_then(|v| v.as_f64()).is_none_or(|v| v == 0.0) => 0.into(),
                    Some(r) if chosen[k] == Some(*w) => r[i].clone(),
                    Some(_) => num(*w),
                    None if cell.attrs.is_none() && sized[k] => num(*w),
                    None => 0.into(),
                })
                .collect();
            let fresh = read.is_none() && cell.attrs.is_none() && span.clone().any(|k| sized.get(k).copied().unwrap_or(false));
            a.insert("colwidth".into(), if read.is_some() || fresh { Value::Array(widths) } else { a.get("colwidth").cloned().unwrap_or(Value::Null) });
            let th = cell.header.unwrap_or(r < t.header_rows || (t.header_col && c == 0));
            let ty = if th { "table_header" } else { "table_cell" };
            cells.push(node(ty, Some(Value::Object(a)), write_blocks(&cell.blocks)));
        }
        rows.push(node("table_row", None, cells));
    }
    rows
}

fn mark_nodes(m: &Marks) -> Vec<Value> {
    let mut out = vec![];
    // Zotero's mark order; `code` excludes every other mark.
    if m.code {
        return vec![json!({ "type": "code" })];
    }
    let simple = |ty: &str| json!({ "type": ty });
    if m.bold {
        out.push(simple("strong"));
    }
    if m.italic {
        out.push(simple("em"));
    }
    if m.underline {
        let attrs = m.underline_attrs.as_deref().cloned().unwrap_or_else(|| json!({ "color": "" }));
        out.push(json!({ "type": "underline", "attrs": attrs }));
    }
    if m.strike {
        out.push(simple("strike"));
    }
    if let Some(s) = m.script {
        out.push(json!({ "type": "subsup", "attrs": { "type": if s == Script::Sub { "sub" } else { "sup" } } }));
    }
    if let Some(c) = &m.text_color {
        out.push(json!({ "type": "textColor", "attrs": { "color": c.0 } }));
    }
    if let Some(c) = &m.bg_color {
        out.push(json!({ "type": "backgroundColor", "attrs": { "color": c.0 } }));
    }
    if let Some(href) = &m.link {
        let mut a = m.link_attrs.as_deref().and_then(|a| a.as_object().cloned()).unwrap_or_default();
        a.entry("title").or_insert(Value::Null);
        a.insert("href".into(), href.clone().into());
        out.push(json!({ "type": "link", "attrs": a }));
    }
    out
}

/// The annotation node's own marks, as read.
fn with_outer_marks(mut n: Value, a: &Annotation) -> Value {
    if let Some(m) = &a.marks {
        n["marks"] = (**m).clone();
    }
    n
}

fn with_marks(mut n: Value, m: &Marks) -> Value {
    let marks = mark_nodes(m);
    if !marks.is_empty() {
        n["marks"] = Value::Array(marks);
    }
    n
}

fn write_inline(t: &RichText) -> Vec<Value> {
    // Flatten to nodes first, then wrap runs that share an annotation.
    let mut flat: Vec<(Option<&Annotation>, Value)> = vec![];
    for (range, m) in t.spans() {
        let seg = &t.text[range];
        if let Some(atom) = &m.inline {
            for _ in seg.chars() {
                let n = match atom {
                    InlineKind::Citation(a) => json!({ "type": "citation", "attrs": **a }),
                    InlineKind::Image(a) => json!({ "type": "image", "attrs": **a }),
                    InlineKind::Math(src) => node("math_inline", None, literal_nodes(&RichText::plain(src.as_str()))),
                    InlineKind::Other(v) => (**v).clone(),
                };
                // Zotero's `schemaTransform` leaves an image no marks and any other node but text no `code` mark.
                let n = match atom {
                    InlineKind::Other(_) => n,
                    InlineKind::Image(_) => n,
                    _ => with_marks(n, &Marks { code: false, ..m.clone() }),
                };
                flat.push((None, n));
            }
            continue;
        }
        let ann = m.annotation.as_ref();
        let mut plain = m.clone();
        plain.annotation = None;
        for (i, line) in seg.split('\n').enumerate() {
            if i > 0 {
                flat.push((ann, with_marks(json!({ "type": "hardBreak" }), &Marks { code: false, ..plain.clone() })));
            }
            if line.is_empty() {
                continue;
            }
            let n = with_marks(json!({ "type": "text", "text": line }), &plain);
            // Marks that differ only in what `code` excludes come out equal.
            match flat.last_mut() {
                Some((a, last)) if a.map(|a| a.id) == ann.map(|a| a.id) && last["type"] == "text" && last["marks"] == n["marks"] => {
                    let joined = format!("{}{line}", last["text"].as_str().unwrap_or(""));
                    last["text"] = joined.into();
                }
                _ => flat.push((ann, n)),
            }
        }
    }
    let mut out = vec![];
    let mut it = flat.into_iter().peekable();
    while let Some((ann, n)) = it.next() {
        let Some(a) = ann else {
            out.push(n);
            continue;
        };
        let mut kids = vec![n];
        while let Some((_, k)) = it.next_if(|(x, _)| x.is_some_and(|x| x.id == a.id)) {
            kids.push(k);
        }
        let ty = if a.kind == AnnotationKind::Highlight { "highlight" } else { "underline_annotation" };
        out.push(with_outer_marks(node(ty, (!a.attrs.is_null()).then(|| (*a.attrs).clone()), kids), a));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::core::{Core, Pos, Selection};

    const PARA: &str = r#""attrs":{"indent":null,"align":null,"dir":null}"#;

    fn para(content: &str) -> String {
        let content = if content.is_empty() { String::new() } else { format!(r#","content":[{content}]"#) };
        format!(r#"{{"type":"paragraph",{PARA}{content}}}"#)
    }

    fn doc(blocks: &[String]) -> Value {
        serde_json::from_str(&format!(r#"{{"type":"doc","content":[{}]}}"#, blocks.join(","))).unwrap()
    }

    fn text(s: &str, marks: &str) -> String {
        let marks = if marks.is_empty() { String::new() } else { format!(r#","marks":[{marks}]"#) };
        format!(r#"{{"type":"text","text":{s:?}{marks}}}"#)
    }

    fn round_trip(v: &Value) -> Value {
        let out = to_pm(&from_pm(v).unwrap());
        assert_eq!(serde_json::to_string_pretty(&out).unwrap(), serde_json::to_string_pretty(v).unwrap());
        out
    }

    #[test]
    fn every_inline_kind_round_trips() {
        let marks = r##"{"type":"strong"},{"type":"em"},{"type":"underline","attrs":{"color":"red"}},{"type":"strike"},{"type":"subsup","attrs":{"type":"sup"}},{"type":"textColor","attrs":{"color":"#f00"}},{"type":"backgroundColor","attrs":{"color":"#ffd40080"}},{"type":"link","attrs":{"href":"https://x.org","title":"t"}}"##;
        let ann = r#""attrs":{"annotation":{"annotationKey":"K","position":{"rects":[[1.5,2,3,4]]},"extra":[1,{"a":null}]}}"#;
        let body = [
            text("plain ", ""),
            text("all marks", marks),
            text("code", r#"{"type":"code"}"#),
            r#"{"type":"hardBreak"}"#.into(),
            r#"{"type":"citation","attrs":{"nodeID":"N","version":0,"citation":{"citationItems":[{"uris":["u"],"locator":"4"}],"properties":{"noteIndex":0}}}}"#.into(),
            r#"{"type":"image","attrs":{"nodeID":"I","src":"data:x","alt":"","title":null,"width":3,"height":null,"attachmentKey":"K","originalSrc":null,"tempSrc":null,"annotation":null}}"#.into(),
            r#"{"type":"math_inline","content":[{"type":"text","text":"x^2"}]}"#.into(),
            format!(r#"{{"type":"highlight",{ann},"content":[{},{{"type":"hardBreak"}},{}]}}"#, text("hi ", ""), text("bold", r#"{"type":"strong"}"#)),
            format!(r#"{{"type":"underline_annotation",{ann},"content":[{}]}}"#, text("under", "")),
        ];
        let v = doc(&[para(&body.join(","))]);
        let out = round_trip(&v);
        // Equal marks come out in Zotero's schema order whatever they were read in.
        let m = &out["content"][0]["content"][1]["marks"];
        let order: Vec<&str> = m.as_array().unwrap().iter().map(|m| m["type"].as_str().unwrap()).collect();
        assert_eq!(order, ["strong", "em", "underline", "strike", "subsup", "textColor", "backgroundColor", "link"]);
    }

    #[test]
    fn every_block_kind_round_trips() {
        let h = r#"{"type":"heading","attrs":{"level":3,"indent":2,"align":"center","dir":"rtl","id":"h-1"},"content":[{"type":"text","text":"T"}]}"#;
        let li = |s: &str| format!(r#"{{"type":"listItem","content":[{}]}}"#, para(&text(s, "")));
        let v = doc(&[
            h.into(),
            format!(r#"{{"type":"paragraph","attrs":{{"indent":1,"align":"right","dir":"ltr"}},"content":[{}]}}"#, text("indented", "")),
            para(""),
            format!(r#"{{"type":"blockquote","content":[{},{{"type":"blockquote","content":[{}]}}]}}"#, para(&text("q", "")), para(&text("nested", ""))),
            r#"{"type":"codeBlock","attrs":{"dir":"ltr","indent":null},"content":[{"type":"text","text":"a\n  b"}]}"#.into(),
            r#"{"type":"math_display","content":[{"type":"text","text":"\\int x"}]}"#.into(),
            r#"{"type":"math_display"}"#.into(),
            r#"{"type":"horizontalRule"}"#.into(),
            format!(r#"{{"type":"bulletList","attrs":{{"dir":"rtl"}},"content":[{},{}]}}"#, li("a"), li("b")),
            format!(r#"{{"type":"bulletList","attrs":{{"dir":null}},"content":[{}]}}"#, li("adjacent list")),
            format!(r#"{{"type":"orderedList","attrs":{{"order":4,"dir":null}},"content":[{},{}]}}"#, li("four"), li("five")),
            format!(r#"{{"type":"orderedList","attrs":{{"order":1,"dir":null}},"content":[{}]}}"#, li("one")),
            r#"{"type":"mystery","attrs":{"k":[1,2]},"content":[{"type":"text","text":"?"}]}"#.into(),
        ]);
        round_trip(&v);
        let d = from_pm(&v).unwrap();
        assert!(matches!(d.blocks[0].kind, BlockKind::Heading { level: 3 }));
        assert!(matches!(d.blocks.last().unwrap().kind, BlockKind::Raw(_)));
        assert!(d.blocks.iter().any(|b| matches!(b.kind, BlockKind::Math) && b.text.text == "\\int x"));
    }

    #[test]
    fn list_items_hold_blocks_after_their_first_paragraph() {
        let item = format!(
            r#"{{"type":"listItem","content":[{},{{"type":"bulletList","attrs":{{"dir":null}},"content":[{{"type":"listItem","content":[{}]}}]}},{{"type":"blockquote","content":[{}]}}]}}"#,
            para(&text("parent", "")),
            para(&text("kid", "")),
            para(&text("quoted", ""))
        );
        let v = doc(&[format!(r#"{{"type":"bulletList","attrs":{{"dir":null}},"content":[{item}]}}"#)]);
        round_trip(&v);
        let d = from_pm(&v).unwrap();
        assert_eq!(d.blocks.len(), 1);
        assert_eq!(d.blocks[0].text.text, "parent");
        assert_eq!(d.blocks[0].children.len(), 2);
        // An item that starts with something other than a paragraph.
        let odd = doc(&[r#"{"type":"bulletList","attrs":{"dir":null},"content":[{"type":"listItem","content":[{"type":"horizontalRule"}]}]}"#.into()]);
        round_trip(&odd);
    }

    #[test]
    fn tables_keep_spans_widths_headers_and_backgrounds() {
        let cell = |ty: &str, cs: u32, rs: u32, w: &str, bg: &str, t: &str| {
            format!(r#"{{"type":"{ty}","attrs":{{"colspan":{cs},"rowspan":{rs},"colwidth":{w},"background":{bg}}},"content":[{}]}}"#, para(&text(t, "")))
        };
        let rows = [
            format!(r#"{{"type":"table_row","content":[{},{},{}]}}"#, cell("table_header", 1, 1, "[100]", "null", "A"), cell("table_header", 2, 1, "[80,60]", r##""#e6f0ff""##, "BC"), cell("table_header", 1, 1, "null", "null", "D")),
            format!(r#"{{"type":"table_row","content":[{},{}]}}"#, cell("table_header", 1, 2, "[100]", "null", "row head"), cell("table_cell", 3, 1, "[80,60,10]", "null", "wide")),
            format!(r#"{{"type":"table_row","content":[{},{},{}]}}"#, cell("table_cell", 1, 1, "null", "null", "tail"), cell("table_cell", 1, 1, "null", "null", "t2"), cell("table_cell", 1, 1, "null", "null", "t3")),
        ];
        let v = doc(&[format!(r#"{{"type":"table","content":[{}]}}"#, rows.join(","))]);
        round_trip(&v);
        let d = from_pm(&v).unwrap();
        let BlockKind::Table(t) = &d.blocks[0].kind else { panic!() };
        assert_eq!((t.rows.len(), t.ncols(), t.header_rows, t.header_col), (3, 4, 1, true));
        assert!(t.rows[2][0].is_covered());
        assert_eq!(t.col_widths[..3], [100., 80., 60.]);
    }

    #[test]
    fn unknown_inline_nodes_and_empty_math_survive() {
        let v = doc(&[para(&format!(r#"{},{{"type":"widget","attrs":{{"a":1}}}},{{"type":"math_inline"}}"#, text("x", "")))]);
        round_trip(&v);
    }

    #[test]
    fn adjacent_text_with_equal_marks_merges_and_empty_documents_load() {
        let v = doc(&[para(&format!("{},{}", text("ab", r#"{"type":"strong"}"#), text("cd", r#"{"type":"strong"}"#)))]);
        let out = to_pm(&from_pm(&v).unwrap());
        assert_eq!(out["content"][0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(out["content"][0]["content"][0]["text"], "abcd");
        let empty = from_pm(&json!({ "type": "doc" })).unwrap();
        assert_eq!(empty.blocks.len(), 1);
        assert!(from_pm(&json!({ "type": "paragraph" })).is_err());
    }

    #[test]
    fn adjacent_annotations_with_equal_attrs_stay_separate() {
        let ann = r#""attrs":{"annotation":{"annotationKey":"K"}}"#;
        let hl = |t: &str| format!(r#"{{"type":"highlight",{ann},"content":[{}]}}"#, text(t, ""));
        let v = doc(&[para(&format!("{},{}", hl("one"), hl("two")))]);
        round_trip(&v);
    }

    #[test]
    fn code_mark_excludes_other_marks_on_output() {
        let mut d = from_pm(&doc(&[para(&text("x", r#"{"type":"strong"}"#))])).unwrap();
        d.blocks[0].text.update_marks(0..1, |m| m.code = true);
        let out = to_pm(&d);
        assert_eq!(out["content"][0]["content"][0]["marks"], json!([{ "type": "code" }]));
    }

    /// Editing next to a citation, an image and a highlight never rewrites their attrs.
    #[test]
    fn edits_around_atoms_and_annotations_leave_their_attrs_untouched() {
        let cit = r#"{"type":"citation","attrs":{"nodeID":"N","version":0,"citation":{"citationItems":[{"uris":["u"],"locator":"4"}],"properties":{"noteIndex":0}}}}"#;
        let ann = r##""attrs":{"annotation":{"annotationKey":"K","position":{"pageIndex":3,"rects":[[100.5,200.25,300.75,215]]},"color":"#ffd400"}}"##;
        let hl = format!(r#"{{"type":"highlight",{ann},"content":[{}]}}"#, text("marked", ""));
        let v = doc(&[para(&format!("{},{cit},{hl},{}", text("before ", ""), text(" after", "")))]);
        let mut c = Core::new(from_pm(&v).unwrap());
        let b = c.doc.blocks[0].id;
        let len = c.len_of(b);
        // Type at both ends of the atom and the annotation, backspace around, undo and redo.
        for off in [7, 10, 16, len] {
            c.sel = Selection::caret(Pos::new(b, off));
            c.insert_text("Z");
            c.backspace();
        }
        c.sel = Selection::caret(Pos::new(b, 0));
        c.insert_text("Hello ");
        c.sel = Selection { anchor: Pos::new(b, 0), head: Pos::new(b, c.len_of(b)) };
        c.toggle_mark(|m| m.bold, |m, v| m.bold = v);
        let out = to_pm(&c.doc);
        let nodes = out["content"][0]["content"].as_array().unwrap();
        let find = |ty: &str| nodes.iter().find(|n| n["type"] == ty).unwrap().clone();
        let orig = &v["content"][0]["content"];
        assert_eq!(find("citation")["attrs"], orig[1]["attrs"]);
        assert_eq!(find("highlight")["attrs"], orig[2]["attrs"]);
        assert_eq!(find("highlight")["content"][0]["text"], "marked");
        c.undo();
        c.redo();
        let again = to_pm(&c.doc);
        let nodes = again["content"][0]["content"].as_array().unwrap();
        assert_eq!(nodes.iter().find(|n| n["type"] == "citation").unwrap()["attrs"], orig[1]["attrs"]);
    }

    #[test]
    fn typed_text_never_joins_an_annotation_or_atom() {
        let ann = r#""attrs":{"annotation":{"annotationKey":"K"}}"#;
        let hl = format!(r#"{{"type":"highlight",{ann},"content":[{}]}}"#, text("mark", ""));
        let v = doc(&[para(&format!("{hl},{}", r#"{"type":"math_inline","content":[{"type":"text","text":"x"}]}"#))]);
        let mut c = Core::new(from_pm(&v).unwrap());
        let b = c.doc.blocks[0].id;
        c.sel = Selection::caret(Pos::new(b, 4));
        c.insert_text("A");
        c.sel = Selection::caret(Pos::new(b, c.len_of(b)));
        c.insert_text("B");
        let out = to_pm(&c.doc);
        let kinds: Vec<&str> = out["content"][0]["content"].as_array().unwrap().iter().map(|n| n["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["highlight", "text", "math_inline", "text"]);
    }
}
