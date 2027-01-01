//! Zero-unsafe `wgpu 30` custom WGSL compute engine for `ModernBertModel`.
//!
//! Uploads all transformer layer weights (~29 MiB F32 for `bekko-embedding-v1-a8m`) once to
//! immutable GPU storage buffers, reuses grow-only activation scratch buffers across calls,
//! encodes all 4 transformer layers + masked mean pooling into a single `CommandEncoder`,
//! and reads back only `[batch, out_dims]` floats (1 KiB per query).

use std::future::Future;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};

use crate::config::ModernBertConfig;
use crate::cpu::ModernBertWeights;
use crate::{BEKKO_EMBED_DIM, EmbedError, EmbedResult, normalize_l2_256};

const SHADER_SOURCE: &str = include_str!("shaders.wgsl");

/// Maximum wall-clock wait for a single GPU forward pass + staging map before failing over to CPU.
const GPU_READBACK_TIMEOUT: Duration = Duration::from_secs(30);

/// Test-only one-shot GPU fault injection to verify runtime fallback, timeouts, device-loss,
/// and startup self-test rejection without needing broken hardware.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum TestGpuFault {
    MidRunError,
    Timeout(Duration),
    DeviceLost,
    WrongSelfTest,
}

#[cfg(test)]
std::thread_local! {
    static TEST_GPU_FAULT: std::cell::Cell<Option<TestGpuFault>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_gpu_fault(fault: Option<TestGpuFault>) {
    TEST_GPU_FAULT.with(|cell| cell.set(fault));
}

#[cfg(test)]
fn take_test_gpu_fault() -> Option<TestGpuFault> {
    TEST_GPU_FAULT.with(|cell| cell.take())
}

/// Shared non-panicking error & device-lost recorder attached to a `wgpu::Device`.
struct GpuErrorState {
    device_lost: AtomicBool,
    last_error: Mutex<Option<String>>,
}

impl GpuErrorState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            device_lost: AtomicBool::new(false),
            last_error: Mutex::new(None),
        })
    }

    fn record_error(&self, msg: String) {
        let mut guard = self.last_error.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(msg);
        }
    }

    fn mark_lost(&self, msg: String) {
        self.device_lost.store(true, Ordering::Release);
        self.record_error(msg);
    }

    fn check(&self) -> EmbedResult<()> {
        if self.device_lost.load(Ordering::Acquire) {
            let detail = self
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_else(|| "graphics device was lost".to_owned());
            return Err(EmbedError::Runtime(detail));
        }
        let err = self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(msg) = err {
            return Err(EmbedError::Runtime(msg));
        }
        Ok(())
    }
}

fn friendly_adapter_label(info: &wgpu::AdapterInfo) -> String {
    let name = info.name.trim();
    if name.is_empty() {
        "Graphics card".to_owned()
    } else {
        name.to_owned()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LayerNormParams {
    rows: u32,
    hidden: u32,
    eps: f32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GemmParams {
    m: u32,
    n: u32,
    k: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RopeParams {
    total_tokens: u32,
    seq_len: u32,
    num_heads: u32,
    head_dim: u32,
    rope_theta: f32,
    _p0: u32,
    _p1: u32,
    _p2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AttnParams {
    batch: u32,
    seq_len: u32,
    num_heads: u32,
    head_dim: u32,
    half_window: u32,
    is_global: u32,
    scale: f32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GegluParams {
    total_tokens: u32,
    intermediate: u32,
    _p0: u32,
    _p1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PoolParams {
    batch: u32,
    seq_len: u32,
    hidden: u32,
    out_dims: u32,
}

struct GpuLayerBuffers {
    attn_norm: Option<wgpu::Buffer>,
    attn_wqkv: wgpu::Buffer,
    attn_wo: wgpu::Buffer,
    mlp_norm: wgpu::Buffer,
    mlp_wi: wgpu::Buffer,
    mlp_wo: wgpu::Buffer,
}

struct LayerBindGroups {
    attn_norm: Option<wgpu::BindGroup>,
    wqkv: wgpu::BindGroup,
    rope: wgpu::BindGroup,
    attn: wgpu::BindGroup,
    attn_wo: wgpu::BindGroup,
    mlp_norm: wgpu::BindGroup,
    mlp_wi: wgpu::BindGroup,
    geglu: wgpu::BindGroup,
    mlp_wo: wgpu::BindGroup,
}

struct ScratchBuffers {
    token_cap: usize,
    batch_cap: usize,
    out_dims: usize,
    // Retained for lifetime clarity alongside the cached bind groups below.
    #[allow(dead_code)]
    hidden_a: wgpu::Buffer,
    hidden_b: wgpu::Buffer,
    #[allow(dead_code)]
    qkv: wgpu::Buffer,
    #[allow(dead_code)]
    wi_buf: wgpu::Buffer,
    #[allow(dead_code)]
    geglu_buf: wgpu::Buffer,
    mask_buf: wgpu::Buffer,
    pooled: wgpu::Buffer,
    staging: wgpu::Buffer,
    emb_ln_bg: wgpu::BindGroup,
    layer_bgs: Vec<LayerBindGroups>,
    final_ln_bg: wgpu::BindGroup,
    pool_bg: wgpu::BindGroup,
}

fn create_wgpu_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    if let Some(backends) = wgpu::Backends::from_env() {
        desc.backends = backends;
    }
    desc.flags = wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL.with_env();
    wgpu::Instance::new(desc)
}

pub struct WgpuModernBertEngine {
    cfg: ModernBertConfig,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_label: String,
    uniform_align: usize,
    error_state: Arc<GpuErrorState>,
    /// The most tokens (rows * row length) one run may hold: its buffers must fit the device's limits.
    max_tokens: usize,

    ln_pipeline: wgpu::ComputePipeline,
    ln_bgl: wgpu::BindGroupLayout,
    gemm_pipeline: wgpu::ComputePipeline,
    gemm_bgl: wgpu::BindGroupLayout,
    rope_pipeline: wgpu::ComputePipeline,
    rope_bgl: wgpu::BindGroupLayout,
    attn_pipeline: wgpu::ComputePipeline,
    attn_bgl: wgpu::BindGroupLayout,
    geglu_pipeline: wgpu::ComputePipeline,
    geglu_bgl: wgpu::BindGroupLayout,
    pool_pipeline: wgpu::ComputePipeline,
    pool_bgl: wgpu::BindGroupLayout,

    emb_norm: wgpu::Buffer,
    layers: Vec<GpuLayerBuffers>,
    final_norm: wgpu::Buffer,

    uniform_buf: wgpu::Buffer,
    uniform_slots_cap: usize,
    scratch: Option<ScratchBuffers>,
}

impl WgpuModernBertEngine {
    /// Initialize a headless `wgpu 30` compute device, compile the 6 ModernBERT WGSL pipelines,
    /// and upload all transformer layer weights to GPU memory.
    pub fn new(cfg: ModernBertConfig, weights: &ModernBertWeights) -> EmbedResult<Self> {
        let setup = zn_gpu_lock::hold();
        let instance = create_wgpu_instance();
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|e| EmbedError::GpuUnavailable(format!("no wgpu adapter: {e}")))?;

        let info = adapter.get_info();
        if info.backend == wgpu::Backend::Noop || info.device_type == wgpu::DeviceType::Cpu {
            return Err(EmbedError::GpuUnavailable(format!(
                "skipping non-hardware wgpu adapter '{}' ({:?})",
                info.name, info.backend
            )));
        }
        let adapter_label = friendly_adapter_label(&info);
        let backend_name = info.backend;

        let adapter_limits = adapter.limits();
        let mut required_limits = wgpu::Limits::default();
        required_limits.max_storage_buffer_binding_size = required_limits
            .max_storage_buffer_binding_size
            .max(adapter_limits.max_storage_buffer_binding_size.min(256 * 1024 * 1024));
        required_limits.max_buffer_size = required_limits
            .max_buffer_size
            .max(adapter_limits.max_buffer_size.min(256 * 1024 * 1024));

        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("zinc-wgpu-embed"),
            required_features: wgpu::Features::empty(),
            required_limits,
            ..Default::default()
        }))
        .map_err(|e| EmbedError::GpuUnavailable(format!("wgpu request_device failed: {e}")))?;
        drop(setup);

        // Capture all driver/validation/OOM/device-lost errors without panicking.
        let error_state = GpuErrorState::new();
        {
            let err_state = Arc::clone(&error_state);
            device.on_uncaptured_error(Arc::new(move |err| {
                err_state.record_error(format!("graphics error: {err}"));
            }));
        }
        {
            let lost_state = Arc::clone(&error_state);
            device.set_device_lost_callback(move |reason, message| {
                lost_state.mark_lost(format!("graphics device lost ({reason:?}): {message}"));
            });
        }

        let limits = device.limits();
        let uniform_align = (limits.min_uniform_buffer_offset_alignment as usize).max(32);
        // The two widest buffers per token hold Q, K and V, and both halves of the MLP. Buffers grow in
        // powers of two. Beyond 16384 tokens a run only gets longer, not faster per token.
        let token_bytes = (3 * cfg.hidden_size).max(2 * cfg.intermediate_size) * size_of::<f32>();
        let buffer_bytes = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        let fits = (buffer_bytes as usize / token_bytes.max(1)).clamp(1, 16_384);
        let max_tokens = 1 << fits.ilog2();

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("zinc-modernbert-wgsl"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });

        let (ln_bgl, ln_pipeline) = create_pipeline(
            &device,
            &module,
            "layer_norm",
            &[
                bgl_storage(0, true),
                bgl_storage(1, true),
                bgl_storage(2, false),
                bgl_uniform_dynamic(3, std::mem::size_of::<LayerNormParams>()),
            ],
        );
        let (gemm_bgl, gemm_pipeline) = create_pipeline(
            &device,
            &module,
            "gemm",
            &[
                bgl_storage(0, true),
                bgl_storage(1, true),
                bgl_storage(2, false),
                bgl_uniform_dynamic(3, std::mem::size_of::<GemmParams>()),
            ],
        );
        let (rope_bgl, rope_pipeline) = create_pipeline(
            &device,
            &module,
            "rope_qkv_kernel",
            &[
                bgl_storage(0, false),
                bgl_uniform_dynamic(1, std::mem::size_of::<RopeParams>()),
            ],
        );
        let (attn_bgl, attn_pipeline) = create_pipeline(
            &device,
            &module,
            "flash_attention",
            &[
                bgl_storage(0, true),
                bgl_storage(1, true),
                bgl_storage(2, false),
                bgl_uniform_dynamic(3, std::mem::size_of::<AttnParams>()),
            ],
        );
        let (geglu_bgl, geglu_pipeline) = create_pipeline(
            &device,
            &module,
            "geglu",
            &[
                bgl_storage(0, true),
                bgl_storage(1, false),
                bgl_uniform_dynamic(2, std::mem::size_of::<GegluParams>()),
            ],
        );
        let (pool_bgl, pool_pipeline) = create_pipeline(
            &device,
            &module,
            "masked_mean_pool",
            &[
                bgl_storage(0, true),
                bgl_storage(1, true),
                bgl_storage(2, false),
                bgl_uniform_dynamic(3, std::mem::size_of::<PoolParams>()),
            ],
        );

        let emb_norm = upload_f32_storage(&device, &queue, "emb_norm", &weights.emb_norm);
        let final_norm = upload_f32_storage(&device, &queue, "final_norm", &weights.final_norm);
        let mut layers = Vec::with_capacity(weights.layers.len());
        for (idx, l) in weights.layers.iter().enumerate() {
            layers.push(GpuLayerBuffers {
                attn_norm: l.attn_norm.as_deref().map(|w| {
                    upload_f32_storage(&device, &queue, &format!("l{idx}_attn_norm"), w)
                }),
                attn_wqkv: upload_f32_storage(&device, &queue, &format!("l{idx}_wqkv"), &l.attn_wqkv),
                attn_wo: upload_f32_storage(&device, &queue, &format!("l{idx}_attn_wo"), &l.attn_wo),
                mlp_norm: upload_f32_storage(&device, &queue, &format!("l{idx}_mlp_norm"), &l.mlp_norm),
                mlp_wi: upload_f32_storage(&device, &queue, &format!("l{idx}_mlp_wi"), &l.mlp_wi),
                mlp_wo: upload_f32_storage(&device, &queue, &format!("l{idx}_mlp_wo"), &l.mlp_wo),
            });
        }

        // Total uniform slots needed per forward pass: 1 (emb) + 9*L + 2 (final + pool) + slack.
        let uniform_slots_cap = (weights.layers.len() * 10 + 8).max(32);
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("zinc-embed-uniforms"),
            size: (uniform_slots_cap * uniform_align) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        error_state.check()?;

        log::info!(
            "zn-wgpu-embed: initialized {} ({:?}, {} layers, hidden={}, intermediate={})",
            adapter_label,
            backend_name,
            cfg.num_hidden_layers,
            cfg.hidden_size,
            cfg.intermediate_size
        );

        Ok(Self {
            cfg,
            device,
            queue,
            adapter_label,
            uniform_align,
            error_state,
            max_tokens,
            ln_pipeline,
            ln_bgl,
            gemm_pipeline,
            gemm_bgl,
            rope_pipeline,
            rope_bgl,
            attn_pipeline,
            attn_bgl,
            geglu_pipeline,
            geglu_bgl,
            pool_pipeline,
            pool_bgl,
            emb_norm,
            layers,
            final_norm,
            uniform_buf,
            uniform_slots_cap,
            scratch: None,
        })
    }

    pub fn adapter_label(&self) -> &str {
        &self.adapter_label
    }

    /// Execute the full ModernBERT forward pass on GPU and return L2-normalized Matryoshka-256 vectors.
    /// A batch too large for the device runs in parts.
    pub fn forward_pooled_256(
        &mut self,
        token_embeds: &[f32],
        mask: &[u32],
        batch: usize,
        seq_len: usize,
        out_dims: usize,
    ) -> EmbedResult<Vec<[f32; BEKKO_EMBED_DIM]>> {
        let rows = (self.max_tokens / seq_len.max(1)).max(1);
        let row_embeds = seq_len * self.cfg.hidden_size;
        let mut out = Vec::with_capacity(batch);
        for start in (0..batch).step_by(rows) {
            let end = (start + rows).min(batch);
            out.extend(self.run(
                &token_embeds[start * row_embeds..end * row_embeds],
                &mask[start * seq_len..end * seq_len],
                end - start,
                seq_len,
                out_dims,
            )?);
        }
        Ok(out)
    }

    fn run(
        &mut self,
        token_embeds: &[f32],
        mask: &[u32],
        batch: usize,
        seq_len: usize,
        out_dims: usize,
    ) -> EmbedResult<Vec<[f32; BEKKO_EMBED_DIM]>> {
        self.error_state.check()?;
        let total_tokens = batch
            .checked_mul(seq_len)
            .ok_or_else(|| EmbedError::InvalidInput("batch * seq_len overflow".to_owned()))?;
        let h = self.cfg.hidden_size;
        let inter = self.cfg.intermediate_size;
        let num_heads = self.cfg.num_attention_heads;
        let head_dim = self.cfg.head_dim();
        let trunc = out_dims.min(h).min(BEKKO_EMBED_DIM);

        self.ensure_scratch(total_tokens, batch, trunc);
        let scratch = self
            .scratch
            .as_ref()
            .ok_or_else(|| EmbedError::Runtime("scratch buffers not initialized".to_owned()))?;

        // Upload token embeddings (to hidden_b) and mask once before encoding the command buffer.
        self.queue
            .write_buffer(&scratch.hidden_b, 0, bytemuck::cast_slice(token_embeds));
        self.queue
            .write_buffer(&scratch.mask_buf, 0, bytemuck::cast_slice(mask));

        // Pack all per-dispatch uniform parameter blocks into one aligned staging vector.
        let mut uniform_stage = UniformArena::new(self.uniform_align, self.uniform_slots_cap);

        let u_emb_ln = uniform_stage.push(&LayerNormParams {
            rows: total_tokens as u32,
            hidden: h as u32,
            eps: self.cfg.norm_eps,
            _pad: 0,
        })?;

        struct LayerOffsets {
            attn_norm: Option<u32>,
            wqkv: u32,
            rope: u32,
            attn: u32,
            attn_wo: u32,
            mlp_norm: u32,
            mlp_wi: u32,
            geglu: u32,
            mlp_wo: u32,
        }

        let mut layer_offsets = Vec::with_capacity(self.layers.len());
        for (idx, layer) in self.layers.iter().enumerate() {
            let attn_norm = if layer.attn_norm.is_some() {
                Some(uniform_stage.push(&LayerNormParams {
                    rows: total_tokens as u32,
                    hidden: h as u32,
                    eps: self.cfg.norm_eps,
                    _pad: 0,
                })?)
            } else {
                None
            };
            let wqkv = uniform_stage.push(&GemmParams {
                m: total_tokens as u32,
                n: (3 * h) as u32,
                k: h as u32,
                flags: 0,
            })?;
            let rope = uniform_stage.push(&RopeParams {
                total_tokens: total_tokens as u32,
                seq_len: seq_len as u32,
                num_heads: num_heads as u32,
                head_dim: head_dim as u32,
                rope_theta: self.cfg.layer_rope_theta(idx),
                _p0: 0,
                _p1: 0,
                _p2: 0,
            })?;
            let attn = uniform_stage.push(&AttnParams {
                batch: batch as u32,
                seq_len: seq_len as u32,
                num_heads: num_heads as u32,
                head_dim: head_dim as u32,
                half_window: self.cfg.half_window() as u32,
                is_global: u32::from(self.cfg.is_global_layer(idx)),
                scale: 1.0 / (head_dim as f32).sqrt(),
                _pad: 0,
            })?;
            let attn_wo = uniform_stage.push(&GemmParams {
                m: total_tokens as u32,
                n: h as u32,
                k: h as u32,
                flags: 1, // add residual into hidden_a
            })?;
            let mlp_norm = uniform_stage.push(&LayerNormParams {
                rows: total_tokens as u32,
                hidden: h as u32,
                eps: self.cfg.norm_eps,
                _pad: 0,
            })?;
            let mlp_wi = uniform_stage.push(&GemmParams {
                m: total_tokens as u32,
                n: (2 * inter) as u32,
                k: h as u32,
                flags: 0,
            })?;
            let geglu = uniform_stage.push(&GegluParams {
                total_tokens: total_tokens as u32,
                intermediate: inter as u32,
                _p0: 0,
                _p1: 0,
            })?;
            let mlp_wo = uniform_stage.push(&GemmParams {
                m: total_tokens as u32,
                n: h as u32,
                k: inter as u32,
                flags: 1, // add residual into hidden_a
            })?;
            layer_offsets.push(LayerOffsets {
                attn_norm,
                wqkv,
                rope,
                attn,
                attn_wo,
                mlp_norm,
                mlp_wi,
                geglu,
                mlp_wo,
            });
        }

        let u_final_ln = uniform_stage.push(&LayerNormParams {
            rows: total_tokens as u32,
            hidden: h as u32,
            eps: self.cfg.norm_eps,
            _pad: 0,
        })?;
        let u_pool = uniform_stage.push(&PoolParams {
            batch: batch as u32,
            seq_len: seq_len as u32,
            hidden: h as u32,
            out_dims: trunc as u32,
        })?;

        self.queue
            .write_buffer(&self.uniform_buf, 0, uniform_stage.as_bytes());

        // Encode the entire forward pass in a single command buffer.
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("zinc-modernbert-forward"),
            });

        // 1. Embeddings LayerNorm: hidden_b -> hidden_a
        dispatch_1d(
            &mut encoder,
            &self.ln_pipeline,
            &scratch.emb_ln_bg,
            u_emb_ln,
            total_tokens as u32,
        );

        // 2. Encoder layers
        let rope_groups = ((total_tokens * num_heads * (head_dim / 2)) as u32).div_ceil(64);
        let geglu_groups = ((total_tokens * inter) as u32).div_ceil(64);

        for (bg, off) in scratch.layer_bgs.iter().zip(layer_offsets.iter()) {
            if let (Some(attn_norm_bg), Some(u_off)) = (&bg.attn_norm, off.attn_norm) {
                dispatch_1d(
                    &mut encoder,
                    &self.ln_pipeline,
                    attn_norm_bg,
                    u_off,
                    total_tokens as u32,
                );
            }

            // QKV projection -> qkv
            dispatch_2d(
                &mut encoder,
                &self.gemm_pipeline,
                &bg.wqkv,
                off.wqkv,
                ((3 * h) as u32).div_ceil(16),
                (total_tokens as u32).div_ceil(16),
            );

            // In-place RoPE on Q and K
            dispatch_wide(&mut encoder, &self.rope_pipeline, &bg.rope, off.rope, rope_groups);

            // FlashAttention: qkv + mask -> hidden_b
            dispatch_3d(
                &mut encoder,
                &self.attn_pipeline,
                &bg.attn,
                off.attn,
                seq_len as u32,
                num_heads as u32,
                batch as u32,
            );

            // Attention Wo + residual add into hidden_a
            dispatch_2d(
                &mut encoder,
                &self.gemm_pipeline,
                &bg.attn_wo,
                off.attn_wo,
                (h as u32).div_ceil(16),
                (total_tokens as u32).div_ceil(16),
            );

            // MLP LayerNorm: hidden_a -> hidden_b
            dispatch_1d(
                &mut encoder,
                &self.ln_pipeline,
                &bg.mlp_norm,
                off.mlp_norm,
                total_tokens as u32,
            );

            // MLP Wi: hidden_b -> wi_buf
            dispatch_2d(
                &mut encoder,
                &self.gemm_pipeline,
                &bg.mlp_wi,
                off.mlp_wi,
                ((2 * inter) as u32).div_ceil(16),
                (total_tokens as u32).div_ceil(16),
            );

            // Fused GeGLU: wi_buf -> geglu_buf
            dispatch_wide(
                &mut encoder,
                &self.geglu_pipeline,
                &bg.geglu,
                off.geglu,
                geglu_groups,
            );

            // MLP Wo + residual add into hidden_a
            dispatch_2d(
                &mut encoder,
                &self.gemm_pipeline,
                &bg.mlp_wo,
                off.mlp_wo,
                (h as u32).div_ceil(16),
                (total_tokens as u32).div_ceil(16),
            );
        }

        // 3. Final LayerNorm: hidden_a -> hidden_b
        dispatch_1d(
            &mut encoder,
            &self.ln_pipeline,
            &scratch.final_ln_bg,
            u_final_ln,
            total_tokens as u32,
        );

        // 4. Masked mean pool -> pooled [batch, trunc]
        {
            let pool_groups = ((batch * trunc) as u32).div_ceil(64);
            dispatch_1d(
                &mut encoder,
                &self.pool_pipeline,
                &scratch.pool_bg,
                u_pool,
                pool_groups,
            );
        }

        let readback_bytes = (batch * trunc * std::mem::size_of::<f32>()) as u64;
        encoder.copy_buffer_to_buffer(&scratch.pooled, 0, &scratch.staging, 0, readback_bytes);

        let submission = self.queue.submit(std::iter::once(encoder.finish()));

        #[cfg(test)]
        let injected_fault = take_test_gpu_fault();
        #[cfg(test)]
        match injected_fault {
            Some(TestGpuFault::MidRunError) => {
                self.error_state
                    .record_error("injected mid-run GPU validation error".to_owned());
            }
            Some(TestGpuFault::DeviceLost) => {
                self.error_state
                    .mark_lost("injected graphics device lost".to_owned());
            }
            _ => {}
        }

        #[cfg(test)]
        let timeout = match injected_fault {
            Some(TestGpuFault::Timeout(d)) => d,
            _ => GPU_READBACK_TIMEOUT,
        };
        #[cfg(not(test))]
        let timeout = GPU_READBACK_TIMEOUT;

        #[cfg(test)]
        let simulate_stuck_map = matches!(injected_fault, Some(TestGpuFault::Timeout(_)));
        #[cfg(not(test))]
        let simulate_stuck_map = false;

        // Map only the tiny [batch, trunc] staging slice. On any error/timeout, drop
        // `self.scratch` so a pending or mapped staging buffer is never reused.
        let device = &self.device;
        let error_state = &self.error_state;
        let pooled_res: EmbedResult<Vec<f32>> = (|| {
            // A refused submission says why here; waiting for it would only say that it does not exist.
            error_state.check()?;
            let slice = scratch.staging.slice(..readback_bytes);
            let ready =
                Arc::new((Mutex::new(None::<Result<(), wgpu::BufferAsyncError>>), Condvar::new()));
            if !simulate_stuck_map {
                let ready_cb = Arc::clone(&ready);
                slice.map_async(wgpu::MapMode::Read, move |res| {
                    if let Ok(mut guard) = ready_cb.0.lock() {
                        *guard = Some(res);
                        ready_cb.1.notify_all();
                    }
                });
            }
            let deadline = Instant::now() + timeout;
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(timeout),
                })
                .map_err(|err| {
                    EmbedError::Runtime(format!("graphics device wait timed out or failed: {err}"))
                })?;
            error_state.check()?;

            let map_res = {
                let (lock, cv) = &*ready;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                while guard.is_none() {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(EmbedError::Runtime(format!(
                            "graphics readback timed out after {}ms",
                            timeout.as_millis()
                        )));
                    }
                    let (next_guard, wait_res) = cv
                        .wait_timeout(guard, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next_guard;
                    if wait_res.timed_out() && guard.is_none() {
                        return Err(EmbedError::Runtime(format!(
                            "graphics readback timed out after {}ms",
                            timeout.as_millis()
                        )));
                    }
                }
                guard.take()
            };
            error_state.check()?;
            match map_res {
                Some(Ok(())) => {}
                Some(Err(e)) => {
                    return Err(EmbedError::Runtime(format!("wgpu buffer map failed: {e}")));
                }
                None => {
                    return Err(EmbedError::Runtime(
                        "wgpu buffer map did not complete".to_owned(),
                    ));
                }
            }

            let data = match slice.get_mapped_range() {
                Ok(mapped) => bytemuck::cast_slice::<u8, f32>(&mapped).to_vec(),
                Err(e) => {
                    scratch.staging.unmap();
                    return Err(EmbedError::Runtime(format!(
                        "wgpu get_mapped_range failed: {e}"
                    )));
                }
            };
            scratch.staging.unmap();
            error_state.check()?;
            Ok(data)
        })();

        #[cfg_attr(not(test), allow(unused_mut))]
        let mut pooled_f32 = match pooled_res {
            Ok(data) => data,
            Err(err) => {
                self.scratch = None;
                return Err(err);
            }
        };

        #[cfg(test)]
        if matches!(injected_fault, Some(TestGpuFault::WrongSelfTest)) {
            for v in &mut pooled_f32 {
                *v = -*v;
            }
        }

        let mut results = Vec::with_capacity(batch);
        for b in 0..batch {
            let row = &pooled_f32[b * trunc..(b + 1) * trunc];
            if row.iter().any(|v| !v.is_finite()) {
                return Err(EmbedError::Runtime(
                    "graphics compute produced non-finite embedding values".to_owned(),
                ));
            }
            results.push(normalize_l2_256(row));
        }
        Ok(results)
    }

    fn ensure_scratch(&mut self, total_tokens: usize, batch: usize, out_dims: usize) {
        let needs_realloc = match &self.scratch {
            Some(s) => s.token_cap < total_tokens || s.batch_cap < batch || s.out_dims < out_dims,
            None => true,
        };
        if !needs_realloc {
            return;
        }
        let token_cap = total_tokens.next_power_of_two().max(64);
        let batch_cap = batch.next_power_of_two().max(4);
        let h = self.cfg.hidden_size;
        let inter = self.cfg.intermediate_size;
        let f32_bytes = std::mem::size_of::<f32>() as u64;
        let rw = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;

        let make_rw = |label: &str, elems: usize| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: ((elems.max(1)) as u64) * f32_bytes,
                usage: rw,
                mapped_at_creation: false,
            })
        };

        let hidden_a = make_rw("zinc-embed-hidden-a", token_cap * h);
        let hidden_b = make_rw("zinc-embed-hidden-b", token_cap * h);
        let qkv = make_rw("zinc-embed-qkv", token_cap * 3 * h);
        let wi_buf = make_rw("zinc-embed-wi", token_cap * 2 * inter);
        let geglu_buf = make_rw("zinc-embed-geglu", token_cap * inter);
        let mask_buf = make_rw("zinc-embed-mask", token_cap);

        let pooled_size = ((batch_cap * out_dims).max(1) as u64) * f32_bytes;
        let pooled = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("zinc-embed-pooled"),
            size: pooled_size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("zinc-embed-staging"),
            size: pooled_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let emb_ln_bg = make_bind_group_3s_1u(
            &self.device,
            &self.ln_bgl,
            &hidden_b,
            &self.emb_norm,
            &hidden_a,
            &self.uniform_buf,
            std::mem::size_of::<LayerNormParams>(),
        );

        let mut layer_bgs = Vec::with_capacity(self.layers.len());
        for layer in &self.layers {
            let attn_norm = layer.attn_norm.as_ref().map(|w_norm| {
                make_bind_group_3s_1u(
                    &self.device,
                    &self.ln_bgl,
                    &hidden_a,
                    w_norm,
                    &hidden_b,
                    &self.uniform_buf,
                    std::mem::size_of::<LayerNormParams>(),
                )
            });
            let attn_in_buf = if layer.attn_norm.is_some() {
                &hidden_b
            } else {
                &hidden_a
            };
            let wqkv = make_bind_group_3s_1u(
                &self.device,
                &self.gemm_bgl,
                attn_in_buf,
                &layer.attn_wqkv,
                &qkv,
                &self.uniform_buf,
                std::mem::size_of::<GemmParams>(),
            );
            let rope = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.rope_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: qkv.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: uniform_binding(
                            &self.uniform_buf,
                            std::mem::size_of::<RopeParams>(),
                        ),
                    },
                ],
            });
            let attn = make_bind_group_3s_1u(
                &self.device,
                &self.attn_bgl,
                &qkv,
                &mask_buf,
                &hidden_b,
                &self.uniform_buf,
                std::mem::size_of::<AttnParams>(),
            );
            let attn_wo = make_bind_group_3s_1u(
                &self.device,
                &self.gemm_bgl,
                &hidden_b,
                &layer.attn_wo,
                &hidden_a,
                &self.uniform_buf,
                std::mem::size_of::<GemmParams>(),
            );
            let mlp_norm = make_bind_group_3s_1u(
                &self.device,
                &self.ln_bgl,
                &hidden_a,
                &layer.mlp_norm,
                &hidden_b,
                &self.uniform_buf,
                std::mem::size_of::<LayerNormParams>(),
            );
            let mlp_wi = make_bind_group_3s_1u(
                &self.device,
                &self.gemm_bgl,
                &hidden_b,
                &layer.mlp_wi,
                &wi_buf,
                &self.uniform_buf,
                std::mem::size_of::<GemmParams>(),
            );
            let geglu = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.geglu_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wi_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: geglu_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uniform_binding(
                            &self.uniform_buf,
                            std::mem::size_of::<GegluParams>(),
                        ),
                    },
                ],
            });
            let mlp_wo = make_bind_group_3s_1u(
                &self.device,
                &self.gemm_bgl,
                &geglu_buf,
                &layer.mlp_wo,
                &hidden_a,
                &self.uniform_buf,
                std::mem::size_of::<GemmParams>(),
            );
            layer_bgs.push(LayerBindGroups {
                attn_norm,
                wqkv,
                rope,
                attn,
                attn_wo,
                mlp_norm,
                mlp_wi,
                geglu,
                mlp_wo,
            });
        }

        let final_ln_bg = make_bind_group_3s_1u(
            &self.device,
            &self.ln_bgl,
            &hidden_a,
            &self.final_norm,
            &hidden_b,
            &self.uniform_buf,
            std::mem::size_of::<LayerNormParams>(),
        );
        let pool_bg = make_bind_group_3s_1u(
            &self.device,
            &self.pool_bgl,
            &hidden_b,
            &mask_buf,
            &pooled,
            &self.uniform_buf,
            std::mem::size_of::<PoolParams>(),
        );

        self.scratch = Some(ScratchBuffers {
            token_cap,
            batch_cap,
            out_dims,
            hidden_a,
            hidden_b,
            qkv,
            wi_buf,
            geglu_buf,
            mask_buf,
            pooled,
            staging,
            emb_ln_bg,
            layer_bgs,
            final_ln_bg,
            pool_bg,
        });
    }
}

struct UniformArena {
    align: usize,
    max_slots: usize,
    used_slots: usize,
    bytes: Vec<u8>,
}

impl UniformArena {
    fn new(align: usize, max_slots: usize) -> Self {
        Self {
            align,
            max_slots,
            used_slots: 0,
            bytes: vec![0u8; align * max_slots],
        }
    }

    fn push<T: Pod>(&mut self, value: &T) -> EmbedResult<u32> {
        if self.used_slots >= self.max_slots {
            return Err(EmbedError::Runtime("uniform slot arena exhausted".to_owned()));
        }
        let raw = bytemuck::bytes_of(value);
        if raw.len() > self.align {
            return Err(EmbedError::Runtime(format!(
                "uniform struct size ({}) exceeds alignment ({})",
                raw.len(),
                self.align
            )));
        }
        let offset = self.used_slots * self.align;
        self.bytes[offset..offset + raw.len()].copy_from_slice(raw);
        self.used_slots += 1;
        Ok(offset as u32)
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.used_slots * self.align]
    }
}

fn bgl_storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn bgl_uniform_dynamic(binding: u32, min_size: usize) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: NonZeroU64::new(min_size as u64),
        },
        count: None,
    }
}

fn uniform_binding(buf: &wgpu::Buffer, size: usize) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer: buf,
        offset: 0,
        size: NonZeroU64::new(size as u64),
    })
}

fn create_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry_point: &str,
    entries: &[wgpu::BindGroupLayoutEntry],
) -> (wgpu::BindGroupLayout, wgpu::ComputePipeline) {
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(entry_point),
        entries,
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(entry_point),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry_point),
        layout: Some(&layout),
        module,
        entry_point: Some(entry_point),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    (bgl, pipeline)
}

fn make_bind_group_3s_1u(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    b0: &wgpu::Buffer,
    b1: &wgpu::Buffer,
    b2: &wgpu::Buffer,
    uniform_buf: &wgpu::Buffer,
    uniform_size: usize,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: b0.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: b1.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: b2.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: uniform_binding(uniform_buf, uniform_size),
            },
        ],
    })
}

fn upload_f32_storage(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    data: &[f32],
) -> wgpu::Buffer {
    let bytes = bytemuck::cast_slice(data);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (bytes.len().max(4)) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if !bytes.is_empty() {
        queue.write_buffer(&buf, 0, bytes);
    }
    buf
}

fn dispatch_1d(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    bg: &wgpu::BindGroup,
    dyn_offset: u32,
    groups_x: u32,
) {
    dispatch_3d(encoder, pipeline, bg, dyn_offset, groups_x.max(1), 1, 1);
}

/// Like [`dispatch_1d`] for more groups than one dimension may have. The shader must add `gid.y * WIDE_ROW`.
fn dispatch_wide(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    bg: &wgpu::BindGroup,
    dyn_offset: u32,
    groups: u32,
) {
    // WebGPU's guaranteed limit, and the one wgpu asks for by default.
    const MAX_GROUPS: u32 = 65_535;
    dispatch_2d(
        encoder,
        pipeline,
        bg,
        dyn_offset,
        groups.min(MAX_GROUPS),
        groups.div_ceil(MAX_GROUPS),
    );
}

fn dispatch_2d(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    bg: &wgpu::BindGroup,
    dyn_offset: u32,
    groups_x: u32,
    groups_y: u32,
) {
    dispatch_3d(
        encoder,
        pipeline,
        bg,
        dyn_offset,
        groups_x.max(1),
        groups_y.max(1),
        1,
    );
}

fn dispatch_3d(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    bg: &wgpu::BindGroup,
    dyn_offset: u32,
    groups_x: u32,
    groups_y: u32,
    groups_z: u32,
) {
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bg, &[dyn_offset]);
    pass.dispatch_workgroups(groups_x.max(1), groups_y.max(1), groups_z.max(1));
}

/// Minimal safe `block_on` for one-shot `wgpu` adapter/device futures (zero extra crates).
fn block_on<F: Future>(future: F) -> F::Output {
    struct FlagWaker {
        ready: Mutex<bool>,
        cv: Condvar,
    }
    impl std::task::Wake for FlagWaker {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
            *ready = true;
            self.cv.notify_all();
        }
    }
    let flag = Arc::new(FlagWaker {
        ready: Mutex::new(false),
        cv: Condvar::new(),
    });
    let waker = std::task::Waker::from(Arc::clone(&flag));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        let mut ready = flag.ready.lock().unwrap_or_else(|e| e.into_inner());
        while !*ready {
            ready = flag.cv.wait(ready).unwrap_or_else(|e| e.into_inner());
        }
        *ready = false;
    }
}
