//! Hardware-accelerated ONNX text embedder with Bekko/Zotero `#6012` Matryoshka-256
//! masked mean pooling, L2 normalization, and symmetric `i8` quantization.
//!
//! Pure Layer 1 leaf module: depends only on `ort` and `zn-base`.

use std::path::Path;

#[cfg(any(
    target_os = "windows",
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
use ort::ep;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{DynValue, Tensor};
use zn_base::error::{CoreError, CoreResult};

use crate::{canonical_key, capabilities, ensure_ort_env, ort_err};

/// Output embedding dimension used by Zotero `#6012` / Bekko Matryoshka models.
pub const BEKKO_EMBED_DIM: usize = 256;

/// Configuration for loading an [`OnnxTextEmbedder`].
#[derive(Debug, Clone)]
pub struct OnnxEmbedderConfig {
    /// Filesystem path to the ONNX embedding model.
    pub model_path: String,
    /// Target output embedding dimensionality (typically [`BEKKO_EMBED_DIM`] = `256`).
    pub dims: usize,
    /// Whether to attempt a platform hardware Execution Provider (DirectML / CoreML / WebGPU)
    /// with automatic CPU fallback.
    pub use_gpu: bool,
}

/// Cached ONNX Runtime text embedding session producing Zotero `#6012`-compatible
/// 256-dim symmetric `i8` quantized embeddings.
pub struct OnnxTextEmbedder {
    session: Session,
    dims: usize,
    provider: &'static str,
}

impl OnnxTextEmbedder {
    /// Load and optimize an ONNX text embedding model.
    ///
    /// Uses `GraphOptimizationLevel::Level3`, intra-op threads tuned to
    /// `std::thread::available_parallelism()`, and the platform hardware execution provider
    /// when `cfg.use_gpu` is `true` (falling back automatically to CPU on failure).
    pub fn load(cfg: &OnnxEmbedderConfig) -> CoreResult<Self> {
        if cfg.model_path.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "ONNX embedder model_path must not be empty".to_owned(),
            ));
        }
        if cfg.dims == 0 {
            return Err(CoreError::InvalidInput(
                "ONNX embedder dims must be greater than 0".to_owned(),
            ));
        }

        let env = ensure_ort_env()?;
        let key = canonical_key(Path::new(&cfg.model_path))?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 8))
            .unwrap_or(2);
        let want_gpu = cfg.use_gpu && capabilities().supports_gpu;

        let (session, provider) = if want_gpu {
            match build_embed_session(env, &key, true, threads) {
                Ok(pair) => pair,
                Err(_) => build_embed_session(env, &key, false, threads)?,
            }
        } else {
            build_embed_session(env, &key, false, threads)?
        };

        Ok(Self {
            session,
            dims: cfg.dims,
            provider,
        })
    }

    /// Configured output embedding dimensionality.
    pub fn dims(&self) -> usize {
        self.dims
    }

    /// Human-readable label of the execution provider active on this session.
    pub fn provider(&self) -> &'static str {
        self.provider
    }

    /// Run a batch of tokenized sequences through the ONNX model and return
    /// Matryoshka-256 truncated, L2-normalized, Zotero `#6012` `i8`-quantized embeddings.
    ///
    /// Shorter sequences in the batch are right-padded with `0` (and mask `0`) up to the
    /// longest sequence length in `input_ids`.
    pub fn embed_tokens_batch(
        &mut self,
        input_ids: &[Vec<i64>],
        attention_mask: &[Vec<i64>],
    ) -> CoreResult<Vec<[i8; BEKKO_EMBED_DIM]>> {
        if input_ids.len() != attention_mask.len() {
            return Err(CoreError::InvalidInput(format!(
                "input_ids batch len ({}) != attention_mask batch len ({})",
                input_ids.len(),
                attention_mask.len()
            )));
        }
        if input_ids.is_empty() {
            return Ok(Vec::new());
        }

        let batch = input_ids.len();
        let mut seq_len = 0usize;
        for (i, (ids, mask)) in input_ids.iter().zip(attention_mask.iter()).enumerate() {
            if ids.len() != mask.len() {
                return Err(CoreError::InvalidInput(format!(
                    "row {i}: input_ids len ({}) != attention_mask len ({})",
                    ids.len(),
                    mask.len()
                )));
            }
            if ids.len() > seq_len {
                seq_len = ids.len();
            }
        }
        if seq_len == 0 {
            return Err(CoreError::InvalidInput(
                "embed_tokens_batch received empty token sequences".to_owned(),
            ));
        }

        let total_elems = batch
            .checked_mul(seq_len)
            .ok_or_else(|| CoreError::InvalidInput("embedding batch shape overflow".to_owned()))?;
        let mut flat_ids = vec![0i64; total_elems];
        let mut flat_mask = vec![0i64; total_elems];
        for (b, (ids, mask)) in input_ids.iter().zip(attention_mask.iter()).enumerate() {
            let offset = b * seq_len;
            flat_ids[offset..offset + ids.len()].copy_from_slice(ids);
            flat_mask[offset..offset + mask.len()].copy_from_slice(mask);
        }

        let mut ids_name = "input_ids".to_owned();
        let mut mask_name = "attention_mask".to_owned();
        let mut token_type_name: Option<String> = None;
        for inp in self.session.inputs() {
            let name = inp.name();
            if name == "input_ids" {
                ids_name = name.to_owned();
            } else if name == "attention_mask" {
                mask_name = name.to_owned();
            } else if name == "token_type_ids" {
                token_type_name = Some(name.to_owned());
            }
        }

        let ids_tensor: DynValue = Tensor::from_array((vec![batch, seq_len], flat_ids))
            .map_err(|e| ort_err(format!("input_ids tensor: {e}")))?
            .into_dyn();
        let mask_tensor: DynValue = Tensor::from_array((vec![batch, seq_len], flat_mask.clone()))
            .map_err(|e| ort_err(format!("attention_mask tensor: {e}")))?
            .into_dyn();

        let mut feeds: Vec<(String, DynValue)> = Vec::with_capacity(3);
        feeds.push((ids_name, ids_tensor));
        feeds.push((mask_name, mask_tensor));
        if let Some(tt_name) = token_type_name {
            let tt_tensor: DynValue =
                Tensor::from_array((vec![batch, seq_len], vec![0i64; total_elems]))
                    .map_err(|e| ort_err(format!("token_type_ids tensor: {e}")))?
                    .into_dyn();
            feeds.push((tt_name, tt_tensor));
        }

        let outputs = self
            .session
            .run(feeds)
            .map_err(|e| ort_err(format!("ONNX embedder session.run failed: {e}")))?;

        let out_val: &DynValue = if let Some(v) = outputs
            .get("last_hidden_state")
            .or_else(|| outputs.get("sentence_embedding"))
        {
            v
        } else {
            let first_name = outputs
                .iter()
                .next()
                .map(|(n, _)| n.to_owned())
                .ok_or_else(|| ort_err("ONNX embedder model returned no outputs".to_owned()))?;
            outputs
                .get(first_name.as_str())
                .ok_or_else(|| ort_err("ONNX embedder model returned no outputs".to_owned()))?
        };

        let (shape, data) = out_val
            .try_extract_tensor::<f32>()
            .map_err(|e| ort_err(format!("extract embedding float32 output: {e}")))?;

        let dims: Vec<usize> = shape
            .iter()
            .map(|&d| {
                usize::try_from(d).map_err(|_| {
                    ort_err(format!("negative dimension {d} in embedding output shape"))
                })
            })
            .collect::<CoreResult<Vec<_>>>()?;

        let mut results = Vec::with_capacity(batch);
        match dims.as_slice() {
            [out_batch, out_seq, hidden_dim] => {
                if *out_batch != batch || *hidden_dim == 0 {
                    return Err(ort_err(format!(
                        "unexpected 3D embedding output shape {dims:?} for batch={batch}"
                    )));
                }
                let stride = out_seq
                    .checked_mul(*hidden_dim)
                    .ok_or_else(|| ort_err("embedding output stride overflow".to_owned()))?;
                let needed = out_batch
                    .checked_mul(stride)
                    .ok_or_else(|| ort_err("embedding output length overflow".to_owned()))?;
                if data.len() < needed {
                    return Err(ort_err(format!(
                        "embedding output truncated: got {} floats, expected {needed}",
                        data.len()
                    )));
                }
                for b in 0..batch {
                    let hidden_slice = &data[b * stride..(b + 1) * stride];
                    let mask_len = (*out_seq).min(seq_len);
                    let mask_slice = &flat_mask[b * seq_len..b * seq_len + mask_len];
                    let pooled =
                        masked_mean_pool_truncate_256(hidden_slice, *out_seq, *hidden_dim, mask_slice);
                    results.push(quantize_zotero_i8_256(&pooled));
                }
            }
            [out_batch, hidden_dim] => {
                if *out_batch != batch || *hidden_dim == 0 {
                    return Err(ort_err(format!(
                        "unexpected 2D embedding output shape {dims:?} for batch={batch}"
                    )));
                }
                let needed = out_batch
                    .checked_mul(*hidden_dim)
                    .ok_or_else(|| ort_err("embedding output length overflow".to_owned()))?;
                if data.len() < needed {
                    return Err(ort_err(format!(
                        "embedding output truncated: got {} floats, expected {needed}",
                        data.len()
                    )));
                }
                for b in 0..batch {
                    let row = &data[b * hidden_dim..(b + 1) * hidden_dim];
                    let pooled = masked_mean_pool_truncate_256(row, 1, *hidden_dim, &[1]);
                    results.push(quantize_zotero_i8_256(&pooled));
                }
            }
            other => {
                return Err(ort_err(format!(
                    "unsupported embedding output shape {other:?}; expected [batch, seq, hidden] or [batch, hidden]"
                )));
            }
        }

        Ok(results)
    }
}

fn build_embed_session(
    env: &Environment,
    key: &Path,
    use_gpu: bool,
    threads: usize,
) -> CoreResult<(Session, &'static str)> {
    let mut builder = Session::builder(env)
        .map_err(|e| ort_err(format!("ort Session::builder failed: {e}")))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| ort_err(format!("ort optimization level failed: {e}")))?
        .with_intra_threads(threads)
        .map_err(|e| ort_err(format!("ort intra_threads failed: {e}")))?
        .with_inter_threads(1)
        .map_err(|e| ort_err(format!("ort inter_threads failed: {e}")))?;

    let mut provider: &'static str = "CPU";
    if use_gpu {
        let cap_label = capabilities().hardware_label;
        #[cfg(target_os = "windows")]
        {
            match builder
                .with_execution_providers([
                    ep::DirectML::default().build(),
                    ep::CPU::default().build(),
                ])
                .and_then(|b| b.with_parallel_execution(false))
                .and_then(|b| b.with_memory_pattern(false))
            {
                Ok(b) => {
                    builder = b;
                    provider = cap_label;
                }
                Err(_) => return build_embed_session(env, key, false, threads),
            }
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            match builder.with_execution_providers([
                ep::CoreML::default().build(),
                ep::CPU::default().build(),
            ]) {
                Ok(b) => {
                    builder = b;
                    provider = cap_label;
                }
                Err(_) => return build_embed_session(env, key, false, threads),
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            match builder.with_execution_providers([
                ep::WebGPU::default().build(),
                ep::CPU::default().build(),
            ]) {
                Ok(b) => {
                    builder = b;
                    provider = cap_label;
                }
                Err(_) => return build_embed_session(env, key, false, threads),
            }
        }
        #[cfg(not(any(
            target_os = "windows",
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64")
        )))]
        {
            let _ = cap_label;
        }
    }

    let session = builder
        .commit_from_file(key)
        .map_err(|e| ort_err(format!("ort failed to load {}: {e}", key.display())))?;
    Ok((session, provider))
}

/// Perform masked mean pooling over valid (`mask[t] != 0`) token positions in a single
/// `[seq_len, hidden_dim]` hidden-state matrix, Matryoshka-truncate to [`BEKKO_EMBED_DIM`]
/// (`256`) dimensions, and L2-normalize the resulting vector.
///
/// Padded token positions (`mask[t] == 0`) are skipped entirely, and dimensions beyond
/// `256` are ignored. Returns a zero vector if no tokens are active or the L2 norm is zero.
pub fn masked_mean_pool_truncate_256(
    hidden: &[f32],
    seq_len: usize,
    hidden_dim: usize,
    mask: &[i64],
) -> [f32; BEKKO_EMBED_DIM] {
    let mut out = [0.0f32; BEKKO_EMBED_DIM];
    let trunc = hidden_dim.min(BEKKO_EMBED_DIM);
    if seq_len == 0 || trunc == 0 {
        return out;
    }

    let mut sums = [0.0f64; BEKKO_EMBED_DIM];
    let mut count = 0u64;
    let valid_seq = seq_len.min(mask.len());
    for (t, &m) in mask.iter().take(valid_seq).enumerate() {
        if m == 0 {
            continue;
        }
        let Some(row_start) = t.checked_mul(hidden_dim) else {
            break;
        };
        let Some(row_end) = row_start.checked_add(trunc) else {
            break;
        };
        if row_end > hidden.len() {
            break;
        }
        let row = &hidden[row_start..row_end];
        for (dst, &val) in sums[..trunc].iter_mut().zip(row.iter()) {
            *dst += val as f64;
        }
        count += 1;
    }

    if count == 0 {
        return out;
    }

    let inv_count = 1.0 / (count as f64);
    for d in 0..trunc {
        out[d] = (sums[d] * inv_count) as f32;
    }

    let norm_sq: f64 = out[..trunc].iter().map(|&v| (v as f64) * (v as f64)).sum();
    let norm = norm_sq.sqrt();
    if norm.is_finite() && norm > 1e-12 {
        let inv_norm = (1.0 / norm) as f32;
        for v in &mut out[..trunc] {
            *v *= inv_norm;
        }
    } else {
        out = [0.0f32; BEKKO_EMBED_DIM];
    }

    out
}

/// Quantize a float vector into a Zotero `#6012`-compatible 256-dim symmetric `i8` array.
///
/// Computes `max = max_i(|v[i]|)` over the first [`BEKKO_EMBED_DIM`] entries and encodes
/// each element as `round(v[i] * 127.0 / max)` clamped to `[-127, 127]`. Non-finite values
/// encode as `0`, and vectors shorter than `256` are zero-padded.
pub fn quantize_zotero_i8_256(vec: &[f32]) -> [i8; BEKKO_EMBED_DIM] {
    let mut out = [0i8; BEKKO_EMBED_DIM];
    let limit = vec.len().min(BEKKO_EMBED_DIM);
    if limit == 0 {
        return out;
    }

    let mut max_abs = 0.0f32;
    for &v in &vec[..limit] {
        if v.is_finite() {
            let a = v.abs();
            if a > max_abs {
                max_abs = a;
            }
        }
    }
    if !max_abs.is_finite() || max_abs == 0.0 {
        return out;
    }

    let scale = 127.0f32 / max_abs;
    for (dst, &v) in out[..limit].iter_mut().zip(vec[..limit].iter()) {
        if v.is_finite() {
            let q = (v * scale).round().clamp(-127.0, 127.0);
            *dst = q as i8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_mean_pool_ignores_padded_tokens_and_l2_normalizes() {
        let hidden_dim = 4;
        let hidden = vec![
            // token 0 (active): [1.0, 3.0, 0.0, 0.0]
            1.0, 3.0, 0.0, 0.0,
            // token 1 (active): [3.0, 1.0, 0.0, 0.0] -> mean = [2.0, 2.0, 0.0, 0.0]
            3.0, 1.0, 0.0, 0.0,
            // token 2 (padded): huge values + NaN must be ignored completely
            1e9, -1e9, f32::NAN, 999.0,
        ];
        let mask = vec![1, 1, 0];
        let pooled = masked_mean_pool_truncate_256(&hidden, 3, hidden_dim, &mask);

        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        assert!((pooled[0] - inv_sqrt2).abs() < 1e-6);
        assert!((pooled[1] - inv_sqrt2).abs() < 1e-6);
        assert!(pooled[2..].iter().all(|&v| v == 0.0));

        let norm: f32 = pooled.iter().map(|&v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn matryoshka_truncates_384_to_256_before_l2_norm() {
        let hidden_dim = 384;
        let seq_len = 2;
        let mut hidden = vec![0.0f32; seq_len * hidden_dim];
        // Active token 0: uniform 1.0 across 0..256, huge garbage across 256..384.
        for d in 0..256 {
            hidden[d] = 1.0;
        }
        for d in 256..384 {
            hidden[d] = 10_000.0;
        }
        // Active token 1: uniform 3.0 across 0..256, more garbage across 256..384.
        for d in 0..256 {
            hidden[hidden_dim + d] = 3.0;
        }
        for d in 256..384 {
            hidden[hidden_dim + d] = -50_000.0;
        }

        let pooled = masked_mean_pool_truncate_256(&hidden, seq_len, hidden_dim, &[1, 1]);
        // Mean of 1.0 and 3.0 is 2.0 on all 256 dims; L2 norm = sqrt(256 * 4) = 32; each = 1/16 = 0.0625.
        let expected = 1.0f32 / 16.0;
        for (i, &v) in pooled.iter().enumerate() {
            assert!((v - expected).abs() < 1e-6, "dim {i}: got {v}, expected {expected}");
        }
        let norm: f32 = pooled.iter().map(|&v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn masked_mean_pool_all_zero_mask_returns_zeros() {
        let hidden = vec![1.0f32; 2 * BEKKO_EMBED_DIM];
        let pooled = masked_mean_pool_truncate_256(&hidden, 2, BEKKO_EMBED_DIM, &[0, 0]);
        assert_eq!(pooled, [0.0f32; BEKKO_EMBED_DIM]);
    }

    #[test]
    fn quantize_zotero_i8_matches_reference_formula() {
        let mut v = vec![0.0f32; 384];
        v[0] = 0.5;
        v[1] = -0.25;
        v[2] = 0.1;
        v[3] = -0.5;
        v[4] = f32::NAN;
        v[5] = f32::INFINITY;
        // Trailing dims beyond 256 must NOT influence max_abs!
        v[300] = 1000.0;

        let q = quantize_zotero_i8_256(&v);
        assert_eq!(q[0], 127);
        assert_eq!(q[1], (-0.25f32 * 127.0 / 0.5).round() as i8); // -64
        assert_eq!(q[2], (0.1f32 * 127.0 / 0.5).round() as i8); // 25
        assert_eq!(q[3], -127);
        assert_eq!(q[4], 0);
        assert_eq!(q[5], 0);
        assert!(q[6..].iter().all(|&x| x == 0));

        assert_eq!(quantize_zotero_i8_256(&[]), [0i8; BEKKO_EMBED_DIM]);
        assert_eq!(quantize_zotero_i8_256(&[0.0; 256]), [0i8; BEKKO_EMBED_DIM]);
    }

    #[test]
    fn pool_and_quantize_preserves_direction() {
        let mut hidden = vec![0.0f32; 384];
        for d in 0..256 {
            hidden[d] = ((d as f32) * 0.13).sin();
        }
        let pooled = masked_mean_pool_truncate_256(&hidden, 1, 384, &[1]);
        let quant = quantize_zotero_i8_256(&pooled);

        let mut dot = 0.0f64;
        let mut na = 0.0f64;
        let mut nb = 0.0f64;
        for i in 0..BEKKO_EMBED_DIM {
            let a = pooled[i] as f64;
            let b = quant[i] as f64;
            dot += a * b;
            na += a * a;
            nb += b * b;
        }
        let cosine = dot / (na.sqrt() * nb.sqrt());
        assert!(cosine > 0.9999, "expected cosine > 0.9999, got {cosine}");
    }
}
