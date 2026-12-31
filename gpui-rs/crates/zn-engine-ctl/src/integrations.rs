//! Cross-platform Word add-in & browser connector (Chrome / Edge / Chromium / Firefox)
//! integration status, installation, and extension-folder helpers.
//!
//! Ported from `core/src/integrations/api.ts` for Bun-free native execution across
//! Windows, macOS, and Linux:
//! - `GET  /api/integrations`                     -> [`IntegrationsStatus`]
//! - `POST /api/integrations/word/install|uninstall`
//! - `POST /api/integrations/chrome/install|uninstall`
//! - `POST /api/integrations/chrome/open`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zn_base::types::{ApiRequest, ApiResponse};

/// Published / unpacked Chromium extension ID for the Zinc browser connector.
pub const CONNECTOR_EXTENSION_ID: &str = "pakgagonakcalfbmckaolkpidcojacaf";

/// Firefox WebExtension ID for the Zinc browser connector.
pub const FIREFOX_EXTENSION_ID: &str = "zinc@borakati.com";

/// Native messaging host identifier registered with Chrome, Chromium, Edge, and Firefox.
pub const NATIVE_HOST_NAME: &str = "org.zinc.connector_host";

/// Host identifier used before the rename; only read to migrate and remove old registrations.
#[cfg(not(target_arch = "wasm32"))]
const LEGACY_NATIVE_HOST_NAME: &str = "com.zotero_next.connector_host";

const NATIVE_HOST_DESCRIPTION: &str =
    "Zinc Connector host: saves from the browser extension into the Zinc library";

/// File name of the browser-connector host binary shipped beside `zinc-gpui`.
#[cfg(not(target_arch = "wasm32"))]
const HOST_BINARY: &str = if cfg!(target_os = "windows") {
    "zinc-host.exe"
} else {
    "zinc-host"
};

/// File name of the host binary before the rename (old `~/.local/bin` copies on Linux).
#[cfg(not(target_arch = "wasm32"))]
const LEGACY_HOST_BINARY: &str = "zotero-next-host";

const CHROME_HOST_KEY: &str =
    r"HKCU\Software\Google\Chrome\NativeMessagingHosts\org.zinc.connector_host";
const EDGE_HOST_KEY: &str =
    r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\org.zinc.connector_host";
const FIREFOX_HOST_KEY: &str =
    r"HKCU\Software\Mozilla\NativeMessagingHosts\org.zinc.connector_host";
#[cfg(not(target_arch = "wasm32"))]
const LEGACY_CHROME_HOST_KEY: &str =
    r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.zotero_next.connector_host";
#[cfg(not(target_arch = "wasm32"))]
const LEGACY_EDGE_HOST_KEY: &str =
    r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.zotero_next.connector_host";
#[cfg(not(target_arch = "wasm32"))]
const LEGACY_FIREFOX_HOST_KEY: &str =
    r"HKCU\Software\Mozilla\NativeMessagingHosts\com.zotero_next.connector_host";

/// The names one host registration uses: manifest `name`, Windows manifest folder, and the
/// Chrome, Edge, and Firefox HKCU keys.
struct HostNaming {
    name: &'static str,
    windows_dir: &'static str,
    registry_keys: [&'static str; 3],
}

const CURRENT_HOST: HostNaming = HostNaming {
    name: NATIVE_HOST_NAME,
    windows_dir: "zinc-connector-host",
    registry_keys: [CHROME_HOST_KEY, EDGE_HOST_KEY, FIREFOX_HOST_KEY],
};

#[cfg(not(target_arch = "wasm32"))]
const LEGACY_HOST: HostNaming = HostNaming {
    name: LEGACY_NATIVE_HOST_NAME,
    windows_dir: "zotero-next-connector-host",
    registry_keys: [
        LEGACY_CHROME_HOST_KEY,
        LEGACY_EDGE_HOST_KEY,
        LEGACY_FIREFOX_HOST_KEY,
    ],
};

/// Browser family determining whether the native messaging manifest uses `allowed_origins`
/// (Chromium-based browsers) or `allowed_extensions` (Firefox).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHostKind {
    Chromium,
    Firefox,
}

/// One browser native-messaging host registration target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeHostTarget {
    pub browser: &'static str,
    pub kind: NativeHostKind,
    pub manifest_path: PathBuf,
    pub registry_key: Option<&'static str>,
}

/// Build the Chrome / Chromium / Edge native messaging host manifest JSON (`allowed_origins`).
pub fn build_chromium_native_host_manifest(host_exe: &Path, extension_ids: &[&str]) -> Value {
    let origins: Vec<String> = if extension_ids.is_empty() {
        vec![format!("chrome-extension://{CONNECTOR_EXTENSION_ID}/")]
    } else {
        extension_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(|id| format!("chrome-extension://{id}/"))
            .collect()
    };
    json!({
        "name": NATIVE_HOST_NAME,
        "description": NATIVE_HOST_DESCRIPTION,
        "path": host_exe.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": origins,
    })
}

/// Build the Firefox native messaging host manifest JSON (`allowed_extensions`).
pub fn build_firefox_native_host_manifest(host_exe: &Path, extension_ids: &[&str]) -> Value {
    let extensions: Vec<String> = if extension_ids.is_empty() {
        vec![FIREFOX_EXTENSION_ID.to_owned()]
    } else {
        extension_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect()
    };
    json!({
        "name": NATIVE_HOST_NAME,
        "description": NATIVE_HOST_DESCRIPTION,
        "path": host_exe.to_string_lossy(),
        "type": "stdio",
        "allowed_extensions": extensions,
    })
}

/// Resolve all per-user native messaging host manifest locations (and Windows HKCU registry keys)
/// for Chrome, Chromium, Edge, and Firefox on `target_os` (`"windows"`, `"macos"`, or `"linux"`).
///
/// `base_dir` is `%LOCALAPPDATA%` on Windows and `$HOME` on macOS/Linux.
pub fn native_host_targets_for_os(target_os: &str, base_dir: &Path) -> Vec<NativeHostTarget> {
    host_targets_for_os(&CURRENT_HOST, target_os, base_dir)
}

/// Manifest locations (and Windows HKCU keys) of the pre-rename host registration.
#[cfg(not(target_arch = "wasm32"))]
fn legacy_native_host_targets_for_os(target_os: &str, base_dir: &Path) -> Vec<NativeHostTarget> {
    host_targets_for_os(&LEGACY_HOST, target_os, base_dir)
}

fn host_targets_for_os(
    naming: &HostNaming,
    target_os: &str,
    base_dir: &Path,
) -> Vec<NativeHostTarget> {
    let host_file = format!("{}.json", naming.name);
    match target_os {
        "windows" => {
            let dir = base_dir.join(naming.windows_dir);
            let chromium_manifest = dir.join(&host_file);
            let firefox_manifest = dir.join(format!("{}.firefox.json", naming.name));
            let [chrome_key, edge_key, firefox_key] = naming.registry_keys;
            vec![
                NativeHostTarget {
                    browser: "chrome",
                    kind: NativeHostKind::Chromium,
                    manifest_path: chromium_manifest.clone(),
                    registry_key: Some(chrome_key),
                },
                NativeHostTarget {
                    browser: "edge",
                    kind: NativeHostKind::Chromium,
                    manifest_path: chromium_manifest,
                    registry_key: Some(edge_key),
                },
                NativeHostTarget {
                    browser: "firefox",
                    kind: NativeHostKind::Firefox,
                    manifest_path: firefox_manifest,
                    registry_key: Some(firefox_key),
                },
            ]
        }
        "macos" => vec![
            NativeHostTarget {
                browser: "chrome",
                kind: NativeHostKind::Chromium,
                manifest_path: base_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Google")
                    .join("Chrome")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
            NativeHostTarget {
                browser: "chromium",
                kind: NativeHostKind::Chromium,
                manifest_path: base_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Chromium")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
            NativeHostTarget {
                browser: "edge",
                kind: NativeHostKind::Chromium,
                manifest_path: base_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Microsoft Edge")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
            NativeHostTarget {
                browser: "firefox",
                kind: NativeHostKind::Firefox,
                manifest_path: base_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Mozilla")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
        ],
        _ => vec![
            NativeHostTarget {
                browser: "chrome",
                kind: NativeHostKind::Chromium,
                manifest_path: base_dir
                    .join(".config")
                    .join("google-chrome")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
            NativeHostTarget {
                browser: "chromium",
                kind: NativeHostKind::Chromium,
                manifest_path: base_dir
                    .join(".config")
                    .join("chromium")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
            NativeHostTarget {
                browser: "edge",
                kind: NativeHostKind::Chromium,
                manifest_path: base_dir
                    .join(".config")
                    .join("microsoft-edge")
                    .join("NativeMessagingHosts")
                    .join(&host_file),
                registry_key: None,
            },
            NativeHostTarget {
                browser: "firefox",
                kind: NativeHostKind::Firefox,
                manifest_path: base_dir
                    .join(".mozilla")
                    .join("native-messaging-hosts")
                    .join(&host_file),
                registry_key: None,
            },
        ],
    }
}

#[cfg(target_os = "windows")]
const WORD_ADDIN_KEY: &str = r"HKCU\Software\Microsoft\Office\Word\Addins\ZoteroNext.WordAddIn";
#[cfg(target_os = "windows")]
const WORD_LAUNCHER_KEY: &str = r"HKCU\Software\ZoteroNextWord";
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const WORD_STAGE_DIR_NAME: &str = "zinc-word-addin";

#[cfg(all(not(target_os = "windows"), not(target_arch = "wasm32")))]
const UNSUPPORTED_WORD_MSG: &str =
    "unsupported_word: The native Word COM add-in is only available on Windows; use the cross-platform Office.js add-in via /api/cite/*.";

/// Word add-in installation and runtime status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordIntegrationStatus {
    pub installed: bool,
    pub available: bool,
    pub word_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Browser connector (Chrome / Edge / Chromium) native messaging host and extension status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeIntegrationStatus {
    pub host_installed: bool,
    pub available: bool,
    pub extension_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    pub chrome_found: bool,
    pub edge_found: bool,
    pub chrome_host: bool,
    pub edge_host: bool,
}

/// Top-level response payload for `GET /api/integrations` (matches `core/src/integrations/api.ts`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationsStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<bool>,
    pub word: WordIntegrationStatus,
    pub chrome: ChromeIntegrationStatus,
}

/// Actionable startup reminder when Zinc's Word add-in and/or Zinc Browser Connector is not yet installed.
///
/// Never prompts for the official Zotero web connector — users who prefer the official Zotero
/// Connector can use it directly over port `:23119` without installing Zinc's host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorSetupNotice {
    /// True on Windows when Zinc's Microsoft Word COM add-in is not registered.
    pub word_missing: bool,
    /// True when the Zinc Browser Connector native messaging host is not installed.
    pub browser_missing: bool,
    /// True when Zinc's Word add-in installer & DLL are present for 1-click installation.
    pub word_available: bool,
    /// True when the Zinc Browser Connector installer/extension files are present for 1-click installation.
    pub browser_available: bool,
}

impl ConnectorSetupNotice {
    pub fn title(&self) -> &'static str {
        match (self.word_missing, self.browser_missing) {
            (true, true) => "Zinc Word add-in & Zinc Browser Connector not installed",
            (true, false) => "Zinc Microsoft Word add-in not installed",
            (false, true) => "Zinc Browser Connector not installed",
            (false, false) => "Zinc connectors ready",
        }
    }

    pub fn description(&self) -> &'static str {
        match (self.word_missing, self.browser_missing) {
            (true, true) => {
                "Install Zinc's Microsoft Word add-in and Zinc Browser Connector to cite while writing and save papers even while Zinc is closed."
            }
            (true, false) => {
                "Install Zinc's Microsoft Word add-in to insert Zotero-compatible citations and bibliographies directly in Word."
            }
            (false, true) => {
                "Install the Zinc Browser Connector to save articles and PDFs from Chrome, Edge, or Firefox straight into Zinc — even while Zinc is closed."
            }
            (false, false) => "",
        }
    }
}

/// Evaluate whether a startup reminder should be displayed for missing **Zinc** connectors
/// (never prompts to install the official Zotero web connector).
///
/// On Windows, checks both Zinc's Microsoft Word COM add-in and the Zinc Browser Connector host.
/// On Linux and macOS (where LibreOffice/WordCraft connect directly over `:23116` without a Word
/// COM add-in), checks the Zinc Browser Connector.
pub fn detect_missing_connectors(
    status: &IntegrationsStatus,
    is_windows: bool,
) -> Option<ConnectorSetupNotice> {
    if status.unsupported == Some(true) {
        return None;
    }
    let word_missing = is_windows && !status.word.installed;
    let browser_missing = !status.chrome.host_installed;
    if !word_missing && !browser_missing {
        return None;
    }
    Some(ConnectorSetupNotice {
        word_missing,
        browser_missing,
        word_available: is_windows && status.word.available,
        browser_available: status.chrome.available,
    })
}

/// Host-platform wrapper around [`detect_missing_connectors`].
pub fn detect_missing_connectors_for_host(
    status: &IntegrationsStatus,
) -> Option<ConnectorSetupNotice> {
    detect_missing_connectors(status, cfg!(target_os = "windows"))
}

#[cfg(not(target_arch = "wasm32"))]
mod native_impl {
    use super::*;

#[derive(Debug, Clone)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct IntegrationPaths {
    repo_root: PathBuf,
    word_install: PathBuf,
    word_uninstall: PathBuf,
    word_built: PathBuf,
    word_is_packaged: bool,
    host_install: PathBuf,
    host_uninstall: PathBuf,
    host_exe: PathBuf,
    extension_dir: PathBuf,
}

/// Locate the repository root containing `word/` and `connector-host/`.
pub fn default_integrations_repo() -> PathBuf {
    if let Ok(env_repo) = std::env::var("ZN_REPO") {
        let trimmed = env_repo.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    let has_scripts = |dir: &Path| {
        dir.join("word").join("install.ps1").is_file()
            || dir.join("connector").join("install.ps1").is_file()
            || dir.join("connector-host").join("install.ps1").is_file()
    };

    // Prefer the installed app directory (Velopack / packaged builds place `word/` and `connector/`
    // right beside `zinc-gpui.exe`) before falling back to dev checkouts.
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(6) {
            if has_scripts(anc) {
                return anc.to_path_buf();
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(6) {
            if has_scripts(anc) {
                return anc.to_path_buf();
            }
        }
    }

    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    if has_scripts(&manifest_root) {
        return manifest_root;
    }

    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed).join("zotero-next");
            if has_scripts(&candidate) {
                return candidate;
            }
        }
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn integration_paths(repo: &Path) -> IntegrationPaths {
    let packaged_ext = repo.join("connector").join("extension");
    let in_repo_ext = repo.join("extension").join("dist");
    let sibling_ext = repo
        .join("..")
        .join("zotero-next-connector")
        .join("build")
        .join("manifestv3");
    let local_ext = repo.join("connector").join("build").join("manifestv3");
    let extension_dir = if packaged_ext.join("manifest.json").is_file() {
        packaged_ext
    } else if in_repo_ext.join("manifest.json").is_file() {
        in_repo_ext
    } else if local_ext.join("manifest.json").is_file() {
        local_ext
    } else if sibling_ext.exists() || !local_ext.exists() {
        sibling_ext
    } else {
        local_ext
    };

    let host_bin = HOST_BINARY;

    // Support both the packaged Velopack layout (`word/addin/ZoteroNextWord.dll`,
    // `connector/{install.ps1,uninstall.ps1,zinc-host.exe}`) and the dev repo layout.
    let packaged_word_dll = repo.join("word").join("addin").join("ZoteroNextWord.dll");
    let dev_word_dll = repo
        .join("word")
        .join("dist")
        .join("addin")
        .join("ZoteroNextWord.dll");
    let word_is_packaged = packaged_word_dll.is_file();
    let word_built = if word_is_packaged {
        packaged_word_dll
    } else {
        dev_word_dll
    };

    let packaged_host_dir = repo.join("connector");
    let dev_host_dir = repo.join("connector-host");
    let use_packaged_host = packaged_host_dir.join("install.ps1").is_file()
        || packaged_host_dir.join(host_bin).is_file();
    let (host_install, host_uninstall, mut host_exe) = if use_packaged_host {
        (
            packaged_host_dir.join("install.ps1"),
            packaged_host_dir.join("uninstall.ps1"),
            packaged_host_dir.join(host_bin),
        )
    } else {
        (
            dev_host_dir.join("install.ps1"),
            dev_host_dir.join("uninstall.ps1"),
            dev_host_dir.join("dist").join(host_bin),
        )
    };
    if !host_exe.is_file() {
        let mut fallback_candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            fallback_candidates.push(dir.join(host_bin));
            fallback_candidates.push(dir.join("connector").join(host_bin));
        }
        fallback_candidates.push(
            repo.join("core")
                .join("native")
                .join("target")
                .join("release")
                .join(host_bin),
        );
        fallback_candidates.push(
            repo.join("core")
                .join("native")
                .join("target")
                .join("debug")
                .join(host_bin),
        );
        if let Some(found) = fallback_candidates.into_iter().find(|c| c.is_file()) {
            host_exe = found;
        }
    }

    IntegrationPaths {
        repo_root: repo.to_path_buf(),
        word_install: repo.join("word").join("install.ps1"),
        word_uninstall: repo.join("word").join("uninstall.ps1"),
        word_built,
        word_is_packaged,
        host_install,
        host_uninstall,
        host_exe,
        extension_dir,
    }
}

fn canonical_manifest_host_path(host_exe: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(host_exe).unwrap_or_else(|_| host_exe.to_path_buf());
    #[cfg(target_os = "windows")]
    {
        let raw = resolved.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    resolved
}

/// The OS layout [`native_host_targets_for_os`] uses for this build.
#[cfg(not(target_os = "windows"))]
const HOST_OS: &str = if cfg!(target_os = "macos") {
    "macos"
} else {
    "linux"
};

/// Linux and other desktop Unixes share the XDG layout (`~/.config`, `~/.local/bin`).
fn is_linux_like(target_os: &str) -> bool {
    !matches!(target_os, "windows" | "macos")
}

fn local_bin(home: &Path) -> PathBuf {
    home.join(".local").join("bin")
}

/// Delete a file that may already be gone; any other failure is logged.
fn remove_file_if_present(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::info!("could not remove {}: {e}", path.display());
    }
}

/// True when both paths exist and resolve to the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    matches!(
        (std::fs::canonicalize(a), std::fs::canonicalize(b)),
        (Ok(x), Ok(y)) if x == y
    )
}

/// Path the browser manifests point at for a host bundled at `bundled_exe`.
///
/// On Linux, Zinc often runs from an AppImage whose mount (`/tmp/.mount_*`) disappears when
/// Zinc exits, so the host lives at `~/.local/bin/zinc-host`. On macOS (`Zinc.app`) and Windows
/// (`connector\zinc-host.exe`) the bundled binary sits in the install folder that Velopack
/// updates in place, so it is already stable.
pub fn stable_native_host_path(target_os: &str, bundled_exe: &Path, home: &Path) -> PathBuf {
    if is_linux_like(target_os) {
        local_bin(home).join(HOST_BINARY)
    } else {
        bundled_exe.to_path_buf()
    }
}

/// Copy `bundled_exe` (or another file Zinc ships) to `stable_dst` unless `stable_dst` already holds the same bytes.
///
/// The copy goes to a temp sibling first and is renamed over `stable_dst`, so a browser that
/// runs the old host keeps its file and never starts a half-written one. Returns `Ok(true)`
/// when a new copy was written and `Ok(false)` when `stable_dst` was already current.
pub fn sync_bundled_host_binary(bundled_exe: &Path, stable_dst: &Path) -> Result<bool, String> {
    let src_len = std::fs::metadata(bundled_exe)
        .map_err(|e| format!("cannot read {}: {e}", bundled_exe.display()))?
        .len();
    if same_file(bundled_exe, stable_dst) {
        return Ok(false);
    }
    if let Ok(dst_meta) = std::fs::metadata(stable_dst)
        && dst_meta.len() == src_len
        && is_executable(&dst_meta)
        && same_bytes(bundled_exe, stable_dst).unwrap_or(false)
    {
        return Ok(false);
    }

    let parent = stable_dst
        .parent()
        .ok_or_else(|| format!("{} has no parent folder", stable_dst.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    let mut tmp_name = stable_dst
        .file_name()
        .unwrap_or(std::ffi::OsStr::new(HOST_BINARY))
        .to_os_string();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = parent.join(tmp_name);
    let copied =
        copy_executable(bundled_exe, &tmp).and_then(|()| std::fs::rename(&tmp, stable_dst));
    if let Err(e) = copied {
        remove_file_if_present(&tmp);
        return Err(format!(
            "failed to update {}: {e}",
            stable_dst.display()
        ));
    }
    Ok(true)
}

fn copy_executable(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::copy(src, dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    true
}

/// Compare two files chunk by chunk; stops at the first difference.
fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    const CHUNK: usize = 64 * 1024;
    let mut fa = std::fs::File::open(a)?;
    let mut fb = std::fs::File::open(b)?;
    let mut buf_a = vec![0u8; CHUNK];
    let mut buf_b = vec![0u8; CHUNK];
    loop {
        let na = read_full(&mut fa, &mut buf_a)?;
        let nb = read_full(&mut fb, &mut buf_b)?;
        if na != nb || buf_a[..na] != buf_b[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

/// Fill `buf` unless the file ends first; returns the number of bytes read.
fn read_full(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Put the host where the manifests can point at it for good and return that path.
///
/// On Linux this copies `bundled_exe` to `~/.local/bin/zinc-host` and removes the pre-rename
/// `~/.local/bin/zotero-next-host`.
fn install_host_binary(
    target_os: &str,
    bundled_exe: &Path,
    home: &Path,
) -> Result<PathBuf, String> {
    let stable = stable_native_host_path(target_os, bundled_exe, home);
    if stable != bundled_exe {
        sync_bundled_host_binary(bundled_exe, &stable)?;
    }
    if is_linux_like(target_os) {
        remove_file_if_present(&local_bin(home).join(LEGACY_HOST_BINARY));
    }
    Ok(canonical_manifest_host_path(&stable))
}

/// A browser counts as present when the folder holding its `NativeMessagingHosts` folder
/// exists (`~/.config/google-chrome`, `~/.mozilla`, ...); on Windows that is `%LOCALAPPDATA%`.
fn browser_root_exists(target: &NativeHostTarget) -> bool {
    target
        .manifest_path
        .parent()
        .and_then(Path::parent)
        .is_some_and(Path::is_dir)
}

/// Extract extension IDs from an existing native messaging manifest file (if readable JSON).
///
/// For Chromium manifests, extracts `<id>` from valid `"chrome-extension://<id>/"` entries in
/// `"allowed_origins"`. For Firefox manifests, extracts non-empty strings from
/// `"allowed_extensions"`.
fn read_manifest_extension_ids(path: &Path, kind: NativeHostKind) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let key = match kind {
        NativeHostKind::Chromium => "allowed_origins",
        NativeHostKind::Firefox => "allowed_extensions",
    };
    let Some(arr) = val.get(key).and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .filter_map(|entry| {
            let trimmed = entry.trim();
            match kind {
                NativeHostKind::Chromium => {
                    let id = trimmed
                        .strip_prefix("chrome-extension://")?
                        .strip_suffix('/')?;
                    if id.is_empty()
                        || id.contains('/')
                        || id.chars().any(char::is_whitespace)
                    {
                        None
                    } else {
                        Some(id.to_owned())
                    }
                }
                NativeHostKind::Firefox => {
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_owned())
                    }
                }
            }
        })
        .collect()
}

/// Candidate existing manifest paths (current + same-directory legacy + OS legacy target) whose
/// custom extension IDs should be preserved when rewriting `target`.
fn manifest_preservation_sources(
    target: &NativeHostTarget,
    legacy_targets: &[NativeHostTarget],
) -> Vec<PathBuf> {
    let mut paths = vec![target.manifest_path.clone()];
    if let (Some(parent), Some(name)) = (
        target.manifest_path.parent(),
        target.manifest_path.file_name().and_then(|n| n.to_str()),
    ) {
        let legacy_name = name.replace(NATIVE_HOST_NAME, LEGACY_NATIVE_HOST_NAME);
        if legacy_name != name {
            let sibling = parent.join(legacy_name);
            if !paths.iter().any(|p| p == &sibling) {
                paths.push(sibling);
            }
        }
    }
    for lt in legacy_targets {
        if lt.browser == target.browser
            && lt.kind == target.kind
            && !paths.iter().any(|p| p == &lt.manifest_path)
        {
            paths.push(lt.manifest_path.clone());
        }
    }
    paths
}

/// Merge the default extension ID (first) with any deduplicated custom IDs found in
/// `existing_paths` (preserving their discovery order).
fn merged_extension_ids(kind: NativeHostKind, existing_paths: &[PathBuf]) -> Vec<String> {
    let default_id = match kind {
        NativeHostKind::Chromium => CONNECTOR_EXTENSION_ID,
        NativeHostKind::Firefox => FIREFOX_EXTENSION_ID,
    };
    let mut ids = vec![default_id.to_owned()];
    for path in existing_paths {
        for id in read_manifest_extension_ids(path, kind) {
            if !ids.iter().any(|existing| existing == &id) {
                ids.push(id);
            }
        }
    }
    ids
}

/// One browser whose manifest could not be written.
#[derive(Debug)]
pub(super) struct ManifestFailure {
    pub(super) browser: &'static str,
    /// The browser's profile folder exists, so the user most likely has this browser.
    pub(super) detected: bool,
    pub(super) error: String,
}

/// Outcome of writing the manifests; each browser succeeds or fails on its own.
#[derive(Debug, Default)]
pub(super) struct ManifestRefresh {
    /// Manifests now in place.
    pub(super) written: Vec<PathBuf>,
    pub(super) failed: Vec<ManifestFailure>,
}

/// Write the `org.zinc.connector_host` manifests pointing at `host_exe` and delete the
/// pre-rename `com.zotero_next.connector_host` manifests they replace. With
/// `detected_browsers_only`, skip browsers whose profile folder does not exist.
///
/// A browser folder Zinc may not write to (macOS can deny access to another app's data) does not
/// stop the other browsers. Fails only when no manifest could be written at all.
pub(super) fn migrate_and_refresh_manifests(
    target_os: &str,
    base_dir: &Path,
    host_exe: &Path,
    detected_browsers_only: bool,
) -> Result<ManifestRefresh, String> {
    let legacy_targets = legacy_native_host_targets_for_os(target_os, base_dir);
    let targets = native_host_targets_for_os(target_os, base_dir)
        .into_iter()
        .filter(|t| !detected_browsers_only || browser_root_exists(t));
    let refresh = write_manifests(targets, &legacy_targets, host_exe);
    for failure in &refresh.failed {
        log::info!(
            "browser connector not registered with {} (profile found: {}): {}",
            failure.browser,
            failure.detected,
            failure.error
        );
    }
    if refresh.written.is_empty() && !refresh.failed.is_empty() {
        let errors: Vec<&str> = refresh.failed.iter().map(|f| f.error.as_str()).collect();
        return Err(errors.join("; "));
    }
    // A browser that did not get its new manifest keeps the old one.
    let replaced = legacy_targets
        .into_iter()
        .filter(|t| !refresh.failed.iter().any(|f| f.browser == t.browser));
    if let Err(e) = remove_legacy_manifests(target_os, base_dir, replaced) {
        log::info!("legacy connector host manifests left behind: {e}");
    }
    Ok(refresh)
}

/// Startup refresh for one OS layout under `base_dir` (`$HOME`, or `%LOCALAPPDATA%` on Windows).
///
/// Does nothing unless the connector was installed before: a current or legacy manifest, a
/// `~/.local/bin` copy on Linux, or `registered()` (checked last; Windows HKCU keys).
/// Returns the manifests now in place, or `None` when nothing was installed.
pub(super) fn refresh_installed_host(
    target_os: &str,
    base_dir: &Path,
    bundled: &Path,
    registered: impl FnOnce() -> bool,
) -> Result<Option<Vec<PathBuf>>, String> {
    let installed = native_host_targets_for_os(target_os, base_dir)
        .into_iter()
        .chain(legacy_native_host_targets_for_os(target_os, base_dir))
        .any(|t| t.manifest_path.is_file())
        || (is_linux_like(target_os)
            && [HOST_BINARY, LEGACY_HOST_BINARY]
                .iter()
                .any(|name| local_bin(base_dir).join(name).is_file()))
        || registered();
    if !installed {
        return Ok(None);
    }
    let host = install_host_binary(target_os, bundled, base_dir)?;
    migrate_and_refresh_manifests(target_os, base_dir, &host, true).map(|r| Some(r.written))
}

/// The host shipped with this build: `connector/zinc-host.exe` (Windows packages) or
/// `zinc-host` beside `current_exe()` (macOS `Zinc.app/Contents/MacOS`, Linux AppImage).
fn bundled_host_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("connector").join(HOST_BINARY),
        dir.join(HOST_BINARY),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Keep an existing browser-connector registration pointed at this build's `zinc-host`.
///
/// Meant to run once per launch on a background thread. It does nothing when this build ships
/// no `zinc-host` (a `cargo run` session) or the connector was never installed. Otherwise it
/// refreshes the `org.zinc.connector_host` manifests (and HKCU keys on Windows), removes
/// pre-rename `com.zotero_next.connector_host` registrations, and on Linux copies the host out
/// of the AppImage mount into `~/.local/bin`. Never panics; logs only.
pub fn sync_native_host_on_startup() {
    let Some(bundled) = bundled_host_exe() else {
        log::debug!("no bundled zinc-host beside the app; connector host sync skipped");
        return;
    };
    match sync_native_host_for_host_os(&bundled) {
        Ok(Some(manifests)) => log::info!(
            "browser connector host is current ({} manifests)",
            manifests.len()
        ),
        Ok(None) => log::debug!("browser connector host not installed; startup sync skipped"),
        Err(e) => log::info!("browser connector host startup sync failed: {e}"),
    }
}

#[cfg(not(target_os = "windows"))]
fn sync_native_host_for_host_os(bundled: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "HOME environment variable is not set.".to_owned())?;
    refresh_installed_host(HOST_OS, Path::new(&home), bundled, || false)
}

#[cfg(target_os = "windows")]
fn sync_native_host_for_host_os(bundled: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    let local_app_data = windows_local_app_data()?;
    let registered = || {
        CURRENT_HOST
            .registry_keys
            .iter()
            .chain(&LEGACY_HOST.registry_keys)
            .any(|key| reg_key_exists(key))
    };
    let Some(written) = refresh_installed_host("windows", &local_app_data, bundled, registered)?
    else {
        return Ok(None);
    };
    register_windows_host_keys(&local_app_data)?;
    Ok(Some(written))
}

/// Point the current HKCU keys at the `%LOCALAPPDATA%\zinc-connector-host` manifests and delete
/// the pre-rename keys.
#[cfg(target_os = "windows")]
fn register_windows_host_keys(local_app_data: &Path) -> Result<(), String> {
    for target in native_host_targets_for_os("windows", local_app_data) {
        if let Some(reg_key) = target.registry_key {
            reg_set_default_value(reg_key, &target.manifest_path)?;
        }
    }
    delete_legacy_windows_host_keys();
    Ok(())
}

#[cfg(target_os = "windows")]
fn delete_legacy_windows_host_keys() {
    for key in LEGACY_HOST.registry_keys {
        reg_delete_key_quiet(key);
    }
}

/// Write one manifest per distinct path, carrying on past browsers that fail.
fn write_manifests(
    targets: impl IntoIterator<Item = NativeHostTarget>,
    legacy_targets: &[NativeHostTarget],
    host_exe: &Path,
) -> ManifestRefresh {
    let mut refresh = ManifestRefresh::default();
    for target in targets {
        if refresh.written.iter().any(|p| p == &target.manifest_path) {
            continue;
        }
        // Checked first: a partly successful write may create the folder.
        let detected = browser_root_exists(&target);
        match write_manifest(&target, legacy_targets, host_exe) {
            Ok(()) => refresh.written.push(target.manifest_path),
            Err(error) => refresh.failed.push(ManifestFailure {
                browser: target.browser,
                detected,
                error,
            }),
        }
    }
    refresh
}

/// Write the manifest of one browser; a file that already holds the same JSON is left alone.
///
/// Preserves any custom `allowed_origins` / `allowed_extensions` entries already present in either
/// the target manifest or its corresponding legacy manifest.
fn write_manifest(
    target: &NativeHostTarget,
    legacy_targets: &[NativeHostTarget],
    host_exe: &Path,
) -> Result<(), String> {
    let sources = manifest_preservation_sources(target, legacy_targets);
    let ids = merged_extension_ids(target.kind, &sources);
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let manifest = match target.kind {
        NativeHostKind::Chromium => build_chromium_native_host_manifest(host_exe, &id_refs),
        NativeHostKind::Firefox => build_firefox_native_host_manifest(host_exe, &id_refs),
    };
    let body = serde_json::to_string_pretty(&manifest).map_err(|e| {
        format!(
            "failed to serialize native host manifest for {}: {e}",
            target.browser
        )
    })?;
    if std::fs::read(&target.manifest_path).is_ok_and(|old| old == body.as_bytes()) {
        return Ok(());
    }
    if let Some(parent) = target.manifest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create native messaging directory {}: {e}",
                parent.display()
            )
        })?;
    }
    std::fs::write(&target.manifest_path, body.as_bytes()).map_err(|e| {
        format!(
            "failed to write native messaging manifest {}: {e}",
            target.manifest_path.display()
        )
    })
}

/// Remove the current and the pre-rename manifests; returns the files deleted.
pub(super) fn remove_native_host_manifests_for_os(
    target_os: &str,
    base_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let current = remove_manifests(native_host_targets_for_os(target_os, base_dir));
    let legacy = remove_legacy_manifests(
        target_os,
        base_dir,
        legacy_native_host_targets_for_os(target_os, base_dir),
    );
    let mut removed = current?;
    removed.extend(legacy?);
    Ok(removed)
}

/// Remove the pre-rename manifests in `targets` and, on Windows, their now-empty
/// `%LOCALAPPDATA%\zotero-next-connector-host` folder.
fn remove_legacy_manifests(
    target_os: &str,
    base_dir: &Path,
    targets: impl IntoIterator<Item = NativeHostTarget>,
) -> Result<Vec<PathBuf>, String> {
    let removed = remove_manifests(targets)?;
    if target_os == "windows" {
        let _ = std::fs::remove_dir(base_dir.join(LEGACY_HOST.windows_dir));
    }
    Ok(removed)
}

/// Remove every manifest in `targets`, carrying on past failures; fails if any was left behind.
fn remove_manifests(
    targets: impl IntoIterator<Item = NativeHostTarget>,
) -> Result<Vec<PathBuf>, String> {
    use std::io::ErrorKind;

    let mut removed = Vec::new();
    let mut errors = Vec::new();
    let mut seen = Vec::new();
    for target in targets {
        if seen.iter().any(|p| p == &target.manifest_path) {
            continue;
        }
        seen.push(target.manifest_path.clone());
        match std::fs::remove_file(&target.manifest_path) {
            Ok(()) => removed.push(target.manifest_path),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(e) => errors.push(format!(
                "failed to remove native messaging manifest {}: {e}",
                target.manifest_path.display()
            )),
        }
    }
    if errors.is_empty() {
        Ok(removed)
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn run_hidden(program: &str, args: &[&str]) -> (i32, String) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    match Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(out) => {
            let code = out.status.code().unwrap_or(-1);
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            if !out.stderr.is_empty() {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(&String::from_utf8_lossy(&out.stderr));
            }
            (code, combined.trim().to_owned())
        }
        Err(e) => (-1, e.to_string()),
    }
}

#[cfg(target_os = "windows")]
fn reg_key_exists(key: &str) -> bool {
    let (code, _) = run_hidden("reg", &["query", key]);
    code == 0
}

#[cfg(target_os = "windows")]
fn reg_set_default_value(key: &str, value: &Path) -> Result<(), String> {
    let val_str = value.to_string_lossy().into_owned();
    let (code, out) = run_hidden(
        "reg",
        &["add", key, "/ve", "/t", "REG_SZ", "/d", &val_str, "/f"],
    );
    if code == 0 {
        Ok(())
    } else {
        Err(format!("reg add {key} failed: {}", tail_lines(&out)))
    }
}

#[cfg(target_os = "windows")]
fn reg_delete_key_quiet(key: &str) {
    let _ = run_hidden("reg", &["delete", key, "/f"]);
}

#[cfg(target_os = "windows")]
fn windows_local_app_data() -> Result<PathBuf, String> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA environment variable is not set.".to_owned())
}

#[cfg(target_os = "windows")]
fn is_word_running() -> bool {
    let (_, out) = run_hidden("tasklist", &["/FI", "IMAGENAME eq WINWORD.EXE", "/NH"]);
    out.to_ascii_uppercase().contains("WINWORD.EXE")
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagedWordAddin {
    pub slot_name: String,
    pub slot_dir: PathBuf,
    pub word_dir: PathBuf,
    pub addin_dir: PathBuf,
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn word_stage_root(local_app_data: &Path) -> PathBuf {
    local_app_data.join(WORD_STAGE_DIR_NAME)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn path_is_under(child: &Path, parent: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    let c = norm(child);
    let par = norm(parent);
    if par.is_empty() {
        return false;
    }
    c == par || c.strip_prefix(&par).is_some_and(|rest| rest.starts_with('/'))
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn should_stage_word_addin(
    repo: &Path,
    word_is_packaged: bool,
    local_app_data: Option<&Path>,
) -> bool {
    if word_is_packaged {
        return true;
    }
    if let Some(lad) = local_app_data {
        return path_is_under(repo, &lad.join("Zinc"));
    }
    false
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn sanitize_word_stage_tag(raw: &str) -> String {
    let mut s = raw.trim_start_matches('\u{feff}').trim();
    if s.is_empty() {
        return String::new();
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && (bytes[0] == b'v' || bytes[0] == b'V') && bytes[1].is_ascii_digit() {
        s = &s[1..];
    }
    let mut out = String::with_capacity(s.len());
    let mut last_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
            if ch == '-' {
                if !last_dash {
                    out.push('-');
                    last_dash = true;
                }
            } else {
                out.push(ch);
                last_dash = false;
            }
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches(['.', '-']);
    if trimmed.len() <= 64 {
        trimmed.to_owned()
    } else {
        trimmed[..64].trim_end_matches(['.', '-']).to_owned()
    }
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn unix_secs_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn word_stage_tag_for_repo(repo: &Path, word_dll: &Path) -> String {
    if let Ok(raw) = std::fs::read_to_string(repo.join("version.txt")) {
        let tag = sanitize_word_stage_tag(&raw);
        if !tag.is_empty() {
            return tag;
        }
    }
    if let Ok(meta) = std::fs::metadata(word_dll) {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return format!("{}-{mtime}", meta.len());
    }
    unix_secs_now().to_string()
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn copy_dir_recursive(src: &Path, dst: &Path, skip_top_level: &[&str]) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(name_str) = name.to_str()
            && skip_top_level.iter().any(|skip| name_str.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        let ft = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(name);
        if ft.is_dir() {
            copy_dir_recursive(&src_path, &dst_path, &[])?;
        } else if ft.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn file_is_locked(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
    {
        Ok(_) => false,
        Err(e) => {
            matches!(e.kind(), std::io::ErrorKind::PermissionDenied)
                || matches!(e.raw_os_error(), Some(5 | 32 | 33))
        }
    }
}

#[cfg(all(not(target_os = "windows"), test))]
fn file_is_locked(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.permissions().readonly())
        .unwrap_or(false)
}

#[cfg(any(target_os = "windows", test))]
fn dir_has_locked_dll(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if dir_has_locked_dll(&path) {
                return true;
            }
        } else if ft.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
            && file_is_locked(&path)
        {
            return true;
        }
    }
    false
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn is_word_slot_locked(slot_dir: &Path) -> bool {
    let addin_dir = slot_dir.join("word").join("addin");
    if !addin_dir.is_dir() {
        return false;
    }
    dir_has_locked_dll(&addin_dir)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn stage_word_addin_with(
    repo: &Path,
    word_dll: &Path,
    stage_root: &Path,
    now_secs: u64,
    is_locked: impl Fn(&Path) -> bool,
) -> Result<StagedWordAddin, String> {
    let src_word_dir = repo.join("word");
    if !src_word_dir.is_dir() {
        return Err(format!(
            "Source Word add-in folder not found: {}",
            src_word_dir.display()
        ));
    }
    std::fs::create_dir_all(stage_root).map_err(|e| {
        format!(
            "failed to create Word add-in staging directory {}: {e}",
            stage_root.display()
        )
    })?;

    let tag = word_stage_tag_for_repo(repo, word_dll);
    let mut slot_name = format!("v{tag}");
    let mut slot_dir = stage_root.join(&slot_name);
    if slot_dir.exists() && is_locked(&slot_dir) {
        slot_name = format!("v{tag}-{now_secs}");
        slot_dir = stage_root.join(&slot_name);
        let mut attempt = 1u64;
        while slot_dir.exists() && is_locked(&slot_dir) {
            slot_name = format!("v{tag}-{now_secs}-{attempt}");
            slot_dir = stage_root.join(&slot_name);
            attempt += 1;
        }
    }

    let pid = std::process::id();
    let mut tmp_dir = stage_root.join(format!(".staging-{pid}-{now_secs}"));
    let mut tmp_idx = 1u64;
    while tmp_dir.exists() {
        tmp_dir = stage_root.join(format!(".staging-{pid}-{now_secs}-{tmp_idx}"));
        tmp_idx += 1;
    }

    let tmp_word_dir = tmp_dir.join("word");
    let copy_res = copy_dir_recursive(&src_word_dir, &tmp_word_dir, &["dist"]).and_then(|()| {
        let dev_addin = src_word_dir.join("dist").join("addin");
        if !tmp_word_dir.join("addin").is_dir() && dev_addin.is_dir() {
            copy_dir_recursive(&dev_addin, &tmp_word_dir.join("addin"), &[])?;
        }
        Ok(())
    });
    if let Err(e) = copy_res {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(format!(
            "failed to copy Word add-in files into {}: {e}",
            tmp_word_dir.display()
        ));
    }

    if slot_dir.exists() && std::fs::remove_dir_all(&slot_dir).is_err() {
        slot_name = format!("v{tag}-{now_secs}");
        slot_dir = stage_root.join(&slot_name);
        let mut attempt = 1u64;
        while slot_dir.exists() {
            slot_name = format!("v{tag}-{now_secs}-{attempt}");
            slot_dir = stage_root.join(&slot_name);
            attempt += 1;
        }
    }

    if let Err(e) = std::fs::rename(&tmp_dir, &slot_dir) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(format!(
            "failed to finalize Word add-in slot {}: {e}",
            slot_dir.display()
        ));
    }

    let word_dir = slot_dir.join("word");
    let addin_dir = word_dir.join("addin");
    Ok(StagedWordAddin {
        slot_name,
        slot_dir,
        word_dir,
        addin_dir,
    })
}

#[cfg(target_os = "windows")]
fn stage_word_addin(
    repo: &Path,
    word_dll: &Path,
    stage_root: &Path,
) -> Result<StagedWordAddin, String> {
    stage_word_addin_with(repo, word_dll, stage_root, unix_secs_now(), is_word_slot_locked)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn prune_old_word_stage_slots(stage_root: &Path, keep_slot_name: &str) {
    if !is_plain_dir(stage_root) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(stage_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == keep_slot_name {
            continue;
        }
        if !name_str.starts_with('v') && !name_str.starts_with(".staging-") {
            continue;
        }
        let path = entry.path();
        if !is_plain_dir(&path) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn remove_word_stage_root(stage_root: &Path) {
    if !is_plain_dir(stage_root) {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(stage_root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with('v') && !name_str.starts_with(".staging-") {
                continue;
            }
            let path = entry.path();
            if is_plain_dir(&path) {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
    let _ = std::fs::remove_dir(stage_root);
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn latest_staged_word_dir(stage_root: &Path) -> Option<PathBuf> {
    if !is_plain_dir(stage_root) {
        return None;
    }
    let mut slots: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(stage_root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name_str = name.to_str()?;
            if !name_str.starts_with('v') {
                return None;
            }
            let path = entry.path();
            if !is_plain_dir(&path) {
                return None;
            }
            let mtime = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((mtime, path.join("word")))
        })
        .collect();
    slots.sort_by(|a, b| b.0.cmp(&a.0));
    slots
        .into_iter()
        .map(|(_, word_dir)| word_dir)
        .find(|word_dir| {
            word_dir.join("uninstall.ps1").is_file()
                || word_dir
                    .join("addin")
                    .join("ZoteroNextWord.dll")
                    .is_file()
        })
}

#[cfg(target_os = "windows")]
fn reg_set_string_value(key: &str, name: &str, value: &Path) -> Result<(), String> {
    let val_str = value.to_string_lossy().into_owned();
    let (code, out) = run_hidden(
        "reg",
        &["add", key, "/v", name, "/t", "REG_SZ", "/d", &val_str, "/f"],
    );
    if code == 0 {
        Ok(())
    } else {
        Err(format!("reg add {key} /v {name} failed: {}", tail_lines(&out)))
    }
}

#[cfg(target_os = "windows")]
fn run_powershell_args(script: &Path, extra_args: &[&str]) -> (i32, String) {
    let script_str = script.to_string_lossy().into_owned();
    let mut args = vec![
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        &script_str,
    ];
    args.extend_from_slice(extra_args);
    run_hidden("powershell.exe", &args)
}

#[cfg(target_os = "windows")]
fn run_powershell(script: &Path) -> (i32, String) {
    run_powershell_args(script, &[])
}

#[cfg(target_os = "windows")]
fn find_browser_exe(browser: &str) -> Option<PathBuf> {
    let (vendor, product, exe) = match browser {
        "edge" => ("Microsoft", "Edge", "msedge.exe"),
        _ => ("Google", "Chrome", "chrome.exe"),
    };
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_owned());
    let pfx86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| r"C:\Program Files (x86)".to_owned());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();

    let candidates = [
        PathBuf::from(pf)
            .join(vendor)
            .join(product)
            .join("Application")
            .join(exe),
        PathBuf::from(pfx86)
            .join(vendor)
            .join(product)
            .join("Application")
            .join(exe),
        PathBuf::from(local)
            .join(vendor)
            .join(product)
            .join("Application")
            .join(exe),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(target_os = "macos")]
fn find_browser_exe(browser: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match browser {
        "edge" => &["/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
        "firefox" => &["/Applications/Firefox.app/Contents/MacOS/firefox"],
        _ => &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ],
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn find_browser_exe(browser: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match browser {
        "edge" => &["/usr/bin/microsoft-edge", "/usr/bin/microsoft-edge-stable"],
        "firefox" => &["/usr/bin/firefox", "/snap/bin/firefox"],
        _ => &[
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
        ],
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

#[cfg(not(target_os = "windows"))]
fn native_host_manifest_exists(browser: &str) -> bool {
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    let h = PathBuf::from(home);
    native_host_targets_for_os(HOST_OS, &h)
        .into_iter()
        .filter(|t| match browser {
            "edge" => t.browser == "edge",
            "firefox" => t.browser == "firefox",
            _ => t.browser == "chrome" || t.browser == "chromium",
        })
        .any(|t| t.manifest_path.is_file())
}

#[cfg(target_os = "windows")]
fn tail_lines(s: &str) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(4);
    let joined = lines[start..].join(" · ");
    joined.chars().take(400).collect()
}

/// Probe current Word add-in and browser connector integration status for the host OS.
pub fn integrations_status() -> IntegrationsStatus {
    integrations_status_for_repo(&default_integrations_repo())
}

/// Probe integration status relative to an explicit repository root directory.
pub fn integrations_status_for_repo(repo: &Path) -> IntegrationsStatus {
    let p = integration_paths(repo);
    let ext_dir_str = p.extension_dir.to_string_lossy().into_owned();

    #[cfg(target_os = "windows")]
    {
        let word_installed = reg_key_exists(WORD_ADDIN_KEY);
        let chrome_host = reg_key_exists(CHROME_HOST_KEY);
        let edge_host = reg_key_exists(EDGE_HOST_KEY);
        let firefox_host = reg_key_exists(FIREFOX_HOST_KEY);
        let word_running = is_word_running();
        let chrome_found = find_browser_exe("chrome").is_some();
        let edge_found = find_browser_exe("edge").is_some();
        let host_installed = (chrome_host || !chrome_found)
            && (edge_host || !edge_found)
            && (chrome_host || edge_host || firefox_host);

        let word_avail = p.word_install.is_file() && p.word_built.is_file();
        let chrome_avail = p.host_exe.is_file();

        IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: word_installed,
                available: word_avail,
                word_running,
                problem: if word_avail {
                    None
                } else {
                    Some(format!(
                        "The add-in is not built ({}); run word\\build.ps1 in the repo.",
                        p.word_built.display()
                    ))
                },
            },
            chrome: ChromeIntegrationStatus {
                host_installed,
                available: chrome_avail,
                extension_dir: ext_dir_str,
                problem: if chrome_avail {
                    None
                } else {
                    Some("The connector or its helper is not built (connector-host\\dist, extension\\dist).".to_owned())
                },
                chrome_found,
                edge_found,
                chrome_host,
                edge_host,
            },
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let chrome_found = find_browser_exe("chrome").is_some();
        let edge_found = find_browser_exe("edge").is_some();
        let firefox_found = find_browser_exe("firefox").is_some();
        let chrome_host = native_host_manifest_exists("chrome");
        let edge_host = native_host_manifest_exists("edge");
        let firefox_host = native_host_manifest_exists("firefox");
        let host_installed = (chrome_host || !chrome_found)
            && (edge_host || !edge_found)
            && (firefox_host || !firefox_found)
            && (chrome_host || edge_host || firefox_host);
        let chrome_avail = p.host_exe.is_file();
        let chrome_problem = if chrome_avail {
            None
        } else if !chrome_found && !edge_found && !firefox_found {
            Some("No supported browser (Chrome, Chromium, Edge, or Firefox) was detected.".to_owned())
        } else {
            Some("The browser connector helper binary (zinc-host) is not built or bundled yet.".to_owned())
        };

        IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: false,
                available: false,
                word_running: false,
                problem: Some(UNSUPPORTED_WORD_MSG.to_owned()),
            },
            chrome: ChromeIntegrationStatus {
                host_installed,
                available: chrome_avail,
                extension_dir: ext_dir_str,
                problem: chrome_problem,
                chrome_found,
                edge_found,
                chrome_host,
                edge_host,
            },
        }
    }
}

/// Dispatch `/api/integrations` and `/api/integrations/{word|chrome}/{install|uninstall|open}`.
pub fn handle_integrations_api(req: &ApiRequest) -> Option<ApiResponse> {
    let path = req.path.as_str();
    if path != "/api/integrations" && !path.starts_with("/api/integrations/") {
        return None;
    }

    let rest = path
        .strip_prefix("/api/integrations")
        .unwrap_or("")
        .trim_matches('/');
    let parts: Vec<&str> = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split('/').filter(|s| !s.is_empty()).collect()
    };

    let method = req.method.to_ascii_uppercase();
    if parts.is_empty() {
        if method != "GET" {
            return Some(json_resp(405, &json!({ "error": "method not allowed" })));
        }
        return Some(json_resp(200, &integrations_status()));
    }

    if method != "POST" || parts.len() != 2 {
        return Some(json_resp(404, &json!({ "error": "not found" })));
    }

    let (what, action) = (parts[0], parts[1]);
    let repo = default_integrations_repo();
    let p = integration_paths(&repo);

    match (what, action) {
        ("word", "install" | "uninstall") => handle_word_action(action, &p),
        ("chrome", "install" | "uninstall") => handle_chrome_action(action, &p),
        ("chrome", "open") => handle_chrome_open(req, &p),
        _ => Some(json_resp(404, &json!({ "error": "not found" }))),
    }
}

fn handle_word_action(action: &str, p: &IntegrationPaths) -> Option<ApiResponse> {
    #[cfg(target_os = "windows")]
    {
        if is_word_running() {
            return Some(json_resp(
                409,
                &json!({ "error": "Close Microsoft Word first, then try again." }),
            ));
        }
        if action == "install" {
            if !p.word_built.is_file() {
                return Some(json_resp(
                    409,
                    &json!({ "error": "The Word add-in is not built yet (run word\\build.ps1)." }),
                ));
            }
            if !p.word_install.is_file() {
                return Some(json_resp(
                    404,
                    &json!({ "error": format!("Word {action} script not found: {}", p.word_install.display()) }),
                ));
            }
            let local_app_data = windows_local_app_data().ok();
            let use_staging = should_stage_word_addin(
                &p.repo_root,
                p.word_is_packaged,
                local_app_data.as_deref(),
            );
            let (code, out) = if use_staging {
                let lad = match local_app_data {
                    Some(dir) => dir,
                    None => {
                        return Some(json_resp(
                            500,
                            &json!({ "error": "LOCALAPPDATA environment variable is not set." }),
                        ));
                    }
                };
                let stage_root = word_stage_root(&lad);
                let staged = match stage_word_addin(&p.repo_root, &p.word_built, &stage_root) {
                    Ok(s) => s,
                    Err(msg) => return Some(json_resp(500, &json!({ "error": msg }))),
                };
                let app_exe = p.repo_root.join("zinc-gpui.exe");
                let fallback_exe = p.repo_root.join("zotero-next-gpui.exe");
                let launcher = if app_exe.is_file() {
                    Some(app_exe)
                } else if fallback_exe.is_file() {
                    Some(fallback_exe)
                } else {
                    None
                };
                if let Some(exe) = launcher
                    && let Err(msg) = reg_set_string_value(WORD_LAUNCHER_KEY, "Launcher", &exe)
                {
                    log::info!("could not update Word Launcher registry value: {msg}");
                }
                let staged_script = staged.word_dir.join("install.ps1");
                let script = if staged_script.is_file() {
                    &staged_script
                } else {
                    &p.word_install
                };
                let addin_arg = staged.addin_dir.to_string_lossy().into_owned();
                let res = run_powershell_args(script, &["-AddinDir", &addin_arg]);
                if res.0 == 0 {
                    prune_old_word_stage_slots(&stage_root, &staged.slot_name);
                }
                res
            } else {
                run_powershell(&p.word_install)
            };
            if code != 0 {
                return Some(json_resp(
                    500,
                    &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
                ));
            }
            return Some(json_resp(
                200,
                &json!({ "ok": true, "status": integrations_status() }),
            ));
        }

        // uninstall
        let stage_root = windows_local_app_data().ok().map(|lad| word_stage_root(&lad));
        let staged_word_dir = stage_root.as_deref().and_then(latest_staged_word_dir);
        let staged_uninstall = staged_word_dir.as_ref().map(|d| d.join("uninstall.ps1"));
        let script = if p.word_uninstall.is_file() {
            &p.word_uninstall
        } else if let Some(ref s) = staged_uninstall
            && s.is_file()
        {
            s
        } else {
            return Some(json_resp(
                404,
                &json!({ "error": format!("Word {action} script not found: {}", p.word_uninstall.display()) }),
            ));
        };
        let staged_addin = staged_word_dir
            .as_ref()
            .map(|d| d.join("addin"))
            .filter(|d| d.join("ZoteroNextWord.dll").is_file());
        let (code, out) = if let Some(ref addin_dir) = staged_addin {
            let addin_arg = addin_dir.to_string_lossy().into_owned();
            run_powershell_args(script, &["-AddinDir", &addin_arg])
        } else {
            run_powershell(script)
        };
        if code != 0 {
            return Some(json_resp(
                500,
                &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
            ));
        }
        if let Some(ref root) = stage_root {
            remove_word_stage_root(root);
        }
        Some(json_resp(
            200,
            &json!({ "ok": true, "status": integrations_status() }),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (action, p);
        Some(json_resp(
            501,
            &json!({ "error": UNSUPPORTED_WORD_MSG, "unsupported": true }),
        ))
    }
}

fn handle_chrome_action(action: &str, p: &IntegrationPaths) -> Option<ApiResponse> {
    #[cfg(target_os = "windows")]
    {
        if action == "install" {
            if !p.host_exe.is_file() {
                return Some(json_resp(
                    409,
                    &json!({ "error": "The connector helper is not built yet (connector-host)." }),
                ));
            }
            let resolved_exe = canonical_manifest_host_path(&p.host_exe);
            let local_app_data = match windows_local_app_data() {
                Ok(dir) => dir,
                Err(msg) => return Some(json_resp(500, &json!({ "error": msg }))),
            };
            if p.host_install.is_file() {
                let win_targets = native_host_targets_for_os("windows", &local_app_data);
                let win_legacy = legacy_native_host_targets_for_os("windows", &local_app_data);
                // Snapshot custom origins/extensions before install.ps1 overwrites/removes manifests.
                let mut preserved: Vec<(PathBuf, NativeHostKind, Vec<String>)> = Vec::new();
                for target in &win_targets {
                    if preserved.iter().any(|(path, _, _)| path == &target.manifest_path) {
                        continue;
                    }
                    let sources = manifest_preservation_sources(target, &win_legacy);
                    let ids = merged_extension_ids(target.kind, &sources);
                    preserved.push((target.manifest_path.clone(), target.kind, ids));
                }
                let (code, out) = run_powershell(&p.host_install);
                if code != 0 {
                    return Some(json_resp(
                        500,
                        &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
                    ));
                }
                // Re-apply preserved custom origins/extensions to both Chromium and Firefox
                // manifests, and register the Firefox native messaging host alongside Chrome/Edge.
                for (manifest_path, kind, pre_ids) in preserved {
                    let mut merged = merged_extension_ids(kind, &[manifest_path.clone()]);
                    for id in pre_ids {
                        if !merged.iter().any(|existing| existing == &id) {
                            merged.push(id);
                        }
                    }
                    let id_refs: Vec<&str> = merged.iter().map(String::as_str).collect();
                    let manifest = match kind {
                        NativeHostKind::Chromium => {
                            build_chromium_native_host_manifest(&resolved_exe, &id_refs)
                        }
                        NativeHostKind::Firefox => {
                            build_firefox_native_host_manifest(&resolved_exe, &id_refs)
                        }
                    };
                    if let Some(parent) = manifest_path.parent()
                        && let Err(e) = std::fs::create_dir_all(parent)
                    {
                        log::info!(
                            "failed to create native messaging directory {}: {e}",
                            parent.display()
                        );
                        continue;
                    }
                    match serde_json::to_string_pretty(&manifest) {
                        Ok(body) => {
                            if !std::fs::read(&manifest_path)
                                .is_ok_and(|old| old == body.as_bytes())
                                && let Err(e) = std::fs::write(&manifest_path, body.as_bytes())
                            {
                                log::info!(
                                    "failed to write native messaging manifest {}: {e}",
                                    manifest_path.display()
                                );
                            }
                        }
                        Err(e) => log::info!("failed to serialize native host manifest: {e}"),
                    }
                }
                if let Some(ff) = win_targets
                    .into_iter()
                    .find(|t| t.kind == NativeHostKind::Firefox)
                    && let Some(reg_key) = ff.registry_key
                {
                    let _ = reg_set_default_value(reg_key, &ff.manifest_path);
                }
                if let Err(msg) =
                    remove_legacy_manifests("windows", &local_app_data, win_legacy)
                {
                    log::info!("legacy connector host manifests left behind: {msg}");
                }
                delete_legacy_windows_host_keys();
            } else {
                if let Err(msg) =
                    migrate_and_refresh_manifests("windows", &local_app_data, &resolved_exe, false)
                {
                    return Some(json_resp(500, &json!({ "error": msg })));
                }
                if let Err(msg) = register_windows_host_keys(&local_app_data) {
                    return Some(json_resp(500, &json!({ "error": msg })));
                }
            }
            return Some(json_resp(
                200,
                &json!({ "ok": true, "status": integrations_status() }),
            ));
        }

        // uninstall
        let local_app_data = windows_local_app_data().ok();
        if p.host_uninstall.is_file() {
            let (code, out) = run_powershell(&p.host_uninstall);
            if code != 0 {
                return Some(json_resp(
                    500,
                    &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
                ));
            }
            reg_delete_key_quiet(FIREFOX_HOST_KEY);
            delete_legacy_windows_host_keys();
            if let Some(ref lad) = local_app_data {
                let _ = remove_native_host_manifests_for_os("windows", lad);
            }
        } else {
            reg_delete_key_quiet(CHROME_HOST_KEY);
            reg_delete_key_quiet(EDGE_HOST_KEY);
            reg_delete_key_quiet(FIREFOX_HOST_KEY);
            delete_legacy_windows_host_keys();
            if let Some(ref lad) = local_app_data
                && let Err(msg) = remove_native_host_manifests_for_os("windows", lad)
            {
                return Some(json_resp(500, &json!({ "error": msg })));
            }
        }
        Some(json_resp(
            200,
            &json!({ "ok": true, "status": integrations_status() }),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let Ok(home_raw) = std::env::var("HOME") else {
            return Some(json_resp(
                500,
                &json!({ "error": "HOME environment variable is not set." }),
            ));
        };
        let home = PathBuf::from(home_raw);

        if action == "install" {
            if !p.host_exe.is_file() {
                return Some(json_resp(
                    409,
                    &json!({ "error": "The connector helper binary (zinc-host) is not built or bundled yet." }),
                ));
            }
            // On Linux the manifests point at ~/.local/bin/zinc-host, never at the AppImage mount.
            let resolved_exe = match install_host_binary(HOST_OS, &p.host_exe, &home) {
                Ok(path) => path,
                Err(msg) => return Some(json_resp(500, &json!({ "error": msg }))),
            };
            match migrate_and_refresh_manifests(HOST_OS, &home, &resolved_exe, false) {
                Ok(refresh) => {
                    let paths: Vec<String> = refresh
                        .written
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect();
                    let mut status = integrations_status();
                    // Browsers the user does not have are only logged.
                    let problems: Vec<String> = refresh
                        .failed
                        .iter()
                        .filter(|f| f.detected || !status.chrome.host_installed)
                        .map(|f| format!("{}: {}", f.browser, f.error))
                        .collect();
                    if !problems.is_empty() {
                        status.chrome.problem = Some(problems.join("; "));
                    }
                    Some(json_resp(
                        200,
                        &json!({
                            "ok": true,
                            "installed": paths,
                            "status": status
                        }),
                    ))
                }
                Err(msg) => Some(json_resp(500, &json!({ "error": msg }))),
            }
        } else {
            match remove_native_host_manifests_for_os(HOST_OS, &home) {
                Ok(removed) => {
                    if is_linux_like(HOST_OS) {
                        let bin = local_bin(&home);
                        let stable = bin.join(HOST_BINARY);
                        // A package that installs zinc-host into ~/.local/bin itself keeps it.
                        if !same_file(&stable, &p.host_exe) {
                            remove_file_if_present(&stable);
                        }
                        remove_file_if_present(&bin.join(LEGACY_HOST_BINARY));
                    }
                    let paths: Vec<String> = removed
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect();
                    Some(json_resp(
                        200,
                        &json!({
                            "ok": true,
                            "removed": paths,
                            "status": integrations_status()
                        }),
                    ))
                }
                Err(msg) => Some(json_resp(500, &json!({ "error": msg }))),
            }
        }
    }
}

fn handle_chrome_open(req: &ApiRequest, p: &IntegrationPaths) -> Option<ApiResponse> {
    let asked = req.query.get("browser").map(String::as_str);
    let browser = if asked == Some("edge")
        || (asked != Some("chrome") && find_browser_exe("chrome").is_none())
    {
        "edge"
    } else {
        "chrome"
    };

    let exe = find_browser_exe(browser);
    if let Some(ref bin) = exe {
        let _ = Command::new(bin)
            .arg(format!("{browser}://extensions"))
            .spawn();
    }

    let extension_dir = match crate::browser_extension::prepare() {
        Ok(Some(folder)) => folder,
        Ok(None) => p.extension_dir.clone(),
        Err(e) => return Some(json_resp(500, &json!({ "error": e }))),
    };
    if extension_dir.exists() {
        #[cfg(target_os = "windows")]
        {
            let win_path = extension_dir.to_string_lossy().replace('/', "\\");
            let _ = Command::new("explorer.exe").arg(win_path).spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("open").arg(&extension_dir).spawn();
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            let _ = Command::new("xdg-open").arg(&extension_dir).spawn();
        }
    }

    let opened = exe.is_some();
    Some(json_resp(
        200,
        &json!({
            "ok": true,
            "browser": browser,
            "opened": opened,
            "chromeOpened": opened,
            "extensionDir": extension_dir.to_string_lossy(),
        }),
    ))
}
/// Install or reinstall the Microsoft Word add-in directly (Windows) and return refreshed status.
pub fn install_word_addin() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_word_action_direct("install", &p)
}

/// Uninstall the Microsoft Word add-in directly (Windows) and return refreshed status.
pub fn uninstall_word_addin() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_word_action_direct("uninstall", &p)
}

/// Install or reinstall the Browser Connector native messaging host (Windows) and return refreshed status.
pub fn install_browser_connector() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_chrome_action_direct("install", &p)
}

/// Uninstall the Browser Connector native messaging host (Windows) and return refreshed status.
pub fn uninstall_browser_connector() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_chrome_action_direct("uninstall", &p)
}

fn run_word_action_direct(action: &str, p: &IntegrationPaths) -> Result<IntegrationsStatus, String> {
    let Some(resp) = handle_word_action(action, p) else {
        return Err("Word add-in action returned no response.".to_owned());
    };
    if resp.status == 200 {
        Ok(integrations_status())
    } else {
        let msg = serde_json::from_slice::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| format!("Word add-in {action} failed (HTTP {}).", resp.status));
        Err(msg)
    }
}

fn run_chrome_action_direct(
    action: &str,
    p: &IntegrationPaths,
) -> Result<IntegrationsStatus, String> {
    let Some(resp) = handle_chrome_action(action, p) else {
        return Err("Browser connector action returned no response.".to_owned());
    };
    let mut body = serde_json::from_slice::<Value>(&resp.body).unwrap_or_default();
    if resp.status == 200 {
        // The response's status also names browsers the install could not register with.
        serde_json::from_value(body["status"].take())
            .map_err(|e| format!("Browser connector {action} returned an unreadable status: {e}"))
    } else {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!("Browser connector {action} failed (HTTP {}).", resp.status)
            });
        Err(msg)
    }
}
} // mod native_impl

#[cfg(target_os = "windows")]
pub(crate) use native_impl::run_hidden;
#[cfg(not(target_arch = "wasm32"))]
pub use native_impl::{
    default_integrations_repo, handle_integrations_api, install_browser_connector,
    install_word_addin, integrations_status, integrations_status_for_repo, stable_native_host_path,
    sync_bundled_host_binary, sync_native_host_on_startup, uninstall_browser_connector,
    uninstall_word_addin,
};

#[cfg(target_arch = "wasm32")]
pub fn install_word_addin() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn uninstall_word_addin() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn install_browser_connector() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn uninstall_browser_connector() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn default_integrations_repo() -> PathBuf {
    PathBuf::new()
}

#[cfg(target_arch = "wasm32")]
pub fn integrations_status() -> IntegrationsStatus {
    IntegrationsStatus {
        unsupported: Some(true),
        word: WordIntegrationStatus {
            installed: false,
            available: false,
            word_running: false,
            problem: Some("Desktop integrations are not available in browser WASM builds.".to_owned()),
        },
        chrome: ChromeIntegrationStatus {
            host_installed: false,
            available: false,
            extension_dir: String::new(),
            problem: Some("Desktop integrations are not available in browser WASM builds.".to_owned()),
            chrome_found: false,
            edge_found: false,
            chrome_host: false,
            edge_host: false,
        },
    }
}

#[cfg(target_arch = "wasm32")]
pub fn integrations_status_for_repo(_repo: &Path) -> IntegrationsStatus {
    integrations_status()
}

#[cfg(target_arch = "wasm32")]
pub fn handle_integrations_api(req: &ApiRequest) -> Option<ApiResponse> {
    let path = req.path.as_str();
    if path != "/api/integrations" && !path.starts_with("/api/integrations/") {
        return None;
    }
    if path == "/api/integrations" && req.method.eq_ignore_ascii_case("GET") {
        return Some(json_resp(200, &integrations_status()));
    }
    Some(json_resp(
        501,
        &json!({
            "error": "Desktop integrations are not available in browser WASM builds.",
            "unsupported": true
        }),
    ))
}

fn json_resp<T: Serialize>(status: u16, value: &T) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/json; charset=utf-8".to_owned(),
    );
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    ApiResponse {
        status,
        headers,
        body,
    }
}

/// Parse an [`IntegrationsStatus`] from raw JSON (helper for clients/tests).
pub fn parse_integrations_status(val: &Value) -> Result<IntegrationsStatus, serde_json::Error> {
    serde_json::from_value(val.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(word_installed: bool, word_avail: bool, host_installed: bool, chrome_avail: bool) -> IntegrationsStatus {
        IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: word_installed,
                available: word_avail,
                word_running: false,
                problem: None,
            },
            chrome: ChromeIntegrationStatus {
                host_installed,
                available: chrome_avail,
                extension_dir: String::new(),
                problem: None,
                chrome_found: true,
                edge_found: false,
                chrome_host: host_installed,
                edge_host: false,
            },
        }
    }

    #[test]
    fn detect_missing_connectors_covers_windows_and_unix() {
        let both_missing = detect_missing_connectors(&status(false, true, false, true), true)
            .expect("both missing on Windows");
        assert!(both_missing.word_missing && both_missing.browser_missing);
        assert!(both_missing.word_available && both_missing.browser_available);
        assert_eq!(
            both_missing.title(),
            "Zinc Word add-in & Zinc Browser Connector not installed"
        );

        let word_only = detect_missing_connectors(&status(false, true, true, true), true)
            .expect("word missing on Windows");
        assert!(word_only.word_missing && !word_only.browser_missing);
        assert_eq!(word_only.title(), "Zinc Microsoft Word add-in not installed");

        let browser_only = detect_missing_connectors(&status(true, true, false, true), true)
            .expect("browser missing on Windows");
        assert!(!browser_only.word_missing && browser_only.browser_missing);
        assert_eq!(browser_only.title(), "Zinc Browser Connector not installed");

        assert!(detect_missing_connectors(&status(true, true, true, true), true).is_none());

        // Non-Windows ignores the Windows-only Word COM add-in.
        let unix_browser = detect_missing_connectors(&status(false, false, false, false), false)
            .expect("browser missing on Linux/macOS");
        assert!(!unix_browser.word_missing && unix_browser.browser_missing);
        assert!(detect_missing_connectors(&status(false, false, true, false), false).is_none());
    }

    #[test]
    fn native_host_manifests_match_chromium_and_firefox_schemas() {
        let host = Path::new("/opt/zinc/zinc-host");
        let chromium = build_chromium_native_host_manifest(host, &[]);
        assert_eq!(chromium["name"], "org.zinc.connector_host");
        assert_eq!(chromium["type"], "stdio");
        assert_eq!(chromium["path"], "/opt/zinc/zinc-host");
        assert_eq!(
            chromium["allowed_origins"],
            json!([format!("chrome-extension://{CONNECTOR_EXTENSION_ID}/")])
        );
        assert!(chromium.get("allowed_extensions").is_none());

        let firefox = build_firefox_native_host_manifest(host, &[]);
        assert_eq!(firefox["name"], NATIVE_HOST_NAME);
        assert_eq!(firefox["type"], "stdio");
        assert_eq!(firefox["path"], "/opt/zinc/zinc-host");
        assert_eq!(firefox["allowed_extensions"], json!(["zinc@borakati.com"]));
        assert!(firefox.get("allowed_origins").is_none());
    }

    #[test]
    fn native_host_target_paths_resolve_for_windows_macos_and_linux() {
        let norm = |p: &Path| p.to_string_lossy().replace('\\', "/");

        let mac = native_host_targets_for_os("macos", Path::new("/Users/ada"));
        let mac_paths: Vec<(&str, NativeHostKind, String)> = mac
            .iter()
            .map(|t| (t.browser, t.kind, norm(&t.manifest_path)))
            .collect();
        assert_eq!(
            mac_paths,
            vec![
                (
                    "chrome",
                    NativeHostKind::Chromium,
                    "/Users/ada/Library/Application Support/Google/Chrome/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
                (
                    "chromium",
                    NativeHostKind::Chromium,
                    "/Users/ada/Library/Application Support/Chromium/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
                (
                    "edge",
                    NativeHostKind::Chromium,
                    "/Users/ada/Library/Application Support/Microsoft Edge/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
                (
                    "firefox",
                    NativeHostKind::Firefox,
                    "/Users/ada/Library/Application Support/Mozilla/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
            ]
        );

        let linux = native_host_targets_for_os("linux", Path::new("/home/ada"));
        let linux_paths: Vec<(&str, NativeHostKind, String)> = linux
            .iter()
            .map(|t| (t.browser, t.kind, norm(&t.manifest_path)))
            .collect();
        assert_eq!(
            linux_paths,
            vec![
                (
                    "chrome",
                    NativeHostKind::Chromium,
                    "/home/ada/.config/google-chrome/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
                (
                    "chromium",
                    NativeHostKind::Chromium,
                    "/home/ada/.config/chromium/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
                (
                    "edge",
                    NativeHostKind::Chromium,
                    "/home/ada/.config/microsoft-edge/NativeMessagingHosts/org.zinc.connector_host.json".to_owned()
                ),
                (
                    "firefox",
                    NativeHostKind::Firefox,
                    "/home/ada/.mozilla/native-messaging-hosts/org.zinc.connector_host.json".to_owned()
                ),
            ]
        );

        let win = native_host_targets_for_os("windows", Path::new("C:/Users/Ada/AppData/Local"));
        assert_eq!(win.len(), 3);
        assert_eq!(
            win[0].registry_key,
            Some(r"HKCU\Software\Google\Chrome\NativeMessagingHosts\org.zinc.connector_host")
        );
        assert_eq!(
            win[1].registry_key,
            Some(r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\org.zinc.connector_host")
        );
        assert_eq!(
            win[2].registry_key,
            Some(r"HKCU\Software\Mozilla\NativeMessagingHosts\org.zinc.connector_host")
        );
        assert_eq!(
            norm(&win[0].manifest_path),
            "C:/Users/Ada/AppData/Local/zinc-connector-host/org.zinc.connector_host.json"
        );
        assert_eq!(
            norm(&win[2].manifest_path),
            "C:/Users/Ada/AppData/Local/zinc-connector-host/org.zinc.connector_host.firefox.json"
        );

        let legacy_win =
            legacy_native_host_targets_for_os("windows", Path::new("C:/Users/Ada/AppData/Local"));
        assert_eq!(
            norm(&legacy_win[0].manifest_path),
            "C:/Users/Ada/AppData/Local/zotero-next-connector-host/com.zotero_next.connector_host.json"
        );
        assert_eq!(
            legacy_win[2].registry_key,
            Some(r"HKCU\Software\Mozilla\NativeMessagingHosts\com.zotero_next.connector_host")
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pure_rust_native_host_writer_installs_and_removes_manifests() {
        let root = std::env::temp_dir().join(format!(
            "zn-native-host-install-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let fake_host = root.join("zinc-host");

        for target_os in ["macos", "linux", "windows"] {
            let base = root.join(target_os);
            let written =
                native_impl::migrate_and_refresh_manifests(target_os, &base, &fake_host, false)
                    .expect("write manifests")
                    .written;
            assert!(!written.is_empty());

            for target in native_host_targets_for_os(target_os, &base) {
                assert!(
                    target.manifest_path.is_file(),
                    "missing manifest for {target_os}/{}",
                    target.browser
                );
                let raw = std::fs::read_to_string(&target.manifest_path).unwrap();
                let parsed: Value = serde_json::from_str(&raw).unwrap();
                assert_eq!(parsed["name"], NATIVE_HOST_NAME);
                assert_eq!(parsed["type"], "stdio");
                match target.kind {
                    NativeHostKind::Chromium => {
                        assert_eq!(
                            parsed["allowed_origins"],
                            json!([format!("chrome-extension://{CONNECTOR_EXTENSION_ID}/")])
                        );
                        assert!(parsed.get("allowed_extensions").is_none());
                    }
                    NativeHostKind::Firefox => {
                        assert_eq!(parsed["allowed_extensions"], json!(["zinc@borakati.com"]));
                        assert!(parsed.get("allowed_origins").is_none());
                    }
                }
            }

            let removed =
                native_impl::remove_native_host_manifests_for_os(target_os, &base)
                    .expect("remove manifests");
            assert_eq!(removed.len(), written.len());
            for target in native_host_targets_for_os(target_os, &base) {
                assert!(!target.manifest_path.exists());
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Issue #33: macOS denied Chrome's folder, so Edge was never registered.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn one_blocked_browser_does_not_stop_the_others() {
        let home = scratch_dir("host-blocked-browser");
        let support = home.join("Library").join("Application Support");
        let host = home.join("zinc-host");
        let manifest = |dir: &str| {
            support
                .join(dir)
                .join("NativeMessagingHosts")
                .join("org.zinc.connector_host.json")
        };

        // `Google` is a file, so nothing below it can be created.
        std::fs::create_dir_all(&support).unwrap();
        std::fs::write(support.join("Google"), b"").unwrap();
        // Edge still has its pre-rename manifest.
        let edge_legacy = manifest("Microsoft Edge")
            .with_file_name("com.zotero_next.connector_host.json");
        std::fs::create_dir_all(edge_legacy.parent().unwrap()).unwrap();
        std::fs::write(&edge_legacy, b"{}").unwrap();

        let refresh = native_impl::migrate_and_refresh_manifests("macos", &home, &host, false)
            .expect("the other browsers are registered");
        assert_eq!(
            refresh.written,
            vec![
                manifest("Chromium"),
                manifest("Microsoft Edge"),
                manifest("Mozilla")
            ]
        );
        assert!(manifest("Microsoft Edge").is_file());
        assert!(!edge_legacy.exists());
        let failed: Vec<_> = refresh
            .failed
            .iter()
            .map(|f| (f.browser, f.detected))
            .collect();
        assert_eq!(failed, vec![("chrome", false)]);
        assert!(refresh.failed[0].error.contains("Chrome"));

        // Uninstall: a manifest that cannot be deleted is reported after the rest are removed.
        std::fs::remove_file(manifest("Chromium")).unwrap();
        std::fs::create_dir(manifest("Chromium")).unwrap();
        let err = native_impl::remove_native_host_manifests_for_os("macos", &home)
            .expect_err("Chromium's manifest is left behind");
        assert!(err.contains("Chromium"), "{err}");
        assert!(!manifest("Microsoft Edge").exists());
        assert!(!manifest("Mozilla").exists());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn failed_browser_keeps_its_legacy_manifest_and_all_blocked_is_an_error() {
        let home = scratch_dir("host-blocked-legacy");
        let hosts = home
            .join(".config")
            .join("google-chrome")
            .join("NativeMessagingHosts");
        // A folder where the new manifest belongs makes only the write fail.
        std::fs::create_dir_all(hosts.join("org.zinc.connector_host.json")).unwrap();
        let legacy = hosts.join("com.zotero_next.connector_host.json");
        std::fs::write(&legacy, b"{}").unwrap();
        let host = home.join("zinc-host");

        // Startup refresh: Chrome is the only browser with a profile folder.
        let err = native_impl::migrate_and_refresh_manifests("linux", &home, &host, true)
            .expect_err("nothing could be registered");
        assert!(err.contains("google-chrome"), "{err}");
        assert!(legacy.is_file());

        let refresh = native_impl::migrate_and_refresh_manifests("linux", &home, &host, false)
            .expect("the other browsers are registered");
        assert_eq!(refresh.written.len(), 3);
        assert_eq!(refresh.failed.len(), 1);
        assert!(refresh.failed[0].detected);
        assert!(legacy.is_file(), "Chrome still needs its old manifest");

        let _ = std::fs::remove_dir_all(&home);
    }

    /// A fresh, empty temp folder unique to this test and process.
    #[cfg(not(target_arch = "wasm32"))]
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zn-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn sync_bundled_host_binary_copies_skips_identical_and_replaces_changed() {
        let root = scratch_dir("host-binary-sync");
        let bundled = root.join("mount").join("zinc-host");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&bundled, b"host v1").unwrap();
        let stable = root.join(".local").join("bin").join("zinc-host");

        assert_eq!(sync_bundled_host_binary(&bundled, &stable), Ok(true));
        assert_eq!(std::fs::read(&stable).unwrap(), b"host v1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&stable).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        assert_eq!(sync_bundled_host_binary(&bundled, &stable), Ok(false));
        assert_eq!(sync_bundled_host_binary(&bundled, &bundled), Ok(false));

        // Same length, different bytes: an update must still replace the copy.
        std::fs::write(&bundled, b"host v2").unwrap();
        assert_eq!(sync_bundled_host_binary(&bundled, &stable), Ok(true));
        assert_eq!(std::fs::read(&stable).unwrap(), b"host v2");

        let leftovers: Vec<_> = std::fs::read_dir(stable.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("zinc-host")]);

        assert!(sync_bundled_host_binary(&root.join("missing"), &stable).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn migrate_and_refresh_manifests_replaces_legacy_manifest() {
        let home = scratch_dir("host-manifest-migrate");
        let legacy_dir = home
            .join(".config")
            .join("google-chrome")
            .join("NativeMessagingHosts");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy = legacy_dir.join("com.zotero_next.connector_host.json");
        std::fs::write(
            &legacy,
            br#"{"path":"/tmp/.mount_old/usr/bin/zotero-next-host"}"#,
        )
        .unwrap();
        let host = home.join(".local").join("bin").join("zinc-host");

        let written = native_impl::migrate_and_refresh_manifests("linux", &home, &host, true)
            .expect("migrate manifests")
            .written;

        let current = legacy_dir.join("org.zinc.connector_host.json");
        assert_eq!(written, vec![current.clone()]);
        assert!(!legacy.exists());
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&current).unwrap()).unwrap();
        assert_eq!(parsed["name"], "org.zinc.connector_host");
        assert_eq!(parsed["path"], &*host.to_string_lossy());
        // Browsers without a profile folder get no manifest at startup.
        assert!(!home.join(".mozilla").exists());
        assert!(!home.join(".config").join("chromium").exists());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn startup_refresh_moves_linux_host_out_of_appimage_mount() {
        let root = scratch_dir("host-startup-refresh");
        let home = root.join("home");
        let bundled = root.join("mount").join("usr").join("bin").join("zinc-host");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&bundled, b"host").unwrap();

        // Never installed: nothing is written.
        std::fs::create_dir_all(home.join(".mozilla")).unwrap();
        assert_eq!(
            native_impl::refresh_installed_host("linux", &home, &bundled, || false),
            Ok(None)
        );
        assert!(!home.join(".local").exists());

        // A pre-rename install: legacy manifest plus legacy ~/.local/bin copy.
        let ff_dir = home.join(".mozilla").join("native-messaging-hosts");
        std::fs::create_dir_all(&ff_dir).unwrap();
        std::fs::write(ff_dir.join("com.zotero_next.connector_host.json"), b"{}").unwrap();
        let bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("zotero-next-host"), b"old").unwrap();

        let written = native_impl::refresh_installed_host("linux", &home, &bundled, || false)
            .expect("refresh")
            .expect("installed");
        let stable = std::fs::canonicalize(bin.join("zinc-host")).unwrap();
        assert_eq!(std::fs::read(&stable).unwrap(), b"host");
        assert!(!bin.join("zotero-next-host").exists());
        assert!(!ff_dir.join("com.zotero_next.connector_host.json").exists());
        assert_eq!(written, vec![ff_dir.join("org.zinc.connector_host.json")]);
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&written[0]).unwrap()).unwrap();
        assert_eq!(parsed["path"], &*stable.to_string_lossy());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn migrate_and_refresh_manifests_preserves_custom_origins_and_extensions() {
        let root = scratch_dir("host-preserve-origins");
        let custom_chrome_id = "eppaficedmefeepfigmgilmbfkdhcdol";
        let custom_chrome_origin = format!("chrome-extension://{custom_chrome_id}/");
        let default_chrome_origin = format!("chrome-extension://{CONNECTOR_EXTENSION_ID}/");
        let custom_firefox_id = "zinc-dev@example.org";

        // 1. Migrating a legacy com.zotero_next.connector_host.json preserves custom origins
        //    (Chromium) and custom extensions (Firefox) alongside the defaults.
        let home = root.join("linux-home");
        let chrome_dir = home
            .join(".config")
            .join("google-chrome")
            .join("NativeMessagingHosts");
        let firefox_dir = home.join(".mozilla").join("native-messaging-hosts");
        std::fs::create_dir_all(&chrome_dir).unwrap();
        std::fs::create_dir_all(&firefox_dir).unwrap();

        let legacy_chrome = chrome_dir.join("com.zotero_next.connector_host.json");
        std::fs::write(
            &legacy_chrome,
            serde_json::to_vec_pretty(&json!({
                "name": "com.zotero_next.connector_host",
                "path": "/tmp/.mount_old/usr/bin/zotero-next-host",
                "type": "stdio",
                "allowed_origins": [
                    custom_chrome_origin,
                    "https://not-an-extension.example/",
                    "chrome-extension://",
                    "chrome-extension://has/slash/",
                    custom_chrome_origin,
                    default_chrome_origin,
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let legacy_firefox = firefox_dir.join("com.zotero_next.connector_host.json");
        std::fs::write(
            &legacy_firefox,
            serde_json::to_vec_pretty(&json!({
                "name": "com.zotero_next.connector_host",
                "path": "/tmp/.mount_old/usr/bin/zotero-next-host",
                "type": "stdio",
                "allowed_extensions": [
                    custom_firefox_id,
                    "",
                    "   ",
                    FIREFOX_EXTENSION_ID,
                    custom_firefox_id,
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let host_v1 = home.join(".local").join("bin").join("zinc-host");
        let written = native_impl::migrate_and_refresh_manifests("linux", &home, &host_v1, true)
            .expect("migrate legacy manifests")
            .written;
        assert_eq!(written.len(), 2);
        assert!(!legacy_chrome.exists());
        assert!(!legacy_firefox.exists());

        let current_chrome = chrome_dir.join("org.zinc.connector_host.json");
        let parsed_chrome: Value =
            serde_json::from_str(&std::fs::read_to_string(&current_chrome).unwrap()).unwrap();
        assert_eq!(
            parsed_chrome["allowed_origins"],
            json!([default_chrome_origin, custom_chrome_origin])
        );

        let current_firefox = firefox_dir.join("org.zinc.connector_host.json");
        let parsed_firefox: Value =
            serde_json::from_str(&std::fs::read_to_string(&current_firefox).unwrap()).unwrap();
        assert_eq!(
            parsed_firefox["allowed_extensions"],
            json!([FIREFOX_EXTENSION_ID, custom_firefox_id])
        );

        // 2. Re-running sync when org.zinc.connector_host.json already holds a custom origin
        //    preserves it across refreshes (including when the host binary path changes).
        let host_v2 = home.join(".local").join("bin").join("zinc-host-v2");
        let refreshed = native_impl::migrate_and_refresh_manifests("linux", &home, &host_v2, true)
            .expect("refresh existing manifests")
            .written;
        assert_eq!(refreshed.len(), 2);

        let parsed_chrome_v2: Value =
            serde_json::from_str(&std::fs::read_to_string(&current_chrome).unwrap()).unwrap();
        assert_eq!(parsed_chrome_v2["path"], &*host_v2.to_string_lossy());
        assert_eq!(
            parsed_chrome_v2["allowed_origins"],
            json!([default_chrome_origin, custom_chrome_origin])
        );

        let parsed_firefox_v2: Value =
            serde_json::from_str(&std::fs::read_to_string(&current_firefox).unwrap()).unwrap();
        assert_eq!(parsed_firefox_v2["path"], &*host_v2.to_string_lossy());
        assert_eq!(
            parsed_firefox_v2["allowed_extensions"],
            json!([FIREFOX_EXTENSION_ID, custom_firefox_id])
        );

        // 3. Windows legacy folder migration also preserves custom origins across syncs.
        let win_base = root.join("win-localappdata");
        let win_legacy_dir = win_base.join("zotero-next-connector-host");
        std::fs::create_dir_all(&win_legacy_dir).unwrap();
        std::fs::write(
            win_legacy_dir.join("com.zotero_next.connector_host.json"),
            serde_json::to_vec_pretty(&json!({
                "name": "com.zotero_next.connector_host",
                "path": "C:\\old\\zotero-next-host.exe",
                "type": "stdio",
                "allowed_origins": [custom_chrome_origin]
            }))
            .unwrap(),
        )
        .unwrap();

        let win_host = win_base.join("zinc-host.exe");
        native_impl::migrate_and_refresh_manifests("windows", &win_base, &win_host, false)
            .expect("windows migrate");
        let win_current = win_base
            .join("zinc-connector-host")
            .join("org.zinc.connector_host.json");
        let parsed_win: Value =
            serde_json::from_str(&std::fs::read_to_string(&win_current).unwrap()).unwrap();
        assert_eq!(
            parsed_win["allowed_origins"],
            json!([default_chrome_origin, custom_chrome_origin])
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn word_stage_tag_sanitizes_version_and_falls_back_to_dll_metadata() {
        assert_eq!(
            native_impl::sanitize_word_stage_tag("\u{feff} 0.6.0+abc1234-20261219 \r\n"),
            "0.6.0-abc1234-20261219"
        );
        assert_eq!(native_impl::sanitize_word_stage_tag("v0.6.0"), "0.6.0");
        assert_eq!(native_impl::sanitize_word_stage_tag("V1.2.3-beta.1"), "1.2.3-beta.1");
        assert_eq!(native_impl::sanitize_word_stage_tag("  ..///..  "), "");
        assert_eq!(native_impl::sanitize_word_stage_tag("dev/branch:1"), "dev-branch-1");
        let long = format!("0.6.0-{}", "a".repeat(90));
        let sanitized_long = native_impl::sanitize_word_stage_tag(&long);
        assert!(sanitized_long.len() <= 64);
        assert!(!sanitized_long.ends_with('.') && !sanitized_long.ends_with('-'));

        let root = scratch_dir("word-stage-tag");
        let dll = root.join("word").join("addin").join("ZoteroNextWord.dll");
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        std::fs::write(&dll, b"1234567890").unwrap();

        // No version.txt -> deterministic `<len>-<mtime>` fallback.
        let fallback = native_impl::word_stage_tag_for_repo(&root, &dll);
        assert!(
            fallback.starts_with("10-"),
            "expected DLL length prefix in fallback tag, got {fallback}"
        );

        // Blank/invalid version.txt still falls back.
        std::fs::write(root.join("version.txt"), "  ///  ").unwrap();
        assert_eq!(native_impl::word_stage_tag_for_repo(&root, &dll), fallback);

        // Valid version.txt wins.
        std::fs::write(root.join("version.txt"), "\u{feff}0.6.0+deadbeef-20261219\n").unwrap();
        assert_eq!(
            native_impl::word_stage_tag_for_repo(&root, &dll),
            "0.6.0-deadbeef-20261219"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn should_stage_word_addin_matches_packaged_and_velopack_dirs() {
        let lad = Path::new(r"C:\Users\Ada\AppData\Local");
        // Packaged layout always stages externally.
        assert!(native_impl::should_stage_word_addin(
            Path::new(r"C:\Custom\Zinc"),
            true,
            Some(lad)
        ));
        // Dev layout inside %LOCALAPPDATA%\Zinc (case-insensitive) stages externally.
        assert!(native_impl::should_stage_word_addin(
            Path::new(r"c:\users\ada\appdata\local\zinc\current"),
            false,
            Some(lad)
        ));
        // Sibling prefix %LOCALAPPDATA%\ZincOther must not match %LOCALAPPDATA%\Zinc.
        assert!(!native_impl::should_stage_word_addin(
            Path::new(r"C:\Users\Ada\AppData\Local\ZincOther\current"),
            false,
            Some(lad)
        ));
        // Dev checkout outside %LOCALAPPDATA%\Zinc does not stage externally.
        assert!(!native_impl::should_stage_word_addin(
            Path::new(r"C:\Users\Ada\zotero-next"),
            false,
            Some(lad)
        ));
        assert_eq!(
            native_impl::word_stage_root(lad),
            lad.join("zinc-word-addin")
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn stage_word_addin_preserves_relative_layout_and_skips_dev_dist() {
        let root = scratch_dir("word-stage-layout");
        let repo = root.join("app");
        let stage_root = root.join("zinc-word-addin");
        let word = repo.join("word");
        std::fs::create_dir_all(word.join("addin").join("sidebar")).unwrap();
        std::fs::create_dir_all(word.join("sidebar").join("dist")).unwrap();
        std::fs::create_dir_all(word.join("dist").join("old")).unwrap();
        let dll = word.join("addin").join("ZoteroNextWord.dll");
        std::fs::write(&dll, b"dll-v1").unwrap();
        std::fs::write(word.join("addin").join("WebView2Loader.dll"), b"wv2").unwrap();
        std::fs::write(word.join("addin").join("sidebar").join("index.html"), b"<h1>addin-sidebar</h1>").unwrap();
        std::fs::write(word.join("sidebar").join("dist").join("index.html"), b"<h1>word-sidebar</h1>").unwrap();
        std::fs::write(word.join("install.ps1"), b"# install").unwrap();
        std::fs::write(word.join("uninstall.ps1"), b"# uninstall").unwrap();
        std::fs::write(word.join("dist").join("old").join("skip.txt"), b"skip").unwrap();
        std::fs::write(repo.join("version.txt"), "0.6.0+abc1234").unwrap();

        let staged = native_impl::stage_word_addin_with(&repo, &dll, &stage_root, 1_700_000_000, |_| false)
            .expect("stage packaged word add-in");

        assert_eq!(staged.slot_name, "v0.6.0-abc1234");
        assert_eq!(staged.slot_dir, stage_root.join("v0.6.0-abc1234"));
        assert_eq!(staged.word_dir, staged.slot_dir.join("word"));
        assert_eq!(staged.addin_dir, staged.word_dir.join("addin"));
        assert_eq!(std::fs::read(staged.addin_dir.join("ZoteroNextWord.dll")).unwrap(), b"dll-v1");
        assert_eq!(std::fs::read(staged.addin_dir.join("WebView2Loader.dll")).unwrap(), b"wv2");
        assert_eq!(
            std::fs::read(staged.addin_dir.join("sidebar").join("index.html")).unwrap(),
            b"<h1>addin-sidebar</h1>"
        );
        assert_eq!(
            std::fs::read(staged.word_dir.join("sidebar").join("dist").join("index.html")).unwrap(),
            b"<h1>word-sidebar</h1>"
        );
        assert!(staged.word_dir.join("install.ps1").is_file());
        assert!(staged.word_dir.join("uninstall.ps1").is_file());
        assert!(!staged.word_dir.join("dist").exists());

        // Dev layout inside Velopack dir (only word/dist/addin exists) promotes dist/addin -> word/addin.
        let dev_repo = root.join("dev-app");
        let dev_dll = dev_repo.join("word").join("dist").join("addin").join("ZoteroNextWord.dll");
        std::fs::create_dir_all(dev_dll.parent().unwrap()).unwrap();
        std::fs::write(&dev_dll, b"dev-dll").unwrap();
        std::fs::write(dev_repo.join("version.txt"), "0.6.1").unwrap();
        let dev_staged =
            native_impl::stage_word_addin_with(&dev_repo, &dev_dll, &stage_root, 1_700_000_005, |_| false)
                .expect("stage dev layout word add-in");
        assert_eq!(
            std::fs::read(dev_staged.addin_dir.join("ZoteroNextWord.dll")).unwrap(),
            b"dev-dll"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn stage_word_addin_picks_timestamped_fallback_when_slot_locked_and_prunes_old_slots() {
        let root = scratch_dir("word-stage-lock-prune");
        let repo = root.join("app");
        let stage_root = root.join("zinc-word-addin");
        let dll = repo.join("word").join("addin").join("ZoteroNextWord.dll");
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        std::fs::write(&dll, b"dll-v2").unwrap();
        std::fs::write(repo.join("word").join("install.ps1"), b"# install").unwrap();
        std::fs::write(repo.join("word").join("uninstall.ps1"), b"# uninstall").unwrap();
        std::fs::write(repo.join("version.txt"), "0.6.0").unwrap();

        // Pre-populate v0.6.0 and v0.6.0-1700000100 as locked, plus older unlocked slots and an unrelated folder.
        let locked_primary = stage_root.join("v0.6.0");
        let locked_ts = stage_root.join("v0.6.0-1700000100");
        let old_slot = stage_root.join("v0.5.5");
        let leftover_tmp = stage_root.join(".staging-999-123");
        let unrelated = stage_root.join("notes");
        for dir in [&locked_primary, &locked_ts, &old_slot, &leftover_tmp, &unrelated] {
            std::fs::create_dir_all(dir.join("word").join("addin")).unwrap();
        }
        std::fs::write(locked_primary.join("word").join("addin").join("ZoteroNextWord.dll"), b"old-locked").unwrap();
        std::fs::write(locked_ts.join("word").join("addin").join("ZoteroNextWord.dll"), b"ts-locked").unwrap();
        std::fs::write(old_slot.join("word").join("addin").join("ZoteroNextWord.dll"), b"v055").unwrap();

        let staged = native_impl::stage_word_addin_with(
            &repo,
            &dll,
            &stage_root,
            1_700_000_100,
            |slot| slot == locked_primary || slot == locked_ts,
        )
        .expect("stage fallback slot");

        assert_eq!(staged.slot_name, "v0.6.0-1700000100-1");
        assert_eq!(std::fs::read(staged.addin_dir.join("ZoteroNextWord.dll")).unwrap(), b"dll-v2");
        // Locked slots were not overwritten.
        assert_eq!(
            std::fs::read(locked_primary.join("word").join("addin").join("ZoteroNextWord.dll")).unwrap(),
            b"old-locked"
        );

        // Prune older unlocked slots while preserving the active slot and unrelated folders.
        native_impl::prune_old_word_stage_slots(&stage_root, &staged.slot_name);
        assert!(staged.slot_dir.is_dir());
        assert!(unrelated.is_dir());
        assert!(!old_slot.exists());
        assert!(!leftover_tmp.exists());

        // Real unremovable/read-only file check: mark v0.6.0 DLL read-only so real lock detector sees it.
        let ro_dll = stage_root.join("v0.6.0").join("word").join("addin").join("ZoteroNextWord.dll");
        std::fs::create_dir_all(ro_dll.parent().unwrap()).unwrap();
        std::fs::write(&ro_dll, b"readonly").unwrap();
        let mut perms = std::fs::metadata(&ro_dll).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_dll, perms).unwrap();
        assert!(native_impl::is_word_slot_locked(&stage_root.join("v0.6.0")));
        let ro_staged = native_impl::stage_word_addin_with(
            &repo,
            &dll,
            &stage_root,
            1_700_000_200,
            native_impl::is_word_slot_locked,
        )
        .expect("stage around readonly dll");
        assert_eq!(ro_staged.slot_name, "v0.6.0-1700000200");

        // Restore writable bit before cleanup so remove_word_stage_root deletes everything cleanly.
        let mut perms = std::fs::metadata(&ro_dll).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(0o644);
        }
        #[cfg(not(unix))]
        {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
        }
        let _ = std::fs::set_permissions(&ro_dll, perms);

        assert!(native_impl::latest_staged_word_dir(&stage_root).is_some());
        native_impl::remove_word_stage_root(&stage_root);
        assert!(!ro_staged.slot_dir.exists());
        // Unrelated directory prevents stage_root itself from being wiped.
        assert!(unrelated.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }
}
