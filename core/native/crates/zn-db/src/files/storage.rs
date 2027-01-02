//! Attachment storage, paths, per-library config, orphan cleanup, Zotero locate,
//! and safe relocation (`core/src/files/{paths,config,cleanup,zotero-locate,storage}.ts`).

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};
use crate::db::attachments::is_agent_file;
use crate::files::name_template::DEFAULT_FILE_NAME;
use crate::files::zotmoov::{
    PATTERN_HELP, PatternOptions, clean_segment, expand_pattern, meta_for_names, name_from_paper,
    strip_accents, validate_pattern,
};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::util::platform_dirs::{DirInput, join_path, zotero_profiles_dir};

/// The folder for the agent files of a paper, when the user set none.
pub const DEFAULT_AGENT_FOLDER: &str = r#"AGENTS {{ creators max="1" suffix=" " }}{{ year suffix=" " }}{{ title truncate="60" }}"#;
pub const RELATIVE_PREFIX: &str = "attachments:";
pub const USER_LIBRARY: i64 = 1;
pub const ZOTMOOV_EXTENSIONS: &[&str] = &["pdf", "epub", "docx", "djvu"];
const KEY_CHARS: &[u8] = b"23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";
const JUNK_FILES: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini"];

// ---------------------------------------------------------------- pure SHA-256 (FIPS 180-4)

pub struct Sha256 {
    state: [u32; 8],
    bit_len: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            bit_len: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.bit_len = self.bit_len.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            self.compress(block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    pub fn finalize(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        let mut s = String::with_capacity(64);
        for b in digest {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

// ---------------------------------------------------------------- time & key helpers

pub fn ms_to_iso_utc(ms: i64) -> String {
    let total_secs = ms.div_euclid(1000);
    let rem_ms = ms.rem_euclid(1000);
    let days = total_secs.div_euclid(86400);
    let rem = total_secs.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    if rem_ms == 0 {
        format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
    } else {
        format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{rem_ms:03}Z")
    }
}

pub fn secs_to_iso_utc(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

pub fn now_iso_utc() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        secs_to_iso_utc(secs)
    }
    #[cfg(target_arch = "wasm32")]
    {
        "1970-01-01T00:00:00Z".to_owned()
    }
}

pub fn generate_key_with_seed(mut seed: u64) -> String {
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.push(KEY_CHARS[(z as usize) % KEY_CHARS.len()] as char);
    }
    out
}

pub fn generate_key() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    #[cfg(not(target_arch = "wasm32"))]
    let time_bits = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
        ^ (std::process::id() as u64).rotate_left(17);
    #[cfg(target_arch = "wasm32")]
    let time_bits = 0x1234_5678_9abc_def0u64;
    generate_key_with_seed(time_bits ^ seq.wrapping_mul(0x517c_c1b7_2722_0a95))
}

// ---------------------------------------------------------------- path & filename helpers

pub fn path_basename(p: &str) -> &str {
    let trimmed = p.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

pub fn path_dirname(p: &str) -> String {
    let trimmed = p.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(0) => {
            if trimmed.starts_with('/') {
                "/".to_owned()
            } else {
                "\\".to_owned()
            }
        }
        Some(idx) => {
            let dir = &trimmed[..idx];
            if dir.len() == 2 && dir.as_bytes()[1] == b':' {
                format!("{dir}{}", &trimmed[idx..idx + 1])
            } else {
                dir.to_owned()
            }
        }
        None => String::new(),
    }
}

pub fn path_extname(name: &str) -> &str {
    let base = path_basename(name);
    match base.rfind('.') {
        Some(dot) if dot > 0 => &base[dot..],
        _ => "",
    }
}

pub fn join_rel(base: &str, rel: &str) -> String {
    let mut pb = PathBuf::from(base);
    for seg in rel.split(['/', '\\']) {
        if !seg.is_empty() {
            pb.push(seg);
        }
    }
    pb.to_string_lossy().into_owned()
}

pub fn normalize_slash_resolved(path: &str, cwd: Option<&str>) -> String {
    let raw = if is_abs_any(path) {
        path.to_owned()
    } else if let Some(c) = cwd {
        join_rel(c, path)
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Ok(cd) = std::env::current_dir() {
                cd.join(path).to_string_lossy().into_owned()
            } else {
                format!("/{path}")
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            format!("/{path}")
        }
    };

    let s = raw.replace('\\', "/");
    let b = s.as_bytes();
    let (prefix, rest) = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let has_slash = b.get(2) == Some(&b'/');
        let pre = format!("{}:/", b[0] as char);
        let r = if has_slash { &s[3..] } else { &s[2..] };
        (pre, r)
    } else if let Some(after_unc) = s.strip_prefix("//") {
        let mut parts = after_unc.splitn(3, '/');
        let srv = parts.next().unwrap_or("");
        let shr = parts.next().unwrap_or("");
        let tail = parts.next().unwrap_or("");
        (format!("//{srv}/{shr}/"), tail)
    } else if let Some(after_root) = s.strip_prefix('/') {
        ("/".to_owned(), after_root)
    } else {
        ("/".to_owned(), s.as_str())
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }

    if stack.is_empty() {
        prefix
    } else {
        format!("{prefix}{}", stack.join("/"))
    }
}

fn is_abs_any(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with('/')
        || path.starts_with('\\')
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_path_native(path: &str) -> String {
    let p = Path::new(path);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    // Collapse `.` and `..` cleanly while keeping native separators
    let norm = normalize_slash_resolved(&abs.to_string_lossy(), None);
    #[cfg(windows)]
    {
        norm.replace('/', "\\")
    }
    #[cfg(not(windows))]
    {
        norm
    }
}

pub fn relative_under_platform(
    file: &str,
    dir: &str,
    win32: bool,
    cwd: Option<&str>,
) -> Option<String> {
    let f = normalize_slash_resolved(file, cwd);
    let d_full = normalize_slash_resolved(dir, cwd);
    let d = if d_full.len() > 1 && !(d_full.len() == 3 && d_full.ends_with(":/")) {
        d_full.trim_end_matches('/')
    } else {
        d_full.as_str()
    };
    if d.is_empty() {
        return None;
    }
    let d_no_slash = d.trim_end_matches('/');
    if d_no_slash.is_empty() {
        // Root `/`
        return if f.len() > 1 && f.starts_with('/') {
            Some(f[1..].to_owned())
        } else {
            None
        };
    }

    let d_chars = d_no_slash.chars().count();
    let f_chars = f.chars().count();
    if f_chars <= d_chars + 1 {
        return None;
    }
    let split_byte = f.char_indices().nth(d_chars)?.0;
    let f_prefix = &f[..split_byte];
    let after_prefix = &f[split_byte..];
    if !after_prefix.starts_with('/') {
        return None;
    }
    let matches = if win32 {
        f_prefix.to_lowercase() == d_no_slash.to_lowercase()
    } else {
        f_prefix == d_no_slash
    };
    if !matches {
        return None;
    }
    Some(after_prefix[1..].to_owned())
}

/// Path of `file` below `dir` with forward slashes, or `None` when `file` is not inside `dir`.
pub fn relative_under(file: &str, dir: &str) -> Option<String> {
    relative_under_platform(file, dir, cfg!(windows), None)
}

/// True when `file` is strictly inside `dir`.
pub fn is_inside(file: &str, dir: &str) -> bool {
    relative_under(file, dir).is_some()
}

/// Normalize a filesystem path for equality / deduplication keys.
///
/// Normalizes directory separators to `/` and folds case ONLY on Windows (`cfg!(windows)`),
/// keeping POSIX paths case-sensitive on Linux so distinct files like `Paper.pdf` and
/// `paper.pdf` are never collapsed into the same key.
pub(crate) fn path_cmp_key(path: &str) -> String {
    let slash = path.replace('\\', "/");
    if cfg!(windows) {
        slash.to_lowercase()
    } else {
        slash
    }
}

/// Normalize a resolved filesystem path for directory/file equality checks,
/// folding case ONLY on Windows (`cfg!(windows)`).
pub(crate) fn normalized_path_cmp_key(path: &str) -> String {
    let norm = normalize_slash_resolved(path, None);
    if cfg!(windows) {
        norm.to_lowercase()
    } else {
        norm
    }
}

pub(crate) fn is_windows_reserved_filename(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("");
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Safe attachment filename matching `safeFileName` in `core/src/additems/files.ts`.
pub fn safe_filename(s: &str) -> String {
    let mut cleaned = String::with_capacity(s.len());
    let mut in_ws = true;
    for c in s.chars() {
        if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) <= 0x1f
        {
            continue;
        }
        if c.is_whitespace() || c == '\u{feff}' {
            if !in_ws {
                cleaned.push(' ');
                in_ws = true;
            }
        } else {
            cleaned.push(c);
            in_ws = false;
        }
    }
    let cleaned = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        return "file".to_owned();
    }
    let safe = if is_windows_reserved_filename(cleaned) {
        format!("_{cleaned}")
    } else {
        cleaned.to_owned()
    };
    let total_chars = safe.chars().count();
    if total_chars <= 120 {
        return safe;
    }
    let ext = path_extname(&safe);
    let ext_chars = ext.chars().count();
    let keep = 120usize.saturating_sub(ext_chars);
    let prefix: String = safe.chars().take(keep).collect();
    format!("{prefix}{ext}")
}

pub fn guess_content_type(name: &str) -> String {
    match path_extname(name).to_ascii_lowercase().as_str() {
        ".pdf" => "application/pdf",
        ".epub" => "application/epub+zip",
        ".html" | ".htm" => "text/html",
        ".txt" => "text/plain",
        ".md" => "text/markdown",
        ".csv" => "text/csv",
        ".json" => "application/json",
        ".xml" => "text/xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".svg" => "image/svg+xml",
        ".doc" => "application/msword",
        ".docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ".xls" => "application/vnd.ms-excel",
        ".xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ".ppt" => "application/vnd.ms-powerpoint",
        ".pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ".zip" => "application/zip",
        ".mp4" => "video/mp4",
        ".mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
    .to_owned()
}

// ---------------------------------------------------------------- config.ts

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subfolder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_ext: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename: Option<bool>,
    /// Template for file names; empty means `DEFAULT_FILE_NAME`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_pattern: Option<String>,
    /// Folder pattern for the agent files of a paper; empty means `DEFAULT_AGENT_FOLDER`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_title: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_tag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_diacritics: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undefined_str: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_files: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_empty_dirs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_confirm: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zotero_data_dir: Option<String>,
    /// `None` = omitted (follow Zotero's pref), `Some(None)` = `null` (no base dir), `Some(Some(s))` = custom path.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub base_dir: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_relative: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageConfig>,
}

#[derive(Debug, Clone, Default)]
pub struct FilesConfigPatch {
    pub zotero_data_dir: Option<Option<String>>,
    pub base_dir: Option<Option<Option<String>>>,
    pub store_relative: Option<Option<bool>>,
    pub storage: Option<Option<StorageConfig>>,
}

pub fn db_file_of(db_file: Option<&str>) -> Option<&str> {
    db_file.filter(|f| !f.is_empty() && *f != ":memory:")
}

pub fn config_file_for(db_file: &str) -> String {
    join_path(&path_dirname(db_file), &["zotero-next.config.json"])
}

pub fn read_config_from_str(json_text: &str) -> FilesConfig {
    match serde_json::from_str::<Value>(json_text) {
        Ok(Value::Object(map)) => serde_json::from_value(Value::Object(map)).unwrap_or_default(),
        _ => FilesConfig::default(),
    }
}

pub fn apply_config_patch(cur: &FilesConfig, patch: &FilesConfigPatch) -> FilesConfig {
    let mut next = cur.clone();
    if let Some(v) = &patch.zotero_data_dir {
        next.zotero_data_dir = v.clone();
    }
    if let Some(v) = &patch.base_dir {
        next.base_dir = v.clone();
    }
    if let Some(v) = &patch.store_relative {
        next.store_relative = *v;
    }
    if let Some(v) = &patch.storage {
        next.storage = v.clone();
    }
    next
}

pub fn read_config_from_fs(fs: &dyn FsBackend, db_file: Option<&str>) -> FilesConfig {
    let Some(f) = db_file_of(db_file) else {
        return FilesConfig::default();
    };
    let path = config_file_for(f);
    match fs.read_to_string(&path) {
        Ok(s) => read_config_from_str(&s),
        Err(_) => FilesConfig::default(),
    }
}

pub fn update_config_with_fs(
    fs: &dyn FsBackend,
    db_file: Option<&str>,
    patch: &FilesConfigPatch,
    rename: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<FilesConfig> {
    let cur = read_config_from_fs(fs, db_file);
    let next = apply_config_patch(&cur, patch);
    let Some(f) = db_file_of(db_file) else {
        return Ok(next);
    };
    let file = config_file_for(f);
    let dir = path_dirname(&file);
    if !dir.is_empty() {
        fs.create_dir_all(&dir)?;
    }
    let tmp = format!("{file}.tmp");
    let json = serde_json::to_string_pretty(&next)?;
    fs.write_bytes(&tmp, json.as_bytes())?;
    if let Err(e) = rename(&tmp, &file) {
        let _ = fs.remove_file(&tmp);
        return Err(e);
    }
    Ok(next)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_config_file(file: &str) -> FilesConfig {
    match std::fs::read_to_string(file) {
        Ok(s) => read_config_from_str(&s),
        Err(_) => FilesConfig::default(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_config(db_file: Option<&str>) -> FilesConfig {
    let Some(f) = db_file_of(db_file) else {
        return FilesConfig::default();
    };
    read_config_file(&config_file_for(f))
}

#[cfg(not(target_arch = "wasm32"))]
fn replace_file_native(tmp: &str, file: &str) -> CoreResult<()> {
    for i in 0..6u64 {
        match std::fs::rename(tmp, file) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(16) | Some(13));
                if !retryable {
                    return Err(CoreError::Io(e.to_string()));
                }
                std::thread::sleep(std::time::Duration::from_millis(15 * (i + 1)));
            }
        }
    }
    let bytes = std::fs::read(tmp).map_err(|e| CoreError::Io(e.to_string()))?;
    std::fs::write(file, &bytes).map_err(|e| CoreError::Io(e.to_string()))?;
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn update_config(db_file: Option<&str>, patch: &FilesConfigPatch) -> CoreResult<FilesConfig> {
    let cur = read_config(db_file);
    let next = apply_config_patch(&cur, patch);
    let Some(f) = db_file_of(db_file) else {
        return Ok(next);
    };
    let file = config_file_for(f);
    if let Some(parent) = Path::new(&file).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    let tmp = format!("{file}.tmp");
    let json = serde_json::to_string_pretty(&next)?;
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    replace_file_native(&tmp, &file)?;
    Ok(next)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn configured_zotero_data_dir(
    db_file: &str,
    env: Option<&BTreeMap<String, String>>,
) -> Option<String> {
    if let Some(m) = env {
        if let Some(v) = m.get("ZN_ZOTERO_DIR").filter(|s| !s.is_empty()) {
            return Some(v.clone());
        }
    } else if let Ok(v) = std::env::var("ZN_ZOTERO_DIR")
        && !v.is_empty()
    {
        return Some(v);
    }
    let f = config_file_for(db_file);
    if Path::new(&f).exists() {
        read_config_file(&f)
            .zotero_data_dir
            .filter(|s| !s.is_empty())
    } else {
        None
    }
}

// ---------------------------------------------------------------- paths.ts

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseDirMode {
    Zotero,
    Custom,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseDirInfo {
    pub mode: BaseDirMode,
    pub configured: Option<String>,
    pub zotero: Option<String>,
    pub effective: Option<String>,
}

pub fn base_dir_info(cfg: &FilesConfig, zotero_base: Option<&str>) -> BaseDirInfo {
    let zotero = zotero_base.filter(|s| !s.is_empty()).map(str::to_owned);
    match &cfg.base_dir {
        Some(None) => BaseDirInfo {
            mode: BaseDirMode::None,
            configured: None,
            zotero,
            effective: None,
        },
        Some(Some(s)) if !s.is_empty() => BaseDirInfo {
            mode: BaseDirMode::Custom,
            configured: Some(s.clone()),
            zotero,
            effective: Some(s.clone()),
        },
        _ => BaseDirInfo {
            mode: BaseDirMode::Zotero,
            configured: None,
            effective: zotero.clone(),
            zotero,
        },
    }
}

pub fn effective_base_dir(cfg: &FilesConfig, zotero_base: Option<&str>) -> Option<String> {
    base_dir_info(cfg, zotero_base).effective
}

/// Resolve the effective linked-attachment base directory from Zinc's library config and
/// Zotero's preferences (skipping Zotero profile reads when Zinc has an explicit Custom or None
/// base directory configured).
#[cfg(not(target_arch = "wasm32"))]
pub fn current_effective_base_dir(
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
) -> Option<String> {
    let cfg = read_config(db_file);
    let z_base = match &cfg.base_dir {
        Some(Some(_)) | Some(None) => None,
        _ => zotero_base_pref(profiles_dir),
    };
    effective_base_dir(&cfg, z_base.as_deref())
}

/// Resolve a stored `attachments.path` value into a file-system path.
pub fn resolve_stored_path_with_base(raw: Option<&str>, base: Option<&str>) -> Option<String> {
    let raw = raw.filter(|s| !s.is_empty())?;
    if !raw.starts_with(RELATIVE_PREFIX) {
        return Some(raw.to_owned());
    }
    let b = base.filter(|s| !s.is_empty())?;
    let rel = raw[RELATIVE_PREFIX.len()..].replace('\\', "/");
    let full = join_rel(b, &rel);
    if relative_under(&full, b).is_none() {
        None
    } else {
        Some(full)
    }
}

pub fn resolve_stored_path(
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    raw: Option<&str>,
) -> Option<String> {
    let base = effective_base_dir(cfg, zotero_base);
    resolve_stored_path_with_base(raw, base.as_deref())
}

pub fn to_stored_path_with_base(abs: &str, base: Option<&str>) -> String {
    if abs.starts_with(RELATIVE_PREFIX) {
        return abs.to_owned();
    }
    if let Some(b) = base.filter(|s| !s.is_empty())
        && let Some(rel) = relative_under(abs, b)
    {
        return format!("{RELATIVE_PREFIX}{rel}");
    }
    abs.to_owned()
}

pub fn to_stored_path(cfg: &FilesConfig, zotero_base: Option<&str>, abs: &str) -> String {
    let base = effective_base_dir(cfg, zotero_base);
    to_stored_path_with_base(abs, base.as_deref())
}

pub fn stored_form_for_new_link(
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    abs: &str,
) -> String {
    if cfg.store_relative.unwrap_or(false) {
        to_stored_path(cfg, zotero_base, abs)
    } else {
        abs.to_owned()
    }
}

/// Zinc's own storage folder (`<db folder>/storage`), `None` for `:memory:` or absent path.
pub fn own_storage_dir(db_file: Option<&str>) -> Option<String> {
    let f = db_file_of(db_file)?;
    Some(join_path(&path_dirname(f), &["storage"]))
}

/// Storage directory helper (defaults to `<temp>/zotero-next-storage` when in-memory).
pub fn storage_dir(db_file: Option<&str>) -> String {
    if let Some(own) = own_storage_dir(db_file) {
        return own;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        join_path(
            &std::env::temp_dir().to_string_lossy(),
            &["zotero-next-storage"],
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        "zotero-next-storage".to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConvertDirection {
    Relative,
    Absolute,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertSample {
    pub key: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertRow {
    pub key: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertPlan {
    pub direction: ConvertDirection,
    pub base: Option<String>,
    pub count: usize,
    pub outside: usize,
    pub sample: Vec<ConvertSample>,
    pub rows: Vec<ConvertRow>,
}

pub fn plan_conversion(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    direction: ConvertDirection,
    sample_size: usize,
) -> CoreResult<ConvertPlan> {
    let base = effective_base_dir(cfg, zotero_base);
    let mut plan = ConvertPlan {
        direction,
        base: base.clone(),
        count: 0,
        outside: 0,
        sample: Vec::new(),
        rows: Vec::new(),
    };
    match direction {
        ConvertDirection::Relative => {
            let Some(b) = base.as_deref() else {
                return Ok(plan);
            };
            let rows = db.query_rows(
                "SELECT item_key AS key, path FROM attachments WHERE link_mode = 'linked_file' AND path IS NOT NULL AND path NOT LIKE 'attachments:%'",
                &[],
            )?;
            for r in rows {
                let key = r.get_str("key").unwrap_or("").to_owned();
                let path = r.get_str("path").unwrap_or("");
                if let Some(rel) = relative_under(path, b) {
                    let to = format!("{RELATIVE_PREFIX}{rel}");
                    if plan.sample.len() < sample_size {
                        plan.sample.push(ConvertSample {
                            key: key.clone(),
                            from: path.to_owned(),
                            to: to.clone(),
                        });
                    }
                    plan.rows.push(ConvertRow { key, to });
                } else {
                    plan.outside += 1;
                }
            }
        }
        ConvertDirection::Absolute => {
            let rows = db.query_rows(
                "SELECT item_key AS key, path FROM attachments WHERE path LIKE 'attachments:%'",
                &[],
            )?;
            for r in rows {
                let key = r.get_str("key").unwrap_or("").to_owned();
                let path = r.get_str("path").unwrap_or("");
                if let Some(to) = resolve_stored_path_with_base(Some(path), base.as_deref()) {
                    if plan.sample.len() < sample_size {
                        plan.sample.push(ConvertSample {
                            key: key.clone(),
                            from: path.to_owned(),
                            to: to.clone(),
                        });
                    }
                    plan.rows.push(ConvertRow { key, to });
                }
            }
        }
    }
    plan.count = plan.rows.len();
    Ok(plan)
}

pub fn apply_conversion_with_save(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    direction: ConvertDirection,
    save_store_relative: &dyn Fn(bool) -> CoreResult<()>,
) -> CoreResult<usize> {
    let plan = plan_conversion(db, cfg, zotero_base, direction, 0)?;
    if direction == ConvertDirection::Absolute {
        let total_rel = db
            .query_rows(
                "SELECT count(*) AS n FROM attachments WHERE path LIKE 'attachments:%'",
                &[],
            )?
            .first()
            .and_then(|r| r.get_i64("n"))
            .unwrap_or(0) as usize;
        let unresolved = total_rel.saturating_sub(plan.count);
        if unresolved > 0 {
            return Err(CoreError::InvalidInput(format!(
                "{unresolved} relative paths cannot be resolved because no base directory is set"
            )));
        }
    }
    save_store_relative(direction == ConvertDirection::Relative)?;
    if plan.rows.is_empty() {
        return Ok(0);
    }
    db.begin_transaction()?;
    let res = (|| -> CoreResult<()> {
        db.execute("INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')", &[])?;
        for r in &plan.rows {
            db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[SqlValue::Text(r.to.clone()), SqlValue::Text(r.key.clone())],
            )?;
        }
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[]);
        let _ = db.rollback();
        return Err(e);
    }
    db.commit()?;
    Ok(plan.rows.len())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn apply_conversion(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    direction: ConvertDirection,
) -> CoreResult<usize> {
    let cfg = read_config(db_file);
    let z_base = zotero_base_pref(profiles_dir);
    apply_conversion_with_save(db, &cfg, z_base.as_deref(), direction, &|rel| {
        update_config(
            db_file,
            &FilesConfigPatch {
                store_relative: Some(Some(rel)),
                ..Default::default()
            },
        )
        .map(|_| ())
    })
}

pub fn count_stored_forms(db: &dyn SqlBackend) -> CoreResult<(i64, i64)> {
    let rows = db.query_rows(
        "SELECT sum(CASE WHEN path LIKE 'attachments:%' THEN 1 ELSE 0 END) AS rel,
                sum(CASE WHEN link_mode = 'linked_file' AND path IS NOT NULL AND path NOT LIKE 'attachments:%' THEN 1 ELSE 0 END) AS abs
         FROM attachments",
        &[],
    )?;
    let r = rows.first();
    let rel = r.and_then(|x| x.get_i64("rel")).unwrap_or(0);
    let abs = r.and_then(|x| x.get_i64("abs")).unwrap_or(0);
    Ok((abs, rel))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn set_base_dir(
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    mode: BaseDirMode,
    path: Option<&str>,
) -> CoreResult<BaseDirInfo> {
    let patch = match mode {
        BaseDirMode::Custom => {
            let Some(p) = path.filter(|s| !s.is_empty()) else {
                return Err(CoreError::InvalidInput("a folder is required".to_owned()));
            };
            FilesConfigPatch {
                base_dir: Some(Some(Some(resolve_path_native(p)))),
                ..Default::default()
            }
        }
        BaseDirMode::None => FilesConfigPatch {
            base_dir: Some(Some(None)),
            ..Default::default()
        },
        BaseDirMode::Zotero => FilesConfigPatch {
            base_dir: Some(None),
            ..Default::default()
        },
    };
    let cfg = update_config(db_file, &patch)?;
    let z_base = zotero_base_pref(profiles_dir);
    Ok(base_dir_info(&cfg, z_base.as_deref()))
}

// ---------------------------------------------------------------- cleanup.ts

pub fn prune_empty_dirs_with(
    dir: &str,
    root: &str,
    fs: &dyn FsBackend,
    remove_dir: &dyn Fn(&str) -> CoreResult<()>,
) -> Vec<String> {
    let mut removed = Vec::new();
    let mut cur = dir.to_owned();
    while relative_under(&cur, root).is_some() {
        if fs.exists(&cur) {
            let Ok(names) = fs.read_dir(&cur) else {
                break;
            };
            if names
                .iter()
                .any(|n| !JUNK_FILES.contains(&n.to_ascii_lowercase().as_str()))
            {
                break;
            }
            for n in &names {
                let _ = fs.remove_file(&join_rel(&cur, n));
            }
            if remove_dir(&cur).is_err() {
                break;
            }
            removed.push(cur.clone());
        }
        let parent = path_dirname(&cur);
        if parent.is_empty() || parent == cur {
            break;
        }
        cur = parent;
    }
    removed
}

#[cfg(not(target_arch = "wasm32"))]
pub fn prune_empty_dirs(dir: &str, root: &str) -> Vec<String> {
    let fs = NativeFs;
    prune_empty_dirs_with(dir, root, &fs, &|d| {
        std::fs::remove_dir(d).map_err(|e| CoreError::Io(e.to_string()))
    })
}

pub fn managed_linked_files(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    keys: &[String],
) -> CoreResult<Option<Vec<String>>> {
    let Some(s) = cfg.storage.as_ref() else {
        return Ok(None);
    };
    let Some(dir) = s.dir.as_deref().filter(|d| !d.is_empty()) else {
        return Ok(None);
    };
    if !s.delete_files.unwrap_or(false) || keys.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for chunk in keys.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT path FROM attachments WHERE link_mode = 'linked_file' AND path IS NOT NULL AND item_key IN ({placeholders})"
        );
        let params: Vec<SqlValue> = chunk.iter().map(|k| SqlValue::Text(k.clone())).collect();
        for r in db.query_rows(&sql, &params)? {
            if let Some(p) = resolve_stored_path(cfg, zotero_base, r.get_str("path"))
                && relative_under(&p, dir).is_some()
            {
                out.push(p);
            }
        }
    }
    Ok(Some(out))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupResult {
    pub removed: usize,
    pub kept: usize,
}

pub fn delete_managed_files_with(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    files: &[String],
    fs: &dyn FsBackend,
    is_file: &dyn Fn(&str) -> bool,
    remove_dir: &dyn Fn(&str) -> CoreResult<()>,
) -> CoreResult<CleanupResult> {
    let Some(s_dir) = cfg
        .storage
        .as_ref()
        .and_then(|s| s.dir.as_deref())
        .filter(|d| !d.is_empty())
    else {
        return Ok(CleanupResult {
            removed: 0,
            kept: files.len(),
        });
    };
    let mut still_used = HashSet::new();
    for r in db.query_rows("SELECT path FROM attachments WHERE path IS NOT NULL", &[])? {
        if let Some(p) = resolve_stored_path(cfg, zotero_base, r.get_str("path")) {
            still_used.insert(path_cmp_key(&p));
        }
    }

    let mut removed = 0usize;
    let mut kept = 0usize;
    let mut dirs = BTreeSet::new();
    let unique: BTreeSet<&String> = files.iter().collect();
    for f in unique {
        let norm = path_cmp_key(f);
        if still_used.contains(&norm) || !fs.exists(f) || !is_file(f) {
            kept += 1;
            continue;
        }
        if fs.remove_file(f).is_ok() {
            removed += 1;
            dirs.insert(path_dirname(f));
        } else {
            kept += 1;
        }
    }

    let prune = cfg
        .storage
        .as_ref()
        .and_then(|s| s.prune_empty_dirs)
        .unwrap_or(true);
    if prune {
        for d in dirs {
            prune_empty_dirs_with(&d, s_dir, fs, remove_dir);
        }
    }
    Ok(CleanupResult { removed, kept })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn delete_managed_files(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    files: &[String],
) -> CoreResult<CleanupResult> {
    let cfg = read_config(db_file);
    let z_base = zotero_base_pref(profiles_dir);
    let fs = NativeFs;
    delete_managed_files_with(
        db,
        &cfg,
        z_base.as_deref(),
        files,
        &fs,
        &|p| Path::new(p).is_file(),
        &|d| std::fs::remove_dir(d).map_err(|e| CoreError::Io(e.to_string())),
    )
}

// ---------------------------------------------------------------- zotero-locate.ts & env.ts

/// Parse one `user_pref("name", value)` line from a Zotero `prefs.js` string.
pub fn parse_pref(prefs_text: &str, name: &str) -> Option<Value> {
    let needle = format!("user_pref(\"{name}\",");
    let mut pos = 0;
    while let Some(rel) = prefs_text[pos..].find(&needle) {
        let start = pos + rel + needle.len();
        let rest = prefs_text[start..].trim_start();
        if rest.starts_with('"') {
            // Scan JSON string literal respecting `\` escapes
            let bytes = rest.as_bytes();
            let mut i = 1;
            let mut esc = false;
            while i < bytes.len() {
                let b = bytes[i];
                if esc {
                    esc = false;
                } else if b == b'\\' {
                    esc = true;
                } else if b == b'"' {
                    let end = i + 1;
                    if rest[end..].trim_start().starts_with(')')
                        && let Ok(v) = serde_json::from_str::<Value>(&rest[..end])
                    {
                        return Some(v);
                    }
                    break;
                }
                i += 1;
            }
        } else if let Some(close) = rest.find(')') {
            let token = rest[..close].trim();
            if token == "true" || token == "false" || is_signed_int(token) {
                if let Ok(v) = serde_json::from_str::<Value>(token) {
                    return Some(v);
                }
            }
        }
        pos = start;
    }
    None
}

fn is_signed_int(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let digits = if b[0] == b'-' { &b[1..] } else { b };
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroProfileInfo {
    pub name: String,
    pub dir: String,
    pub prefs_path: String,
    pub data_dir: Option<String>,
    pub use_data_dir: Option<bool>,
    pub base_attachment_path: Option<String>,
    pub save_relative_attachment_path: Option<bool>,
}

pub fn list_zotero_profiles_with(profiles_dir: &str, fs: &dyn FsBackend) -> Vec<ZoteroProfileInfo> {
    if !fs.exists(profiles_dir) {
        return Vec::new();
    }
    let Ok(names) = fs.read_dir(profiles_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in names {
        let dir = join_path(profiles_dir, &[&name]);
        let prefs_path = join_path(&dir, &["prefs.js"]);
        if !fs.exists(&prefs_path) {
            continue;
        }
        let Ok(text) = fs.read_to_string(&prefs_path) else {
            continue;
        };
        let str_pref = |n: &str| -> Option<String> {
            parse_pref(&text, n)
                .and_then(|v| v.as_str().map(str::to_owned))
                .filter(|s| !s.is_empty())
        };
        let bool_pref = |n: &str| -> Option<bool> {
            parse_pref(&text, n).and_then(|v| v.as_bool())
        };
        out.push(ZoteroProfileInfo {
            name,
            dir,
            prefs_path,
            data_dir: str_pref("extensions.zotero.dataDir"),
            use_data_dir: bool_pref("extensions.zotero.useDataDir"),
            base_attachment_path: str_pref("extensions.zotero.baseAttachmentPath"),
            save_relative_attachment_path: bool_pref("extensions.zotero.saveRelativeAttachmentPath"),
        });
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub fn list_zotero_profiles(profiles_dir: Option<&str>) -> Vec<ZoteroProfileInfo> {
    let dir = profiles_dir
        .map(str::to_owned)
        .unwrap_or_else(|| zotero_profiles_dir(&DirInput::default()));
    list_zotero_profiles_with(&dir, &NativeFs)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn find_base_attachment_path(profiles_dir: Option<&str>) -> Option<String> {
    list_zotero_profiles(profiles_dir)
        .into_iter()
        .find_map(|p| p.base_attachment_path)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn zotero_base_pref(profiles_dir: Option<&str>) -> Option<String> {
    find_base_attachment_path(profiles_dir)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataDirInfo {
    pub dir: String,
    pub exists: bool,
    pub database_path: String,
    pub has_database: bool,
    pub size_bytes: Option<u64>,
    pub item_count: Option<i64>,
    pub collection_count: Option<i64>,
    pub attachment_count: Option<i64>,
    pub last_modified: Option<String>,
    pub has_storage_folder: bool,
    pub readable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

const NOT_REGULAR_TYPES: &str = "('attachment','note','annotation')";

pub fn inspect_zotero_sql_counts(
    zdb: &dyn SqlBackend,
    info: &mut DataDirInfo,
) -> CoreResult<()> {
    let _ = zdb.execute_batch("PRAGMA busy_timeout = 400");
    let one = |sql: &str| -> CoreResult<i64> {
        Ok(zdb
            .query_rows(sql, &[])?
            .first()
            .and_then(|r| r.get_i64("n"))
            .unwrap_or(0))
    };
    info.item_count = Some(one(&format!(
        "SELECT count(*) AS n FROM items WHERE itemID NOT IN (SELECT itemID FROM deletedItems)
         AND itemTypeID NOT IN (SELECT itemTypeID FROM itemTypes WHERE typeName IN {NOT_REGULAR_TYPES})"
    ))?);
    info.attachment_count = Some(one(
        "SELECT count(*) AS n FROM itemAttachments WHERE itemID NOT IN (SELECT itemID FROM deletedItems)",
    )?);
    info.collection_count = Some(one(
        "SELECT count(*) AS n FROM collections WHERE collectionID NOT IN (SELECT collectionID FROM deletedCollections)",
    )?);
    if let Some(lm) = zdb
        .query_rows("SELECT max(clientDateModified) AS m FROM items", &[])?
        .first()
        .and_then(|r| r.get_str("m"))
        .filter(|s| !s.is_empty())
    {
        info.last_modified = Some(format!("{}Z", lm.replace(' ', "T")));
    }
    info.readable = true;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn inspect_data_dir(dir: &str) -> DataDirInfo {
    let d = resolve_path_native(dir);
    let database_path = join_path(&d, &["zotero.sqlite"]);
    let mut info = DataDirInfo {
        dir: d.clone(),
        exists: Path::new(&d).exists(),
        database_path: database_path.clone(),
        has_database: Path::new(&database_path).exists(),
        size_bytes: None,
        item_count: None,
        collection_count: None,
        attachment_count: None,
        last_modified: None,
        has_storage_folder: Path::new(&join_path(&d, &["storage"])).exists(),
        readable: false,
        error: None,
    };
    if !info.has_database {
        return info;
    }
    if let Ok(st) = std::fs::metadata(&database_path) {
        info.size_bytes = Some(st.len());
        if let Ok(mt) = st.modified()
            && let Ok(dur) = mt.duration_since(std::time::UNIX_EPOCH)
        {
            info.last_modified = Some(ms_to_iso_utc(dur.as_millis() as i64));
            let wal = format!("{database_path}-wal");
            if let Ok(wst) = std::fs::metadata(&wal)
                && let Ok(wmt) = wst.modified()
                && wmt > mt
                && let Ok(wdur) = wmt.duration_since(std::time::UNIX_EPOCH)
            {
                info.last_modified = Some(ms_to_iso_utc(wdur.as_millis() as i64));
            }
        }
    }
    match crate::db::rusqlite_backend::RusqliteBackend::open_readonly(&database_path) {
        Ok(zdb) => {
            if let Err(e) = inspect_zotero_sql_counts(&zdb, &mut info) {
                let msg = e.to_string();
                let lower = msg.to_ascii_lowercase();
                info.error = Some(if lower.contains("lock") || lower.contains("busy") {
                    "Zotero has the database locked. Close Zotero to read it.".to_owned()
                } else {
                    format!("Could not read the database: {msg}")
                });
            }
        }
        Err(e) => {
            let msg = e.to_string();
            let lower = msg.to_ascii_lowercase();
            info.error = Some(if lower.contains("lock") || lower.contains("busy") {
                "Zotero has the database locked. Close Zotero to read it.".to_owned()
            } else {
                format!("Could not read the database: {msg}")
            });
        }
    }
    info
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZoteroCandidateSource {
    Profile,
    Default,
    Environment,
    Documents,
    Configured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroCandidate {
    #[serde(flatten)]
    pub info: DataDirInfo,
    pub source: ZoteroCandidateSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocateResult {
    pub running: bool,
    pub profiles_dir: String,
    pub profiles: Vec<ZoteroProfileInfo>,
    pub base_attachment_path: Option<String>,
    pub candidates: Vec<ZoteroCandidate>,
    pub recommended: Option<String>,
    pub installed_exe: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LocateOptions {
    pub profiles_dir: Option<String>,
    pub home: Option<String>,
    pub configured: Option<String>,
    pub env: Option<BTreeMap<String, String>>,
    pub exe_candidates: Option<Vec<String>>,
}

pub fn locate_zotero_with(
    opts: &LocateOptions,
    running: bool,
    fs: &dyn FsBackend,
    inspect: &dyn Fn(&str) -> DataDirInfo,
    resolve: &dyn Fn(&str) -> String,
) -> LocateResult {
    let dir_input = DirInput {
        home: opts.home.clone(),
        env: opts.env.clone(),
        ..Default::default()
    };
    let profiles_dir = opts
        .profiles_dir
        .clone()
        .unwrap_or_else(|| zotero_profiles_dir(&dir_input));
    let home = opts.home.clone().unwrap_or_else(|| {
        zn_base::util::platform_dirs::home_dir(&dir_input)
    });
    let profiles = list_zotero_profiles_with(&profiles_dir, fs);

    let key_of = |p: &str| path_cmp_key(&resolve(p));
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut add = |dir: Option<&str>, source: ZoteroCandidateSource, profile: Option<&str>| {
        let Some(d) = dir.filter(|s| !s.is_empty()) else {
            return;
        };
        let k = key_of(d);
        if !seen.insert(k) {
            return;
        }
        let info = inspect(d);
        if !info.has_database
            && matches!(
                source,
                ZoteroCandidateSource::Default
                    | ZoteroCandidateSource::Documents
                    | ZoteroCandidateSource::Environment
            )
        {
            return;
        }
        candidates.push(ZoteroCandidate {
            info,
            source,
            profile: profile.map(str::to_owned),
        });
    };

    add(opts.configured.as_deref(), ZoteroCandidateSource::Configured, None);
    for p in &profiles {
        if p.use_data_dir != Some(false) {
            add(p.data_dir.as_deref(), ZoteroCandidateSource::Profile, Some(&p.name));
        }
    }
    let env_zotero_dir = opts.env.as_ref().and_then(|e| e.get("ZOTERO_DATA_DIR").cloned()).or_else(|| {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::env::var("ZOTERO_DATA_DIR").ok()
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    });
    add(env_zotero_dir.as_deref(), ZoteroCandidateSource::Environment, None);
    add(Some(&join_path(&home, &["Zotero"])), ZoteroCandidateSource::Default, None);
    add(
        Some(&join_path(&home, &["Documents", "Zotero"])),
        ZoteroCandidateSource::Documents,
        None,
    );
    add(
        Some(&join_path(&home, &["OneDrive", "Documents", "Zotero"])),
        ZoteroCandidateSource::Documents,
        None,
    );

    let profile_dirs: Vec<String> = profiles
        .iter()
        .filter(|p| p.use_data_dir != Some(false))
        .filter_map(|p| p.data_dir.as_deref())
        .map(key_of)
        .collect();

    let recommended = candidates
        .iter()
        .find(|c| c.info.has_database && profile_dirs.contains(&key_of(&c.info.dir)))
        .or_else(|| {
            candidates
                .iter()
                .find(|c| c.info.has_database && c.source == ZoteroCandidateSource::Default)
        })
        .or_else(|| candidates.iter().find(|c| c.info.has_database))
        .map(|c| c.info.dir.clone());

    let exes = opts.exe_candidates.clone().unwrap_or_else(|| {
        let env_get = |k: &str| -> Option<String> {
            if let Some(m) = &opts.env {
                m.get(k).cloned()
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    std::env::var(k).ok()
                }
                #[cfg(target_arch = "wasm32")]
                {
                    None
                }
            }
        };
        vec![
            join_path(
                &env_get("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".to_owned()),
                &["Zotero", "zotero.exe"],
            ),
            join_path(
                &env_get("ProgramFiles(x86)").unwrap_or_else(|| "C:\\Program Files (x86)".to_owned()),
                &["Zotero", "zotero.exe"],
            ),
            join_path(
                &env_get("LOCALAPPDATA").unwrap_or_else(|| join_path(&home, &["AppData", "Local"])),
                &["Zotero", "zotero.exe"],
            ),
        ]
    });

    let base_attachment_path = profiles
        .iter()
        .find_map(|p| p.base_attachment_path.clone());
    let installed_exe = exes.into_iter().find(|e| fs.exists(e));

    LocateResult {
        running,
        profiles_dir,
        profiles,
        base_attachment_path,
        candidates,
        recommended,
        installed_exe,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn locate_zotero(opts: &LocateOptions, running: bool) -> LocateResult {
    locate_zotero_with(
        opts,
        running,
        &NativeFs,
        &inspect_data_dir,
        &resolve_path_native,
    )
}

// ---------------------------------------------------------------- storage.ts

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageView {
    pub dir: Option<String>,
    pub subfolder: String,
    pub linked: bool,
    pub own_dir: Option<String>,
    pub pattern_help: String,
    pub auto: bool,
    pub behavior: String,
    pub allowed_ext: Vec<String>,
    pub rename: bool,
    /// Template for file names, never empty.
    pub file_pattern: String,
    /// Folder pattern for the agent files of a paper.
    pub agent_folder: String,
    pub rename_title: bool,
    pub add_tag: bool,
    pub tag: String,
    pub strip_diacritics: bool,
    pub undefined_str: String,
    pub delete_files: bool,
    pub prune_empty_dirs: bool,
    pub attach_dir: Option<String>,
    pub attach_confirm: bool,
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoragePatch {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub dir: Option<Option<String>>,
    #[serde(default)]
    pub subfolder: Option<String>,
    #[serde(default)]
    pub linked: Option<bool>,
    #[serde(default)]
    pub auto: Option<bool>,
    #[serde(default)]
    pub behavior: Option<String>,
    #[serde(default)]
    pub allowed_ext: Option<Vec<String>>,
    #[serde(default)]
    pub rename: Option<bool>,
    #[serde(default)]
    pub file_pattern: Option<String>,
    #[serde(default)]
    pub agent_folder: Option<String>,
    #[serde(default)]
    pub rename_title: Option<bool>,
    #[serde(default)]
    pub add_tag: Option<bool>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub strip_diacritics: Option<bool>,
    #[serde(default)]
    pub undefined_str: Option<String>,
    #[serde(default)]
    pub delete_files: Option<bool>,
    #[serde(default)]
    pub prune_empty_dirs: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub attach_dir: Option<Option<String>>,
    #[serde(default)]
    pub attach_confirm: Option<bool>,
}

pub fn suggested_folders_with_env(env: Option<&BTreeMap<String, String>>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for k in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        let val = if let Some(m) = env {
            m.get(k).cloned()
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                std::env::var(k).ok()
            }
            #[cfg(target_arch = "wasm32")]
            {
                None
            }
        };
        if let Some(v) = val.filter(|s| !s.is_empty()) {
            let p = join_path(&v, &["Zotero Library"]);
            if seen.insert(p.clone()) {
                out.push(p);
            }
        }
    }
    out
}

pub fn storage_view_with(
    cfg: &FilesConfig,
    db_file: Option<&str>,
    env: Option<&BTreeMap<String, String>>,
) -> StorageView {
    let s = cfg.storage.as_ref().cloned().unwrap_or_default();
    StorageView {
        dir: s.dir.filter(|d| !d.is_empty()),
        subfolder: s.subfolder.unwrap_or_default(),
        linked: s.linked.unwrap_or(true),
        own_dir: own_storage_dir(db_file),
        pattern_help: PATTERN_HELP.to_owned(),
        auto: s.auto.unwrap_or(true),
        behavior: if s.behavior.as_deref() == Some("copy") {
            "copy".to_owned()
        } else {
            "move".to_owned()
        },
        allowed_ext: s.allowed_ext.unwrap_or_default(),
        rename: s.rename.unwrap_or(false),
        file_pattern: s
            .file_pattern
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| DEFAULT_FILE_NAME.to_owned()),
        agent_folder: s
            .agent_folder
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| DEFAULT_AGENT_FOLDER.to_owned()),
        rename_title: s.rename_title.unwrap_or(true),
        add_tag: s.add_tag.unwrap_or(false),
        tag: s
            .tag
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "zotmoov".to_owned()),
        strip_diacritics: s.strip_diacritics.unwrap_or(false),
        undefined_str: s
            .undefined_str
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "undefined".to_owned()),
        delete_files: s.delete_files.unwrap_or(false),
        prune_empty_dirs: s.prune_empty_dirs.unwrap_or(true),
        attach_dir: s.attach_dir.filter(|d| !d.is_empty()),
        attach_confirm: s.attach_confirm.unwrap_or(false),
        suggestions: suggested_folders_with_env(env),
    }
}

pub fn storage_view(
    cfg: &FilesConfig,
    db_file: Option<&str>,
    _profiles_dir: Option<&str>,
) -> StorageView {
    storage_view_with(cfg, db_file, None)
}

/// Lower-case extensions without dots; anything that is not a plain extension is rejected.
pub fn normalize_extensions(list: &[String]) -> CoreResult<Vec<String>> {
    let mut out = Vec::new();
    for raw in list {
        let t = raw.trim();
        let e = t
            .strip_prefix("*.")
            .or_else(|| t.strip_prefix('.'))
            .unwrap_or(t)
            .to_ascii_lowercase();
        if e.is_empty() {
            continue;
        }
        if e.len() > 12 || !e.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(CoreError::InvalidInput(format!(
                "\"{raw}\" is not a file extension"
            )));
        }
        if !out.contains(&e) {
            out.push(e);
        }
    }
    Ok(out)
}

pub fn apply_storage_patch(
    cur: &StorageConfig,
    patch: &StoragePatch,
    resolve: &dyn Fn(&str) -> String,
    is_existing_non_dir: &dyn Fn(&str) -> bool,
) -> CoreResult<StorageConfig> {
    let mut next = cur.clone();
    if let Some(dir_opt) = &patch.dir {
        match dir_opt {
            None => next.dir = None,
            Some(s) if s.is_empty() => next.dir = None,
            Some(s) => {
                let d = resolve(s);
                if is_existing_non_dir(&d) {
                    return Err(CoreError::InvalidInput(
                        "that path is a file, not a folder".to_owned(),
                    ));
                }
                next.dir = Some(d);
            }
        }
    }
    if let Some(sub) = &patch.subfolder {
        if let Some(bad) = validate_pattern(sub) {
            return Err(CoreError::InvalidInput(bad));
        }
        next.subfolder = Some(sub.trim().to_owned());
    }
    if let Some(v) = patch.linked {
        next.linked = Some(v);
    }
    if let Some(v) = patch.auto {
        next.auto = Some(v);
    }
    if let Some(b) = &patch.behavior {
        if b != "move" && b != "copy" {
            return Err(CoreError::InvalidInput(
                "behavior must be move or copy".to_owned(),
            ));
        }
        next.behavior = Some(b.clone());
    }
    if let Some(exts) = &patch.allowed_ext {
        next.allowed_ext = Some(normalize_extensions(exts)?);
    }
    if let Some(v) = patch.rename {
        next.rename = Some(v);
    }
    if let Some(p) = &patch.file_pattern {
        if let Some(bad) = validate_pattern(p) {
            return Err(CoreError::InvalidInput(bad));
        }
        next.file_pattern = Some(p.trim().to_owned());
    }
    if let Some(p) = &patch.agent_folder {
        if let Some(bad) = validate_pattern(p) {
            return Err(CoreError::InvalidInput(bad));
        }
        next.agent_folder = Some(p.trim().to_owned());
    }
    if let Some(v) = patch.rename_title {
        next.rename_title = Some(v);
    }
    if let Some(v) = patch.add_tag {
        next.add_tag = Some(v);
    }
    if let Some(t) = &patch.tag {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "the tag cannot be empty".to_owned(),
            ));
        }
        next.tag = Some(trimmed.to_owned());
    }
    if let Some(v) = patch.strip_diacritics {
        next.strip_diacritics = Some(v);
    }
    if let Some(u) = &patch.undefined_str {
        let cleaned = clean_segment(u, 80);
        if cleaned.is_empty() {
            return Err(CoreError::InvalidInput(
                "the text for an undefined value cannot be empty".to_owned(),
            ));
        }
        next.undefined_str = Some(cleaned);
    }
    if let Some(v) = patch.delete_files {
        next.delete_files = Some(v);
    }
    if let Some(v) = patch.prune_empty_dirs {
        next.prune_empty_dirs = Some(v);
    }
    if let Some(attach_opt) = &patch.attach_dir {
        match attach_opt {
            None => next.attach_dir = None,
            Some(s) if s.is_empty() => next.attach_dir = None,
            Some(s) => {
                let d = resolve(s);
                if is_existing_non_dir(&d) {
                    return Err(CoreError::InvalidInput(
                        "the folder to attach files from is a file, not a folder".to_owned(),
                    ));
                }
                next.attach_dir = Some(d);
            }
        }
    }
    if let Some(v) = patch.attach_confirm {
        next.attach_confirm = Some(v);
    }
    Ok(next)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn set_storage(db_file: Option<&str>, patch: &StoragePatch) -> CoreResult<StorageView> {
    let cur_cfg = read_config(db_file);
    let cur = cur_cfg.storage.unwrap_or_default();
    let next = apply_storage_patch(
        &cur,
        patch,
        &resolve_path_native,
        &|p| Path::new(p).exists() && !Path::new(p).is_dir(),
    )?;
    let updated = update_config(
        db_file,
        &FilesConfigPatch {
            storage: Some(Some(next)),
            ..Default::default()
        },
    )?;
    Ok(storage_view(&updated, db_file, None))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn apply_zotmoov_preset(db_file: Option<&str>, dir: &str) -> CoreResult<StorageView> {
    set_storage(
        db_file,
        &StoragePatch {
            dir: Some(Some(dir.to_owned())),
            subfolder: Some(String::new()),
            linked: Some(true),
            auto: Some(true),
            behavior: Some("move".to_owned()),
            allowed_ext: Some(ZOTMOOV_EXTENSIONS.iter().map(|s| (*s).to_owned()).collect()),
            rename: Some(true),
            rename_title: Some(true),
            add_tag: Some(true),
            tag: Some("zotmoov".to_owned()),
            delete_files: Some(false),
            prune_empty_dirs: Some(true),
            ..Default::default()
        },
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyTarget {
    pub dir: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageTarget {
    pub mode: String,
    pub dir: String,
    pub path: String,
    pub custom: bool,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_to: Option<CopyTarget>,
}

#[derive(Debug, Clone, Default)]
pub struct TargetRequest {
    pub key: String,
    pub name: String,
    pub parent_key: Option<String>,
    pub collection_key: Option<String>,
    pub force: bool,
    pub keep_name: bool,
}

pub fn unique_name_with(
    dir: &str,
    name: &str,
    taken: Option<&HashSet<String>>,
    exists: &dyn Fn(&str) -> bool,
) -> String {
    let ext = path_extname(name);
    let stem = &name[..name.len() - ext.len()];
    let mut n = name.to_owned();
    for i in 2..1000 {
        let candidate = join_path(dir, &[&n]);
        let used = exists(&candidate)
            || taken.is_some_and(|t| t.contains(&path_cmp_key(&candidate)));
        if !used {
            break;
        }
        n = format!("{stem} ({i}){ext}");
    }
    n
}

#[cfg(not(target_arch = "wasm32"))]
pub fn unique_name(dir: &str, name: &str, taken: Option<&HashSet<String>>) -> String {
    unique_name_with(dir, name, taken, &|p| Path::new(p).exists())
}

pub fn ext_allowed(name: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let ext = path_extname(name);
    let bare = ext.strip_prefix('.').unwrap_or(ext).to_ascii_lowercase();
    allowed.iter().any(|a| a == &bare)
}

pub fn fit_name(dir: &str, name: &str) -> String {
    let room = 250isize - (dir.chars().count() as isize) - 1;
    let name_len = name.chars().count() as isize;
    if name_len <= room || room < 24 {
        return name.to_owned();
    }
    let ext = path_extname(name);
    let ext_len = ext.chars().count() as isize;
    let keep = (room - ext_len).max(8) as usize;
    let head: String = name.chars().take(keep).collect();
    format!("{}{ext}", head.trim())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedName {
    pub name: String,
    pub renamed: bool,
}

pub fn planned_name(
    db: &dyn SqlBackend,
    s: &StorageView,
    name: &str,
    parent_key: Option<&str>,
) -> CoreResult<PlannedName> {
    let mut out = name.to_owned();
    let mut renamed = false;
    if s.rename
        && let Some(paper) = parent_key.filter(|k| !k.is_empty())
        && let Some(base) = name_from_paper(db, s, Some(paper))?
    {
        out = format!("{base}{}", path_extname(name));
        renamed = true;
    }
    if s.strip_diacritics {
        out = strip_accents(&out);
    }
    Ok(PlannedName { name: out, renamed })
}

pub fn storage_target_for_with(
    db: &dyn SqlBackend,
    s: &StorageView,
    own_dir: Option<&str>,
    req: &TargetRequest,
    exists: &dyn Fn(&str) -> bool,
) -> CoreResult<StorageTarget> {
    let seg = clean_segment(&req.name, 150);
    let name = if seg.is_empty() {
        "file".to_owned()
    } else {
        seg
    };
    let own = || -> StorageTarget {
        let base = own_dir.map(str::to_owned).unwrap_or_else(|| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                join_path(
                    &std::env::temp_dir().to_string_lossy(),
                    &["zotero-next-storage"],
                )
            }
            #[cfg(target_arch = "wasm32")]
            {
                "zotero-next-storage".to_owned()
            }
        });
        let dir = join_path(&base, &[&req.key]);
        let path = join_path(&dir, &[&name]);
        StorageTarget {
            mode: "imported_file".to_owned(),
            dir,
            path,
            custom: false,
            name: name.clone(),
            title: None,
            tag: None,
            copy_to: None,
        }
    };

    let Some(s_dir) = s.dir.as_deref().filter(|d| !d.is_empty()) else {
        return Ok(own());
    };
    if (!s.auto && !req.force) || !ext_allowed(&name, &s.allowed_ext) {
        return Ok(own());
    }

    let paper = req.parent_key.as_deref().unwrap_or_default();
    let meta = meta_for_names(db, paper, req.collection_key.as_deref(), &s.subfolder)?;
    let sub_segs = expand_pattern(
        &s.subfolder,
        &meta,
        &PatternOptions {
            undefined_str: Some(s.undefined_str.clone()),
            strip_diacritics: s.strip_diacritics,
        },
    );
    let mut dir_pb = PathBuf::from(s_dir);
    for seg in &sub_segs {
        dir_pb.push(seg);
    }
    let dir = dir_pb.to_string_lossy().into_owned();
    if normalize_slash_resolved(&dir, None) != normalize_slash_resolved(s_dir, None)
        && !is_inside(&dir, s_dir)
    {
        return Err(CoreError::InvalidInput(
            "the subfolder pattern leaves the storage folder".to_owned(),
        ));
    }

    let planned = if req.keep_name {
        PlannedName {
            name: if s.strip_diacritics {
                strip_accents(&name)
            } else {
                name.clone()
            },
            renamed: false,
        }
    } else {
        planned_name(db, s, &name, req.parent_key.as_deref())?
    };

    let file_name = unique_name_with(&dir, &fit_name(&dir, &planned.name), None, exists);
    let dest_path = join_path(&dir, &[&file_name]);
    if s.behavior == "copy" {
        let mut t = own();
        t.copy_to = Some(CopyTarget {
            dir,
            path: dest_path,
        });
        return Ok(t);
    }
    Ok(StorageTarget {
        mode: if s.linked {
            "linked_file".to_owned()
        } else {
            "imported_file".to_owned()
        },
        dir,
        path: dest_path,
        custom: true,
        name: file_name.clone(),
        title: if planned.renamed && s.rename_title {
            Some(file_name)
        } else {
            None
        },
        tag: if s.add_tag { Some(s.tag.clone()) } else { None },
        copy_to: None,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn storage_target_for(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    req: &TargetRequest,
) -> CoreResult<StorageTarget> {
    let cfg = read_config(db_file);
    let s = storage_view(&cfg, db_file, None);
    let own = own_storage_dir(db_file);
    storage_target_for_with(db, &s, own.as_deref(), req, &|p| Path::new(p).exists())
}

// ---------------------------------------------------------------- verified copy & probes

pub fn copy_verified_with(fs: &dyn FsBackend, from: &str, to: &str) -> CoreResult<()> {
    if let Some(res) = fs.copy_file_verified(from, to) {
        return res;
    }
    let data = fs.read_bytes(from)?;
    fs.write_bytes(to, &data)?;
    let written = fs.read_bytes(to)?;
    if written.len() != data.len() || sha256_bytes(&written) != sha256_bytes(&data) {
        let _ = fs.remove_file(to);
        return Err(CoreError::Io(
            "the copy did not match the original".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_verified_native(from: &str, to: &str) -> CoreResult<()> {
    let partial = format!("{to}.zn-part");
    let res = (|| -> CoreResult<()> {
        let mut src = std::fs::File::open(from).map_err(|e| CoreError::Io(e.to_string()))?;
        let mut dst = std::fs::File::create(&partial).map_err(|e| CoreError::Io(e.to_string()))?;
        std::io::copy(&mut src, &mut dst).map_err(|e| CoreError::Io(e.to_string()))?;
        dst.sync_all().map_err(|e| CoreError::Io(e.to_string()))?;
        drop(dst);
        drop(src);

        let src_len = std::fs::metadata(from)
            .map_err(|e| CoreError::Io(e.to_string()))?
            .len();
        let dst_len = std::fs::metadata(&partial)
            .map_err(|e| CoreError::Io(e.to_string()))?
            .len();
        if dst_len != src_len || sha256_file(&partial)? != sha256_file(from)? {
            return Err(CoreError::Io(
                "the copy did not match the original".to_owned(),
            ));
        }
        std::fs::rename(&partial, to).map_err(|e| CoreError::Io(e.to_string()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    res
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sha256_file(path: &str) -> CoreResult<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| CoreError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize_hex())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn copy_verified_sync(from: &str, to: &str) -> CoreResult<()> {
    std::fs::copy(from, to).map_err(|e| CoreError::Io(e.to_string()))?;
    let res = (|| -> CoreResult<()> {
        let src_meta = std::fs::metadata(from).map_err(|e| CoreError::Io(e.to_string()))?;
        let dst_meta = std::fs::metadata(to).map_err(|e| CoreError::Io(e.to_string()))?;
        if dst_meta.len() != src_meta.len() || sha256_file(to)? != sha256_file(from)? {
            return Err(CoreError::Io(
                "the copy did not match the original".to_owned(),
            ));
        }
        if let (Ok(atime), Ok(mtime)) = (src_meta.accessed(), src_meta.modified())
            && let Ok(f) = std::fs::File::options().write(true).open(to)
        {
            let times = std::fs::FileTimes::new()
                .set_accessed(atime)
                .set_modified(mtime);
            let _ = f.set_times(times);
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(to);
    }
    res
}

/// What tells one file or folder on disk from another: device and inode on Unix, the
/// resolved path (which has the capitalization on disk) elsewhere.
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = PathBuf;

#[cfg(unix)]
fn file_id(path: &str) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(any(unix, target_arch = "wasm32")))]
fn file_id(path: &str) -> Option<FileId> {
    std::fs::canonicalize(path).ok()
}

/// The browser has no linked folders: comparing the paths is all there is to do.
#[cfg(target_arch = "wasm32")]
fn file_id(_path: &str) -> Option<FileId> {
    None
}

/// Whether two paths lead to the same file or folder on disk, for example through a
/// linked folder or another capitalization. False when either one cannot be read.
pub fn same_on_disk(a: &str, b: &str) -> bool {
    file_id(a).is_some_and(|a| file_id(b) == Some(a))
}

/// Whether `from` and `to` name the very same directory entry (such as a capitalization-only
/// rename on a case-insensitive filesystem), as opposed to a symlink, hardlink, or separate file.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_same_dir_entry(from: &str, to: &str) -> bool {
    let Ok(from_meta) = std::fs::symlink_metadata(from) else {
        return false;
    };
    let Ok(to_meta) = std::fs::symlink_metadata(to) else {
        return false;
    };
    let (from_name, to_name) = (path_basename(from), path_basename(to));
    if from_name == to_name {
        return same_on_disk(&path_dirname(from), &path_dirname(to));
    }
    if from_name.to_lowercase() != to_name.to_lowercase() {
        return false;
    }
    if from_meta.file_type().is_symlink() != to_meta.file_type().is_symlink() {
        return false;
    }
    if !same_on_disk(&path_dirname(from), &path_dirname(to)) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (from_meta.dev(), from_meta.ino()) != (to_meta.dev(), to_meta.ino()) {
            return false;
        }
    }
    #[cfg(not(unix))]
    {
        if !same_on_disk(from, to) {
            return false;
        }
    }
    // On a case-sensitive directory, two hardlinks or symlinks can share both inode and folded
    // name. A separate directory entry has `to_name` literally present in `read_dir`.
    let Ok(entries) = std::fs::read_dir(path_dirname(from)) else {
        return false;
    };
    !entries
        .filter_map(Result::ok)
        .any(|e| e.file_name().as_os_str() == std::ffi::OsStr::new(to_name))
}

#[derive(PartialEq, Eq, Hash)]
enum FileRef {
    OnDisk(FileId),
    /// A file that cannot be read is told apart by its path.
    ByPath(String),
}

fn file_ref(path: &str) -> FileRef {
    file_id(path).map_or_else(|| FileRef::ByPath(path_cmp_key(path)), FileRef::OnDisk)
}

/// Which attachments reach the same file. The disk is asked only about attachments whose
/// file has the same name (ignoring capitalization) as one being moved, each name once.
/// A link to a file under a different name is therefore not seen.
#[derive(Default)]
pub(crate) struct FileUses(HashMap<String, SameName>);

#[derive(Default)]
struct SameName {
    paths: Vec<String>,
    counts: OnceCell<HashMap<FileRef, usize>>,
}

impl FileUses {
    /// Records one attachment's file. Add them all before asking.
    pub(crate) fn add(&mut self, path: &str) {
        let name = path_basename(path).to_lowercase();
        self.0.entry(name).or_default().paths.push(path.to_owned());
    }

    /// True when more than one attachment reaches the file at `path`.
    pub(crate) fn is_shared(&self, path: &str) -> bool {
        let Some(same_name) = self.0.get(&path_basename(path).to_lowercase()) else {
            return false;
        };
        if same_name.paths.len() < 2 {
            return false;
        }
        let counts = same_name.counts.get_or_init(|| {
            let mut counts = HashMap::new();
            for p in &same_name.paths {
                *counts.entry(file_ref(p)).or_insert(0) += 1;
            }
            counts
        });
        counts.get(&file_ref(path)).is_some_and(|n| *n > 1)
    }
}

/// For a `to` that already holds the same bytes as `from`. `None`, with nothing changed,
/// when `to` is a file of its own. Otherwise removing `from` would remove what `to` names
/// (another capitalization, a linked folder, a link), so the file takes the name `to` in
/// one step, and the value says whether there was anything to rename.
#[cfg(not(target_arch = "wasm32"))]
fn rename_if_same_file(from: &str, to: &str) -> CoreResult<Option<bool>> {
    let is_link = |p: &str| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink());
    let (from_link, to_link) = (is_link(from), is_link(to));
    let (from_name, to_name) = (path_basename(from), path_basename(to));
    let same = if from_link {
        // Removing a link leaves its target: only `to` naming the link itself counts.
        to_link
            && from_name.to_lowercase() == to_name.to_lowercase()
            && same_on_disk(&path_dirname(from), &path_dirname(to))
    } else {
        same_on_disk(from, to)
    };
    if !same {
        return Ok(None);
    }
    // The same name through another folder is already the entry that is wanted.
    let rename = from_name != to_name || (to_link && !from_link);
    if rename {
        std::fs::rename(from, to).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    Ok(Some(rename))
}

/// Renames `from` to `to`, also when both name one file in another capitalization.
/// Fails rather than replace a different file.
#[cfg(not(target_arch = "wasm32"))]
pub fn rename_file(from: &str, to: &str) -> CoreResult<()> {
    if std::fs::symlink_metadata(to).is_err() {
        return std::fs::rename(from, to).map_err(|e| CoreError::Io(e.to_string()));
    }
    match rename_if_same_file(from, to)? {
        Some(_) => Ok(()),
        None => Err(CoreError::Io("target name already exists".to_owned())),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn place_copy(from: &str, to_in: &str) -> CoreResult<(String, bool)> {
    place_copy_inner(from, to_in, false)
}

#[cfg(not(target_arch = "wasm32"))]
fn place_copy_inner(from: &str, to_in: &str, exclusive: bool) -> CoreResult<(String, bool)> {
    let dir = path_dirname(to_in);
    if !dir.is_empty() {
        std::fs::create_dir_all(&dir).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    let mut to = to_in.to_owned();
    if exclusive {
        match std::fs::symlink_metadata(&to) {
            Ok(_) => return Err(CoreError::http(409, "target name already exists")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CoreError::Io(e.to_string())),
        }
    }
    let src_hash = sha256_file(from)?;
    let src_len = std::fs::metadata(from)
        .map_err(|e| CoreError::Io(e.to_string()))?
        .len();
    if !exclusive {
        if Path::new(&to).exists() {
            let dst_len = std::fs::metadata(&to).map(|m| m.len()).unwrap_or(u64::MAX);
            if dst_len != src_len || sha256_file(&to).unwrap_or_default() != src_hash {
                to = join_path(&dir, &[&unique_name(&dir, path_basename(to_in), None)]);
            }
        }
        if Path::new(&to).exists() {
            return Ok((to, false));
        }
    }
    let tmp = format!("{to}.zn-part");
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> CoreResult<()> {
        std::fs::copy(from, &tmp).map_err(|e| CoreError::Io(e.to_string()))?;
        let src_meta = std::fs::metadata(from).map_err(|e| CoreError::Io(e.to_string()))?;
        let tmp_meta = std::fs::metadata(&tmp).map_err(|e| CoreError::Io(e.to_string()))?;
        if tmp_meta.len() != src_meta.len() || sha256_file(&tmp)? != src_hash {
            return Err(CoreError::Io(
                "the copy did not match the original".to_owned(),
            ));
        }
        if let (Ok(atime), Ok(mtime)) = (src_meta.accessed(), src_meta.modified())
            && let Ok(f) = std::fs::File::options().write(true).open(&tmp)
        {
            let times = std::fs::FileTimes::new()
                .set_accessed(atime)
                .set_modified(mtime);
            let _ = f.set_times(times);
        }
        if exclusive {
            match std::fs::hard_link(&tmp, &to) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&tmp);
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    Err(CoreError::http(409, "target name already exists"))
                }
                Err(_) => match std::fs::symlink_metadata(&to) {
                    Ok(_) => Err(CoreError::http(409, "target name already exists")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        std::fs::rename(&tmp, &to).map_err(|e| CoreError::Io(e.to_string()))
                    }
                    Err(e) => Err(CoreError::Io(e.to_string())),
                },
            }
        } else {
            std::fs::rename(&tmp, &to).map_err(|e| CoreError::Io(e.to_string()))
        }
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        res?;
    }
    Ok((to, true))
}

const ATTR_OFFLINE: u32 = 0x1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x40000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x400000;

pub fn is_online_only_attrs(attrs: u32) -> bool {
    (attrs & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS)) != 0
}

/// The browser edition has no local file system, so no file is a cloud placeholder there.
#[cfg(target_arch = "wasm32")]
pub fn is_online_only(_path: &str) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_online_only(path: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => is_online_only_attrs(meta.file_attributes()),
            Err(_) => false,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_file_locked(path: &str) -> bool {
    let probe = format!("{path}.zn-lock");
    match std::fs::rename(path, &probe) {
        Ok(()) => {
            let _ = std::fs::rename(&probe, path);
            false
        }
        Err(e) => {
            e.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(16) | Some(13))
        }
    }
}

// ---------------------------------------------------------------- library guards & tags

pub fn library_of_item(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<i64>> {
    let rows = db.query_rows(
        "SELECT library_id AS id FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("id")))
}

pub fn assert_files_writable(db: &dyn SqlBackend, library_id: i64) -> CoreResult<()> {
    if library_id == USER_LIBRARY {
        return Ok(());
    }
    let rows = db.query_rows(
        "SELECT name, editable, files_editable FROM libraries WHERE id = ?",
        &[SqlValue::Integer(library_id)],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "library not found"));
    };
    let name = row.get_str("name").unwrap_or("library");
    if row.get_i64("editable").unwrap_or(0) == 0 {
        return Err(CoreError::http(
            403,
            format!("\"{name}\" is a read-only library"),
        ));
    }
    if row.get_i64("files_editable").unwrap_or(0) == 0 {
        return Err(CoreError::http(
            403,
            format!("\"{name}\" does not allow file changes"),
        ));
    }
    Ok(())
}

pub fn assert_item_files_writable(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    if let Some(lib) = library_of_item(db, item_key)? {
        assert_files_writable(db, lib)?;
    }
    Ok(())
}

fn sync_data_tags(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let tags_json: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let tag = r.get_str("tag").unwrap_or("").to_owned();
            let ty = r.get_i64("type").unwrap_or(0);
            let mut m = Map::new();
            m.insert("tag".to_owned(), Value::String(tag));
            if ty != 0 {
                m.insert("type".to_owned(), Value::from(ty));
            }
            Value::Object(m)
        })
        .collect();
    let now = now_iso_utc();
    db.execute(
        "UPDATE items SET data = json_set(data, '$.tags', json(?), '$.dateModified', ?), date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(Value::Array(tags_json).to_string()),
            SqlValue::Text(now.clone()),
            SqlValue::Text(now),
            SqlValue::Text(item_key.to_owned()),
        ],
    )?;
    Ok(())
}

pub fn add_tags(db: &dyn SqlBackend, item_key: &str, tags: &[String]) -> CoreResult<()> {
    for raw in tags {
        let t = raw.trim();
        if !t.is_empty() {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                &[
                    SqlValue::Text(item_key.to_owned()),
                    SqlValue::Text(t.to_owned()),
                ],
            )?;
        }
    }
    sync_data_tags(db, item_key)
}

pub fn remove_tags(db: &dyn SqlBackend, item_key: &str, tags: &[String]) -> CoreResult<()> {
    for t in tags {
        db.execute(
            "DELETE FROM item_tags WHERE item_key = ? AND tag = ?",
            &[
                SqlValue::Text(item_key.to_owned()),
                SqlValue::Text(t.clone()),
            ],
        )?;
    }
    sync_data_tags(db, item_key)
}

// ---------------------------------------------------------------- move/relocate planning & execution

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveItem {
    pub key: String,
    pub kind: String,
    pub from_mode: String,
    pub from: String,
    pub to: String,
    pub size: u64,
    pub becomes_linked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub copy_only: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub to_own: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveSkip {
    pub key: String,
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveTarget {
    pub dir: String,
    pub subfolder: String,
    pub linked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveSample {
    pub key: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovePlan {
    pub target: MoveTarget,
    pub items: Vec<MoveItem>,
    pub count: usize,
    pub total_bytes: u64,
    pub skipped: Vec<MoveSkip>,
    pub online_only: usize,
    pub sample: Vec<MoveSample>,
}

#[derive(Debug, Clone, Default)]
pub struct RelocateOptions {
    pub keys: Option<Vec<String>>,
    pub dir: Option<String>,
    pub subfolder: Option<String>,
    pub linked: Option<bool>,
    pub behavior: Option<String>,
    pub collection_key: Option<String>,
    pub to_own: bool,
    pub sample_size: Option<usize>,
}

fn is_snapshot(content_type: Option<&str>) -> bool {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    ct.starts_with("text/html") || ct.starts_with("application/xhtml")
}

pub(crate) fn unique_name_for_plan(
    dir: &str,
    name: &str,
    taken: &HashSet<String>,
    from: &str,
    exists: &dyn Fn(&str) -> bool,
    file_size: &dyn Fn(&str) -> u64,
) -> String {
    let first = join_path(dir, &[name]);
    let first_key = path_cmp_key(&first);
    if !exists(&first) && !taken.contains(&first_key) {
        return name.to_owned();
    }
    if exists(&first) && !taken.contains(&first_key) && file_size(&first) == file_size(from) {
        return name.to_owned();
    }
    unique_name_with(dir, name, Some(taken), exists)
}

fn same_bytes(a: &str, b: &str) -> bool {
    std::fs::read(a).is_ok_and(|a| std::fs::read(b).is_ok_and(|b| a == b))
}

/// Chooses the folder for each agent file, so that the files of two papers never share one.
#[derive(Default)]
struct AgentFolders<'a> {
    /// The agent files of each paper: where they are, and whether this plan places them.
    files: HashMap<&'a str, Vec<(&'a str, bool)>>,
    /// The paper that got a folder in this plan.
    given: HashMap<String, &'a str>,
}

impl<'a> AgentFolders<'a> {
    /// The folder `first` for the agent file `from` of `paper`, or `first (2)` and so on.
    fn choose(
        &mut self,
        first: String,
        paper: &'a str,
        from: &str,
        copy: bool,
        taken: &HashSet<String>,
        exists: &dyn Fn(&str) -> bool,
    ) -> String {
        let name = path_basename(from);
        let files = self.files.get(paper).map(Vec::as_slice).unwrap_or_default();
        let mut dir = first.clone();
        for i in 2..1000 {
            let key = normalized_path_cmp_key(&dir);
            let given = self.given.get(&key);
            let to = join_path(&dir, &[name]);
            let fits = || {
                if same_on_disk(&path_dirname(from), &dir) || !exists(&dir) {
                    return true;
                }
                if exists(&to) {
                    // An earlier copy of the same files. Zinc does not know whose files are in a folder of copies.
                    return copy
                        && files.iter().all(|(file, placed)| {
                            !placed || same_bytes(file, &join_path(&dir, &[path_basename(file)]))
                        });
                }
                given.is_some()
                    || files.iter().any(|(file, _)| normalized_path_cmp_key(&path_dirname(file)) == key)
                    || std::fs::read_dir(&dir).is_ok_and(|mut entries| {
                        entries.all(|entry| {
                            entry.is_ok_and(|entry| {
                                JUNK_FILES.contains(&entry.file_name().to_string_lossy().to_lowercase().as_str())
                            })
                        })
                    })
            };
            if given.is_none_or(|other| *other == paper) && !taken.contains(&path_cmp_key(&to)) && fits() {
                self.given.insert(key, paper);
                break;
            }
            dir = format!("{first} ({i})");
        }
        dir
    }
}

#[allow(clippy::too_many_arguments)]
pub fn plan_relocate(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    opts: &RelocateOptions,
    exists: &dyn Fn(&str) -> bool,
    is_online_only: &dyn Fn(&str) -> bool,
    file_size: &dyn Fn(&str) -> u64,
) -> CoreResult<MovePlan> {
    let s = storage_view_with(cfg, None, None);
    let to_own = opts.to_own;
    if to_own && own_dir.is_none() {
        return Err(CoreError::InvalidInput(
            "this library has no storage folder of its own".to_owned(),
        ));
    }
    let dest = opts
        .dir
        .as_deref()
        .map(|d| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                resolve_path_native(d)
            }
            #[cfg(target_arch = "wasm32")]
            {
                normalize_slash_resolved(d, None)
            }
        })
        .or_else(|| s.dir.clone());
    if !to_own && dest.is_none() {
        return Err(CoreError::InvalidInput(
            "choose an attachment storage folder first".to_owned(),
        ));
    }

    let subfolder = opts
        .subfolder
        .clone()
        .unwrap_or_else(|| if opts.dir.is_some() { String::new() } else { s.subfolder.clone() });
    let linked = opts.linked.unwrap_or(s.linked);
    let copy = !to_own && opts.behavior.as_deref().unwrap_or(&s.behavior) == "copy";
    let wanted: Option<HashSet<&str>> = opts
        .keys
        .as_ref()
        .map(|ks| ks.iter().map(String::as_str).collect());

    let rows = db.query_rows(
        "SELECT a.item_key AS key, a.link_mode, a.path, a.content_type, i.parent_key, i.library_id, i.deleted
         FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE a.link_mode IN ('imported_file', 'imported_url', 'linked_file') AND a.path IS NOT NULL
         ORDER BY i.date_added, i.key",
        &[],
    )?;

    let mut plan = MovePlan {
        target: MoveTarget {
            dir: if to_own {
                own_dir.unwrap_or("").to_owned()
            } else {
                dest.clone().unwrap_or_default()
            },
            subfolder: subfolder.clone(),
            linked,
        },
        items: Vec::new(),
        count: 0,
        total_bytes: 0,
        skipped: Vec::new(),
        online_only: 0,
        sample: Vec::new(),
    };

    // Also the attachments in the Trash: they can be restored, and then need their file.
    let mut uses = FileUses::default();
    let mut resolved: HashMap<String, Option<String>> = HashMap::new();
    for r in &rows {
        let key = r.get_str("key").unwrap_or("").to_owned();
        let p = resolve_stored_path(cfg, zotero_base, r.get_str("path"));
        if let Some(path) = &p {
            uses.add(path);
        }
        resolved.insert(key, p);
    }

    let mut agent_folders = AgentFolders::default();
    for r in rows.iter().filter(|r| r.get_i64("deleted") != Some(1)) {
        let key = r.get_str("key").unwrap_or("");
        if let Some(paper) = r.get_str("parent_key")
            && let Some(file) = resolved.get(key).and_then(Option::as_deref)
            && is_agent_file(path_basename(file))
        {
            let placed = wanted.as_ref().is_none_or(|wanted| wanted.contains(key));
            agent_folders.files.entry(paper).or_default().push((file, placed));
        }
    }

    let mut taken = HashSet::new();
    for r in &rows {
        let key = r.get_str("key").unwrap_or("");
        if r.get_i64("deleted") == Some(1) {
            continue;
        }
        if let Some(w) = &wanted
            && !w.contains(key)
        {
            continue;
        }
        let link_mode = r.get_str("link_mode").unwrap_or("");
        let raw_path = r.get_str("path").unwrap_or("");
        let content_type = r.get_str("content_type");
        let parent_key = r.get_str("parent_key");
        let library_id = r.get_i64("library_id").unwrap_or(USER_LIBRARY);
        let from_opt = resolved.get(key).and_then(|o| o.as_deref());

        let mut push_skip = |reason: &str, online: Option<bool>| {
            plan.skipped.push(MoveSkip {
                key: key.to_owned(),
                path: from_opt.unwrap_or(raw_path).to_owned(),
                reason: reason.to_owned(),
                online_only: online,
                locked: None,
            });
        };

        let Some(from) = from_opt else {
            push_skip("the base directory for this relative path is not set", None);
            continue;
        };
        if !exists(from) {
            push_skip("file is missing", None);
            continue;
        }
        if !copy {
            if let Err(e) = assert_files_writable(db, library_id) {
                push_skip(&e.to_string(), None);
                continue;
            }
            if library_id != USER_LIBRARY {
                push_skip("group library file: Zinc leaves it where sync keeps it", None);
                continue;
            }
        }
        let imported = link_mode != "linked_file";
        if to_own && imported {
            push_skip("already a stored file", None);
            continue;
        }
        if imported && wanted.is_none() && is_agent_file(path_basename(from)) {
            push_skip("agent file: assistants find it in Zinc's own storage", None);
            continue;
        }
        if link_mode == "imported_url" && is_snapshot(content_type) {
            push_skip(
                "web page snapshot (kept together with its resources)",
                None,
            );
            continue;
        }
        if !copy && !to_own && imported && !own_dir.is_some_and(|o| is_inside(from, o)) {
            push_skip(
                "stored in Zotero's own folder; Zinc leaves it where Zotero keeps it",
                None,
            );
            continue;
        }
        if !copy && uses.is_shared(from) {
            push_skip("the same file is used by another attachment", None);
            continue;
        }
        if !to_own && !ext_allowed(from, &s.allowed_ext) {
            push_skip("file type is not on the allowed list", None);
            continue;
        }
        if parent_key.is_none() && !subfolder.is_empty() && !to_own {
            push_skip(
                "standalone attachment has no parent item to name a folder from",
                None,
            );
            continue;
        }
        if is_online_only(from) {
            plan.online_only += 1;
            push_skip("online-only OneDrive file (not downloaded)", Some(true));
            continue;
        }

        let mut dir: String;
        let mut name = path_basename(from).to_owned();
        let mut title = None;
        if to_own {
            dir = join_path(own_dir.unwrap(), &[key]);
            let cleaned = clean_segment(&name, 150);
            name = if cleaned.is_empty() {
                "file".to_owned()
            } else {
                cleaned
            };
        } else {
            let dest_str = dest.as_deref().unwrap();
            // An agent file must keep its name, which is the same for every paper: a folder tells them apart.
            let agent_file_of = parent_key.filter(|_| is_agent_file(&name));
            let agent_folder = if agent_file_of.is_some() { s.agent_folder.as_str() } else { "" };
            let patterns = format!("{subfolder}{agent_folder}");
            let paper = parent_key.unwrap_or_default();
            let meta = meta_for_names(db, paper, opts.collection_key.as_deref(), &patterns)?;
            let pattern_options = PatternOptions {
                undefined_str: Some(s.undefined_str.clone()),
                strip_diacritics: s.strip_diacritics,
            };
            let mut segs = expand_pattern(&subfolder, &meta, &pattern_options);
            if let Some(paper) = agent_file_of {
                let folder = expand_pattern(agent_folder, &meta, &pattern_options);
                segs.extend(if folder.is_empty() { vec![paper.to_owned()] } else { folder });
            }
            let mut pb = PathBuf::from(dest_str);
            for seg in &segs {
                pb.push(seg);
            }
            dir = pb.to_string_lossy().into_owned();
            if normalize_slash_resolved(&dir, None) != normalize_slash_resolved(dest_str, None)
                && !is_inside(&dir, dest_str)
            {
                push_skip("the subfolder pattern leaves the storage folder", None);
                continue;
            }
            if let Some(paper) = agent_file_of {
                dir = agent_folders.choose(dir, paper, from, copy, &taken, exists);
            } else {
                let p = planned_name(db, &s, &name, parent_key)?;
                name = fit_name(&dir, &p.name);
                if p.renamed && s.rename_title && !copy {
                    title = Some(name.clone());
                }
            }
        }

        let from_dir_norm = normalized_path_cmp_key(&path_dirname(from));
        let dir_norm = normalized_path_cmp_key(&dir);
        if !copy && !to_own && (from_dir_norm == dir_norm || same_on_disk(&path_dirname(from), &dir))
        {
            push_skip("already in the right folder", None);
            continue;
        }
        if copy
            && ((from_dir_norm == dir_norm && path_basename(from) == name)
                || same_on_disk(from, &join_path(&dir, &[&name])))
        {
            push_skip("already in that folder", None);
            continue;
        }

        let unique = unique_name_for_plan(&dir, &name, &taken, from, exists, file_size);
        let to = join_path(&dir, &[&unique]);
        taken.insert(path_cmp_key(&to));
        let size = file_size(from);
        plan.items.push(MoveItem {
            key: key.to_owned(),
            kind: if imported {
                "imported".to_owned()
            } else {
                "linked".to_owned()
            },
            from_mode: link_mode.to_owned(),
            from: from.to_owned(),
            to,
            size,
            becomes_linked: !to_own && imported && linked,
            copy_only: copy,
            to_own,
            title,
            tag: if !copy && s.add_tag {
                Some(s.tag.clone())
            } else {
                None
            },
        });
        plan.total_bytes += size;
    }

    plan.count = plan.items.len();
    let sample_lim = opts.sample_size.unwrap_or(10);
    plan.sample = plan
        .items
        .iter()
        .take(sample_lim)
        .map(|i| MoveSample {
            key: i.key.clone(),
            from: i.from.clone(),
            to: i.to.clone(),
        })
        .collect();
    Ok(plan)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn plan_move(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    sample_size: Option<usize>,
) -> CoreResult<MovePlan> {
    let cfg = read_config(db_file);
    let own = own_storage_dir(db_file);
    let z_base = zotero_base_pref(profiles_dir);
    plan_relocate(
        db,
        &cfg,
        own.as_deref(),
        z_base.as_deref(),
        &RelocateOptions {
            sample_size,
            ..Default::default()
        },
        &|p| Path::new(p).exists(),
        &is_online_only,
        &|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
    )
}

#[derive(Default)]
pub struct MoveHooks<'a> {
    pub after_copy: Option<&'a dyn Fn(&MoveItem) -> CoreResult<()>>,
    pub before_commit: Option<&'a dyn Fn(&MoveItem) -> CoreResult<()>>,
    pub is_online_only: Option<&'a dyn Fn(&str) -> bool>,
    pub is_file_locked: Option<&'a dyn Fn(&str) -> bool>,
    /// Refuse to place a file over any existing entry (including links and identical-content
    /// files), allowing only a rename that changes capitalization of the same directory entry.
    pub refuse_existing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveFailure {
    pub key: String,
    pub from: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveLeftBehind {
    pub key: String,
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveReport {
    pub moved: usize,
    pub copied: usize,
    pub failed: Vec<MoveFailure>,
    pub left_behind: Vec<MoveLeftBehind>,
    pub skipped: Vec<MoveSkip>,
    pub online_only: usize,
    pub locked: usize,
    pub bytes: u64,
}

#[cfg(not(target_arch = "wasm32"))]
fn file_stamp(path: &str) -> Option<(u64, u128)> {
    let st = std::fs::metadata(path).ok()?;
    let mtime = st
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((st.len(), mtime))
}

#[cfg(not(target_arch = "wasm32"))]
fn commit_move(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    item: &MoveItem,
    to: &str,
    hooks: &MoveHooks<'_>,
    source_stamp: Option<(u64, u128)>,
) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT data, library_id FROM items WHERE key = ?",
        &[SqlValue::Text(item.key.clone())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::InvalidInput(
            "the attachment was removed while moving".to_owned(),
        ));
    };
    let lib = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
    assert_files_writable(db, lib)?;
    let mut data: Map<String, Value> = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
    let now = now_iso_utc();
    let linked = !item.to_own && (item.kind == "linked" || item.becomes_linked);
    let link_mode = if linked {
        "linked_file"
    } else if item.to_own || item.from_mode != "imported_url" {
        "imported_file"
    } else {
        "imported_url"
    };
    data.insert(
        "filename".to_owned(),
        Value::String(path_basename(to).to_owned()),
    );
    data.insert("linkMode".to_owned(), Value::String(link_mode.to_owned()));
    if linked {
        data.insert("path".to_owned(), Value::String(to.to_owned()));
    } else {
        data.remove("path");
    }
    // A title that is the name of the file takes the one that the file got: a free name can differ from the plan.
    let title = item.title.as_ref().map(|title| {
        if title == path_basename(&item.to) { path_basename(to).to_owned() } else { title.clone() }
    });
    if let Some(title) = &title {
        data.insert("title".to_owned(), Value::String(title.clone()));
    }
    data.insert("dateModified".to_owned(), Value::String(now.clone()));
    let mut stored = if linked {
        stored_form_for_new_link(cfg, zotero_base, to)
    } else {
        to.to_owned()
    };

    db.begin_transaction()?;
    let res = (|| -> CoreResult<()> {
        let cur_rows = db.query_rows(
            "SELECT path, link_mode FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(item.key.clone())],
        )?;
        let cur = cur_rows.first();
        let cur_mode = cur.and_then(|r| r.get_str("link_mode")).unwrap_or("");
        let cur_raw = cur.and_then(|r| r.get_str("path"));
        let cur_path = cur_raw.and_then(|p| resolve_stored_path(cfg, zotero_base, Some(p)));
        let same_path = cur_path
            .as_deref()
            .is_some_and(|cp| normalized_path_cmp_key(cp) == normalized_path_cmp_key(&item.from));
        if cur.is_none() || cur_mode != item.from_mode || !same_path {
            return Err(CoreError::InvalidInput(
                "the attachment changed while it was being moved; the original was kept"
                    .to_owned(),
            ));
        }
        // Keep a linked file's relative form when it was already stored relative to the base dir.
        if linked && cur_raw.is_some_and(|p| p.starts_with(RELATIVE_PREFIX)) {
            stored = to_stored_path(cfg, zotero_base, to);
            data.insert("path".to_owned(), Value::String(stored.clone()));
        }
        if let Some(expected) = source_stamp {
            let now_stamp = file_stamp(&item.from);
            if now_stamp != Some(expected) {
                return Err(CoreError::InvalidInput(
                    "the file was changed while it was being moved; the original was kept"
                        .to_owned(),
                ));
            }
        }
        db.execute(
            "UPDATE attachments SET path = ?, link_mode = ? WHERE item_key = ?",
            &[
                SqlValue::Text(stored),
                SqlValue::Text(link_mode.to_owned()),
                SqlValue::Text(item.key.clone()),
            ],
        )?;
        let data_json = Value::Object(data.clone()).to_string();
        if let Some(title) = &title {
            db.execute(
                "UPDATE items SET data = ?, title = ?, date_modified = ? WHERE key = ?",
                &[
                    SqlValue::Text(data_json),
                    SqlValue::Text(title.clone()),
                    SqlValue::Text(now),
                    SqlValue::Text(item.key.clone()),
                ],
            )?;
        } else {
            db.execute(
                "UPDATE items SET data = ?, date_modified = ? WHERE key = ?",
                &[
                    SqlValue::Text(data_json),
                    SqlValue::Text(now),
                    SqlValue::Text(item.key.clone()),
                ],
            )?;
        }
        if let Some(tag) = &item.tag {
            if item.to_own {
                remove_tags(db, &item.key, std::slice::from_ref(tag))?;
            } else {
                add_tags(db, &item.key, std::slice::from_ref(tag))?;
            }
        }
        if let Some(hook) = hooks.before_commit {
            hook(item)?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        let _ = db.rollback();
        return Err(e);
    }
    db.commit()?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run_move(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    plan: &MovePlan,
    hooks: MoveHooks<'_>,
) -> CoreResult<MoveReport> {
    let cfg = read_config(db_file);
    let own = own_storage_dir(db_file);
    let z_base = zotero_base_pref(profiles_dir);
    let s = storage_view(&cfg, db_file, profiles_dir);
    let online_fn = hooks.is_online_only.unwrap_or(&is_online_only);
    let locked_fn = hooks.is_file_locked.unwrap_or(&is_file_locked);

    let mut report = MoveReport {
        moved: 0,
        copied: 0,
        failed: Vec::new(),
        left_behind: Vec::new(),
        skipped: plan.skipped.clone(),
        online_only: plan.online_only,
        locked: 0,
        bytes: 0,
    };

    for item in &plan.items {
        let mut created: Option<String> = None;
        let step = (|| -> CoreResult<()> {
            if !Path::new(&item.from).exists() {
                return Err(CoreError::Io("file is missing".to_owned()));
            }
            if online_fn(&item.from) {
                report.online_only += 1;
                report.skipped.push(MoveSkip {
                    key: item.key.clone(),
                    path: item.from.clone(),
                    reason: "online-only OneDrive file (not downloaded)".to_owned(),
                    online_only: Some(true),
                    locked: None,
                });
                return Ok(());
            }
            if !item.copy_only && locked_fn(&item.from) {
                report.locked += 1;
                report.skipped.push(MoveSkip {
                    key: item.key.clone(),
                    path: item.from.clone(),
                    reason: "the file is open in another program".to_owned(),
                    online_only: None,
                    locked: Some(true),
                });
                return Ok(());
            }

            let source_stamp = file_stamp(&item.from);
            let (to, same) = if hooks.refuse_existing {
                match std::fs::symlink_metadata(&item.to) {
                    Ok(_) => {
                        if !is_same_dir_entry(&item.from, &item.to) {
                            return Err(CoreError::http(409, "target name already exists"));
                        }
                        let rename = path_basename(&item.from) != path_basename(&item.to);
                        if rename {
                            std::fs::rename(&item.from, &item.to)
                                .map_err(|e| CoreError::Io(e.to_string()))?;
                        }
                        (item.to.clone(), Some(rename))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let (to, was_created) = place_copy_inner(&item.from, &item.to, true)?;
                        if was_created {
                            created = Some(to.clone());
                        }
                        (to, None)
                    }
                    Err(e) => return Err(CoreError::Io(e.to_string())),
                }
            } else {
                let (to, was_created) = place_copy(&item.from, &item.to)?;
                if was_created {
                    created = Some(to.clone());
                }
                // A target that was already there may be the source itself.
                let same = if was_created || item.copy_only {
                    None
                } else {
                    rename_if_same_file(&item.from, &to)?
                };
                (to, same)
            };
            if item.copy_only {
                report.copied += 1;
                report.bytes += item.size;
                return Ok(());
            }
            let committed = hooks
                .after_copy
                .map_or(Ok(()), |after_copy| after_copy(item))
                .and_then(|()| {
                    // A rename keeps the contents and `from` may no longer resolve,
                    // so there is nothing to compare then.
                    commit_move(
                        db,
                        &cfg,
                        z_base.as_deref(),
                        item,
                        &to,
                        &hooks,
                        source_stamp.filter(|_| same.is_none()),
                    )
                });
            if let Err(e) = committed {
                if same == Some(true) {
                    std::fs::rename(&to, &item.from).map_err(|back| {
                        CoreError::Io(format!("{e}; the file is now at {to} ({back})"))
                    })?;
                }
                return Err(e);
            }
            report.moved += 1;
            report.bytes += item.size;
            if same.is_some() {
                return Ok(());
            }

            match std::fs::remove_file(&item.from) {
                Ok(()) => {
                    let dir = path_dirname(&item.from);
                    // Zinc made a folder for the agent files of each paper, too.
                    let own_folder = own.as_ref().is_some_and(|own| is_inside(&dir, own));
                    if own_folder || is_agent_file(path_basename(&item.from)) {
                        prune_empty_dirs(&dir, &path_dirname(&dir));
                    } else if let Some(ref s_dir) = s.dir
                        && s.prune_empty_dirs
                        && is_inside(&dir, s_dir)
                    {
                        prune_empty_dirs(&dir, s_dir);
                    }
                }
                Err(e) => {
                    report.left_behind.push(MoveLeftBehind {
                        key: item.key.clone(),
                        path: item.from.clone(),
                        error: e.to_string(),
                    });
                }
            }
            Ok(())
        })();

        if let Err(e) = step {
            if let Some(ref cr) = created {
                let _ = std::fs::remove_file(cr);
                let cr_dir = path_dirname(cr);
                if item.to_own {
                    if let Some(ref own_d) = own {
                        prune_empty_dirs(&cr_dir, own_d);
                    }
                } else if let Some(ref s_dir) = s.dir {
                    prune_empty_dirs(&cr_dir, s_dir);
                }
            }
            let _ = std::fs::remove_file(format!("{}.zn-part", item.to));
            report.failed.push(MoveFailure {
                key: item.key.clone(),
                from: item.from.clone(),
                error: e.to_string(),
            });
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------- Native FsBackend implementation

#[cfg(not(target_arch = "wasm32"))]
pub struct NativeFs;

#[cfg(not(target_arch = "wasm32"))]
impl FsBackend for NativeFs {
    fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
        std::fs::read(path).map_err(|e| CoreError::Io(e.to_string()))
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
        // A program that is stopped, or a full disk, must not leave half of a file in place of a whole one.
        let partial = format!("{path}.zn-part");
        let written = (|| {
            let mut file = std::fs::File::create(&partial)?;
            std::io::Write::write_all(&mut file, data)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&partial, path)
        })();
        written.map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            CoreError::Io(e.to_string())
        })
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn remove_file(&self, path: &str) -> CoreResult<()> {
        std::fs::remove_file(path).map_err(|e| CoreError::Io(e.to_string()))
    }

    fn create_dir_all(&self, path: &str) -> CoreResult<()> {
        std::fs::create_dir_all(path).map_err(|e| CoreError::Io(e.to_string()))
    }

    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(path).map_err(|e| CoreError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| CoreError::Io(e.to_string()))?;
            out.push(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(out)
    }

    fn file_size(&self, path: &str) -> CoreResult<u64> {
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| CoreError::Io(e.to_string()))
    }

    fn copy_file_verified(&self, from: &str, to: &str) -> Option<CoreResult<()>> {
        Some(copy_verified_native(from, to))
    }

    fn open_read(&self, path: &str) -> Option<CoreResult<std::fs::File>> {
        Some(std::fs::File::open(path).map_err(|e| CoreError::Io(e.to_string())))
    }

    fn open_write(&self, path: &str) -> Option<CoreResult<std::fs::File>> {
        Some(std::fs::File::create(path).map_err(|e| CoreError::Io(e.to_string())))
    }

    fn rename_file(&self, from: &str, to: &str) -> Option<CoreResult<()>> {
        Some(std::fs::rename(from, to).map_err(|e| CoreError::Io(e.to_string())))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn str(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn parse_pref_reads_escaped_strings_bools_and_numbers() {
        let t = "user_pref(\"a.b\", \"C:\\\\Users\\\\x\");\nuser_pref(\"c\", true);\nuser_pref(\"d\", 12);\nuser_pref(\"e\", \"q\\\"uote\");";
        assert_eq!(parse_pref(t, "a.b"), Some(json!("C:\\Users\\x")));
        assert_eq!(parse_pref(t, "c"), Some(json!(true)));
        assert_eq!(parse_pref(t, "d"), Some(json!(12)));
        assert_eq!(parse_pref(t, "e"), Some(json!("q\"uote")));
        assert_eq!(parse_pref(t, "missing"), None);
    }

    #[test]
    fn safe_filename_sanitizes_reserves_and_truncates() {
        assert_eq!(safe_filename("  ...hello:world?.pdf.  "), "helloworld.pdf");
        assert_eq!(safe_filename("CON.pdf"), "_CON.pdf");
        assert_eq!(safe_filename("   "), "file");
        let long = format!("{}.pdf", "a".repeat(150));
        let s = safe_filename(&long);
        assert_eq!(s.chars().count(), 120);
        assert!(s.ends_with(".pdf"));
    }

    #[test]
    fn relative_under_and_traversal_guard() {
        let tmp = TempDir::new("zn-rel");
        let base = tmp.0.join("Library Base");
        let sub = base.join("Smith").join("a.pdf");
        assert_eq!(
            relative_under(&sub.to_string_lossy(), &base.to_string_lossy()),
            Some("Smith/a.pdf".to_owned())
        );
        assert_eq!(
            relative_under(
                &format!("{}-other/a.pdf", base.to_string_lossy()),
                &base.to_string_lossy()
            ),
            None
        );
        assert_eq!(
            relative_under(&base.to_string_lossy(), &base.to_string_lossy()),
            None
        );

        let base_s = base.to_string_lossy().into_owned();
        assert_eq!(
            resolve_stored_path_with_base(Some("attachments:../secret.txt"), Some(&base_s)),
            None
        );
        assert_eq!(
            resolve_stored_path_with_base(Some("attachments:a/../../secret.txt"), Some(&base_s)),
            None
        );
        assert_eq!(
            resolve_stored_path_with_base(Some("attachments:..\\secret.txt"), Some(&base_s)),
            None
        );
        assert!(
            resolve_stored_path_with_base(Some("attachments:sub/a.pdf"), Some(&base_s)).is_some()
        );
    }

    #[test]
    fn config_roundtrip_and_base_dir_modes() {
        let tmp = TempDir::new("zn-cfg");
        let db_file = tmp.0.join("lib.sqlite").to_string_lossy().into_owned();
        let prof_dir = tmp.0.join("profiles");
        std::fs::create_dir_all(prof_dir.join("abc.default")).unwrap();
        let base = tmp.0.join("Base");
        std::fs::create_dir_all(&base).unwrap();
        let esc = base.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            prof_dir.join("abc.default").join("prefs.js"),
            format!("user_pref(\"extensions.zotero.baseAttachmentPath\", \"{esc}\");\n"),
        )
        .unwrap();

        let pdir = prof_dir.to_string_lossy().into_owned();
        let z_base = zotero_base_pref(Some(&pdir));
        let cfg0 = read_config(Some(&db_file));
        let info0 = base_dir_info(&cfg0, z_base.as_deref());
        assert_eq!(info0.mode, BaseDirMode::Zotero);
        assert_eq!(info0.effective.as_deref(), Some(base.to_string_lossy().as_ref()));

        let other = tmp.0.join("Other").to_string_lossy().into_owned();
        let info1 = set_base_dir(Some(&db_file), Some(&pdir), BaseDirMode::Custom, Some(&other)).unwrap();
        assert_eq!(info1.mode, BaseDirMode::Custom);
        assert_eq!(info1.effective.as_deref(), Some(other.as_str()));

        let info2 = set_base_dir(Some(&db_file), Some(&pdir), BaseDirMode::None, None).unwrap();
        assert_eq!(info2.mode, BaseDirMode::None);
        assert_eq!(info2.effective, None);
        // Check JSON has explicit `"baseDir": null`
        let raw_cfg = std::fs::read_to_string(config_file_for(&db_file)).unwrap();
        let parsed: Value = serde_json::from_str(&raw_cfg).unwrap();
        assert!(parsed.get("baseDir").unwrap().is_null());

        let info3 = set_base_dir(Some(&db_file), Some(&pdir), BaseDirMode::Zotero, None).unwrap();
        assert_eq!(info3.mode, BaseDirMode::Zotero);
        let parsed3: Value =
            serde_json::from_str(&std::fs::read_to_string(config_file_for(&db_file)).unwrap())
                .unwrap();
        assert!(parsed3.get("baseDir").is_none());
    }

    #[test]
    fn convert_relative_and_absolute_without_sync_outbox() {
        let tmp = TempDir::new("zn-conv");
        let db_file = tmp.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        let base = tmp.0.join("Base");
        std::fs::create_dir_all(base.join("Smith")).unwrap();
        let in_base = base.join("Smith").join("a.pdf").to_string_lossy().into_owned();
        let outside = tmp.0.join("outside.pdf").to_string_lossy().into_owned();
        std::fs::write(&in_base, b"x").unwrap();

        set_base_dir(Some(&db_file), None, BaseDirMode::Custom, Some(&base.to_string_lossy())).unwrap();

        for (k, p) in [("LNK00001", &in_base), ("LNK00002", &outside)] {
            db.execute(
                "INSERT INTO items(key, item_type, data, date_added, date_modified) VALUES(?, 'attachment', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                &[SqlValue::Text(k.to_owned())],
            ).unwrap();
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
                &[SqlValue::Text(k.to_owned()), SqlValue::Text(p.clone())],
            ).unwrap();
        }
        db.execute("DELETE FROM sync_outbox", &[]).unwrap();

        let cfg = read_config(Some(&db_file));
        let pre = plan_conversion(&db, &cfg, None, ConvertDirection::Relative, 8).unwrap();
        assert_eq!(pre.count, 1);
        assert_eq!(pre.outside, 1);
        assert_eq!(pre.sample[0].to, "attachments:Smith/a.pdf");

        let converted = apply_conversion(&db, Some(&db_file), None, ConvertDirection::Relative).unwrap();
        assert_eq!(converted, 1);
        let outbox_cnt = db
            .query_rows("SELECT count(*) AS n FROM sync_outbox", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(outbox_cnt, 0);

        let p1 = db
            .query_rows("SELECT path FROM attachments WHERE item_key = 'LNK00001'", &[])
            .unwrap()[0]
            .get_str("path")
            .unwrap()
            .to_owned();
        assert_eq!(p1, "attachments:Smith/a.pdf");

        let converted_back =
            apply_conversion(&db, Some(&db_file), None, ConvertDirection::Absolute).unwrap();
        assert_eq!(converted_back, 1);
        assert_eq!(count_stored_forms(&db).unwrap(), (2, 0));
    }

    #[test]
    fn inspect_and_locate_zotero() {
        let tmp = TempDir::new("zn-loc");
        let zdir = tmp.0.join("ZoteroData");
        std::fs::create_dir_all(zdir.join("storage")).unwrap();
        {
            let z = RusqliteBackend::open_file(&zdir.join("zotero.sqlite").to_string_lossy()).unwrap();
            z.execute_batch(
                "CREATE TABLE itemTypes(itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
                 CREATE TABLE items(itemID INTEGER PRIMARY KEY, itemTypeID INT, clientDateModified TEXT);
                 CREATE TABLE deletedItems(itemID INTEGER PRIMARY KEY);
                 CREATE TABLE itemAttachments(itemID INTEGER PRIMARY KEY);
                 CREATE TABLE collections(collectionID INTEGER PRIMARY KEY);
                 CREATE TABLE deletedCollections(collectionID INTEGER PRIMARY KEY);
                 INSERT INTO itemTypes VALUES (1,'journalArticle'),(2,'attachment'),(3,'note');
                 INSERT INTO items VALUES (1,1,'2026-01-02 03:04:05'),(2,1,'2026-02-03 04:05:06'),(3,1,'2025-01-01 00:00:00'),(4,2,'2026-03-01 00:00:00'),(5,3,'2026-01-01 00:00:00');
                 INSERT INTO deletedItems VALUES (3);
                 INSERT INTO itemAttachments VALUES (4);
                 INSERT INTO collections VALUES (1),(2);",
            ).unwrap();
        }
        let info = inspect_data_dir(&zdir.to_string_lossy());
        assert!(info.has_database);
        assert!(info.readable);
        assert_eq!(info.item_count, Some(2));
        assert_eq!(info.collection_count, Some(2));
        assert_eq!(info.attachment_count, Some(1));
        assert_eq!(info.last_modified.as_deref(), Some("2026-03-01T00:00:00Z"));

        let profiles = tmp.0.join("profiles");
        std::fs::create_dir_all(profiles.join("abc.default")).unwrap();
        let esc = zdir.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            profiles.join("abc.default").join("prefs.js"),
            format!("user_pref(\"extensions.zotero.dataDir\", \"{esc}\");\nuser_pref(\"extensions.zotero.useDataDir\", true);\n"),
        ).unwrap();
        let loc = locate_zotero(
            &LocateOptions {
                profiles_dir: Some(profiles.to_string_lossy().into_owned()),
                home: Some(tmp.str()),
                env: Some(BTreeMap::new()),
                exe_candidates: Some(Vec::new()),
                ..Default::default()
            },
            true,
        );
        assert!(loc.running);
        assert_eq!(loc.recommended.as_deref(), Some(zdir.to_string_lossy().as_ref()));
    }

    #[test]
    fn move_and_cleanup_end_to_end() {
        let tmp = TempDir::new("zn-move");
        let db_file = tmp.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        let dest = tmp.0.join("Custom Storage").to_string_lossy().into_owned();
        set_storage(
            Some(&db_file),
            &StoragePatch {
                dir: Some(Some(dest.clone())),
                subfolder: Some("{%a}/{%y}".to_owned()),
                linked: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

        let parent_data = json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning",
            "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Smith"}],
            "date": "2020"
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning', 'Smith', 2020, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[SqlValue::Text(parent_data.to_string())],
        ).unwrap();

        let own = own_storage_dir(Some(&db_file)).unwrap();
        let att_dir = Path::new(&own).join("ATT00002");
        std::fs::create_dir_all(&att_dir).unwrap();
        let orig = att_dir.join("paper.pdf").to_string_lossy().into_owned();
        std::fs::write(&orig, b"pdf-bytes").unwrap();

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES('ATT00002', 'attachment', 'AAAAAAA1', 'paper.pdf', '{\"key\":\"ATT00002\",\"itemType\":\"attachment\",\"linkMode\":\"imported_file\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATT00002', 'imported_file', 'application/pdf', ?)",
            &[SqlValue::Text(orig.clone())],
        ).unwrap();

        // An agent file stays where assistants can edit it.
        let notes = att_dir.with_file_name("ATT00003").join("AGENTS.md").to_string_lossy().into_owned();
        std::fs::create_dir_all(att_dir.with_file_name("ATT00003")).unwrap();
        std::fs::write(&notes, b"notes").unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES('ATT00003', 'attachment', 'AAAAAAA1', 'AGENTS.md', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATT00003', 'imported_file', 'text/markdown', ?)",
            &[SqlValue::Text(notes.clone())],
        ).unwrap();

        let plan = plan_move(&db, Some(&db_file), None, None).unwrap();
        assert_eq!((plan.count, plan.skipped.len()), (1, 1));
        assert_eq!(plan.skipped[0].path, notes);
        let report = run_move(&db, Some(&db_file), None, &plan, MoveHooks::default()).unwrap();
        assert_eq!(report.moved, 1);
        assert!(report.failed.is_empty());
        assert!(!Path::new(&orig).exists());
        assert!(!att_dir.exists());

        let expected = join_path(&dest, &["Smith", "2020", "paper.pdf"]);
        assert_eq!(std::fs::read_to_string(&expected).unwrap(), "pdf-bytes");
    }

    #[test]
    fn path_comparisons_respect_platform_case_sensitivity() {
        #[cfg(target_os = "linux")]
        {
            assert_ne!(
                path_cmp_key("/library/Paper.pdf"),
                path_cmp_key("/library/paper.pdf")
            );
            assert_ne!(
                normalized_path_cmp_key("/library/Papers"),
                normalized_path_cmp_key("/library/papers")
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(
                path_cmp_key(r"C:\Library\Paper.pdf"),
                path_cmp_key("C:/library/paper.pdf")
            );
            assert_eq!(
                normalized_path_cmp_key(r"C:\Library\Papers"),
                normalized_path_cmp_key("C:/library/papers")
            );
        }

        // Verify delete_managed_files_with distinguishes Paper.pdf vs paper.pdf on Linux
        // and treats them as equivalent on Windows.
        let tmp = TempDir::new("zn-case-cleanup");
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let storage_dir = tmp.0.join("managed");
        std::fs::create_dir_all(&storage_dir).unwrap();
        let upper = storage_dir.join("Paper.pdf");
        let lower = storage_dir.join("paper.pdf");
        std::fs::write(&upper, b"upper").unwrap();
        #[cfg(target_os = "linux")]
        std::fs::write(&lower, b"lower").unwrap();

        let upper_s = upper.to_string_lossy().into_owned();
        let lower_s = lower.to_string_lossy().into_owned();
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('ATTCASE1', 'attachment', 'Paper.pdf', '{\"key\":\"ATTCASE1\",\"itemType\":\"attachment\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATTCASE1', 'linked_file', 'application/pdf', ?)",
            &[SqlValue::Text(upper_s.clone())],
        )
        .unwrap();

        let cfg = FilesConfig {
            storage: Some(StorageConfig {
                dir: Some(storage_dir.to_string_lossy().into_owned()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let res = delete_managed_files_with(
            &db,
            &cfg,
            None,
            &[lower_s],
            &NativeFs,
            &|p| Path::new(p).is_file(),
            &|d| std::fs::remove_dir(d).map_err(|e| CoreError::Io(e.to_string())),
        )
        .unwrap();

        assert_eq!(res.removed + res.kept, 1);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(res.removed, 1);
            assert_eq!(res.kept, 0);
            assert!(upper.exists());
            assert!(!lower.exists());
        }
        #[cfg(windows)]
        {
            assert_eq!(res.removed, 0);
            assert_eq!(res.kept, 1);
            assert!(upper.exists());
        }
    }
}
