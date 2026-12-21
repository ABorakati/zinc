//! Optional, user-triggered download, installation, status inspection, and removal of the
//! Static Hermes `zinc-citeproc-worker` binary (compiled from upstream `citeproc-js`,
//! CPAL-1.0 / AGPL-3.0) into Zinc's per-user vendor directory
//! (`<data_dir>/vendor/zinc-citeproc-worker[.exe]`).
//!
//! Zinc itself is licensed under `Apache-2.0` and does **not** bundle `zinc-citeproc-worker`.
//! By default, Zinc uses its built-in pure-Rust `citeproc-rs` engine. Users who want Zotero's
//! exact JavaScript formatter can install or remove `zinc-citeproc-worker` on demand from
//! **Settings > Cite > Formatting mode** with zero restart required.

use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use std::env;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Cursor, Read};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::{Context, Result, bail};
#[cfg(not(target_arch = "wasm32"))]
use sha2::{Digest, Sha256};

/// Pinned upstream `citeproc-js` version compiled into `zinc-citeproc-worker`.
pub const CITEPROC_JS_VERSION: &str = "2.4.63";

/// Platform-specific GitHub Release archive URL for `zinc-citeproc-worker` v0.1.0. Empty where
/// the release has no archive: see [`citeproc_js_download_available`].
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub const CITEPROC_JS_TARBALL_URL: &str = "https://github.com/ABorakati/zinc-citeproc-worker/releases/download/v0.1.0/zinc-citeproc-worker-x86_64-pc-windows-msvc.zip";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const CITEPROC_JS_TARBALL_URL: &str = "https://github.com/ABorakati/zinc-citeproc-worker/releases/download/v0.1.0/zinc-citeproc-worker-aarch64-apple-darwin.tar.gz";
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub const CITEPROC_JS_TARBALL_URL: &str = "https://github.com/ABorakati/zinc-citeproc-worker/releases/download/v0.1.0/zinc-citeproc-worker-x86_64-apple-darwin.tar.gz";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const CITEPROC_JS_TARBALL_URL: &str = "https://github.com/ABorakati/zinc-citeproc-worker/releases/download/v0.1.0/zinc-citeproc-worker-x86_64-unknown-linux-gnu.tar.gz";
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
)))]
pub const CITEPROC_JS_TARBALL_URL: &str = "";

/// Verified SHA-256 hex digest of the `zinc-citeproc-worker` v0.1.0 release archive for this
/// target (from `ABorakati/zinc-citeproc-worker` `v0.1.0` `SHA256SUMS.txt` / `manifest.json`).
/// Empty where the release has no archive.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub const CITEPROC_JS_TARBALL_SHA256: &str =
    "bdea87f731edd3989085252a6f52524bb8999eca4d60f36fa47c2e7e918bdfcc";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const CITEPROC_JS_TARBALL_SHA256: &str =
    "94e79dee0754e44707661491063984cf3cd291215abed097c6f9236593e2f8d2";
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub const CITEPROC_JS_TARBALL_SHA256: &str =
    "db053fe78f3d34a7dc6e6e650f1a6983f22d0701e9c427bcc37d2b773d9d9329";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const CITEPROC_JS_TARBALL_SHA256: &str =
    "b040e2aa2ed415742261295a05a61270063c7a84bb3e06d6b36524f9ea48cdca";
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
)))]
pub const CITEPROC_JS_TARBALL_SHA256: &str = "";

/// Whether there is a `zinc-citeproc-worker` download for this platform.
pub fn citeproc_js_download_available() -> bool {
    !CITEPROC_JS_TARBALL_URL.is_empty()
}

/// Canonical worker binary filename expected by Zinc's discovery logic.
#[cfg(windows)]
pub const CITEPROC_JS_FILENAME: &str = "zinc-citeproc-worker.exe";
#[cfg(not(windows))]
pub const CITEPROC_JS_FILENAME: &str = "zinc-citeproc-worker";

/// Alias for [`CITEPROC_JS_FILENAME`].
pub const CITEPROC_WORKER_FILENAME: &str = CITEPROC_JS_FILENAME;

/// Sidecar provenance record written into `<user_vendor_dir>/.citeproc-source.json`.
#[cfg(not(target_arch = "wasm32"))]
const CITEPROC_SOURCE_META_FILENAME: &str = ".citeproc-source.json";

#[cfg(not(target_arch = "wasm32"))]
const MAX_TARBALL_DOWNLOAD_BYTES: usize = 25 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_TAR_UNCOMPRESSED_BYTES: usize = 40 * 1024 * 1024;

/// Where the active `zinc-citeproc-worker` came from (or why it is absent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CiteprocJsSource {
    /// No `zinc-citeproc-worker` found in any search path.
    NotInstalled,
    /// Explicitly disabled via `ZN_CITEPROC_WORKER=0|off|none|false` (or `ZN_CITEPROC_JS`).
    EnvDisabled,
    /// Loaded from an explicit path in `ZN_CITEPROC_WORKER` (or `ZN_CITEPROC_JS`).
    EnvOverride,
    /// Installed inside Zinc's per-user `<data_dir>/vendor/` directory (can be removed from Settings).
    UserVendor,
    /// Loaded from another discovered location (app install folder, config dir, or browser page glue).
    External,
}

/// Metadata recorded in `<user_vendor_dir>/.citeproc-source.json` when installed via Zinc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteprocSourceInfo {
    pub version: String,
    pub source: String,
    pub sha256: String,
    pub installed_at: String,
}

/// Snapshot of optional `zinc-citeproc-worker` installation state for Settings UI and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteprocJsStatus {
    pub installed: bool,
    pub source: CiteprocJsSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vendor_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// True when the active worker resides inside Zinc's user vendor directory and can be cleanly
    /// removed from Settings without touching external/env paths.
    pub is_user_managed: bool,
}

impl Default for CiteprocJsStatus {
    fn default() -> Self {
        Self {
            installed: false,
            source: CiteprocJsSource::NotInstalled,
            path: None,
            default_vendor_dir: None,
            version: None,
            size_bytes: None,
            is_user_managed: false,
        }
    }
}

/// Result returned after downloading and installing `zinc-citeproc-worker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteprocJsInstallResult {
    pub path: String,
    pub size_bytes: u64,
    pub version: String,
    pub sha256: String,
}

/// Inspect the current optional `zinc-citeproc-worker` installation state.
pub fn citeproc_js_status() -> CiteprocJsStatus {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let env_override = env::var("ZN_CITEPROC_WORKER")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                env::var("ZN_CITEPROC_JS")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let vendor_dir = crate::user_vendor_dir();
        let discovered = crate::discover_citeproc_js();
        citeproc_js_status_from(env_override.as_deref(), &vendor_dir, discovered.as_deref())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let glue = crate::web_citeproc::glue_present();
        CiteprocJsStatus {
            installed: glue,
            source: if glue {
                CiteprocJsSource::External
            } else {
                CiteprocJsSource::NotInstalled
            },
            path: None,
            default_vendor_dir: None,
            version: None,
            size_bytes: None,
            is_user_managed: false,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn citeproc_js_status_from(
    env_override: Option<&str>,
    user_vendor_dir: &Path,
    discovered: Option<&Path>,
) -> CiteprocJsStatus {
    let default_vendor_dir = Some(user_vendor_dir.display().to_string());

    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "off" | "none" | "false"
        ) {
            return CiteprocJsStatus {
                installed: false,
                source: CiteprocJsSource::EnvDisabled,
                path: None,
                default_vendor_dir,
                version: None,
                size_bytes: None,
                is_user_managed: false,
            };
        }
    }

    let Some(path) = discovered else {
        return CiteprocJsStatus {
            installed: false,
            source: CiteprocJsSource::NotInstalled,
            path: None,
            default_vendor_dir,
            version: None,
            size_bytes: None,
            is_user_managed: false,
        };
    };

    let is_env_override = env_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|raw| paths_match(path, Path::new(raw)));

    let direct_user_path = user_vendor_dir.join(CITEPROC_WORKER_FILENAME);
    let nested_user_path = user_vendor_dir
        .join("citeproc")
        .join(CITEPROC_WORKER_FILENAME);
    let is_user_managed = !is_env_override
        && (paths_match(path, &direct_user_path) || paths_match(path, &nested_user_path));

    let source = if is_env_override {
        CiteprocJsSource::EnvOverride
    } else if is_user_managed {
        CiteprocJsSource::UserVendor
    } else {
        CiteprocJsSource::External
    };

    let size_bytes = fs::metadata(path).ok().map(|m| m.len());
    let version = if is_user_managed {
        read_source_info(user_vendor_dir).map(|info| info.version)
    } else {
        None
    };

    CiteprocJsStatus {
        installed: true,
        source,
        path: Some(path.display().to_string()),
        default_vendor_dir,
        version,
        size_bytes,
        is_user_managed,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_source_info(vendor_dir: &Path) -> Option<CiteprocSourceInfo> {
    let raw = fs::read_to_string(vendor_dir.join(CITEPROC_SOURCE_META_FILENAME)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// The digest a download must match. Without one (a platform with no download, see
/// [`citeproc_js_download_available`]) nothing is installed: the archive holds a program Zinc
/// runs.
#[cfg(not(target_arch = "wasm32"))]
fn known_sha256(expected: Option<&str>) -> Result<&str> {
    expected
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context(
            "There is no citeproc-js download for this type of computer yet. Zinc uses its \
             built-in formatter.",
        )
}

/// Download the `zinc-citeproc-worker` release archive (default [`CITEPROC_JS_TARBALL_URL`]),
/// verify it against `expected_sha256` (required), extract `zinc-citeproc-worker[.exe]`, and
/// install it atomically into `dest_vendor_dir/zinc-citeproc-worker[.exe]`.
#[cfg(not(target_arch = "wasm32"))]
pub fn download_and_install_citeproc_js(
    dest_vendor_dir: &Path,
    source_url: &str,
    expected_sha256: Option<&str>,
) -> Result<CiteprocJsInstallResult> {
    // Checked first: a platform with no download has an empty URL as well as no digest.
    let expected = known_sha256(expected_sha256)?;
    let trimmed = source_url.trim();
    if !(trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost"))
    {
        bail!("citeproc-js worker download URL must use HTTPS");
    }

    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .new_agent();

    let mut resp = agent
        .get(trimmed)
        .header("User-Agent", "Zinc/1.0 (+https://github.com/ABorakati/zinc)")
        .call()
        .with_context(|| format!("downloading citeproc-js worker archive from {trimmed}"))?;

    let mut archive = Vec::new();
    resp.body_mut()
        .as_reader()
        .take((MAX_TARBALL_DOWNLOAD_BYTES + 1) as u64)
        .read_to_end(&mut archive)
        .context("reading citeproc-js worker archive body")?;
    if archive.len() > MAX_TARBALL_DOWNLOAD_BYTES {
        bail!(
            "citeproc-js worker archive exceeded {} bytes",
            MAX_TARBALL_DOWNLOAD_BYTES
        );
    }

    install_citeproc_js_from_tarball_bytes(
        &archive,
        dest_vendor_dir,
        Some(expected),
        Some(trimmed),
        Some(CITEPROC_JS_VERSION),
    )
}

/// Verify and extract `zinc-citeproc-worker[.exe]` from an in-memory `.tar.gz`/`.tgz` or `.zip`
/// archive and write it atomically into `dest_vendor_dir/zinc-citeproc-worker[.exe]`.
#[cfg(not(target_arch = "wasm32"))]
pub fn install_citeproc_js_from_tarball_bytes(
    archive_bytes: &[u8],
    dest_vendor_dir: &Path,
    expected_sha256: Option<&str>,
    source_url: Option<&str>,
    version: Option<&str>,
) -> Result<CiteprocJsInstallResult> {
    if archive_bytes.is_empty() {
        bail!("citeproc-js worker archive is empty");
    }
    if archive_bytes.len() > MAX_TARBALL_DOWNLOAD_BYTES {
        bail!(
            "citeproc-js worker archive exceeded {} bytes",
            MAX_TARBALL_DOWNLOAD_BYTES
        );
    }

    let expected = known_sha256(expected_sha256)?;
    let actual_sha256 = sha256_hex(archive_bytes);
    if !actual_sha256.eq_ignore_ascii_case(expected) {
        bail!(
            "citeproc-js worker archive SHA-256 mismatch (expected {}, got {})",
            expected.to_ascii_lowercase(),
            actual_sha256
        );
    }

    let bin_bytes = if is_zip_bytes(archive_bytes) {
        extract_worker_from_zip(archive_bytes)?
    } else {
        let mut tar_bytes = Vec::new();
        flate2::read::GzDecoder::new(archive_bytes)
            .take((MAX_TAR_UNCOMPRESSED_BYTES + 1) as u64)
            .read_to_end(&mut tar_bytes)
            .context("decompressing citeproc-js worker archive")?;
        if tar_bytes.len() > MAX_TAR_UNCOMPRESSED_BYTES {
            bail!(
                "decompressed citeproc-js worker archive exceeded {} bytes",
                MAX_TAR_UNCOMPRESSED_BYTES
            );
        }
        extract_worker_from_tar(&tar_bytes)
            .ok_or_else(|| anyhow::anyhow!("archive did not contain {CITEPROC_WORKER_FILENAME}"))?
    };

    if bin_bytes.is_empty() {
        bail!("extracted {CITEPROC_WORKER_FILENAME} is empty");
    }

    fs::create_dir_all(dest_vendor_dir)
        .with_context(|| format!("creating {}", dest_vendor_dir.display()))?;

    let target_path = dest_vendor_dir.join(CITEPROC_WORKER_FILENAME);
    let tmp_path = dest_vendor_dir.join(format!(
        ".{CITEPROC_WORKER_FILENAME}.tmp.{}",
        std::process::id()
    ));
    fs::write(&tmp_path, &bin_bytes)
        .with_context(|| format!("writing temporary file {}", tmp_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&tmp_path, perms)
            .with_context(|| format!("setting executable mode on {}", tmp_path.display()))?;
    }

    if let Err(rename_err) = fs::rename(&tmp_path, &target_path) {
        // On Windows `fs::rename` fails when the destination exists; fall back to remove + rename.
        if target_path.exists() {
            let _ = fs::remove_file(&target_path);
            if let Err(err2) = fs::rename(&tmp_path, &target_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err2).with_context(|| format!("installing {}", target_path.display()));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(rename_err)
                .with_context(|| format!("installing {}", target_path.display()));
        }
    }

    // Remove any legacy JS bundle and stale bytecode/snapshot caches.
    remove_sidecar_caches(dest_vendor_dir);

    let resolved_version = version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(CITEPROC_JS_VERSION)
        .to_owned();
    let meta = CiteprocSourceInfo {
        version: resolved_version.clone(),
        source: source_url.unwrap_or(CITEPROC_JS_TARBALL_URL).to_owned(),
        sha256: actual_sha256.clone(),
        installed_at: format_utc_now(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&meta) {
        let _ = fs::write(dest_vendor_dir.join(CITEPROC_SOURCE_META_FILENAME), json);
    }

    Ok(CiteprocJsInstallResult {
        path: target_path.display().to_string(),
        size_bytes: bin_bytes.len() as u64,
        version: resolved_version,
        sha256: actual_sha256,
    })
}

/// Remove the user-managed `zinc-citeproc-worker` from `dest_vendor_dir` (plus any sidecar
/// metadata or legacy JS/cache files). Returns `true` if a worker binary was removed.
#[cfg(not(target_arch = "wasm32"))]
pub fn remove_user_citeproc_js(dest_vendor_dir: &Path) -> Result<bool> {
    let mut removed = false;
    for candidate in [
        dest_vendor_dir.join(CITEPROC_WORKER_FILENAME),
        dest_vendor_dir
            .join("citeproc")
            .join(CITEPROC_WORKER_FILENAME),
    ] {
        if candidate.is_file() {
            fs::remove_file(&candidate)
                .with_context(|| format!("removing {}", candidate.display()))?;
            removed = true;
        }
    }

    let meta_path = dest_vendor_dir.join(CITEPROC_SOURCE_META_FILENAME);
    if meta_path.is_file() {
        let _ = fs::remove_file(&meta_path);
    }
    remove_sidecar_caches(dest_vendor_dir);

    Ok(removed)
}

#[cfg(not(target_arch = "wasm32"))]
fn remove_sidecar_caches(vendor_dir: &Path) {
    for rel in [
        "citeproc_commonjs.js",
        "citeproc_commonjs.qbc",
        "citeproc_commonjs.v8snap",
        "citeproc_commonjs.js.qbc",
        "citeproc_commonjs.js.v8snap",
        "citeproc/citeproc_commonjs.js",
        "citeproc/citeproc_commonjs.qbc",
        "citeproc/citeproc_commonjs.v8snap",
        "citeproc/citeproc_commonjs.js.qbc",
        "citeproc/citeproc_commonjs.js.v8snap",
    ] {
        let p = vendor_dir.join(rel);
        if p.is_file() {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_zip_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && (bytes.starts_with(b"PK\x03\x04")
            || bytes.starts_with(b"PK\x05\x06")
            || bytes.starts_with(b"PK\x07\x08"))
}

#[cfg(not(target_arch = "wasm32"))]
fn is_matching_worker_entry(entry_name: &str) -> bool {
    let normalized = entry_name.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    let file_name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    file_name == CITEPROC_WORKER_FILENAME
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_worker_from_zip(zip_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip_bytes)).context("opening citeproc-js worker zip")?;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .with_context(|| format!("reading zip entry #{i}"))?;
        if entry.is_dir() {
            continue;
        }
        if let Ok(name) = entry.name()
            && is_matching_worker_entry(&name)
        {
            let mut out = Vec::new();
            entry
                .take((MAX_TAR_UNCOMPRESSED_BYTES + 1) as u64)
                .read_to_end(&mut out)
                .context("extracting worker binary from zip")?;
            if out.len() > MAX_TAR_UNCOMPRESSED_BYTES {
                bail!(
                    "extracted worker binary exceeded {} bytes",
                    MAX_TAR_UNCOMPRESSED_BYTES
                );
            }
            return Ok(out);
        }
    }
    bail!("zip archive did not contain {CITEPROC_WORKER_FILENAME}")
}

#[cfg(not(target_arch = "wasm32"))]
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_worker_from_tar(tar: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let mut next_long_name: Option<String> = None;

    while pos + 512 <= tar.len() {
        let header = &tar[pos..pos + 512];
        pos += 512;

        if header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_tar_octal(&header[124..136])?;
        let typeflag = header[156];

        let data_end = pos.checked_add(size)?;
        if data_end > tar.len() {
            return None;
        }
        let content = &tar[pos..data_end];
        let padded = (size + 511) & !511;
        pos = pos.checked_add(padded)?;

        match typeflag {
            // GNU LongName ('L')
            b'L' => {
                let raw = trim_nul(content);
                next_long_name = Some(String::from_utf8_lossy(raw).into_owned());
                continue;
            }
            // PAX extended header ('x') — look for `path=...`
            b'x' => {
                if let Some(p) = parse_pax_path(content) {
                    next_long_name = Some(p);
                }
                continue;
            }
            // Global PAX header ('g') — skip
            b'g' => continue,
            _ => {}
        }

        let entry_name = if let Some(long) = next_long_name.take() {
            long
        } else {
            let name = String::from_utf8_lossy(trim_nul(&header[0..100])).into_owned();
            let prefix = String::from_utf8_lossy(trim_nul(&header[345..500])).into_owned();
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        };

        let is_regular = typeflag == 0 || typeflag == b'0';
        if !is_regular {
            continue;
        }

        if is_matching_worker_entry(&entry_name) {
            return Some(content.to_vec());
        }
    }

    None
}

#[cfg(not(target_arch = "wasm32"))]
fn trim_nul(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_tar_octal(field: &[u8]) -> Option<usize> {
    if field.first().is_some_and(|&b| b & 0x80 != 0) {
        let mut val: u128 = u128::from(field[0] & 0x7f);
        for &b in &field[1..] {
            val = (val << 8) | u128::from(b);
        }
        return usize::try_from(val).ok();
    }
    let s = std::str::from_utf8(trim_nul(field)).ok()?.trim();
    if s.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(s, 8).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_pax_path(content: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?;
    let mut rest = text;
    while !rest.is_empty() {
        let space = rest.find(' ')?;
        let len: usize = rest[..space].parse().ok()?;
        if len == 0 || len > rest.len() {
            break;
        }
        let record = &rest[space + 1..len];
        let trimmed = record.trim_end_matches('\n');
        if let Some(val) = trimmed.strip_prefix("path=") {
            return Some(val.to_owned());
        }
        rest = &rest[len..];
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn format_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use std::path::PathBuf;
    use zip::write::SimpleFileOptions;

    fn make_synthetic_tgz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in entries {
            let mut hdr = [0u8; 512];
            let name_bytes = name.as_bytes();
            hdr[..name_bytes.len()].copy_from_slice(name_bytes);
            hdr[100..108].copy_from_slice(b"0000755\0");
            hdr[108..116].copy_from_slice(b"0000000\0");
            hdr[116..124].copy_from_slice(b"0000000\0");
            let size_octal = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(size_octal.as_bytes());
            hdr[136..148].copy_from_slice(b"00000000000\0");
            hdr[148..156].fill(b' ');
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let cksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
            let cksum_str = format!("{cksum:06o}\0 ");
            hdr[148..156].copy_from_slice(cksum_str.as_bytes());
            tar.extend_from_slice(&hdr);
            tar.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            tar.resize(tar.len() + pad, 0);
        }
        tar.resize(tar.len() + 1024, 0);

        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    fn make_synthetic_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            for (name, data) in entries {
                zw.start_file(*name, SimpleFileOptions::default()).unwrap();
                zw.write_all(data).unwrap();
            }
            zw.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn unique_tmp(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "zn_citeproc_install_{label}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn install_tgz_verifies_sha256_extracts_and_removes_cleanly() {
        let bin = b"\x7fELF-fake-worker-binary";
        let tgz = make_synthetic_tgz(&[
            ("README.md", b"docs"),
            (&format!("bin/{CITEPROC_WORKER_FILENAME}"), bin),
        ]);
        let expected_sha = sha256_hex(&tgz);

        let tmp = unique_tmp("tgz");
        let vendor_dir = tmp.join("vendor");

        // Wrong SHA-256 is rejected before writing anything.
        let bad = install_citeproc_js_from_tarball_bytes(
            &tgz,
            &vendor_dir,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            Some("https://example.test/worker.tar.gz"),
            Some("2.4.63"),
        );
        assert!(bad.is_err());
        assert!(!vendor_dir.join(CITEPROC_WORKER_FILENAME).exists());

        // Matching SHA-256 installs cleanly and records provenance.
        let res = install_citeproc_js_from_tarball_bytes(
            &tgz,
            &vendor_dir,
            Some(&expected_sha),
            Some("https://example.test/worker.tar.gz"),
            Some("2.4.63"),
        )
        .expect("tar.gz install should succeed");
        let installed_path = PathBuf::from(&res.path);
        assert!(installed_path.is_file());
        assert_eq!(res.size_bytes, bin.len() as u64);
        assert_eq!(res.version, "2.4.63");
        assert_eq!(res.sha256, expected_sha);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&installed_path).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "worker binary must be executable");
        }

        // Status detects UserVendor + version + user-managed flag.
        let status = citeproc_js_status_from(None, &vendor_dir, Some(&installed_path));
        assert!(status.installed);
        assert_eq!(status.source, CiteprocJsSource::UserVendor);
        assert!(status.is_user_managed);
        assert_eq!(status.version.as_deref(), Some("2.4.63"));
        assert_eq!(status.size_bytes, Some(bin.len() as u64));

        // Env override takes precedence and is NOT user-managed.
        let env_status = citeproc_js_status_from(
            Some(installed_path.to_str().unwrap()),
            &vendor_dir,
            Some(&installed_path),
        );
        assert_eq!(env_status.source, CiteprocJsSource::EnvOverride);
        assert!(!env_status.is_user_managed);

        // Disabled via env is detected explicitly.
        let disabled = citeproc_js_status_from(Some("off"), &vendor_dir, None);
        assert!(!disabled.installed);
        assert_eq!(disabled.source, CiteprocJsSource::EnvDisabled);

        // Removal deletes binary + metadata cleanly.
        assert!(remove_user_citeproc_js(&vendor_dir).unwrap());
        assert!(!installed_path.exists());
        assert!(!vendor_dir.join(CITEPROC_SOURCE_META_FILENAME).exists());
        assert!(!remove_user_citeproc_js(&vendor_dir).unwrap());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn install_zip_extracts_worker_and_cleans_legacy_files() {
        let bin = b"MZ-fake-worker-binary";
        let zip_bytes = make_synthetic_zip(&[
            ("README.md", b"docs"),
            (CITEPROC_WORKER_FILENAME, bin),
        ]);
        let tmp = unique_tmp("zip");
        let vendor_dir = tmp.join("vendor");
        fs::create_dir_all(vendor_dir.join("citeproc")).unwrap();
        let legacy = vendor_dir.join("citeproc_commonjs.js");
        fs::write(&legacy, b"legacy").unwrap();

        let res = install_citeproc_js_from_tarball_bytes(
            &zip_bytes,
            &vendor_dir,
            Some(&sha256_hex(&zip_bytes)),
            Some("https://example.test/worker.zip"),
            Some("2.4.63"),
        )
        .expect("zip install should succeed");
        let installed = PathBuf::from(&res.path);
        assert_eq!(fs::read(&installed).unwrap(), bin);
        assert!(!legacy.exists(), "legacy citeproc_commonjs.js must be cleaned up");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_archives_missing_or_empty_worker() {
        let tmp = unique_tmp("bad");
        let vendor_dir = tmp.join("vendor");

        for archive in [
            make_synthetic_tgz(&[("README.md", b"hello")]),
            make_synthetic_tgz(&[(CITEPROC_WORKER_FILENAME, b"")]),
            make_synthetic_zip(&[("README.md", b"hello")]),
        ] {
            let digest = sha256_hex(&archive);
            assert!(
                install_citeproc_js_from_tarball_bytes(
                    &archive,
                    &vendor_dir,
                    Some(&digest),
                    None,
                    None,
                )
                .is_err()
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refuses_to_install_without_a_known_checksum() {
        // A platform has both an archive and its digest, or neither.
        assert_eq!(
            citeproc_js_download_available(),
            !CITEPROC_JS_TARBALL_SHA256.is_empty()
        );
        let tmp = unique_tmp("nosum");
        let vendor_dir = tmp.join("vendor");
        let archive = make_synthetic_tgz(&[(CITEPROC_WORKER_FILENAME, b"worker")]);
        for digest in [None, Some("")] {
            assert!(
                install_citeproc_js_from_tarball_bytes(&archive, &vendor_dir, digest, None, None)
                    .is_err()
            );
            // Refused before the URL (empty on a platform with no download) is looked at.
            let err = download_and_install_citeproc_js(&vendor_dir, "", digest).unwrap_err();
            assert!(format!("{err:#}").contains("no citeproc-js download"), "{err:#}");
        }
        assert!(!vendor_dir.join(CITEPROC_WORKER_FILENAME).exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_sidecar_caches_cleans_legacy_js_qbc_and_v8snap_variants() {
        let tmp = unique_tmp("sidecar");
        let vendor_dir = tmp.join("vendor");
        fs::create_dir_all(vendor_dir.join("citeproc")).unwrap();

        let sidecars = [
            "citeproc_commonjs.js",
            "citeproc_commonjs.qbc",
            "citeproc_commonjs.v8snap",
            "citeproc_commonjs.js.qbc",
            "citeproc_commonjs.js.v8snap",
            "citeproc/citeproc_commonjs.js",
            "citeproc/citeproc_commonjs.qbc",
            "citeproc/citeproc_commonjs.v8snap",
            "citeproc/citeproc_commonjs.js.qbc",
            "citeproc/citeproc_commonjs.js.v8snap",
        ];
        for rel in sidecars {
            fs::write(vendor_dir.join(rel), b"stale-cache").unwrap();
        }
        let unrelated = vendor_dir.join("other.qbc");
        fs::write(&unrelated, b"keep-me").unwrap();

        remove_sidecar_caches(&vendor_dir);

        for rel in sidecars {
            assert!(
                !vendor_dir.join(rel).exists(),
                "expected legacy/sidecar file {rel} to be removed"
            );
        }
        assert!(
            unrelated.is_file(),
            "unrelated files in vendor_dir must not be deleted"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
