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
/// Padded input width (multiple of 16) so AVX2 (8-wide x 2) and NEON (4-wide x 2) kernels have zero tail branches.
const IN_DIM_PAD: usize = 224;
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
    w0: Vec<f32>, // [256, 224] (row-padded with 5 trailing zeros)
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

        let w0_raw = read_f32_slice(&bytes, W0_OFF, H1_DIM * IN_DIM);
        let mut w0 = vec![0.0f32; H1_DIM * IN_DIM_PAD];
        for i in 0..H1_DIM {
            w0[i * IN_DIM_PAD..i * IN_DIM_PAD + IN_DIM]
                .copy_from_slice(&w0_raw[i * IN_DIM..(i + 1) * IN_DIM]);
        }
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
    ///
    /// Uses runtime-dispatched AVX2+FMA (`x86_64`) or NEON (`aarch64`) 4-row-blocked GEMV kernels
    /// with a 4-way unrolled scalar fallback.
    pub fn forward(&self, features: &[f32], rows: usize) -> CoreResult<Vec<f32>> {
        if features.len() != rows * IN_DIM {
            return Err(CoreError::InvalidInput(format!(
                "repair MLP expected {} floats ({rows}x{IN_DIM}), got {}",
                rows * IN_DIM,
                features.len()
            )));
        }

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: `is_x86_feature_detected!` guarantees AVX2 and FMA are supported,
            // and `features.len() == rows * IN_DIM` was validated above.
            return Ok(unsafe { self.forward_avx2_fma(features, rows) });
        }

        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: NEON is mandatory on `aarch64`, and `features.len() == rows * IN_DIM`
            // was validated above.
            return Ok(unsafe { self.forward_neon(features, rows) });
        }

        #[cfg(not(target_arch = "aarch64"))]
        Ok(self.forward_scalar(features, rows))
    }

    fn forward_scalar(&self, features: &[f32], rows: usize) -> Vec<f32> {
        let mut x_pad = [0.0f32; IN_DIM_PAD];
        let mut h1 = [0.0f32; H1_DIM];
        let mut h2 = [0.0f32; H2_DIM];
        let mut out = Vec::with_capacity(rows);

        for r in 0..rows {
            x_pad[..IN_DIM].copy_from_slice(&features[r * IN_DIM..(r + 1) * IN_DIM]);

            // Layer 0: [256, 224] * [224] + b0 -> GELU
            for i in 0..H1_DIM {
                let w_row = &self.w0[i * IN_DIM_PAD..(i + 1) * IN_DIM_PAD];
                h1[i] = gelu(self.b0[i] + dot_unrolled4(w_row, &x_pad));
            }

            // Layer 1: [128, 256] * [256] + b1 -> GELU
            for i in 0..H2_DIM {
                let w_row = &self.w1[i * H1_DIM..(i + 1) * H1_DIM];
                h2[i] = gelu(self.b1[i] + dot_unrolled4(w_row, &h1));
            }

            // Layer 2: [1, 128] * [128] + b2
            out.push(self.b2 + dot_unrolled4(&self.w2, &h2));
        }
        out
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn forward_avx2_fma(&self, features: &[f32], rows: usize) -> Vec<f32> {
        let mut x_pad = [0.0f32; IN_DIM_PAD];
        let mut h1 = [0.0f32; H1_DIM];
        let mut h2 = [0.0f32; H2_DIM];
        let mut out = Vec::with_capacity(rows);

        // Assert weight dimensions once up front so the unsafe pointer arithmetic below is
        // guaranteed strictly in bounds.
        assert!(self.w0.len() >= H1_DIM * IN_DIM_PAD && self.b0.len() >= H1_DIM);
        assert!(self.w1.len() >= H2_DIM * H1_DIM && self.b1.len() >= H2_DIM);
        assert!(self.w2.len() >= H2_DIM);

        for r in 0..rows {
            x_pad[..IN_DIM].copy_from_slice(&features[r * IN_DIM..(r + 1) * IN_DIM]);

            // Layer 0: 256 rows = 64 x 4-row blocks over 224 floats (14 x 16).
            for i in (0..H1_DIM).step_by(4) {
                // SAFETY: `i + 3 < H1_DIM`, `w0.len() >= H1_DIM * IN_DIM_PAD`, `x_pad.len() == IN_DIM_PAD`,
                // and `IN_DIM_PAD` is a multiple of 16.
                let [s0, s1, s2, s3] = unsafe {
                    gemv4_avx2_fma(&self.w0[i * IN_DIM_PAD..], &x_pad, IN_DIM_PAD)
                };
                h1[i] = gelu(self.b0[i] + s0);
                h1[i + 1] = gelu(self.b0[i + 1] + s1);
                h1[i + 2] = gelu(self.b0[i + 2] + s2);
                h1[i + 3] = gelu(self.b0[i + 3] + s3);
            }

            // Layer 1: 128 rows = 32 x 4-row blocks over 256 floats (16 x 16).
            for i in (0..H2_DIM).step_by(4) {
                // SAFETY: `i + 3 < H2_DIM`, `w1.len() >= H2_DIM * H1_DIM`, `h1.len() == H1_DIM`,
                // and `H1_DIM` is a multiple of 16.
                let [s0, s1, s2, s3] = unsafe {
                    gemv4_avx2_fma(&self.w1[i * H1_DIM..], &h1, H1_DIM)
                };
                h2[i] = gelu(self.b1[i] + s0);
                h2[i + 1] = gelu(self.b1[i + 1] + s1);
                h2[i + 2] = gelu(self.b1[i + 2] + s2);
                h2[i + 3] = gelu(self.b1[i + 3] + s3);
            }

            // Layer 2: [1, 128] * [128] + b2.
            // SAFETY: `w2.len() >= H2_DIM`, `h2.len() == H2_DIM`, and `H2_DIM` is a multiple of 16.
            let dot = unsafe { dot1_avx2_fma(&self.w2, &h2, H2_DIM) };
            out.push(self.b2 + dot);
        }
        out
    }

    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "neon")]
    unsafe fn forward_neon(&self, features: &[f32], rows: usize) -> Vec<f32> {
        let mut x_pad = [0.0f32; IN_DIM_PAD];
        let mut h1 = [0.0f32; H1_DIM];
        let mut h2 = [0.0f32; H2_DIM];
        let mut out = Vec::with_capacity(rows);

        assert!(self.w0.len() >= H1_DIM * IN_DIM_PAD && self.b0.len() >= H1_DIM);
        assert!(self.w1.len() >= H2_DIM * H1_DIM && self.b1.len() >= H2_DIM);
        assert!(self.w2.len() >= H2_DIM);

        for r in 0..rows {
            x_pad[..IN_DIM].copy_from_slice(&features[r * IN_DIM..(r + 1) * IN_DIM]);

            for i in (0..H1_DIM).step_by(4) {
                // SAFETY: `i + 3 < H1_DIM`, `w0.len() >= H1_DIM * IN_DIM_PAD`, `x_pad.len() == IN_DIM_PAD`,
                // and `IN_DIM_PAD` is a multiple of 8.
                let [s0, s1, s2, s3] = unsafe {
                    gemv4_neon(&self.w0[i * IN_DIM_PAD..], &x_pad, IN_DIM_PAD)
                };
                h1[i] = gelu(self.b0[i] + s0);
                h1[i + 1] = gelu(self.b0[i + 1] + s1);
                h1[i + 2] = gelu(self.b0[i + 2] + s2);
                h1[i + 3] = gelu(self.b0[i + 3] + s3);
            }

            for i in (0..H2_DIM).step_by(4) {
                // SAFETY: `i + 3 < H2_DIM`, `w1.len() >= H2_DIM * H1_DIM`, `h1.len() == H1_DIM`,
                // and `H1_DIM` is a multiple of 8.
                let [s0, s1, s2, s3] = unsafe { gemv4_neon(&self.w1[i * H1_DIM..], &h1, H1_DIM) };
                h2[i] = gelu(self.b1[i] + s0);
                h2[i + 1] = gelu(self.b1[i + 1] + s1);
                h2[i + 2] = gelu(self.b1[i + 2] + s2);
                h2[i + 3] = gelu(self.b1[i + 3] + s3);
            }

            // SAFETY: `w2.len() >= H2_DIM`, `h2.len() == H2_DIM`, and `H2_DIM` is a multiple of 8.
            let dot = unsafe { dot1_neon(&self.w2, &h2, H2_DIM) };
            out.push(self.b2 + dot);
        }
        out
    }
}

/// 4-way unrolled scalar dot product for slices whose length is a multiple of 4.
#[inline]
fn dot_unrolled4(a: &[f32], b: &[f32]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    for (ca, cb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        s0 += ca[0] * cb[0];
        s1 += ca[1] * cb[1];
        s2 += ca[2] * cb[2];
        s3 += ca[3] * cb[3];
    }
    (s0 + s1) + (s2 + s3)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
fn hsum256_ps(v: std::arch::x86_64::__m256) -> f32 {
    use std::arch::x86_64::*;
    let hi = _mm256_extractf128_ps::<1>(v);
    let lo = _mm256_castps256_ps128(v);
    let sum128 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(sum128);
    let sums = _mm_add_ps(sum128, shuf);
    let shuf2 = _mm_movehl_ps(shuf, sums);
    _mm_cvtss_f32(_mm_add_ss(sums, shuf2))
}

/// Compute 4 consecutive dot products sharing `x` (`dim` must be a multiple of 16,
/// `w.len() >= 4 * dim`, `x.len() >= dim`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn gemv4_avx2_fma(w: &[f32], x: &[f32], dim: usize) -> [f32; 4] {
    use std::arch::x86_64::*;
    debug_assert!(dim % 16 == 0 && w.len() >= 4 * dim && x.len() >= dim);

    // SAFETY: Caller guarantees AVX2+FMA, `dim % 16 == 0`, `w.len() >= 4 * dim`, and `x.len() >= dim`.
    // Every unaligned load reads 8 `f32` values strictly within `[0..dim)` of its row.
    unsafe {
        let xp = x.as_ptr();
        let w0 = w.as_ptr();
        let w1 = w0.add(dim);
        let w2 = w1.add(dim);
        let w3 = w2.add(dim);

        let mut a0 = _mm256_setzero_ps();
        let mut a1 = _mm256_setzero_ps();
        let mut a2 = _mm256_setzero_ps();
        let mut a3 = _mm256_setzero_ps();
        let mut b0 = _mm256_setzero_ps();
        let mut b1 = _mm256_setzero_ps();
        let mut b2 = _mm256_setzero_ps();
        let mut b3 = _mm256_setzero_ps();

        let mut j = 0usize;
        while j < dim {
            let xv0 = _mm256_loadu_ps(xp.add(j));
            let xv1 = _mm256_loadu_ps(xp.add(j + 8));

            a0 = _mm256_fmadd_ps(_mm256_loadu_ps(w0.add(j)), xv0, a0);
            a1 = _mm256_fmadd_ps(_mm256_loadu_ps(w1.add(j)), xv0, a1);
            a2 = _mm256_fmadd_ps(_mm256_loadu_ps(w2.add(j)), xv0, a2);
            a3 = _mm256_fmadd_ps(_mm256_loadu_ps(w3.add(j)), xv0, a3);

            b0 = _mm256_fmadd_ps(_mm256_loadu_ps(w0.add(j + 8)), xv1, b0);
            b1 = _mm256_fmadd_ps(_mm256_loadu_ps(w1.add(j + 8)), xv1, b1);
            b2 = _mm256_fmadd_ps(_mm256_loadu_ps(w2.add(j + 8)), xv1, b2);
            b3 = _mm256_fmadd_ps(_mm256_loadu_ps(w3.add(j + 8)), xv1, b3);

            j += 16;
        }

        [
            hsum256_ps(_mm256_add_ps(a0, b0)),
            hsum256_ps(_mm256_add_ps(a1, b1)),
            hsum256_ps(_mm256_add_ps(a2, b2)),
            hsum256_ps(_mm256_add_ps(a3, b3)),
        ]
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn dot1_avx2_fma(w: &[f32], x: &[f32], dim: usize) -> f32 {
    use std::arch::x86_64::*;
    debug_assert!(dim % 16 == 0 && w.len() >= dim && x.len() >= dim);

    // SAFETY: Caller guarantees AVX2+FMA, `dim % 16 == 0`, `w.len() >= dim`, and `x.len() >= dim`.
    unsafe {
        let wp = w.as_ptr();
        let xp = x.as_ptr();
        let mut a = _mm256_setzero_ps();
        let mut b = _mm256_setzero_ps();
        let mut j = 0usize;
        while j < dim {
            a = _mm256_fmadd_ps(_mm256_loadu_ps(wp.add(j)), _mm256_loadu_ps(xp.add(j)), a);
            b = _mm256_fmadd_ps(
                _mm256_loadu_ps(wp.add(j + 8)),
                _mm256_loadu_ps(xp.add(j + 8)),
                b,
            );
            j += 16;
        }
        hsum256_ps(_mm256_add_ps(a, b))
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn gemv4_neon(w: &[f32], x: &[f32], dim: usize) -> [f32; 4] {
    use std::arch::aarch64::*;
    debug_assert!(dim % 8 == 0 && w.len() >= 4 * dim && x.len() >= dim);

    // SAFETY: NEON is mandatory on `aarch64`, and caller guarantees `dim % 8 == 0`,
    // `w.len() >= 4 * dim`, and `x.len() >= dim`.
    unsafe {
        let xp = x.as_ptr();
        let w0 = w.as_ptr();
        let w1 = w0.add(dim);
        let w2 = w1.add(dim);
        let w3 = w2.add(dim);

        let mut a0 = vdupq_n_f32(0.0);
        let mut a1 = vdupq_n_f32(0.0);
        let mut a2 = vdupq_n_f32(0.0);
        let mut a3 = vdupq_n_f32(0.0);
        let mut b0 = vdupq_n_f32(0.0);
        let mut b1 = vdupq_n_f32(0.0);
        let mut b2 = vdupq_n_f32(0.0);
        let mut b3 = vdupq_n_f32(0.0);

        let mut j = 0usize;
        while j < dim {
            let xv0 = vld1q_f32(xp.add(j));
            let xv1 = vld1q_f32(xp.add(j + 4));

            a0 = vfmaq_f32(a0, vld1q_f32(w0.add(j)), xv0);
            a1 = vfmaq_f32(a1, vld1q_f32(w1.add(j)), xv0);
            a2 = vfmaq_f32(a2, vld1q_f32(w2.add(j)), xv0);
            a3 = vfmaq_f32(a3, vld1q_f32(w3.add(j)), xv0);

            b0 = vfmaq_f32(b0, vld1q_f32(w0.add(j + 4)), xv1);
            b1 = vfmaq_f32(b1, vld1q_f32(w1.add(j + 4)), xv1);
            b2 = vfmaq_f32(b2, vld1q_f32(w2.add(j + 4)), xv1);
            b3 = vfmaq_f32(b3, vld1q_f32(w3.add(j + 4)), xv1);

            j += 8;
        }

        [
            vaddvq_f32(vaddq_f32(a0, b0)),
            vaddvq_f32(vaddq_f32(a1, b1)),
            vaddvq_f32(vaddq_f32(a2, b2)),
            vaddvq_f32(vaddq_f32(a3, b3)),
        ]
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn dot1_neon(w: &[f32], x: &[f32], dim: usize) -> f32 {
    use std::arch::aarch64::*;
    debug_assert!(dim % 8 == 0 && w.len() >= dim && x.len() >= dim);

    // SAFETY: NEON is mandatory on `aarch64`, and caller guarantees `dim % 8 == 0`,
    // `w.len() >= dim`, and `x.len() >= dim`.
    unsafe {
        let wp = w.as_ptr();
        let xp = x.as_ptr();
        let mut a = vdupq_n_f32(0.0);
        let mut b = vdupq_n_f32(0.0);
        let mut j = 0usize;
        while j < dim {
            a = vfmaq_f32(a, vld1q_f32(wp.add(j)), vld1q_f32(xp.add(j)));
            b = vfmaq_f32(b, vld1q_f32(wp.add(j + 4)), vld1q_f32(xp.add(j + 4)));
            j += 8;
        }
        vaddvq_f32(vaddq_f32(a, b))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_mlp() -> (RepairMlp, Vec<f32>) {
        let mut w0_raw = Vec::with_capacity(H1_DIM * IN_DIM);
        for i in 0..(H1_DIM * IN_DIM) {
            w0_raw.push((((i * 37 + 13) % 97) as f32 - 48.0) * 0.002);
        }
        let mut w0 = vec![0.0f32; H1_DIM * IN_DIM_PAD];
        for i in 0..H1_DIM {
            w0[i * IN_DIM_PAD..i * IN_DIM_PAD + IN_DIM]
                .copy_from_slice(&w0_raw[i * IN_DIM..(i + 1) * IN_DIM]);
        }
        let b0: Vec<f32> = (0..H1_DIM).map(|i| ((i % 19) as f32 - 9.0) * 0.01).collect();
        let w1: Vec<f32> = (0..(H2_DIM * H1_DIM))
            .map(|i| (((i * 29 + 7) % 89) as f32 - 44.0) * 0.002)
            .collect();
        let b1: Vec<f32> = (0..H2_DIM).map(|i| ((i % 13) as f32 - 6.0) * 0.01).collect();
        let w2: Vec<f32> = (0..H2_DIM)
            .map(|i| (((i * 17 + 3) % 53) as f32 - 26.0) * 0.005)
            .collect();
        let mlp = RepairMlp {
            w0,
            b0,
            w1,
            b1,
            w2,
            b2: 0.125,
        };
        (mlp, w0_raw)
    }

    fn naive_forward(mlp: &RepairMlp, w0_raw: &[f32], features: &[f32], rows: usize) -> Vec<f32> {
        let mut h1 = [0.0f32; H1_DIM];
        let mut h2 = [0.0f32; H2_DIM];
        let mut out = Vec::with_capacity(rows);
        for r in 0..rows {
            let x = &features[r * IN_DIM..(r + 1) * IN_DIM];
            for i in 0..H1_DIM {
                let w_row = &w0_raw[i * IN_DIM..(i + 1) * IN_DIM];
                let mut acc = mlp.b0[i];
                for j in 0..IN_DIM {
                    acc += w_row[j] * x[j];
                }
                h1[i] = gelu(acc);
            }
            for i in 0..H2_DIM {
                let w_row = &mlp.w1[i * H1_DIM..(i + 1) * H1_DIM];
                let mut acc = mlp.b1[i];
                for j in 0..H1_DIM {
                    acc += w_row[j] * h1[j];
                }
                h2[i] = gelu(acc);
            }
            let mut logit = mlp.b2;
            for j in 0..H2_DIM {
                logit += mlp.w2[j] * h2[j];
            }
            out.push(logit);
        }
        out
    }

    #[test]
    fn simd_and_scalar_forward_match_naive_reference() {
        let (mlp, w0_raw) = synthetic_mlp();
        // Under Miri, 3 rows (0, 1, 2) exercise every SIMD + scalar pointer path and boundary
        // without spending 20+ minutes interpreting 27M f32 MIR ops across 40 rows.
        #[cfg(miri)]
        const ROW_COUNTS: &[usize] = &[0, 1, 2];
        #[cfg(not(miri))]
        const ROW_COUNTS: &[usize] = &[0, 1, 7, 32];
        for &rows in ROW_COUNTS {
            let features: Vec<f32> = (0..(rows * IN_DIM))
                .map(|i| (((i * 41 + 5) % 101) as f32 - 50.0) / 25.0)
                .collect();
            let expected = naive_forward(&mlp, &w0_raw, &features, rows);
            let scalar = mlp.forward_scalar(&features, rows);
            let dispatched = mlp.forward(&features, rows).expect("dispatched forward");

            assert_eq!(scalar.len(), rows);
            assert_eq!(dispatched.len(), rows);
            for (r, ((&e, &s), &d)) in expected
                .iter()
                .zip(scalar.iter())
                .zip(dispatched.iter())
                .enumerate()
            {
                assert!(
                    (e - s).abs() < 1e-5,
                    "scalar mismatch at row {r} (rows={rows}): got {s}, expected {e}"
                );
                assert!(
                    (e - d).abs() < 1e-5,
                    "dispatched SIMD mismatch at row {r} (rows={rows}): got {d}, expected {e}"
                );
            }
        }
    }
}
