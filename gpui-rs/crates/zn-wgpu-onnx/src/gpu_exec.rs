//! Zero-`unsafe` `wgpu 30` hybrid GPU/CPU ONNX graph execution engine.
//!
//! Pre-uploads all `F32` graph initializers to immutable GPU storage buffers at session
//! load time, encodes chains of GPU-accelerated F32 operators (plus zero-copy shape ops)
//! into batched `CommandEncoder` submissions with fresh per-batch dynamic-offset uniform
//! buffers, and seamlessly flushes + reads back only when a CPU-only operator or final
//! graph output needs host data.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::types::{ExecutionMode, OnnxGraph, OnnxResult, Tensor};

#[cfg(not(target_arch = "wasm32"))]
use std::future::Future;
#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZeroU64;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use bytemuck::{Pod, Zeroable};

#[cfg(not(target_arch = "wasm32"))]
use crate::types::{DType, OnnxError, OnnxNode, broadcast_shape, compute_strides, numel_checked};

#[cfg(not(target_arch = "wasm32"))]
const SHADER_SOURCE: &str = include_str!("shaders.wgsl");

#[cfg(not(target_arch = "wasm32"))]
const SHADER_F16_SOURCE: &str = include_str!("shaders_f16.wgsl");

/// Number of dynamic-offset uniform slots per command encoder batch.
#[cfg(not(target_arch = "wasm32"))]
const UNIFORM_SLOTS_PER_BATCH: usize = 4096;

/// Maximum byte size across all WGSL uniform parameter structs (`BinaryParams` = 96 bytes).
#[cfg(not(target_arch = "wasm32"))]
const MAX_UNIFORM_STRUCT_BYTES: usize = 96;

/// Flush + wait threshold for newly allocated activation buffers within one batch so
/// large vision models reclaim dead intermediate VRAM mid-graph.
#[cfg(not(target_arch = "wasm32"))]
const MAX_BATCH_ALLOC_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum wall-clock wait for a GPU submission + staging readback before failing over to CPU.
#[cfg(not(target_arch = "wasm32"))]
const GPU_POLL_TIMEOUT: Duration = Duration::from_secs(30);

/// Test-only one-shot GPU fault injection to verify runtime fallback, timeouts, device-loss,
/// and startup self-test rejection without needing broken hardware.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[derive(Debug, Clone, Copy)]
pub(crate) enum TestGpuFault {
    MidRunError,
    Timeout(Duration),
    DeviceLost,
    WrongSelfTest,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
std::thread_local! {
    static TEST_GPU_FAULT: std::cell::Cell<Option<TestGpuFault>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn set_test_gpu_fault(fault: Option<TestGpuFault>) {
    TEST_GPU_FAULT.with(|cell| cell.set(fault));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn take_test_gpu_fault() -> Option<TestGpuFault> {
    TEST_GPU_FAULT.with(|cell| cell.take())
}

/// Non-panicking error & device-lost recorder attached to a `wgpu::Device`.
#[cfg(not(target_arch = "wasm32"))]
struct GpuErrorState {
    device_lost: AtomicBool,
    last_error: Mutex<Option<String>>,
}

#[cfg(not(target_arch = "wasm32"))]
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

    fn check(&self) -> OnnxResult<()> {
        if self.device_lost.load(Ordering::Acquire) {
            let detail = self
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_else(|| "graphics device was lost".to_owned());
            return Err(OnnxError::Runtime(detail));
        }
        let err = self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(msg) = err {
            return Err(OnnxError::Runtime(msg));
        }
        Ok(())
    }
}

/// Maximum total VRAM retained across recycled activation buffers in `BufferPool`.
#[cfg(not(target_arch = "wasm32"))]
const MAX_POOL_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum cached buffers per power-of-two size bucket in `BufferPool`.
#[cfg(not(target_arch = "wasm32"))]
const MAX_POOL_PER_BUCKET: usize = 32;

/// Maximum total host-visible memory retained across recycled `MAP_READ` staging buffers.
#[cfg(not(target_arch = "wasm32"))]
const MAX_STAGING_POOL_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum cached staging buffers per power-of-two size bucket.
#[cfg(not(target_arch = "wasm32"))]
const MAX_STAGING_PER_BUCKET: usize = 8;

/// Alignment for packing multiple readback targets into a single staging buffer.
/// Strictly satisfies `wgpu::COPY_BUFFER_ALIGNMENT` (4) and keeps slices 256-byte aligned.
#[cfg(not(target_arch = "wasm32"))]
const STAGING_OFFSET_ALIGN: u64 = 256;

// ---------------------------------------------------------------------------
// Fused Conv/ConvTranspose activation descriptor & static fusion plan
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct FusedAct {
    mode: u32,
    alpha: f32,
    beta: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl FusedAct {
    const NONE: Self = Self {
        mode: 0,
        alpha: 0.0,
        beta: 0.0,
    };
    const RELU: Self = Self {
        mode: 1,
        alpha: 0.0,
        beta: 0.0,
    };
    const SILU: Self = Self {
        mode: 2,
        alpha: 0.0,
        beta: 0.0,
    };
    const GELU: Self = Self {
        mode: 5,
        alpha: 0.0,
        beta: 0.0,
    };
    const fn hard_swish(alpha: f32, beta: f32) -> Self {
        Self {
            mode: 3,
            alpha,
            beta,
        }
    }
    const fn hard_sigmoid(alpha: f32, beta: f32) -> Self {
        Self {
            mode: 4,
            alpha,
            beta,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct FusedOp {
    act: FusedAct,
    /// Optional initializer name fused from a trailing `Add(conv_out, bias_const)`.
    fused_bias: Option<String>,
    output_name: String,
    skip_nodes: Vec<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
struct FusionPlan {
    ops: HashMap<usize, FusedOp>,
    elided_tensors: HashSet<String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn is_scalar_init_approx(graph: &OnnxGraph, name: &str, expected: f32, tol: f32) -> bool {
    let Some(t) = graph.initializers.get(name) else {
        return false;
    };
    if t.len() != 1 || t.dtype() != DType::Float32 {
        return false;
    }
    t.as_f32()
        .ok()
        .and_then(|s| s.first().copied())
        .is_some_and(|v| (v - expected).abs() <= tol)
}

#[cfg(not(target_arch = "wasm32"))]
fn other_binary_input<'a>(node: &'a OnnxNode, known: &str) -> Option<&'a str> {
    if node.inputs.len() != 2 {
        return None;
    }
    if node.inputs[0] == known {
        Some(node.inputs[1].as_str())
    } else if node.inputs[1] == known {
        Some(node.inputs[0].as_str())
    } else {
        None
    }
}

/// Match decomposed exact GELU: `0.5 * x * (1 + erf(x / sqrt(2)))` across all 3 standard
/// multiplication orderings exported by PyTorch / PaddlePaddle.
#[cfg(not(target_arch = "wasm32"))]
fn match_decomposed_gelu(
    graph: &OnnxGraph,
    consumers: &HashMap<&str, Vec<usize>>,
    graph_outputs: &HashSet<&str>,
    claimed: &[bool],
    x_name: &str,
    pair: (usize, usize),
    min_idx: usize,
) -> Option<(String, Vec<usize>, Vec<String>)> {
    let (c0, c1) = pair;
    let (div_idx, other_idx) = if graph.nodes[c0].op_type == "Div" {
        (c0, c1)
    } else if graph.nodes[c1].op_type == "Div" {
        (c1, c0)
    } else {
        return None;
    };
    if div_idx <= min_idx || other_idx <= min_idx || claimed[div_idx] || claimed[other_idx] {
        return None;
    }
    let div_node = &graph.nodes[div_idx];
    if div_node.inputs.len() != 2
        || div_node.inputs[0] != x_name
        || !is_scalar_init_approx(graph, &div_node.inputs[1], std::f32::consts::SQRT_2, 1e-3)
    {
        return None;
    }
    let div_out = div_node.outputs.first().filter(|s| !s.is_empty())?;
    if graph_outputs.contains(div_out.as_str()) {
        return None;
    }
    let &[erf_idx] = consumers.get(div_out.as_str())?.as_slice() else {
        return None;
    };
    if erf_idx <= div_idx || claimed[erf_idx] || graph.nodes[erf_idx].op_type != "Erf" {
        return None;
    }
    let erf_out = graph.nodes[erf_idx].outputs.first().filter(|s| !s.is_empty())?;
    if graph_outputs.contains(erf_out.as_str()) {
        return None;
    }
    let &[add1_idx] = consumers.get(erf_out.as_str())?.as_slice() else {
        return None;
    };
    if add1_idx <= erf_idx || claimed[add1_idx] || graph.nodes[add1_idx].op_type != "Add" {
        return None;
    }
    let add1_other = other_binary_input(&graph.nodes[add1_idx], erf_out)?;
    if !is_scalar_init_approx(graph, add1_other, 1.0, 1e-4) {
        return None;
    }
    let add1_out = graph.nodes[add1_idx].outputs.first().filter(|s| !s.is_empty())?;
    if graph_outputs.contains(add1_out.as_str()) {
        return None;
    }
    let &[m_add_idx] = consumers.get(add1_out.as_str())?.as_slice() else {
        return None;
    };
    if m_add_idx <= add1_idx || claimed[m_add_idx] || graph.nodes[m_add_idx].op_type != "Mul" {
        return None;
    }
    if graph.nodes[other_idx].op_type != "Mul" {
        return None;
    }

    // Pattern A: Mul(x, add1_out) -> Mul(_, 0.5)
    if other_idx == m_add_idx {
        let m1_out = graph.nodes[m_add_idx].outputs.first().filter(|s| !s.is_empty())?;
        if graph_outputs.contains(m1_out.as_str()) {
            return None;
        }
        let &[m2_idx] = consumers.get(m1_out.as_str())?.as_slice() else {
            return None;
        };
        if m2_idx <= m_add_idx || claimed[m2_idx] || graph.nodes[m2_idx].op_type != "Mul" {
            return None;
        }
        let m2_other = other_binary_input(&graph.nodes[m2_idx], m1_out)?;
        if !is_scalar_init_approx(graph, m2_other, 0.5, 1e-4) {
            return None;
        }
        let z = graph.nodes[m2_idx].outputs.first().filter(|s| !s.is_empty())?;
        return Some((
            z.clone(),
            vec![div_idx, erf_idx, add1_idx, m_add_idx, m2_idx],
            vec![
                div_out.clone(),
                erf_out.clone(),
                add1_out.clone(),
                m1_out.clone(),
            ],
        ));
    }

    // Pattern B: Mul(x, 0.5) -> Mul(half_x, add1_out)
    if let Some(other_rhs) = other_binary_input(&graph.nodes[other_idx], x_name)
        && is_scalar_init_approx(graph, other_rhs, 0.5, 1e-4)
        && let Some(half_x) = graph.nodes[other_idx].outputs.first().filter(|s| !s.is_empty())
        && !graph_outputs.contains(half_x.as_str())
        && consumers.get(half_x.as_str()).map(Vec::as_slice) == Some(&[m_add_idx])
        && other_binary_input(&graph.nodes[m_add_idx], add1_out) == Some(half_x.as_str())
        && let Some(z) = graph.nodes[m_add_idx].outputs.first().filter(|s| !s.is_empty())
    {
        return Some((
            z.clone(),
            vec![div_idx, erf_idx, add1_idx, other_idx, m_add_idx],
            vec![
                div_out.clone(),
                erf_out.clone(),
                add1_out.clone(),
                half_x.clone(),
            ],
        ));
    }

    // Pattern C: Mul(add1_out, 0.5) -> Mul(x, half_add1)
    if let Some(m1_rhs) = other_binary_input(&graph.nodes[m_add_idx], add1_out)
        && is_scalar_init_approx(graph, m1_rhs, 0.5, 1e-4)
        && let Some(half_add1) = graph.nodes[m_add_idx].outputs.first().filter(|s| !s.is_empty())
        && !graph_outputs.contains(half_add1.as_str())
        && consumers.get(half_add1.as_str()).map(Vec::as_slice) == Some(&[other_idx])
        && other_binary_input(&graph.nodes[other_idx], x_name) == Some(half_add1.as_str())
        && let Some(z) = graph.nodes[other_idx].outputs.first().filter(|s| !s.is_empty())
    {
        return Some((
            z.clone(),
            vec![div_idx, erf_idx, add1_idx, m_add_idx, other_idx],
            vec![
                div_out.clone(),
                erf_out.clone(),
                add1_out.clone(),
                half_add1.clone(),
            ],
        ));
    }

    None
}

#[cfg(not(target_arch = "wasm32"))]
impl FusionPlan {
    fn build(graph: &OnnxGraph) -> Self {
        let graph_outputs: HashSet<&str> = graph.outputs.iter().map(|v| v.name.as_str()).collect();
        let mut consumers: HashMap<&str, Vec<usize>> = HashMap::with_capacity(graph.nodes.len() * 2);
        for (idx, node) in graph.nodes.iter().enumerate() {
            for inp in &node.inputs {
                if !inp.is_empty() {
                    consumers.entry(inp.as_str()).or_default().push(idx);
                }
            }
        }

        let mut claimed = vec![false; graph.nodes.len()];
        let mut ops = HashMap::new();
        let mut elided_tensors = HashSet::new();

        for (i, node) in graph.nodes.iter().enumerate() {
            if claimed[i] || (node.op_type != "Conv" && node.op_type != "ConvTranspose") {
                continue;
            }
            let Some(y0) = node.outputs.first().filter(|s| !s.is_empty()) else {
                continue;
            };
            if graph_outputs.contains(y0.as_str()) {
                continue;
            }

            let mut cur_tensor = y0.as_str();
            let mut cur_idx = i;
            let mut fused_bias: Option<String> = None;
            let mut skip_nodes: Vec<usize> = Vec::new();
            let mut local_elided: Vec<String> = Vec::new();

            // Step 1: Fuse `Conv(X, W) -> Add(y, const_bias)` when Conv has no built-in bias
            // and the initializer is a 1D or [1, C, 1, 1] / [C, 1, 1] per-channel bias.
            let has_builtin_bias = node.inputs.get(2).is_some_and(|s| !s.is_empty());
            if node.op_type == "Conv"
                && !has_builtin_bias
                && let Some(w_init) = node.inputs.get(1).and_then(|w| graph.initializers.get(w))
                && w_init.shape.len() == 4
                && let Some(&[add_idx]) = consumers.get(cur_tensor).map(Vec::as_slice)
                && add_idx > cur_idx
                && !claimed[add_idx]
                && graph.nodes[add_idx].op_type == "Add"
                && let Some(b_name) = other_binary_input(&graph.nodes[add_idx], cur_tensor)
                && let Some(b_init) = graph.initializers.get(b_name)
                && b_init.dtype() == DType::Float32
            {
                let out_c = w_init.shape[0];
                let bias_shape_ok = b_init.len() == out_c
                    && (b_init.shape == [out_c]
                        || b_init.shape == [1, out_c, 1, 1]
                        || b_init.shape == [out_c, 1, 1]);
                if bias_shape_ok
                    && let Some(add_out) = graph.nodes[add_idx].outputs.first().filter(|s| !s.is_empty())
                    && !node.inputs.iter().any(|inp| inp == add_out)
                {
                    local_elided.push(cur_tensor.to_owned());
                    skip_nodes.push(add_idx);
                    fused_bias = Some(b_name.to_owned());
                    cur_tensor = add_out.as_str();
                    cur_idx = add_idx;
                }
            }

            // Step 2: Skip any single-consumer trailing `Identity` chain (PaddlePaddle PIR).
            while !graph_outputs.contains(cur_tensor)
                && let Some(&[id_idx]) = consumers.get(cur_tensor).map(Vec::as_slice)
                && id_idx > cur_idx
                && !claimed[id_idx]
                && graph.nodes[id_idx].op_type == "Identity"
                && graph.nodes[id_idx].inputs.first().map(String::as_str) == Some(cur_tensor)
                && let Some(id_out) = graph.nodes[id_idx].outputs.first().filter(|s| !s.is_empty())
                && !node.inputs.iter().any(|inp| inp == id_out)
            {
                local_elided.push(cur_tensor.to_owned());
                skip_nodes.push(id_idx);
                cur_tensor = id_out.as_str();
                cur_idx = id_idx;
            }

            // Step 3: Fuse trailing activation (Relu / HardSwish / HardSigmoid / SiLU / GELU).
            let mut fused_act = FusedAct::NONE;
            if !graph_outputs.contains(cur_tensor)
                && let Some(y_consumers) = consumers.get(cur_tensor)
            {
                match *y_consumers.as_slice() {
                    [j] if j > cur_idx && !claimed[j] => {
                        let nj = &graph.nodes[j];
                        if nj.inputs.first().map(String::as_str) == Some(cur_tensor) {
                            let act = match nj.op_type.as_str() {
                                "Relu" => Some(FusedAct::RELU),
                                "HardSwish" => Some(FusedAct::hard_swish(1.0 / 6.0, 0.5)),
                                "HardSigmoid" => Some(FusedAct::hard_sigmoid(
                                    nj.attr_float("alpha", 0.2),
                                    nj.attr_float("beta", 0.5),
                                )),
                                "Gelu" if nj.attr_str("approximate", "none") == "none" => {
                                    Some(FusedAct::GELU)
                                }
                                _ => None,
                            };
                            if let Some(a) = act
                                && let Some(z) = nj.outputs.first().filter(|s| !s.is_empty())
                                && !node.inputs.iter().any(|inp| inp == z)
                            {
                                local_elided.push(cur_tensor.to_owned());
                                skip_nodes.push(j);
                                cur_tensor = z.as_str();
                                fused_act = a;
                            }
                        }
                    }
                    [c0, c1] if c0 != c1 => {
                        if let Some((z, gelu_skips, gelu_elided)) = match_decomposed_gelu(
                            graph,
                            &consumers,
                            &graph_outputs,
                            &claimed,
                            cur_tensor,
                            (c0, c1),
                            cur_idx,
                        ) && !node.inputs.iter().any(|inp| inp == &z)
                        {
                            local_elided.push(cur_tensor.to_owned());
                            local_elided.extend(gelu_elided);
                            skip_nodes.extend(gelu_skips);
                            // Borrow from graph via output string of the final skipped node.
                            if let Some(&last_skip) = skip_nodes.last()
                                && let Some(out_s) = graph.nodes[last_skip].outputs.first()
                            {
                                cur_tensor = out_s.as_str();
                            }
                            fused_act = FusedAct::GELU;
                        } else {
                            let (act_idx, mul_idx) = if graph.nodes[c0].op_type == "Mul" {
                                (c1, c0)
                            } else if graph.nodes[c1].op_type == "Mul" {
                                (c0, c1)
                            } else {
                                (0, 0)
                            };
                            if act_idx > cur_idx
                                && mul_idx > act_idx
                                && !claimed[act_idx]
                                && !claimed[mul_idx]
                            {
                                let act_node = &graph.nodes[act_idx];
                                let mul_node = &graph.nodes[mul_idx];
                                let act = if act_node.inputs.first().map(String::as_str)
                                    == Some(cur_tensor)
                                {
                                    match act_node.op_type.as_str() {
                                        "Sigmoid" => Some(FusedAct::SILU),
                                        "HardSigmoid" => Some(FusedAct::hard_swish(
                                            act_node.attr_float("alpha", 0.2),
                                            act_node.attr_float("beta", 0.5),
                                        )),
                                        _ => None,
                                    }
                                } else {
                                    None
                                };
                                if let Some(a) = act
                                    && let Some(s) =
                                        act_node.outputs.first().filter(|t| !t.is_empty())
                                    && !graph_outputs.contains(s.as_str())
                                    && consumers.get(s.as_str()).map(Vec::as_slice)
                                        == Some(&[mul_idx])
                                    && mul_node.inputs.len() == 2
                                    && ((mul_node.inputs[0] == cur_tensor
                                        && mul_node.inputs[1] == *s)
                                        || (mul_node.inputs[0] == *s
                                            && mul_node.inputs[1] == cur_tensor))
                                    && let Some(z) =
                                        mul_node.outputs.first().filter(|t| !t.is_empty())
                                    && !node.inputs.iter().any(|inp| inp == z)
                                {
                                    local_elided.push(cur_tensor.to_owned());
                                    local_elided.push(s.clone());
                                    skip_nodes.push(act_idx);
                                    skip_nodes.push(mul_idx);
                                    cur_tensor = z.as_str();
                                    fused_act = a;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if !skip_nodes.is_empty() {
                for &s in &skip_nodes {
                    claimed[s] = true;
                }
                elided_tensors.extend(local_elided);
                ops.insert(
                    i,
                    FusedOp {
                        act: fused_act,
                        fused_bias,
                        output_name: cur_tensor.to_owned(),
                        skip_nodes,
                    },
                );
            }
        }

        Self {
            ops,
            elided_tensors,
        }
    }
}

// ---------------------------------------------------------------------------
// Power-of-two GPU activation buffer pool
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct BufferPool {
    buckets: HashMap<u64, Vec<(u64, wgpu::Buffer)>>,
    total_bytes: u64,
    next_batch_id: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl BufferPool {
    fn bucket_size(numel: usize, max_binding: u64) -> u64 {
        let raw = (numel.max(1) as u64).saturating_mul(4);
        let pow2 = raw.checked_next_power_of_two().unwrap_or(raw);
        pow2.max(256).min(max_binding)
    }

    fn next_batch(&mut self) -> u64 {
        self.next_batch_id = self.next_batch_id.wrapping_add(1).max(1);
        self.next_batch_id
    }

    fn acquire(&mut self, size: u64) -> Option<wgpu::Buffer> {
        let (_, buf) = self.buckets.get_mut(&size)?.pop()?;
        self.total_bytes = self.total_bytes.saturating_sub(size);
        Some(buf)
    }

    /// Acquire a pooled buffer that was NOT released during `current_batch`, ensuring
    /// `queue.write_buffer` cannot overwrite a buffer still referenced by unsubmitted
    /// commands in the active encoder.
    fn acquire_clean(&mut self, size: u64, current_batch: u64) -> Option<wgpu::Buffer> {
        let bucket = self.buckets.get_mut(&size)?;
        let idx = bucket.iter().position(|(rel, _)| *rel != current_batch)?;
        let (_, buf) = bucket.swap_remove(idx);
        self.total_bytes = self.total_bytes.saturating_sub(size);
        Some(buf)
    }

    fn release(&mut self, buf: wgpu::Buffer, batch_id: u64) {
        let sz = buf.size();
        if self.total_bytes.saturating_add(sz) > MAX_POOL_BYTES {
            return;
        }
        let bucket = self.buckets.entry(sz).or_default();
        if bucket.len() >= MAX_POOL_PER_BUCKET {
            return;
        }
        bucket.push((batch_id, buf));
        self.total_bytes = self.total_bytes.saturating_add(sz);
    }
}

// ---------------------------------------------------------------------------
// Power-of-two `MAP_READ` staging buffer pool
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct StagingPool {
    buckets: HashMap<u64, Vec<wgpu::Buffer>>,
    total_bytes: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl StagingPool {
    fn bucket_size(byte_len: u64) -> u64 {
        let min = byte_len.max(STAGING_OFFSET_ALIGN);
        min.checked_next_power_of_two().unwrap_or(min)
    }

    fn acquire(&mut self, size: u64) -> Option<wgpu::Buffer> {
        let buf = self.buckets.get_mut(&size)?.pop()?;
        self.total_bytes = self.total_bytes.saturating_sub(size);
        Some(buf)
    }

    fn release(&mut self, buf: wgpu::Buffer) {
        let sz = buf.size();
        if self.total_bytes.saturating_add(sz) > MAX_STAGING_POOL_BYTES {
            return;
        }
        let bucket = self.buckets.entry(sz).or_default();
        if bucket.len() >= MAX_STAGING_PER_BUCKET {
            return;
        }
        bucket.push(buf);
        self.total_bytes = self.total_bytes.saturating_add(sz);
    }
}

// ---------------------------------------------------------------------------
// 16-byte-aligned scalar WGSL uniform parameter structs
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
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

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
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

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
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
    mode: u32,
    count_include_pad: u32,
    _p0: u32,
    _p1: u32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Resize2dParams {
    batch: u32,
    channels: u32,
    in_h: u32,
    in_w: u32,
    out_h: u32,
    out_w: u32,
    mode: u32,
    coord_mode: u32,
    nearest_mode: u32,
    _p0: u32,
    scale_h: f32,
    scale_w: f32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BatchNormParams {
    total: u32,
    channels: u32,
    spatial: u32,
    eps: f32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LayerNormParams {
    rows: u32,
    hidden: u32,
    eps: f32,
    has_bias: u32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SoftmaxParams {
    outer: u32,
    axis_len: u32,
    inner: u32,
    _pad: u32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ReduceParams {
    outer: u32,
    axis_len: u32,
    inner: u32,
    op: u32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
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

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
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

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BinaryParams {
    total: u32,
    op: u32,
    rank: u32,
    fast_mode: u32,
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

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct UnaryParams {
    total: u32,
    op: u32,
    param0: f32,
    param1: f32,
}

#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ArgmaxParams {
    rows: u32,
    cols: u32,
    _p0: u32,
    _p1: u32,
}

#[cfg(not(target_arch = "wasm32"))]
const _: () = {
    assert!(std::mem::size_of::<Conv2dParams>() == 80);
    assert!(std::mem::size_of::<MatMulParams>() == 96);
    assert!(std::mem::size_of::<Pool2dParams>() == 80);
    assert!(std::mem::size_of::<Resize2dParams>() == 48);
    assert!(std::mem::size_of::<BatchNormParams>() == 16);
    assert!(std::mem::size_of::<LayerNormParams>() == 16);
    assert!(std::mem::size_of::<SoftmaxParams>() == 16);
    assert!(std::mem::size_of::<ReduceParams>() == 16);
    assert!(std::mem::size_of::<TransposeParams>() == 64);
    assert!(std::mem::size_of::<ConcatParams>() == 32);
    assert!(std::mem::size_of::<BinaryParams>() == 96);
    assert!(std::mem::size_of::<UnaryParams>() == 16);
    assert!(std::mem::size_of::<ArgmaxParams>() == 16);
    assert!(std::mem::size_of::<BinaryParams>() <= MAX_UNIFORM_STRUCT_BYTES);
};

// ---------------------------------------------------------------------------
// GPU runtime state
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
struct PipelinePair {
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

#[cfg(not(target_arch = "wasm32"))]
struct GpuPipelines {
    module: wgpu::ShaderModule,
    conv2d: OnceLock<PipelinePair>,
    conv2d_tiled: OnceLock<PipelinePair>,
    conv2d_tiled_4x4: OnceLock<PipelinePair>,
    conv2d_depthwise: OnceLock<PipelinePair>,
    conv_transpose2d: OnceLock<PipelinePair>,
    matmul_batched: OnceLock<PipelinePair>,
    matmul_batched_4x4: OnceLock<PipelinePair>,
    pool2d: OnceLock<PipelinePair>,
    resize_2d: OnceLock<PipelinePair>,
    batch_norm: OnceLock<PipelinePair>,
    layer_norm: OnceLock<PipelinePair>,
    softmax_axis: OnceLock<PipelinePair>,
    reduce_axis: OnceLock<PipelinePair>,
    transpose_nd: OnceLock<PipelinePair>,
    concat_axis: OnceLock<PipelinePair>,
    slice_axis: OnceLock<PipelinePair>,
    elementwise_binary: OnceLock<PipelinePair>,
    elementwise_unary: OnceLock<PipelinePair>,
    argmax_last_axis: OnceLock<PipelinePair>,
}

#[cfg(not(target_arch = "wasm32"))]
struct F16Pipelines {
    module: wgpu::ShaderModule,
    conv2d_tiled_4x4: OnceLock<PipelinePair>,
    conv2d_depthwise: OnceLock<PipelinePair>,
    matmul_batched_4x4_lhs: OnceLock<PipelinePair>,
    matmul_batched_4x4_rhs: OnceLock<PipelinePair>,
}

#[cfg(not(target_arch = "wasm32"))]
impl F16Pipelines {
    fn new(module: wgpu::ShaderModule) -> Self {
        Self {
            module,
            conv2d_tiled_4x4: OnceLock::new(),
            conv2d_depthwise: OnceLock::new(),
            matmul_batched_4x4_lhs: OnceLock::new(),
            matmul_batched_4x4_rhs: OnceLock::new(),
        }
    }

    fn conv2d_tiled_4x4(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv2d_tiled_4x4.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv2d_tiled_4x4_f16",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn conv2d_depthwise(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv2d_depthwise.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv2d_depthwise_f16",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn matmul_batched_4x4_lhs(&self, device: &wgpu::Device) -> &PipelinePair {
        self.matmul_batched_4x4_lhs.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "matmul_batched_4x4_f16_lhs",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<MatMulParams>()),
                ],
            )
        })
    }

    fn matmul_batched_4x4_rhs(&self, device: &wgpu::Device) -> &PipelinePair {
        self.matmul_batched_4x4_rhs.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "matmul_batched_4x4_f16_rhs",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<MatMulParams>()),
                ],
            )
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    provider_label: String,
    slot_stride: usize,
    max_wg_per_dim: u32,
    max_buffer_size: u64,
    max_storage_binding_size: u64,
    error_state: Arc<GpuErrorState>,
    pipelines: GpuPipelines,
    f16_pipelines: Option<F16Pipelines>,
    dummy_buf: Arc<wgpu::Buffer>,
    /// Pre-uploaded `F32` initializers keyed by initializer name.
    initializers: HashMap<String, Arc<wgpu::Buffer>>,
    /// Pre-converted `F16` weight buffers for static Conv/MatMul weights (when `SHADER_F16` is active).
    initializers_f16: HashMap<String, Arc<wgpu::Buffer>>,
    /// Pre-packed `[scale, bias, mean, var]` buffers for static `BatchNormalization` nodes,
    /// keyed by node index -> `(channels, packed_buffer)`.
    bn_packed_stats: HashMap<usize, (usize, Arc<wgpu::Buffer>)>,
    /// Precomputed Conv/ConvTranspose + activation fusion plan.
    fusion: FusionPlan,
    /// Power-of-two activation buffer pool recycled across dead intermediates and runs.
    buffer_pool: Mutex<BufferPool>,
    /// Power-of-two `MAP_READ` staging buffer pool recycled across readbacks.
    staging_pool: Mutex<StagingPool>,
    /// Idle dynamic-offset uniform rings recycled across completed runs.
    uniform_pool: Mutex<Vec<wgpu::Buffer>>,
}

/// Shape and per-row `(argmax_idx, max_val)` pairs returned by [`WgpuOnnxSession::run_with_argmax_last_axis`].
pub type ArgmaxOutput = (Vec<usize>, Vec<(usize, f32)>);

/// Hybrid CPU/GPU ONNX inference session backed by `wgpu 30`.
pub struct WgpuOnnxSession {
    graph: OnnxGraph,
    provider: String,
    #[cfg(not(target_arch = "wasm32"))]
    gpu: Option<GpuContext>,
}

const fn assert_send<T: Send>() {}
const _: () = assert_send::<WgpuOnnxSession>();

impl WgpuOnnxSession {
    /// Construct a session from a parsed [`OnnxGraph`].
    ///
    /// When `mode == ExecutionMode::Auto`, initializes a hardware `wgpu 30` compute device
    /// (skipping `Noop` and `Cpu` adapters) and pre-uploads all `F32` initializers. Falls
    /// back automatically to pure-Rust CPU execution if no hardware GPU adapter is available.
    pub fn from_graph(graph: OnnxGraph, mode: ExecutionMode) -> OnnxResult<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if mode == ExecutionMode::Auto {
                match GpuContext::try_new(&graph) {
                    Ok(ctx) => {
                        let provider = ctx.provider_label.clone();
                        log::info!(
                            "zn-wgpu-onnx: initialized {} for graph '{}' ({} nodes, {} gpu initializers)",
                            provider,
                            graph.name,
                            graph.nodes.len(),
                            ctx.initializers.len()
                        );
                        return Ok(Self {
                            graph,
                            provider,
                            gpu: Some(ctx),
                        });
                    }
                    Err(e) => {
                        log::info!(
                            "zn-wgpu-onnx: hardware GPU unavailable ({e}); falling back to CPU for '{}'",
                            graph.name
                        );
                    }
                }
            }
            Ok(Self {
                graph,
                provider: "cpu".to_owned(),
                gpu: None,
            })
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = mode;
            Ok(Self {
                graph,
                provider: "cpu".to_owned(),
            })
        }
    }

    /// Parse an `.onnx` file from disk and construct a [`WgpuOnnxSession`].
    pub fn from_file(path: &Path, mode: ExecutionMode) -> OnnxResult<Self> {
        let graph = crate::onnx_proto::parse_onnx_file(path)?;
        Self::from_graph(graph, mode)
    }

    /// Borrow the underlying parsed ONNX computation graph.
    pub fn graph(&self) -> &OnnxGraph {
        &self.graph
    }

    /// Execution provider description (e.g. `"wgpu (NVIDIA ... / Dx12)"` or `"cpu"`).
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Returns `true` when executing with hardware `wgpu` acceleration.
    pub fn is_gpu(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.gpu.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Disable GPU acceleration for this session and stay on CPU.
    pub fn disable_gpu(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.gpu = None;
        }
        self.provider = "cpu".to_owned();
    }

    /// Run one cheap deterministic input on both GPU and CPU and verify all outputs are finite
    /// with cosine similarity > 0.999. If the GPU disagrees or errors, disables GPU for this
    /// session and returns `false`.
    pub fn verify_gpu_against_cpu(&mut self, feeds: &HashMap<String, Tensor>) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(gpu) = &self.gpu else {
                return false;
            };
            let t0 = Instant::now();
            let gpu_res = run_graph_hybrid(&self.graph, gpu, feeds, None);
            let cpu_res = crate::cpu_ops::run_graph_cpu(&self.graph, feeds, None);
            match (gpu_res, cpu_res) {
                (Ok(gpu_map), Ok(cpu_map)) => {
                    let mut min_cos = 1.0f64;
                    for (name, cpu_t) in &cpu_map {
                        let Some(gpu_t) = gpu_map.get(name) else {
                            log::warn!(
                                "zn-wgpu-onnx: GPU self-test missing output '{name}' for '{}'; falling back to CPU",
                                self.graph.name
                            );
                            self.disable_gpu();
                            return false;
                        };
                        let (Ok(gs), Ok(cs)) = (gpu_t.as_f32(), cpu_t.as_f32()) else {
                            continue;
                        };
                        if gs.len() != cs.len() || gs.iter().any(|v| !v.is_finite()) {
                            log::warn!(
                                "zn-wgpu-onnx: GPU self-test produced non-finite/mismatched output for '{}'; falling back to CPU",
                                self.graph.name
                            );
                            self.disable_gpu();
                            return false;
                        }
                        let mut dot = 0.0f64;
                        let mut ng = 0.0f64;
                        let mut nc = 0.0f64;
                        for (&gv, &cv) in gs.iter().zip(cs.iter()) {
                            dot += f64::from(gv) * f64::from(cv);
                            ng += f64::from(gv) * f64::from(gv);
                            nc += f64::from(cv) * f64::from(cv);
                        }
                        if ng > 1e-12 && nc > 1e-12 {
                            let cos = dot / (ng.sqrt() * nc.sqrt());
                            min_cos = min_cos.min(cos);
                            if !cos.is_finite() || cos <= 0.999 {
                                log::warn!(
                                    "zn-wgpu-onnx: GPU self-test failed for '{}' (cosine={cos:.6} <= 0.999); falling back to CPU",
                                    self.graph.name
                                );
                                self.disable_gpu();
                                return false;
                            }
                        }
                    }
                    log::info!(
                        "zn-wgpu-onnx: GPU self-test passed for '{}' in {:.1} ms (cosine={min_cos:.6})",
                        self.graph.name,
                        t0.elapsed().as_secs_f64() * 1000.0
                    );
                    true
                }
                (Err(err), _) => {
                    log::warn!(
                        "zn-wgpu-onnx: GPU self-test errored for '{}' ({err}); falling back to CPU",
                        self.graph.name
                    );
                    self.disable_gpu();
                    false
                }
                (_, Err(err)) => {
                    log::warn!(
                        "zn-wgpu-onnx: CPU reference self-test errored for '{}' ({err}); disabling GPU",
                        self.graph.name
                    );
                    self.disable_gpu();
                    false
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = feeds;
            false
        }
    }

    /// Run inference on GPU only (no `cpu_ops` fallback). Disables GPU on error and returns `Err`
    /// so callers with a faster CPU engine (such as `rten` for PP-OCRv6) can take over cleanly.
    pub fn run_gpu_only(
        &mut self,
        feeds: &HashMap<String, Tensor>,
        wanted_outputs: Option<&[&str]>,
    ) -> OnnxResult<HashMap<String, Tensor>> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(gpu) = &self.gpu {
            match run_graph_hybrid(&self.graph, gpu, feeds, wanted_outputs) {
                Ok(out) => return Ok(out),
                Err(err) => {
                    log::warn!(
                        "zn-wgpu-onnx: GPU run failed for '{}' ({err}); disabling GPU for this session",
                        self.graph.name
                    );
                    self.disable_gpu();
                    return Err(err);
                }
            }
        }
        Err(crate::types::OnnxError::Runtime(
            "graphics device is disabled for this session".to_owned(),
        ))
    }

    /// Run GPU-only inference with on-GPU `argmax_last_axis` (no `cpu_ops` fallback). Disables GPU
    /// on error and returns `Err` so callers with a faster CPU engine (such as `rten`) can take over.
    pub fn run_with_argmax_last_axis_gpu_only(
        &mut self,
        feeds: &HashMap<String, Tensor>,
        output_name: Option<&str>,
    ) -> OnnxResult<ArgmaxOutput> {
        let target_name = output_name
            .map(str::to_owned)
            .or_else(|| self.graph.outputs.first().map(|o| o.name.clone()))
            .ok_or_else(|| {
                crate::types::OnnxError::Runtime(format!(
                    "graph '{}' has no outputs",
                    self.graph.name
                ))
            })?;

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(gpu) = &self.gpu {
            match run_graph_hybrid_argmax(&self.graph, gpu, feeds, &target_name) {
                Ok(out) => return Ok(out),
                Err(err) => {
                    log::warn!(
                        "zn-wgpu-onnx: GPU argmax run failed for '{}' ({err}); disabling GPU for this session",
                        self.graph.name
                    );
                    self.disable_gpu();
                    return Err(err);
                }
            }
        }
        Err(crate::types::OnnxError::Runtime(
            "graphics device is disabled for this session".to_owned(),
        ))
    }

    /// Run inference on `feeds` and return the requested outputs (or all graph outputs when
    /// `wanted_outputs` is `None`). Falls back to CPU for this session if GPU execution fails.
    pub fn run(
        &mut self,
        feeds: &HashMap<String, Tensor>,
        wanted_outputs: Option<&[&str]>,
    ) -> OnnxResult<HashMap<String, Tensor>> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(gpu) = &self.gpu {
            match run_graph_hybrid(&self.graph, gpu, feeds, wanted_outputs) {
                Ok(out) => return Ok(out),
                Err(err) => {
                    log::warn!(
                        "zn-wgpu-onnx: GPU run failed for '{}' ({err}); falling back to CPU for this session",
                        self.graph.name
                    );
                    self.disable_gpu();
                }
            }
        }

        crate::cpu_ops::run_graph_cpu(&self.graph, feeds, wanted_outputs)
    }

    /// Run inference and reduce the last axis of `output_name` (or the first graph output) to
    /// `(argmax_idx, max_val)` on the GPU before readback, avoiding multi-hundred-MB PCIe
    /// transfers on large classification / CTC vocabularies (e.g. PP-OCRv6 `[B, T, 18710]`).
    /// Falls back to CPU for this session if GPU execution fails.
    pub fn run_with_argmax_last_axis(
        &mut self,
        feeds: &HashMap<String, Tensor>,
        output_name: Option<&str>,
    ) -> OnnxResult<ArgmaxOutput> {
        let target_name = output_name
            .map(str::to_owned)
            .or_else(|| self.graph.outputs.first().map(|o| o.name.clone()))
            .ok_or_else(|| {
                crate::types::OnnxError::Runtime(format!(
                    "graph '{}' has no outputs",
                    self.graph.name
                ))
            })?;

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(gpu) = &self.gpu {
            match run_graph_hybrid_argmax(&self.graph, gpu, feeds, &target_name) {
                Ok(out) => return Ok(out),
                Err(err) => {
                    log::warn!(
                        "zn-wgpu-onnx: GPU argmax run failed for '{}' ({err}); falling back to CPU for this session",
                        self.graph.name
                    );
                    self.disable_gpu();
                }
            }
        }

        let wanted = [target_name.as_str()];
        let outputs = crate::cpu_ops::run_graph_cpu(&self.graph, feeds, Some(&wanted))?;
        let tensor = outputs.get(&target_name).ok_or_else(|| {
            crate::types::OnnxError::Runtime(format!("missing output '{target_name}'"))
        })?;
        argmax_last_axis_cpu(tensor)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn compute_last_use<'a>(graph: &'a OnnxGraph, wanted: &[&'a str]) -> HashMap<&'a str, usize> {
    let mut last_use: HashMap<&'a str, usize> = HashMap::new();
    for (idx, node) in graph.nodes.iter().enumerate() {
        for inp in &node.inputs {
            if !inp.is_empty() {
                last_use.insert(inp.as_str(), idx);
            }
        }
    }
    for &out_name in wanted {
        last_use.insert(out_name, usize::MAX);
    }
    last_use
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_wanted_names<'a>(
    graph: &'a OnnxGraph,
    wanted_outputs: Option<&'a [&'a str]>,
) -> Vec<&'a str> {
    match wanted_outputs {
        Some(list) => list.to_vec(),
        None => graph.outputs.iter().map(|v| v.name.as_str()).collect(),
    }
}

// ---------------------------------------------------------------------------
// Native `wgpu 30` hybrid GPU/CPU implementation
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
struct RuntimeValue {
    shape: Vec<usize>,
    dtype: DType,
    cpu: Option<Tensor>,
    gpu: Option<Arc<wgpu::Buffer>>,
    pooled: bool,
}

#[cfg(not(target_arch = "wasm32"))]
enum GpuDispatchOutcome {
    Executed(Vec<(String, RuntimeValue)>),
    FallbackToCpu,
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuContext {
    fn try_new(graph: &OnnxGraph) -> OnnxResult<Self> {
        let setup = zn_gpu_lock::hold();
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.flags = wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL.with_env();
        if let Some(backends) = wgpu::Backends::from_env() {
            desc.backends = backends;
        }
        let instance = wgpu::Instance::new(desc);

        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|e| OnnxError::GpuUnavailable(format!("no wgpu adapter: {e}")))?;

        let info = adapter.get_info();
        if info.backend == wgpu::Backend::Noop || info.device_type == wgpu::DeviceType::Cpu {
            return Err(OnnxError::GpuUnavailable(format!(
                "skipping non-hardware wgpu adapter '{}' ({:?})",
                info.name, info.backend
            )));
        }
        // Opt-in via `ZN_WGPU_F16=1`: scalar f16 storage/workgroup tiles were measured slower
        // and slightly less accurate than our f32 4x4 kernels on Intel Arc Xe2 Vulkan, while
        // remaining available for testing on GPUs with faster native f16 scalar paths.
        let use_f16 = adapter.features().contains(wgpu::Features::SHADER_F16)
            && std::env::var_os("ZN_WGPU_F16").is_some();
        let provider_label = if use_f16 {
            format!("wgpu ({} / {:?} +f16)", info.name, info.backend)
        } else {
            format!("wgpu ({} / {:?})", info.name, info.backend)
        };

        let adapter_limits = adapter.limits();
        let mut required_limits = wgpu::Limits::default();
        required_limits.max_storage_buffer_binding_size = required_limits
            .max_storage_buffer_binding_size
            .max(
                adapter_limits
                    .max_storage_buffer_binding_size
                    .min(256 * 1024 * 1024),
            );
        required_limits.max_buffer_size = required_limits
            .max_buffer_size
            .max(adapter_limits.max_buffer_size.min(256 * 1024 * 1024));

        let required_features = if use_f16 {
            wgpu::Features::SHADER_F16
        } else {
            wgpu::Features::empty()
        };

        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("zinc-wgpu-onnx"),
            required_features,
            required_limits,
            ..Default::default()
        }))
        .map_err(|e| OnnxError::GpuUnavailable(format!("wgpu request_device failed: {e}")))?;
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
        let min_uniform_align = (limits.min_uniform_buffer_offset_alignment as usize).max(16);
        let slot_stride = MAX_UNIFORM_STRUCT_BYTES.next_multiple_of(min_uniform_align);
        let max_wg_per_dim = limits.max_compute_workgroups_per_dimension;
        let max_buffer_size = to_u64(limits.max_buffer_size);
        let max_storage_binding_size =
            to_u64(limits.max_storage_buffer_binding_size).min(max_buffer_size);

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("zinc-wgpu-onnx-wgsl"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });
        let pipelines = GpuPipelines::new(module);

        let f16_pipelines = if use_f16 {
            let f16_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("zinc-wgpu-onnx-wgsl-f16"),
                source: wgpu::ShaderSource::Wgsl(SHADER_F16_SOURCE.into()),
            });
            Some(F16Pipelines::new(f16_module))
        } else {
            None
        };

        let dummy_buf = Arc::new(upload_f32_buffer(&device, &queue, "onnx-dummy-4b", &[0.0]));

        // Track static weight initializers referenced by Conv/MatMul so we only allocate f16
        // weight copies where f16 kernels actually read them.
        let mut f16_weight_names: HashSet<&str> = HashSet::new();
        if use_f16 {
            for node in &graph.nodes {
                match node.op_type.as_str() {
                    "Conv" => {
                        if let Some(w) = node.inputs.get(1).filter(|s| !s.is_empty()) {
                            f16_weight_names.insert(w.as_str());
                        }
                    }
                    "MatMul" => {
                        for inp in node.inputs.iter().take(2) {
                            if !inp.is_empty() {
                                f16_weight_names.insert(inp.as_str());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Pre-upload all F32 graph initializers that fit within the device binding limit.
        let mut initializers = HashMap::with_capacity(graph.initializers.len());
        let mut initializers_f16 = HashMap::with_capacity(f16_weight_names.len());
        for (name, tensor) in &graph.initializers {
            if tensor.dtype() != DType::Float32 {
                continue;
            }
            let byte_len = (tensor.len().max(1) as u64).saturating_mul(4);
            if byte_len > max_storage_binding_size {
                continue;
            }
            if let Ok(slice) = tensor.as_f32() {
                let buf = upload_f32_buffer(&device, &queue, name, slice);
                initializers.insert(name.clone(), Arc::new(buf));
                if use_f16
                    && f16_weight_names.contains(name.as_str())
                    && let Some(buf_f16) = upload_f16_buffer(&device, &queue, name, slice)
                {
                    initializers_f16.insert(name.clone(), Arc::new(buf_f16));
                }
            }
        }

        // Pre-pack `[scale, bias, mean, var]` buffers for static BatchNormalization nodes.
        let mut bn_packed_stats = HashMap::new();
        for (node_idx, node) in graph.nodes.iter().enumerate() {
            if node.op_type != "BatchNormalization" || node.inputs.len() < 5 {
                continue;
            }
            let (s_n, b_n, m_n, v_n) = (
                &node.inputs[1],
                &node.inputs[2],
                &node.inputs[3],
                &node.inputs[4],
            );
            let (Some(ts), Some(tb), Some(tm), Some(tv)) = (
                graph.initializers.get(s_n),
                graph.initializers.get(b_n),
                graph.initializers.get(m_n),
                graph.initializers.get(v_n),
            ) else {
                continue;
            };
            let (Ok(s), Ok(b), Ok(m), Ok(v)) =
                (ts.as_f32(), tb.as_f32(), tm.as_f32(), tv.as_f32())
            else {
                continue;
            };
            let c = s.len();
            if c == 0 || b.len() != c || m.len() != c || v.len() != c {
                continue;
            }
            let packed_bytes = (4 * c as u64).saturating_mul(4);
            if packed_bytes > max_storage_binding_size {
                continue;
            }
            let mut packed = Vec::with_capacity(4 * c);
            packed.extend_from_slice(s);
            packed.extend_from_slice(b);
            packed.extend_from_slice(m);
            packed.extend_from_slice(v);
            let buf = upload_f32_buffer(&device, &queue, &format!("bn-stats-{node_idx}"), &packed);
            bn_packed_stats.insert(node_idx, (c, Arc::new(buf)));
        }

        let fusion = FusionPlan::build(graph);
        error_state.check()?;

        Ok(Self {
            device,
            queue,
            provider_label,
            slot_stride,
            max_wg_per_dim,
            max_buffer_size,
            max_storage_binding_size,
            error_state,
            pipelines,
            f16_pipelines,
            dummy_buf,
            initializers,
            initializers_f16,
            bn_packed_stats,
            fusion,
            buffer_pool: Mutex::new(BufferPool::default()),
            staging_pool: Mutex::new(StagingPool::default()),
            uniform_pool: Mutex::new(Vec::new()),
        })
    }

    fn acquire_staging(&self, size: u64) -> wgpu::Buffer {
        if let Ok(mut pool) = self.staging_pool.lock()
            && let Some(buf) = pool.acquire(size)
        {
            return buf;
        }
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("zinc-onnx-staging"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn release_staging(&self, buf: wgpu::Buffer) {
        if let Ok(mut pool) = self.staging_pool.lock() {
            pool.release(buf);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuPipelines {
    fn new(module: wgpu::ShaderModule) -> Self {
        Self {
            module,
            conv2d: OnceLock::new(),
            conv2d_tiled: OnceLock::new(),
            conv2d_tiled_4x4: OnceLock::new(),
            conv2d_depthwise: OnceLock::new(),
            conv_transpose2d: OnceLock::new(),
            matmul_batched: OnceLock::new(),
            matmul_batched_4x4: OnceLock::new(),
            pool2d: OnceLock::new(),
            resize_2d: OnceLock::new(),
            batch_norm: OnceLock::new(),
            layer_norm: OnceLock::new(),
            softmax_axis: OnceLock::new(),
            reduce_axis: OnceLock::new(),
            transpose_nd: OnceLock::new(),
            concat_axis: OnceLock::new(),
            slice_axis: OnceLock::new(),
            elementwise_binary: OnceLock::new(),
            elementwise_unary: OnceLock::new(),
            argmax_last_axis: OnceLock::new(),
        }
    }

    fn conv2d(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv2d.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv2d",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn conv2d_tiled(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv2d_tiled.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv2d_tiled",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn conv2d_tiled_4x4(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv2d_tiled_4x4.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv2d_tiled_4x4",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn conv2d_depthwise(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv2d_depthwise.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv2d_depthwise",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn conv_transpose2d(&self, device: &wgpu::Device) -> &PipelinePair {
        self.conv_transpose2d.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "conv_transpose2d",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<Conv2dParams>()),
                ],
            )
        })
    }

    fn matmul_batched(&self, device: &wgpu::Device) -> &PipelinePair {
        self.matmul_batched.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "matmul_batched",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<MatMulParams>()),
                ],
            )
        })
    }

    fn matmul_batched_4x4(&self, device: &wgpu::Device) -> &PipelinePair {
        self.matmul_batched_4x4.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "matmul_batched_4x4",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<MatMulParams>()),
                ],
            )
        })
    }

    fn pool2d(&self, device: &wgpu::Device) -> &PipelinePair {
        self.pool2d.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "pool2d",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<Pool2dParams>()),
                ],
            )
        })
    }

    fn resize_2d(&self, device: &wgpu::Device) -> &PipelinePair {
        self.resize_2d.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "resize_2d",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<Resize2dParams>()),
                ],
            )
        })
    }

    fn batch_norm(&self, device: &wgpu::Device) -> &PipelinePair {
        self.batch_norm.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "batch_norm",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, false),
                    bgl_uniform_dynamic(3, std::mem::size_of::<BatchNormParams>()),
                ],
            )
        })
    }

    fn layer_norm(&self, device: &wgpu::Device) -> &PipelinePair {
        self.layer_norm.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "layer_norm",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, true),
                    bgl_storage(3, false),
                    bgl_uniform_dynamic(4, std::mem::size_of::<LayerNormParams>()),
                ],
            )
        })
    }

    fn softmax_axis(&self, device: &wgpu::Device) -> &PipelinePair {
        self.softmax_axis.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "softmax_axis",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<SoftmaxParams>()),
                ],
            )
        })
    }

    fn reduce_axis(&self, device: &wgpu::Device) -> &PipelinePair {
        self.reduce_axis.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "reduce_axis",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<ReduceParams>()),
                ],
            )
        })
    }

    fn transpose_nd(&self, device: &wgpu::Device) -> &PipelinePair {
        self.transpose_nd.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "transpose_nd",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<TransposeParams>()),
                ],
            )
        })
    }

    fn concat_axis(&self, device: &wgpu::Device) -> &PipelinePair {
        self.concat_axis.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "concat_axis",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<ConcatParams>()),
                ],
            )
        })
    }

    fn slice_axis(&self, device: &wgpu::Device) -> &PipelinePair {
        self.slice_axis.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "slice_axis",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<ConcatParams>()),
                ],
            )
        })
    }

    fn elementwise_binary(&self, device: &wgpu::Device) -> &PipelinePair {
        self.elementwise_binary.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "elementwise_binary",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, true),
                    bgl_storage(2, false),
                    bgl_uniform_dynamic(3, std::mem::size_of::<BinaryParams>()),
                ],
            )
        })
    }

    fn elementwise_unary(&self, device: &wgpu::Device) -> &PipelinePair {
        self.elementwise_unary.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "elementwise_unary",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<UnaryParams>()),
                ],
            )
        })
    }

    fn argmax_last_axis(&self, device: &wgpu::Device) -> &PipelinePair {
        self.argmax_last_axis.get_or_init(|| {
            create_pipeline(
                device,
                &self.module,
                "argmax_last_axis",
                &[
                    bgl_storage(0, true),
                    bgl_storage(1, false),
                    bgl_uniform_dynamic(2, std::mem::size_of::<ArgmaxParams>()),
                ],
            )
        })
    }
}

// ---------------------------------------------------------------------------
// CommandEncoder + fresh-per-batch dynamic-offset uniform buffer manager
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
struct GpuBatch<'a> {
    gpu: &'a GpuContext,
    encoder: wgpu::CommandEncoder,
    uniform_buf: wgpu::Buffer,
    uniform_bytes: Vec<u8>,
    used_slots: usize,
    has_dispatches: bool,
    batch_alloc_bytes: u64,
    batch_id: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> GpuBatch<'a> {
    fn next_batch_id(gpu: &GpuContext) -> u64 {
        gpu.buffer_pool.lock().map_or(0, |mut p| p.next_batch())
    }

    fn acquire_uniform_ring(gpu: &GpuContext, cap: usize) -> wgpu::Buffer {
        if let Ok(mut pool) = gpu.uniform_pool.lock()
            && let Some(buf) = pool.pop()
        {
            return buf;
        }
        create_uniform_ring(&gpu.device, cap)
    }

    fn new(gpu: &'a GpuContext) -> Self {
        let uniform_byte_cap = UNIFORM_SLOTS_PER_BATCH * gpu.slot_stride;
        let encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("zinc-onnx-batch"),
            });
        let uniform_buf = Self::acquire_uniform_ring(gpu, uniform_byte_cap);
        Self {
            gpu,
            encoder,
            uniform_buf,
            uniform_bytes: vec![0u8; uniform_byte_cap],
            used_slots: 0,
            has_dispatches: false,
            batch_alloc_bytes: 0,
            batch_id: Self::next_batch_id(gpu),
        }
    }

    fn alloc_output(&mut self, numel: usize, label: &str) -> Arc<wgpu::Buffer> {
        let size = BufferPool::bucket_size(numel, self.gpu.max_storage_binding_size);
        if let Ok(mut pool) = self.gpu.buffer_pool.lock()
            && let Some(buf) = pool.acquire(size)
        {
            return Arc::new(buf);
        }
        self.batch_alloc_bytes = self.batch_alloc_bytes.saturating_add(size);
        Arc::new(self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }))
    }

    fn release_pooled(&self, buf: Arc<wgpu::Buffer>) {
        if let Ok(raw) = Arc::try_unwrap(buf)
            && let Ok(mut pool) = self.gpu.buffer_pool.lock()
        {
            pool.release(raw, self.batch_id);
        }
    }

    fn recycle_uniform_ring(self) {
        if self.has_dispatches || self.used_slots > 0 {
            return;
        }
        let uniform_byte_cap = UNIFORM_SLOTS_PER_BATCH * self.gpu.slot_stride;
        if self.uniform_buf.size() == uniform_byte_cap as u64
            && let Ok(mut pool) = self.gpu.uniform_pool.lock()
            && pool.len() < 4
        {
            pool.push(self.uniform_buf);
        }
    }

    fn upload_f32(&mut self, data: &[f32], label: &str) -> Arc<wgpu::Buffer> {
        let size = BufferPool::bucket_size(data.len(), self.gpu.max_storage_binding_size);
        let buf = if let Ok(mut pool) = self.gpu.buffer_pool.lock()
            && let Some(buf) = pool.acquire_clean(size, self.batch_id)
        {
            buf
        } else {
            self.batch_alloc_bytes = self.batch_alloc_bytes.saturating_add(size);
            self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let bytes = bytemuck::cast_slice(data);
        if !bytes.is_empty() {
            self.gpu.queue.write_buffer(&buf, 0, bytes);
        }
        Arc::new(buf)
    }

    /// Guarantee a free slot and bounded VRAM before creating a bind group referencing
    /// `self.uniform_buf`.
    fn prepare_slot<T: Pod>(&mut self, params: &T) -> OnnxResult<u32> {
        self.gpu.error_state.check()?;
        if self.used_slots >= UNIFORM_SLOTS_PER_BATCH
            || self.batch_alloc_bytes >= MAX_BATCH_ALLOC_BYTES
        {
            let wait = self.batch_alloc_bytes >= MAX_BATCH_ALLOC_BYTES;
            self.flush_only(wait)?;
        }
        let raw = bytemuck::bytes_of(params);
        if raw.len() > self.gpu.slot_stride {
            return Err(OnnxError::Runtime(format!(
                "uniform struct size {} exceeds slot stride {}",
                raw.len(),
                self.gpu.slot_stride
            )));
        }
        let offset = self.used_slots * self.gpu.slot_stride;
        self.uniform_bytes[offset..offset + raw.len()].copy_from_slice(raw);
        self.used_slots += 1;
        Ok(offset as u32)
    }

    fn flush_only(&mut self, wait: bool) -> OnnxResult<()> {
        self.gpu.error_state.check()?;
        if !self.has_dispatches && self.used_slots == 0 {
            return Ok(());
        }
        if self.used_slots > 0 {
            let valid_bytes = self.used_slots * self.gpu.slot_stride;
            self.gpu
                .queue
                .write_buffer(&self.uniform_buf, 0, &self.uniform_bytes[..valid_bytes]);
        }
        let finished = std::mem::replace(
            &mut self.encoder,
            self.gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("zinc-onnx-batch"),
                }),
        );
        self.used_slots = 0;
        self.has_dispatches = false;
        self.batch_alloc_bytes = 0;

        let sub = self.gpu.queue.submit(std::iter::once(finished.finish()));
        self.batch_id = Self::next_batch_id(self.gpu);
        if wait {
            self.gpu
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(sub),
                    timeout: Some(GPU_POLL_TIMEOUT),
                })
                .map_err(|e| {
                    OnnxError::Runtime(format!("graphics device wait timed out or failed: {e}"))
                })?;
            self.gpu.error_state.check()?;
            // Wait completed: `self.uniform_buf` is idle on the GPU and safe to reuse.
        } else {
            // Async submit: keep a fresh uniform buffer so subsequent writes never race.
            let uniform_byte_cap = UNIFORM_SLOTS_PER_BATCH * self.gpu.slot_stride;
            self.uniform_buf = Self::acquire_uniform_ring(self.gpu, uniform_byte_cap);
            self.gpu.error_state.check()?;
        }
        Ok(())
    }

    fn dispatch_2s<T: Pod>(
        &mut self,
        pair: &PipelinePair,
        s0: &wgpu::Buffer,
        dst: &wgpu::Buffer,
        params: &T,
        groups: (u32, u32, u32),
    ) -> OnnxResult<()> {
        let dyn_off = self.prepare_slot(params)?;
        let bg = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pair.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: s0.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: dst.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform_binding(&self.uniform_buf, std::mem::size_of::<T>()),
                },
            ],
        });
        record_dispatch(&mut self.encoder, &pair.pipeline, &bg, dyn_off, groups);
        self.has_dispatches = true;
        Ok(())
    }

    fn dispatch_3s<T: Pod>(
        &mut self,
        pair: &PipelinePair,
        s0: &wgpu::Buffer,
        s1: &wgpu::Buffer,
        dst: &wgpu::Buffer,
        params: &T,
        groups: (u32, u32, u32),
    ) -> OnnxResult<()> {
        let dyn_off = self.prepare_slot(params)?;
        let bg = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pair.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: s0.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: s1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: dst.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uniform_binding(&self.uniform_buf, std::mem::size_of::<T>()),
                },
            ],
        });
        record_dispatch(&mut self.encoder, &pair.pipeline, &bg, dyn_off, groups);
        self.has_dispatches = true;
        Ok(())
    }

    #[allow(clippy::too_many_arguments, reason = "4 storage buffers + uniform + workgroup grid")]
    fn dispatch_4s<T: Pod>(
        &mut self,
        pair: &PipelinePair,
        s0: &wgpu::Buffer,
        s1: &wgpu::Buffer,
        s2: &wgpu::Buffer,
        dst: &wgpu::Buffer,
        params: &T,
        groups: (u32, u32, u32),
    ) -> OnnxResult<()> {
        let dyn_off = self.prepare_slot(params)?;
        let bg = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pair.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: s0.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: s1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: s2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: dst.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: uniform_binding(&self.uniform_buf, std::mem::size_of::<T>()),
                },
            ],
        });
        record_dispatch(&mut self.encoder, &pair.pipeline, &bg, dyn_off, groups);
        self.has_dispatches = true;
        Ok(())
    }

    /// Flush the active encoder, pack every requested `(buffer, numel)` into a single pooled
    /// `MAP_READ` staging buffer in the same submission, wait once, and return the host `Vec<f32>`s.
    fn readback_many(&mut self, targets: &[(&wgpu::Buffer, usize)]) -> OnnxResult<Vec<Vec<f32>>> {
        self.gpu.error_state.check()?;
        if targets.is_empty() {
            if self.has_dispatches || self.used_slots > 0 {
                self.flush_only(false)?;
            }
            return Ok(Vec::new());
        }

        let mut total_bytes: u64 = 0;
        let mut layout: Vec<Option<(u64, u64)>> = Vec::with_capacity(targets.len());
        for &(_, numel) in targets {
            if numel == 0 {
                layout.push(None);
                continue;
            }
            let byte_len = (numel as u64)
                .checked_mul(4)
                .ok_or_else(|| OnnxError::Runtime("staging readback size overflow".to_owned()))?;
            let offset = total_bytes
                .checked_next_multiple_of(STAGING_OFFSET_ALIGN)
                .ok_or_else(|| OnnxError::Runtime("staging readback offset overflow".to_owned()))?;
            total_bytes = offset
                .checked_add(byte_len)
                .ok_or_else(|| OnnxError::Runtime("staging readback offset overflow".to_owned()))?;
            layout.push(Some((offset, byte_len)));
        }

        if total_bytes == 0 {
            if self.has_dispatches || self.used_slots > 0 {
                self.flush_only(false)?;
            }
            return Ok(vec![Vec::new(); targets.len()]);
        }

        if total_bytes > self.gpu.max_buffer_size {
            return Err(OnnxError::Runtime(format!(
                "staging readback ({total_bytes} bytes) exceeds device max buffer size ({})",
                self.gpu.max_buffer_size
            )));
        }

        if self.used_slots > 0 {
            let valid_bytes = self.used_slots * self.gpu.slot_stride;
            self.gpu
                .queue
                .write_buffer(&self.uniform_buf, 0, &self.uniform_bytes[..valid_bytes]);
        }

        let staging_size = StagingPool::bucket_size(total_bytes).min(self.gpu.max_buffer_size);
        let staging = self.gpu.acquire_staging(staging_size);
        for (&(src, _), entry) in targets.iter().zip(layout.iter()) {
            if let Some((offset, byte_len)) = *entry {
                self.encoder
                    .copy_buffer_to_buffer(src, 0, &staging, offset, byte_len);
            }
        }

        let finished = std::mem::replace(
            &mut self.encoder,
            self.gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("zinc-onnx-batch"),
                }),
        );
        self.used_slots = 0;
        self.has_dispatches = false;
        self.batch_alloc_bytes = 0;

        let sub = self.gpu.queue.submit(std::iter::once(finished.finish()));
        self.batch_id = Self::next_batch_id(self.gpu);

        #[cfg(test)]
        let injected_fault = take_test_gpu_fault();
        #[cfg(test)]
        match injected_fault {
            Some(TestGpuFault::MidRunError) => {
                self.gpu
                    .error_state
                    .record_error("injected mid-run GPU validation error".to_owned());
            }
            Some(TestGpuFault::DeviceLost) => {
                self.gpu
                    .error_state
                    .mark_lost("injected graphics device lost".to_owned());
            }
            _ => {}
        }

        #[cfg(test)]
        let timeout = match injected_fault {
            Some(TestGpuFault::Timeout(d)) => d,
            _ => GPU_POLL_TIMEOUT,
        };
        #[cfg(not(test))]
        let timeout = GPU_POLL_TIMEOUT;

        #[cfg(test)]
        let simulate_stuck_map = matches!(injected_fault, Some(TestGpuFault::Timeout(_)));
        #[cfg(not(test))]
        let simulate_stuck_map = false;

        type MapSignal = Arc<(Mutex<Option<Result<(), wgpu::BufferAsyncError>>>, Condvar)>;
        let sig: MapSignal = Arc::new((Mutex::new(None), Condvar::new()));
        if !simulate_stuck_map {
            let sig_cb = Arc::clone(&sig);
            staging
                .slice(..total_bytes)
                .map_async(wgpu::MapMode::Read, move |res| {
                    if let Ok(mut guard) = sig_cb.0.lock() {
                        *guard = Some(res);
                        sig_cb.1.notify_all();
                    }
                });
        }

        // Any early return below drops `staging` instead of returning a possibly-mapped
        // buffer to the staging pool.
        let deadline = Instant::now() + timeout;
        self.gpu
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: Some(timeout),
            })
            .map_err(|e| {
                OnnxError::Runtime(format!("graphics device wait timed out or failed: {e}"))
            })?;
        self.gpu.error_state.check()?;

        let map_res = {
            let (lock, cv) = &*sig;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while guard.is_none() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(OnnxError::Runtime(format!(
                        "graphics readback timed out after {}ms",
                        timeout.as_millis()
                    )));
                }
                let (next_guard, wait_res) = cv
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_guard;
                if wait_res.timed_out() && guard.is_none() {
                    return Err(OnnxError::Runtime(format!(
                        "graphics readback timed out after {}ms",
                        timeout.as_millis()
                    )));
                }
            }
            guard.take()
        };
        self.gpu.error_state.check()?;
        match map_res {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                return Err(OnnxError::Runtime(format!("wgpu buffer map failed: {e}")));
            }
            None => {
                return Err(OnnxError::Runtime(
                    "wgpu buffer map did not complete".to_owned(),
                ));
            }
        }

        let slice = staging.slice(..total_bytes);
        let mut results = Vec::with_capacity(layout.len());
        {
            let mapped = slice.get_mapped_range().map_err(|e| {
                OnnxError::Runtime(format!("wgpu get_mapped_range failed: {e}"))
            })?;
            for entry in &layout {
                let Some((offset, byte_len)) = *entry else {
                    results.push(Vec::new());
                    continue;
                };
                let start = offset as usize;
                let end = start + byte_len as usize;
                #[cfg_attr(not(test), allow(unused_mut))]
                let mut data = bytemuck::cast_slice::<u8, f32>(&mapped[start..end]).to_vec();
                #[cfg(test)]
                if matches!(injected_fault, Some(TestGpuFault::WrongSelfTest)) {
                    for v in &mut data {
                        *v = -*v;
                    }
                }
                results.push(data);
            }
        }
        staging.unmap();
        self.gpu.release_staging(staging);

        Ok(results)
    }
}

// ---------------------------------------------------------------------------
// Hybrid graph runner
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
struct HybridRunner<'a> {
    graph: &'a OnnxGraph,
    gpu: &'a GpuContext,
    feeds: &'a HashMap<String, Tensor>,
    batch: GpuBatch<'a>,
    values: HashMap<String, RuntimeValue>,
}

#[cfg(not(target_arch = "wasm32"))]
fn run_graph_hybrid(
    graph: &OnnxGraph,
    gpu: &GpuContext,
    feeds: &HashMap<String, Tensor>,
    wanted_outputs: Option<&[&str]>,
) -> OnnxResult<HashMap<String, Tensor>> {
    let wanted = resolve_wanted_names(graph, wanted_outputs);
    let last_use = compute_last_use(graph, &wanted);
    let use_fusion = !wanted
        .iter()
        .any(|w| gpu.fusion.elided_tensors.contains(*w));

    let values = HashMap::with_capacity(feeds.len() + graph.nodes.len());

    let mut runner = HybridRunner {
        graph,
        gpu,
        feeds,
        batch: GpuBatch::new(gpu),
        values,
    };

    let mut skipped = vec![false; graph.nodes.len()];
    let profile = std::env::var_os("ZN_WGPU_ONNX_PROFILE").is_some();
    let t_start = std::time::Instant::now();
    let mut fused_fired = 0usize;
    let mut gpu_nodes = 0usize;
    let mut cpu_fallbacks: HashMap<&str, usize> = HashMap::new();
    for (node_idx, node) in graph.nodes.iter().enumerate() {
        if skipped[node_idx] {
            continue;
        }
        let fused = if use_fusion {
            gpu.fusion.ops.get(&node_idx)
        } else {
            None
        };
        let fused_act = fused.map_or(FusedAct::NONE, |f| f.act);
        let fused_bias = fused.and_then(|f| f.fused_bias.as_deref());

        match runner.try_eval_node_gpu(node_idx, node, fused_act, fused_bias)? {
            GpuDispatchOutcome::Executed(mut outs) => {
                gpu_nodes += 1;
                if let Some(f) = fused {
                    fused_fired += 1;
                    if let Some((out_name, _)) = outs.first_mut() {
                        *out_name = f.output_name.clone();
                    }
                    for &s in &f.skip_nodes {
                        skipped[s] = true;
                    }
                }
                for (name, rv) in outs {
                    if !name.is_empty() {
                        runner.values.insert(name, rv);
                    }
                }
            }
            GpuDispatchOutcome::FallbackToCpu => {
                if profile {
                    *cpu_fallbacks.entry(node.op_type.as_str()).or_default() += 1;
                }
                runner.eval_node_cpu_with_sync(node)?;
            }
        }

        // Release dead intermediate activations once their last consumer has executed,
        // returning uniquely-owned pooled GPU buffers to `gpu.buffer_pool`.
        let produced_name = fused.map(|f| f.output_name.as_str());
        for inp in &node.inputs {
            if !inp.is_empty()
                && last_use.get(inp.as_str()) == Some(&node_idx)
                && !node.outputs.iter().any(|o| o == inp)
                && produced_name != Some(inp.as_str())
                && let Some(rv) = runner.values.remove(inp)
                && rv.pooled
                && let Some(buf) = rv.gpu
            {
                runner.batch.release_pooled(buf);
            }
        }
    }

    // Batch-read back only the requested outputs that are currently GPU-only.
    let mut need_readback: Vec<(String, Vec<usize>, Arc<wgpu::Buffer>, usize)> = Vec::new();
    for &name in &wanted {
        if let Some(rv) = runner.values.get(name)
            && rv.cpu.is_none()
            && let Some(buf) = &rv.gpu
        {
            let numel = numel_checked(&rv.shape)?;
            need_readback.push((name.to_owned(), rv.shape.clone(), Arc::clone(buf), numel));
        }
    }

    let t_encode_done = std::time::Instant::now();

    if !need_readback.is_empty() {
        let targets: Vec<(&wgpu::Buffer, usize)> = need_readback
            .iter()
            .map(|(_, _, buf, numel)| (buf.as_ref(), *numel))
            .collect();
        let host_vecs = runner.batch.readback_many(&targets)?;
        for ((name, shape, _, _), data) in need_readback.into_iter().zip(host_vecs) {
            let tensor = Tensor::from_f32(shape, data)?;
            if let Some(rv) = runner.values.get_mut(&name) {
                rv.cpu = Some(tensor);
            }
        }
    } else if runner.batch.has_dispatches {
        runner.batch.flush_only(true)?;
    }
    if profile {
        let t_done = std::time::Instant::now();
        let pool_bytes = gpu.buffer_pool.lock().map_or(0, |p| p.total_bytes);
        eprintln!(
            "[zn-wgpu-onnx profile] graph='{}' total_nodes={} gpu_nodes={} fused={} encode={:.2}ms readback_wait={:.2}ms pool_mb={:.1} cpu_fallbacks={:?}",
            graph.name,
            graph.nodes.len(),
            gpu_nodes,
            fused_fired,
            (t_encode_done - t_start).as_secs_f64() * 1000.0,
            (t_done - t_encode_done).as_secs_f64() * 1000.0,
            pool_bytes as f64 / (1024.0 * 1024.0),
            cpu_fallbacks,
        );
    }

    let mut out = HashMap::with_capacity(wanted.len());
    for name in wanted {
        if let Some(rv) = runner.values.remove(name) {
            if rv.pooled
                && let Some(buf) = rv.gpu
            {
                runner.batch.release_pooled(buf);
            }
            if let Some(t) = rv.cpu {
                out.insert(name.to_owned(), t);
            } else if let Some(t) = feeds.get(name) {
                out.insert(name.to_owned(), t.clone());
            } else {
                return Err(OnnxError::Runtime(format!(
                    "output '{name}' had neither CPU nor GPU backing"
                )));
            }
        } else if let Some(t) = feeds.get(name) {
            out.insert(name.to_owned(), t.clone());
        } else if let Some(t) = graph.initializers.get(name) {
            out.insert(name.to_owned(), t.clone());
        } else {
            return Err(OnnxError::Runtime(format!(
                "requested output '{name}' was not produced by graph '{}'",
                graph.name
            )));
        }
    }

    // Return any remaining pooled buffers and the idle uniform ring to `GpuContext`.
    for (_, rv) in runner.values.drain() {
        if rv.pooled
            && let Some(buf) = rv.gpu
        {
            runner.batch.release_pooled(buf);
        }
    }
    runner.batch.recycle_uniform_ring();
    Ok(out)
}

fn argmax_last_axis_cpu(tensor: &Tensor) -> OnnxResult<ArgmaxOutput> {
    let cols = *tensor.shape.last().ok_or_else(|| {
        crate::types::OnnxError::Runtime("argmax_last_axis requires rank >= 1".to_owned())
    })?;
    if cols == 0 {
        return Ok((tensor.shape.clone(), Vec::new()));
    }
    let slice = tensor.as_f32()?;
    let rows = slice.len() / cols;
    let mut pairs = Vec::with_capacity(rows);
    for r in 0..rows {
        let row = &slice[r * cols..(r + 1) * cols];
        let mut best_idx = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (c, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_idx = c;
            }
        }
        pairs.push((best_idx, best_val));
    }
    Ok((tensor.shape.clone(), pairs))
}

#[cfg(not(target_arch = "wasm32"))]
fn run_graph_hybrid_argmax(
    graph: &OnnxGraph,
    gpu: &GpuContext,
    feeds: &HashMap<String, Tensor>,
    target_name: &str,
) -> OnnxResult<ArgmaxOutput> {
    let wanted = [target_name];
    let last_use = compute_last_use(graph, &wanted);
    let use_fusion = !gpu.fusion.elided_tensors.contains(target_name);

    let values = HashMap::with_capacity(feeds.len() + graph.nodes.len());

    let mut runner = HybridRunner {
        graph,
        gpu,
        feeds,
        batch: GpuBatch::new(gpu),
        values,
    };

    let mut skipped = vec![false; graph.nodes.len()];
    for (node_idx, node) in graph.nodes.iter().enumerate() {
        if skipped[node_idx] {
            continue;
        }
        let fused = if use_fusion {
            gpu.fusion.ops.get(&node_idx)
        } else {
            None
        };
        let fused_act = fused.map_or(FusedAct::NONE, |f| f.act);
        let fused_bias = fused.and_then(|f| f.fused_bias.as_deref());

        match runner.try_eval_node_gpu(node_idx, node, fused_act, fused_bias)? {
            GpuDispatchOutcome::Executed(mut outs) => {
                if let Some(f) = fused {
                    if let Some((out_name, _)) = outs.first_mut() {
                        *out_name = f.output_name.clone();
                    }
                    for &s in &f.skip_nodes {
                        skipped[s] = true;
                    }
                }
                for (name, rv) in outs {
                    if !name.is_empty() {
                        runner.values.insert(name, rv);
                    }
                }
            }
            GpuDispatchOutcome::FallbackToCpu => {
                runner.eval_node_cpu_with_sync(node)?;
            }
        }

        let produced_name = fused.map(|f| f.output_name.as_str());
        for inp in &node.inputs {
            if !inp.is_empty()
                && last_use.get(inp.as_str()) == Some(&node_idx)
                && !node.outputs.iter().any(|o| o == inp)
                && produced_name != Some(inp.as_str())
                && let Some(rv) = runner.values.remove(inp)
                && rv.pooled
                && let Some(buf) = rv.gpu
            {
                runner.batch.release_pooled(buf);
            }
        }
    }

    let result = if let Some(rv) = runner.values.remove(target_name) {
        let shape = rv.shape;
        let cols = shape.last().copied().unwrap_or(0);
        let total = numel_checked(&shape)?;
        let rows = total.checked_div(cols).unwrap_or(0);
        let can_gpu_argmax = rv.cpu.is_none()
            && rv.dtype == DType::Float32
            && rv.gpu.is_some()
            && cols > 0
            && cols <= (1 << 24)
            && rows > 0
            && runner.fits_storage_binding(rows.saturating_mul(2));

        if can_gpu_argmax
            && let Some(src_buf) = rv.gpu
        {
            let dst_numel = rows * 2;
            let dst_buf = runner.batch.alloc_output(dst_numel, "argmax_last_axis");
            let params = ArgmaxParams {
                rows: rows as u32,
                cols: cols as u32,
                _p0: 0,
                _p1: 0,
            };
            let (gx, gy) = compute_2d_groups(rows, runner.gpu.max_wg_per_dim)?;
            runner.batch.dispatch_2s(
                runner.gpu.pipelines.argmax_last_axis(&runner.gpu.device),
                &src_buf,
                &dst_buf,
                &params,
                (gx, gy, 1),
            )?;
            let mut host_vecs = runner.batch.readback_many(&[(dst_buf.as_ref(), dst_numel)])?;
            if rv.pooled {
                runner.batch.release_pooled(src_buf);
            }
            runner.batch.release_pooled(dst_buf);
            let raw = host_vecs.pop().unwrap_or_default();
            let pairs: Vec<(usize, f32)> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[idx_f, val]| (idx_f as usize, val))
                .collect();
            Ok((shape, pairs))
        } else if let Some(t) = rv.cpu {
            if rv.pooled
                && let Some(buf) = rv.gpu
            {
                runner.batch.release_pooled(buf);
            }
            if runner.batch.has_dispatches {
                runner.batch.flush_only(true)?;
            }
            argmax_last_axis_cpu(&t)
        } else if let Some(buf) = rv.gpu {
            let mut host_vecs = runner.batch.readback_many(&[(buf.as_ref(), total)])?;
            if rv.pooled {
                runner.batch.release_pooled(buf);
            }
            let data = host_vecs.pop().unwrap_or_default();
            let t = Tensor::from_f32(shape, data)?;
            argmax_last_axis_cpu(&t)
        } else {
            Err(OnnxError::Runtime(format!(
                "output '{target_name}' had neither CPU nor GPU backing"
            )))
        }
    } else if let Some(t) = feeds.get(target_name) {
        if runner.batch.has_dispatches {
            runner.batch.flush_only(true)?;
        }
        argmax_last_axis_cpu(t)
    } else if let Some(t) = graph.initializers.get(target_name) {
        if runner.batch.has_dispatches {
            runner.batch.flush_only(true)?;
        }
        argmax_last_axis_cpu(t)
    } else {
        Err(OnnxError::Runtime(format!(
            "requested output '{target_name}' was not produced by graph '{}'",
            graph.name
        )))
    };

    for (_, rv) in runner.values.drain() {
        if rv.pooled
            && let Some(buf) = rv.gpu
        {
            runner.batch.release_pooled(buf);
        }
    }
    runner.batch.recycle_uniform_ring();
    result
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> HybridRunner<'a> {
    fn value_meta(&self, name: &str) -> OnnxResult<(Vec<usize>, DType)> {
        if let Some(rv) = self.values.get(name) {
            return Ok((rv.shape.clone(), rv.dtype));
        }
        if let Some(feed) = self.feeds.get(name) {
            return Ok((feed.shape.clone(), feed.dtype()));
        }
        if let Some(init) = self.graph.initializers.get(name) {
            return Ok((init.shape.clone(), init.dtype()));
        }
        Err(OnnxError::Runtime(format!("missing tensor '{name}'")))
    }

    fn is_gpu_resident_f32(&self, name: &str) -> bool {
        if let Some(rv) = self.values.get(name) {
            return rv.dtype == DType::Float32 && rv.gpu.is_some();
        }
        self.gpu.initializers.contains_key(name)
    }

    fn fits_storage_binding(&self, numel: usize) -> bool {
        if numel > u32::MAX as usize {
            return false;
        }
        let bytes = (numel.max(1) as u64).saturating_mul(4);
        bytes <= self.gpu.max_storage_binding_size
    }

    /// Ensure all named non-empty inputs have CPU `Tensor` copies (flushing + batch-reading
    /// back any GPU-only tensors in a single GPU sync).
    fn ensure_cpu_for_names(&mut self, names: &[&str]) -> OnnxResult<()> {
        let mut to_read: Vec<(String, Vec<usize>, Arc<wgpu::Buffer>, usize)> = Vec::new();
        for &name in names {
            if name.is_empty() {
                continue;
            }
            if let Some(rv) = self.values.get(name)
                && rv.cpu.is_none()
                && let Some(buf) = &rv.gpu
                && !to_read.iter().any(|(n, _, _, _)| n == name)
            {
                let numel = numel_checked(&rv.shape)?;
                to_read.push((name.to_owned(), rv.shape.clone(), Arc::clone(buf), numel));
            }
        }
        if to_read.is_empty() {
            return Ok(());
        }
        let targets: Vec<(&wgpu::Buffer, usize)> = to_read
            .iter()
            .map(|(_, _, buf, numel)| (buf.as_ref(), *numel))
            .collect();
        let vecs = self.batch.readback_many(&targets)?;
        for ((name, shape, _, _), data) in to_read.into_iter().zip(vecs) {
            let tensor = Tensor::from_f32(shape, data)?;
            if let Some(rv) = self.values.get_mut(&name) {
                rv.cpu = Some(tensor);
            }
        }
        Ok(())
    }

    fn get_cpu_tensor(&mut self, name: &str) -> OnnxResult<Tensor> {
        self.ensure_cpu_for_names(&[name])?;
        if let Some(rv) = self.values.get(name)
            && let Some(t) = &rv.cpu
        {
            return Ok(t.clone());
        }
        if let Some(feed) = self.feeds.get(name) {
            return Ok(feed.clone());
        }
        if let Some(init) = self.graph.initializers.get(name) {
            return Ok(init.clone());
        }
        Err(OnnxError::Runtime(format!("missing CPU tensor '{name}'")))
    }

    /// Return the GPU buffer for an `F32` tensor, uploading from CPU if necessary.
    /// Returns `Ok(None)` if the tensor is non-F32 or exceeds the device storage binding limit.
    fn ensure_gpu_f32(&mut self, name: &str) -> OnnxResult<Option<(Vec<usize>, Arc<wgpu::Buffer>)>> {
        if let Some(rv) = self.values.get(name) {
            if rv.dtype != DType::Float32 {
                return Ok(None);
            }
            let numel = numel_checked(&rv.shape)?;
            if !self.fits_storage_binding(numel) {
                return Ok(None);
            }
            if let Some(buf) = &rv.gpu {
                return Ok(Some((rv.shape.clone(), Arc::clone(buf))));
            }
            let shape = rv.shape.clone();
            let slice = rv
                .cpu
                .as_ref()
                .ok_or_else(|| OnnxError::Runtime(format!("tensor '{name}' has no CPU/GPU data")))?
                .as_f32()?
                .to_vec();
            let buf = self.batch.upload_f32(&slice, name);
            if let Some(rv_mut) = self.values.get_mut(name) {
                rv_mut.gpu = Some(Arc::clone(&buf));
                rv_mut.pooled = true;
            }
            return Ok(Some((shape, buf)));
        }
        if let Some(feed) = self.feeds.get(name) {
            if feed.dtype() != DType::Float32 {
                return Ok(None);
            }
            let numel = numel_checked(&feed.shape)?;
            if !self.fits_storage_binding(numel) {
                return Ok(None);
            }
            let shape = feed.shape.clone();
            let buf = self.batch.upload_f32(feed.as_f32()?, name);
            self.values.insert(
                name.to_owned(),
                RuntimeValue {
                    shape: shape.clone(),
                    dtype: DType::Float32,
                    cpu: None,
                    gpu: Some(Arc::clone(&buf)),
                    pooled: true,
                },
            );
            return Ok(Some((shape, buf)));
        }
        if let Some(init) = self.graph.initializers.get(name) {
            if init.dtype() != DType::Float32 {
                return Ok(None);
            }
            if let Some(buf) = self.gpu.initializers.get(name) {
                return Ok(Some((init.shape.clone(), Arc::clone(buf))));
            }
            return Ok(None);
        }
        Err(OnnxError::Runtime(format!("missing tensor '{name}'")))
    }

    fn eval_node_cpu_with_sync(&mut self, node: &OnnxNode) -> OnnxResult<()> {
        let names: Vec<&str> = node.inputs.iter().map(String::as_str).collect();
        self.ensure_cpu_for_names(&names)?;

        let mut input_refs: Vec<Option<&Tensor>> = Vec::with_capacity(node.inputs.len());
        for inp in &node.inputs {
            if inp.is_empty() {
                input_refs.push(None);
            } else if let Some(t) = self
                .values
                .get(inp)
                .and_then(|rv| rv.cpu.as_ref())
                .or_else(|| self.feeds.get(inp))
                .or_else(|| self.graph.initializers.get(inp))
            {
                input_refs.push(Some(t));
            } else {
                return Err(OnnxError::Runtime(format!(
                    "node '{}' ({}) missing CPU input '{inp}'",
                    node.name, node.op_type
                )));
            }
        }

        let outputs = crate::cpu_ops::eval_node_cpu(node, &input_refs)?;
        for (out_name, tensor) in node.outputs.iter().zip(outputs) {
            if !out_name.is_empty() {
                self.values.insert(
                    out_name.clone(),
                    RuntimeValue {
                        shape: tensor.shape.clone(),
                        dtype: tensor.dtype(),
                        cpu: Some(tensor),
                        gpu: None,
                        pooled: false,
                    },
                );
            }
        }
        Ok(())
    }

    fn is_pooled_value(&self, name: &str) -> bool {
        self.values.get(name).is_some_and(|rv| rv.pooled)
    }

    fn single_gpu_out(node: &OnnxNode, shape: Vec<usize>, buf: Arc<wgpu::Buffer>) -> GpuDispatchOutcome {
        let out_name = node.outputs.first().cloned().unwrap_or_default();
        GpuDispatchOutcome::Executed(vec![(
            out_name,
            RuntimeValue {
                shape,
                dtype: DType::Float32,
                cpu: None,
                gpu: Some(buf),
                pooled: true,
            },
        )])
    }

    fn single_gpu_alias(
        node: &OnnxNode,
        shape: Vec<usize>,
        buf: Arc<wgpu::Buffer>,
        pooled: bool,
    ) -> GpuDispatchOutcome {
        let out_name = node.outputs.first().cloned().unwrap_or_default();
        GpuDispatchOutcome::Executed(vec![(
            out_name,
            RuntimeValue {
                shape,
                dtype: DType::Float32,
                cpu: None,
                gpu: Some(buf),
                pooled,
            },
        )])
    }

    fn try_eval_node_gpu(
        &mut self,
        node_idx: usize,
        node: &OnnxNode,
        fused_act: FusedAct,
        fused_bias: Option<&str>,
    ) -> OnnxResult<GpuDispatchOutcome> {
        match node.op_type.as_str() {
            // Zero-copy shape & metadata ops (never flush GPU buffers just to read shape!).
            "Shape" => self.try_shape_metadata(node),
            "Identity" => self.try_zero_copy_identity(node),
            "Reshape" => self.try_zero_copy_reshape(node),
            "Squeeze" => self.try_zero_copy_squeeze(node),
            "Unsqueeze" => self.try_zero_copy_unsqueeze(node),
            "Flatten" => self.try_zero_copy_flatten(node),
            "Split" => self.try_split_gpu(node),
            "Slice" => self.try_slice_gpu(node),

            // Core GPU compute operators.
            "Conv" => self.try_conv2d(node, fused_act, fused_bias),
            "ConvTranspose" => self.try_conv_transpose2d(node, fused_act),
            "MatMul" => self.try_matmul(node),
            "MaxPool" => self.try_pool2d(node, 0),
            "AveragePool" => self.try_pool2d(node, 1),
            "GlobalAveragePool" => self.try_global_avg_pool(node),
            "Resize" => self.try_resize_2d(node),
            "BatchNormalization" => self.try_batch_norm(node_idx, node),
            "LayerNormalization" => self.try_layer_norm(node),
            "Softmax" => self.try_softmax(node),
            "ReduceMean" => self.try_reduce(node, 0),
            "ReduceSum" => self.try_reduce(node, 1),
            "ReduceMax" => self.try_reduce(node, 2),
            "Transpose" => self.try_transpose(node),
            "Concat" => self.try_concat(node),

            // Elementwise binary ops.
            "Add" => self.try_binary(node, 0),
            "Sub" => self.try_binary(node, 1),
            "Mul" => self.try_binary(node, 2),
            "Div" => self.try_binary(node, 3),
            "Pow" => self.try_binary(node, 4),

            // Elementwise unary ops.
            "Relu" => self.try_unary(node, 0, 0.0, 0.0),
            "Sigmoid" => self.try_unary(node, 1, 0.0, 0.0),
            "HardSigmoid" => {
                let alpha = node.attr_float("alpha", 0.2);
                let beta = node.attr_float("beta", 0.5);
                self.try_unary(node, 2, alpha, beta)
            }
            "Erf" => self.try_unary(node, 3, 0.0, 0.0),
            "Sqrt" => self.try_unary(node, 4, 0.0, 0.0),
            "Abs" => self.try_unary(node, 5, 0.0, 0.0),
            "Log" => self.try_unary(node, 6, 0.0, 0.0),
            "Floor" => self.try_unary(node, 7, 0.0, 0.0),
            "Clip" => self.try_clip(node),
            "HardSwish" => self.try_unary(node, 9, 0.0, 0.0),
            "LeakyRelu" => {
                let alpha = node.attr_float("alpha", 0.01);
                self.try_unary(node, 10, alpha, 0.0)
            }
            "Tanh" => self.try_unary(node, 11, 0.0, 0.0),
            "Neg" => self.try_unary(node, 12, 0.0, 0.0),
            "Exp" => self.try_unary(node, 13, 0.0, 0.0),
            "Ceil" => self.try_unary(node, 14, 0.0, 0.0),
            "Sin" => self.try_unary(node, 15, 0.0, 0.0),
            "Cos" => self.try_unary(node, 16, 0.0, 0.0),
            "Reciprocal" => self.try_unary(node, 17, 0.0, 0.0),
            "Gelu" => {
                if node.attr_str("approximate", "none") != "none" {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                }
                self.try_unary(node, 18, 0.0, 0.0)
            }

            _ => Ok(GpuDispatchOutcome::FallbackToCpu),
        }
    }

    // -----------------------------------------------------------------------
    // Zero-copy shape ops
    // -----------------------------------------------------------------------

    fn try_zero_copy_identity(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        let Some(inp) = node.inputs.first().filter(|s| !s.is_empty()) else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        if !self.is_gpu_resident_f32(inp) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some((shape, buf)) = self.ensure_gpu_f32(inp)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let pooled = self.is_pooled_value(inp);
        Ok(Self::single_gpu_alias(node, shape, buf, pooled))
    }

    fn try_zero_copy_reshape(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2 || node.inputs[0].is_empty() || node.inputs[1].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let data_name = node.inputs[0].clone();
        let shape_name = node.inputs[1].clone();
        if !self.is_gpu_resident_f32(&data_name) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some((in_shape, buf)) = self.ensure_gpu_f32(&data_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let shape_tensor = self.get_cpu_tensor(&shape_name)?;
        let spec = shape_tensor.to_i64_vec();
        let allowzero = node.attr_int("allowzero", 0) != 0;
        let total = numel_checked(&in_shape)?;

        let mut out_shape = Vec::with_capacity(spec.len());
        let mut infer_idx: Option<usize> = None;
        let mut known_prod: usize = 1;

        for (i, &dim) in spec.iter().enumerate() {
            if dim == -1 {
                if infer_idx.is_some() {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                }
                infer_idx = Some(i);
                out_shape.push(1);
            } else if dim == 0 && !allowzero {
                let Some(&copied) = in_shape.get(i) else {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                };
                known_prod = known_prod.saturating_mul(copied);
                out_shape.push(copied);
            } else if dim >= 0 {
                let d = dim as usize;
                known_prod = known_prod.saturating_mul(d);
                out_shape.push(d);
            } else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
        }

        if let Some(idx) = infer_idx {
            if known_prod == 0 || !total.is_multiple_of(known_prod) {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            out_shape[idx] = total / known_prod;
        }
        if numel_checked(&out_shape)? != total {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let pooled = self.is_pooled_value(&data_name);
        Ok(Self::single_gpu_alias(node, out_shape, buf, pooled))
    }

    fn try_zero_copy_squeeze(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        let Some(data_name) = node.inputs.first().filter(|s| !s.is_empty()).cloned() else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        if !self.is_gpu_resident_f32(&data_name) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some((in_shape, buf)) = self.ensure_gpu_f32(&data_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let rank = in_shape.len();

        let axes: Option<Vec<i64>> = if let Some(ax_name) = node.inputs.get(1).filter(|s| !s.is_empty()).cloned() {
            Some(self.get_cpu_tensor(&ax_name)?.to_i64_vec())
        } else {
            node.attr_ints("axes").map(|s| s.to_vec())
        };

        let out_shape = if let Some(raw_axes) = axes {
            let mut remove = vec![false; rank];
            for a in raw_axes {
                let Some(norm) = normalize_axis(a, rank) else {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                };
                if in_shape[norm] != 1 {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                }
                remove[norm] = true;
            }
            in_shape
                .iter()
                .enumerate()
                .filter_map(|(i, &d)| (!remove[i]).then_some(d))
                .collect()
        } else {
            in_shape.into_iter().filter(|&d| d != 1).collect()
        };

        let pooled = self.is_pooled_value(&data_name);
        Ok(Self::single_gpu_alias(node, out_shape, buf, pooled))
    }

    fn try_zero_copy_unsqueeze(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        let Some(data_name) = node.inputs.first().filter(|s| !s.is_empty()).cloned() else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        if !self.is_gpu_resident_f32(&data_name) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some((in_shape, buf)) = self.ensure_gpu_f32(&data_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let raw_axes: Vec<i64> = if let Some(ax_name) = node.inputs.get(1).filter(|s| !s.is_empty()).cloned() {
            self.get_cpu_tensor(&ax_name)?.to_i64_vec()
        } else if let Some(attr) = node.attr_ints("axes") {
            attr.to_vec()
        } else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let out_rank = in_shape.len() + raw_axes.len();
        let mut is_new = vec![false; out_rank];
        for a in raw_axes {
            let Some(norm) = normalize_axis(a, out_rank) else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            };
            if is_new[norm] {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            is_new[norm] = true;
        }
        let mut out_shape = Vec::with_capacity(out_rank);
        let mut in_iter = in_shape.into_iter();
        for flag in is_new {
            if flag {
                out_shape.push(1);
            } else if let Some(d) = in_iter.next() {
                out_shape.push(d);
            } else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
        }

        let pooled = self.is_pooled_value(&data_name);
        Ok(Self::single_gpu_alias(node, out_shape, buf, pooled))
    }

    fn try_zero_copy_flatten(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        let Some(data_name) = node.inputs.first().filter(|s| !s.is_empty()).cloned() else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        if !self.is_gpu_resident_f32(&data_name) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some((in_shape, buf)) = self.ensure_gpu_f32(&data_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let rank = in_shape.len();
        let raw_axis = node.attr_int("axis", 1);
        let axis = if raw_axis < 0 {
            let shifted = rank as i64 + raw_axis;
            if shifted < 0 || shifted > rank as i64 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            shifted as usize
        } else if (raw_axis as usize) <= rank {
            raw_axis as usize
        } else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let d0: usize = in_shape[..axis].iter().product();
        let d1: usize = in_shape[axis..].iter().product();
        let pooled = self.is_pooled_value(&data_name);
        Ok(Self::single_gpu_alias(node, vec![d0, d1], buf, pooled))
    }

    // -----------------------------------------------------------------------
    // Conv2D (1x1 -> 4x4/16x16 MatMul, depthwise halo, 4x4/16x16 tiled GEMM)
    // -----------------------------------------------------------------------

    fn finish_conv_out(
        &mut self,
        node: &OnnxNode,
        out_shape: Vec<usize>,
        out_numel: usize,
        conv_buf: Arc<wgpu::Buffer>,
        fused_act: FusedAct,
    ) -> OnnxResult<GpuDispatchOutcome> {
        if fused_act.mode == FusedAct::GELU.mode {
            // Dispatch a single exact-erf GELU unary pass (replacing 5 decomposed nodes)
            // while keeping heavy 4x4 Conv/MatMul kernels free of `erf_approx` VGPR pressure.
            let gelu_buf = self.batch.alloc_output(out_numel, &node.name);
            let params = UnaryParams {
                total: out_numel as u32,
                op: 18,
                param0: 0.0,
                param1: 0.0,
            };
            let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
            self.batch.dispatch_2s(
                self.gpu.pipelines.elementwise_unary(&self.gpu.device),
                &conv_buf,
                &gelu_buf,
                &params,
                (gx, gy, 1),
            )?;
            self.batch.release_pooled(conv_buf);
            return Ok(Self::single_gpu_out(node, out_shape, gelu_buf));
        }
        Ok(Self::single_gpu_out(node, out_shape, conv_buf))
    }

    fn try_conv2d(
        &mut self,
        node: &OnnxNode,
        fused_act: FusedAct,
        fused_bias: Option<&str>,
    ) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2 || node.inputs[0].is_empty() || node.inputs[1].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        let (w_shape, w_dt) = self.value_meta(&node.inputs[1])?;
        if x_dt != DType::Float32 || w_dt != DType::Float32 || x_shape.len() != 4 || w_shape.len() != 4 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let (batch, in_c, in_h, in_w) = (x_shape[0], x_shape[1], x_shape[2], x_shape[3]);
        let (out_c, w_in_c, kh, kw) = (w_shape[0], w_shape[1], w_shape[2], w_shape[3]);
        let groups = node.attr_int("group", 1);
        if groups <= 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let groups = groups as usize;
        if batch == 0
            || in_c == 0
            || in_h == 0
            || in_w == 0
            || out_c == 0
            || kh == 0
            || kw == 0
            || !in_c.is_multiple_of(groups)
            || !out_c.is_multiple_of(groups)
            || w_in_c != in_c / groups
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let (sh, sw) = parse_pair_attr(node, "strides", 1)?;
        let (dh, dw) = parse_pair_attr(node, "dilations", 1)?;
        if sh == 0 || sw == 0 || dh == 0 || dw == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let Some((pt, pl, pb, pr, out_h, out_w)) =
            compute_conv_or_pool_dims(in_h, in_w, kh, kw, sh, sw, dh, dw, node, false)
        else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let out_shape = vec![batch, out_c, out_h, out_w];
        let out_numel = numel_checked(&out_shape)?;
        if out_numel == 0 || !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let bias_name = node
            .inputs
            .get(2)
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| fused_bias.map(str::to_owned));
        if let Some(bn) = &bias_name {
            let (b_shape, b_dt) = self.value_meta(bn)?;
            if b_dt != DType::Float32 || numel_checked(&b_shape)? != out_c {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
        }

        let x_name = node.inputs[0].clone();
        let w_name = node.inputs[1].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let Some((_, w_buf)) = self.ensure_gpu_f32(&w_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let (bias_buf, has_bias) = if let Some(bn) = bias_name {
            let Some((_, bb)) = self.ensure_gpu_f32(&bn)? else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            };
            (bb, true)
        } else {
            (Arc::clone(&self.gpu.dummy_buf), false)
        };

        let out_buf = self.batch.alloc_output(out_numel, &node.name);

        let inline_act = if fused_act.mode == FusedAct::GELU.mode {
            FusedAct::NONE
        } else {
            fused_act
        };

        // Fast path 1: 1x1 conv -> 4x4 (64x64) or 16x16 `matmul_batched` with fused bias + act.
        // W: [1, out_c, in_c] @ X: [batch, in_c, H*W] -> Y: [batch, out_c, H*W]
        let hw = out_h * out_w;
        let is_1x1 = kh == 1
            && kw == 1
            && sh == 1
            && sw == 1
            && pt == 0
            && pl == 0
            && pb == 0
            && pr == 0
            && dh == 1
            && dw == 1
            && groups == 1
            && batch <= self.gpu.max_wg_per_dim as usize;

        if is_1x1 {
            let can_4x4 = out_c >= 32
                && hw >= 32
                && hw.div_ceil(64) <= self.gpu.max_wg_per_dim as usize
                && out_c.div_ceil(64) <= self.gpu.max_wg_per_dim as usize;
            let can_16 = hw.div_ceil(16) <= self.gpu.max_wg_per_dim as usize
                && out_c.div_ceil(16) <= self.gpu.max_wg_per_dim as usize;

            if can_4x4 || can_16 {
                let params = MatMulParams {
                    batch: batch as u32,
                    m: out_c as u32,
                    n: hw as u32,
                    k: in_c as u32,
                    batch_a: 1,
                    batch_b: batch as u32,
                    bias_mode: u32::from(has_bias), // 1 = row bias[oc]
                    batch_rank: 0,
                    os0: 1,
                    os1: 1,
                    os2: 1,
                    os3: 1,
                    as0: 0,
                    as1: 0,
                    as2: 0,
                    as3: 0,
                    bs0: 0,
                    bs1: 0,
                    bs2: 0,
                    bs3: 0,
                    act_mode: inline_act.mode,
                    act_alpha: inline_act.alpha,
                    act_beta: inline_act.beta,
                    _p0: 0,
                };
                if can_4x4 {
                    let grid = (
                        (hw as u32).div_ceil(64),
                        (out_c as u32).div_ceil(64),
                        batch as u32,
                    );
                    if let (Some(f16p), Some(w_f16)) = (
                        &self.gpu.f16_pipelines,
                        self.gpu.initializers_f16.get(&w_name),
                    ) {
                        self.batch.dispatch_4s(
                            f16p.matmul_batched_4x4_lhs(&self.gpu.device),
                            w_f16,
                            &x_buf,
                            &bias_buf,
                            &out_buf,
                            &params,
                            grid,
                        )?;
                    } else {
                        self.batch.dispatch_4s(
                            self.gpu.pipelines.matmul_batched_4x4(&self.gpu.device),
                            &w_buf,
                            &x_buf,
                            &bias_buf,
                            &out_buf,
                            &params,
                            grid,
                        )?;
                    }
                } else {
                    self.batch.dispatch_4s(
                        self.gpu.pipelines.matmul_batched(&self.gpu.device),
                        &w_buf,
                        &x_buf,
                        &bias_buf,
                        &out_buf,
                        &params,
                        (
                            (hw as u32).div_ceil(16),
                            (out_c as u32).div_ceil(16),
                            batch as u32,
                        ),
                    )?;
                }
                return self.finish_conv_out(node, out_shape, out_numel, out_buf, fused_act);
            }
        }

        let params = Conv2dParams {
            batch: batch as u32,
            in_c: in_c as u32,
            in_h: in_h as u32,
            in_w: in_w as u32,
            out_c: out_c as u32,
            out_h: out_h as u32,
            out_w: out_w as u32,
            kh: kh as u32,
            kw: kw as u32,
            stride_h: sh as u32,
            stride_w: sw as u32,
            pad_top: pt as u32,
            pad_left: pl as u32,
            dil_h: dh as u32,
            dil_w: dw as u32,
            group_count: groups as u32,
            has_bias: u32::from(has_bias),
            act_mode: inline_act.mode,
            act_alpha: inline_act.alpha,
            act_beta: inline_act.beta,
        };

        // Fast path 2: shared-memory halo depthwise conv (3x3 / 5x5, stride 1 or 2, dil 1).
        let can_depthwise = groups == in_c
            && in_c == out_c
            && dh == 1
            && dw == 1
            && sh <= 2
            && sw <= 2
            && kh <= 5
            && kw <= 5
            && batch.saturating_mul(out_c) <= self.gpu.max_wg_per_dim as usize
            && out_w.div_ceil(16) <= self.gpu.max_wg_per_dim as usize
            && out_h.div_ceil(16) <= self.gpu.max_wg_per_dim as usize;

        // Fast path 3: 64x64 register-blocked implicit-GEMM Conv2D (group = 1).
        let can_tiled_4x4 = groups == 1
            && out_c >= 32
            && hw >= 32
            && hw.div_ceil(64) <= self.gpu.max_wg_per_dim as usize
            && out_c.div_ceil(64) <= self.gpu.max_wg_per_dim as usize
            && batch <= self.gpu.max_wg_per_dim as usize;

        // Fast path 4: 16x16 tiled implicit-GEMM Conv2D for smaller standard convs.
        let can_tiled_16 = groups == 1
            && in_c * kh * kw >= 16
            && out_c >= 16
            && hw.div_ceil(16) <= self.gpu.max_wg_per_dim as usize
            && out_c.div_ceil(16) <= self.gpu.max_wg_per_dim as usize
            && batch <= self.gpu.max_wg_per_dim as usize;

        if can_depthwise {
            let grid = (
                (out_w as u32).div_ceil(16),
                (out_h as u32).div_ceil(16),
                (batch * out_c) as u32,
            );
            if let (Some(f16p), Some(w_f16)) = (
                &self.gpu.f16_pipelines,
                self.gpu.initializers_f16.get(&w_name),
            ) {
                self.batch.dispatch_4s(
                    f16p.conv2d_depthwise(&self.gpu.device),
                    &x_buf,
                    w_f16,
                    &bias_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            } else {
                self.batch.dispatch_4s(
                    self.gpu.pipelines.conv2d_depthwise(&self.gpu.device),
                    &x_buf,
                    &w_buf,
                    &bias_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            }
        } else if can_tiled_4x4 {
            let grid = (
                (hw as u32).div_ceil(64),
                (out_c as u32).div_ceil(64),
                batch as u32,
            );
            if let (Some(f16p), Some(w_f16)) = (
                &self.gpu.f16_pipelines,
                self.gpu.initializers_f16.get(&w_name),
            ) {
                self.batch.dispatch_4s(
                    f16p.conv2d_tiled_4x4(&self.gpu.device),
                    &x_buf,
                    w_f16,
                    &bias_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            } else {
                self.batch.dispatch_4s(
                    self.gpu.pipelines.conv2d_tiled_4x4(&self.gpu.device),
                    &x_buf,
                    &w_buf,
                    &bias_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            }
        } else if can_tiled_16 {
            self.batch.dispatch_4s(
                self.gpu.pipelines.conv2d_tiled(&self.gpu.device),
                &x_buf,
                &w_buf,
                &bias_buf,
                &out_buf,
                &params,
                (
                    (hw as u32).div_ceil(16),
                    (out_c as u32).div_ceil(16),
                    batch as u32,
                ),
            )?;
        } else {
            let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
            self.batch.dispatch_4s(
                self.gpu.pipelines.conv2d(&self.gpu.device),
                &x_buf,
                &w_buf,
                &bias_buf,
                &out_buf,
                &params,
                (gx, gy, 1),
            )?;
        }
        self.finish_conv_out(node, out_shape, out_numel, out_buf, fused_act)
    }

    fn try_shape_metadata(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        let Some(inp) = node.inputs.first().filter(|s| !s.is_empty()) else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let (shape, _) = self.value_meta(inp)?;
        let rank = shape.len() as i64;
        let mut start = node.attr_int("start", 0);
        if start < 0 {
            start = (rank + start).max(0);
        } else {
            start = start.min(rank);
        }
        let mut end = node.attr_int("end", rank);
        if end < 0 {
            end = (rank + end).max(0);
        } else {
            end = end.min(rank);
        }
        let s = start as usize;
        let e = (end as usize).max(s);
        let dims: Vec<i64> = shape[s..e].iter().map(|&d| d as i64).collect();
        let tensor = Tensor::from_i64(vec![dims.len()], dims)?;
        let out_name = node.outputs.first().cloned().unwrap_or_default();
        Ok(GpuDispatchOutcome::Executed(vec![(
            out_name,
            RuntimeValue {
                shape: tensor.shape.clone(),
                dtype: DType::Int64,
                cpu: Some(tensor),
                gpu: None,
                pooled: false,
            },
        )]))
    }

    fn try_split_gpu(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        let Some(data_name) = node.inputs.first().filter(|s| !s.is_empty()).cloned() else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        if !self.is_gpu_resident_f32(&data_name) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (in_shape, _) = self.value_meta(&data_name)?;
        let rank = in_shape.len();
        if rank == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let raw_axis = node.attr_int("axis", 0);
        let axis = if raw_axis < 0 {
            let shifted = rank as i64 + raw_axis;
            if shifted < 0 || shifted >= rank as i64 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            shifted as usize
        } else if (raw_axis as usize) < rank {
            raw_axis as usize
        } else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let axis_dim = in_shape[axis];
        let num_outputs = node.outputs.len();
        if num_outputs == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let splits: Vec<usize> = if let Some(split_name) = node.inputs.get(1).filter(|s| !s.is_empty()).cloned() {
            let split_t = self.get_cpu_tensor(&split_name)?;
            split_t
                .to_i64_vec()
                .into_iter()
                .map(|v| usize::try_from(v).ok())
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default()
        } else if let Some(attr_splits) = node.attr_ints("split") {
            attr_splits
                .iter()
                .map(|&v| usize::try_from(v).ok())
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default()
        } else {
            let base = axis_dim.div_ceil(num_outputs);
            let mut rem = axis_dim;
            let mut v = Vec::with_capacity(num_outputs);
            for _ in 0..num_outputs {
                let take = rem.min(base);
                v.push(take);
                rem -= take;
            }
            v
        };

        if splits.len() != num_outputs || splits.iter().sum::<usize>() != axis_dim {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        if splits.contains(&0) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let Some((_, src_buf)) = self.ensure_gpu_f32(&data_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let outer: usize = in_shape[..axis].iter().product();
        let inner: usize = in_shape[axis + 1..].iter().product();
        let mut results = Vec::with_capacity(num_outputs);
        let mut axis_offset = 0usize;

        for (out_name, &slice_len) in node.outputs.iter().zip(splits.iter()) {
            let mut out_shape = in_shape.clone();
            out_shape[axis] = slice_len;
            let out_numel = numel_checked(&out_shape)?;
            if !self.fits_storage_binding(out_numel) {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            let dst_buf = self.batch.alloc_output(out_numel, out_name);
            let params = ConcatParams {
                outer: outer as u32,
                slice_axis: slice_len as u32,
                out_axis: axis_dim as u32,
                axis_offset: axis_offset as u32,
                inner: inner as u32,
                total: out_numel as u32,
                _p0: 0,
                _p1: 0,
            };
            let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
            self.batch.dispatch_2s(
                self.gpu.pipelines.slice_axis(&self.gpu.device),
                &src_buf,
                &dst_buf,
                &params,
                (gx, gy, 1),
            )?;
            results.push((
                out_name.to_owned(),
                RuntimeValue {
                    shape: out_shape,
                    dtype: DType::Float32,
                    cpu: None,
                    gpu: Some(dst_buf),
                    pooled: true,
                },
            ));
            axis_offset += slice_len;
        }
        Ok(GpuDispatchOutcome::Executed(results))
    }

    fn try_slice_gpu(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 3 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let data_name = node.inputs[0].clone();
        if data_name.is_empty() || !self.is_gpu_resident_f32(&data_name) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (in_shape, _) = self.value_meta(&data_name)?;
        let rank = in_shape.len();

        let starts_name = node.inputs[1].as_str();
        let ends_name = node.inputs[2].as_str();
        let axis_name = node.inputs.get(3).filter(|s| !s.is_empty()).map(String::as_str);
        let steps_name = node.inputs.get(4).filter(|s| !s.is_empty()).map(String::as_str);
        let mut cpu_names: Vec<&str> = Vec::with_capacity(4);
        cpu_names.push(starts_name);
        cpu_names.push(ends_name);
        if let Some(ax_name) = axis_name {
            cpu_names.push(ax_name);
        }
        if let Some(st_name) = steps_name {
            cpu_names.push(st_name);
        }
        self.ensure_cpu_for_names(&cpu_names)?;
        let starts = self.get_cpu_tensor(starts_name)?.to_i64_vec();
        let ends = self.get_cpu_tensor(ends_name)?.to_i64_vec();
        if starts.len() != 1 || ends.len() != 1 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let raw_axis = if let Some(ax_name) = axis_name {
            let ax = self.get_cpu_tensor(ax_name)?.to_i64_vec();
            if ax.len() != 1 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            ax[0]
        } else {
            0
        };
        if let Some(st_name) = steps_name {
            let st = self.get_cpu_tensor(st_name)?.to_i64_vec();
            if st.len() != 1 || st[0] != 1 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
        }

        let axis = if raw_axis < 0 {
            let shifted = rank as i64 + raw_axis;
            if shifted < 0 || shifted >= rank as i64 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            shifted as usize
        } else if (raw_axis as usize) < rank {
            raw_axis as usize
        } else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let dim = in_shape[axis] as i64;
        let clamp_idx = |v: i64| -> usize {
            let shifted = if v < 0 { dim + v } else { v };
            shifted.clamp(0, dim) as usize
        };
        let s = clamp_idx(starts[0]);
        let e = clamp_idx(ends[0]).max(s);
        let slice_len = e - s;
        if slice_len == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let mut out_shape = in_shape.clone();
        out_shape[axis] = slice_len;
        let out_numel = numel_checked(&out_shape)?;
        if !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let Some((_, src_buf)) = self.ensure_gpu_f32(&data_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let dst_buf = self.batch.alloc_output(out_numel, &node.name);
        let outer: usize = in_shape[..axis].iter().product();
        let inner: usize = in_shape[axis + 1..].iter().product();
        let params = ConcatParams {
            outer: outer as u32,
            slice_axis: slice_len as u32,
            out_axis: in_shape[axis] as u32,
            axis_offset: s as u32,
            inner: inner as u32,
            total: out_numel as u32,
            _p0: 0,
            _p1: 0,
        };
        let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.slice_axis(&self.gpu.device),
            &src_buf,
            &dst_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, out_shape, dst_buf))
    }

    // -----------------------------------------------------------------------
    // ConvTranspose2D
    // -----------------------------------------------------------------------

    fn try_conv_transpose2d(
        &mut self,
        node: &OnnxNode,
        fused_act: FusedAct,
    ) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2 || node.inputs[0].is_empty() || node.inputs[1].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        let (w_shape, w_dt) = self.value_meta(&node.inputs[1])?;
        if x_dt != DType::Float32 || w_dt != DType::Float32 || x_shape.len() != 4 || w_shape.len() != 4 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let (batch, in_c, in_h, in_w) = (x_shape[0], x_shape[1], x_shape[2], x_shape[3]);
        let (w_in_c, out_c_per_g, kh, kw) = (w_shape[0], w_shape[1], w_shape[2], w_shape[3]);
        let groups = node.attr_int("group", 1);
        if groups <= 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let groups = groups as usize;
        let out_c = out_c_per_g * groups;
        if batch == 0
            || in_c == 0
            || in_h == 0
            || in_w == 0
            || out_c == 0
            || kh == 0
            || kw == 0
            || w_in_c != in_c
            || !in_c.is_multiple_of(groups)
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let (sh, sw) = parse_pair_attr(node, "strides", 1)?;
        let (dh, dw) = parse_pair_attr(node, "dilations", 1)?;
        let (oph, opw) = parse_pair_attr(node, "output_padding", 0)?;
        if sh == 0 || sw == 0 || dh == 0 || dw == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let eff_kh = (kh - 1) * dh + 1;
        let eff_kw = (kw - 1) * dw + 1;
        let raw_h = sh * (in_h - 1) + oph + eff_kh;
        let raw_w = sw * (in_w - 1) + opw + eff_kw;
        let auto_pad = node.attr_str("auto_pad", "NOTSET");

        let (pt, pl, out_h, out_w) = if let Some(os) = node.attr_ints("output_shape") {
            let (oh, ow) = match os.len() {
                2 => (os[0] as usize, os[1] as usize),
                4 => (os[2] as usize, os[3] as usize),
                _ => return Ok(GpuDispatchOutcome::FallbackToCpu),
            };
            let total_ph = raw_h.saturating_sub(oh);
            let total_pw = raw_w.saturating_sub(ow);
            let (pt, pl) = if auto_pad == "SAME_LOWER" {
                (total_ph - total_ph / 2, total_pw - total_pw / 2)
            } else if auto_pad == "SAME_UPPER" {
                (total_ph / 2, total_pw / 2)
            } else if let Some(pads) = node.attr_ints("pads")
                && pads.len() == 4
            {
                (pads[0].max(0) as usize, pads[1].max(0) as usize)
            } else {
                (total_ph / 2, total_pw / 2)
            };
            (pt, pl, oh, ow)
        } else if auto_pad == "SAME_UPPER" || auto_pad == "SAME_LOWER" {
            let oh = in_h * sh;
            let ow = in_w * sw;
            let total_ph = raw_h.saturating_sub(oh);
            let total_pw = raw_w.saturating_sub(ow);
            let (pt, pl) = if auto_pad == "SAME_UPPER" {
                (total_ph / 2, total_pw / 2)
            } else {
                (total_ph - total_ph / 2, total_pw - total_pw / 2)
            };
            (pt, pl, oh, ow)
        } else {
            let (pt, pl, pb, pr) = if auto_pad == "VALID" {
                (0, 0, 0, 0)
            } else if let Some(pads) = node.attr_ints("pads")
                && pads.len() == 4
            {
                (
                    pads[0].max(0) as usize,
                    pads[1].max(0) as usize,
                    pads[2].max(0) as usize,
                    pads[3].max(0) as usize,
                )
            } else {
                (0, 0, 0, 0)
            };
            if raw_h <= pt + pb || raw_w <= pl + pr {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            (pt, pl, raw_h - pt - pb, raw_w - pl - pr)
        };

        let out_shape = vec![batch, out_c, out_h, out_w];
        let out_numel = numel_checked(&out_shape)?;
        if out_numel == 0 || !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let bias_name = node.inputs.get(2).filter(|s| !s.is_empty()).cloned();
        if let Some(bn) = &bias_name {
            let (b_shape, b_dt) = self.value_meta(bn)?;
            if b_dt != DType::Float32 || numel_checked(&b_shape)? != out_c {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
        }

        let x_name = node.inputs[0].clone();
        let w_name = node.inputs[1].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let Some((_, w_buf)) = self.ensure_gpu_f32(&w_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let (bias_buf, has_bias) = if let Some(bn) = bias_name {
            let Some((_, bb)) = self.ensure_gpu_f32(&bn)? else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            };
            (bb, true)
        } else {
            (Arc::clone(&self.gpu.dummy_buf), false)
        };

        let inline_act = if fused_act.mode == FusedAct::GELU.mode {
            FusedAct::NONE
        } else {
            fused_act
        };
        let out_buf = self.batch.alloc_output(out_numel, &node.name);
        let params = Conv2dParams {
            batch: batch as u32,
            in_c: in_c as u32,
            in_h: in_h as u32,
            in_w: in_w as u32,
            out_c: out_c as u32,
            out_h: out_h as u32,
            out_w: out_w as u32,
            kh: kh as u32,
            kw: kw as u32,
            stride_h: sh as u32,
            stride_w: sw as u32,
            pad_top: pt as u32,
            pad_left: pl as u32,
            dil_h: dh as u32,
            dil_w: dw as u32,
            group_count: groups as u32,
            has_bias: u32::from(has_bias),
            act_mode: inline_act.mode,
            act_alpha: inline_act.alpha,
            act_beta: inline_act.beta,
        };
        let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_4s(
            self.gpu.pipelines.conv_transpose2d(&self.gpu.device),
            &x_buf,
            &w_buf,
            &bias_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        self.finish_conv_out(node, out_shape, out_numel, out_buf, fused_act)
    }

    // -----------------------------------------------------------------------
    // MatMul (1D / 2D / batched N-D up to rank 6)
    // -----------------------------------------------------------------------

    fn try_matmul(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2 || node.inputs[0].is_empty() || node.inputs[1].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (a_shape, a_dt) = self.value_meta(&node.inputs[0])?;
        let (b_shape, b_dt) = self.value_meta(&node.inputs[1])?;
        if a_dt != DType::Float32
            || b_dt != DType::Float32
            || a_shape.is_empty()
            || b_shape.is_empty()
            || a_shape.len() > 6
            || b_shape.len() > 6
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let squeeze_a = a_shape.len() == 1;
        let squeeze_b = b_shape.len() == 1;
        let a_eff = if squeeze_a {
            vec![1, a_shape[0]]
        } else {
            a_shape.clone()
        };
        let b_eff = if squeeze_b {
            vec![b_shape[0], 1]
        } else {
            b_shape.clone()
        };

        let m = a_eff[a_eff.len() - 2];
        let k = a_eff[a_eff.len() - 1];
        let kb = b_eff[b_eff.len() - 2];
        let n = b_eff[b_eff.len() - 1];
        if k != kb || m == 0 || k == 0 || n == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let a_batch_dims = &a_eff[..a_eff.len() - 2];
        let b_batch_dims = &b_eff[..b_eff.len() - 2];
        let out_batch_dims = broadcast_shape(a_batch_dims, b_batch_dims)?;
        if out_batch_dims.len() > 4 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let total_batch = numel_checked(&out_batch_dims)?;
        if total_batch == 0
            || n.div_ceil(16) > self.gpu.max_wg_per_dim as usize
            || m.div_ceil(16) > self.gpu.max_wg_per_dim as usize
            || total_batch > self.gpu.max_wg_per_dim as usize
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let mut out_shape = out_batch_dims.clone();
        if !squeeze_a {
            out_shape.push(m);
        }
        if !squeeze_b {
            out_shape.push(n);
        }
        let out_numel = numel_checked(&out_shape)?;
        if out_numel == 0 || !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let a_name = node.inputs[0].clone();
        let b_name = node.inputs[1].clone();
        let Some((_, a_buf)) = self.ensure_gpu_f32(&a_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let Some((_, b_buf)) = self.ensure_gpu_f32(&b_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let (batch_rank, os, a_bs, b_bs) = if out_batch_dims.is_empty() {
            (0u32, [1u32; 4], [0u32; 4], [0u32; 4])
        } else {
            let br = out_batch_dims.len();
            let o_st = compute_strides(&out_batch_dims);
            let a_st = broadcast_aligned_strides(a_batch_dims, &out_batch_dims);
            let b_st = broadcast_aligned_strides(b_batch_dims, &out_batch_dims);
            let mut os = [1u32; 4];
            let mut as_arr = [0u32; 4];
            let mut bs_arr = [0u32; 4];
            for i in 0..br {
                os[i] = o_st[i] as u32;
                as_arr[i] = a_st[i] as u32;
                bs_arr[i] = b_st[i] as u32;
            }
            (br as u32, os, as_arr, bs_arr)
        };

        let batch_a = numel_checked(a_batch_dims)?.max(1);
        let batch_b = numel_checked(b_batch_dims)?.max(1);
        let out_buf = self.batch.alloc_output(out_numel, &node.name);
        let params = MatMulParams {
            batch: total_batch as u32,
            m: m as u32,
            n: n as u32,
            k: k as u32,
            batch_a: batch_a as u32,
            batch_b: batch_b as u32,
            bias_mode: 0,
            batch_rank,
            os0: os[0],
            os1: os[1],
            os2: os[2],
            os3: os[3],
            as0: a_bs[0],
            as1: a_bs[1],
            as2: a_bs[2],
            as3: a_bs[3],
            bs0: b_bs[0],
            bs1: b_bs[1],
            bs2: b_bs[2],
            bs3: b_bs[3],
            act_mode: 0,
            act_alpha: 0.0,
            act_beta: 0.0,
            _p0: 0,
        };
        let use_4x4 = m >= 32
            && n >= 32
            && n.div_ceil(64) <= self.gpu.max_wg_per_dim as usize
            && m.div_ceil(64) <= self.gpu.max_wg_per_dim as usize;
        if use_4x4 {
            let grid = (
                (n as u32).div_ceil(64),
                (m as u32).div_ceil(64),
                total_batch as u32,
            );
            if let (Some(f16p), Some(b_f16)) = (
                &self.gpu.f16_pipelines,
                self.gpu.initializers_f16.get(&b_name),
            ) {
                self.batch.dispatch_4s(
                    f16p.matmul_batched_4x4_rhs(&self.gpu.device),
                    &a_buf,
                    b_f16,
                    &self.gpu.dummy_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            } else if let (Some(f16p), Some(a_f16)) = (
                &self.gpu.f16_pipelines,
                self.gpu.initializers_f16.get(&a_name),
            ) {
                self.batch.dispatch_4s(
                    f16p.matmul_batched_4x4_lhs(&self.gpu.device),
                    a_f16,
                    &b_buf,
                    &self.gpu.dummy_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            } else {
                self.batch.dispatch_4s(
                    self.gpu.pipelines.matmul_batched_4x4(&self.gpu.device),
                    &a_buf,
                    &b_buf,
                    &self.gpu.dummy_buf,
                    &out_buf,
                    &params,
                    grid,
                )?;
            }
        } else {
            self.batch.dispatch_4s(
                self.gpu.pipelines.matmul_batched(&self.gpu.device),
                &a_buf,
                &b_buf,
                &self.gpu.dummy_buf,
                &out_buf,
                &params,
                (
                    (n as u32).div_ceil(16),
                    (m as u32).div_ceil(16),
                    total_batch as u32,
                ),
            )?;
        }
        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // MaxPool / AveragePool / GlobalAveragePool
    // -----------------------------------------------------------------------

    fn try_pool2d(&mut self, node: &OnnxNode, mode: u32) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty()
            || node.inputs[0].is_empty()
            || node.outputs.iter().skip(1).any(|s| !s.is_empty())
            || node.attr_int("storage_order", 0) != 0
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 || x_shape.len() != 4 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some(kshape) = node.attr_ints("kernel_shape") else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        if kshape.len() != 2 || kshape[0] <= 0 || kshape[1] <= 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (kh, kw) = (kshape[0] as usize, kshape[1] as usize);
        let (sh, sw) = parse_pair_attr(node, "strides", 1)?;
        let (dh, dw) = parse_pair_attr(node, "dilations", 1)?;
        if sh == 0 || sw == 0 || dh == 0 || dw == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let ceil_mode = node.attr_int("ceil_mode", 0) != 0;
        let count_include_pad = node.attr_int("count_include_pad", 0) != 0;

        let (batch, channels, in_h, in_w) = (x_shape[0], x_shape[1], x_shape[2], x_shape[3]);
        if batch == 0 || channels == 0 || in_h == 0 || in_w == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some((pt, pl, pb, pr, out_h, out_w)) =
            compute_conv_or_pool_dims(in_h, in_w, kh, kw, sh, sw, dh, dw, node, ceil_mode)
        else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let out_shape = vec![batch, channels, out_h, out_w];
        let out_numel = numel_checked(&out_shape)?;
        if out_numel == 0 || !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let out_buf = self.batch.alloc_output(out_numel, &node.name);
        let params = Pool2dParams {
            batch: batch as u32,
            channels: channels as u32,
            in_h: in_h as u32,
            in_w: in_w as u32,
            out_h: out_h as u32,
            out_w: out_w as u32,
            kh: kh as u32,
            kw: kw as u32,
            stride_h: sh as u32,
            stride_w: sw as u32,
            pad_top: pt as u32,
            pad_left: pl as u32,
            pad_bottom: pb as u32,
            pad_right: pr as u32,
            dil_h: dh as u32,
            dil_w: dw as u32,
            mode,
            count_include_pad: u32::from(count_include_pad),
            _p0: 0,
            _p1: 0,
        };
        let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.pool2d(&self.gpu.device),
            &x_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    fn try_global_avg_pool(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 || x_shape.len() != 4 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (batch, channels, in_h, in_w) = (x_shape[0], x_shape[1], x_shape[2], x_shape[3]);
        if batch == 0 || channels == 0 || in_h == 0 || in_w == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let out_shape = vec![batch, channels, 1, 1];
        let out_numel = batch * channels;
        if !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let out_buf = self.batch.alloc_output(out_numel, &node.name);
        let params = Pool2dParams {
            batch: batch as u32,
            channels: channels as u32,
            in_h: in_h as u32,
            in_w: in_w as u32,
            out_h: 1,
            out_w: 1,
            kh: in_h as u32,
            kw: in_w as u32,
            stride_h: 1,
            stride_w: 1,
            pad_top: 0,
            pad_left: 0,
            pad_bottom: 0,
            pad_right: 0,
            dil_h: 1,
            dil_w: 1,
            mode: 2,
            count_include_pad: 0,
            _p0: 0,
            _p1: 0,
        };
        let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.pool2d(&self.gpu.device),
            &x_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // Resize (NCHW nearest & linear)
    // -----------------------------------------------------------------------

    fn try_resize_2d(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2 || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        if node.attr_int("antialias", 0) != 0
            || node.attr_str("keep_aspect_ratio_policy", "stretch") != "stretch"
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let mode = match node.attr_str("mode", "nearest") {
            "nearest" => 0u32,
            "linear" => 1u32,
            _ => return Ok(GpuDispatchOutcome::FallbackToCpu),
        };
        let coord_mode = match node.attr_str("coordinate_transformation_mode", "half_pixel") {
            "half_pixel" => 0u32,
            "asymmetric" => 1u32,
            "align_corners" => 2u32,
            "pytorch_half_pixel" => 3u32,
            _ => return Ok(GpuDispatchOutcome::FallbackToCpu),
        };
        let nearest_mode = match node.attr_str("nearest_mode", "round_prefer_floor") {
            "floor" => 0u32,
            "round_prefer_floor" => 1u32,
            "round_prefer_ceil" => 2u32,
            "ceil" => 3u32,
            _ => return Ok(GpuDispatchOutcome::FallbackToCpu),
        };

        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 || x_shape.len() != 4 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (batch, channels, in_h, in_w) = (x_shape[0], x_shape[1], x_shape[2], x_shape[3]);
        if batch == 0 || channels == 0 || in_h == 0 || in_w == 0 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        // Opset 10: (X, scales). Opset 11+: (X, roi, scales, sizes).
        // PyTorch exports frequently pass a 0-length tensor for the unused `scales`/`sizes` input.
        let (scales_name, sizes_name) = if node.inputs.len() == 2 {
            (node.inputs.get(1).filter(|s| !s.is_empty()).cloned(), None)
        } else {
            (
                node.inputs.get(2).filter(|s| !s.is_empty()).cloned(),
                node.inputs.get(3).filter(|s| !s.is_empty()).cloned(),
            )
        };

        let sizes_vec = if let Some(sz_name) = sizes_name {
            let v = self.get_cpu_tensor(&sz_name)?.to_i64_vec();
            (!v.is_empty()).then_some(v)
        } else {
            None
        };
        let scales_vec = if sizes_vec.is_none()
            && let Some(sc_name) = scales_name
        {
            let v = self.get_cpu_tensor(&sc_name)?.to_f32_vec();
            (!v.is_empty()).then_some(v)
        } else {
            None
        };

        let (out_h, out_w, scale_h, scale_w) = if let Some(sz) = sizes_vec {
            if sz.len() != 4
                || sz[0] as usize != batch
                || sz[1] as usize != channels
                || sz[2] <= 0
                || sz[3] <= 0
            {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            let oh = sz[2] as usize;
            let ow = sz[3] as usize;
            (oh, ow, oh as f32 / in_h as f32, ow as f32 / in_w as f32)
        } else if let Some(sc) = scales_vec {
            if sc.len() != 4
                || (sc[0] - 1.0).abs() > 1e-6
                || (sc[1] - 1.0).abs() > 1e-6
                || sc[2] <= 0.0
                || sc[3] <= 0.0
            {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            let oh = (in_h as f32 * sc[2]).floor() as usize;
            let ow = (in_w as f32 * sc[3]).floor() as usize;
            if oh == 0 || ow == 0 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            (oh, ow, sc[2], sc[3])
        } else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let out_shape = vec![batch, channels, out_h, out_w];
        let out_numel = numel_checked(&out_shape)?;
        if out_numel == 0 || !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let out_buf = self.batch.alloc_output(out_numel, &node.name);
        let params = Resize2dParams {
            batch: batch as u32,
            channels: channels as u32,
            in_h: in_h as u32,
            in_w: in_w as u32,
            out_h: out_h as u32,
            out_w: out_w as u32,
            mode,
            coord_mode,
            nearest_mode,
            _p0: 0,
            scale_h,
            scale_w,
        };
        let (gx, gy) = compute_2d_groups(out_numel.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.resize_2d(&self.gpu.device),
            &x_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // BatchNormalization (inference)
    // -----------------------------------------------------------------------

    fn try_batch_norm(
        &mut self,
        node_idx: usize,
        node: &OnnxNode,
    ) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 5
            || node.outputs.iter().skip(1).any(|s| !s.is_empty())
            || node.inputs[..5].iter().any(String::is_empty)
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 || x_shape.len() < 2 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let total = numel_checked(&x_shape)?;
        let channels = x_shape[1];
        let spatial: usize = x_shape[2..].iter().product();
        if total == 0 || channels == 0 || spatial == 0 || !self.fits_storage_binding(total) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        // Prefer pre-packed static initializer buffer unless any stat input was overridden at runtime.
        let stats_overridden = node.inputs[1..5]
            .iter()
            .any(|n| self.values.contains_key(n));
        let (stats_buf, stats_pooled) = if !stats_overridden
            && let Some((c, cached)) = self.gpu.bn_packed_stats.get(&node_idx)
            && *c == channels
        {
            (Arc::clone(cached), false)
        } else {
            let names = [
                node.inputs[1].as_str(),
                node.inputs[2].as_str(),
                node.inputs[3].as_str(),
                node.inputs[4].as_str(),
            ];
            for &n in &names {
                let (st_shape, st_dt) = self.value_meta(n)?;
                if st_dt != DType::Float32 || numel_checked(&st_shape)? != channels {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                }
            }
            self.ensure_cpu_for_names(&names)?;
            let s = self.get_cpu_tensor(&node.inputs[1])?;
            let b = self.get_cpu_tensor(&node.inputs[2])?;
            let m = self.get_cpu_tensor(&node.inputs[3])?;
            let v = self.get_cpu_tensor(&node.inputs[4])?;
            let mut packed = Vec::with_capacity(4 * channels);
            packed.extend_from_slice(s.as_f32()?);
            packed.extend_from_slice(b.as_f32()?);
            packed.extend_from_slice(m.as_f32()?);
            packed.extend_from_slice(v.as_f32()?);
            if !self.fits_storage_binding(packed.len()) {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            (self.batch.upload_f32(&packed, "bn-stats-dyn"), true)
        };

        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let out_buf = self.batch.alloc_output(total, &node.name);
        let params = BatchNormParams {
            total: total as u32,
            channels: channels as u32,
            spatial: spatial as u32,
            eps: node.attr_float("epsilon", 1e-5),
        };
        let (gx, gy) = compute_2d_groups(total.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_3s(
            self.gpu.pipelines.batch_norm(&self.gpu.device),
            &x_buf,
            &stats_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        if stats_pooled {
            self.batch.release_pooled(stats_buf);
        }
        Ok(Self::single_gpu_out(node, x_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // LayerNormalization
    // -----------------------------------------------------------------------

    fn try_layer_norm(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2
            || node.inputs[0].is_empty()
            || node.inputs[1].is_empty()
            || node.outputs.iter().skip(1).any(|s| !s.is_empty())
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        let (s_shape, s_dt) = self.value_meta(&node.inputs[1])?;
        if x_dt != DType::Float32 || s_dt != DType::Float32 || x_shape.is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let Some(axis) = normalize_axis(node.attr_int("axis", -1), x_shape.len()) else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let rows: usize = x_shape[..axis].iter().product();
        let hidden: usize = x_shape[axis..].iter().product();
        let total = rows * hidden;
        if total == 0
            || hidden == 0
            || numel_checked(&s_shape)? != hidden
            || !self.fits_storage_binding(total)
        {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let bias_name = node.inputs.get(2).filter(|s| !s.is_empty()).cloned();
        if let Some(bn) = &bias_name {
            let (b_shape, b_dt) = self.value_meta(bn)?;
            if b_dt != DType::Float32 || numel_checked(&b_shape)? != hidden {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
        }

        let x_name = node.inputs[0].clone();
        let s_name = node.inputs[1].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let Some((_, s_buf)) = self.ensure_gpu_f32(&s_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let (b_buf, has_bias) = if let Some(bn) = bias_name {
            let Some((_, bb)) = self.ensure_gpu_f32(&bn)? else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            };
            (bb, true)
        } else {
            (Arc::clone(&self.gpu.dummy_buf), false)
        };

        let out_buf = self.batch.alloc_output(total, &node.name);
        let params = LayerNormParams {
            rows: rows as u32,
            hidden: hidden as u32,
            eps: node.attr_float("epsilon", 1e-5),
            has_bias: u32::from(has_bias),
        };
        let (gx, gy) = compute_2d_groups(rows, self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_4s(
            self.gpu.pipelines.layer_norm(&self.gpu.device),
            &x_buf,
            &s_buf,
            &b_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, x_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // Softmax
    // -----------------------------------------------------------------------

    fn try_softmax(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 || x_shape.is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let Some(axis) = normalize_axis(node.attr_int("axis", -1), x_shape.len()) else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let outer: usize = x_shape[..axis].iter().product();
        let axis_len = x_shape[axis];
        let inner: usize = x_shape[axis + 1..].iter().product();
        let total = outer * axis_len * inner;
        if total == 0 || !self.fits_storage_binding(total) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let out_buf = self.batch.alloc_output(total, &node.name);
        let params = SoftmaxParams {
            outer: outer as u32,
            axis_len: axis_len as u32,
            inner: inner as u32,
            _pad: 0,
        };
        let (gx, gy) = compute_2d_groups(outer * inner, self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.softmax_axis(&self.gpu.device),
            &x_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, x_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // ReduceMean (0), ReduceSum (1), ReduceMax (2)
    // -----------------------------------------------------------------------

    fn try_reduce(&mut self, node: &OnnxNode, op: u32) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let total = numel_checked(&x_shape)?;
        if total == 0 || !self.fits_storage_binding(total) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let keepdims = node.attr_int("keepdims", 1) != 0;
        let noop_empty = node.attr_int("noop_with_empty_axes", 0) != 0;

        let raw_axes: Option<Vec<i64>> =
            if let Some(ax_name) = node.inputs.get(1).filter(|s| !s.is_empty()).cloned() {
                Some(self.get_cpu_tensor(&ax_name)?.to_i64_vec())
            } else {
                node.attr_ints("axes").map(|s| s.to_vec())
            };

        let rank = x_shape.len();
        let axes: Vec<usize> = match raw_axes {
            Some(ref v) if v.is_empty() => {
                if noop_empty {
                    let x_name = node.inputs[0].clone();
                    let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
                        return Ok(GpuDispatchOutcome::FallbackToCpu);
                    };
                    let pooled = self.is_pooled_value(&x_name);
                    return Ok(Self::single_gpu_alias(node, x_shape, x_buf, pooled));
                }
                (0..rank).collect()
            }
            Some(v) => {
                let mut norm = Vec::with_capacity(v.len());
                for a in v {
                    let Some(na) = normalize_axis(a, rank) else {
                        return Ok(GpuDispatchOutcome::FallbackToCpu);
                    };
                    norm.push(na);
                }
                norm.sort_unstable();
                norm.dedup();
                norm
            }
            None => {
                if noop_empty {
                    let x_name = node.inputs[0].clone();
                    let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
                        return Ok(GpuDispatchOutcome::FallbackToCpu);
                    };
                    let pooled = self.is_pooled_value(&x_name);
                    return Ok(Self::single_gpu_alias(node, x_shape, x_buf, pooled));
                }
                (0..rank).collect()
            }
        };

        if axes.is_empty() {
            // Scalar tensor reduced over 0 axes.
            let x_name = node.inputs[0].clone();
            let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            };
            let pooled = self.is_pooled_value(&x_name);
            return Ok(Self::single_gpu_alias(node, x_shape, x_buf, pooled));
        }

        let mut out_shape = Vec::with_capacity(rank);
        for (i, &d) in x_shape.iter().enumerate() {
            if axes.binary_search(&i).is_ok() {
                if keepdims {
                    out_shape.push(1);
                }
            } else {
                out_shape.push(d);
            }
        }

        let x_name = node.inputs[0].clone();
        let Some((_, mut cur_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        // Fast path when reduced axes are contiguous (e.g. spatial [2, 3] or all axes): 1 dispatch.
        let is_contiguous = axes.windows(2).all(|w| w[1] == w[0] + 1);
        if is_contiguous {
            let first = axes[0];
            let last = axes[axes.len() - 1];
            let outer: usize = x_shape[..first].iter().product();
            let axis_len: usize = x_shape[first..=last].iter().product();
            let inner: usize = x_shape[last + 1..].iter().product();
            let dst_buf = self.batch.alloc_output(outer * inner, &node.name);
            let params = ReduceParams {
                outer: outer as u32,
                axis_len: axis_len as u32,
                inner: inner as u32,
                op,
            };
            let (gx, gy) = compute_2d_groups(outer * inner, self.gpu.max_wg_per_dim)?;
            self.batch.dispatch_2s(
                self.gpu.pipelines.reduce_axis(&self.gpu.device),
                &cur_buf,
                &dst_buf,
                &params,
                (gx, gy, 1),
            )?;
            return Ok(Self::single_gpu_out(node, out_shape, dst_buf));
        }

        // General non-contiguous multi-axis reduction: chain from highest axis downward.
        let mut cur_shape = x_shape;
        for &ax in axes.iter().rev() {
            let outer: usize = cur_shape[..ax].iter().product();
            let axis_len = cur_shape[ax];
            let inner: usize = cur_shape[ax + 1..].iter().product();
            let dst_buf = self.batch.alloc_output(outer * inner, &node.name);
            let params = ReduceParams {
                outer: outer as u32,
                axis_len: axis_len as u32,
                inner: inner as u32,
                op,
            };
            let (gx, gy) = compute_2d_groups(outer * inner, self.gpu.max_wg_per_dim)?;
            self.batch.dispatch_2s(
                self.gpu.pipelines.reduce_axis(&self.gpu.device),
                &cur_buf,
                &dst_buf,
                &params,
                (gx, gy, 1),
            )?;
            cur_buf = dst_buf;
            cur_shape.remove(ax);
        }

        Ok(Self::single_gpu_out(node, out_shape, cur_buf))
    }

    // -----------------------------------------------------------------------
    // Transpose (up to rank 6)
    // -----------------------------------------------------------------------

    fn try_transpose(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        let rank = x_shape.len();
        if x_dt != DType::Float32 || rank > 6 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let total = numel_checked(&x_shape)?;
        if total == 0 || !self.fits_storage_binding(total) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let perm: Vec<usize> = match node.attr_ints("perm") {
            Some(p) => {
                if p.len() != rank {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                }
                let mut seen = vec![false; rank];
                let mut out = Vec::with_capacity(rank);
                for &v in p {
                    if v < 0 || (v as usize) >= rank || seen[v as usize] {
                        return Ok(GpuDispatchOutcome::FallbackToCpu);
                    }
                    seen[v as usize] = true;
                    out.push(v as usize);
                }
                out
            }
            None => (0..rank).rev().collect(),
        };

        let out_shape: Vec<usize> = perm.iter().map(|&p| x_shape[p]).collect();
        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        // Identity permutation is zero-copy!
        if perm.iter().enumerate().all(|(i, &p)| i == p) {
            let pooled = self.is_pooled_value(&x_name);
            return Ok(Self::single_gpu_alias(node, out_shape, x_buf, pooled));
        }

        let in_strides = compute_strides(&x_shape);
        let out_strides = compute_strides(&out_shape);
        let mut os = [1u32; 6];
        let mut is = [0u32; 6];
        for i in 0..rank {
            os[i] = out_strides[i] as u32;
            is[i] = in_strides[perm[i]] as u32;
        }

        let out_buf = self.batch.alloc_output(total, &node.name);
        let params = TransposeParams {
            total: total as u32,
            rank: rank as u32,
            _p0: 0,
            _p1: 0,
            os0: os[0],
            os1: os[1],
            os2: os[2],
            os3: os[3],
            os4: os[4],
            os5: os[5],
            is0: is[0],
            is1: is[1],
            is2: is[2],
            is3: is[3],
            is4: is[4],
            is5: is[5],
        };
        let (gx, gy) = compute_2d_groups(total.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.transpose_nd(&self.gpu.device),
            &x_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // Concat
    // -----------------------------------------------------------------------

    fn try_concat(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let mut metas = Vec::with_capacity(node.inputs.len());
        for inp in &node.inputs {
            if inp.is_empty() {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            let (shape, dt) = self.value_meta(inp)?;
            if dt != DType::Float32 || shape.is_empty() {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            metas.push((inp.clone(), shape));
        }

        let rank = metas[0].1.len();
        let Some(axis) = normalize_axis(node.attr_int("axis", 0), rank) else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let mut out_axis = 0usize;
        for (_, shape) in &metas {
            if shape.len() != rank {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            for d in 0..rank {
                if d != axis && shape[d] != metas[0].1[d] {
                    return Ok(GpuDispatchOutcome::FallbackToCpu);
                }
            }
            out_axis += shape[axis];
        }

        let mut out_shape = metas[0].1.clone();
        out_shape[axis] = out_axis;
        let out_numel = numel_checked(&out_shape)?;
        if out_numel == 0 || !self.fits_storage_binding(out_numel) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let mut gpu_inputs = Vec::with_capacity(metas.len());
        for (name, shape) in metas {
            let Some((_, buf)) = self.ensure_gpu_f32(&name)? else {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            };
            gpu_inputs.push((shape, buf));
        }

        let outer: usize = out_shape[..axis].iter().product();
        let inner: usize = out_shape[axis + 1..].iter().product();
        let out_buf = self.batch.alloc_output(out_numel, &node.name);

        let mut axis_offset = 0usize;
        for (shape, src_buf) in gpu_inputs {
            let slice_axis = shape[axis];
            let slice_total = outer * slice_axis * inner;
            if slice_total > 0 {
                let params = ConcatParams {
                    total: slice_total as u32,
                    outer: outer as u32,
                    slice_axis: slice_axis as u32,
                    inner: inner as u32,
                    out_axis: out_axis as u32,
                    axis_offset: axis_offset as u32,
                    _p0: 0,
                    _p1: 0,
                };
                let (gx, gy) =
                    compute_2d_groups(slice_total.div_ceil(64), self.gpu.max_wg_per_dim)?;
                self.batch.dispatch_2s(
                    self.gpu.pipelines.concat_axis(&self.gpu.device),
                    &src_buf,
                    &out_buf,
                    &params,
                    (gx, gy, 1),
                )?;
            }
            axis_offset += slice_axis;
        }

        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // Elementwise Binary (N-D broadcast up to rank 6)
    // -----------------------------------------------------------------------

    fn try_binary(&mut self, node: &OnnxNode, op: u32) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.len() < 2 || node.inputs[0].is_empty() || node.inputs[1].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (a_shape, a_dt) = self.value_meta(&node.inputs[0])?;
        let (b_shape, b_dt) = self.value_meta(&node.inputs[1])?;
        if a_dt != DType::Float32 || b_dt != DType::Float32 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let out_shape = broadcast_shape(&a_shape, &b_shape)?;
        let rank = out_shape.len();
        if rank > 6 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let total = numel_checked(&out_shape)?;
        let a_numel = numel_checked(&a_shape)?;
        let b_numel = numel_checked(&b_shape)?;
        if total == 0 || a_numel == 0 || b_numel == 0 || !self.fits_storage_binding(total) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let a_name = node.inputs[0].clone();
        let b_name = node.inputs[1].clone();
        let Some((_, a_buf)) = self.ensure_gpu_f32(&a_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let Some((_, b_buf)) = self.ensure_gpu_f32(&b_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };

        let fast_mode = if a_shape == b_shape {
            1u32
        } else if b_numel == 1 {
            2u32
        } else if a_numel == 1 {
            3u32
        } else {
            0u32
        };

        let mut os = [1u32; 6];
        let mut as_arr = [0u32; 6];
        let mut bs_arr = [0u32; 6];
        if fast_mode == 0 && rank > 0 {
            let out_st = compute_strides(&out_shape);
            let a_st = broadcast_aligned_strides(&a_shape, &out_shape);
            let b_st = broadcast_aligned_strides(&b_shape, &out_shape);
            for i in 0..rank {
                os[i] = out_st[i] as u32;
                as_arr[i] = a_st[i] as u32;
                bs_arr[i] = b_st[i] as u32;
            }
        }

        let out_buf = self.batch.alloc_output(total, &node.name);
        let params = BinaryParams {
            total: total as u32,
            op,
            rank: rank as u32,
            fast_mode,
            os0: os[0],
            os1: os[1],
            os2: os[2],
            os3: os[3],
            os4: os[4],
            os5: os[5],
            as0: as_arr[0],
            as1: as_arr[1],
            as2: as_arr[2],
            as3: as_arr[3],
            as4: as_arr[4],
            as5: as_arr[5],
            bs0: bs_arr[0],
            bs1: bs_arr[1],
            bs2: bs_arr[2],
            bs3: bs_arr[3],
            bs4: bs_arr[4],
            bs5: bs_arr[5],
            _p0: 0,
            _p1: 0,
        };
        let (gx, gy) = compute_2d_groups(total.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_3s(
            self.gpu.pipelines.elementwise_binary(&self.gpu.device),
            &a_buf,
            &b_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, out_shape, out_buf))
    }

    // -----------------------------------------------------------------------
    // Elementwise Unary & Clip
    // -----------------------------------------------------------------------

    fn try_unary(
        &mut self,
        node: &OnnxNode,
        op: u32,
        param0: f32,
        param1: f32,
    ) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (x_shape, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let total = numel_checked(&x_shape)?;
        if total == 0 || !self.fits_storage_binding(total) {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        let x_name = node.inputs[0].clone();
        let Some((_, x_buf)) = self.ensure_gpu_f32(&x_name)? else {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        };
        let out_buf = self.batch.alloc_output(total, &node.name);
        let params = UnaryParams {
            total: total as u32,
            op,
            param0,
            param1,
        };
        let (gx, gy) = compute_2d_groups(total.div_ceil(64), self.gpu.max_wg_per_dim)?;
        self.batch.dispatch_2s(
            self.gpu.pipelines.elementwise_unary(&self.gpu.device),
            &x_buf,
            &out_buf,
            &params,
            (gx, gy, 1),
        )?;
        Ok(Self::single_gpu_out(node, x_shape, out_buf))
    }

    fn try_clip(&mut self, node: &OnnxNode) -> OnnxResult<GpuDispatchOutcome> {
        if node.inputs.is_empty() || node.inputs[0].is_empty() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }
        let (_, x_dt) = self.value_meta(&node.inputs[0])?;
        if x_dt != DType::Float32 {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        // Opset 11+ passes optional `min`/`max` as scalar inputs 1 & 2; opset <= 10 uses attrs.
        let min_name = node.inputs.get(1).filter(|s| !s.is_empty()).map(String::as_str);
        let max_name = node.inputs.get(2).filter(|s| !s.is_empty()).map(String::as_str);
        {
            let mut cpu_names: Vec<&str> = Vec::with_capacity(2);
            if let Some(n) = min_name {
                cpu_names.push(n);
            }
            if let Some(n) = max_name {
                cpu_names.push(n);
            }
            if !cpu_names.is_empty() {
                self.ensure_cpu_for_names(&cpu_names)?;
            }
        }

        let min_val = if let Some(n) = min_name {
            let t = self.get_cpu_tensor(n)?;
            let v = t.to_f32_vec();
            if v.len() != 1 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            v[0]
        } else {
            node.attr_float("min", -f32::MAX)
        };

        let max_val = if let Some(n) = max_name {
            let t = self.get_cpu_tensor(n)?;
            let v = t.to_f32_vec();
            if v.len() != 1 {
                return Ok(GpuDispatchOutcome::FallbackToCpu);
            }
            v[0]
        } else {
            node.attr_float("max", f32::MAX)
        };

        let clamped_min = if min_val.is_infinite() && min_val.is_sign_negative() {
            -f32::MAX
        } else {
            min_val
        };
        let clamped_max = if max_val.is_infinite() && max_val.is_sign_positive() {
            f32::MAX
        } else {
            max_val
        };
        if !clamped_min.is_finite() || !clamped_max.is_finite() {
            return Ok(GpuDispatchOutcome::FallbackToCpu);
        }

        self.try_unary(node, 8, clamped_min, clamped_max)
    }
}

// ---------------------------------------------------------------------------
// Shape & wgpu helper functions
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
fn to_u64<T: Into<u64>>(v: T) -> u64 {
    v.into()
}

#[cfg(not(target_arch = "wasm32"))]
fn normalize_axis(axis: i64, rank: usize) -> Option<usize> {
    let r = rank as i64;
    let a = if axis < 0 { axis + r } else { axis };
    if a >= 0 && a < r {
        Some(a as usize)
    } else {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_pair_attr(node: &OnnxNode, key: &str, default: usize) -> OnnxResult<(usize, usize)> {
    match node.attr_ints(key) {
        Some(v) if v.len() == 2 && v[0] >= 0 && v[1] >= 0 => Ok((v[0] as usize, v[1] as usize)),
        Some(v) => Err(OnnxError::InvalidInput(format!(
            "attribute '{key}' expected 2 non-negative ints, got {v:?}"
        ))),
        None => Ok((default, default)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn compute_conv_or_pool_dims(
    in_h: usize,
    in_w: usize,
    kh: usize,
    kw: usize,
    sh: usize,
    sw: usize,
    dh: usize,
    dw: usize,
    node: &OnnxNode,
    ceil_mode: bool,
) -> Option<(usize, usize, usize, usize, usize, usize)> {
    let eff_kh = (kh - 1) * dh + 1;
    let eff_kw = (kw - 1) * dw + 1;
    let auto_pad = node.attr_str("auto_pad", "NOTSET");

    match auto_pad {
        "SAME_UPPER" | "SAME_LOWER" => {
            let out_h = in_h.div_ceil(sh);
            let out_w = in_w.div_ceil(sw);
            let pad_h = ((out_h.saturating_sub(1)) * sh + eff_kh).saturating_sub(in_h);
            let pad_w = ((out_w.saturating_sub(1)) * sw + eff_kw).saturating_sub(in_w);
            let (pt, pb, pl, pr) = if auto_pad == "SAME_UPPER" {
                (pad_h / 2, pad_h - pad_h / 2, pad_w / 2, pad_w - pad_w / 2)
            } else {
                (pad_h - pad_h / 2, pad_h / 2, pad_w - pad_w / 2, pad_w / 2)
            };
            Some((pt, pl, pb, pr, out_h, out_w))
        }
        "VALID" | "NOTSET" | "" => {
            let (pt, pl, pb, pr) = if auto_pad == "VALID" {
                (0, 0, 0, 0)
            } else if let Some(pads) = node.attr_ints("pads") {
                if pads.len() != 4 || pads.iter().any(|&p| p < 0) {
                    return None;
                }
                (
                    pads[0] as usize,
                    pads[1] as usize,
                    pads[2] as usize,
                    pads[3] as usize,
                )
            } else {
                (0, 0, 0, 0)
            };
            let padded_h = in_h + pt + pb;
            let padded_w = in_w + pl + pr;
            if padded_h < eff_kh || padded_w < eff_kw {
                return None;
            }
            let out_h = if ceil_mode {
                (padded_h - eff_kh).div_ceil(sh) + 1
            } else {
                (padded_h - eff_kh) / sh + 1
            };
            let out_w = if ceil_mode {
                (padded_w - eff_kw).div_ceil(sw) + 1
            } else {
                (padded_w - eff_kw) / sw + 1
            };
            Some((pt, pl, pb, pr, out_h, out_w))
        }
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn broadcast_aligned_strides(src_shape: &[usize], out_shape: &[usize]) -> Vec<usize> {
    let out_rank = out_shape.len();
    let src_rank = src_shape.len();
    let src_strides = compute_strides(src_shape);
    let pad = out_rank.saturating_sub(src_rank);
    let mut aligned = vec![0usize; out_rank];
    for i in 0..src_rank {
        if src_shape[i] == 1 {
            aligned[pad + i] = 0;
        } else {
            aligned[pad + i] = src_strides[i];
        }
    }
    aligned
}

#[cfg(not(target_arch = "wasm32"))]
fn compute_2d_groups(num_groups: usize, max_wg_per_dim: u32) -> OnnxResult<(u32, u32)> {
    if num_groups == 0 {
        return Ok((1, 1));
    }
    let max_dim = (max_wg_per_dim.max(1)) as usize;
    if num_groups <= max_dim {
        return Ok((num_groups as u32, 1));
    }
    let gx = max_dim;
    let gy = num_groups.div_ceil(gx);
    if gy > max_dim {
        return Err(OnnxError::Runtime(format!(
            "compute dispatch ({num_groups} workgroups) exceeds 2D device limit ({max_dim}^2)"
        )));
    }
    Ok((gx as u32, gy as u32))
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
fn uniform_binding(buf: &wgpu::Buffer, size: usize) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer: buf,
        offset: 0,
        size: NonZeroU64::new(size as u64),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn create_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry_point: &str,
    entries: &[wgpu::BindGroupLayoutEntry],
) -> PipelinePair {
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
    PipelinePair { bgl, pipeline }
}

#[cfg(not(target_arch = "wasm32"))]
fn create_uniform_ring(device: &wgpu::Device, byte_size: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("zinc-onnx-uniforms"),
        size: (byte_size.max(64)) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;

    if exp == 0xff {
        return if frac == 0 {
            sign | 0x7c00
        } else {
            sign | 0x7e00
        };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7bff; // saturate to max finite f16 (65504.0)
    }
    if unbiased < -24 {
        return sign;
    }
    if unbiased < -14 {
        // Subnormal f16
        let mant = frac | 0x0080_0000;
        let shift = (-14 - unbiased) as u32 + 13;
        let half = 1u32 << (shift - 1);
        let rem = mant & ((1u32 << shift) - 1);
        let mut sub = mant >> shift;
        if rem > half || (rem == half && (sub & 1) != 0) {
            sub += 1;
        }
        return sign | (sub as u16);
    }

    let h_exp = (unbiased + 15) as u32;
    let round_bit = frac & 0x1fff;
    let mut h_frac = frac >> 13;
    if round_bit > 0x1000 || (round_bit == 0x1000 && (h_frac & 1) != 0) {
        h_frac += 1;
        if h_frac == 0x400 {
            let next_exp = h_exp + 1;
            if next_exp >= 31 {
                return sign | 0x7bff;
            }
            return sign | ((next_exp as u16) << 10);
        }
    }
    sign | ((h_exp as u16) << 10) | (h_frac as u16)
}

#[cfg(not(target_arch = "wasm32"))]
fn upload_f16_buffer(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    data: &[f32],
) -> Option<wgpu::Buffer> {
    if data.is_empty() {
        return None;
    }
    let mut halves = Vec::with_capacity(data.len().next_multiple_of(2));
    for &v in data {
        if !v.is_finite() || v.abs() > 65504.0 {
            return None;
        }
        halves.push(f32_to_f16_bits(v));
    }
    if !halves.len().is_multiple_of(2) {
        halves.push(0u16);
    }
    let bytes = bytemuck::cast_slice(&halves);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (bytes.len().max(4)) as u64,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buf, 0, bytes);
    Some(buf)
}

#[cfg(not(target_arch = "wasm32"))]
fn upload_f32_buffer(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    data: &[f32],
) -> wgpu::Buffer {
    let bytes = bytemuck::cast_slice(data);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (bytes.len().max(4)) as u64,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if !bytes.is_empty() {
        queue.write_buffer(&buf, 0, bytes);
    }
    buf
}

#[cfg(not(target_arch = "wasm32"))]
fn record_dispatch(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    bg: &wgpu::BindGroup,
    dyn_offset: u32,
    groups: (u32, u32, u32),
) {
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bg, &[dyn_offset]);
    pass.dispatch_workgroups(groups.0.max(1), groups.1.max(1), groups.2.max(1));
}

/// Minimal safe `block_on` for one-shot `wgpu` adapter/device futures.
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::f32_to_f16_bits;

    #[test]
    fn f32_to_f16_bits_matches_ieee754_reference() {
        assert_eq!(f32_to_f16_bits(0.0), 0x0000);
        assert_eq!(f32_to_f16_bits(-0.0), 0x8000);
        assert_eq!(f32_to_f16_bits(1.0), 0x3c00);
        assert_eq!(f32_to_f16_bits(-2.0), 0xc000);
        assert_eq!(f32_to_f16_bits(65504.0), 0x7bff);
        assert_eq!(f32_to_f16_bits(100_000.0), 0x7bff); // clamped to max finite f16
        assert_eq!(f32_to_f16_bits(-100_000.0), 0xfbff);
        assert_eq!(f32_to_f16_bits(0.5), 0x3800);
        // Subnormal 2^-24 = 5.9604645e-8 -> 0x0001
        assert_eq!(f32_to_f16_bits(5.960_464_5e-8), 0x0001);
        // Round-trip sanity via onnx_proto::f16_to_f32
        for &v in &[-12.25f32, -0.125, 0.0, 0.000_061_035_156, 3.5, 4096.0] {
            let bits = f32_to_f16_bits(v);
            let back = crate::onnx_proto::f16_to_f32(bits);
            assert!((back - v).abs() <= 1e-3, "round-trip failed for {v}: got {back}");
        }
    }

    fn make_simple_linear_graph() -> crate::types::OnnxGraph {
        use std::collections::HashMap;
        use crate::types::{OnnxGraph, OnnxNode, Tensor, ValueInfo};

        let mut initializers = HashMap::new();
        // 4x6 weight matrix
        let w: Vec<f32> = (0..24)
            .map(|i| (((i * 17 + 3) % 19) as f32 - 9.0) * 0.1)
            .collect();
        initializers.insert("W".to_owned(), Tensor::from_f32(vec![4, 6], w).unwrap());

        OnnxGraph {
            name: "test_linear_relu".to_owned(),
            inputs: vec![ValueInfo {
                name: "X".to_owned(),
                dims: vec![Some(1), Some(3), Some(4)],
            }],
            outputs: vec![ValueInfo {
                name: "Y".to_owned(),
                dims: vec![Some(1), Some(3), Some(6)],
            }],
            initializers,
            nodes: vec![
                OnnxNode {
                    name: "mm".to_owned(),
                    op_type: "MatMul".to_owned(),
                    inputs: vec!["X".to_owned(), "W".to_owned()],
                    outputs: vec!["Z".to_owned()],
                    attrs: HashMap::new(),
                },
                OnnxNode {
                    name: "act".to_owned(),
                    op_type: "Relu".to_owned(),
                    inputs: vec!["Z".to_owned()],
                    outputs: vec!["Y".to_owned()],
                    attrs: HashMap::new(),
                },
            ],
        }
    }

    #[test]
    fn gpu_faults_fall_back_to_cpu_cleanly_for_run_and_argmax() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        use crate::types::{ExecutionMode, Tensor};

        let graph = make_simple_linear_graph();
        let mut feeds = HashMap::new();
        let x: Vec<f32> = (0..12).map(|i| (i as f32 + 1.0) * 0.25).collect();
        feeds.insert("X".to_owned(), Tensor::from_f32(vec![1, 3, 4], x).unwrap());

        let mut cpu_ref = super::WgpuOnnxSession::from_graph(graph.clone(), ExecutionMode::CpuOnly)
            .expect("cpu ref session");
        let expected_run = cpu_ref.run(&feeds, None).expect("cpu run");
        let expected_argmax = cpu_ref
            .run_with_argmax_last_axis(&feeds, Some("Y"))
            .expect("cpu argmax");

        let faults = [
            super::TestGpuFault::MidRunError,
            super::TestGpuFault::Timeout(Duration::from_millis(15)),
            super::TestGpuFault::DeviceLost,
        ];

        for fault in faults {
            super::set_test_gpu_fault(None);
            let session = super::WgpuOnnxSession::from_graph(graph.clone(), ExecutionMode::Auto)
                .expect("gpu session");
            if !session.is_gpu() {
                return;
            }
            let locked = Mutex::new(session);

            // 1. Test `run()` fault fallback: same request returns exact CPU output, lock usable.
            super::set_test_gpu_fault(Some(fault));
            let t0 = Instant::now();
            let got = {
                let mut g = locked.lock().expect("lock unpoisoned");
                g.run(&feeds, None).expect("same request succeeds via CPU")
            };
            assert!(t0.elapsed() < Duration::from_secs(5));
            assert_eq!(
                got.get("Y").unwrap().as_f32().unwrap(),
                expected_run.get("Y").unwrap().as_f32().unwrap()
            );

            // Follow-up request stays on CPU.
            let got2 = {
                let mut g = locked.lock().expect("lock usable");
                assert!(!g.is_gpu(), "must stay on CPU after {fault:?}");
                g.run(&feeds, None).expect("second request succeeds")
            };
            assert_eq!(
                got2.get("Y").unwrap().as_f32().unwrap(),
                expected_run.get("Y").unwrap().as_f32().unwrap()
            );

            // 2. Test `run_with_argmax_last_axis()` fault fallback.
            super::set_test_gpu_fault(None);
            let session2 = super::WgpuOnnxSession::from_graph(graph.clone(), ExecutionMode::Auto)
                .expect("gpu session argmax");
            let locked2 = Mutex::new(session2);
            super::set_test_gpu_fault(Some(fault));
            let t1 = Instant::now();
            let got_am = {
                let mut g = locked2.lock().expect("lock unpoisoned");
                g.run_with_argmax_last_axis(&feeds, Some("Y"))
                    .expect("argmax request succeeds via CPU")
            };
            assert!(t1.elapsed() < Duration::from_secs(5));
            assert_eq!(got_am.0, expected_argmax.0);
            assert_eq!(got_am.1, expected_argmax.1);
            assert!(!locked2.lock().expect("lock usable").is_gpu());
        }
    }

    #[test]
    fn gpu_wrong_self_test_disables_gpu_and_stays_on_cpu() {
        use std::collections::HashMap;
        use crate::types::{ExecutionMode, Tensor};

        let graph = make_simple_linear_graph();
        let mut feeds = HashMap::new();
        let x: Vec<f32> = (0..12).map(|i| (i as f32 + 1.0) * 0.25).collect();
        feeds.insert("X".to_owned(), Tensor::from_f32(vec![1, 3, 4], x).unwrap());

        let mut cpu_ref = super::WgpuOnnxSession::from_graph(graph.clone(), ExecutionMode::CpuOnly)
            .expect("cpu ref");
        let expected = cpu_ref.run(&feeds, None).expect("cpu run");

        super::set_test_gpu_fault(None);
        let mut session = super::WgpuOnnxSession::from_graph(graph, ExecutionMode::Auto)
            .expect("gpu session");
        if !session.is_gpu() {
            return;
        }
        super::set_test_gpu_fault(Some(super::TestGpuFault::WrongSelfTest));
        let ok = session.verify_gpu_against_cpu(&feeds);
        super::set_test_gpu_fault(None);
        assert!(!ok, "wrong GPU numbers must fail startup self-test");
        assert!(!session.is_gpu(), "session must disable GPU after failed self-test");

        let got = session.run(&feeds, None).expect("CPU fallback run");
        assert_eq!(
            got.get("Y").unwrap().as_f32().unwrap(),
            expected.get("Y").unwrap().as_f32().unwrap()
        );
    }
}
