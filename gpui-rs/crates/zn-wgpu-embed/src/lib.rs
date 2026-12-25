//! Pure-Rust, zero-`unsafe` custom WGSL (`wgpu 30`) text embedder for `ModernBertModel`
//! checkpoints (such as Zotero `#6012` `hotchpotch/bekko-embedding-v1-a8m`).
//!
//! Replaces ONNX Runtime (`ort` + C++ DLLs) for desktop Zinc semantic search with:
//! - SafeTensors (`BF16`/`F16`/`F32`) weight loading via bounded `File` seek/read (zero `mmap`
//!   `unsafe`, zero VRAM spent on the 197 MiB vocab table).
//! - 6 custom WGSL compute shaders running on Zinc's existing `wgpu 30` stack (DX12 / Vulkan / Metal).
//! - Automatic fallback to an exact pure-Rust CPU ModernBERT evaluator on headless/software systems.

// Deny unsafe everywhere except the audited, runtime-feature-gated AVX2+FMA / NEON GEMM kernels
// in `cpu.rs`, which carry explicit bounds proofs and scalar-parity unit tests.
#![deny(unsafe_code)]

pub mod config;
pub mod cpu;
#[cfg(not(target_arch = "wasm32"))]
pub mod gpu;
pub mod safetensors;

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::ModernBertConfig;
use crate::cpu::{CpuModernBertEngine, ModernBertWeights};
use crate::safetensors::SafeTensorsStore;

/// Output embedding dimension used by Zotero `#6012` / Bekko Matryoshka models.
pub const BEKKO_EMBED_DIM: usize = 256;

#[derive(Debug, Error)]
pub enum EmbedError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("invalid model: {0}")]
    InvalidModel(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("GPU unavailable: {0}")]
    GpuUnavailable(String),
    #[error("runtime error: {0}")]
    Runtime(String),
}

pub type EmbedResult<T> = Result<T, EmbedError>;

/// Configuration for loading a [`WgpuTextEmbedder`].
#[derive(Debug, Clone)]
pub struct WgpuEmbedderConfig {
    /// Filesystem path to `model.safetensors`.
    pub model_path: String,
    /// Optional path to Hugging Face `config.json`. If `None`, checks sibling `config.json`
    /// next to `model_path` and otherwise uses `bekko-embedding-v1-a8m` defaults.
    pub config_path: Option<String>,
    /// Target Matryoshka output dimensionality (typically [`BEKKO_EMBED_DIM`] = `256`).
    pub dims: usize,
    /// Attempt hardware `wgpu 30` GPU acceleration, falling back automatically to CPU.
    pub use_gpu: bool,
}

enum BackendEngine {
    #[cfg(not(target_arch = "wasm32"))]
    Wgpu(Box<gpu::WgpuModernBertEngine>),
    Cpu(CpuModernBertEngine),
}

/// Pure-Rust ModernBERT text embedder producing Zotero `#6012`-compatible
/// 256-dim symmetric `i8` quantized embeddings.
pub struct WgpuTextEmbedder {
    cfg: ModernBertConfig,
    store: SafeTensorsStore,
    engine: BackendEngine,
    dims: usize,
    provider: String,
}

// Static compile-time proofs of thread safety (zero data races across threads).
const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send::<WgpuTextEmbedder>();
    assert_send_sync::<SafeTensorsStore>();
    assert_send_sync::<ModernBertConfig>();
};

impl WgpuTextEmbedder {
    /// Load a `ModernBertModel` checkpoint from `model.safetensors` (+ optional `config.json`).
    pub fn load(cfg: &WgpuEmbedderConfig) -> EmbedResult<Self> {
        if cfg.model_path.trim().is_empty() {
            return Err(EmbedError::InvalidInput(
                "embedder model_path must not be empty".to_owned(),
            ));
        }
        if cfg.dims == 0 {
            return Err(EmbedError::InvalidInput(
                "embedder dims must be greater than 0".to_owned(),
            ));
        }

        let model_path = Path::new(&cfg.model_path);
        let model_cfg = resolve_model_config(model_path, cfg.config_path.as_deref())?;
        let store = SafeTensorsStore::open_file(model_path)?;
        Self::from_store(model_cfg, store, cfg.dims, cfg.use_gpu)
    }

    /// Construct from an already-validated config and SafeTensors store (also used in tests).
    pub fn from_store(
        model_cfg: ModernBertConfig,
        store: SafeTensorsStore,
        dims: usize,
        use_gpu: bool,
    ) -> EmbedResult<Self> {
        model_cfg.validate()?;
        let weights = ModernBertWeights::load(&store, &model_cfg)?;

        #[cfg(not(target_arch = "wasm32"))]
        if use_gpu {
            match gpu::WgpuModernBertEngine::new(model_cfg.clone(), &weights) {
                Ok(mut engine) => {
                    let t_check = std::time::Instant::now();
                    let cpu_oracle = CpuModernBertEngine::new(model_cfg.clone(), weights);
                    match verify_gpu_embed_against_cpu(&model_cfg, dims, &mut engine, &cpu_oracle) {
                        Ok(cos) => {
                            let check_ms = t_check.elapsed().as_secs_f64() * 1000.0;
                            let provider = engine.adapter_label().to_owned();
                            log::info!(
                                "zn-wgpu-embed: GPU self-test passed on {} in {check_ms:.1} ms (cosine={cos:.6})",
                                provider
                            );
                            return Ok(Self {
                                cfg: model_cfg,
                                store,
                                engine: BackendEngine::Wgpu(Box::new(engine)),
                                dims,
                                provider,
                            });
                        }
                        Err(err) => {
                            log::warn!(
                                "zn-wgpu-embed: GPU self-test failed ({err}); falling back to processor for this session"
                            );
                            return Ok(Self {
                                cfg: model_cfg,
                                store,
                                engine: BackendEngine::Cpu(cpu_oracle),
                                dims,
                                provider: "Processor".to_owned(),
                            });
                        }
                    }
                }
                Err(err) => {
                    log::info!(
                        "zn-wgpu-embed: GPU init unavailable ({err}); falling back to processor"
                    );
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = use_gpu;

        let engine = CpuModernBertEngine::new(model_cfg.clone(), weights);
        Ok(Self {
            cfg: model_cfg,
            store,
            engine: BackendEngine::Cpu(engine),
            dims,
            provider: "Processor".to_owned(),
        })
    }

    pub fn dims(&self) -> usize {
        self.dims
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn is_gpu(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(self.engine, BackendEngine::Wgpu(_))
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Run a batch of tokenized sequences and return L2-normalized float32 Matryoshka-256 vectors.
    pub fn embed_tokens_batch_f32(
        &mut self,
        input_ids: &[Vec<i64>],
        attention_mask: &[Vec<i64>],
    ) -> EmbedResult<Vec<[f32; BEKKO_EMBED_DIM]>> {
        if input_ids.len() != attention_mask.len() {
            return Err(EmbedError::InvalidInput(format!(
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
                return Err(EmbedError::InvalidInput(format!(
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
            return Err(EmbedError::InvalidInput(
                "embed_tokens_batch received empty token sequences".to_owned(),
            ));
        }

        let total_tokens = batch
            .checked_mul(seq_len)
            .ok_or_else(|| EmbedError::InvalidInput("embedding batch shape overflow".to_owned()))?;
        let mut flat_ids = vec![0i64; total_tokens];
        let mut flat_mask = vec![0u32; total_tokens];
        for (b, (ids, mask)) in input_ids.iter().zip(attention_mask.iter()).enumerate() {
            let offset = b * seq_len;
            flat_ids[offset..offset + ids.len()].copy_from_slice(ids);
            for (dst, &m) in flat_mask[offset..offset + mask.len()]
                .iter_mut()
                .zip(mask.iter())
            {
                *dst = u32::from(m != 0);
            }
        }

        let token_embeds = self.store.gather_token_embeddings_f32(
            "embeddings.tok_embeddings.weight",
            self.cfg.vocab_size,
            self.cfg.hidden_size,
            &flat_ids,
        )?;

        let out_dims = self.dims.min(BEKKO_EMBED_DIM);
        match &mut self.engine {
            #[cfg(not(target_arch = "wasm32"))]
            BackendEngine::Wgpu(gpu) => {
                match gpu.forward_pooled_256(&token_embeds, &flat_mask, batch, seq_len, out_dims) {
                    Ok(vecs) => Ok(vecs),
                    Err(err) => {
                        log::warn!(
                            "zn-wgpu-embed: GPU inference failed ({err}); falling back to processor for this session"
                        );
                        let weights = ModernBertWeights::load(&self.store, &self.cfg)?;
                        let cpu = CpuModernBertEngine::new(self.cfg.clone(), weights);
                        let vecs = cpu.forward_pooled_256(
                            &token_embeds,
                            &flat_mask,
                            batch,
                            seq_len,
                            out_dims,
                        );
                        self.engine = BackendEngine::Cpu(cpu);
                        self.provider = "Processor".to_owned();
                        Ok(vecs)
                    }
                }
            }
            BackendEngine::Cpu(cpu) => Ok(cpu.forward_pooled_256(
                &token_embeds,
                &flat_mask,
                batch,
                seq_len,
                out_dims,
            )),
        }
    }

    /// Run a batch of tokenized sequences and return Zotero `#6012`-compatible
    /// 256-dim symmetric `i8`-quantized embeddings.
    pub fn embed_tokens_batch(
        &mut self,
        input_ids: &[Vec<i64>],
        attention_mask: &[Vec<i64>],
    ) -> EmbedResult<Vec<[i8; BEKKO_EMBED_DIM]>> {
        let floats = self.embed_tokens_batch_f32(input_ids, attention_mask)?;
        Ok(floats
            .iter()
            .map(|v| quantize_zotero_i8_256(v))
            .collect())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn verify_gpu_embed_against_cpu(
    cfg: &ModernBertConfig,
    dims: usize,
    gpu: &mut gpu::WgpuModernBertEngine,
    cpu: &CpuModernBertEngine,
) -> EmbedResult<f64> {
    let seq_len = 4usize;
    let h = cfg.hidden_size;
    let mut token_embeds = Vec::with_capacity(seq_len * h);
    for i in 0..(seq_len * h) {
        let v = (((i.wrapping_mul(37).wrapping_add(17)) % 101) as f32 - 50.0) / 50.0;
        token_embeds.push(v);
    }
    let mask = [1u32; 4];
    let out_dims = dims.min(BEKKO_EMBED_DIM);

    let gpu_out = gpu.forward_pooled_256(&token_embeds, &mask, 1, seq_len, out_dims)?;
    let cpu_out = cpu.forward_pooled_256(&token_embeds, &mask, 1, seq_len, out_dims);
    let g = &gpu_out[0][..out_dims];
    let c = &cpu_out[0][..out_dims];
    if g.iter().any(|v| !v.is_finite()) {
        return Err(EmbedError::Runtime("GPU output contained NaN/Inf".to_owned()));
    }
    let mut dot = 0.0f64;
    let mut ng = 0.0f64;
    let mut nc = 0.0f64;
    for (&gv, &cv) in g.iter().zip(c.iter()) {
        dot += f64::from(gv) * f64::from(cv);
        ng += f64::from(gv) * f64::from(gv);
        nc += f64::from(cv) * f64::from(cv);
    }
    if ng <= 1e-12 || nc <= 1e-12 {
        return Err(EmbedError::Runtime("GPU self-test produced near-zero vector".to_owned()));
    }
    let cos = dot / (ng.sqrt() * nc.sqrt());
    if !cos.is_finite() || cos <= 0.999 {
        return Err(EmbedError::Runtime(format!(
            "GPU/CPU cosine mismatch ({cos:.6} <= 0.999)"
        )));
    }
    Ok(cos)
}

fn resolve_model_config(
    model_path: &Path,
    explicit_config: Option<&str>,
) -> EmbedResult<ModernBertConfig> {
    if let Some(p) = explicit_config
        && !p.trim().is_empty()
    {
        return ModernBertConfig::from_json_file(Path::new(p));
    }
    if let Some(sibling) = model_path.parent().map(|d| d.join("config.json"))
        && sibling.is_file()
    {
        return ModernBertConfig::from_json_file(&sibling);
    }
    let cfg = ModernBertConfig::default();
    cfg.validate()?;
    Ok(cfg)
}

/// L2-normalize a slice into a fixed 256-dim array (zero-padded if shorter than 256).
pub fn normalize_l2_256(vec: &[f32]) -> [f32; BEKKO_EMBED_DIM] {
    let mut out = [0.0f32; BEKKO_EMBED_DIM];
    let limit = vec.len().min(BEKKO_EMBED_DIM);
    if limit == 0 {
        return out;
    }
    let norm_sq: f64 = vec[..limit]
        .iter()
        .map(|&v| f64::from(v) * f64::from(v))
        .sum();
    let norm = norm_sq.sqrt();
    if norm.is_finite() && norm > 1e-12 {
        let inv = (1.0 / norm) as f32;
        for (dst, &v) in out[..limit].iter_mut().zip(vec[..limit].iter()) {
            *dst = v * inv;
        }
    }
    out
}

/// Quantize a float vector into a Zotero `#6012`-compatible 256-dim symmetric `i8` array.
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
            *dst = (v * scale).round().clamp(-127.0, 127.0) as i8;
        }
    }
    out
}

/// Helper to build a sibling `config.json` path next to a model file.
pub fn sibling_config_path(model_path: &Path) -> Option<PathBuf> {
    model_path.parent().map(|p| p.join("config.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safetensors::{DType, f32_to_bf16};

    /// Build a deterministic synthetic SafeTensors ModernBERT checkpoint in memory.
    fn build_synthetic_safetensors(cfg: &ModernBertConfig, dtype: DType) -> Vec<u8> {
        let h = cfg.hidden_size;
        let inter = cfg.intermediate_size;
        let mut tensors: Vec<(String, Vec<usize>, Vec<f32>)> = Vec::new();

        let make_weights = |seed: usize, len: usize, scale: f32| -> Vec<f32> {
            (0..len)
                .map(|i| {
                    let x = ((i.wrapping_mul(31).wrapping_add(seed * 17)) % 199) as f32 - 99.0;
                    x * scale
                })
                .collect()
        };

        tensors.push((
            "embeddings.tok_embeddings.weight".to_owned(),
            vec![cfg.vocab_size, h],
            make_weights(1, cfg.vocab_size * h, 0.01),
        ));
        tensors.push((
            "embeddings.norm.weight".to_owned(),
            vec![h],
            make_weights(2, h, 0.005).into_iter().map(|v| 1.0 + v).collect(),
        ));
        tensors.push((
            "final_norm.weight".to_owned(),
            vec![h],
            make_weights(3, h, 0.005).into_iter().map(|v| 1.0 + v).collect(),
        ));

        for l in 0..cfg.num_hidden_layers {
            let s = 10 + l * 10;
            if l > 0 {
                tensors.push((
                    format!("layers.{l}.attn_norm.weight"),
                    vec![h],
                    make_weights(s + 1, h, 0.005).into_iter().map(|v| 1.0 + v).collect(),
                ));
            }
            tensors.push((
                format!("layers.{l}.attn.Wqkv.weight"),
                vec![3 * h, h],
                make_weights(s + 2, 3 * h * h, 0.004),
            ));
            tensors.push((
                format!("layers.{l}.attn.Wo.weight"),
                vec![h, h],
                make_weights(s + 3, h * h, 0.004),
            ));
            tensors.push((
                format!("layers.{l}.mlp_norm.weight"),
                vec![h],
                make_weights(s + 4, h, 0.005).into_iter().map(|v| 1.0 + v).collect(),
            ));
            tensors.push((
                format!("layers.{l}.mlp.Wi.weight"),
                vec![2 * inter, h],
                make_weights(s + 5, 2 * inter * h, 0.004),
            ));
            tensors.push((
                format!("layers.{l}.mlp.Wo.weight"),
                vec![h, inter],
                make_weights(s + 6, h * inter, 0.004),
            ));
        }

        let dtype_str = match dtype {
            DType::F32 => "F32",
            DType::BF16 => "BF16",
            DType::F16 => "F16",
        };
        let mut data_blob = Vec::new();
        let mut header_map = serde_json::Map::new();
        for (name, shape, values) in tensors {
            let start = data_blob.len() as u64;
            match dtype {
                DType::F32 => {
                    for v in values {
                        data_blob.extend_from_slice(&v.to_le_bytes());
                    }
                }
                DType::BF16 => {
                    for v in values {
                        data_blob.extend_from_slice(&f32_to_bf16(v).to_le_bytes());
                    }
                }
                DType::F16 => unreachable!("test uses F32 or BF16"),
            }
            let end = data_blob.len() as u64;
            header_map.insert(
                name,
                serde_json::json!({
                    "dtype": dtype_str,
                    "shape": shape,
                    "data_offsets": [start, end],
                }),
            );
        }

        let header_bytes = serde_json::to_vec(&serde_json::Value::Object(header_map)).unwrap();
        let mut file_bytes = Vec::with_capacity(8 + header_bytes.len() + data_blob.len());
        file_bytes.extend_from_slice(&(header_bytes.len() as u64).to_le_bytes());
        file_bytes.extend_from_slice(&header_bytes);
        file_bytes.extend_from_slice(&data_blob);
        file_bytes
    }

    #[test]
    fn gpu_wgsl_matches_cpu_modernbert_across_global_and_local_layers() {
        // Exercises:
        // - Odd non-tile-multiple dims & sequence lengths (batch=3, seq_len=19)
        // - Global layers (0, 3) AND local sliding-window layers (1, 2 with local_attention=6 -> half_window=3)
        // - Right-padded attention masks (tokens masked out must not alter unpadded output)
        // - BF16 SafeTensors decoding + Matryoshka truncation
        let cfg = ModernBertConfig {
            vocab_size: 128,
            hidden_size: 96,
            intermediate_size: 144,
            num_hidden_layers: 4,
            num_attention_heads: 3, // head_dim = 32
            max_position_embeddings: 64,
            norm_eps: 1e-5,
            global_attn_every_n_layers: 3,
            local_attention: 6,
            global_rope_theta: 160_000.0,
            local_rope_theta: Some(10_000.0),
            norm_bias: false,
            attention_bias: false,
            mlp_bias: false,
        };
        let bytes = build_synthetic_safetensors(&cfg, DType::BF16);

        let mut cpu_embedder = WgpuTextEmbedder::from_store(
            cfg.clone(),
            SafeTensorsStore::from_bytes(bytes.clone()).unwrap(),
            BEKKO_EMBED_DIM,
            false,
        )
        .expect("CPU embedder init");
        assert!(!cpu_embedder.is_gpu());

        let mut gpu_embedder = WgpuTextEmbedder::from_store(
            cfg.clone(),
            SafeTensorsStore::from_bytes(bytes).unwrap(),
            BEKKO_EMBED_DIM,
            true,
        )
        .expect("GPU/fallback embedder init");

        let input_ids = vec![
            vec![2, 11, 23, 37, 51, 67, 83, 97, 101, 113, 19, 41, 7, 13, 29, 43, 59, 71, 1],
            vec![2, 5, 17, 31, 47, 1],
            vec![2, 120, 44, 88, 9, 15, 22, 64, 99, 105, 1],
        ];
        let attention_mask: Vec<Vec<i64>> = input_ids.iter().map(|r| vec![1; r.len()]).collect();

        let cpu_f32 = cpu_embedder
            .embed_tokens_batch_f32(&input_ids, &attention_mask)
            .expect("CPU forward");
        let gpu_f32 = gpu_embedder
            .embed_tokens_batch_f32(&input_ids, &attention_mask)
            .expect("GPU forward");

        assert_eq!(cpu_f32.len(), 3);
        assert_eq!(gpu_f32.len(), 3);

        let mut max_diff = 0.0f32;
        for (b, (c_vec, g_vec)) in cpu_f32.iter().zip(gpu_f32.iter()).enumerate() {
            let norm: f32 = g_vec.iter().map(|&v| v * v).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-5, "row {b} not L2-normalized: norm={norm}");
            for d in 0..BEKKO_EMBED_DIM {
                let diff = (c_vec[d] - g_vec[d]).abs();
                if diff > max_diff {
                    max_diff = diff;
                }
            }
        }
        eprintln!(
            "synthetic ModernBERT parity: provider={} is_gpu={} max_abs_diff={max_diff:.3e}",
            gpu_embedder.provider(),
            gpu_embedder.is_gpu()
        );
        assert!(
            max_diff < 1e-4,
            "GPU WGSL diverged from CPU ModernBERT: max_abs_diff={max_diff}"
        );

        // Padding invariance: running row 1 alone (seq_len=6) must match row 1 inside the
        // seq_len=19 padded batch!
        let solo_f32 = gpu_embedder
            .embed_tokens_batch_f32(&[input_ids[1].clone()], &[attention_mask[1].clone()])
            .expect("solo forward");
        let pad_diff: f32 = solo_f32[0]
            .iter()
            .zip(gpu_f32[1].iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(
            pad_diff < 1e-5,
            "padded tokens leaked into row 1 embedding: max_diff={pad_diff}"
        );
    }

    #[test]
    fn head_dim_64_full_bekko_shape_gpu_matches_cpu() {
        // Exact bekko-embedding-v1-a8m hidden/head geometry (H=384, 6 heads, D=64, I=1152),
        // smaller vocab so the test runs in milliseconds.
        let cfg = ModernBertConfig {
            vocab_size: 256,
            hidden_size: 384,
            intermediate_size: 1152,
            num_hidden_layers: 4,
            num_attention_heads: 6,
            max_position_embeddings: 8192,
            norm_eps: 1e-5,
            global_attn_every_n_layers: 3,
            local_attention: 128,
            global_rope_theta: 160_000.0,
            local_rope_theta: Some(160_000.0),
            norm_bias: false,
            attention_bias: false,
            mlp_bias: false,
        };
        let bytes = build_synthetic_safetensors(&cfg, DType::BF16);
        let mut cpu = WgpuTextEmbedder::from_store(
            cfg.clone(),
            SafeTensorsStore::from_bytes(bytes.clone()).unwrap(),
            BEKKO_EMBED_DIM,
            false,
        )
        .unwrap();
        let mut gpu = WgpuTextEmbedder::from_store(
            cfg,
            SafeTensorsStore::from_bytes(bytes).unwrap(),
            BEKKO_EMBED_DIM,
            true,
        )
        .unwrap();

        let ids = vec![vec![2, 10, 20, 30, 40, 50, 60, 1], vec![2, 99, 150, 1]];
        let mask = vec![vec![1; 8], vec![1; 4]];

        let c_i8 = cpu.embed_tokens_batch(&ids, &mask).unwrap();
        let g_i8 = gpu.embed_tokens_batch(&ids, &mask).unwrap();
        let max_i8_diff = c_i8
            .iter()
            .flatten()
            .zip(g_i8.iter().flatten())
            .map(|(&a, &b)| (i16::from(a) - i16::from(b)).abs())
            .max()
            .unwrap_or(0);
        eprintln!(
            "bekko-geometry parity: provider={} is_gpu={} max_i8_diff={max_i8_diff}",
            gpu.provider(),
            gpu.is_gpu()
        );
        assert!(max_i8_diff <= 1, "i8 quantization diverged: max_i8_diff={max_i8_diff}");
    }

    #[test]
    fn safetensors_rejects_malformed_and_oob_headers() {
        assert!(SafeTensorsStore::from_bytes(vec![0; 4]).is_err());
        // Header claims 9999 bytes in a 16-byte buffer
        let mut bad = vec![0u8; 16];
        bad[..8].copy_from_slice(&9999u64.to_le_bytes());
        assert!(SafeTensorsStore::from_bytes(bad).is_err());

        // Header claims tensor ends past EOF
        let hdr = br#"{"t":{"dtype":"F32","shape":[4],"data_offsets":[0,16]}}"#;
        let mut trunc = Vec::new();
        trunc.extend_from_slice(&(hdr.len() as u64).to_le_bytes());
        trunc.extend_from_slice(hdr);
        trunc.extend_from_slice(&[0u8; 8]); // only 8 bytes, needs 16
        assert!(SafeTensorsStore::from_bytes(trunc).is_err());

        // Inverted offsets [16, 8] rejected
        let inv_hdr = br#"{"t":{"dtype":"F32","shape":[2],"data_offsets":[16,8]}}"#;
        let mut inv = Vec::new();
        inv.extend_from_slice(&(inv_hdr.len() as u64).to_le_bytes());
        inv.extend_from_slice(inv_hdr);
        inv.extend_from_slice(&[0u8; 32]);
        assert!(SafeTensorsStore::from_bytes(inv).is_err());

        // Shape/byte-size mismatch rejected
        let bad_sz_hdr = br#"{"t":{"dtype":"F32","shape":[5],"data_offsets":[0,16]}}"#;
        let mut bad_sz = Vec::new();
        bad_sz.extend_from_slice(&(bad_sz_hdr.len() as u64).to_le_bytes());
        bad_sz.extend_from_slice(bad_sz_hdr);
        bad_sz.extend_from_slice(&[0u8; 16]);
        assert!(SafeTensorsStore::from_bytes(bad_sz).is_err());
    }

    #[test]
    fn concurrent_safetensors_reads_and_out_of_range_token_ids_are_safe() {
        use std::sync::Arc;
        let cfg = ModernBertConfig {
            vocab_size: 32,
            hidden_size: 16,
            intermediate_size: 32,
            num_hidden_layers: 1,
            num_attention_heads: 2,
            max_position_embeddings: 32,
            norm_eps: 1e-5,
            global_attn_every_n_layers: 1,
            local_attention: 16,
            global_rope_theta: 10_000.0,
            local_rope_theta: None,
            norm_bias: false,
            attention_bias: false,
            mlp_bias: false,
        };
        let store = Arc::new(
            SafeTensorsStore::from_bytes(build_synthetic_safetensors(&cfg, DType::BF16)).unwrap(),
        );

        // Reject negative and out-of-range token IDs without panicking.
        assert!(store
            .gather_token_embeddings_f32("embeddings.tok_embeddings.weight", 32, 16, &[-1])
            .is_err());
        assert!(store
            .gather_token_embeddings_f32("embeddings.tok_embeddings.weight", 32, 16, &[32])
            .is_err());

        // Concurrent reads from 8 threads produce identical deterministic outputs.
        let reference = store
            .gather_token_embeddings_f32("embeddings.tok_embeddings.weight", 32, 16, &[31, 0, 15, 0, 7])
            .unwrap();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let s = Arc::clone(&store);
                let expected = reference.clone();
                std::thread::spawn(move || {
                    for _ in 0..32 {
                        let got = s
                            .gather_token_embeddings_f32(
                                "embeddings.tok_embeddings.weight",
                                32,
                                16,
                                &[31, 0, 15, 0, 7],
                            )
                            .unwrap();
                        assert_eq!(got, expected);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn all_zero_mask_and_growing_batch_sizes_never_nan_or_oob() {
        let cfg = ModernBertConfig {
            vocab_size: 64,
            hidden_size: 32,
            intermediate_size: 64,
            num_hidden_layers: 2,
            num_attention_heads: 2,
            max_position_embeddings: 64,
            norm_eps: 1e-5,
            global_attn_every_n_layers: 2,
            local_attention: 4,
            global_rope_theta: 10_000.0,
            local_rope_theta: Some(10_000.0),
            norm_bias: false,
            attention_bias: false,
            mlp_bias: false,
        };
        let bytes = build_synthetic_safetensors(&cfg, DType::F32);
        let mut embedder = WgpuTextEmbedder::from_store(
            cfg,
            SafeTensorsStore::from_bytes(bytes).unwrap(),
            BEKKO_EMBED_DIM,
            true,
        )
        .unwrap();

        // All-zero mask must yield exact zero vector with no NaNs.
        let zero_out = embedder
            .embed_tokens_batch_f32(&[vec![1, 2, 3]], &[vec![0, 0, 0]])
            .unwrap();
        assert!(zero_out[0].iter().all(|&v| v == 0.0));

        // Grow scratch buffers dynamically across multiple increasing batch*seq_len calls.
        for seq_len in [1usize, 7, 17, 33] {
            let ids = vec![vec![5i64; seq_len]; 5];
            let mask = vec![vec![1i64; seq_len]; 5];
            let out = embedder.embed_tokens_batch_f32(&ids, &mask).unwrap();
            assert_eq!(out.len(), 5);
            for row in &out {
                assert!(row.iter().all(|v| v.is_finite()));
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn small_test_cfg() -> ModernBertConfig {
        ModernBertConfig {
            vocab_size: 64,
            hidden_size: 32,
            intermediate_size: 64,
            num_hidden_layers: 2,
            num_attention_heads: 2,
            max_position_embeddings: 64,
            norm_eps: 1e-5,
            global_attn_every_n_layers: 2,
            local_attention: 4,
            global_rope_theta: 10_000.0,
            local_rope_theta: Some(10_000.0),
            norm_bias: false,
            attention_bias: false,
            mlp_bias: false,
        }
    }

    /// Indexing PDFs sends 16 long texts at once. The device refused such a batch: too many groups in one
    /// dimension, or buffers over its limit. The session then stayed on the processor.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn batches_beyond_the_device_limits_stay_on_the_gpu() {
        let cfg = ModernBertConfig {
            hidden_size: 64,
            intermediate_size: 1152,
            num_hidden_layers: 1,
            max_position_embeddings: 8192,
            ..small_test_cfg()
        };
        let bytes = build_synthetic_safetensors(&cfg, DType::F32);
        let load = |gpu| {
            let store = SafeTensorsStore::from_bytes(bytes.clone()).unwrap();
            WgpuTextEmbedder::from_store(cfg.clone(), store, BEKKO_EMBED_DIM, gpu).unwrap()
        };
        let (mut gpu, mut cpu) = (load(true), load(false));
        if !gpu.is_gpu() {
            return; // no graphics card here
        }
        // One text over 65535 groups (3640 tokens at this width), then a batch that must run in parts.
        for (rows, len) in [(1usize, 4000usize), (5, 4000)] {
            let ids: Vec<Vec<i64>> = (0..rows)
                .map(|r| (0..len).map(|t| ((t * 7 + r * 13) % 64) as i64).collect())
                .collect();
            let mask: Vec<Vec<i64>> = (0..rows).map(|r| vec![1; len - r * 100]).collect();
            let ids: Vec<Vec<i64>> =
                ids.into_iter().zip(&mask).map(|(i, m)| i[..m.len()].to_vec()).collect();
            let on_gpu = gpu.embed_tokens_batch_f32(&ids, &mask).unwrap();
            assert!(gpu.is_gpu(), "{rows} x {len} tokens fell back to the processor");
            let on_cpu = cpu.embed_tokens_batch_f32(&ids, &mask).unwrap();
            for (g, c) in on_gpu.iter().zip(&on_cpu) {
                let cos: f32 = g.iter().zip(c).map(|(a, b)| a * b).sum();
                assert!(cos > 0.999, "{rows} x {len}: cosine {cos}");
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gpu_fault_mid_run_timeout_and_device_lost_fall_back_to_cpu_cleanly() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        let cfg = small_test_cfg();
        let bytes = build_synthetic_safetensors(&cfg, DType::F32);
        let ids = vec![vec![1i64, 7, 13, 29], vec![2, 11, 19, 3]];
        let mask = vec![vec![1i64, 1, 1, 1], vec![1, 1, 1, 0]];

        let mut cpu_ref = WgpuTextEmbedder::from_store(
            cfg.clone(),
            SafeTensorsStore::from_bytes(bytes.clone()).unwrap(),
            BEKKO_EMBED_DIM,
            false,
        )
        .unwrap();
        let expected = cpu_ref.embed_tokens_batch_f32(&ids, &mask).unwrap();

        let faults = [
            gpu::TestGpuFault::MidRunError,
            gpu::TestGpuFault::Timeout(Duration::from_millis(15)),
            gpu::TestGpuFault::DeviceLost,
        ];

        for fault in faults {
            gpu::set_test_gpu_fault(None);
            let embedder = WgpuTextEmbedder::from_store(
                cfg.clone(),
                SafeTensorsStore::from_bytes(bytes.clone()).unwrap(),
                BEKKO_EMBED_DIM,
                true,
            )
            .unwrap();
            if !embedder.is_gpu() {
                // Headless CI machine without a hardware GPU adapter.
                return;
            }

            // Wrap in a Mutex (just like AppState's BEKKO_ENGINE) to verify zero panics & no lock poisoning.
            let locked = Mutex::new(embedder);
            gpu::set_test_gpu_fault(Some(fault));
            let t0 = Instant::now();
            let first = {
                let mut guard = locked.lock().expect("lock must not be poisoned");
                guard
                    .embed_tokens_batch_f32(&ids, &mask)
                    .expect("same request must succeed via CPU fallback")
            };
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "fault {fault:?} took too long ({:?})",
                t0.elapsed()
            );
            assert_eq!(first, expected, "same request under {fault:?} must match exact CPU output");

            // Later requests stay on the processor and the lock remains usable.
            let second = {
                let mut guard = locked.lock().expect("lock must remain usable after fallback");
                assert!(!guard.is_gpu(), "session must stay on processor after {fault:?}");
                assert_eq!(guard.provider(), "Processor");
                guard
                    .embed_tokens_batch_f32(&ids, &mask)
                    .expect("follow-up CPU request must succeed")
            };
            assert_eq!(second, expected);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gpu_wrong_self_test_falls_back_to_cpu_at_startup() {
        let cfg = small_test_cfg();
        let bytes = build_synthetic_safetensors(&cfg, DType::F32);
        let ids = vec![vec![1i64, 5, 9, 12]];
        let mask = vec![vec![1i64, 1, 1, 1]];

        let mut cpu_ref = WgpuTextEmbedder::from_store(
            cfg.clone(),
            SafeTensorsStore::from_bytes(bytes.clone()).unwrap(),
            BEKKO_EMBED_DIM,
            false,
        )
        .unwrap();
        let expected = cpu_ref.embed_tokens_batch_f32(&ids, &mask).unwrap();

        gpu::set_test_gpu_fault(Some(gpu::TestGpuFault::WrongSelfTest));
        let mut embedder = WgpuTextEmbedder::from_store(
            cfg,
            SafeTensorsStore::from_bytes(bytes).unwrap(),
            BEKKO_EMBED_DIM,
            true,
        )
        .unwrap();
        gpu::set_test_gpu_fault(None);

        assert!(
            !embedder.is_gpu(),
            "wrong GPU self-test output must reject GPU at startup"
        );
        assert_eq!(embedder.provider(), "Processor");
        let got = embedder.embed_tokens_batch_f32(&ids, &mask).unwrap();
        assert_eq!(got, expected);
    }
}
