//! Bounded PDF stream filters and predictors (ISO 32000-2 §7.4).
//!
//! Supports filter chains (`/Filter /Name` or `/Filter [/F1 /F2]`) with
//! `/DecodeParms`:
//! - `/FlateDecode` (`Fl`) — zlib with raw-deflate fallback
//! - `/LZWDecode` (`LZW`) — variable 9–12 bit codes, `EarlyChange` default `1`
//! - `/ASCII85Decode` (`A85`) — base-85 with `z` shorthand and `~>` EOD
//! - `/ASCIIHexDecode` (`AHx`) — hex pairs with `>` EOD and odd-nibble pad
//! - `/RunLengthDecode` (`RL`) — PackBits-style runs with `128` EOD
//! - Predictors: TIFF Predictor `2` (1/2/4/8/16 bpc) and PNG Predictors `10..=15`
//!   (`None`, `Sub`, `Up`, `Average`, `Paeth`).
//!
//! Every decoder is bounded by `MAX_DECODED_STREAM_BYTES` (64 MiB) to guard
//! against decompression bombs.

use std::collections::HashMap;
use std::io::Read as _;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use zn_base::error::{CoreError, CoreResult};

use crate::read::{PdfObject, dict_get};

/// Hard ceiling on decoded output per filter stage (64 MiB).
pub const MAX_DECODED_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of chained filters allowed on a single stream.
pub const MAX_FILTER_CHAIN_LEN: usize = 8;

/// Stream filter parameters extracted from `/DecodeParms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PredictorParams {
    pub predictor: i64,
    pub colors: i64,
    pub bits_per_component: i64,
    pub columns: i64,
    pub early_change: i64,
}

impl Default for PredictorParams {
    fn default() -> Self {
        Self {
            predictor: 1,
            colors: 1,
            bits_per_component: 8,
            columns: 1,
            early_change: 1,
        }
    }
}

impl PredictorParams {
    pub(crate) fn from_dict(parms: &[(String, PdfObject)]) -> Self {
        Self {
            predictor: dict_get(parms, "Predictor")
                .and_then(PdfObject::as_i64)
                .unwrap_or(1),
            colors: dict_get(parms, "Colors")
                .and_then(PdfObject::as_i64)
                .unwrap_or(1),
            bits_per_component: dict_get(parms, "BitsPerComponent")
                .and_then(PdfObject::as_i64)
                .unwrap_or(8),
            columns: dict_get(parms, "Columns")
                .and_then(PdfObject::as_i64)
                .unwrap_or(1),
            early_change: dict_get(parms, "EarlyChange")
                .and_then(PdfObject::as_i64)
                .unwrap_or(1),
        }
    }
}

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode a PDF stream using its `/Filter` and `/DecodeParms` dictionary entries.
pub(crate) fn decode_stream_dict(dict: &[(String, PdfObject)], raw: &[u8]) -> CoreResult<Vec<u8>> {
    decode_stream_dict_bounded(dict, raw, MAX_DECODED_STREAM_BYTES)
}

/// Decode a PDF stream with an explicit output limit per stage.
pub(crate) fn decode_stream_dict_bounded(
    dict: &[(String, PdfObject)],
    raw: &[u8],
    max_output: usize,
) -> CoreResult<Vec<u8>> {
    let filter_obj = dict_get(dict, "Filter");
    let filters: Vec<&str> = match filter_obj {
        None | Some(PdfObject::Null) => Vec::new(),
        Some(PdfObject::Name(n)) => vec![n.as_str()],
        Some(PdfObject::Array(arr)) => arr.iter().filter_map(PdfObject::as_name).collect(),
        _ => {
            return Err(CoreError::Unsupported(
                "unsupported /Filter entry in PDF stream".to_owned(),
            ));
        }
    };

    if filters.len() > MAX_FILTER_CHAIN_LEN {
        return Err(CoreError::Unsupported(format!(
            "PDF stream filter chain too long ({} filters, max {MAX_FILTER_CHAIN_LEN})",
            filters.len()
        )));
    }

    if filters.is_empty() {
        if raw.len() > max_output {
            return Err(CoreError::Unsupported(format!(
                "PDF stream exceeds maximum size limit ({max_output} bytes)"
            )));
        }
        return Ok(raw.to_vec());
    }

    let mut buf = raw.to_vec();
    for (idx, filter) in filters.iter().enumerate() {
        let params = decode_parms_for(dict, idx)
            .map(PredictorParams::from_dict)
            .unwrap_or_default();
        buf = match *filter {
            "FlateDecode" | "Fl" => {
                let decoded = flate_decode_bounded(&buf, max_output)?;
                unpredict(&decoded, &params, max_output)?
            }
            "LZWDecode" | "LZW" => {
                let decoded = lzw_decode_bounded(&buf, params.early_change != 0, max_output)?;
                unpredict(&decoded, &params, max_output)?
            }
            "ASCII85Decode" | "A85" => ascii85_decode_bounded(&buf, max_output)?,
            "ASCIIHexDecode" | "AHx" => ascii_hex_decode_bounded(&buf, max_output)?,
            "RunLengthDecode" | "RL" => run_length_decode_bounded(&buf, max_output)?,
            "Crypt" => buf, // Handled by `crypt::SecurityHandler` before filter decoding.
            other => {
                return Err(CoreError::Unsupported(format!(
                    "unsupported PDF stream filter /{other}"
                )));
            }
        };
    }
    Ok(buf)
}

fn decode_parms_for<'a>(
    dict: &'a [(String, PdfObject)],
    idx: usize,
) -> Option<&'a [(String, PdfObject)]> {
    match dict_get(dict, "DecodeParms")? {
        PdfObject::Dict(d) => Some(d.as_slice()),
        PdfObject::Array(arr) => arr.get(idx)?.as_dict(),
        _ => None,
    }
}

/// Compress bytes with zlib (`/FlateDecode`).
pub fn flate_encode(input: &[u8]) -> CoreResult<Vec<u8>> {
    use std::io::Write as _;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(input)
        .map_err(|e| CoreError::Io(format!("failed to flate-encode stream: {e}")))?;
    enc.finish()
        .map_err(|e| CoreError::Io(format!("failed to finalize flate-encoded stream: {e}")))
}

/// Decompress zlib data with raw deflate fallback, bounded to `max_output`.
pub fn flate_decode_bounded(input: &[u8], max_output: usize) -> CoreResult<Vec<u8>> {
    match read_bounded(ZlibDecoder::new(input), max_output, "FlateDecode") {
        Ok(out) => Ok(out),
        Err(CoreError::Unsupported(msg)) if msg.contains("exceeds maximum decoded size") => {
            Err(CoreError::Unsupported(msg))
        }
        Err(_) => read_bounded(DeflateDecoder::new(input), max_output, "FlateDecode"),
    }
}

fn read_bounded<R: std::io::Read>(
    reader: R,
    max_output: usize,
    name: &str,
) -> CoreResult<Vec<u8>> {
    let limit = max_output.saturating_add(1) as u64;
    let mut out = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| CoreError::Unsupported(format!("failed to decompress /{name} stream: {e}")))?;
    if out.len() > max_output {
        return Err(CoreError::Unsupported(format!(
            "/{name} stream exceeds maximum decoded size ({max_output} bytes)"
        )));
    }
    Ok(out)
}

/// Decode `/ASCIIHexDecode` with `>` EOD and trailing odd-nibble zero pad.
pub fn ascii_hex_decode_bounded(data: &[u8], max_output: usize) -> CoreResult<Vec<u8>> {
    let mut out = Vec::with_capacity((data.len() / 2).min(max_output));
    let mut hi: Option<u8> = None;
    for (i, &b) in data.iter().enumerate() {
        if is_pdf_ws(b) {
            continue;
        }
        if b == b'>' {
            break;
        }
        let nibble = hex_nibble(b).ok_or_else(|| {
            CoreError::Unsupported(format!(
                "invalid character 0x{b:02X} in /ASCIIHexDecode at offset {i}"
            ))
        })?;
        match hi.take() {
            None => hi = Some(nibble),
            Some(h) => {
                if out.len() >= max_output {
                    return Err(CoreError::Unsupported(format!(
                        "/ASCIIHexDecode stream exceeds maximum decoded size ({max_output} bytes)"
                    )));
                }
                out.push((h << 4) | nibble);
            }
        }
    }
    if let Some(h) = hi {
        if out.len() >= max_output {
            return Err(CoreError::Unsupported(format!(
                "/ASCIIHexDecode stream exceeds maximum decoded size ({max_output} bytes)"
            )));
        }
        out.push(h << 4);
    }
    Ok(out)
}

/// Encode bytes using `/ASCIIHexDecode` with trailing `>`.
pub fn ascii_hex_encode(data: &[u8]) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(data.len() * 2 + data.len() / 32 + 1);
    for (i, &b) in data.iter().enumerate() {
        if i > 0 && i % 32 == 0 {
            out.push(b'\n');
        }
        out.push(HEX[usize::from(b >> 4)]);
        out.push(HEX[usize::from(b & 0x0F)]);
    }
    out.push(b'>');
    out
}

/// Decode `/ASCII85Decode` (`z` -> 4 zero bytes, `~>` EOD, optional leading `<~`).
pub fn ascii85_decode_bounded(data: &[u8], max_output: usize) -> CoreResult<Vec<u8>> {
    let start = data
        .iter()
        .position(|&b| !is_pdf_ws(b))
        .unwrap_or(data.len());
    let body = data[start..].strip_prefix(b"<~").unwrap_or(&data[start..]);
    let mut out = Vec::with_capacity((body.len() / 5 * 4 + 4).min(max_output));
    let mut acc: u64 = 0;
    let mut n = 0usize;

    let push_bytes = |out: &mut Vec<u8>, bytes: &[u8]| -> CoreResult<()> {
        if out.len().saturating_add(bytes.len()) > max_output {
            return Err(CoreError::Unsupported(format!(
                "/ASCII85Decode stream exceeds maximum decoded size ({max_output} bytes)"
            )));
        }
        out.extend_from_slice(bytes);
        Ok(())
    };

    for (i, &b) in body.iter().enumerate() {
        match b {
            b'!'..=b'u' => {
                acc = acc * 85 + u64::from(b - b'!');
                n += 1;
                if n == 5 {
                    let v = u32::try_from(acc).map_err(|_| {
                        CoreError::Unsupported(format!(
                            "/ASCII85Decode group ending at offset {i} exceeds 2^32"
                        ))
                    })?;
                    push_bytes(&mut out, &v.to_be_bytes())?;
                    acc = 0;
                    n = 0;
                }
            }
            b'z' if n == 0 => push_bytes(&mut out, &[0u8; 4])?,
            b'z' => {
                return Err(CoreError::Unsupported(format!(
                    "invalid 'z' inside /ASCII85Decode group at offset {i}"
                )));
            }
            b'~' => break,
            b if is_pdf_ws(b) => {}
            other => {
                return Err(CoreError::Unsupported(format!(
                    "invalid byte 0x{other:02X} in /ASCII85Decode at offset {i}"
                )));
            }
        }
    }

    match n {
        0 => {}
        1 => {
            return Err(CoreError::Unsupported(
                "truncated single-byte final group in /ASCII85Decode".to_owned(),
            ));
        }
        _ => {
            for _ in n..5 {
                acc = acc * 85 + 84;
            }
            let v = u32::try_from(acc).map_err(|_| {
                CoreError::Unsupported("/ASCII85Decode final group exceeds 2^32".to_owned())
            })?;
            push_bytes(&mut out, &v.to_be_bytes()[..n - 1])?;
        }
    }
    Ok(out)
}

/// Encode bytes using `/ASCII85Decode` (`z` shorthand for zero quads, `~>` EOD).
pub fn ascii85_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 5 / 4 + data.len() / 60 + 8);
    let mut col = 0usize;
    let mut put = |out: &mut Vec<u8>, s: &[u8]| {
        for &c in s {
            if col == 75 {
                out.push(b'\n');
                col = 0;
            }
            out.push(c);
            col += 1;
        }
    };
    for chunk in data.chunks(4) {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        let mut v = u32::from_be_bytes(word);
        if v == 0 && chunk.len() == 4 {
            put(&mut out, b"z");
            continue;
        }
        let mut digits = [0u8; 5];
        for d in digits.iter_mut().rev() {
            *d = (v % 85) as u8 + b'!';
            v /= 85;
        }
        put(&mut out, &digits[..chunk.len() + 1]);
    }
    out.extend_from_slice(b"~>");
    out
}

/// Decode `/RunLengthDecode` (`0..=127` literal, `129..=255` repeat, `128` EOD).
pub fn run_length_decode_bounded(data: &[u8], max_output: usize) -> CoreResult<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len().saturating_mul(2).min(max_output));
    let mut i = 0usize;
    while let Some(&l) = data.get(i) {
        i += 1;
        match l {
            128 => break,
            0..=127 => {
                let n = usize::from(l) + 1;
                if i + n > data.len() {
                    return Err(CoreError::Unsupported(
                        "truncated literal run in /RunLengthDecode".to_owned(),
                    ));
                }
                if out.len().saturating_add(n) > max_output {
                    return Err(CoreError::Unsupported(format!(
                        "/RunLengthDecode stream exceeds maximum decoded size ({max_output} bytes)"
                    )));
                }
                out.extend_from_slice(&data[i..i + n]);
                i += n;
            }
            _ => {
                let Some(&b) = data.get(i) else {
                    return Err(CoreError::Unsupported(
                        "truncated repeat run in /RunLengthDecode".to_owned(),
                    ));
                };
                i += 1;
                let n = 257 - usize::from(l);
                if out.len().saturating_add(n) > max_output {
                    return Err(CoreError::Unsupported(format!(
                        "/RunLengthDecode stream exceeds maximum decoded size ({max_output} bytes)"
                    )));
                }
                out.resize(out.len() + n, b);
            }
        }
    }
    Ok(out)
}

/// Encode bytes using `/RunLengthDecode` with trailing `128` EOD byte.
pub fn run_length_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 128 + 2);
    let n = data.len();
    let mut i = 0usize;
    while i < n {
        let mut run = 1usize;
        while i + run < n && run < 128 && data[i + run] == data[i] {
            run += 1;
        }
        if run >= 2 {
            out.push((257 - run) as u8);
            out.push(data[i]);
            i += run;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        while j < n && j - start < 128 {
            if j + 1 < n && data[j] == data[j + 1] {
                break;
            }
            j += 1;
        }
        out.push((j - start - 1) as u8);
        out.extend_from_slice(&data[start..j]);
        i = j;
    }
    out.push(128);
    out
}

const LZW_CLEAR: u16 = 256;
const LZW_EOD: u16 = 257;
const LZW_FIRST: usize = 258;
const LZW_TABLE: usize = 4096;

fn lzw_width(next: usize, early: bool) -> u32 {
    match next + usize::from(early) {
        0..512 => 9,
        512..1024 => 10,
        1024..2048 => 11,
        _ => 12,
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    bits: u32,
}

impl BitReader<'_> {
    fn read(&mut self, n: u32) -> Option<u16> {
        while self.bits < n {
            let &b = self.data.get(self.pos)?;
            self.pos += 1;
            self.acc = (self.acc << 8) | u32::from(b);
            self.bits += 8;
        }
        self.bits -= n;
        let v = (self.acc >> self.bits) & ((1 << n) - 1);
        self.acc &= (1 << self.bits) - 1;
        Some(v as u16)
    }
}

struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    bits: u32,
}

impl BitWriter {
    fn write(&mut self, code: u16, n: u32) {
        self.acc = (self.acc << n) | u32::from(code);
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            self.out.push((self.acc >> self.bits) as u8);
        }
        self.acc &= (1 << self.bits) - 1;
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push((self.acc << (8 - self.bits)) as u8);
        }
        self.out
    }
}

/// Decode `/LZWDecode` (9–12 bit MSB-first codes, clear `256`, EOD `257`).
pub fn lzw_decode_bounded(data: &[u8], early_change: bool, max_output: usize) -> CoreResult<Vec<u8>> {
    let mut prefix = vec![0u16; LZW_TABLE];
    let mut last = vec![0u8; LZW_TABLE];
    let mut first = vec![0u8; LZW_TABLE];
    let mut len = vec![0u16; LZW_TABLE];
    for i in 0..256 {
        last[i] = i as u8;
        first[i] = i as u8;
        len[i] = 1;
    }
    let mut next = LZW_FIRST;
    let mut w = 9u32;
    let mut prev: Option<usize> = None;
    let mut reader = BitReader {
        data,
        pos: 0,
        acc: 0,
        bits: 0,
    };
    let mut out = Vec::with_capacity(data.len().saturating_mul(2).min(max_output));

    while let Some(code) = reader.read(w) {
        match code {
            LZW_CLEAR => {
                next = LZW_FIRST;
                w = 9;
                prev = None;
                continue;
            }
            LZW_EOD => break,
            _ => {}
        }
        let code = usize::from(code);
        if let Some(p) = prev {
            let head = if code < next {
                first[code]
            } else if code == next && next < LZW_TABLE {
                first[p]
            } else {
                return Err(CoreError::Unsupported(format!(
                    "/LZWDecode invalid code {code} (table next {next})"
                )));
            };
            if next < LZW_TABLE {
                prefix[next] = p as u16;
                last[next] = head;
                first[next] = first[p];
                len[next] = len[p].saturating_add(1);
                next += 1;
            }
        } else if code >= 256 {
            return Err(CoreError::Unsupported(format!(
                "/LZWDecode code {code} before any table entry"
            )));
        }
        let n = usize::from(len[code]);
        if out.len().saturating_add(n) > max_output {
            return Err(CoreError::Unsupported(format!(
                "/LZWDecode stream exceeds maximum decoded size ({max_output} bytes)"
            )));
        }
        let start = out.len();
        out.resize(start + n, 0);
        let mut c = code;
        for slot in out[start..].iter_mut().rev() {
            *slot = last[c];
            c = usize::from(prefix[c]);
        }
        prev = Some(code);
        w = lzw_width(next, early_change);
    }
    Ok(out)
}

/// Encode bytes using `/LZWDecode`-compatible MSB-first greedy LZW.
pub fn lzw_encode(data: &[u8], early_change: bool) -> Vec<u8> {
    let mut wr = BitWriter {
        out: Vec::with_capacity(data.len() / 2 + 8),
        acc: 0,
        bits: 0,
    };
    let mut dict: HashMap<(u16, u8), u16> = HashMap::new();
    let mut next = LZW_FIRST;
    let mut dnext = LZW_FIRST;
    let mut codes_since_clear = 0usize;
    wr.write(LZW_CLEAR, 9);

    let emit = |wr: &mut BitWriter, code: u16, dnext: &mut usize, since: &mut usize| {
        wr.write(code, lzw_width(*dnext, early_change));
        if *since > 0 && *dnext < LZW_TABLE {
            *dnext += 1;
        }
        *since += 1;
    };

    let Some((&b0, rest)) = data.split_first() else {
        wr.write(LZW_EOD, 9);
        return wr.finish();
    };
    let mut cur = u16::from(b0);
    for &b in rest {
        if let Some(&c) = dict.get(&(cur, b)) {
            cur = c;
            continue;
        }
        emit(&mut wr, cur, &mut dnext, &mut codes_since_clear);
        dict.insert((cur, b), next as u16);
        next += 1;
        if next == LZW_TABLE {
            wr.write(LZW_CLEAR, lzw_width(dnext, early_change));
            dict.clear();
            next = LZW_FIRST;
            dnext = LZW_FIRST;
            codes_since_clear = 0;
        }
        cur = u16::from(b);
    }
    emit(&mut wr, cur, &mut dnext, &mut codes_since_clear);
    wr.write(LZW_EOD, lzw_width(dnext, early_change));
    wr.finish()
}

struct PredictorLayout {
    bpc: usize,
    colors: usize,
    bpp: usize,
    row_bytes: usize,
    samples: usize,
}

impl PredictorLayout {
    fn from_params(p: &PredictorParams) -> CoreResult<Self> {
        let bpc = match p.bits_per_component {
            b @ (1 | 2 | 4 | 8 | 16) => b as usize,
            other => {
                return Err(CoreError::Unsupported(format!(
                    "unsupported predictor BitsPerComponent {other}"
                )));
            }
        };
        if !(1..=255).contains(&p.colors) {
            return Err(CoreError::Unsupported(format!(
                "unsupported predictor Colors {}",
                p.colors
            )));
        }
        if p.columns < 1 {
            return Err(CoreError::Unsupported(format!(
                "unsupported predictor Columns {}",
                p.columns
            )));
        }
        let colors = p.colors as usize;
        let columns = usize::try_from(p.columns).map_err(|_| {
            CoreError::Unsupported(format!("predictor Columns {} too large", p.columns))
        })?;
        let samples = columns.checked_mul(colors).ok_or_else(|| {
            CoreError::Unsupported(format!("predictor Columns {} too large", p.columns))
        })?;
        let bits = samples.checked_mul(bpc).ok_or_else(|| {
            CoreError::Unsupported(format!("predictor Columns {} too large", p.columns))
        })?;
        Ok(Self {
            bpc,
            colors,
            bpp: (colors * bpc).div_ceil(8).max(1),
            row_bytes: bits.div_ceil(8),
            samples,
        })
    }
}

/// Undo TIFF Predictor `2` or PNG Predictors `10..=15`.
pub fn unpredict(data: &[u8], params: &PredictorParams, max_output: usize) -> CoreResult<Vec<u8>> {
    match params.predictor {
        ..=1 => {
            if data.len() > max_output {
                return Err(CoreError::Unsupported(format!(
                    "predicted stream exceeds maximum size ({max_output} bytes)"
                )));
            }
            Ok(data.to_vec())
        }
        2 => {
            let layout = PredictorLayout::from_params(params)?;
            if data.len() > max_output {
                return Err(CoreError::Unsupported(format!(
                    "TIFF-predicted stream exceeds maximum size ({max_output} bytes)"
                )));
            }
            Ok(tiff_decode(&layout, data))
        }
        10..=15 => {
            let layout = PredictorLayout::from_params(params)?;
            png_decode(&layout, data, max_output)
        }
        other => Err(CoreError::Unsupported(format!(
            "unsupported PDF stream predictor {other}"
        ))),
    }
}

/// Apply TIFF Predictor `2` or PNG Predictors `10..=15` (`15` picks per-row optimum).
pub fn predict(data: &[u8], params: &PredictorParams) -> CoreResult<Vec<u8>> {
    match params.predictor {
        ..=1 => Ok(data.to_vec()),
        2 => {
            let layout = PredictorLayout::from_params(params)?;
            Ok(tiff_encode(&layout, data))
        }
        10..=15 => {
            let layout = PredictorLayout::from_params(params)?;
            Ok(png_encode(&layout, data, params.predictor))
        }
        other => Err(CoreError::Unsupported(format!(
            "unsupported PDF stream predictor {other}"
        ))),
    }
}

fn sample_get(row: &[u8], i: usize, bpc: usize) -> u16 {
    match bpc {
        16 => u16::from_be_bytes([row[2 * i], row[2 * i + 1]]),
        8 => u16::from(row[i]),
        _ => {
            let bit = i * bpc;
            let shift = 8 - bpc - bit % 8;
            u16::from(row[bit / 8] >> shift) & ((1 << bpc) - 1)
        }
    }
}

fn sample_set(row: &mut [u8], i: usize, bpc: usize, v: u16) {
    match bpc {
        16 => row[2 * i..2 * i + 2].copy_from_slice(&v.to_be_bytes()),
        8 => row[i] = v as u8,
        _ => {
            let bit = i * bpc;
            let shift = 8 - bpc - bit % 8;
            let mask = (((1u16 << bpc) - 1) << shift) as u8;
            row[bit / 8] = (row[bit / 8] & !mask) | (((v << shift) as u8) & mask);
        }
    }
}

fn tiff_decode(layout: &PredictorLayout, data: &[u8]) -> Vec<u8> {
    let mask = if layout.bpc == 16 {
        u16::MAX
    } else {
        (1u16 << layout.bpc) - 1
    };
    let mut out = data.to_vec();
    for row in out.chunks_mut(layout.row_bytes) {
        let count = (row.len() * 8 / layout.bpc).min(layout.samples);
        for i in layout.colors..count {
            let v = sample_get(row, i, layout.bpc)
                .wrapping_add(sample_get(row, i - layout.colors, layout.bpc))
                & mask;
            sample_set(row, i, layout.bpc, v);
        }
    }
    out
}

fn tiff_encode(layout: &PredictorLayout, data: &[u8]) -> Vec<u8> {
    let mask = if layout.bpc == 16 {
        u16::MAX
    } else {
        (1u16 << layout.bpc) - 1
    };
    let mut out = data.to_vec();
    for row in out.chunks_mut(layout.row_bytes) {
        let count = (row.len() * 8 / layout.bpc).min(layout.samples);
        for i in (layout.colors..count).rev() {
            let v = sample_get(row, i, layout.bpc)
                .wrapping_sub(sample_get(row, i - layout.colors, layout.bpc))
                & mask;
            sample_set(row, i, layout.bpc, v);
        }
    }
    out
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = i16::from(a);
    let b = i16::from(b);
    let c = i16::from(c);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn png_predict_byte(tag: u8, cur: &[u8], up: &[u8], i: usize, bpp: usize) -> u8 {
    let a = if i >= bpp { cur[i - bpp] } else { 0 };
    let b = up.get(i).copied().unwrap_or(0);
    let c = if i >= bpp {
        up.get(i - bpp).copied().unwrap_or(0)
    } else {
        0
    };
    match tag {
        1 => a,
        2 => b,
        3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
        4 => paeth_predictor(a, b, c),
        _ => 0,
    }
}

fn png_decode(layout: &PredictorLayout, data: &[u8], max_output: usize) -> CoreResult<Vec<u8>> {
    let stride = layout.row_bytes.saturating_add(1);
    let mut out = Vec::with_capacity(data.len().min(max_output));
    let mut prev_row = vec![0u8; layout.row_bytes.min(data.len())];

    for chunk in data.chunks(stride) {
        let Some((&tag, src)) = chunk.split_first() else {
            break;
        };
        if src.is_empty() {
            break;
        }
        if tag > 4 {
            return Err(CoreError::Unsupported(format!(
                "unsupported PNG predictor filter byte {tag}"
            )));
        }
        if out.len().saturating_add(src.len()) > max_output {
            return Err(CoreError::Unsupported(format!(
                "PNG-predicted stream exceeds maximum size ({max_output} bytes)"
            )));
        }
        let start = out.len();
        for (i, &x) in src.iter().enumerate() {
            let pred = png_predict_byte(tag, &out[start..], &prev_row, i, layout.bpp);
            out.push(x.wrapping_add(pred));
        }
        let copy_len = src.len().min(prev_row.len());
        prev_row[..copy_len].copy_from_slice(&out[start..start + copy_len]);
    }
    Ok(out)
}

fn png_filter_row(tag: u8, cur: &[u8], up: &[u8], bpp: usize, dst: &mut Vec<u8>) {
    dst.clear();
    dst.push(tag);
    for (i, &x) in cur.iter().enumerate() {
        dst.push(x.wrapping_sub(png_predict_byte(tag, cur, up, i, bpp)));
    }
}

fn png_row_cost(filtered: &[u8]) -> u64 {
    filtered[1..]
        .iter()
        .map(|&b| u64::from((b as i8).unsigned_abs()))
        .sum()
}

fn png_encode(layout: &PredictorLayout, data: &[u8], predictor: i64) -> Vec<u8> {
    let rows = data.len().div_ceil(layout.row_bytes.max(1));
    let mut out = Vec::with_capacity(data.len() + rows);
    let zeros = vec![0u8; layout.row_bytes.min(data.len())];
    let mut best = Vec::new();
    let mut trial = Vec::new();
    let mut up: &[u8] = &zeros;

    for cur in data.chunks(layout.row_bytes) {
        let up_row = &up[..cur.len().min(up.len())];
        if predictor == 15 {
            png_filter_row(0, cur, up_row, layout.bpp, &mut best);
            let mut best_cost = png_row_cost(&best);
            for tag in 1..=4 {
                png_filter_row(tag, cur, up_row, layout.bpp, &mut trial);
                let c = png_row_cost(&trial);
                if c < best_cost {
                    best_cost = c;
                    std::mem::swap(&mut best, &mut trial);
                }
            }
        } else {
            png_filter_row((predictor - 10) as u8, cur, up_row, layout.bpp, &mut best);
        }
        out.extend_from_slice(&best);
        up = cur;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_hex_roundtrip_and_bounds() {
        let raw = b"Hello, Zinc!";
        let enc = ascii_hex_encode(raw);
        assert_eq!(ascii_hex_decode_bounded(&enc, 1024).unwrap(), raw);
        assert_eq!(
            ascii_hex_decode_bounded(b" 9 0\n1 F A > ignored", 64).unwrap(),
            [0x90, 0x1F, 0xA0]
        );
        assert!(ascii_hex_decode_bounded(&enc, 4).is_err());
    }

    #[test]
    fn ascii85_roundtrip_z_and_bomb_cap() {
        let mut data = vec![0u8; 8];
        data.extend_from_slice(b"Man ");
        data.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
        let enc = ascii85_encode(&data);
        assert!(enc.starts_with(b"zz"));
        assert_eq!(ascii85_decode_bounded(&enc, 1024).unwrap(), data);
        assert_eq!(ascii85_decode_bounded(b"<~9jqo^~>", 64).unwrap(), b"Man ");
        // Decompression bomb cap: many 'z' characters expand 4x each.
        let bomb = vec![b'z'; 64];
        assert!(ascii85_decode_bounded(&bomb, 100).is_err());
        assert_eq!(ascii85_decode_bounded(&bomb, 256).unwrap().len(), 256);
    }

    #[test]
    fn run_length_roundtrip_and_bounds() {
        let mut data = vec![b'A'; 200];
        data.extend_from_slice(b"abcdef");
        data.extend_from_slice(&[0x42; 5]);
        let enc = run_length_encode(&data);
        assert_eq!(run_length_decode_bounded(&enc, 1024).unwrap(), data);
        assert!(run_length_decode_bounded(&[129, 0, 129, 0, 128], 200).is_err());
    }

    #[test]
    fn lzw_spec_and_roundtrip() {
        let spec_in: [u8; 10] = [45, 45, 45, 45, 45, 65, 45, 45, 45, 66];
        let spec_out: [u8; 9] = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(lzw_decode_bounded(&spec_out, true, 1024).unwrap(), spec_in);
        assert_eq!(lzw_encode(&spec_in, true), spec_out);
        for early in [true, false] {
            let big: Vec<u8> = (0..12_000usize).map(|i| ((i * 37) ^ (i >> 3)) as u8).collect();
            let enc = lzw_encode(&big, early);
            assert_eq!(lzw_decode_bounded(&enc, early, 64 * 1024).unwrap(), big);
        }
        assert!(lzw_decode_bounded(&lzw_encode(&vec![0u8; 10_000], true), true, 1024).is_err());
    }

    #[test]
    fn png_paeth_and_tiff_predictors_roundtrip() {
        let data: Vec<u8> = (0..96u8).map(|i| i.wrapping_mul(29).wrapping_add(7)).collect();
        for pred in [2, 10, 11, 12, 13, 14, 15] {
            let params = PredictorParams {
                predictor: pred,
                colors: 3,
                bits_per_component: 8,
                columns: 4,
                early_change: 1,
            };
            let encoded = predict(&data, &params).unwrap();
            let decoded = unpredict(&encoded, &params, 1024).unwrap();
            assert_eq!(decoded, data, "predictor {pred} roundtrip failed");
        }
    }

    #[test]
    fn chained_filter_stream_dict() {
        let payload = b"Zinc PDF chained filter test! ".repeat(20);
        let compressed = flate_encode(&payload).unwrap();
        let armored = ascii85_encode(&compressed);
        let dict = vec![(
            "Filter".to_owned(),
            PdfObject::Array(vec![
                PdfObject::Name("ASCII85Decode".to_owned()),
                PdfObject::Name("FlateDecode".to_owned()),
            ]),
        )];
        let decoded = decode_stream_dict(&dict, &armored).unwrap();
        assert_eq!(decoded, payload);
    }
}
