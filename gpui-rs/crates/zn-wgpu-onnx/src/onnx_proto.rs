//! Pure-Rust, zero-`unsafe` protobuf wire decoder for ONNX `.onnx` (`ModelProto`) files.

use std::collections::HashMap;
use std::path::Path;

use crate::types::{
    OnnxAttr, OnnxError, OnnxGraph, OnnxNode, OnnxResult, Tensor, TensorData, ValueInfo,
};

/// Parse an ONNX model from a file on disk.
pub fn parse_onnx_file(path: &Path) -> OnnxResult<OnnxGraph> {
    let bytes = std::fs::read(path)
        .map_err(|e| OnnxError::Io(format!("failed to read {}: {e}", path.display())))?;
    parse_onnx_bytes(&bytes)
}

/// Parse an ONNX model from raw protobuf bytes (`ModelProto`).
pub fn parse_onnx_bytes(bytes: &[u8]) -> OnnxResult<OnnxGraph> {
    let mut reader = WireReader::new(bytes);
    let mut graph: Option<OnnxGraph> = None;

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (7, 2) => {
                let sub = reader.read_bytes()?;
                graph = Some(parse_graph_proto(sub)?);
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    graph.ok_or_else(|| OnnxError::Parse("ONNX ModelProto missing graph (field 7)".to_owned()))
}

struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn read_varint(&mut self) -> OnnxResult<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = *self
                .buf
                .get(self.pos)
                .ok_or_else(|| OnnxError::Parse("unexpected EOF reading varint".to_owned()))?;
            self.pos += 1;
            value |= u64::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err(OnnxError::Parse("varint exceeded 10 bytes".to_owned()))
    }

    fn read_tag(&mut self) -> OnnxResult<(u32, u8)> {
        let tag = self.read_varint()?;
        let wire_type = (tag & 0x07) as u8;
        let field_num = u32::try_from(tag >> 3)
            .map_err(|_| OnnxError::Parse(format!("protobuf field number overflow: {tag}")))?;
        if field_num == 0 {
            return Err(OnnxError::Parse("protobuf field number 0 is invalid".to_owned()));
        }
        Ok((field_num, wire_type))
    }

    fn read_bytes(&mut self) -> OnnxResult<&'a [u8]> {
        let len_u64 = self.read_varint()?;
        let len = usize::try_from(len_u64)
            .map_err(|_| OnnxError::Parse(format!("length-delimited field too large: {len_u64}")))?;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| OnnxError::Parse("length-delimited offset overflow".to_owned()))?;
        let slice = self.buf.get(self.pos..end).ok_or_else(|| {
            OnnxError::Parse(format!(
                "unexpected EOF: need {len} bytes at {}, buffer len {}",
                self.pos,
                self.buf.len()
            ))
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn read_string(&mut self) -> OnnxResult<String> {
        let raw = self.read_bytes()?;
        Ok(String::from_utf8_lossy(raw).into_owned())
    }

    fn read_fixed32(&mut self) -> OnnxResult<[u8; 4]> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| OnnxError::Parse("fixed32 offset overflow".to_owned()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| OnnxError::Parse("unexpected EOF reading fixed32".to_owned()))?;
        self.pos = end;
        let mut arr = [0u8; 4];
        arr.copy_from_slice(slice);
        Ok(arr)
    }

    fn read_fixed64(&mut self) -> OnnxResult<[u8; 8]> {
        let end = self
            .pos
            .checked_add(8)
            .ok_or_else(|| OnnxError::Parse("fixed64 offset overflow".to_owned()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| OnnxError::Parse("unexpected EOF reading fixed64".to_owned()))?;
        self.pos = end;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(slice);
        Ok(arr)
    }

    fn skip_field(&mut self, wire_type: u8) -> OnnxResult<()> {
        match wire_type {
            0 => {
                let _ = self.read_varint()?;
                Ok(())
            }
            1 => {
                let _ = self.read_fixed64()?;
                Ok(())
            }
            2 => {
                let _ = self.read_bytes()?;
                Ok(())
            }
            5 => {
                let _ = self.read_fixed32()?;
                Ok(())
            }
            other => Err(OnnxError::Parse(format!(
                "unsupported protobuf wire type {other}"
            ))),
        }
    }
}

fn parse_graph_proto(bytes: &[u8]) -> OnnxResult<OnnxGraph> {
    let mut reader = WireReader::new(bytes);
    let mut name = String::new();
    let mut nodes = Vec::new();
    let mut initializers = HashMap::new();
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 2) => {
                let sub = reader.read_bytes()?;
                nodes.push(parse_node_proto(sub)?);
            }
            (2, 2) => {
                name = reader.read_string()?;
            }
            (5, 2) => {
                let sub = reader.read_bytes()?;
                let (tensor_name, tensor) = parse_tensor_proto(sub)?;
                initializers.insert(tensor_name, tensor);
            }
            (11, 2) => {
                let sub = reader.read_bytes()?;
                inputs.push(parse_value_info_proto(sub)?);
            }
            (12, 2) => {
                let sub = reader.read_bytes()?;
                outputs.push(parse_value_info_proto(sub)?);
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(OnnxGraph {
        name,
        inputs,
        outputs,
        initializers,
        nodes,
    })
}

fn parse_node_proto(bytes: &[u8]) -> OnnxResult<OnnxNode> {
    let mut reader = WireReader::new(bytes);
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    let mut name = String::new();
    let mut op_type = String::new();
    let mut attrs = HashMap::new();

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 2) => inputs.push(reader.read_string()?),
            (2, 2) => outputs.push(reader.read_string()?),
            (3, 2) => name = reader.read_string()?,
            (4, 2) => op_type = reader.read_string()?,
            (5, 2) => {
                let sub = reader.read_bytes()?;
                if let Some((attr_name, attr_val)) = parse_attribute_proto(sub)? {
                    attrs.insert(attr_name, attr_val);
                }
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(OnnxNode {
        op_type,
        name,
        inputs,
        outputs,
        attrs,
    })
}

fn parse_attribute_proto(bytes: &[u8]) -> OnnxResult<Option<(String, OnnxAttr)>> {
    let mut reader = WireReader::new(bytes);
    let mut name = String::new();
    let mut attr_type: i32 = 0;

    let mut f_val: Option<f32> = None;
    let mut i_val: Option<i64> = None;
    let mut s_val: Option<String> = None;
    let mut t_val: Option<Tensor> = None;
    let mut floats_val: Vec<f32> = Vec::new();
    let mut has_floats = false;
    let mut ints_val: Vec<i64> = Vec::new();
    let mut has_ints = false;
    let mut strings_val: Vec<String> = Vec::new();
    let mut has_strings = false;

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 2) => name = reader.read_string()?,
            (2, 5) => f_val = Some(f32::from_le_bytes(reader.read_fixed32()?)),
            (3, 0) => i_val = Some(reader.read_varint()? as i64),
            (4, 2) => s_val = Some(reader.read_string()?),
            (5, 2) => {
                let sub = reader.read_bytes()?;
                let (_, tensor) = parse_tensor_proto(sub)?;
                t_val = Some(tensor);
            }
            (7, 5) => {
                has_floats = true;
                floats_val.push(f32::from_le_bytes(reader.read_fixed32()?));
            }
            (7, 2) => {
                has_floats = true;
                let packed = reader.read_bytes()?;
                read_packed_f32(packed, &mut floats_val)?;
            }
            (8, 0) => {
                has_ints = true;
                ints_val.push(reader.read_varint()? as i64);
            }
            (8, 2) => {
                has_ints = true;
                let packed = reader.read_bytes()?;
                read_packed_i64(packed, &mut ints_val)?;
            }
            (9, 2) => {
                has_strings = true;
                strings_val.push(reader.read_string()?);
            }
            (20, 0) => attr_type = reader.read_varint()? as i32,
            _ => reader.skip_field(wire_type)?,
        }
    }

    // ONNX AttributeProto.AttributeType enum:
    // 1=FLOAT, 2=INT, 3=STRING, 4=TENSOR, 5=GRAPH, 6=FLOATS, 7=INTS, 8=STRINGS
    let val = match attr_type {
        1 => Some(OnnxAttr::Float(f_val.unwrap_or(0.0))),
        2 => Some(OnnxAttr::Int(i_val.unwrap_or(0))),
        3 => Some(OnnxAttr::String(s_val.unwrap_or_default())),
        4 => t_val.map(OnnxAttr::Tensor),
        6 => Some(OnnxAttr::Floats(floats_val)),
        7 => Some(OnnxAttr::Ints(ints_val)),
        8 => Some(OnnxAttr::Strings(strings_val)),
        0 => {
            // Unspecified type: infer from populated field.
            if let Some(t) = t_val {
                Some(OnnxAttr::Tensor(t))
            } else if let Some(v) = f_val {
                Some(OnnxAttr::Float(v))
            } else if let Some(v) = i_val {
                Some(OnnxAttr::Int(v))
            } else if let Some(v) = s_val {
                Some(OnnxAttr::String(v))
            } else if has_floats {
                Some(OnnxAttr::Floats(floats_val))
            } else if has_ints {
                Some(OnnxAttr::Ints(ints_val))
            } else if has_strings {
                Some(OnnxAttr::Strings(strings_val))
            } else {
                None
            }
        }
        // Graphs / sparse tensors / etc. are ignored cleanly.
        _ => None,
    };

    Ok(val.map(|v| (name, v)))
}

fn parse_value_info_proto(bytes: &[u8]) -> OnnxResult<ValueInfo> {
    let mut reader = WireReader::new(bytes);
    let mut name = String::new();
    let mut dims = Vec::new();

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 2) => name = reader.read_string()?,
            (2, 2) => {
                let sub = reader.read_bytes()?;
                dims = parse_type_proto_dims(sub)?;
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(ValueInfo { name, dims })
}

fn parse_type_proto_dims(bytes: &[u8]) -> OnnxResult<Vec<Option<usize>>> {
    let mut reader = WireReader::new(bytes);
    let mut dims = Vec::new();

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 2) => {
                // TypeProto.Tensor
                let sub = reader.read_bytes()?;
                dims = parse_tensor_type_dims(sub)?;
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(dims)
}

fn parse_tensor_type_dims(bytes: &[u8]) -> OnnxResult<Vec<Option<usize>>> {
    let mut reader = WireReader::new(bytes);
    let mut dims = Vec::new();

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (2, 2) => {
                // TensorShapeProto
                let sub = reader.read_bytes()?;
                dims = parse_tensor_shape_proto(sub)?;
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(dims)
}

fn parse_tensor_shape_proto(bytes: &[u8]) -> OnnxResult<Vec<Option<usize>>> {
    let mut reader = WireReader::new(bytes);
    let mut dims = Vec::new();

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 2) => {
                let sub = reader.read_bytes()?;
                dims.push(parse_dimension_proto(sub)?);
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(dims)
}

fn parse_dimension_proto(bytes: &[u8]) -> OnnxResult<Option<usize>> {
    let mut reader = WireReader::new(bytes);
    let mut dim_value: Option<usize> = None;

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 0) => {
                let v = reader.read_varint()? as i64;
                dim_value = usize::try_from(v).ok();
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    Ok(dim_value)
}

fn parse_tensor_proto(bytes: &[u8]) -> OnnxResult<(String, Tensor)> {
    let mut reader = WireReader::new(bytes);
    let mut dims_i64: Vec<i64> = Vec::new();
    let mut data_type: i32 = 0;
    let mut float_data: Vec<f32> = Vec::new();
    let mut int32_data: Vec<i32> = Vec::new();
    let mut int64_data: Vec<i64> = Vec::new();
    let mut double_data: Vec<f64> = Vec::new();
    let mut uint64_data: Vec<u64> = Vec::new();
    let mut name = String::new();
    let mut raw_data: Option<&[u8]> = None;

    while !reader.is_eof() {
        let (field_num, wire_type) = reader.read_tag()?;
        match (field_num, wire_type) {
            (1, 0) => dims_i64.push(reader.read_varint()? as i64),
            (1, 2) => {
                let packed = reader.read_bytes()?;
                read_packed_i64(packed, &mut dims_i64)?;
            }
            (2, 0) => data_type = reader.read_varint()? as i32,
            (4, 5) => float_data.push(f32::from_le_bytes(reader.read_fixed32()?)),
            (4, 2) => {
                let packed = reader.read_bytes()?;
                read_packed_f32(packed, &mut float_data)?;
            }
            (5, 0) => int32_data.push(reader.read_varint()? as i32),
            (5, 2) => {
                let packed = reader.read_bytes()?;
                read_packed_i32(packed, &mut int32_data)?;
            }
            (7, 0) => int64_data.push(reader.read_varint()? as i64),
            (7, 2) => {
                let packed = reader.read_bytes()?;
                read_packed_i64(packed, &mut int64_data)?;
            }
            (8, 2) => name = reader.read_string()?,
            (9, 2) => raw_data = Some(reader.read_bytes()?),
            (10, 1) => double_data.push(f64::from_le_bytes(reader.read_fixed64()?)),
            (10, 2) => {
                let packed = reader.read_bytes()?;
                read_packed_f64(packed, &mut double_data)?;
            }
            (11, 0) => uint64_data.push(reader.read_varint()?),
            (11, 2) => {
                let packed = reader.read_bytes()?;
                read_packed_u64(packed, &mut uint64_data)?;
            }
            _ => reader.skip_field(wire_type)?,
        }
    }

    let shape: Vec<usize> = dims_i64
        .iter()
        .map(|&d| {
            usize::try_from(d).map_err(|_| {
                OnnxError::Parse(format!("negative dimension {d} in TensorProto '{name}'"))
            })
        })
        .collect::<OnnxResult<_>>()?;

    let data = decode_tensor_data(
        &name,
        data_type,
        raw_data,
        float_data,
        int32_data,
        int64_data,
        double_data,
        uint64_data,
    )?;

    let tensor = match data {
        TensorData::F32(v) => Tensor::from_f32(shape, v)?,
        TensorData::I64(v) => Tensor::from_i64(shape, v)?,
        TensorData::I32(v) => Tensor::from_i32(shape, v)?,
        TensorData::Bool(v) => Tensor::from_bool(shape, v)?,
        TensorData::U8(v) => Tensor::from_u8(shape, v)?,
    };

    Ok((name, tensor))
}

#[allow(clippy::too_many_arguments)]
fn decode_tensor_data(
    name: &str,
    data_type: i32,
    raw_data: Option<&[u8]>,
    float_data: Vec<f32>,
    int32_data: Vec<i32>,
    int64_data: Vec<i64>,
    double_data: Vec<f64>,
    uint64_data: Vec<u64>,
) -> OnnxResult<TensorData> {
    match data_type {
        // FLOAT (f32)
        1 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<4>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' f32 raw_data len {} not divisible by 4",
                        raw.len()
                    )));
                }
                Ok(TensorData::F32(
                    chunks.iter().map(|&c| f32::from_le_bytes(c)).collect(),
                ))
            } else {
                Ok(TensorData::F32(float_data))
            }
        }
        // UINT8
        2 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                Ok(TensorData::U8(raw.to_vec()))
            } else {
                Ok(TensorData::U8(
                    int32_data.into_iter().map(|x| x as u8).collect(),
                ))
            }
        }
        // INT32
        6 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<4>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' i32 raw_data len {} not divisible by 4",
                        raw.len()
                    )));
                }
                Ok(TensorData::I32(
                    chunks.iter().map(|&c| i32::from_le_bytes(c)).collect(),
                ))
            } else {
                Ok(TensorData::I32(int32_data))
            }
        }
        // INT64
        7 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<8>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' i64 raw_data len {} not divisible by 8",
                        raw.len()
                    )));
                }
                Ok(TensorData::I64(
                    chunks.iter().map(|&c| i64::from_le_bytes(c)).collect(),
                ))
            } else if !int64_data.is_empty() {
                Ok(TensorData::I64(int64_data))
            } else if !uint64_data.is_empty() {
                Ok(TensorData::I64(
                    uint64_data.into_iter().map(|x| x as i64).collect(),
                ))
            } else {
                Ok(TensorData::I64(Vec::new()))
            }
        }
        // BOOL
        9 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                Ok(TensorData::Bool(raw.iter().map(|&b| b != 0).collect()))
            } else {
                Ok(TensorData::Bool(
                    int32_data.into_iter().map(|x| x != 0).collect(),
                ))
            }
        }
        // FLOAT16 -> decoded to f32
        10 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<2>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' f16 raw_data len {} not divisible by 2",
                        raw.len()
                    )));
                }
                Ok(TensorData::F32(
                    chunks
                        .iter()
                        .map(|&c| f16_to_f32(u16::from_le_bytes(c)))
                        .collect(),
                ))
            } else {
                Ok(TensorData::F32(
                    int32_data
                        .into_iter()
                        .map(|x| f16_to_f32(x as u16))
                        .collect(),
                ))
            }
        }
        // DOUBLE (f64) -> decoded to f32
        11 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<8>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' f64 raw_data len {} not divisible by 8",
                        raw.len()
                    )));
                }
                Ok(TensorData::F32(
                    chunks
                        .iter()
                        .map(|&c| f64::from_le_bytes(c) as f32)
                        .collect(),
                ))
            } else {
                Ok(TensorData::F32(
                    double_data.into_iter().map(|x| x as f32).collect(),
                ))
            }
        }
        // UINT64 -> decoded to i64
        13 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<8>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' u64 raw_data len {} not divisible by 8",
                        raw.len()
                    )));
                }
                Ok(TensorData::I64(
                    chunks
                        .iter()
                        .map(|&c| u64::from_le_bytes(c) as i64)
                        .collect(),
                ))
            } else {
                Ok(TensorData::I64(
                    uint64_data.into_iter().map(|x| x as i64).collect(),
                ))
            }
        }
        // BFLOAT16 -> decoded to f32
        16 => {
            if let Some(raw) = raw_data
                && !raw.is_empty()
            {
                let (chunks, rem) = raw.as_chunks::<2>();
                if !rem.is_empty() {
                    return Err(OnnxError::Parse(format!(
                        "TensorProto '{name}' bf16 raw_data len {} not divisible by 2",
                        raw.len()
                    )));
                }
                Ok(TensorData::F32(
                    chunks
                        .iter()
                        .map(|&c| bf16_to_f32(u16::from_le_bytes(c)))
                        .collect(),
                ))
            } else {
                Ok(TensorData::F32(
                    int32_data
                        .into_iter()
                        .map(|x| bf16_to_f32(x as u16))
                        .collect(),
                ))
            }
        }
        other => Err(OnnxError::Parse(format!(
            "unsupported TensorProto data_type {other} for '{name}'"
        ))),
    }
}

fn read_packed_f32(packed: &[u8], out: &mut Vec<f32>) -> OnnxResult<()> {
    let (chunks, rem) = packed.as_chunks::<4>();
    if !rem.is_empty() {
        return Err(OnnxError::Parse(format!(
            "packed f32 field len {} not divisible by 4",
            packed.len()
        )));
    }
    out.reserve(chunks.len());
    for &c in chunks {
        out.push(f32::from_le_bytes(c));
    }
    Ok(())
}

fn read_packed_f64(packed: &[u8], out: &mut Vec<f64>) -> OnnxResult<()> {
    let (chunks, rem) = packed.as_chunks::<8>();
    if !rem.is_empty() {
        return Err(OnnxError::Parse(format!(
            "packed f64 field len {} not divisible by 8",
            packed.len()
        )));
    }
    out.reserve(chunks.len());
    for &c in chunks {
        out.push(f64::from_le_bytes(c));
    }
    Ok(())
}

fn read_packed_i32(packed: &[u8], out: &mut Vec<i32>) -> OnnxResult<()> {
    let mut r = WireReader::new(packed);
    while !r.is_eof() {
        out.push(r.read_varint()? as i32);
    }
    Ok(())
}

fn read_packed_i64(packed: &[u8], out: &mut Vec<i64>) -> OnnxResult<()> {
    let mut r = WireReader::new(packed);
    while !r.is_eof() {
        out.push(r.read_varint()? as i64);
    }
    Ok(())
}

fn read_packed_u64(packed: &[u8], out: &mut Vec<u64>) -> OnnxResult<()> {
    let mut r = WireReader::new(packed);
    while !r.is_eof() {
        out.push(r.read_varint()?);
    }
    Ok(())
}

/// Exact IEEE 754 binary16 (float16) to binary32 (float32) conversion.
#[inline]
pub(crate) fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);

    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal binary16 -> normal binary32
        let mut e = 127u32 - 14;
        let mut m = frac;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03FF;
        return f32::from_bits(sign | (e << 23) | (m << 13));
    }

    if exp == 31 {
        if frac == 0 {
            return f32::from_bits(sign | 0x7F80_0000);
        }
        return f32::from_bits(sign | 0x7FC0_0000 | (frac << 13));
    }

    f32::from_bits(sign | ((exp + 112) << 23) | (frac << 13))
}

/// Exact bfloat16 to float32 conversion.
#[inline]
pub(crate) fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_and_bf16_conversion_exact() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert!(f16_to_f32(0x8000).is_sign_negative());
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert_eq!(f16_to_f32(0x4000), 2.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0x0001), 2.0f32.powi(-24));
        assert!(f16_to_f32(0x7C00).is_infinite() && f16_to_f32(0x7C00).is_sign_positive());
        assert!(f16_to_f32(0xFC00).is_infinite() && f16_to_f32(0xFC00).is_sign_negative());
        assert!(f16_to_f32(0x7E00).is_nan());

        assert_eq!(bf16_to_f32(0x3F80), 1.0);
        assert_eq!(bf16_to_f32(0xBF80), -1.0);
        assert_eq!(bf16_to_f32(0x4000), 2.0);
    }
}
