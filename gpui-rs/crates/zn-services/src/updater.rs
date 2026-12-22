//! Verified auto-updater for Zinc.
//!
//! Matches Zinc's signed update manifest format (`core/src/update/{manifest,version,platform,updater}.ts`):
//! - Canonical signed bytes: recursively sorted-key compact UTF-8 JSON without `"signature"`.
//! - Version parsing & comparison: 1–4 numeric release parts, semver pre-release tags, optional
//!   `+<commit>-<yyyymmdd>` build stamp, and `minVersion` enforcement.
//! - Security invariants:
//!   - Strict HTTPS enforcement (loopback `http://127.0.0.1` permitted only in unit tests).
//!   - Strict platform matching (`win-x64`, `darwin-arm64`, `darwin-x64`, `linux-x64`).
//!   - Strict streaming download size cap (`min(manifest.size, MAX_INSTALLER_BYTES)`): stops
//!     immediately if the server sends more bytes than declared and deletes the partial file.
//!   - Exact SHA-256 hex verification of downloaded installer bytes before finalizing on disk.
//!   - Ed25519 public key (32 bytes base64) and signature (64 bytes base64) structural validation
//!     with a pluggable [`SignatureVerifier`] trait for cryptographic verification.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use ureq::Agent;

/// Maximum accepted manifest JSON size (256 KiB).
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// Maximum accepted installer download size (512 MiB).
pub const MAX_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;

/// Streaming buffer size (64 KiB) for installer downloads.
#[cfg(not(target_arch = "wasm32"))]
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;

/// Signed update manifest (`latest.json` / `latest-<platform>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifest {
    pub version: String,
    #[serde(rename = "releasedAt")]
    pub released_at: String,
    pub notes: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(rename = "minVersion", default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub signature: String,
}

/// Structured errors returned by manifest validation, version checks, and downloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Malformed(String),
    BadSignature(String),
    NoKey(String),
    InsecureUrl(String),
    WrongPlatform {
        expected: String,
        actual: String,
    },
    MinVersionNotMet {
        current: String,
        min_version: String,
    },
    TooLarge {
        max_bytes: u64,
    },
    SizeMismatch {
        expected: u64,
        actual: u64,
    },
    HashMismatch {
        expected: String,
        actual: String,
    },
    Network(String),
    Http {
        status: u16,
        message: String,
    },
    Io(String),
    NoFeed,
    Disabled(String),
    /// The verified download could not be put in place (installer or self-replacement).
    Installer(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(msg) => write!(f, "invalid update manifest: {msg}"),
            Self::BadSignature(msg) => write!(f, "update signature check failed: {msg}"),
            Self::NoKey(msg) => write!(f, "update verification key unavailable: {msg}"),
            Self::InsecureUrl(msg) => write!(f, "insecure update URL: {msg}"),
            Self::WrongPlatform { expected, actual } => {
                write!(
                    f,
                    "update package is for {actual}, but this computer is {expected}"
                )
            }
            Self::MinVersionNotMet {
                current,
                min_version,
            } => write!(
                f,
                "this update requires at least Zinc {min_version} (currently running {current}); please download the latest installer manually"
            ),
            Self::TooLarge { max_bytes } => {
                write!(f, "update download exceeded maximum allowed size ({max_bytes} bytes)")
            }
            Self::SizeMismatch { expected, actual } => {
                write!(
                    f,
                    "downloaded update size mismatch (expected {expected} bytes, got {actual})"
                )
            }
            Self::HashMismatch { expected, actual } => {
                write!(
                    f,
                    "downloaded update SHA-256 mismatch (expected {expected}, got {actual})"
                )
            }
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::Http { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::Io(msg) => write!(f, "file error: {msg}"),
            Self::NoFeed => write!(f, "no update feed is configured"),
            Self::Disabled(msg) => write!(f, "{msg}"),
            Self::Installer(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// High-level result of checking for an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    UpdateAvailable(UpdateManifest),
    NoFeedConfigured,
    Error(String),
}

// ================================================================================================
// Version parsing & comparison (matches core/src/update/version.ts)
// ================================================================================================

/// A single pre-release identifier (numeric identifiers sort before text identifiers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreIdent {
    Numeric(u64),
    Text(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parsed Zinc version string, e.g. `0.2.0`, `0.2.7.1`, `0.2.0-beta.1+1a2b3c4d-20261201`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVersion {
    pub raw: String,
    pub release: Vec<u64>,
    pub pre: Vec<PreIdent>,
    pub commit: Option<String>,
    /// Build date as `YYYYMMDD`, or `0` when absent.
    pub date: u32,
}

/// Parse a Zinc version string, returning `None` for non-versions such as `"dev"` or `""`.
///
/// Accepts `^v?(\d+(?:\.\d+){0,3})(?:-([0-9A-Za-z.-]+))?(?:\+([0-9a-fA-F]+)(?:-(\d{8}))?)?$`.
pub fn parse_version(input: &str) -> Option<ParsedVersion> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let body = trimmed.strip_prefix('v').unwrap_or(trimmed);

    // Split optional build metadata (`+<hex_commit>[-<yyyymmdd>]`) first so the date hyphen
    // is never confused with a pre-release hyphen.
    let (main_and_pre, build_opt) = match body.split_once('+') {
        Some((left, right)) => (left, Some(right)),
        None => (body, None),
    };

    let (release_str, pre_opt) = match main_and_pre.split_once('-') {
        Some((left, right)) => (left, Some(right)),
        None => (main_and_pre, None),
    };

    // Parse 1..=4 numeric release components.
    let release_parts: Vec<&str> = release_str.split('.').collect();
    if release_parts.is_empty() || release_parts.len() > 4 {
        return None;
    }
    let mut release = Vec::with_capacity(release_parts.len());
    for part in release_parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        release.push(part.parse::<u64>().ok()?);
    }

    // Parse optional pre-release identifiers (`[0-9A-Za-z.-]+`).
    let mut pre = Vec::new();
    if let Some(pre_str) = pre_opt {
        if pre_str.is_empty()
            || !pre_str
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        for seg in pre_str.split('.') {
            if seg.bytes().all(|b| b.is_ascii_digit()) && !seg.is_empty() {
                pre.push(PreIdent::Numeric(seg.parse::<u64>().ok()?));
            } else {
                pre.push(PreIdent::Text(seg.to_owned()));
            }
        }
    }

    // Parse optional build stamp (`<hex_commit>` or `<hex_commit>-<8-digit-date>`).
    let (commit, date) = if let Some(build_str) = build_opt {
        if build_str.is_empty() {
            return None;
        }
        match build_str.split_once('-') {
            Some((commit_str, date_str)) => {
                if commit_str.is_empty()
                    || !commit_str.bytes().all(|b| b.is_ascii_hexdigit())
                    || date_str.len() != 8
                    || !date_str.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                (
                    Some(commit_str.to_ascii_lowercase()),
                    date_str.parse::<u32>().ok()?,
                )
            }
            None => {
                if !build_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                (Some(build_str.to_ascii_lowercase()), 0)
            }
        }
    } else {
        (None, 0)
    };

    Some(ParsedVersion {
        raw: trimmed.to_owned(),
        release,
        pre,
        commit,
        date,
    })
}

fn compare_pre(a: &[PreIdent], b: &[PreIdent]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater, // final release > pre-release
        (false, true) => Ordering::Less,
        (false, false) => {
            let max_len = a.len().max(b.len());
            for i in 0..max_len {
                match (a.get(i), b.get(i)) {
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(x), Some(y)) => {
                        let ord = x.cmp(y);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    (None, None) => {}
                }
            }
            Ordering::Equal
        }
    }
}

/// Compare two parsed versions.
///
/// Order: numeric release parts (missing trailing parts count as 0) -> pre-release tags
/// (final > pre-release) -> build date (`YYYYMMDD`, absent = 0). Commit hashes are ignored.
pub fn compare_parsed_versions(a: &ParsedVersion, b: &ParsedVersion) -> Ordering {
    let max_len = a.release.len().max(b.release.len());
    for i in 0..max_len {
        let av = a.release.get(i).copied().unwrap_or(0);
        let bv = b.release.get(i).copied().unwrap_or(0);
        let ord = av.cmp(&bv);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    compare_pre(&a.pre, &b.pre).then_with(|| a.date.cmp(&b.date))
}

/// Compare two version strings. Returns an error if either string is not a valid version.
pub fn compare_versions(a: &str, b: &str) -> Result<Ordering, UpdateError> {
    let pa = parse_version(a)
        .ok_or_else(|| UpdateError::Malformed(format!("not a version: {a}")))?;
    let pb = parse_version(b)
        .ok_or_else(|| UpdateError::Malformed(format!("not a version: {b}")))?;
    Ok(compare_parsed_versions(&pa, &pb))
}

/// Returns `true` if `candidate` is strictly newer than `current`.
/// Returns `false` if either string cannot be parsed (dev builds are never updated).
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => compare_parsed_versions(&a, &b) == Ordering::Greater,
        _ => false,
    }
}

/// Returns `true` if `current` satisfies the manifest's optional `minVersion` requirement.
pub fn meets_min_version(current: &str, min_version: Option<&str>) -> bool {
    let Some(min_v) = min_version else {
        return true;
    };
    matches!(
        compare_versions(current, min_v),
        Ok(Ordering::Equal | Ordering::Greater)
    )
}

/// Formats `"0.2.0+1a2b3c4d-20261201"` as `"0.2.0 (2026-12-01)"` for user-facing display.
pub fn display_version(s: &str) -> String {
    let Some(parsed) = parse_version(s) else {
        return s.to_owned();
    };
    let mut rel = parsed
        .release
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".");
    if !parsed.pre.is_empty() {
        rel.push('-');
        let pre_str = parsed
            .pre
            .iter()
            .map(|p| match p {
                PreIdent::Numeric(n) => n.to_string(),
                PreIdent::Text(t) => t.clone(),
            })
            .collect::<Vec<_>>()
            .join(".");
        rel.push_str(&pre_str);
    }
    if parsed.date > 0 {
        let d = format!("{:08}", parsed.date);
        format!("{rel} ({}-{}-{})", &d[0..4], &d[4..6], &d[6..8])
    } else {
        rel
    }
}

// ================================================================================================
// Platform helpers (matches core/src/update/platform.ts)
// ================================================================================================

/// Current build platform identifier, matching Zinc's update manifest `platform` field.
pub fn current_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("win-x64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("darwin-arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("darwin-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x64")
    } else {
        None
    }
}

/// Compile-time release version baked from `ZN_RELEASE` by `zn-services/build.rs`, if set
/// and valid semver. `None` for normal development builds without `ZN_RELEASE`.
pub fn build_version() -> Option<&'static str> {
    option_env!("ZN_BUILD_VERSION").filter(|s| parse_version(s).is_some())
}

/// The build stamp of this packaged copy of Zinc (`0.3.0+6aaf8f4d-20261203`), from the `version.txt` the
/// packaging scripts write: next to the executable (Windows, Linux tar.gz), in `../Resources` (macOS app),
/// or in `../share/zinc` (AppImage), falling back to the compile-time `ZN_RELEASE` version (`build_version`)
/// and then the Velopack manifest version when packaged without `version.txt` (e.g. Velopack builds).
/// `None` for a development build, which is never offered updates. Read once per process. Always `None`
/// in the browser build, which has no executable folder.
pub fn installed_version() -> Option<&'static str> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        VERSION
            .get_or_init(|| {
                let detected = std::env::current_exe()
                    .ok()
                    .and_then(|exe| installed_version_near(exe.parent()?))
                    .or_else(|| build_version().map(str::to_owned));
                #[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
                let detected =
                    detected.or_else(crate::velopack_update::installed_velopack_version);
                detected
            })
            .as_deref()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn installed_version_near(exe_dir: &Path) -> Option<String> {
    [
        exe_dir.join("version.txt"),
        exe_dir.join("../Resources/version.txt"),
        exe_dir.join("../share/zinc/version.txt"),
        exe_dir.join("../share/zinc-gpui/version.txt"),
        exe_dir.join("../lib/zinc-gpui/version.txt"),
        exe_dir.join("../lib/zinc/version.txt"),
        exe_dir.join("../lib/Zinc/version.txt"),
    ]
    .iter()
    .find_map(|path| {
        let text = fs::read_to_string(path).ok()?;
        let stamp = text.trim_start_matches('\u{feff}').trim();
        parse_version(stamp).map(|_| stamp.to_owned())
    })
}

/// Platform targeted by a manifest (`"win-x64"` when `"platform"` is absent).
pub fn manifest_platform(manifest: &UpdateManifest) -> &str {
    manifest.platform.as_deref().unwrap_or("win-x64")
}

/// Rewrite a configured `.../latest.json` feed URL to `.../latest-<platform>.json` on non-Windows.
pub fn feed_url_for_platform(url: &str, platform: &str) -> String {
    if platform == "win-x64" {
        return url.to_owned();
    }
    let (without_frag, frag) = match url.split_once('#') {
        Some((a, b)) => (a, Some(b)),
        None => (url, None),
    };
    let (base_path, query) = match without_frag.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (without_frag, None),
    };
    let Some(prefix) = base_path.strip_suffix("/latest.json") else {
        return url.to_owned();
    };
    let mut out = format!("{prefix}/latest-{platform}.json");
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

// ================================================================================================
// Canonical JSON bytes (byte-identical to core/src/update/manifest.ts::canonicalBytes)
// ================================================================================================

fn write_canonical_value(val: &Value, out: &mut String) {
    match val {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            if let Ok(encoded) = serde_json::to_string(val) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            out.push('{');
            for (idx, (k, v)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(k) {
                    out.push_str(&encoded_key);
                }
                out.push(':');
                write_canonical_value(v, out);
            }
            out.push('}');
        }
    }
}

/// Produce canonical signed UTF-8 JSON bytes for a JSON object, omitting top-level `"signature"`
/// and recursively sorting all object keys with no whitespace.
pub fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map
                .iter()
                .filter(|(k, _)| k.as_str() != "signature")
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            out.push('{');
            for (idx, (k, v)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(k) {
                    out.push_str(&encoded_key);
                }
                out.push(':');
                write_canonical_value(v, &mut out);
            }
            out.push('}');
        }
        other => write_canonical_value(other, &mut out),
    }
    out.into_bytes()
}

/// Produce the exact canonical UTF-8 JSON bytes signed by Zinc's release script:
/// all manifest fields except `"signature"`, keys sorted recursively, no whitespace.
pub fn canonical_manifest_bytes(manifest: &UpdateManifest) -> Vec<u8> {
    let mut normalized = manifest.clone();
    normalized.sha256 = normalized.sha256.to_ascii_lowercase();
    let value = serde_json::to_value(&normalized).unwrap_or(Value::Null);
    canonical_json_bytes(&value)
}

// ================================================================================================
// Pure-Rust SHA-256 (FIPS 180-4) and strict RFC 4648 Base64 decoder
// ================================================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming pure-Rust SHA-256 hasher (zero external dependencies).
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) << 3);

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            data = &data[need..];
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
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
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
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
                .wrapping_add(SHA256_K[i])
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
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let final_block = self.buf;
        self.compress(&final_block);

        let mut digest = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    pub fn finalize_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let digest = self.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }
}

/// Compute lowercase 64-character SHA-256 hex digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

/// Decode standard RFC 4648 Base64 (ignoring ASCII whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, UpdateError> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() || clean.len() % 4 != 0 {
        return Err(UpdateError::BadSignature(
            "invalid base64 length".to_owned(),
        ));
    }

    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (chunk_idx, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = (chunk_idx + 1) * 4 == clean.len();
        let c0 = val(chunk[0])
            .ok_or_else(|| UpdateError::BadSignature("invalid base64 character".to_owned()))?;
        let c1 = val(chunk[1])
            .ok_or_else(|| UpdateError::BadSignature("invalid base64 character".to_owned()))?;

        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err(UpdateError::BadSignature(
                    "invalid base64 padding".to_owned(),
                ));
            }
            out.push((c0 << 2) | (c1 >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(UpdateError::BadSignature(
                    "invalid base64 padding".to_owned(),
                ));
            }
            let c2 = val(chunk[2]).ok_or_else(|| {
                UpdateError::BadSignature("invalid base64 character".to_owned())
            })?;
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
        } else {
            let c2 = val(chunk[2]).ok_or_else(|| {
                UpdateError::BadSignature("invalid base64 character".to_owned())
            })?;
            let c3 = val(chunk[3]).ok_or_else(|| {
                UpdateError::BadSignature("invalid base64 character".to_owned())
            })?;
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
            out.push((c2 << 6) | c3);
        }
    }
    Ok(out)
}

// ================================================================================================
// URL security, manifest validation, and Ed25519 signature verifier trait
// ================================================================================================

fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|s| &s[1..])
            .unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host == "127.0.0.1"
}

fn assert_secure_url_inner(url: &str, allow_test_loopback: bool) -> Result<(), UpdateError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(UpdateError::InsecureUrl("URL is empty".to_owned()));
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() || host.contains(char::is_whitespace) {
            return Err(UpdateError::InsecureUrl("missing hostname".to_owned()));
        }
        return Ok(());
    }
    if allow_test_loopback && is_loopback_http(trimmed) {
        return Ok(());
    }
    Err(UpdateError::InsecureUrl(format!(
        "updates require an https:// URL (got {trimmed})"
    )))
}

/// Enforce that an update feed or download URL uses HTTPS.
///
/// In unit tests (`#[cfg(test)]`), `http://127.0.0.1` loopback URLs are also permitted so local
/// HTTP fixtures can exercise streaming downloads and manifest checks without TLS setup.
pub fn assert_secure_url(url: &str) -> Result<(), UpdateError> {
    assert_secure_url_inner(url, cfg!(test))
}

/// Pluggable Ed25519 signature verification backend; [`Ed25519Verifier`] is the real check used by
/// [`verify_manifest`], and tests can supply another through [`verify_manifest_with`].
pub trait SignatureVerifier: Send + Sync {
    fn verify(
        &self,
        public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), UpdateError>;
}

/// Ed25519 signature check (RFC 8032, `verify_strict`): rejects an all-zero key or signature, an
/// empty payload, a key that is not a valid curve point, and any signature that does not match.
#[derive(Debug, Default, Clone, Copy)]
pub struct Ed25519Verifier;

impl SignatureVerifier for Ed25519Verifier {
    fn verify(
        &self,
        public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), UpdateError> {
        if public_key.iter().all(|&b| b == 0) {
            return Err(UpdateError::NoKey(
                "update public key is all zeros".to_owned(),
            ));
        }
        if signature.iter().all(|&b| b == 0) {
            return Err(UpdateError::BadSignature(
                "update signature is all zeros".to_owned(),
            ));
        }
        if message.is_empty() {
            return Err(UpdateError::Malformed(
                "canonical manifest payload is empty".to_owned(),
            ));
        }
        let key = ed25519_dalek::VerifyingKey::from_bytes(public_key).map_err(|_| {
            UpdateError::NoKey("the update public key is not a valid Ed25519 key".to_owned())
        })?;
        let sig = ed25519_dalek::Signature::from_bytes(signature);
        key.verify_strict(message, &sig).map_err(|_| {
            UpdateError::BadSignature(
                "the update signature does not match the release key".to_owned(),
            )
        })
    }
}

/// Decode and validate a base64-encoded 32-byte raw Ed25519 public key and 64-byte signature.
pub fn decode_ed25519_key_and_sig(
    public_key_b64: &str,
    signature_b64: &str,
) -> Result<([u8; 32], [u8; 64]), UpdateError> {
    let key_bytes = decode_base64(public_key_b64.trim()).map_err(|_| {
        UpdateError::NoKey("the update public key is not valid base64".to_owned())
    })?;
    let key: [u8; 32] = key_bytes.try_into().map_err(|_| {
        UpdateError::NoKey("the update public key must be a 32-byte raw Ed25519 key".to_owned())
    })?;

    let sig_bytes = decode_base64(signature_b64.trim()).map_err(|_| {
        UpdateError::BadSignature("the manifest signature is not valid base64".to_owned())
    })?;
    let sig: [u8; 64] = sig_bytes.try_into().map_err(|_| {
        UpdateError::BadSignature("the manifest signature must be a 64-byte Ed25519 signature".to_owned())
    })?;

    Ok((key, sig))
}

fn is_valid_iso_date_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 10 {
        return false;
    }
    b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn is_valid_platform_name(s: &str) -> bool {
    let Some((os, arch)) = s.split_once('-') else {
        return false;
    };
    !os.is_empty()
        && !arch.is_empty()
        && os.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && arch
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Validate all fields of an [`UpdateManifest`] (excluding cryptographic signature verification).
pub fn validate_manifest_shape(manifest: &UpdateManifest) -> Result<UpdateManifest, UpdateError> {
    if manifest.version.trim().is_empty() || parse_version(&manifest.version).is_none() {
        return Err(UpdateError::Malformed(
            "version is not a valid version number".to_owned(),
        ));
    }
    if manifest.released_at.trim().is_empty() || !is_valid_iso_date_prefix(&manifest.released_at) {
        return Err(UpdateError::Malformed(
            "releasedAt is not a valid ISO-8601 date".to_owned(),
        ));
    }
    assert_secure_url(&manifest.url)?;

    let sha256 = manifest.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(UpdateError::Malformed(
            "sha256 must be 64 lowercase hexadecimal digits".to_owned(),
        ));
    }

    if manifest.size == 0 {
        return Err(UpdateError::Malformed(
            "size must be a positive integer".to_owned(),
        ));
    }
    if manifest.size > MAX_INSTALLER_BYTES {
        return Err(UpdateError::TooLarge {
            max_bytes: MAX_INSTALLER_BYTES,
        });
    }

    if let Some(ref min_v) = manifest.min_version
        && parse_version(min_v).is_none()
    {
        return Err(UpdateError::Malformed(
            "minVersion is not a valid version number".to_owned(),
        ));
    }

    if let Some(ref plat) = manifest.platform
        && !is_valid_platform_name(plat)
    {
        return Err(UpdateError::Malformed(
            "platform must be a lowercase <os>-<arch> identifier".to_owned(),
        ));
    }

    if manifest.signature.trim().is_empty() {
        return Err(UpdateError::BadSignature("signature is missing".to_owned()));
    }

    let mut normalized = manifest.clone();
    normalized.sha256 = sha256;
    Ok(normalized)
}

/// Parse, validate shape, and verify a manifest JSON payload using a custom [`SignatureVerifier`].
pub fn verify_manifest_with(
    raw_json: &str,
    public_key_b64: &str,
    verifier: &dyn SignatureVerifier,
) -> Result<UpdateManifest, UpdateError> {
    if public_key_b64.trim().is_empty() {
        return Err(UpdateError::NoKey(
            "no update public key is configured".to_owned(),
        ));
    }
    let parsed: UpdateManifest = serde_json::from_str(raw_json)
        .map_err(|e| UpdateError::Malformed(format!("invalid JSON: {e}")))?;
    let manifest = validate_manifest_shape(&parsed)?;
    let (pk, sig) = decode_ed25519_key_and_sig(public_key_b64, &manifest.signature)?;
    let canonical = canonical_manifest_bytes(&manifest);
    verifier.verify(&pk, &canonical, &sig)?;
    Ok(manifest)
}

/// Parse, validate shape, and verify a manifest JSON payload with [`Ed25519Verifier`].
pub fn verify_manifest(
    raw_json: &str,
    public_key_b64: &str,
) -> Result<UpdateManifest, UpdateError> {
    verify_manifest_with(raw_json, public_key_b64, &Ed25519Verifier)
}

/// Enforce that a manifest targets `expected_platform`.
pub fn assert_manifest_platform(
    manifest: &UpdateManifest,
    expected_platform: &str,
) -> Result<(), UpdateError> {
    let actual = manifest_platform(manifest);
    if actual != expected_platform {
        return Err(UpdateError::WrongPlatform {
            expected: expected_platform.to_owned(),
            actual: actual.to_owned(),
        });
    }
    Ok(())
}

// ================================================================================================
// Feed configuration & live network check / verified download
// ================================================================================================

fn configured_feed_url_with(
    channel: &str,
    env_channel_url: Option<&str>,
    env_url: Option<&str>,
    compiled_url: Option<&str>,
) -> Option<String> {
    let candidate = if channel.eq_ignore_ascii_case("beta") {
        env_channel_url.or(env_url).or(compiled_url)
    } else {
        env_url.or(compiled_url)
    };
    let trimmed = candidate?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let platform = current_platform().unwrap_or("win-x64");
    Some(feed_url_for_platform(trimmed, platform))
}

/// Resolve the configured update feed URL for `channel` (`"stable"` or `"beta"`).
///
/// Checks `ZN_UPDATE_URL_BETA` (when `channel == "beta"`), `ZN_UPDATE_URL`, and the
/// compile-time `option_env!("ZN_UPDATE_URL")`, rewriting `/latest.json` for the current platform.
pub fn configured_feed_url(channel: &str) -> Option<String> {
    let env_beta = std::env::var("ZN_UPDATE_URL_BETA").ok();
    let env_main = std::env::var("ZN_UPDATE_URL").ok();
    configured_feed_url_with(
        channel,
        env_beta.as_deref(),
        env_main.as_deref(),
        option_env!("ZN_UPDATE_URL"),
    )
}

/// The committed public half of the release key.
const RELEASE_PUBKEY: &str = include_str!("../../../assets/update-pubkey.txt");

/// The base64 Ed25519 key updates are verified with, fixed when Zinc is built: `ZN_UPDATE_PUBKEY`
/// (CI passes an unset variable as an empty string), else the committed release key. It is never
/// read from the running environment, where any program could name its own key.
pub fn configured_public_key() -> Option<&'static str> {
    option_env!("ZN_UPDATE_PUBKEY")
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .or_else(|| Some(RELEASE_PUBKEY.trim()).filter(|key| !key.is_empty()))
}

/// Why a build without a key installs nothing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const NO_UPDATE_KEY_MESSAGE: &str = "This copy of Zinc has no update key, so it cannot \
check that an update is genuine. Download the new version by hand from the Zinc website.";

/// Default local directory for downloaded verified update installers.
pub fn default_updates_dir() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    {
        PathBuf::from("updates")
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Ok(override_dir) = std::env::var("ZN_UPDATE_DIR") {
            let trimmed = override_dir.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        #[cfg(target_os = "windows")]
        {
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                return PathBuf::from(local_app_data)
                    .join("zotero-next-gpui")
                    .join("updates");
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("Zinc")
                    .join("updates");
            }
        }
        if let Ok(xdg_cache) = std::env::var("XDG_CACHE_HOME") {
            return PathBuf::from(xdg_cache).join("zinc").join("updates");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".cache")
                .join("zinc")
                .join("updates");
        }
        std::env::temp_dir().join("zinc-updates")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn updater_agent(timeout: Duration) -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(8)
        .timeout_global(Some(timeout))
        .build();
    Agent::new_with_config(config)
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_manifest_text(feed_url: &str) -> Result<String, UpdateError> {
    assert_secure_url(feed_url)?;
    fetch_text(feed_url)
}

/// A small UTF-8 text file, at most [`MAX_MANIFEST_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn fetch_text(feed_url: &str) -> Result<String, UpdateError> {
    fetch_text_up_to(feed_url, MAX_MANIFEST_BYTES)
}

/// A UTF-8 text document of at most `max_bytes`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn fetch_text_up_to(feed_url: &str, max_bytes: u64) -> Result<String, UpdateError> {
    let agent = updater_agent(Duration::from_secs(20));
    let resp = agent
        .get(feed_url)
        .header("User-Agent", "zinc-updater")
        .header("Accept", "application/json, application/octet-stream")
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(UpdateError::Http {
            status,
            message: format!("update server responded with HTTP {status}"),
        });
    }

    if let Some(len) = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && len > max_bytes
    {
        return Err(UpdateError::TooLarge { max_bytes });
    }

    let mut reader = resp.into_body().into_reader();
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        if n == 0 {
            break;
        }
        if (bytes.len() as u64) + (n as u64) > max_bytes {
            return Err(UpdateError::TooLarge { max_bytes });
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    String::from_utf8(bytes)
        .map_err(|_| UpdateError::Malformed("update manifest is not valid UTF-8".to_owned()))
}

#[cfg(not(target_arch = "wasm32"))]
fn check_for_update_from_url(
    feed_url: &str,
    current_version: &str,
    public_key: Option<&str>,
    expected_platform: &str,
    verifier: &dyn SignatureVerifier,
) -> UpdateCheckOutcome {
    if parse_version(current_version).is_none() {
        return UpdateCheckOutcome::Error(
            "This development build cannot be updated automatically.".to_owned(),
        );
    }

    let raw = match fetch_manifest_text(feed_url) {
        Ok(text) => text,
        Err(err) => return UpdateCheckOutcome::Error(err.to_string()),
    };

    let Some(public_key) = public_key else {
        return UpdateCheckOutcome::Error(
            UpdateError::Disabled(NO_UPDATE_KEY_MESSAGE.to_owned()).to_string(),
        );
    };
    let manifest = match verify_manifest_with(&raw, public_key, verifier) {
        Ok(m) => m,
        Err(err) => return UpdateCheckOutcome::Error(err.to_string()),
    };

    if let Err(err) = assert_manifest_platform(&manifest, expected_platform) {
        return UpdateCheckOutcome::Error(err.to_string());
    }

    if !is_newer(&manifest.version, current_version) {
        return UpdateCheckOutcome::UpToDate;
    }

    if !meets_min_version(current_version, manifest.min_version.as_deref()) {
        let min_v = manifest.min_version.clone().unwrap_or_default();
        return UpdateCheckOutcome::Error(
            UpdateError::MinVersionNotMet {
                current: current_version.to_owned(),
                min_version: min_v,
            }
            .to_string(),
        );
    }

    UpdateCheckOutcome::UpdateAvailable(manifest)
}

/// Check the configured update feed for a newer verified release of Zinc.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_for_update(current_version: &str, channel: &str) -> UpdateCheckOutcome {
    let Some(feed_url) = configured_feed_url(channel) else {
        return UpdateCheckOutcome::NoFeedConfigured;
    };
    let Some(platform) = current_platform() else {
        return UpdateCheckOutcome::Error(
            "Automatic updates are not supported on this platform.".to_owned(),
        );
    };
    check_for_update_from_url(
        &feed_url,
        current_version,
        configured_public_key(),
        platform,
        &Ed25519Verifier,
    )
}

/// Check for updates (not applicable in browser WASM builds).
#[cfg(target_arch = "wasm32")]
pub fn check_for_update(_current_version: &str, _channel: &str) -> UpdateCheckOutcome {
    UpdateCheckOutcome::NoFeedConfigured
}

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_version_for_filename(version: &str) -> String {
    version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn installer_filename(manifest: &UpdateManifest) -> String {
    let v = sanitize_version_for_filename(&manifest.version);
    match manifest_platform(manifest) {
        "linux-x64" => format!(".zinc-update-{v}.AppImage.download"),
        "darwin-arm64" | "darwin-x64" => format!("zinc-update-{v}.app.zip"),
        _ => {
            let path_part = manifest
                .url
                .split(['?', '#'])
                .next()
                .unwrap_or("");
            let lower = path_part.to_ascii_lowercase();
            let ext = if lower.ends_with(".zip") {
                "zip"
            } else if lower.ends_with(".msi") {
                "msi"
            } else {
                "exe"
            };
            format!("Zinc-{v}-setup.{ext}")
        }
    }
}

/// Stream-download an update installer into `dest_dir`, enforcing HTTPS, platform matching,
/// strict byte cap (`min(manifest.size, MAX_INSTALLER_BYTES)`), exact byte count, and SHA-256
/// digest before renaming the file into its final verified path.
///
/// `on_progress(received, total)` is called once before the first byte and after every chunk;
/// `total` is the size the signed feed declares, so the caller can show a percentage.
#[cfg(not(target_arch = "wasm32"))]
pub fn download_verified_update(
    manifest: &UpdateManifest,
    dest_dir: &Path,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, UpdateError> {
    let normalized = validate_manifest_shape(manifest)?;
    if let Some(expected_plat) = current_platform() {
        assert_manifest_platform(&normalized, expected_plat)?;
    }

    let max_allowed = normalized.size.min(MAX_INSTALLER_BYTES);
    fs::create_dir_all(dest_dir).map_err(|e| UpdateError::Io(e.to_string()))?;

    let final_path = dest_dir.join(installer_filename(&normalized));
    let part_path = PathBuf::from(format!("{}.part", final_path.display()));
    let _ = fs::remove_file(&part_path);

    let agent = updater_agent(Duration::from_secs(300));
    let resp = agent
        .get(&normalized.url)
        .header("User-Agent", "zinc-updater")
        .header("Accept", "application/octet-stream")
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(UpdateError::Http {
            status,
            message: format!("installer download responded with HTTP {status}"),
        });
    }

    if let Some(content_len) = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && content_len > max_allowed
    {
        return Err(UpdateError::TooLarge {
            max_bytes: max_allowed,
        });
    }

    let mut reader = resp.into_body().into_reader();
    let mut file = File::create(&part_path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    on_progress(0, normalized.size);

    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err(UpdateError::Network(e.to_string()));
            }
        };

        // Strict stream cap: refuse and stop immediately if server exceeds manifest.size or MAX_INSTALLER_BYTES.
        if received.saturating_add(n as u64) > max_allowed {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(UpdateError::TooLarge {
                max_bytes: max_allowed,
            });
        }

        if let Err(e) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(UpdateError::Io(e.to_string()));
        }
        hasher.update(&buf[..n]);
        received += n as u64;
        on_progress(received, normalized.size);
    }

    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(UpdateError::Io(e.to_string()));
    }
    drop(file);

    if received != normalized.size {
        let _ = fs::remove_file(&part_path);
        return Err(UpdateError::SizeMismatch {
            expected: normalized.size,
            actual: received,
        });
    }

    let actual_sha = hasher.finalize_hex();
    if actual_sha != normalized.sha256 {
        let _ = fs::remove_file(&part_path);
        return Err(UpdateError::HashMismatch {
            expected: normalized.sha256,
            actual: actual_sha,
        });
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        UpdateError::Io(e.to_string())
    })?;

    Ok(final_path)
}

/// Download a verified update installer (unavailable in browser WASM builds).
#[cfg(target_arch = "wasm32")]
pub fn download_verified_update(
    _manifest: &UpdateManifest,
    _dest_dir: &Path,
    _on_progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, UpdateError> {
    Err(UpdateError::Disabled(
        "Automatic updates are not available in browser WASM builds.".to_owned(),
    ))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::http_client::encode_base64;
    use std::thread;

    #[test]
    fn installed_version_reads_each_package_layout() {
        let root = std::env::temp_dir().join(format!("zn-installed-version-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let case = |name: &str, file: &str, text: &str, exe: &str| {
            let base = root.join(name);
            let path = base.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::create_dir_all(base.join(exe)).unwrap();
            fs::write(&path, text).unwrap();
            installed_version_near(&base.join(exe))
        };
        // Windows and the Linux tar.gz: next to the executable; a BOM and a newline are ignored.
        let win = case("win", "version.txt", "\u{feff}0.3.0+6aaf8f4d-20261203\r\n", "");
        assert_eq!(win.as_deref(), Some("0.3.0+6aaf8f4d-20261203"));
        // macOS: Zinc.app/Contents/MacOS/zinc-gpui reads Contents/Resources/version.txt.
        let mac = case("mac", "Contents/Resources/version.txt", "0.3.0+6aaf8f4d-20261203\n", "Contents/MacOS");
        assert_eq!(mac.as_deref(), Some("0.3.0+6aaf8f4d-20261203"));
        // AppImage: usr/bin/zinc-gpui reads usr/share/zinc/version.txt.
        let appimage = case("appimage", "usr/share/zinc/version.txt", "0.3.0+6aaf8f4d-20261203\n", "usr/bin");
        assert_eq!(appimage.as_deref(), Some("0.3.0+6aaf8f4d-20261203"));
        // cargo-packager .deb / AppImage: usr/bin/zinc-gpui reads usr/lib/zinc-gpui/version.txt.
        let packager = case("packager", "usr/lib/zinc-gpui/version.txt", "0.3.0+6aaf8f4d-20261203\n", "usr/bin");
        assert_eq!(packager.as_deref(), Some("0.3.0+6aaf8f4d-20261203"));
        // A development build has no version.txt; a file that is not a version counts as none.
        assert_eq!(installed_version_near(&root.join("missing")), None);
        assert_eq!(case("junk", "version.txt", "not a version", ""), None);
        let _ = fs::remove_dir_all(&root);
    }

    fn sample_manifest(url: &str, payload: &[u8]) -> UpdateManifest {
        let sig = encode_base64(&[0x42u8; 64]);
        UpdateManifest {
            version: "0.2.0+1a2b3c4d-20261201".to_owned(),
            released_at: "2026-12-01T09:00:00Z".to_owned(),
            notes: "Faster PDF rendering and bug fixes.".to_owned(),
            url: url.to_owned(),
            sha256: sha256_hex(payload),
            size: payload.len() as u64,
            min_version: Some("0.1.0".to_owned()),
            platform: current_platform().map(str::to_owned),
            signature: sig,
        }
    }

    #[test]
    fn canonical_manifest_bytes_sorts_keys_recursively_and_strips_signature() {
        let m = UpdateManifest {
            version: "0.2.0+1a2b3c4d-20261201".to_owned(),
            released_at: "2026-12-01T09:00:00Z".to_owned(),
            notes: "Hello".to_owned(),
            url: "https://updates.example.org/Zinc-0.2.0.exe".to_owned(),
            sha256: "ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789".to_owned(),
            size: 12345,
            min_version: Some("0.1.0".to_owned()),
            platform: Some("linux-x64".to_owned()),
            signature: "SHOULD_NOT_APPEAR".to_owned(),
        };

        let bytes = canonical_manifest_bytes(&m);
        let text = String::from_utf8(bytes).expect("utf-8 canonical JSON");
        assert_eq!(
            text,
            r#"{"minVersion":"0.1.0","notes":"Hello","platform":"linux-x64","releasedAt":"2026-12-01T09:00:00Z","sha256":"abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789","size":12345,"url":"https://updates.example.org/Zinc-0.2.0.exe","version":"0.2.0+1a2b3c4d-20261201"}"#
        );

        // Nested objects also sort recursively.
        let nested = serde_json::json!({
            "signature": "omit-me",
            "z": 1,
            "a": { "d": 4, "b": 2 }
        });
        assert_eq!(
            String::from_utf8(canonical_json_bytes(&nested)).unwrap(),
            r#"{"a":{"b":2,"d":4},"z":1}"#
        );
    }

    #[test]
    fn version_parsing_and_comparison_handles_four_part_prerelease_and_build_stamps() {
        assert!(parse_version("dev").is_none());
        assert!(parse_version("").is_none());
        assert!(parse_version("1.x").is_none());
        assert!(parse_version("1.2.3.4.5").is_none());

        let p = parse_version("0.2.0+1a2b3c4d-20261201").expect("build stamp");
        assert_eq!(p.release, vec![0, 2, 0]);
        assert_eq!(p.commit.as_deref(), Some("1a2b3c4d"));
        assert_eq!(p.date, 20261201);
        assert_eq!(display_version("0.2.0+1a2b3c4d-20261201"), "0.2.0 (2026-12-01)");

        // Numeric ordering and 4-part versions
        assert_eq!(compare_versions("1.10.0", "1.9.0").unwrap(), Ordering::Greater);
        assert_eq!(compare_versions("0.2.7.1", "0.2.7").unwrap(), Ordering::Greater);
        assert_eq!(compare_versions("0.2.7.0", "0.2.7").unwrap(), Ordering::Equal);

        // Pre-release vs final
        assert_eq!(compare_versions("0.2.0-beta.1", "0.2.0").unwrap(), Ordering::Less);
        assert_eq!(compare_versions("0.2.0-beta.2", "0.2.0-beta.10").unwrap(), Ordering::Less);

        // Build date ordering; commit hash alone does not affect order
        assert_eq!(
            compare_versions("0.2.0+aaaa1111-20261201", "0.2.0+bbbb2222-20261201").unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            compare_versions("0.2.0+aaaa1111-20261202", "0.2.0+bbbb2222-20261201").unwrap(),
            Ordering::Greater
        );

        // minVersion enforcement
        assert!(meets_min_version("0.1.0", Some("0.1.0")));
        assert!(meets_min_version("0.2.0", Some("0.1.5")));
        assert!(!meets_min_version("0.1.0", Some("0.1.5")));
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(!is_newer("0.2.0", "dev"));
    }

    #[test]
    fn sha256_matches_standard_nist_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn rejects_non_https_urls_and_platform_mismatch() {
        let err = assert_secure_url("http://updates.example.org/Zinc-0.2.0.exe").unwrap_err();
        assert!(matches!(err, UpdateError::InsecureUrl(_)));
        assert!(assert_secure_url("https://updates.example.org/Zinc-0.2.0.exe").is_ok());

        // Production helper strictly rejects even loopback http://
        assert!(matches!(
            assert_secure_url_inner("http://127.0.0.1:8080/latest.json", false),
            Err(UpdateError::InsecureUrl(_))
        ));

        // Platform mismatch rejection
        let mut m = sample_manifest("https://updates.example.org/Zinc.AppImage", b"installer");
        m.platform = Some("linux-x64".to_owned());
        let plat_err = assert_manifest_platform(&m, "win-x64").unwrap_err();
        assert_eq!(
            plat_err,
            UpdateError::WrongPlatform {
                expected: "win-x64".to_owned(),
                actual: "linux-x64".to_owned(),
            }
        );

        // Feed URL rewriting per platform
        assert_eq!(
            feed_url_for_platform("https://updates.example.org/latest.json", "win-x64"),
            "https://updates.example.org/latest.json"
        );
        assert_eq!(
            feed_url_for_platform("https://updates.example.org/latest.json?v=1", "darwin-arm64"),
            "https://updates.example.org/latest-darwin-arm64.json?v=1"
        );
    }

    #[test]
    fn verifies_real_ed25519_signatures_and_rejects_forgeries() {
        use ed25519_dalek::{Signer, SigningKey};
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let pk_b64 = encode_base64(signing.verifying_key().as_bytes());
        let mut m = sample_manifest("https://updates.example.org/Zinc-0.2.0.exe", b"hello");
        m.signature = encode_base64(&signing.sign(&canonical_manifest_bytes(&m)).to_bytes());
        let json = serde_json::to_string(&m).unwrap();
        let verified = verify_manifest(&json, &pk_b64).expect("correctly signed manifest");
        assert_eq!(verified.version, m.version);

        // Any change to a signed field breaks the signature.
        let mut tampered = m.clone();
        tampered.url = "https://updates.example.org/evil.exe".to_owned();
        assert!(matches!(
            verify_manifest(&serde_json::to_string(&tampered).unwrap(), &pk_b64),
            Err(UpdateError::BadSignature(_))
        ));

        // A well-formed signature from another key is rejected (the old check only looked at lengths).
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let mut forged = m.clone();
        forged.signature = encode_base64(&other.sign(&canonical_manifest_bytes(&m)).to_bytes());
        assert!(matches!(
            verify_manifest(&serde_json::to_string(&forged).unwrap(), &pk_b64),
            Err(UpdateError::BadSignature(_))
        ));

        // Wrong key length rejected
        let short_key = encode_base64(&[0x11u8; 16]);
        assert!(matches!(
            verify_manifest(&json, &short_key),
            Err(UpdateError::NoKey(_))
        ));

        // Wrong signature length rejected
        let mut bad_sig_m = m.clone();
        bad_sig_m.signature = encode_base64(&[0x22u8; 32]);
        assert!(matches!(
            verify_manifest(&serde_json::to_string(&bad_sig_m).unwrap(), &pk_b64),
            Err(UpdateError::BadSignature(_))
        ));
    }

    /// The published 0.3.1 Windows feed, signed by the release script (gpui-ui/scripts/release.ts
    /// via the project's release key), must verify: the canonical bytes here match what it signed.
    #[test]
    fn published_release_feed_verifies_with_the_release_key() {
        let feed = r####"{
  "version": "0.3.1+011b954c-20261203",
  "releasedAt": "2026-12-03T16:00:51.441Z",
  "notes": "### Fixed\n\n- **Updates and the version shown in Settings:** Settings > Updates always said \"Zinc 0.1.0\", and the update check compared releases against 0.1.0. It now shows the installed version, so an installed release is no longer offered itself again as an update. A copy built from source says \"development build\" and does not update itself.\n\nThis also completes 0.3.0: see its notes for everything new in 0.3.x.\n",
  "url": "https://github.com/ABorakati/zinc/releases/download/v0.3.1/Zinc-Setup-0.3.1-011b954c-20261203.exe",
  "sha256": "2e092ec56fc09bdbcf8d6d82253ab4965a76b3beb5b47437a036f0aeddd3ef5a",
  "size": 54794655,
  "signature": "ufp3kgQ//+ffUZz0iBhr8L/s+JrABk+NYrydE806edjd4mh+XpE16vMRNidtNBilEMIATJE2i3TatUkOOw2lBQ=="
}"####;
        let pk = "+PnErG48Zh3waE1a2j+qhZwS65uGagtrYeFBpdVt678=";
        let m = verify_manifest(feed, pk).expect("published 0.3.1 feed verifies");
        assert_eq!(m.version, "0.3.1+011b954c-20261203");
        let changed = feed.replace("54794655", "54794656");
        assert!(matches!(verify_manifest(&changed, pk), Err(UpdateError::BadSignature(_))));
    }

    /// The published v0.8.1 Velopack package list (`zinc-packages.json` + `.sig`), signed by
    /// the release key, must verify with `Ed25519Verifier` (`verify_strict`), and any single-byte
    /// modification to the payload or signature must be rejected.
    #[test]
    fn published_v0_8_1_packages_manifest_verifies_with_the_release_key() {
        let packages_json = concat!(
            "{\n",
            "  \"packages\": [\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.1-linux-x64-full.nupkg\",\n",
            "      \"version\": \"0.8.1\",\n",
            "      \"size\": 86020316,\n",
            "      \"sha256\": \"3a02d81efb3cc43118d5d95ebe22862c41853841727b469f14670d9f32f5d7d2\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.1-linux-x64-delta.nupkg\",\n",
            "      \"version\": \"0.8.1\",\n",
            "      \"size\": 71455635,\n",
            "      \"sha256\": \"9287f0e45dbf67b375e18e82578fddcc5f9ad0b5cdd23b86ede66488cd5c2175\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.0-linux-x64-full.nupkg\",\n",
            "      \"version\": \"0.8.0\",\n",
            "      \"size\": 83304116,\n",
            "      \"sha256\": \"03492ec84767b5630de0119b007b765439ba0a226d78ff10fd2d06116eaa8b36\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.1-osx-arm64-full.nupkg\",\n",
            "      \"version\": \"0.8.1\",\n",
            "      \"size\": 65435710,\n",
            "      \"sha256\": \"a65d650e4dd630dd7d87d14dc23595080a16bd4a45dd953c0c92b04c6bfd23e5\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.1-osx-arm64-delta.nupkg\",\n",
            "      \"version\": \"0.8.1\",\n",
            "      \"size\": 40797345,\n",
            "      \"sha256\": \"975021f17b69ccfcb9be5a4b9e95dae3655f2024146b0a9fca7d06f827e29112\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.0-osx-arm64-full.nupkg\",\n",
            "      \"version\": \"0.8.0\",\n",
            "      \"size\": 59753757,\n",
            "      \"sha256\": \"0bb2630194cdf2da669f49703cd3c46e4a341a54bd84c906041d8ee82b8e4bea\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.1-full.nupkg\",\n",
            "      \"version\": \"0.8.1\",\n",
            "      \"size\": 80940428,\n",
            "      \"sha256\": \"98631426f00754619369f5e4cbfdfdf546b6263738dcdb17707df9a7b21781c7\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.1-delta.nupkg\",\n",
            "      \"version\": \"0.8.1\",\n",
            "      \"size\": 47400359,\n",
            "      \"sha256\": \"e8e9a167fec74773d9d6b48f98cf44a49536d4c242a01ae9752a92664b413ff8\"\n",
            "    },\n",
            "    {\n",
            "      \"file\": \"Zinc-0.8.0-full.nupkg\",\n",
            "      \"version\": \"0.8.0\",\n",
            "      \"size\": 89572288,\n",
            "      \"sha256\": \"0854efb74d1b37453608ce6137a6cc4610759611ae38d96dfec58e9f92ea38cd\"\n",
            "    }\n",
            "  ]\n",
            "}\n",
        );
        let sig_b64 = "9Aoga/7aU7odTexObDEWV5FC0Ab7e1hMuICS5KHvJy4Pv4Se+6AICp8gR6REBpLh5qXOk8SkRnVQOh48iapXBQ==";
        let pk_b64 = RELEASE_PUBKEY.trim();
        let (key, sig) = decode_ed25519_key_and_sig(pk_b64, sig_b64).expect("decode key/sig");
        Ed25519Verifier
            .verify(&key, packages_json.as_bytes(), &sig)
            .expect("published v0.8.1 zinc-packages.json verifies");

        let tampered = packages_json.replace("86020316", "86020317");
        assert!(matches!(
            Ed25519Verifier.verify(&key, tampered.as_bytes(), &sig),
            Err(UpdateError::BadSignature(_))
        ));

        let mut flipped_sig = sig;
        flipped_sig[0] ^= 0x01;
        assert!(matches!(
            Ed25519Verifier.verify(&key, packages_json.as_bytes(), &flipped_sig),
            Err(UpdateError::BadSignature(_))
        ));
    }

    #[test]
    fn a_build_without_a_key_refuses_every_update() {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind local test server");
        let url = format!(
            "http://127.0.0.1:{}/latest.json",
            server.server_addr().to_ip().expect("ip addr").port()
        );
        // Well formed, with a signature of the right length that nobody can check.
        let manifest = sample_manifest("https://updates.example.org/Zinc.exe", b"payload");
        let body = serde_json::to_string(&manifest).expect("manifest");
        let worker = thread::spawn(move || {
            if let Ok(request) = server.recv() {
                let _ = request.respond(tiny_http::Response::from_string(body));
            }
        });
        let outcome = check_for_update_from_url(
            &url,
            "0.1.0",
            None,
            manifest_platform(&manifest),
            &Ed25519Verifier,
        );
        worker.join().expect("server");
        let UpdateCheckOutcome::Error(message) = outcome else {
            panic!("expected a refusal, got {outcome:?}");
        };
        assert_eq!(message, NO_UPDATE_KEY_MESSAGE);
    }

    #[test]
    fn download_verified_update_checks_sha256_and_aborts_oversize_stream() {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind local test server");
        let port = server.server_addr().to_ip().expect("ip addr").port();

        let good_payload: Vec<u8> = (0..131_072u32).map(|i| (i % 251) as u8).collect();
        let good_for_srv = good_payload.clone();
        let bad_hash_payload = vec![0x99u8; 4096];
        let oversize_payload = vec![0x77u8; 256 * 1024]; // 256 KiB, exceeds declared 64 KiB

        let srv_handle = thread::spawn(move || {
            for _ in 0..3 {
                let Ok(req) = server.recv() else {
                    break;
                };
                match req.url() {
                    "/good.exe" => {
                        let _ = req.respond(tiny_http::Response::from_data(good_for_srv.clone()));
                    }
                    "/bad-hash.exe" => {
                        let _ =
                            req.respond(tiny_http::Response::from_data(bad_hash_payload.clone()));
                    }
                    "/oversize.exe" => {
                        // Stream without Content-Length (Chunked / unknown size) so the streaming
                        // chunk cap is exercised directly.
                        let cursor = std::io::Cursor::new(oversize_payload.clone());
                        let _ = req.respond(tiny_http::Response::new(
                            tiny_http::StatusCode(200),
                            vec![],
                            cursor,
                            None,
                            None,
                        ));
                    }
                    _ => {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                }
            }
        });

        let dest = std::env::temp_dir().join(format!(
            "zn_updater_test_{}_{}",
            std::process::id(),
            port
        ));
        let _ = fs::remove_dir_all(&dest);

        // 1. Valid download passes SHA-256 verification and writes exact bytes
        let good_manifest = sample_manifest(
            &format!("http://127.0.0.1:{port}/good.exe"),
            &good_payload,
        );
        let mut seen: Vec<(u64, u64)> = Vec::new();
        let saved = download_verified_update(&good_manifest, &dest, &mut |r, t| seen.push((r, t)))
            .expect("valid download should verify");
        assert_eq!(fs::read(&saved).expect("read saved"), good_payload);
        // Progress starts at 0, never goes back, and ends at the declared size.
        let size = good_payload.len() as u64;
        assert_eq!(seen.first(), Some(&(0, size)));
        assert_eq!(seen.last(), Some(&(size, size)));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress went backwards: {seen:?}");

        // 2. Hash mismatch is rejected and does not leave partial file behind
        let mut hash_manifest = sample_manifest(
            &format!("http://127.0.0.1:{port}/bad-hash.exe"),
            &vec![0x11u8; 4096],
        );
        hash_manifest.version = "0.2.1".to_owned();
        let hash_err = download_verified_update(&hash_manifest, &dest, &mut |_, _| {}).unwrap_err();
        assert!(matches!(hash_err, UpdateError::HashMismatch { .. }));

        // 3. Oversize stream (> declared manifest.size) aborts immediately with TooLarge
        let mut oversize_manifest = sample_manifest(
            &format!("http://127.0.0.1:{port}/oversize.exe"),
            &vec![0x77u8; 64 * 1024],
        );
        oversize_manifest.version = "0.2.2".to_owned();
        let size_err = download_verified_update(&oversize_manifest, &dest, &mut |_, _| {}).unwrap_err();
        assert!(matches!(size_err, UpdateError::TooLarge { .. }));

        // Ensure no lingering `.part` files remain after errors
        let leftover_parts: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftover_parts.is_empty(), "leftover .part files: {leftover_parts:?}");

        let _ = srv_handle.join();
        let _ = fs::remove_dir_all(&dest);
    }
}
