//! Exact pure-Rust CPU ModernBERT evaluator with runtime-detected AVX2+FMA / NEON SIMD
//! and persistent work-stealing parallelism (`rayon` on native; single-threaded on `wasm32`).
//!
//! Serves both as the automatic fallback on machines without a hardware `wgpu` compute
//! adapter (e.g. headless CI or older drivers) and as the numerical ground-truth oracle for GPU tests.

#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;

use crate::config::ModernBertConfig;
use crate::safetensors::SafeTensorsStore;
use crate::{EmbedResult, normalize_l2_256};

/// Minimum multiply-add work before fanning out across rayon worker threads.
const PARALLEL_GEMM_MIN_OPS: usize = 262_144;

/// K-panel width keeping 3 A-panel rows + 4 B-panel rows (~14 KB) resident in L1 cache.
const GEMM_K_BLOCK: usize = 512;

#[inline]
fn cpu_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 16))
        .unwrap_or(1)
}

/// Loaded transformer weights (everything except the on-disk token embedding table).
pub struct ModernBertWeights {
    pub emb_norm: Vec<f32>,
    pub layers: Vec<LayerWeights>,
    pub final_norm: Vec<f32>,
}

pub struct LayerWeights {
    /// `None` for layer 0 (ModernBERT uses `embeddings.norm` directly before layer 0).
    pub attn_norm: Option<Vec<f32>>,
    pub attn_wqkv: Vec<f32>,
    pub attn_wo: Vec<f32>,
    pub mlp_norm: Vec<f32>,
    pub mlp_wi: Vec<f32>,
    pub mlp_wo: Vec<f32>,
}

impl ModernBertWeights {
    pub fn load(store: &SafeTensorsStore, cfg: &ModernBertConfig) -> EmbedResult<Self> {
        let h = cfg.hidden_size;
        let inter = cfg.intermediate_size;

        let emb_norm = store.read_tensor_f32("embeddings.norm.weight", &[h])?;
        let final_norm = store.read_tensor_f32("final_norm.weight", &[h])?;
        let mut layers = Vec::with_capacity(cfg.num_hidden_layers);
        for l in 0..cfg.num_hidden_layers {
            let attn_norm_name = format!("layers.{l}.attn_norm.weight");
            let attn_norm = if store.contains(&attn_norm_name) {
                Some(store.read_tensor_f32(&attn_norm_name, &[h])?)
            } else {
                None
            };
            let attn_wqkv =
                store.read_tensor_f32(&format!("layers.{l}.attn.Wqkv.weight"), &[3 * h, h])?;
            let attn_wo = store.read_tensor_f32(&format!("layers.{l}.attn.Wo.weight"), &[h, h])?;
            let mlp_norm = store.read_tensor_f32(&format!("layers.{l}.mlp_norm.weight"), &[h])?;
            let mlp_wi =
                store.read_tensor_f32(&format!("layers.{l}.mlp.Wi.weight"), &[2 * inter, h])?;
            let mlp_wo =
                store.read_tensor_f32(&format!("layers.{l}.mlp.Wo.weight"), &[h, inter])?;
            layers.push(LayerWeights {
                attn_norm,
                attn_wqkv,
                attn_wo,
                mlp_norm,
                mlp_wi,
                mlp_wo,
            });
        }
        Ok(Self {
            emb_norm,
            layers,
            final_norm,
        })
    }
}

/// Pure-Rust multi-threaded CPU ModernBERT engine.
pub struct CpuModernBertEngine {
    cfg: ModernBertConfig,
    weights: ModernBertWeights,
    threads: usize,
}

impl CpuModernBertEngine {
    pub fn new(cfg: ModernBertConfig, weights: ModernBertWeights) -> Self {
        Self {
            cfg,
            weights,
            threads: cpu_thread_count(),
        }
    }

    /// Run ModernBERT forward pass over `[batch * seq_len, hidden_size]` token embeddings
    /// and `[batch * seq_len]` binary masks, returning L2-normalized Matryoshka-256 vectors.
    pub fn forward_pooled_256(
        &self,
        token_embeds: &[f32],
        mask: &[u32],
        batch: usize,
        seq_len: usize,
        out_dims: usize,
    ) -> Vec<[f32; crate::BEKKO_EMBED_DIM]> {
        let h = self.cfg.hidden_size;
        let inter = self.cfg.intermediate_size;
        let num_heads = self.cfg.num_attention_heads;
        let head_dim = self.cfg.head_dim();
        let total_tokens = batch * seq_len;

        let mut hidden = vec![0.0f32; total_tokens * h];
        layer_norm_rows(
            token_embeds,
            &self.weights.emb_norm,
            &mut hidden,
            total_tokens,
            h,
            self.cfg.norm_eps,
            self.threads,
        );

        let mut normed = vec![0.0f32; total_tokens * h];
        let mut qkv = vec![0.0f32; total_tokens * 3 * h];
        let mut attn_out = vec![0.0f32; total_tokens * h];
        let mut wi_out = vec![0.0f32; total_tokens * 2 * inter];
        let mut geglu_out = vec![0.0f32; total_tokens * inter];
        let mut gemm_scratch = Vec::new();

        for (layer_idx, layer) in self.weights.layers.iter().enumerate() {
            let attn_in = if let Some(ref w) = layer.attn_norm {
                layer_norm_rows(
                    &hidden,
                    w,
                    &mut normed,
                    total_tokens,
                    h,
                    self.cfg.norm_eps,
                    self.threads,
                );
                normed.as_slice()
            } else {
                hidden.as_slice()
            };

            gemm_nt_with_scratch(
                attn_in,
                &layer.attn_wqkv,
                &mut qkv,
                total_tokens,
                3 * h,
                h,
                false,
                self.threads,
                &mut gemm_scratch,
            );

            let theta = self.cfg.layer_rope_theta(layer_idx);
            apply_rope_qkv_inplace(&mut qkv, total_tokens, seq_len, num_heads, head_dim, theta);

            let is_global = self.cfg.is_global_layer(layer_idx);
            let half_window = self.cfg.half_window();
            multi_head_attention(
                &qkv,
                mask,
                &mut attn_out,
                batch,
                seq_len,
                num_heads,
                head_dim,
                is_global,
                half_window,
                self.threads,
            );

            gemm_nt_with_scratch(
                &attn_out,
                &layer.attn_wo,
                &mut hidden,
                total_tokens,
                h,
                h,
                true,
                self.threads,
                &mut gemm_scratch,
            );

            layer_norm_rows(
                &hidden,
                &layer.mlp_norm,
                &mut normed,
                total_tokens,
                h,
                self.cfg.norm_eps,
                self.threads,
            );
            gemm_nt_with_scratch(
                &normed,
                &layer.mlp_wi,
                &mut wi_out,
                total_tokens,
                2 * inter,
                h,
                false,
                self.threads,
                &mut gemm_scratch,
            );
            apply_geglu(&wi_out, &mut geglu_out, total_tokens, inter, self.threads);
            gemm_nt_with_scratch(
                &geglu_out,
                &layer.mlp_wo,
                &mut hidden,
                total_tokens,
                h,
                inter,
                true,
                self.threads,
                &mut gemm_scratch,
            );
        }

        layer_norm_rows(
            &hidden,
            &self.weights.final_norm,
            &mut normed,
            total_tokens,
            h,
            self.cfg.norm_eps,
            self.threads,
        );

        let trunc = out_dims.min(h).min(crate::BEKKO_EMBED_DIM);
        let mut results = Vec::with_capacity(batch);
        for b in 0..batch {
            let mut sums = [0.0f64; crate::BEKKO_EMBED_DIM];
            let mut count = 0u64;
            for s in 0..seq_len {
                let tok = b * seq_len + s;
                if mask[tok] == 0 {
                    continue;
                }
                let row = &normed[tok * h..tok * h + trunc];
                for (dst, &val) in sums[..trunc].iter_mut().zip(row.iter()) {
                    *dst += f64::from(val);
                }
                count += 1;
            }
            let mut pooled = [0.0f32; crate::BEKKO_EMBED_DIM];
            if count > 0 {
                let inv = 1.0 / (count as f64);
                for d in 0..trunc {
                    pooled[d] = (sums[d] * inv) as f32;
                }
            }
            results.push(normalize_l2_256(&pooled[..trunc]));
        }
        results
    }
}

fn layer_norm_chunk(input: &[f32], weight: &[f32], output: &mut [f32], hidden: usize, eps: f32) {
    let inv_h = 1.0 / (hidden as f64);
    for (row, out_row) in input
        .chunks_exact(hidden)
        .zip(output.chunks_exact_mut(hidden))
    {
        let mean = row.iter().map(|&v| f64::from(v)).sum::<f64>() * inv_h;
        let var = row
            .iter()
            .map(|&v| {
                let d = f64::from(v) - mean;
                d * d
            })
            .sum::<f64>()
            * inv_h;
        let inv_std = (1.0 / (var + f64::from(eps)).sqrt()) as f32;
        let mean_f32 = mean as f32;
        for ((dst, &x), &w) in out_row.iter_mut().zip(row.iter()).zip(weight.iter()) {
            *dst = (x - mean_f32) * inv_std * w;
        }
    }
}

fn layer_norm_rows(
    input: &[f32],
    weight: &[f32],
    output: &mut [f32],
    rows: usize,
    hidden: usize,
    eps: f32,
    threads: usize,
) {
    #[cfg(not(target_arch = "wasm32"))]
    if threads > 1 && rows >= 64 {
        let rows_per_chunk = rows.div_ceil(threads).max(16);
        let elems_per_chunk = rows_per_chunk * hidden;
        input
            .par_chunks(elems_per_chunk)
            .zip(output.par_chunks_mut(elems_per_chunk))
            .for_each(|(in_chunk, out_chunk)| {
                layer_norm_chunk(in_chunk, weight, out_chunk, hidden, eps);
            });
        return;
    }
    let _ = (rows, threads);
    layer_norm_chunk(input, weight, output, hidden, eps);
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx2_fma() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| {
        std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma")
    })
}

/// Runtime-detected AVX2+FMA 3x4 / 1x4 register-blocked GEMM kernel (`out[m, n] = a[m, k] @ b[n, k]^T`).
///
/// The 3x4 inner loop keeps 12 `__m256` accumulators + 3 `a` vectors + 1 `b` vector = 16 YMM
/// registers live with zero spills, cutting weight reads by 3x and activation reads by 4x.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[allow(unsafe_code)]
unsafe fn gemm_nt_rows_avx2_fma(
    a: &[f32],
    b: &[f32],
    out: &mut [f32],
    n: usize,
    k: usize,
    add_residual: bool,
) {
    use core::arch::x86_64::{
        __m256, _mm_add_ps, _mm_add_ss, _mm_cvtss_f32, _mm_movehl_ps, _mm_shuffle_ps,
        _mm256_castps256_ps128, _mm256_extractf128_ps, _mm256_fmadd_ps, _mm256_loadu_ps,
        _mm256_setzero_ps,
    };

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn hsum256(v: __m256) -> f32 {
        let hi = _mm256_extractf128_ps::<1>(v);
        let lo = _mm256_castps256_ps128(v);
        let sum4 = _mm_add_ps(lo, hi);
        let sum2 = _mm_add_ps(sum4, _mm_movehl_ps(sum4, sum4));
        let sum1 = _mm_add_ss(sum2, _mm_shuffle_ps::<0x55>(sum2, sum2));
        _mm_cvtss_f32(sum1)
    }

    if k == 0 || n == 0 || a.is_empty() {
        return;
    }
    assert!(a.len().is_multiple_of(k));
    let m = a.len() / k;
    assert!(b.len() >= n.checked_mul(k).expect("b dims overflow"));
    assert!(out.len() >= m.checked_mul(n).expect("out dims overflow"));

    let n4 = (n / 4) * 4;
    let a_ptr = a.as_ptr();
    let b_ptr = b.as_ptr();

    // SAFETY: The assertions above guarantee `a` has `m * k` initialized `f32`s and `b` has at
    // least `n * k` initialized `f32`s. For every `row < m`, `col < n`, and `p` in `k0..k1_8`
    // (step 8, `k1_8 <= k1 <= k`), every 8-element unaligned load reads strictly inside
    // `[0..m*k)` or `[0..n*k)`. Enclosing function is only invoked after `has_avx2_fma()`
    // confirms AVX2 + FMA support.
    unsafe {
        let mut row = 0usize;
        while row + 3 <= m {
            let ra0 = row * k;
            let ra1 = (row + 1) * k;
            let ra2 = (row + 2) * k;
            let o0 = row * n;
            let o1 = (row + 1) * n;
            let o2 = (row + 2) * n;

            let mut k0 = 0usize;
            while k0 < k {
                let k1 = (k0 + GEMM_K_BLOCK).min(k);
                let k1_8 = k0 + ((k1 - k0) / 8) * 8;
                let accum_res = add_residual || k0 > 0;

                let mut col = 0usize;
                while col < n4 {
                    let rb0 = col * k;
                    let rb1 = (col + 1) * k;
                    let rb2 = (col + 2) * k;
                    let rb3 = (col + 3) * k;

                    let mut c00 = _mm256_setzero_ps();
                    let mut c01 = _mm256_setzero_ps();
                    let mut c02 = _mm256_setzero_ps();
                    let mut c03 = _mm256_setzero_ps();
                    let mut c10 = _mm256_setzero_ps();
                    let mut c11 = _mm256_setzero_ps();
                    let mut c12 = _mm256_setzero_ps();
                    let mut c13 = _mm256_setzero_ps();
                    let mut c20 = _mm256_setzero_ps();
                    let mut c21 = _mm256_setzero_ps();
                    let mut c22 = _mm256_setzero_ps();
                    let mut c23 = _mm256_setzero_ps();

                    let mut p = k0;
                    while p < k1_8 {
                        let va0 = _mm256_loadu_ps(a_ptr.add(ra0 + p));
                        let va1 = _mm256_loadu_ps(a_ptr.add(ra1 + p));
                        let va2 = _mm256_loadu_ps(a_ptr.add(ra2 + p));

                        let vb0 = _mm256_loadu_ps(b_ptr.add(rb0 + p));
                        c00 = _mm256_fmadd_ps(va0, vb0, c00);
                        c10 = _mm256_fmadd_ps(va1, vb0, c10);
                        c20 = _mm256_fmadd_ps(va2, vb0, c20);

                        let vb1 = _mm256_loadu_ps(b_ptr.add(rb1 + p));
                        c01 = _mm256_fmadd_ps(va0, vb1, c01);
                        c11 = _mm256_fmadd_ps(va1, vb1, c11);
                        c21 = _mm256_fmadd_ps(va2, vb1, c21);

                        let vb2 = _mm256_loadu_ps(b_ptr.add(rb2 + p));
                        c02 = _mm256_fmadd_ps(va0, vb2, c02);
                        c12 = _mm256_fmadd_ps(va1, vb2, c12);
                        c22 = _mm256_fmadd_ps(va2, vb2, c22);

                        let vb3 = _mm256_loadu_ps(b_ptr.add(rb3 + p));
                        c03 = _mm256_fmadd_ps(va0, vb3, c03);
                        c13 = _mm256_fmadd_ps(va1, vb3, c13);
                        c23 = _mm256_fmadd_ps(va2, vb3, c23);

                        p += 8;
                    }

                    let mut s00 = hsum256(c00);
                    let mut s01 = hsum256(c01);
                    let mut s02 = hsum256(c02);
                    let mut s03 = hsum256(c03);
                    let mut s10 = hsum256(c10);
                    let mut s11 = hsum256(c11);
                    let mut s12 = hsum256(c12);
                    let mut s13 = hsum256(c13);
                    let mut s20 = hsum256(c20);
                    let mut s21 = hsum256(c21);
                    let mut s22 = hsum256(c22);
                    let mut s23 = hsum256(c23);

                    while p < k1 {
                        let x0 = a[ra0 + p];
                        let x1 = a[ra1 + p];
                        let x2 = a[ra2 + p];
                        let y0 = b[rb0 + p];
                        let y1 = b[rb1 + p];
                        let y2 = b[rb2 + p];
                        let y3 = b[rb3 + p];
                        s00 += x0 * y0;
                        s01 += x0 * y1;
                        s02 += x0 * y2;
                        s03 += x0 * y3;
                        s10 += x1 * y0;
                        s11 += x1 * y1;
                        s12 += x1 * y2;
                        s13 += x1 * y3;
                        s20 += x2 * y0;
                        s21 += x2 * y1;
                        s22 += x2 * y2;
                        s23 += x2 * y3;
                        p += 1;
                    }

                    if accum_res {
                        out[o0 + col] += s00;
                        out[o0 + col + 1] += s01;
                        out[o0 + col + 2] += s02;
                        out[o0 + col + 3] += s03;
                        out[o1 + col] += s10;
                        out[o1 + col + 1] += s11;
                        out[o1 + col + 2] += s12;
                        out[o1 + col + 3] += s13;
                        out[o2 + col] += s20;
                        out[o2 + col + 1] += s21;
                        out[o2 + col + 2] += s22;
                        out[o2 + col + 3] += s23;
                    } else {
                        out[o0 + col] = s00;
                        out[o0 + col + 1] = s01;
                        out[o0 + col + 2] = s02;
                        out[o0 + col + 3] = s03;
                        out[o1 + col] = s10;
                        out[o1 + col + 1] = s11;
                        out[o1 + col + 2] = s12;
                        out[o1 + col + 3] = s13;
                        out[o2 + col] = s20;
                        out[o2 + col + 1] = s21;
                        out[o2 + col + 2] = s22;
                        out[o2 + col + 3] = s23;
                    }
                    col += 4;
                }

                while col < n {
                    let rb = col * k;
                    let mut c0 = _mm256_setzero_ps();
                    let mut c1 = _mm256_setzero_ps();
                    let mut c2 = _mm256_setzero_ps();
                    let mut p = k0;
                    while p < k1_8 {
                        let vb = _mm256_loadu_ps(b_ptr.add(rb + p));
                        c0 = _mm256_fmadd_ps(_mm256_loadu_ps(a_ptr.add(ra0 + p)), vb, c0);
                        c1 = _mm256_fmadd_ps(_mm256_loadu_ps(a_ptr.add(ra1 + p)), vb, c1);
                        c2 = _mm256_fmadd_ps(_mm256_loadu_ps(a_ptr.add(ra2 + p)), vb, c2);
                        p += 8;
                    }
                    let mut s0 = hsum256(c0);
                    let mut s1 = hsum256(c1);
                    let mut s2 = hsum256(c2);
                    while p < k1 {
                        let yb = b[rb + p];
                        s0 += a[ra0 + p] * yb;
                        s1 += a[ra1 + p] * yb;
                        s2 += a[ra2 + p] * yb;
                        p += 1;
                    }
                    if accum_res {
                        out[o0 + col] += s0;
                        out[o1 + col] += s1;
                        out[o2 + col] += s2;
                    } else {
                        out[o0 + col] = s0;
                        out[o1 + col] = s1;
                        out[o2 + col] = s2;
                    }
                    col += 1;
                }

                k0 = k1;
            }
            row += 3;
        }

        while row < m {
            let ra = row * k;
            let ro = row * n;
            let mut k0 = 0usize;
            while k0 < k {
                let k1 = (k0 + GEMM_K_BLOCK).min(k);
                let k1_8 = k0 + ((k1 - k0) / 8) * 8;
                let accum_res = add_residual || k0 > 0;

                let mut col = 0usize;
                while col < n4 {
                    let rb0 = col * k;
                    let rb1 = (col + 1) * k;
                    let rb2 = (col + 2) * k;
                    let rb3 = (col + 3) * k;
                    let mut c0 = _mm256_setzero_ps();
                    let mut c1 = _mm256_setzero_ps();
                    let mut c2 = _mm256_setzero_ps();
                    let mut c3 = _mm256_setzero_ps();
                    let mut p = k0;
                    while p < k1_8 {
                        let va = _mm256_loadu_ps(a_ptr.add(ra + p));
                        c0 = _mm256_fmadd_ps(va, _mm256_loadu_ps(b_ptr.add(rb0 + p)), c0);
                        c1 = _mm256_fmadd_ps(va, _mm256_loadu_ps(b_ptr.add(rb1 + p)), c1);
                        c2 = _mm256_fmadd_ps(va, _mm256_loadu_ps(b_ptr.add(rb2 + p)), c2);
                        c3 = _mm256_fmadd_ps(va, _mm256_loadu_ps(b_ptr.add(rb3 + p)), c3);
                        p += 8;
                    }
                    let mut s0 = hsum256(c0);
                    let mut s1 = hsum256(c1);
                    let mut s2 = hsum256(c2);
                    let mut s3 = hsum256(c3);
                    while p < k1 {
                        let xa = a[ra + p];
                        s0 += xa * b[rb0 + p];
                        s1 += xa * b[rb1 + p];
                        s2 += xa * b[rb2 + p];
                        s3 += xa * b[rb3 + p];
                        p += 1;
                    }
                    if accum_res {
                        out[ro + col] += s0;
                        out[ro + col + 1] += s1;
                        out[ro + col + 2] += s2;
                        out[ro + col + 3] += s3;
                    } else {
                        out[ro + col] = s0;
                        out[ro + col + 1] = s1;
                        out[ro + col + 2] = s2;
                        out[ro + col + 3] = s3;
                    }
                    col += 4;
                }
                while col < n {
                    let rb = col * k;
                    let mut c = _mm256_setzero_ps();
                    let mut p = k0;
                    while p < k1_8 {
                        c = _mm256_fmadd_ps(
                            _mm256_loadu_ps(a_ptr.add(ra + p)),
                            _mm256_loadu_ps(b_ptr.add(rb + p)),
                            c,
                        );
                        p += 8;
                    }
                    let mut s = hsum256(c);
                    while p < k1 {
                        s += a[ra + p] * b[rb + p];
                        p += 1;
                    }
                    if accum_res {
                        out[ro + col] += s;
                    } else {
                        out[ro + col] = s;
                    }
                    col += 1;
                }
                k0 = k1;
            }
            row += 1;
        }
    }
}

/// ARM64 NEON 3x4 / 1x4 register-blocked GEMM kernel (`out[m, n] = a[m, k] @ b[n, k]^T`).
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
unsafe fn gemm_nt_rows_neon(
    a: &[f32],
    b: &[f32],
    out: &mut [f32],
    n: usize,
    k: usize,
    add_residual: bool,
) {
    use core::arch::aarch64::{vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32};

    if k == 0 || n == 0 || a.is_empty() {
        return;
    }
    assert!(a.len().is_multiple_of(k));
    let m = a.len() / k;
    assert!(b.len() >= n.checked_mul(k).expect("b dims overflow"));
    assert!(out.len() >= m.checked_mul(n).expect("out dims overflow"));

    let n4 = (n / 4) * 4;
    let a_ptr = a.as_ptr();
    let b_ptr = b.as_ptr();

    // SAFETY: NEON is mandatory on aarch64; upfront assertions prove all 4-float loads in
    // `k0..k1_4` (`k1_4 <= k1 <= k`) stay strictly inside `[0..m*k)` or `[0..n*k)`.
    let mut row = 0usize;
    unsafe {
        while row + 3 <= m {
            let ra0 = row * k;
            let ra1 = (row + 1) * k;
            let ra2 = (row + 2) * k;
            let o0 = row * n;
            let o1 = (row + 1) * n;
            let o2 = (row + 2) * n;

            let mut k0 = 0usize;
            while k0 < k {
                let k1 = (k0 + GEMM_K_BLOCK).min(k);
                let k1_4 = k0 + ((k1 - k0) / 4) * 4;
                let accum_res = add_residual || k0 > 0;

                let mut col = 0usize;
                while col < n4 {
                    let rb0 = col * k;
                    let rb1 = (col + 1) * k;
                    let rb2 = (col + 2) * k;
                    let rb3 = (col + 3) * k;
                    let zero = vdupq_n_f32(0.0);
                    let (mut c00, mut c01, mut c02, mut c03) = (zero, zero, zero, zero);
                    let (mut c10, mut c11, mut c12, mut c13) = (zero, zero, zero, zero);
                    let (mut c20, mut c21, mut c22, mut c23) = (zero, zero, zero, zero);

                    let mut p = k0;
                    while p < k1_4 {
                        let va0 = vld1q_f32(a_ptr.add(ra0 + p));
                        let va1 = vld1q_f32(a_ptr.add(ra1 + p));
                        let va2 = vld1q_f32(a_ptr.add(ra2 + p));
                        let vb0 = vld1q_f32(b_ptr.add(rb0 + p));
                        let vb1 = vld1q_f32(b_ptr.add(rb1 + p));
                        let vb2 = vld1q_f32(b_ptr.add(rb2 + p));
                        let vb3 = vld1q_f32(b_ptr.add(rb3 + p));
                        c00 = vfmaq_f32(c00, va0, vb0);
                        c10 = vfmaq_f32(c10, va1, vb0);
                        c20 = vfmaq_f32(c20, va2, vb0);
                        c01 = vfmaq_f32(c01, va0, vb1);
                        c11 = vfmaq_f32(c11, va1, vb1);
                        c21 = vfmaq_f32(c21, va2, vb1);
                        c02 = vfmaq_f32(c02, va0, vb2);
                        c12 = vfmaq_f32(c12, va1, vb2);
                        c22 = vfmaq_f32(c22, va2, vb2);
                        c03 = vfmaq_f32(c03, va0, vb3);
                        c13 = vfmaq_f32(c13, va1, vb3);
                        c23 = vfmaq_f32(c23, va2, vb3);
                        p += 4;
                    }

                    let mut s00 = vaddvq_f32(c00);
                    let mut s01 = vaddvq_f32(c01);
                    let mut s02 = vaddvq_f32(c02);
                    let mut s03 = vaddvq_f32(c03);
                    let mut s10 = vaddvq_f32(c10);
                    let mut s11 = vaddvq_f32(c11);
                    let mut s12 = vaddvq_f32(c12);
                    let mut s13 = vaddvq_f32(c13);
                    let mut s20 = vaddvq_f32(c20);
                    let mut s21 = vaddvq_f32(c21);
                    let mut s22 = vaddvq_f32(c22);
                    let mut s23 = vaddvq_f32(c23);
                    while p < k1 {
                        let (x0, x1, x2) = (a[ra0 + p], a[ra1 + p], a[ra2 + p]);
                        let (y0, y1, y2, y3) = (b[rb0 + p], b[rb1 + p], b[rb2 + p], b[rb3 + p]);
                        s00 += x0 * y0;
                        s01 += x0 * y1;
                        s02 += x0 * y2;
                        s03 += x0 * y3;
                        s10 += x1 * y0;
                        s11 += x1 * y1;
                        s12 += x1 * y2;
                        s13 += x1 * y3;
                        s20 += x2 * y0;
                        s21 += x2 * y1;
                        s22 += x2 * y2;
                        s23 += x2 * y3;
                        p += 1;
                    }
                    if accum_res {
                        out[o0 + col] += s00;
                        out[o0 + col + 1] += s01;
                        out[o0 + col + 2] += s02;
                        out[o0 + col + 3] += s03;
                        out[o1 + col] += s10;
                        out[o1 + col + 1] += s11;
                        out[o1 + col + 2] += s12;
                        out[o1 + col + 3] += s13;
                        out[o2 + col] += s20;
                        out[o2 + col + 1] += s21;
                        out[o2 + col + 2] += s22;
                        out[o2 + col + 3] += s23;
                    } else {
                        out[o0 + col] = s00;
                        out[o0 + col + 1] = s01;
                        out[o0 + col + 2] = s02;
                        out[o0 + col + 3] = s03;
                        out[o1 + col] = s10;
                        out[o1 + col + 1] = s11;
                        out[o1 + col + 2] = s12;
                        out[o1 + col + 3] = s13;
                        out[o2 + col] = s20;
                        out[o2 + col + 1] = s21;
                        out[o2 + col + 2] = s22;
                        out[o2 + col + 3] = s23;
                    }
                    col += 4;
                }
                while col < n {
                    for (ra, ro) in [(ra0, o0), (ra1, o1), (ra2, o2)] {
                        let s = dot1_row(&a[ra + k0..ra + k1], &b[col * k + k0..col * k + k1]);
                        if accum_res {
                            out[ro + col] += s;
                        } else {
                            out[ro + col] = s;
                        }
                    }
                    col += 1;
                }
                k0 = k1;
            }
            row += 3;
        }
    }
    if row < m {
        gemm_nt_rows_scalar(&a[row * k..], b, &mut out[row * n..], n, k, add_residual);
    }
}

#[inline]
fn dot4_row(a_row: &[f32], b0: &[f32], b1: &[f32], b2: &[f32], b3: &[f32]) -> [f32; 4] {
    let mut s0 = [0.0f32; 4];
    let mut s1 = [0.0f32; 4];
    let mut s2 = [0.0f32; 4];
    let mut s3 = [0.0f32; 4];

    let (ca, ra) = a_row.as_chunks::<4>();
    let (cb0, rb0) = b0.as_chunks::<4>();
    let (cb1, rb1) = b1.as_chunks::<4>();
    let (cb2, rb2) = b2.as_chunks::<4>();
    let (cb3, rb3) = b3.as_chunks::<4>();

    for ((((a, x0), x1), x2), x3) in ca
        .iter()
        .zip(cb0.iter())
        .zip(cb1.iter())
        .zip(cb2.iter())
        .zip(cb3.iter())
    {
        for lane in 0..4 {
            let av = a[lane];
            s0[lane] += av * x0[lane];
            s1[lane] += av * x1[lane];
            s2[lane] += av * x2[lane];
            s3[lane] += av * x3[lane];
        }
    }

    let mut acc = [
        (s0[0] + s0[1]) + (s0[2] + s0[3]),
        (s1[0] + s1[1]) + (s1[2] + s1[3]),
        (s2[0] + s2[1]) + (s2[2] + s2[3]),
        (s3[0] + s3[1]) + (s3[2] + s3[3]),
    ];

    for ((((a, x0), x1), x2), x3) in ra
        .iter()
        .zip(rb0.iter())
        .zip(rb1.iter())
        .zip(rb2.iter())
        .zip(rb3.iter())
    {
        acc[0] += a * x0;
        acc[1] += a * x1;
        acc[2] += a * x2;
        acc[3] += a * x3;
    }
    acc
}

#[inline]
fn dot1_row(a_row: &[f32], b_row: &[f32]) -> f32 {
    let mut s = [0.0f32; 4];
    let (chunks_a, rem_a) = a_row.as_chunks::<4>();
    let (chunks_b, rem_b) = b_row.as_chunks::<4>();
    for (ca, cb) in chunks_a.iter().zip(chunks_b.iter()) {
        s[0] += ca[0] * cb[0];
        s[1] += ca[1] * cb[1];
        s[2] += ca[2] * cb[2];
        s[3] += ca[3] * cb[3];
    }
    let mut acc = (s[0] + s[1]) + (s[2] + s[3]);
    for (&xa, &xb) in rem_a.iter().zip(rem_b.iter()) {
        acc += xa * xb;
    }
    acc
}

fn gemm_nt_rows_scalar(
    a: &[f32],
    b: &[f32],
    out: &mut [f32],
    n: usize,
    k: usize,
    add_residual: bool,
) {
    let n4 = (n / 4) * 4;
    for (a_row, out_row) in a.chunks_exact(k).zip(out.chunks_exact_mut(n)) {
        let mut k0 = 0usize;
        while k0 < k {
            let k1 = (k0 + GEMM_K_BLOCK).min(k);
            let accum_res = add_residual || k0 > 0;
            let a_panel = &a_row[k0..k1];

            let mut col = 0usize;
            while col < n4 {
                let base = col * k;
                let [v0, v1, v2, v3] = dot4_row(
                    a_panel,
                    &b[base + k0..base + k1],
                    &b[base + k + k0..base + k + k1],
                    &b[base + 2 * k + k0..base + 2 * k + k1],
                    &b[base + 3 * k + k0..base + 3 * k + k1],
                );
                if accum_res {
                    out_row[col] += v0;
                    out_row[col + 1] += v1;
                    out_row[col + 2] += v2;
                    out_row[col + 3] += v3;
                } else {
                    out_row[col] = v0;
                    out_row[col + 1] = v1;
                    out_row[col + 2] = v2;
                    out_row[col + 3] = v3;
                }
                col += 4;
            }
            while col < n {
                let acc = dot1_row(a_panel, &b[col * k + k0..col * k + k1]);
                if accum_res {
                    out_row[col] += acc;
                } else {
                    out_row[col] = acc;
                }
                col += 1;
            }
            k0 = k1;
        }
    }
}

#[inline]
#[allow(unsafe_code)]
fn gemm_nt_rows(a: &[f32], b: &[f32], out: &mut [f32], n: usize, k: usize, add_residual: bool) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() {
        // SAFETY: `has_avx2_fma()` verified CPU support for both AVX2 and FMA at runtime.
        unsafe {
            gemm_nt_rows_avx2_fma(a, b, out, n, k, add_residual);
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is always available on aarch64.
        unsafe {
            gemm_nt_rows_neon(a, b, out, n, k, add_residual);
        }
        return;
    }
    #[allow(unreachable_code)]
    gemm_nt_rows_scalar(a, b, out, n, k, add_residual);
}

/// Matrix multiply `out[m, n] = a[m, k] @ b[n, k]^T` (+ `out` when `add_residual`).
///
/// Uses runtime-detected AVX2+FMA / NEON 3x4 register-blocked kernels (with safe scalar fallback)
/// and persistent `rayon` parallelism over `M` (for large batches) or `N` column strips (for short
/// single-query sequences so each core still runs full 3x4 blocking without duplicating weight loads).
/// Reuses `scratch` across calls when `1 < m < threads * 3` to avoid per-call allocations.
#[allow(clippy::too_many_arguments)]
fn gemm_nt_with_scratch(
    a: &[f32],
    b: &[f32],
    out: &mut [f32],
    m: usize,
    n: usize,
    k: usize,
    add_residual: bool,
    threads: usize,
    scratch: &mut Vec<f32>,
) {
    let total_ops = m.saturating_mul(n).saturating_mul(k);
    #[cfg(not(target_arch = "wasm32"))]
    if threads > 1 && total_ops >= PARALLEL_GEMM_MIN_OPS {
        if m >= threads.saturating_mul(3) {
            let rows_per_chunk = m.div_ceil(threads).next_multiple_of(3);
            let a_chunk_len = rows_per_chunk * k;
            let out_chunk_len = rows_per_chunk * n;
            a.par_chunks(a_chunk_len)
                .zip(out.par_chunks_mut(out_chunk_len))
                .for_each(|(a_chunk, out_chunk)| {
                    gemm_nt_rows(a_chunk, b, out_chunk, n, k, add_residual);
                });
            return;
        }
        if n >= 128 {
            let active = threads.min(n / 64).max(1);
            if active > 1 {
                let cols_per_strip = n.div_ceil(active).next_multiple_of(4);
                if m == 1 {
                    out.par_chunks_mut(cols_per_strip)
                        .enumerate()
                        .for_each(|(strip_idx, out_strip)| {
                            let col_start = strip_idx * cols_per_strip;
                            let strip_n = out_strip.len();
                            let b_strip = &b[col_start * k..(col_start + strip_n) * k];
                            gemm_nt_rows(a, b_strip, out_strip, strip_n, k, add_residual);
                        });
                    return;
                }
                let needed = m * n;
                if scratch.len() < needed {
                    scratch.resize(needed, 0.0);
                }
                let strip_buf = &mut scratch[..needed];
                let chunk_len = m * cols_per_strip;
                strip_buf
                    .par_chunks_mut(chunk_len)
                    .enumerate()
                    .for_each(|(strip_idx, local_out)| {
                        let col_start = strip_idx * cols_per_strip;
                        let strip_n = (n - col_start).min(cols_per_strip);
                        let b_strip = &b[col_start * k..(col_start + strip_n) * k];
                        gemm_nt_rows(a, b_strip, local_out, strip_n, k, false);
                    });
                for (strip_idx, local_out) in strip_buf.chunks(chunk_len).enumerate() {
                    let col_start = strip_idx * cols_per_strip;
                    let strip_n = (n - col_start).min(cols_per_strip);
                    for r in 0..m {
                        let src = &local_out[r * strip_n..(r + 1) * strip_n];
                        let dst = &mut out[r * n + col_start..r * n + col_start + strip_n];
                        if add_residual {
                            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                                *d += s;
                            }
                        } else {
                            dst.copy_from_slice(src);
                        }
                    }
                }
                return;
            }
        }
    }
    let _ = (m, threads, total_ops, scratch);
    gemm_nt_rows(a, b, out, n, k, add_residual);
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn gemm_nt(
    a: &[f32],
    b: &[f32],
    out: &mut [f32],
    m: usize,
    n: usize,
    k: usize,
    add_residual: bool,
    threads: usize,
) {
    let mut scratch = Vec::new();
    gemm_nt_with_scratch(a, b, out, m, n, k, add_residual, threads, &mut scratch);
}

fn apply_rope_qkv_inplace(
    qkv: &mut [f32],
    total_tokens: usize,
    seq_len: usize,
    num_heads: usize,
    head_dim: usize,
    rope_theta: f32,
) {
    let hidden = num_heads * head_dim;
    let half_d = head_dim / 2;
    let inv_freqs: Vec<f32> = (0..half_d)
        .map(|i| rope_theta.powf(-((2 * i) as f32) / (head_dim as f32)))
        .collect();

    for tok in 0..total_tokens {
        let pos = (tok % seq_len) as f32;
        for head in 0..num_heads {
            let base = tok * 3 * hidden + head * head_dim;
            for (i, &inv_freq) in inv_freqs.iter().enumerate() {
                let angle = pos * inv_freq;
                let (s, c) = angle.sin_cos();

                let q0 = base + i;
                let q1 = q0 + half_d;
                let x0 = qkv[q0];
                let x1 = qkv[q1];
                qkv[q0] = x0 * c - x1 * s;
                qkv[q1] = x1 * c + x0 * s;

                let k0 = base + hidden + i;
                let k1 = k0 + half_d;
                let y0 = qkv[k0];
                let y1 = qkv[k1];
                qkv[k0] = y0 * c - y1 * s;
                qkv[k1] = y1 * c + y0 * s;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn attention_batch_chunk(
    qkv: &[f32],
    mask: &[u32],
    out_chunk: &mut [f32],
    batch_start: usize,
    batch_count: usize,
    seq_len: usize,
    num_heads: usize,
    head_dim: usize,
    is_global: bool,
    half_window: usize,
) {
    let hidden = num_heads * head_dim;
    let stride3 = 3 * hidden;
    let scale = 1.0 / (head_dim as f32).sqrt();
    let mut scores = vec![0.0f32; seq_len];

    for local_b in 0..batch_count {
        let b = batch_start + local_b;
        for head in 0..num_heads {
            for q_pos in 0..seq_len {
                let q_tok = b * seq_len + q_pos;
                let q_base = q_tok * stride3 + head * head_dim;
                let q_slice = &qkv[q_base..q_base + head_dim];

                let (k_start, k_end) = if is_global {
                    (0, seq_len)
                } else {
                    (
                        q_pos.saturating_sub(half_window),
                        (q_pos + half_window + 1).min(seq_len),
                    )
                };

                let mut max_score = f32::NEG_INFINITY;
                for (k_pos, score_slot) in scores
                    .iter_mut()
                    .enumerate()
                    .take(k_end)
                    .skip(k_start)
                {
                    let k_tok = b * seq_len + k_pos;
                    if mask[k_tok] == 0 {
                        continue;
                    }
                    let k_base = k_tok * stride3 + hidden + head * head_dim;
                    let k_slice = &qkv[k_base..k_base + head_dim];
                    let dot = dot1_row(q_slice, k_slice);
                    let s = dot * scale;
                    *score_slot = s;
                    if s > max_score {
                        max_score = s;
                    }
                }

                let local_tok = local_b * seq_len + q_pos;
                let out_base = local_tok * hidden + head * head_dim;
                let out_slice = &mut out_chunk[out_base..out_base + head_dim];
                out_slice.fill(0.0);

                if !max_score.is_finite() {
                    continue;
                }

                let mut sum_exp = 0.0f32;
                for (k_pos, &score) in scores.iter().enumerate().take(k_end).skip(k_start) {
                    let k_tok = b * seq_len + k_pos;
                    if mask[k_tok] == 0 {
                        continue;
                    }
                    let p = (score - max_score).exp();
                    sum_exp += p;
                    let v_base = k_tok * stride3 + 2 * hidden + head * head_dim;
                    let v_slice = &qkv[v_base..v_base + head_dim];
                    for (dst, &v) in out_slice.iter_mut().zip(v_slice.iter()) {
                        *dst += p * v;
                    }
                }

                if sum_exp > 0.0 {
                    let inv = 1.0 / sum_exp;
                    for dst in out_slice.iter_mut() {
                        *dst *= inv;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn multi_head_attention(
    qkv: &[f32],
    mask: &[u32],
    out: &mut [f32],
    batch: usize,
    seq_len: usize,
    num_heads: usize,
    head_dim: usize,
    is_global: bool,
    half_window: usize,
    threads: usize,
) {
    let hidden = num_heads * head_dim;
    #[cfg(not(target_arch = "wasm32"))]
    if threads > 1 && batch >= 2 {
        let active_threads = threads.min(batch);
        let batches_per_chunk = batch.div_ceil(active_threads);
        let elems_per_batch = seq_len * hidden;
        out.par_chunks_mut(batches_per_chunk * elems_per_batch)
            .enumerate()
            .for_each(|(chunk_idx, out_chunk)| {
                let batch_start = chunk_idx * batches_per_chunk;
                let batch_count = out_chunk.len() / elems_per_batch;
                attention_batch_chunk(
                    qkv,
                    mask,
                    out_chunk,
                    batch_start,
                    batch_count,
                    seq_len,
                    num_heads,
                    head_dim,
                    is_global,
                    half_window,
                );
            });
        return;
    }
    let _ = (hidden, threads);
    attention_batch_chunk(
        qkv,
        mask,
        out,
        0,
        batch,
        seq_len,
        num_heads,
        head_dim,
        is_global,
        half_window,
    );
}

/// Exact error function approximation (Abramowitz & Stegun 7.1.26, max abs error < 1.5e-7).
#[inline]
fn erf_f32(x: f32) -> f32 {
    let sign = if x < 0.0 { -1.0f64 } else { 1.0f64 };
    let ax = f64::from(x).abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-ax * ax).exp();
    (sign * y) as f32
}

#[inline]
fn gelu_exact(x: f32) -> f32 {
    0.5 * x * (1.0 + erf_f32(x * std::f32::consts::FRAC_1_SQRT_2))
}

fn apply_geglu_chunk(wi_out: &[f32], out: &mut [f32], intermediate: usize) {
    for (wi_row, dst) in wi_out
        .chunks_exact(2 * intermediate)
        .zip(out.chunks_exact_mut(intermediate))
    {
        let (inp, gate) = wi_row.split_at(intermediate);
        for ((d, &x), &g) in dst.iter_mut().zip(inp.iter()).zip(gate.iter()) {
            *d = gelu_exact(x) * g;
        }
    }
}

fn apply_geglu(
    wi_out: &[f32],
    out: &mut [f32],
    total_tokens: usize,
    intermediate: usize,
    threads: usize,
) {
    #[cfg(not(target_arch = "wasm32"))]
    if threads > 1 && total_tokens >= 64 {
        let toks_per_chunk = total_tokens.div_ceil(threads).max(16);
        wi_out
            .par_chunks(toks_per_chunk * 2 * intermediate)
            .zip(out.par_chunks_mut(toks_per_chunk * intermediate))
            .for_each(|(in_chunk, out_chunk)| {
                apply_geglu_chunk(in_chunk, out_chunk, intermediate);
            });
        return;
    }
    let _ = (total_tokens, threads);
    apply_geglu_chunk(wi_out, out, intermediate);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_gemm_matches_scalar_across_unaligned_and_residual_shapes() {
        let shapes = [
            (1usize, 1usize, 1usize),
            (2, 3, 7),
            (3, 4, 8),
            (4, 5, 9),
            (7, 13, 31),
            (12, 384, 384),
            (19, 130, 65),
        ];
        for (m, n, k) in shapes {
            let a: Vec<f32> = (0..m * k)
                .map(|i| (((i * 37 + 11) % 97) as f32 - 48.0) * 0.03)
                .collect();
            let b: Vec<f32> = (0..n * k)
                .map(|i| (((i * 53 + 7) % 89) as f32 - 44.0) * 0.03)
                .collect();
            for add_residual in [false, true] {
                let init: Vec<f32> = (0..m * n)
                    .map(|i| (((i * 19 + 3) % 41) as f32 - 20.0) * 0.1)
                    .collect();
                let mut out_scalar = init.clone();
                let mut out_simd = init.clone();
                let mut out_par = init;

                gemm_nt_rows_scalar(&a, &b, &mut out_scalar, n, k, add_residual);
                gemm_nt_rows(&a, &b, &mut out_simd, n, k, add_residual);
                gemm_nt(&a, &b, &mut out_par, m, n, k, add_residual, 4);

                for i in 0..m * n {
                    let diff_simd = (out_scalar[i] - out_simd[i]).abs();
                    let diff_par = (out_scalar[i] - out_par[i]).abs();
                    assert!(
                        diff_simd < 1e-4,
                        "SIMD mismatch at ({m},{n},{k},res={add_residual}) idx {i}: scalar={} simd={} diff={diff_simd}",
                        out_scalar[i],
                        out_simd[i]
                    );
                    assert!(
                        diff_par < 1e-4,
                        "Parallel SIMD mismatch at ({m},{n},{k},res={add_residual}) idx {i}: scalar={} par={} diff={diff_par}",
                        out_scalar[i],
                        out_par[i]
                    );
                }
            }
        }
    }
}
