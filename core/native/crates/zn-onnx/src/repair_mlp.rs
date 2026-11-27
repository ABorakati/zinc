//! Pure-Rust evaluator for Zotero's 3-layer boundary-repair MLP (`clusterer/repair.onnx`),
//! reading its weights directly from `clusterer/runtime.bin` (`293,284` bytes).
//!
//! Architecture (from `clusterer/runtime.json`):
//!   Linear(219 -> 256) + GELU(exact erf)
//!   Linear(256 -> 128) + GELU(exact erf)
//!   Linear(128 -> 1)
//!
//! Bypasses ONNX Runtime session creation and dispatch completely for `repair.onnx`,
//! saving session memory and running gap repair in microseconds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use zn_base::error::{CoreError, CoreResult};

const IN_DIM: usize = 219;
const H1_DIM: usize = 256;
const H2_DIM: usize = 128;

const W0_OFF: usize = 1440;
const B0_OFF: usize = 225_696;
const W1_OFF: usize = 226_720; // f16 LE, [128, 256]
const B1_OFF: usize = 292_256;
const W2_OFF: usize = 292_768;
const B2_OFF: usize = 293_280;
const MIN_RUNTIME_BIN_LEN: usize = 293_284;

pub struct RepairMlp {
    w0: Vec<f32>, // [256, 219]
    b0: Vec<f32>, // [256]
    w1: Vec<f32>, // [128, 256]
    b1: Vec<f32>, // [128]
    w2: Vec<f32>, // [128]
    b2: f32,
}

static MLP_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<RepairMlp>>>> = OnceLock::new();

fn read_f32_slice(bytes: &[u8], offset: usize, count: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let p = offset + i * 4;
        out.push(f32::from_le_bytes([
            bytes[p],
            bytes[p + 1],
            bytes[p + 2],
            bytes[p + 3],
        ]));
    }
    out
}

#[inline]
fn f16_to_f32(bits: u16) -> f32 {
    let sign = if (bits & 0x8000) != 0 { -1.0f32 } else { 1.0f32 };
    let exp = ((bits >> 10) & 0x1f) as i32;
    let mant = (bits & 0x03ff) as f32;
    if exp == 0 {
        sign * (2.0f32).powi(-14) * (mant / 1024.0)
    } else if exp == 31 {
        if mant == 0.0 {
            sign * f32::INFINITY
        } else {
            f32::NAN
        }
    } else {
        sign * (2.0f32).powi(exp - 15) * (1.0 + mant / 1024.0)
    }
}

fn read_f16_slice(bytes: &[u8], offset: usize, count: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let p = offset + i * 2;
        let bits = u16::from_le_bytes([bytes[p], bytes[p + 1]]);
        out.push(f16_to_f32(bits));
    }
    out
}

/// Exact error function approximation (Abramowitz & Stegun 7.1.26, max abs error < 1.5e-7).
#[inline]
fn erf_f32(x: f32) -> f32 {
    let sign = if x < 0.0 { -1.0f64 } else { 1.0f64 };
    let ax = (x as f64).abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-ax * ax).exp();
    (sign * y) as f32
}

#[inline]
fn gelu(x: f32) -> f32 {
    const INV_SQRT_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
    0.5 * x * (1.0 + erf_f32(x * INV_SQRT_2))
}

impl RepairMlp {
    pub fn load(runtime_bin_path: &Path) -> CoreResult<Arc<Self>> {
        let key = std::fs::canonicalize(runtime_bin_path).map_err(|e| {
            CoreError::Io(format!(
                "repair runtime.bin not found ({}): {e}",
                runtime_bin_path.display()
            ))
        })?;
        let cache = MLP_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock()
            && let Some(mlp) = guard.get(&key)
        {
            return Ok(Arc::clone(mlp));
        }

        let bytes = std::fs::read(&key)
            .map_err(|e| CoreError::Io(format!("read {}: {e}", key.display())))?;
        if bytes.len() < MIN_RUNTIME_BIN_LEN {
            return Err(CoreError::InvalidInput(format!(
                "clusterer/runtime.bin too small ({} < {MIN_RUNTIME_BIN_LEN})",
                bytes.len()
            )));
        }

        let w0 = read_f32_slice(&bytes, W0_OFF, H1_DIM * IN_DIM);
        let b0 = read_f32_slice(&bytes, B0_OFF, H1_DIM);
        let w1 = read_f16_slice(&bytes, W1_OFF, H2_DIM * H1_DIM);
        let b1 = read_f32_slice(&bytes, B1_OFF, H2_DIM);
        let w2 = read_f32_slice(&bytes, W2_OFF, H2_DIM);
        let b2 = read_f32_slice(&bytes, B2_OFF, 1)[0];

        let arc = Arc::new(Self {
            w0,
            b0,
            w1,
            b1,
            w2,
            b2,
        });
        if let Ok(mut guard) = cache.lock() {
            guard.insert(key, Arc::clone(&arc));
        }
        Ok(arc)
    }

    /// Evaluate `[G, 219]` input features -> `[G]` logits.
    pub fn forward(&self, features: &[f32], rows: usize) -> CoreResult<Vec<f32>> {
        if features.len() != rows * IN_DIM {
            return Err(CoreError::InvalidInput(format!(
                "repair MLP expected {} floats ({rows}x{IN_DIM}), got {}",
                rows * IN_DIM,
                features.len()
            )));
        }
        let mut h1 = [0.0f32; H1_DIM];
        let mut h2 = [0.0f32; H2_DIM];
        let mut out = Vec::with_capacity(rows);

        for r in 0..rows {
            let x = &features[r * IN_DIM..(r + 1) * IN_DIM];

            // Layer 0: [256, 219] * [219] + b0 -> GELU
            for i in 0..H1_DIM {
                let w_row = &self.w0[i * IN_DIM..(i + 1) * IN_DIM];
                let mut acc = self.b0[i];
                for j in 0..IN_DIM {
                    acc += w_row[j] * x[j];
                }
                h1[i] = gelu(acc);
            }

            // Layer 1: [128, 256] * [256] + b1 -> GELU
            for i in 0..H2_DIM {
                let w_row = &self.w1[i * H1_DIM..(i + 1) * H1_DIM];
                let mut acc = self.b1[i];
                for j in 0..H1_DIM {
                    acc += w_row[j] * h1[j];
                }
                h2[i] = gelu(acc);
            }

            // Layer 2: [1, 128] * [128] + b2
            let mut logit = self.b2;
            for j in 0..H2_DIM {
                logit += self.w2[j] * h2[j];
            }
            out.push(logit);
        }
        Ok(out)
    }
}

pub fn release_cached_mlps() {
    if let Some(cache) = MLP_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
    }
}

/// If `model_path` is Zotero's `clusterer/repair.onnx` and sibling `runtime.bin` exists, return `Some(runtime.bin)`.
pub fn sibling_runtime_bin_for_repair(model_path: &Path) -> Option<PathBuf> {
    let fname = model_path.file_name()?.to_str()?;
    if !fname.eq_ignore_ascii_case("repair.onnx") {
        return None;
    }
    let candidate = model_path.parent()?.join("runtime.bin");
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}
