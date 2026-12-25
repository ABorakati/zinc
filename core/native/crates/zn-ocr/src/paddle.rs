//! Pure-Rust PP-OCR v5/v6 text detection, optional orientation classification, and CTC recognition
//! powered by `rten` (`0.28`).
//!
//! Adapted from `anomalyco/darkline` (`crates/ocr/src/paddle.rs`, Apache-2.0 / MIT).
//!
//! Runs completely single-threaded with zero OS calls and zero `std::time::Instant` usage so it
//! compiles and executes identically on desktop (Windows, macOS, Linux) and
//! `wasm32-unknown-unknown`.

use std::borrow::Cow;
use std::sync::Arc;

use rten::Model;
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;
use zn_base::error::{CoreError, CoreResult};

use crate::{OcrImageRef, OcrOptions, OcrWord, Quad2D, is_cjk, quad_to_norm_rect};

/// How the line finder's probability map becomes boxes (`PostProcess` in its `inference.yml`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetParams {
    /// Probability above which a pixel is text.
    pub threshold: f32,
    /// Lowest mean probability of a box that is kept.
    pub box_threshold: f32,
    /// How far a box is grown around the pixels it came from.
    pub unclip_ratio: f32,
}

impl Default for DetParams {
    /// PP-OCRv5.
    fn default() -> Self {
        Self {
            threshold: 0.3,
            box_threshold: 0.6,
            unclip_ratio: 1.5,
        }
    }
}

/// Fixed input height for PP-OCR recognition and orientation classification crops.
const REC_H: usize = 48;
/// Fixed input width for the optional 0°/180° orientation classifier.
const CLS_W: usize = 192;
/// Probability threshold above which `cls_model` triggers a 180° line flip.
const CLS_THRESH: f32 = 0.9;

const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// Optional external inference backend (such as `zn-wgpu-onnx` on `wgpu 30`) for PP-OCRv5/v6.
pub trait PaddleOcrBackend: Send + Sync {
    /// Short identifier returned in [`crate::OcrPageResult::backend_used`] (e.g. `"paddle_wgpu"`).
    fn name(&self) -> &str;

    /// Run text detection on an NCHW `[1, 3, height, width]` BGR ImageNet-normalized tensor;
    /// returns a flat `[height * width]` probability map.
    fn run_det(&self, nchw: &[f32], height: usize, width: usize) -> CoreResult<Vec<f32>>;

    /// Run batched text recognition on an NCHW `[batch, 3, 48, padded_w]` BGR `[-1, 1]` tensor;
    /// returns `(probs_flat, time_steps, num_classes)`.
    fn run_rec_batch(
        &self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> CoreResult<(Vec<f32>, usize, usize)>;

    /// Optional fast path returning per-timestep `(class_idx, prob)` directly (e.g. from GPU
    /// argmax), avoiding multi-hundred-MB `[batch, T, num_classes]` host readbacks.
    fn run_rec_batch_argmax(
        &self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> CoreResult<Option<(Vec<(usize, f32)>, usize, usize)>> {
        let _ = (nchw, batch, padded_w);
        Ok(None)
    }
}

/// Pure-Rust `rten` implementation of [`PaddleOcrBackend`] for fast SIMD CPU execution and
/// runtime fallback if a custom GPU backend fails mid-document.
pub struct RtenPaddleBackend {
    det_model: Model,
    rec_model: Model,
}

impl RtenPaddleBackend {
    /// Load pure-Rust `rten` detector and recognizer models from in-memory `.onnx` / `.rten` bytes.
    pub fn from_bytes(det_bytes: &[u8], rec_bytes: &[u8]) -> CoreResult<Self> {
        let det_model = Model::load(det_bytes.to_vec())
            .map_err(|e| CoreError::InvalidInput(format!("failed to load PP-OCR detector: {e}")))?;
        let rec_model = Model::load(rec_bytes.to_vec())
            .map_err(|e| CoreError::InvalidInput(format!("failed to load PP-OCR recognizer: {e}")))?;
        Ok(Self {
            det_model,
            rec_model,
        })
    }
}

impl PaddleOcrBackend for RtenPaddleBackend {
    fn name(&self) -> &str {
        "paddle_rten"
    }

    fn run_det(&self, nchw: &[f32], height: usize, width: usize) -> CoreResult<Vec<f32>> {
        let input = NdTensor::from_data([1, 3, height, width], nchw.to_vec());
        let out = self
            .det_model
            .run_one(input.view().into(), None)
            .map_err(|e| CoreError::Io(format!("PP-OCR detection inference failed: {e}")))?;
        let prob_tensor: NdTensor<f32, 4> = out.try_into().map_err(|_| {
            CoreError::InvalidInput("unexpected PP-OCR detector output tensor rank".into())
        })?;
        Ok(prob_tensor.iter().copied().collect())
    }

    fn run_rec_batch(
        &self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> CoreResult<(Vec<f32>, usize, usize)> {
        if batch == 0 {
            return Ok((Vec::new(), 0, 0));
        }
        let input = NdTensor::from_data([batch, 3, REC_H, padded_w], nchw.to_vec());
        let out = self
            .rec_model
            .run_one(input.view().into(), None)
            .map_err(|e| CoreError::Io(format!("PP-OCR recognition inference failed: {e}")))?;
        let out: NdTensor<f32, 3> = out.try_into().map_err(|_| {
            CoreError::InvalidInput("unexpected PP-OCR recognizer output rank".into())
        })?;
        let [_, tlen, clen] = out.shape();
        let flat = match out.data() {
            Some(slice) => slice.to_vec(),
            None => out.iter().copied().collect(),
        };
        Ok((flat, tlen, clen))
    }

    fn run_rec_batch_argmax(
        &self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> CoreResult<Option<(Vec<(usize, f32)>, usize, usize)>> {
        if batch == 0 {
            return Ok(Some((Vec::new(), 0, 0)));
        }
        let input = NdTensor::from_data([batch, 3, REC_H, padded_w], nchw.to_vec());
        let out = self
            .rec_model
            .run_one(input.view().into(), None)
            .map_err(|e| CoreError::Io(format!("PP-OCR recognition inference failed: {e}")))?;
        let out: NdTensor<f32, 3> = out.try_into().map_err(|_| {
            CoreError::InvalidInput("unexpected PP-OCR recognizer output rank".into())
        })?;
        let [out_b, tlen, clen] = out.shape();
        let flat: Cow<'_, [f32]> = match out.data() {
            Some(slice) => Cow::Borrowed(slice),
            None => Cow::Owned(out.iter().copied().collect()),
        };
        let rows = out_b * tlen;
        let mut pairs = Vec::with_capacity(rows);
        for r in 0..rows {
            let row = &flat[r * clen..(r + 1) * clen];
            let best = row
                .iter()
                .enumerate()
                .fold((0usize, f32::NEG_INFINITY), |best, (i, &p)| {
                    if p > best.1 { (i, p) } else { best }
                });
            pairs.push(best);
        }
        Ok(Some((pairs, tlen, clen)))
    }
}

enum PaddleEngine {
    Rten {
        det_model: Model,
        rec_model: Model,
        cls_model: Option<Model>,
    },
    Custom(Arc<dyn PaddleOcrBackend>),
}

struct PaddleOcrModelsInner {
    engine: PaddleEngine,
    /// Index `0` is CTC blank `""`; `1..=dict.len()` are dictionary tokens; final index is `" "`.
    chars: Vec<String>,
    detection: DetParams,
}

fn parse_dict_chars(dict_text: &str) -> CoreResult<Vec<String>> {
    let raw_dict: Vec<String> = dict_text
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if raw_dict.is_empty() {
        return Err(CoreError::InvalidInput("PP-OCR character dictionary is empty".into()));
    }

    let mut chars = Vec::with_capacity(raw_dict.len() + 2);
    chars.push(String::new());
    chars.extend(raw_dict);
    chars.push(" ".to_string());
    Ok(chars)
}

/// Pure-Rust PP-OCR v5/v6 (`rten` `.onnx` / `.rten` format, or external [`PaddleOcrBackend`])
/// model bundle.
#[derive(Clone)]
pub struct PaddleOcrModels {
    inner: Arc<PaddleOcrModelsInner>,
}

impl PaddleOcrModels {
    /// Load pure-Rust `rten::Model`s from in-memory `.onnx` or `.rten` bytes plus newline-delimited
    /// character dictionary (`ppocrv5_dict.txt`). Works on desktop AND `wasm32-unknown-unknown`!
    pub fn from_bytes(
        det_bytes: &[u8],
        rec_bytes: &[u8],
        cls_bytes: Option<&[u8]>,
        dict_text: &str,
    ) -> CoreResult<Self> {
        let det_model = Model::load(det_bytes.to_vec())
            .map_err(|e| CoreError::InvalidInput(format!("failed to load PP-OCR detector: {e}")))?;
        let rec_model = Model::load(rec_bytes.to_vec())
            .map_err(|e| CoreError::InvalidInput(format!("failed to load PP-OCR recognizer: {e}")))?;
        let cls_model = match cls_bytes {
            Some(bytes) => Some(Model::load(bytes.to_vec()).map_err(|e| {
                CoreError::InvalidInput(format!("failed to load PP-OCR classifier: {e}"))
            })?),
            None => None,
        };
        let chars = parse_dict_chars(dict_text)?;

        Ok(Self {
            inner: Arc::new(PaddleOcrModelsInner {
                engine: PaddleEngine::Rten {
                    det_model,
                    rec_model,
                    cls_model,
                },
                chars,
                detection: DetParams::default(),
            }),
        })
    }

    /// Wrap an external [`PaddleOcrBackend`] (such as GPU-accelerated `zn-wgpu-onnx`) with a
    /// newline-delimited character dictionary.
    pub fn with_backend(
        backend: Arc<dyn PaddleOcrBackend>,
        dict_text: &str,
    ) -> CoreResult<Self> {
        let chars = parse_dict_chars(dict_text)?;
        Ok(Self {
            inner: Arc::new(PaddleOcrModelsInner {
                engine: PaddleEngine::Custom(backend),
                chars,
                detection: DetParams::default(),
            }),
        })
    }

    /// Identifier reported in [`crate::OcrPageResult::backend_used`].
    pub fn backend_name(&self) -> &str {
        match &self.inner.engine {
            PaddleEngine::Rten { .. } => "paddle_rten",
            PaddleEngine::Custom(backend) => backend.name(),
        }
    }

    /// Use the box settings of another detector than the default. Call before cloning.
    pub fn set_detection(&mut self, detection: DetParams) {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.detection = detection;
        }
    }

    /// Load from a directory containing `det.onnx` (or `det.rten`), `rec.onnx` (or `rec.rten`),
    /// optional `cls.onnx` (or `cls.rten`), and `dict.txt` (or `ppocrv5_dict.txt`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_dir(dir: &std::path::Path) -> CoreResult<Self> {
        let read_first = |names: &[&str], label: &str| -> CoreResult<Vec<u8>> {
            for name in names {
                let path = dir.join(name);
                if path.is_file() {
                    return std::fs::read(&path).map_err(|e| {
                        CoreError::Io(format!("failed to read {label} {}: {e}", path.display()))
                    });
                }
            }
            Err(CoreError::Io(format!(
                "missing {label} in {} (tried {})",
                dir.display(),
                names.join(", ")
            )))
        };

        let det_bytes = read_first(&["det.onnx", "det.rten"], "PP-OCR detector")?;
        let rec_bytes = read_first(&["rec.onnx", "rec.rten"], "PP-OCR recognizer")?;
        let cls_bytes = ["cls.onnx", "cls.rten"].iter().find_map(|name| {
            let path = dir.join(name);
            path.is_file().then(|| std::fs::read(&path).ok()).flatten()
        });
        let dict_bytes = read_first(&["dict.txt", "ppocrv5_dict.txt"], "PP-OCR dictionary")?;
        let dict_text = String::from_utf8(dict_bytes)
            .map_err(|e| CoreError::InvalidInput(format!("PP-OCR dictionary is not UTF-8: {e}")))?;

        Self::from_bytes(&det_bytes, &rec_bytes, cls_bytes.as_deref(), &dict_text)
    }
}

/// Maximum line crops packed into one batched GPU recognition pass.
const CUSTOM_REC_BATCH_SIZE: usize = 16;
/// Maximum total crop width (`batch * max_crop_w`) per GPU recognition batch so `[batch, T, C]`
/// CTC logits (C ≈ 18,710 for PP-OCRv6) stay well within WebGPU storage buffer binding limits.
const CUSTOM_REC_MAX_BATCH_PIXELS: usize = 4096;

/// Run end-to-end PP-OCR detection, optional 180° orientation check, and CTC recognition.
pub(crate) fn recognize(
    models: &PaddleOcrModels,
    image: OcrImageRef<'_>,
    opts: &OcrOptions,
) -> CoreResult<Vec<OcrWord>> {
    let max_side = opts.detect_max_side.max(64);
    let mut boxes = detect_lines(&models.inner.engine, models.inner.detection, image, max_side)?;
    if boxes.is_empty() {
        return Ok(Vec::new());
    }

    match &models.inner.engine {
        PaddleEngine::Rten {
            rec_model,
            cls_model,
            ..
        } => {
            let mut words = Vec::new();
            for (line_idx, mut quad) in boxes.drain(..).enumerate() {
                let len = edge_len(quad[0], quad[1]);
                let height = edge_len(quad[0], quad[3]);
                if len < 2.0 || height < 2.0 {
                    continue;
                }
                let crop_w = ((REC_H as f64 * len / height).round() as usize).clamp(16, 4000);

                if let Some(cls_model) = cls_model
                    && should_flip_180(cls_model, image, quad)?
                {
                    quad = flip_quad_180(quad);
                }

                let line_words = recognize_line(
                    rec_model,
                    &models.inner.chars,
                    image,
                    quad,
                    crop_w,
                    line_idx as u32,
                )?;
                words.extend(line_words);
            }
            Ok(words)
        }
        PaddleEngine::Custom(backend) => {
            recognize_lines_batched(backend.as_ref(), &models.inner.chars, image, &boxes)
        }
    }
}

/// Group detected text lines by width and run batched recognition on a custom backend (e.g. GPU).
fn recognize_lines_batched(
    backend: &dyn PaddleOcrBackend,
    chars: &[String],
    image: OcrImageRef<'_>,
    boxes: &[Quad2D],
) -> CoreResult<Vec<OcrWord>> {
    let mut items: Vec<(u32, Quad2D, usize)> = boxes
        .iter()
        .enumerate()
        .filter_map(|(line_idx, &quad)| {
            let len = edge_len(quad[0], quad[1]);
            let height = edge_len(quad[0], quad[3]);
            if len < 2.0 || height < 2.0 {
                return None;
            }
            let crop_w = ((REC_H as f64 * len / height).round() as usize).clamp(16, 4000);
            Some((line_idx as u32, quad, crop_w))
        })
        .collect();

    if items.is_empty() {
        return Ok(Vec::new());
    }

    // Sort by crop width so lines in the same batch share similar lengths with minimal padding.
    items.sort_by_key(|&(_, _, w)| w);

    let mut words = Vec::new();
    let mut idx = 0usize;
    while idx < items.len() {
        let min_w = items[idx].2;
        let mut end = idx + 1;
        while end < items.len()
            && end - idx < CUSTOM_REC_BATCH_SIZE
            && items[end].2 <= min_w.saturating_mul(2).max(160)
            && (end - idx + 1).saturating_mul(items[end].2.max(64)) <= CUSTOM_REC_MAX_BATCH_PIXELS
        {
            end += 1;
        }

        let batch_items = &items[idx..end];
        let batch = batch_items.len();
        let max_crop_w = batch_items
            .iter()
            .map(|&(_, _, w)| w)
            .max()
            .unwrap_or(64);
        let padded_w = max_crop_w.max(64).div_ceil(8) * 8;

        let crop_stride = 3 * REC_H * padded_w;
        let mut batch_data = Vec::with_capacity(batch * crop_stride);
        for &(_, quad, crop_w) in batch_items {
            let crop = crop_quad_normalized(image, quad, crop_w, padded_w);
            batch_data.extend_from_slice(&crop);
        }

        if let Some((argmax_flat, tlen, clen)) =
            backend.run_rec_batch_argmax(&batch_data, batch, padded_w)?
        {
            if clen != chars.len() {
                return Err(CoreError::InvalidInput(format!(
                    "PP-OCR recognizer class count ({clen}) does not match dictionary size ({})",
                    chars.len()
                )));
            }
            if argmax_flat.len() < batch.saturating_mul(tlen) {
                return Err(CoreError::InvalidInput(
                    "PP-OCR batched argmax recognizer output too short".into(),
                ));
            }
            for (b, &(line_idx, quad, content_w)) in batch_items.iter().enumerate() {
                let slice = &argmax_flat[b * tlen..(b + 1) * tlen];
                let step = padded_w as f64 / tlen.max(1) as f64 / content_w.max(1) as f64;
                words.extend(decode_ctc_words_from_argmax(
                    chars,
                    slice,
                    clen,
                    step,
                    quad,
                    image.width,
                    image.height,
                    line_idx,
                ));
            }
        } else {
            let (probs_flat, tlen, clen) = backend.run_rec_batch(&batch_data, batch, padded_w)?;
            if clen != chars.len() {
                return Err(CoreError::InvalidInput(format!(
                    "PP-OCR recognizer class count ({clen}) does not match dictionary size ({})",
                    chars.len()
                )));
            }
            let item_stride = tlen.saturating_mul(clen);
            if probs_flat.len() < batch.saturating_mul(item_stride) {
                return Err(CoreError::InvalidInput(
                    "PP-OCR batched recognizer output too short".into(),
                ));
            }

            for (b, &(line_idx, quad, content_w)) in batch_items.iter().enumerate() {
                let slice = &probs_flat[b * item_stride..(b + 1) * item_stride];
                let step = padded_w as f64 / tlen.max(1) as f64 / content_w.max(1) as f64;
                words.extend(decode_ctc_words(
                    chars,
                    slice,
                    tlen,
                    clen,
                    step,
                    quad,
                    image.width,
                    image.height,
                    line_idx,
                ));
            }
        }

        idx = end;
    }

    Ok(words)
}

#[inline]
fn edge_len(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

#[inline]
fn lerp_pt(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn sub_quad(q: Quad2D, s0: f64, s1: f64) -> Quad2D {
    [
        lerp_pt(q[0], q[1], s0),
        lerp_pt(q[0], q[1], s1),
        lerp_pt(q[3], q[2], s1),
        lerp_pt(q[3], q[2], s0),
    ]
}

fn flip_quad_180(q: Quad2D) -> Quad2D {
    [q[2], q[3], q[0], q[1]]
}

fn sample_rgb_bilinear(image: OcrImageRef<'_>, x: f64, y: f64) -> [f32; 3] {
    let max_x = f64::from(image.width.saturating_sub(1));
    let max_y = f64::from(image.height.saturating_sub(1));
    let cx = x.clamp(0.0, max_x);
    let cy = y.clamp(0.0, max_y);
    let x0 = cx.floor() as u32;
    let y0 = cy.floor() as u32;
    let x1 = (x0 + 1).min(image.width.saturating_sub(1));
    let y1 = (y0 + 1).min(image.height.saturating_sub(1));
    let fx = (cx - f64::from(x0)) as f32;
    let fy = (cy - f64::from(y0)) as f32;

    let p00 = image.rgb(x0, y0);
    let p10 = image.rgb(x1, y0);
    let p01 = image.rgb(x0, y1);
    let p11 = image.rgb(x1, y1);

    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let v00 = f32::from(p00[c]);
        let v10 = f32::from(p10[c]);
        let v01 = f32::from(p01[c]);
        let v11 = f32::from(p11[c]);
        out[c] = v00 * (1.0 - fx) * (1.0 - fy)
            + v10 * fx * (1.0 - fy)
            + v01 * (1.0 - fx) * fy
            + v11 * fx * fy;
    }
    out
}

fn detect_lines(
    engine: &PaddleEngine,
    params: DetParams,
    image: OcrImageRef<'_>,
    max_side: u32,
) -> CoreResult<Vec<Quad2D>> {
    let (wf, hf) = (image.width as f32, image.height as f32);
    let long = wf.max(hf).max(1.0);
    let mut scale = (max_side as f32 / long).min(2.0);
    if long * scale < 736.0 {
        scale = (736.0 / long).min(2.0);
    }

    let nw = (((wf * scale) / 32.0).round() as usize).max(1) * 32;
    let nh = (((hf * scale) / 32.0).round() as usize).max(1) * 32;
    let plane = nw * nh;
    let mut data = vec![0.0f32; 3 * plane];

    let inv_nw = f64::from(image.width) / nw as f64;
    let inv_nh = f64::from(image.height) / nh as f64;
    for y in 0..nh {
        let sy = (y as f64 + 0.5) * inv_nh - 0.5;
        for x in 0..nw {
            let sx = (x as f64 + 0.5) * inv_nw - 0.5;
            let rgb = sample_rgb_bilinear(image, sx, sy);
            // PaddleOCR expects BGR channel ordering with ImageNet mean/std normalization.
            let bgr = [rgb[2], rgb[1], rgb[0]];
            let idx = y * nw + x;
            for c in 0..3 {
                data[c * plane + idx] = (bgr[c] / 255.0 - IMAGENET_MEAN[c]) / IMAGENET_STD[c];
            }
        }
    }

    let prob: Vec<f32> = match engine {
        PaddleEngine::Rten { det_model, .. } => {
            let input = NdTensor::from_data([1, 3, nh, nw], data);
            let out = det_model
                .run_one(input.view().into(), None)
                .map_err(|e| CoreError::Io(format!("PP-OCR detection inference failed: {e}")))?;
            let prob_tensor: NdTensor<f32, 4> = out.try_into().map_err(|_| {
                CoreError::InvalidInput("unexpected PP-OCR detector output tensor rank".into())
            })?;
            prob_tensor.iter().copied().collect()
        }
        PaddleEngine::Custom(backend) => backend.run_det(&data, nh, nw)?,
    };
    if prob.len() < plane {
        return Err(CoreError::InvalidInput("PP-OCR detector output too short".into()));
    }

    let sx = f64::from(image.width) / nw as f64;
    let sy = f64::from(image.height) / nh as f64;
    let boxes = db_postprocess(
        &prob[..plane],
        nw,
        nh,
        params.threshold,
        params.box_threshold,
        params.unclip_ratio,
    );
    Ok(boxes
        .into_iter()
        .map(|q| q.map(|[px, py]| [px * sx, py * sy]))
        .collect())
}

fn should_flip_180(cls_model: &Model, image: OcrImageRef<'_>, quad: Quad2D) -> CoreResult<bool> {
    let crop = crop_quad_normalized(image, quad, CLS_W, CLS_W);
    let input = NdTensor::from_data([1, 3, REC_H, CLS_W], crop);
    let out = cls_model
        .run_one(input.view().into(), None)
        .map_err(|e| CoreError::Io(format!("PP-OCR classifier inference failed: {e}")))?;
    let probs: NdTensor<f32, 2> = out
        .try_into()
        .map_err(|_| CoreError::InvalidInput("unexpected PP-OCR classifier output rank".into()))?;
    let values: Vec<f32> = probs.iter().copied().collect();
    if values.len() < 2 {
        return Ok(false);
    }
    Ok(values[1] > CLS_THRESH && values[1] > values[0])
}

fn crop_quad_normalized(
    image: OcrImageRef<'_>,
    quad: Quad2D,
    content_w: usize,
    padded_w: usize,
) -> Vec<f32> {
    let plane = REC_H * padded_w;
    let mut data = vec![0.0f32; 3 * plane];
    let wi = content_w.min(padded_w).max(1);
    for v in 0..REC_H {
        let t = (v as f64 + 0.5) / REC_H as f64;
        let left = lerp_pt(quad[0], quad[3], t);
        let right = lerp_pt(quad[1], quad[2], t);
        for u in 0..wi {
            let s = (u as f64 + 0.5) / wi as f64;
            let p = lerp_pt(left, right, s);
            let rgb = sample_rgb_bilinear(image, p[0], p[1]);
            let bgr = [rgb[2], rgb[1], rgb[0]];
            let idx = v * padded_w + u;
            for c in 0..3 {
                data[c * plane + idx] = (bgr[c] / 255.0 - 0.5) / 0.5;
            }
        }
    }
    data
}

fn recognize_line(
    rec_model: &Model,
    chars: &[String],
    image: OcrImageRef<'_>,
    quad: Quad2D,
    content_w: usize,
    line_index: u32,
) -> CoreResult<Vec<OcrWord>> {
    let padded_w = content_w.max(64).div_ceil(8) * 8;
    let data = crop_quad_normalized(image, quad, content_w, padded_w);
    let input = NdTensor::from_data([1, 3, REC_H, padded_w], data);
    let out = rec_model
        .run_one(input.view().into(), None)
        .map_err(|e| CoreError::Io(format!("PP-OCR recognition inference failed: {e}")))?;
    let out: NdTensor<f32, 3> = out
        .try_into()
        .map_err(|_| CoreError::InvalidInput("unexpected PP-OCR recognizer output rank".into()))?;
    let [_, tlen, clen] = out.shape();
    if clen != chars.len() {
        return Err(CoreError::InvalidInput(format!(
            "PP-OCR recognizer class count ({clen}) does not match dictionary size ({})",
            chars.len()
        )));
    }

    let flat: Cow<'_, [f32]> = match out.data() {
        Some(slice) => Cow::Borrowed(slice),
        None => Cow::Owned(out.iter().copied().collect()),
    };
    let step = padded_w as f64 / tlen.max(1) as f64 / content_w.max(1) as f64;
    Ok(decode_ctc_words(
        chars,
        &flat,
        tlen,
        clen,
        step,
        quad,
        image.width,
        image.height,
        line_index,
    ))
}

#[allow(clippy::too_many_arguments)]
fn decode_ctc_words(
    chars: &[String],
    probs: &[f32],
    tlen: usize,
    clen: usize,
    step: f64,
    quad: Quad2D,
    image_width: u32,
    image_height: u32,
    line_index: u32,
) -> Vec<OcrWord> {
    let mut argmax = Vec::with_capacity(tlen);
    for t in 0..tlen {
        let row = &probs[t * clen..(t + 1) * clen];
        let (class_idx, prob) = row
            .iter()
            .enumerate()
            .fold((0usize, f32::NEG_INFINITY), |best, (i, &p)| {
                if p > best.1 { (i, p) } else { best }
            });
        argmax.push((class_idx, prob));
    }
    decode_ctc_words_from_argmax(
        chars,
        &argmax,
        clen,
        step,
        quad,
        image_width,
        image_height,
        line_index,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_ctc_words_from_argmax(
    chars: &[String],
    argmax: &[(usize, f32)],
    clen: usize,
    step: f64,
    quad: Quad2D,
    image_width: u32,
    image_height: u32,
    line_index: u32,
) -> Vec<OcrWord> {
    let mut seq: Vec<(usize, f64, f32)> = Vec::new();
    let mut prev = 0usize;
    for (t, &(class_idx, prob)) in argmax.iter().enumerate() {
        if class_idx != 0 && class_idx < clen && class_idx != prev {
            seq.push((class_idx, (t as f64 + 0.5) * step, prob));
        }
        prev = class_idx;
    }

    let space_idx = clen - 1;
    let mut gaps: Vec<f64> = seq
        .windows(2)
        .filter(|w| w[0].0 != space_idx && w[1].0 != space_idx)
        .map(|w| w[1].1 - w[0].1)
        .collect();
    gaps.sort_by(|a, b| a.total_cmp(b));
    let line_len = edge_len(quad[0], quad[1]).max(1.0);
    let line_h = edge_len(quad[0], quad[3]).max(1.0);
    let pitch = gaps
        .get(gaps.len() / 2)
        .copied()
        .unwrap_or(0.6 * line_h / line_len);
    let half = 0.5 * pitch;

    let mut words = Vec::new();
    let mut cur: Vec<(usize, f64, f32)> = Vec::new();
    let flush = |cur: &mut Vec<(usize, f64, f32)>, words: &mut Vec<OcrWord>| {
        if cur.is_empty() {
            return;
        }
        let text: String = cur.iter().map(|c| chars[c.0].as_str()).collect();
        let conf = cur.iter().map(|c| c.2).sum::<f32>() / cur.len() as f32;
        let s0 = (cur[0].1 - half).clamp(0.0, 1.0);
        let s1 = (cur[cur.len() - 1].1 + half).clamp(s0, 1.0);
        let pixel_quad = sub_quad(quad, s0, s1);
        words.push(OcrWord {
            text,
            pixel_quad,
            norm_rect: quad_to_norm_rect(pixel_quad, image_width, image_height),
            confidence: conf.clamp(0.0, 1.0),
            line_index,
        });
        cur.clear();
    };

    for &item in &seq {
        if item.0 == space_idx {
            flush(&mut cur, &mut words);
            continue;
        }
        let is_c = chars[item.0].chars().next().is_some_and(is_cjk);
        if is_c {
            flush(&mut cur, &mut words);
            cur.push(item);
            flush(&mut cur, &mut words);
        } else {
            cur.push(item);
        }
    }
    flush(&mut cur, &mut words);
    words
}

fn cross(o: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
}

fn convex_hull(mut pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let mut lower: Vec<(f64, f64)> = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<(f64, f64)> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn min_area_rect(hull: &[(f64, f64)]) -> ((f64, f64), (f64, f64), f64, f64) {
    let mut best = (f64::MAX, (0.0, 0.0), (1.0, 0.0), 0.0, 0.0);
    let n = hull.len();
    for i in 0..n {
        let a = hull[i];
        let b = hull[(i + 1) % n];
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let l = dx.hypot(dy);
        if l < 1e-6 {
            continue;
        }
        let u = (dx / l, dy / l);
        let v = (-u.1, u.0);
        let (mut u0, mut u1, mut v0, mut v1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for p in hull {
            let pu = p.0 * u.0 + p.1 * u.1;
            let pv = p.0 * v.0 + p.1 * v.1;
            u0 = u0.min(pu);
            u1 = u1.max(pu);
            v0 = v0.min(pv);
            v1 = v1.max(pv);
        }
        let area = (u1 - u0) * (v1 - v0);
        if area < best.0 {
            let cu = (u0 + u1) * 0.5;
            let cv = (v0 + v1) * 0.5;
            let c = (cu * u.0 + cv * v.0, cu * u.1 + cv * v.1);
            best = (area, c, u, u1 - u0, v1 - v0);
        }
    }
    (best.1, best.2, best.3, best.4)
}

fn rect_to_quad(c: (f64, f64), u: (f64, f64), eu: f64, ev: f64) -> Quad2D {
    let v = (-u.1, u.0);
    let (mut hx, hlen, mut vx, vlen) = if u.0.abs() >= v.0.abs() {
        (u, eu, v, ev)
    } else {
        (v, ev, u, eu)
    };
    if hx.0 < 0.0 {
        hx = (-hx.0, -hx.1);
    }
    if vx.1 < 0.0 {
        vx = (-vx.0, -vx.1);
    }
    let (dir, len, thick) = if vlen >= 1.5 * hlen {
        (vx, vlen, hlen)
    } else {
        (hx, hlen, vlen)
    };
    let perp = (-dir.1, dir.0);
    let pt = |a: f64, b: f64| [c.0 + dir.0 * a + perp.0 * b, c.1 + dir.1 * a + perp.1 * b];
    [
        pt(-len * 0.5, -thick * 0.5),
        pt(len * 0.5, -thick * 0.5),
        pt(len * 0.5, thick * 0.5),
        pt(-len * 0.5, thick * 0.5),
    ]
}

fn db_postprocess(
    prob: &[f32],
    w: usize,
    h: usize,
    thresh: f32,
    box_thresh: f32,
    unclip: f32,
) -> Vec<Quad2D> {
    let mut seen = vec![false; w * h];
    let mut stack = Vec::new();
    let mut pixels = Vec::new();
    let mut out = Vec::new();

    for start in 0..w * h {
        if seen[start] || prob[start] <= thresh {
            continue;
        }
        seen[start] = true;
        stack.clear();
        pixels.clear();
        stack.push(start);
        let mut score_sum = 0.0f32;

        while let Some(i) = stack.pop() {
            pixels.push(i);
            score_sum += prob[i];
            let (x, y) = (i % w, i / w);
            for (dx, dy) in [
                (-1i32, -1i32),
                (0, -1),
                (1, -1),
                (-1, 0),
                (1, 0),
                (-1, 1),
                (0, 1),
                (1, 1),
            ] {
                let nx = x as i32 + dx;
                let ny = y as i32 + dy;
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    continue;
                }
                let j = ny as usize * w + nx as usize;
                if !seen[j] && prob[j] > thresh {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }

        if pixels.len() < 4 {
            continue;
        }
        let mean_score = score_sum / pixels.len() as f32;
        if mean_score < box_thresh {
            continue;
        }

        let mut pts = Vec::new();
        for &i in &pixels {
            let (x, y) = (i % w, i / w);
            let edge = x == 0
                || y == 0
                || x + 1 == w
                || y + 1 == h
                || prob[i - 1] <= thresh
                || prob[i + 1] <= thresh
                || prob[i - w] <= thresh
                || prob[i + w] <= thresh;
            if edge {
                let (fx, fy) = (x as f64, y as f64);
                pts.extend([(fx, fy), (fx + 1.0, fy), (fx, fy + 1.0), (fx + 1.0, fy + 1.0)]);
            }
        }
        let hull = convex_hull(pts);
        if hull.len() < 3 {
            continue;
        }
        let (c, u, eu, ev) = min_area_rect(&hull);
        if eu.min(ev) < 2.0 {
            continue;
        }
        let d = eu * ev * f64::from(unclip) / (2.0 * (eu + ev));
        let (eu, ev) = (eu + 2.0 * d, ev + 2.0 * d);
        if eu.min(ev) < 5.0 {
            continue;
        }
        out.push(rect_to_quad(c, u, eu, ev));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_greedy_decoder_collapses_repeats_and_splits_words() {
        let chars = vec![
            "".to_string(),
            "H".to_string(),
            "I".to_string(),
            "Z".to_string(),
            " ".to_string(),
        ];
        // tlen = 7, clen = 5: H, H, blank, I, space, Z, Z -> "HI", "Z"
        let seq = [1, 1, 0, 2, 4, 3, 3];
        let mut probs = vec![0.0f32; seq.len() * chars.len()];
        for (t, &c) in seq.iter().enumerate() {
            probs[t * chars.len() + c] = 0.92;
        }
        let quad = [[0.0, 10.0], [100.0, 10.0], [100.0, 30.0], [0.0, 30.0]];
        let words = decode_ctc_words(&chars, &probs, seq.len(), chars.len(), 1.0 / 7.0, quad, 200, 100, 0);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["HI", "Z"]);
        assert!(words.iter().all(|w| (w.confidence - 0.92).abs() < 1e-3));
    }

    #[test]
    fn custom_paddle_backend_batches_lines_and_reports_backend_name() {
        struct FakeBackend;

        impl PaddleOcrBackend for FakeBackend {
            fn name(&self) -> &str {
                "paddle_wgpu"
            }

            fn run_det(&self, _nchw: &[f32], height: usize, width: usize) -> CoreResult<Vec<f32>> {
                let mut prob = vec![0.0f32; height * width];
                // Activate a crisp horizontal text band in the probability map.
                let y0 = height / 3;
                let y1 = (height / 3 + 18).min(height);
                let x0 = width / 6;
                let x1 = (width * 2 / 3).min(width);
                for y in y0..y1 {
                    for x in x0..x1 {
                        prob[y * width + x] = 0.95;
                    }
                }
                Ok(prob)
            }

            fn run_rec_batch(
                &self,
                nchw: &[f32],
                batch: usize,
                padded_w: usize,
            ) -> CoreResult<(Vec<f32>, usize, usize)> {
                assert_eq!(nchw.len(), batch * 3 * REC_H * padded_w);
                let clen = 5; // "", "H", "I", "Z", " "
                let tlen = 4;
                let mut out = vec![0.0f32; batch * tlen * clen];
                for b in 0..batch {
                    let base = b * tlen * clen;
                    out[base + 1] = 0.95; // t=0 -> 'H'
                    out[base + clen + 2] = 0.95; // t=1 -> 'I'
                }
                Ok((out, tlen, clen))
            }
        }

        let models = PaddleOcrModels::with_backend(Arc::new(FakeBackend), "H\nI\nZ\n")
            .expect("build custom backend models");
        assert_eq!(models.backend_name(), "paddle_wgpu");

        let (w, h) = (320u32, 200u32);
        let rgba = vec![240u8; (w * h * 4) as usize];
        let img = OcrImageRef {
            data: &rgba,
            width: w,
            height: h,
            format: crate::RasterPixelFormat::Rgba8,
            dpi: 150.0,
        };
        let opts = OcrOptions {
            backend: crate::OcrBackendKind::PaddleRten,
            skip_blank: false,
            ..Default::default()
        };
        let res = crate::recognize_page(img, &opts, Some(&models)).expect("recognize_page");
        assert_eq!(res.backend_used, "paddle_wgpu");
        assert_eq!(res.text.trim(), "HI");

        // Verify optional `run_rec_batch_argmax` fast path bypasses dense `run_rec_batch`.
        struct FakeArgmaxBackend;
        impl PaddleOcrBackend for FakeArgmaxBackend {
            fn name(&self) -> &str {
                "paddle_wgpu"
            }
            fn run_det(&self, nchw: &[f32], height: usize, width: usize) -> CoreResult<Vec<f32>> {
                FakeBackend.run_det(nchw, height, width)
            }
            fn run_rec_batch(
                &self,
                _nchw: &[f32],
                _batch: usize,
                _padded_w: usize,
            ) -> CoreResult<(Vec<f32>, usize, usize)> {
                panic!("dense run_rec_batch should not be called when run_rec_batch_argmax is Some")
            }
            fn run_rec_batch_argmax(
                &self,
                _nchw: &[f32],
                batch: usize,
                _padded_w: usize,
            ) -> CoreResult<Option<(Vec<(usize, f32)>, usize, usize)>> {
                let mut pairs = Vec::with_capacity(batch * 4);
                for _ in 0..batch {
                    pairs.extend([(1, 0.98), (2, 0.97), (0, 0.99), (0, 0.99)]);
                }
                Ok(Some((pairs, 4, 5)))
            }
        }
        let argmax_models =
            PaddleOcrModels::with_backend(Arc::new(FakeArgmaxBackend), "H\nI\nZ\n")
                .expect("build argmax backend models");
        let res2 = crate::recognize_page(img, &opts, Some(&argmax_models)).expect("recognize_page");
        assert_eq!(res2.backend_used, "paddle_wgpu");
        assert_eq!(res2.text.trim(), "HI");
    }
}
