//! Pure-Rust, zero-`unsafe` CPU evaluator for ONNX graphs.
//!
//! Serves as both the exact numerical parity oracle and the execution path for
//! shape/integer ops and headless CPU-only runs across `block-seg`, `PP-OCRv6`,
//! and `DocLayout-YOLO`.

use std::borrow::Cow;
use std::collections::HashMap;

#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;

use crate::types::{
    OnnxAttr, OnnxError, OnnxGraph, OnnxNode, OnnxResult, Tensor, TensorData, broadcast_shape,
    compute_strides, numel_checked,
};

#[inline]
fn as_f32_cow(t: &Tensor) -> Cow<'_, [f32]> {
    match &t.data {
        TensorData::F32(v) => Cow::Borrowed(v.as_slice()),
        _ => Cow::Owned(t.to_f32_vec()),
    }
}

/// Run an entire [`OnnxGraph`] on the CPU, returning either the requested outputs
/// or all graph outputs when `wanted_outputs` is `None`.
pub fn run_graph_cpu(
    graph: &OnnxGraph,
    feeds: &HashMap<String, Tensor>,
    wanted_outputs: Option<&[&str]>,
) -> OnnxResult<HashMap<String, Tensor>> {
    let mut values: HashMap<String, Tensor> = HashMap::with_capacity(feeds.len() + 32);
    for (name, tensor) in feeds {
        values.insert(name.clone(), tensor.clone());
    }

    // Track last consumer index for each tensor so dead intermediates can be freed promptly.
    let mut last_use: HashMap<&str, usize> = HashMap::with_capacity(graph.nodes.len() * 2);
    for (idx, node) in graph.nodes.iter().enumerate() {
        for inp in &node.inputs {
            if !inp.is_empty() {
                last_use.insert(inp.as_str(), idx);
            }
        }
    }
    if let Some(wanted) = wanted_outputs {
        for &name in wanted {
            last_use.insert(name, usize::MAX);
        }
    } else {
        for out in &graph.outputs {
            last_use.insert(out.name.as_str(), usize::MAX);
        }
    }

    for (idx, node) in graph.nodes.iter().enumerate() {
        let outputs = {
            let mut input_refs: Vec<Option<&Tensor>> = Vec::with_capacity(node.inputs.len());
            for inp in &node.inputs {
                if inp.is_empty() {
                    input_refs.push(None);
                } else {
                    let tensor = values
                        .get(inp.as_str())
                        .or_else(|| graph.initializers.get(inp.as_str()))
                        .ok_or_else(|| {
                            OnnxError::Runtime(format!(
                                "missing input '{inp}' for node '{}' ({})",
                                node.name, node.op_type
                            ))
                        })?;
                    input_refs.push(Some(tensor));
                }
            }
            eval_node_cpu(node, &input_refs)?
        };
        for (out_name, out_tensor) in node.outputs.iter().zip(outputs) {
            if !out_name.is_empty() {
                values.insert(out_name.clone(), out_tensor);
            }
        }

        // Release inputs whose last consumer was this node.
        for inp in &node.inputs {
            if !inp.is_empty() && last_use.get(inp.as_str()).copied() == Some(idx) {
                values.remove(inp.as_str());
            }
        }
    }

    let mut result = HashMap::new();
    match wanted_outputs {
        Some(wanted) => {
            for &name in wanted {
                let tensor = values
                    .remove(name)
                    .or_else(|| graph.initializers.get(name).cloned())
                    .ok_or_else(|| {
                        OnnxError::Runtime(format!("requested output '{name}' not produced by graph"))
                    })?;
                result.insert(name.to_owned(), tensor);
            }
        }
        None => {
            for out in &graph.outputs {
                if let Some(tensor) = values
                    .remove(&out.name)
                    .or_else(|| graph.initializers.get(&out.name).cloned())
                {
                    result.insert(out.name.clone(), tensor);
                }
            }
        }
    }
    Ok(result)
}

/// Evaluate a single ONNX operator node on the CPU.
pub fn eval_node_cpu(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    match node.op_type.as_str() {
        // Constants & metadata
        "Constant" => op_constant(node),
        "Identity" => Ok(vec![req_input(node, inputs, 0)?.clone()]),
        "Dropout" => op_dropout(node, inputs),
        "Shape" => op_shape(node, inputs),
        "ConstantOfShape" => op_constant_of_shape(node, inputs),
        "Range" => op_range(node, inputs),

        // Shape manipulation
        "Reshape" => op_reshape(node, inputs),
        "Squeeze" => op_squeeze(node, inputs),
        "Unsqueeze" => op_unsqueeze(node, inputs),
        "Flatten" => op_flatten(node, inputs),
        "Transpose" => op_transpose(node, inputs),
        "Concat" => op_concat(node, inputs),
        "Slice" => op_slice(node, inputs),
        "Split" => op_split(node, inputs),
        "Expand" => op_expand(node, inputs),
        "Tile" => op_tile(node, inputs),

        // Indexing & selection
        "Gather" => op_gather(node, inputs),
        "GatherElements" => op_gather_elements(node, inputs),
        "Where" => op_where(node, inputs),
        "TopK" => op_topk(node, inputs),

        // Type / logic / comparison
        "Cast" => op_cast(node, inputs),
        "Not" => op_not(node, inputs),
        "And" => op_bool_binary(node, inputs, |a, b| a && b),
        "Or" => op_bool_binary(node, inputs, |a, b| a || b),
        "Less" => op_compare(node, inputs, CmpOp::Less),
        "Greater" => op_compare(node, inputs, CmpOp::Greater),
        "LessOrEqual" => op_compare(node, inputs, CmpOp::LessOrEqual),
        "GreaterOrEqual" => op_compare(node, inputs, CmpOp::GreaterOrEqual),
        "Equal" => op_compare(node, inputs, CmpOp::Equal),
        "Mod" => op_mod(node, inputs),

        // Elementwise unary
        "Relu" => op_unary_f32(node, inputs, |x| x.max(0.0)),
        "LeakyRelu" => {
            let alpha = node.attr_float("alpha", 0.01);
            op_unary_f32(node, inputs, |x| if x >= 0.0 { x } else { alpha * x })
        }
        "Sigmoid" => op_unary_f32(node, inputs, sigmoid_f32),
        "HardSigmoid" => {
            let alpha = node.attr_float("alpha", 0.2);
            let beta = node.attr_float("beta", 0.5);
            op_unary_f32(node, inputs, |x| (alpha * x + beta).clamp(0.0, 1.0))
        }
        "HardSwish" => op_unary_f32(node, inputs, |x| x * (x / 6.0 + 0.5).clamp(0.0, 1.0)),
        "Erf" => op_unary_f32(node, inputs, erf_f32),
        "Sqrt" => op_unary_f32(node, inputs, f32::sqrt),
        "Abs" => op_abs(node, inputs),
        "Neg" => op_neg(node, inputs),
        "Log" => op_unary_f32(node, inputs, f32::ln),
        "Exp" => op_unary_f32(node, inputs, f32::exp),
        "Tanh" => op_unary_f32(node, inputs, f32::tanh),
        "Floor" => op_unary_f32(node, inputs, f32::floor),
        "Ceil" => op_unary_f32(node, inputs, f32::ceil),
        "Round" => op_unary_f32(node, inputs, f32::round_ties_even),
        "Sin" => op_unary_f32(node, inputs, f32::sin),
        "Cos" => op_unary_f32(node, inputs, f32::cos),
        "Clip" => op_clip(node, inputs),

        // Elementwise binary
        "Add" => op_binary(node, inputs, BinOp::Add),
        "Sub" => op_binary(node, inputs, BinOp::Sub),
        "Mul" => op_binary(node, inputs, BinOp::Mul),
        "Div" => op_binary(node, inputs, BinOp::Div),
        "Pow" => op_binary(node, inputs, BinOp::Pow),
        "Min" => op_variadic_minmax(node, inputs, true),
        "Max" => op_variadic_minmax(node, inputs, false),

        // Reductions
        "ReduceMean" => op_reduce(node, inputs, ReduceOp::Mean),
        "ReduceSum" => op_reduce(node, inputs, ReduceOp::Sum),
        "ReduceMax" => op_reduce(node, inputs, ReduceOp::Max),

        // Norms & activations
        "Softmax" => op_softmax(node, inputs),
        "BatchNormalization" => op_batch_norm(node, inputs),
        "LayerNormalization" => op_layer_norm(node, inputs),

        // Linear & Conv
        "MatMul" => op_matmul(node, inputs),
        "Gemm" => op_gemm(node, inputs),
        "Conv" => op_conv(node, inputs),
        "ConvTranspose" => op_conv_transpose(node, inputs),

        // Spatial
        "MaxPool" => op_pool(node, inputs, PoolOp::Max),
        "AveragePool" => op_pool(node, inputs, PoolOp::Average),
        "GlobalAveragePool" => op_global_avg_pool(node, inputs),
        "Resize" => op_resize(node, inputs),

        other => Err(OnnxError::UnsupportedOp {
            op: other.to_owned(),
            detail: format!("node '{}' is not implemented in CPU evaluator", node.name),
        }),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn req_input<'a>(
    node: &OnnxNode,
    inputs: &[Option<&'a Tensor>],
    idx: usize,
) -> OnnxResult<&'a Tensor> {
    inputs.get(idx).copied().flatten().ok_or_else(|| {
        OnnxError::InvalidInput(format!(
            "op '{}' (node '{}') missing required input {idx}",
            node.op_type, node.name
        ))
    })
}

fn opt_input<'a>(inputs: &[Option<&'a Tensor>], idx: usize) -> Option<&'a Tensor> {
    inputs.get(idx).copied().flatten()
}

fn normalize_axis(axis: i64, rank: usize, op: &str) -> OnnxResult<usize> {
    let r = rank as i64;
    let a = if axis < 0 { axis + r } else { axis };
    if a < 0 || a >= r {
        return Err(OnnxError::InvalidInput(format!(
            "op '{op}': axis {axis} out of range for rank {rank}"
        )));
    }
    Ok(a as usize)
}

fn normalize_axis_inclusive(axis: i64, rank: usize, op: &str) -> OnnxResult<usize> {
    let r = rank as i64;
    let a = if axis < 0 { axis + r } else { axis };
    if a < 0 || a > r {
        return Err(OnnxError::InvalidInput(format!(
            "op '{op}': axis {axis} out of range for rank {rank}"
        )));
    }
    Ok(a as usize)
}

fn broadcast_strides(src_shape: &[usize], out_shape: &[usize]) -> Vec<usize> {
    let rank = out_shape.len();
    let offset = rank.saturating_sub(src_shape.len());
    let src_strides = compute_strides(src_shape);
    let mut bstrides = vec![0usize; rank];
    for i in 0..src_shape.len() {
        bstrides[offset + i] = if src_shape[i] == 1 { 0 } else { src_strides[i] };
    }
    bstrides
}

#[inline]
fn sigmoid_f32(x: f32) -> f32 {
    if x >= 0.0 {
        1.0 / (1.0 + (-x).exp())
    } else {
        let e = x.exp();
        e / (1.0 + e)
    }
}

/// Abramowitz & Stegun 7.1.26 approximation evaluated in `f64` for full `f32` precision.
#[inline]
fn erf_f32(x: f32) -> f32 {
    let x64 = f64::from(x);
    let sign = if x64 < 0.0 { -1.0 } else { 1.0 };
    let ax = x64.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let y = 1.0 - poly * (-ax * ax).exp();
    (sign * y) as f32
}

/// Iterate flat output index over N-D shape, computing broadcasted source offset for two inputs.
fn for_each_broadcast2(
    out_shape: &[usize],
    a_bstrides: &[usize],
    b_bstrides: &[usize],
    mut f: impl FnMut(usize, usize, usize),
) {
    let total: usize = out_shape.iter().product();
    if total == 0 {
        return;
    }
    let rank = out_shape.len();
    if rank == 0 {
        f(0, 0, 0);
        return;
    }
    let mut coords = vec![0usize; rank];
    let mut a_off = 0usize;
    let mut b_off = 0usize;
    for out_idx in 0..total {
        f(out_idx, a_off, b_off);
        for d in (0..rank).rev() {
            coords[d] += 1;
            a_off += a_bstrides[d];
            b_off += b_bstrides[d];
            if coords[d] < out_shape[d] {
                break;
            }
            a_off -= coords[d] * a_bstrides[d];
            b_off -= coords[d] * b_bstrides[d];
            coords[d] = 0;
        }
    }
}

fn broadcast_copy<T: Copy>(src: &[T], src_shape: &[usize], out_shape: &[usize]) -> Vec<T> {
    let total: usize = out_shape.iter().product();
    if total == 0 {
        return Vec::new();
    }
    if src_shape == out_shape {
        return src.to_vec();
    }
    if src.len() == 1 {
        return vec![src[0]; total];
    }
    let bstrides = broadcast_strides(src_shape, out_shape);
    let rank = out_shape.len();
    let mut out = Vec::with_capacity(total);
    let mut coords = vec![0usize; rank];
    let mut src_off = 0usize;
    for _ in 0..total {
        out.push(src[src_off]);
        for d in (0..rank).rev() {
            coords[d] += 1;
            src_off += bstrides[d];
            if coords[d] < out_shape[d] {
                break;
            }
            src_off -= coords[d] * bstrides[d];
            coords[d] = 0;
        }
    }
    out
}

fn broadcast_tensor(t: &Tensor, out_shape: &[usize]) -> OnnxResult<Tensor> {
    match &t.data {
        TensorData::F32(v) => Tensor::from_f32(
            out_shape.to_vec(),
            broadcast_copy(v, &t.shape, out_shape),
        ),
        TensorData::I64(v) => Tensor::from_i64(
            out_shape.to_vec(),
            broadcast_copy(v, &t.shape, out_shape),
        ),
        TensorData::I32(v) => Tensor::from_i32(
            out_shape.to_vec(),
            broadcast_copy(v, &t.shape, out_shape),
        ),
        TensorData::Bool(v) => Tensor::from_bool(
            out_shape.to_vec(),
            broadcast_copy(v, &t.shape, out_shape),
        ),
        TensorData::U8(v) => Tensor::from_u8(
            out_shape.to_vec(),
            broadcast_copy(v, &t.shape, out_shape),
        ),
    }
}

// ---------------------------------------------------------------------------
// Constants & metadata
// ---------------------------------------------------------------------------

fn op_constant(node: &OnnxNode) -> OnnxResult<Vec<Tensor>> {
    if let Some(t) = node.attr_tensor("value") {
        return Ok(vec![t.clone()]);
    }
    if let Some(OnnxAttr::Float(v)) = node.attrs.get("value_float") {
        return Ok(vec![Tensor::from_f32(Vec::new(), vec![*v])?]);
    }
    if let Some(OnnxAttr::Int(v)) = node.attrs.get("value_int") {
        return Ok(vec![Tensor::from_i64(Vec::new(), vec![*v])?]);
    }
    if let Some(v) = node.attr_floats("value_floats") {
        return Ok(vec![Tensor::from_f32(vec![v.len()], v.to_vec())?]);
    }
    if let Some(v) = node.attr_ints("value_ints") {
        return Ok(vec![Tensor::from_i64(vec![v.len()], v.to_vec())?]);
    }
    Err(OnnxError::UnsupportedOp {
        op: "Constant".to_owned(),
        detail: format!("node '{}' has no supported value attribute", node.name),
    })
}

fn op_dropout(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    if node.outputs.len() > 1 {
        let mask = Tensor::from_bool(x.shape.clone(), vec![true; x.len()])?;
        Ok(vec![x.clone(), mask])
    } else {
        Ok(vec![x.clone()])
    }
}

fn op_shape(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let rank = x.shape.len() as i64;
    let mut start = node.attr_int("start", 0);
    let mut end = node.attr_int("end", rank);
    if start < 0 {
        start += rank;
    }
    if end < 0 {
        end += rank;
    }
    let start = start.clamp(0, rank) as usize;
    let end = end.clamp(0, rank) as usize;
    let dims: Vec<i64> = if start <= end {
        x.shape[start..end].iter().map(|&d| d as i64).collect()
    } else {
        Vec::new()
    };
    Ok(vec![Tensor::from_i64(vec![dims.len()], dims)?])
}

fn op_constant_of_shape(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let shape_t = req_input(node, inputs, 0)?;
    let shape_i64 = shape_t.to_i64_vec();
    let shape: Vec<usize> = shape_i64
        .iter()
        .map(|&d| {
            usize::try_from(d).map_err(|_| {
                OnnxError::InvalidInput(format!("ConstantOfShape: negative dim {d}"))
            })
        })
        .collect::<OnnxResult<_>>()?;
    let n = numel_checked(&shape)?;

    let out = match node.attr_tensor("value") {
        Some(v) => match &v.data {
            TensorData::F32(d) => Tensor::from_f32(shape, vec![d.first().copied().unwrap_or(0.0); n])?,
            TensorData::I64(d) => Tensor::from_i64(shape, vec![d.first().copied().unwrap_or(0); n])?,
            TensorData::I32(d) => Tensor::from_i32(shape, vec![d.first().copied().unwrap_or(0); n])?,
            TensorData::Bool(d) => {
                Tensor::from_bool(shape, vec![d.first().copied().unwrap_or(false); n])?
            }
            TensorData::U8(d) => Tensor::from_u8(shape, vec![d.first().copied().unwrap_or(0); n])?,
        },
        None => Tensor::from_f32(shape, vec![0.0f32; n])?,
    };
    Ok(vec![out])
}

fn op_range(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let start_t = req_input(node, inputs, 0)?;
    let limit_t = req_input(node, inputs, 1)?;
    let delta_t = req_input(node, inputs, 2)?;

    match &start_t.data {
        TensorData::I64(sv) => {
            let start = *sv.first().ok_or_else(|| OnnxError::InvalidInput("Range empty start".into()))?;
            let limit = *limit_t
                .to_i64_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty limit".into()))?;
            let delta = *delta_t
                .to_i64_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty delta".into()))?;
            if delta == 0 {
                return Err(OnnxError::InvalidInput("Range delta must be non-zero".into()));
            }
            let n = (((limit - start) as f64) / (delta as f64)).ceil().max(0.0) as usize;
            let data: Vec<i64> = (0..n).map(|i| start + (i as i64) * delta).collect();
            Ok(vec![Tensor::from_i64(vec![n], data)?])
        }
        TensorData::I32(sv) => {
            let start = *sv.first().ok_or_else(|| OnnxError::InvalidInput("Range empty start".into()))?;
            let limit = *limit_t
                .to_i64_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty limit".into()))? as i32;
            let delta = *delta_t
                .to_i64_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty delta".into()))? as i32;
            if delta == 0 {
                return Err(OnnxError::InvalidInput("Range delta must be non-zero".into()));
            }
            let n = (((limit - start) as f64) / (delta as f64)).ceil().max(0.0) as usize;
            let data: Vec<i32> = (0..n).map(|i| start + (i as i32) * delta).collect();
            Ok(vec![Tensor::from_i32(vec![n], data)?])
        }
        _ => {
            let start = *start_t
                .to_f32_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty start".into()))?;
            let limit = *limit_t
                .to_f32_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty limit".into()))?;
            let delta = *delta_t
                .to_f32_vec()
                .first()
                .ok_or_else(|| OnnxError::InvalidInput("Range empty delta".into()))?;
            if delta == 0.0 {
                return Err(OnnxError::InvalidInput("Range delta must be non-zero".into()));
            }
            let n = ((f64::from(limit) - f64::from(start)) / f64::from(delta))
                .ceil()
                .max(0.0) as usize;
            let data: Vec<f32> = (0..n).map(|i| start + (i as f32) * delta).collect();
            Ok(vec![Tensor::from_f32(vec![n], data)?])
        }
    }
}

// ---------------------------------------------------------------------------
// Shape manipulation
// ---------------------------------------------------------------------------

fn op_reshape(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let shape_t = req_input(node, inputs, 1)?;
    let allowzero = node.attr_int("allowzero", 0) != 0;
    let raw_dims = shape_t.to_i64_vec();

    let total = data.len();
    let mut out_shape = Vec::with_capacity(raw_dims.len());
    let mut infer_idx: Option<usize> = None;
    let mut known_prod: usize = 1;

    for (i, &d) in raw_dims.iter().enumerate() {
        if d == -1 {
            if infer_idx.is_some() {
                return Err(OnnxError::InvalidInput(
                    "Reshape: multiple -1 dimensions".to_owned(),
                ));
            }
            infer_idx = Some(i);
            out_shape.push(1);
        } else if d == 0 && !allowzero {
            let copied = *data.shape.get(i).ok_or_else(|| {
                OnnxError::InvalidInput(format!(
                    "Reshape: dim 0 at index {i} exceeds input rank {}",
                    data.shape.len()
                ))
            })?;
            known_prod = known_prod
                .checked_mul(copied)
                .ok_or_else(|| OnnxError::InvalidInput("Reshape shape overflow".into()))?;
            out_shape.push(copied);
        } else {
            let dim = usize::try_from(d).map_err(|_| {
                OnnxError::InvalidInput(format!("Reshape: invalid target dim {d}"))
            })?;
            known_prod = known_prod
                .checked_mul(dim)
                .ok_or_else(|| OnnxError::InvalidInput("Reshape shape overflow".into()))?;
            out_shape.push(dim);
        }
    }

    if let Some(idx) = infer_idx {
        if known_prod == 0 {
            if total != 0 {
                return Err(OnnxError::InvalidInput(format!(
                    "Reshape: cannot infer -1 with zero product for total {total}"
                )));
            }
            out_shape[idx] = 0;
        } else if !total.is_multiple_of(known_prod) {
            return Err(OnnxError::InvalidInput(format!(
                "Reshape: total {total} not divisible by known product {known_prod}"
            )));
        } else {
            out_shape[idx] = total / known_prod;
        }
    }

    let expected = numel_checked(&out_shape)?;
    if expected != total {
        return Err(OnnxError::InvalidInput(format!(
            "Reshape: input len {total} != target shape {out_shape:?} ({expected})"
        )));
    }

    Ok(vec![Tensor {
        shape: out_shape,
        data: data.data.clone(),
    }])
}

fn op_squeeze(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let rank = data.shape.len();
    let axes_opt: Option<Vec<i64>> = if let Some(ax_t) = opt_input(inputs, 1) {
        Some(ax_t.to_i64_vec())
    } else {
        node.attr_ints("axes").map(<[i64]>::to_vec)
    };

    let mut remove = vec![false; rank];
    match axes_opt {
        Some(axes) => {
            for ax in axes {
                let a = normalize_axis(ax, rank, "Squeeze")?;
                if data.shape[a] != 1 {
                    return Err(OnnxError::InvalidInput(format!(
                        "Squeeze: axis {a} has size {}, expected 1",
                        data.shape[a]
                    )));
                }
                remove[a] = true;
            }
        }
        None => {
            for (i, &d) in data.shape.iter().enumerate() {
                if d == 1 {
                    remove[i] = true;
                }
            }
        }
    }

    let new_shape: Vec<usize> = data
        .shape
        .iter()
        .enumerate()
        .filter_map(|(i, &d)| if remove[i] { None } else { Some(d) })
        .collect();
    Ok(vec![Tensor {
        shape: new_shape,
        data: data.data.clone(),
    }])
}

fn op_unsqueeze(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let axes_raw: Vec<i64> = if let Some(ax_t) = opt_input(inputs, 1) {
        ax_t.to_i64_vec()
    } else if let Some(axes) = node.attr_ints("axes") {
        axes.to_vec()
    } else {
        return Err(OnnxError::InvalidInput(
            "Unsqueeze: missing axes input or attribute".to_owned(),
        ));
    };

    let out_rank = data.shape.len() + axes_raw.len();
    let mut is_one = vec![false; out_rank];
    for ax in axes_raw {
        let a = normalize_axis(ax, out_rank, "Unsqueeze")?;
        if is_one[a] {
            return Err(OnnxError::InvalidInput(format!(
                "Unsqueeze: duplicate axis {a}"
            )));
        }
        is_one[a] = true;
    }

    let mut new_shape = Vec::with_capacity(out_rank);
    let mut src_i = 0usize;
    for &one in &is_one {
        if one {
            new_shape.push(1);
        } else {
            new_shape.push(data.shape[src_i]);
            src_i += 1;
        }
    }

    Ok(vec![Tensor {
        shape: new_shape,
        data: data.data.clone(),
    }])
}

fn op_flatten(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let axis = normalize_axis_inclusive(node.attr_int("axis", 1), data.shape.len(), "Flatten")?;
    let d0: usize = data.shape[..axis].iter().product();
    let d1: usize = data.shape[axis..].iter().product();
    Ok(vec![Tensor {
        shape: vec![d0, d1],
        data: data.data.clone(),
    }])
}

fn transpose_slice<T: Copy>(src: &[T], src_shape: &[usize], perm: &[usize]) -> (Vec<usize>, Vec<T>) {
    let rank = src_shape.len();
    let out_shape: Vec<usize> = perm.iter().map(|&p| src_shape[p]).collect();
    let total: usize = out_shape.iter().product();
    if total == 0 {
        return (out_shape, Vec::new());
    }
    if perm.iter().enumerate().all(|(i, &p)| i == p) {
        return (out_shape, src.to_vec());
    }
    let src_strides = compute_strides(src_shape);
    let perm_strides: Vec<usize> = perm.iter().map(|&p| src_strides[p]).collect();
    let mut out = Vec::with_capacity(total);
    let mut coords = vec![0usize; rank];
    let mut src_off = 0usize;
    for _ in 0..total {
        out.push(src[src_off]);
        for d in (0..rank).rev() {
            coords[d] += 1;
            src_off += perm_strides[d];
            if coords[d] < out_shape[d] {
                break;
            }
            src_off -= coords[d] * perm_strides[d];
            coords[d] = 0;
        }
    }
    (out_shape, out)
}

fn op_transpose(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let rank = data.shape.len();
    let perm: Vec<usize> = match node.attr_ints("perm") {
        Some(p) => {
            if p.len() != rank {
                return Err(OnnxError::InvalidInput(format!(
                    "Transpose: perm len {} != rank {rank}",
                    p.len()
                )));
            }
            let mut seen = vec![false; rank];
            let mut out = Vec::with_capacity(rank);
            for &v in p {
                let u = usize::try_from(v).map_err(|_| {
                    OnnxError::InvalidInput(format!("Transpose: negative perm {v}"))
                })?;
                if u >= rank || seen[u] {
                    return Err(OnnxError::InvalidInput(format!(
                        "Transpose: invalid perm {p:?} for rank {rank}"
                    )));
                }
                seen[u] = true;
                out.push(u);
            }
            out
        }
        None => (0..rank).rev().collect(),
    };

    let out = match &data.data {
        TensorData::F32(v) => {
            let (s, d) = transpose_slice(v, &data.shape, &perm);
            Tensor::from_f32(s, d)?
        }
        TensorData::I64(v) => {
            let (s, d) = transpose_slice(v, &data.shape, &perm);
            Tensor::from_i64(s, d)?
        }
        TensorData::I32(v) => {
            let (s, d) = transpose_slice(v, &data.shape, &perm);
            Tensor::from_i32(s, d)?
        }
        TensorData::Bool(v) => {
            let (s, d) = transpose_slice(v, &data.shape, &perm);
            Tensor::from_bool(s, d)?
        }
        TensorData::U8(v) => {
            let (s, d) = transpose_slice(v, &data.shape, &perm);
            Tensor::from_u8(s, d)?
        }
    };
    Ok(vec![out])
}

fn concat_slices<T: Copy>(
    tensors: &[&Tensor],
    extract: impl Fn(&Tensor) -> Option<&[T]>,
    axis: usize,
) -> OnnxResult<(Vec<usize>, Vec<T>)> {
    let first_shape = &tensors[0].shape;
    let rank = first_shape.len();
    let mut out_shape = first_shape.clone();
    out_shape[axis] = 0;

    let mut slices = Vec::with_capacity(tensors.len());
    for t in tensors {
        if t.shape.len() != rank {
            return Err(OnnxError::InvalidInput(format!(
                "Concat: rank mismatch {} vs {rank}",
                t.shape.len()
            )));
        }
        for d in 0..rank {
            if d != axis && t.shape[d] != first_shape[d] {
                return Err(OnnxError::InvalidInput(format!(
                    "Concat: dim {d} mismatch {} vs {}",
                    t.shape[d], first_shape[d]
                )));
            }
        }
        out_shape[axis] += t.shape[axis];
        let s = extract(t).ok_or_else(|| {
            OnnxError::InvalidInput("Concat: mixed tensor dtypes".to_owned())
        })?;
        slices.push((s, t.shape[axis]));
    }

    let outer: usize = out_shape[..axis].iter().product();
    let inner: usize = out_shape[axis + 1..].iter().product();
    let total = numel_checked(&out_shape)?;
    let mut out = Vec::with_capacity(total);

    for o in 0..outer {
        for &(slice, axis_len) in &slices {
            let chunk = axis_len * inner;
            if chunk > 0 {
                let start = o * chunk;
                out.extend_from_slice(&slice[start..start + chunk]);
            }
        }
    }
    Ok((out_shape, out))
}

fn op_concat(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let tensors: Vec<&Tensor> = inputs.iter().copied().flatten().collect();
    if tensors.is_empty() {
        return Err(OnnxError::InvalidInput("Concat: no inputs".to_owned()));
    }
    let axis = normalize_axis(node.attr_int("axis", 0), tensors[0].shape.len(), "Concat")?;

    let out = match &tensors[0].data {
        TensorData::F32(_) => {
            let (s, d) = concat_slices(
                &tensors,
                |t| match &t.data {
                    TensorData::F32(v) => Some(v.as_slice()),
                    _ => None,
                },
                axis,
            )?;
            Tensor::from_f32(s, d)?
        }
        TensorData::I64(_) => {
            let (s, d) = concat_slices(
                &tensors,
                |t| match &t.data {
                    TensorData::I64(v) => Some(v.as_slice()),
                    _ => None,
                },
                axis,
            )?;
            Tensor::from_i64(s, d)?
        }
        TensorData::I32(_) => {
            let (s, d) = concat_slices(
                &tensors,
                |t| match &t.data {
                    TensorData::I32(v) => Some(v.as_slice()),
                    _ => None,
                },
                axis,
            )?;
            Tensor::from_i32(s, d)?
        }
        TensorData::Bool(_) => {
            let (s, d) = concat_slices(
                &tensors,
                |t| match &t.data {
                    TensorData::Bool(v) => Some(v.as_slice()),
                    _ => None,
                },
                axis,
            )?;
            Tensor::from_bool(s, d)?
        }
        TensorData::U8(_) => {
            let (s, d) = concat_slices(
                &tensors,
                |t| match &t.data {
                    TensorData::U8(v) => Some(v.as_slice()),
                    _ => None,
                },
                axis,
            )?;
            Tensor::from_u8(s, d)?
        }
    };
    Ok(vec![out])
}

#[derive(Clone, Copy)]
struct SliceAxisSpec {
    start: i64,
    step: i64,
    len: usize,
}

fn slice_data<T: Copy>(src: &[T], src_shape: &[usize], specs: &[SliceAxisSpec]) -> (Vec<usize>, Vec<T>) {
    let rank = src_shape.len();
    let out_shape: Vec<usize> = specs.iter().map(|s| s.len).collect();
    let total: usize = out_shape.iter().product();
    if total == 0 {
        return (out_shape, Vec::new());
    }
    let src_strides = compute_strides(src_shape);
    let mut out = Vec::with_capacity(total);
    let mut coords = vec![0usize; rank];

    for _ in 0..total {
        let mut src_idx = 0usize;
        for d in 0..rank {
            let c = specs[d].start + (coords[d] as i64) * specs[d].step;
            src_idx += (c as usize) * src_strides[d];
        }
        out.push(src[src_idx]);

        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }
    (out_shape, out)
}

fn op_slice(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let rank = data.shape.len();

    let (starts, ends, axes, steps) = if let (Some(st), Some(en)) = (opt_input(inputs, 1), opt_input(inputs, 2)) {
        let starts = st.to_i64_vec();
        let ends = en.to_i64_vec();
        let axes = match opt_input(inputs, 3) {
            Some(a) => a.to_i64_vec(),
            None => (0..starts.len() as i64).collect(),
        };
        let steps = match opt_input(inputs, 4) {
            Some(s) => s.to_i64_vec(),
            None => vec![1i64; starts.len()],
        };
        (starts, ends, axes, steps)
    } else {
        // Legacy opset <= 9 attributes
        let starts = node
            .attr_ints("starts")
            .ok_or_else(|| OnnxError::InvalidInput("Slice: missing starts".to_owned()))?
            .to_vec();
        let ends = node
            .attr_ints("ends")
            .ok_or_else(|| OnnxError::InvalidInput("Slice: missing ends".to_owned()))?
            .to_vec();
        let axes = match node.attr_ints("axes") {
            Some(a) => a.to_vec(),
            None => (0..starts.len() as i64).collect(),
        };
        let steps = vec![1i64; starts.len()];
        (starts, ends, axes, steps)
    };

    if starts.len() != ends.len() || starts.len() != axes.len() || starts.len() != steps.len() {
        return Err(OnnxError::InvalidInput(
            "Slice: starts/ends/axes/steps length mismatch".to_owned(),
        ));
    }

    let mut specs: Vec<SliceAxisSpec> = data
        .shape
        .iter()
        .map(|&d| SliceAxisSpec {
            start: 0,
            step: 1,
            len: d,
        })
        .collect();

    for i in 0..starts.len() {
        let ax = normalize_axis(axes[i], rank, "Slice")?;
        let d = data.shape[ax] as i64;
        let step = steps[i];
        if step == 0 {
            return Err(OnnxError::InvalidInput("Slice: step cannot be 0".to_owned()));
        }
        let mut s = starts[i];
        let mut e = ends[i];
        if s < 0 {
            s = s.saturating_add(d);
        }
        if e < 0 {
            e = e.saturating_add(d);
        }
        let (clamped_s, len) = if d == 0 {
            (0, 0)
        } else if step > 0 {
            let cs = s.clamp(0, d);
            let ce = e.clamp(0, d);
            let len = if ce > cs {
                ((ce - cs - 1) as u64 / (step as u64) + 1) as usize
            } else {
                0
            };
            (cs, len)
        } else {
            let cs = s.clamp(-1, d - 1);
            let ce = e.clamp(-1, d - 1);
            let len = if cs > ce {
                ((cs - ce - 1) as u64 / step.unsigned_abs() + 1) as usize
            } else {
                0
            };
            (cs, len)
        };
        specs[ax] = SliceAxisSpec {
            start: clamped_s,
            step,
            len,
        };
    }

    let out = match &data.data {
        TensorData::F32(v) => {
            let (s, d) = slice_data(v, &data.shape, &specs);
            Tensor::from_f32(s, d)?
        }
        TensorData::I64(v) => {
            let (s, d) = slice_data(v, &data.shape, &specs);
            Tensor::from_i64(s, d)?
        }
        TensorData::I32(v) => {
            let (s, d) = slice_data(v, &data.shape, &specs);
            Tensor::from_i32(s, d)?
        }
        TensorData::Bool(v) => {
            let (s, d) = slice_data(v, &data.shape, &specs);
            Tensor::from_bool(s, d)?
        }
        TensorData::U8(v) => {
            let (s, d) = slice_data(v, &data.shape, &specs);
            Tensor::from_u8(s, d)?
        }
    };
    Ok(vec![out])
}

fn split_slice<T: Copy>(
    src: &[T],
    shape: &[usize],
    axis: usize,
    sizes: &[usize],
) -> Vec<(Vec<usize>, Vec<T>)> {
    let outer: usize = shape[..axis].iter().product();
    let inner: usize = shape[axis + 1..].iter().product();
    let axis_total = shape[axis];

    let mut results = Vec::with_capacity(sizes.len());
    let mut offset = 0usize;
    for &sz in sizes {
        let mut out_shape = shape.to_vec();
        out_shape[axis] = sz;
        let mut out = Vec::with_capacity(outer * sz * inner);
        let chunk = sz * inner;
        if chunk > 0 {
            for o in 0..outer {
                let start = (o * axis_total + offset) * inner;
                out.extend_from_slice(&src[start..start + chunk]);
            }
        }
        offset += sz;
        results.push((out_shape, out));
    }
    results
}

fn op_split(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let axis = normalize_axis(node.attr_int("axis", 0), data.shape.len(), "Split")?;
    let dim = data.shape[axis];

    let sizes: Vec<usize> = if let Some(split_t) = opt_input(inputs, 1) {
        split_t
            .to_i64_vec()
            .into_iter()
            .map(|v| {
                usize::try_from(v)
                    .map_err(|_| OnnxError::InvalidInput(format!("Split: negative size {v}")))
            })
            .collect::<OnnxResult<_>>()?
    } else if let Some(attr_split) = node.attr_ints("split") {
        attr_split
            .iter()
            .map(|&v| {
                usize::try_from(v)
                    .map_err(|_| OnnxError::InvalidInput(format!("Split: negative size {v}")))
            })
            .collect::<OnnxResult<_>>()?
    } else {
        let num_outputs = usize::try_from(node.attr_int("num_outputs", node.outputs.len() as i64))
            .unwrap_or(node.outputs.len());
        if num_outputs == 0 {
            return Err(OnnxError::InvalidInput("Split: num_outputs is 0".to_owned()));
        }
        let chunk = dim.div_ceil(num_outputs);
        let mut rem = dim;
        let mut v = Vec::with_capacity(num_outputs);
        for _ in 0..num_outputs {
            let take = chunk.min(rem);
            v.push(take);
            rem -= take;
        }
        v
    };

    let sum: usize = sizes.iter().sum();
    if sum != dim {
        return Err(OnnxError::InvalidInput(format!(
            "Split: split sizes {sizes:?} sum to {sum} != axis dim {dim}"
        )));
    }

    let outs = match &data.data {
        TensorData::F32(v) => split_slice(v, &data.shape, axis, &sizes)
            .into_iter()
            .map(|(s, d)| Tensor::from_f32(s, d))
            .collect::<OnnxResult<_>>()?,
        TensorData::I64(v) => split_slice(v, &data.shape, axis, &sizes)
            .into_iter()
            .map(|(s, d)| Tensor::from_i64(s, d))
            .collect::<OnnxResult<_>>()?,
        TensorData::I32(v) => split_slice(v, &data.shape, axis, &sizes)
            .into_iter()
            .map(|(s, d)| Tensor::from_i32(s, d))
            .collect::<OnnxResult<_>>()?,
        TensorData::Bool(v) => split_slice(v, &data.shape, axis, &sizes)
            .into_iter()
            .map(|(s, d)| Tensor::from_bool(s, d))
            .collect::<OnnxResult<_>>()?,
        TensorData::U8(v) => split_slice(v, &data.shape, axis, &sizes)
            .into_iter()
            .map(|(s, d)| Tensor::from_u8(s, d))
            .collect::<OnnxResult<_>>()?,
    };
    Ok(outs)
}

fn op_expand(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let shape_t = req_input(node, inputs, 1)?;
    let target: Vec<usize> = shape_t
        .to_i64_vec()
        .into_iter()
        .map(|d| {
            usize::try_from(d)
                .map_err(|_| OnnxError::InvalidInput(format!("Expand: negative dim {d}")))
        })
        .collect::<OnnxResult<_>>()?;
    let out_shape = broadcast_shape(&data.shape, &target)?;
    Ok(vec![broadcast_tensor(data, &out_shape)?])
}

fn tile_slice<T: Copy>(src: &[T], src_shape: &[usize], repeats: &[usize]) -> (Vec<usize>, Vec<T>) {
    let rank = src_shape.len();
    let out_shape: Vec<usize> = src_shape
        .iter()
        .zip(repeats.iter())
        .map(|(&d, &r)| d * r)
        .collect();
    let total: usize = out_shape.iter().product();
    if total == 0 {
        return (out_shape, Vec::new());
    }
    let src_strides = compute_strides(src_shape);
    let mut out = Vec::with_capacity(total);
    let mut coords = vec![0usize; rank];
    for _ in 0..total {
        let mut src_idx = 0usize;
        for d in 0..rank {
            src_idx += (coords[d] % src_shape[d]) * src_strides[d];
        }
        out.push(src[src_idx]);
        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < out_shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }
    (out_shape, out)
}

fn op_tile(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let rep_t = req_input(node, inputs, 1)?;
    let repeats: Vec<usize> = rep_t
        .to_i64_vec()
        .into_iter()
        .map(|r| {
            usize::try_from(r)
                .map_err(|_| OnnxError::InvalidInput(format!("Tile: negative repeat {r}")))
        })
        .collect::<OnnxResult<_>>()?;
    if repeats.len() != data.shape.len() {
        return Err(OnnxError::InvalidInput(format!(
            "Tile: repeats len {} != rank {}",
            repeats.len(),
            data.shape.len()
        )));
    }
    let out = match &data.data {
        TensorData::F32(v) => {
            let (s, d) = tile_slice(v, &data.shape, &repeats);
            Tensor::from_f32(s, d)?
        }
        TensorData::I64(v) => {
            let (s, d) = tile_slice(v, &data.shape, &repeats);
            Tensor::from_i64(s, d)?
        }
        TensorData::I32(v) => {
            let (s, d) = tile_slice(v, &data.shape, &repeats);
            Tensor::from_i32(s, d)?
        }
        TensorData::Bool(v) => {
            let (s, d) = tile_slice(v, &data.shape, &repeats);
            Tensor::from_bool(s, d)?
        }
        TensorData::U8(v) => {
            let (s, d) = tile_slice(v, &data.shape, &repeats);
            Tensor::from_u8(s, d)?
        }
    };
    Ok(vec![out])
}

// ---------------------------------------------------------------------------
// Indexing & selection
// ---------------------------------------------------------------------------

fn gather_slice<T: Copy>(
    src: &[T],
    src_shape: &[usize],
    indices: &[usize],
    idx_shape: &[usize],
    axis: usize,
) -> (Vec<usize>, Vec<T>) {
    let mut out_shape = Vec::with_capacity(src_shape.len() - 1 + idx_shape.len());
    out_shape.extend_from_slice(&src_shape[..axis]);
    out_shape.extend_from_slice(idx_shape);
    out_shape.extend_from_slice(&src_shape[axis + 1..]);

    let outer: usize = src_shape[..axis].iter().product();
    let axis_dim = src_shape[axis];
    let inner: usize = src_shape[axis + 1..].iter().product();
    let total = outer * indices.len() * inner;
    let mut out = Vec::with_capacity(total);

    if inner == 1 {
        for o in 0..outer {
            let base = o * axis_dim;
            for &idx in indices {
                out.push(src[base + idx]);
            }
        }
    } else {
        for o in 0..outer {
            let base = o * axis_dim * inner;
            for &idx in indices {
                let start = base + idx * inner;
                out.extend_from_slice(&src[start..start + inner]);
            }
        }
    }
    (out_shape, out)
}

fn op_gather(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let idx_t = req_input(node, inputs, 1)?;
    let axis = normalize_axis(node.attr_int("axis", 0), data.shape.len(), "Gather")?;
    let axis_dim = data.shape[axis] as i64;

    let raw_idx = idx_t.to_i64_vec();
    let mut indices = Vec::with_capacity(raw_idx.len());
    for v in raw_idx {
        let adj = if v < 0 { v + axis_dim } else { v };
        if adj < 0 || adj >= axis_dim {
            return Err(OnnxError::InvalidInput(format!(
                "Gather: index {v} out of range for axis {axis} dim {axis_dim}"
            )));
        }
        indices.push(adj as usize);
    }

    let out = match &data.data {
        TensorData::F32(v) => {
            let (s, d) = gather_slice(v, &data.shape, &indices, &idx_t.shape, axis);
            Tensor::from_f32(s, d)?
        }
        TensorData::I64(v) => {
            let (s, d) = gather_slice(v, &data.shape, &indices, &idx_t.shape, axis);
            Tensor::from_i64(s, d)?
        }
        TensorData::I32(v) => {
            let (s, d) = gather_slice(v, &data.shape, &indices, &idx_t.shape, axis);
            Tensor::from_i32(s, d)?
        }
        TensorData::Bool(v) => {
            let (s, d) = gather_slice(v, &data.shape, &indices, &idx_t.shape, axis);
            Tensor::from_bool(s, d)?
        }
        TensorData::U8(v) => {
            let (s, d) = gather_slice(v, &data.shape, &indices, &idx_t.shape, axis);
            Tensor::from_u8(s, d)?
        }
    };
    Ok(vec![out])
}

fn gather_elements_slice<T: Copy>(
    src: &[T],
    src_shape: &[usize],
    indices: &[usize],
    idx_shape: &[usize],
    axis: usize,
) -> Vec<T> {
    let rank = src_shape.len();
    let total = indices.len();
    if total == 0 {
        return Vec::new();
    }
    let src_strides = compute_strides(src_shape);
    let mut out = Vec::with_capacity(total);
    let mut coords = vec![0usize; rank];

    for &idx_val in indices {
        let mut src_off = 0usize;
        for d in 0..rank {
            let c = if d == axis { idx_val } else { coords[d] };
            src_off += c * src_strides[d];
        }
        out.push(src[src_off]);
        for d in (0..rank).rev() {
            coords[d] += 1;
            if coords[d] < idx_shape[d] {
                break;
            }
            coords[d] = 0;
        }
    }
    out
}

fn op_gather_elements(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let idx_t = req_input(node, inputs, 1)?;
    if data.shape.len() != idx_t.shape.len() {
        return Err(OnnxError::InvalidInput(format!(
            "GatherElements: rank mismatch {} vs {}",
            data.shape.len(),
            idx_t.shape.len()
        )));
    }
    let axis = normalize_axis(node.attr_int("axis", 0), data.shape.len(), "GatherElements")?;
    let axis_dim = data.shape[axis] as i64;

    let raw_idx = idx_t.to_i64_vec();
    let mut indices = Vec::with_capacity(raw_idx.len());
    for v in raw_idx {
        let adj = if v < 0 { v + axis_dim } else { v };
        if adj < 0 || adj >= axis_dim {
            return Err(OnnxError::InvalidInput(format!(
                "GatherElements: index {v} out of range for axis {axis} dim {axis_dim}"
            )));
        }
        indices.push(adj as usize);
    }

    let out = match &data.data {
        TensorData::F32(v) => Tensor::from_f32(
            idx_t.shape.clone(),
            gather_elements_slice(v, &data.shape, &indices, &idx_t.shape, axis),
        )?,
        TensorData::I64(v) => Tensor::from_i64(
            idx_t.shape.clone(),
            gather_elements_slice(v, &data.shape, &indices, &idx_t.shape, axis),
        )?,
        TensorData::I32(v) => Tensor::from_i32(
            idx_t.shape.clone(),
            gather_elements_slice(v, &data.shape, &indices, &idx_t.shape, axis),
        )?,
        TensorData::Bool(v) => Tensor::from_bool(
            idx_t.shape.clone(),
            gather_elements_slice(v, &data.shape, &indices, &idx_t.shape, axis),
        )?,
        TensorData::U8(v) => Tensor::from_u8(
            idx_t.shape.clone(),
            gather_elements_slice(v, &data.shape, &indices, &idx_t.shape, axis),
        )?,
    };
    Ok(vec![out])
}

fn where_select<T: Copy>(
    cond: &[bool],
    c_shape: &[usize],
    x: &[T],
    x_shape: &[usize],
    y: &[T],
    y_shape: &[usize],
    out_shape: &[usize],
) -> Vec<T> {
    let total: usize = out_shape.iter().product();
    if total == 0 {
        return Vec::new();
    }
    let rank = out_shape.len();
    let c_bs = broadcast_strides(c_shape, out_shape);
    let x_bs = broadcast_strides(x_shape, out_shape);
    let y_bs = broadcast_strides(y_shape, out_shape);
    let mut out = Vec::with_capacity(total);
    let mut coords = vec![0usize; rank];
    let (mut c_off, mut x_off, mut y_off) = (0usize, 0usize, 0usize);

    for _ in 0..total {
        out.push(if cond[c_off] { x[x_off] } else { y[y_off] });
        for d in (0..rank).rev() {
            coords[d] += 1;
            c_off += c_bs[d];
            x_off += x_bs[d];
            y_off += y_bs[d];
            if coords[d] < out_shape[d] {
                break;
            }
            c_off -= coords[d] * c_bs[d];
            x_off -= coords[d] * x_bs[d];
            y_off -= coords[d] * y_bs[d];
            coords[d] = 0;
        }
    }
    out
}

fn op_where(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let cond_t = req_input(node, inputs, 0)?;
    let x = req_input(node, inputs, 1)?;
    let y = req_input(node, inputs, 2)?;
    let cond = cond_t.to_bool_vec();
    let out_shape = broadcast_shape(&broadcast_shape(&cond_t.shape, &x.shape)?, &y.shape)?;

    let out = match (&x.data, &y.data) {
        (TensorData::F32(xv), TensorData::F32(yv)) => Tensor::from_f32(
            out_shape.clone(),
            where_select(&cond, &cond_t.shape, xv, &x.shape, yv, &y.shape, &out_shape),
        )?,
        (TensorData::I64(xv), TensorData::I64(yv)) => Tensor::from_i64(
            out_shape.clone(),
            where_select(&cond, &cond_t.shape, xv, &x.shape, yv, &y.shape, &out_shape),
        )?,
        (TensorData::I32(xv), TensorData::I32(yv)) => Tensor::from_i32(
            out_shape.clone(),
            where_select(&cond, &cond_t.shape, xv, &x.shape, yv, &y.shape, &out_shape),
        )?,
        (TensorData::Bool(xv), TensorData::Bool(yv)) => Tensor::from_bool(
            out_shape.clone(),
            where_select(&cond, &cond_t.shape, xv, &x.shape, yv, &y.shape, &out_shape),
        )?,
        (TensorData::U8(xv), TensorData::U8(yv)) => Tensor::from_u8(
            out_shape.clone(),
            where_select(&cond, &cond_t.shape, xv, &x.shape, yv, &y.shape, &out_shape),
        )?,
        _ => {
            let xv = x.to_f32_vec();
            let yv = y.to_f32_vec();
            Tensor::from_f32(
                out_shape.clone(),
                where_select(&cond, &cond_t.shape, &xv, &x.shape, &yv, &y.shape, &out_shape),
            )?
        }
    };
    Ok(vec![out])
}

fn op_topk(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let k_i64 = if let Some(k_t) = opt_input(inputs, 1) {
        *k_t.to_i64_vec()
            .first()
            .ok_or_else(|| OnnxError::InvalidInput("TopK: empty K input".to_owned()))?
    } else {
        node.attr_int("k", -1)
    };
    let k = usize::try_from(k_i64)
        .map_err(|_| OnnxError::InvalidInput(format!("TopK: invalid k {k_i64}")))?;
    let axis = normalize_axis(node.attr_int("axis", -1), x.shape.len(), "TopK")?;
    let largest = node.attr_int("largest", 1) != 0;
    let _sorted = node.attr_int("sorted", 1) != 0;

    let dim = x.shape[axis];
    if k > dim {
        return Err(OnnxError::InvalidInput(format!(
            "TopK: k ({k}) > axis dim ({dim})"
        )));
    }

    let mut out_shape = x.shape.clone();
    out_shape[axis] = k;
    let outer: usize = x.shape[..axis].iter().product();
    let inner: usize = x.shape[axis + 1..].iter().product();
    let total = outer * k * inner;

    let mut out_indices = vec![0i64; total];
    let vals_tensor = match &x.data {
        TensorData::I64(xv) => {
            let mut out_vals = vec![0i64; total];
            let mut buf: Vec<(i64, usize)> = Vec::with_capacity(dim);
            for o in 0..outer {
                for i in 0..inner {
                    buf.clear();
                    for j in 0..dim {
                        buf.push((xv[(o * dim + j) * inner + i], j));
                    }
                    buf.sort_by(|a, b| {
                        let ord = if largest { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) };
                        ord.then_with(|| a.1.cmp(&b.1))
                    });
                    for (rank_i, &(val, idx)) in buf.iter().take(k).enumerate() {
                        let out_pos = (o * k + rank_i) * inner + i;
                        out_vals[out_pos] = val;
                        out_indices[out_pos] = idx as i64;
                    }
                }
            }
            Tensor::from_i64(out_shape.clone(), out_vals)?
        }
        _ => {
            let xv = x.to_f32_vec();
            let mut out_vals = vec![0.0f32; total];
            let mut buf: Vec<(f32, usize)> = Vec::with_capacity(dim);
            for o in 0..outer {
                for i in 0..inner {
                    buf.clear();
                    for j in 0..dim {
                        buf.push((xv[(o * dim + j) * inner + i], j));
                    }
                    buf.sort_by(|a, b| {
                        let ord = if largest {
                            b.0.total_cmp(&a.0)
                        } else {
                            a.0.total_cmp(&b.0)
                        };
                        ord.then_with(|| a.1.cmp(&b.1))
                    });
                    for (rank_i, &(val, idx)) in buf.iter().take(k).enumerate() {
                        let out_pos = (o * k + rank_i) * inner + i;
                        out_vals[out_pos] = val;
                        out_indices[out_pos] = idx as i64;
                    }
                }
            }
            Tensor::from_f32(out_shape.clone(), out_vals)?
        }
    };

    let idx_tensor = Tensor::from_i64(out_shape, out_indices)?;
    Ok(vec![vals_tensor, idx_tensor])
}

// ---------------------------------------------------------------------------
// Type / logic / comparison
// ---------------------------------------------------------------------------

fn op_cast(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let to = node.attr_int("to", 1);
    let out = match to {
        1 | 10 | 11 | 16 => Tensor::from_f32(x.shape.clone(), x.to_f32_vec())?,
        2 => Tensor::from_u8(
            x.shape.clone(),
            x.to_i64_vec().into_iter().map(|v| v as u8).collect(),
        )?,
        6 => Tensor::from_i32(
            x.shape.clone(),
            x.to_i64_vec().into_iter().map(|v| v as i32).collect(),
        )?,
        7 => Tensor::from_i64(x.shape.clone(), x.to_i64_vec())?,
        9 => Tensor::from_bool(x.shape.clone(), x.to_bool_vec())?,
        other => {
            return Err(OnnxError::UnsupportedOp {
                op: "Cast".to_owned(),
                detail: format!("unsupported target data_type {other}"),
            });
        }
    };
    Ok(vec![out])
}

fn op_not(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let data: Vec<bool> = x.to_bool_vec().into_iter().map(|b| !b).collect();
    Ok(vec![Tensor::from_bool(x.shape.clone(), data)?])
}

fn op_bool_binary(
    node: &OnnxNode,
    inputs: &[Option<&Tensor>],
    f: impl Fn(bool, bool) -> bool,
) -> OnnxResult<Vec<Tensor>> {
    let a = req_input(node, inputs, 0)?;
    let b = req_input(node, inputs, 1)?;
    let av = a.to_bool_vec();
    let bv = b.to_bool_vec();
    let out_shape = broadcast_shape(&a.shape, &b.shape)?;
    let total = numel_checked(&out_shape)?;
    let mut out = vec![false; total];
    let a_bs = broadcast_strides(&a.shape, &out_shape);
    let b_bs = broadcast_strides(&b.shape, &out_shape);
    for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
        out[oi] = f(av[ai], bv[bi]);
    });
    Ok(vec![Tensor::from_bool(out_shape, out)?])
}

#[derive(Clone, Copy)]
enum CmpOp {
    Less,
    Greater,
    LessOrEqual,
    GreaterOrEqual,
    Equal,
}

fn op_compare(node: &OnnxNode, inputs: &[Option<&Tensor>], op: CmpOp) -> OnnxResult<Vec<Tensor>> {
    let a = req_input(node, inputs, 0)?;
    let b = req_input(node, inputs, 1)?;
    let out_shape = broadcast_shape(&a.shape, &b.shape)?;
    let total = numel_checked(&out_shape)?;
    let mut out = vec![false; total];
    let a_bs = broadcast_strides(&a.shape, &out_shape);
    let b_bs = broadcast_strides(&b.shape, &out_shape);

    let both_int = matches!(
        (&a.data, &b.data),
        (TensorData::I64(_) | TensorData::I32(_), TensorData::I64(_) | TensorData::I32(_))
    );
    if both_int {
        let av = a.to_i64_vec();
        let bv = b.to_i64_vec();
        for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
            out[oi] = match op {
                CmpOp::Less => av[ai] < bv[bi],
                CmpOp::Greater => av[ai] > bv[bi],
                CmpOp::LessOrEqual => av[ai] <= bv[bi],
                CmpOp::GreaterOrEqual => av[ai] >= bv[bi],
                CmpOp::Equal => av[ai] == bv[bi],
            };
        });
    } else if matches!((&a.data, &b.data), (TensorData::Bool(_), TensorData::Bool(_))) {
        let av = a.to_bool_vec();
        let bv = b.to_bool_vec();
        for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
            out[oi] = match op {
                CmpOp::Less => !av[ai] && bv[bi],
                CmpOp::Greater => av[ai] && !bv[bi],
                CmpOp::LessOrEqual => !av[ai] || bv[bi],
                CmpOp::GreaterOrEqual => av[ai] || !bv[bi],
                CmpOp::Equal => av[ai] == bv[bi],
            };
        });
    } else {
        let av = a.to_f32_vec();
        let bv = b.to_f32_vec();
        for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
            out[oi] = match op {
                CmpOp::Less => av[ai] < bv[bi],
                CmpOp::Greater => av[ai] > bv[bi],
                CmpOp::LessOrEqual => av[ai] <= bv[bi],
                CmpOp::GreaterOrEqual => av[ai] >= bv[bi],
                CmpOp::Equal => av[ai] == bv[bi],
            };
        });
    }
    Ok(vec![Tensor::from_bool(out_shape, out)?])
}

fn op_mod(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let a = req_input(node, inputs, 0)?;
    let b = req_input(node, inputs, 1)?;
    let fmod = node.attr_int("fmod", 0) != 0;
    let out_shape = broadcast_shape(&a.shape, &b.shape)?;
    let total = numel_checked(&out_shape)?;
    let a_bs = broadcast_strides(&a.shape, &out_shape);
    let b_bs = broadcast_strides(&b.shape, &out_shape);

    match (&a.data, &b.data) {
        (TensorData::I64(_), TensorData::I64(_))
        | (TensorData::I64(_), TensorData::I32(_))
        | (TensorData::I32(_), TensorData::I64(_)) => {
            let av = a.to_i64_vec();
            let bv = b.to_i64_vec();
            let mut out = vec![0i64; total];
            let mut div_zero = false;
            for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
                let rhs = bv[bi];
                if rhs == 0 {
                    div_zero = true;
                    return;
                }
                let r = av[ai].wrapping_rem(rhs);
                out[oi] = if fmod || r == 0 || (r < 0) == (rhs < 0) {
                    r
                } else {
                    r.wrapping_add(rhs)
                };
            });
            if div_zero {
                return Err(OnnxError::Runtime("Mod: integer division by zero".to_owned()));
            }
            Ok(vec![Tensor::from_i64(out_shape, out)?])
        }
        (TensorData::I32(av), TensorData::I32(bv)) => {
            let mut out = vec![0i32; total];
            let mut div_zero = false;
            for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
                let rhs = bv[bi];
                if rhs == 0 {
                    div_zero = true;
                    return;
                }
                let r = av[ai].wrapping_rem(rhs);
                out[oi] = if fmod || r == 0 || (r < 0) == (rhs < 0) {
                    r
                } else {
                    r.wrapping_add(rhs)
                };
            });
            if div_zero {
                return Err(OnnxError::Runtime("Mod: integer division by zero".to_owned()));
            }
            Ok(vec![Tensor::from_i32(out_shape, out)?])
        }
        _ => {
            let av = a.to_f32_vec();
            let bv = b.to_f32_vec();
            let mut out = vec![0.0f32; total];
            for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
                let lhs = av[ai];
                let rhs = bv[bi];
                let r = lhs % rhs;
                out[oi] = if fmod || r == 0.0 || (r < 0.0) == (rhs < 0.0) {
                    r
                } else {
                    r + rhs
                };
            });
            Ok(vec![Tensor::from_f32(out_shape, out)?])
        }
    }
}

// ---------------------------------------------------------------------------
// Elementwise unary
// ---------------------------------------------------------------------------

fn op_unary_f32(
    node: &OnnxNode,
    inputs: &[Option<&Tensor>],
    f: impl Fn(f32) -> f32,
) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let data: Vec<f32> = match &x.data {
        TensorData::F32(v) => v.iter().map(|&val| f(val)).collect(),
        _ => x.to_f32_vec().into_iter().map(f).collect(),
    };
    Ok(vec![Tensor::from_f32(x.shape.clone(), data)?])
}

fn op_abs(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let out = match &x.data {
        TensorData::F32(v) => Tensor::from_f32(x.shape.clone(), v.iter().map(|&a| a.abs()).collect())?,
        TensorData::I64(v) => {
            Tensor::from_i64(x.shape.clone(), v.iter().map(|&a| a.wrapping_abs()).collect())?
        }
        TensorData::I32(v) => {
            Tensor::from_i32(x.shape.clone(), v.iter().map(|&a| a.wrapping_abs()).collect())?
        }
        _ => Tensor::from_f32(
            x.shape.clone(),
            x.to_f32_vec().into_iter().map(f32::abs).collect(),
        )?,
    };
    Ok(vec![out])
}

fn op_neg(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let out = match &x.data {
        TensorData::F32(v) => Tensor::from_f32(x.shape.clone(), v.iter().map(|&a| -a).collect())?,
        TensorData::I64(v) => {
            Tensor::from_i64(x.shape.clone(), v.iter().map(|&a| a.wrapping_neg()).collect())?
        }
        TensorData::I32(v) => {
            Tensor::from_i32(x.shape.clone(), v.iter().map(|&a| a.wrapping_neg()).collect())?
        }
        _ => Tensor::from_f32(x.shape.clone(), x.to_f32_vec().into_iter().map(|a| -a).collect())?,
    };
    Ok(vec![out])
}

fn op_clip(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let min_t = opt_input(inputs, 1);
    let max_t = opt_input(inputs, 2);

    let out = match &x.data {
        TensorData::I64(v) => {
            let lo = min_t
                .and_then(|t| t.to_i64_vec().first().copied())
                .unwrap_or(i64::MIN);
            let hi = max_t
                .and_then(|t| t.to_i64_vec().first().copied())
                .unwrap_or(i64::MAX);
            Tensor::from_i64(
                x.shape.clone(),
                v.iter().map(|&a| a.max(lo).min(hi)).collect(),
            )?
        }
        TensorData::I32(v) => {
            let lo = min_t
                .and_then(|t| t.to_i64_vec().first().copied())
                .map_or(i32::MIN, |val| val.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
            let hi = max_t
                .and_then(|t| t.to_i64_vec().first().copied())
                .map_or(i32::MAX, |val| val.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
            Tensor::from_i32(
                x.shape.clone(),
                v.iter().map(|&a| a.max(lo).min(hi)).collect(),
            )?
        }
        _ => {
            let lo = min_t
                .and_then(|t| t.to_f32_vec().first().copied())
                .unwrap_or_else(|| node.attr_float("min", f32::NEG_INFINITY));
            let hi = max_t
                .and_then(|t| t.to_f32_vec().first().copied())
                .unwrap_or_else(|| node.attr_float("max", f32::INFINITY));
            let xv = x.to_f32_vec();
            Tensor::from_f32(
                x.shape.clone(),
                xv.into_iter().map(|a| a.max(lo).min(hi)).collect(),
            )?
        }
    };
    Ok(vec![out])
}

// ---------------------------------------------------------------------------
// Elementwise binary
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

fn eval_binary_f32(av: &[f32], a_shape: &[usize], bv: &[f32], b_shape: &[usize], op: BinOp) -> OnnxResult<(Vec<usize>, Vec<f32>)> {
    let out_shape = broadcast_shape(a_shape, b_shape)?;
    let total = numel_checked(&out_shape)?;
    if total == 0 {
        return Ok((out_shape, Vec::new()));
    }

    // Fast paths for common contiguous / scalar patterns
    if a_shape == b_shape {
        let out: Vec<f32> = match op {
            BinOp::Add => av.iter().zip(bv).map(|(&x, &y)| x + y).collect(),
            BinOp::Sub => av.iter().zip(bv).map(|(&x, &y)| x - y).collect(),
            BinOp::Mul => av.iter().zip(bv).map(|(&x, &y)| x * y).collect(),
            BinOp::Div => av.iter().zip(bv).map(|(&x, &y)| x / y).collect(),
            BinOp::Pow => av.iter().zip(bv).map(|(&x, &y)| x.powf(y)).collect(),
        };
        return Ok((out_shape, out));
    }
    if bv.len() == 1 && out_shape == a_shape {
        let y = bv[0];
        let out: Vec<f32> = match op {
            BinOp::Add => av.iter().map(|&x| x + y).collect(),
            BinOp::Sub => av.iter().map(|&x| x - y).collect(),
            BinOp::Mul => av.iter().map(|&x| x * y).collect(),
            BinOp::Div => av.iter().map(|&x| x / y).collect(),
            BinOp::Pow => av.iter().map(|&x| x.powf(y)).collect(),
        };
        return Ok((out_shape, out));
    }
    if av.len() == 1 && out_shape == b_shape {
        let x = av[0];
        let out: Vec<f32> = match op {
            BinOp::Add => bv.iter().map(|&y| x + y).collect(),
            BinOp::Sub => bv.iter().map(|&y| x - y).collect(),
            BinOp::Mul => bv.iter().map(|&y| x * y).collect(),
            BinOp::Div => bv.iter().map(|&y| x / y).collect(),
            BinOp::Pow => bv.iter().map(|&y| x.powf(y)).collect(),
        };
        return Ok((out_shape, out));
    }

    let mut out = vec![0.0f32; total];
    let a_bs = broadcast_strides(a_shape, &out_shape);
    let b_bs = broadcast_strides(b_shape, &out_shape);
    for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
        let x = av[ai];
        let y = bv[bi];
        out[oi] = match op {
            BinOp::Add => x + y,
            BinOp::Sub => x - y,
            BinOp::Mul => x * y,
            BinOp::Div => x / y,
            BinOp::Pow => x.powf(y),
        };
    });
    Ok((out_shape, out))
}

fn op_binary(node: &OnnxNode, inputs: &[Option<&Tensor>], op: BinOp) -> OnnxResult<Vec<Tensor>> {
    let a = req_input(node, inputs, 0)?;
    let b = req_input(node, inputs, 1)?;

    match (&a.data, &b.data) {
        (TensorData::I64(_), TensorData::I64(_))
        | (TensorData::I64(_), TensorData::I32(_))
        | (TensorData::I32(_), TensorData::I64(_)) => {
            let av = a.to_i64_vec();
            let bv = b.to_i64_vec();
            let out_shape = broadcast_shape(&a.shape, &b.shape)?;
            let total = numel_checked(&out_shape)?;
            let mut out = vec![0i64; total];
            let a_bs = broadcast_strides(&a.shape, &out_shape);
            let b_bs = broadcast_strides(&b.shape, &out_shape);
            let mut div_zero = false;
            for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
                let x = av[ai];
                let y = bv[bi];
                out[oi] = match op {
                    BinOp::Add => x.wrapping_add(y),
                    BinOp::Sub => x.wrapping_sub(y),
                    BinOp::Mul => x.wrapping_mul(y),
                    BinOp::Div => {
                        if y == 0 {
                            div_zero = true;
                            0
                        } else {
                            x.wrapping_div(y)
                        }
                    }
                    BinOp::Pow => {
                        if y >= 0 {
                            x.wrapping_pow(y as u32)
                        } else {
                            (x as f64).powf(y as f64) as i64
                        }
                    }
                };
            });
            if div_zero {
                return Err(OnnxError::Runtime("Div: integer division by zero".to_owned()));
            }
            Ok(vec![Tensor::from_i64(out_shape, out)?])
        }
        (TensorData::I32(av), TensorData::I32(bv)) => {
            let out_shape = broadcast_shape(&a.shape, &b.shape)?;
            let total = numel_checked(&out_shape)?;
            let mut out = vec![0i32; total];
            let a_bs = broadcast_strides(&a.shape, &out_shape);
            let b_bs = broadcast_strides(&b.shape, &out_shape);
            let mut div_zero = false;
            for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
                let x = av[ai];
                let y = bv[bi];
                out[oi] = match op {
                    BinOp::Add => x.wrapping_add(y),
                    BinOp::Sub => x.wrapping_sub(y),
                    BinOp::Mul => x.wrapping_mul(y),
                    BinOp::Div => {
                        if y == 0 {
                            div_zero = true;
                            0
                        } else {
                            x.wrapping_div(y)
                        }
                    }
                    BinOp::Pow => {
                        if y >= 0 {
                            x.wrapping_pow(y as u32)
                        } else {
                            f64::from(x).powf(f64::from(y)) as i32
                        }
                    }
                };
            });
            if div_zero {
                return Err(OnnxError::Runtime("Div: integer division by zero".to_owned()));
            }
            Ok(vec![Tensor::from_i32(out_shape, out)?])
        }
        _ => {
            let av_owned;
            let av = match &a.data {
                TensorData::F32(v) => v.as_slice(),
                _ => {
                    av_owned = a.to_f32_vec();
                    av_owned.as_slice()
                }
            };
            let bv_owned;
            let bv = match &b.data {
                TensorData::F32(v) => v.as_slice(),
                _ => {
                    bv_owned = b.to_f32_vec();
                    bv_owned.as_slice()
                }
            };
            let (out_shape, out) = eval_binary_f32(av, &a.shape, bv, &b.shape, op)?;
            Ok(vec![Tensor::from_f32(out_shape, out)?])
        }
    }
}

fn op_variadic_minmax(
    node: &OnnxNode,
    inputs: &[Option<&Tensor>],
    is_min: bool,
) -> OnnxResult<Vec<Tensor>> {
    let tensors: Vec<&Tensor> = inputs.iter().copied().flatten().collect();
    if tensors.is_empty() {
        return Err(OnnxError::InvalidInput(format!(
            "{}: no inputs",
            node.op_type
        )));
    }
    let mut acc_shape = tensors[0].shape.clone();
    let mut acc_data = tensors[0].to_f32_vec();
    for &t in &tensors[1..] {
        let bv = t.to_f32_vec();
        let out_shape = broadcast_shape(&acc_shape, &t.shape)?;
        let total = numel_checked(&out_shape)?;
        let mut next = vec![0.0f32; total];
        let a_bs = broadcast_strides(&acc_shape, &out_shape);
        let b_bs = broadcast_strides(&t.shape, &out_shape);
        for_each_broadcast2(&out_shape, &a_bs, &b_bs, |oi, ai, bi| {
            next[oi] = if is_min {
                acc_data[ai].min(bv[bi])
            } else {
                acc_data[ai].max(bv[bi])
            };
        });
        acc_shape = out_shape;
        acc_data = next;
    }
    Ok(vec![Tensor::from_f32(acc_shape, acc_data)?])
}

// ---------------------------------------------------------------------------
// Reductions
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ReduceOp {
    Mean,
    Sum,
    Max,
}

fn op_reduce(node: &OnnxNode, inputs: &[Option<&Tensor>], op: ReduceOp) -> OnnxResult<Vec<Tensor>> {
    let data = req_input(node, inputs, 0)?;
    let rank = data.shape.len();
    let keepdims = node.attr_int("keepdims", 1) != 0;
    let noop_with_empty = node.attr_int("noop_with_empty_axes", 0) != 0;

    let axes_raw: Option<Vec<i64>> = if let Some(ax_t) = opt_input(inputs, 1) {
        Some(ax_t.to_i64_vec())
    } else {
        node.attr_ints("axes").map(<[i64]>::to_vec)
    };

    let mut reduce_mask = vec![false; rank];
    match axes_raw {
        Some(ref v) if v.is_empty() => {
            if noop_with_empty {
                return Ok(vec![data.clone()]);
            }
            reduce_mask.fill(true);
        }
        Some(v) => {
            for ax in v {
                let a = normalize_axis(ax, rank, &node.op_type)?;
                reduce_mask[a] = true;
            }
        }
        None => {
            if noop_with_empty {
                return Ok(vec![data.clone()]);
            }
            reduce_mask.fill(true);
        }
    }

    let mut out_shape = Vec::new();
    let mut kept_dims_full = Vec::with_capacity(rank);
    let mut reduce_count: usize = 1;
    for d in 0..rank {
        if reduce_mask[d] {
            reduce_count *= data.shape[d];
            kept_dims_full.push(1);
            if keepdims {
                out_shape.push(1);
            }
        } else {
            kept_dims_full.push(data.shape[d]);
            out_shape.push(data.shape[d]);
        }
    }

    let out_numel = numel_checked(&out_shape)?;
    let out_strides_full = compute_strides(&kept_dims_full);

    // Map each input element to its output flat index via odometer.
    let total_in = data.len();

    match (&data.data, op) {
        (TensorData::I64(xv), ReduceOp::Sum | ReduceOp::Max) => {
            let init = match op {
                ReduceOp::Sum => 0i64,
                ReduceOp::Max => i64::MIN,
                ReduceOp::Mean => 0i64,
            };
            let mut acc = vec![init; out_numel];
            if total_in > 0 && out_numel > 0 {
                let mut coords = vec![0usize; rank];
                for &val in xv {
                    let mut out_idx = 0usize;
                    for d in 0..rank {
                        if !reduce_mask[d] {
                            out_idx += coords[d] * out_strides_full[d];
                        }
                    }
                    match op {
                        ReduceOp::Sum => acc[out_idx] = acc[out_idx].wrapping_add(val),
                        ReduceOp::Max => {
                            if val > acc[out_idx] {
                                acc[out_idx] = val;
                            }
                        }
                        ReduceOp::Mean => {}
                    }
                    for d in (0..rank).rev() {
                        coords[d] += 1;
                        if coords[d] < data.shape[d] {
                            break;
                        }
                        coords[d] = 0;
                    }
                }
            }
            Ok(vec![Tensor::from_i64(out_shape, acc)?])
        }
        (TensorData::I32(xv), ReduceOp::Sum | ReduceOp::Max) => {
            let init = match op {
                ReduceOp::Sum => 0i32,
                ReduceOp::Max => i32::MIN,
                ReduceOp::Mean => 0i32,
            };
            let mut acc = vec![init; out_numel];
            if total_in > 0 && out_numel > 0 {
                let mut coords = vec![0usize; rank];
                for &val in xv {
                    let mut out_idx = 0usize;
                    for d in 0..rank {
                        if !reduce_mask[d] {
                            out_idx += coords[d] * out_strides_full[d];
                        }
                    }
                    match op {
                        ReduceOp::Sum => acc[out_idx] = acc[out_idx].wrapping_add(val),
                        ReduceOp::Max => {
                            if val > acc[out_idx] {
                                acc[out_idx] = val;
                            }
                        }
                        ReduceOp::Mean => {}
                    }
                    for d in (0..rank).rev() {
                        coords[d] += 1;
                        if coords[d] < data.shape[d] {
                            break;
                        }
                        coords[d] = 0;
                    }
                }
            }
            Ok(vec![Tensor::from_i32(out_shape, acc)?])
        }
        _ => {
            let xv = data.to_f32_vec();
            let init = match op {
                ReduceOp::Max => f64::NEG_INFINITY,
                ReduceOp::Sum | ReduceOp::Mean => 0.0f64,
            };
            let mut acc = vec![init; out_numel];
            if total_in > 0 && out_numel > 0 {
                let mut coords = vec![0usize; rank];
                for &val in &xv {
                    let mut out_idx = 0usize;
                    for d in 0..rank {
                        if !reduce_mask[d] {
                            out_idx += coords[d] * out_strides_full[d];
                        }
                    }
                    let v64 = f64::from(val);
                    match op {
                        ReduceOp::Sum | ReduceOp::Mean => acc[out_idx] += v64,
                        ReduceOp::Max => {
                            if v64 > acc[out_idx] {
                                acc[out_idx] = v64;
                            }
                        }
                    }
                    for d in (0..rank).rev() {
                        coords[d] += 1;
                        if coords[d] < data.shape[d] {
                            break;
                        }
                        coords[d] = 0;
                    }
                }
            }
            let out: Vec<f32> = match op {
                ReduceOp::Mean => {
                    let denom = (reduce_count.max(1)) as f64;
                    acc.into_iter().map(|s| (s / denom) as f32).collect()
                }
                ReduceOp::Sum | ReduceOp::Max => acc.into_iter().map(|s| s as f32).collect(),
            };
            Ok(vec![Tensor::from_f32(out_shape, out)?])
        }
    }
}

// ---------------------------------------------------------------------------
// Norms & activations
// ---------------------------------------------------------------------------

fn op_softmax(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let axis = normalize_axis(node.attr_int("axis", -1), x.shape.len(), "Softmax")?;
    let xv = as_f32_cow(x);
    let total = xv.len();
    if total == 0 {
        return Ok(vec![Tensor::from_f32(x.shape.clone(), Vec::new())?]);
    }

    let outer: usize = x.shape[..axis].iter().product();
    let dim = x.shape[axis];
    let inner: usize = x.shape[axis + 1..].iter().product();
    let mut out = vec![0.0f32; total];

    if inner == 1 {
        for o in 0..outer {
            let start = o * dim;
            let slice = &xv[start..start + dim];
            let out_slice = &mut out[start..start + dim];
            let mut max_v = f32::NEG_INFINITY;
            for &v in slice {
                if v > max_v {
                    max_v = v;
                }
            }
            let mut sum = 0.0f64;
            for (dst, &v) in out_slice.iter_mut().zip(slice.iter()) {
                let e = (v - max_v).exp();
                *dst = e;
                sum += f64::from(e);
            }
            let inv = (1.0 / sum) as f32;
            for dst in out_slice.iter_mut() {
                *dst *= inv;
            }
        }
    } else {
        for o in 0..outer {
            let base = o * dim * inner;
            for i in 0..inner {
                let mut max_v = f32::NEG_INFINITY;
                for k in 0..dim {
                    let v = xv[base + k * inner + i];
                    if v > max_v {
                        max_v = v;
                    }
                }
                let mut sum = 0.0f64;
                for k in 0..dim {
                    let idx = base + k * inner + i;
                    let e = (xv[idx] - max_v).exp();
                    out[idx] = e;
                    sum += f64::from(e);
                }
                let inv = (1.0 / sum) as f32;
                for k in 0..dim {
                    out[base + k * inner + i] *= inv;
                }
            }
        }
    }

    Ok(vec![Tensor::from_f32(x.shape.clone(), out)?])
}

fn op_batch_norm(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let scale = as_f32_cow(req_input(node, inputs, 1)?);
    let bias = as_f32_cow(req_input(node, inputs, 2)?);
    let mean = as_f32_cow(req_input(node, inputs, 3)?);
    let var = as_f32_cow(req_input(node, inputs, 4)?);
    let eps = node.attr_float("epsilon", 1e-5);

    if x.shape.is_empty() {
        return Err(OnnxError::InvalidInput("BatchNormalization: 0-D input".into()));
    }
    let (n, c, spatial) = if x.shape.len() == 1 {
        (1usize, x.shape[0], 1usize)
    } else {
        let s: usize = x.shape[2..].iter().product();
        (x.shape[0], x.shape[1], s)
    };
    if scale.len() != c || bias.len() != c || mean.len() != c || var.len() != c {
        return Err(OnnxError::InvalidInput(format!(
            "BatchNormalization: channel mismatch for C={c}"
        )));
    }

    let mut mul = Vec::with_capacity(c);
    let mut add = Vec::with_capacity(c);
    for ch in 0..c {
        let m = scale[ch] / (var[ch] + eps).sqrt();
        mul.push(m);
        add.push(bias[ch] - mean[ch] * m);
    }

    let xv = as_f32_cow(x);
    let mut out = vec![0.0f32; xv.len()];
    for bi in 0..n {
        for ch in 0..c {
            let m = mul[ch];
            let a = add[ch];
            let start = (bi * c + ch) * spatial;
            let src = &xv[start..start + spatial];
            let dst = &mut out[start..start + spatial];
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = s * m + a;
            }
        }
    }

    Ok(vec![Tensor::from_f32(x.shape.clone(), out)?])
}

fn op_layer_norm(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let scale_t = req_input(node, inputs, 1)?;
    let bias_t = opt_input(inputs, 2);
    let axis = normalize_axis(node.attr_int("axis", -1), x.shape.len(), "LayerNormalization")?;
    let eps = f64::from(node.attr_float("epsilon", 1e-5));

    let outer: usize = x.shape[..axis].iter().product();
    let norm_shape = &x.shape[axis..];
    let norm_size: usize = norm_shape.iter().product();

    let scale_raw = as_f32_cow(scale_t);
    let scale_bcast = broadcast_copy(&scale_raw, &scale_t.shape, norm_shape);
    let bias_bcast = bias_t.map(|b| {
        let bv = as_f32_cow(b);
        broadcast_copy(&bv, &b.shape, norm_shape)
    });

    let xv = as_f32_cow(x);
    let mut out = vec![0.0f32; xv.len()];
    let want_stats = node.outputs.len() > 1;
    let mut means = if want_stats { vec![0.0f32; outer] } else { Vec::new() };
    let mut inv_stds = if node.outputs.len() > 2 {
        vec![0.0f32; outer]
    } else {
        Vec::new()
    };

    let inv_n = 1.0 / (norm_size.max(1) as f64);
    for o in 0..outer {
        let start = o * norm_size;
        let row = &xv[start..start + norm_size];
        let out_row = &mut out[start..start + norm_size];

        let mut sum = 0.0f64;
        for &v in row {
            sum += f64::from(v);
        }
        let mean = sum * inv_n;

        let mut sq_sum = 0.0f64;
        for &v in row {
            let d = f64::from(v) - mean;
            sq_sum += d * d;
        }
        let var = sq_sum * inv_n;
        let inv_std = 1.0 / (var + eps).sqrt();

        if want_stats {
            means[o] = mean as f32;
        }
        if !inv_stds.is_empty() {
            inv_stds[o] = inv_std as f32;
        }

        if let Some(ref bias) = bias_bcast {
            for i in 0..norm_size {
                let norm = ((f64::from(row[i]) - mean) * inv_std) as f32;
                out_row[i] = norm * scale_bcast[i] + bias[i];
            }
        } else {
            for i in 0..norm_size {
                let norm = ((f64::from(row[i]) - mean) * inv_std) as f32;
                out_row[i] = norm * scale_bcast[i];
            }
        }
    }

    let y = Tensor::from_f32(x.shape.clone(), out)?;
    if node.outputs.len() <= 1 {
        return Ok(vec![y]);
    }
    let mut stat_shape = x.shape[..axis].to_vec();
    stat_shape.resize(x.shape.len(), 1);
    let mean_t = Tensor::from_f32(stat_shape.clone(), means)?;
    if node.outputs.len() == 2 {
        Ok(vec![y, mean_t])
    } else {
        let inv_std_t = Tensor::from_f32(stat_shape, inv_stds)?;
        Ok(vec![y, mean_t, inv_std_t])
    }
}

// ---------------------------------------------------------------------------
// Linear & Conv
// ---------------------------------------------------------------------------

fn matmul_2d_f32(a: &[f32], b: &[f32], out: &mut [f32], m: usize, k: usize, n: usize) {
    out.fill(0.0);
    if m == 0 || k == 0 || n == 0 {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let work = m.saturating_mul(k).saturating_mul(n);
        if work >= 500_000 && m >= 8 {
            let threads = rayon::current_num_threads()
                .clamp(1, 16)
                .min(m / 4)
                .max(1);
            if threads > 1 {
                let rows_per_chunk = m.div_ceil(threads);
                out.par_chunks_mut(rows_per_chunk * n)
                    .enumerate()
                    .for_each(|(chunk_idx, out_chunk)| {
                        let row_start = chunk_idx * rows_per_chunk;
                        let row_count = out_chunk.len() / n;
                        matmul_2d_f32_rows(a, b, out_chunk, row_start, row_count, k, n);
                    });
                return;
            }
        }
    }
    matmul_2d_f32_rows(a, b, out, 0, m, k, n);
}

fn matmul_2d_f32_rows(
    a: &[f32],
    b: &[f32],
    out: &mut [f32],
    row_start: usize,
    row_count: usize,
    k: usize,
    n: usize,
) {
    for r in 0..row_count {
        let a_row = &a[(row_start + r) * k..(row_start + r + 1) * k];
        let c_row = &mut out[r * n..(r + 1) * n];
        for (kk, &a_ik) in a_row.iter().enumerate() {
            if a_ik == 0.0 {
                continue;
            }
            let b_row = &b[kk * n..(kk + 1) * n];
            for (c_j, &b_kj) in c_row.iter_mut().zip(b_row.iter()) {
                *c_j += a_ik * b_kj;
            }
        }
    }
}

fn op_matmul(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let a = req_input(node, inputs, 0)?;
    let b = req_input(node, inputs, 1)?;
    if a.shape.is_empty() || b.shape.is_empty() {
        return Err(OnnxError::InvalidInput("MatMul: 0-D input not allowed".into()));
    }

    let a_1d = a.shape.len() == 1;
    let b_1d = b.shape.len() == 1;
    let a_shape = if a_1d {
        vec![1, a.shape[0]]
    } else {
        a.shape.clone()
    };
    let b_shape = if b_1d {
        vec![b.shape[0], 1]
    } else {
        b.shape.clone()
    };

    let m = a_shape[a_shape.len() - 2];
    let k = a_shape[a_shape.len() - 1];
    let kb = b_shape[b_shape.len() - 2];
    let n = b_shape[b_shape.len() - 1];
    if k != kb {
        return Err(OnnxError::InvalidInput(format!(
            "MatMul: inner dim mismatch {k} vs {kb} (shapes {:?} and {:?})",
            a.shape, b.shape
        )));
    }

    let a_batch = &a_shape[..a_shape.len() - 2];
    let b_batch = &b_shape[..b_shape.len() - 2];
    let batch_shape = broadcast_shape(a_batch, b_batch)?;
    let batch_count: usize = batch_shape.iter().product();

    let mut out_shape = batch_shape.clone();
    if !a_1d {
        out_shape.push(m);
    }
    if !b_1d {
        out_shape.push(n);
    }

    let out_numel = numel_checked(&out_shape)?;
    if out_numel == 0 {
        return Ok(vec![Tensor::from_f32(out_shape, Vec::new())?]);
    }

    let a_mat = m * k;
    let b_mat = k * n;
    let c_mat = m * n;

    // Precompute batch offsets for A and B
    let a_bstrides = broadcast_strides(a_batch, &batch_shape);
    let b_bstrides = broadcast_strides(b_batch, &batch_shape);
    let mut batch_pairs: Vec<(usize, usize)> = Vec::with_capacity(batch_count);
    for_each_broadcast2(&batch_shape, &a_bstrides, &b_bstrides, |_, ai, bi| {
        batch_pairs.push((ai * a_mat, bi * b_mat));
    });

    if matches!((&a.data, &b.data), (TensorData::I64(_), TensorData::I64(_))) {
        let av = a.to_i64_vec();
        let bv = b.to_i64_vec();
        let mut out = vec![0i64; out_numel];
        for (bi, &(a_off, b_off)) in batch_pairs.iter().enumerate() {
            let c_off = bi * c_mat;
            for i in 0..m {
                for kk in 0..k {
                    let a_ik = av[a_off + i * k + kk];
                    for j in 0..n {
                        out[c_off + i * n + j] += a_ik * bv[b_off + kk * n + j];
                    }
                }
            }
        }
        return Ok(vec![Tensor::from_i64(out_shape, out)?]);
    }

    let av_cow = as_f32_cow(a);
    let bv_cow = as_f32_cow(b);
    let av: &[f32] = &av_cow;
    let bv: &[f32] = &bv_cow;

    let mut out = vec![0.0f32; out_numel];
    if batch_count == 1 {
        let (a_off, b_off) = batch_pairs[0];
        matmul_2d_f32(&av[a_off..a_off + a_mat], &bv[b_off..b_off + b_mat], &mut out, m, k, n);
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let total_work = batch_count
                .saturating_mul(m)
                .saturating_mul(k)
                .saturating_mul(n);
            if total_work >= 500_000 && batch_count >= 2 && c_mat > 0 {
                out.par_chunks_mut(c_mat)
                    .zip(batch_pairs.par_iter())
                    .for_each(|(c_slice, &(a_off, b_off))| {
                        matmul_2d_f32_rows(
                            &av[a_off..a_off + a_mat],
                            &bv[b_off..b_off + b_mat],
                            c_slice,
                            0,
                            m,
                            k,
                            n,
                        );
                    });
                return Ok(vec![Tensor::from_f32(out_shape, out)?]);
            }
        }
        for (bi, &(a_off, b_off)) in batch_pairs.iter().enumerate() {
            let c_slice = &mut out[bi * c_mat..(bi + 1) * c_mat];
            matmul_2d_f32_rows(
                &av[a_off..a_off + a_mat],
                &bv[b_off..b_off + b_mat],
                c_slice,
                0,
                m,
                k,
                n,
            );
        }
    }

    Ok(vec![Tensor::from_f32(out_shape, out)?])
}

fn op_gemm(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let a = req_input(node, inputs, 0)?;
    let b = req_input(node, inputs, 1)?;
    let c = opt_input(inputs, 2);
    if a.shape.len() != 2 || b.shape.len() != 2 {
        return Err(OnnxError::InvalidInput("Gemm: inputs A and B must be 2-D".into()));
    }
    let alpha = node.attr_float("alpha", 1.0);
    let beta = node.attr_float("beta", 1.0);
    let trans_a = node.attr_int("transA", 0) != 0;
    let trans_b = node.attr_int("transB", 0) != 0;

    let av_raw = as_f32_cow(a);
    let bv_raw = as_f32_cow(b);
    let (m, k, av): (usize, usize, Cow<'_, [f32]>) = if trans_a {
        let (_, t) = transpose_slice(&av_raw, &a.shape, &[1, 0]);
        (a.shape[1], a.shape[0], Cow::Owned(t))
    } else {
        (a.shape[0], a.shape[1], av_raw)
    };
    let (kb, n, bv): (usize, usize, Cow<'_, [f32]>) = if trans_b {
        let (_, t) = transpose_slice(&bv_raw, &b.shape, &[1, 0]);
        (b.shape[1], b.shape[0], Cow::Owned(t))
    } else {
        (b.shape[0], b.shape[1], bv_raw)
    };
    if k != kb {
        return Err(OnnxError::InvalidInput(format!(
            "Gemm: inner dim mismatch {k} vs {kb}"
        )));
    }

    let mut out = vec![0.0f32; m * n];
    matmul_2d_f32(&av, &bv, &mut out, m, k, n);
    if alpha != 1.0 {
        for v in &mut out {
            *v *= alpha;
        }
    }
    if let Some(ct) = c
        && beta != 0.0
    {
        let cv_raw = as_f32_cow(ct);
        let cv = broadcast_copy(&cv_raw, &ct.shape, &[m, n]);
        for (dst, &cv_i) in out.iter_mut().zip(cv.iter()) {
            *dst += beta * cv_i;
        }
    }
    Ok(vec![Tensor::from_f32(vec![m, n], out)?])
}

#[allow(clippy::too_many_arguments)]
fn compute_pad_and_out(
    in_dim: usize,
    k: usize,
    stride: usize,
    dil: usize,
    pad_begin: usize,
    pad_end: usize,
    auto_pad: &str,
    ceil_mode: bool,
) -> OnnxResult<(usize, usize, usize)> {
    if stride == 0 || k == 0 || dil == 0 {
        return Err(OnnxError::InvalidInput(format!(
            "invalid spatial params: kernel={k}, stride={stride}, dilation={dil}"
        )));
    }
    let eff_k = (k - 1) * dil + 1;
    match auto_pad {
        "SAME_UPPER" | "SAME_LOWER" => {
            let out_dim = in_dim.div_ceil(stride);
            let needed = out_dim
                .saturating_sub(1)
                .saturating_mul(stride)
                .saturating_add(eff_k);
            let pad_total = needed.saturating_sub(in_dim);
            let (pb, pe) = if auto_pad == "SAME_UPPER" {
                (pad_total / 2, pad_total - pad_total / 2)
            } else {
                let pe = pad_total / 2;
                (pad_total - pe, pe)
            };
            Ok((pb, pe, out_dim))
        }
        "VALID" => {
            if in_dim < eff_k {
                return Err(OnnxError::InvalidInput(format!(
                    "VALID spatial dim {in_dim} < effective kernel {eff_k}"
                )));
            }
            let out_dim = if ceil_mode {
                (in_dim - eff_k).div_ceil(stride) + 1
            } else {
                (in_dim - eff_k) / stride + 1
            };
            Ok((0, 0, out_dim))
        }
        _ => {
            let padded = in_dim + pad_begin + pad_end;
            if padded < eff_k {
                return Err(OnnxError::InvalidInput(format!(
                    "padded spatial dim {padded} < effective kernel {eff_k}"
                )));
            }
            let out_dim = if ceil_mode {
                (padded - eff_k).div_ceil(stride) + 1
            } else {
                (padded - eff_k) / stride + 1
            };
            Ok((pad_begin, pad_end, out_dim))
        }
    }
}

fn op_conv(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let w = req_input(node, inputs, 1)?;
    let b = opt_input(inputs, 2);

    let is_1d = x.shape.len() == 3 && w.shape.len() == 3;
    if !is_1d && (x.shape.len() != 4 || w.shape.len() != 4) {
        return Err(OnnxError::InvalidInput(format!(
            "Conv: expected 3-D NCL or 4-D NCHW, got X {:?} and W {:?}",
            x.shape, w.shape
        )));
    }

    let (n, c_in, in_h, in_w) = if is_1d {
        (x.shape[0], x.shape[1], 1, x.shape[2])
    } else {
        (x.shape[0], x.shape[1], x.shape[2], x.shape[3])
    };
    let (c_out, w_cin, kh, kw) = if is_1d {
        (w.shape[0], w.shape[1], 1, w.shape[2])
    } else {
        (w.shape[0], w.shape[1], w.shape[2], w.shape[3])
    };

    let group = usize::try_from(node.attr_int("group", 1))
        .map_err(|_| OnnxError::InvalidInput("Conv: negative group".into()))?;
    if group == 0 || c_in != w_cin * group || !c_out.is_multiple_of(group) {
        return Err(OnnxError::InvalidInput(format!(
            "Conv: invalid group={group} for c_in={c_in}, w_cin={w_cin}, c_out={c_out}"
        )));
    }
    let c_out_per_g = c_out / group;

    let strides = node.attr_ints("strides");
    let (sh, sw) = if is_1d {
        (1, strides.and_then(|s| s.first()).copied().unwrap_or(1) as usize)
    } else {
        (
            strides.and_then(|s| s.first()).copied().unwrap_or(1) as usize,
            strides.and_then(|s| s.get(1)).copied().unwrap_or(1) as usize,
        )
    };
    let dilations = node.attr_ints("dilations");
    let (dh, dw) = if is_1d {
        (1, dilations.and_then(|s| s.first()).copied().unwrap_or(1) as usize)
    } else {
        (
            dilations.and_then(|s| s.first()).copied().unwrap_or(1) as usize,
            dilations.and_then(|s| s.get(1)).copied().unwrap_or(1) as usize,
        )
    };
    let pads = node.attr_ints("pads");
    let (pt_in, pl_in, pb_in, pr_in) = if is_1d {
        (
            0,
            pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            0,
            pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
        )
    } else {
        (
            pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(2)).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(3)).copied().unwrap_or(0) as usize,
        )
    };
    let auto_pad = node.attr_str("auto_pad", "NOTSET");

    let (pad_top, _, out_h) = compute_pad_and_out(in_h, kh, sh, dh, pt_in, pb_in, auto_pad, false)?;
    let (pad_left, _, out_w) = compute_pad_and_out(in_w, kw, sw, dw, pl_in, pr_in, auto_pad, false)?;

    let xv_cow = as_f32_cow(x);
    let wv_cow = as_f32_cow(w);
    let bv_cow = b.map(as_f32_cow);
    let xv: &[f32] = &xv_cow;
    let wv: &[f32] = &wv_cow;
    let bv = bv_cow.as_deref();

    let out_plane = out_h * out_w;
    let in_plane = in_h * in_w;
    let mut out = vec![0.0f32; n * c_out * out_plane];

    // Fast path: 1x1 unpadded unit-stride non-grouped Conv -> direct GEMM
    if kh == 1
        && kw == 1
        && sh == 1
        && sw == 1
        && pad_top == 0
        && pad_left == 0
        && group == 1
        && out_h == in_h
        && out_w == in_w
    {
        for bi in 0..n {
            let x_b = &xv[bi * c_in * in_plane..(bi + 1) * c_in * in_plane];
            let o_b = &mut out[bi * c_out * out_plane..(bi + 1) * c_out * out_plane];
            matmul_2d_f32(wv, x_b, o_b, c_out, c_in, out_plane);
            if let Some(bias) = bv {
                for oc in 0..c_out {
                    let b_val = bias[oc];
                    if b_val != 0.0 {
                        for dst in &mut o_b[oc * out_plane..(oc + 1) * out_plane] {
                            *dst += b_val;
                        }
                    }
                }
            }
        }
    } else if out_plane > 0 {
        let total_channels = n * c_out;
        // Keep the active output-row strip within ~32 KB (L1 cache) across all input channels & taps.
        let row_block = (8192 / out_w.max(1)).clamp(1, 32);

        let run_channel = |ch_idx: usize, dst_plane: &mut [f32]| {
            let bi = ch_idx / c_out;
            let oc = ch_idx % c_out;
            let g = oc / c_out_per_g;
            let ic_base = g * w_cin;

            let init_val = bv.map_or(0.0f32, |b_slice| b_slice[oc]);

            for (blk_idx, dst_strip) in dst_plane.chunks_mut(row_block * out_w).enumerate() {
                let blk_oh_start = blk_idx * row_block;
                let blk_oh_end = blk_oh_start + dst_strip.len() / out_w;
                dst_strip.fill(init_val);

                for ic_local in 0..w_cin {
                    let ic = ic_base + ic_local;
                    let x_plane =
                        &xv[(bi * c_in + ic) * in_plane..(bi * c_in + ic + 1) * in_plane];
                    let w_base = (oc * w_cin + ic_local) * kh * kw;

                    for kh_i in 0..kh {
                        let k_off_h = kh_i * dh;
                        let oh_start = if pad_top > k_off_h {
                            (pad_top - k_off_h).div_ceil(sh)
                        } else {
                            0
                        };
                        let oh_end = if in_h + pad_top > k_off_h {
                            (in_h + pad_top - k_off_h).div_ceil(sh).min(out_h)
                        } else {
                            0
                        };
                        let oh_lo = blk_oh_start.max(oh_start);
                        let oh_hi = blk_oh_end.min(oh_end);
                        if oh_lo >= oh_hi {
                            continue;
                        }

                        for kw_i in 0..kw {
                            let w_val = wv[w_base + kh_i * kw + kw_i];
                            if w_val == 0.0 {
                                continue;
                            }
                            let k_off_w = kw_i * dw;
                            let ow_start = if pad_left > k_off_w {
                                (pad_left - k_off_w).div_ceil(sw)
                            } else {
                                0
                            };
                            let ow_end = if in_w + pad_left > k_off_w {
                                (in_w + pad_left - k_off_w).div_ceil(sw).min(out_w)
                            } else {
                                0
                            };
                            if ow_start >= ow_end {
                                continue;
                            }

                            let mut ih = oh_lo * sh + k_off_h - pad_top;
                            if sw == 1 {
                                let iw_start = ow_start + k_off_w - pad_left;
                                let span = ow_end - ow_start;
                                for oh in oh_lo..oh_hi {
                                    let local_oh = oh - blk_oh_start;
                                    let x_row =
                                        &x_plane[ih * in_w + iw_start..ih * in_w + iw_start + span];
                                    let o_row = &mut dst_strip
                                        [local_oh * out_w + ow_start..local_oh * out_w + ow_end];
                                    for (o_v, &x_v) in o_row.iter_mut().zip(x_row.iter()) {
                                        *o_v += x_v * w_val;
                                    }
                                    ih += sh;
                                }
                            } else {
                                for oh in oh_lo..oh_hi {
                                    let local_oh = oh - blk_oh_start;
                                    let x_row = &x_plane[ih * in_w..(ih + 1) * in_w];
                                    let o_row =
                                        &mut dst_strip[local_oh * out_w..(local_oh + 1) * out_w];
                                    for (ow, dst) in
                                        o_row.iter_mut().enumerate().take(ow_end).skip(ow_start)
                                    {
                                        let iw = ow * sw + k_off_w - pad_left;
                                        *dst += x_row[iw] * w_val;
                                    }
                                    ih += sh;
                                }
                            }
                        }
                    }
                }
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        {
            let work = total_channels
                .saturating_mul(out_plane)
                .saturating_mul(w_cin)
                .saturating_mul(kh * kw);
            if work >= 250_000 && total_channels >= 4 {
                out.par_chunks_mut(out_plane)
                    .enumerate()
                    .for_each(|(ch_idx, dst_plane)| {
                        run_channel(ch_idx, dst_plane);
                    });
            } else {
                for (ch_idx, dst_plane) in out.chunks_mut(out_plane).enumerate() {
                    run_channel(ch_idx, dst_plane);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = total_channels;
            for (ch_idx, dst_plane) in out.chunks_mut(out_plane).enumerate() {
                run_channel(ch_idx, dst_plane);
            }
        }
    }

    let out_shape = if is_1d {
        vec![n, c_out, out_w]
    } else {
        vec![n, c_out, out_h, out_w]
    };
    Ok(vec![Tensor::from_f32(out_shape, out)?])
}

fn op_conv_transpose(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let w = req_input(node, inputs, 1)?;
    let b = opt_input(inputs, 2);

    let is_1d = x.shape.len() == 3 && w.shape.len() == 3;
    if !is_1d && (x.shape.len() != 4 || w.shape.len() != 4) {
        return Err(OnnxError::InvalidInput(format!(
            "ConvTranspose: expected 3-D NCL or 4-D NCHW, got X {:?} and W {:?}",
            x.shape, w.shape
        )));
    }

    let (n, c_in, in_h, in_w) = if is_1d {
        (x.shape[0], x.shape[1], 1, x.shape[2])
    } else {
        (x.shape[0], x.shape[1], x.shape[2], x.shape[3])
    };
    let (w_cin, c_out_per_g, kh, kw) = if is_1d {
        (w.shape[0], w.shape[1], 1, w.shape[2])
    } else {
        (w.shape[0], w.shape[1], w.shape[2], w.shape[3])
    };

    let group = usize::try_from(node.attr_int("group", 1))
        .map_err(|_| OnnxError::InvalidInput("ConvTranspose: negative group".into()))?;
    if group == 0 || c_in != w_cin || !c_in.is_multiple_of(group) {
        return Err(OnnxError::InvalidInput(format!(
            "ConvTranspose: invalid group={group} for c_in={c_in}, w_cin={w_cin}"
        )));
    }
    let c_in_per_g = c_in / group;
    let c_out = c_out_per_g * group;

    let strides = node.attr_ints("strides");
    let (sh, sw) = if is_1d {
        (1, strides.and_then(|s| s.first()).copied().unwrap_or(1) as usize)
    } else {
        (
            strides.and_then(|s| s.first()).copied().unwrap_or(1) as usize,
            strides.and_then(|s| s.get(1)).copied().unwrap_or(1) as usize,
        )
    };
    let dilations = node.attr_ints("dilations");
    let (dh, dw) = if is_1d {
        (1, dilations.and_then(|s| s.first()).copied().unwrap_or(1) as usize)
    } else {
        (
            dilations.and_then(|s| s.first()).copied().unwrap_or(1) as usize,
            dilations.and_then(|s| s.get(1)).copied().unwrap_or(1) as usize,
        )
    };
    let pads = node.attr_ints("pads");
    let (pad_top, pad_left, pad_bottom, pad_right) = if is_1d {
        (
            0,
            pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            0,
            pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
        )
    } else {
        (
            pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(2)).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(3)).copied().unwrap_or(0) as usize,
        )
    };
    let out_pads = node.attr_ints("output_padding");
    let (oph, opw) = if is_1d {
        (0, out_pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize)
    } else {
        (
            out_pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            out_pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
        )
    };

    let eff_kh = (kh - 1) * dh + 1;
    let eff_kw = (kw - 1) * dw + 1;
    let out_h = (sh * in_h.saturating_sub(1) + oph + eff_kh)
        .checked_sub(pad_top + pad_bottom)
        .ok_or_else(|| OnnxError::InvalidInput("ConvTranspose: output H underflow".into()))?;
    let out_w = (sw * in_w.saturating_sub(1) + opw + eff_kw)
        .checked_sub(pad_left + pad_right)
        .ok_or_else(|| OnnxError::InvalidInput("ConvTranspose: output W underflow".into()))?;

    let xv_cow = as_f32_cow(x);
    let wv_cow = as_f32_cow(w);
    let bv_cow = b.map(as_f32_cow);
    let xv: &[f32] = &xv_cow;
    let wv: &[f32] = &wv_cow;
    let bv = bv_cow.as_deref();

    let out_plane = out_h * out_w;
    let in_plane = in_h * in_w;
    let mut out = vec![0.0f32; n * c_out * out_plane];

    if out_plane > 0 {
        let total_channels = n * c_out;
        let run_channel = |ch_idx: usize, o_plane: &mut [f32]| {
            let bi = ch_idx / c_out;
            let oc = ch_idx % c_out;
            let g = oc / c_out_per_g;
            let oc_local = oc % c_out_per_g;
            let init_val = bv
                .and_then(|b_slice| b_slice.get(oc).copied())
                .unwrap_or(0.0);
            o_plane.fill(init_val);

            for ic_local in 0..c_in_per_g {
                let ic = g * c_in_per_g + ic_local;
                let x_plane = &xv[(bi * c_in + ic) * in_plane..(bi * c_in + ic + 1) * in_plane];
                let w_base = (ic * c_out_per_g + oc_local) * kh * kw;
                for ih in 0..in_h {
                    for iw in 0..in_w {
                        let x_val = x_plane[ih * in_w + iw];
                        if x_val == 0.0 {
                            continue;
                        }
                        for kh_i in 0..kh {
                            let oh_pos = ih * sh + kh_i * dh;
                            if oh_pos < pad_top {
                                continue;
                            }
                            let oh = oh_pos - pad_top;
                            if oh >= out_h {
                                continue;
                            }
                            let o_row_off = oh * out_w;
                            for kw_i in 0..kw {
                                let ow_pos = iw * sw + kw_i * dw;
                                if ow_pos < pad_left {
                                    continue;
                                }
                                let ow = ow_pos - pad_left;
                                if ow >= out_w {
                                    continue;
                                }
                                o_plane[o_row_off + ow] += x_val * wv[w_base + kh_i * kw + kw_i];
                            }
                        }
                    }
                }
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        {
            let work = total_channels
                .saturating_mul(in_plane)
                .saturating_mul(c_in_per_g)
                .saturating_mul(kh * kw);
            if work >= 200_000 && total_channels >= 4 {
                out.par_chunks_mut(out_plane)
                    .enumerate()
                    .for_each(|(ch_idx, o_plane)| {
                        run_channel(ch_idx, o_plane);
                    });
            } else {
                for (ch_idx, o_plane) in out.chunks_mut(out_plane).enumerate() {
                    run_channel(ch_idx, o_plane);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = total_channels;
            for (ch_idx, o_plane) in out.chunks_mut(out_plane).enumerate() {
                run_channel(ch_idx, o_plane);
            }
        }
    }

    let out_shape = if is_1d {
        vec![n, c_out, out_w]
    } else {
        vec![n, c_out, out_h, out_w]
    };
    Ok(vec![Tensor::from_f32(out_shape, out)?])
}

// ---------------------------------------------------------------------------
// Spatial ops
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum PoolOp {
    Max,
    Average,
}

fn op_pool(node: &OnnxNode, inputs: &[Option<&Tensor>], op: PoolOp) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let is_1d = x.shape.len() == 3;
    if !is_1d && x.shape.len() != 4 {
        return Err(OnnxError::InvalidInput(format!(
            "{}: expected 3-D NCL or 4-D NCHW, got {:?}",
            node.op_type, x.shape
        )));
    }
    let (n, c, in_h, in_w) = if is_1d {
        (x.shape[0], x.shape[1], 1, x.shape[2])
    } else {
        (x.shape[0], x.shape[1], x.shape[2], x.shape[3])
    };

    let ks = node
        .attr_ints("kernel_shape")
        .ok_or_else(|| OnnxError::InvalidInput(format!("{}: missing kernel_shape", node.op_type)))?;
    let (kh, kw) = if is_1d {
        (1, ks[0] as usize)
    } else {
        (ks[0] as usize, ks.get(1).copied().unwrap_or(ks[0]) as usize)
    };
    let strides = node.attr_ints("strides");
    let (sh, sw) = if is_1d {
        (1, strides.and_then(|s| s.first()).copied().unwrap_or(1) as usize)
    } else {
        (
            strides.and_then(|s| s.first()).copied().unwrap_or(1) as usize,
            strides.and_then(|s| s.get(1)).copied().unwrap_or(1) as usize,
        )
    };
    let dilations = node.attr_ints("dilations");
    let (dh, dw) = if is_1d {
        (1, dilations.and_then(|s| s.first()).copied().unwrap_or(1) as usize)
    } else {
        (
            dilations.and_then(|s| s.first()).copied().unwrap_or(1) as usize,
            dilations.and_then(|s| s.get(1)).copied().unwrap_or(1) as usize,
        )
    };
    let pads = node.attr_ints("pads");
    let (pt_in, pl_in, pb_in, pr_in) = if is_1d {
        (
            0,
            pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            0,
            pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
        )
    } else {
        (
            pads.and_then(|p| p.first()).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(1)).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(2)).copied().unwrap_or(0) as usize,
            pads.and_then(|p| p.get(3)).copied().unwrap_or(0) as usize,
        )
    };
    let ceil_mode = node.attr_int("ceil_mode", 0) != 0;
    let count_include_pad = node.attr_int("count_include_pad", 0) != 0;
    let auto_pad = node.attr_str("auto_pad", "NOTSET");

    let (pad_top, _, out_h) = compute_pad_and_out(in_h, kh, sh, dh, pt_in, pb_in, auto_pad, ceil_mode)?;
    let (pad_left, _, out_w) = compute_pad_and_out(in_w, kw, sw, dw, pl_in, pr_in, auto_pad, ceil_mode)?;

    let xv_cow = as_f32_cow(x);
    let xv: &[f32] = &xv_cow;
    let in_plane = in_h * in_w;
    let out_plane = out_h * out_w;
    let mut out = vec![0.0f32; n * c * out_plane];

    if out_plane > 0 {
        let total_channels = n * c;
        let eff_kh_m1 = kh.saturating_sub(1).saturating_mul(dh);
        let eff_kw_m1 = kw.saturating_sub(1).saturating_mul(dw);
        let oh_full_start = pad_top.div_ceil(sh).min(out_h);
        let oh_full_end = if in_h + pad_top > eff_kh_m1 {
            (in_h + pad_top - eff_kh_m1).div_ceil(sh).min(out_h)
        } else {
            0
        };
        let ow_full_start = pad_left.div_ceil(sw).min(out_w);
        let ow_full_end = if in_w + pad_left > eff_kw_m1 {
            (in_w + pad_left - eff_kw_m1).div_ceil(sw).min(out_w)
        } else {
            0
        };
        let kernel_area = (kh * kw) as f64;

        let pool_border_pixel = |src: &[f32], oh: usize, ow: usize| -> f32 {
            match op {
                PoolOp::Max => {
                    let mut best = f32::NEG_INFINITY;
                    for kh_i in 0..kh {
                        let ih_s = (oh * sh + kh_i * dh) as isize - pad_top as isize;
                        if ih_s < 0 || ih_s >= in_h as isize {
                            continue;
                        }
                        let ih = ih_s as usize;
                        for kw_i in 0..kw {
                            let iw_s = (ow * sw + kw_i * dw) as isize - pad_left as isize;
                            if iw_s < 0 || iw_s >= in_w as isize {
                                continue;
                            }
                            let v = src[ih * in_w + iw_s as usize];
                            if v > best {
                                best = v;
                            }
                        }
                    }
                    best
                }
                PoolOp::Average => {
                    let mut sum = 0.0f64;
                    let mut valid_count = 0usize;
                    for kh_i in 0..kh {
                        let ih_s = (oh * sh + kh_i * dh) as isize - pad_top as isize;
                        if ih_s < 0 || ih_s >= in_h as isize {
                            continue;
                        }
                        let ih = ih_s as usize;
                        for kw_i in 0..kw {
                            let iw_s = (ow * sw + kw_i * dw) as isize - pad_left as isize;
                            if iw_s < 0 || iw_s >= in_w as isize {
                                continue;
                            }
                            sum += f64::from(src[ih * in_w + iw_s as usize]);
                            valid_count += 1;
                        }
                    }
                    let denom = if count_include_pad {
                        kernel_area
                    } else {
                        valid_count.max(1) as f64
                    };
                    (sum / denom) as f32
                }
            }
        };

        let pool_interior_pixel = |src: &[f32], oh: usize, ow: usize| -> f32 {
            let ih_base = oh * sh - pad_top;
            let iw_base = ow * sw - pad_left;
            match op {
                PoolOp::Max => {
                    let mut best = f32::NEG_INFINITY;
                    for kh_i in 0..kh {
                        let row = &src[(ih_base + kh_i * dh) * in_w..];
                        for kw_i in 0..kw {
                            let v = row[iw_base + kw_i * dw];
                            if v > best {
                                best = v;
                            }
                        }
                    }
                    best
                }
                PoolOp::Average => {
                    let mut sum = 0.0f64;
                    for kh_i in 0..kh {
                        let row = &src[(ih_base + kh_i * dh) * in_w..];
                        for kw_i in 0..kw {
                            sum += f64::from(row[iw_base + kw_i * dw]);
                        }
                    }
                    (sum / kernel_area) as f32
                }
            }
        };

        let run_channel = |ch_idx: usize, dst: &mut [f32]| {
            let src = &xv[ch_idx * in_plane..(ch_idx + 1) * in_plane];
            for oh in 0..out_h {
                let dst_row = &mut dst[oh * out_w..(oh + 1) * out_w];
                if oh >= oh_full_start && oh < oh_full_end && ow_full_start < ow_full_end {
                    for (ow, d) in dst_row.iter_mut().enumerate().take(ow_full_start) {
                        *d = pool_border_pixel(src, oh, ow);
                    }
                    for (ow, d) in dst_row
                        .iter_mut()
                        .enumerate()
                        .take(ow_full_end)
                        .skip(ow_full_start)
                    {
                        *d = pool_interior_pixel(src, oh, ow);
                    }
                    for (ow, d) in dst_row.iter_mut().enumerate().skip(ow_full_end) {
                        *d = pool_border_pixel(src, oh, ow);
                    }
                } else {
                    for (ow, d) in dst_row.iter_mut().enumerate() {
                        *d = pool_border_pixel(src, oh, ow);
                    }
                }
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        {
            let work = total_channels
                .saturating_mul(out_plane)
                .saturating_mul(kh * kw);
            if work >= 200_000 && total_channels >= 4 {
                out.par_chunks_mut(out_plane)
                    .enumerate()
                    .for_each(|(ch_idx, dst)| {
                        run_channel(ch_idx, dst);
                    });
            } else {
                for (ch_idx, dst) in out.chunks_mut(out_plane).enumerate() {
                    run_channel(ch_idx, dst);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = total_channels;
            for (ch_idx, dst) in out.chunks_mut(out_plane).enumerate() {
                run_channel(ch_idx, dst);
            }
        }
    }

    let out_shape = if is_1d {
        vec![n, c, out_w]
    } else {
        vec![n, c, out_h, out_w]
    };
    Ok(vec![Tensor::from_f32(out_shape, out)?])
}

fn op_global_avg_pool(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    if x.shape.len() < 2 {
        return Err(OnnxError::InvalidInput(format!(
            "GlobalAveragePool: rank {} < 2",
            x.shape.len()
        )));
    }
    let n = x.shape[0];
    let c = x.shape[1];
    let spatial: usize = x.shape[2..].iter().product();
    let xv = as_f32_cow(x);

    let mut out = vec![0.0f32; n * c];
    let inv = 1.0 / (spatial.max(1) as f64);
    for bi in 0..n {
        for ch in 0..c {
            let start = (bi * c + ch) * spatial;
            let mut sum = 0.0f64;
            for &v in &xv[start..start + spatial] {
                sum += f64::from(v);
            }
            out[bi * c + ch] = (sum * inv) as f32;
        }
    }

    let mut out_shape = vec![1usize; x.shape.len()];
    out_shape[0] = n;
    out_shape[1] = c;
    Ok(vec![Tensor::from_f32(out_shape, out)?])
}

fn map_resize_coord(
    x_resized: usize,
    in_size: usize,
    out_size: usize,
    scale: f64,
    coord_mode: &str,
) -> f64 {
    let x = x_resized as f64;
    match coord_mode {
        "asymmetric" => x / scale,
        "align_corners" => {
            if out_size > 1 {
                x * ((in_size - 1) as f64) / ((out_size - 1) as f64)
            } else {
                0.0
            }
        }
        "pytorch_half_pixel" => {
            if out_size > 1 {
                (x + 0.5) / scale - 0.5
            } else {
                0.0
            }
        }
        "tf_half_pixel_for_nn" => (x + 0.5) / scale,
        // Default: "half_pixel"
        _ => (x + 0.5) / scale - 0.5,
    }
}

fn apply_nearest_mode(x_orig: f64, in_size: usize, nearest_mode: &str) -> usize {
    let idx = match nearest_mode {
        "floor" => x_orig.floor(),
        "ceil" => x_orig.ceil(),
        "round_prefer_ceil" => (x_orig + 0.5).floor(),
        // Default: "round_prefer_floor"
        _ => (x_orig - 0.5).ceil(),
    };
    (idx as isize).clamp(0, (in_size.saturating_sub(1)) as isize) as usize
}

fn op_resize(node: &OnnxNode, inputs: &[Option<&Tensor>]) -> OnnxResult<Vec<Tensor>> {
    let x = req_input(node, inputs, 0)?;
    let rank = x.shape.len();
    let mode = node.attr_str("mode", "nearest");
    let coord_mode = node.attr_str("coordinate_transformation_mode", "half_pixel");
    let nearest_mode = node.attr_str("nearest_mode", "round_prefer_floor");

    // Opset 10 has (X, scales); opset 11+ has (X, roi?, scales?, sizes?).
    let (scales_opt, sizes_opt) = if inputs.len() == 2 {
        (opt_input(inputs, 1), None)
    } else {
        (opt_input(inputs, 2), opt_input(inputs, 3))
    };

    let (out_shape, scales): (Vec<usize>, Vec<f64>) = if let Some(sz) = sizes_opt
        && !sz.is_empty()
    {
        let dims: Vec<usize> = sz
            .to_i64_vec()
            .into_iter()
            .map(|d| {
                usize::try_from(d)
                    .map_err(|_| OnnxError::InvalidInput(format!("Resize: negative size {d}")))
            })
            .collect::<OnnxResult<_>>()?;
        if dims.len() != rank {
            return Err(OnnxError::InvalidInput(format!(
                "Resize: sizes len {} != rank {rank}",
                dims.len()
            )));
        }
        let sc: Vec<f64> = dims
            .iter()
            .zip(x.shape.iter())
            .map(|(&o, &i)| if i > 0 { o as f64 / i as f64 } else { 1.0 })
            .collect();
        (dims, sc)
    } else if let Some(sc_t) = scales_opt
        && !sc_t.is_empty()
    {
        let sc_raw = as_f32_cow(sc_t);
        let sc: Vec<f64> = sc_raw.iter().map(|&s| f64::from(s)).collect();
        if sc.len() != rank {
            return Err(OnnxError::InvalidInput(format!(
                "Resize: scales len {} != rank {rank}",
                sc.len()
            )));
        }
        let dims: Vec<usize> = x
            .shape
            .iter()
            .zip(sc.iter())
            .map(|(&i, &s)| ((i as f64) * s).floor().max(0.0) as usize)
            .collect();
        (dims, sc)
    } else {
        return Err(OnnxError::InvalidInput(
            "Resize: missing both scales and sizes".to_owned(),
        ));
    };

    let out_numel = numel_checked(&out_shape)?;
    if out_numel == 0 {
        return Ok(vec![Tensor::from_f32(out_shape, Vec::new())?]);
    }

    let xv = as_f32_cow(x);

    match mode {
        "nearest" => {
            // Precompute nearest source index along each axis.
            let axis_maps: Vec<Vec<usize>> = (0..rank)
                .map(|d| {
                    (0..out_shape[d])
                        .map(|o| {
                            if x.shape[d] == out_shape[d] {
                                o
                            } else {
                                let orig = map_resize_coord(
                                    o,
                                    x.shape[d],
                                    out_shape[d],
                                    scales[d],
                                    coord_mode,
                                );
                                apply_nearest_mode(orig, x.shape[d], nearest_mode)
                            }
                        })
                        .collect()
                })
                .collect();

            if rank == 4 && x.shape[0] == out_shape[0] && x.shape[1] == out_shape[1] {
                let (n, c, in_h, in_w) = (x.shape[0], x.shape[1], x.shape[2], x.shape[3]);
                let (out_h, out_w) = (out_shape[2], out_shape[3]);
                let y_map = &axis_maps[2];
                let x_map = &axis_maps[3];
                let mut out = vec![0.0f32; out_numel];
                for bi in 0..n {
                    for ch in 0..c {
                        let src = &xv[(bi * c + ch) * in_h * in_w..(bi * c + ch + 1) * in_h * in_w];
                        let dst = &mut out
                            [(bi * c + ch) * out_h * out_w..(bi * c + ch + 1) * out_h * out_w];
                        for (oh, &ih) in y_map.iter().enumerate() {
                            let s_row = &src[ih * in_w..(ih + 1) * in_w];
                            let d_row = &mut dst[oh * out_w..(oh + 1) * out_w];
                            for (ow, &iw) in x_map.iter().enumerate() {
                                d_row[ow] = s_row[iw];
                            }
                        }
                    }
                }
                return Ok(vec![Tensor::from_f32(out_shape, out)?]);
            }

            let src_strides = compute_strides(&x.shape);
            let mut out = Vec::with_capacity(out_numel);
            let mut coords = vec![0usize; rank];
            for _ in 0..out_numel {
                let mut src_idx = 0usize;
                for d in 0..rank {
                    src_idx += axis_maps[d][coords[d]] * src_strides[d];
                }
                out.push(xv[src_idx]);
                for d in (0..rank).rev() {
                    coords[d] += 1;
                    if coords[d] < out_shape[d] {
                        break;
                    }
                    coords[d] = 0;
                }
            }
            Ok(vec![Tensor::from_f32(out_shape, out)?])
        }
        "linear" => {
            if rank == 4 && x.shape[0] == out_shape[0] && x.shape[1] == out_shape[1] {
                let (n, c, in_h, in_w) = (x.shape[0], x.shape[1], x.shape[2], x.shape[3]);
                let (out_h, out_w) = (out_shape[2], out_shape[3]);

                let prep_axis = |in_len: usize, out_len: usize, sc: f64| -> Vec<(usize, usize, f32)> {
                    let max_i = in_len.saturating_sub(1);
                    (0..out_len)
                        .map(|o| {
                            let orig = map_resize_coord(o, in_len, out_len, sc, coord_mode)
                                .clamp(0.0, max_i as f64);
                            let i0 = orig.floor() as usize;
                            let i1 = (i0 + 1).min(max_i);
                            let t = (orig - i0 as f64) as f32;
                            (i0, i1, t)
                        })
                        .collect()
                };
                let y_tab = prep_axis(in_h, out_h, scales[2]);
                let x_tab = prep_axis(in_w, out_w, scales[3]);

                let mut out = vec![0.0f32; out_numel];
                for bi in 0..n {
                    for ch in 0..c {
                        let src = &xv[(bi * c + ch) * in_h * in_w..(bi * c + ch + 1) * in_h * in_w];
                        let dst = &mut out
                            [(bi * c + ch) * out_h * out_w..(bi * c + ch + 1) * out_h * out_w];
                        for (oh, &(y0, y1, dy)) in y_tab.iter().enumerate() {
                            let r0 = &src[y0 * in_w..(y0 + 1) * in_w];
                            let r1 = &src[y1 * in_w..(y1 + 1) * in_w];
                            let d_row = &mut dst[oh * out_w..(oh + 1) * out_w];
                            let wy0 = 1.0 - dy;
                            for (ow, &(x0, x1, dx)) in x_tab.iter().enumerate() {
                                let wx0 = 1.0 - dx;
                                let v0 = r0[x0] * wx0 + r0[x1] * dx;
                                let v1 = r1[x0] * wx0 + r1[x1] * dx;
                                d_row[ow] = v0 * wy0 + v1 * dy;
                            }
                        }
                    }
                }
                Ok(vec![Tensor::from_f32(out_shape, out)?])
            } else if rank == 3 && x.shape[0] == out_shape[0] && x.shape[1] == out_shape[1] {
                let (n, c, in_w) = (x.shape[0], x.shape[1], x.shape[2]);
                let out_w = out_shape[2];
                let max_i = in_w.saturating_sub(1);
                let x_tab: Vec<(usize, usize, f32)> = (0..out_w)
                    .map(|o| {
                        let orig = map_resize_coord(o, in_w, out_w, scales[2], coord_mode)
                            .clamp(0.0, max_i as f64);
                        let i0 = orig.floor() as usize;
                        let i1 = (i0 + 1).min(max_i);
                        let t = (orig - i0 as f64) as f32;
                        (i0, i1, t)
                    })
                    .collect();
                let mut out = vec![0.0f32; out_numel];
                for bi in 0..n {
                    for ch in 0..c {
                        let src = &xv[(bi * c + ch) * in_w..(bi * c + ch + 1) * in_w];
                        let dst = &mut out[(bi * c + ch) * out_w..(bi * c + ch + 1) * out_w];
                        for (ow, &(x0, x1, dx)) in x_tab.iter().enumerate() {
                            dst[ow] = src[x0] * (1.0 - dx) + src[x1] * dx;
                        }
                    }
                }
                Ok(vec![Tensor::from_f32(out_shape, out)?])
            } else {
                Err(OnnxError::UnsupportedOp {
                    op: "Resize".to_owned(),
                    detail: format!(
                        "linear Resize only supports spatial resize on 3-D/4-D tensors (got {:?} -> {:?})",
                        x.shape, out_shape
                    ),
                })
            }
        }
        other => Err(OnnxError::UnsupportedOp {
            op: "Resize".to_owned(),
            detail: format!("unsupported resize mode '{other}'"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_node(op: &str, attrs: Vec<(&str, OnnxAttr)>) -> OnnxNode {
        OnnxNode {
            op_type: op.to_owned(),
            name: format!("test_{op}"),
            inputs: Vec::new(),
            outputs: vec!["y".to_owned()],
            attrs: attrs
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        }
    }

    #[test]
    fn erf_accuracy() {
        assert!((erf_f32(0.0) - 0.0).abs() < 1e-6);
        assert!((erf_f32(1.0) - 0.842_700_8).abs() < 1e-6);
        assert!((erf_f32(-1.0) + 0.842_700_8).abs() < 1e-6);
        assert!((erf_f32(2.0) - 0.995_322_3).abs() < 1e-6);
    }

    #[test]
    fn matmul_and_softmax_basic() {
        let a = Tensor::from_f32(vec![2, 3], vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        let b = Tensor::from_f32(vec![3, 2], vec![7.0, 8.0, 9.0, 10.0, 11.0, 12.0]).unwrap();
        let mm = eval_node_cpu(&make_node("MatMul", vec![]), &[Some(&a), Some(&b)]).unwrap();
        assert_eq!(mm[0].shape, vec![2, 2]);
        assert_eq!(mm[0].as_f32().unwrap(), &[58.0, 64.0, 139.0, 154.0]);

        let sm_in = Tensor::from_f32(vec![1, 3], vec![1.0, 2.0, 3.0]).unwrap();
        let sm = eval_node_cpu(&make_node("Softmax", vec![]), &[Some(&sm_in)]).unwrap();
        let sum: f32 = sm[0].as_f32().unwrap().iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
    }

    #[test]
    fn conv_2d_basic() {
        let x = Tensor::from_f32(vec![1, 1, 3, 3], vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]).unwrap();
        let w = Tensor::from_f32(vec![1, 1, 2, 2], vec![1.0, 0.0, 0.0, 1.0]).unwrap();
        let b = Tensor::from_f32(vec![1], vec![0.5]).unwrap();
        let out = eval_node_cpu(&make_node("Conv", vec![]), &[Some(&x), Some(&w), Some(&b)]).unwrap();
        assert_eq!(out[0].shape, vec![1, 1, 2, 2]);
        assert_eq!(out[0].as_f32().unwrap(), &[6.5, 8.5, 12.5, 14.5]);
    }
}
