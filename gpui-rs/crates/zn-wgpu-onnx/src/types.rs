//! Shared IR, tensor types, and errors for `zn-wgpu-onnx`.

use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum OnnxError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("protobuf parse error: {0}")]
    Parse(String),
    #[error("unsupported ONNX op '{op}': {detail}")]
    UnsupportedOp { op: String, detail: String },
    #[error("invalid tensor or shape: {0}")]
    InvalidInput(String),
    #[error("GPU unavailable: {0}")]
    GpuUnavailable(String),
    #[error("runtime error: {0}")]
    Runtime(String),
}

pub type OnnxResult<T> = Result<T, OnnxError>;

/// ONNX TensorProto DataType codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DType {
    Float32,
    Int64,
    Int32,
    Bool,
    Uint8,
}

impl DType {
    pub fn from_onnx_code(code: i32) -> OnnxResult<Self> {
        match code {
            1 => Ok(Self::Float32),
            2 => Ok(Self::Uint8),
            6 => Ok(Self::Int32),
            7 => Ok(Self::Int64),
            9 => Ok(Self::Bool),
            10 => Ok(Self::Float32), // Float16 decoded to Float32 on load
            16 => Ok(Self::Float32), // BFloat16 decoded to Float32 on load
            other => Err(OnnxError::Parse(format!(
                "unsupported ONNX TensorProto data_type {other}"
            ))),
        }
    }
}

/// Typed host tensor data.
#[derive(Debug, Clone)]
pub enum TensorData {
    F32(Vec<f32>),
    I64(Vec<i64>),
    I32(Vec<i32>),
    Bool(Vec<bool>),
    U8(Vec<u8>),
}

/// Host-resident N-dimensional tensor.
#[derive(Debug, Clone)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: TensorData,
}

impl Tensor {
    pub fn from_f32(shape: Vec<usize>, data: Vec<f32>) -> OnnxResult<Self> {
        let expected = numel_checked(&shape)?;
        if data.len() != expected {
            return Err(OnnxError::InvalidInput(format!(
                "f32 tensor data len {} != shape {:?} ({expected})",
                data.len(),
                shape
            )));
        }
        Ok(Self {
            shape,
            data: TensorData::F32(data),
        })
    }

    pub fn from_i64(shape: Vec<usize>, data: Vec<i64>) -> OnnxResult<Self> {
        let expected = numel_checked(&shape)?;
        if data.len() != expected {
            return Err(OnnxError::InvalidInput(format!(
                "i64 tensor data len {} != shape {:?} ({expected})",
                data.len(),
                shape
            )));
        }
        Ok(Self {
            shape,
            data: TensorData::I64(data),
        })
    }

    pub fn from_i32(shape: Vec<usize>, data: Vec<i32>) -> OnnxResult<Self> {
        let expected = numel_checked(&shape)?;
        if data.len() != expected {
            return Err(OnnxError::InvalidInput(format!(
                "i32 tensor data len {} != shape {:?} ({expected})",
                data.len(),
                shape
            )));
        }
        Ok(Self {
            shape,
            data: TensorData::I32(data),
        })
    }

    pub fn from_bool(shape: Vec<usize>, data: Vec<bool>) -> OnnxResult<Self> {
        let expected = numel_checked(&shape)?;
        if data.len() != expected {
            return Err(OnnxError::InvalidInput(format!(
                "bool tensor data len {} != shape {:?} ({expected})",
                data.len(),
                shape
            )));
        }
        Ok(Self {
            shape,
            data: TensorData::Bool(data),
        })
    }

    pub fn from_u8(shape: Vec<usize>, data: Vec<u8>) -> OnnxResult<Self> {
        let expected = numel_checked(&shape)?;
        if data.len() != expected {
            return Err(OnnxError::InvalidInput(format!(
                "u8 tensor data len {} != shape {:?} ({expected})",
                data.len(),
                shape
            )));
        }
        Ok(Self {
            shape,
            data: TensorData::U8(data),
        })
    }

    pub fn dtype(&self) -> DType {
        match &self.data {
            TensorData::F32(_) => DType::Float32,
            TensorData::I64(_) => DType::Int64,
            TensorData::I32(_) => DType::Int32,
            TensorData::Bool(_) => DType::Bool,
            TensorData::U8(_) => DType::Uint8,
        }
    }

    pub fn len(&self) -> usize {
        match &self.data {
            TensorData::F32(v) => v.len(),
            TensorData::I64(v) => v.len(),
            TensorData::I32(v) => v.len(),
            TensorData::Bool(v) => v.len(),
            TensorData::U8(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn as_f32(&self) -> OnnxResult<&[f32]> {
        match &self.data {
            TensorData::F32(v) => Ok(v.as_slice()),
            other => Err(OnnxError::InvalidInput(format!(
                "expected f32 tensor, got {:?}",
                std::mem::discriminant(other)
            ))),
        }
    }

    pub fn to_f32_vec(&self) -> Vec<f32> {
        match &self.data {
            TensorData::F32(v) => v.clone(),
            TensorData::I64(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::I32(v) => v.iter().map(|&x| x as f32).collect(),
            TensorData::Bool(v) => v.iter().map(|&b| if b { 1.0 } else { 0.0 }).collect(),
            TensorData::U8(v) => v.iter().map(|&x| f32::from(x)).collect(),
        }
    }

    pub fn to_i64_vec(&self) -> Vec<i64> {
        match &self.data {
            TensorData::I64(v) => v.clone(),
            TensorData::I32(v) => v.iter().map(|&x| i64::from(x)).collect(),
            TensorData::F32(v) => v.iter().map(|&x| x as i64).collect(),
            TensorData::Bool(v) => v.iter().map(|&b| i64::from(b)).collect(),
            TensorData::U8(v) => v.iter().map(|&x| i64::from(x)).collect(),
        }
    }

    pub fn to_bool_vec(&self) -> Vec<bool> {
        match &self.data {
            TensorData::Bool(v) => v.clone(),
            TensorData::I64(v) => v.iter().map(|&x| x != 0).collect(),
            TensorData::I32(v) => v.iter().map(|&x| x != 0).collect(),
            TensorData::F32(v) => v.iter().map(|&x| x != 0.0).collect(),
            TensorData::U8(v) => v.iter().map(|&x| x != 0).collect(),
        }
    }
}

pub fn numel_checked(shape: &[usize]) -> OnnxResult<usize> {
    let mut acc = 1usize;
    for &d in shape {
        acc = acc
            .checked_mul(d)
            .ok_or_else(|| OnnxError::InvalidInput(format!("shape {shape:?} overflows usize")))?;
    }
    Ok(acc)
}

pub fn compute_strides(shape: &[usize]) -> Vec<usize> {
    let mut strides = vec![1usize; shape.len()];
    let mut s = 1usize;
    for i in (0..shape.len()).rev() {
        strides[i] = s;
        s = s.saturating_mul(shape[i]);
    }
    strides
}

pub fn broadcast_shape(a: &[usize], b: &[usize]) -> OnnxResult<Vec<usize>> {
    let rank = a.len().max(b.len());
    let mut out = vec![1usize; rank];
    for i in 0..rank {
        let da = if i + a.len() >= rank {
            a[i + a.len() - rank]
        } else {
            1
        };
        let db = if i + b.len() >= rank {
            b[i + b.len() - rank]
        } else {
            1
        };
        if da == db {
            out[i] = da;
        } else if da == 1 {
            out[i] = db;
        } else if db == 1 {
            out[i] = da;
        } else {
            return Err(OnnxError::InvalidInput(format!(
                "cannot broadcast shapes {a:?} and {b:?}"
            )));
        }
    }
    Ok(out)
}

/// ONNX node attribute value.
#[derive(Debug, Clone)]
pub enum OnnxAttr {
    Int(i64),
    Float(f32),
    String(String),
    Tensor(Tensor),
    Ints(Vec<i64>),
    Floats(Vec<f32>),
    Strings(Vec<String>),
}

/// Parsed ONNX operator node.
#[derive(Debug, Clone)]
pub struct OnnxNode {
    pub op_type: String,
    pub name: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub attrs: HashMap<String, OnnxAttr>,
}

impl OnnxNode {
    pub fn attr_int(&self, key: &str, default: i64) -> i64 {
        match self.attrs.get(key) {
            Some(OnnxAttr::Int(v)) => *v,
            _ => default,
        }
    }

    pub fn attr_float(&self, key: &str, default: f32) -> f32 {
        match self.attrs.get(key) {
            Some(OnnxAttr::Float(v)) => *v,
            _ => default,
        }
    }

    pub fn attr_str<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        match self.attrs.get(key) {
            Some(OnnxAttr::String(s)) => s.as_str(),
            _ => default,
        }
    }

    pub fn attr_ints(&self, key: &str) -> Option<&[i64]> {
        match self.attrs.get(key) {
            Some(OnnxAttr::Ints(v)) => Some(v.as_slice()),
            _ => None,
        }
    }

    pub fn attr_floats(&self, key: &str) -> Option<&[f32]> {
        match self.attrs.get(key) {
            Some(OnnxAttr::Floats(v)) => Some(v.as_slice()),
            _ => None,
        }
    }

    pub fn attr_tensor(&self, key: &str) -> Option<&Tensor> {
        match self.attrs.get(key) {
            Some(OnnxAttr::Tensor(t)) => Some(t),
            _ => None,
        }
    }
}

/// ValueInfo descriptor for graph inputs/outputs.
#[derive(Debug, Clone)]
pub struct ValueInfo {
    pub name: String,
    /// `None` for dynamic dimensions.
    pub dims: Vec<Option<usize>>,
}

/// Parsed ONNX computation graph.
#[derive(Debug, Clone)]
pub struct OnnxGraph {
    pub name: String,
    pub inputs: Vec<ValueInfo>,
    pub outputs: Vec<ValueInfo>,
    pub initializers: HashMap<String, Tensor>,
    pub nodes: Vec<OnnxNode>,
}

/// Execution preference for [`crate::WgpuOnnxSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionMode {
    /// Use `wgpu 30` hardware GPU when available, falling back automatically to CPU.
    #[default]
    Auto,
    /// Force pure-Rust CPU execution (useful as ground-truth parity oracle).
    CpuOnly,
}
