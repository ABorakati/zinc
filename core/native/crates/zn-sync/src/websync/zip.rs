//! Minimal ZIP reader and writer for web snapshots and log bundles.
//!
//! Ported from `core/src/websync/zip.ts` (plus `makeZip` / `zipOf` writer support).
//! Untrusted archives are validated against zip-slip (`safe_entry_name` and `entry_target`),
//! bounded by per-entry, total, entry-count, and deflate-ratio limits, checked against overlapping
//! entries, and never panic on truncated or malformed inputs.

use std::io::{Read, Write};

use crc32fast::Hasher as Crc32Hasher;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use zn_base::error::CoreError;

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

/// Deflate cannot expand more than 1032:1; anything claiming more is lying about its size.
const MAX_RATIO: u64 = 1100;

/// A single extracted file from a ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipFile {
    /// Path inside the archive, forward slashes, never absolute and never containing `..`.
    pub name: String,
    pub data: Vec<u8>,
}

/// An input entry for [`write_zip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipWriteEntry<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub deflate: bool,
}

/// Error returned when a ZIP archive cannot or will not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ZipError {
    pub message: String,
}

impl ZipError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl From<ZipError> for CoreError {
    fn from(err: ZipError) -> Self {
        CoreError::InvalidInput(err.message)
    }
}

/// Size and entry-count limits enforced by [`read_zip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZipLimits {
    /// Largest single entry once inflated (declared size).
    pub max_entry: u64,
    /// Largest sum of all entries once inflated.
    pub max_total: u64,
    /// Most file entries.
    pub max_entries: usize,
}

pub const DEFAULT_ZIP_LIMITS: ZipLimits = ZipLimits {
    max_entry: 1024 * 1024 * 1024,
    max_total: 1024 * 1024 * 1024,
    max_entries: 20_000,
};

impl Default for ZipLimits {
    fn default() -> Self {
        DEFAULT_ZIP_LIMITS
    }
}

/// Returns `true` if `b` looks like a ZIP archive (local file header signature and length > 22).
pub fn is_zip(b: &[u8]) -> bool {
    b.len() > 22 && b[0] == 0x50 && b[1] == 0x4b && b[2] == 0x03 && b[3] == 0x04
}

/// Checks Windows reserved device names:
/// `/^(con|prn|aux|nul|conin\$|conout\$|com[0-9¹²³]|lpt[0-9¹²³])(\..*)?$/i`
fn is_windows_device(trimmed: &str) -> bool {
    let (base, ext_ok) = match trimmed.split_once('.') {
        Some((b, after)) => {
            let valid_ext = !after
                .chars()
                .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'));
            (b, valid_ext)
        }
        None => (trimmed, true),
    };
    if !ext_ok {
        return false;
    }

    if base.eq_ignore_ascii_case("con")
        || base.eq_ignore_ascii_case("prn")
        || base.eq_ignore_ascii_case("aux")
        || base.eq_ignore_ascii_case("nul")
        || base.eq_ignore_ascii_case("conin$")
        || base.eq_ignore_ascii_case("conout$")
    {
        return true;
    }

    let mut chars = base.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    if (prefix.eq_ignore_ascii_case("com") || prefix.eq_ignore_ascii_case("lpt"))
        && let Some(digit) = chars.next()
        && chars.next().is_none()
    {
        return matches!(digit, '0'..='9' | '¹' | '²' | '³');
    }

    false
}

fn has_drive_prefix(s: &str) -> bool {
    let mut chars = s.chars();
    matches!((chars.next(), chars.next()), (Some(c), Some(':')) if c.is_ascii_alphabetic())
}

fn unsafe_parts(n: &str) -> bool {
    if n.is_empty() || n.starts_with('/') || has_drive_prefix(n) {
        return true;
    }
    if n.chars()
        .any(|c| matches!(c, '\u{0000}'..='\u{001f}' | '\u{007f}'))
    {
        return true;
    }
    let mut count = 0usize;
    for p in n.split('/').filter(|p| !p.is_empty() && *p != ".") {
        count += 1;
        // Windows drops trailing dots and spaces from a name, so ".. " and "..." are ".." and "." there.
        let trimmed = p.trim_end_matches(['.', ' ']);
        if p == ".." || trimmed.is_empty() || trimmed == ".." {
            return true;
        }
        if p.contains(':') {
            return true;
        }
        if is_windows_device(trimmed) {
            return true;
        }
    }
    count == 0
}

/// A safe relative path for an archive entry, or `None` when it would escape the target folder.
pub fn safe_entry_name(raw: &str) -> Option<String> {
    let n: String = raw
        .chars()
        .map(|c| match c {
            '\\' => '/',
            '<' | '>' | '"' | '|' | '?' | '*' => '_',
            other => other,
        })
        .collect();

    if unsafe_parts(&n) {
        return None;
    }

    let clean = n
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/");

    // Compatibility forms (fullwidth dots and slashes, ...) must not turn into a traversal
    // on a file system that normalizes them.
    for form in [&n, &clean] {
        let k: String = form.nfkc().collect::<String>().replace('\\', "/");
        if k != *form && unsafe_parts(&k) {
            return None;
        }
    }

    Some(clean)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathRoot {
    PosixAbs,
    WinDrive { drive: char, abs: bool },
    WinUnc { server: String, share: String },
    Relative,
}

fn is_windows_style(path: &str) -> bool {
    has_drive_prefix(path)
        || path.starts_with("\\\\")
        || (cfg!(windows) && (path.starts_with("//") || !path.starts_with('/')))
}

fn parse_lexical_path(raw: &str, windows_mode: bool) -> (PathRoot, Vec<String>) {
    let normalized = if windows_mode {
        raw.replace('\\', "/")
    } else {
        raw.to_string()
    };

    if windows_mode {
        if let Some(rest) = normalized.strip_prefix("//") {
            let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
            if parts.len() >= 2 {
                let server = parts[0].to_string();
                let share = parts[1].to_string();
                let segs = normalize_segments(parts[2..].iter().copied(), true);
                return (PathRoot::WinUnc { server, share }, segs);
            }
            let segs = normalize_segments(parts.into_iter(), true);
            return (PathRoot::PosixAbs, segs);
        }
        if has_drive_prefix(&normalized) {
            let mut chars = normalized.chars();
            let drive = chars.next().unwrap().to_ascii_uppercase();
            let _colon = chars.next();
            let rest = chars.as_str();
            let abs = rest.starts_with('/');
            let segs = normalize_segments(rest.split('/').filter(|s| !s.is_empty()), abs);
            return (PathRoot::WinDrive { drive, abs }, segs);
        }
        if normalized.starts_with('/') {
            let segs = normalize_segments(normalized.split('/').filter(|s| !s.is_empty()), true);
            return (PathRoot::PosixAbs, segs);
        }
        let segs = normalize_segments(normalized.split('/').filter(|s| !s.is_empty()), false);
        return (PathRoot::Relative, segs);
    }

    if normalized.starts_with('/') {
        let segs = normalize_segments(normalized.split('/').filter(|s| !s.is_empty()), true);
        (PathRoot::PosixAbs, segs)
    } else {
        let segs = normalize_segments(normalized.split('/').filter(|s| !s.is_empty()), false);
        (PathRoot::Relative, segs)
    }
}

fn normalize_segments<'a>(parts: impl Iterator<Item = &'a str>, clamped_at_root: bool) -> Vec<String> {
    let mut stack: Vec<String> = Vec::new();
    for part in parts {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(last) = stack.last()
                    && last != ".."
                {
                    stack.pop();
                } else if !clamped_at_root {
                    stack.push("..".to_string());
                }
            }
            other => stack.push(other.to_string()),
        }
    }
    stack
}

fn format_lexical_path(root: &PathRoot, segs: &[String], windows_mode: bool) -> String {
    let sep = if windows_mode { "\\" } else { "/" };
    match root {
        PathRoot::PosixAbs => {
            if segs.is_empty() {
                sep.to_string()
            } else {
                format!("{sep}{}", segs.join(sep))
            }
        }
        PathRoot::WinDrive { drive, abs } => {
            if *abs {
                if segs.is_empty() {
                    format!("{drive}:\\")
                } else {
                    format!("{drive}:\\{}", segs.join("\\"))
                }
            } else {
                format!("{drive}:{}", segs.join("\\"))
            }
        }
        PathRoot::WinUnc { server, share } => {
            if segs.is_empty() {
                format!("\\\\{server}\\{share}")
            } else {
                format!("\\\\{server}\\{share}\\{}", segs.join("\\"))
            }
        }
        PathRoot::Relative => segs.join(sep),
    }
}

fn resolve_dir_base(dir: &str, windows_mode: bool) -> (PathRoot, Vec<String>) {
    let (root, segs) = parse_lexical_path(dir, windows_mode);
    match root {
        PathRoot::Relative => {
            #[cfg(not(target_arch = "wasm32"))]
            let base = std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".to_string());
            #[cfg(target_arch = "wasm32")]
            let base = "/".to_string();

            let (base_root, mut base_segs) = parse_lexical_path(&base, windows_mode);
            let clamped = !matches!(base_root, PathRoot::Relative);
            base_segs.extend(segs);
            let combined = normalize_segments(base_segs.iter().map(String::as_str), clamped);
            (base_root, combined)
        }
        PathRoot::WinDrive { drive, abs: false } => {
            let clamped = true;
            let combined = normalize_segments(segs.iter().map(String::as_str), clamped);
            (PathRoot::WinDrive { drive, abs: true }, combined)
        }
        other => (other, segs),
    }
}

/// The resolved path an entry would be written to under `dir`, or `None` when its name is unsafe
/// or the resolved path is not strictly inside `dir`.
pub fn entry_target(dir: &str, name: &str) -> Option<String> {
    let safe = safe_entry_name(name)?;
    let windows_mode = is_windows_style(dir);
    let (root_kind, root_segs) = resolve_dir_base(dir, windows_mode);
    let (rel_kind, rel_segs) = parse_lexical_path(&safe, windows_mode);

    if rel_kind != PathRoot::Relative {
        return None;
    }

    let mut combined = root_segs.clone();
    combined.extend(rel_segs);
    let target_segs = normalize_segments(
        combined.iter().map(String::as_str),
        !matches!(root_kind, PathRoot::Relative),
    );

    if target_segs.len() <= root_segs.len() {
        return None;
    }

    let matches_prefix = if windows_mode {
        root_segs
            .iter()
            .zip(target_segs.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    } else {
        root_segs == target_segs[..root_segs.len()]
    };
    if !matches_prefix {
        return None;
    }

    let rel_tail = &target_segs[root_segs.len()..];
    if rel_tail.is_empty() || rel_tail.iter().any(|s| s == "..") {
        return None;
    }

    Some(format_lexical_path(&root_kind, &target_segs, windows_mode))
}

#[inline]
fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, ZipError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| ZipError::new("truncated or corrupt zip"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, ZipError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| ZipError::new("truncated or corrupt zip"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn inflate_raw_bounded(comp: &[u8], max_output: usize) -> Result<Vec<u8>, ZipError> {
    let mut decoder = DeflateDecoder::new(comp);
    let mut out = Vec::with_capacity(max_output.min(64 * 1024));
    let mut buf = [0u8; 8192];
    loop {
        let n = decoder
            .read(&mut buf)
            .map_err(|e| ZipError::new(format!("corrupt zip entry: {e}")))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_output {
            return Err(ZipError::new(
                "corrupt zip entry: inflated size exceeds maxOutputLength",
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// Reads all file entries of a ZIP archive using `DEFAULT_ZIP_LIMITS`.
/// Directories and entries with unsafe names are omitted.
pub fn read_zip(bytes: &[u8]) -> Result<Vec<ZipFile>, ZipError> {
    read_zip_with_limits(bytes, DEFAULT_ZIP_LIMITS)
}

/// Reads all file entries of a ZIP archive with explicit `limits`.
/// Directories and entries with unsafe names are omitted.
pub fn read_zip_with_limits(bytes: &[u8], limits: ZipLimits) -> Result<Vec<ZipFile>, ZipError> {
    if bytes.len() < 22 {
        return Err(ZipError::new("not a zip file"));
    }

    let min_eocd = bytes.len().saturating_sub(22 + 65535);
    let max_eocd = bytes.len() - 22;
    let mut eocd: Option<usize> = None;
    for i in (min_eocd..=max_eocd).rev() {
        if read_u32_le(bytes, i)? == EOCD_SIG {
            eocd = Some(i);
            break;
        }
    }
    let eocd = eocd.ok_or_else(|| ZipError::new("not a zip file"))?;

    let count = read_u16_le(bytes, eocd + 10)?;
    let cd_offset = read_u32_le(bytes, eocd + 16)?;
    if count == u16::MAX || cd_offset == u32::MAX {
        return Err(ZipError::new("zip64 archives are not supported"));
    }
    if (count as usize) > limits.max_entries {
        return Err(ZipError::new("zip has too many entries"));
    }

    let len_u64 = bytes.len() as u64;
    let mut p = cd_offset as u64;
    let mut out = Vec::new();
    let mut total: u64 = 0;
    let mut packed: u64 = 0;

    for _ in 0..count {
        if p.checked_add(46).is_none_or(|end| end > len_u64) {
            return Err(ZipError::new("corrupt zip directory"));
        }
        let p_usize = p as usize;
        if read_u32_le(bytes, p_usize)? != CENTRAL_DIR_HEADER_SIG {
            return Err(ZipError::new("corrupt zip directory"));
        }

        let method = read_u16_le(bytes, p_usize + 10)?;
        let comp_size = read_u32_le(bytes, p_usize + 20)?;
        let size = read_u32_le(bytes, p_usize + 24)?;
        let name_len = read_u16_le(bytes, p_usize + 28)?;
        let extra_len = read_u16_le(bytes, p_usize + 30)?;
        let comment_len = read_u16_le(bytes, p_usize + 32)?;
        let local = read_u32_le(bytes, p_usize + 42)? as u64;

        let name_end = p + 46 + (name_len as u64);
        if name_end > len_u64 {
            return Err(ZipError::new("corrupt zip directory"));
        }
        let raw_name = String::from_utf8_lossy(&bytes[p_usize + 46..name_end as usize]);
        p = name_end + (extra_len as u64) + (comment_len as u64);

        if raw_name.replace('\\', "/").ends_with('/') {
            continue;
        }
        let Some(name) = safe_entry_name(&raw_name) else {
            continue;
        };

        if (size as u64) > limits.max_entry {
            return Err(ZipError::new("zip entry too large"));
        }
        total = total
            .checked_add(size as u64)
            .ok_or_else(|| ZipError::new("zip is too large when unpacked"))?;
        if total > limits.max_total {
            return Err(ZipError::new("zip is too large when unpacked"));
        }
        if method == 8 && (size as u64) > (comp_size as u64) * MAX_RATIO + 64 {
            return Err(ZipError::new(
                "zip entry claims an impossible compression ratio",
            ));
        }

        packed = packed
            .checked_add(comp_size as u64)
            .ok_or_else(|| ZipError::new("zip entries overlap"))?;
        if packed > len_u64 {
            return Err(ZipError::new("zip entries overlap"));
        }

        if local + 30 > len_u64 {
            return Err(ZipError::new("corrupt zip entry"));
        }
        let local_usize = local as usize;
        if read_u32_le(bytes, local_usize)? != LOCAL_FILE_HEADER_SIG {
            return Err(ZipError::new("corrupt zip entry"));
        }
        let local_name_len = read_u16_le(bytes, local_usize + 26)? as u64;
        let local_extra_len = read_u16_le(bytes, local_usize + 28)? as u64;
        let start = local + 30 + local_name_len + local_extra_len;
        let end = start + (comp_size as u64);
        if end > len_u64 {
            return Err(ZipError::new("truncated zip entry"));
        }

        let comp = &bytes[start as usize..end as usize];
        let data = match method {
            0 => comp.to_vec(),
            8 => {
                let max_out = usize::try_from(size.max(1))
                    .map_err(|_| ZipError::new("zip entry too large"))?;
                inflate_raw_bounded(comp, max_out)?
            }
            other => return Err(ZipError::new(format!("unsupported zip compression method {other}"))),
        };

        out.push(ZipFile { name, data });
    }

    Ok(out)
}

/// Writes a ZIP archive with stored (method 0) or raw-deflated (method 8) entries.
pub fn write_zip(entries: &[ZipWriteEntry<'_>]) -> Result<Vec<u8>, ZipError> {
    write_zip_with_dos_time(entries, 0, 0, true)
}

/// Writes a ZIP archive with explicit DOS time/date fields and optional UTF-8 general-purpose flag (`0x0800`).
pub fn write_zip_with_dos_time(
    entries: &[ZipWriteEntry<'_>],
    dos_time: u16,
    dos_date: u16,
    utf8_flag: bool,
) -> Result<Vec<u8>, ZipError> {
    if entries.len() >= u16::MAX as usize {
        return Err(ZipError::new("zip has too many entries"));
    }

    let flags: u16 = if utf8_flag { 0x0800 } else { 0 };
    let mut out = Vec::new();
    let mut central = Vec::new();

    for entry in entries {
        let name_bytes = entry.name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| ZipError::new("zip entry name too long"))?;
        let raw_len = u32::try_from(entry.data.len())
            .map_err(|_| ZipError::new("zip entry too large"))?;
        let offset = u32::try_from(out.len())
            .map_err(|_| ZipError::new("zip archive exceeds 4 GiB"))?;

        let mut hasher = Crc32Hasher::new();
        hasher.update(entry.data);
        let crc = hasher.finalize();

        let (method, compressed_owned): (u16, Option<Vec<u8>>) = if entry.deflate {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(entry.data)
                .map_err(|e| ZipError::new(format!("zip compression failed: {e}")))?;
            let packed = encoder
                .finish()
                .map_err(|e| ZipError::new(format!("zip compression failed: {e}")))?;
            (8, Some(packed))
        } else {
            (0, None)
        };
        let comp: &[u8] = compressed_owned.as_deref().unwrap_or(entry.data);
        let comp_len = u32::try_from(comp.len())
            .map_err(|_| ZipError::new("compressed zip entry too large"))?;

        // Local file header (30 bytes)
        out.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&raw_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(comp);

        // Central directory header (46 bytes)
        central.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&dos_time.to_le_bytes());
        central.extend_from_slice(&dos_date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&comp_len.to_le_bytes());
        central.extend_from_slice(&raw_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| ZipError::new("zip archive exceeds 4 GiB"))?;
    let cd_size = u32::try_from(central.len())
        .map_err(|_| ZipError::new("zip central directory too large"))?;
    let count = entries.len() as u16;

    out.extend_from_slice(&central);

    // End of central directory (22 bytes)
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    Ok(out)
}

/// One streamed input entry for [`write_zip_from_readers`].
#[cfg(not(target_arch = "wasm32"))]
pub struct ZipStreamEntry<'a> {
    pub name: &'a str,
    pub reader: &'a mut dyn Read,
    pub deflate: bool,
    pub expected_md5: Option<&'a str>,
}

/// Streams file entries into a ZIP archive on disk without holding raw or compressed payloads in
/// memory, returning the finished archive's byte length.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_zip_from_readers(
    out: &mut std::fs::File,
    entries: &mut [ZipStreamEntry<'_>],
) -> Result<u64, ZipError> {
    use std::io::{Seek as _, SeekFrom};

    if entries.len() >= u16::MAX as usize {
        return Err(ZipError::new("zip has too many entries"));
    }

    let flags: u16 = 0x0800; // UTF-8
    let mut central = Vec::new();
    let mut buf = vec![0u8; 65_536];

    for entry in entries.iter_mut() {
        let name_bytes = entry.name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| ZipError::new("zip entry name too long"))?;
        let offset_u64 = out
            .stream_position()
            .map_err(|e| ZipError::new(format!("could not seek zip file: {e}")))?;
        let offset = u32::try_from(offset_u64)
            .map_err(|_| ZipError::new("zip archive exceeds 4 GiB"))?;
        let method: u16 = if entry.deflate { 8 } else { 0 };

        // Local file header (30 bytes); crc, comp_len, raw_len are patched once the stream finishes.
        let mut header = [0u8; 30];
        header[0..4].copy_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        header[4..6].copy_from_slice(&20u16.to_le_bytes());
        header[6..8].copy_from_slice(&flags.to_le_bytes());
        header[8..10].copy_from_slice(&method.to_le_bytes());
        header[26..28].copy_from_slice(&name_len.to_le_bytes());
        out.write_all(&header)
            .and_then(|()| out.write_all(name_bytes))
            .map_err(|e| ZipError::new(format!("zip write failed: {e}")))?;

        let data_start = out
            .stream_position()
            .map_err(|e| ZipError::new(format!("could not seek zip file: {e}")))?;
        let mut crc_hasher = Crc32Hasher::new();
        let mut md5_hasher = entry
            .expected_md5
            .map(|_| crate::import::resolve_files::Md5::new());
        let mut raw_total = 0u64;

        if entry.deflate {
            let mut encoder = DeflateEncoder::new(&mut *out, Compression::default());
            loop {
                let n = entry
                    .reader
                    .read(&mut buf)
                    .map_err(|e| ZipError::new(format!("could not read local file: {e}")))?;
                if n == 0 {
                    break;
                }
                crc_hasher.update(&buf[..n]);
                if let Some(m) = md5_hasher.as_mut() {
                    m.update(&buf[..n]);
                }
                raw_total = raw_total.saturating_add(n as u64);
                if raw_total > u64::from(u32::MAX) {
                    return Err(ZipError::new("zip entry too large"));
                }
                encoder
                    .write_all(&buf[..n])
                    .map_err(|e| ZipError::new(format!("zip compression failed: {e}")))?;
            }
            encoder
                .finish()
                .map_err(|e| ZipError::new(format!("zip compression failed: {e}")))?;
        } else {
            loop {
                let n = entry
                    .reader
                    .read(&mut buf)
                    .map_err(|e| ZipError::new(format!("could not read local file: {e}")))?;
                if n == 0 {
                    break;
                }
                crc_hasher.update(&buf[..n]);
                if let Some(m) = md5_hasher.as_mut() {
                    m.update(&buf[..n]);
                }
                raw_total = raw_total.saturating_add(n as u64);
                if raw_total > u64::from(u32::MAX) {
                    return Err(ZipError::new("zip entry too large"));
                }
                out.write_all(&buf[..n])
                    .map_err(|e| ZipError::new(format!("zip write failed: {e}")))?;
            }
        }

        if let (Some(expected), Some(actual)) =
            (entry.expected_md5, md5_hasher.map(|m| m.finish()))
            && !actual.eq_ignore_ascii_case(expected)
        {
            return Err(ZipError::new("attachment file changed before upload"));
        }

        let data_end = out
            .stream_position()
            .map_err(|e| ZipError::new(format!("could not seek zip file: {e}")))?;
        let comp_len = u32::try_from(data_end.saturating_sub(data_start))
            .map_err(|_| ZipError::new("compressed zip entry too large"))?;
        let raw_len = u32::try_from(raw_total)
            .map_err(|_| ZipError::new("zip entry too large"))?;
        let crc = crc_hasher.finalize();

        let mut sizes = [0u8; 12];
        sizes[0..4].copy_from_slice(&crc.to_le_bytes());
        sizes[4..8].copy_from_slice(&comp_len.to_le_bytes());
        sizes[8..12].copy_from_slice(&raw_len.to_le_bytes());
        out.seek(SeekFrom::Start(offset_u64 + 14))
            .and_then(|_| out.write_all(&sizes))
            .and_then(|()| out.seek(SeekFrom::Start(data_end)))
            .map_err(|e| ZipError::new(format!("zip header patch failed: {e}")))?;

        central.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&comp_len.to_le_bytes());
        central.extend_from_slice(&raw_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset_u64 = out
        .stream_position()
        .map_err(|e| ZipError::new(format!("could not seek zip file: {e}")))?;
    let cd_offset = u32::try_from(cd_offset_u64)
        .map_err(|_| ZipError::new("zip archive exceeds 4 GiB"))?;
    let cd_size = u32::try_from(central.len())
        .map_err(|_| ZipError::new("zip central directory too large"))?;
    let count = entries.len() as u16;

    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
    eocd[8..10].copy_from_slice(&count.to_le_bytes());
    eocd[10..12].copy_from_slice(&count.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());

    out.write_all(&central)
        .and_then(|()| out.write_all(&eocd))
        .and_then(|()| out.flush())
        .map_err(|e| ZipError::new(format!("zip write failed: {e}")))?;
    out.stream_position()
        .map_err(|e| ZipError::new(format!("could not read zip length: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_seed() -> Vec<u8> {
        let img_data: Vec<u8> = (0..300u32).map(|i| ((i * 7) & 0xff) as u8).collect();
        let css_data = "body { color: red }".repeat(50);
        write_zip(&[
            ZipWriteEntry {
                name: "index.html",
                data: b"<html><body>page</body></html>",
                deflate: false,
            },
            ZipWriteEntry {
                name: "img/a.png",
                data: &img_data,
                deflate: true,
            },
            ZipWriteEntry {
                name: "css/site.css",
                data: css_data.as_bytes(),
                deflate: true,
            },
            ZipWriteEntry {
                name: "caf%C3%A9.html",
                data: b"<html>x</html>",
                deflate: false,
            },
        ])
        .unwrap()
    }

    /// Build a ZIP whose central directory lists `n` entries that all point at one local header holding `data`.
    fn overlapping(n: u16, data: &[u8], claimed_size: u32, method: u16) -> Vec<u8> {
        let comp: Vec<u8> = if method == 8 {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        } else {
            data.to_vec()
        };
        let comp_len = comp.len() as u32;

        let mut local = vec![0u8; 31];
        local[0..4].copy_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        local[8..10].copy_from_slice(&method.to_le_bytes());
        local[18..22].copy_from_slice(&comp_len.to_le_bytes());
        local[22..26].copy_from_slice(&claimed_size.to_le_bytes());
        local[26..28].copy_from_slice(&1u16.to_le_bytes());
        local[30] = 0x61;

        let mut central = Vec::new();
        for i in 0..n {
            let name = format!("f{i}.bin");
            let name_bytes = name.as_bytes();
            let mut c = vec![0u8; 46 + name_bytes.len()];
            c[0..4].copy_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
            c[10..12].copy_from_slice(&method.to_le_bytes());
            c[20..24].copy_from_slice(&comp_len.to_le_bytes());
            c[24..28].copy_from_slice(&claimed_size.to_le_bytes());
            c[28..30].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            c[42..46].copy_from_slice(&0u32.to_le_bytes());
            c[46..].copy_from_slice(name_bytes);
            central.extend_from_slice(&c);
        }

        let cd_size = central.len() as u32;
        let cd_offset = (local.len() + comp.len()) as u32;
        let mut end = vec![0u8; 22];
        end[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
        end[8..10].copy_from_slice(&n.to_le_bytes());
        end[10..12].copy_from_slice(&n.to_le_bytes());
        end[12..16].copy_from_slice(&cd_size.to_le_bytes());
        end[16..20].copy_from_slice(&cd_offset.to_le_bytes());

        let mut out = Vec::with_capacity(local.len() + comp.len() + central.len() + end.len());
        out.extend_from_slice(&local);
        out.extend_from_slice(&comp);
        out.extend_from_slice(&central);
        out.extend_from_slice(&end);
        out
    }

    #[test]
    fn entry_name_refused_regressions() {
        let bad = [
            "../evil",
            "..\\evil",
            "a/../../evil",
            "/abs",
            "\\abs",
            "C:\\x",
            "c:/x",
            "C:x",
            "\\\\server\\share\\x",
            "//server/share/x",
            "a\0b",
            ".. /x",
            "... /x",
            "a/.. /x",
            "con",
            "NUL.txt",
            "dir/aux.html",
            "x.html:stream",
            "\u{ff0e}\u{ff0e}/x",
            "..\u{ff0f}x",
            "\u{2025}/x",
            "./\u{ff0f}/!",
            "com¹",
            "LPT3.txt",
            "conin$.html",
            "CONOUT$",
            "..",
            ".",
            "",
            "a/b\u{0001}c",
            "a/b\u{007f}c",
        ];
        for raw in bad {
            assert_eq!(safe_entry_name(raw), None, "expected None for {raw:?}");
        }
    }

    #[test]
    fn entry_name_allowed_regressions() {
        let good = [
            ("a/b.html", "a/b.html"),
            ("a\\b.html", "a/b.html"),
            ("./a//b", "a/b"),
            ("caf%C3%A9.html", "caf%C3%A9.html"),
            ("dir/..file", "dir/..file"),
            ("a.b.c", "a.b.c"),
            ("console.log", "console.log"),
            ("*", "_"),
            ("page.html?v=2", "page.html_v=2"),
        ];
        for (raw, want) in good {
            assert_eq!(safe_entry_name(raw).as_deref(), Some(want), "for {raw:?}");
        }
    }

    #[test]
    fn entry_name_fuzz_invariants() {
        let pieces = [
            "..", ".", "...", ".. ", " ..", "..\\", "a", "b.html", "C:", "c:foo", "con",
            "NUL.txt", "aux", "com1", "LPT9.x", "~", "%2e%2e", "..%2f", "\u{202e}",
            "\u{ff0e}\u{ff0e}", "\u{2025}", "\u{fe52}\u{fe52}", "\u{ff0f}", "\u{ff3c}",
            "x:y", "page.html:stream", "\u{0000}", "\u{0001}", "", "//", "\\\\server\\share",
            "\\\\?\\C:", "/etc/passwd", "C:\\Windows",
        ];
        let seps = ["/", "\\", "//", "\\/", "/\\", "\u{0000}/", "/ ", ". /", "\u{ff0f}", "\u{ff3c}"];

        let mut rng: u64 = 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..800 {
            let count = (next() % 5 + 1) as usize;
            let mut raw = String::new();
            if next() % 2 == 0 {
                raw.push_str(seps[(next() as usize) % seps.len()]);
            }
            for i in 0..count {
                raw.push_str(pieces[(next() as usize) % pieces.len()]);
                if i + 1 < count {
                    raw.push_str(seps[(next() as usize) % seps.len()]);
                }
            }
            if let Some(safe) = safe_entry_name(&raw) {
                for form in [safe.clone(), safe.nfkc().collect::<String>(), safe.nfc().collect::<String>()] {
                    assert!(!form.contains('\0'), "NUL in {form:?}");
                    assert!(
                        !form.split(['/', '\\']).any(|p| p.trim_end_matches(['.', ' ']) == ".."),
                        "traversal in {form:?}"
                    );
                    assert!(entry_target("/snap/ABCD1234", &form).is_some());
                    assert!(entry_target("C:\\snap\\ABCD1234", &form).is_some());
                }
            } else {
                assert_eq!(entry_target("/snap/ABCD1234", &raw), None);
            }
        }
    }

    #[test]
    fn entry_target_containment() {
        assert_eq!(
            entry_target("/snap/ABCD1234", "a/b.html").as_deref(),
            Some("/snap/ABCD1234/a/b.html")
        );
        assert_eq!(
            entry_target("C:\\snap\\ABCD1234", "a/b.html").as_deref(),
            Some("C:\\snap\\ABCD1234\\a\\b.html")
        );
        assert_eq!(entry_target("/snap/ABCD1234", "../evil"), None);
        assert_eq!(entry_target("C:\\snap\\ABCD1234", "../evil"), None);
        assert_eq!(entry_target("/snap/ABCD1234", "con.html"), None);
    }

    #[test]
    fn valid_seed_reads_and_roundtrips() {
        let zip = valid_seed();
        assert!(is_zip(&zip));
        let files = read_zip(&zip).unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["index.html", "img/a.png", "css/site.css", "caf%C3%A9.html"]
        );
        assert_eq!(files[0].data, b"<html><body>page</body></html>");
        assert_eq!(files[1].data.len(), 300);
        assert_eq!(files[2].data, "body { color: red }".repeat(50).as_bytes());
        assert_eq!(files[3].data, b"<html>x</html>");
    }

    #[test]
    fn is_zip_checks_magic_and_length() {
        assert!(!is_zip(b"PK\x03\x04"));
        let mut short = vec![0u8; 20];
        short[0..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        assert!(!is_zip(&short)); // len 20 <= 22
        let mut exact22 = vec![0u8; 22];
        exact22[0..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        assert!(!is_zip(&exact22));
        exact22.push(0);
        assert!(is_zip(&exact22));
    }

    #[test]
    fn directories_and_unsafe_names_are_skipped_by_read_zip() {
        let zip = write_zip(&[
            ZipWriteEntry {
                name: "dir/",
                data: b"",
                deflate: false,
            },
            ZipWriteEntry {
                name: "../escape.txt",
                data: b"bad",
                deflate: false,
            },
            ZipWriteEntry {
                name: "good.txt",
                data: b"ok",
                deflate: true,
            },
        ])
        .unwrap();
        let files = read_zip(&zip).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "good.txt");
        assert_eq!(files[0].data, b"ok");
    }

    #[test]
    fn zip_bomb_and_bounds_regressions() {
        // Thousands of entries sharing one 1 MiB deflated block are refused (default limits)
        let zeros = vec![0u8; 1024 * 1024];
        let bomb = overlapping(20_000, &zeros, 1024 * 1024, 8);
        assert!(read_zip(&bomb).is_err());

        // A deflated entry claiming more than 1032:1 is refused
        let lying = overlapping(1, &vec![0u8; 100_000], 900_000_000, 8);
        let err = read_zip(&lying).unwrap_err();
        assert_eq!(err.message, "zip entry claims an impossible compression ratio");

        // A deflated entry claiming LESS than its actual inflated size is refused
        let short_claim = overlapping(1, &vec![1u8; 10_000], 100, 8);
        assert!(read_zip(&short_claim).is_err());

        // An entry cut off by the end of the file is an error, not a short file
        let data = vec![7u8; 500];
        let whole = write_zip(&[ZipWriteEntry {
            name: "a.bin",
            data: &data,
            deflate: false,
        }])
        .unwrap();
        let cd_start = whole.len() - 22 - (46 + 5);
        let mut cut = Vec::new();
        cut.extend_from_slice(&whole[..cd_start - 100]);
        cut.extend_from_slice(&whole[cd_start..]);
        let cut_eocd_off = cut.len() - 22 + 16;
        cut[cut_eocd_off..cut_eocd_off + 4]
            .copy_from_slice(&((cd_start - 100) as u32).to_le_bytes());
        assert!(read_zip(&cut).is_err());
    }

    #[test]
    fn size_bounds_fuzz_overlapping() {
        let limits = ZipLimits {
            max_entry: 200_000,
            max_total: 500_000,
            max_entries: 50,
        };
        let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..80 {
            let n = (next() % 200 + 1) as u16;
            let size = (next() % 149_000 + 1000) as u32;
            let fudge = next() % 3;
            let claimed = match fudge {
                0 => size,
                1 => size * 10,
                _ => size - size / 2,
            };
            let zip = overlapping(n, &vec![0u8; size as usize], claimed, 8);
            if let Ok(files) = read_zip_with_limits(&zip, limits) {
                assert!(files.len() <= limits.max_entries);
                let total: u64 = files.iter().map(|f| f.data.len() as u64).sum();
                assert!(total <= limits.max_total);
            }
        }
    }

    #[test]
    fn corrupt_truncation_and_mutation_never_panic() {
        let seed = valid_seed();

        // Every truncation either succeeds safely or fails with ZipError
        for n in 0..=seed.len() {
            if let Ok(files) = read_zip(&seed[..n]) {
                for f in files {
                    assert_eq!(safe_entry_name(&f.name), Some(f.name));
                }
            }
        }

        // Mutated bytes and random bytes behind EOCD never panic
        let mut rng: u64 = 0xd1b5_4a32_d192_ed03;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..400 {
            let mut mutated = seed.clone();
            let flips = (next() % 8 + 1) as usize;
            for _ in 0..flips {
                let idx = (next() as usize) % mutated.len();
                mutated[idx] = (next() & 0xff) as u8;
            }
            if let Ok(files) = read_zip(&mutated) {
                for f in files {
                    assert_eq!(safe_entry_name(&f.name), Some(f.name));
                }
            }
        }

        // Empty deflate stream must fail cleanly
        let empty_deflate = overlapping(1, b"", 0, 8);
        let mut corrupt_empty = empty_deflate;
        // Zero out compressed size in central directory and local header
        let cd_off = u32::from_le_bytes(corrupt_empty[corrupt_empty.len() - 6..corrupt_empty.len() - 2].try_into().unwrap()) as usize;
        corrupt_empty[cd_off + 20..cd_off + 24].copy_from_slice(&0u32.to_le_bytes());
        corrupt_empty[18..22].copy_from_slice(&0u32.to_le_bytes());
        assert!(read_zip(&corrupt_empty).is_err());
    }

    #[test]
    fn random_junk_with_eocd_never_panics() {
        let mut rng: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..200 {
            let junk_len = (next() % 200) as usize;
            let mut buf: Vec<u8> = (0..junk_len).map(|_| (next() & 0xff) as u8).collect();
            let count = (next() & 0xffff) as u16;
            let off = (next() & 0xffff_ffff) as u32;
            let mut end = [0u8; 22];
            end[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
            end[8..10].copy_from_slice(&count.to_le_bytes());
            end[10..12].copy_from_slice(&count.to_le_bytes());
            end[16..20].copy_from_slice(&off.to_le_bytes());
            buf.extend_from_slice(&end);
            let _ = read_zip(&buf);
        }
    }

    #[test]
    fn zip64_and_invalid_utf8_names() {
        // ZIP64 count == 0xffff rejected
        let mut end = [0u8; 22];
        end[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
        end[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            read_zip(&end).unwrap_err().message,
            "zip64 archives are not supported"
        );

        // Invalid UTF-8 in entry name handled lossily without panic
        let mut z = write_zip(&[ZipWriteEntry {
            name: "abcd.txt",
            data: b"hi",
            deflate: false,
        }])
        .unwrap();
        // Replace 'a' in both local header (30) and central dir
        let cd_off = u32::from_le_bytes(z[z.len() - 6..z.len() - 2].try_into().unwrap()) as usize;
        z[30] = 0xff;
        z[cd_off + 46] = 0xff;
        let files = read_zip(&z).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "\u{fffd}bcd.txt");
    }

    /// Writes every entry that `entry_target` accepts below `dir`, the way the snapshot
    /// downloader does. Returns how many files were written.
    fn extract_below(dir: &std::path::Path, files: &[ZipFile]) -> usize {
        let dir_text = dir.to_string_lossy().into_owned();
        let mut written = 0;
        for f in files {
            let Some(target) = entry_target(&dir_text, &f.name) else {
                continue;
            };
            let target = std::path::PathBuf::from(target);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&target, &f.data).unwrap();
            written += 1;
        }
        written
    }

    #[test]
    fn hostile_names_never_create_a_file_outside_the_target_folder() {
        const HOSTILE: &[&str] = &[
            "../canary.txt",
            "..\\canary.txt",
            "a/../../canary.txt",
            "a/./../../canary.txt",
            "snap/../../canary.txt",
            "/canary.txt",
            "\\canary.txt",
            "C:\\canary.txt",
            "C:canary.txt",
            "//server/share/canary.txt",
            "con.txt",
            "..",
            ".",
            "x\0y/../../canary.txt",
            "ok/../../canary.txt",
        ];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "zn-zip-canary-{}-{nanos}",
            std::process::id()
        ));
        let snap = root.join("snap");
        std::fs::create_dir_all(&snap).unwrap();
        let canary = root.join("canary.txt");
        std::fs::write(&canary, b"canary").unwrap();

        let mut entries = vec![ZipWriteEntry {
            name: "ok/page.html",
            data: b"fine",
            deflate: false,
        }];
        for name in HOSTILE {
            entries.push(ZipWriteEntry {
                name,
                data: b"owned",
                deflate: false,
            });
        }
        let zip = write_zip(&entries).unwrap();
        let files = read_zip(&zip).unwrap();
        let written = extract_below(&snap, &files);
        assert!(written >= 1, "the good entry was not written");

        // The check itself, on the raw names: a target is always strictly inside the folder.
        let snap_text = snap.to_string_lossy().into_owned();
        for name in HOSTILE {
            if let Some(target) = entry_target(&snap_text, name) {
                let target = std::path::PathBuf::from(&target);
                assert!(
                    target.starts_with(&snap) && target != snap,
                    "{name:?} resolves outside the folder: {}",
                    target.display()
                );
            }
        }

        assert_eq!(std::fs::read(&canary).unwrap(), b"canary", "the canary was overwritten");
        let mut top: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        top.sort();
        assert_eq!(top, ["canary.txt", "snap"], "a file appeared beside the target folder");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_archives_never_unpack_to_more_than_64_mib() {
        const LIMIT: usize = 64 * 1024 * 1024;
        let seed = valid_seed();
        let mut rng: u64 = 0x0bad_5eed_1234_5678;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let total = |files: &[ZipFile]| files.iter().map(|f| f.data.len()).sum::<usize>();
        for n in 0..=seed.len() {
            if let Ok(files) = read_zip(&seed[..n]) {
                assert!(total(&files) <= LIMIT, "a truncation to {n} bytes unpacked too much");
            }
        }
        for _ in 0..400 {
            let mut mutated = seed.clone();
            for _ in 0..(next() % 8 + 1) {
                let idx = (next() as usize) % mutated.len();
                mutated[idx] = (next() & 0xff) as u8;
            }
            if let Ok(files) = read_zip(&mutated) {
                assert!(total(&files) <= LIMIT, "a mutated archive unpacked too much");
            }
        }
        for _ in 0..200 {
            let len = (next() % 400) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| (next() & 0xff) as u8).collect();
            if let Ok(files) = read_zip(&bytes) {
                assert!(total(&files) <= LIMIT, "random bytes unpacked too much");
            }
        }
    }
}
