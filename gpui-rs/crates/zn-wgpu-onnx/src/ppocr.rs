//! Pure-Rust PP-OCRv6 text detection and batched CTC recognition runner on [`WgpuOnnxSession`].
//!
//! Matches `core/native/crates/zn-ocr/src/paddle.rs` and `models.rs` preprocessing,
//! DBNet++ postprocessing, `rec.yml` dictionary parsing, and CTC greedy decoding.

use std::collections::HashMap;
use std::path::Path;

use crate::{ExecutionMode, OnnxError, OnnxResult, Tensor, WgpuOnnxSession};

/// Fixed input height for PP-OCR recognition crops.
const REC_H: usize = 48;
/// Minimum padded width for batched recognition.
const REC_MIN_W: usize = 32;
/// Maximum padded width for batched recognition.
const REC_MAX_W: usize = 640;

const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// Batched recognition argmax output: `(flat (class_idx, prob) pairs, time_steps, num_classes)`.
pub type RecArgmaxBatch = (Vec<(usize, f32)>, usize, usize);

/// Quad in pixel coordinates: `[top_left, top_right, bottom_right, bottom_left]`.
pub type Quad2D = [[f64; 2]; 4];

/// DBNet++ probability-map thresholding and unclip parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetParams {
    /// Probability above which a pixel is considered text.
    pub threshold: f32,
    /// Lowest mean probability for a candidate box to be kept.
    pub box_threshold: f32,
    /// Unclip expansion ratio around the detected text region.
    pub unclip_ratio: f32,
}

impl Default for DetParams {
    /// PP-OCRv6 `inference.yml` defaults (`zn-ocr/src/models.rs`).
    fn default() -> Self {
        Self {
            threshold: 0.2,
            box_threshold: 0.45,
            unclip_ratio: 1.4,
        }
    }
}

/// PP-OCRv6 detector + batched recognizer running on `zn-wgpu-onnx`.
pub struct PpOcrWgpu {
    det: WgpuOnnxSession,
    rec: WgpuOnnxSession,
    /// Index `0` is CTC blank `""`; `1..=dict.len()` are dictionary tokens; final index is `" "`.
    /// May be empty if no `rec.yml` dictionary was supplied.
    chars: Vec<String>,
}

impl PpOcrWgpu {
    /// Load PP-OCRv6 detector (`det.onnx`), recognizer (`rec.onnx`), and optional `rec.yml`
    /// character dictionary from verified in-memory bytes.
    pub fn from_bytes(
        det_bytes: &[u8],
        rec_bytes: &[u8],
        rec_yml: Option<&str>,
        mode: ExecutionMode,
    ) -> OnnxResult<Self> {
        let det_graph = crate::onnx_proto::parse_onnx_bytes(det_bytes)?;
        let rec_graph = crate::onnx_proto::parse_onnx_bytes(rec_bytes)?;
        let det = WgpuOnnxSession::from_graph(det_graph, mode)?;
        let rec = WgpuOnnxSession::from_graph(rec_graph, mode)?;
        let chars = rec_yml
            .map(|yml| build_ctc_charset(&character_list(yml)))
            .unwrap_or_default();
        let mut runner = Self { det, rec, chars };
        runner.verify_gpu_self_test();
        Ok(runner)
    }

    /// Load PP-OCRv6 detector (`det.onnx`), recognizer (`rec.onnx`), and optional `rec.yml`
    /// character dictionary.
    pub fn load(
        det_path: &Path,
        rec_path: &Path,
        rec_yml_path: Option<&Path>,
        mode: ExecutionMode,
    ) -> OnnxResult<Self> {
        let det = WgpuOnnxSession::from_file(det_path, mode)?;
        let rec = WgpuOnnxSession::from_file(rec_path, mode)?;

        let chars = match rec_yml_path {
            Some(path) => {
                let bytes = std::fs::read(path).map_err(|e| {
                    OnnxError::Io(format!("failed to read {}: {e}", path.display()))
                })?;
                let yml = String::from_utf8_lossy(&bytes);
                build_ctc_charset(&character_list(&yml))
            }
            None => Vec::new(),
        };

        let mut runner = Self { det, rec, chars };
        runner.verify_gpu_self_test();
        Ok(runner)
    }

    /// Cheap startup GPU-vs-CPU correctness check (`det`: `32x32`, `rec`: `48x32`) so a buggy
    /// graphics driver returning wrong values silently falls back to CPU.
    fn verify_gpu_self_test(&mut self) {
        if !self.is_gpu() {
            return;
        }
        let make_feed = |session: &WgpuOnnxSession, h: usize, w: usize| -> Option<HashMap<String, Tensor>> {
            let input_name = session.graph().inputs.first()?.name.clone();
            let n = 3 * h * w;
            let mut data = Vec::with_capacity(n);
            for i in 0..n {
                data.push((((i.wrapping_mul(31).wrapping_add(7)) % 97) as f32 - 48.0) / 48.0);
            }
            let tensor = Tensor::from_f32(vec![1, 3, h, w], data).ok()?;
            let mut map = HashMap::with_capacity(1);
            map.insert(input_name, tensor);
            Some(map)
        };

        let det_ok = make_feed(&self.det, 32, 32)
            .is_some_and(|feeds| self.det.verify_gpu_against_cpu(&feeds));
        let rec_ok = det_ok
            && make_feed(&self.rec, REC_H, REC_MIN_W)
                .is_some_and(|feeds| self.rec.verify_gpu_against_cpu(&feeds));
        if !det_ok || !rec_ok {
            self.det.disable_gpu();
            self.rec.disable_gpu();
        }
    }

    /// Execution provider name of the detector session.
    pub fn det_provider(&self) -> &str {
        self.det.provider()
    }

    /// Execution provider name of the recognizer session.
    pub fn rec_provider(&self) -> &str {
        self.rec.provider()
    }

    /// Whether the detector session is running on GPU.
    pub fn det_is_gpu(&self) -> bool {
        self.det.is_gpu()
    }

    /// Whether the recognizer session is running on GPU.
    pub fn rec_is_gpu(&self) -> bool {
        self.rec.is_gpu()
    }

    /// Whether both detector and recognizer sessions are running on GPU.
    pub fn is_gpu(&self) -> bool {
        self.det.is_gpu() && self.rec.is_gpu()
    }

    /// Loaded CTC character table (empty if no `rec.yml` was supplied).
    pub fn chars(&self) -> &[String] {
        &self.chars
    }

    /// Run raw PP-OCRv6 text detection on a pre-normalized NCHW `[1, 3, height, width]` tensor
    /// and return `(out_w, out_h, prob_map_f32)`.
    pub fn run_det_nchw(
        &mut self,
        nchw: &[f32],
        height: usize,
        width: usize,
    ) -> OnnxResult<(usize, usize, Vec<f32>)> {
        let input_name = self
            .det
            .graph()
            .inputs
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("PP-OCR det model has no inputs".into()))?
            .name
            .clone();
        let output_name = self.det.graph().outputs.first().map(|o| o.name.clone());

        let input_tensor = Tensor::from_f32(vec![1, 3, height, width], nchw.to_vec())?;
        let mut feeds = HashMap::with_capacity(1);
        feeds.insert(input_name, input_tensor);

        let outputs = self.det.run(&feeds, None)?;
        let out_tensor = select_first_output(&outputs, output_name.as_deref(), "PP-OCR det")?;

        let (out_w, out_h) = match out_tensor.shape.as_slice() {
            [_, _, h, w] => (*w, *h),
            [_, h, w] => (*w, *h),
            [h, w] => (*w, *h),
            _ => (width, height),
        };
        let out_plane = out_w.checked_mul(out_h).ok_or_else(|| {
            OnnxError::Runtime(format!(
                "PP-OCR det output dimensions overflow: {:?}",
                out_tensor.shape
            ))
        })?;

        let prob = out_tensor.as_f32()?;
        if prob.len() < out_plane {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR det output too short: got {} elements for {}x{}",
                prob.len(),
                out_w,
                out_h
            )));
        }

        Ok((out_w, out_h, prob[..out_plane].to_vec()))
    }

    /// Run raw batched PP-OCRv6 recognition on a pre-normalized NCHW `[batch, 3, 48, padded_w]`
    /// tensor and return `(probs_flat, time_steps, num_classes)`.
    pub fn run_rec_batch_nchw(
        &mut self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> OnnxResult<(Vec<f32>, usize, usize)> {
        if batch == 0 {
            return Ok((Vec::new(), 0, 0));
        }

        let input_name = self
            .rec
            .graph()
            .inputs
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("PP-OCR rec model has no inputs".into()))?
            .name
            .clone();
        let output_name = self.rec.graph().outputs.first().map(|o| o.name.clone());

        let input_tensor = Tensor::from_f32(vec![batch, 3, REC_H, padded_w], nchw.to_vec())?;
        let mut feeds = HashMap::with_capacity(1);
        feeds.insert(input_name, input_tensor);

        let outputs = self.rec.run(&feeds, None)?;
        let out_tensor = select_first_output(&outputs, output_name.as_deref(), "PP-OCR rec")?;

        let (out_b, tlen, clen) = match out_tensor.shape.as_slice() {
            [b, t, c] => (*b, *t, *c),
            [t, c] if batch == 1 => (1, *t, *c),
            other => {
                return Err(OnnxError::Runtime(format!(
                    "unexpected PP-OCR rec output shape {other:?}"
                )));
            }
        };
        if out_b != batch {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec output batch size {out_b} does not match input batch {batch}"
            )));
        }

        let stride_b = tlen.checked_mul(clen).ok_or_else(|| {
            OnnxError::Runtime(format!(
                "PP-OCR rec output shape overflows: [{out_b}, {tlen}, {clen}]"
            ))
        })?;
        let expected_len = out_b.checked_mul(stride_b).ok_or_else(|| {
            OnnxError::Runtime(format!(
                "PP-OCR rec output length overflows: [{out_b}, {tlen}, {clen}]"
            ))
        })?;

        let raw_slice = out_tensor.as_f32()?;
        if raw_slice.len() < expected_len {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec output too short: got {} elements, expected {expected_len}",
                raw_slice.len()
            )));
        }

        Ok((raw_slice[..expected_len].to_vec(), tlen, clen))
    }

    /// Run batched PP-OCRv6 recognition with on-GPU `argmax_last_axis`, returning per-timestep
    /// `(class_idx, prob)` pairs (`batch * time_steps` entries) instead of `[batch, T, 18710]`
    /// float32 probabilities (~9,000x smaller GPU->CPU readback).
    pub fn run_rec_batch_argmax_nchw(
        &mut self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> OnnxResult<RecArgmaxBatch> {
        if batch == 0 {
            return Ok((Vec::new(), 0, 0));
        }

        let input_name = self
            .rec
            .graph()
            .inputs
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("PP-OCR rec model has no inputs".into()))?
            .name
            .clone();
        let output_name = self.rec.graph().outputs.first().map(|o| o.name.clone());

        let input_tensor = Tensor::from_f32(vec![batch, 3, REC_H, padded_w], nchw.to_vec())?;
        let mut feeds = HashMap::with_capacity(1);
        feeds.insert(input_name, input_tensor);

        let (shape, pairs) = self
            .rec
            .run_with_argmax_last_axis(&feeds, output_name.as_deref())?;

        let (out_b, tlen, clen) = match shape.as_slice() {
            [b, t, c] => (*b, *t, *c),
            [t, c] if batch == 1 => (1, *t, *c),
            other => {
                return Err(OnnxError::Runtime(format!(
                    "unexpected PP-OCR rec output shape {other:?}"
                )));
            }
        };
        if out_b != batch {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec output batch size {out_b} does not match input batch {batch}"
            )));
        }
        let expected_rows = out_b.checked_mul(tlen).ok_or_else(|| {
            OnnxError::Runtime(format!(
                "PP-OCR rec argmax shape overflows: [{out_b}, {tlen}]"
            ))
        })?;
        if pairs.len() < expected_rows {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec argmax output too short: got {}, expected {expected_rows}",
                pairs.len()
            )));
        }
        Ok((pairs[..expected_rows].to_vec(), tlen, clen))
    }

    /// GPU-only PP-OCRv6 detection pass: disables GPU and returns `Err` on failure so callers with
    /// a faster CPU engine (such as `rten`) can take over without running scalar `cpu_ops`.
    pub fn try_run_det_gpu_nchw(
        &mut self,
        nchw: &[f32],
        height: usize,
        width: usize,
    ) -> OnnxResult<(usize, usize, Vec<f32>)> {
        let input_name = self
            .det
            .graph()
            .inputs
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("PP-OCR det model has no inputs".into()))?
            .name
            .clone();
        let output_name = self.det.graph().outputs.first().map(|o| o.name.clone());

        let input_tensor = Tensor::from_f32(vec![1, 3, height, width], nchw.to_vec())?;
        let mut feeds = HashMap::with_capacity(1);
        feeds.insert(input_name, input_tensor);

        let outputs = match self.det.run_gpu_only(&feeds, None) {
            Ok(out) => out,
            Err(err) => {
                self.det.disable_gpu();
                self.rec.disable_gpu();
                return Err(err);
            }
        };
        let out_tensor = select_first_output(&outputs, output_name.as_deref(), "PP-OCR det")?;
        let (out_w, out_h) = match out_tensor.shape.as_slice() {
            [_, _, h, w] => (*w, *h),
            [_, h, w] => (*w, *h),
            [h, w] => (*w, *h),
            _ => (width, height),
        };
        let out_plane = out_w.checked_mul(out_h).ok_or_else(|| {
            OnnxError::Runtime(format!(
                "PP-OCR det output dimensions overflow: {:?}",
                out_tensor.shape
            ))
        })?;
        let prob = out_tensor.as_f32()?;
        if prob.len() < out_plane {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR det output too short: got {} elements for {}x{}",
                prob.len(),
                out_w,
                out_h
            )));
        }
        Ok((out_w, out_h, prob[..out_plane].to_vec()))
    }

    /// GPU-only batched PP-OCRv6 recognition pass (no `cpu_ops` fallback).
    pub fn try_run_rec_batch_gpu_nchw(
        &mut self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> OnnxResult<(Vec<f32>, usize, usize)> {
        if batch == 0 {
            return Ok((Vec::new(), 0, 0));
        }
        let input_name = self
            .rec
            .graph()
            .inputs
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("PP-OCR rec model has no inputs".into()))?
            .name
            .clone();
        let output_name = self.rec.graph().outputs.first().map(|o| o.name.clone());

        let input_tensor = Tensor::from_f32(vec![batch, 3, REC_H, padded_w], nchw.to_vec())?;
        let mut feeds = HashMap::with_capacity(1);
        feeds.insert(input_name, input_tensor);

        let outputs = match self.rec.run_gpu_only(&feeds, None) {
            Ok(out) => out,
            Err(err) => {
                self.det.disable_gpu();
                self.rec.disable_gpu();
                return Err(err);
            }
        };
        let out_tensor = select_first_output(&outputs, output_name.as_deref(), "PP-OCR rec")?;
        let (out_b, tlen, clen) = match out_tensor.shape.as_slice() {
            [b, t, c] => (*b, *t, *c),
            [t, c] if batch == 1 => (1, *t, *c),
            other => {
                return Err(OnnxError::Runtime(format!(
                    "unexpected PP-OCR rec output shape {other:?}"
                )));
            }
        };
        if out_b != batch {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec output batch size {out_b} does not match input batch {batch}"
            )));
        }
        let expected_len = out_b
            .checked_mul(tlen)
            .and_then(|v| v.checked_mul(clen))
            .ok_or_else(|| OnnxError::Runtime("PP-OCR rec output length overflows".into()))?;
        let raw_slice = out_tensor.as_f32()?;
        if raw_slice.len() < expected_len {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec output too short: got {} elements, expected {expected_len}",
                raw_slice.len()
            )));
        }
        Ok((raw_slice[..expected_len].to_vec(), tlen, clen))
    }

    /// GPU-only batched PP-OCRv6 recognition with on-GPU `argmax_last_axis` (no `cpu_ops` fallback).
    pub fn try_run_rec_batch_argmax_gpu_nchw(
        &mut self,
        nchw: &[f32],
        batch: usize,
        padded_w: usize,
    ) -> OnnxResult<RecArgmaxBatch> {
        if batch == 0 {
            return Ok((Vec::new(), 0, 0));
        }
        let input_name = self
            .rec
            .graph()
            .inputs
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("PP-OCR rec model has no inputs".into()))?
            .name
            .clone();
        let output_name = self.rec.graph().outputs.first().map(|o| o.name.clone());

        let input_tensor = Tensor::from_f32(vec![batch, 3, REC_H, padded_w], nchw.to_vec())?;
        let mut feeds = HashMap::with_capacity(1);
        feeds.insert(input_name, input_tensor);

        let (shape, pairs) = match self
            .rec
            .run_with_argmax_last_axis_gpu_only(&feeds, output_name.as_deref())
        {
            Ok(out) => out,
            Err(err) => {
                self.det.disable_gpu();
                self.rec.disable_gpu();
                return Err(err);
            }
        };
        let (out_b, tlen, clen) = match shape.as_slice() {
            [b, t, c] => (*b, *t, *c),
            [t, c] if batch == 1 => (1, *t, *c),
            other => {
                return Err(OnnxError::Runtime(format!(
                    "unexpected PP-OCR rec output shape {other:?}"
                )));
            }
        };
        if out_b != batch {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec output batch size {out_b} does not match input batch {batch}"
            )));
        }
        let expected_rows = out_b
            .checked_mul(tlen)
            .ok_or_else(|| OnnxError::Runtime("PP-OCR rec argmax shape overflows".into()))?;
        if pairs.len() < expected_rows {
            return Err(OnnxError::Runtime(format!(
                "PP-OCR rec argmax output too short: got {}, expected {expected_rows}",
                pairs.len()
            )));
        }
        Ok((pairs[..expected_rows].to_vec(), tlen, clen))
    }

    /// Run PP-OCRv6 text detection on an RGBA image and return `(map_w, map_h, prob_map_f32)`.
    ///
    /// Applies exact PP-OCRv6 BGR channel ordering, ImageNet `(bgr / 255.0 - mean) / std`
    /// normalization, and multiple-of-32 resizing matching `zn-ocr/src/paddle.rs::detect_lines`.
    pub fn detect_prob_map(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        max_side: u32,
    ) -> OnnxResult<(usize, usize, Vec<f32>)> {
        let (nw, nh, nchw) = preprocess_det_rgba(rgba, width, height, max_side)?;
        self.run_det_nchw(&nchw, nh, nw)
    }

    /// Recognize a batch of RGBA text-line crops in a single batched `rec.onnx` forward pass.
    ///
    /// Resizes each crop to height `48`, computes `target_w = max_crop_w.clamp(32, 640)` rounded
    /// up to a multiple of 8, normalizes `(bgr / 255.0 - 0.5) / 0.5`, right-pads shorter lines
    /// with `0.0`, runs `[B, 3, 48, target_w]`, and performs CTC greedy decoding.
    ///
    /// Returns `(decoded_lines, raw_logits_f32)` where each entry of `decoded_lines` is
    /// `(text, mean_confidence)`.
    #[allow(clippy::type_complexity, reason = "returns decoded (text, confidence) lines and raw logits")]
    pub fn recognize_crops_batched(
        &mut self,
        crops_rgba: &[(&[u8], u32, u32)],
    ) -> OnnxResult<(Vec<(String, f32)>, Vec<f32>)> {
        if crops_rgba.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let batch = crops_rgba.len();
        let (target_w, nchw) = preprocess_rec_crops_batched(crops_rgba)?;
        let (raw_logits, tlen, clen) = self.run_rec_batch_nchw(&nchw, batch, target_w)?;
        let stride_b = tlen * clen;

        let mut decoded = Vec::with_capacity(batch);
        for b in 0..batch {
            let start = b * stride_b;
            let slice = &raw_logits[start..start + stride_b];
            decoded.push(ctc_greedy_decode(&self.chars, slice, tlen, clen));
        }

        Ok((decoded, raw_logits))
    }
}

/// Extract the `character_dict:` list from a PaddleOCR `rec.yml` / `inference.yml`.
///
/// Matches `core/native/crates/zn-ocr/src/models.rs::character_list`.
pub fn character_list(yml: &str) -> Vec<String> {
    let mut lines = yml.lines();
    if !lines.any(|line| line.trim_start_matches(' ') == "character_dict:") {
        return Vec::new();
    }
    lines
        .map_while(|line| line.trim_start_matches(' ').strip_prefix("- "))
        .map(|value| {
            match value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
                Some(quoted) => quoted.replace("''", "'"),
                None => value.to_owned(),
            }
        })
        .collect()
}

/// Build the CTC token table by prepending `""` (CTC blank) and appending `" "`.
fn build_ctc_charset(raw_dict: &[String]) -> Vec<String> {
    if raw_dict.is_empty() {
        return Vec::new();
    }
    let mut chars = Vec::with_capacity(raw_dict.len() + 2);
    chars.push(String::new());
    chars.extend(raw_dict.iter().cloned());
    chars.push(" ".to_string());
    chars
}

fn select_first_output<'a>(
    outputs: &'a HashMap<String, Tensor>,
    preferred_name: Option<&str>,
    label: &str,
) -> OnnxResult<&'a Tensor> {
    if let Some(name) = preferred_name
        && let Some(t) = outputs.get(name)
    {
        return Ok(t);
    }
    outputs
        .values()
        .next()
        .ok_or_else(|| OnnxError::Runtime(format!("{label} returned no outputs")))
}

fn validate_rgba(rgba: &[u8], width: u32, height: u32) -> OnnxResult<()> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| OnnxError::InvalidInput("RGBA image dimensions overflow".into()))?;
    if width == 0 || height == 0 || rgba.len() < expected {
        return Err(OnnxError::InvalidInput(format!(
            "invalid RGBA pixel buffer: got {} bytes for {}x{}",
            rgba.len(),
            width,
            height
        )));
    }
    Ok(())
}

#[inline]
fn rgba_pixel_rgb(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let idx = (y as usize * width as usize + x as usize) * 4;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2]]
}

fn sample_rgba_bilinear(rgba: &[u8], width: u32, height: u32, x: f64, y: f64) -> [f32; 3] {
    let max_x = f64::from(width.saturating_sub(1));
    let max_y = f64::from(height.saturating_sub(1));
    let cx = x.clamp(0.0, max_x);
    let cy = y.clamp(0.0, max_y);
    let x0 = cx.floor() as u32;
    let y0 = cy.floor() as u32;
    let x1 = (x0 + 1).min(width.saturating_sub(1));
    let y1 = (y0 + 1).min(height.saturating_sub(1));
    let fx = (cx - f64::from(x0)) as f32;
    let fy = (cy - f64::from(y0)) as f32;

    let p00 = rgba_pixel_rgb(rgba, width, x0, y0);
    let p10 = rgba_pixel_rgb(rgba, width, x1, y0);
    let p01 = rgba_pixel_rgb(rgba, width, x0, y1);
    let p11 = rgba_pixel_rgb(rgba, width, x1, y1);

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

/// Exact PP-OCRv6 detector preprocessing: multiple-of-32 resize, BGR order, ImageNet normalization.
fn preprocess_det_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_side: u32,
) -> OnnxResult<(usize, usize, Vec<f32>)> {
    validate_rgba(rgba, width, height)?;
    let max_side = max_side.max(64);

    let (wf, hf) = (width as f32, height as f32);
    let long = wf.max(hf).max(1.0);
    let mut scale = (max_side as f32 / long).min(2.0);
    if long * scale < 736.0 {
        scale = (736.0 / long).min(2.0);
    }

    let nw = (((wf * scale) / 32.0).round() as usize).max(1) * 32;
    let nh = (((hf * scale) / 32.0).round() as usize).max(1) * 32;
    let plane = nw.checked_mul(nh).ok_or_else(|| {
        OnnxError::InvalidInput(format!("PP-OCR det resize overflows: {nw}x{nh}"))
    })?;
    let total = plane.checked_mul(3).ok_or_else(|| {
        OnnxError::InvalidInput(format!("PP-OCR det buffer overflows: 3x{nw}x{nh}"))
    })?;
    let mut data = vec![0.0f32; total];

    let inv_nw = f64::from(width) / nw as f64;
    let inv_nh = f64::from(height) / nh as f64;
    for y in 0..nh {
        let sy = (y as f64 + 0.5) * inv_nh - 0.5;
        for x in 0..nw {
            let sx = (x as f64 + 0.5) * inv_nw - 0.5;
            let rgb = sample_rgba_bilinear(rgba, width, height, sx, sy);
            // PaddleOCR expects BGR channel ordering with ImageNet mean/std normalization.
            let bgr = [rgb[2], rgb[1], rgb[0]];
            let idx = y * nw + x;
            for c in 0..3 {
                data[c * plane + idx] = (bgr[c] / 255.0 - IMAGENET_MEAN[c]) / IMAGENET_STD[c];
            }
        }
    }

    Ok((nw, nh, data))
}

/// Batched PP-OCRv6 recognizer preprocessing into `[B, 3, 48, target_w]`.
fn preprocess_rec_crops_batched(
    crops_rgba: &[(&[u8], u32, u32)],
) -> OnnxResult<(usize, Vec<f32>)> {
    let mut crop_widths = Vec::with_capacity(crops_rgba.len());
    let mut max_crop_w = 0usize;
    for &(rgba, w, h) in crops_rgba {
        validate_rgba(rgba, w, h)?;
        let cw = ((REC_H as f64 * f64::from(w) / f64::from(h)).round() as usize).max(1);
        max_crop_w = max_crop_w.max(cw);
        crop_widths.push(cw);
    }

    let target_w = max_crop_w.clamp(REC_MIN_W, REC_MAX_W).div_ceil(8) * 8;
    let plane = REC_H.checked_mul(target_w).ok_or_else(|| {
        OnnxError::InvalidInput(format!("PP-OCR rec plane overflows: {REC_H}x{target_w}"))
    })?;
    let sample_stride = plane.checked_mul(3).ok_or_else(|| {
        OnnxError::InvalidInput(format!("PP-OCR rec stride overflows: 3x{REC_H}x{target_w}"))
    })?;
    let total = sample_stride.checked_mul(crops_rgba.len()).ok_or_else(|| {
        OnnxError::InvalidInput(format!(
            "PP-OCR rec batch buffer overflows: {}x3x{REC_H}x{target_w}",
            crops_rgba.len()
        ))
    })?;

    // Zero-initialized so right-padding beyond each crop's resized width is 0.0.
    let mut data = vec![0.0f32; total];
    for (b, (&(rgba, w, h), &cw)) in crops_rgba.iter().zip(&crop_widths).enumerate() {
        let wi = cw.min(target_w).max(1);
        let base = b * sample_stride;
        let inv_w = f64::from(w) / wi as f64;
        let inv_h = f64::from(h) / REC_H as f64;
        for y in 0..REC_H {
            let sy = (y as f64 + 0.5) * inv_h - 0.5;
            for x in 0..wi {
                let sx = (x as f64 + 0.5) * inv_w - 0.5;
                let rgb = sample_rgba_bilinear(rgba, w, h, sx, sy);
                let bgr = [rgb[2], rgb[1], rgb[0]];
                let idx = y * target_w + x;
                for c in 0..3 {
                    data[base + c * plane + idx] = (bgr[c] / 255.0 - 0.5) / 0.5;
                }
            }
        }
    }

    Ok((target_w, data))
}

/// CTC greedy decode for one `[tlen, clen]` sequence.
pub fn ctc_greedy_decode(
    chars: &[String],
    probs: &[f32],
    tlen: usize,
    clen: usize,
) -> (String, f32) {
    if tlen == 0 || clen == 0 || probs.len() < tlen.saturating_mul(clen) {
        return (String::new(), 0.0);
    }

    let mut text = String::new();
    let mut conf_sum = 0.0f32;
    let mut count = 0usize;
    let mut prev = 0usize;

    for t in 0..tlen {
        let row = &probs[t * clen..(t + 1) * clen];
        let (class_idx, score) = row
            .iter()
            .enumerate()
            .fold((0usize, f32::NEG_INFINITY), |best, (i, &p)| {
                if p > best.1 { (i, p) } else { best }
            });
        if class_idx != 0 && class_idx != prev {
            if let Some(tok) = chars.get(class_idx) {
                text.push_str(tok);
            }
            if score.is_finite() {
                conf_sum += score;
                count += 1;
            }
        }
        prev = class_idx;
    }

    let conf = if count > 0 {
        (conf_sum / count as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (text, conf)
}

/// DBNet++ connected-component + minimum-area-rectangle + unclip postprocessing.
///
/// Matches `core/native/crates/zn-ocr/src/paddle.rs::db_postprocess`.
pub fn db_postprocess(prob: &[f32], w: usize, h: usize, params: DetParams) -> Vec<Quad2D> {
    let Some(total) = w.checked_mul(h) else {
        return Vec::new();
    };
    if total == 0 || prob.len() < total {
        return Vec::new();
    }

    let thresh = params.threshold;
    let box_thresh = params.box_threshold;
    let unclip = params.unclip_ratio;

    let mut seen = vec![false; total];
    let mut stack = Vec::new();
    let mut pixels = Vec::new();
    let mut out = Vec::new();

    for start in 0..total {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_list_matches_models_rs() {
        let yml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - ''''\n  - '1'\n  - \u{3000}\n  - é\nOther:\n  - not\n";
        assert_eq!(character_list(yml), ["!", "'", "1", "\u{3000}", "é"]);
        let charset = build_ctc_charset(&character_list(yml));
        assert_eq!(charset.first().map(String::as_str), Some(""));
        assert_eq!(charset.last().map(String::as_str), Some(" "));
        assert_eq!(charset.len(), 7);
    }

    #[test]
    fn ctc_greedy_decode_collapses_repeats_and_skips_blanks() {
        let chars = build_ctc_charset(&["H".into(), "I".into(), "Z".into()]);
        // indices: 0=blank, 1=H, 2=I, 3=Z, 4=" "
        let seq = [1, 1, 0, 2, 4, 3, 3];
        let mut probs = vec![0.0f32; seq.len() * chars.len()];
        for (t, &c) in seq.iter().enumerate() {
            probs[t * chars.len() + c] = 0.9;
        }
        let (text, conf) = ctc_greedy_decode(&chars, &probs, seq.len(), chars.len());
        assert_eq!(text, "HI Z");
        assert!((conf - 0.9).abs() < 1e-4);
    }

    #[test]
    fn preprocess_det_uses_bgr_imagenet_and_multiple_of_32() {
        // Pure red RGBA pixel (R=255, G=0, B=0, A=255) -> BGR = [0, 0, 255]
        let mut rgba = vec![0u8; 64 * 32 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[0] = 255;
            px[3] = 255;
        }
        let (nw, nh, nchw) = preprocess_det_rgba(&rgba, 64, 32, 960).expect("preprocess det");
        assert_eq!(nw % 32, 0);
        assert_eq!(nh % 32, 0);
        let plane = nw * nh;
        // Channel 0 is B (=0.0)
        let expected_b = (0.0 - IMAGENET_MEAN[0]) / IMAGENET_STD[0];
        // Channel 2 is R (=1.0)
        let expected_r = (1.0 - IMAGENET_MEAN[2]) / IMAGENET_STD[2];
        assert!((nchw[0] - expected_b).abs() < 1e-4);
        assert!((nchw[2 * plane] - expected_r).abs() < 1e-4);
    }

    #[test]
    fn preprocess_rec_batched_pads_shorter_crops_with_zero() {
        // Crop 1: 24x24 -> resized width 48. Crop 2: 80x24 -> resized width 160.
        // target_w = 160 (multiple of 8).
        let crop1 = vec![255u8; 24 * 24 * 4];
        let crop2 = vec![0u8; 80 * 24 * 4];
        let (tw, data) =
            preprocess_rec_crops_batched(&[(&crop1, 24, 24), (&crop2, 80, 24)]).expect("rec prep");
        assert_eq!(tw, 160);
        let plane = REC_H * tw;
        // Crop 1 content region: white -> (1.0 - 0.5) / 0.5 = +1.0
        assert!((data[0] - 1.0).abs() < 1e-4);
        // Crop 1 right-padded region (x >= 48): 0.0
        assert!(data[60].abs() < 1e-6);
        // Crop 2 content region: black -> (0.0 - 0.5) / 0.5 = -1.0
        assert!((data[3 * plane] + 1.0).abs() < 1e-4);
    }

    #[test]
    fn db_postprocess_extracts_text_region() {
        let (w, h) = (64, 64);
        let mut prob = vec![0.0f32; w * h];
        for y in 20..30 {
            for x in 10..50 {
                prob[y * w + x] = 0.9;
            }
        }
        let quads = db_postprocess(&prob, w, h, DetParams::default());
        assert_eq!(quads.len(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn make_synthetic_det_graph() -> crate::types::OnnxGraph {
        use crate::types::{OnnxAttr, OnnxGraph, OnnxNode, ValueInfo};
        let mut initializers = HashMap::new();
        // 1x1 Conv: [1, 3, 1, 1] -> reduces 3 channels to 1 prob map channel.
        initializers.insert(
            "W".to_owned(),
            Tensor::from_f32(vec![1, 3, 1, 1], vec![0.2, 0.5, 0.3]).unwrap(),
        );
        let mut attrs = HashMap::new();
        attrs.insert("kernel_shape".to_owned(), OnnxAttr::Ints(vec![1, 1]));
        OnnxGraph {
            name: "synthetic_ppocr_det".to_owned(),
            inputs: vec![ValueInfo {
                name: "x".to_owned(),
                dims: vec![Some(1), Some(3), None, None],
            }],
            outputs: vec![ValueInfo {
                name: "y".to_owned(),
                dims: vec![Some(1), Some(1), None, None],
            }],
            initializers,
            nodes: vec![
                OnnxNode {
                    name: "conv".to_owned(),
                    op_type: "Conv".to_owned(),
                    inputs: vec!["x".to_owned(), "W".to_owned()],
                    outputs: vec!["z".to_owned()],
                    attrs,
                },
                OnnxNode {
                    name: "sig".to_owned(),
                    op_type: "Sigmoid".to_owned(),
                    inputs: vec!["z".to_owned()],
                    outputs: vec!["y".to_owned()],
                    attrs: HashMap::new(),
                },
            ],
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn make_synthetic_rec_graph() -> crate::types::OnnxGraph {
        use crate::types::{OnnxAttr, OnnxGraph, OnnxNode, ValueInfo};
        let mut initializers = HashMap::new();
        // GlobalAvgPool [B, 3, 48, W] -> [B, 3, 1, 1], Reshape -> [B, 1, 3], MatMul [3, 5] -> [B, 1, 5]
        initializers.insert(
            "shape".to_owned(),
            Tensor::from_i64(vec![3], vec![0, 1, 3]).unwrap(),
        );
        initializers.insert(
            "W".to_owned(),
            Tensor::from_f32(
                vec![3, 5],
                vec![0.1, 0.4, -0.2, 0.3, 0.05, -0.3, 0.2, 0.5, -0.1, 0.25, 0.2, -0.4, 0.1, 0.6, -0.2],
            )
            .unwrap(),
        );
        let mut sm_attrs = HashMap::new();
        sm_attrs.insert("axis".to_owned(), OnnxAttr::Int(-1));
        OnnxGraph {
            name: "synthetic_ppocr_rec".to_owned(),
            inputs: vec![ValueInfo {
                name: "x".to_owned(),
                dims: vec![None, Some(3), Some(48), None],
            }],
            outputs: vec![ValueInfo {
                name: "y".to_owned(),
                dims: vec![None, Some(1), Some(5)],
            }],
            initializers,
            nodes: vec![
                OnnxNode {
                    name: "gap".to_owned(),
                    op_type: "GlobalAveragePool".to_owned(),
                    inputs: vec!["x".to_owned()],
                    outputs: vec!["g".to_owned()],
                    attrs: HashMap::new(),
                },
                OnnxNode {
                    name: "reshape".to_owned(),
                    op_type: "Reshape".to_owned(),
                    inputs: vec!["g".to_owned(), "shape".to_owned()],
                    outputs: vec!["r".to_owned()],
                    attrs: HashMap::new(),
                },
                OnnxNode {
                    name: "mm".to_owned(),
                    op_type: "MatMul".to_owned(),
                    inputs: vec!["r".to_owned(), "W".to_owned()],
                    outputs: vec!["logits".to_owned()],
                    attrs: HashMap::new(),
                },
                OnnxNode {
                    name: "sm".to_owned(),
                    op_type: "Softmax".to_owned(),
                    inputs: vec!["logits".to_owned()],
                    outputs: vec!["y".to_owned()],
                    attrs: sm_attrs,
                },
            ],
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn ppocr_gpu_faults_and_wrong_self_test_fall_back_cleanly() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        use crate::gpu_exec::{TestGpuFault, set_test_gpu_fault};

        let det_graph = make_synthetic_det_graph();
        let rec_graph = make_synthetic_rec_graph();
        let det_in: Vec<f32> = (0..(3 * 32 * 32)).map(|i| ((i % 29) as f32 - 14.0) * 0.05).collect();
        let rec_in: Vec<f32> = (0..(3 * REC_H * REC_MIN_W))
            .map(|i| ((i % 23) as f32 - 11.0) * 0.05)
            .collect();

        let mut cpu_ref = PpOcrWgpu {
            det: WgpuOnnxSession::from_graph(det_graph.clone(), ExecutionMode::CpuOnly).unwrap(),
            rec: WgpuOnnxSession::from_graph(rec_graph.clone(), ExecutionMode::CpuOnly).unwrap(),
            chars: build_ctc_charset(&["A".into(), "B".into(), "C".into()]),
        };
        let expected_det = cpu_ref.run_det_nchw(&det_in, 32, 32).unwrap();
        let expected_rec = cpu_ref
            .run_rec_batch_argmax_nchw(&rec_in, 1, REC_MIN_W)
            .unwrap();

        // 1. Startup self-test rejection when GPU returns wrong numbers.
        set_test_gpu_fault(Some(TestGpuFault::WrongSelfTest));
        let mut runner = PpOcrWgpu {
            det: WgpuOnnxSession::from_graph(det_graph.clone(), ExecutionMode::Auto).unwrap(),
            rec: WgpuOnnxSession::from_graph(rec_graph.clone(), ExecutionMode::Auto).unwrap(),
            chars: build_ctc_charset(&["A".into(), "B".into(), "C".into()]),
        };
        if runner.is_gpu() {
            runner.verify_gpu_self_test();
            set_test_gpu_fault(None);
            assert!(!runner.is_gpu(), "wrong GPU self-test must disable GPU on both det & rec");
            assert_eq!(runner.run_det_nchw(&det_in, 32, 32).unwrap(), expected_det);
        } else {
            set_test_gpu_fault(None);
            return;
        }

        // 2. Runtime faults (MidRunError, Timeout, DeviceLost) on det & rec behind a Mutex.
        for fault in [
            TestGpuFault::MidRunError,
            TestGpuFault::Timeout(Duration::from_millis(15)),
            TestGpuFault::DeviceLost,
        ] {
            set_test_gpu_fault(None);
            let mut r = PpOcrWgpu {
                det: WgpuOnnxSession::from_graph(det_graph.clone(), ExecutionMode::Auto).unwrap(),
                rec: WgpuOnnxSession::from_graph(rec_graph.clone(), ExecutionMode::Auto).unwrap(),
                chars: build_ctc_charset(&["A".into(), "B".into(), "C".into()]),
            };
            r.verify_gpu_self_test();
            assert!(r.is_gpu(), "clean startup self-test should keep GPU enabled");
            let locked = Mutex::new(r);

            set_test_gpu_fault(Some(fault));
            let t0 = Instant::now();
            let det_out = locked
                .lock()
                .expect("lock unpoisoned")
                .run_det_nchw(&det_in, 32, 32)
                .expect("det fallback succeeds");
            assert!(t0.elapsed() < Duration::from_secs(5));
            assert_eq!(det_out, expected_det);
            assert!(!locked.lock().expect("lock usable").det_is_gpu());

            // Also verify `try_run_rec_batch_argmax_gpu_nchw` disables GPU & returns Err for rten switchover.
            set_test_gpu_fault(Some(fault));
            let rec_err = locked
                .lock()
                .expect("lock unpoisoned")
                .try_run_rec_batch_argmax_gpu_nchw(&rec_in, 1, REC_MIN_W);
            assert!(rec_err.is_err(), "gpu-only rec should return Err on {fault:?} for rten takeover");
            assert!(!locked.lock().expect("lock usable").is_gpu());
            // Subsequent standard call succeeds via CPU.
            let rec_out = locked
                .lock()
                .expect("lock usable")
                .run_rec_batch_argmax_nchw(&rec_in, 1, REC_MIN_W)
                .expect("rec CPU fallback succeeds");
            assert_eq!(rec_out, expected_rec);
        }
    }
}
