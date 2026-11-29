//! What the note editor does to a freshly parsed note before showing it: `schemaTransform`, prosemirror-tables' `fixTables`,
//! and `Metadata.deleteUnusedCitationItems` (see `note-editor/src/core/schema/transformer.js`, `metadata.js`).

use super::js;
use super::schema::{schema, PNode, Schema};
use serde_json::Value;

// ------------------------------------------------------------------------------------------ schemaTransform

/// An image keeps no marks; no other non-text node keeps the `code` mark.
pub fn schema_transform(n: &mut PNode) {
    let s = schema();
    let code = s.mark_id("code");
    let image = s.node_id("image");
    if n.ty == image {
        n.marks.clear();
    } else if !n.is_text() && n.marks.iter().any(|m| m.ty == code) {
        // `tr.removeMark(pos, pos + 1, code)`: also takes the mark off an annotation or inline maths (checked against the editor)
        n.marks.retain(|m| m.ty != code);
    }
    for c in &mut n.content {
        schema_transform(c);
    }
}

// ------------------------------------------------------------------------------------------ fixTables

fn num(v: Option<&Value>) -> f64 {
    v.and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
}

struct Problem {
    kind: Kind,
}

enum Kind {
    Collision { row: usize, cell: usize, n: i64 },
    Missing { row: usize, n: i64 },
    Overlong { cell: usize, n: i64 },
    ColWidth { cell: usize, colwidth: Vec<f64> },
    ZeroSized,
}

/// Run `fixTables` over every table of the document.
pub fn fix_tables(doc: &mut PNode) {
    let s = schema();
    fix_node(s, doc);
}

fn fix_node(s: &Schema, n: &mut PNode) {
    for c in &mut n.content {
        fix_node(s, c);
    }
    let table = s.node_id("table");
    let mut i = 0;
    while i < n.content.len() {
        if n.content[i].ty == table && fix_table(s, &mut n.content[i]) {
            n.content.remove(i);
            continue;
        }
        i += 1;
    }
    if n.content.is_empty() && !s.nodes[n.ty].is_leaf && !s.nodes[n.ty].is_text && !s.valid_end(s.start(n.ty)) {
        if let Some(fill) = s.fill_before(s.start(n.ty), &[], true) {
            n.content = fill;
        }
    }
}

fn cell_span(c: &PNode) -> (f64, f64) {
    (num(c.attrs.get("colspan")), num(c.attrs.get("rowspan")))
}

fn find_width(rows: &[PNode]) -> i64 {
    let mut width: i64 = -1;
    let mut has_row_span = false;
    for (row, row_node) in rows.iter().enumerate() {
        let mut row_width: f64 = 0.0;
        if has_row_span {
            for (j, prev) in rows.iter().enumerate().take(row) {
                for cell in &prev.content {
                    let (cs, rs) = cell_span(cell);
                    if j as f64 + rs > row as f64 {
                        row_width += cs;
                    }
                }
            }
        }
        for cell in &row_node.content {
            let (cs, rs) = cell_span(cell);
            row_width += cs;
            if rs > 1.0 {
                has_row_span = true;
            }
        }
        let rw = if row_width.is_nan() { 0 } else { row_width as i64 };
        if width == -1 {
            width = rw;
        } else if width != rw {
            width = width.max(rw);
        }
    }
    width
}

/// Returns true when the table has to be deleted (zero-sized).
fn fix_table(s: &Schema, table: &mut PNode) -> bool {
    let rows = &table.content;
    let height = rows.len();
    let width = find_width(rows).max(0) as usize;
    let mut map = vec![0usize; width * height];
    let mut map_pos = 0usize;
    let mut problems: Vec<Problem> = vec![];
    let mut col_widths: Vec<Option<(f64, i64)>> = vec![None; width];
    // cell ids are 1-based in document order; `locate[id-1]` is (row, index)
    let mut locate: Vec<(usize, usize)> = vec![];
    for (row, row_node) in rows.iter().enumerate() {
        let mut i = 0;
        loop {
            while map_pos < map.len() && map[map_pos] != 0 {
                map_pos += 1;
            }
            if i == row_node.content.len() {
                break;
            }
            let cell = &row_node.content[i];
            locate.push((row, i));
            let id = locate.len();
            let (colspan, rowspan) = cell_span(cell);
            let colwidth = cell.attrs.get("colwidth").and_then(|v| v.as_array());
            let mut h = 0usize;
            while (h as f64) < rowspan {
                if h + row >= height {
                    problems.push(Problem { kind: Kind::Overlong { cell: id, n: (rowspan - h as f64) as i64 } });
                    break;
                }
                let start = map_pos + h * width;
                let mut w = 0usize;
                while (w as f64) < colspan {
                    match map.get(start + w) {
                        Some(0) => map[start + w] = id,
                        _ => problems.push(Problem { kind: Kind::Collision { row, cell: id, n: (colspan - w as f64) as i64 } }),
                    }
                    let col_w = colwidth.and_then(|c| c.get(w)).and_then(|v| v.as_f64()).unwrap_or(0.0);
                    if col_w != 0.0 && width > 0 {
                        let wi = (start + w) % width;
                        match col_widths[wi] {
                            None => col_widths[wi] = Some((col_w, 1)),
                            Some((prev, count)) => {
                                if prev != col_w && count == 1 {
                                    col_widths[wi] = Some((col_w, 1));
                                } else if prev == col_w {
                                    col_widths[wi] = Some((prev, count + 1));
                                }
                            }
                        }
                    }
                    w += 1;
                }
                h += 1;
            }
            map_pos += if colspan.is_nan() { 0 } else { colspan as usize };
            i += 1;
        }
        let expected = (row + 1) * width;
        let mut missing = 0;
        while map_pos < expected {
            if map.get(map_pos) == Some(&0) {
                missing += 1;
            }
            map_pos += 1;
        }
        if missing > 0 {
            problems.push(Problem { kind: Kind::Missing { row, n: missing } });
        }
    }
    if width == 0 || height == 0 {
        problems.push(Problem { kind: Kind::ZeroSized });
    }
    if col_widths.iter().any(|c| c.is_some_and(|(_, count)| (count as usize) < height)) {
        // findBadColWidths
        let mut seen = vec![false; locate.len() + 1];
        let mut mismatches = vec![];
        for (i, &id) in map.iter().enumerate() {
            if id == 0 || seen[id] {
                continue;
            }
            seen[id] = true;
            let (r, ci) = locate[id - 1];
            let cell = &rows[r].content[ci];
            let (colspan, _) = cell_span(cell);
            let cw = cell.attrs.get("colwidth").and_then(|v| v.as_array());
            let mut updated: Option<Vec<f64>> = None;
            let mut j = 0usize;
            while (j as f64) < colspan {
                let col = (i + j) % width;
                if let Some((colw, _)) = col_widths[col] {
                    let cur = cw.and_then(|c| c.get(j)).and_then(|v| v.as_f64());
                    if cw.is_none() || cur != Some(colw) {
                        let u = updated.get_or_insert_with(|| match cw {
                            Some(c) => c.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect(),
                            None => vec![0.0; colspan as usize],
                        });
                        if u.len() <= j {
                            u.resize(j + 1, 0.0);
                        }
                        u[j] = colw;
                    }
                }
                j += 1;
            }
            if let Some(u) = updated {
                mismatches.push(Problem { kind: Kind::ColWidth { cell: id, colwidth: u } });
            }
        }
        // `problems.unshift` for each: they end up first, in reverse order of discovery
        mismatches.reverse();
        mismatches.append(&mut problems);
        problems = mismatches;
    }
    if problems.is_empty() {
        return false;
    }
    let mut must_add = vec![0i64; height];
    let rows = &mut table.content;
    for p in &problems {
        match &p.kind {
            Kind::Collision { row, cell, n } => {
                let (r, ci) = locate[cell - 1];
                let attrs = &mut rows[r].content[ci].attrs;
                let colspan = attrs.get("colspan").and_then(|v| v.as_f64()).unwrap_or(1.0);
                let rowspan = attrs.get("rowspan").and_then(|v| v.as_f64()).unwrap_or(1.0);
                for j in 0..(rowspan as usize) {
                    if let Some(m) = must_add.get_mut(row + j) {
                        *m += n;
                    }
                }
                // removeColSpan(attrs, colspan - n, n)
                attrs.insert("colspan".into(), js::number_value(Some(colspan - *n as f64)));
                if let Some(Value::Array(w)) = attrs.get_mut("colwidth") {
                    let at = (colspan as i64 - n).max(0) as usize;
                    let end = (at + *n as usize).min(w.len());
                    if at < w.len() {
                        w.drain(at..end);
                    }
                    if !w.iter().any(|x| x.as_f64().is_some_and(|f| f > 0.0)) {
                        attrs.insert("colwidth".into(), Value::Null);
                    }
                }
            }
            Kind::Missing { row, n } => must_add[*row] += n,
            Kind::Overlong { cell, n } => {
                let (r, ci) = locate[cell - 1];
                let attrs = &mut rows[r].content[ci].attrs;
                let rs = attrs.get("rowspan").and_then(|v| v.as_f64()).unwrap_or(1.0);
                attrs.insert("rowspan".into(), js::number_value(Some(rs - *n as f64)));
            }
            Kind::ColWidth { cell, colwidth } => {
                let (r, ci) = locate[cell - 1];
                rows[r].content[ci].attrs.insert("colwidth".into(), Value::Array(colwidth.iter().map(|n| js::number_value(Some(*n))).collect()));
            }
            Kind::ZeroSized => return true,
        }
    }
    let first = must_add.iter().position(|m| *m != 0);
    let last = must_add.iter().rposition(|m| *m != 0);
    for i in 0..height {
        let add = must_add[i];
        if add > 0 {
            let role = rows[i].content.first().map(|c| c.ty).unwrap_or_else(|| s.node_id("table_cell"));
            let nodes: Vec<PNode> = (0..add).filter_map(|_| s.create_and_fill(role)).collect();
            let at_start = (i == 0 || first == Some(i.wrapping_sub(1))) && last == Some(i);
            if at_start {
                rows[i].content.splice(0..0, nodes);
            } else {
                rows[i].content.extend(nodes);
            }
        }
    }
    false
}

// ------------------------------------------------------------------------------------------ metadata

/// `uris.includes(uri)` for the `uris` of a citation item: arrays and strings have `includes`; None when JS throws.
fn includes(uris: Option<&Value>, uri: &Value) -> Option<bool> {
    match uris? {
        Value::Array(a) => Some(a.iter().any(|x| x == uri)),
        Value::String(s) => Some(match uri {
            Value::String(u) => s.contains(u.as_str()),
            v => s.contains(&js::to_string(v)),
        }),
        _ => None,
    }
}

/// `this._citationItems.find(item => item.uris.some(uri => uris.includes(uri)))`: Err where JS throws.
pub fn find_item(items: &[Value], uris: Option<&Value>) -> Result<Option<usize>, ()> {
    for (i, item) in items.iter().enumerate() {
        let list = match item.get("uris") {
            Some(Value::Array(a)) => a,
            _ => return Err(()),
        };
        for uri in list {
            if includes(uris, uri).ok_or(())? {
                return Ok(Some(i));
            }
        }
    }
    Ok(None)
}

/// The citation items (as JSON values) a node refers to, or None when it has none (JS `citationItems` falsy);
/// Err for what `for...of` cannot iterate.
fn node_citation_items(attrs: &serde_json::Map<String, Value>) -> Option<Vec<Option<Value>>> {
    let citation = attrs.get("citation").filter(|v| js::truthy(v));
    let items: Option<&Value> = match citation {
        Some(c) => c.get("citationItems"),
        None => attrs.get("annotation").filter(|v| js::truthy(v)).and_then(|a| a.get("citationItem")),
    };
    let wrap_single = citation.is_none();
    let items = items.filter(|v| js::truthy(v))?;
    if wrap_single {
        return Some(vec![Some(items.clone())]);
    }
    match items {
        Value::Array(a) => Some(a.iter().map(|x| Some(x.clone())).collect()),
        Value::String(s) => Some(s.chars().map(|c| Some(Value::String(c.to_string()))).collect()),
        // not iterable: the loop throws before the first item
        _ => Some(vec![None]),
    }
}

/// `Metadata.deleteUnusedCitationItems`: drop the items no citation or annotation of `doc` points at.
pub fn delete_unused_citation_items(doc: &PNode, items: &mut Vec<Value>) {
    let mut used = vec![false; items.len()];
    fn walk(n: &PNode, items: &[Value], used: &mut [bool]) {
        if let Some(list) = node_citation_items(&n.attrs) {
            for ci in list {
                // a non-iterable `citationItems`, or a null item (destructuring throws): the rest of the node is skipped
                let Some(ci) = ci else { break };
                if ci.is_null() {
                    break;
                }
                let uris = ci.get("uris");
                match find_item(items, uris) {
                    Ok(Some(i)) => used[i] = true,
                    Ok(None) => {}
                    Err(()) => break,
                }
            }
        }
        for c in &n.content {
            walk(c, items, used);
        }
    }
    walk(doc, items, &mut used);
    let mut i = items.len();
    while i > 0 {
        i -= 1;
        if !used[i] {
            items.remove(i);
        }
    }
}
