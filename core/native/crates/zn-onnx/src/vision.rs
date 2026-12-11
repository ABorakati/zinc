//! Native vision document-layout runners for optional downloadable ONNX models:
//! - `doclayout-yolo`: DocLayout-YOLO DocStructBench (`[1, 3, 1024, 1024]` FP32 letterboxed RGB)
//! - `docling-heron`: IBM Docling `docling-layout-heron` RT-DETRv2 (`[1, 3, 640, 640]` uint8/FP32 + `orig_target_sizes`)
//! - `pp-doclayout`: PaddlePaddle PP-DocLayout RT-DETR (`image [1, 3, 640, 640]` + `im_shape` + `scale_factor`)
//!
//! Consumes raw BGRA page pixels from `zn_pdf.dll` directly in Rust and outputs
//! normalized PDF user-space bounding boxes (`[x1, y1, x2, y2]`, bottom-left origin).

use std::path::Path;

use ort::value::{DynValue, Tensor, TensorElementType};
use serde::Serialize;
use zn_base::error::{CoreError, CoreResult};

use crate::{AcceleratorMode, get_or_load_session};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedRegion {
    /// Zinc `BlockType`: title, heading, paragraph, list, figure, table, caption, equation, footnote, header, footer, other.
    pub kind: String,
    /// Original model class name for debugging/diagnostics.
    pub raw_label: String,
    pub score: f32,
    /// `[x1, y1, x2, y2]` in PDF user space (bottom-left origin, points).
    pub rect: [f64; 4],
}

/// Convert pixel-space `[x1, y1, x2, y2]` (top-left origin) into PDF user-space `[x1, y1, x2, y2]` (bottom-left origin).
pub fn pixel_to_pdf_rect(
    px: [f32; 4],
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
) -> [f64; 4] {
    let sx = page_w / (img_w.max(1) as f64);
    let sy = page_h / (img_h.max(1) as f64);
    let x1 = (px[0] as f64 * sx).clamp(0.0, page_w);
    let x2 = (px[2] as f64 * sx).clamp(0.0, page_w);
    let top_y = (px[1] as f64 * sy).clamp(0.0, page_h);
    let bot_y = (px[3] as f64 * sy).clamp(0.0, page_h);
    let pdf_y1 = (page_h - bot_y).clamp(0.0, page_h);
    let pdf_y2 = (page_h - top_y).clamp(0.0, page_h);
    [x1.min(x2), pdf_y1.min(pdf_y2), x1.max(x2), pdf_y1.max(pdf_y2)]
}

#[derive(Debug, Clone)]
struct RawBox {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    score: f32,
    cls: usize,
}

fn iou(a: &RawBox, b: &RawBox) -> f32 {
    let ix1 = a.x1.max(b.x1);
    let iy1 = a.y1.max(b.y1);
    let ix2 = a.x2.min(b.x2);
    let iy2 = a.y2.min(b.y2);
    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a.x2 - a.x1).max(0.0) * (a.y2 - a.y1).max(0.0);
    let area_b = (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0);
    inter / (area_a + area_b - inter + 1e-6)
}

fn nms(mut boxes: Vec<RawBox>, iou_thresh: f32, class_agnostic: bool) -> Vec<RawBox> {
    boxes.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<RawBox> = Vec::with_capacity(boxes.len());
    for cand in boxes {
        let suppressed = keep.iter().any(|k| {
            (class_agnostic || k.cls == cand.cls) && iou(k, &cand) > iou_thresh
        });
        if !suppressed {
            keep.push(cand);
        }
    }
    keep
}

/// Bilinear sample two pre-sliced BGRA scanlines (`row0`, `row1`, each `w * 4` bytes) at horizontal
/// coordinate `fx` with vertical blend weight `dy` in `[0, 1]`, returning `[R, G, B]` in `0..=255`.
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

    // BGRA layout: index 2 = R, 1 = G, 0 = B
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

/// Letterbox-resize BGRA -> NCHW `[1, 3, target, target]` float32 in `[0, 1]`, returning `(data, scale, pad_x, pad_y)`.
fn letterbox_bgra_to_nchw_f32(
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    target: usize,
) -> (Vec<f32>, f32, f32, f32) {
    let w = img_w as usize;
    let h = img_h as usize;
    let scale = (target as f32 / w as f32).min(target as f32 / h as f32);
    let new_w = ((w as f32 * scale).round() as usize).clamp(1, target);
    let new_h = ((h as f32 * scale).round() as usize).clamp(1, target);
    let pad_x = ((target - new_w) as f32 * 0.5).floor();
    let pad_y = ((target - new_h) as f32 * 0.5).floor();
    let ox = pad_x as usize;
    let oy = pad_y as usize;

    let plane = target * target;
    let pad_val = 114.0f32 / 255.0;
    let mut out = vec![pad_val; 3 * plane];
    let (r_plane, gb_planes) = out.split_at_mut(plane);
    let (g_plane, b_plane) = gb_planes.split_at_mut(plane);
    let inv_scale = 1.0 / scale;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let inv255 = 1.0f32 / 255.0;

    for dy in 0..new_h {
        let sy = ((dy as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_y);
        let (row0, row1, fy_frac) = bgra_row_pair(bgra, w, h, sy);
        let dst_start = (oy + dy) * target + ox;
        let r_row = &mut r_plane[dst_start..dst_start + new_w];
        let g_row = &mut g_plane[dst_start..dst_start + new_w];
        let b_row = &mut b_plane[dst_start..dst_start + new_w];
        for dx in 0..new_w {
            let sx = ((dx as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, max_x);
            let [r, g, b] = sample_bgra_rgb_rows(row0, row1, w, sx, fy_frac);
            r_row[dx] = r * inv255;
            g_row[dx] = g * inv255;
            b_row[dx] = b * inv255;
        }
    }
    (out, scale, pad_x, pad_y)
}

/// Stretch-resize BGRA -> NCHW `[1, 3, dst_h, dst_w]` in `u8` (`0..=255`).
fn resize_bgra_to_nchw_u8(bgra: &[u8], img_w: u32, img_h: u32, dst_w: usize, dst_h: usize) -> Vec<u8> {
    let w = img_w as usize;
    let h = img_h as usize;
    let plane = dst_w * dst_h;
    let mut out = vec![0u8; 3 * plane];
    let (r_plane, gb_planes) = out.split_at_mut(plane);
    let (g_plane, b_plane) = gb_planes.split_at_mut(plane);
    let sx_step = w as f32 / dst_w as f32;
    let sy_step = h as f32 / dst_h as f32;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * sy_step - 0.5).clamp(0.0, max_y);
        let (row0, row1, fy_frac) = bgra_row_pair(bgra, w, h, sy);
        let dst_start = dy * dst_w;
        let r_row = &mut r_plane[dst_start..dst_start + dst_w];
        let g_row = &mut g_plane[dst_start..dst_start + dst_w];
        let b_row = &mut b_plane[dst_start..dst_start + dst_w];
        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * sx_step - 0.5).clamp(0.0, max_x);
            let [r, g, b] = sample_bgra_rgb_rows(row0, row1, w, sx, fy_frac);
            r_row[dx] = r.round().clamp(0.0, 255.0) as u8;
            g_row[dx] = g.round().clamp(0.0, 255.0) as u8;
            b_row[dx] = b.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Stretch-resize BGRA -> NCHW `[1, 3, dst_h, dst_w]` directly in `f32` (`[0, 1]`) in a single pass.
fn resize_bgra_to_nchw_f32(bgra: &[u8], img_w: u32, img_h: u32, dst_w: usize, dst_h: usize) -> Vec<f32> {
    let w = img_w as usize;
    let h = img_h as usize;
    let plane = dst_w * dst_h;
    let mut out = vec![0.0f32; 3 * plane];
    let (r_plane, gb_planes) = out.split_at_mut(plane);
    let (g_plane, b_plane) = gb_planes.split_at_mut(plane);
    let sx_step = w as f32 / dst_w as f32;
    let sy_step = h as f32 / dst_h as f32;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let inv255 = 1.0f32 / 255.0;
    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * sy_step - 0.5).clamp(0.0, max_y);
        let (row0, row1, fy_frac) = bgra_row_pair(bgra, w, h, sy);
        let dst_start = dy * dst_w;
        let r_row = &mut r_plane[dst_start..dst_start + dst_w];
        let g_row = &mut g_plane[dst_start..dst_start + dst_w];
        let b_row = &mut b_plane[dst_start..dst_start + dst_w];
        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * sx_step - 0.5).clamp(0.0, max_x);
            let [r, g, b] = sample_bgra_rgb_rows(row0, row1, w, sx, fy_frac);
            r_row[dx] = (r * inv255).clamp(0.0, 1.0);
            g_row[dx] = (g * inv255).clamp(0.0, 1.0);
            b_row[dx] = (b * inv255).clamp(0.0, 1.0);
        }
    }
    out
}

fn doclayout_yolo_class(cls: usize) -> (&'static str, &'static str) {
    // DocStructBench 10 classes
    match cls {
        0 => ("heading", "title"),
        1 => ("paragraph", "plain text"),
        2 => ("other", "abandon"),
        3 => ("figure", "figure"),
        4 => ("caption", "figure_caption"),
        5 => ("table", "table"),
        6 => ("caption", "table_caption"),
        7 => ("footnote", "table_footnote"),
        8 => ("equation", "isolate_formula"),
        9 => ("caption", "formula_caption"),
        _ => ("other", "unknown"),
    }
}

fn docling_heron_class(cls: usize) -> (&'static str, &'static str) {
    // DocLayNet / Docling Heron 17-class label set (0-indexed; handles both 0-based and 1-based by clamping)
    match cls {
        0 => ("caption", "Caption"),
        1 => ("footnote", "Footnote"),
        2 => ("equation", "Formula"),
        3 => ("list", "List-item"),
        4 => ("footer", "Page-footer"),
        5 => ("header", "Page-header"),
        6 => ("figure", "Picture"),
        7 => ("heading", "Section-header"),
        8 => ("table", "Table"),
        9 => ("paragraph", "Text"),
        10 => ("title", "Title"),
        11 => ("other", "Document Index"),
        12 => ("other", "Code"),
        13 => ("other", "Checkbox-Selected"),
        14 => ("other", "Checkbox-Unselected"),
        15 => ("other", "Form"),
        16 => ("other", "Key-Value Region"),
        _ => ("other", "Unknown"),
    }
}

fn pp_doclayout_class(cls: usize) -> (&'static str, &'static str) {
    match cls {
        0 => ("title", "paragraph_title"),
        1 => ("figure", "image"),
        2 => ("paragraph", "text"),
        3 => ("other", "number"),
        4 => ("paragraph", "abstract"),
        5 => ("other", "content"),
        6 => ("caption", "figure_title"),
        7 => ("equation", "formula"),
        8 => ("table", "table"),
        9 => ("caption", "table_title"),
        10 => ("reference", "reference"),
        11 => ("title", "doc_title"),
        12 => ("footnote", "footnote"),
        13 => ("header", "header"),
        14 => ("other", "algorithm"),
        15 => ("footer", "footer"),
        16 => ("other", "seal"),
        17 => ("figure", "chart"),
        18 => ("equation", "formula_number"),
        19 => ("other", "aside_text"),
        20 => ("heading", "reference_content"),
        _ => ("other", "unknown"),
    }
}

/// Run a downloaded visual document-layout ONNX model over raw BGRA page pixels.
#[allow(clippy::too_many_arguments)]
pub fn detect_layout(
    engine: &str,
    model_path: &Path,
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: f32,
    accelerator: AcceleratorMode,
) -> CoreResult<Vec<DetectedRegion>> {
    let expected_bytes = (img_w as usize)
        .checked_mul(img_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| CoreError::InvalidInput("image dimensions overflow".into()))?;
    if bgra.len() < expected_bytes || img_w == 0 || img_h == 0 {
        return Err(CoreError::InvalidInput(format!(
            "invalid BGRA pixel buffer: got {} bytes for {}x{}",
            bgra.len(),
            img_w,
            img_h
        )));
    }

    match engine {
        "doclayout-yolo" => run_doclayout_yolo(
            model_path,
            bgra,
            img_w,
            img_h,
            page_w,
            page_h,
            conf_threshold,
            accelerator,
        ),
        "docling-heron" => run_docling_heron(
            model_path,
            bgra,
            img_w,
            img_h,
            page_w,
            page_h,
            conf_threshold,
            accelerator,
        ),
        "pp-doclayout" => run_pp_doclayout(
            model_path,
            bgra,
            img_w,
            img_h,
            page_w,
            page_h,
            conf_threshold,
            accelerator,
        ),
        other => Err(CoreError::InvalidInput(format!(
            "unsupported vision layout engine '{other}'"
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_doclayout_yolo(
    model_path: &Path,
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: f32,
    accelerator: AcceleratorMode,
) -> CoreResult<Vec<DetectedRegion>> {
    let session_arc = get_or_load_session(model_path, accelerator)?;
    let mut session = session_arc
        .lock()
        .map_err(|_| CoreError::http(500, "ONNX session mutex poisoned"))?;

    let (input_name, target_size) = {
        let inp = session
            .inputs()
            .first()
            .ok_or_else(|| CoreError::http(500, "DocLayout-YOLO model has no inputs"))?;
        let name = inp.name().to_owned();
        let dim = inp
            .dtype()
            .tensor_shape()
            .and_then(|s| s.get(2).copied())
            .and_then(|d| usize::try_from(d).ok())
            .filter(|&d| d >= 256 && d <= 2048)
            .unwrap_or(1024);
        (name, dim)
    };

    let (nchw, scale, pad_x, pad_y) = letterbox_bgra_to_nchw_f32(bgra, img_w, img_h, target_size);
    let tensor: DynValue = Tensor::from_array((vec![1usize, 3, target_size, target_size], nchw))
        .map_err(|e| CoreError::http(500, format!("yolo input tensor: {e}")))?
        .into_dyn();

    let outputs = session
        .run(vec![(input_name, tensor)])
        .map_err(|e| CoreError::http(500, format!("DocLayout-YOLO run failed: {e}")))?;

    let (_, first_out) = outputs
        .iter()
        .next()
        .ok_or_else(|| CoreError::http(500, "DocLayout-YOLO returned no outputs"))?;
    let (shape, data) = first_out
        .try_extract_tensor::<f32>()
        .map_err(|e| CoreError::http(500, format!("DocLayout-YOLO output extract: {e}")))?;

    let dims: Vec<usize> = shape.iter().map(|&d| d.max(0) as usize).collect();
    let mut raw_boxes = Vec::new();
    let unbox = |v: f32, pad: f32, max_v: f32| ((v - pad) / scale).clamp(0.0, max_v);

    // Format A: YOLOv10 end-to-end [1, N, 6] => [x1, y1, x2, y2, score, class_id]
    if dims.len() == 3 && dims[2] == 6 {
        let n = dims[1];
        for i in 0..n {
            let row = &data[i * 6..(i + 1) * 6];
            let score = row[4];
            if score < conf_threshold || !score.is_finite() {
                continue;
            }
            let x1 = unbox(row[0], pad_x, img_w as f32);
            let y1 = unbox(row[1], pad_y, img_h as f32);
            let x2 = unbox(row[2], pad_x, img_w as f32);
            let y2 = unbox(row[3], pad_y, img_h as f32);
            if x2 - x1 < 2.0 || y2 - y1 < 2.0 {
                continue;
            }
            raw_boxes.push(RawBox {
                x1,
                y1,
                x2,
                y2,
                score,
                cls: row[5].round().max(0.0) as usize,
            });
        }
    } else if dims.len() == 3 && dims[1] >= 5 {
        // Format B: Classic YOLO [1, 4 + C, N] => cx, cy, w, h, class scores...
        let ch = dims[1];
        let n = dims[2];
        let num_classes = ch - 4;
        for i in 0..n {
            let mut best_cls = 0usize;
            let mut best_score = 0.0f32;
            for c in 0..num_classes {
                let s = data[(4 + c) * n + i];
                if s > best_score {
                    best_score = s;
                    best_cls = c;
                }
            }
            if best_score < conf_threshold {
                continue;
            }
            let cx = data[i];
            let cy = data[n + i];
            let bw = data[2 * n + i];
            let bh = data[3 * n + i];
            let x1 = unbox(cx - bw * 0.5, pad_x, img_w as f32);
            let y1 = unbox(cy - bh * 0.5, pad_y, img_h as f32);
            let x2 = unbox(cx + bw * 0.5, pad_x, img_w as f32);
            let y2 = unbox(cy + bh * 0.5, pad_y, img_h as f32);
            if x2 - x1 < 2.0 || y2 - y1 < 2.0 {
                continue;
            }
            raw_boxes.push(RawBox {
                x1,
                y1,
                x2,
                y2,
                score: best_score,
                cls: best_cls,
            });
        }
    } else {
        return Err(CoreError::http(
            500,
            format!("unexpected DocLayout-YOLO output shape {dims:?}"),
        ));
    }

    let kept = nms(raw_boxes, 0.45, false);
    Ok(kept
        .into_iter()
        .map(|b| {
            let (kind, raw_label) = doclayout_yolo_class(b.cls);
            let mut kind_str = kind.to_owned();
            // DocStructBench maps headers/footers/page-numbers to "abandon"; infer header vs footer by vertical position.
            if raw_label == "abandon" {
                let mid_y = (b.y1 + b.y2) * 0.5;
                if mid_y < img_h as f32 * 0.2 {
                    kind_str = "header".to_owned();
                } else if mid_y > img_h as f32 * 0.8 {
                    kind_str = "footer".to_owned();
                }
            }
            DetectedRegion {
                kind: kind_str,
                raw_label: raw_label.to_owned(),
                score: b.score,
                rect: pixel_to_pdf_rect([b.x1, b.y1, b.x2, b.y2], img_w, img_h, page_w, page_h),
            }
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
fn run_docling_heron(
    model_path: &Path,
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: f32,
    accelerator: AcceleratorMode,
) -> CoreResult<Vec<DetectedRegion>> {
    let session_arc = get_or_load_session(model_path, accelerator)?;
    let mut session = session_arc
        .lock()
        .map_err(|_| CoreError::http(500, "ONNX session mutex poisoned"))?;

    // Inspect inputs dynamically to support both RT-DETR `images` (u8/f32) + `orig_target_sizes`
    // and HF transformers `pixel_values` (f32) exports.
    let mut img_input_name = String::new();
    let mut img_is_u8 = false;
    let mut dst_h = 640usize;
    let mut dst_w = 640usize;
    let mut sizes_input_name: Option<String> = None;

    for inp in session.inputs() {
        let name = inp.name();
        let shape = inp.dtype().tensor_shape();
        let rank = shape.map(|s| s.len()).unwrap_or(0);
        if rank == 4 || name == "images" || name == "pixel_values" {
            img_input_name = name.to_owned();
            img_is_u8 = inp.dtype().tensor_type() == Some(TensorElementType::Uint8);
            if let Some(s) = shape {
                if let Some(h) = s.get(2).and_then(|&d| usize::try_from(d).ok()).filter(|&d| d >= 256) {
                    dst_h = h;
                }
                if let Some(w) = s.get(3).and_then(|&d| usize::try_from(d).ok()).filter(|&d| d >= 256) {
                    dst_w = w;
                }
            }
        } else if name.contains("size") || rank == 2 {
            sizes_input_name = Some(name.to_owned());
        }
    }
    if img_input_name.is_empty() {
        return Err(CoreError::http(500, "Docling Heron model missing image input"));
    }

    let img_val: DynValue = if img_is_u8 {
        let nchw = resize_bgra_to_nchw_u8(bgra, img_w, img_h, dst_w, dst_h);
        Tensor::from_array((vec![1usize, 3, dst_h, dst_w], nchw))
            .map_err(|e| CoreError::http(500, format!("heron u8 tensor: {e}")))?
            .into_dyn()
    } else {
        let nchw = resize_bgra_to_nchw_f32(bgra, img_w, img_h, dst_w, dst_h);
        Tensor::from_array((vec![1usize, 3, dst_h, dst_w], nchw))
            .map_err(|e| CoreError::http(500, format!("heron f32 tensor: {e}")))?
            .into_dyn()
    };

    let mut feeds: Vec<(String, DynValue)> = vec![(img_input_name, img_val)];
    if let Some(sname) = sizes_input_name {
        // RT-DETR ONNX expects [width, height] as int64
        let sz: DynValue = Tensor::from_array((vec![1usize, 2], vec![img_w as i64, img_h as i64]))
            .map_err(|e| CoreError::http(500, format!("heron orig_target_sizes: {e}")))?
            .into_dyn();
        feeds.push((sname, sz));
    }

    let outputs = session
        .run(feeds)
        .map_err(|e| CoreError::http(500, format!("Docling Heron run failed: {e}")))?;

    let mut raw_boxes = Vec::new();
    if let (Some(labels_v), Some(boxes_v), Some(scores_v)) = (
        outputs.get("labels"),
        outputs.get("boxes"),
        outputs.get("scores"),
    ) {
        let (_, labels) = labels_v
            .try_extract_tensor::<i64>()
            .map_err(|e| CoreError::http(500, format!("heron labels: {e}")))?;
        let (_, boxes) = boxes_v
            .try_extract_tensor::<f32>()
            .map_err(|e| CoreError::http(500, format!("heron boxes: {e}")))?;
        let (_, scores) = scores_v
            .try_extract_tensor::<f32>()
            .map_err(|e| CoreError::http(500, format!("heron scores: {e}")))?;
        for i in 0..scores.len().min(labels.len()) {
            let score = scores[i];
            if score < conf_threshold || !score.is_finite() {
                continue;
            }
            let b = &boxes[i * 4..(i + 1) * 4];
            let x1 = b[0].clamp(0.0, img_w as f32);
            let y1 = b[1].clamp(0.0, img_h as f32);
            let x2 = b[2].clamp(0.0, img_w as f32);
            let y2 = b[3].clamp(0.0, img_h as f32);
            if x2 - x1 < 2.0 || y2 - y1 < 2.0 {
                continue;
            }
            raw_boxes.push(RawBox {
                x1,
                y1,
                x2,
                y2,
                score,
                cls: labels[i].max(0) as usize,
            });
        }
    } else if let (Some(logits_v), Some(pred_boxes_v)) = (
        outputs.get("logits"),
        outputs.get("pred_boxes"),
    ) {
        // HF RT-DETRv2 export: logits [1, Q, C] (sigmoid), pred_boxes [1, Q, 4] (cx, cy, w, h normalized 0..1)
        let (l_shape, logits) = logits_v
            .try_extract_tensor::<f32>()
            .map_err(|e| CoreError::http(500, format!("heron logits: {e}")))?;
        let (_, pred_boxes) = pred_boxes_v
            .try_extract_tensor::<f32>()
            .map_err(|e| CoreError::http(500, format!("heron pred_boxes: {e}")))?;
        let q = l_shape.get(1).copied().unwrap_or(0) as usize;
        let c = l_shape.get(2).copied().unwrap_or(0) as usize;
        for i in 0..q {
            let mut best_cls = 0usize;
            let mut best_prob = 0.0f32;
            for cls in 0..c {
                let prob = 1.0 / (1.0 + (-logits[i * c + cls]).exp());
                if prob > best_prob {
                    best_prob = prob;
                    best_cls = cls;
                }
            }
            if best_prob < conf_threshold {
                continue;
            }
            let b = &pred_boxes[i * 4..(i + 1) * 4];
            let cx = b[0] * img_w as f32;
            let cy = b[1] * img_h as f32;
            let bw = b[2] * img_w as f32;
            let bh = b[3] * img_h as f32;
            let x1 = (cx - bw * 0.5).clamp(0.0, img_w as f32);
            let y1 = (cy - bh * 0.5).clamp(0.0, img_h as f32);
            let x2 = (cx + bw * 0.5).clamp(0.0, img_w as f32);
            let y2 = (cy + bh * 0.5).clamp(0.0, img_h as f32);
            if x2 - x1 < 2.0 || y2 - y1 < 2.0 {
                continue;
            }
            raw_boxes.push(RawBox {
                x1,
                y1,
                x2,
                y2,
                score: best_prob,
                cls: best_cls,
            });
        }
    } else {
        return Err(CoreError::http(
            500,
            "Docling Heron output missing expected labels/boxes/scores or logits/pred_boxes",
        ));
    }

    let kept = nms(raw_boxes, 0.5, false);
    Ok(kept
        .into_iter()
        .map(|b| {
            let (kind, raw_label) = docling_heron_class(b.cls);
            DetectedRegion {
                kind: kind.to_owned(),
                raw_label: raw_label.to_owned(),
                score: b.score,
                rect: pixel_to_pdf_rect([b.x1, b.y1, b.x2, b.y2], img_w, img_h, page_w, page_h),
            }
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
fn run_pp_doclayout(
    model_path: &Path,
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    page_w: f64,
    page_h: f64,
    conf_threshold: f32,
    accelerator: AcceleratorMode,
) -> CoreResult<Vec<DetectedRegion>> {
    let session_arc = get_or_load_session(model_path, accelerator)?;
    let mut session = session_arc
        .lock()
        .map_err(|_| CoreError::http(500, "ONNX session mutex poisoned"))?;

    let dst = 640usize;
    let nchw = resize_bgra_to_nchw_f32(bgra, img_w, img_h, dst, dst);
    let im_shape: DynValue = Tensor::from_array((vec![1usize, 2], vec![dst as f32, dst as f32]))
        .map_err(|e| CoreError::http(500, format!("pp im_shape: {e}")))?
        .into_dyn();
    let image: DynValue = Tensor::from_array((vec![1usize, 3, dst, dst], nchw))
        .map_err(|e| CoreError::http(500, format!("pp image: {e}")))?
        .into_dyn();
    let scale_factor: DynValue = Tensor::from_array((
        vec![1usize, 2],
        vec![dst as f32 / img_h as f32, dst as f32 / img_w as f32],
    ))
    .map_err(|e| CoreError::http(500, format!("pp scale_factor: {e}")))?
    .into_dyn();

    let outputs = session
        .run(vec![
            ("im_shape".to_owned(), im_shape),
            ("image".to_owned(), image),
            ("scale_factor".to_owned(), scale_factor),
        ])
        .map_err(|e| CoreError::http(500, format!("PP-DocLayout run failed: {e}")))?;

    let (_, first_out) = outputs
        .iter()
        .next()
        .ok_or_else(|| CoreError::http(500, "PP-DocLayout returned no outputs"))?;
    let (shape, data) = first_out
        .try_extract_tensor::<f32>()
        .map_err(|e| CoreError::http(500, format!("PP-DocLayout output extract: {e}")))?;
    let n = shape.first().copied().unwrap_or(0).max(0) as usize;
    let mut raw_boxes = Vec::new();
    for i in 0..n {
        if i * 6 + 6 > data.len() {
            break;
        }
        let row = &data[i * 6..(i + 1) * 6];
        let score = row[1];
        if score < conf_threshold || !score.is_finite() {
            continue;
        }
        let x1 = row[2].clamp(0.0, img_w as f32);
        let y1 = row[3].clamp(0.0, img_h as f32);
        let x2 = row[4].clamp(0.0, img_w as f32);
        let y2 = row[5].clamp(0.0, img_h as f32);
        if x2 - x1 < 2.0 || y2 - y1 < 2.0 {
            continue;
        }
        raw_boxes.push(RawBox {
            x1,
            y1,
            x2,
            y2,
            score,
            cls: row[0].round().max(0.0) as usize,
        });
    }
    let kept = nms(raw_boxes, 0.5, false);
    Ok(kept
        .into_iter()
        .map(|b| {
            let (kind, raw_label) = pp_doclayout_class(b.cls);
            DetectedRegion {
                kind: kind.to_owned(),
                raw_label: raw_label.to_owned(),
                score: b.score,
                rect: pixel_to_pdf_rect([b.x1, b.y1, b.x2, b.y2], img_w, img_h, page_w, page_h),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_to_pdf_flips_y_accurately() {
        // Top-left quadrant of a 612x792 page rendered at 2x (1224x1584)
        let pdf = pixel_to_pdf_rect([100.0, 200.0, 500.0, 400.0], 1224, 1584, 612.0, 792.0);
        assert!((pdf[0] - 50.0).abs() < 1e-6);
        assert!((pdf[1] - 592.0).abs() < 1e-6); // 792 - 200
        assert!((pdf[2] - 250.0).abs() < 1e-6);
        assert!((pdf[3] - 692.0).abs() < 1e-6); // 792 - 100
    }

    #[test]
    fn letterbox_preserves_aspect_ratio_and_rgb_channels() {
        // 4x2 solid red BGRA image (B=0, G=0, R=255, A=255)
        let mut bgra = vec![0u8; 4 * 2 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[2] = 255;
            px[3] = 255;
        }
        let (nchw, scale, pad_x, pad_y) = letterbox_bgra_to_nchw_f32(&bgra, 4, 2, 8);
        assert!((scale - 2.0).abs() < 1e-5);
        assert_eq!(pad_x, 0.0);
        assert_eq!(pad_y, 2.0);
        // Center pixel (x=4, y=4) must be pure red [1.0, 0.0, 0.0]
        let plane = 64;
        let idx = 4 * 8 + 4;
        assert!((nchw[idx] - 1.0).abs() < 1e-5);
        assert!(nchw[plane + idx].abs() < 1e-5);
        assert!(nchw[2 * plane + idx].abs() < 1e-5);
        // Top padding row (y=0) must be 114/255
        assert!((nchw[0] - 114.0 / 255.0).abs() < 1e-5);

        // Single-pass f32 stretch-resize preserves RGB channels and [0, 1] normalization
        let stretched = resize_bgra_to_nchw_f32(&bgra, 4, 2, 8, 4);
        assert_eq!(stretched.len(), 3 * 32);
        assert!((stretched[0] - 1.0).abs() < 1e-5);
        assert!(stretched[32].abs() < 1e-5);
        assert!(stretched[64].abs() < 1e-5);
    }

    #[test]
    fn nms_suppresses_overlapping_same_class_only() {
        let out = nms(
            vec![
                RawBox { x1: 0.0, y1: 0.0, x2: 100.0, y2: 100.0, score: 0.9, cls: 1 },
                RawBox { x1: 5.0, y1: 5.0, x2: 100.0, y2: 100.0, score: 0.7, cls: 1 },
                RawBox { x1: 5.0, y1: 5.0, x2: 100.0, y2: 100.0, score: 0.8, cls: 3 },
            ],
            0.5,
            false,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].cls, 1);
        assert_eq!(out[1].cls, 3);
    }
}
