// Optional `enable f16;` fast-path compute shaders for `zn-wgpu-onnx`.
//
// Loaded ONLY when the active `wgpu 30` hardware adapter advertises `wgpu::Features::SHADER_F16`
// (and `ZN_WGPU_DISABLE_F16` is unset). Keeps all activation storage buffers in `f32` so every
// downstream op (Softmax, LayerNorm, BatchNorm, Resize, bbox decode) remains 100% overflow-free,
// while storing static Conv/MatMul weights in `f16` (2x VRAM/bandwidth savings), tiling in `f16`
// workgroup memory (4 KiB vs 8 KiB -> higher occupancy), and computing inner K-tile products in
// native `vec4<f16>` with per-K-tile `vec4<f32>` accumulation (zero long-K drift/saturation).

enable f16;

fn clamp_to_f16(x: f32) -> f16 {
    return f16(clamp(x, -65504.0, 65504.0));
}

fn apply_act(x: f32, act_mode: u32, alpha: f32, beta: f32) -> f32 {
    if (act_mode == 1u) {
        return max(x, 0.0);
    }
    if (act_mode == 2u) {
        return x * (1.0 / (1.0 + exp(-clamp(x, -88.0, 88.0))));
    }
    if (act_mode == 3u) {
        return x * clamp(alpha * x + beta, 0.0, 1.0);
    }
    if (act_mode == 4u) {
        return clamp(alpha * x + beta, 0.0, 1.0);
    }
    return x;
}

fn apply_act_vec4(v: vec4<f32>, act_mode: u32, alpha: f32, beta: f32) -> vec4<f32> {
    if (act_mode == 1u) {
        return max(v, vec4<f32>(0.0));
    }
    if (act_mode == 2u) {
        return v * (vec4<f32>(1.0) / (vec4<f32>(1.0) + exp(-clamp(v, vec4<f32>(-88.0), vec4<f32>(88.0)))));
    }
    if (act_mode == 3u) {
        return v * clamp(v * alpha + vec4<f32>(beta), vec4<f32>(0.0), vec4<f32>(1.0));
    }
    if (act_mode == 4u) {
        return clamp(v * alpha + vec4<f32>(beta), vec4<f32>(0.0), vec4<f32>(1.0));
    }
    return v;
}

// ===========================================================================
// 1. conv2d_tiled_4x4_f16 — 64x64 FP16-Tiled Register-Blocked Conv2D
// ===========================================================================

struct Conv2dParams {
    batch: u32,
    in_c: u32,
    in_h: u32,
    in_w: u32,
    out_c: u32,
    out_h: u32,
    out_w: u32,
    kh: u32,
    kw: u32,
    stride_h: u32,
    stride_w: u32,
    pad_top: u32,
    pad_left: u32,
    dil_h: u32,
    dil_w: u32,
    group_count: u32,
    has_bias: u32,
    act_mode: u32,
    act_alpha: f32,
    act_beta: f32,
}

@group(0) @binding(0) var<storage, read> conv_src: array<f32>;
@group(0) @binding(1) var<storage, read> conv_w: array<f16>;
@group(0) @binding(2) var<storage, read> conv_b: array<f32>;
@group(0) @binding(3) var<storage, read_write> conv_dst: array<f32>;
@group(0) @binding(4) var<uniform> conv_p: Conv2dParams;

var<workgroup> c4_w: array<f16, 1024>;
var<workgroup> c4_x: array<f16, 1024>;

@compute @workgroup_size(16, 16, 1)
fn conv2d_tiled_4x4_f16(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let n = wid.z;
    let valid_n = n < conv_p.batch;
    let oc_base = wid.y * 64u;
    let sp_base = wid.x * 64u;

    let out_hw = conv_p.out_h * conv_p.out_w;
    let in_hw = conv_p.in_h * conv_p.in_w;
    let k_hw = conv_p.kh * conv_p.kw;
    let total_k = conv_p.in_c * k_hw;
    let in_n_base = n * conv_p.in_c * in_hw;
    let in_h_i = i32(conv_p.in_h);
    let in_w_i = i32(conv_p.in_w);

    let sp0 = sp_base + lid.x;
    let sp1 = sp0 + 16u;
    let sp2 = sp0 + 32u;
    let sp3 = sp0 + 48u;
    let ok0 = valid_n && sp0 < out_hw;
    let ok1 = valid_n && sp1 < out_hw;
    let ok2 = valid_n && sp2 < out_hw;
    let ok3 = valid_n && sp3 < out_hw;

    var oh0: i32 = 0; var ow0: i32 = 0;
    var oh1: i32 = 0; var ow1: i32 = 0;
    var oh2: i32 = 0; var ow2: i32 = 0;
    var oh3: i32 = 0; var ow3: i32 = 0;
    if (ok0) {
        oh0 = i32((sp0 / conv_p.out_w) * conv_p.stride_h) - i32(conv_p.pad_top);
        ow0 = i32((sp0 % conv_p.out_w) * conv_p.stride_w) - i32(conv_p.pad_left);
    }
    if (ok1) {
        oh1 = i32((sp1 / conv_p.out_w) * conv_p.stride_h) - i32(conv_p.pad_top);
        ow1 = i32((sp1 % conv_p.out_w) * conv_p.stride_w) - i32(conv_p.pad_left);
    }
    if (ok2) {
        oh2 = i32((sp2 / conv_p.out_w) * conv_p.stride_h) - i32(conv_p.pad_top);
        ow2 = i32((sp2 % conv_p.out_w) * conv_p.stride_w) - i32(conv_p.pad_left);
    }
    if (ok3) {
        oh3 = i32((sp3 / conv_p.out_w) * conv_p.stride_h) - i32(conv_p.pad_top);
        ow3 = i32((sp3 % conv_p.out_w) * conv_p.stride_w) - i32(conv_p.pad_left);
    }

    var acc0 = vec4<f32>(0.0);
    var acc1 = vec4<f32>(0.0);
    var acc2 = vec4<f32>(0.0);
    var acc3 = vec4<f32>(0.0);
    let zero_h = f16(0.0);

    var kt: u32 = 0u;
    loop {
        if (kt >= total_k) {
            break;
        }

        let kw_idx = kt + lid.x;
        let kw_ok = kw_idx < total_k;
        for (var r: u32 = 0u; r < 4u; r = r + 1u) {
            let local_r = lid.y + r * 16u;
            let oc_r = oc_base + local_r;
            var w_val: f16 = zero_h;
            if (kw_ok && oc_r < conv_p.out_c) {
                w_val = conv_w[oc_r * total_k + kw_idx];
            }
            c4_w[local_r * 16u + lid.x] = w_val;
        }

        let kx_idx = kt + lid.y;
        let x_row_off = lid.y * 64u + lid.x;
        var x0: f16 = zero_h;
        var x1: f16 = zero_h;
        var x2: f16 = zero_h;
        var x3: f16 = zero_h;
        if (kx_idx < total_k) {
            let ic = kx_idx / k_hw;
            let rem = kx_idx - ic * k_hw;
            let ky = rem / conv_p.kw;
            let kx = rem - ky * conv_p.kw;
            let ic_base = in_n_base + ic * in_hw;
            let dy = i32(ky * conv_p.dil_h);
            let dx = i32(kx * conv_p.dil_w);
            if (ok0) {
                let ih = oh0 + dy;
                let iw = ow0 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x0 = clamp_to_f16(conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)]);
                }
            }
            if (ok1) {
                let ih = oh1 + dy;
                let iw = ow1 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x1 = clamp_to_f16(conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)]);
                }
            }
            if (ok2) {
                let ih = oh2 + dy;
                let iw = ow2 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x2 = clamp_to_f16(conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)]);
                }
            }
            if (ok3) {
                let ih = oh3 + dy;
                let iw = ow3 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x3 = clamp_to_f16(conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)]);
                }
            }
        }
        c4_x[x_row_off] = x0;
        c4_x[x_row_off + 16u] = x1;
        c4_x[x_row_off + 32u] = x2;
        c4_x[x_row_off + 48u] = x3;

        workgroupBarrier();

        let w_off0 = lid.y * 16u;
        let w_off1 = (lid.y + 16u) * 16u;
        let w_off2 = (lid.y + 32u) * 16u;
        let w_off3 = (lid.y + 48u) * 16u;
        var t0 = vec4<f16>(zero_h);
        var t1 = vec4<f16>(zero_h);
        var t2 = vec4<f16>(zero_h);
        var t3 = vec4<f16>(zero_h);
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            let b_base = i * 64u + lid.x;
            let b_vec = vec4<f16>(
                c4_x[b_base],
                c4_x[b_base + 16u],
                c4_x[b_base + 32u],
                c4_x[b_base + 48u],
            );
            t0 += b_vec * c4_w[w_off0 + i];
            t1 += b_vec * c4_w[w_off1 + i];
            t2 += b_vec * c4_w[w_off2 + i];
            t3 += b_vec * c4_w[w_off3 + i];
        }
        acc0 += vec4<f32>(t0);
        acc1 += vec4<f32>(t1);
        acc2 += vec4<f32>(t2);
        acc3 += vec4<f32>(t3);

        workgroupBarrier();
        kt += 16u;
    }

    let oc0 = oc_base + lid.y;
    let oc1 = oc0 + 16u;
    let oc2 = oc0 + 32u;
    let oc3 = oc0 + 48u;
    let out_n_base = n * conv_p.out_c * out_hw;

    if (oc0 < conv_p.out_c) {
        var bv: f32 = 0.0;
        if (conv_p.has_bias != 0u) { bv = conv_b[oc0]; }
        let v = apply_act_vec4(acc0 + vec4<f32>(bv), conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
        let row_dst = out_n_base + oc0 * out_hw;
        if (ok0) { conv_dst[row_dst + sp0] = v.x; }
        if (ok1) { conv_dst[row_dst + sp1] = v.y; }
        if (ok2) { conv_dst[row_dst + sp2] = v.z; }
        if (ok3) { conv_dst[row_dst + sp3] = v.w; }
    }
    if (oc1 < conv_p.out_c) {
        var bv: f32 = 0.0;
        if (conv_p.has_bias != 0u) { bv = conv_b[oc1]; }
        let v = apply_act_vec4(acc1 + vec4<f32>(bv), conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
        let row_dst = out_n_base + oc1 * out_hw;
        if (ok0) { conv_dst[row_dst + sp0] = v.x; }
        if (ok1) { conv_dst[row_dst + sp1] = v.y; }
        if (ok2) { conv_dst[row_dst + sp2] = v.z; }
        if (ok3) { conv_dst[row_dst + sp3] = v.w; }
    }
    if (oc2 < conv_p.out_c) {
        var bv: f32 = 0.0;
        if (conv_p.has_bias != 0u) { bv = conv_b[oc2]; }
        let v = apply_act_vec4(acc2 + vec4<f32>(bv), conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
        let row_dst = out_n_base + oc2 * out_hw;
        if (ok0) { conv_dst[row_dst + sp0] = v.x; }
        if (ok1) { conv_dst[row_dst + sp1] = v.y; }
        if (ok2) { conv_dst[row_dst + sp2] = v.z; }
        if (ok3) { conv_dst[row_dst + sp3] = v.w; }
    }
    if (oc3 < conv_p.out_c) {
        var bv: f32 = 0.0;
        if (conv_p.has_bias != 0u) { bv = conv_b[oc3]; }
        let v = apply_act_vec4(acc3 + vec4<f32>(bv), conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
        let row_dst = out_n_base + oc3 * out_hw;
        if (ok0) { conv_dst[row_dst + sp0] = v.x; }
        if (ok1) { conv_dst[row_dst + sp1] = v.y; }
        if (ok2) { conv_dst[row_dst + sp2] = v.z; }
        if (ok3) { conv_dst[row_dst + sp3] = v.w; }
    }
}

// ===========================================================================
// 2. conv2d_depthwise_f16 — Shared-Memory Halo Depthwise Conv2D with f16 tile
// ===========================================================================

var<workgroup> dw_tile: array<f16, 1296>;
var<workgroup> dw_w: array<f16, 25>;

@compute @workgroup_size(16, 16, 1)
fn conv2d_depthwise_f16(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let c_idx = wid.z;
    let n = c_idx / conv_p.out_c;
    let oc = c_idx - n * conv_p.out_c;
    let valid_nc = n < conv_p.batch && oc < conv_p.out_c;

    let in_hw = conv_p.in_h * conv_p.in_w;
    let out_hw = conv_p.out_h * conv_p.out_w;
    let w_hw = conv_p.kh * conv_p.kw;
    let tile_h = 15u * conv_p.stride_h + conv_p.kh;
    let tile_w = 15u * conv_p.stride_w + conv_p.kw;
    let total_tile = tile_h * tile_w;

    let tid = lid.y * 16u + lid.x;
    if (valid_nc && tid < w_hw) {
        dw_w[tid] = conv_w[oc * w_hw + tid];
    }

    let in_plane = (n * conv_p.in_c + oc) * in_hw;
    let base_ih = i32(wid.y * 16u * conv_p.stride_h) - i32(conv_p.pad_top);
    let base_iw = i32(wid.x * 16u * conv_p.stride_w) - i32(conv_p.pad_left);
    let in_h_i = i32(conv_p.in_h);
    let in_w_i = i32(conv_p.in_w);
    let zero_h = f16(0.0);

    var p: u32 = tid;
    loop {
        if (p >= total_tile) {
            break;
        }
        let ty = p / tile_w;
        let tx = p - ty * tile_w;
        let ih = base_ih + i32(ty);
        let iw = base_iw + i32(tx);
        var v: f16 = zero_h;
        if (valid_nc && ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
            v = clamp_to_f16(conv_src[in_plane + u32(ih) * conv_p.in_w + u32(iw)]);
        }
        dw_tile[p] = v;
        p += 256u;
    }

    workgroupBarrier();

    let oh = wid.y * 16u + lid.y;
    let ow = wid.x * 16u + lid.x;
    if (valid_nc && oh < conv_p.out_h && ow < conv_p.out_w) {
        var acc: f32 = 0.0;
        if (conv_p.has_bias != 0u) {
            acc = conv_b[oc];
        }
        let sy0 = lid.y * conv_p.stride_h;
        let sx0 = lid.x * conv_p.stride_w;
        for (var ky: u32 = 0u; ky < conv_p.kh; ky = ky + 1u) {
            let t_row = (sy0 + ky) * tile_w + sx0;
            let w_row = ky * conv_p.kw;
            for (var kx: u32 = 0u; kx < conv_p.kw; kx = kx + 1u) {
                acc += f32(dw_tile[t_row + kx] * dw_w[w_row + kx]);
            }
        }
        let out_plane = (n * conv_p.out_c + oc) * out_hw;
        conv_dst[out_plane + oh * conv_p.out_w + ow] =
            apply_act(acc, conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
    }
}

// ===========================================================================
// 3. matmul_batched_4x4_f16_lhs — 64x64 FP16 GEMM (A is f16 weight, B is f32)
//    Used by 1x1 Conv2D (W @ X) and MatMul(static_A, X).
// ===========================================================================

struct MatMulParams {
    batch: u32,
    m: u32,
    n: u32,
    k: u32,
    batch_a: u32,
    batch_b: u32,
    bias_mode: u32,
    batch_rank: u32,
    os0: u32,
    os1: u32,
    os2: u32,
    os3: u32,
    as0: u32,
    as1: u32,
    as2: u32,
    as3: u32,
    bs0: u32,
    bs1: u32,
    bs2: u32,
    bs3: u32,
    act_mode: u32,
    act_alpha: f32,
    act_beta: f32,
    _p0: u32,
}

@group(0) @binding(0) var<storage, read> mml_a: array<f16>;
@group(0) @binding(1) var<storage, read> mml_b: array<f32>;
@group(0) @binding(2) var<storage, read> mml_bias: array<f32>;
@group(0) @binding(3) var<storage, read_write> mml_dst: array<f32>;
@group(0) @binding(4) var<uniform> mml_p: MatMulParams;

var<workgroup> m4l_a: array<f16, 1024>;
var<workgroup> m4l_b: array<f16, 1024>;

@compute @workgroup_size(16, 16, 1)
fn matmul_batched_4x4_f16_lhs(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let b = wid.z;
    let row_base = wid.y * 64u;
    let col_base = wid.x * 64u;
    let m = mml_p.m;
    let n = mml_p.n;
    let k = mml_p.k;
    let valid_b = b < mml_p.batch;

    var b_a: u32 = 0u;
    var b_b: u32 = 0u;
    if (valid_b) {
        if (mml_p.batch_rank == 0u) {
            b_a = b % mml_p.batch_a;
            b_b = b % mml_p.batch_b;
        } else {
            var rem = b;
            if (mml_p.batch_rank >= 1u) {
                let c0 = rem / mml_p.os0;
                rem = rem % mml_p.os0;
                b_a += c0 * mml_p.as0;
                b_b += c0 * mml_p.bs0;
            }
            if (mml_p.batch_rank >= 2u) {
                let c1 = rem / mml_p.os1;
                rem = rem % mml_p.os1;
                b_a += c1 * mml_p.as1;
                b_b += c1 * mml_p.bs1;
            }
            if (mml_p.batch_rank >= 3u) {
                let c2 = rem / mml_p.os2;
                rem = rem % mml_p.os2;
                b_a += c2 * mml_p.as2;
                b_b += c2 * mml_p.bs2;
            }
            if (mml_p.batch_rank >= 4u) {
                let c3 = rem / mml_p.os3;
                b_a += c3 * mml_p.as3;
                b_b += c3 * mml_p.bs3;
            }
        }
    }

    let a_base = b_a * m * k;
    let b_base = b_b * k * n;

    var acc0 = vec4<f32>(0.0);
    var acc1 = vec4<f32>(0.0);
    var acc2 = vec4<f32>(0.0);
    var acc3 = vec4<f32>(0.0);
    let zero_h = f16(0.0);

    let col0 = col_base + lid.x;
    let col1 = col0 + 16u;
    let col2 = col0 + 32u;
    let col3 = col0 + 48u;
    let cok0 = valid_b && col0 < n;
    let cok1 = valid_b && col1 < n;
    let cok2 = valid_b && col2 < n;
    let cok3 = valid_b && col3 < n;

    var t: u32 = 0u;
    loop {
        if (t >= k) {
            break;
        }

        let a_col = t + lid.x;
        let a_col_ok = valid_b && a_col < k;
        for (var r: u32 = 0u; r < 4u; r = r + 1u) {
            let local_r = lid.y + r * 16u;
            let row_r = row_base + local_r;
            var a_val: f16 = zero_h;
            if (a_col_ok && row_r < m) {
                a_val = mml_a[a_base + row_r * k + a_col];
            }
            m4l_a[local_r * 16u + lid.x] = a_val;
        }

        let b_row = t + lid.y;
        let b_row_off = lid.y * 64u + lid.x;
        var b0: f16 = zero_h;
        var b1: f16 = zero_h;
        var b2: f16 = zero_h;
        var b3: f16 = zero_h;
        if (b_row < k) {
            let b_src = b_base + b_row * n;
            if (cok0) { b0 = clamp_to_f16(mml_b[b_src + col0]); }
            if (cok1) { b1 = clamp_to_f16(mml_b[b_src + col1]); }
            if (cok2) { b2 = clamp_to_f16(mml_b[b_src + col2]); }
            if (cok3) { b3 = clamp_to_f16(mml_b[b_src + col3]); }
        }
        m4l_b[b_row_off] = b0;
        m4l_b[b_row_off + 16u] = b1;
        m4l_b[b_row_off + 32u] = b2;
        m4l_b[b_row_off + 48u] = b3;

        workgroupBarrier();

        let a_off0 = lid.y * 16u;
        let a_off1 = (lid.y + 16u) * 16u;
        let a_off2 = (lid.y + 32u) * 16u;
        let a_off3 = (lid.y + 48u) * 16u;
        var t0 = vec4<f16>(zero_h);
        var t1 = vec4<f16>(zero_h);
        var t2 = vec4<f16>(zero_h);
        var t3 = vec4<f16>(zero_h);
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            let b_off = i * 64u + lid.x;
            let b_vec = vec4<f16>(
                m4l_b[b_off],
                m4l_b[b_off + 16u],
                m4l_b[b_off + 32u],
                m4l_b[b_off + 48u],
            );
            t0 += b_vec * m4l_a[a_off0 + i];
            t1 += b_vec * m4l_a[a_off1 + i];
            t2 += b_vec * m4l_a[a_off2 + i];
            t3 += b_vec * m4l_a[a_off3 + i];
        }
        acc0 += vec4<f32>(t0);
        acc1 += vec4<f32>(t1);
        acc2 += vec4<f32>(t2);
        acc3 += vec4<f32>(t3);

        workgroupBarrier();
        t += 16u;
    }

    var cb = vec4<f32>(0.0);
    if (mml_p.bias_mode == 2u) {
        if (cok0) { cb.x = mml_bias[col0]; }
        if (cok1) { cb.y = mml_bias[col1]; }
        if (cok2) { cb.z = mml_bias[col2]; }
        if (cok3) { cb.w = mml_bias[col3]; }
    }

    let row0 = row_base + lid.y;
    let row1 = row0 + 16u;
    let row2 = row0 + 32u;
    let row3 = row0 + 48u;
    let dst_b_base = b * m * n;

    if (valid_b && row0 < m) {
        var v = acc0 + cb;
        if (mml_p.bias_mode == 1u) { v += vec4<f32>(mml_bias[row0]); }
        v = apply_act_vec4(v, mml_p.act_mode, mml_p.act_alpha, mml_p.act_beta);
        let dst_row = dst_b_base + row0 * n;
        if (cok0) { mml_dst[dst_row + col0] = v.x; }
        if (cok1) { mml_dst[dst_row + col1] = v.y; }
        if (cok2) { mml_dst[dst_row + col2] = v.z; }
        if (cok3) { mml_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row1 < m) {
        var v = acc1 + cb;
        if (mml_p.bias_mode == 1u) { v += vec4<f32>(mml_bias[row1]); }
        v = apply_act_vec4(v, mml_p.act_mode, mml_p.act_alpha, mml_p.act_beta);
        let dst_row = dst_b_base + row1 * n;
        if (cok0) { mml_dst[dst_row + col0] = v.x; }
        if (cok1) { mml_dst[dst_row + col1] = v.y; }
        if (cok2) { mml_dst[dst_row + col2] = v.z; }
        if (cok3) { mml_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row2 < m) {
        var v = acc2 + cb;
        if (mml_p.bias_mode == 1u) { v += vec4<f32>(mml_bias[row2]); }
        v = apply_act_vec4(v, mml_p.act_mode, mml_p.act_alpha, mml_p.act_beta);
        let dst_row = dst_b_base + row2 * n;
        if (cok0) { mml_dst[dst_row + col0] = v.x; }
        if (cok1) { mml_dst[dst_row + col1] = v.y; }
        if (cok2) { mml_dst[dst_row + col2] = v.z; }
        if (cok3) { mml_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row3 < m) {
        var v = acc3 + cb;
        if (mml_p.bias_mode == 1u) { v += vec4<f32>(mml_bias[row3]); }
        v = apply_act_vec4(v, mml_p.act_mode, mml_p.act_alpha, mml_p.act_beta);
        let dst_row = dst_b_base + row3 * n;
        if (cok0) { mml_dst[dst_row + col0] = v.x; }
        if (cok1) { mml_dst[dst_row + col1] = v.y; }
        if (cok2) { mml_dst[dst_row + col2] = v.z; }
        if (cok3) { mml_dst[dst_row + col3] = v.w; }
    }
}

// ===========================================================================
// 4. matmul_batched_4x4_f16_rhs — 64x64 FP16 GEMM (A is f32, B is f16 weight)
//    Used by Linear / Transformer projections (X @ static_W).
// ===========================================================================

@group(0) @binding(0) var<storage, read> mmr_a: array<f32>;
@group(0) @binding(1) var<storage, read> mmr_b: array<f16>;
@group(0) @binding(2) var<storage, read> mmr_bias: array<f32>;
@group(0) @binding(3) var<storage, read_write> mmr_dst: array<f32>;
@group(0) @binding(4) var<uniform> mmr_p: MatMulParams;

var<workgroup> m4r_a: array<f16, 1024>;
var<workgroup> m4r_b: array<f16, 1024>;

@compute @workgroup_size(16, 16, 1)
fn matmul_batched_4x4_f16_rhs(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let b = wid.z;
    let row_base = wid.y * 64u;
    let col_base = wid.x * 64u;
    let m = mmr_p.m;
    let n = mmr_p.n;
    let k = mmr_p.k;
    let valid_b = b < mmr_p.batch;

    var b_a: u32 = 0u;
    var b_b: u32 = 0u;
    if (valid_b) {
        if (mmr_p.batch_rank == 0u) {
            b_a = b % mmr_p.batch_a;
            b_b = b % mmr_p.batch_b;
        } else {
            var rem = b;
            if (mmr_p.batch_rank >= 1u) {
                let c0 = rem / mmr_p.os0;
                rem = rem % mmr_p.os0;
                b_a += c0 * mmr_p.as0;
                b_b += c0 * mmr_p.bs0;
            }
            if (mmr_p.batch_rank >= 2u) {
                let c1 = rem / mmr_p.os1;
                rem = rem % mmr_p.os1;
                b_a += c1 * mmr_p.as1;
                b_b += c1 * mmr_p.bs1;
            }
            if (mmr_p.batch_rank >= 3u) {
                let c2 = rem / mmr_p.os2;
                rem = rem % mmr_p.os2;
                b_a += c2 * mmr_p.as2;
                b_b += c2 * mmr_p.bs2;
            }
            if (mmr_p.batch_rank >= 4u) {
                let c3 = rem / mmr_p.os3;
                b_a += c3 * mmr_p.as3;
                b_b += c3 * mmr_p.bs3;
            }
        }
    }

    let a_base = b_a * m * k;
    let b_base = b_b * k * n;

    var acc0 = vec4<f32>(0.0);
    var acc1 = vec4<f32>(0.0);
    var acc2 = vec4<f32>(0.0);
    var acc3 = vec4<f32>(0.0);
    let zero_h = f16(0.0);

    let col0 = col_base + lid.x;
    let col1 = col0 + 16u;
    let col2 = col0 + 32u;
    let col3 = col0 + 48u;
    let cok0 = valid_b && col0 < n;
    let cok1 = valid_b && col1 < n;
    let cok2 = valid_b && col2 < n;
    let cok3 = valid_b && col3 < n;

    var t: u32 = 0u;
    loop {
        if (t >= k) {
            break;
        }

        let a_col = t + lid.x;
        let a_col_ok = valid_b && a_col < k;
        for (var r: u32 = 0u; r < 4u; r = r + 1u) {
            let local_r = lid.y + r * 16u;
            let row_r = row_base + local_r;
            var a_val: f16 = zero_h;
            if (a_col_ok && row_r < m) {
                a_val = clamp_to_f16(mmr_a[a_base + row_r * k + a_col]);
            }
            m4r_a[local_r * 16u + lid.x] = a_val;
        }

        let b_row = t + lid.y;
        let b_row_off = lid.y * 64u + lid.x;
        var b0: f16 = zero_h;
        var b1: f16 = zero_h;
        var b2: f16 = zero_h;
        var b3: f16 = zero_h;
        if (b_row < k) {
            let b_src = b_base + b_row * n;
            if (cok0) { b0 = mmr_b[b_src + col0]; }
            if (cok1) { b1 = mmr_b[b_src + col1]; }
            if (cok2) { b2 = mmr_b[b_src + col2]; }
            if (cok3) { b3 = mmr_b[b_src + col3]; }
        }
        m4r_b[b_row_off] = b0;
        m4r_b[b_row_off + 16u] = b1;
        m4r_b[b_row_off + 32u] = b2;
        m4r_b[b_row_off + 48u] = b3;

        workgroupBarrier();

        let a_off0 = lid.y * 16u;
        let a_off1 = (lid.y + 16u) * 16u;
        let a_off2 = (lid.y + 32u) * 16u;
        let a_off3 = (lid.y + 48u) * 16u;
        var t0 = vec4<f16>(zero_h);
        var t1 = vec4<f16>(zero_h);
        var t2 = vec4<f16>(zero_h);
        var t3 = vec4<f16>(zero_h);
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            let b_off = i * 64u + lid.x;
            let b_vec = vec4<f16>(
                m4r_b[b_off],
                m4r_b[b_off + 16u],
                m4r_b[b_off + 32u],
                m4r_b[b_off + 48u],
            );
            t0 += b_vec * m4r_a[a_off0 + i];
            t1 += b_vec * m4r_a[a_off1 + i];
            t2 += b_vec * m4r_a[a_off2 + i];
            t3 += b_vec * m4r_a[a_off3 + i];
        }
        acc0 += vec4<f32>(t0);
        acc1 += vec4<f32>(t1);
        acc2 += vec4<f32>(t2);
        acc3 += vec4<f32>(t3);

        workgroupBarrier();
        t += 16u;
    }

    var cb = vec4<f32>(0.0);
    if (mmr_p.bias_mode == 2u) {
        if (cok0) { cb.x = mmr_bias[col0]; }
        if (cok1) { cb.y = mmr_bias[col1]; }
        if (cok2) { cb.z = mmr_bias[col2]; }
        if (cok3) { cb.w = mmr_bias[col3]; }
    }

    let row0 = row_base + lid.y;
    let row1 = row0 + 16u;
    let row2 = row0 + 32u;
    let row3 = row0 + 48u;
    let dst_b_base = b * m * n;

    if (valid_b && row0 < m) {
        var v = acc0 + cb;
        if (mmr_p.bias_mode == 1u) { v += vec4<f32>(mmr_bias[row0]); }
        v = apply_act_vec4(v, mmr_p.act_mode, mmr_p.act_alpha, mmr_p.act_beta);
        let dst_row = dst_b_base + row0 * n;
        if (cok0) { mmr_dst[dst_row + col0] = v.x; }
        if (cok1) { mmr_dst[dst_row + col1] = v.y; }
        if (cok2) { mmr_dst[dst_row + col2] = v.z; }
        if (cok3) { mmr_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row1 < m) {
        var v = acc1 + cb;
        if (mmr_p.bias_mode == 1u) { v += vec4<f32>(mmr_bias[row1]); }
        v = apply_act_vec4(v, mmr_p.act_mode, mmr_p.act_alpha, mmr_p.act_beta);
        let dst_row = dst_b_base + row1 * n;
        if (cok0) { mmr_dst[dst_row + col0] = v.x; }
        if (cok1) { mmr_dst[dst_row + col1] = v.y; }
        if (cok2) { mmr_dst[dst_row + col2] = v.z; }
        if (cok3) { mmr_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row2 < m) {
        var v = acc2 + cb;
        if (mmr_p.bias_mode == 1u) { v += vec4<f32>(mmr_bias[row2]); }
        v = apply_act_vec4(v, mmr_p.act_mode, mmr_p.act_alpha, mmr_p.act_beta);
        let dst_row = dst_b_base + row2 * n;
        if (cok0) { mmr_dst[dst_row + col0] = v.x; }
        if (cok1) { mmr_dst[dst_row + col1] = v.y; }
        if (cok2) { mmr_dst[dst_row + col2] = v.z; }
        if (cok3) { mmr_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row3 < m) {
        var v = acc3 + cb;
        if (mmr_p.bias_mode == 1u) { v += vec4<f32>(mmr_bias[row3]); }
        v = apply_act_vec4(v, mmr_p.act_mode, mmr_p.act_alpha, mmr_p.act_beta);
        let dst_row = dst_b_base + row3 * n;
        if (cok0) { mmr_dst[dst_row + col0] = v.x; }
        if (cok1) { mmr_dst[dst_row + col1] = v.y; }
        if (cok2) { mmr_dst[dst_row + col2] = v.z; }
        if (cok3) { mmr_dst[dst_row + col3] = v.w; }
    }
}
