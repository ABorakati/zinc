//! Pure-Rust PDF parser and annotation extractor.
//!
//! Parses classic `xref` tables, PDF 1.5+ cross-reference streams (`/XRef`),
//! hybrid-reference PDFs (`/XRefStm`), bounded stream filters (`/FlateDecode`,
//! `/LZWDecode`, `/ASCII85Decode`, `/ASCIIHexDecode`, `/RunLengthDecode` with
//! TIFF/PNG predictors), `/ObjStm` compressed object streams, and ISO 32000-2
//! Standard Security Handler (`R2–R6`) decryption.

use std::collections::{HashMap, HashSet};

use zn_base::error::{CoreError, CoreResult};

use crate::crypt::{EncryptDict, SecurityHandler};
use crate::filters::decode_stream_dict;
use crate::{AnnotationPosition, ImportAnnotationsResult, PdfAnnotation};

const LETTER_MEDIABOX: [f64; 4] = [0.0, 0.0, 612.0, 792.0];
const MAX_DEREF_DEPTH: usize = 16;

/// Minimal PDF object model shared by the reader and incremental-update writer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PdfObject {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    /// Raw decoded bytes of a PDF literal or hex string.
    Str(Vec<u8>),
    /// PDF name without its leading `/`.
    Name(String),
    Array(Vec<PdfObject>),
    /// Ordered key-value pairs (keys without leading `/`).
    Dict(Vec<(String, PdfObject)>),
    Stream {
        dict: Vec<(String, PdfObject)>,
        data: Vec<u8>,
    },
    Ref(u32, u16),
}

impl PdfObject {
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Real(f) if f.is_finite() => Some(*f),
            _ => None,
        }
    }

    pub(crate) fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Str(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&[PdfObject]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn as_dict(&self) -> Option<&[(String, PdfObject)]> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn as_ref(&self) -> Option<(u32, u16)> {
        match self {
            Self::Ref(num, gen_num) => Some((*num, *gen_num)),
            _ => None,
        }
    }
}

pub(crate) fn dict_get<'a>(dict: &'a [(String, PdfObject)], key: &str) -> Option<&'a PdfObject> {
    dict.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

pub(crate) fn dict_set(dict: &mut Vec<(String, PdfObject)>, key: String, val: PdfObject) {
    if let Some(entry) = dict.iter_mut().rev().find(|(k, _)| k == &key) {
        entry.1 = val;
    } else {
        dict.push((key, val));
    }
}

pub(crate) fn dict_remove(dict: &mut Vec<(String, PdfObject)>, key: &str) {
    dict.retain(|(k, _)| k != key);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XrefEntry {
    Free,
    InUse { offset: usize, gen_num: u16 },
    Compressed { obj_stream_num: u32, index: usize },
}

#[derive(Debug, Clone)]
pub(crate) struct PageInfo {
    pub(crate) page_index: usize,
    pub(crate) obj_num: u32,
    pub(crate) gen_num: u16,
    pub(crate) dict: Vec<(String, PdfObject)>,
    pub(crate) view: [f64; 4],
}

impl PageInfo {
    pub(crate) fn dict_get(&self, key: &str) -> Option<&PdfObject> {
        dict_get(&self.dict, key)
    }
}

/// Parsed PDF document structure (xref index + trailer + optional security handler).
pub(crate) struct PdfDocument<'a> {
    data: &'a [u8],
    pub(crate) xref: HashMap<u32, XrefEntry>,
    pub(crate) trailer: Vec<(String, PdfObject)>,
    pub(crate) startxref: usize,
    pub(crate) is_xref_stream: bool,
    pub(crate) security: Option<SecurityHandler>,
    pub(crate) encrypt_obj_num: Option<u32>,
    obj_stream_cache: HashMap<u32, Vec<(u32, PdfObject)>>,
}

impl<'a> PdfDocument<'a> {
    #[allow(dead_code)]
    pub(crate) fn parse(data: &'a [u8]) -> CoreResult<Self> {
        Self::parse_with_password(data, None)
    }

    pub(crate) fn parse_with_password(data: &'a [u8], password: Option<&str>) -> CoreResult<Self> {
        // Verify %PDF- header within the first 1024 bytes (per PDF spec).
        let head_end = data.len().min(1024);
        if find_subslice(&data[..head_end], b"%PDF-").is_none() {
            return Err(CoreError::Unsupported(
                "not a valid PDF file (missing %PDF- header)".to_owned(),
            ));
        }

        let startxref = find_startxref(data)?;
        let mut doc = Self {
            data,
            xref: HashMap::new(),
            trailer: Vec::new(),
            startxref,
            is_xref_stream: false,
            security: None,
            encrypt_obj_num: None,
            obj_stream_cache: HashMap::new(),
        };

        let mut visited = HashSet::new();
        doc.load_xref_chain(startxref, true, &mut visited)?;

        if doc.trailer.is_empty() {
            return Err(CoreError::Unsupported(
                "PDF trailer dictionary not found".to_owned(),
            ));
        }

        doc.init_security_handler(password)?;
        Ok(doc)
    }

    fn init_security_handler(&mut self, password: Option<&str>) -> CoreResult<()> {
        let Some(enc_entry) = dict_get(&self.trailer, "Encrypt").cloned() else {
            return Ok(());
        };
        if matches!(enc_entry, PdfObject::Null) {
            return Ok(());
        }
        self.encrypt_obj_num = enc_entry.as_ref().map(|(n, _)| n);

        // Per ISO 32000-2 §7.6.2, /Encrypt and /ID must NOT be decrypted.
        let enc_obj = self.deref_raw(&enc_entry)?;
        let Some(mut enc_dict_raw) = enc_obj.as_dict().map(<[_]>::to_vec) else {
            return Err(CoreError::Unsupported(
                "encrypted PDF has missing or unsupported /Encrypt dictionary".to_owned(),
            ));
        };

        // Resolve indirect /CF sub-dictionaries if present so EncryptDict parsing sees them.
        if let Some(cf_obj) = dict_get(&enc_dict_raw, "CF").cloned() {
            if let Ok(cf_resolved) = self.deref_raw(&cf_obj) {
                if let Some(mut cf_entries) = cf_resolved.as_dict().map(<[_]>::to_vec) {
                    for (_, v) in &mut cf_entries {
                        if matches!(v, PdfObject::Ref(_, _)) {
                            if let Ok(rv) = self.deref_raw(v) {
                                *v = rv;
                            }
                        }
                    }
                    dict_set(&mut enc_dict_raw, "CF".to_owned(), PdfObject::Dict(cf_entries));
                }
            }
        }

        let id0 = if let Some(id_entry) = dict_get(&self.trailer, "ID").cloned() {
            self.deref_raw(&id_entry)
                .ok()
                .and_then(|o| o.as_array().and_then(|a| a.first()).cloned())
                .and_then(|first| self.deref_raw(&first).ok())
                .and_then(|o| o.as_bytes().map(<[_]>::to_vec))
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let enc_dict = EncryptDict::from_pdf_dict(&enc_dict_raw);
        let handler = SecurityHandler::open(enc_dict, &id0, password)?;
        self.security = Some(handler);
        Ok(())
    }

    pub(crate) fn max_object_num(&self) -> u32 {
        let max_xref = self.xref.keys().copied().max().unwrap_or(0);
        let trailer_size = dict_get(&self.trailer, "Size")
            .and_then(PdfObject::as_i64)
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or(0);
        max_xref.max(trailer_size.saturating_sub(1))
    }

    fn load_xref_chain(
        &mut self,
        offset: usize,
        is_primary: bool,
        visited: &mut HashSet<usize>,
    ) -> CoreResult<()> {
        if !visited.insert(offset) {
            return Ok(());
        }
        if offset >= self.data.len() {
            return Err(CoreError::Unsupported(format!(
                "xref offset {offset} out of bounds (file length {})",
                self.data.len()
            )));
        }

        let mut parser = Parser::new(self.data, offset);
        parser.skip_ws_and_comments();

        if parser.peek_keyword(b"xref") {
            parser.pos += 4;
            self.parse_classic_xref(&mut parser, is_primary, visited)
        } else {
            self.parse_xref_stream(&mut parser, is_primary, visited)
        }
    }

    fn parse_classic_xref(
        &mut self,
        parser: &mut Parser<'a>,
        is_primary: bool,
        visited: &mut HashSet<usize>,
    ) -> CoreResult<()> {
        loop {
            parser.skip_ws_and_comments();
            if parser.peek_keyword(b"trailer") {
                parser.pos += 7;
                break;
            }
            let first_obj = parser.parse_u32().ok_or_else(|| {
                CoreError::Unsupported("malformed classic xref subsection header".to_owned())
            })?;
            let count = parser.parse_u32().ok_or_else(|| {
                CoreError::Unsupported("malformed classic xref subsection count".to_owned())
            })?;

            for i in 0..count {
                let obj_num = first_obj.saturating_add(i);
                let off = parser.parse_usize().ok_or_else(|| {
                    CoreError::Unsupported("malformed classic xref entry offset".to_owned())
                })?;
                let gen_num = parser.parse_u32().ok_or_else(|| {
                    CoreError::Unsupported("malformed classic xref entry generation".to_owned())
                })? as u16;
                parser.skip_ws_and_comments();
                let flag = parser.read_byte().ok_or_else(|| {
                    CoreError::Unsupported("truncated classic xref entry".to_owned())
                })?;
                let entry = match flag {
                    b'n' => XrefEntry::InUse {
                        offset: off,
                        gen_num,
                    },
                    b'f' => XrefEntry::Free,
                    _ => {
                        return Err(CoreError::Unsupported(
                            "unexpected classic xref entry type".to_owned(),
                        ));
                    }
                };
                self.xref.entry(obj_num).or_insert(entry);
            }
        }

        let trailer_obj = parser.parse_object()?;
        let trailer_dict = match trailer_obj {
            PdfObject::Dict(d) => d,
            _ => {
                return Err(CoreError::Unsupported(
                    "expected dictionary after trailer keyword".to_owned(),
                ));
            }
        };

        let prev_offset = dict_get(&trailer_dict, "Prev")
            .and_then(PdfObject::as_i64)
            .and_then(|v| usize::try_from(v).ok());
        let xref_stm_offset = dict_get(&trailer_dict, "XRefStm")
            .and_then(PdfObject::as_i64)
            .and_then(|v| usize::try_from(v).ok());

        if is_primary {
            self.trailer = trailer_dict;
            self.is_xref_stream = false;
        }

        // Hybrid-reference PDFs can include an additional xref stream via /XRefStm.
        if let Some(stm_off) = xref_stm_offset {
            self.load_xref_chain(stm_off, false, visited)?;
        }
        if let Some(prev) = prev_offset {
            self.load_xref_chain(prev, false, visited)?;
        }

        Ok(())
    }

    fn parse_xref_stream(
        &mut self,
        parser: &mut Parser<'a>,
        is_primary: bool,
        visited: &mut HashSet<usize>,
    ) -> CoreResult<()> {
        let (_obj_num, _gen_num, obj) = parser.parse_indirect_object(None)?;
        let (dict, raw_data) = match obj {
            PdfObject::Stream { dict, data } => (dict, data),
            _ => {
                return Err(CoreError::Unsupported(
                    "expected xref table or cross-reference stream at startxref".to_owned(),
                ));
            }
        };

        if dict_get(&dict, "Type").and_then(PdfObject::as_name) != Some("XRef") {
            return Err(CoreError::Unsupported(
                "indirect object at startxref is not a /XRef stream".to_owned(),
            ));
        }

        let decoded = decode_stream_dict(&dict, &raw_data)?;

        let w_arr = dict_get(&dict, "W")
            .and_then(PdfObject::as_array)
            .ok_or_else(|| CoreError::Unsupported("missing /W in /XRef stream".to_owned()))?;
        if w_arr.len() != 3 {
            return Err(CoreError::Unsupported(
                "invalid /W array length in /XRef stream".to_owned(),
            ));
        }
        let w0 = w_arr[0].as_i64().unwrap_or(0).max(0) as usize;
        let w1 = w_arr[1].as_i64().unwrap_or(0).max(0) as usize;
        let w2 = w_arr[2].as_i64().unwrap_or(0).max(0) as usize;
        let entry_size = w0 + w1 + w2;
        if entry_size == 0 || w0 > 8 || w1 > 8 || w2 > 8 {
            return Err(CoreError::Unsupported(
                "unsupported /W field widths in /XRef stream".to_owned(),
            ));
        }

        let size = dict_get(&dict, "Size")
            .and_then(PdfObject::as_i64)
            .unwrap_or(0)
            .max(0) as u32;

        let ranges: Vec<(u32, u32)> = if let Some(idx_arr) =
            dict_get(&dict, "Index").and_then(PdfObject::as_array)
        {
            let mut out = Vec::new();
            for pair in idx_arr.chunks_exact(2) {
                let first = pair[0].as_i64().unwrap_or(0).max(0) as u32;
                let count = pair[1].as_i64().unwrap_or(0).max(0) as u32;
                out.push((first, count));
            }
            out
        } else {
            vec![(0, size)]
        };

        let mut cursor = 0usize;
        for (first, count) in ranges {
            for i in 0..count {
                if cursor + entry_size > decoded.len() {
                    break;
                }
                let f0 = if w0 == 0 {
                    1
                } else {
                    read_be_u64(&decoded[cursor..cursor + w0])
                };
                let f1 = read_be_u64(&decoded[cursor + w0..cursor + w0 + w1]);
                let f2 = read_be_u64(&decoded[cursor + w0 + w1..cursor + entry_size]);
                cursor += entry_size;

                let obj_num = first.saturating_add(i);
                let entry = match f0 {
                    0 => XrefEntry::Free,
                    1 => XrefEntry::InUse {
                        offset: f1 as usize,
                        gen_num: f2 as u16,
                    },
                    2 => XrefEntry::Compressed {
                        obj_stream_num: f1 as u32,
                        index: f2 as usize,
                    },
                    _ => continue,
                };
                self.xref.entry(obj_num).or_insert(entry);
            }
        }

        let prev_offset = dict_get(&dict, "Prev")
            .and_then(PdfObject::as_i64)
            .and_then(|v| usize::try_from(v).ok());

        if is_primary {
            self.trailer = dict;
            self.is_xref_stream = true;
        }

        if let Some(prev) = prev_offset {
            self.load_xref_chain(prev, false, visited)?;
        }

        Ok(())
    }

    pub(crate) fn resolve_object(&mut self, obj_num: u32) -> CoreResult<PdfObject> {
        let Some(&entry) = self.xref.get(&obj_num) else {
            return Ok(PdfObject::Null);
        };
        match entry {
            XrefEntry::Free => Ok(PdfObject::Null),
            XrefEntry::InUse { offset, gen_num } => {
                if offset >= self.data.len() {
                    return Ok(PdfObject::Null);
                }
                // Pre-check if the object has an indirect /Length for a stream.
                let mut probe = Parser::new(self.data, offset);
                let indirect_len = self.resolve_stream_length_if_indirect(&mut probe);
                let mut parser = Parser::new(self.data, offset);
                let (_num, parsed_gen, mut obj) = parser.parse_indirect_object(indirect_len)?;
                let eff_gen = if parsed_gen != 0 { parsed_gen } else { gen_num };
                if let Some(ref sec) = self.security {
                    if self.encrypt_obj_num != Some(obj_num) {
                        sec.decrypt_object_strings(obj_num, eff_gen, &mut obj);
                        if let PdfObject::Stream { ref dict, ref mut data } = obj {
                            let is_xref = dict_get(dict, "Type").and_then(PdfObject::as_name)
                                == Some("XRef");
                            if !is_xref {
                                let kind = SecurityHandler::stream_kind(dict);
                                *data = sec.decrypt_stream(obj_num, eff_gen, data, kind);
                            }
                        }
                    }
                }
                Ok(obj)
            }
            XrefEntry::Compressed {
                obj_stream_num,
                index,
            } => self.resolve_compressed_object(obj_stream_num, obj_num, index),
        }
    }

    pub(crate) fn resolve_object_raw(&mut self, obj_num: u32) -> CoreResult<PdfObject> {
        let Some(&entry) = self.xref.get(&obj_num) else {
            return Ok(PdfObject::Null);
        };
        match entry {
            XrefEntry::Free => Ok(PdfObject::Null),
            XrefEntry::InUse { offset, .. } => {
                if offset >= self.data.len() {
                    return Ok(PdfObject::Null);
                }
                let mut probe = Parser::new(self.data, offset);
                let indirect_len = self.resolve_stream_length_if_indirect(&mut probe);
                let mut parser = Parser::new(self.data, offset);
                let (_num, _gen_num, obj) = parser.parse_indirect_object(indirect_len)?;
                Ok(obj)
            }
            XrefEntry::Compressed {
                obj_stream_num,
                index,
            } => self.resolve_compressed_object(obj_stream_num, obj_num, index),
        }
    }

    pub(crate) fn deref_raw(&mut self, obj: &PdfObject) -> CoreResult<PdfObject> {
        let mut current = obj.clone();
        for _ in 0..MAX_DEREF_DEPTH {
            if let PdfObject::Ref(num, _) = current {
                current = self.resolve_object_raw(num)?;
            } else {
                break;
            }
        }
        Ok(current)
    }

    fn resolve_stream_length_if_indirect(&mut self, probe: &mut Parser<'a>) -> Option<usize> {
        // Parse `N G obj` and the initial dictionary to see if `/Length` is a Ref.
        let _ = probe.parse_u32()?;
        let _ = probe.parse_u32()?;
        probe.skip_ws_and_comments();
        if !probe.peek_keyword(b"obj") {
            return None;
        }
        probe.pos += 3;
        let obj = probe.parse_object().ok()?;
        let dict = obj.as_dict()?;
        let (len_obj_num, _) = dict_get(dict, "Length")?.as_ref()?;
        let len_val = self.resolve_object(len_obj_num).ok()?;
        len_val.as_i64().and_then(|n| usize::try_from(n).ok())
    }

    fn resolve_compressed_object(
        &mut self,
        obj_stream_num: u32,
        target_obj_num: u32,
        index: usize,
    ) -> CoreResult<PdfObject> {
        if !self.obj_stream_cache.contains_key(&obj_stream_num) {
            let stream_obj = self.resolve_object(obj_stream_num)?;
            let (dict, raw_data) = match stream_obj {
                PdfObject::Stream { dict, data } => (dict, data),
                _ => {
                    return Err(CoreError::Unsupported(format!(
                        "object stream {obj_stream_num} is not a valid stream"
                    )));
                }
            };
            let n = dict_get(&dict, "N")
                .and_then(PdfObject::as_i64)
                .unwrap_or(0)
                .max(0) as usize;
            let first = dict_get(&dict, "First")
                .and_then(PdfObject::as_i64)
                .unwrap_or(0)
                .max(0) as usize;
            let decoded = decode_stream_dict(&dict, &raw_data)?;

            let mut header_parser = Parser::new(&decoded, 0);
            let mut offsets = Vec::with_capacity(n);
            for _ in 0..n {
                let Some(num) = header_parser.parse_u32() else {
                    break;
                };
                let Some(rel_off) = header_parser.parse_usize() else {
                    break;
                };
                offsets.push((num, rel_off));
            }

            let mut parsed = Vec::with_capacity(offsets.len());
            for (num, rel_off) in offsets {
                let abs_off = first.saturating_add(rel_off);
                if abs_off < decoded.len() {
                    let mut p = Parser::new(&decoded, abs_off);
                    let val = p.parse_object().unwrap_or(PdfObject::Null);
                    parsed.push((num, val));
                } else {
                    parsed.push((num, PdfObject::Null));
                }
            }
            self.obj_stream_cache.insert(obj_stream_num, parsed);
        }

        if let Some(entries) = self.obj_stream_cache.get(&obj_stream_num) {
            if let Some((num, val)) = entries.get(index) {
                if *num == target_obj_num {
                    return Ok(val.clone());
                }
            }
            if let Some((_, val)) = entries.iter().find(|(num, _)| *num == target_obj_num) {
                return Ok(val.clone());
            }
        }
        Ok(PdfObject::Null)
    }

    pub(crate) fn deref(&mut self, obj: &PdfObject) -> CoreResult<PdfObject> {
        let mut current = obj.clone();
        for _ in 0..MAX_DEREF_DEPTH {
            if let PdfObject::Ref(num, _) = current {
                current = self.resolve_object(num)?;
            } else {
                break;
            }
        }
        Ok(current)
    }

    pub(crate) fn collect_pages(&mut self) -> CoreResult<Vec<PageInfo>> {
        let root_ref = dict_get(&self.trailer, "Root")
            .cloned()
            .ok_or_else(|| CoreError::Unsupported("missing /Root in PDF trailer".to_owned()))?;
        let root = self.deref(&root_ref)?;
        let root_dict = root
            .as_dict()
            .ok_or_else(|| CoreError::Unsupported("/Root is not a dictionary".to_owned()))?;
        let pages_ref = dict_get(root_dict, "Pages")
            .cloned()
            .ok_or_else(|| CoreError::Unsupported("missing /Pages in PDF catalog".to_owned()))?;

        let mut pages = Vec::new();
        let mut visited = HashSet::new();
        self.collect_pages_recursive(&pages_ref, LETTER_MEDIABOX, None, &mut visited, &mut pages)?;
        Ok(pages)
    }

    fn collect_pages_recursive(
        &mut self,
        node_ref: &PdfObject,
        inherited_media_box: [f64; 4],
        inherited_crop_box: Option<[f64; 4]>,
        visited: &mut HashSet<u32>,
        out: &mut Vec<PageInfo>,
    ) -> CoreResult<()> {
        let (obj_num, gen_num) = match node_ref {
            PdfObject::Ref(n, g) => {
                if !visited.insert(*n) {
                    return Ok(());
                }
                (*n, *g)
            }
            _ => (0, 0),
        };

        let node = self.deref(node_ref)?;
        let Some(dict_slice) = node.as_dict() else {
            return Ok(());
        };
        let dict = dict_slice.to_vec();

        let media_box = self
            .resolve_rect_field(&dict, "MediaBox")
            .unwrap_or(inherited_media_box);
        let crop_box = self
            .resolve_rect_field(&dict, "CropBox")
            .or(inherited_crop_box);

        let node_type = dict_get(&dict, "Type").and_then(PdfObject::as_name);
        if node_type == Some("Pages") || dict_get(&dict, "Kids").is_some() {
            if let Some(kids_obj) = dict_get(&dict, "Kids").cloned() {
                let kids_resolved = self.deref(&kids_obj)?;
                if let Some(kids) = kids_resolved.as_array() {
                    let kids_vec = kids.to_vec();
                    for kid in kids_vec {
                        self.collect_pages_recursive(
                            &kid,
                            media_box,
                            crop_box,
                            visited,
                            out,
                        )?;
                    }
                }
            }
        } else {
            let view = compute_page_view(media_box, crop_box);
            let page_index = out.len();
            out.push(PageInfo {
                page_index,
                obj_num,
                gen_num,
                dict,
                view,
            });
        }

        Ok(())
    }

    fn resolve_rect_field(&mut self, dict: &[(String, PdfObject)], key: &str) -> Option<[f64; 4]> {
        let raw = dict_get(dict, key)?.clone();
        let resolved = self.deref(&raw).ok()?;
        let arr = resolved.as_array()?;
        if arr.len() < 4 {
            return None;
        }
        let mut nums = [0.0; 4];
        for (i, item) in arr.iter().take(4).enumerate() {
            nums[i] = item.as_f64()?;
        }
        Some(normalize_rect(nums))
    }

    fn resolve_number_array(
        &mut self,
        dict: &[(String, PdfObject)],
        key: &str,
    ) -> Option<Vec<f64>> {
        let raw = dict_get(dict, key)?.clone();
        let resolved = self.deref(&raw).ok()?;
        let arr = resolved.as_array()?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let resolved_item = if matches!(item, PdfObject::Ref(_, _)) {
                self.deref(item).ok()?
            } else {
                item.clone()
            };
            out.push(resolved_item.as_f64()?);
        }
        Some(out)
    }

    fn resolve_string_field(&mut self, dict: &[(String, PdfObject)], key: &str) -> Option<String> {
        let raw = dict_get(dict, key)?.clone();
        let resolved = self.deref(&raw).ok()?;
        let bytes = resolved.as_bytes()?;
        Some(decode_pdf_string(bytes))
    }

    pub(crate) fn extract_annotation_id(
        &mut self,
        dict: &[(String, PdfObject)],
    ) -> Option<String> {
        if let Some(k) = self.resolve_string_field(dict, "Zotero:Key") {
            if !k.is_empty() {
                return Some(k);
            }
        }
        if let Some(nm) = self.resolve_string_field(dict, "NM") {
            if !nm.is_empty() {
                return Some(nm.strip_prefix("Zotero-").unwrap_or(&nm).to_owned());
            }
        }
        None
    }

    fn compute_page_labels(&mut self, page_count: usize) -> Vec<String> {
        let fallback = || (1..=page_count).map(|n| n.to_string()).collect();
        let Some(root_ref) = dict_get(&self.trailer, "Root").cloned() else {
            return fallback();
        };
        let Ok(root) = self.deref(&root_ref) else {
            return fallback();
        };
        let Some(pl_ref) = root.as_dict().and_then(|d| dict_get(d, "PageLabels")).cloned() else {
            return fallback();
        };
        let mut ranges: Vec<(usize, PageLabelRule)> = Vec::new();
        let mut visited = HashSet::new();
        self.collect_page_label_tree(&pl_ref, &mut visited, &mut ranges);
        if ranges.is_empty() {
            return fallback();
        }
        ranges.sort_by_key(|(idx, _)| *idx);

        let mut labels = Vec::with_capacity(page_count);
        let mut active_rule: Option<PageLabelRule> = None;
        let mut rule_pos = 0usize;
        let mut counter = 1u32;

        for page_idx in 0..page_count {
            while rule_pos < ranges.len() && ranges[rule_pos].0 <= page_idx {
                let (start_idx, ref rule) = ranges[rule_pos];
                if start_idx == page_idx {
                    active_rule = Some(rule.clone());
                    counter = rule.start;
                }
                rule_pos += 1;
            }
            if let Some(ref rule) = active_rule {
                let num_str = match rule.style.as_deref() {
                    Some("D") => counter.to_string(),
                    Some("R") => to_roman(counter),
                    Some("r") => to_roman(counter).to_lowercase(),
                    Some("A") => to_alpha(counter),
                    Some("a") => to_alpha(counter).to_lowercase(),
                    _ => String::new(),
                };
                labels.push(format!("{}{}", rule.prefix, num_str));
                counter = counter.saturating_add(1);
            } else {
                labels.push((page_idx + 1).to_string());
            }
        }
        labels
    }

    fn collect_page_label_tree(
        &mut self,
        node_ref: &PdfObject,
        visited: &mut HashSet<u32>,
        out: &mut Vec<(usize, PageLabelRule)>,
    ) {
        if let PdfObject::Ref(n, _) = node_ref {
            if !visited.insert(*n) {
                return;
            }
        }
        let Ok(node) = self.deref(node_ref) else {
            return;
        };
        let Some(dict) = node.as_dict().map(<[_]>::to_vec) else {
            return;
        };
        if let Some(nums_obj) = dict_get(&dict, "Nums").cloned() {
            if let Ok(nums_resolved) = self.deref(&nums_obj) {
                if let Some(arr) = nums_resolved.as_array() {
                    let items = arr.to_vec();
                    for pair in items.chunks_exact(2) {
                        let Some(idx) = pair[0].as_i64().and_then(|v| usize::try_from(v).ok())
                        else {
                            continue;
                        };
                        let Ok(val) = self.deref(&pair[1]) else {
                            continue;
                        };
                        if let Some(val_dict) = val.as_dict().map(<[_]>::to_vec) {
                            let style = dict_get(&val_dict, "S")
                                .and_then(PdfObject::as_name)
                                .map(str::to_owned);
                            let prefix = self
                                .resolve_string_field(&val_dict, "P")
                                .unwrap_or_default();
                            let start = dict_get(&val_dict, "St")
                                .and_then(PdfObject::as_i64)
                                .and_then(|v| u32::try_from(v).ok())
                                .filter(|&v| v >= 1)
                                .unwrap_or(1);
                            out.push((idx, PageLabelRule { style, prefix, start }));
                        }
                    }
                }
            }
        }
        if let Some(kids_obj) = dict_get(&dict, "Kids").cloned() {
            if let Ok(kids_resolved) = self.deref(&kids_obj) {
                if let Some(kids) = kids_resolved.as_array() {
                    for kid in kids.to_vec() {
                        self.collect_page_label_tree(&kid, visited, out);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct PageLabelRule {
    style: Option<String>,
    prefix: String,
    start: u32,
}

/// Top-level annotation extraction implementation (tries empty password if encrypted).
pub(crate) fn read_annotations_result(pdf_bytes: &[u8]) -> CoreResult<ImportAnnotationsResult> {
    read_annotations_result_with_password(pdf_bytes, None)
}

/// Password-aware annotation extraction implementation (`R2–R6` Standard Security Handler).
pub(crate) fn read_annotations_result_with_password(
    pdf_bytes: &[u8],
    password: Option<&str>,
) -> CoreResult<ImportAnnotationsResult> {
    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages()?;
    let page_count = pages.len();
    let page_labels = doc.compute_page_labels(page_count);

    let mut annotations = Vec::new();
    let mut has_any_annotations = false;

    for page in &pages {
        let Some(annots_field) = page.dict_get("Annots").cloned() else {
            continue;
        };
        let annots_resolved = doc.deref(&annots_field)?;
        let Some(annot_items) = annots_resolved.as_array().map(<[_]>::to_vec) else {
            continue;
        };

        for item in annot_items {
            let annot_obj = doc.deref(&item)?;
            let Some(annot_dict) = annot_obj.as_dict().map(<[_]>::to_vec) else {
                continue;
            };
            let Some(subtype) = dict_get(&annot_dict, "Subtype").and_then(PdfObject::as_name) else {
                continue;
            };

            if is_markup_subtype(subtype) {
                has_any_annotations = true;
            }

            if let Some(mut ann) = identified_annotation(&mut doc, &annot_dict, page) {
                if let Some(label) = page_labels.get(page.page_index) {
                    ann.page_label = Some(label.clone());
                }
                annotations.push(ann);
            }
        }
    }

    Ok(ImportAnnotationsResult {
        annotations,
        page_count,
        has_any_annotations,
    })
}

fn is_markup_subtype(subtype: &str) -> bool {
    matches!(
        subtype,
        "Text"
            | "FreeText"
            | "Line"
            | "Square"
            | "Circle"
            | "Polygon"
            | "PolyLine"
            | "Highlight"
            | "Underline"
            | "Squiggly"
            | "StrikeOut"
            | "Stamp"
            | "Caret"
            | "Ink"
            | "FileAttachment"
            | "Sound"
            | "Redact"
    )
}

/// The supported annotation `dict` on `page`, with an id even when the file gives it none.
pub(crate) fn identified_annotation(
    doc: &mut PdfDocument<'_>,
    dict: &[(String, PdfObject)],
    page: &PageInfo,
) -> Option<PdfAnnotation> {
    let subtype = dict_get(dict, "Subtype").and_then(PdfObject::as_name)?;
    let mut annotation =
        extract_single_annotation(doc, dict, subtype, page.page_index, page.view)?;
    if annotation.id.is_empty() {
        annotation.id = derived_annotation_id(page, subtype, &annotation);
    }
    Some(annotation)
}

/// An id that stays the same on every read: the page, then a hash of the type, place and note.
/// The page is named by its object number, which survives removing other pages.
fn derived_annotation_id(page: &PageInfo, subtype: &str, annotation: &PdfAnnotation) -> String {
    let page_ref = if page.obj_num == 0 {
        page.page_index as u64
    } else {
        u64::from(page.obj_num)
    };
    let position = &annotation.position;
    let numbers = position
        .rects
        .iter()
        .flatten()
        .flatten()
        .chain(position.paths.iter().flatten().flatten());
    // FNV-1a.
    let hash = subtype
        .bytes()
        .chain(numbers.flat_map(|n| n.to_bits().to_le_bytes()))
        .chain(annotation.comment.bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{}{page_ref}-{hash:016x}", crate::DERIVED_ID_PREFIX)
}

fn extract_single_annotation(
    doc: &mut PdfDocument<'_>,
    dict: &[(String, PdfObject)],
    subtype: &str,
    page_index: usize,
    page_view: [f64; 4],
) -> Option<PdfAnnotation> {
    let annotation_type = match subtype {
        "Highlight" => "highlight",
        "Underline" => "underline",
        "Squiggly" => "squiggly",
        "StrikeOut" => "strikeout",
        "Text" => "note",
        "Square" => "image",
        "Circle" => "circle",
        "FreeText" => "text",
        "Ink" => "ink",
        "Line" => "line",
        "Polygon" => "polygon",
        "PolyLine" => "polyline",
        "Stamp" => "stamp",
        "Caret" => "caret",
        _ => return None,
    };

    let has_zotero_id = doc
        .resolve_string_field(dict, "Zotero:Key")
        .is_some_and(|s| !s.is_empty())
        || doc
            .resolve_string_field(dict, "NM")
            .is_some_and(|s| s.starts_with("Zotero-"));

    let id = doc.extract_annotation_id(dict).unwrap_or_default();

    let (position, top_y) = match annotation_type {
        "highlight" | "underline" | "squiggly" | "strikeout" | "note" | "image" | "circle"
        | "stamp" | "caret" => {
            let quad_rects = doc
                .resolve_number_array(dict, "QuadPoints")
                .filter(|qp| !qp.is_empty() && qp.len() % 8 == 0)
                .map(|qp| quad_points_to_rects(&qp));
            let mut rects = if let Some(qr) = quad_rects {
                qr
            } else if let Some(rect) = doc.resolve_rect_field(dict, "Rect") {
                vec![rect]
            } else {
                return None;
            };

            for r in &mut rects {
                for v in r.iter_mut() {
                    *v = round3(*v);
                }
            }
            // Sort top-to-bottom, left-to-right (matching Zotero's read.js)
            rects.sort_by(|a, b| {
                b[1].total_cmp(&a[1])
                    .then_with(|| a[0].total_cmp(&b[0]))
            });
            let top_y = rects[0][3];
            (
                AnnotationPosition {
                    page_index,
                    rects: Some(rects),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                top_y,
            )
        }
        "line" => {
            let rect = doc.resolve_rect_field(dict, "Rect").map(|mut r| {
                for v in &mut r {
                    *v = round3(*v);
                }
                r
            });
            let l_coords = doc
                .resolve_number_array(dict, "L")
                .filter(|v| v.len() >= 4)
                .map(|v| v.into_iter().take(4).map(round3).collect::<Vec<_>>());
            let top_y = rect
                .map(|r| r[3])
                .or_else(|| l_coords.as_ref().map(|c| c[1].max(c[3])))?;
            let width = dict_get(dict, "BS")
                .cloned()
                .and_then(|bs| doc.deref(&bs).ok())
                .and_then(|bs| {
                    bs.as_dict()
                        .and_then(|d| dict_get(d, "W"))
                        .and_then(PdfObject::as_f64)
                })
                .map(round3);
            (
                AnnotationPosition {
                    page_index,
                    rects: rect.map(|r| vec![r]),
                    paths: l_coords.map(|c| vec![c]),
                    width,
                    rotation: None,
                    font_size: None,
                },
                top_y,
            )
        }
        "polygon" | "polyline" => {
            let rect = doc.resolve_rect_field(dict, "Rect").map(|mut r| {
                for v in &mut r {
                    *v = round3(*v);
                }
                r
            });
            let verts = doc
                .resolve_number_array(dict, "Vertices")
                .filter(|v| v.len() >= 4 && v.len() % 2 == 0)
                .map(|v| v.into_iter().map(round3).collect::<Vec<_>>());
            let top_y = rect
                .map(|r| r[3])
                .or_else(|| {
                    verts
                        .as_ref()
                        .and_then(|v| v.chunks_exact(2).map(|p| p[1]).reduce(f64::max))
                })?;
            let width = dict_get(dict, "BS")
                .cloned()
                .and_then(|bs| doc.deref(&bs).ok())
                .and_then(|bs| {
                    bs.as_dict()
                        .and_then(|d| dict_get(d, "W"))
                        .and_then(PdfObject::as_f64)
                })
                .map(round3);
            (
                AnnotationPosition {
                    page_index,
                    rects: rect.map(|r| vec![r]),
                    paths: verts.map(|v| vec![v]),
                    width,
                    rotation: None,
                    font_size: None,
                },
                top_y,
            )
        }
        "text" => {
            let mut rect = doc
                .resolve_rect_field(dict, "Zotero:Rect")
                .or_else(|| doc.resolve_rect_field(dict, "Rect"))?;
            for v in &mut rect {
                *v = round3(*v);
            }
            let rotation = dict_get(dict, "Zotero:Rotation")
                .and_then(PdfObject::as_f64)
                .map(|r| (r.round() as i32).rem_euclid(360));
            let font_size = dict_get(dict, "Zotero:FontSize")
                .and_then(PdfObject::as_f64)
                .map(|f| (f * 10.0).round() / 10.0);
            let top_y = rect[3];
            (
                AnnotationPosition {
                    page_index,
                    rects: Some(vec![rect]),
                    paths: None,
                    width: None,
                    rotation,
                    font_size,
                },
                top_y,
            )
        }
        "ink" => {
            let ink_list_raw = dict_get(dict, "InkList")?.clone();
            let ink_list_resolved = doc.deref(&ink_list_raw).ok()?;
            let raw_paths = ink_list_resolved.as_array()?.to_vec();
            let mut paths = Vec::with_capacity(raw_paths.len());
            let mut max_y = f64::NEG_INFINITY;

            for path_obj in raw_paths {
                let path_resolved = doc.deref(&path_obj).ok()?;
                let nums = path_resolved.as_array()?;
                if nums.is_empty() || nums.len() % 2 != 0 {
                    return None;
                }
                let mut coords = Vec::with_capacity(nums.len());
                for (idx, n) in nums.iter().enumerate() {
                    let val = round3(n.as_f64()?);
                    if idx % 2 == 1 && val > max_y {
                        max_y = val;
                    }
                    coords.push(val);
                }
                paths.push(coords);
            }
            if paths.is_empty() {
                return None;
            }
            let width = dict_get(dict, "BS")
                .cloned()
                .and_then(|bs| doc.deref(&bs).ok())
                .and_then(|bs| bs.as_dict().and_then(|d| dict_get(d, "W")).and_then(PdfObject::as_f64))
                .map(round3)
                .unwrap_or(1.0);
            let top_y = if max_y.is_finite() { max_y } else { 0.0 };
            (
                AnnotationPosition {
                    page_index,
                    rects: None,
                    paths: Some(paths),
                    width: Some(width),
                    rotation: None,
                    font_size: None,
                },
                top_y,
            )
        }
        _ => return None,
    };

    let mut comment = doc.resolve_string_field(dict, "Contents").unwrap_or_default();
    if comment.is_empty() && subtype == "Stamp" {
        if let Some(name) = dict_get(dict, "Name").and_then(PdfObject::as_name) {
            comment = name.to_owned();
        }
    }
    let author_name = doc
        .resolve_string_field(dict, "Zotero:AuthorName")
        .filter(|s| !s.is_empty())
        .or_else(|| doc.resolve_string_field(dict, "T"))
        .unwrap_or_default();
    let date_modified = doc
        .resolve_string_field(dict, "M")
        .map(|s| pdf_date_to_iso(&s))
        .unwrap_or_default();

    let color_nums = doc
        .resolve_number_array(dict, "Zotero:Color")
        .or_else(|| doc.resolve_number_array(dict, "C"))
        .or_else(|| doc.resolve_number_array(dict, "IC"));
    let color = color_nums
        .as_deref()
        .and_then(pdf_color_to_hex)
        .unwrap_or_default();

    let tags = doc
        .resolve_string_field(dict, "Zotero:Tags")
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default();

    let transferable = matches!(subtype, "Text" | "Highlight" | "Underline" | "Squiggly")
        || (matches!(
            subtype,
            "Square" | "Circle" | "Ink" | "FreeText" | "Line" | "Polygon" | "PolyLine" | "Stamp" | "Caret"
        ) && has_zotero_id);

    let top = (page_view[3] - top_y).max(0.0).floor() as u32;
    let sort_index = format!(
        "{:05}|000000|{:05}",
        page_index.min(99999),
        top.min(99999)
    );

    Some(PdfAnnotation {
        id,
        annotation_type: annotation_type.to_owned(),
        text: None,
        comment,
        color,
        page_label: None,
        sort_index: Some(sort_index),
        position,
        author_name,
        date_modified,
        tags,
        transferable: Some(transferable),
    })
}

fn quad_points_to_rects(qp: &[f64]) -> Vec<[f64; 4]> {
    let mut rects = Vec::with_capacity(qp.len() / 8);
    for quad in qp.chunks_exact(8) {
        let min_x = quad[0].min(quad[2]).min(quad[4]).min(quad[6]);
        let max_x = quad[0].max(quad[2]).max(quad[4]).max(quad[6]);
        let min_y = quad[1].min(quad[3]).min(quad[5]).min(quad[7]);
        let max_y = quad[1].max(quad[3]).max(quad[5]).max(quad[7]);
        rects.push([min_x, min_y, max_x, max_y]);
    }
    rects
}

pub(crate) fn normalize_rect(r: [f64; 4]) -> [f64; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

pub(crate) fn round3(v: f64) -> f64 {
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn compute_page_view(media_box: [f64; 4], crop_box: Option<[f64; 4]>) -> [f64; 4] {
    let Some(crop) = crop_box else {
        return media_box;
    };
    let x0 = media_box[0].max(crop[0]);
    let y0 = media_box[1].max(crop[1]);
    let x1 = media_box[2].min(crop[2]);
    let y1 = media_box[3].min(crop[3]);
    if x1 > x0 && y1 > y0 {
        [x0, y0, x1, y1]
    } else {
        media_box
    }
}

fn pdf_color_to_hex(components: &[f64]) -> Option<String> {
    let rgb = match components.len() {
        0 => return None,
        1 => {
            let g = components[0].clamp(0.0, 1.0);
            [g, g, g]
        }
        3 => [
            components[0].clamp(0.0, 1.0),
            components[1].clamp(0.0, 1.0),
            components[2].clamp(0.0, 1.0),
        ],
        4 => {
            let c = components[0].clamp(0.0, 1.0);
            let m = components[1].clamp(0.0, 1.0);
            let y = components[2].clamp(0.0, 1.0);
            let k = components[3].clamp(0.0, 1.0);
            [
                (1.0 - c) * (1.0 - k),
                (1.0 - m) * (1.0 - k),
                (1.0 - y) * (1.0 - k),
            ]
        }
        _ => return None,
    };
    let r = (rgb[0] * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (rgb[1] * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (rgb[2] * 255.0).round().clamp(0.0, 255.0) as u8;
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

/// Decode a PDF string (UTF-16BE BOM, UTF-16LE BOM, UTF-8 BOM, or PDFDocEncoding).
pub(crate) fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]));
        return char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect();
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]));
        return char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect();
    }
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    bytes.iter().map(|&b| pdf_doc_encoding_char(b)).collect()
}

fn pdf_doc_encoding_char(b: u8) -> char {
    match b {
        0x00..=0x7F => b as char,
        0x80 => '\u{2022}',
        0x81 => '\u{2020}',
        0x82 => '\u{2021}',
        0x83 => '\u{2026}',
        0x84 => '\u{2014}',
        0x85 => '\u{2013}',
        0x86 => '\u{0192}',
        0x87 => '\u{2044}',
        0x88 => '\u{2039}',
        0x89 => '\u{203A}',
        0x8A => '\u{2212}',
        0x8B => '\u{2030}',
        0x8C => '\u{201E}',
        0x8D => '\u{201C}',
        0x8E => '\u{201D}',
        0x8F => '\u{2018}',
        0x90 => '\u{2019}',
        0x91 => '\u{201A}',
        0x92 => '\u{2122}',
        0x93 => '\u{FB01}',
        0x94 => '\u{FB02}',
        0x95 => '\u{0141}',
        0x96 => '\u{0152}',
        0x97 => '\u{0160}',
        0x98 => '\u{0178}',
        0x99 => '\u{017D}',
        0x9A => '\u{0131}',
        0x9B => '\u{0142}',
        0x9C => '\u{0153}',
        0x9D => '\u{0161}',
        0x9E => '\u{017E}',
        0x9F => '\u{FFFD}',
        0xA0 => '\u{20AC}',
        0xA1..=0xFF => b as char,
    }
}

/// Convert PDF date `D:YYYYMMDDHHmmSSOHH'mm'` to ISO-8601 UTC `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn pdf_date_to_iso(raw: &str) -> String {
    let s = raw.trim().strip_prefix("D:").unwrap_or(raw.trim());
    let bytes = s.as_bytes();
    if bytes.len() < 4 || !bytes[0..4].iter().all(u8::is_ascii_digit) {
        return String::new();
    }
    let parse_2 = |pos: usize, default: i64| -> (i64, usize) {
        if pos + 2 <= bytes.len() && bytes[pos..pos + 2].iter().all(u8::is_ascii_digit) {
            let v = ((bytes[pos] - b'0') as i64) * 10 + ((bytes[pos + 1] - b'0') as i64);
            (v, pos + 2)
        } else {
            (default, pos)
        }
    };

    let year: i64 = s[0..4].parse().unwrap_or(1970);
    let (month, p) = parse_2(4, 1);
    let (day, p) = parse_2(p, 1);
    let (hour, p) = parse_2(p, 0);
    let (min, p) = parse_2(p, 0);
    let (sec, p) = parse_2(p, 0);

    let mut tz_offset_secs = 0i64;
    if p < bytes.len() {
        let sign = match bytes[p] {
            b'+' => 1i64,
            b'-' => -1i64,
            _ => 0i64,
        };
        if sign != 0 {
            let (tz_h, p2) = parse_2(p + 1, 0);
            let p3 = if p2 < bytes.len() && (bytes[p2] == b'\'' || bytes[p2] == b':') {
                p2 + 1
            } else {
                p2
            };
            let (tz_m, _) = parse_2(p3, 0);
            tz_offset_secs = sign * (tz_h * 3600 + tz_m * 60);
        }
    }

    let days = days_from_civil(year, month.clamp(1, 12), day.clamp(1, 31));
    let total_secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    let utc_days = total_secs.div_euclid(86_400);
    let rem_secs = total_secs.rem_euclid(86_400);
    let (uy, um, ud) = civil_from_days(utc_days);
    let uh = rem_secs / 3600;
    let umin = (rem_secs % 3600) / 60;
    let usec = rem_secs % 60;
    format!("{uy:04}-{um:02}-{ud:02}T{uh:02}:{umin:02}:{usec:02}Z")
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm (inverse of `days_from_civil`).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m, d)
}

fn to_roman(mut n: u32) -> String {
    const TABLE: &[(u32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    out
}

fn to_alpha(n: u32) -> String {
    if n == 0 {
        return String::new();
    }
    let idx = ((n - 1) % 26) as u8;
    let repeat = ((n - 1) / 26) as usize + 1;
    let ch = (b'A' + idx) as char;
    std::iter::repeat_n(ch, repeat).collect()
}

/// Detect whether a PDF contains any digital signature field (`/FT /Sig`) or `/DocMDP` entry.
///
/// Performs both a fast byte scan (catches signatures even when a PDF is encrypted
/// with an unknown password) and a structured object scan (catches signatures stored
/// inside compressed `/ObjStm` streams).
pub(crate) fn has_digital_signature(pdf_bytes: &[u8], password: Option<&str>) -> bool {
    if contains_sig_marker(pdf_bytes) {
        return true;
    }
    let Ok(mut doc) = PdfDocument::parse_with_password(pdf_bytes, password) else {
        return false;
    };
    let Some(root_ref) = dict_get(&doc.trailer, "Root").cloned() else {
        return false;
    };
    let Ok(root) = doc.deref(&root_ref) else {
        return false;
    };
    let Some(root_dict) = root.as_dict().map(<[_]>::to_vec) else {
        return false;
    };
    if let Some(perms_ref) = dict_get(&root_dict, "Perms").cloned() {
        if let Ok(perms) = doc.deref(&perms_ref) {
            if perms
                .as_dict()
                .is_some_and(|d| dict_get(d, "DocMDP").is_some())
            {
                return true;
            }
        }
    }
    if let Some(acro_ref) = dict_get(&root_dict, "AcroForm").cloned() {
        if let Ok(acro) = doc.deref(&acro_ref) {
            if let Some(fields_ref) = acro.as_dict().and_then(|d| dict_get(d, "Fields")).cloned() {
                if let Ok(fields) = doc.deref(&fields_ref) {
                    if let Some(arr) = fields.as_array().map(<[_]>::to_vec) {
                        if fields_have_signature(&mut doc, &arr, 0) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    if let Ok(pages) = doc.collect_pages() {
        for page in pages {
            if let Some(annots_ref) = page.dict_get("Annots").cloned() {
                if let Ok(annots) = doc.deref(&annots_ref) {
                    if let Some(arr) = annots.as_array().map(<[_]>::to_vec) {
                        if fields_have_signature(&mut doc, &arr, 0) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn contains_sig_marker(bytes: &[u8]) -> bool {
    const MARKERS: &[&[u8]] = &[
        b"/DocMDP",
        b"/FT /Sig",
        b"/FT/Sig",
        b"/FT\n/Sig",
        b"/FT\r/Sig",
        b"/Type /Sig",
        b"/Type/Sig",
        b"/Type\n/Sig",
    ];
    MARKERS.iter().any(|m| find_subslice(bytes, m).is_some())
}

fn fields_have_signature(doc: &mut PdfDocument<'_>, items: &[PdfObject], depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    for item in items {
        let Ok(obj) = doc.deref(item) else {
            continue;
        };
        let Some(dict) = obj.as_dict().map(<[_]>::to_vec) else {
            continue;
        };
        if dict_get(&dict, "FT").and_then(PdfObject::as_name) == Some("Sig")
            || dict_get(&dict, "Type").and_then(PdfObject::as_name) == Some("Sig")
        {
            return true;
        }
        if let Some(v_obj) = dict_get(&dict, "V").cloned() {
            if let Ok(v) = doc.deref(&v_obj) {
                if v.as_dict()
                    .and_then(|d| dict_get(d, "Type"))
                    .and_then(PdfObject::as_name)
                    == Some("Sig")
                {
                    return true;
                }
            }
        }
        if let Some(kids_obj) = dict_get(&dict, "Kids").cloned() {
            if let Ok(kids) = doc.deref(&kids_obj) {
                if let Some(arr) = kids.as_array().map(<[_]>::to_vec) {
                    if fields_have_signature(doc, &arr, depth + 1) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Inherited page metadata used by structural page extraction (`pages.rs`).
#[derive(Debug, Clone)]
pub(crate) struct InheritedPageInfo {
    pub(crate) dict: Vec<(String, PdfObject)>,
    pub(crate) media_box: [f64; 4],
    pub(crate) crop_box: Option<[f64; 4]>,
    pub(crate) rotate: Option<i64>,
    pub(crate) resources: Option<PdfObject>,
}

impl<'a> PdfDocument<'a> {
    pub(crate) fn collect_pages_with_inheritance(
        &mut self,
    ) -> CoreResult<Vec<InheritedPageInfo>> {
        let root_ref = dict_get(&self.trailer, "Root")
            .cloned()
            .ok_or_else(|| CoreError::Unsupported("missing /Root in PDF trailer".to_owned()))?;
        let root = self.deref(&root_ref)?;
        let root_dict = root
            .as_dict()
            .ok_or_else(|| CoreError::Unsupported("/Root is not a dictionary".to_owned()))?;
        let pages_ref = dict_get(root_dict, "Pages")
            .cloned()
            .ok_or_else(|| CoreError::Unsupported("missing /Pages in PDF catalog".to_owned()))?;

        let mut pages = Vec::new();
        let mut visited = HashSet::new();
        self.collect_inherited_recursive(
            &pages_ref,
            LETTER_MEDIABOX,
            None,
            None,
            None,
            &mut visited,
            &mut pages,
        )?;
        Ok(pages)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_inherited_recursive(
        &mut self,
        node_ref: &PdfObject,
        inherited_media_box: [f64; 4],
        inherited_crop_box: Option<[f64; 4]>,
        inherited_rotate: Option<i64>,
        inherited_resources: Option<PdfObject>,
        visited: &mut HashSet<u32>,
        out: &mut Vec<InheritedPageInfo>,
    ) -> CoreResult<()> {
        if let PdfObject::Ref(n, _) = node_ref {
            if !visited.insert(*n) {
                return Ok(());
            }
        }
        let node = self.deref(node_ref)?;
        let Some(dict_slice) = node.as_dict() else {
            return Ok(());
        };
        let dict = dict_slice.to_vec();

        let media_box = self
            .resolve_rect_field(&dict, "MediaBox")
            .unwrap_or(inherited_media_box);
        let crop_box = self
            .resolve_rect_field(&dict, "CropBox")
            .or(inherited_crop_box);
        let rotate = dict_get(&dict, "Rotate")
            .and_then(PdfObject::as_i64)
            .or(inherited_rotate);
        let resources = dict_get(&dict, "Resources")
            .cloned()
            .or(inherited_resources);

        let node_type = dict_get(&dict, "Type").and_then(PdfObject::as_name);
        if node_type == Some("Pages") || dict_get(&dict, "Kids").is_some() {
            if let Some(kids_obj) = dict_get(&dict, "Kids").cloned() {
                let kids_resolved = self.deref(&kids_obj)?;
                if let Some(kids) = kids_resolved.as_array() {
                    let kids_vec = kids.to_vec();
                    for kid in kids_vec {
                        self.collect_inherited_recursive(
                            &kid,
                            media_box,
                            crop_box,
                            rotate,
                            resources.clone(),
                            visited,
                            out,
                        )?;
                    }
                }
            }
        } else {
            out.push(InheritedPageInfo {
                dict,
                media_box,
                crop_box,
                rotate,
                resources,
            });
        }
        Ok(())
    }
}

fn read_be_u64(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in bytes {
        val = (val << 8) | (b as u64);
    }
    val
}

fn find_startxref(data: &[u8]) -> CoreResult<usize> {
    let search_start = data.len().saturating_sub(4096);
    let rel = rfind_subslice(&data[search_start..], b"startxref")
        .map(|i| search_start + i)
        .or_else(|| rfind_subslice(data, b"startxref"))
        .ok_or_else(|| CoreError::Unsupported("missing startxref in PDF".to_owned()))?;
    let mut parser = Parser::new(data, rel + b"startxref".len());
    parser
        .parse_usize()
        .ok_or_else(|| CoreError::Unsupported("malformed startxref offset in PDF".to_owned()))
}

pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Zero-copy recursive-descent PDF object parser.
struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn read_byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(b) = self.peek() {
            if is_pdf_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn peek_keyword(&self, kw: &[u8]) -> bool {
        if !self.data[self.pos..].starts_with(kw) {
            return false;
        }
        match self.data.get(self.pos + kw.len()) {
            None => true,
            Some(&b) => is_pdf_ws(b) || is_pdf_delim(b),
        }
    }

    fn parse_u32(&mut self) -> Option<u32> {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.data[start..self.pos])
            .ok()?
            .parse::<u32>()
            .ok()
    }

    fn parse_usize(&mut self) -> Option<usize> {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.data[start..self.pos])
            .ok()?
            .parse::<usize>()
            .ok()
    }

    fn parse_indirect_object(
        &mut self,
        resolved_length: Option<usize>,
    ) -> CoreResult<(u32, u16, PdfObject)> {
        let obj_num = self
            .parse_u32()
            .ok_or_else(|| CoreError::Unsupported("expected object number".to_owned()))?;
        let gen_num = self
            .parse_u32()
            .ok_or_else(|| CoreError::Unsupported("expected generation number".to_owned()))?
            as u16;
        self.skip_ws_and_comments();
        if !self.peek_keyword(b"obj") {
            return Err(CoreError::Unsupported(
                "expected 'obj' keyword in indirect object".to_owned(),
            ));
        }
        self.pos += 3;

        let value = self.parse_object()?;
        self.skip_ws_and_comments();

        if let PdfObject::Dict(dict) = value {
            if self.peek_keyword(b"stream") {
                self.pos += 6;
                // Consume single EOL after `stream`
                if self.data[self.pos..].starts_with(b"\r\n") {
                    self.pos += 2;
                } else if self.peek() == Some(b'\n') || self.peek() == Some(b'\r') {
                    self.pos += 1;
                }

                let stream_start = self.pos;
                let direct_len = dict_get(&dict, "Length")
                    .and_then(PdfObject::as_i64)
                    .and_then(|v| usize::try_from(v).ok())
                    .or(resolved_length);

                let stream_bytes = match direct_len {
                    Some(len) if stream_start.saturating_add(len) <= self.data.len() => {
                        let end = stream_start + len;
                        let mut check = Parser::new(self.data, end);
                        check.skip_ws_and_comments();
                        if check.peek_keyword(b"endstream") {
                            self.pos = check.pos + b"endstream".len();
                            self.data[stream_start..end].to_vec()
                        } else {
                            self.scan_until_endstream(stream_start)?
                        }
                    }
                    _ => self.scan_until_endstream(stream_start)?,
                };

                return Ok((
                    obj_num,
                    gen_num,
                    PdfObject::Stream {
                        dict,
                        data: stream_bytes,
                    },
                ));
            }
            return Ok((obj_num, gen_num, PdfObject::Dict(dict)));
        }

        Ok((obj_num, gen_num, value))
    }

    fn scan_until_endstream(&mut self, stream_start: usize) -> CoreResult<Vec<u8>> {
        let rel = find_subslice(&self.data[stream_start..], b"endstream").ok_or_else(|| {
            CoreError::Unsupported("unterminated PDF stream (missing endstream)".to_owned())
        })?;
        let mut end = stream_start + rel;
        if end >= stream_start + 2 && &self.data[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end > stream_start
            && (self.data[end - 1] == b'\n' || self.data[end - 1] == b'\r')
        {
            end -= 1;
        }
        self.pos = stream_start + rel + b"endstream".len();
        Ok(self.data[stream_start..end].to_vec())
    }

    fn parse_object(&mut self) -> CoreResult<PdfObject> {
        self.parse_object_depth(0)
    }

    fn parse_object_depth(&mut self, depth: usize) -> CoreResult<PdfObject> {
        if depth > 64 {
            return Err(CoreError::Unsupported(
                "PDF object nesting depth exceeded".to_owned(),
            ));
        }
        self.skip_ws_and_comments();
        let b = self
            .peek()
            .ok_or_else(|| CoreError::Unsupported("unexpected EOF while parsing PDF object".to_owned()))?;

        match b {
            b'(' => Ok(PdfObject::Str(self.parse_literal_string()?)),
            b'<' => {
                if self.data[self.pos..].starts_with(b"<<") {
                    self.parse_dict(depth + 1)
                } else {
                    Ok(PdfObject::Str(self.parse_hex_string()?))
                }
            }
            b'[' => self.parse_array(depth + 1),
            b'/' => Ok(PdfObject::Name(self.parse_name())),
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.parse_number_or_ref(),
            _ => {
                if self.peek_keyword(b"true") {
                    self.pos += 4;
                    Ok(PdfObject::Bool(true))
                } else if self.peek_keyword(b"false") {
                    self.pos += 5;
                    Ok(PdfObject::Bool(false))
                } else if self.peek_keyword(b"null") {
                    self.pos += 4;
                    Ok(PdfObject::Null)
                } else {
                    Err(CoreError::Unsupported(format!(
                        "unexpected token byte 0x{b:02X} at offset {}",
                        self.pos
                    )))
                }
            }
        }
    }

    fn parse_literal_string(&mut self) -> CoreResult<Vec<u8>> {
        self.pos += 1; // skip '('
        let mut out = Vec::new();
        let mut paren_depth = 1u32;

        while let Some(b) = self.read_byte() {
            match b {
                b'(' => {
                    paren_depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        return Ok(out);
                    }
                    out.push(b')');
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                b'\\' => {
                    let Some(esc) = self.read_byte() else {
                        break;
                    };
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = (esc - b'0') as u16;
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d) if (b'0'..=b'7').contains(&d) => {
                                        self.pos += 1;
                                        val = val * 8 + (d - b'0') as u16;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        Err(CoreError::Unsupported(
            "unterminated PDF literal string".to_owned(),
        ))
    }

    fn parse_hex_string(&mut self) -> CoreResult<Vec<u8>> {
        self.pos += 1; // skip '<'
        let mut out = Vec::new();
        let mut high: Option<u8> = None;

        while let Some(b) = self.read_byte() {
            if b == b'>' {
                if let Some(h) = high {
                    out.push(h << 4);
                }
                return Ok(out);
            }
            if is_pdf_ws(b) {
                continue;
            }
            let nibble = hex_val(b).ok_or_else(|| {
                CoreError::Unsupported("invalid hex digit in PDF hex string".to_owned())
            })?;
            if let Some(h) = high.take() {
                out.push((h << 4) | nibble);
            } else {
                high = Some(nibble);
            }
        }
        Err(CoreError::Unsupported(
            "unterminated PDF hex string".to_owned(),
        ))
    }

    fn parse_name(&mut self) -> String {
        self.pos += 1; // skip '/'
        let mut bytes = Vec::new();
        while let Some(b) = self.peek() {
            if is_pdf_ws(b) || is_pdf_delim(b) {
                break;
            }
            self.pos += 1;
            if b == b'#' && self.pos + 1 < self.data.len() {
                if let (Some(hi), Some(lo)) = (
                    hex_val(self.data[self.pos]),
                    hex_val(self.data[self.pos + 1]),
                ) {
                    bytes.push((hi << 4) | lo);
                    self.pos += 2;
                    continue;
                }
            }
            bytes.push(b);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn parse_array(&mut self, depth: usize) -> CoreResult<PdfObject> {
        self.pos += 1; // skip '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(PdfObject::Array(items));
            }
            items.push(self.parse_object_depth(depth)?);
        }
    }

    fn parse_dict(&mut self, depth: usize) -> CoreResult<PdfObject> {
        self.pos += 2; // skip '<<'
        let mut entries = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.data[self.pos..].starts_with(b">>") {
                self.pos += 2;
                return Ok(PdfObject::Dict(entries));
            }
            if self.peek() != Some(b'/') {
                return Err(CoreError::Unsupported(format!(
                    "expected /Name key in PDF dictionary at offset {}",
                    self.pos
                )));
            }
            let key = self.parse_name();
            let val = self.parse_object_depth(depth)?;
            entries.push((key, val));
        }
    }

    fn parse_number_or_ref(&mut self) -> CoreResult<PdfObject> {
        let start = self.pos;
        let mut is_real = false;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else if b == b'.' && !is_real {
                is_real = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let token = std::str::from_utf8(&self.data[start..self.pos])
            .map_err(|_| CoreError::Unsupported("non-UTF8 PDF number".to_owned()))?;

        if is_real {
            let val = token.parse::<f64>().map_err(|_| {
                CoreError::Unsupported(format!("invalid PDF real number '{token}'"))
            })?;
            return Ok(PdfObject::Real(val));
        }

        let int_val = token.parse::<i64>().map_err(|_| {
            CoreError::Unsupported(format!("invalid PDF integer '{token}'"))
        })?;

        // Look ahead for indirect reference `N G R`
        if int_val > 0 {
            let saved = self.pos;
            if let Some(gen_num) = self.parse_u32() {
                self.skip_ws_and_comments();
                if self.peek_keyword(b"R") {
                    self.pos += 1;
                    return Ok(PdfObject::Ref(int_val as u32, gen_num as u16));
                }
            }
            self.pos = saved;
        }

        Ok(PdfObject::Int(int_val))
    }
}
