//! Cross-platform Velopack desktop auto-updater backend (Windows, macOS, Linux).
//!
//! Bridges Velopack's [`velopack::UpdateManager`] into Zinc's existing Settings > Updates
//! flow (`UpdateCheckOutcome`, `UpdateManifest`, `(received, total)` progress callback,
//! and Restart to Update):
//! - Source resolves in order from runtime [`VELOPACK_SOURCE_ENV`] (`ZN_VELOPACK_SOURCE`),
//!   compile-time `ZN_VELOPACK_SOURCE`, or [`DEFAULT_VELOPACK_SOURCE`] when installed:
//!   an `http(s)://` URL uses [`velopack::sources::HttpSource`]; any other non-empty value
//!   is treated as a local releases folder via [`velopack::sources::FileSource`].
//! - [`active_for_current_install`] returns `true` only for Velopack-managed installs (or
//!   when `ZN_VELOPACK_SOURCE` is explicitly set), so portable ZIPs, legacy NSIS, `.deb`,
//!   and development/test binaries fall back cleanly to Zinc's signed feed updater.
//! - On the Beta channel the default source is the newest GitHub release, pre-releases
//!   included, that carries a signed package list.
//! - [`check_for_update`] caches the returned [`velopack::UpdateInfo`] so [`download_update`]
//!   and [`wait_exit_then_apply_updates`] reuse it without leaking Velopack types into UI crates.
//! - The release feed is not signed, so an update is only offered when the release also carries
//!   [`SIGNED_PACKAGES_FILE`], signed with the release key, and that list names the package with
//!   the same version, size and SHA-256. The downloaded file is hashed against it again before
//!   the updater runs.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};

use crate::updater::{
    Ed25519Verifier, NO_UPDATE_KEY_MESSAGE, SignatureVerifier, UpdateCheckOutcome,
    UpdateError, UpdateManifest, compare_versions, configured_public_key, current_platform,
    decode_ed25519_key_and_sig, default_updates_dir, fetch_text, fetch_text_up_to, parse_version,
};
use zn_base::util::sha256::Sha256;

/// Environment variable overriding the Velopack update source for this build:
/// either a local releases directory or an `http(s)://` feed URL.
pub const VELOPACK_SOURCE_ENV: &str = "ZN_VELOPACK_SOURCE";

/// Default GitHub Releases feed URL for Velopack desktop installs (Windows, macOS, Linux).
pub const DEFAULT_VELOPACK_SOURCE: &str =
    "https://github.com/ABorakati/zinc/releases/latest/download";

/// GitHub's list of releases, pre-releases included, for the Beta channel.
const GITHUB_RELEASES_API: &str = "https://api.github.com/repos/ABorakati/zinc/releases?per_page=10";

/// The folder of a release's files is this plus its tag.
const GITHUB_DOWNLOADS: &str = "https://github.com/ABorakati/zinc/releases/download";

const MAX_RELEASE_LIST_BYTES: u64 = 8 * 1024 * 1024;

/// The release's list of update packages and their hashes, next to `releases.<channel>.json`:
/// `{"packages":[{"file":"…-full.nupkg","version":"0.8.1","size":1,"sha256":"…"}]}`.
pub const SIGNED_PACKAGES_FILE: &str = "zinc-packages.json";

/// The base64 Ed25519 signature of the bytes of [`SIGNED_PACKAGES_FILE`].
pub const SIGNED_PACKAGES_SIGNATURE_FILE: &str = "zinc-packages.json.sig";

#[derive(Debug, Clone, serde::Deserialize)]
struct SignedPackages {
    packages: Vec<SignedPackage>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct SignedPackage {
    file: String,
    version: String,
    size: u64,
    sha256: String,
}

#[derive(Clone)]
struct StagedUpdate {
    source: String,
    info: velopack::UpdateInfo,
    total_bytes: u64,
    /// The signed list's entry for the package.
    package: SignedPackage,
}

static STAGED_UPDATE: Mutex<Option<StagedUpdate>> = Mutex::new(None);

/// Returns `true` when the running executable is managed by a Velopack install
/// (Windows `current/` + `Update.exe`, macOS `.app` with `UpdateMac`, or Linux AppImage
/// with `UpdateNix`).
pub fn is_velopack_managed() -> bool {
    velopack::locator::auto_locate_app_manifest(velopack::locator::LocationContext::FromCurrentExe)
        .is_ok()
}

/// Returns `true` when Settings > Updates should route through Velopack for this process:
/// either the current installation is Velopack-managed, or [`VELOPACK_SOURCE_ENV`] is set
/// to a non-empty override (for local testing/trials).
pub fn active_for_current_install() -> bool {
    is_velopack_managed()
        || std::env::var(VELOPACK_SOURCE_ENV)
            .ok()
            .is_some_and(|s| !s.trim().is_empty())
}

/// Installed version string from the Velopack app manifest (`sq.version`), if this binary
/// is running inside a Velopack-managed install.
pub fn installed_velopack_version() -> Option<String> {
    velopack::locator::auto_locate_app_manifest(velopack::locator::LocationContext::FromCurrentExe)
        .ok()
        .map(|locator| locator.get_manifest_version_full_string())
        .filter(|v| !v.trim().is_empty())
}

fn resolve_source(
    env_source: Option<&str>,
    baked_source: Option<&str>,
    velopack_managed: bool,
    has_installed_version: bool,
) -> Option<String> {
    if let Some(src) = env_source.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(src.to_owned());
    }
    if let Some(src) = baked_source.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(src.to_owned());
    }
    if velopack_managed || has_installed_version {
        return Some(DEFAULT_VELOPACK_SOURCE.to_owned());
    }
    None
}

/// Configured Velopack update source:
/// 1. Runtime [`VELOPACK_SOURCE_ENV`] (`ZN_VELOPACK_SOURCE`), if non-empty.
/// 2. Compile-time `ZN_VELOPACK_SOURCE`, if non-empty.
/// 3. [`DEFAULT_VELOPACK_SOURCE`] when running as a Velopack-managed or packaged install.
/// 4. `None` for unpackaged development builds (which never auto-update).
pub fn configured_source() -> Option<String> {
    let env_source = std::env::var(VELOPACK_SOURCE_ENV).ok();
    resolve_source(
        env_source.as_deref(),
        option_env!("ZN_VELOPACK_SOURCE"),
        is_velopack_managed(),
        crate::updater::installed_version().is_some(),
    )
}

fn open_manager_with_locator(
    source: &str,
    locator: Option<velopack::locator::VelopackLocatorConfig>,
) -> Result<velopack::UpdateManager, UpdateError> {
    let result = if source.starts_with("http://") || source.starts_with("https://") {
        velopack::UpdateManager::new(velopack::sources::HttpSource::new(source), None, locator)
    } else {
        velopack::UpdateManager::new(velopack::sources::FileSource::new(source), None, locator)
    };
    result.map_err(|e| UpdateError::Installer(format!("Velopack updater unavailable: {e}")))
}

/// Velopack's local `packages/` directory from the installed locator (cross-platform),
/// falling back to a sibling `packages/` directory next to `current/<exe>`.
fn velopack_packages_dir() -> Option<PathBuf> {
    if let Ok(locator) = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    ) {
        let dir = locator.get_packages_dir();
        if dir.is_dir() {
            return Some(dir);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let root = exe.parent()?.parent()?;
    let packages = root.join("packages");
    packages.is_dir().then_some(packages)
}

/// Reads a file of the release at `source`, a feed URL or a local releases folder.
fn read_release_file(source: &str, name: &str) -> Result<String, UpdateError> {
    if source.starts_with("http://") || source.starts_with("https://") {
        // The signature below is what protects the content.
        fetch_text(&format!("{}/{name}", source.trim_end_matches('/')))
    } else {
        std::fs::read_to_string(Path::new(source).join(name))
            .map_err(|e| UpdateError::Io(e.to_string()))
    }
}

/// The signed list's entry for `asset`, after checking the list's signature with `public_key`.
fn signed_package(
    source: &str,
    public_key: Option<&str>,
    asset: &velopack::VelopackAsset,
) -> Result<SignedPackage, UpdateError> {
    let public_key = public_key
        .ok_or_else(|| UpdateError::Disabled(NO_UPDATE_KEY_MESSAGE.to_owned()))?;
    let unsigned = |e: UpdateError| match e {
        UpdateError::Network(_) => e,
        other => UpdateError::BadSignature(format!("the release has no signed package list: {other}")),
    };
    let list = read_release_file(source, SIGNED_PACKAGES_FILE).map_err(unsigned)?;
    let signature = read_release_file(source, SIGNED_PACKAGES_SIGNATURE_FILE).map_err(unsigned)?;
    let (key, signature) = decode_ed25519_key_and_sig(public_key, &signature)?;
    Ed25519Verifier.verify(&key, list.as_bytes(), &signature)?;
    let list: SignedPackages = serde_json::from_str(&list)
        .map_err(|e| UpdateError::Malformed(format!("invalid package list: {e}")))?;
    list.packages
        .into_iter()
        .find(|p| {
            p.file == asset.FileName
                && p.version == asset.Version
                && p.size == asset.Size
                && p.sha256.eq_ignore_ascii_case(&asset.SHA256)
        })
        .ok_or_else(|| {
            UpdateError::BadSignature(format!(
                "{} is not in the signed package list",
                asset.FileName
            ))
        })
}

/// Hashes the downloaded package against its signed entry. A file that does not match is deleted,
/// so the next attempt downloads it again.
fn verify_package(file: &Path, package: &SignedPackage) -> Result<(), UpdateError> {
    let io = |e: std::io::Error| UpdateError::Io(format!("{}: {e}", file.display()));
    let mut reader = std::fs::File::open(file).map_err(io)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).map_err(io)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    drop(reader);
    let actual = hasher.finalize_hex();
    if actual.eq_ignore_ascii_case(&package.sha256) {
        return Ok(());
    }
    std::fs::remove_file(file).map_err(io)?;
    Err(UpdateError::HashMismatch {
        expected: package.sha256.clone(),
        actual,
    })
}

/// Where Velopack puts the package of `info` inside `packages_dir`.
fn package_path(packages_dir: &Path, info: &velopack::UpdateInfo) -> PathBuf {
    let name = info.TargetFullRelease.FileName.as_str();
    packages_dir.join(name.rsplit(['/', '\\']).next().unwrap_or(name))
}

#[derive(serde::Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(serde::Deserialize)]
struct GithubAsset {
    name: String,
}

/// The download folder of the highest version in GitHub's release list, pre-release or not,
/// whose signed package list is already attached.
fn newest_release_source(releases_json: &str) -> Result<Option<String>, UpdateError> {
    let releases: Vec<GithubRelease> = serde_json::from_str(releases_json)
        .map_err(|e| UpdateError::Malformed(format!("invalid release list: {e}")))?;
    Ok(releases
        .iter()
        .filter(|r| {
            !r.draft
                && r.assets
                    .iter()
                    .any(|a| a.name == SIGNED_PACKAGES_SIGNATURE_FILE)
        })
        .filter_map(|r| {
            let version = r.tag_name.strip_prefix('v').unwrap_or(&r.tag_name);
            parse_version(version).map(|_| (version, r.tag_name.as_str()))
        })
        .max_by(|a, b| compare_versions(a.0, b.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(_, tag)| format!("{GITHUB_DOWNLOADS}/{tag}")))
}

/// Check the configured Velopack source for a newer release and stage its
/// [`velopack::UpdateInfo`]. `channel` is the Settings choice, `"stable"` or `"beta"`; a
/// source set by the environment or the build is used as it is on both.
pub fn check_for_update(channel: &str) -> UpdateCheckOutcome {
    let Some(mut source) = configured_source() else {
        return UpdateCheckOutcome::NoFeedConfigured;
    };
    if channel.eq_ignore_ascii_case("beta") && source == DEFAULT_VELOPACK_SOURCE {
        match fetch_text_up_to(GITHUB_RELEASES_API, MAX_RELEASE_LIST_BYTES)
            .and_then(|list| newest_release_source(&list))
        {
            Ok(Some(newest)) => source = newest,
            // no release carries a signed list: checking the latest one says so
            Ok(None) => {}
            Err(err) => return UpdateCheckOutcome::Error(err.to_string()),
        }
    }
    check_for_update_from(&source, None, configured_public_key())
}

/// Check an explicit Velopack source (URL or local releases directory) using an optional explicit
/// [`velopack::locator::VelopackLocatorConfig`], staging any available [`velopack::UpdateInfo`]
/// for [`download_update_with_locator`] and [`wait_exit_then_apply_with_options`].
///
/// Used by [`check_for_update`] (with `locator = None`) and by cross-platform update tests.
/// `public_key` is the base64 Ed25519 key the signed package list is checked with.
pub fn check_for_update_from(
    source: &str,
    locator: Option<velopack::locator::VelopackLocatorConfig>,
    public_key: Option<&str>,
) -> UpdateCheckOutcome {
    let um = match open_manager_with_locator(source, locator) {
        Ok(um) => um,
        Err(err) => return UpdateCheckOutcome::Error(err.to_string()),
    };

    match um.check_for_updates() {
        Ok(velopack::UpdateCheck::RemoteIsEmpty | velopack::UpdateCheck::NoUpdateAvailable) => {
            if let Ok(mut slot) = STAGED_UPDATE.lock() {
                *slot = None;
            }
            UpdateCheckOutcome::UpToDate
        }
        Ok(velopack::UpdateCheck::UpdateAvailable(updates)) => {
            let mut info = *updates;
            // Full packages only: a package rebuilt from deltas is not byte for byte the signed
            // one, and Velopack does not hash it.
            info.BaseRelease = None;
            info.DeltasToTarget.clear();
            let package = match signed_package(source, public_key, &info.TargetFullRelease) {
                Ok(package) => package,
                Err(err) => {
                    if let Ok(mut slot) = STAGED_UPDATE.lock() {
                        *slot = None;
                    }
                    return UpdateCheckOutcome::Error(err.to_string());
                }
            };
            let total_bytes = info.TargetFullRelease.Size;
            let manifest = UpdateManifest {
                version: info.TargetFullRelease.Version.to_string(),
                released_at: String::new(),
                notes: info.TargetFullRelease.NotesMarkdown.clone(),
                url: source.to_owned(),
                sha256: package.sha256.clone(),
                size: total_bytes,
                min_version: None,
                platform: current_platform().map(str::to_owned),
                signature: String::new(),
            };
            if let Ok(mut slot) = STAGED_UPDATE.lock() {
                *slot = Some(StagedUpdate {
                    source: source.to_owned(),
                    info,
                    total_bytes,
                    package,
                });
            }
            UpdateCheckOutcome::UpdateAvailable(manifest)
        }
        Err(err) => UpdateCheckOutcome::Error(err.to_string()),
    }
}

/// Download the staged Velopack update (delta or full) and forward progress to `on_progress`
/// as `(received_bytes, total_bytes)` for the Settings > Updates progress bar.
pub fn download_update(on_progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, UpdateError> {
    download_update_with_locator(None, on_progress)
}

/// Download the staged Velopack update using an optional explicit
/// [`velopack::locator::VelopackLocatorConfig`] and forward progress to `on_progress` as
/// `(received_bytes, total_bytes)`.
///
/// Velopack's `UpdateManager::download_updates` checks whether `packages/<file>` already exists
/// and skips re-downloading it (so retrying after closing Microsoft Word performs zero redundant
/// network requests). Every newly downloaded `.partial` file is verified against its feed size
/// and SHA-256 (or SHA-1 fallback) before being renamed into `packages/`.
pub fn download_update_with_locator(
    locator: Option<velopack::locator::VelopackLocatorConfig>,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, UpdateError> {
    let staged = STAGED_UPDATE
        .lock()
        .map_err(|_| UpdateError::Installer("Velopack update state lock poisoned".to_owned()))?
        .clone()
        .ok_or_else(|| {
            UpdateError::Installer(
                "No Velopack update is staged. Check for updates again first.".to_owned(),
            )
        })?;

    let explicit_packages_dir = locator.as_ref().map(|cfg| cfg.PackagesDir.clone());
    let um = open_manager_with_locator(&staged.source, locator)?;
    let total = staged.total_bytes;
    on_progress(0, total);

    let (tx, rx) = mpsc::channel::<i16>();
    let download_res: Result<(), String> = std::thread::scope(|scope| {
        let info = &staged.info;
        let handle = scope.spawn(move || {
            um.download_updates(info, Some(tx))
                .map_err(|e| e.to_string())
        });
        for pct in rx {
            let clamped = pct.clamp(0, 100) as u64;
            let received = total.saturating_mul(clamped) / 100;
            on_progress(received, total);
        }
        handle
            .join()
            .unwrap_or_else(|_| Err("Velopack download thread panicked".to_owned()))
    });

    download_res.map_err(|e| UpdateError::Installer(format!("Velopack download failed: {e}")))?;
    on_progress(total, total);

    let dir = explicit_packages_dir
        .or_else(velopack_packages_dir)
        .unwrap_or_else(default_updates_dir);
    let file = package_path(&dir, &staged.info);
    verify_package(&file, &staged.package)?;
    Ok(file)
}

/// The `Zinc.app` this process runs from. Only macOS needs it, and Velopack's
/// `get_root_dir()` does not exist on Linux.
#[cfg(target_os = "macos")]
fn install_root() -> Option<PathBuf> {
    velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .ok()
    .map(|locator| locator.get_root_dir())
}

#[cfg(not(target_os = "macos"))]
fn install_root() -> Option<PathBuf> {
    None
}

/// The `current/` application directory managed by Velopack on Windows.
#[cfg(target_os = "windows")]
fn current_app_dir() -> Option<PathBuf> {
    velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .ok()
    .map(|locator| locator.get_current_bin_dir())
}

/// Message shown when Microsoft Word is running with Zinc's Word add-in loaded from `current/`.
const WORD_LOCKING_UPDATE_MSG: &str = "Close Microsoft Word and click Restart to Update again. \
Word is currently using Zinc's Word add-in files, which blocks the update.";

#[cfg(target_os = "windows")]
const WORD_ADDIN_PROGID_CLSID_KEY: &str = r"HKCU\Software\Classes\ZoteroNext.WordAddIn\CLSID";

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns `true` when `tasklist.exe /FI "IMAGENAME eq WINWORD.EXE" /NH /FO CSV` output lists
/// at least one running `WINWORD.EXE` process.
#[cfg(any(target_os = "windows", test))]
fn csv_lists_winword(output: &str) -> bool {
    output.lines().any(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix('"')
            .and_then(|rest| rest.split('"').next())
            .is_some_and(|image| image.eq_ignore_ascii_case("WINWORD.EXE"))
    })
}

/// Extract a registry string value from `reg.exe query` output.
/// When `value_name` is `None`, matches the key's default (`/ve`) `REG_SZ` line on any locale.
#[cfg(any(target_os = "windows", test))]
fn parse_reg_value(output: &str, value_name: Option<&str>) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("HKEY_") {
            continue;
        }
        let rest = if let Some(expected) = value_name {
            let Some(prefix) = trimmed.get(..expected.len()) else {
                continue;
            };
            if !prefix.eq_ignore_ascii_case(expected) {
                continue;
            }
            let after = &trimmed[expected.len()..];
            if !after.starts_with(char::is_whitespace) {
                continue;
            }
            after.trim_start()
        } else {
            let Some((_, after_type)) = trimmed.split_once("REG_SZ") else {
                continue;
            };
            let val = after_type.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
            continue;
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let Some(reg_type) = parts.next() else {
            continue;
        };
        if !reg_type.starts_with("REG_") {
            continue;
        }
        if let Some(val) = parts.next().map(str::trim).filter(|v| !v.is_empty()) {
            return Some(val.to_owned());
        }
    }
    None
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Convert a CLR COM `CodeBase` value (e.g. `file:///C:/Users/.../ZoteroNextWord.dll`) into a
/// normalized Windows filesystem path string.
fn parse_file_uri_windows_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let without_scheme = if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:///"))
    {
        &trimmed[8..]
    } else if trimmed
        .get(..17)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://localhost/"))
    {
        &trimmed[17..]
    } else if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        &trimmed[7..]
    } else {
        trimmed
    };
    percent_decode_utf8(without_scheme).replace('/', "\\")
}

/// Case-insensitive Windows directory containment check with separator boundary handling.
fn windows_path_is_under_dir(path: &str, dir: &Path) -> bool {
    let normalize = |s: &str| {
        let s = s.trim().replace('/', "\\");
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        s.trim_end_matches('\\').to_ascii_lowercase()
    };
    let path_norm = normalize(path);
    let dir_norm = normalize(&dir.to_string_lossy());
    if dir_norm.is_empty() || path_norm.is_empty() {
        return false;
    }
    if path_norm == dir_norm {
        return true;
    }
    path_norm
        .strip_prefix(&dir_norm)
        .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(target_os = "windows")]
fn run_silent_stdout(program: &str, args: &[&str]) -> Option<String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let output = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Pure cross-platform check for whether a running Microsoft Word process has loaded Zinc's
/// Word COM add-in DLL from inside `current_dir` (which causes Windows to deny renaming
/// `current\` during a silent Velopack update).
///
/// Called by `check_windows_apply_blockers` on Windows and exposed directly so cross-platform
/// integration tests can verify both the blocking (`current\`) and non-blocking (external
/// add-in directory) paths.
pub fn check_external_addin_lock_in_dir(
    current_dir: &Path,
    winword_running: bool,
    registered_codebase_uri: Option<&str>,
) -> Result<(), UpdateError> {
    if !winword_running {
        return Ok(());
    }
    let Some(codebase) = registered_codebase_uri else {
        return Ok(());
    };
    let dll_path = parse_file_uri_windows_path(codebase);
    if windows_path_is_under_dir(&dll_path, current_dir) {
        log::warn!(
            "zn-services: blocking silent Velopack apply because WINWORD.EXE is running while \
             Word add-in CodeBase points inside {}: {}",
            current_dir.display(),
            dll_path
        );
        return Err(UpdateError::Installer(WORD_LOCKING_UPDATE_MSG.to_owned()));
    }
    Ok(())
}

/// On Windows, Velopack's `Update.exe` only terminates processes whose executable path sits
/// inside the install directory. `WINWORD.EXE` lives under `Program Files`, so when it has
/// loaded Zinc's Word COM add-in DLLs from `current\word\addin\`, Windows denies renaming
/// `current\` (OS error 5) and silent updates fail back to the old version. Detect that before
/// quitting Zinc so the user gets an actionable message instead of a silent rollback.
#[cfg(target_os = "windows")]
fn check_windows_apply_blockers(current_dir: &Path) -> Result<(), UpdateError> {
    let Some(tasklist) = run_silent_stdout(
        "tasklist.exe",
        &["/FI", "IMAGENAME eq WINWORD.EXE", "/NH", "/FO", "CSV"],
    ) else {
        return Ok(());
    };
    let winword_running = csv_lists_winword(&tasklist);
    if !winword_running {
        return Ok(());
    }
    let Some(clsid_out) = run_silent_stdout("reg.exe", &["query", WORD_ADDIN_PROGID_CLSID_KEY, "/ve"])
    else {
        return Ok(());
    };
    let Some(clsid) = parse_reg_value(&clsid_out, None) else {
        return Ok(());
    };
    let inproc_key = format!(r"HKCU\Software\Classes\CLSID\{clsid}\InprocServer32");
    let Some(codebase_out) = run_silent_stdout("reg.exe", &["query", &inproc_key, "/v", "CodeBase"])
    else {
        return Ok(());
    };
    let Some(codebase) = parse_reg_value(&codebase_out, Some("CodeBase")) else {
        return Ok(());
    };
    check_external_addin_lock_in_dir(current_dir, winword_running, Some(&codebase))
}

/// Whether Velopack's updater may run silently, with no window of its own.
///
/// Silent mode also forbids the updater from asking for an administrator password. On macOS
/// the `.pkg` installer puts `Zinc.app` in `/Applications` owned by the system, so the updater
/// cannot replace it as the signed-in user: a silent update fails after Zinc has quit, and the
/// old version starts again without a word. When this copy cannot be replaced without that
/// password, the updater runs normally instead, so macOS asks for it. The new copy then belongs
/// to the user, so later updates are silent again. Elsewhere, and when the install location is
/// unknown, updates stay silent.
fn apply_silently(install_root: Option<&Path>) -> bool {
    #[cfg(target_os = "macos")]
    {
        install_root.is_none_or(can_replace_bundle)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = install_root;
        true
    }
}

/// `UpdateMac` swaps the whole `Zinc.app` folder for the new one. Moving a folder needs write
/// access to the folder itself (its `..` entry changes) and to the folder it sits in.
#[cfg(target_os = "macos")]
fn can_replace_bundle(bundle: &Path) -> bool {
    bundle.parent().is_some_and(is_writable) && is_writable(bundle)
}

/// Whether the signed-in user may write to `path` (owner, group and access lists included).
#[cfg(target_os = "macos")]
fn is_writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a NUL-terminated string that outlives the call, and `access` only
    // reads it.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

/// Spawn Velopack's platform updater (`Update.exe` on Windows, `UpdateMac` on macOS,
/// `UpdateNix` on Linux) so it waits for Zinc to exit cleanly, swaps the installed app
/// with zero progress dialog or installer window, and relaunches Zinc.
///
/// Uses [`velopack::UpdateManager::wait_exit_then_apply_updates`] with `silent = true` rather
/// than `apply_updates_and_restart` (which hardcodes `silent = false`, showing a native
/// progress dialog on Windows, and calls `process::exit(0)` without letting GPUI run quit
/// hooks). On Windows, requires a per-user install (`%LOCALAPPDATA%\Zinc`, never `Program Files`,
/// where UAC elevation would break silence); `Update.exe` automatically stops any other
/// processes running from the install root (including `--mcp-stdio` servers). The one
/// exception is a macOS `Zinc.app` the user cannot replace ([`apply_silently`]): there the
/// updater asks for an administrator password rather than failing unseen.
///
/// The caller must trigger a clean GPUI quit (`cx.quit()`, which flushes pending note edits
/// and window state) immediately upon `Ok(())`.
pub fn wait_exit_then_apply_updates() -> Result<(), UpdateError> {
    wait_exit_then_apply_with_options(None, None, true, &[])
}

/// Spawn Velopack's platform updater with explicit locator and wait-mode options.
///
/// - `locator = None` auto-locates the running executable (production behavior).
/// - `wait_pid = None` waits for the current process (`ApplyWaitMode::WaitCurrentProcess`).
/// - `wait_pid = Some(0)` does not wait (`ApplyWaitMode::NoWait`).
/// - `wait_pid = Some(pid)` waits for the specified PID (`ApplyWaitMode::WaitPid(pid)`), allowing
///   integration tests to verify real updater process-waiting without terminating the test runner.
pub fn wait_exit_then_apply_with_options(
    locator: Option<velopack::locator::VelopackLocatorConfig>,
    wait_pid: Option<u32>,
    restart: bool,
    restart_args: &[String],
) -> Result<(), UpdateError> {
    let staged = STAGED_UPDATE
        .lock()
        .map_err(|_| UpdateError::Installer("Velopack update state lock poisoned".to_owned()))?
        .clone()
        .ok_or_else(|| {
            UpdateError::Installer(
                "No Velopack update is ready to install. Download the update again first."
                    .to_owned(),
            )
        })?;

    let packages_dir = locator
        .as_ref()
        .map(|cfg| cfg.PackagesDir.clone())
        .or_else(velopack_packages_dir)
        .ok_or_else(|| {
            UpdateError::Installer(
                "The downloaded update is gone. Download the update again.".to_owned(),
            )
        })?;
    verify_package(&package_path(&packages_dir, &staged.info), &staged.package)?;

    #[cfg(target_os = "windows")]
    if let Some(current_dir) = locator
        .as_ref()
        .map(|cfg| cfg.CurrentBinaryDir.clone())
        .or_else(current_app_dir)
    {
        check_windows_apply_blockers(&current_dir)?;
    }

    let install_root = {
        #[cfg(target_os = "macos")]
        {
            locator
                .as_ref()
                .map(|cfg| cfg.RootAppDir.clone())
                .or_else(install_root)
        }
        #[cfg(not(target_os = "macos"))]
        {
            install_root()
        }
    };
    let silent = apply_silently(install_root.as_deref());
    if !silent {
        log::info!(
            "zn-services: {install_root:?} cannot be replaced by this user; the updater will \
             ask for an administrator password"
        );
    }

    let wait_mode = match wait_pid {
        None => velopack::ApplyWaitMode::WaitCurrentProcess,
        Some(0) => velopack::ApplyWaitMode::NoWait,
        Some(pid) => velopack::ApplyWaitMode::WaitPid(pid),
    };

    let um = open_manager_with_locator(&staged.source, locator)?;
    um.unsafe_apply_updates(&staged.info, silent, wait_mode, restart, restart_args)
        .map_err(|e| UpdateError::Installer(format!("Velopack apply failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_source_points_to_zinc_github_releases() {
        assert_eq!(
            DEFAULT_VELOPACK_SOURCE,
            "https://github.com/ABorakati/zinc/releases/latest/download"
        );
    }

    #[test]
    fn beta_takes_the_highest_signed_release_and_skips_the_rest() {
        let release = |tag: &str, draft: bool, signed: bool| {
            let name = if signed { "zinc-packages.json.sig" } else { "releases.win.json" };
            format!(r#"{{"tag_name":"{tag}","draft":{draft},"assets":[{{"name":"{name}"}}]}}"#)
        };
        let list = [
            release("v0.8.0", false, true),
            release("v0.9.0-beta.10", false, true),
            release("v0.9.0-beta.2", false, true),
            release("v0.9.0-beta.11", false, false),
            release("v1.0.0", true, true),
            release("nightly", false, true),
        ]
        .join(",");
        assert_eq!(
            newest_release_source(&format!("[{list}]")).expect("list"),
            Some("https://github.com/ABorakati/zinc/releases/download/v0.9.0-beta.10".to_owned())
        );
        // the finished release outranks its betas
        let final_release = release("v0.9.0", false, true);
        assert_eq!(
            newest_release_source(&format!("[{list},{final_release}]")).expect("list"),
            Some("https://github.com/ABorakati/zinc/releases/download/v0.9.0".to_owned())
        );
        assert_eq!(newest_release_source("[]").expect("list"), None);
        assert!(newest_release_source("{}").is_err());
    }

    #[test]
    fn test_binary_is_not_velopack_managed() {
        assert!(!is_velopack_managed());
        assert_eq!(installed_velopack_version(), None);
    }

    #[test]
    fn resolve_source_follows_env_baked_installed_precedence() {
        assert_eq!(
            resolve_source(
                Some("  https://example.test/releases  "),
                Some("https://baked.test/releases"),
                true,
                true,
            ),
            Some("https://example.test/releases".to_owned())
        );
        assert_eq!(
            resolve_source(
                Some("   "),
                Some("  https://baked.test/releases  "),
                true,
                true,
            ),
            Some("https://baked.test/releases".to_owned())
        );
        assert_eq!(
            resolve_source(None, Some("   "), true, false),
            Some(DEFAULT_VELOPACK_SOURCE.to_owned())
        );
        assert_eq!(
            resolve_source(None, None, false, true),
            Some(DEFAULT_VELOPACK_SOURCE.to_owned())
        );
        assert_eq!(resolve_source(None, None, false, false), None);
    }

    #[test]
    fn unknown_install_location_keeps_updates_silent() {
        assert!(apply_silently(None));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn windows_and_linux_updates_stay_silent() {
        assert!(apply_silently(Some(Path::new("/nonexistent/Zinc"))));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_bundle_the_user_cannot_replace_asks_for_a_password() {
        use std::fs::{self, Permissions};
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("zn-velopack-silent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bundle = dir.join("Zinc.app");
        fs::create_dir_all(&bundle).expect("temp bundle");
        let user_owned = apply_silently(Some(&bundle));

        // As the `.pkg` installer leaves it: the user cannot write to `Zinc.app`.
        fs::set_permissions(&bundle, Permissions::from_mode(0o555)).expect("lock bundle");
        // Root ignores permission bits, so the locked cases mean nothing there.
        if fs::File::create(bundle.join(".probe")).is_ok() {
            fs::set_permissions(&bundle, Permissions::from_mode(0o755)).expect("unlock bundle");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let locked_bundle = apply_silently(Some(&bundle));
        fs::set_permissions(&bundle, Permissions::from_mode(0o755)).expect("unlock bundle");

        // Nor to the folder `Zinc.app` sits in.
        fs::set_permissions(&dir, Permissions::from_mode(0o555)).expect("lock folder");
        let locked_folder = apply_silently(Some(&bundle));
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).expect("unlock folder");
        let _ = fs::remove_dir_all(&dir);

        assert!(user_owned, "a bundle the user can replace updates silently");
        assert!(!locked_bundle, "a bundle the user cannot write asks for a password");
        assert!(!locked_folder, "a bundle in a folder the user cannot write asks for a password");
    }

    #[test]
    fn configured_source_is_none_for_unpackaged_test_binary_without_override() {
        let env_unset = std::env::var(VELOPACK_SOURCE_ENV)
            .ok()
            .is_none_or(|s| s.trim().is_empty());
        let baked_unset = option_env!("ZN_VELOPACK_SOURCE")
            .is_none_or(|s| s.trim().is_empty());
        if env_unset && baked_unset && crate::updater::installed_version().is_none() {
            assert_eq!(configured_source(), None);
            assert!(!active_for_current_install());
        }
    }

    #[test]
    fn csv_lists_winword_matches_running_process_only() {
        assert!(csv_lists_winword(
            "\"WINWORD.EXE\",\"41812\",\"Console\",\"1\",\"192,456 K\"\r\n"
        ));
        assert!(csv_lists_winword(
            "\"winword.exe\",\"1234\",\"Console\",\"1\",\"10,000 K\"\n"
        ));
        assert!(!csv_lists_winword(
            "INFO: No tasks are running which match the specified criteria.\r\n"
        ));
        assert!(!csv_lists_winword(
            "\"WINWORDPAD.EXE\",\"41812\",\"Console\",\"1\",\"10,000 K\"\r\n"
        ));
        assert!(!csv_lists_winword(""));
    }

    #[test]
    fn parse_reg_value_extracts_default_and_codebase() {
        let clsid_output = "\r\nHKEY_CURRENT_USER\\Software\\Classes\\ZoteroNext.WordAddIn\\CLSID\r\n    (Default)    REG_SZ    {D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}\r\n\r\n";
        assert_eq!(
            parse_reg_value(clsid_output, None),
            Some("{D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}".to_owned())
        );

        let localized_default = "HKEY_CURRENT_USER\\Software\\Classes\\ZoteroNext.WordAddIn\\CLSID\r\n    (Standard)    REG_SZ    {D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}\r\n";
        assert_eq!(
            parse_reg_value(localized_default, None),
            Some("{D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}".to_owned())
        );

        let codebase_output = "\r\nHKEY_CURRENT_USER\\Software\\Classes\\CLSID\\{D2A7E6B4-3C19-4F5E-9A08-71B6C4E2F853}\\InprocServer32\r\n    CodeBase    REG_SZ    file:///C:/Users/abora/AppData/Local/Zinc/current/word/addin/ZoteroNextWord.dll\r\n\r\n";
        assert_eq!(
            parse_reg_value(codebase_output, Some("CodeBase")),
            Some(
                "file:///C:/Users/abora/AppData/Local/Zinc/current/word/addin/ZoteroNextWord.dll"
                    .to_owned()
            )
        );
        assert_eq!(parse_reg_value(codebase_output, Some("Missing")), None);
    }

    #[test]
    fn word_addin_codebase_containment_handles_uris_spaces_and_sibling_dirs() {
        let current_dir = Path::new(r"C:\Users\Jane Doe\AppData\Local\Zinc\current");
        let inside = parse_file_uri_windows_path(
            "file:///C:/Users/Jane%20Doe/AppData/Local/Zinc/current/word/addin/ZoteroNextWord.dll",
        );
        assert_eq!(
            inside,
            r"C:\Users\Jane Doe\AppData\Local\Zinc\current\word\addin\ZoteroNextWord.dll"
        );
        assert!(windows_path_is_under_dir(&inside, current_dir));

        let prefix_trap = parse_file_uri_windows_path(
            "file:///C:/Users/Jane%20Doe/AppData/Local/Zinc/current2/word/addin/ZoteroNextWord.dll",
        );
        assert!(!windows_path_is_under_dir(&prefix_trap, current_dir));

        let outside = parse_file_uri_windows_path(
            "file:///C:/Users/Jane%20Doe/AppData/Local/Zinc/word-addin/ZoteroNextWord.dll",
        );
        assert!(!windows_path_is_under_dir(&outside, current_dir));

        assert!(!WORD_LOCKING_UPDATE_MSG.to_ascii_lowercase().contains("velopack"));
    }
}
