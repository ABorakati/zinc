//! Pure-Rust, zero-`unsafe` `wgpu 30` ONNX graph runtime for Zinc's local PP-OCRv6 scanned PDF
//! text recognition models (`det.onnx`, `rec.onnx`).
//!
//! Includes an exact pure-Rust CPU evaluator for shape/integer ops, headless fallback,
//! startup GPU-vs-CPU self-testing, and numerical parity verification.

#![forbid(unsafe_code)]

pub mod cpu_ops;
pub mod gpu_exec;
pub mod onnx_proto;
pub mod ppocr;
pub mod types;

pub use gpu_exec::WgpuOnnxSession;
pub use onnx_proto::{parse_onnx_bytes, parse_onnx_file};
pub use types::{
    DType, ExecutionMode, OnnxAttr, OnnxError, OnnxGraph, OnnxNode, OnnxResult, Tensor, TensorData,
    ValueInfo,
};
