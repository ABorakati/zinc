//! Bounded union-find ruled-lattice and `booktabs` academic table extraction
//! with Markdown, CSV (RFC 4180), TSV, and HTML exporters.

use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro_interpret::InterpreterCache;
use serde::{Deserialize, Serialize};
use zn_base::error::CoreResult;

use crate::pdf_hayro::{RawWord, extract_page_rules_and_words, load_pdf, page_range_indices};

const MAX_LATTICE_CELLS: usize = 100_000;
const MAX_LATTICE_OPS: usize = 2_000_000;
const SNAP_TOL: f32 = 2.5;
const MIN_BOOKTABS_WIDTH: f32 = 36.0;

/// Supported output formats for extracted tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TableFormat {
    #[default]
    Markdown,
    Csv,
    Tsv,
    Html,
}

/// A single cell inside an extracted table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedTableCell {
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub text: String,
    pub is_header: bool,
}

/// A structured table extracted from a PDF page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedTable {
    /// 1-based page number.
    pub page_number: u32,
    /// Top-left normalized `[x, y, w, h]` table bounding box on the page.
    pub rect: [f32; 4],
    pub rows: usize,
    pub cols: usize,
    /// True when detected from vector grid rules; false when detected from `booktabs` horizontal rules / column alignment.
    pub ruled_lattice: bool,
    pub cells: Vec<ExtractedTableCell>,
}

impl ExtractedTable {
    fn dense_grid(&self) -> Vec<Vec<&str>> {
        let mut grid = vec![vec![""; self.cols]; self.rows];
        for cell in &self.cells {
            if cell.row < self.rows && cell.col < self.cols {
                grid[cell.row][cell.col] = cell.text.as_str();
            }
        }
        grid
    }

    pub fn to_markdown(&self) -> String {
        if self.rows == 0 || self.cols == 0 {
            return String::new();
        }
        let grid = self.dense_grid();
        let mut out = String::new();
        for (ri, row) in grid.iter().enumerate() {
            out.push('|');
            for val in row {
                let escaped = val.replace('\r', "").replace('\n', " ").replace('|', "\\|");
                out.push(' ');
                out.push_str(escaped.trim());
                out.push_str(" |");
            }
            out.push('\n');
            if ri == 0 {
                out.push('|');
                for _ in 0..self.cols {
                    out.push_str(" --- |");
                }
                out.push('\n');
            }
        }
        if out.ends_with('\n') {
            out.pop();
        }
        out
    }

    pub fn to_csv(&self) -> String {
        if self.rows == 0 || self.cols == 0 {
            return String::new();
        }
        let grid = self.dense_grid();
        let mut out = String::new();
        for (ri, row) in grid.iter().enumerate() {
            if ri > 0 {
                out.push('\n');
            }
            for (ci, val) in row.iter().enumerate() {
                if ci > 0 {
                    out.push(',');
                }
                if val.contains([',', '"', '\n', '\r']) {
                    out.push('"');
                    for ch in val.chars() {
                        if ch == '"' {
                            out.push('"');
                        }
                        out.push(ch);
                    }
                    out.push('"');
                } else {
                    out.push_str(val);
                }
            }
        }
        out
    }

    pub fn to_tsv(&self) -> String {
        if self.rows == 0 || self.cols == 0 {
            return String::new();
        }
        let grid = self.dense_grid();
        let mut out = String::new();
        for (ri, row) in grid.iter().enumerate() {
            if ri > 0 {
                out.push('\n');
            }
            for (ci, val) in row.iter().enumerate() {
                if ci > 0 {
                    out.push('\t');
                }
                for ch in val.chars() {
                    if matches!(ch, '\t' | '\n' | '\r') {
                        out.push(' ');
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
        out
    }

    pub fn to_html(&self) -> String {
        if self.rows == 0 || self.cols == 0 {
            return String::new();
        }
        let mut by_row: Vec<Vec<&ExtractedTableCell>> = vec![Vec::new(); self.rows];
        let mut covered = vec![vec![false; self.cols]; self.rows];
        for cell in &self.cells {
            if cell.row < self.rows && cell.col < self.cols {
                by_row[cell.row].push(cell);
            }
        }
        for row_cells in &mut by_row {
            row_cells.sort_by_key(|c| c.col);
        }

        let header_rows = (0..self.rows)
            .take_while(|&r| !by_row[r].is_empty() && by_row[r].iter().all(|c| c.is_header))
            .count();

        let mut out = String::from("<table>\n");
        let write_row = |out: &mut String,
                         r: usize,
                         cells: &[&ExtractedTableCell],
                         covered: &mut [Vec<bool>],
                         use_th: bool| {
            out.push_str("  <tr>");
            for cell in cells {
                if covered[r][cell.col] {
                    continue;
                }
                let rs = cell.row_span.max(1).min(covered.len() - r);
                let cs = cell.col_span.max(1).min(covered[r].len() - cell.col);
                for dr in 0..rs {
                    for dc in 0..cs {
                        covered[r + dr][cell.col + dc] = true;
                    }
                }
                let tag = if use_th || cell.is_header { "th" } else { "td" };
                out.push('<');
                out.push_str(tag);
                if rs > 1 {
                    out.push_str(&format!(" rowspan=\"{rs}\""));
                }
                if cs > 1 {
                    out.push_str(&format!(" colspan=\"{cs}\""));
                }
                out.push('>');
                push_html_escaped(out, &cell.text);
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
            out.push_str("</tr>\n");
        };

        if header_rows > 0 {
            out.push_str("<thead>\n");
            for (r, cells) in by_row.iter().enumerate().take(header_rows) {
                write_row(&mut out, r, cells, &mut covered, true);
            }
            out.push_str("</thead>\n");
        }
        if header_rows < self.rows {
            out.push_str("<tbody>\n");
            for (r, cells) in by_row.iter().enumerate().skip(header_rows) {
                write_row(&mut out, r, cells, &mut covered, false);
            }
            out.push_str("</tbody>\n");
        }
        out.push_str("</table>");
        out
    }

    pub fn format(&self, fmt: TableFormat) -> String {
        match fmt {
            TableFormat::Markdown => self.to_markdown(),
            TableFormat::Csv => self.to_csv(),
            TableFormat::Tsv => self.to_tsv(),
            TableFormat::Html => self.to_html(),
        }
    }
}

fn push_html_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Seg {
    at: f32,
    a: f32,
    b: f32,
}

fn merge_segs(mut segs: Vec<Seg>) -> Vec<Seg> {
    segs.sort_by(|p, q| p.at.total_cmp(&q.at).then_with(|| p.a.total_cmp(&q.a)));
    let mut out: Vec<Seg> = Vec::new();
    for s in segs {
        if let Some(m) = out.iter_mut().rev().take(12).find(|m| {
            (m.at - s.at).abs() <= SNAP_TOL && s.a <= m.b + SNAP_TOL && s.b >= m.a - SNAP_TOL
        }) {
            m.a = m.a.min(s.a);
            m.b = m.b.max(s.b);
            continue;
        }
        out.push(s);
    }
    out
}

fn cluster_coords(mut v: Vec<f32>, tol: f32) -> Vec<f32> {
    v.sort_by(f32::total_cmp);
    let mut out: Vec<(f32, usize)> = Vec::new();
    for x in v {
        if let Some((sum, count)) = out.last_mut() {
            if x - (*sum / *count as f32) <= tol {
                *sum += x;
                *count += 1;
                continue;
            }
        }
        out.push((x, 1));
    }
    out.into_iter().map(|(sum, count)| sum / count as f32).collect()
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        if ra < rb {
            parent[rb] = ra;
        } else {
            parent[ra] = rb;
        }
    }
}

fn join_cell_words(mut ws: Vec<&RawWord>) -> String {
    if ws.is_empty() {
        return String::new();
    }
    ws.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.x0.total_cmp(&b.x0)));
    let mut out = String::new();
    let mut prev_line: Option<u32> = None;
    for w in ws {
        let t = w.text.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            let line_changed = prev_line.is_some_and(|l| l != w.line);
            let dehyph = line_changed
                && out.ends_with('-')
                && out.len() >= 2
                && out[..out.len() - 1]
                    .chars()
                    .last()
                    .is_some_and(char::is_alphabetic)
                && t.chars().next().is_some_and(char::is_lowercase);
            if dehyph {
                out.pop();
            } else {
                out.push(' ');
            }
        }
        out.push_str(t);
        prev_line = Some(w.line);
    }
    out
}

fn norm_rect(x0: f32, y0: f32, x1: f32, y1: f32, pw: f32, ph: f32) -> [f32; 4] {
    let nx = (x0 / pw).clamp(0.0, 1.0);
    let ny = (y0 / ph).clamp(0.0, 1.0);
    let nw = ((x1 - x0).max(0.0) / pw).clamp(0.0, 1.0 - nx);
    let nh = ((y1 - y0).max(0.0) / ph).clamp(0.0, 1.0 - ny);
    [nx, ny, nw, nh]
}

fn h_covers_boundary(h_segs: &[&Seg], y: f32, x0: f32, x1: f32) -> bool {
    let span = (x1 - x0).max(1e-3);
    let mut covered = 0.0f32;
    for s in h_segs {
        if (s.at - y).abs() <= SNAP_TOL {
            let ox0 = s.a.max(x0);
            let ox1 = s.b.min(x1);
            if ox1 > ox0 {
                covered += ox1 - ox0;
            }
        }
    }
    covered >= span * 0.6
}

fn v_covers_boundary(v_segs: &[&Seg], x: f32, y0: f32, y1: f32) -> bool {
    let span = (y1 - y0).max(1e-3);
    let mut covered = 0.0f32;
    for s in v_segs {
        if (s.at - x).abs() <= SNAP_TOL {
            let oy0 = s.a.max(y0);
            let oy1 = s.b.min(y1);
            if oy1 > oy0 {
                covered += oy1 - oy0;
            }
        }
    }
    covered >= span * 0.6
}

/// Detector 1: Bounded union-find ruled lattice tables with `row_span` & `col_span`.
fn detect_lattice_tables(
    page_number: u32,
    pw: f32,
    ph: f32,
    hs: &[Seg],
    vs: &[Seg],
    words: &[RawWord],
    used_words: &mut [bool],
    used_hs: &mut [bool],
    out: &mut Vec<ExtractedTable>,
) {
    if hs.len() < 2 || vs.len() < 2 {
        return;
    }
    let total = hs.len() + vs.len();
    let mut parent: Vec<usize> = (0..total).collect();
    let mut ops = 0usize;

    // Sort vertical segment indices by x coordinate for bounded sweep intersection.
    let mut v_order: Vec<usize> = (0..vs.len()).collect();
    v_order.sort_by(|&a, &b| vs[a].at.total_cmp(&vs[b].at));

    'outer: for (hi, h) in hs.iter().enumerate() {
        let start = v_order.partition_point(|&vi| vs[vi].at < h.a - SNAP_TOL);
        for &vi in &v_order[start..] {
            ops += 1;
            if ops > MAX_LATTICE_OPS {
                break 'outer;
            }
            let v = vs[vi];
            if v.at > h.b + SNAP_TOL {
                break;
            }
            if v.a - SNAP_TOL <= h.at && h.at <= v.b + SNAP_TOL {
                uf_union(&mut parent, hi, hs.len() + vi);
            }
        }
    }

    // Collect connected components with >= 2 H rules and >= 2 V rules.
    let mut comp_h: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    let mut comp_v: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for hi in 0..hs.len() {
        let root = uf_find(&mut parent, hi);
        comp_h.entry(root).or_default().push(hi);
    }
    for vi in 0..vs.len() {
        let root = uf_find(&mut parent, hs.len() + vi);
        comp_v.entry(root).or_default().push(vi);
    }

    for (root, h_idxs) in comp_h {
        let Some(v_idxs) = comp_v.get(&root) else {
            continue;
        };
        if h_idxs.len() < 2 || v_idxs.len() < 2 {
            continue;
        }
        let h_segs: Vec<&Seg> = h_idxs.iter().map(|&i| &hs[i]).collect();
        let v_segs: Vec<&Seg> = v_idxs.iter().map(|&i| &vs[i]).collect();

        let ys = cluster_coords(h_segs.iter().map(|s| s.at).collect(), SNAP_TOL);
        let xs = cluster_coords(v_segs.iter().map(|s| s.at).collect(), SNAP_TOL);
        if ys.len() < 3 || xs.len() < 3 {
            continue;
        }
        let rows = ys.len() - 1;
        let cols = xs.len() - 1;
        if rows.saturating_mul(cols) > MAX_LATTICE_CELLS {
            continue;
        }

        // Bounded union-find across grid cells to recover merged row_span & col_span.
        let mut cell_parent: Vec<usize> = (0..rows * cols).collect();
        for r in 0..rows {
            for c in 0..cols {
                ops += 1;
                if ops > MAX_LATTICE_OPS {
                    return;
                }
                let idx = r * cols + c;
                if c + 1 < cols && !v_covers_boundary(&v_segs, xs[c + 1], ys[r], ys[r + 1]) {
                    uf_union(&mut cell_parent, idx, idx + 1);
                }
                if r + 1 < rows && !h_covers_boundary(&h_segs, ys[r + 1], xs[c], xs[c + 1]) {
                    uf_union(&mut cell_parent, idx, idx + cols);
                }
            }
        }

        // Compute row/col span bounds per merged cell root.
        let mut bounds: std::collections::HashMap<usize, (usize, usize, usize, usize)> =
            std::collections::HashMap::new();
        for r in 0..rows {
            for c in 0..cols {
                let cr = uf_find(&mut cell_parent, r * cols + c);
                bounds
                    .entry(cr)
                    .and_modify(|b| {
                        b.0 = b.0.min(r);
                        b.1 = b.1.min(c);
                        b.2 = b.2.max(r);
                        b.3 = b.3.max(c);
                    })
                    .or_insert((r, c, r, c));
            }
        }
        if bounds.len() < 2 {
            continue;
        }

        let mut cells = Vec::with_capacity(bounds.len());
        let mut non_empty = 0usize;
        let mut table_words = Vec::new();
        let mut sorted_bounds: Vec<(usize, usize, usize, usize)> = bounds.into_values().collect();
        sorted_bounds.sort_by_key(|&(r0, c0, _, _)| (r0, c0));

        for (r0, c0, r1, c1) in sorted_bounds {
            let cx0 = xs[c0] - 1.0;
            let cx1 = xs[c1 + 1] + 1.0;
            let cy0 = ys[r0] - 1.0;
            let cy1 = ys[r1 + 1] + 1.0;
            let mut cell_words = Vec::new();
            for (wi, w) in words.iter().enumerate() {
                if used_words[wi] || w.vertical {
                    continue;
                }
                let wx = (w.x0 + w.x1) * 0.5;
                let wy = (w.y0 + w.y1) * 0.5;
                if wx >= cx0 && wx <= cx1 && wy >= cy0 && wy <= cy1 {
                    cell_words.push(w);
                    table_words.push(wi);
                }
            }
            let text = join_cell_words(cell_words);
            if !text.is_empty() {
                non_empty += 1;
            }
            cells.push(ExtractedTableCell {
                row: r0,
                col: c0,
                row_span: r1 - r0 + 1,
                col_span: c1 - c0 + 1,
                text,
                is_header: r0 == 0,
            });
        }

        if non_empty < 2 {
            continue;
        }
        for wi in table_words {
            used_words[wi] = true;
        }
        for hi in h_idxs {
            used_hs[hi] = true;
        }

        out.push(ExtractedTable {
            page_number,
            rect: norm_rect(xs[0], ys[0], xs[cols], ys[rows], pw, ph),
            rows,
            cols,
            ruled_lattice: true,
            cells,
        });
    }
}

/// Group words into visual rows sorted top-to-bottom by baseline center.
fn group_visual_rows<'a>(words: &[(usize, &'a RawWord)]) -> Vec<(f32, Vec<(usize, &'a RawWord)>)> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut sorted = words.to_vec();
    sorted.sort_by(|a, b| {
        let ay = (a.1.y0 + a.1.y1) * 0.5;
        let by = (b.1.y0 + b.1.y1) * 0.5;
        ay.total_cmp(&by).then_with(|| a.1.x0.total_cmp(&b.1.x0))
    });
    let mut rows: Vec<(f32, f32, Vec<(usize, &'a RawWord)>)> = Vec::new();
    for item in sorted {
        let cy = (item.1.y0 + item.1.y1) * 0.5;
        let h = (item.1.y1 - item.1.y0).max(1.0);
        if let Some((rcy, max_h, rw)) = rows.last_mut() {
            if (cy - *rcy).abs() <= (*max_h).max(h) * 0.55 {
                let n = rw.len() as f32;
                *rcy = (*rcy * n + cy) / (n + 1.0);
                *max_h = (*max_h).max(h);
                rw.push(item);
                continue;
            }
        }
        rows.push((cy, h, vec![item]));
    }
    rows.into_iter()
        .map(|(cy, _, mut rw)| {
            rw.sort_by(|a, b| a.1.x0.total_cmp(&b.1.x0));
            (cy, rw)
        })
        .collect()
}

/// Infer table column X-intervals from aligned row words by merging overlapping
/// intervals with a conservative intra-cell gap tolerance.
fn infer_columns(rows: &[(f32, Vec<(usize, &RawWord)>)], median_h: f32) -> Vec<(f32, f32)> {
    let mut intervals: Vec<(f32, f32)> = Vec::new();
    for (_, rw) in rows {
        for &(_, w) in rw {
            intervals.push((w.x0, w.x1));
        }
    }
    if intervals.is_empty() {
        return Vec::new();
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let merge_gap = (median_h * 0.55).clamp(3.0, 8.0);
    let mut merged: Vec<(f32, f32)> = Vec::new();
    for (x0, x1) in intervals {
        if let Some(last) = merged.last_mut() {
            if x0 <= last.1 + merge_gap {
                last.1 = last.1.max(x1);
                continue;
            }
        }
        merged.push((x0, x1));
    }
    merged
}

fn assign_col(cols: &[(f32, f32)], x0: f32, x1: f32) -> usize {
    let cx = (x0 + x1) * 0.5;
    let mut best_idx = 0usize;
    let mut best_score = f32::NEG_INFINITY;
    for (ci, &(c0, c1)) in cols.iter().enumerate() {
        let overlap = x1.min(c1) - x0.max(c0);
        let score = if overlap > 0.0 {
            overlap
        } else {
            -(cx - (c0 + c1) * 0.5).abs()
        };
        if score > best_score {
            best_score = score;
            best_idx = ci;
        }
    }
    best_idx
}

fn median_word_height(rows: &[(f32, Vec<(usize, &RawWord)>)]) -> f32 {
    let mut hs: Vec<f32> = rows
        .iter()
        .flat_map(|(_, rw)| rw.iter().map(|(_, w)| (w.y1 - w.y0).max(1.0)))
        .collect();
    if hs.is_empty() {
        return 10.0;
    }
    hs.sort_by(f32::total_cmp);
    hs[hs.len() / 2]
}

/// Detector 2a: Academic `booktabs` 3-rule tables (`\toprule`, `\midrule`, `\bottomrule`,
/// no vertical rules).
fn detect_booktabs_tables(
    page_number: u32,
    pw: f32,
    ph: f32,
    hs: &[Seg],
    words: &[RawWord],
    used_words: &mut [bool],
    used_hs: &mut [bool],
    out: &mut Vec<ExtractedTable>,
) {
    let mut cands: Vec<(usize, Seg)> = hs
        .iter()
        .enumerate()
        .filter(|&(i, s)| !used_hs[i] && (s.b - s.a) >= MIN_BOOKTABS_WIDTH)
        .map(|(i, &s)| (i, s))
        .collect();
    if cands.len() < 3 {
        return;
    }
    cands.sort_by(|a, b| a.1.at.total_cmp(&b.1.at));

    // Group rules with matching horizontal spans (left/right edges within 14pt or IoU >= 0.75).
    let mut groups: Vec<Vec<(usize, Seg)>> = Vec::new();
    for item in cands {
        let s = item.1;
        let matches = groups.iter_mut().find(|g| {
            let ref_s = g[0].1;
            let inter = s.b.min(ref_s.b) - s.a.max(ref_s.a);
            let union = (s.b.max(ref_s.b) - s.a.min(ref_s.a)).max(1.0);
            let edge_match = (s.a - ref_s.a).abs() <= 14.0 && (s.b - ref_s.b).abs() <= 14.0;
            edge_match || inter / union >= 0.75
        });
        if let Some(g) = matches {
            g.push(item);
        } else {
            groups.push(vec![item]);
        }
    }

    for mut g in groups {
        if g.len() < 3 {
            continue;
        }
        g.sort_by(|a, b| a.1.at.total_cmp(&b.1.at));
        let top = g[0].1;
        let mid = g[1].1;
        let bot = g[g.len() - 1].1;
        if bot.at - top.at < 20.0 {
            continue;
        }

        let left = g.iter().map(|(_, s)| s.a).fold(f32::INFINITY, f32::min);
        let right = g.iter().map(|(_, s)| s.b).fold(f32::NEG_INFINITY, f32::max);

        let inside_words: Vec<(usize, &RawWord)> = words
            .iter()
            .enumerate()
            .filter(|&(wi, w)| {
                if used_words[wi] || w.vertical {
                    return false;
                }
                let wx = (w.x0 + w.x1) * 0.5;
                let wy = (w.y0 + w.y1) * 0.5;
                wx >= left - 4.0 && wx <= right + 4.0 && wy >= top.at - 2.0 && wy <= bot.at + 2.0
            })
            .collect();
        let rows = group_visual_rows(&inside_words);
        if rows.len() < 2 {
            continue;
        }

        let has_header_row = rows.iter().any(|(cy, _)| *cy < mid.at);
        let has_data_row = rows.iter().any(|(cy, _)| *cy > mid.at);
        if !has_header_row || !has_data_row {
            continue;
        }

        let data_rows: Vec<(f32, Vec<(usize, &RawWord)>)> = rows
            .iter()
            .filter(|(cy, _)| *cy > mid.at)
            .cloned()
            .collect();
        let median_h = median_word_height(&rows);
        // Prefer data rows for column inference so spanning header labels don't collapse columns.
        let cols = infer_columns(
            if data_rows.is_empty() { &rows } else { &data_rows },
            median_h,
        );
        if cols.len() < 2 {
            continue;
        }

        let mut cells = Vec::with_capacity(rows.len() * cols.len());
        for (ri, (cy, rw)) in rows.iter().enumerate() {
            let is_header = *cy < mid.at;
            let mut bucket: Vec<Vec<&RawWord>> = vec![Vec::new(); cols.len()];
            for &(_, w) in rw {
                let ci = assign_col(&cols, w.x0, w.x1);
                bucket[ci].push(w);
            }
            for (ci, b) in bucket.into_iter().enumerate() {
                cells.push(ExtractedTableCell {
                    row: ri,
                    col: ci,
                    row_span: 1,
                    col_span: 1,
                    text: join_cell_words(b),
                    is_header,
                });
            }
        }

        for &(wi, _) in &inside_words {
            used_words[wi] = true;
        }
        for &(hi, _) in &g {
            used_hs[hi] = true;
        }

        out.push(ExtractedTable {
            page_number,
            rect: norm_rect(left, top.at, right, bot.at, pw, ph),
            rows: rows.len(),
            cols: cols.len(),
            ruled_lattice: false,
            cells,
        });
    }
}

/// Detector 2b: Borderless aligned column tables (>= 3 rows with consistent gutters),
/// rejecting wide two-column prose blocks.
fn detect_borderless_tables(
    page_number: u32,
    pw: f32,
    ph: f32,
    words: &[RawWord],
    used_words: &mut [bool],
    out: &mut Vec<ExtractedTable>,
) {
    let remaining: Vec<(usize, &RawWord)> = words
        .iter()
        .enumerate()
        .filter(|&(wi, w)| !used_words[wi] && !w.vertical)
        .collect();
    if remaining.len() < 6 {
        return;
    }

    let rows = group_visual_rows(&remaining);
    if rows.len() < 3 {
        return;
    }
    let median_h = median_word_height(&rows);
    let min_gutter = (median_h * 1.2).max(10.0);

    // Split rows into contiguous runs where each row has >= 2 segments separated by a wide gap.
    let mut runs: Vec<Vec<(f32, Vec<(usize, &RawWord)>)>> = Vec::new();
    let mut cur: Vec<(f32, Vec<(usize, &RawWord)>)> = Vec::new();
    for row in rows {
        let has_wide_gap = row
            .1
            .windows(2)
            .any(|pair| pair[1].1.x0 - pair[0].1.x1 >= min_gutter);
        let row_gap_ok = cur.last().is_none_or(|prev| (row.0 - prev.0) <= median_h * 3.0);
        if has_wide_gap && row_gap_ok {
            cur.push(row);
        } else {
            if cur.len() >= 3 {
                runs.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            if has_wide_gap {
                cur.push(row);
            }
        }
    }
    if cur.len() >= 3 {
        runs.push(cur);
    }

    for run in runs {
        let cols = infer_columns(&run, median_h);
        if cols.len() < 2 {
            continue;
        }
        // Check that every inter-column gutter is respected on >= 80% of rows.
        let mut gutters_clean = true;
        for pair in cols.windows(2) {
            let gutter_x = (pair[0].1 + pair[1].0) * 0.5;
            if pair[1].0 - pair[0].1 < min_gutter * 0.8 {
                gutters_clean = false;
                break;
            }
            let crossing = run
                .iter()
                .filter(|(_, rw)| rw.iter().any(|(_, w)| w.x0 < gutter_x && w.x1 > gutter_x))
                .count();
            if crossing * 5 > run.len() {
                gutters_clean = false;
                break;
            }
        }
        if !gutters_clean {
            continue;
        }

        // Guard against misclassifying two-column body prose as a table.
        let total_cells = run.len() * cols.len();
        let total_words: usize = run.iter().map(|(_, rw)| rw.len()).sum();
        let total_chars: usize = run
            .iter()
            .flat_map(|(_, rw)| rw.iter().map(|(_, w)| w.text.chars().count()))
            .sum();
        if cols.len() == 2
            && (total_words as f32 / total_cells as f32 > 4.5
                || total_chars as f32 / total_cells as f32 > 35.0)
        {
            continue;
        }

        let mut cells = Vec::with_capacity(total_cells);
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for (ri, (_, rw)) in run.iter().enumerate() {
            let mut bucket: Vec<Vec<&RawWord>> = vec![Vec::new(); cols.len()];
            for &(wi, w) in rw {
                used_words[wi] = true;
                x0 = x0.min(w.x0);
                y0 = y0.min(w.y0);
                x1 = x1.max(w.x1);
                y1 = y1.max(w.y1);
                let ci = assign_col(&cols, w.x0, w.x1);
                bucket[ci].push(w);
            }
            for (ci, b) in bucket.into_iter().enumerate() {
                cells.push(ExtractedTableCell {
                    row: ri,
                    col: ci,
                    row_span: 1,
                    col_span: 1,
                    text: join_cell_words(b),
                    is_header: ri == 0,
                });
            }
        }

        out.push(ExtractedTable {
            page_number,
            rect: norm_rect(x0, y0, x1, y1, pw, ph),
            rows: run.len(),
            cols: cols.len(),
            ruled_lattice: false,
            cells,
        });
    }
}

/// Extract ruled-lattice and `booktabs` / aligned academic tables from PDF bytes.
pub fn extract_tables_from_pdf(
    bytes: &[u8],
    page_range: Option<(u32, u32)>,
    password: Option<&str>,
) -> CoreResult<Vec<ExtractedTable>> {
    let pdf = load_pdf(bytes, password)?;
    let pages = pdf.pages();
    let (start_idx, end_idx) = page_range_indices(pages.len(), page_range);
    if start_idx >= end_idx {
        return Ok(Vec::new());
    }

    let mut cache = InterpreterCache::new();
    let mut tables = Vec::new();

    for idx in start_idx..end_idx {
        let page = &pages[idx];
        let page_number = u32::try_from(idx.saturating_add(1)).unwrap_or(u32::MAX);
        let parsed = match catch_unwind(AssertUnwindSafe(|| {
            extract_page_rules_and_words(page, &cache, true)
        })) {
            Ok(data) => data,
            Err(_) => {
                cache = InterpreterCache::new();
                continue;
            }
        };
        let (pw, ph, rules, words) = parsed;
        if pw <= 0.0 || ph <= 0.0 || words.is_empty() {
            continue;
        }

        let hs = merge_segs(
            rules
                .iter()
                .filter(|r| r.is_horizontal)
                .map(|r| Seg {
                    at: r.at,
                    a: r.a,
                    b: r.b,
                })
                .collect(),
        );
        let vs = merge_segs(
            rules
                .iter()
                .filter(|r| !r.is_horizontal)
                .map(|r| Seg {
                    at: r.at,
                    a: r.a,
                    b: r.b,
                })
                .collect(),
        );

        let mut used_words = vec![false; words.len()];
        let mut used_hs = vec![false; hs.len()];

        detect_lattice_tables(
            page_number,
            pw,
            ph,
            &hs,
            &vs,
            &words,
            &mut used_words,
            &mut used_hs,
            &mut tables,
        );
        detect_booktabs_tables(
            page_number,
            pw,
            ph,
            &hs,
            &words,
            &mut used_words,
            &mut used_hs,
            &mut tables,
        );
        detect_borderless_tables(
            page_number,
            pw,
            ph,
            &words,
            &mut used_words,
            &mut tables,
        );
    }

    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single_page_pdf(stream: &str) -> Vec<u8> {
        let mut out = String::from("%PDF-1.4\n");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>".to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ),
        ];
        let mut offsets = Vec::with_capacity(objs.len());
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objs.len() + 1
        ));
        for off in offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }

    #[test]
    fn extracts_ruled_3x3_lattice_table_with_filled_rect_rules() {
        // 3x3 grid using thin filled rectangles (<= 3pt thick), as TeX / Word draw borders.
        let mut s = String::from("0 g ");
        let xs = [60.0f32, 180.0, 300.0, 420.0];
        let ys = [700.0f32, 675.0, 650.0, 625.0];
        for &y in &ys {
            s.push_str(&format!("60 {y} 360 1 re f "));
        }
        for &x in &xs {
            s.push_str(&format!("{x} 625 1 76 re f "));
        }
        let rows = [
            ["Model", "F1", "Note"],
            ["Alpha", "0.91", "best, \"a\""],
            ["Beta", "0.84", "base|line"],
        ];
        s.push_str("BT /F1 10 Tf ");
        for (r, row) in rows.iter().enumerate() {
            let ty = ys[r] - 16.0;
            for (c, val) in row.iter().enumerate() {
                let tx = xs[c] + 8.0;
                // Escape parentheses in PDF string literal if present.
                let esc = val.replace('(', "\\(").replace(')', "\\)");
                s.push_str(&format!("1 0 0 1 {tx} {ty} Tm ({esc}) Tj "));
            }
        }
        s.push_str("ET");

        let pdf = single_page_pdf(&s);
        let tables = extract_tables_from_pdf(&pdf, None, None).unwrap();
        assert_eq!(tables.len(), 1, "expected 1 lattice table, got: {tables:?}");
        let t = &tables[0];
        assert!(t.ruled_lattice);
        assert_eq!(t.page_number, 1);
        assert_eq!(t.rows, 3);
        assert_eq!(t.cols, 3);

        let md = t.to_markdown();
        assert!(md.contains("| Model | F1 | Note |"), "md:\n{md}");
        assert!(md.contains("| --- | --- | --- |"), "md:\n{md}");
        assert!(md.contains("base\\|line"), "md must escape pipe:\n{md}");

        let csv = t.to_csv();
        assert!(
            csv.contains("\"best, \"\"a\"\"\""),
            "CSV must RFC-4180 quote comma and double quotes:\n{csv}"
        );

        let tsv = t.to_tsv();
        assert!(tsv.contains("Model\tF1\tNote"), "tsv:\n{tsv}");
        assert!(tsv.contains("Alpha\t0.91\tbest, \"a\""), "tsv:\n{tsv}");

        let html = t.to_html();
        assert!(html.contains("<thead>"), "html:\n{html}");
        assert!(html.contains("<th>Model</th>"), "html:\n{html}");
        assert!(
            html.contains("<td>best, &quot;a&quot;</td>"),
            "html must escape quotes:\n{html}"
        );
        assert_eq!(t.format(TableFormat::Markdown), md);
        assert_eq!(t.format(TableFormat::Csv), csv);
        assert_eq!(t.format(TableFormat::Tsv), tsv);
        assert_eq!(t.format(TableFormat::Html), html);
    }

    #[test]
    fn extracts_booktabs_three_rule_academic_table() {
        // \toprule, \midrule, \bottomrule only — zero vertical rules.
        let mut s = String::from("0 g ");
        s.push_str("72 700 360 1.2 re f "); // toprule
        s.push_str("72 678 360 0.8 re f "); // midrule
        s.push_str("72 628 360 1.2 re f "); // bottomrule

        s.push_str("BT /F1 10 Tf ");
        // Header row
        s.push_str("1 0 0 1 80 685 Tm (Method) Tj ");
        s.push_str("1 0 0 1 210 685 Tm (BLEU) Tj ");
        s.push_str("1 0 0 1 330 685 Tm (Latency) Tj ");
        // Data row 1
        s.push_str("1 0 0 1 80 660 Tm (Transformer) Tj ");
        s.push_str("1 0 0 1 210 660 Tm (28.4) Tj ");
        s.push_str("1 0 0 1 330 660 Tm (12ms) Tj ");
        // Data row 2
        s.push_str("1 0 0 1 80 640 Tm (Conformer) Tj ");
        s.push_str("1 0 0 1 210 640 Tm (30.1) Tj ");
        s.push_str("1 0 0 1 330 640 Tm (15ms) Tj ");
        s.push_str("ET");

        let pdf = single_page_pdf(&s);
        let tables = extract_tables_from_pdf(&pdf, None, None).unwrap();
        assert_eq!(tables.len(), 1, "expected 1 booktabs table, got: {tables:?}");
        let t = &tables[0];
        assert!(!t.ruled_lattice);
        assert_eq!(t.rows, 3);
        assert_eq!(t.cols, 3);

        let cell = |r: usize, c: usize| {
            t.cells
                .iter()
                .find(|cell| cell.row == r && cell.col == c)
                .unwrap()
        };
        assert_eq!(cell(0, 0).text, "Method");
        assert!(cell(0, 0).is_header);
        assert_eq!(cell(1, 0).text, "Transformer");
        assert!(!cell(1, 0).is_header);
        assert_eq!(cell(1, 1).text, "28.4");
        assert_eq!(cell(2, 2).text, "15ms");

        let md = t.to_markdown();
        assert!(md.contains("| Method | BLEU | Latency |"), "md:\n{md}");
        assert!(md.contains("| Conformer | 30.1 | 15ms |"), "md:\n{md}");
    }
}
