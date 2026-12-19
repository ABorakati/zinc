//! Reading-order sort (recursive XY-cut) and horizontal word-box overlap trimming.
//!
//! Adapted from:
//! - `anomalyco/darkline` (`crates/ocr/src/layout.rs`, Apache-2.0 / MIT)
//! - `anomalyco/darkline` (`crates/ops/src/edit/scan.rs`, Apache-2.0 / MIT)

use crate::{OcrWord, is_cjk, quad_to_norm_rect};

#[derive(Clone, Copy)]
struct RectF {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl RectF {
    fn from_quad(q: [[f64; 2]; 4]) -> Option<Self> {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for [x, y] in q {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        if x1 - x0 <= 0.01 || y1 - y0 <= 0.01 {
            return None;
        }
        Some(Self { x0, y0, x1, y1 })
    }

    fn union(self, o: Self) -> Self {
        Self {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    #[inline]
    fn width(self) -> f64 {
        (self.x1 - self.x0).max(0.0)
    }

    #[inline]
    fn height(self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }

    #[inline]
    fn cy(self) -> f64 {
        (self.y0 + self.y1) * 0.5
    }
}

struct LineGroup {
    rect: RectF,
    word_indices: Vec<usize>,
}

struct BlockItem {
    rect: RectF,
    line_indices: Vec<usize>,
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

/// Filter low-confidence/degenerate words, sort into multi-column reading order via recursive
/// XY-cut, assign sequential `line_index` values, trim horizontal same-line overlaps, and sync
/// `norm_rect` with the trimmed `pixel_quad`.
pub fn untangle_words(
    words: &mut Vec<OcrWord>,
    min_confidence: f32,
    image_width: u32,
    image_height: u32,
) {
    words.retain(|w| {
        !w.text.trim().is_empty()
            && w.confidence.is_finite()
            && w.confidence >= min_confidence
            && RectF::from_quad(w.pixel_quad).is_some()
    });
    if words.is_empty() {
        return;
    }

    let rects: Vec<RectF> = words
        .iter()
        .map(|w| RectF::from_quad(w.pixel_quad).unwrap_or(RectF { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 }))
        .collect();
    let med_h = median(rects.iter().map(|r| r.height()).collect())
        .unwrap_or(10.0)
        .max(1.0);

    // Step 1: cluster words into visual lines without crossing wide column gutters.
    let mut word_order: Vec<usize> = (0..words.len()).collect();
    word_order.sort_by(|&a, &b| rects[a].cy().total_cmp(&rects[b].cy()).then_with(|| rects[a].x0.total_cmp(&rects[b].x0)));

    let mut lines: Vec<LineGroup> = Vec::new();
    for wi in word_order {
        let r = rects[wi];
        let mut best: Option<(usize, f64)> = None;
        for (li, line) in lines.iter().enumerate() {
            let lr = line.rect;
            let min_h = r.height().min(lr.height()).max(1.0);
            let max_h = r.height().max(lr.height()).max(1.0);
            if max_h / min_h > 2.2 {
                continue;
            }
            if (r.cy() - lr.cy()).abs() > 0.5 * min_h {
                continue;
            }
            let h_gap = if r.x0 >= lr.x1 {
                r.x0 - lr.x1
            } else if lr.x0 >= r.x1 {
                lr.x0 - r.x1
            } else {
                0.0
            };
            // Keep separate columns apart when the gap exceeds 1.5× line height.
            if h_gap > 1.5 * max_h {
                continue;
            }
            if best.is_none_or(|(_, g)| h_gap < g) {
                best = Some((li, h_gap));
            }
        }
        match best {
            Some((li, _)) => {
                lines[li].rect = lines[li].rect.union(r);
                lines[li].word_indices.push(wi);
            }
            None => lines.push(LineGroup {
                rect: r,
                word_indices: vec![wi],
            }),
        }
    }

    // Sort words within each visual line left-to-right.
    for line in &mut lines {
        line.word_indices.sort_by(|&a, &b| rects[a].x0.total_cmp(&rects[b].x0));
    }

    // Step 2: group lines into column/paragraph blocks.
    let mut line_order: Vec<usize> = (0..lines.len()).collect();
    line_order.sort_by(|&a, &b| {
        lines[a]
            .rect
            .y0
            .total_cmp(&lines[b].rect.y0)
            .then_with(|| lines[a].rect.x0.total_cmp(&lines[b].rect.x0))
    });

    let mut blocks: Vec<BlockItem> = Vec::new();
    for li in line_order {
        let ri = lines[li].rect;
        let mut best: Option<(usize, f64)> = None;
        for (bi, block) in blocks.iter().enumerate() {
            let last_li = *block.line_indices.last().unwrap_or(&li);
            let rj = lines[last_li].rect;
            let (hi, hj) = (ri.height(), rj.height());
            if hi.max(hj) / hi.min(hj).max(0.1) > 1.8 {
                continue;
            }
            let h = hi.min(hj).max(1.0);
            let gap = ri.y0 - rj.y1;
            if gap < -0.5 * h || gap > 1.4 * h {
                continue;
            }
            let overlap = ri.x1.min(rj.x1) - ri.x0.max(rj.x0);
            let aligned = (ri.x0 - rj.x0).abs() < 1.5 * h || (ri.x1 - rj.x1).abs() < 1.5 * h;
            if overlap <= 0.0 && !aligned {
                continue;
            }
            if overlap < 0.25 * ri.width().min(rj.width()) && !aligned {
                continue;
            }
            if best.is_none_or(|(_, g)| gap < g) {
                best = Some((bi, gap));
            }
        }
        match best {
            Some((bi, _)) => {
                blocks[bi].rect = blocks[bi].rect.union(ri);
                blocks[bi].line_indices.push(li);
            }
            None => blocks.push(BlockItem {
                rect: ri,
                line_indices: vec![li],
            }),
        }
    }

    // Step 3: recursive XY-cut across blocks to order multi-column layouts column-by-column.
    let mut block_idx: Vec<usize> = (0..blocks.len()).collect();
    let mut ordered_blocks: Vec<usize> = Vec::with_capacity(blocks.len());
    xy_cut(&blocks, &mut block_idx, med_h, &mut ordered_blocks);

    // Step 4: rebuild `words` in reading order with sequential `line_index`, trimming overlaps.
    let mut slots: Vec<Option<OcrWord>> = words.drain(..).map(Some).collect();
    let mut out: Vec<OcrWord> = Vec::with_capacity(slots.len());
    let mut next_line_index = 0u32;

    for bi in ordered_blocks {
        let mut block_lines = blocks[bi].line_indices.clone();
        block_lines.sort_by(|&a, &b| lines[a].rect.cy().total_cmp(&lines[b].rect.cy()));
        for li in block_lines {
            let start = out.len();
            for &wi in &lines[li].word_indices {
                if let Some(mut w) = slots[wi].take() {
                    w.line_index = next_line_index;
                    out.push(w);
                }
            }
            if out.len() > start {
                trim_same_line_overlaps(&mut out[start..]);
                next_line_index += 1;
            }
        }
    }

    // Synchronize norm_rect after trimming pixel quads.
    for w in &mut out {
        w.norm_rect = quad_to_norm_rect(w.pixel_quad, image_width, image_height);
    }

    *words = out;
}

/// Trim horizontal overlaps between consecutive words on the same line (adapted from
/// `darkline/crates/ops/src/edit/scan.rs`). The overlap goes to the word whose average character
/// width is narrower; the neighbor is nudged back by a word space (`0.3 * height`) without ever
/// inverting or collapsing either box.
pub(crate) fn trim_same_line_overlaps(words: &mut [OcrWord]) {
    for i in 1..words.len() {
        let (bl, br, tl) = (
            words[i - 1].pixel_quad[3],
            words[i - 1].pixel_quad[2],
            words[i - 1].pixel_quad[0],
        );
        let width = (br[0] - bl[0]).hypot(br[1] - bl[1]);
        let height = (tl[0] - bl[0]).hypot(tl[1] - bl[1]);
        if !(width > 0.01 && height > 0.01) {
            continue;
        }
        let u = [(br[0] - bl[0]) / width, (br[1] - bl[1]) / width];
        let rel = |p: [f64; 2]| {
            (
                (p[0] - bl[0]) * u[0] + (p[1] - bl[1]) * u[1],
                (p[1] - bl[1]) * u[0] - (p[0] - bl[0]) * u[1],
            )
        };
        let (b0, across) = rel(words[i].pixel_quad[3]);
        let (b1, _) = rel(words[i].pixel_quad[2]);
        if across.abs() > 0.55 * height || b0 < 0.0 || b0 >= width || b1 <= b0 {
            continue;
        }
        let na = words[i - 1].text.chars().count().max(1) as f64;
        let nb = words[i].text.chars().count().max(1) as f64;
        let wa = width / na;
        let wb = (b1 - b0) / nb;
        let space = 0.3 * height;

        if wb > wa {
            // Trim left edge of `words[i]`.
            let d = (width + space - b0).min(b1 - b0 - (wa * 0.5).max(0.5));
            if d > 0.0 && b0 + d < b1 - 0.01 {
                for k in [0, 3] {
                    words[i].pixel_quad[k] = [
                        words[i].pixel_quad[k][0] + u[0] * d,
                        words[i].pixel_quad[k][1] + u[1] * d,
                    ];
                }
            } else {
                // Fallback hard split at `width` so boxes never overlap or invert.
                let hard = width - b0;
                if hard > 0.0 && b0 + hard < b1 - 0.01 {
                    for k in [0, 3] {
                        words[i].pixel_quad[k] = [
                            words[i].pixel_quad[k][0] + u[0] * hard,
                            words[i].pixel_quad[k][1] + u[1] * hard,
                        ];
                    }
                }
            }
        } else {
            // Trim right edge of `words[i - 1]`.
            let d = (width - (b0 - space)).min(width - (wb * 0.5).max(0.5));
            if d > 0.0 && width - d > 0.01 {
                for k in [1, 2] {
                    words[i - 1].pixel_quad[k] = [
                        words[i - 1].pixel_quad[k][0] - u[0] * d,
                        words[i - 1].pixel_quad[k][1] - u[1] * d,
                    ];
                }
            } else {
                let hard = width - b0;
                if hard > 0.0 && width - hard > 0.01 {
                    for k in [1, 2] {
                        words[i - 1].pixel_quad[k] = [
                            words[i - 1].pixel_quad[k][0] - u[0] * hard,
                            words[i - 1].pixel_quad[k][1] - u[1] * hard,
                        ];
                    }
                }
            }
        }
    }
}

fn split_blocks(items: &[BlockItem], idx: &[usize], x_axis: bool, min_gap: f64) -> Vec<Vec<usize>> {
    let span = |i: usize| {
        let r = items[i].rect;
        if x_axis { (r.x0, r.x1) } else { (r.y0, r.y1) }
    };
    let mut sorted = idx.to_vec();
    sorted.sort_by(|&a, &b| span(a).0.total_cmp(&span(b).0));
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut end = f64::NEG_INFINITY;
    for i in sorted {
        let (a, b) = span(i);
        if groups.is_empty() || a - end > min_gap {
            groups.push(vec![i]);
            end = b;
        } else {
            groups.last_mut().unwrap().push(i);
            end = end.max(b);
        }
    }
    groups
}

fn xy_cut(items: &[BlockItem], idx: &mut [usize], med_h: f64, out: &mut Vec<usize>) {
    if idx.len() <= 1 {
        out.extend_from_slice(idx);
        return;
    }
    let cols = split_blocks(items, idx, true, 0.5 * med_h);
    let rows = split_blocks(items, idx, false, 0.0);
    let running_text = |g: &[usize]| -> bool {
        let lines: usize = g.iter().map(|&i| items[i].line_indices.len()).sum();
        lines >= 2
    };
    let prefer_cols = cols.len() > 1 && cols.iter().filter(|g| running_text(g)).count() >= 2;
    let groups = if prefer_cols {
        cols
    } else if rows.len() > 1 {
        rows
    } else if cols.len() > 1 {
        cols
    } else {
        let mut v = idx.to_vec();
        v.sort_by(|&a, &b| {
            let (ra, rb) = (items[a].rect, items[b].rect);
            let ka = (ra.y0 / med_h).round();
            let kb = (rb.y0 / med_h).round();
            ka.total_cmp(&kb).then_with(|| ra.x0.total_cmp(&rb.x0))
        });
        out.extend(v);
        return;
    };
    for mut g in groups {
        xy_cut(items, &mut g, med_h, out);
    }
}

/// Join ordered words into readable text: spaces between same-line words (omitted between
/// adjacent CJK characters), `\n` between consecutive lines, and `\n\n` at paragraph gaps.
pub fn format_reading_text(words: &[OcrWord], image_height: u32) -> String {
    if words.is_empty() {
        return String::new();
    }
    let hf = f64::from(image_height.max(1));
    let mut out = String::new();
    let mut prev_line = words[0].line_index;
    let mut prev_bottom = words[0].pixel_quad[3][1];
    let mut prev_height = (words[0].pixel_quad[3][1] - words[0].pixel_quad[0][1]).abs().max(1.0);
    let mut prev_char: Option<char> = None;

    for (idx, w) in words.iter().enumerate() {
        let top = w.pixel_quad[0][1].min(w.pixel_quad[1][1]);
        let bottom = w.pixel_quad[3][1].max(w.pixel_quad[2][1]);
        let h = (bottom - top).abs().max(1.0);
        if idx > 0 {
            if w.line_index != prev_line {
                let v_gap = top - prev_bottom;
                // Negative gap means moving up to the next column.
                if v_gap < -0.5 * hf * 0.1 || v_gap > 1.2 * prev_height.min(h) {
                    out.push_str("\n\n");
                } else {
                    out.push('\n');
                }
                prev_line = w.line_index;
            } else {
                let next_char = w.text.chars().next();
                let both_cjk = prev_char.is_some_and(is_cjk) && next_char.is_some_and(is_cjk);
                if !both_cjk {
                    out.push(' ');
                }
            }
        }
        out.push_str(&w.text);
        prev_bottom = bottom;
        prev_height = h;
        prev_char = w.text.chars().last();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_word(text: &str, x0: f64, y0: f64, x1: f64, y1: f64, confidence: f32) -> OcrWord {
        OcrWord {
            text: text.to_string(),
            pixel_quad: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            norm_rect: [0.0; 4],
            confidence,
            line_index: 0,
        }
    }

    #[test]
    fn overlaps_are_trimmed_without_inverting_width() {
        let mut words = vec![
            mk_word("more", 10.0, 10.0, 60.0, 30.0, 0.9),
            mk_word("things", 48.0, 10.0, 140.0, 30.0, 0.9),
            mk_word("noise", 160.0, 10.0, 200.0, 30.0, 0.2),
        ];
        untangle_words(&mut words, 0.45, 400, 100);
        assert_eq!(words.len(), 2, "low-confidence noise should be dropped");
        assert_eq!(words[0].text, "more");
        assert_eq!(words[1].text, "things");
        let r0 = words[0].pixel_quad[1][0];
        let l0 = words[0].pixel_quad[0][0];
        let r1 = words[1].pixel_quad[1][0];
        let l1 = words[1].pixel_quad[0][0];
        assert!(r0 > l0, "first word width must remain positive: {l0}..{r0}");
        assert!(r1 > l1, "second word width must remain positive: {l1}..{r1}");
        assert!(l1 >= r0 - 1e-6, "overlap must be resolved: {r0} vs {l1}");
    }

    #[test]
    fn two_column_layout_sorts_column_by_column() {
        let mut words = vec![
            mk_word("Left1", 20.0, 20.0, 100.0, 34.0, 0.95),
            mk_word("Right1", 220.0, 20.0, 300.0, 34.0, 0.95),
            mk_word("Left2", 20.0, 42.0, 100.0, 56.0, 0.95),
            mk_word("Right2", 220.0, 42.0, 300.0, 56.0, 0.95),
            mk_word("Left3", 20.0, 64.0, 100.0, 78.0, 0.95),
            mk_word("Right3", 220.0, 64.0, 300.0, 78.0, 0.95),
        ];
        untangle_words(&mut words, 0.45, 400, 200);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["Left1", "Left2", "Left3", "Right1", "Right2", "Right3"]
        );
    }
}
