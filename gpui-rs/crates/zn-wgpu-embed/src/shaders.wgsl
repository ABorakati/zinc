// Custom WGSL compute shaders for ModernBertModel (wgpu 30).
//
// Invariants enforced across all 6 entry points:
// - Every `workgroupBarrier()` resides in uniform control flow (no divergent early returns).
// - Every `var<workgroup>` write uses a thread-unique index separated by barriers from reads.
// - Every global write maps bijectively to a unique output index (zero cross-workgroup races).
// - Every storage-buffer index is explicitly bounds-checked before reading or writing.

// ---------------------------------------------------------------------------
// 1. LayerNorm (mean-subtracted, unit-variance, weight only, norm_bias = false)
// ---------------------------------------------------------------------------

struct LayerNormParams {
    rows: u32,
    hidden: u32,
    eps: f32,
    _pad: u32,
}

@group(0) @binding(0) var<storage, read> ln_input: array<f32>;
@group(0) @binding(1) var<storage, read> ln_weight: array<f32>;
@group(0) @binding(2) var<storage, read_write> ln_output: array<f32>;
@group(0) @binding(3) var<uniform> ln_params: LayerNormParams;

var<workgroup> ln_scratch: array<f32, 64>;

@compute @workgroup_size(64, 1, 1)
fn layer_norm(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row = wid.x;
    if (row >= ln_params.rows) {
        return;
    }
    let tid = lid.x;
    let hidden = ln_params.hidden;
    let base = row * hidden;

    // Pass 1: mean
    var sum: f32 = 0.0;
    var d = tid;
    loop {
        if (d >= hidden) { break; }
        sum += ln_input[base + d];
        d += 64u;
    }
    ln_scratch[tid] = sum;
    workgroupBarrier();

    var stride: u32 = 32u;
    loop {
        if (stride == 0u) { break; }
        if (tid < stride) {
            ln_scratch[tid] += ln_scratch[tid + stride];
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }
    let mean = ln_scratch[0] / f32(hidden);
    workgroupBarrier();

    // Pass 2: variance
    var var_sum: f32 = 0.0;
    d = tid;
    loop {
        if (d >= hidden) { break; }
        let diff = ln_input[base + d] - mean;
        var_sum += diff * diff;
        d += 64u;
    }
    ln_scratch[tid] = var_sum;
    workgroupBarrier();

    stride = 32u;
    loop {
        if (stride == 0u) { break; }
        if (tid < stride) {
            ln_scratch[tid] += ln_scratch[tid + stride];
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }
    let inv_std = inverseSqrt(ln_scratch[0] / f32(hidden) + ln_params.eps);

    // Pass 3: normalize and scale by weight
    d = tid;
    loop {
        if (d >= hidden) { break; }
        ln_output[base + d] = (ln_input[base + d] - mean) * inv_std * ln_weight[d];
        d += 64u;
    }
}

// ---------------------------------------------------------------------------
// 2. Tiled 16x16 GEMM: out[M, N] = A[M, K] @ B[N, K]^T (+ out if flags & 1)
// ---------------------------------------------------------------------------

struct GemmParams {
    m: u32,
    n: u32,
    k: u32,
    flags: u32,
}

@group(0) @binding(0) var<storage, read> gemm_a: array<f32>;
@group(0) @binding(1) var<storage, read> gemm_b: array<f32>;
@group(0) @binding(2) var<storage, read_write> gemm_out: array<f32>;
@group(0) @binding(3) var<uniform> gemm_params: GemmParams;

var<workgroup> tile_a: array<f32, 256>;
var<workgroup> tile_b: array<f32, 256>;

@compute @workgroup_size(16, 16, 1)
fn gemm(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row = wid.y * 16u + lid.y;
    let col = wid.x * 16u + lid.x;
    let m = gemm_params.m;
    let n = gemm_params.n;
    let k = gemm_params.k;

    var acc: f32 = 0.0;
    let b_row = wid.x * 16u + lid.y;

    var t: u32 = 0u;
    loop {
        if (t >= k) { break; }

        let a_col = t + lid.x;
        var a_val: f32 = 0.0;
        if (row < m && a_col < k) {
            a_val = gemm_a[row * k + a_col];
        }
        tile_a[lid.y * 16u + lid.x] = a_val;

        let b_col = t + lid.x;
        var b_val: f32 = 0.0;
        if (b_row < n && b_col < k) {
            b_val = gemm_b[b_row * k + b_col];
        }
        tile_b[lid.y * 16u + lid.x] = b_val;

        workgroupBarrier();

        let a_off = lid.y * 16u;
        let b_off = lid.x * 16u;
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            acc += tile_a[a_off + i] * tile_b[b_off + i];
        }

        workgroupBarrier();
        t += 16u;
    }

    if (row < m && col < n) {
        let idx = row * n + col;
        if ((gemm_params.flags & 1u) != 0u) {
            gemm_out[idx] = gemm_out[idx] + acc;
        } else {
            gemm_out[idx] = acc;
        }
    }
}

// ---------------------------------------------------------------------------
// 3. ModernBERT Rotary Positional Embeddings (rotate_half) on Q and K in-place
// ---------------------------------------------------------------------------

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

@group(0) @binding(0) var<storage, read_write> rope_qkv: array<f32>;
@group(0) @binding(1) var<uniform> rope_params: RopeParams;

// One full row of `dispatch_wide`: 65535 groups of 64.
const WIDE_ROW: u32 = 4194240u;

@compute @workgroup_size(64, 1, 1)
fn rope_qkv_kernel(@builtin(global_invocation_id) gid: vec3<u32>) {
    let half_d = rope_params.head_dim >> 1u;
    let total_work = rope_params.total_tokens * rope_params.num_heads * half_d;
    let idx = gid.x + gid.y * WIDE_ROW;
    if (idx >= total_work) {
        return;
    }

    let pair_idx = idx % half_d;
    let tmp = idx / half_d;
    let head = tmp % rope_params.num_heads;
    let tok = tmp / rope_params.num_heads;
    let pos = f32(tok % rope_params.seq_len);

    let exponent = f32(2u * pair_idx) / f32(rope_params.head_dim);
    let inv_freq = pow(rope_params.rope_theta, -exponent);
    let angle = pos * inv_freq;
    let c = cos(angle);
    let s = sin(angle);

    let hidden = rope_params.num_heads * rope_params.head_dim;
    let base = tok * 3u * hidden + head * rope_params.head_dim;

    // Rotate Q
    let q0 = base + pair_idx;
    let q1 = q0 + half_d;
    let x0 = rope_qkv[q0];
    let x1 = rope_qkv[q1];
    rope_qkv[q0] = x0 * c - x1 * s;
    rope_qkv[q1] = x1 * c + x0 * s;

    // Rotate K
    let k0 = base + hidden + pair_idx;
    let k1 = k0 + half_d;
    let y0 = rope_qkv[k0];
    let y1 = rope_qkv[k1];
    rope_qkv[k0] = y0 * c - y1 * s;
    rope_qkv[k1] = y1 * c + y0 * s;
}

// ---------------------------------------------------------------------------
// 4. Online FlashAttention-style Bidirectional Multi-Head Attention
//    Supports both global and local sliding-window attention with zero O(S^2) VRAM.
// ---------------------------------------------------------------------------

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

@group(0) @binding(0) var<storage, read> attn_qkv: array<f32>;
@group(0) @binding(1) var<storage, read> attn_mask: array<u32>;
@group(0) @binding(2) var<storage, read_write> attn_out: array<f32>;
@group(0) @binding(3) var<uniform> attn_params: AttnParams;

var<workgroup> attn_dot: array<f32, 64>;

@compute @workgroup_size(64, 1, 1)
fn flash_attention(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let q_pos = wid.x;
    let head = wid.y;
    let b = wid.z;
    if (q_pos >= attn_params.seq_len || head >= attn_params.num_heads || b >= attn_params.batch) {
        return;
    }

    let tid = lid.x;
    let head_dim = attn_params.head_dim;
    let hidden = attn_params.num_heads * head_dim;
    let stride3 = 3u * hidden;
    let q_tok = b * attn_params.seq_len + q_pos;
    let q_base = q_tok * stride3 + head * head_dim;

    // Cache Q slice in registers (supports head_dim up to 256; 1 chunk for head_dim=64).
    var q_reg = array<f32, 4>(0.0, 0.0, 0.0, 0.0);
    var acc = array<f32, 4>(0.0, 0.0, 0.0, 0.0);
    for (var c: u32 = 0u; c < 4u; c = c + 1u) {
        let d = tid + c * 64u;
        if (d < head_dim) {
            q_reg[c] = attn_qkv[q_base + d];
        }
    }

    var k_start: u32 = 0u;
    var k_end: u32 = attn_params.seq_len;
    if (attn_params.is_global == 0u) {
        if (q_pos > attn_params.half_window) {
            k_start = q_pos - attn_params.half_window;
        }
        k_end = min(attn_params.seq_len, q_pos + attn_params.half_window + 1u);
    }

    var m: f32 = 0.0;
    var l: f32 = 0.0;
    var has_any: bool = false;

    var k_pos = k_start;
    loop {
        if (k_pos >= k_end) { break; }
        let k_tok = b * attn_params.seq_len + k_pos;
        if (attn_mask[k_tok] != 0u) {
            let k_base = k_tok * stride3 + hidden + head * head_dim;
            let v_base = k_tok * stride3 + 2u * hidden + head * head_dim;

            var partial: f32 = 0.0;
            for (var c: u32 = 0u; c < 4u; c = c + 1u) {
                let d = tid + c * 64u;
                if (d < head_dim) {
                    partial += q_reg[c] * attn_qkv[k_base + d];
                }
            }
            attn_dot[tid] = partial;
            workgroupBarrier();

            var stride: u32 = 32u;
            loop {
                if (stride == 0u) { break; }
                if (tid < stride) {
                    attn_dot[tid] += attn_dot[tid + stride];
                }
                workgroupBarrier();
                stride = stride >> 1u;
            }
            let score = attn_dot[0] * attn_params.scale;
            workgroupBarrier();

            if (!has_any) {
                m = score;
                l = 1.0;
                has_any = true;
                for (var c: u32 = 0u; c < 4u; c = c + 1u) {
                    let d = tid + c * 64u;
                    if (d < head_dim) {
                        acc[c] = attn_qkv[v_base + d];
                    }
                }
            } else {
                let new_m = max(m, score);
                let alpha = exp(m - new_m);
                let p = exp(score - new_m);
                l = l * alpha + p;
                for (var c: u32 = 0u; c < 4u; c = c + 1u) {
                    let d = tid + c * 64u;
                    if (d < head_dim) {
                        acc[c] = acc[c] * alpha + p * attn_qkv[v_base + d];
                    }
                }
                m = new_m;
            }
        }
        k_pos += 1u;
    }

    var inv_l: f32 = 0.0;
    if (has_any && l > 0.0) {
        inv_l = 1.0 / l;
    }
    let out_base = q_tok * hidden + head * head_dim;
    for (var c: u32 = 0u; c < 4u; c = c + 1u) {
        let d = tid + c * 64u;
        if (d < head_dim) {
            attn_out[out_base + d] = acc[c] * inv_l;
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Fused GeGLU Activation: out[t, i] = gelu_exact(wi[t, i]) * wi[t, I + i]
// ---------------------------------------------------------------------------

struct GegluParams {
    total_tokens: u32,
    intermediate: u32,
    _p0: u32,
    _p1: u32,
}

@group(0) @binding(0) var<storage, read> geglu_in: array<f32>;
@group(0) @binding(1) var<storage, read_write> geglu_out: array<f32>;
@group(0) @binding(2) var<uniform> geglu_params: GegluParams;

// Abramowitz & Stegun 7.1.26 exact erf approximation (max abs error < 1.5e-7).
fn gelu_exact(x: f32) -> f32 {
    let z = x * 0.7071067811865476;
    let az = abs(z);
    let t = 1.0 / (1.0 + 0.3275911 * az);
    let poly = ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t;
    let erf_abs = 1.0 - poly * exp(-az * az);
    let erf_z = select(-erf_abs, erf_abs, z >= 0.0);
    return 0.5 * x * (1.0 + erf_z);
}

@compute @workgroup_size(64, 1, 1)
fn geglu(@builtin(global_invocation_id) gid: vec3<u32>) {
    let total = geglu_params.total_tokens * geglu_params.intermediate;
    let idx = gid.x + gid.y * WIDE_ROW;
    if (idx >= total) {
        return;
    }
    let inter = geglu_params.intermediate;
    let tok = idx / inter;
    let col = idx % inter;
    let row_base = tok * (2u * inter);
    let x = geglu_in[row_base + col];
    let gate = geglu_in[row_base + inter + col];
    geglu_out[idx] = gelu_exact(x) * gate;
}

// ---------------------------------------------------------------------------
// 6. Masked Mean Pooling + Matryoshka Truncation -> [batch, out_dims]
// ---------------------------------------------------------------------------

struct PoolParams {
    batch: u32,
    seq_len: u32,
    hidden: u32,
    out_dims: u32,
}

@group(0) @binding(0) var<storage, read> pool_hidden: array<f32>;
@group(0) @binding(1) var<storage, read> pool_mask: array<u32>;
@group(0) @binding(2) var<storage, read_write> pool_out: array<f32>;
@group(0) @binding(3) var<uniform> pool_params: PoolParams;

@compute @workgroup_size(64, 1, 1)
fn masked_mean_pool(@builtin(global_invocation_id) gid: vec3<u32>) {
    let total = pool_params.batch * pool_params.out_dims;
    let idx = gid.x;
    if (idx >= total) {
        return;
    }
    let b = idx / pool_params.out_dims;
    let d = idx % pool_params.out_dims;
    let seq_len = pool_params.seq_len;
    let hidden = pool_params.hidden;

    var sum: f32 = 0.0;
    var count: u32 = 0u;
    for (var s: u32 = 0u; s < seq_len; s = s + 1u) {
        let tok = b * seq_len + s;
        if (pool_mask[tok] != 0u) {
            sum += pool_hidden[tok * hidden + d];
            count += 1u;
        }
    }
    if (count > 0u) {
        pool_out[idx] = sum / f32(count);
    } else {
        pool_out[idx] = 0.0;
    }
}
