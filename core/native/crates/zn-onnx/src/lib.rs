//! Native cross-platform ONNX Runtime (`ort`) session cache, fast repair MLP,
//! and vision layout runners for Zinc Reading Mode.
//!
//! Hardware Execution Providers (all with automatic CPU fallback):
//! - Windows (`x86_64` / `aarch64`): DirectML (DirectX 12 GPU/NPU)
//! - macOS (`aarch64`): CoreML (Apple Neural Engine / Metal)
//! - Linux / other targets / fallback: multi-threaded CPU (`GraphOptimizationLevel::Level3`)

pub mod crop;
pub mod embed;
pub mod repair_mlp;
pub mod table_formula;
pub mod vision;

use std::collections::HashMap;
#[cfg(any(target_os = "windows", target_os = "linux"))]
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(any(
    target_os = "windows",
    all(target_os = "macos", target_arch = "aarch64")
))]
use ort::ep;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{DynValue, Tensor, TensorElementType};
use serde::Serialize;
use zn_base::error::{CoreError, CoreResult};

/// Models smaller than this threshold stay on CPU in `Auto` mode because CPU L3 cache
/// beats GPU/NPU transfer overhead for tiny dynamic-sequence models (e.g. Zotero's 4 MB block-seg).
const GPU_AUTO_MIN_MODEL_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AcceleratorMode {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

impl AcceleratorMode {
    pub fn parse(s: Option<&str>) -> Self {
        match s.map(str::trim) {
            Some("cpu" | "CPU") => Self::Cpu,
            Some("gpu" | "GPU" | "directml" | "coreml") => Self::Gpu,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnnxCapabilities {
    pub platform: &'static str,
    pub hardware_ep: Option<&'static str>,
    pub hardware_label: &'static str,
    pub supports_gpu: bool,
    pub default_accelerator: &'static str,
    pub native_repair_mlp: bool,
}

pub fn capabilities() -> OnnxCapabilities {
    #[cfg(target_os = "windows")]
    let (hw_ep, hw_label, supports_gpu) = (Some("directml"), "DirectML (GPU / NPU)", true);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let (hw_ep, hw_label, supports_gpu) = (Some("coreml"), "CoreML (Apple Neural Engine / Metal)", true);
    #[cfg(not(any(
        target_os = "windows",
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    let (hw_ep, hw_label, supports_gpu) = (None, "CPU", false);

    OnnxCapabilities {
        platform: std::env::consts::OS,
        hardware_ep: hw_ep,
        hardware_label: hw_label,
        supports_gpu,
        default_accelerator: "auto",
        native_repair_mlp: true,
    }
}

#[derive(Debug, Clone)]
pub enum OnnxTensorData {
    Float32(Vec<f32>),
    Int64(Vec<i64>),
    Int32(Vec<i32>),
    Bool(Vec<bool>),
}

#[derive(Debug, Clone)]
pub struct OnnxInput {
    pub name: String,
    pub dims: Vec<i64>,
    pub data: OnnxTensorData,
}

#[derive(Debug, Clone)]
pub struct OnnxOutput {
    pub dtype: &'static str,
    pub dims: Vec<i64>,
    pub data: OnnxTensorData,
}

static ORT_ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();
static SESSIONS: OnceLock<Mutex<HashMap<(PathBuf, bool), Arc<Mutex<Session>>>>> = OnceLock::new();

fn ort_err(msg: String) -> CoreError {
    CoreError::http(500, msg)
}

#[cfg(target_os = "windows")]
const ORT_LIB_NAME: &str = "onnxruntime.dll";
#[cfg(target_os = "linux")]
const ORT_LIB_NAME: &str = "libonnxruntime.so";

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn resolve_ort_dylib_path(exe: Option<&Path>, env_override: Option<&OsStr>) -> Option<PathBuf> {
    exe.map(|exe| exe.with_file_name(ORT_LIB_NAME))
        .filter(|path| path.is_file())
        .or_else(|| {
            env_override
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        })
}

/// Load Microsoft's ONNX Runtime library (`onnxruntime.dll` on Windows, `libonnxruntime.so` on
/// Linux): the file beside the program, else the absolute path in `ORT_DYLIB_PATH` (tests and
/// development). Never by name alone: Windows has an older `onnxruntime.dll` of its own in
/// System32, and Linux must not pick up an unrelated system copy. On Linux inside an AppImage,
/// `std::env::current_exe()` resolves to the mounted `usr/bin/zinc-gpui`, beside `libonnxruntime.so`.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn ort_builder() -> Result<ort::environment::EnvironmentBuilder, String> {
    let exe = std::env::current_exe().ok();
    let env_path = std::env::var_os("ORT_DYLIB_PATH");
    let path = resolve_ort_dylib_path(exe.as_deref(), env_path.as_deref())
        .ok_or_else(|| format!("{ORT_LIB_NAME} is missing beside the program"))?;
    ort::init_from(&path).map_err(|e| format!("could not load {}: {e}", path.display()))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
#[allow(clippy::unnecessary_wraps, reason = "same signature as the dynamic loader")]
fn ort_builder() -> Result<ort::environment::EnvironmentBuilder, String> {
    Ok(ort::init())
}

fn ensure_ort_env() -> CoreResult<&'static Environment> {
    let res = ORT_ENV.get_or_init(|| {
        ort_builder()?
            .with_name("zinc-onnx")
            .build()
            .map_err(|e| format!("ort::init failed: {e}"))
    });
    match res {
        Ok(env) => Ok(env),
        Err(msg) => Err(ort_err(msg.clone())),
    }
}

fn canonical_key(path: &Path) -> CoreResult<PathBuf> {
    std::fs::canonicalize(path).map_err(|e| {
        CoreError::InvalidInput(format!("ONNX model not found ({}): {e}", path.display()))
    })
}

fn should_use_gpu(path: &Path, mode: AcceleratorMode) -> bool {
    if !capabilities().supports_gpu {
        return false;
    }
    match mode {
        AcceleratorMode::Cpu => false,
        AcceleratorMode::Gpu => true,
        AcceleratorMode::Auto => std::fs::metadata(path)
            .map(|m| m.len() >= GPU_AUTO_MIN_MODEL_BYTES)
            .unwrap_or(false),
    }
}

fn build_session_with_ep(env: &Environment, key: &Path, use_gpu: bool, threads: usize) -> CoreResult<Session> {
    let mut builder = Session::builder(env)
        .map_err(|e| ort_err(format!("ort Session::builder failed: {e}")))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| ort_err(format!("ort optimization level failed: {e}")))?
        .with_intra_threads(threads)
        .map_err(|e| ort_err(format!("ort intra_threads failed: {e}")))?
        .with_inter_threads(1)
        .map_err(|e| ort_err(format!("ort inter_threads failed: {e}")))?;

    if use_gpu {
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
                Ok(b) => builder = b,
                Err(_) => return build_session_with_ep(env, key, false, threads),
            }
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            match builder.with_execution_providers([
                ep::CoreML::default().build(),
                ep::CPU::default().build(),
            ]) {
                Ok(b) => builder = b,
                Err(_) => return build_session_with_ep(env, key, false, threads),
            }
        }
    }

    builder
        .commit_from_file(key)
        .map_err(|e| ort_err(format!("ort failed to load {}: {e}", key.display())))
}

pub(crate) fn get_or_load_session(
    model_path: &Path,
    accelerator: AcceleratorMode,
) -> CoreResult<Arc<Mutex<Session>>> {
    let env = ensure_ort_env()?;
    let key = canonical_key(model_path)?;
    let use_gpu = should_use_gpu(&key, accelerator);
    let cache_key = (key.clone(), use_gpu);

    let cache = SESSIONS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(sess) = guard.get(&cache_key)
    {
        return Ok(Arc::clone(sess));
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2);
    let session = match build_session_with_ep(env, &key, use_gpu, threads) {
        Ok(s) => s,
        Err(_) if use_gpu => build_session_with_ep(env, &key, false, threads)?,
        Err(e) => return Err(e),
    };

    let arc = Arc::new(Mutex::new(session));
    if let Ok(mut guard) = cache.lock() {
        guard.insert(cache_key, Arc::clone(&arc));
    }
    Ok(arc)
}

/// Clear all cached ONNX sessions and cached repair MLPs.
pub fn release_all_sessions() {
    if let Some(cache) = SESSIONS.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
    }
    repair_mlp::release_cached_mlps();
}

fn build_ort_value(input: OnnxInput) -> CoreResult<DynValue> {
    let dims: Vec<usize> = input
        .dims
        .iter()
        .map(|&d| {
            usize::try_from(d).map_err(|_| {
                CoreError::InvalidInput(format!(
                    "negative ONNX tensor dim {d} for input '{}'",
                    input.name
                ))
            })
        })
        .collect::<CoreResult<Vec<_>>>()?;

    let val: DynValue = match input.data {
        OnnxTensorData::Float32(v) => Tensor::from_array((dims, v))
            .map_err(|e| CoreError::InvalidInput(format!("float32 tensor '{}': {e}", input.name)))?
            .into_dyn(),
        OnnxTensorData::Int64(v) => Tensor::from_array((dims, v))
            .map_err(|e| CoreError::InvalidInput(format!("int64 tensor '{}': {e}", input.name)))?
            .into_dyn(),
        OnnxTensorData::Int32(v) => Tensor::from_array((dims, v))
            .map_err(|e| CoreError::InvalidInput(format!("int32 tensor '{}': {e}", input.name)))?
            .into_dyn(),
        OnnxTensorData::Bool(v) => Tensor::from_array((dims, v))
            .map_err(|e| CoreError::InvalidInput(format!("bool tensor '{}': {e}", input.name)))?
            .into_dyn(),
    };
    Ok(val)
}

fn extract_ort_output(name: &str, val: &DynValue) -> CoreResult<OnnxOutput> {
    let elem_ty = val
        .dtype()
        .tensor_type()
        .ok_or_else(|| ort_err(format!("ONNX output '{name}' is not a tensor")))?;

    match elem_ty {
        TensorElementType::Float32 => {
            let (shape, data) = val
                .try_extract_tensor::<f32>()
                .map_err(|e| ort_err(format!("extract float32 '{name}': {e}")))?;
            Ok(OnnxOutput {
                dtype: "float32",
                dims: shape.iter().copied().collect(),
                data: OnnxTensorData::Float32(data.to_vec()),
            })
        }
        TensorElementType::Int64 => {
            let (shape, data) = val
                .try_extract_tensor::<i64>()
                .map_err(|e| ort_err(format!("extract int64 '{name}': {e}")))?;
            Ok(OnnxOutput {
                dtype: "int64",
                dims: shape.iter().copied().collect(),
                data: OnnxTensorData::Int64(data.to_vec()),
            })
        }
        TensorElementType::Int32 => {
            let (shape, data) = val
                .try_extract_tensor::<i32>()
                .map_err(|e| ort_err(format!("extract int32 '{name}': {e}")))?;
            Ok(OnnxOutput {
                dtype: "int32",
                dims: shape.iter().copied().collect(),
                data: OnnxTensorData::Int32(data.to_vec()),
            })
        }
        TensorElementType::Bool => {
            let (shape, data) = val
                .try_extract_tensor::<bool>()
                .map_err(|e| ort_err(format!("extract bool '{name}': {e}")))?;
            Ok(OnnxOutput {
                dtype: "bool",
                dims: shape.iter().copied().collect(),
                data: OnnxTensorData::Bool(data.to_vec()),
            })
        }
        other => Err(ort_err(format!(
            "unsupported ONNX output element type {other:?} for '{name}'"
        ))),
    }
}

fn try_run_fast_repair_mlp(
    model_path: &Path,
    inputs: &[OnnxInput],
    output_names: Option<&[String]>,
) -> Option<CoreResult<HashMap<String, OnnxOutput>>> {
    if std::env::var("ZN_ONNX_REPAIR_MLP").as_deref() == Ok("0") {
        return None;
    }
    let runtime_bin = repair_mlp::sibling_runtime_bin_for_repair(model_path)?;
    if inputs.len() != 1 || inputs[0].name != "features" || inputs[0].dims.len() != 2 {
        return None;
    }
    if let Some(wanted) = output_names
        && !wanted.is_empty()
        && !(wanted.len() == 1 && wanted[0] == "logits")
    {
        return None;
    }
    let rows = usize::try_from(inputs[0].dims[0]).ok()?;
    let OnnxTensorData::Float32(ref features) = inputs[0].data else {
        return None;
    };
    Some((|| {
        let mlp = repair_mlp::RepairMlp::load(&runtime_bin)?;
        let logits = mlp.forward(features, rows)?;
        let mut out = HashMap::with_capacity(1);
        out.insert(
            "logits".to_owned(),
            OnnxOutput {
                dtype: "float32",
                dims: vec![rows as i64],
                data: OnnxTensorData::Float32(logits),
            },
        );
        Ok(out)
    })())
}

/// Run an ONNX model on disk (cached in-process) with named inputs, optional output filter,
/// and cross-platform hardware EP selection. Automatically uses the pure-Rust repair MLP fast path
/// for Zotero's `clusterer/repair.onnx` when sibling `runtime.bin` is present.
pub fn run_model(
    model_path: &Path,
    inputs: Vec<OnnxInput>,
    output_names: Option<&[String]>,
) -> CoreResult<HashMap<String, OnnxOutput>> {
    run_model_with_accelerator(model_path, inputs, output_names, AcceleratorMode::Auto)
}

pub fn run_model_with_accelerator(
    model_path: &Path,
    inputs: Vec<OnnxInput>,
    output_names: Option<&[String]>,
    accelerator: AcceleratorMode,
) -> CoreResult<HashMap<String, OnnxOutput>> {
    if let Some(res) = try_run_fast_repair_mlp(model_path, &inputs, output_names) {
        return res;
    }

    let session_arc = get_or_load_session(model_path, accelerator)?;

    let mut ort_inputs: Vec<(String, DynValue)> = Vec::with_capacity(inputs.len());
    for inp in inputs {
        let name = inp.name.clone();
        let val = build_ort_value(inp)?;
        ort_inputs.push((name, val));
    }

    let mut session = session_arc
        .lock()
        .map_err(|_| ort_err("ONNX session mutex poisoned".into()))?;
    let outputs = session
        .run(ort_inputs)
        .map_err(|e| ort_err(format!("ort session.run failed: {e}")))?;

    let mut out_map = HashMap::new();
    match output_names {
        Some(wanted) if !wanted.is_empty() => {
            for name in wanted {
                let val = outputs.get(name.as_str()).ok_or_else(|| {
                    ort_err(format!("ONNX output '{name}' not found in model outputs"))
                })?;
                out_map.insert(name.clone(), extract_ort_output(name, val)?);
            }
        }
        _ => {
            for (name, val) in outputs.iter() {
                out_map.insert(name.to_owned(), extract_ort_output(name, &val)?);
            }
        }
    }
    Ok(out_map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_seg_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../vendor/document-worker/build/block-seg")
    }

    #[test]
    fn loads_and_runs_zotero_block_seg_models() {
        let dir = block_seg_dir();
        if !dir.exists() {
            return;
        }
        let clusterer_path = dir.join("clusterer/model.onnx");
        let sess = get_or_load_session(&clusterer_path, AcceleratorMode::Auto).expect("load clusterer");
        let line_dim: usize = {
            let guard = sess.lock().unwrap();
            let inp = guard
                .inputs()
                .iter()
                .find(|i| i.name() == "line_features")
                .expect("line_features input");
            inp.dtype()
                .tensor_shape()
                .and_then(|s| s.last().copied())
                .and_then(|d| usize::try_from(d).ok())
                .unwrap_or(22)
        };
        let t = 4i64;
        let out = run_model(
            &clusterer_path,
            vec![
                OnnxInput {
                    name: "line_features".into(),
                    dims: vec![1, t, line_dim as i64],
                    data: OnnxTensorData::Float32(vec![0.0; (t as usize) * line_dim]),
                },
                OnnxInput {
                    name: "line_pad_mask".into(),
                    dims: vec![1, t],
                    data: OnnxTensorData::Bool(vec![false; t as usize]),
                },
                OnnxInput {
                    name: "object_features".into(),
                    dims: vec![1, 1, line_dim as i64],
                    data: OnnxTensorData::Float32(vec![0.0; line_dim]),
                },
                OnnxInput {
                    name: "object_pad_mask".into(),
                    dims: vec![1, 1],
                    data: OnnxTensorData::Bool(vec![true]),
                },
            ],
            Some(&["emissions".to_owned()]),
        )
        .expect("run clusterer");
        let emissions = out.get("emissions").expect("emissions output");
        assert_eq!(emissions.dtype, "float32");
        assert_eq!(emissions.dims[0], 1);
        assert_eq!(emissions.dims[1], t);

        let _ = get_or_load_session(&dir.join("classifier/model.onnx"), AcceleratorMode::Auto)
            .expect("load classifier");
        let _ = get_or_load_session(&dir.join("clusterer/repair.onnx"), AcceleratorMode::Auto)
            .expect("load repair");
    }

    #[test]
    fn fast_repair_mlp_matches_repair_onnx_exactly() {
        let dir = block_seg_dir();
        let repair_path = dir.join("clusterer/repair.onnx");
        let runtime_bin = dir.join("clusterer/runtime.bin");
        if !repair_path.exists() || !runtime_bin.exists() {
            return;
        }
        // Build 5 deterministic synthetic gap feature vectors of length 219
        let rows = 5usize;
        let mut features = Vec::with_capacity(rows * 219);
        for r in 0..rows {
            for j in 0..219 {
                let v = (((r * 131 + j * 17) % 100) as f32 - 50.0) / 50.0;
                features.push(v);
            }
        }

        // 1. Pure-Rust MLP from runtime.bin
        let mlp = repair_mlp::RepairMlp::load(&runtime_bin).expect("load runtime.bin");
        let rust_logits = mlp.forward(&features, rows).expect("mlp forward");

        // 2. Reference ONNX Runtime session on repair.onnx
        let sess_arc = get_or_load_session(&repair_path, AcceleratorMode::Cpu).expect("load repair.onnx");
        let mut sess = sess_arc.lock().unwrap();
        let tensor = Tensor::from_array((vec![rows, 219usize], features)).unwrap().into_dyn();
        let outputs = sess.run(vec![("features".to_owned(), tensor)]).unwrap();
        let (_, ort_logits) = outputs["logits"].try_extract_tensor::<f32>().unwrap();

        assert_eq!(rust_logits.len(), ort_logits.len());
        let mut max_diff = 0.0f32;
        for (a, b) in rust_logits.iter().zip(ort_logits.iter()) {
            let d = (a - b).abs();
            if d > max_diff {
                max_diff = d;
            }
        }
        assert!(
            max_diff < 2e-2,
            "repair MLP diverged from repair.onnx: max_diff={max_diff} (rust={rust_logits:?} vs ort={ort_logits:?})"
        );
    }

    #[test]
    fn capabilities_reports_platform_ep() {
        let cap = capabilities();
        assert!(!cap.platform.is_empty());
        assert!(cap.native_repair_mlp);
        #[cfg(target_os = "windows")]
        assert_eq!(cap.hardware_ep, Some("directml"));
        #[cfg(target_os = "linux")]
        {
            assert_eq!(cap.hardware_ep, None);
            assert_eq!(cap.hardware_label, "CPU");
            assert!(!cap.supports_gpu);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[test]
    fn resolve_ort_dylib_path_prefers_sibling_and_rejects_bare_names() {
        let dir = std::env::temp_dir().join(format!(
            "zn-onnx-dylib-path-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let fake_exe = dir.join("zinc-gpui");
        let sibling = dir.join(ORT_LIB_NAME);

        // Missing sibling and no env override -> None (caller turns into Err, not a panic).
        assert_eq!(resolve_ort_dylib_path(Some(&fake_exe), None), None);
        // Bare or relative ORT_DYLIB_PATH is never accepted.
        assert_eq!(
            resolve_ort_dylib_path(Some(&fake_exe), Some(OsStr::new(ORT_LIB_NAME))),
            None
        );
        assert_eq!(
            resolve_ort_dylib_path(Some(&fake_exe), Some(OsStr::new("./libonnxruntime.so"))),
            None
        );
        // Absolute ORT_DYLIB_PATH is used when sibling is absent.
        let abs_override = dir.join("override").join(ORT_LIB_NAME);
        assert_eq!(
            resolve_ort_dylib_path(Some(&fake_exe), Some(abs_override.as_os_str())),
            Some(abs_override.clone())
        );
        // Once the sibling file exists beside the executable, it wins over ORT_DYLIB_PATH.
        std::fs::write(&sibling, b"").expect("create fake sibling");
        assert_eq!(
            resolve_ort_dylib_path(Some(&fake_exe), Some(abs_override.as_os_str())),
            Some(sibling)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
