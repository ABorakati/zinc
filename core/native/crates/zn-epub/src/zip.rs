// SPDX-License-Identifier: MIT OR Apache-2.0
// Clean-room pure-Rust ZIP archive reader (EOCD + ZIP64, Central Directory,
// Local File Headers, Stored + Deflate, CRC-32 verification, strict path
// traversal guard, and decompressed-size zip-bomb protection).

use std::collections::HashMap;
use std::io::Read;

use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};

use crate::EpubError;

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const ZIP64_LOCATOR_SIGNATURE: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIGNATURE: u32 = 0x0606_4b50;
const CD_HEADER_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_HEADER_SIGNATURE: u32 = 0x0403_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

const FLAG_ENCRYPTED: u16 = 1 << 0;
const FLAG_UTF8: u16 = 1 << 11;

const MAX_EOCD_COMMENT: usize = 65_535;
const EOCD_MIN_SIZE: usize = 22;
const MAX_PREALLOC_BYTES: usize = 1024 * 1024;

/// Safety limits enforced when reading ZIP archives to prevent zip bombs and OOMs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipLimits {
    /// Maximum decompressed size of any single entry in bytes.
    pub max_entry_bytes: u64,
    /// Maximum total declared decompressed size across all entries in bytes.
    pub max_total_uncompressed_bytes: u64,
    /// Maximum number of entries in the Central Directory.
    pub max_entries: usize,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_entry_bytes: 64 * 1024 * 1024,
            max_total_uncompressed_bytes: 256 * 1024 * 1024,
            max_entries: 20_000,
        }
    }
}

/// Public metadata for a single normalized entry in a [`ZipArchive`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZipEntryInfo {
    /// Normalized POSIX-style relative path inside the archive (no leading `/`, no `..`).
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub compression_method: u16,
    pub crc32: u32,
    pub is_directory: bool,
}

#[derive(Debug, Clone)]
struct InternalZipEntry {
    info: ZipEntryInfo,
    local_header_offset: u64,
    flags: u16,
}

/// Pure-Rust lazy ZIP archive reader over an in-memory byte buffer.
#[derive(Debug, Clone)]
pub struct ZipArchive {
    data: Vec<u8>,
    limits: ZipLimits,
    entry_order: Vec<String>,
    entries: HashMap<String, InternalZipEntry>,
    lower_index: HashMap<String, String>,
}

/// Normalizes a ZIP entry path to a clean POSIX relative path.
///
/// Rejects empty strings, NUL bytes, Windows drive prefixes (`C:...`), leading
/// slashes (`/` or `\`), and `..` path traversal segments.
pub fn normalize_zip_path(raw_path: &str) -> Result<String, EpubError> {
    if raw_path.is_empty() {
        return Err(EpubError::ZipPath(
            "ZIP entry path must be a non-empty string".to_owned(),
        ));
    }
    if raw_path.contains('\0') {
        return Err(EpubError::ZipPath(format!(
            "ZIP entry path contains NUL byte: {raw_path:?}"
        )));
    }

    let unified = raw_path.replace('\\', "/");
    if unified.starts_with('/') || has_windows_drive_prefix(&unified) {
        return Err(EpubError::ZipPath(format!(
            "ZIP entry path must be relative: {raw_path}"
        )));
    }

    let mut clean: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(EpubError::ZipPath(format!(
                "ZIP entry path escapes archive root: {raw_path}"
            )));
        }
        clean.push(seg);
    }

    if clean.is_empty() {
        return Err(EpubError::ZipPath(format!(
            "ZIP entry path resolves to empty path: {raw_path}"
        )));
    }

    Ok(clean.join("/"))
}

/// Resolves a relative reference (e.g. `../images/cover.png`) against a base file
/// path inside a ZIP archive (e.g. `OEBPS/text/ch1.xhtml` -> `OEBPS/images/cover.png`).
///
/// Rejects references that escape above the archive root, contain NUL bytes, or
/// start with a Windows drive prefix.
pub fn resolve_zip_relative_path(
    base_file_path: &str,
    relative_ref: &str,
) -> Result<String, EpubError> {
    if relative_ref.is_empty() {
        return Err(EpubError::ZipPath(
            "Relative reference must be non-empty".to_owned(),
        ));
    }
    if relative_ref.contains('\0') {
        return Err(EpubError::ZipPath(format!(
            "Reference contains NUL byte: {relative_ref:?}"
        )));
    }

    let unified_ref = relative_ref.replace('\\', "/");
    if has_windows_drive_prefix(&unified_ref) {
        return Err(EpubError::ZipPath(format!(
            "Reference must not contain a drive prefix: {relative_ref}"
        )));
    }

    let mut stack: Vec<String> = Vec::new();
    if unified_ref.starts_with('/') {
        // Root-relative within the archive (e.g. `/OEBPS/style.css`).
    } else if !base_file_path.is_empty() {
        let normalized_base = normalize_zip_path(base_file_path)?;
        let mut base_parts: Vec<&str> = normalized_base.split('/').collect();
        // Drop the filename segment of the base file so we start from its directory.
        base_parts.pop();
        for part in base_parts {
            stack.push(part.to_owned());
        }
    }

    for seg in unified_ref.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(EpubError::ZipPath(format!(
                    "Relative path \"{relative_ref}\" escapes archive root from \"{base_file_path}\""
                )));
            }
            continue;
        }
        stack.push(seg.to_owned());
    }

    if stack.is_empty() {
        return Err(EpubError::ZipPath(format!(
            "Relative path \"{relative_ref}\" resolves to archive root from \"{base_file_path}\""
        )));
    }

    Ok(stack.join("/"))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, EpubError> {
    let slice = bytes
        .get(offset..offset.saturating_add(2))
        .ok_or_else(|| EpubError::Zip(format!("Unexpected EOF reading u16 at offset {offset}")))?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| EpubError::Zip("Invalid u16 slice length".to_owned()))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, EpubError> {
    let slice = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or_else(|| EpubError::Zip(format!("Unexpected EOF reading u32 at offset {offset}")))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| EpubError::Zip("Invalid u32 slice length".to_owned()))?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Result<u64, EpubError> {
    let slice = bytes
        .get(offset..offset.saturating_add(8))
        .ok_or_else(|| EpubError::Zip(format!("Unexpected EOF reading u64 at offset {offset}")))?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| EpubError::Zip("Invalid u64 slice length".to_owned()))?;
    Ok(u64::from_le_bytes(arr))
}

fn decode_entry_name(raw_bytes: &[u8], is_utf8: bool) -> String {
    if is_utf8 {
        return String::from_utf8_lossy(raw_bytes).into_owned();
    }
    match std::str::from_utf8(raw_bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => raw_bytes.iter().map(|&b| b as char).collect(),
    }
}

struct EocdInfo {
    total_entries: u64,
    cd_size: u64,
    cd_offset: u64,
}

fn find_eocd_offset(bytes: &[u8]) -> Result<usize, EpubError> {
    if bytes.len() < EOCD_MIN_SIZE {
        return Err(EpubError::Zip(
            "Data is too small to be a valid ZIP archive".to_owned(),
        ));
    }
    let min_offset = bytes
        .len()
        .saturating_sub(EOCD_MIN_SIZE + MAX_EOCD_COMMENT);
    let mut offset = bytes.len() - EOCD_MIN_SIZE;
    loop {
        if read_u32_le(bytes, offset)? == EOCD_SIGNATURE {
            let comment_len = usize::from(read_u16_le(bytes, offset + 20)?);
            if offset
                .checked_add(EOCD_MIN_SIZE)
                .and_then(|v| v.checked_add(comment_len))
                == Some(bytes.len())
            {
                return Ok(offset);
            }
        }
        if offset == min_offset {
            break;
        }
        offset -= 1;
    }
    Err(EpubError::Zip(
        "End of Central Directory record not found".to_owned(),
    ))
}

fn parse_eocd(bytes: &[u8]) -> Result<EocdInfo, EpubError> {
    let eocd_offset = find_eocd_offset(bytes)?;
    let mut total_entries = u64::from(read_u16_le(bytes, eocd_offset + 10)?);
    let mut cd_size = u64::from(read_u32_le(bytes, eocd_offset + 12)?);
    let mut cd_offset = u64::from(read_u32_le(bytes, eocd_offset + 16)?);

    let needs_zip64 = total_entries == 0xffff
        || cd_size == u64::from(u32::MAX)
        || cd_offset == u64::from(u32::MAX);

    if needs_zip64 && eocd_offset >= 20 {
        let locator_offset = eocd_offset - 20;
        if read_u32_le(bytes, locator_offset)? == ZIP64_LOCATOR_SIGNATURE {
            let zip64_eocd_offset_u64 = read_u64_le(bytes, locator_offset + 8)?;
            if let Ok(zip64_eocd_offset) = usize::try_from(zip64_eocd_offset_u64)
                && zip64_eocd_offset
                    .checked_add(56)
                    .is_some_and(|end| end <= bytes.len())
                    && read_u32_le(bytes, zip64_eocd_offset)? == ZIP64_EOCD_SIGNATURE
                {
                    if total_entries == 0xffff {
                        total_entries = read_u64_le(bytes, zip64_eocd_offset + 32)?;
                    }
                    if cd_size == u64::from(u32::MAX) {
                        cd_size = read_u64_le(bytes, zip64_eocd_offset + 40)?;
                    }
                    if cd_offset == u64::from(u32::MAX) {
                        cd_offset = read_u64_le(bytes, zip64_eocd_offset + 48)?;
                    }
                }
        }
    }

    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| EpubError::Zip("Central Directory bounds overflow".to_owned()))?;
    if cd_end > bytes.len() as u64 {
        return Err(EpubError::Zip(
            "Central Directory extends past end of ZIP archive".to_owned(),
        ));
    }

    Ok(EocdInfo {
        total_entries,
        cd_size,
        cd_offset,
    })
}

fn apply_zip64_extra(
    bytes: &[u8],
    extra_start: usize,
    extra_len: usize,
    uncompressed_size: &mut u64,
    compressed_size: &mut u64,
    local_header_offset: &mut u64,
) -> Result<(), EpubError> {
    let end = extra_start
        .checked_add(extra_len)
        .ok_or_else(|| EpubError::Zip("ZIP64 extra field bounds overflow".to_owned()))?;
    let mut pos = extra_start;
    while pos.checked_add(4).is_some_and(|p| p <= end) {
        let header_id = read_u16_le(bytes, pos)?;
        let data_size = usize::from(read_u16_le(bytes, pos + 2)?);
        let data_start = pos + 4;
        let Some(data_end) = data_start.checked_add(data_size) else {
            break;
        };
        if data_end > end {
            break;
        }
        if header_id == ZIP64_EXTRA_ID {
            let mut cursor = data_start;
            if *uncompressed_size == u64::from(u32::MAX) && cursor + 8 <= data_end {
                *uncompressed_size = read_u64_le(bytes, cursor)?;
                cursor += 8;
            }
            if *compressed_size == u64::from(u32::MAX) && cursor + 8 <= data_end {
                *compressed_size = read_u64_le(bytes, cursor)?;
                cursor += 8;
            }
            if *local_header_offset == u64::from(u32::MAX) && cursor + 8 <= data_end {
                *local_header_offset = read_u64_le(bytes, cursor)?;
            }
            return Ok(());
        }
        pos = data_end;
    }
    Ok(())
}

impl ZipArchive {
    /// Parses a ZIP archive from raw bytes using default [`ZipLimits`].
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Result<Self, EpubError> {
        Self::from_bytes_with_limits(bytes, ZipLimits::default())
    }

    /// Parses a ZIP archive from raw bytes with explicit safety [`ZipLimits`].
    pub fn from_bytes_with_limits(
        bytes: impl Into<Vec<u8>>,
        limits: ZipLimits,
    ) -> Result<Self, EpubError> {
        let data = bytes.into();
        let eocd = parse_eocd(&data)?;

        if eocd.total_entries > limits.max_entries as u64 {
            return Err(EpubError::ZipBomb(format!(
                "ZIP archive declares {} entries, exceeding limit of {}",
                eocd.total_entries, limits.max_entries
            )));
        }

        let mut pos = usize::try_from(eocd.cd_offset)
            .map_err(|_| EpubError::Zip("Central Directory offset exceeds address space".to_owned()))?;
        let cd_size = usize::try_from(eocd.cd_size)
            .map_err(|_| EpubError::Zip("Central Directory size exceeds address space".to_owned()))?;
        let cd_end = pos
            .checked_add(cd_size)
            .ok_or_else(|| EpubError::Zip("Central Directory end overflow".to_owned()))?;

        let cap = (eocd.total_entries as usize).min(4096);
        let mut entry_order = Vec::with_capacity(cap);
        let mut entries = HashMap::with_capacity(cap);
        let mut lower_index = HashMap::with_capacity(cap);
        let mut total_uncompressed: u64 = 0;

        for idx in 0..eocd.total_entries {
            if pos >= cd_end {
                break;
            }
            if idx as usize >= limits.max_entries {
                return Err(EpubError::ZipBomb(format!(
                    "ZIP archive exceeds maximum entry limit of {}",
                    limits.max_entries
                )));
            }
            if pos.checked_add(46).is_none_or(|p| p > cd_end) {
                return Err(EpubError::Zip(
                    "Truncated Central Directory entry".to_owned(),
                ));
            }
            let sig = read_u32_le(&data, pos)?;
            if sig != CD_HEADER_SIGNATURE {
                return Err(EpubError::Zip(format!(
                    "Invalid Central Directory signature at offset {pos}"
                )));
            }

            let flags = read_u16_le(&data, pos + 8)?;
            let compression_method = read_u16_le(&data, pos + 10)?;
            let entry_crc = read_u32_le(&data, pos + 16)?;
            let mut compressed_size = u64::from(read_u32_le(&data, pos + 20)?);
            let mut uncompressed_size = u64::from(read_u32_le(&data, pos + 24)?);
            let name_len = usize::from(read_u16_le(&data, pos + 28)?);
            let extra_len = usize::from(read_u16_le(&data, pos + 30)?);
            let comment_len = usize::from(read_u16_le(&data, pos + 32)?);
            let mut local_header_offset = u64::from(read_u32_le(&data, pos + 42)?);

            let name_start = pos + 46;
            let extra_start = name_start
                .checked_add(name_len)
                .ok_or_else(|| EpubError::Zip("Central Directory name length overflow".to_owned()))?;
            let next_pos = extra_start
                .checked_add(extra_len)
                .and_then(|v| v.checked_add(comment_len))
                .ok_or_else(|| EpubError::Zip("Central Directory entry length overflow".to_owned()))?;
            if next_pos > cd_end {
                return Err(EpubError::Zip(
                    "Central Directory entry extends past Central Directory bounds".to_owned(),
                ));
            }

            if compressed_size == u64::from(u32::MAX)
                || uncompressed_size == u64::from(u32::MAX)
                || local_header_offset == u64::from(u32::MAX)
            {
                apply_zip64_extra(
                    &data,
                    extra_start,
                    extra_len,
                    &mut uncompressed_size,
                    &mut compressed_size,
                    &mut local_header_offset,
                )?;
            }

            if uncompressed_size > limits.max_entry_bytes {
                return Err(EpubError::ZipBomb(format!(
                    "ZIP entry declares uncompressed size {uncompressed_size} bytes, exceeding limit of {} bytes",
                    limits.max_entry_bytes
                )));
            }
            total_uncompressed = total_uncompressed
                .checked_add(uncompressed_size)
                .ok_or_else(|| {
                    EpubError::ZipBomb("Total ZIP uncompressed size overflow".to_owned())
                })?;
            if total_uncompressed > limits.max_total_uncompressed_bytes {
                return Err(EpubError::ZipBomb(format!(
                    "Total ZIP uncompressed size {total_uncompressed} bytes exceeds limit of {} bytes",
                    limits.max_total_uncompressed_bytes
                )));
            }

            let raw_name = decode_entry_name(&data[name_start..extra_start], (flags & FLAG_UTF8) != 0);
            let is_directory = raw_name.ends_with('/') || raw_name.ends_with('\\');

            // Reject path traversal or absolute paths on every entry (including directory records).
            let trimmed_raw = if is_directory {
                raw_name.trim_end_matches(['/', '\\'])
            } else {
                raw_name.as_str()
            };

            if !trimmed_raw.is_empty() {
                let normalized = normalize_zip_path(trimmed_raw)?;
                if !entries.contains_key(&normalized) {
                    entry_order.push(normalized.clone());
                }
                lower_index.insert(normalized.to_ascii_lowercase(), normalized.clone());
                entries.insert(
                    normalized.clone(),
                    InternalZipEntry {
                        info: ZipEntryInfo {
                            name: normalized,
                            compressed_size,
                            uncompressed_size,
                            compression_method,
                            crc32: entry_crc,
                            is_directory,
                        },
                        local_header_offset,
                        flags,
                    },
                );
            } else if raw_name.contains("..")
                || raw_name.starts_with('/')
                || raw_name.starts_with('\\')
                || raw_name.contains('\0')
                || has_windows_drive_prefix(&raw_name)
            {
                return Err(EpubError::ZipPath(format!(
                    "Unsafe ZIP entry path: {raw_name}"
                )));
            }

            pos = next_pos;
        }

        Ok(Self {
            data,
            limits,
            entry_order,
            entries,
            lower_index,
        })
    }

    /// Returns the configured [`ZipLimits`] for this archive.
    pub fn limits(&self) -> ZipLimits {
        self.limits
    }

    /// Lists all normalized entry paths in archive order.
    pub fn list(&self) -> Vec<&str> {
        self.entry_order.iter().map(String::as_str).collect()
    }

    /// Returns metadata for all entries in archive order.
    pub fn entries(&self) -> Vec<ZipEntryInfo> {
        self.entry_order
            .iter()
            .filter_map(|name| self.entries.get(name).map(|e| e.info.clone()))
            .collect()
    }

    /// Returns metadata for a single normalized entry path, if present.
    pub fn entry_info(&self, path: &str) -> Option<ZipEntryInfo> {
        let norm = normalize_zip_path(path).ok()?;
        self.entries.get(&norm).map(|e| e.info.clone())
    }

    /// Returns `true` if the archive contains the given normalized path.
    pub fn has(&self, path: &str) -> bool {
        normalize_zip_path(path)
            .map(|norm| self.entries.contains_key(&norm))
            .unwrap_or(false)
    }

    /// Resolves `path` with exact match first, falling back to an ASCII case-insensitive match.
    pub fn resolve_case_insensitive(&self, path: &str) -> Result<Option<&str>, EpubError> {
        let norm = normalize_zip_path(path)?;
        if let Some(entry) = self.entries.get(&norm) {
            return Ok(Some(entry.info.name.as_str()));
        }
        let lower = norm.to_ascii_lowercase();
        Ok(self.lower_index.get(&lower).map(String::as_str))
    }

    /// Reads and verifies the raw bytes of an entry by exact normalized path.
    pub fn read_bytes(&self, path: &str) -> Result<Vec<u8>, EpubError> {
        let normalized = normalize_zip_path(path)?;
        let entry = self
            .entries
            .get(&normalized)
            .ok_or_else(|| EpubError::NotFound(format!("ZIP entry not found: {normalized}")))?;
        self.read_internal_entry(entry)
    }

    /// Reads and verifies the raw bytes of an entry, falling back to ASCII case-insensitive match.
    pub fn read_bytes_case_insensitive(&self, path: &str) -> Result<Vec<u8>, EpubError> {
        let normalized = normalize_zip_path(path)?;
        let entry = self
            .entries
            .get(&normalized)
            .or_else(|| {
                self.lower_index
                    .get(&normalized.to_ascii_lowercase())
                    .and_then(|actual| self.entries.get(actual))
            })
            .ok_or_else(|| EpubError::NotFound(format!("ZIP entry not found: {normalized}")))?;
        self.read_internal_entry(entry)
    }

    /// Reads an entry as UTF-8 text (lossy on invalid sequences).
    pub fn read_text(&self, path: &str) -> Result<String, EpubError> {
        let bytes = self.read_bytes(path)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Reads an entry as UTF-8 text using case-insensitive path fallback.
    pub fn read_text_case_insensitive(&self, path: &str) -> Result<String, EpubError> {
        let bytes = self.read_bytes_case_insensitive(path)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn read_internal_entry(&self, entry: &InternalZipEntry) -> Result<Vec<u8>, EpubError> {
        let name = &entry.info.name;
        if entry.info.is_directory {
            return Err(EpubError::Zip(format!("ZIP entry is a directory: {name}")));
        }
        if (entry.flags & FLAG_ENCRYPTED) != 0 {
            return Err(EpubError::Zip(format!(
                "Encrypted ZIP entries are not supported: {name}"
            )));
        }
        if entry.info.uncompressed_size > self.limits.max_entry_bytes {
            return Err(EpubError::ZipBomb(format!(
                "ZIP entry \"{name}\" exceeds maximum decompressed size of {} bytes",
                self.limits.max_entry_bytes
            )));
        }

        let local_offset = usize::try_from(entry.local_header_offset).map_err(|_| {
            EpubError::Zip(format!("Local file header offset overflow for {name}"))
        })?;
        if local_offset
            .checked_add(30)
            .is_none_or(|end| end > self.data.len())
        {
            return Err(EpubError::Zip(format!(
                "Local file header out of bounds for {name}"
            )));
        }
        if read_u32_le(&self.data, local_offset)? != LOCAL_HEADER_SIGNATURE {
            return Err(EpubError::Zip(format!(
                "Invalid local file header signature for {name}"
            )));
        }

        let local_name_len = usize::from(read_u16_le(&self.data, local_offset + 26)?);
        let local_extra_len = usize::from(read_u16_le(&self.data, local_offset + 28)?);
        let data_start = local_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(local_name_len))
            .and_then(|v| v.checked_add(local_extra_len))
            .ok_or_else(|| EpubError::Zip(format!("Local header size overflow for {name}")))?;
        let compressed_len = usize::try_from(entry.info.compressed_size).map_err(|_| {
            EpubError::Zip(format!("Compressed size exceeds address space for {name}"))
        })?;
        let data_end = data_start
            .checked_add(compressed_len)
            .ok_or_else(|| EpubError::Zip(format!("ZIP entry data range overflow for {name}")))?;
        if data_end > self.data.len() {
            return Err(EpubError::Zip(format!(
                "ZIP entry data out of bounds for {name}"
            )));
        }

        let raw_slice = &self.data[data_start..data_end];
        let output = match entry.info.compression_method {
            METHOD_STORE => {
                if raw_slice.len() as u64 > self.limits.max_entry_bytes {
                    return Err(EpubError::ZipBomb(format!(
                        "Stored entry \"{name}\" exceeds maximum size limit"
                    )));
                }
                raw_slice.to_vec()
            }
            METHOD_DEFLATE => {
                let max_allowed = entry
                    .info
                    .uncompressed_size
                    .min(self.limits.max_entry_bytes);
                let prealloc = (max_allowed as usize).min(MAX_PREALLOC_BYTES);
                let mut out = Vec::with_capacity(prealloc);
                let decoder = DeflateDecoder::new(raw_slice);
                let mut limited = decoder.take(max_allowed.saturating_add(1));
                limited.read_to_end(&mut out).map_err(|e| {
                    EpubError::Zip(format!("Failed to decompress deflate entry \"{name}\": {e}"))
                })?;
                if out.len() as u64 > max_allowed {
                    return Err(EpubError::ZipBomb(format!(
                        "Decompressed size for \"{name}\" exceeded allowed limit of {max_allowed} bytes"
                    )));
                }
                out
            }
            method => {
                return Err(EpubError::Zip(format!(
                    "Unsupported ZIP compression method {method} for {name}"
                )));
            }
        };

        if output.len() as u64 != entry.info.uncompressed_size {
            return Err(EpubError::Zip(format!(
                "Uncompressed size mismatch for {name}: expected {}, got {}",
                entry.info.uncompressed_size,
                output.len()
            )));
        }

        if entry.info.crc32 != 0 && crc32fast::hash(&output) != entry.info.crc32 {
            return Err(EpubError::Zip(format!("CRC-32 mismatch for {name}")));
        }

        Ok(output)
    }
}

/// Minimal test ZIP builder supporting Stored, Deflate, raw/unsafe paths, and forged sizes.
#[cfg(test)]
pub(crate) mod test_zip {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    pub(crate) struct TestZipEntry<'a> {
        pub name: &'a str,
        pub data: &'a [u8],
        pub deflate: bool,
        pub forged_uncompressed_size: Option<u32>,
        pub forged_crc32: Option<u32>,
    }

    impl<'a> TestZipEntry<'a> {
        pub fn stored(name: &'a str, data: &'a [u8]) -> Self {
            Self {
                name,
                data,
                deflate: false,
                forged_uncompressed_size: None,
                forged_crc32: None,
            }
        }

        pub fn deflated(name: &'a str, data: &'a [u8]) -> Self {
            Self {
                name,
                data,
                deflate: true,
                forged_uncompressed_size: None,
                forged_crc32: None,
            }
        }
    }

    pub(crate) fn build_zip(entries: &[TestZipEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for entry in entries {
            let local_offset = out.len() as u32;
            let name_bytes = entry.name.as_bytes();
            let crc = entry
                .forged_crc32
                .unwrap_or_else(|| crc32fast::hash(entry.data));
            let uncompressed_size = entry
                .forged_uncompressed_size
                .unwrap_or(entry.data.len() as u32);
            let (method, payload): (u16, Vec<u8>) = if entry.deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(entry.data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, entry.data.to_vec())
            };
            let compressed_size = payload.len() as u32;
            let flags: u16 = 1 << 11; // UTF-8

            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&compressed_size.to_le_bytes());
            out.extend_from_slice(&uncompressed_size.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            // Central Directory header
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&compressed_size.to_le_bytes());
            cd.extend_from_slice(&uncompressed_size.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk number
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len

        out
    }

    pub(crate) struct RawZipEntry<'a> {
        pub name: &'a [u8],
        pub payload: &'a [u8],
        pub uncompressed_size: u32,
        pub crc32: u32,
        pub method: u16,
        pub flags: u16,
    }

    pub(crate) fn build_raw_zip(entries: &[RawZipEntry<'_>], comment: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for entry in entries {
            let local_offset = out.len() as u32;
            let compressed_size = entry.payload.len() as u32;

            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&entry.flags.to_le_bytes());
            out.extend_from_slice(&entry.method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&entry.crc32.to_le_bytes());
            out.extend_from_slice(&compressed_size.to_le_bytes());
            out.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            out.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(entry.name);
            out.extend_from_slice(entry.payload);

            // Central Directory header
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&entry.flags.to_le_bytes());
            cd.extend_from_slice(&entry.method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&entry.crc32.to_le_bytes());
            cd.extend_from_slice(&compressed_size.to_le_bytes());
            cd.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            cd.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(entry.name);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
        out.extend_from_slice(comment);

        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_zip::{RawZipEntry, TestZipEntry, build_raw_zip, build_zip};
    use super::*;

    #[test]
    fn malformed_and_truncated_zip_archives_are_rejected() {
        // Empty and too-small inputs
        assert!(matches!(ZipArchive::from_bytes(Vec::new()), Err(EpubError::Zip(_))));
        assert!(matches!(ZipArchive::from_bytes(vec![0x50, 0x4b, 0x03, 0x04]), Err(EpubError::Zip(_))));

        // Random non-ZIP bytes >= 22 bytes (no EOCD)
        assert!(matches!(
            ZipArchive::from_bytes(vec![0x42; 64]),
            Err(EpubError::Zip(msg)) if msg.contains("End of Central Directory")
        ));

        // Central Directory extending past archive EOF
        let mut bad_cd_bounds = vec![0u8; 22];
        bad_cd_bounds[0..4].copy_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        bad_cd_bounds[10..12].copy_from_slice(&1u16.to_le_bytes()); // 1 entry
        bad_cd_bounds[12..16].copy_from_slice(&100u32.to_le_bytes()); // cd_size = 100
        bad_cd_bounds[16..20].copy_from_slice(&10u32.to_le_bytes()); // cd_offset = 10 -> end 110 > 22
        assert!(matches!(
            ZipArchive::from_bytes(bad_cd_bounds),
            Err(EpubError::Zip(msg)) if msg.contains("past end")
        ));

        // Truncated Central Directory entry (< 46 bytes)
        let mut trunc_cd = vec![0u8; 10 + 22];
        trunc_cd[10..14].copy_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        trunc_cd[20..22].copy_from_slice(&1u16.to_le_bytes());
        trunc_cd[22..26].copy_from_slice(&10u32.to_le_bytes()); // cd_size = 10 (< 46)
        trunc_cd[26..30].copy_from_slice(&0u32.to_le_bytes()); // cd_offset = 0
        assert!(matches!(
            ZipArchive::from_bytes(trunc_cd),
            Err(EpubError::Zip(msg)) if msg.contains("Truncated Central Directory")
        ));

        // Invalid Central Directory signature
        let mut bad_cd_sig = build_zip(&[TestZipEntry::stored("a.txt", b"ok")]);
        let cd_pos = bad_cd_sig.windows(4).position(|w| w == CD_HEADER_SIGNATURE.to_le_bytes()).unwrap();
        bad_cd_sig[cd_pos] ^= 0xff;
        assert!(matches!(
            ZipArchive::from_bytes(bad_cd_sig),
            Err(EpubError::Zip(msg)) if msg.contains("Central Directory signature")
        ));

        // Invalid Local File Header signature
        let mut bad_lfh_sig = build_zip(&[TestZipEntry::stored("a.txt", b"ok")]);
        bad_lfh_sig[0] ^= 0xff;
        let archive = ZipArchive::from_bytes(bad_lfh_sig).expect("CD still valid");
        assert!(matches!(
            archive.read_bytes("a.txt"),
            Err(EpubError::Zip(msg)) if msg.contains("local file header signature")
        ));
    }

    #[test]
    fn zip_reads_archive_with_eocd_comment_and_case_insensitive_lookup() {
        let data = b"hello zip comment";
        let raw = build_raw_zip(
            &[RawZipEntry {
                name: b"OEBPS/Text/Chapter1.XHTML",
                payload: data,
                uncompressed_size: data.len() as u32,
                crc32: crc32fast::hash(data),
                method: METHOD_STORE,
                flags: FLAG_UTF8,
            }],
            b"Archive comment with trailing bytes!",
        );

        let archive = ZipArchive::from_bytes(raw).expect("open zip with EOCD comment");
        assert_eq!(archive.limits(), ZipLimits::default());
        assert_eq!(archive.entries().len(), 1);
        let info = archive.entry_info("OEBPS/Text/Chapter1.XHTML").expect("entry info");
        assert_eq!(info.uncompressed_size, data.len() as u64);
        assert!(!info.is_directory);

        // Exact and case-insensitive resolution
        assert_eq!(
            archive.resolve_case_insensitive("OEBPS/Text/Chapter1.XHTML").unwrap(),
            Some("OEBPS/Text/Chapter1.XHTML")
        );
        assert_eq!(
            archive.resolve_case_insensitive("oebps/text/chapter1.xhtml").unwrap(),
            Some("OEBPS/Text/Chapter1.XHTML")
        );
        assert_eq!(
            archive.read_text_case_insensitive("oebps/text/chapter1.xhtml").unwrap(),
            "hello zip comment"
        );

        // Missing entry -> NotFound
        assert!(matches!(
            archive.read_bytes("OEBPS/missing.xhtml"),
            Err(EpubError::NotFound(_))
        ));
        assert!(matches!(
            archive.read_bytes_case_insensitive("OEBPS/missing.xhtml"),
            Err(EpubError::NotFound(_))
        ));
    }

    #[test]
    fn zip_rejects_encrypted_unsupported_method_corrupt_deflate_and_size_mismatch() {
        let payload = b"secret";
        let crc = crc32fast::hash(payload);

        // Encrypted entry (FLAG_ENCRYPTED)
        let enc_zip = build_raw_zip(
            &[RawZipEntry {
                name: b"secret.txt",
                payload,
                uncompressed_size: payload.len() as u32,
                crc32: crc,
                method: METHOD_STORE,
                flags: FLAG_ENCRYPTED | FLAG_UTF8,
            }],
            b"",
        );
        let enc_archive = ZipArchive::from_bytes(enc_zip).unwrap();
        assert!(matches!(
            enc_archive.read_bytes("secret.txt"),
            Err(EpubError::Zip(msg)) if msg.contains("Encrypted")
        ));

        // Unsupported compression method (e.g. 12 = BZIP2)
        let bzip_zip = build_raw_zip(
            &[RawZipEntry {
                name: b"bzip.txt",
                payload,
                uncompressed_size: payload.len() as u32,
                crc32: crc,
                method: 12,
                flags: FLAG_UTF8,
            }],
            b"",
        );
        let bzip_archive = ZipArchive::from_bytes(bzip_zip).unwrap();
        assert!(matches!(
            bzip_archive.read_bytes("bzip.txt"),
            Err(EpubError::Zip(msg)) if msg.contains("Unsupported ZIP compression method")
        ));

        // Corrupt deflate bitstream
        let bad_deflate_zip = build_raw_zip(
            &[RawZipEntry {
                name: b"corrupt.txt",
                payload: &[0xff, 0xff, 0xff, 0xff],
                uncompressed_size: 16,
                crc32: 1,
                method: METHOD_DEFLATE,
                flags: FLAG_UTF8,
            }],
            b"",
        );
        let bad_deflate = ZipArchive::from_bytes(bad_deflate_zip).unwrap();
        assert!(matches!(
            bad_deflate.read_bytes("corrupt.txt"),
            Err(EpubError::Zip(msg)) if msg.contains("decompress")
        ));

        // Uncompressed size mismatch (declared 100 bytes, actual 5 bytes)
        let mismatch_zip = build_zip(&[TestZipEntry {
            name: "short.txt",
            data: b"hello",
            deflate: true,
            forged_uncompressed_size: Some(100),
            forged_crc32: None,
        }]);
        let mismatch_archive = ZipArchive::from_bytes(mismatch_zip).unwrap();
        assert!(matches!(
            mismatch_archive.read_bytes("short.txt"),
            Err(EpubError::Zip(msg)) if msg.contains("Uncompressed size mismatch")
        ));
    }

    #[test]
    fn zip_directory_entries_and_non_utf8_names_are_handled_safely() {
        // Normal directory entry is indexed with is_directory=true and cannot be read as bytes.
        let dir_zip = build_zip(&[
            TestZipEntry::stored("OEBPS/", b""),
            TestZipEntry::stored("OEBPS/file.txt", b"ok"),
        ]);
        let archive = ZipArchive::from_bytes(dir_zip).unwrap();
        assert!(archive.entry_info("OEBPS").unwrap().is_directory);
        assert!(matches!(
            archive.read_bytes("OEBPS"),
            Err(EpubError::Zip(msg)) if msg.contains("directory")
        ));

        // Unsafe root directory entry `/` or `../` rejected on open.
        let evil_dir = build_zip(&[TestZipEntry::stored("/", b"")]);
        assert!(matches!(ZipArchive::from_bytes(evil_dir), Err(EpubError::ZipPath(_))));
        let evil_dir_rel = build_zip(&[TestZipEntry::stored("../", b"")]);
        assert!(matches!(ZipArchive::from_bytes(evil_dir_rel), Err(EpubError::ZipPath(_))));

        // Non-UTF-8 Latin-1 filename when FLAG_UTF8 is unset (`caf\xe9.txt` -> `café.txt`).
        let payload = b"bonjour";
        let latin1_zip = build_raw_zip(
            &[RawZipEntry {
                name: b"caf\xe9.txt",
                payload,
                uncompressed_size: payload.len() as u32,
                crc32: crc32fast::hash(payload),
                method: METHOD_STORE,
                flags: 0,
            }],
            b"",
        );
        let latin1_archive = ZipArchive::from_bytes(latin1_zip).unwrap();
        assert!(latin1_archive.has("café.txt"));
        assert_eq!(latin1_archive.read_text("café.txt").unwrap(), "bonjour");
    }

    #[test]
    fn zip_limits_enforce_max_entries_and_max_total_uncompressed_bytes() {
        let three_entries = build_zip(&[
            TestZipEntry::stored("a.txt", &[b'a'; 100]),
            TestZipEntry::stored("b.txt", &[b'b'; 100]),
            TestZipEntry::stored("c.txt", &[b'c'; 100]),
        ]);

        // max_entries exceeded
        let err = ZipArchive::from_bytes_with_limits(
            three_entries.clone(),
            ZipLimits {
                max_entry_bytes: 1024,
                max_total_uncompressed_bytes: 4096,
                max_entries: 2,
            },
        )
        .unwrap_err();
        assert!(matches!(err, EpubError::ZipBomb(msg) if msg.contains("entries")));

        // max_total_uncompressed_bytes exceeded across multiple small entries
        let err = ZipArchive::from_bytes_with_limits(
            three_entries,
            ZipLimits {
                max_entry_bytes: 150,
                max_total_uncompressed_bytes: 250,
                max_entries: 10,
            },
        )
        .unwrap_err();
        assert!(matches!(err, EpubError::ZipBomb(msg) if msg.contains("Total ZIP")));
    }

    #[test]
    fn resolve_zip_relative_path_handles_edge_cases() {
        assert_eq!(
            resolve_zip_relative_path("", "OEBPS/text/ch1.xhtml").unwrap(),
            "OEBPS/text/ch1.xhtml"
        );
        assert_eq!(
            resolve_zip_relative_path("OEBPS/text/ch1.xhtml", "./ch2.xhtml").unwrap(),
            "OEBPS/text/ch2.xhtml"
        );
        assert!(matches!(
            resolve_zip_relative_path("OEBPS/text/ch1.xhtml", ""),
            Err(EpubError::ZipPath(_))
        ));
        assert!(matches!(
            resolve_zip_relative_path("OEBPS/text/ch1.xhtml", "img\0.png"),
            Err(EpubError::ZipPath(_))
        ));
        assert!(matches!(
            resolve_zip_relative_path("OEBPS/ch1.xhtml", "/"),
            Err(EpubError::ZipPath(_))
        ));
        assert!(matches!(
            resolve_zip_relative_path("ch1.xhtml", "."),
            Err(EpubError::ZipPath(_))
        ));
    }
}
