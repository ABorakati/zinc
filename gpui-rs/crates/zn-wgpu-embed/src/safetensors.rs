//! Zero-dependency, 100% safe-Rust SafeTensors reader supporting `BF16`, `F16`, and `F32`.
//!
//! Uses bounded `File` seek/read (never `mmap` `unsafe`) so the 197 MiB token embedding table
//! stays on disk / OS page cache with zero GPU VRAM allocation and zero SIGBUS risk.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;

use serde::Deserialize;

use crate::{EmbedError, EmbedResult};

/// Maximum accepted SafeTensors JSON header size (16 MiB).
const MAX_HEADER_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DType {
    F32,
    F16,
    BF16,
}

impl DType {
    fn parse(s: &str) -> EmbedResult<Self> {
        match s {
            "F32" => Ok(Self::F32),
            "F16" => Ok(Self::F16),
            "BF16" => Ok(Self::BF16),
            other => Err(EmbedError::InvalidModel(format!(
                "unsupported SafeTensors dtype '{other}'"
            ))),
        }
    }

    #[inline]
    pub const fn byte_size(self) -> usize {
        match self {
            Self::F32 => 4,
            Self::F16 | Self::BF16 => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TensorMeta {
    pub dtype: DType,
    pub shape: Vec<usize>,
    /// Absolute byte start inside the backing store (`data_start + offsets[0]`).
    pub abs_start: u64,
    /// Exact byte length (`offsets[1] - offsets[0]`).
    pub byte_len: usize,
}

#[derive(Deserialize)]
struct RawTensorEntry {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [u64; 2],
}

enum BackingStore {
    File(Mutex<File>),
    Memory(Vec<u8>),
}

/// SafeTensors archive exposing validated tensor metadata and on-demand slices.
pub struct SafeTensorsStore {
    store: BackingStore,
    tensors: HashMap<String, TensorMeta>,
}

impl SafeTensorsStore {
    /// Open and validate a `.safetensors` file on disk without loading tensor data into RAM.
    pub fn open_file(path: &Path) -> EmbedResult<Self> {
        let mut file = File::open(path)
            .map_err(|e| EmbedError::Io(format!("open {}: {e}", path.display())))?;
        let file_len = file
            .metadata()
            .map_err(|e| EmbedError::Io(format!("metadata {}: {e}", path.display())))?
            .len();
        let (header_bytes, data_start) = read_header_from_reader(&mut file, file_len)?;
        let tensors = parse_header(&header_bytes, data_start, file_len)?;
        Ok(Self {
            store: BackingStore::File(Mutex::new(file)),
            tensors,
        })
    }

    /// Validate an in-memory `.safetensors` byte buffer (primarily for unit tests).
    pub fn from_bytes(bytes: Vec<u8>) -> EmbedResult<Self> {
        let total_len = bytes.len() as u64;
        if total_len < 8 {
            return Err(EmbedError::InvalidModel(
                "SafeTensors buffer smaller than 8-byte header length".to_owned(),
            ));
        }
        let header_len = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        if header_len == 0 || header_len > MAX_HEADER_BYTES {
            return Err(EmbedError::InvalidModel(format!(
                "invalid SafeTensors header length: {header_len}"
            )));
        }
        let data_start = 8u64
            .checked_add(header_len)
            .ok_or_else(|| EmbedError::InvalidModel("SafeTensors header overflow".to_owned()))?;
        if data_start > total_len {
            return Err(EmbedError::InvalidModel(
                "SafeTensors header extends past end of buffer".to_owned(),
            ));
        }
        let tensors = parse_header(&bytes[8..data_start as usize], data_start, total_len)?;
        Ok(Self {
            store: BackingStore::Memory(bytes),
            tensors,
        })
    }

    pub fn meta(&self, name: &str) -> EmbedResult<&TensorMeta> {
        self.tensors
            .get(name)
            .ok_or_else(|| EmbedError::InvalidModel(format!("missing tensor '{name}'")))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.tensors.contains_key(name)
    }

    /// Read a full tensor and convert its elements to `f32`, validating its exact expected shape.
    pub fn read_tensor_f32(&self, name: &str, expected_shape: &[usize]) -> EmbedResult<Vec<f32>> {
        let meta = self.meta(name)?;
        if meta.shape.as_slice() != expected_shape {
            return Err(EmbedError::InvalidModel(format!(
                "tensor '{name}' shape mismatch: got {:?}, expected {expected_shape:?}",
                meta.shape
            )));
        }
        let mut raw = vec![0u8; meta.byte_len];
        self.read_exact_at(meta.abs_start, &mut raw)?;
        Ok(decode_slice_to_f32(&raw, meta.dtype))
    }

    /// Gather `[token_ids.len(), hidden_size]` embeddings directly from the backing store
    /// without loading the entire `[vocab_size, hidden_size]` table into RAM or VRAM.
    ///
    /// Deduplicates token IDs within the batch and reads rows in ascending byte-offset order
    /// for sequential OS page-cache locality.
    pub fn gather_token_embeddings_f32(
        &self,
        tensor_name: &str,
        vocab_size: usize,
        hidden_size: usize,
        token_ids: &[i64],
    ) -> EmbedResult<Vec<f32>> {
        let meta = self.meta(tensor_name)?;
        if meta.shape.as_slice() != [vocab_size, hidden_size] {
            return Err(EmbedError::InvalidModel(format!(
                "tensor '{tensor_name}' shape mismatch: got {:?}, expected [{vocab_size}, {hidden_size}]",
                meta.shape
            )));
        }
        let row_bytes = hidden_size
            .checked_mul(meta.dtype.byte_size())
            .ok_or_else(|| EmbedError::InvalidModel("embedding row byte size overflow".to_owned()))?;
        let out_len = token_ids
            .len()
            .checked_mul(hidden_size)
            .ok_or_else(|| EmbedError::InvalidInput("embedding batch length overflow".to_owned()))?;
        let mut out = vec![0.0f32; out_len];

        // Collect unique validated token IDs and sort them for sequential disk/page-cache reads.
        let mut unique_ids: Vec<usize> = Vec::with_capacity(token_ids.len());
        for &raw_id in token_ids {
            let id = usize::try_from(raw_id).map_err(|_| {
                EmbedError::InvalidInput(format!("negative token id {raw_id}"))
            })?;
            if id >= vocab_size {
                return Err(EmbedError::InvalidInput(format!(
                    "token id {id} out of range for vocab_size {vocab_size}"
                )));
            }
            unique_ids.push(id);
        }
        unique_ids.sort_unstable();
        unique_ids.dedup();

        let mut row_buf = vec![0u8; row_bytes];
        let mut decoded_cache: HashMap<usize, Vec<f32>> = HashMap::with_capacity(unique_ids.len());
        match &self.store {
            BackingStore::File(mutex) => {
                let mut file = mutex
                    .lock()
                    .map_err(|_| EmbedError::Runtime("SafeTensors file lock poisoned".to_owned()))?;
                for &id in &unique_ids {
                    let row_off = (id as u64)
                        .checked_mul(row_bytes as u64)
                        .and_then(|o| meta.abs_start.checked_add(o))
                        .ok_or_else(|| {
                            EmbedError::InvalidModel("embedding row offset overflow".to_owned())
                        })?;
                    file.seek(SeekFrom::Start(row_off))
                        .map_err(|e| EmbedError::Io(format!("seek token row {id}: {e}")))?;
                    file.read_exact(&mut row_buf)
                        .map_err(|e| EmbedError::Io(format!("read token row {id}: {e}")))?;
                    decoded_cache.insert(id, decode_slice_to_f32(&row_buf, meta.dtype));
                }
            }
            BackingStore::Memory(bytes) => {
                for &id in &unique_ids {
                    let start = (meta.abs_start as usize)
                        .checked_add(id.checked_mul(row_bytes).ok_or_else(|| {
                            EmbedError::InvalidModel("embedding row offset overflow".to_owned())
                        })?)
                        .ok_or_else(|| {
                            EmbedError::InvalidModel("embedding row offset overflow".to_owned())
                        })?;
                    let end = start.checked_add(row_bytes).ok_or_else(|| {
                        EmbedError::InvalidModel("embedding row end overflow".to_owned())
                    })?;
                    let slice = bytes.get(start..end).ok_or_else(|| {
                        EmbedError::InvalidModel(format!("token row {id} out of bounds"))
                    })?;
                    decoded_cache.insert(id, decode_slice_to_f32(slice, meta.dtype));
                }
            }
        }

        for (pos, &raw_id) in token_ids.iter().enumerate() {
            let id = raw_id as usize;
            if let Some(row) = decoded_cache.get(&id) {
                let dst = &mut out[pos * hidden_size..(pos + 1) * hidden_size];
                dst.copy_from_slice(row);
            }
        }

        Ok(out)
    }

    fn read_exact_at(&self, abs_start: u64, dst: &mut [u8]) -> EmbedResult<()> {
        match &self.store {
            BackingStore::File(mutex) => {
                let mut file = mutex
                    .lock()
                    .map_err(|_| EmbedError::Runtime("SafeTensors file lock poisoned".to_owned()))?;
                file.seek(SeekFrom::Start(abs_start))
                    .map_err(|e| EmbedError::Io(format!("seek SafeTensors offset {abs_start}: {e}")))?;
                file.read_exact(dst)
                    .map_err(|e| EmbedError::Io(format!("read SafeTensors bytes: {e}")))?;
                Ok(())
            }
            BackingStore::Memory(bytes) => {
                let start = usize::try_from(abs_start).map_err(|_| {
                    EmbedError::InvalidModel("SafeTensors offset exceeds usize".to_owned())
                })?;
                let end = start.checked_add(dst.len()).ok_or_else(|| {
                    EmbedError::InvalidModel("SafeTensors slice overflow".to_owned())
                })?;
                let slice = bytes.get(start..end).ok_or_else(|| {
                    EmbedError::InvalidModel("SafeTensors slice out of bounds".to_owned())
                })?;
                dst.copy_from_slice(slice);
                Ok(())
            }
        }
    }
}

fn read_header_from_reader<R: Read>(reader: &mut R, file_len: u64) -> EmbedResult<(Vec<u8>, u64)> {
    if file_len < 8 {
        return Err(EmbedError::InvalidModel(
            "SafeTensors file smaller than 8-byte header length".to_owned(),
        ));
    }
    let mut len_buf = [0u8; 8];
    reader
        .read_exact(&mut len_buf)
        .map_err(|e| EmbedError::Io(format!("read SafeTensors header length: {e}")))?;
    let header_len = u64::from_le_bytes(len_buf);
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(EmbedError::InvalidModel(format!(
            "invalid SafeTensors header length: {header_len}"
        )));
    }
    let data_start = 8u64
        .checked_add(header_len)
        .ok_or_else(|| EmbedError::InvalidModel("SafeTensors header length overflow".to_owned()))?;
    if data_start > file_len {
        return Err(EmbedError::InvalidModel(format!(
            "SafeTensors header ({data_start} bytes) exceeds file size ({file_len} bytes)"
        )));
    }
    let mut header_bytes = vec![0u8; header_len as usize];
    reader
        .read_exact(&mut header_bytes)
        .map_err(|e| EmbedError::Io(format!("read SafeTensors header JSON: {e}")))?;
    Ok((header_bytes, data_start))
}

fn parse_header(
    header_bytes: &[u8],
    data_start: u64,
    total_len: u64,
) -> EmbedResult<HashMap<String, TensorMeta>> {
    let root: serde_json::Value = serde_json::from_slice(header_bytes)
        .map_err(|e| EmbedError::InvalidModel(format!("parse SafeTensors header JSON: {e}")))?;
    let obj = root.as_object().ok_or_else(|| {
        EmbedError::InvalidModel("SafeTensors header root must be a JSON object".to_owned())
    })?;

    let mut out = HashMap::with_capacity(obj.len());
    for (name, val) in obj {
        if name == "__metadata__" {
            continue;
        }
        let raw: RawTensorEntry = serde_json::from_value(val.clone()).map_err(|e| {
            EmbedError::InvalidModel(format!("invalid SafeTensors entry '{name}': {e}"))
        })?;
        let dtype = DType::parse(&raw.dtype)?;
        let [start, end] = raw.data_offsets;
        if end < start {
            return Err(EmbedError::InvalidModel(format!(
                "tensor '{name}' has inverted offsets [{start}, {end}]"
            )));
        }
        let abs_start = data_start.checked_add(start).ok_or_else(|| {
            EmbedError::InvalidModel(format!("tensor '{name}' start offset overflow"))
        })?;
        let abs_end = data_start.checked_add(end).ok_or_else(|| {
            EmbedError::InvalidModel(format!("tensor '{name}' end offset overflow"))
        })?;
        if abs_end > total_len {
            return Err(EmbedError::InvalidModel(format!(
                "tensor '{name}' end ({abs_end}) exceeds file size ({total_len})"
            )));
        }
        let mut elem_count = 1usize;
        for &d in &raw.shape {
            elem_count = elem_count.checked_mul(d).ok_or_else(|| {
                EmbedError::InvalidModel(format!("tensor '{name}' shape overflow"))
            })?;
        }
        let expected_bytes = elem_count.checked_mul(dtype.byte_size()).ok_or_else(|| {
            EmbedError::InvalidModel(format!("tensor '{name}' byte length overflow"))
        })?;
        let actual_bytes = usize::try_from(end - start).map_err(|_| {
            EmbedError::InvalidModel(format!("tensor '{name}' byte length exceeds usize"))
        })?;
        if actual_bytes != expected_bytes {
            return Err(EmbedError::InvalidModel(format!(
                "tensor '{name}' byte size mismatch: offsets give {actual_bytes}, shape/dtype require {expected_bytes}"
            )));
        }
        out.insert(
            name.clone(),
            TensorMeta {
                dtype,
                shape: raw.shape,
                abs_start,
                byte_len: actual_bytes,
            },
        );
    }

    Ok(out)
}

#[inline]
pub fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

#[inline]
pub fn f32_to_bf16(v: f32) -> u16 {
    let bits = v.to_bits();
    // Round-to-nearest-even for clean synthetic test fixtures.
    let lsb = (bits >> 16) & 1;
    let rounding_bias = 0x7fffu32 + lsb;
    ((bits.wrapping_add(rounding_bias)) >> 16) as u16
}

#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = if (bits & 0x8000) != 0 { -1.0f32 } else { 1.0f32 };
    let exp = ((bits >> 10) & 0x1f) as i32;
    let mant = (bits & 0x03ff) as f32;
    if exp == 0 {
        sign * 2.0f32.powi(-14) * (mant / 1024.0)
    } else if exp == 31 {
        if mant == 0.0 {
            sign * f32::INFINITY
        } else {
            f32::NAN
        }
    } else {
        sign * 2.0f32.powi(exp - 15) * (1.0 + mant / 1024.0)
    }
}

fn decode_slice_to_f32(raw: &[u8], dtype: DType) -> Vec<f32> {
    match dtype {
        DType::F32 => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect(),
        DType::BF16 => raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| bf16_to_f32(u16::from_le_bytes(c)))
            .collect(),
        DType::F16 => raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| f16_to_f32(u16::from_le_bytes(c)))
            .collect(),
    }
}
