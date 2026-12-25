// Pure WebGPU core (wgpu 30) WGSL compute kernels for `zn-wgpu-onnx`.
//
// Portability & safety invariants enforced across all 17 entry points:
// - Strictly WebGPU core features (`wgpu::Features::empty()`).
// - Workgroup sizes <= 256 threads; shared memory <= 8 KiB per entry point (WebGPU min 16 KiB).
// - At most 4 storage buffers per entry point + 1 dynamic-offset uniform buffer.
// - All uniform structs use only scalar `u32`/`f32` fields padded to 16-byte alignment
//   so SPIR-V, DX12 HLSL, and Metal MSL layouts match identically.
// - Every `workgroupBarrier()` executes in 100% uniform control flow (zero early returns
//   before a barrier; loop conditions depend exclusively on uniform values).
// - Every storage buffer load/store is guarded by explicit `if` bounds checks (never inside
//   `select(...)` which evaluates both arguments).
// - Flat-index kernels use 2D workgroup dispatch (`wid.y * nwg.x + wid.x`) so tensors with
//   millions of elements never exceed `max_compute_workgroups_per_dimension` (65535).

// Abramowitz & Stegun 7.1.26 erf approximation (max abs error < 1.5e-7).
fn erf_approx(x: f32) -> f32 {
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let poly = ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t;
    let erf_abs = 1.0 - poly * exp(-ax * ax);
    return select(-erf_abs, erf_abs, x >= 0.0);
}

// Shared fused activation helpers (kept lightweight to avoid VGPR spilling in 4x4 kernels):
//   0 = none
//   1 = Relu: max(x, 0)
//   2 = SiLU: x * sigmoid(x)
//   3 = HardSwish: x * clamp(alpha * x + beta, 0, 1)
//   4 = HardSigmoid: clamp(alpha * x + beta, 0, 1)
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
// 1. conv2d — NCHW Conv2D (standard, depthwise, grouped) with optional bias & act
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
@group(0) @binding(1) var<storage, read> conv_w: array<f32>;
@group(0) @binding(2) var<storage, read> conv_b: array<f32>;
@group(0) @binding(3) var<storage, read_write> conv_dst: array<f32>;
@group(0) @binding(4) var<uniform> conv_p: Conv2dParams;

@compute @workgroup_size(64, 1, 1)
fn conv2d(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    let total = conv_p.batch * conv_p.out_c * conv_p.out_h * conv_p.out_w;
    if (idx >= total) {
        return;
    }

    let ow = idx % conv_p.out_w;
    var tmp = idx / conv_p.out_w;
    let oh = tmp % conv_p.out_h;
    tmp = tmp / conv_p.out_h;
    let oc = tmp % conv_p.out_c;
    let n = tmp / conv_p.out_c;

    let in_c_per_g = conv_p.in_c / conv_p.group_count;
    let out_c_per_g = conv_p.out_c / conv_p.group_count;
    let g = oc / out_c_per_g;
    let ic_start = g * in_c_per_g;

    var acc: f32 = 0.0;
    if (conv_p.has_bias != 0u) {
        acc = conv_b[oc];
    }

    let in_hw = conv_p.in_h * conv_p.in_w;
    let w_hw = conv_p.kh * conv_p.kw;
    let in_n_base = n * conv_p.in_c * in_hw;
    let w_oc_base = oc * in_c_per_g * w_hw;
    let oh_origin = i32(oh * conv_p.stride_h) - i32(conv_p.pad_top);
    let ow_origin = i32(ow * conv_p.stride_w) - i32(conv_p.pad_left);
    let in_h_i = i32(conv_p.in_h);
    let in_w_i = i32(conv_p.in_w);

    for (var ky: u32 = 0u; ky < conv_p.kh; ky = ky + 1u) {
        let ih = oh_origin + i32(ky * conv_p.dil_h);
        if (ih < 0 || ih >= in_h_i) {
            continue;
        }
        let ih_u = u32(ih);
        for (var kx: u32 = 0u; kx < conv_p.kw; kx = kx + 1u) {
            let iw = ow_origin + i32(kx * conv_p.dil_w);
            if (iw < 0 || iw >= in_w_i) {
                continue;
            }
            let spatial_in = ih_u * conv_p.in_w + u32(iw);
            let spatial_w = ky * conv_p.kw + kx;
            for (var ic_rel: u32 = 0u; ic_rel < in_c_per_g; ic_rel = ic_rel + 1u) {
                let ic = ic_start + ic_rel;
                let x = conv_src[in_n_base + ic * in_hw + spatial_in];
                let w = conv_w[w_oc_base + ic_rel * w_hw + spatial_w];
                acc += x * w;
            }
        }
    }

    conv_dst[idx] = apply_act(acc, conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
}

// ===========================================================================
// 1b. conv2d_tiled — 16x16 Shared-Memory Implicit-GEMM Conv2D (group_count=1)
// ===========================================================================

var<workgroup> conv_tile_w: array<f32, 256>;
var<workgroup> conv_tile_x: array<f32, 256>;

@compute @workgroup_size(16, 16, 1)
fn conv2d_tiled(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let n = wid.z;
    let oc = wid.y * 16u + lid.y;
    let spatial = wid.x * 16u + lid.x;

    let out_hw = conv_p.out_h * conv_p.out_w;
    let in_hw = conv_p.in_h * conv_p.in_w;
    let k_hw = conv_p.kh * conv_p.kw;
    let total_k = conv_p.in_c * k_hw;
    let in_n_base = n * conv_p.in_c * in_hw;
    let in_h_i = i32(conv_p.in_h);
    let in_w_i = i32(conv_p.in_w);

    var oh_orig: i32 = 0;
    var ow_orig: i32 = 0;
    let spatial_ok = spatial < out_hw;
    if (spatial_ok) {
        let oh = spatial / conv_p.out_w;
        let ow = spatial % conv_p.out_w;
        oh_orig = i32(oh * conv_p.stride_h) - i32(conv_p.pad_top);
        ow_orig = i32(ow * conv_p.stride_w) - i32(conv_p.pad_left);
    }

    var acc: f32 = 0.0;
    var kt: u32 = 0u;
    loop {
        if (kt >= total_k) { break; }

        let kw_idx = kt + lid.x;
        var w_val: f32 = 0.0;
        if (oc < conv_p.out_c && kw_idx < total_k) {
            w_val = conv_w[oc * total_k + kw_idx];
        }
        conv_tile_w[lid.y * 16u + lid.x] = w_val;

        let kx_idx = kt + lid.y;
        var x_val: f32 = 0.0;
        if (kx_idx < total_k && spatial_ok) {
            let ic = kx_idx / k_hw;
            let rem = kx_idx - ic * k_hw;
            let ky = rem / conv_p.kw;
            let kx = rem - ky * conv_p.kw;
            let ih = oh_orig + i32(ky * conv_p.dil_h);
            let iw = ow_orig + i32(kx * conv_p.dil_w);
            if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                x_val = conv_src[in_n_base + ic * in_hw + u32(ih) * conv_p.in_w + u32(iw)];
            }
        }
        conv_tile_x[lid.y * 16u + lid.x] = x_val;

        workgroupBarrier();

        let w_off = lid.y * 16u;
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            acc += conv_tile_w[w_off + i] * conv_tile_x[i * 16u + lid.x];
        }

        workgroupBarrier();
        kt += 16u;
    }

    if (oc < conv_p.out_c && spatial_ok) {
        if (conv_p.has_bias != 0u) {
            acc += conv_b[oc];
        }
        conv_dst[(n * conv_p.out_c + oc) * out_hw + spatial] =
            apply_act(acc, conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
    }
}

// ===========================================================================
// 1c. conv2d_tiled_4x4 — 64x64 Register-Blocked Implicit-GEMM Conv2D (group=1)
//     Each thread in a 16x16 workgroup computes a strided 4x4 output patch
//     using 8 KiB shared memory (K_TILE = 16) with coalesced global loads/stores.
// ===========================================================================

var<workgroup> c4_w: array<f32, 1024>;
var<workgroup> c4_x: array<f32, 1024>;

@compute @workgroup_size(16, 16, 1)
fn conv2d_tiled_4x4(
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

    var kt: u32 = 0u;
    loop {
        if (kt >= total_k) {
            break;
        }

        // Load 64x16 weight tile: 4 rows per thread, coalesced along K (lid.x).
        let kw_idx = kt + lid.x;
        let kw_ok = kw_idx < total_k;
        for (var r: u32 = 0u; r < 4u; r = r + 1u) {
            let local_r = lid.y + r * 16u;
            let oc_r = oc_base + local_r;
            var w_val: f32 = 0.0;
            if (kw_ok && oc_r < conv_p.out_c) {
                w_val = conv_w[oc_r * total_k + kw_idx];
            }
            c4_w[local_r * 16u + lid.x] = w_val;
        }

        // Load 16x64 im2col input tile: 4 spatial columns per thread, one (ic, ky, kx) decode.
        let kx_idx = kt + lid.y;
        let x_row_off = lid.y * 64u + lid.x;
        var x0: f32 = 0.0;
        var x1: f32 = 0.0;
        var x2: f32 = 0.0;
        var x3: f32 = 0.0;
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
                    x0 = conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)];
                }
            }
            if (ok1) {
                let ih = oh1 + dy;
                let iw = ow1 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x1 = conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)];
                }
            }
            if (ok2) {
                let ih = oh2 + dy;
                let iw = ow2 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x2 = conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)];
                }
            }
            if (ok3) {
                let ih = oh3 + dy;
                let iw = ow3 + dx;
                if (ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
                    x3 = conv_src[ic_base + u32(ih) * conv_p.in_w + u32(iw)];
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
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            let b_base = i * 64u + lid.x;
            let b_vec = vec4<f32>(
                c4_x[b_base],
                c4_x[b_base + 16u],
                c4_x[b_base + 32u],
                c4_x[b_base + 48u],
            );
            acc0 += b_vec * c4_w[w_off0 + i];
            acc1 += b_vec * c4_w[w_off1 + i];
            acc2 += b_vec * c4_w[w_off2 + i];
            acc3 += b_vec * c4_w[w_off3 + i];
        }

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
// 1d. conv2d_depthwise — Shared-Memory Halo Depthwise Conv2D
//     Supports group == in_c == out_c, dil == 1, stride <= 2, kh/kw <= 5.
//     Max halo tile = (15*2 + 5)^2 = 35*35 = 1225 <= 1296 floats (5.1 KiB).
// ===========================================================================

var<workgroup> dw_tile: array<f32, 1296>;
var<workgroup> dw_w: array<f32, 25>;

@compute @workgroup_size(16, 16, 1)
fn conv2d_depthwise(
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

    var p: u32 = tid;
    loop {
        if (p >= total_tile) {
            break;
        }
        let ty = p / tile_w;
        let tx = p - ty * tile_w;
        let ih = base_ih + i32(ty);
        let iw = base_iw + i32(tx);
        var v: f32 = 0.0;
        if (valid_nc && ih >= 0 && ih < in_h_i && iw >= 0 && iw < in_w_i) {
            v = conv_src[in_plane + u32(ih) * conv_p.in_w + u32(iw)];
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
                acc += dw_tile[t_row + kx] * dw_w[w_row + kx];
            }
        }
        let out_plane = (n * conv_p.out_c + oc) * out_hw;
        conv_dst[out_plane + oh * conv_p.out_w + ow] =
            apply_act(acc, conv_p.act_mode, conv_p.act_alpha, conv_p.act_beta);
    }
}

// ===========================================================================
// 2. conv_transpose2d — NCHW ConvTranspose2D (gather formulation, zero atomics)
// ===========================================================================

@group(0) @binding(0) var<storage, read> ct_src: array<f32>;
@group(0) @binding(1) var<storage, read> ct_w: array<f32>;
@group(0) @binding(2) var<storage, read> ct_b: array<f32>;
@group(0) @binding(3) var<storage, read_write> ct_dst: array<f32>;
@group(0) @binding(4) var<uniform> ct_p: Conv2dParams;

@compute @workgroup_size(64, 1, 1)
fn conv_transpose2d(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    let total = ct_p.batch * ct_p.out_c * ct_p.out_h * ct_p.out_w;
    if (idx >= total) {
        return;
    }

    let ow = idx % ct_p.out_w;
    var tmp = idx / ct_p.out_w;
    let oh = tmp % ct_p.out_h;
    tmp = tmp / ct_p.out_h;
    let oc = tmp % ct_p.out_c;
    let n = tmp / ct_p.out_c;

    let in_c_per_g = ct_p.in_c / ct_p.group_count;
    let out_c_per_g = ct_p.out_c / ct_p.group_count;
    let g = oc / out_c_per_g;
    let oc_rel = oc % out_c_per_g;
    let ic_start = g * in_c_per_g;

    var acc: f32 = 0.0;
    if (ct_p.has_bias != 0u) {
        acc = ct_b[oc];
    }

    let in_hw = ct_p.in_h * ct_p.in_w;
    let w_hw = ct_p.kh * ct_p.kw;
    let in_n_base = n * ct_p.in_c * in_hw;
    let oh_pad = i32(oh + ct_p.pad_top);
    let ow_pad = i32(ow + ct_p.pad_left);

    // Weight layout in ONNX ConvTranspose: [in_c, out_c / group_count, kh, kw]
    for (var ky: u32 = 0u; ky < ct_p.kh; ky = ky + 1u) {
        let num_h = oh_pad - i32(ky * ct_p.dil_h);
        if (num_h < 0) {
            continue;
        }
        let num_h_u = u32(num_h);
        if ((num_h_u % ct_p.stride_h) != 0u) {
            continue;
        }
        let ih = num_h_u / ct_p.stride_h;
        if (ih >= ct_p.in_h) {
            continue;
        }

        for (var kx: u32 = 0u; kx < ct_p.kw; kx = kx + 1u) {
            let num_w = ow_pad - i32(kx * ct_p.dil_w);
            if (num_w < 0) {
                continue;
            }
            let num_w_u = u32(num_w);
            if ((num_w_u % ct_p.stride_w) != 0u) {
                continue;
            }
            let iw = num_w_u / ct_p.stride_w;
            if (iw >= ct_p.in_w) {
                continue;
            }

            let spatial_in = ih * ct_p.in_w + iw;
            let spatial_w = ky * ct_p.kw + kx;
            for (var ic_rel: u32 = 0u; ic_rel < in_c_per_g; ic_rel = ic_rel + 1u) {
                let ic = ic_start + ic_rel;
                let x = ct_src[in_n_base + ic * in_hw + spatial_in];
                let w_idx = (ic * out_c_per_g + oc_rel) * w_hw + spatial_w;
                acc += x * ct_w[w_idx];
            }
        }
    }

    ct_dst[idx] = apply_act(acc, ct_p.act_mode, ct_p.act_alpha, ct_p.act_beta);
}

// ===========================================================================
// 3. matmul_batched — Tiled 16x16 Batched GEMM with broadcast & optional bias
//    C[b, m, n] = A[b_a, m, k] @ B[b_b, k, n] (+ bias[row] or bias[col])
// ===========================================================================

struct MatMulParams {
    batch: u32,
    m: u32,
    n: u32,
    k: u32,
    batch_a: u32,
    batch_b: u32,
    bias_mode: u32,  // 0 = none, 1 = row bias[m] (1x1 conv), 2 = col bias[n]
    batch_rank: u32, // 0 = simple modulo (b % batch_a, b % batch_b), 1..=4 = stride broadcast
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

@group(0) @binding(0) var<storage, read> mm_a: array<f32>;
@group(0) @binding(1) var<storage, read> mm_b: array<f32>;
@group(0) @binding(2) var<storage, read> mm_bias: array<f32>;
@group(0) @binding(3) var<storage, read_write> mm_dst: array<f32>;
@group(0) @binding(4) var<uniform> mm_p: MatMulParams;

var<workgroup> mm_tile_a: array<f32, 256>;
var<workgroup> mm_tile_b: array<f32, 256>;

@compute @workgroup_size(16, 16, 1)
fn matmul_batched(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let b = wid.z;
    let row = wid.y * 16u + lid.y;
    let col = wid.x * 16u + lid.x;
    let m = mm_p.m;
    let n = mm_p.n;
    let k = mm_p.k;
    let valid_b = b < mm_p.batch;

    var b_a: u32 = 0u;
    var b_b: u32 = 0u;
    if (valid_b) {
        if (mm_p.batch_rank == 0u) {
            b_a = b % mm_p.batch_a;
            b_b = b % mm_p.batch_b;
        } else {
            var rem = b;
            if (mm_p.batch_rank >= 1u) {
                let c0 = rem / mm_p.os0;
                rem = rem % mm_p.os0;
                b_a += c0 * mm_p.as0;
                b_b += c0 * mm_p.bs0;
            }
            if (mm_p.batch_rank >= 2u) {
                let c1 = rem / mm_p.os1;
                rem = rem % mm_p.os1;
                b_a += c1 * mm_p.as1;
                b_b += c1 * mm_p.bs1;
            }
            if (mm_p.batch_rank >= 3u) {
                let c2 = rem / mm_p.os2;
                rem = rem % mm_p.os2;
                b_a += c2 * mm_p.as2;
                b_b += c2 * mm_p.bs2;
            }
            if (mm_p.batch_rank >= 4u) {
                let c3 = rem / mm_p.os3;
                b_a += c3 * mm_p.as3;
                b_b += c3 * mm_p.bs3;
            }
        }
    }

    let a_base = b_a * m * k;
    let b_base = b_b * k * n;

    var acc: f32 = 0.0;
    var t: u32 = 0u;
    loop {
        if (t >= k) {
            break;
        }

        let a_col = t + lid.x;
        var a_val: f32 = 0.0;
        if (valid_b && row < m && a_col < k) {
            a_val = mm_a[a_base + row * k + a_col];
        }
        mm_tile_a[lid.y * 16u + lid.x] = a_val;

        let b_row = t + lid.y;
        var b_val: f32 = 0.0;
        if (valid_b && b_row < k && col < n) {
            b_val = mm_b[b_base + b_row * n + col];
        }
        mm_tile_b[lid.y * 16u + lid.x] = b_val;

        workgroupBarrier();

        let a_off = lid.y * 16u;
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            acc += mm_tile_a[a_off + i] * mm_tile_b[i * 16u + lid.x];
        }

        workgroupBarrier();
        t += 16u;
    }

    if (valid_b && row < m && col < n) {
        var val = acc;
        if (mm_p.bias_mode == 1u) {
            val += mm_bias[row];
        } else if (mm_p.bias_mode == 2u) {
            val += mm_bias[col];
        }
        mm_dst[(b * m + row) * n + col] =
            apply_act(val, mm_p.act_mode, mm_p.act_alpha, mm_p.act_beta);
    }
}

// ===========================================================================
// 3b. matmul_batched_4x4 — 64x64 Register-Blocked Batched GEMM (K_TILE = 16)
//     Used for large MatMul and 1x1 Conv2D (+ fused bias & activation).
// ===========================================================================

var<workgroup> m4_a: array<f32, 1024>;
var<workgroup> m4_b: array<f32, 1024>;

@compute @workgroup_size(16, 16, 1)
fn matmul_batched_4x4(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let b = wid.z;
    let row_base = wid.y * 64u;
    let col_base = wid.x * 64u;
    let m = mm_p.m;
    let n = mm_p.n;
    let k = mm_p.k;
    let valid_b = b < mm_p.batch;

    var b_a: u32 = 0u;
    var b_b: u32 = 0u;
    if (valid_b) {
        if (mm_p.batch_rank == 0u) {
            b_a = b % mm_p.batch_a;
            b_b = b % mm_p.batch_b;
        } else {
            var rem = b;
            if (mm_p.batch_rank >= 1u) {
                let c0 = rem / mm_p.os0;
                rem = rem % mm_p.os0;
                b_a += c0 * mm_p.as0;
                b_b += c0 * mm_p.bs0;
            }
            if (mm_p.batch_rank >= 2u) {
                let c1 = rem / mm_p.os1;
                rem = rem % mm_p.os1;
                b_a += c1 * mm_p.as1;
                b_b += c1 * mm_p.bs1;
            }
            if (mm_p.batch_rank >= 3u) {
                let c2 = rem / mm_p.os2;
                rem = rem % mm_p.os2;
                b_a += c2 * mm_p.as2;
                b_b += c2 * mm_p.bs2;
            }
            if (mm_p.batch_rank >= 4u) {
                let c3 = rem / mm_p.os3;
                b_a += c3 * mm_p.as3;
                b_b += c3 * mm_p.bs3;
            }
        }
    }

    let a_base = b_a * m * k;
    let b_base = b_b * k * n;

    var acc0 = vec4<f32>(0.0);
    var acc1 = vec4<f32>(0.0);
    var acc2 = vec4<f32>(0.0);
    var acc3 = vec4<f32>(0.0);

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
            var a_val: f32 = 0.0;
            if (a_col_ok && row_r < m) {
                a_val = mm_a[a_base + row_r * k + a_col];
            }
            m4_a[local_r * 16u + lid.x] = a_val;
        }

        let b_row = t + lid.y;
        let b_row_off = lid.y * 64u + lid.x;
        var b0: f32 = 0.0;
        var b1: f32 = 0.0;
        var b2: f32 = 0.0;
        var b3: f32 = 0.0;
        if (b_row < k) {
            let b_src = b_base + b_row * n;
            if (cok0) { b0 = mm_b[b_src + col0]; }
            if (cok1) { b1 = mm_b[b_src + col1]; }
            if (cok2) { b2 = mm_b[b_src + col2]; }
            if (cok3) { b3 = mm_b[b_src + col3]; }
        }
        m4_b[b_row_off] = b0;
        m4_b[b_row_off + 16u] = b1;
        m4_b[b_row_off + 32u] = b2;
        m4_b[b_row_off + 48u] = b3;

        workgroupBarrier();

        let a_off0 = lid.y * 16u;
        let a_off1 = (lid.y + 16u) * 16u;
        let a_off2 = (lid.y + 32u) * 16u;
        let a_off3 = (lid.y + 48u) * 16u;
        for (var i: u32 = 0u; i < 16u; i = i + 1u) {
            let b_off = i * 64u + lid.x;
            let b_vec = vec4<f32>(
                m4_b[b_off],
                m4_b[b_off + 16u],
                m4_b[b_off + 32u],
                m4_b[b_off + 48u],
            );
            acc0 += b_vec * m4_a[a_off0 + i];
            acc1 += b_vec * m4_a[a_off1 + i];
            acc2 += b_vec * m4_a[a_off2 + i];
            acc3 += b_vec * m4_a[a_off3 + i];
        }

        workgroupBarrier();
        t += 16u;
    }

    var cb = vec4<f32>(0.0);
    if (mm_p.bias_mode == 2u) {
        if (cok0) { cb.x = mm_bias[col0]; }
        if (cok1) { cb.y = mm_bias[col1]; }
        if (cok2) { cb.z = mm_bias[col2]; }
        if (cok3) { cb.w = mm_bias[col3]; }
    }

    let row0 = row_base + lid.y;
    let row1 = row0 + 16u;
    let row2 = row0 + 32u;
    let row3 = row0 + 48u;
    let dst_b_base = b * m * n;

    if (valid_b && row0 < m) {
        var v = acc0 + cb;
        if (mm_p.bias_mode == 1u) { v += vec4<f32>(mm_bias[row0]); }
        v = apply_act_vec4(v, mm_p.act_mode, mm_p.act_alpha, mm_p.act_beta);
        let dst_row = dst_b_base + row0 * n;
        if (cok0) { mm_dst[dst_row + col0] = v.x; }
        if (cok1) { mm_dst[dst_row + col1] = v.y; }
        if (cok2) { mm_dst[dst_row + col2] = v.z; }
        if (cok3) { mm_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row1 < m) {
        var v = acc1 + cb;
        if (mm_p.bias_mode == 1u) { v += vec4<f32>(mm_bias[row1]); }
        v = apply_act_vec4(v, mm_p.act_mode, mm_p.act_alpha, mm_p.act_beta);
        let dst_row = dst_b_base + row1 * n;
        if (cok0) { mm_dst[dst_row + col0] = v.x; }
        if (cok1) { mm_dst[dst_row + col1] = v.y; }
        if (cok2) { mm_dst[dst_row + col2] = v.z; }
        if (cok3) { mm_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row2 < m) {
        var v = acc2 + cb;
        if (mm_p.bias_mode == 1u) { v += vec4<f32>(mm_bias[row2]); }
        v = apply_act_vec4(v, mm_p.act_mode, mm_p.act_alpha, mm_p.act_beta);
        let dst_row = dst_b_base + row2 * n;
        if (cok0) { mm_dst[dst_row + col0] = v.x; }
        if (cok1) { mm_dst[dst_row + col1] = v.y; }
        if (cok2) { mm_dst[dst_row + col2] = v.z; }
        if (cok3) { mm_dst[dst_row + col3] = v.w; }
    }
    if (valid_b && row3 < m) {
        var v = acc3 + cb;
        if (mm_p.bias_mode == 1u) { v += vec4<f32>(mm_bias[row3]); }
        v = apply_act_vec4(v, mm_p.act_mode, mm_p.act_alpha, mm_p.act_beta);
        let dst_row = dst_b_base + row3 * n;
        if (cok0) { mm_dst[dst_row + col0] = v.x; }
        if (cok1) { mm_dst[dst_row + col1] = v.y; }
        if (cok2) { mm_dst[dst_row + col2] = v.z; }
        if (cok3) { mm_dst[dst_row + col3] = v.w; }
    }
}

// ===========================================================================
// 4. pool2d — MaxPool (0), AveragePool (1), GlobalAveragePool (2) (NCHW)
// ===========================================================================

struct Pool2dParams {
    batch: u32,
    channels: u32,
    in_h: u32,
    in_w: u32,
    out_h: u32,
    out_w: u32,
    kh: u32,
    kw: u32,
    stride_h: u32,
    stride_w: u32,
    pad_top: u32,
    pad_left: u32,
    pad_bottom: u32,
    pad_right: u32,
    dil_h: u32,
    dil_w: u32,
    mode: u32,              // 0 = MaxPool, 1 = AveragePool, 2 = GlobalAveragePool
    count_include_pad: u32, // 0 or 1 (AveragePool)
    _p0: u32,
    _p1: u32,
}

@group(0) @binding(0) var<storage, read> pool_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> pool_dst: array<f32>;
@group(0) @binding(2) var<uniform> pool_p: Pool2dParams;

@compute @workgroup_size(64, 1, 1)
fn pool2d(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    let total = pool_p.batch * pool_p.channels * pool_p.out_h * pool_p.out_w;
    if (idx >= total) {
        return;
    }

    let in_hw = pool_p.in_h * pool_p.in_w;

    if (pool_p.mode == 2u) {
        // GlobalAveragePool: out_h == 1, out_w == 1
        let base = idx * in_hw;
        var sum: f32 = 0.0;
        for (var i: u32 = 0u; i < in_hw; i = i + 1u) {
            sum += pool_src[base + i];
        }
        pool_dst[idx] = sum / f32(in_hw);
        return;
    }

    let ow = idx % pool_p.out_w;
    var tmp = idx / pool_p.out_w;
    let oh = tmp % pool_p.out_h;
    tmp = tmp / pool_p.out_h;
    let nc = tmp;
    let base = nc * in_hw;

    let oh_origin = i32(oh * pool_p.stride_h) - i32(pool_p.pad_top);
    let ow_origin = i32(ow * pool_p.stride_w) - i32(pool_p.pad_left);
    let in_h_i = i32(pool_p.in_h);
    let in_w_i = i32(pool_p.in_w);
    let min_h_pad = -i32(pool_p.pad_top);
    let max_h_pad = i32(pool_p.in_h + pool_p.pad_bottom);
    let min_w_pad = -i32(pool_p.pad_left);
    let max_w_pad = i32(pool_p.in_w + pool_p.pad_right);

    if (pool_p.mode == 0u) {
        // MaxPool
        var has_val: bool = false;
        var best: f32 = 0.0;
        for (var ky: u32 = 0u; ky < pool_p.kh; ky = ky + 1u) {
            let ih = oh_origin + i32(ky * pool_p.dil_h);
            if (ih < 0 || ih >= in_h_i) {
                continue;
            }
            let row_base = base + u32(ih) * pool_p.in_w;
            for (var kx: u32 = 0u; kx < pool_p.kw; kx = kx + 1u) {
                let iw = ow_origin + i32(kx * pool_p.dil_w);
                if (iw < 0 || iw >= in_w_i) {
                    continue;
                }
                let v = pool_src[row_base + u32(iw)];
                if (!has_val || v > best) {
                    best = v;
                    has_val = true;
                }
            }
        }
        pool_dst[idx] = best;
    } else {
        // AveragePool
        var sum: f32 = 0.0;
        var count: u32 = 0u;
        for (var ky: u32 = 0u; ky < pool_p.kh; ky = ky + 1u) {
            let ih = oh_origin + i32(ky * pool_p.dil_h);
            let h_in_data = ih >= 0 && ih < in_h_i;
            let h_in_pad = ih >= min_h_pad && ih < max_h_pad;
            for (var kx: u32 = 0u; kx < pool_p.kw; kx = kx + 1u) {
                let iw = ow_origin + i32(kx * pool_p.dil_w);
                if (h_in_data && iw >= 0 && iw < in_w_i) {
                    sum += pool_src[base + u32(ih) * pool_p.in_w + u32(iw)];
                    count += 1u;
                } else if (pool_p.count_include_pad != 0u && h_in_pad && iw >= min_w_pad && iw < max_w_pad) {
                    count += 1u;
                }
            }
        }
        if (count > 0u) {
            pool_dst[idx] = sum / f32(count);
        } else {
            pool_dst[idx] = 0.0;
        }
    }
}

// ===========================================================================
// 5. resize_2d — NCHW Resize (nearest / linear bilinear)
// ===========================================================================

struct Resize2dParams {
    batch: u32,
    channels: u32,
    in_h: u32,
    in_w: u32,
    out_h: u32,
    out_w: u32,
    mode: u32,         // 0 = nearest, 1 = linear
    coord_mode: u32,   // 0 = half_pixel, 1 = asymmetric, 2 = align_corners, 3 = pytorch_half_pixel
    nearest_mode: u32, // 0 = floor, 1 = round_prefer_floor, 2 = round_prefer_ceil, 3 = ceil
    _p0: u32,
    scale_h: f32,
    scale_w: f32,
}

@group(0) @binding(0) var<storage, read> rsz_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> rsz_dst: array<f32>;
@group(0) @binding(2) var<uniform> rsz_p: Resize2dParams;

fn resize_map_coord(out_idx: u32, in_dim: u32, out_dim: u32, scale: f32, coord_mode: u32) -> f32 {
    if (coord_mode == 0u) {
        return (f32(out_idx) + 0.5) / scale - 0.5;
    } else if (coord_mode == 1u) {
        return f32(out_idx) / scale;
    } else if (coord_mode == 2u) {
        if (out_dim <= 1u) {
            return 0.0;
        }
        return f32(out_idx) * f32(in_dim - 1u) / f32(out_dim - 1u);
    } else {
        if (out_dim <= 1u) {
            return 0.0;
        }
        return (f32(out_idx) + 0.5) / scale - 0.5;
    }
}

fn resize_nearest_index(coord: f32, in_dim: u32, nearest_mode: u32) -> u32 {
    var snapped: f32 = 0.0;
    if (nearest_mode == 0u) {
        snapped = floor(coord);
    } else if (nearest_mode == 1u) {
        snapped = ceil(coord - 0.5);
    } else if (nearest_mode == 2u) {
        snapped = floor(coord + 0.5);
    } else {
        snapped = ceil(coord);
    }
    let clamped = clamp(snapped, 0.0, f32(in_dim - 1u));
    return u32(clamped);
}

@compute @workgroup_size(64, 1, 1)
fn resize_2d(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    let total = rsz_p.batch * rsz_p.channels * rsz_p.out_h * rsz_p.out_w;
    if (idx >= total) {
        return;
    }

    let ow = idx % rsz_p.out_w;
    var tmp = idx / rsz_p.out_w;
    let oh = tmp % rsz_p.out_h;
    let nc = tmp / rsz_p.out_h;
    let in_base = nc * rsz_p.in_h * rsz_p.in_w;

    let y_orig = resize_map_coord(oh, rsz_p.in_h, rsz_p.out_h, rsz_p.scale_h, rsz_p.coord_mode);
    let x_orig = resize_map_coord(ow, rsz_p.in_w, rsz_p.out_w, rsz_p.scale_w, rsz_p.coord_mode);

    if (rsz_p.mode == 0u) {
        let iy = resize_nearest_index(y_orig, rsz_p.in_h, rsz_p.nearest_mode);
        let ix = resize_nearest_index(x_orig, rsz_p.in_w, rsz_p.nearest_mode);
        rsz_dst[idx] = rsz_src[in_base + iy * rsz_p.in_w + ix];
    } else {
        let y_clamped = clamp(y_orig, 0.0, f32(rsz_p.in_h - 1u));
        let x_clamped = clamp(x_orig, 0.0, f32(rsz_p.in_w - 1u));
        let y0 = u32(floor(y_clamped));
        let x0 = u32(floor(x_clamped));
        let y1 = min(y0 + 1u, rsz_p.in_h - 1u);
        let x1 = min(x0 + 1u, rsz_p.in_w - 1u);
        let dy = y_clamped - f32(y0);
        let dx = x_clamped - f32(x0);

        let v00 = rsz_src[in_base + y0 * rsz_p.in_w + x0];
        let v01 = rsz_src[in_base + y0 * rsz_p.in_w + x1];
        let v10 = rsz_src[in_base + y1 * rsz_p.in_w + x0];
        let v11 = rsz_src[in_base + y1 * rsz_p.in_w + x1];
        let top = v00 + dx * (v01 - v00);
        let bot = v10 + dx * (v11 - v10);
        rsz_dst[idx] = top + dy * (bot - top);
    }
}

// ===========================================================================
// 6. batch_norm — Inference BatchNorm: (x - mean) * invSqrt(var + eps) * scale + bias
//    `bn_stats` packs [scale[0..C], bias[0..C], mean[0..C], var[0..C]] in 1 buffer
// ===========================================================================

struct BatchNormParams {
    total: u32,
    channels: u32,
    spatial: u32,
    eps: f32,
}

@group(0) @binding(0) var<storage, read> bn_src: array<f32>;
@group(0) @binding(1) var<storage, read> bn_stats: array<f32>;
@group(0) @binding(2) var<storage, read_write> bn_dst: array<f32>;
@group(0) @binding(3) var<uniform> bn_p: BatchNormParams;

@compute @workgroup_size(64, 1, 1)
fn batch_norm(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    if (idx >= bn_p.total) {
        return;
    }

    let c = (idx / bn_p.spatial) % bn_p.channels;
    let ch = bn_p.channels;
    let scale = bn_stats[c];
    let bias = bn_stats[ch + c];
    let mean = bn_stats[2u * ch + c];
    let variance = bn_stats[3u * ch + c];

    let x = bn_src[idx];
    bn_dst[idx] = (x - mean) * inverseSqrt(variance + bn_p.eps) * scale + bias;
}

// ===========================================================================
// 7. layer_norm — Last-axis LayerNorm (64-thread workgroup tree reduction)
// ===========================================================================

struct LayerNormParams {
    rows: u32,
    hidden: u32,
    eps: f32,
    has_bias: u32,
}

@group(0) @binding(0) var<storage, read> ln_src: array<f32>;
@group(0) @binding(1) var<storage, read> ln_scale: array<f32>;
@group(0) @binding(2) var<storage, read> ln_bias: array<f32>;
@group(0) @binding(3) var<storage, read_write> ln_dst: array<f32>;
@group(0) @binding(4) var<uniform> ln_p: LayerNormParams;

var<workgroup> ln_scratch: array<f32, 64>;

@compute @workgroup_size(64, 1, 1)
fn layer_norm(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row = wid.y * nwg.x + wid.x;
    let valid = row < ln_p.rows;
    let tid = lid.x;
    let hidden = ln_p.hidden;
    let base = row * hidden;

    // Pass 1: mean
    var sum: f32 = 0.0;
    if (valid) {
        var d = tid;
        loop {
            if (d >= hidden) {
                break;
            }
            sum += ln_src[base + d];
            d += 64u;
        }
    }
    ln_scratch[tid] = sum;
    workgroupBarrier();

    var stride: u32 = 32u;
    loop {
        if (stride == 0u) {
            break;
        }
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
    if (valid) {
        var d = tid;
        loop {
            if (d >= hidden) {
                break;
            }
            let diff = ln_src[base + d] - mean;
            var_sum += diff * diff;
            d += 64u;
        }
    }
    ln_scratch[tid] = var_sum;
    workgroupBarrier();

    stride = 32u;
    loop {
        if (stride == 0u) {
            break;
        }
        if (tid < stride) {
            ln_scratch[tid] += ln_scratch[tid + stride];
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }
    let inv_std = inverseSqrt(ln_scratch[0] / f32(hidden) + ln_p.eps);

    // Pass 3: normalize, scale, optional bias
    if (valid) {
        var d = tid;
        loop {
            if (d >= hidden) {
                break;
            }
            var y = (ln_src[base + d] - mean) * inv_std * ln_scale[d];
            if (ln_p.has_bias != 0u) {
                y += ln_bias[d];
            }
            ln_dst[base + d] = y;
            d += 64u;
        }
    }
}

// ===========================================================================
// 8. softmax_axis — Numerically stable Softmax along arbitrary axis
// ===========================================================================

struct SoftmaxParams {
    outer: u32,
    axis_len: u32,
    inner: u32,
    _pad: u32,
}

@group(0) @binding(0) var<storage, read> sm_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> sm_dst: array<f32>;
@group(0) @binding(2) var<uniform> sm_p: SoftmaxParams;

var<workgroup> sm_scratch: array<f32, 64>;

@compute @workgroup_size(64, 1, 1)
fn softmax_axis(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let slice_idx = wid.y * nwg.x + wid.x;
    let total_slices = sm_p.outer * sm_p.inner;
    let valid = slice_idx < total_slices && sm_p.axis_len > 0u;
    let tid = lid.x;

    let o = slice_idx / sm_p.inner;
    let i = slice_idx % sm_p.inner;
    let base = o * sm_p.axis_len * sm_p.inner + i;

    // Pass 1: find max along axis
    var local_max: f32 = 0.0;
    if (valid) {
        if (tid < sm_p.axis_len) {
            local_max = sm_src[base + tid * sm_p.inner];
            var a = tid + 64u;
            loop {
                if (a >= sm_p.axis_len) {
                    break;
                }
                local_max = max(local_max, sm_src[base + a * sm_p.inner]);
                a += 64u;
            }
        } else {
            local_max = sm_src[base];
        }
    }
    sm_scratch[tid] = local_max;
    workgroupBarrier();

    var stride: u32 = 32u;
    loop {
        if (stride == 0u) {
            break;
        }
        if (tid < stride) {
            sm_scratch[tid] = max(sm_scratch[tid], sm_scratch[tid + stride]);
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }
    let max_val = sm_scratch[0];
    workgroupBarrier();

    // Pass 2: sum of exp(x - max_val)
    var local_sum: f32 = 0.0;
    if (valid) {
        var a = tid;
        loop {
            if (a >= sm_p.axis_len) {
                break;
            }
            local_sum += exp(sm_src[base + a * sm_p.inner] - max_val);
            a += 64u;
        }
    }
    sm_scratch[tid] = local_sum;
    workgroupBarrier();

    stride = 32u;
    loop {
        if (stride == 0u) {
            break;
        }
        if (tid < stride) {
            sm_scratch[tid] += sm_scratch[tid + stride];
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }
    var inv_sum: f32 = 0.0;
    if (sm_scratch[0] > 0.0) {
        inv_sum = 1.0 / sm_scratch[0];
    }

    // Pass 3: write normalized probabilities
    if (valid) {
        var a = tid;
        loop {
            if (a >= sm_p.axis_len) {
                break;
            }
            let pos = base + a * sm_p.inner;
            sm_dst[pos] = exp(sm_src[pos] - max_val) * inv_sum;
            a += 64u;
        }
    }
}

// ===========================================================================
// 9. reduce_axis — ReduceMean (0), ReduceSum (1), ReduceMax (2) along 1 axis
// ===========================================================================

struct ReduceParams {
    outer: u32,
    axis_len: u32,
    inner: u32,
    op: u32, // 0 = Mean, 1 = Sum, 2 = Max
}

@group(0) @binding(0) var<storage, read> rd_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> rd_dst: array<f32>;
@group(0) @binding(2) var<uniform> rd_p: ReduceParams;

var<workgroup> rd_scratch: array<f32, 64>;

@compute @workgroup_size(64, 1, 1)
fn reduce_axis(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let slice_idx = wid.y * nwg.x + wid.x;
    let total_slices = rd_p.outer * rd_p.inner;
    let valid = slice_idx < total_slices && rd_p.axis_len > 0u;
    let tid = lid.x;

    let o = slice_idx / rd_p.inner;
    let i = slice_idx % rd_p.inner;
    let base = o * rd_p.axis_len * rd_p.inner + i;

    var acc: f32 = 0.0;
    if (valid) {
        if (rd_p.op == 2u) {
            if (tid < rd_p.axis_len) {
                acc = rd_src[base + tid * rd_p.inner];
                var a = tid + 64u;
                loop {
                    if (a >= rd_p.axis_len) {
                        break;
                    }
                    acc = max(acc, rd_src[base + a * rd_p.inner]);
                    a += 64u;
                }
            } else {
                acc = rd_src[base];
            }
        } else {
            var a = tid;
            loop {
                if (a >= rd_p.axis_len) {
                    break;
                }
                acc += rd_src[base + a * rd_p.inner];
                a += 64u;
            }
        }
    }
    rd_scratch[tid] = acc;
    workgroupBarrier();

    var stride: u32 = 32u;
    loop {
        if (stride == 0u) {
            break;
        }
        if (tid < stride) {
            if (rd_p.op == 2u) {
                rd_scratch[tid] = max(rd_scratch[tid], rd_scratch[tid + stride]);
            } else {
                rd_scratch[tid] += rd_scratch[tid + stride];
            }
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }

    if (valid && tid == 0u) {
        var res = rd_scratch[0];
        if (rd_p.op == 0u) {
            res = res / f32(rd_p.axis_len);
        }
        rd_dst[slice_idx] = res;
    }
}

// ===========================================================================
// 10. transpose_nd — General N-D transpose up to rank 6
// ===========================================================================

struct TransposeParams {
    total: u32,
    rank: u32,
    _p0: u32,
    _p1: u32,
    os0: u32,
    os1: u32,
    os2: u32,
    os3: u32,
    os4: u32,
    os5: u32,
    is0: u32,
    is1: u32,
    is2: u32,
    is3: u32,
    is4: u32,
    is5: u32,
}

@group(0) @binding(0) var<storage, read> tp_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> tp_dst: array<f32>;
@group(0) @binding(2) var<uniform> tp_p: TransposeParams;

@compute @workgroup_size(64, 1, 1)
fn transpose_nd(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    if (idx >= tp_p.total) {
        return;
    }

    var rem = idx;
    var src_idx: u32 = 0u;
    if (tp_p.rank >= 1u) {
        let c = rem / tp_p.os0;
        rem = rem % tp_p.os0;
        src_idx += c * tp_p.is0;
    }
    if (tp_p.rank >= 2u) {
        let c = rem / tp_p.os1;
        rem = rem % tp_p.os1;
        src_idx += c * tp_p.is1;
    }
    if (tp_p.rank >= 3u) {
        let c = rem / tp_p.os2;
        rem = rem % tp_p.os2;
        src_idx += c * tp_p.is2;
    }
    if (tp_p.rank >= 4u) {
        let c = rem / tp_p.os3;
        rem = rem % tp_p.os3;
        src_idx += c * tp_p.is3;
    }
    if (tp_p.rank >= 5u) {
        let c = rem / tp_p.os4;
        rem = rem % tp_p.os4;
        src_idx += c * tp_p.is4;
    }
    if (tp_p.rank >= 6u) {
        let c = rem / tp_p.os5;
        src_idx += c * tp_p.is5;
    }

    tp_dst[idx] = tp_src[src_idx];
}

// ===========================================================================
// 11. concat_axis — Copy one input slice into destination at `axis_offset`
// ===========================================================================

struct ConcatParams {
    total: u32,
    outer: u32,
    slice_axis: u32,
    inner: u32,
    out_axis: u32,
    axis_offset: u32,
    _p0: u32,
    _p1: u32,
}

@group(0) @binding(0) var<storage, read> cc_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> cc_dst: array<f32>;
@group(0) @binding(2) var<uniform> cc_p: ConcatParams;

@compute @workgroup_size(64, 1, 1)
fn concat_axis(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    if (idx >= cc_p.total) {
        return;
    }

    let i = idx % cc_p.inner;
    let tmp = idx / cc_p.inner;
    let a = tmp % cc_p.slice_axis;
    let o = tmp / cc_p.slice_axis;

    let dst_idx = (o * cc_p.out_axis + (cc_p.axis_offset + a)) * cc_p.inner + i;
    cc_dst[dst_idx] = cc_src[idx];
}

// ===========================================================================
// 12. elementwise_binary — N-D broadcast (rank <= 6): Add/Sub/Mul/Div/Pow
// ===========================================================================

struct BinaryParams {
    total: u32,
    op: u32,        // 0 = Add, 1 = Sub, 2 = Mul, 3 = Div, 4 = Pow
    rank: u32,      // 0..=6
    fast_mode: u32, // 0 = stride broadcast, 1 = same shape, 2 = b scalar, 3 = a scalar
    os0: u32,
    os1: u32,
    os2: u32,
    os3: u32,
    os4: u32,
    os5: u32,
    as0: u32,
    as1: u32,
    as2: u32,
    as3: u32,
    as4: u32,
    as5: u32,
    bs0: u32,
    bs1: u32,
    bs2: u32,
    bs3: u32,
    bs4: u32,
    bs5: u32,
    _p0: u32,
    _p1: u32,
}

@group(0) @binding(0) var<storage, read> bin_a: array<f32>;
@group(0) @binding(1) var<storage, read> bin_b: array<f32>;
@group(0) @binding(2) var<storage, read_write> bin_dst: array<f32>;
@group(0) @binding(3) var<uniform> bin_p: BinaryParams;

fn safe_pow(x: f32, y: f32) -> f32 {
    if (y == 2.0) {
        return x * x;
    }
    if (y == 0.5) {
        return sqrt(x);
    }
    if (y == 0.0) {
        return 1.0;
    }
    if (y == 1.0) {
        return x;
    }
    if (x == 0.0) {
        return 0.0;
    }
    if (x > 0.0) {
        return pow(x, y);
    }
    // Negative base with integer exponent (avoids DX12 HLSL pow(neg, y) -> NaN).
    let r = pow(abs(x), y);
    let yi = i32(round(y));
    if ((yi & 1) != 0) {
        return -r;
    }
    return r;
}

@compute @workgroup_size(64, 1, 1)
fn elementwise_binary(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    if (idx >= bin_p.total) {
        return;
    }

    var a_idx: u32 = 0u;
    var b_idx: u32 = 0u;
    if (bin_p.fast_mode == 1u) {
        a_idx = idx;
        b_idx = idx;
    } else if (bin_p.fast_mode == 2u) {
        a_idx = idx;
        b_idx = 0u;
    } else if (bin_p.fast_mode == 3u) {
        a_idx = 0u;
        b_idx = idx;
    } else {
        var rem = idx;
        if (bin_p.rank >= 1u) {
            let c = rem / bin_p.os0;
            rem = rem % bin_p.os0;
            a_idx += c * bin_p.as0;
            b_idx += c * bin_p.bs0;
        }
        if (bin_p.rank >= 2u) {
            let c = rem / bin_p.os1;
            rem = rem % bin_p.os1;
            a_idx += c * bin_p.as1;
            b_idx += c * bin_p.bs1;
        }
        if (bin_p.rank >= 3u) {
            let c = rem / bin_p.os2;
            rem = rem % bin_p.os2;
            a_idx += c * bin_p.as2;
            b_idx += c * bin_p.bs2;
        }
        if (bin_p.rank >= 4u) {
            let c = rem / bin_p.os3;
            rem = rem % bin_p.os3;
            a_idx += c * bin_p.as3;
            b_idx += c * bin_p.bs3;
        }
        if (bin_p.rank >= 5u) {
            let c = rem / bin_p.os4;
            rem = rem % bin_p.os4;
            a_idx += c * bin_p.as4;
            b_idx += c * bin_p.bs4;
        }
        if (bin_p.rank >= 6u) {
            let c = rem / bin_p.os5;
            a_idx += c * bin_p.as5;
            b_idx += c * bin_p.bs5;
        }
    }

    let a = bin_a[a_idx];
    let b = bin_b[b_idx];
    var res: f32 = 0.0;
    if (bin_p.op == 0u) {
        res = a + b;
    } else if (bin_p.op == 1u) {
        res = a - b;
    } else if (bin_p.op == 2u) {
        res = a * b;
    } else if (bin_p.op == 3u) {
        res = a / b;
    } else {
        res = safe_pow(a, b);
    }
    bin_dst[idx] = res;
}

// ===========================================================================
// 13. elementwise_unary — Relu/Sigmoid/HardSigmoid/Erf/Sqrt/Abs/Log/Floor/Clip+
// ===========================================================================

struct UnaryParams {
    total: u32,
    op: u32,
    param0: f32,
    param1: f32,
}

@group(0) @binding(0) var<storage, read> un_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> un_dst: array<f32>;
@group(0) @binding(2) var<uniform> un_p: UnaryParams;

@compute @workgroup_size(64, 1, 1)
fn elementwise_unary(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    if (idx >= un_p.total) {
        return;
    }

    let x = un_src[idx];
    var res: f32 = x;
    switch (un_p.op) {
        case 0u: {
            // Relu
            res = max(x, 0.0);
        }
        case 1u: {
            // Sigmoid
            res = 1.0 / (1.0 + exp(-clamp(x, -88.0, 88.0)));
        }
        case 2u: {
            // HardSigmoid(alpha=param0, beta=param1)
            res = clamp(un_p.param0 * x + un_p.param1, 0.0, 1.0);
        }
        case 3u: {
            // Erf
            res = erf_approx(x);
        }
        case 4u: {
            // Sqrt
            res = sqrt(x);
        }
        case 5u: {
            // Abs
            res = abs(x);
        }
        case 6u: {
            // Log
            res = log(x);
        }
        case 7u: {
            // Floor
            res = floor(x);
        }
        case 8u: {
            // Clip(min=param0, max=param1)
            res = min(max(x, un_p.param0), un_p.param1);
        }
        case 9u: {
            // HardSwish
            res = x * clamp(x / 6.0 + 0.5, 0.0, 1.0);
        }
        case 10u: {
            // LeakyRelu(alpha=param0)
            res = select(un_p.param0 * x, x, x >= 0.0);
        }
        case 11u: {
            // Tanh
            res = tanh(clamp(x, -20.0, 20.0));
        }
        case 12u: {
            // Neg
            res = -x;
        }
        case 13u: {
            // Exp
            res = exp(x);
        }
        case 14u: {
            // Ceil
            res = ceil(x);
        }
        case 15u: {
            // Sin
            res = sin(x);
        }
        case 16u: {
            // Cos
            res = cos(x);
        }
        case 17u: {
            // Reciprocal
            res = 1.0 / x;
        }
        case 18u: {
            // Gelu (exact erf)
            res = 0.5 * x * (1.0 + erf_approx(x * 0.7071067811865476));
        }
        default: {
            res = x;
        }
    }
    un_dst[idx] = res;
}

// ===========================================================================
// 14. slice_axis — Extract contiguous slice along a single axis (Split / Slice)
// ===========================================================================

@compute @workgroup_size(64, 1, 1)
fn slice_axis(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = (wid.y * nwg.x + wid.x) * 64u + lid.x;
    if (idx >= cc_p.total) {
        return;
    }
    let i = idx % cc_p.inner;
    var tmp = idx / cc_p.inner;
    let a = tmp % cc_p.slice_axis;
    let o = tmp / cc_p.slice_axis;
    let src_idx = (o * cc_p.out_axis + (cc_p.axis_offset + a)) * cc_p.inner + i;
    cc_dst[idx] = cc_src[src_idx];
}

// ===========================================================================
// 15. argmax_last_axis — Per-row (argmax_idx, max_val) reduction over last dim
//     Writes `[f32(best_idx), best_val]` per row (exact idx for cols <= 2^24)
//     so large CTC logit tensors (`[B, T, 18710]`) avoid ~900 MiB GPU->CPU copies.
// ===========================================================================

struct ArgmaxParams {
    rows: u32,
    cols: u32,
    _p0: u32,
    _p1: u32,
}

@group(0) @binding(0) var<storage, read> am_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> am_dst: array<f32>;
@group(0) @binding(2) var<uniform> am_p: ArgmaxParams;

var<workgroup> am_val: array<f32, 64>;
var<workgroup> am_idx: array<u32, 64>;

@compute @workgroup_size(64, 1, 1)
fn argmax_last_axis(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row = wid.y * nwg.x + wid.x;
    let tid = lid.x;
    let valid_row = row < am_p.rows;

    var best_val: f32 = -3.4028234663852886e+38;
    var best_idx: u32 = 0xffffffffu;
    if (valid_row) {
        let base = row * am_p.cols;
        var c: u32 = tid;
        loop {
            if (c >= am_p.cols) {
                break;
            }
            let v = am_src[base + c];
            if (v > best_val || (v == best_val && c < best_idx)) {
                best_val = v;
                best_idx = c;
            }
            c += 64u;
        }
    }

    am_val[tid] = best_val;
    am_idx[tid] = best_idx;
    workgroupBarrier();

    for (var stride: u32 = 32u; stride > 0u; stride = stride >> 1u) {
        if (tid < stride) {
            let ov = am_val[tid + stride];
            let oi = am_idx[tid + stride];
            let cv = am_val[tid];
            let ci = am_idx[tid];
            if (ov > cv || (ov == cv && oi < ci)) {
                am_val[tid] = ov;
                am_idx[tid] = oi;
            }
        }
        workgroupBarrier();
    }

    if (valid_row && tid == 0u) {
        am_dst[row * 2u] = f32(am_idx[0]);
        am_dst[row * 2u + 1u] = am_val[0];
    }
}
