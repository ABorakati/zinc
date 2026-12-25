//! Structured table reconstruction (`SLANet-plus` / `RapidTable` ONNX + fast pure-Rust
//! geometric fallback) and math formula recognition (`Pix2Text-MFR` / `UniMERNet` ONNX).
//!
//! Consumes raw BGRA8 crop pixels directly in Rust with zero `unsafe` code.

use std::path::Path;

use ort::session::SessionInputValue;
use ort::value::{DynValue, Tensor, TensorElementType, TensorRef};
use serde::{Deserialize, Serialize};
use zn_base::error::{CoreError, CoreResult};

use crate::{AcceleratorMode, get_or_load_session};

const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const SLANET_DEFAULT_SIZE: usize = 488;
const FORMULA_MAX_TOKENS_CAP: usize = 256;

/// Default PaddleOCR / SLANet-plus HTML structure token vocabulary used when the
/// caller does not provide an explicit `dict.txt` token list.
const DEFAULT_SLANET_VOCAB: &[&str] = &[
    "sos",
    "<thead>",
    "</thead>",
    "<tbody>",
    "</tbody>",
    "<tr>",
    "</tr>",
    "<td>",
    "<td></td>",
    "<td",
    ">",
    "</td>",
    " colspan=\"2\"",
    " colspan=\"3\"",
    " colspan=\"4\"",
    " colspan=\"5\"",
    " colspan=\"6\"",
    " colspan=\"7\"",
    " colspan=\"8\"",
    " colspan=\"9\"",
    " colspan=\"10\"",
    " rowspan=\"2\"",
    " rowspan=\"3\"",
    " rowspan=\"4\"",
    " rowspan=\"5\"",
    " rowspan=\"6\"",
    " rowspan=\"7\"",
    " rowspan=\"8\"",
    " rowspan=\"9\"",
    " rowspan=\"10\"",
    "eos",
];

/// A word inside a cropped table region, with coordinates normalized to `0..=1`
/// (top-left origin).
#[derive(Debug, Clone, Deserialize)]
pub struct TableWord {
    pub text: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

/// Reconstructed HTML table result.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableResult {
    pub html: String,
    pub rows: usize,
    pub cols: usize,
    pub engine: String,
}

/// Recognized LaTeX math formula result.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormulaResult {
    pub latex: String,
    pub tokens: usize,
}

fn validate_bgra(bgra: &[u8], img_w: u32, img_h: u32) -> CoreResult<()> {
    if img_w == 0 || img_h == 0 {
        return Err(CoreError::InvalidInput(format!(
            "invalid image dimensions: {img_w}x{img_h}"
        )));
    }
    let expected = (img_w as usize)
        .checked_mul(img_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| CoreError::InvalidInput("image dimensions overflow".into()))?;
    if bgra.len() < expected {
        return Err(CoreError::InvalidInput(format!(
            "invalid BGRA pixel buffer: got {} bytes, expected at least {} for {}x{}",
            bgra.len(),
            expected,
            img_w,
            img_h
        )));
    }
    Ok(())
}

/// Bilinear sample two pre-sliced BGRA8 scanlines (`row0`, `row1`, each `w * 4` bytes) at `fx`
/// with vertical blend weight `dy` in `[0, 1]`, returning `[R, G, B]` in `0..=255`.
#[inline]
fn sample_bgra_rgb_rows(row0: &[u8], row1: &[u8], w: usize, fx: f32, dy: f32) -> [f32; 3] {
    let x0 = (fx.floor() as isize).clamp(0, (w - 1) as isize) as usize;
    let x1 = (x0 + 1).min(w - 1);
    let dx = (fx - x0 as f32).clamp(0.0, 1.0);

    let o0 = x0 * 4;
    let o1 = x1 * 4;

    let inv_dx = 1.0 - dx;
    let inv_dy = 1.0 - dy;
    let w00 = inv_dx * inv_dy;
    let w10 = dx * inv_dy;
    let w01 = inv_dx * dy;
    let w11 = dx * dy;

    let p00 = &row0[o0..o0 + 3];
    let p10 = &row0[o1..o1 + 3];
    let p01 = &row1[o0..o0 + 3];
    let p11 = &row1[o1..o1 + 3];

    let r = p00[2] as f32 * w00 + p10[2] as f32 * w10 + p01[2] as f32 * w01 + p11[2] as f32 * w11;
    let g = p00[1] as f32 * w00 + p10[1] as f32 * w10 + p01[1] as f32 * w01 + p11[1] as f32 * w11;
    let b = p00[0] as f32 * w00 + p10[0] as f32 * w10 + p01[0] as f32 * w01 + p11[0] as f32 * w11;
    [r, g, b]
}

#[inline]
fn bgra_row_pair(bgra: &[u8], w: usize, h: usize, fy: f32) -> (&[u8], &[u8], f32) {
    let y0 = (fy.floor() as isize).clamp(0, (h - 1) as isize) as usize;
    let y1 = (y0 + 1).min(h - 1);
    let dy = (fy - y0 as f32).clamp(0.0, 1.0);
    let stride = w * 4;
    let row0 = &bgra[y0 * stride..(y0 + 1) * stride];
    let row1 = &bgra[y1 * stride..(y1 + 1) * stride];
    (row0, row1, dy)
}

/// Resize + bottom-right pad a BGRA table crop to `[1, 3, target_h, target_w]` FP32
/// normalized with ImageNet mean/std. Returns `(nchw, active_ratio_x, active_ratio_y)`.
fn preprocess_table_slanet(
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    target_w: usize,
    target_h: usize,
) -> (Vec<f32>, f64, f64) {
    let w = img_w as usize;
    let h = img_h as usize;
    let scale = (target_w as f32 / w as f32).min(target_h as f32 / h as f32);
    let new_w = ((w as f32 * scale).round() as usize).clamp(1, target_w);
    let new_h = ((h as f32 * scale).round() as usize).clamp(1, target_h);

    let plane = target_w * target_h;
    // PaddingTableImage pads with 0.0 after NormalizeImage.
    let mut out = vec![0.0f32; 3 * plane];
    let (r_plane, gb_planes) = out.split_at_mut(plane);
    let (g_plane, b_plane) = gb_planes.split_at_mut(plane);
    let inv_scale = 1.0 / scale;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let r_mul = 1.0f32 / (255.0 * IMAGENET_STD[0]);
    let g_mul = 1.0f32 / (255.0 * IMAGENET_STD[1]);
    let b_mul = 1.0f32 / (255.0 * IMAGENET_STD[2]);
    let r_bias = IMAGENET_MEAN[0] / IMAGENET_STD[0];
    let g_bias = IMAGENET_MEAN[1] / IMAGENET_STD[1];
    let b_bias = IMAGENET_MEAN[2] / IMAGENET_STD[2];

    for dy in 0..new_h {
        let sy = ((dy as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_y);
        let (row0, row1, fy_frac) = bgra_row_pair(bgra, w, h, sy);
        let dst_start = dy * target_w;
        let r_row = &mut r_plane[dst_start..dst_start + new_w];
        let g_row = &mut g_plane[dst_start..dst_start + new_w];
        let b_row = &mut b_plane[dst_start..dst_start + new_w];
        for dx in 0..new_w {
            let sx = ((dx as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_x);
            let [r, g, b] = sample_bgra_rgb_rows(row0, row1, w, sx, fy_frac);
            r_row[dx] = r * r_mul - r_bias;
            g_row[dx] = g * g_mul - g_bias;
            b_row[dx] = b * b_mul - b_bias;
        }
    }

    let ratio_x = (new_w as f64) / (target_w as f64);
    let ratio_y = (new_h as f64) / (target_h as f64);
    (out, ratio_x, ratio_y)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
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
    out
}

/// Parse a `colspan="N"` or `rowspan="N"` integer attribute from a token slice.
fn parse_span_attr(token: &str, attr_name: &str) -> Option<usize> {
    let idx = token.find(attr_name)?;
    let rest = &token[idx + attr_name.len()..];
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<usize>().ok().filter(|&n| n >= 1)
}

/// Convert a 4-coord `[x1, y1, x2, y2]` or 8-coord quad `[x1, y1, ..., x4, y4]` box
/// from SLANet output space into normalized `[0..=1]` table-crop coordinates.
fn normalize_slanet_box(
    raw: &[f32],
    ratio_x: f64,
    ratio_y: f64,
    target_w: usize,
    target_h: usize,
) -> Option<[f64; 4]> {
    let (mut x1, mut y1, mut x2, mut y2) = if raw.len() >= 8 {
        let xs = [raw[0], raw[2], raw[4], raw[6]];
        let ys = [raw[1], raw[3], raw[5], raw[7]];
        let min_x = xs.into_iter().fold(f32::INFINITY, f32::min);
        let max_x = xs.into_iter().fold(f32::NEG_INFINITY, f32::max);
        let min_y = ys.into_iter().fold(f32::INFINITY, f32::min);
        let max_y = ys.into_iter().fold(f32::NEG_INFINITY, f32::max);
        (min_x as f64, min_y as f64, max_x as f64, max_y as f64)
    } else if raw.len() >= 4 {
        (
            raw[0].min(raw[2]) as f64,
            raw[1].min(raw[3]) as f64,
            raw[0].max(raw[2]) as f64,
            raw[1].max(raw[3]) as f64,
        )
    } else {
        return None;
    };

    if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()) {
        return None;
    }

    // Support both normalized [0, 1] and pixel-space [0, target] coordinates.
    if x2 > 1.5 || y2 > 1.5 {
        x1 /= target_w.max(1) as f64;
        x2 /= target_w.max(1) as f64;
        y1 /= target_h.max(1) as f64;
        y2 /= target_h.max(1) as f64;
    }

    // Undo bottom-right padding scale to recover original table-crop [0, 1] space.
    let rx = ratio_x.max(1e-6);
    let ry = ratio_y.max(1e-6);
    x1 = (x1 / rx).clamp(0.0, 1.0);
    x2 = (x2 / rx).clamp(0.0, 1.0);
    y1 = (y1 / ry).clamp(0.0, 1.0);
    y2 = (y2 / ry).clamp(0.0, 1.0);

    if x2 - x1 < 1e-4 && y2 - y1 < 1e-4 {
        return None;
    }
    Some([x1, y1, x2, y2])
}

#[derive(Debug, Clone)]
enum HtmlEvent {
    RawTag(String),
    Cell {
        colspan: usize,
        rowspan: usize,
    },
}

/// Assemble decoded SLANet/RapidTable HTML structure tokens + cell boxes + OCR/PDF words
/// into a clean `TableResult`.
fn assemble_table_html(
    tokens: &[String],
    cell_boxes: &[Option<[f64; 4]>],
    words: &[TableWord],
    engine: &str,
) -> TableResult {
    let mut events: Vec<HtmlEvent> = Vec::new();
    let mut cell_rects: Vec<Option<[f64; 4]>> = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let trimmed = tok.trim();
        let box_at = |idx: usize| cell_boxes.get(idx).copied().flatten();

        match trimmed {
            "" | "sos" | "<s>" | "<bos>" | "<pad>" | "<table>" | "</table>" => {
                i += 1;
            }
            "eos" | "</s>" | "<eos>" => {
                break;
            }
            "<thead>" | "</thead>" | "<tbody>" | "</tbody>" | "<tr>" | "</tr>" => {
                events.push(HtmlEvent::RawTag(trimmed.to_owned()));
                i += 1;
            }
            "<td></td>" | "<td>" => {
                let b = box_at(i);
                cell_rects.push(b);
                events.push(HtmlEvent::Cell {
                    colspan: 1,
                    rowspan: 1,
                });
                i += 1;
                if trimmed == "<td>" && i < tokens.len() && tokens[i].trim() == "</td>" {
                    i += 1;
                }
            }
            "<td" => {
                let mut colspan = 1usize;
                let mut rowspan = 1usize;
                let mut b = box_at(i);
                i += 1;
                while i < tokens.len() {
                    let sub = tokens[i].trim();
                    if b.is_none() {
                        b = box_at(i);
                    }
                    if let Some(cs) = parse_span_attr(sub, "colspan") {
                        colspan = cs;
                    }
                    if let Some(rs) = parse_span_attr(sub, "rowspan") {
                        rowspan = rs;
                    }
                    if sub == ">" || sub == "></td>" || sub.ends_with('>') {
                        i += 1;
                        if sub == ">" && i < tokens.len() && tokens[i].trim() == "</td>" {
                            i += 1;
                        }
                        break;
                    }
                    if sub == "</td>" {
                        i += 1;
                        break;
                    }
                    if sub == "</tr>" || sub == "<tr>" || sub == "<td>" || sub == "<td" || sub == "<td></td>" {
                        break;
                    }
                    i += 1;
                }
                cell_rects.push(b);
                events.push(HtmlEvent::Cell { colspan, rowspan });
            }
            "</td>" => {
                // Stray closing cell tag after an already-emitted cell.
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    // Assign each word to its best-matching cell box (center-inside preferred, then overlap).
    let mut cell_words: Vec<Vec<&TableWord>> = vec![Vec::new(); cell_rects.len()];
    for w in words {
        if w.text.trim().is_empty() {
            continue;
        }
        let wx1 = w.x1.min(w.x2);
        let wx2 = w.x1.max(w.x2);
        let wy1 = w.y1.min(w.y2);
        let wy2 = w.y1.max(w.y2);
        let cx = (wx1 + wx2) * 0.5;
        let cy = (wy1 + wy2) * 0.5;
        let wa = (wx2 - wx1).max(1e-6) * (wy2 - wy1).max(1e-6);

        let mut best_cell: Option<usize> = None;
        let mut best_score = 0.0f64;

        for (ci, rect_opt) in cell_rects.iter().enumerate() {
            let Some([bx1, by1, bx2, by2]) = *rect_opt else {
                continue;
            };
            let inter_w = (wx2.min(bx2) - wx1.max(bx1)).max(0.0);
            let inter_h = (wy2.min(by2) - wy1.max(by1)).max(0.0);
            let overlap_ratio = (inter_w * inter_h) / wa;
            let center_in = cx >= bx1 && cx <= bx2 && cy >= by1 && cy <= by2;

            let score = if center_in {
                1.0 + overlap_ratio
            } else if overlap_ratio > 0.25 {
                overlap_ratio
            } else {
                // Allow a tiny proximity fallback for slightly jittered cell boxes.
                let dx = if cx < bx1 {
                    bx1 - cx
                } else if cx > bx2 {
                    cx - bx2
                } else {
                    0.0
                };
                let dy = if cy < by1 {
                    by1 - cy
                } else if cy > by2 {
                    cy - by2
                } else {
                    0.0
                };
                let dist = (dx * dx + dy * dy).sqrt();
                if dist <= 0.03 {
                    0.1 * (1.0 - dist / 0.03)
                } else {
                    0.0
                }
            };

            if score > best_score {
                best_score = score;
                best_cell = Some(ci);
            }
        }

        if let Some(ci) = best_cell {
            cell_words[ci].push(w);
        }
    }

    // Sort words inside each cell in top-to-bottom, left-to-right reading order.
    let cell_texts: Vec<String> = cell_words
        .into_iter()
        .map(|mut ws| {
            if ws.is_empty() {
                return String::new();
            }
            let avg_h = ws
                .iter()
                .map(|w| (w.y2 - w.y1).abs())
                .sum::<f64>()
                / (ws.len() as f64);
            let line_tol = (avg_h * 0.5).max(0.01);
            ws.sort_by(|a, b| {
                let ay = (a.y1 + a.y2) * 0.5;
                let by = (b.y1 + b.y2) * 0.5;
                if (ay - by).abs() > line_tol {
                    ay.total_cmp(&by)
                } else {
                    a.x1.min(a.x2).total_cmp(&b.x1.min(b.x2))
                }
            });
            let joined = ws
                .into_iter()
                .map(|w| w.text.trim())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            escape_html(&joined)
        })
        .collect();

    // Compute exact rows/cols (accounting for colspan & rowspan) while emitting HTML.
    let mut html = String::from("<table>");
    let mut rows = 0usize;
    let mut max_cols = 0usize;
    let mut active_rowspans: Vec<usize> = Vec::new();
    let mut cur_col = 0usize;
    let mut in_row = false;
    let mut cell_idx = 0usize;

    let advance_to_free_col = |col: &mut usize, spans: &[usize]| {
        while *col < spans.len() && spans[*col] > 0 {
            *col += 1;
        }
    };

    for ev in events {
        match ev {
            HtmlEvent::RawTag(tag) => {
                if tag == "<tr>" {
                    if in_row {
                        max_cols = max_cols.max(cur_col).max(active_rowspans.len());
                    }
                    rows += 1;
                    in_row = true;
                    cur_col = 0;
                    advance_to_free_col(&mut cur_col, &active_rowspans);
                } else if tag == "</tr>" && in_row {
                    advance_to_free_col(&mut cur_col, &active_rowspans);
                    max_cols = max_cols.max(cur_col).max(active_rowspans.len());
                    for s in &mut active_rowspans {
                        *s = s.saturating_sub(1);
                    }
                    while active_rowspans.last() == Some(&0) {
                        active_rowspans.pop();
                    }
                    in_row = false;
                }
                html.push_str(&tag);
            }
            HtmlEvent::Cell { colspan, rowspan } => {
                let cs = colspan.max(1);
                let rs = rowspan.max(1);
                if in_row {
                    advance_to_free_col(&mut cur_col, &active_rowspans);
                    let needed = cur_col + cs;
                    if active_rowspans.len() < needed {
                        active_rowspans.resize(needed, 0);
                    }
                    if rs > 1 {
                        for slot in &mut active_rowspans[cur_col..needed] {
                            *slot = (*slot).max(rs);
                        }
                    }
                    cur_col += cs;
                    max_cols = max_cols.max(cur_col);
                }
                html.push_str("<td");
                if cs > 1 {
                    html.push_str(&format!(" colspan=\"{cs}\""));
                }
                if rs > 1 {
                    html.push_str(&format!(" rowspan=\"{rs}\""));
                }
                html.push('>');
                if let Some(text) = cell_texts.get(cell_idx) {
                    html.push_str(text);
                }
                html.push_str("</td>");
                cell_idx += 1;
            }
        }
    }

    if in_row {
        max_cols = max_cols.max(cur_col).max(active_rowspans.len());
        html.push_str("</tr>");
    }
    html.push_str("</table>");

    if rows == 0 {
        return TableResult {
            html: String::new(),
            rows: 0,
            cols: 0,
            engine: engine.to_owned(),
        };
    }

    TableResult {
        html,
        rows,
        cols: max_cols,
        engine: engine.to_owned(),
    }
}

/// Reconstruct a table from a cropped BGRA8 table image + normalized word boxes using
/// an ONNX `SLANet-plus` / `RapidTable` structure recognition model.
pub fn reconstruct_table_onnx(
    model_path: &Path,
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    words: &[TableWord],
    vocab: Option<&[String]>,
    accelerator: AcceleratorMode,
) -> CoreResult<TableResult> {
    validate_bgra(bgra, img_w, img_h)?;

    let session_arc = get_or_load_session(model_path, accelerator)?;
    let mut session = session_arc
        .lock()
        .map_err(|_| CoreError::http(500, "ONNX session mutex poisoned"))?;

    let (input_name, target_h, target_w) = {
        let inp = session
            .inputs()
            .first()
            .ok_or_else(|| CoreError::http(500, "SLANet table model has no inputs"))?;
        let name = inp.name().to_owned();
        let shape = inp.dtype().tensor_shape();
        let h = shape
            .and_then(|s| s.get(2).copied())
            .and_then(|d| usize::try_from(d).ok())
            .filter(|&d| (128..=2048).contains(&d))
            .unwrap_or(SLANET_DEFAULT_SIZE);
        let w = shape
            .and_then(|s| s.get(3).copied())
            .and_then(|d| usize::try_from(d).ok())
            .filter(|&d| (128..=2048).contains(&d))
            .unwrap_or(SLANET_DEFAULT_SIZE);
        (name, h, w)
    };

    let (nchw, ratio_x, ratio_y) = preprocess_table_slanet(bgra, img_w, img_h, target_w, target_h);
    let tensor: DynValue = Tensor::from_array((vec![1usize, 3, target_h, target_w], nchw))
        .map_err(|e| CoreError::http(500, format!("slanet input tensor: {e}")))?
        .into_dyn();

    let outputs = session
        .run(vec![(input_name, tensor)])
        .map_err(|e| CoreError::http(500, format!("SLANet table run failed: {e}")))?;

    let mut structure_out: Option<(Vec<usize>, Vec<f32>)> = None;
    let mut loc_out: Option<(Vec<usize>, Vec<f32>)> = None;

    for (name, val) in outputs.iter() {
        let Ok((shape, data)) = val.try_extract_tensor::<f32>() else {
            continue;
        };
        let dims: Vec<usize> = shape.iter().map(|&d| d.max(0) as usize).collect();
        let last_dim = dims.last().copied().unwrap_or(0);
        let lower = name.to_ascii_lowercase();
        let is_loc = last_dim == 4
            || last_dim == 8
            || lower.contains("loc")
            || lower.contains("box")
            || lower.contains("bbox");
        let is_struct = last_dim > 8
            || lower.contains("struct")
            || lower.contains("logit")
            || lower.contains("prob");

        if is_loc && loc_out.is_none() {
            loc_out = Some((dims, data.to_vec()));
        } else if is_struct && structure_out.is_none() {
            structure_out = Some((dims, data.to_vec()));
        } else if structure_out.is_none() {
            structure_out = Some((dims, data.to_vec()));
        } else if loc_out.is_none() {
            loc_out = Some((dims, data.to_vec()));
        }
    }

    let (struct_dims, struct_data) = structure_out.ok_or_else(|| {
        CoreError::http(500, "SLANet table model returned no structure logits output")
    })?;

    let (seq_len, vocab_size) = match struct_dims.as_slice() {
        [_, s, v] => (*s, *v),
        [s, v] => (*s, *v),
        other => {
            return Err(CoreError::http(
                500,
                format!("unexpected SLANet structure output shape {other:?}"),
            ));
        }
    };
    if seq_len == 0 || vocab_size == 0 {
        return Ok(reconstruct_table_geometric(words));
    }

    let lookup_token = |id: usize| -> String {
        if let Some(v) = vocab {
            v.get(id).cloned().unwrap_or_default()
        } else if id == vocab_size.saturating_sub(1) && vocab_size != DEFAULT_SLANET_VOCAB.len() {
            "eos".to_owned()
        } else {
            DEFAULT_SLANET_VOCAB
                .get(id)
                .copied()
                .unwrap_or("")
                .to_owned()
        }
    };

    let loc_stride = loc_out
        .as_ref()
        .and_then(|(d, _)| d.last().copied())
        .filter(|&s| s == 4 || s == 8)
        .unwrap_or(0);

    let mut decoded_tokens = Vec::with_capacity(seq_len);
    let mut decoded_boxes = Vec::with_capacity(seq_len);

    for t in 0..seq_len {
        let base = t * vocab_size;
        if base + vocab_size > struct_data.len() {
            break;
        }
        let slice = &struct_data[base..base + vocab_size];
        let mut best_id = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (id, &v) in slice.iter().enumerate() {
            if v.is_finite() && v > best_val {
                best_val = v;
                best_id = id;
            }
        }
        let tok = lookup_token(best_id);
        let trimmed = tok.trim();
        if trimmed == "eos" || trimmed == "</s>" || trimmed == "<eos>" {
            break;
        }
        let cell_box = if let Some((_, ref loc_data)) = loc_out
            && loc_stride > 0
            && (t + 1) * loc_stride <= loc_data.len()
        {
            normalize_slanet_box(
                &loc_data[t * loc_stride..(t + 1) * loc_stride],
                ratio_x,
                ratio_y,
                target_w,
                target_h,
            )
        } else {
            None
        };
        decoded_tokens.push(tok);
        decoded_boxes.push(cell_box);
    }

    let result = assemble_table_html(&decoded_tokens, &decoded_boxes, words, "slanet-plus");
    if result.rows == 0 && !words.is_empty() {
        return Ok(reconstruct_table_geometric(words));
    }
    Ok(result)
}

#[derive(Debug, Clone)]
struct NormWord {
    text: String,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
}

#[derive(Debug, Clone)]
struct RowSpan {
    text: String,
    x1: f64,
    x2: f64,
}

/// Pure-Rust geometric table reconstruction fallback.
///
/// Groups words into rows by vertical overlap, merges adjacent words within each row into
/// cell phrases, clusters horizontal x-intervals into aligned columns, detects a header
/// row when 2+ rows are present, and emits clean `<table><thead>...</thead><tbody>...</tbody></table>` HTML.
pub fn reconstruct_table_geometric(words: &[TableWord]) -> TableResult {
    let mut norm: Vec<NormWord> = words
        .iter()
        .filter_map(|w| {
            let t = w.text.trim();
            if t.is_empty() {
                return None;
            }
            Some(NormWord {
                text: t.to_owned(),
                x1: w.x1.min(w.x2),
                y1: w.y1.min(w.y2),
                x2: w.x1.max(w.x2),
                y2: w.y1.max(w.y2),
            })
        })
        .collect();

    if norm.is_empty() {
        return TableResult {
            html: String::new(),
            rows: 0,
            cols: 0,
            engine: "geometric".to_owned(),
        };
    }

    // Median word height for robust vertical row tolerance.
    let mut heights: Vec<f64> = norm
        .iter()
        .map(|w| (w.y2 - w.y1).max(0.0))
        .filter(|&h| h > 1e-6)
        .collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    let median_h = if heights.is_empty() {
        0.02
    } else {
        heights[heights.len() / 2]
    };

    // Estimate average character width for merging multi-word phrases inside a single cell.
    let (total_w, total_chars) = norm.iter().fold((0.0f64, 0usize), |(aw, ac), w| {
        (aw + (w.x2 - w.x1).max(0.0), ac + w.text.chars().count().max(1))
    });
    let char_w = if total_chars > 0 && total_w > 1e-6 {
        total_w / (total_chars as f64)
    } else {
        0.01
    };
    let phrase_gap_thresh = (char_w * 1.6).clamp(0.008, 0.045);

    // 1. Sort top-to-bottom by vertical center, then left-to-right.
    norm.sort_by(|a, b| {
        let acy = (a.y1 + a.y2) * 0.5;
        let bcy = (b.y1 + b.y2) * 0.5;
        acy.total_cmp(&bcy).then_with(|| a.x1.total_cmp(&b.x1))
    });

    // 2. Group words into rows using y-overlap + running row vertical center.
    struct RowCluster {
        sum_cy: f64,
        sum_h: f64,
        words: Vec<NormWord>,
    }
    let mut row_clusters: Vec<RowCluster> = Vec::new();
    for w in norm {
        let wcy = (w.y1 + w.y2) * 0.5;
        let wh = (w.y2 - w.y1).max(median_h * 0.5);

        let mut matched_idx: Option<usize> = None;
        for (ri, rc) in row_clusters.iter().enumerate().rev() {
            let n = rc.words.len() as f64;
            let rcy = rc.sum_cy / n;
            let rh = (rc.sum_h / n).max(median_h * 0.5);
            let ry1 = rcy - rh * 0.5;
            let ry2 = rcy + rh * 0.5;
            let wy1 = wcy - wh * 0.5;
            let wy2 = wcy + wh * 0.5;
            let overlap = (wy2.min(ry2) - wy1.max(ry1)).max(0.0);
            let min_h = wh.min(rh).max(1e-6);

            if overlap >= 0.45 * min_h || (wcy - rcy).abs() <= 0.5 * median_h {
                matched_idx = Some(ri);
                break;
            }
            if wcy - rcy > median_h * 2.5 {
                break;
            }
        }

        if let Some(ri) = matched_idx {
            let rc = &mut row_clusters[ri];
            rc.sum_cy += wcy;
            rc.sum_h += wh;
            rc.words.push(w);
        } else {
            row_clusters.push(RowCluster {
                sum_cy: wcy,
                sum_h: wh,
                words: vec![w],
            });
        }
    }

    // Sort rows top-to-bottom by mean vertical center.
    row_clusters.sort_by(|a, b| {
        let ay = a.sum_cy / (a.words.len() as f64);
        let by = b.sum_cy / (b.words.len() as f64);
        ay.total_cmp(&by)
    });

    // 3. Within each row, sort left-to-right and merge closely spaced words into cell spans.
    let mut row_spans: Vec<Vec<RowSpan>> = Vec::with_capacity(row_clusters.len());
    for mut rc in row_clusters {
        rc.words.sort_by(|a, b| a.x1.total_cmp(&b.x1));
        let mut spans: Vec<RowSpan> = Vec::new();
        for w in rc.words {
            if let Some(last) = spans.last_mut() {
                let gap = w.x1 - last.x2;
                if gap <= phrase_gap_thresh {
                    last.text.push(' ');
                    last.text.push_str(&w.text);
                    last.x2 = last.x2.max(w.x2);
                    continue;
                }
            }
            spans.push(RowSpan {
                text: w.text,
                x1: w.x1,
                x2: w.x2,
            });
        }
        row_spans.push(spans);
    }

    // 4. Cluster x-intervals into columns, seeding from the densest rows first so
    //    wide multi-column spans never collapse distinct columns.
    let mut row_order: Vec<usize> = (0..row_spans.len()).collect();
    row_order.sort_by(|&a, &b| row_spans[b].len().cmp(&row_spans[a].len()));

    let mut col_intervals: Vec<(f64, f64)> = Vec::new();
    for ri in row_order {
        for span in &row_spans[ri] {
            let mut overlapping: Vec<usize> = Vec::new();
            for (ci, &(cx1, cx2)) in col_intervals.iter().enumerate() {
                let overlap = span.x2.min(cx2) - span.x1.max(cx1);
                if overlap > -1e-4 {
                    overlapping.push(ci);
                }
            }
            match overlapping.len() {
                0 => {
                    col_intervals.push((span.x1, span.x2));
                    col_intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                1 => {
                    let ci = overlapping[0];
                    col_intervals[ci].0 = col_intervals[ci].0.min(span.x1);
                    col_intervals[ci].1 = col_intervals[ci].1.max(span.x2);
                }
                _ => {
                    // Spans across multiple existing columns; keep columns separate.
                }
            }
        }
    }

    let num_cols = col_intervals.len().max(1);
    let num_rows = row_spans.len();

    // 5. Assign each row's spans into the aligned column grid.
    let mut grid: Vec<Vec<String>> = vec![vec![String::new(); num_cols]; num_rows];
    for (ri, spans) in row_spans.iter().enumerate() {
        for span in spans {
            let scx = (span.x1 + span.x2) * 0.5;
            let mut best_col = 0usize;
            let mut best_overlap = -1.0f64;
            let mut best_dist = f64::INFINITY;

            for (ci, &(cx1, cx2)) in col_intervals.iter().enumerate() {
                let overlap = (span.x2.min(cx2) - span.x1.max(cx1)).max(0.0);
                let dist = (scx - (cx1 + cx2) * 0.5).abs();
                if overlap > best_overlap + 1e-9
                    || ((overlap - best_overlap).abs() <= 1e-9 && dist < best_dist)
                {
                    best_overlap = overlap;
                    best_dist = dist;
                    best_col = ci;
                }
            }

            let cell = &mut grid[ri][best_col];
            if !cell.is_empty() {
                cell.push(' ');
            }
            cell.push_str(&span.text);
        }
    }

    // 6. Emit clean HTML (`<thead>` for header row when >= 2 rows, `<tbody>` for data rows).
    let mut html = String::from("<table>");
    if num_rows >= 2 {
        html.push_str("<thead><tr>");
        for cell in &grid[0] {
            html.push_str("<th>");
            html.push_str(&escape_html(cell));
            html.push_str("</th>");
        }
        html.push_str("</tr></thead><tbody>");
        for row in &grid[1..] {
            html.push_str("<tr>");
            for cell in row {
                html.push_str("<td>");
                html.push_str(&escape_html(cell));
                html.push_str("</td>");
            }
            html.push_str("</tr>");
        }
        html.push_str("</tbody>");
    } else {
        html.push_str("<tbody><tr>");
        for cell in &grid[0] {
            html.push_str("<td>");
            html.push_str(&escape_html(cell));
            html.push_str("</td>");
        }
        html.push_str("</tr></tbody>");
    }
    html.push_str("</table>");

    TableResult {
        html,
        rows: num_rows,
        cols: num_cols,
        engine: "geometric".to_owned(),
    }
}

/// Resize + white-pad a BGRA8 formula crop to `[1, channels, dst_h, dst_w]` FP32
/// normalized to `[-1.0, 1.0]` (`(x / 255 - 0.5) / 0.5`, white pad = `1.0`).
fn preprocess_formula_crop(
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    channels: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<f32> {
    let w = img_w as usize;
    let h = img_h as usize;
    let scale = (dst_w as f32 / w as f32).min(dst_h as f32 / h as f32);
    let new_w = ((w as f32 * scale).round() as usize).clamp(1, dst_w);
    let new_h = ((h as f32 * scale).round() as usize).clamp(1, dst_h);
    let pad_x = (dst_w - new_w) / 2;
    let pad_y = (dst_h - new_h) / 2;

    let plane = dst_w * dst_h;
    // White background pixel (255) normalized by (1.0 - 0.5) / 0.5 = 1.0.
    let mut out = vec![1.0f32; channels * plane];
    let inv_scale = 1.0 / scale;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let mul2 = 2.0f32 / 255.0;

    if channels == 1 {
        for dy in 0..new_h {
            let sy = ((dy as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_y);
            let (row0, row1, fy_frac) = bgra_row_pair(bgra, w, h, sy);
            let dst_start = (pad_y + dy) * dst_w + pad_x;
            let dst_row = &mut out[dst_start..dst_start + new_w];
            for dx in 0..new_w {
                let sx = ((dx as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_x);
                let [r, g, b] = sample_bgra_rgb_rows(row0, row1, w, sx, fy_frac);
                dst_row[dx] = (0.299 * r + 0.587 * g + 0.114 * b) * mul2 - 1.0;
            }
        }
    } else {
        let (r_plane, gb_planes) = out.split_at_mut(plane);
        let (g_plane, b_plane) = gb_planes.split_at_mut(plane);
        for dy in 0..new_h {
            let sy = ((dy as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_y);
            let (row0, row1, fy_frac) = bgra_row_pair(bgra, w, h, sy);
            let dst_start = (pad_y + dy) * dst_w + pad_x;
            let r_row = &mut r_plane[dst_start..dst_start + new_w];
            let g_row = &mut g_plane[dst_start..dst_start + new_w];
            let b_row = &mut b_plane[dst_start..dst_start + new_w];
            for dx in 0..new_w {
                let sx = ((dx as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_x);
                let [r, g, b] = sample_bgra_rgb_rows(row0, row1, w, sx, fy_frac);
                r_row[dx] = r * mul2 - 1.0;
                g_row[dx] = g * mul2 - 1.0;
                b_row[dx] = b * mul2 - 1.0;
            }
        }
    }
    out
}

fn is_formula_special_token(tok: &str) -> bool {
    matches!(
        tok,
        "" | "<s>"
            | "</s>"
            | "<pad>"
            | "<unk>"
            | "<bos>"
            | "<eos>"
            | "<|endoftext|>"
            | "<|startoftext|>"
            | "[CLS]"
            | "[SEP]"
            | "[PAD]"
            | "[BOS]"
            | "[EOS]"
            | "[UNK]"
    )
}

fn is_formula_eos(token_id: usize, vocab: &[String]) -> bool {
    if token_id == 2 {
        return true;
    }
    matches!(
        vocab.get(token_id).map(String::as_str),
        Some("</s>" | "<eos>" | "<|endoftext|>" | "[EOS]")
    )
}

fn find_formula_bos_id(vocab: &[String]) -> i64 {
    for (idx, tok) in vocab.iter().enumerate() {
        if matches!(
            tok.as_str(),
            "<s>" | "<bos>" | "[BOS]" | "<|startoftext|>"
        ) {
            return idx as i64;
        }
    }
    0
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Decode a sequence of predicted token IDs via `vocab` into a clean LaTeX string.
///
/// Supports Byte-level BPE (`Ġ`/`Ċ`), SentencePiece (`▁`), WordPiece (`##`), and plain
/// LaTeX symbol token vocabularies.
fn detokenize_formula_tokens(token_ids: &[usize], vocab: &[String]) -> String {
    let raw_tokens: Vec<&str> = token_ids
        .iter()
        .filter_map(|&id| vocab.get(id).map(String::as_str))
        .take_while(|&tok| !matches!(tok, "</s>" | "<eos>" | "<|endoftext|>" | "[EOS]"))
        .filter(|tok| !is_formula_special_token(tok))
        .collect();

    if raw_tokens.is_empty() {
        return String::new();
    }

    let uses_subword_markers = vocab
        .iter()
        .any(|t| t.contains('Ġ') || t.contains('▁') || t.starts_with("##"));

    let mut out = String::new();
    if uses_subword_markers {
        let uses_wordpiece = raw_tokens.iter().any(|t| t.starts_with("##"))
            && !raw_tokens.iter().any(|t| t.contains('Ġ') || t.contains('▁'));
        if uses_wordpiece {
            for tok in raw_tokens {
                if let Some(stripped) = tok.strip_prefix("##") {
                    out.push_str(stripped);
                } else {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(tok);
                }
            }
        } else {
            for tok in raw_tokens {
                for ch in tok.chars() {
                    match ch {
                        'Ġ' | '▁' => out.push(' '),
                        'Ċ' => out.push('\n'),
                        _ => out.push(ch),
                    }
                }
            }
        }
    } else {
        // Plain LaTeX token list: avoid spurious spaces around braces/operators,
        // while keeping a space between consecutive alphabetic/command tokens.
        for tok in raw_tokens {
            if !out.is_empty() {
                let prev = out.chars().last().unwrap_or(' ');
                let next = tok.chars().next().unwrap_or(' ');
                let need_space = prev.is_ascii_alphabetic() && next.is_ascii_alphabetic();
                if need_space {
                    out.push(' ');
                }
            }
            out.push_str(tok);
        }
    }

    collapse_spaces(out.trim())
}

#[derive(Debug)]
enum DecoderFeedSpec {
    InputIds { name: String, is_i32: bool },
    EncoderHiddenStates { name: String },
    DecoderAttentionMask { name: String, is_i32: bool },
    /// Immutable tensors (`encoder_attention_mask`, `use_cache_branch = false`, empty `past_key_values.*`)
    /// built once before the decoding loop and borrowed via `SessionInputValue::from` every step.
    Static { name: String, value: DynValue },
}

fn extract_f32_tensor(val: &DynValue, label: &str) -> CoreResult<(Vec<usize>, Vec<f32>)> {
    let (shape, data) = val
        .try_extract_tensor::<f32>()
        .map_err(|e| CoreError::http(500, format!("{label}: {e}")))?;
    let dims: Vec<usize> = shape.iter().map(|&d| d.max(0) as usize).collect();
    Ok((dims, data.to_vec()))
}

fn argmax_last_logit(val: &DynValue) -> CoreResult<Option<usize>> {
    let (shape, logits) = val
        .try_extract_tensor::<f32>()
        .map_err(|e| CoreError::http(500, format!("formula decoder logits extract: {e}")))?;
    let dims: Vec<usize> = shape.iter().map(|&d| d.max(0) as usize).collect();

    let (vocab_size, last_offset) = match dims.as_slice() {
        [_, s, v] if *s > 0 && *v > 0 => (*v, (s - 1) * v),
        [_, v] if *v > 0 => (*v, 0),
        other => {
            return Err(CoreError::http(
                500,
                format!("unexpected formula decoder logits shape {other:?}"),
            ));
        }
    };
    if last_offset + vocab_size > logits.len() {
        return Ok(None);
    }

    let last_logits = &logits[last_offset..last_offset + vocab_size];
    let mut best_id = 0usize;
    let mut best_val = f32::NEG_INFINITY;
    for (id, &v) in last_logits.iter().enumerate() {
        if v.is_finite() && v > best_val {
            best_val = v;
            best_id = id;
        }
    }
    Ok(Some(best_id))
}

/// Recognize a cropped math formula BGRA8 image into LaTeX using an encoder-decoder
/// ONNX model pair (`Pix2Text-MFR` / `UniMERNet`).
#[allow(clippy::too_many_arguments)]
pub fn recognize_formula_onnx(
    encoder_path: &Path,
    decoder_path: &Path,
    vocab: &[String],
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    max_tokens: usize,
    accelerator: AcceleratorMode,
) -> CoreResult<FormulaResult> {
    validate_bgra(bgra, img_w, img_h)?;
    if vocab.is_empty() {
        return Err(CoreError::InvalidInput(
            "formula vocabulary must not be empty".into(),
        ));
    }
    let max_steps = max_tokens.min(FORMULA_MAX_TOKENS_CAP);
    if max_steps == 0 {
        return Ok(FormulaResult {
            latex: String::new(),
            tokens: 0,
        });
    }

    // 1. Run encoder and copy out encoder_hidden_states so the encoder lock is released.
    let (enc_dims, enc_hidden): (Vec<usize>, Vec<f32>) = {
        let enc_arc = get_or_load_session(encoder_path, accelerator)?;
        let mut enc_session = enc_arc
            .lock()
            .map_err(|_| CoreError::http(500, "ONNX encoder session mutex poisoned"))?;

        let (input_name, channels, dst_h, dst_w) = {
            let inp = enc_session
                .inputs()
                .first()
                .ok_or_else(|| CoreError::http(500, "Formula encoder model has no inputs"))?;
            let name = inp.name().to_owned();
            let shape = inp.dtype().tensor_shape();
            let c = shape
                .and_then(|s| s.get(1).copied())
                .and_then(|d| usize::try_from(d).ok())
                .filter(|&d| d == 1 || d == 3)
                .unwrap_or(3);
            let h = shape
                .and_then(|s| s.get(2).copied())
                .and_then(|d| usize::try_from(d).ok())
                .filter(|&d| (32..=2048).contains(&d))
                .unwrap_or(384);
            let w = shape
                .and_then(|s| s.get(3).copied())
                .and_then(|d| usize::try_from(d).ok())
                .filter(|&d| (32..=2048).contains(&d))
                .unwrap_or(384);
            (name, c, h, w)
        };

        let nchw = preprocess_formula_crop(bgra, img_w, img_h, channels, dst_w, dst_h);
        let img_tensor: DynValue =
            Tensor::from_array((vec![1usize, channels, dst_h, dst_w], nchw))
                .map_err(|e| CoreError::http(500, format!("formula encoder input: {e}")))?
                .into_dyn();

        let outputs = enc_session
            .run(vec![(input_name, img_tensor)])
            .map_err(|e| CoreError::http(500, format!("formula encoder run failed: {e}")))?;

        if let Some(v) = outputs
            .get("last_hidden_state")
            .or_else(|| outputs.get("encoder_hidden_states"))
        {
            extract_f32_tensor(v, "formula encoder output extract")?
        } else {
            let (_, first_out) = outputs
                .iter()
                .next()
                .ok_or_else(|| CoreError::http(500, "formula encoder returned no outputs"))?;
            extract_f32_tensor(&first_out, "formula encoder output extract")?
        }
    };

    let enc_seq_len = enc_dims.get(1).copied().unwrap_or(1).max(1);

    // 2. Build the encoder hidden-states tensor once (borrowed per step with zero copy),
    //    inspect decoder inputs once, and run greedy autoregressive decoding.
    //
    //    Note on KV-cache (`use_cache_branch = true`): not yet enabled because this runner
    //    accepts arbitrary encoder-decoder ONNX exports (`Pix2Text-MFR`, `UniMERNet`, etc.)
    //    without a verified sidecar schema. Wiring KV caching safely requires knowing:
    //      - exact `past_key_values.*` input <-> `present.*` output name mapping
    //        (e.g. `decoder.key`/`decoder.value` vs `encoder.key`/`encoder.value`),
    //      - which KV tensors are self-attention (updated every step) vs cross-attention
    //        (static after step 0),
    //      - exact element dtype (`f32` vs `f16`) and `[batch, heads, seq, head_dim]` shape,
    //      - whether `input_ids` must be sliced to length 1 and how `decoder_attention_mask`
    //        is expected when `use_cache_branch = true`.
    let enc_hidden_tensor: Tensor<f32> = Tensor::from_array((enc_dims, enc_hidden))
        .map_err(|e| CoreError::http(500, format!("decoder encoder_hidden_states: {e}")))?;

    let dec_arc = get_or_load_session(decoder_path, accelerator)?;
    let mut dec_session = dec_arc
        .lock()
        .map_err(|_| CoreError::http(500, "ONNX decoder session mutex poisoned"))?;

    let mut specs: Vec<DecoderFeedSpec> = Vec::with_capacity(dec_session.inputs().len());
    for inp in dec_session.inputs() {
        let name = inp.name().to_owned();
        let lower = name.to_ascii_lowercase();
        let ty = inp.dtype().tensor_type();
        let shape = inp.dtype().tensor_shape();
        let is_i32 = ty == Some(TensorElementType::Int32);

        if lower == "use_cache_branch" || ty == Some(TensorElementType::Bool) {
            let value: DynValue = Tensor::from_array((vec![1usize], vec![false]))
                .map_err(|e| CoreError::http(500, format!("decoder cache flag: {e}")))?
                .into_dyn();
            specs.push(DecoderFeedSpec::Static { name, value });
        } else if lower.contains("past_key_values") || lower.starts_with("past_") {
            let num_heads = shape
                .and_then(|s| s.get(1).copied())
                .and_then(|d| usize::try_from(d).ok())
                .filter(|&d| d > 0)
                .unwrap_or(8);
            let head_dim = shape
                .and_then(|s| s.get(3).copied())
                .and_then(|d| usize::try_from(d).ok())
                .filter(|&d| d > 0)
                .unwrap_or(64);
            let value: DynValue =
                Tensor::from_array((vec![1usize, num_heads, 0, head_dim], Vec::<f32>::new()))
                    .map_err(|e| CoreError::http(500, format!("decoder past kv: {e}")))?
                    .into_dyn();
            specs.push(DecoderFeedSpec::Static { name, value });
        } else if lower.contains("encoder") && lower.contains("mask") {
            let value: DynValue = if is_i32 {
                Tensor::from_array((vec![1usize, enc_seq_len], vec![1i32; enc_seq_len]))
                    .map_err(|e| CoreError::http(500, format!("decoder enc mask: {e}")))?
                    .into_dyn()
            } else {
                Tensor::from_array((vec![1usize, enc_seq_len], vec![1i64; enc_seq_len]))
                    .map_err(|e| CoreError::http(500, format!("decoder enc mask: {e}")))?
                    .into_dyn()
            };
            specs.push(DecoderFeedSpec::Static { name, value });
        } else if lower.contains("mask") {
            specs.push(DecoderFeedSpec::DecoderAttentionMask { name, is_i32 });
        } else if lower.contains("hidden") || ty == Some(TensorElementType::Float32) {
            specs.push(DecoderFeedSpec::EncoderHiddenStates { name });
        } else {
            specs.push(DecoderFeedSpec::InputIds { name, is_i32 });
        }
    }

    let need_i32_ids = specs
        .iter()
        .any(|s| matches!(s, DecoderFeedSpec::InputIds { is_i32: true, .. }));
    let need_i64_ids = specs
        .iter()
        .any(|s| matches!(s, DecoderFeedSpec::InputIds { is_i32: false, .. }));
    let need_i32_dec_mask = specs
        .iter()
        .any(|s| matches!(s, DecoderFeedSpec::DecoderAttentionMask { is_i32: true, .. }));
    let need_i64_dec_mask = specs
        .iter()
        .any(|s| matches!(s, DecoderFeedSpec::DecoderAttentionMask { is_i32: false, .. }));

    let bos_id = find_formula_bos_id(vocab);
    let mut seq_ids_i64: Vec<i64> = if need_i64_ids {
        let mut v = Vec::with_capacity(max_steps + 1);
        v.push(bos_id);
        v
    } else {
        Vec::new()
    };
    let mut seq_ids_i32: Vec<i32> = if need_i32_ids {
        let mut v = Vec::with_capacity(max_steps + 1);
        v.push(bos_id as i32);
        v
    } else {
        Vec::new()
    };
    let mut dec_mask_i64: Vec<i64> = if need_i64_dec_mask {
        let mut v = Vec::with_capacity(max_steps + 1);
        v.push(1);
        v
    } else {
        Vec::new()
    };
    let mut dec_mask_i32: Vec<i32> = if need_i32_dec_mask {
        let mut v = Vec::with_capacity(max_steps + 1);
        v.push(1);
        v
    } else {
        Vec::new()
    };
    let mut emitted_ids: Vec<usize> = Vec::with_capacity(max_steps);

    for _ in 0..max_steps {
        let cur_len = emitted_ids.len() + 1;
        let best_id_opt = {
            let mut feeds: Vec<(&str, SessionInputValue<'_>)> = Vec::with_capacity(specs.len());
            for spec in &specs {
                match spec {
                    DecoderFeedSpec::InputIds { name, is_i32 } => {
                        let val: SessionInputValue<'_> = if *is_i32 {
                            SessionInputValue::from(
                                TensorRef::from_array_view((
                                    [1usize, cur_len],
                                    seq_ids_i32.as_slice(),
                                ))
                                .map_err(|e| {
                                    CoreError::http(500, format!("decoder input_ids: {e}"))
                                })?,
                            )
                        } else {
                            SessionInputValue::from(
                                TensorRef::from_array_view((
                                    [1usize, cur_len],
                                    seq_ids_i64.as_slice(),
                                ))
                                .map_err(|e| {
                                    CoreError::http(500, format!("decoder input_ids: {e}"))
                                })?,
                            )
                        };
                        feeds.push((name.as_str(), val));
                    }
                    DecoderFeedSpec::EncoderHiddenStates { name } => {
                        feeds.push((name.as_str(), SessionInputValue::from(&enc_hidden_tensor)));
                    }
                    DecoderFeedSpec::DecoderAttentionMask { name, is_i32 } => {
                        let val: SessionInputValue<'_> = if *is_i32 {
                            SessionInputValue::from(
                                TensorRef::from_array_view((
                                    [1usize, cur_len],
                                    dec_mask_i32.as_slice(),
                                ))
                                .map_err(|e| CoreError::http(500, format!("decoder mask: {e}")))?,
                            )
                        } else {
                            SessionInputValue::from(
                                TensorRef::from_array_view((
                                    [1usize, cur_len],
                                    dec_mask_i64.as_slice(),
                                ))
                                .map_err(|e| CoreError::http(500, format!("decoder mask: {e}")))?,
                            )
                        };
                        feeds.push((name.as_str(), val));
                    }
                    DecoderFeedSpec::Static { name, value } => {
                        feeds.push((name.as_str(), SessionInputValue::from(value)));
                    }
                }
            }

            let outputs = dec_session
                .run(feeds)
                .map_err(|e| CoreError::http(500, format!("formula decoder run failed: {e}")))?;

            if let Some(v) = outputs.get("logits") {
                argmax_last_logit(v)?
            } else {
                let (_, first_out) = outputs
                    .iter()
                    .next()
                    .ok_or_else(|| CoreError::http(500, "formula decoder returned no outputs"))?;
                argmax_last_logit(&first_out)?
            }
        };
        let Some(best_id) = best_id_opt else {
            break;
        };

        if is_formula_eos(best_id, vocab) {
            break;
        }
        if need_i64_ids {
            seq_ids_i64.push(best_id as i64);
        }
        if need_i32_ids {
            seq_ids_i32.push(best_id as i32);
        }
        if need_i64_dec_mask {
            dec_mask_i64.push(1);
        }
        if need_i32_dec_mask {
            dec_mask_i32.push(1);
        }
        emitted_ids.push(best_id);
    }

    let latex = detokenize_formula_tokens(&emitted_ids, vocab);
    Ok(FormulaResult {
        latex,
        tokens: emitted_ids.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x1: f64, y1: f64, x2: f64, y2: f64) -> TableWord {
        TableWord {
            text: text.to_owned(),
            x1,
            y1,
            x2,
            y2,
        }
    }

    #[test]
    fn geometric_empty_input_returns_empty_table() {
        let res = reconstruct_table_geometric(&[]);
        assert_eq!(res.html, "");
        assert_eq!(res.rows, 0);
        assert_eq!(res.cols, 0);
        assert_eq!(res.engine, "geometric");
    }

    #[test]
    fn geometric_multi_row_multi_column_with_header_and_phrases() {
        let words = vec![
            // Row 0 (header)
            word("Model", 0.02, 0.05, 0.14, 0.15),
            word("Name", 0.15, 0.05, 0.25, 0.15),
            word("Acc", 0.45, 0.05, 0.55, 0.15),
            word("F1", 0.78, 0.05, 0.85, 0.15),
            // Row 1
            word("ResNet", 0.02, 0.35, 0.15, 0.45),
            word("50", 0.16, 0.35, 0.22, 0.45),
            word("92.4", 0.45, 0.35, 0.56, 0.45),
            word("0.91", 0.78, 0.35, 0.88, 0.45),
            // Row 2 (missing middle cell to verify column alignment)
            word("ViT", 0.02, 0.65, 0.10, 0.75),
            word("0.95", 0.78, 0.65, 0.88, 0.75),
        ];

        let res = reconstruct_table_geometric(&words);
        assert_eq!(res.rows, 3);
        assert_eq!(res.cols, 3);
        assert_eq!(res.engine, "geometric");
        assert_eq!(
            res.html,
            "<table><thead><tr><th>Model Name</th><th>Acc</th><th>F1</th></tr></thead>\
             <tbody><tr><td>ResNet 50</td><td>92.4</td><td>0.91</td></tr>\
             <tr><td>ViT</td><td></td><td>0.95</td></tr></tbody></table>"
        );
    }

    #[test]
    fn geometric_escapes_html_special_characters() {
        let words = vec![
            word("A & B", 0.05, 0.05, 0.30, 0.18),
            word("x < y > z", 0.55, 0.05, 0.90, 0.18),
            word("\"quoted\"", 0.05, 0.50, 0.30, 0.65),
            word("it's", 0.55, 0.50, 0.80, 0.65),
        ];
        let res = reconstruct_table_geometric(&words);
        assert_eq!(res.rows, 2);
        assert_eq!(res.cols, 2);
        assert!(res.html.contains("<th>A &amp; B</th>"));
        assert!(res.html.contains("<th>x &lt; y &gt; z</th>"));
        assert!(res.html.contains("<td>&quot;quoted&quot;</td>"));
        assert!(res.html.contains("<td>it&#39;s</td>"));
    }

    #[test]
    fn assemble_slanet_tokens_with_colspan_rowspan_and_word_matching() {
        let tokens: Vec<String> = [
            "sos",
            "<thead>",
            "<tr>",
            "<td",
            " rowspan=\"2\"",
            ">",
            "</td>",
            "<td",
            " colspan=\"2\"",
            ">",
            "</td>",
            "</tr>",
            "<tr>",
            "<td></td>",
            "<td></td>",
            "</tr>",
            "</thead>",
            "<tbody>",
            "<tr>",
            "<td></td>",
            "<td></td>",
            "<td></td>",
            "</tr>",
            "</tbody>",
            "eos",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let mut boxes: Vec<Option<[f64; 4]>> = vec![None; tokens.len()];
        // Header row 0: [Metric (rowspan 2)] [Scores (colspan 2)]
        boxes[3] = Some([0.0, 0.0, 0.33, 0.60]);
        boxes[7] = Some([0.33, 0.0, 1.0, 0.30]);
        // Header row 1: [P] [R]
        boxes[13] = Some([0.33, 0.30, 0.66, 0.60]);
        boxes[14] = Some([0.66, 0.30, 1.0, 0.60]);
        // Body row: [A & B] [0.8] [0.9]
        boxes[19] = Some([0.0, 0.60, 0.33, 1.0]);
        boxes[20] = Some([0.33, 0.60, 0.66, 1.0]);
        boxes[21] = Some([0.66, 0.60, 1.0, 1.0]);

        let words = vec![
            word("Metric", 0.05, 0.22, 0.25, 0.38),
            word("Scores", 0.55, 0.08, 0.78, 0.22),
            word("P", 0.45, 0.38, 0.52, 0.52),
            word("R", 0.80, 0.38, 0.86, 0.52),
            word("A & B", 0.05, 0.72, 0.28, 0.88),
            word("0.8", 0.44, 0.72, 0.55, 0.88),
            word("0.9", 0.77, 0.72, 0.89, 0.88),
        ];

        let res = assemble_table_html(&tokens, &boxes, &words, "slanet-plus");
        assert_eq!(res.rows, 3);
        assert_eq!(res.cols, 3);
        assert_eq!(res.engine, "slanet-plus");
        assert_eq!(
            res.html,
            "<table><thead>\
             <tr><td rowspan=\"2\">Metric</td><td colspan=\"2\">Scores</td></tr>\
             <tr><td>P</td><td>R</td></tr>\
             </thead><tbody>\
             <tr><td>A &amp; B</td><td>0.8</td><td>0.9</td></tr>\
             </tbody></table>"
        );
    }

    #[test]
    fn normalize_slanet_box_handles_4_coord_and_8_coord_quads() {
        // 4-coord normalized in padded 488x488 canvas where image occupies top half (ratio_y = 0.5)
        let b4 = normalize_slanet_box(&[0.2, 0.1, 0.8, 0.4], 1.0, 0.5, 488, 488).expect("4-coord");
        assert!((b4[0] - 0.2).abs() < 1e-6);
        assert!((b4[1] - 0.2).abs() < 1e-6);
        assert!((b4[2] - 0.8).abs() < 1e-6);
        assert!((b4[3] - 0.8).abs() < 1e-6);

        // 8-coord quad in pixel space [0..488]
        let quad = [48.8, 97.6, 244.0, 97.6, 244.0, 195.2, 48.8, 195.2];
        let b8 = normalize_slanet_box(&quad, 1.0, 1.0, 488, 488).expect("8-coord");
        assert!((b8[0] - 0.1).abs() < 1e-5);
        assert!((b8[1] - 0.2).abs() < 1e-5);
        assert!((b8[2] - 0.5).abs() < 1e-5);
        assert!((b8[3] - 0.4).abs() < 1e-5);
    }

    #[test]
    fn detokenize_formula_bpe_sentencepiece_wordpiece_and_plain_latex() {
        // Byte-level BPE (Pix2Text-MFR / RoBERTa style)
        let bpe_vocab: Vec<String> = vec![
            "<s>", "<pad>", "</s>", "Ġ\\frac", "{", "a", "}", "{", "b", "}", "Ġ+", "Ġc",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let latex = detokenize_formula_tokens(&[0, 3, 4, 5, 6, 7, 8, 9, 10, 11, 2, 5], &bpe_vocab);
        assert_eq!(latex, "\\frac{a}{b} + c");
        assert!(is_formula_eos(2, &bpe_vocab));

        // SentencePiece style
        let sp_vocab: Vec<String> = vec!["<s>", "<pad>", "</s>", "▁E", "▁=", "▁mc", "^2"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            detokenize_formula_tokens(&[3, 4, 5, 6], &sp_vocab),
            "E = mc^2"
        );

        // WordPiece style
        let wp_vocab: Vec<String> = vec!["[CLS]", "[PAD]", "[SEP]", "\\sum", "##_i", "x", "##_i"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            detokenize_formula_tokens(&[0, 3, 4, 5, 6], &wp_vocab),
            "\\sum_i x_i"
        );

        // Plain LaTeX token list
        let plain_vocab: Vec<String> = vec!["<bos>", "<eos>", "\\alpha", "x", "+", "\\frac", "{", "1", "}", "{", "2", "}"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(is_formula_eos(1, &plain_vocab));
        assert_eq!(
            detokenize_formula_tokens(&[0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 1], &plain_vocab),
            "\\alpha x+\\frac{1}{2}"
        );
    }

    #[test]
    fn preprocess_table_and_formula_preserve_channels_and_padding() {
        // 4x2 solid pure red BGRA (B=0, G=0, R=255, A=255)
        let mut bgra = vec![0u8; 4 * 2 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[2] = 255;
            px[3] = 255;
        }

        // SLANet preprocess into 8x8 -> active area is 8x4 at top-left, bottom 4 rows padded with 0.0
        let (nchw, rx, ry) = preprocess_table_slanet(&bgra, 4, 2, 8, 8);
        assert!((rx - 1.0).abs() < 1e-6);
        assert!((ry - 0.5).abs() < 1e-6);
        let plane = 64;
        let expected_r = (1.0 - IMAGENET_MEAN[0]) / IMAGENET_STD[0];
        let expected_g = (0.0 - IMAGENET_MEAN[1]) / IMAGENET_STD[1];
        assert!((nchw[0] - expected_r).abs() < 1e-4);
        assert!((nchw[plane] - expected_g).abs() < 1e-4);
        // Bottom padded row (y=6) must be 0.0
        assert!(nchw[6 * 8].abs() < 1e-6);

        // Formula grayscale preprocess into 8x8 -> active area is 8x4 centered at y=2..6, top/bottom padded with +1.0 (white)
        let gray = preprocess_formula_crop(&bgra, 4, 2, 1, 8, 8);
        assert_eq!(gray.len(), 64);
        assert!((gray[0] - 1.0).abs() < 1e-6); // top white padding
        let expected_gray = (0.299 - 0.5) * 2.0;
        assert!((gray[3 * 8 + 4] - expected_gray).abs() < 1e-4);
    }
}
