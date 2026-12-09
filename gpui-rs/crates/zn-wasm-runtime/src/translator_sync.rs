//! Optional, user-triggered synchronization of upstream Zotero translators (`zotero/translators`)
//! into Zinc's per-user data directory (`<data_dir>/translators`).
//!
//! Zinc itself is dual-licensed `MIT OR Apache-2.0` and does **not** bundle Zotero's AGPL-3.0
//! translators. Users who want Zotero's 700+ site-specific translators alongside Zinc's built-in
//! pure-Rust HTML metadata extractor can download, update, or remove them on demand from
//! Settings > Plugins.

use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Default GitHub tarball URL for the latest upstream `zotero/translators` default branch.
pub const DEFAULT_ZOTERO_TRANSLATORS_TARBALL_URL: &str =
    "https://api.github.com/repos/zotero/translators/tarball/master";

/// Default minimum valid `.js` translator count required before replacing an existing set.
pub const DEFAULT_MIN_TRANSLATORS_FOR_SYNC: usize = 50;

#[cfg(not(target_arch = "wasm32"))]
const MAX_TARBALL_DOWNLOAD_BYTES: usize = 40 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_TAR_UNCOMPRESSED_BYTES: usize = 128 * 1024 * 1024;

/// Metadata recorded in `<translators_dir>/.source.json` by Zinc UI sync or `zinc-vendor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatorSourceInfo {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    #[serde(default)]
    pub count: usize,
}

/// Summary returned after syncing optional Zotero translators into `<data_dir>/translators`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatorSyncResult {
    pub dir: String,
    pub count: usize,
    pub web_count: usize,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub fetched_at: String,
}

/// Resolves Zinc's per-user data directory for optional synced translators:
/// `<ZN_DATA_DIR>` when overridden, else `<platform data dir>/zotero-next`.
#[cfg(not(target_arch = "wasm32"))]
pub fn default_user_translators_base_dir() -> PathBuf {
    if let Some(over) = zn_base::util::platform_dirs::data_dir_override() {
        return over;
    }
    let base = zn_base::util::platform_dirs::data_dir(&zn_base::util::platform_dirs::DirInput::default());
    PathBuf::from(base).join("zotero-next")
}

/// Resolves `<default_user_translators_base_dir()>/translators`.
#[cfg(not(target_arch = "wasm32"))]
pub fn default_user_translators_dir() -> PathBuf {
    default_user_translators_base_dir().join("translators")
}

/// Reads `<dir>/.source.json` written by UI sync or `zinc-vendor update-translators`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_translator_source_info(dir: &Path) -> Option<TranslatorSourceInfo> {
    let raw = fs::read_to_string(dir.join(".source.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Removes the user-synced `<data_dir>/translators` directory if it exists.
/// Returns `true` if a directory was removed.
#[cfg(not(target_arch = "wasm32"))]
pub fn remove_synced_translators(data_dir: &Path) -> anyhow::Result<bool> {
    let target = data_dir.join("translators");
    if !target.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&target)?;
    Ok(true)
}

/// Downloads a `.tar.gz` archive of Zotero `.js` translators (e.g.
/// [`DEFAULT_ZOTERO_TRANSLATORS_TARBALL_URL`]), validates headers, writes them atomically into
/// `<data_dir>/translators`, and records `.source.json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_zotero_translators(
    data_dir: &Path,
    source_url: &str,
    min_translators: usize,
) -> anyhow::Result<TranslatorSyncResult> {
    use anyhow::{Context, bail};

    let trimmed = source_url.trim();
    if !(trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost"))
    {
        bail!("translator sync source must be an HTTPS URL");
    }

    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .new_agent();

    let mut resp = agent
        .get(trimmed)
        .header("User-Agent", "Zinc/1.0 (+https://github.com/ABorakati/zinc)")
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("downloading translator archive from {trimmed}"))?;

    let mut gz = Vec::new();
    resp.body_mut()
        .as_reader()
        .take((MAX_TARBALL_DOWNLOAD_BYTES + 1) as u64)
        .read_to_end(&mut gz)
        .context("reading translator tarball body")?;
    if gz.len() > MAX_TARBALL_DOWNLOAD_BYTES {
        bail!("translator archive exceeded {} bytes", MAX_TARBALL_DOWNLOAD_BYTES);
    }

    let mut tar_bytes = Vec::new();
    flate2::read::GzDecoder::new(&gz[..])
        .take((MAX_TAR_UNCOMPRESSED_BYTES + 1) as u64)
        .read_to_end(&mut tar_bytes)
        .context("decompressing translator archive")?;
    if tar_bytes.len() > MAX_TAR_UNCOMPRESSED_BYTES {
        bail!("decompressed translator archive exceeded limit");
    }

    let (files, commit) = extract_top_level_js_from_tar(&tar_bytes);
    let mut valid_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut web_count = 0usize;

    for (name, bytes) in files {
        if let Some(is_web) = validate_translator_header(&bytes) {
            if is_web {
                web_count += 1;
            }
            valid_files.insert(name, bytes);
        }
    }

    let count = valid_files.len();
    if count < min_translators {
        bail!(
            "archive contained only {count} valid translators (expected at least {min_translators})"
        );
    }

    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data directory {}", data_dir.display()))?;
    let tag = unique_sync_tag();
    let staging = data_dir.join(format!("translators.new-{tag}"));
    let target = data_dir.join("translators");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;

    let fetched_at = utc_iso_now();
    let write_res = (|| -> anyhow::Result<()> {
        for (name, bytes) in &valid_files {
            fs::write(staging.join(name), bytes)
                .with_context(|| format!("writing translator {name}"))?;
        }
        let info = TranslatorSourceInfo {
            source: trimmed.to_owned(),
            commit: commit.clone(),
            fetched_at: Some(fetched_at.clone()),
            count,
        };
        fs::write(
            staging.join(".source.json"),
            format!("{}\n", serde_json::to_string_pretty(&info)?),
        )?;
        swap_directories(&staging, &target, &tag)?;
        Ok(())
    })();

    let _ = fs::remove_dir_all(&staging);
    write_res?;

    Ok(TranslatorSyncResult {
        dir: target.to_string_lossy().into_owned(),
        count,
        web_count,
        source: trimmed.to_owned(),
        commit,
        fetched_at,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_translator_header(bytes: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(bytes).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.starts_with('{') {
        return None;
    }
    let mut stream = serde_json::Deserializer::from_str(trimmed).into_iter::<serde_json::Value>();
    let serde_json::Value::Object(header) = stream.next()?.ok()? else {
        return None;
    };
    let id = header.get("translatorID").and_then(|v| v.as_str())?;
    if id.trim().is_empty() {
        return None;
    }
    let ttype = header
        .get("translatorType")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Some((ttype & 4) != 0)
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_top_level_js_from_tar(tar: &[u8]) -> (BTreeMap<String, Vec<u8>>, Option<String>) {
    let mut files = BTreeMap::new();
    let mut commit = None;
    let mut pos = 0usize;
    let mut pax_path: Option<String> = None;
    let mut gnu_long_name: Option<String> = None;

    while pos + 512 <= tar.len() {
        let header = &tar[pos..pos + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let typeflag = header[156];
        let size = parse_tar_size(&header[124..136]).unwrap_or(0);
        let data_start = pos + 512;
        let Some(data_end) = data_start.checked_add(size) else {
            break;
        };
        if data_end > tar.len() {
            break;
        }
        let payload = &tar[data_start..data_end];
        let padded = (size + 511) & !511;
        pos = data_start.saturating_add(padded);

        match typeflag {
            b'x' => {
                if let Ok(text) = std::str::from_utf8(payload) {
                    pax_path = parse_pax_path(text);
                }
                continue;
            }
            b'L' => {
                let raw = std::str::from_utf8(payload)
                    .unwrap_or("")
                    .trim_end_matches('\0');
                if !raw.is_empty() {
                    gnu_long_name = Some(raw.to_owned());
                }
                continue;
            }
            b'0' | 0 => {}
            _ => {
                pax_path = None;
                gnu_long_name = None;
                continue;
            }
        }

        let path = pax_path
            .take()
            .or_else(|| gnu_long_name.take())
            .unwrap_or_else(|| parse_ustar_path(header));

        let trimmed = path.trim_start_matches("./");
        let Some((root, rest)) = trimmed.split_once('/') else {
            continue;
        };
        if commit.is_none() {
            commit = commit_of_tar_root(root);
        }
        if rest.is_empty()
            || rest.contains('/')
            || rest.contains('\\')
            || rest.starts_with('.')
            || !rest.ends_with(".js")
        {
            continue;
        }
        files.insert(rest.to_owned(), payload.to_vec());
    }

    (files, commit)
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_tar_size(field: &[u8]) -> Option<usize> {
    if field.first().copied() == Some(0x80) {
        let mut val: u64 = 0;
        for &b in &field[1..] {
            val = (val << 8) | u64::from(b);
        }
        return usize::try_from(val).ok();
    }
    let s = std::str::from_utf8(field)
        .ok()?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if s.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(s, 8).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_ustar_path(header: &[u8]) -> String {
    let name = cstr_slice(&header[0..100]);
    let prefix = cstr_slice(&header[345..500]);
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cstr_slice(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_pax_path(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some((_, rest)) = line.split_once(' ') else {
            continue;
        };
        if let Some(val) = rest.strip_prefix("path=") {
            return Some(val.to_owned());
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn commit_of_tar_root(root: &str) -> Option<String> {
    let (_, tail) = root.rsplit_once('-')?;
    ((7..=40).contains(&tail.len())
        && tail
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| tail.to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn unique_sync_tag() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

#[cfg(not(target_arch = "wasm32"))]
fn swap_directories(staging: &Path, target: &Path, tag: &str) -> anyhow::Result<()> {
    let backup = target.with_file_name(format!("translators.old-{tag}"));
    let had_target = target.exists();
    if had_target {
        let _ = fs::remove_dir_all(&backup);
        fs::rename(target, &backup)?;
    }
    if let Err(err) = fs::rename(staging, target) {
        if had_target {
            let _ = fs::rename(&backup, target);
        }
        return Err(err.into());
    }
    if had_target {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn utc_iso_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    // Civil date from Unix epoch days (Howard Hinnant algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::TranslatorCatalog;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    use std::net::TcpListener;

    fn build_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, body) in entries {
            let mut hdr = [0u8; 512];
            let nb = name.as_bytes();
            hdr[..nb.len()].copy_from_slice(nb);
            hdr[100..108].copy_from_slice(b"0000644\0");
            let size_oct = format!("{:011o}\0", body.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[136..148].copy_from_slice(b"00000000000\0");
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
            let cksum = format!("{sum:06o}\0 ");
            hdr[148..156].copy_from_slice(cksum.as_bytes());
            tar.extend_from_slice(&hdr);
            tar.extend_from_slice(body);
            let pad = (512 - (body.len() % 512)) % 512;
            tar.extend(std::iter::repeat_n(0u8, pad));
        }
        tar.extend(std::iter::repeat_n(0u8, 1024));
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn sync_downloads_tarball_writes_source_info_and_removes_cleanly() {
        let tr1 = br#"{"translatorID":"11111111-1111-1111-1111-111111111111","label":"Site A","target":"^https://a\\.example/","priority":100,"translatorType":4}
function detectWeb(){return "journalArticle";}
function doWeb(){}"#;
        let tr2 = br#"{"translatorID":"22222222-2222-2222-2222-222222222222","label":"BibTeX Stub","priority":100,"translatorType":3}
function doImport(){}"#;
        let gz = build_tar_gz(&[
            ("zotero-translators-9d04f4b/Site A.js", tr1),
            ("zotero-translators-9d04f4b/BibTeX Stub.js", tr2),
            ("zotero-translators-9d04f4b/sub/nested.js", tr1), // ignored (not top-level)
            ("zotero-translators-9d04f4b/not-a-translator.js", b"console.log('hi')"),
        ]);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let gz_clone = gz.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                gz_clone.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.write_all(&gz_clone).unwrap();
        });

        let data_dir = std::env::temp_dir().join(format!("zn-tr-sync-{}", unique_sync_tag()));
        let url = format!("http://{addr}/tarball/master");
        let res = sync_zotero_translators(&data_dir, &url, 2).expect("sync translators");
        server.join().unwrap();

        assert_eq!(res.count, 2);
        assert_eq!(res.web_count, 1);
        assert_eq!(res.commit.as_deref(), Some("9d04f4b"));

        let target_dir = data_dir.join("translators");
        let info = read_translator_source_info(&target_dir).expect(".source.json");
        assert_eq!(info.count, 2);
        assert_eq!(info.commit.as_deref(), Some("9d04f4b"));

        let catalog = TranslatorCatalog::from_dir(&target_dir);
        assert_eq!(catalog.count(), 2);
        assert_eq!(catalog.list_web().len(), 1);

        assert!(remove_synced_translators(&data_dir).unwrap());
        assert!(!target_dir.exists());
        assert!(!remove_synced_translators(&data_dir).unwrap());

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn sync_refuses_insecure_non_https_remote_url() {
        let data_dir = std::env::temp_dir().join(format!("zn-tr-sync-err-{}", unique_sync_tag()));
        let err = sync_zotero_translators(&data_dir, "http://evil.example/tar.gz", 1).unwrap_err();
        assert!(err.to_string().contains("HTTPS"), "{err}");
    }
}
