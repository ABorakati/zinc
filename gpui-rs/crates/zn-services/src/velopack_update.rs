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
//! - [`check_for_update`] caches the returned [`velopack::UpdateInfo`] so [`download_update`]
//!   and [`wait_exit_then_apply_updates`] reuse it without leaking Velopack types into UI crates.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};

use crate::updater::{
    UpdateCheckOutcome, UpdateError, UpdateManifest, current_platform, default_updates_dir,
};

/// Environment variable overriding the Velopack update source for this build:
/// either a local releases directory or an `http(s)://` feed URL.
pub const VELOPACK_SOURCE_ENV: &str = "ZN_VELOPACK_SOURCE";

/// Default GitHub Releases feed URL for Velopack desktop installs (Windows, macOS, Linux).
pub const DEFAULT_VELOPACK_SOURCE: &str =
    "https://github.com/ABorakati/zinc/releases/latest/download";

#[derive(Clone)]
struct StagedUpdate {
    source: String,
    info: velopack::UpdateInfo,
    total_bytes: u64,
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

fn open_manager(source: &str) -> Result<velopack::UpdateManager, UpdateError> {
    let result = if source.starts_with("http://") || source.starts_with("https://") {
        velopack::UpdateManager::new(velopack::sources::HttpSource::new(source), None, None)
    } else {
        velopack::UpdateManager::new(velopack::sources::FileSource::new(source), None, None)
    };
    result.map_err(|e| UpdateError::Installer(format!("Velopack updater unavailable: {e}")))
}

fn total_download_bytes(info: &velopack::UpdateInfo) -> u64 {
    let delta_sum: u64 = info
        .DeltasToTarget
        .iter()
        .map(|d| u64::try_from(d.Size).unwrap_or(0))
        .sum();
    if delta_sum > 0 {
        delta_sum
    } else {
        u64::try_from(info.TargetFullRelease.Size).unwrap_or(0)
    }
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

/// Check the configured Velopack source for a newer release and stage its [`velopack::UpdateInfo`].
pub fn check_for_update() -> UpdateCheckOutcome {
    let Some(source) = configured_source() else {
        return UpdateCheckOutcome::NoFeedConfigured;
    };
    let um = match open_manager(&source) {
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
            let info = *updates;
            let total_bytes = total_download_bytes(&info);
            let manifest = UpdateManifest {
                version: info.TargetFullRelease.Version.to_string(),
                released_at: String::new(),
                notes: info.TargetFullRelease.NotesMarkdown.clone(),
                url: source.clone(),
                sha256: String::new(),
                size: total_bytes,
                min_version: None,
                platform: current_platform().map(str::to_owned),
                signature: String::new(),
            };
            if let Ok(mut slot) = STAGED_UPDATE.lock() {
                *slot = Some(StagedUpdate {
                    source,
                    info,
                    total_bytes,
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
    let staged = STAGED_UPDATE
        .lock()
        .map_err(|_| UpdateError::Installer("Velopack update state lock poisoned".to_owned()))?
        .clone()
        .ok_or_else(|| {
            UpdateError::Installer(
                "No Velopack update is staged. Check for updates again first.".to_owned(),
            )
        })?;

    let um = open_manager(&staged.source)?;
    let total = staged.total_bytes;
    let file_name = staged.info.TargetFullRelease.FileName.clone();
    on_progress(0, total);

    let (tx, rx) = mpsc::channel::<i16>();
    let download_res: Result<(), String> = std::thread::scope(|scope| {
        let handle = scope.spawn(move || {
            um.download_updates(&staged.info, Some(tx))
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

    let dir = velopack_packages_dir().unwrap_or_else(default_updates_dir);
    Ok(if file_name.is_empty() {
        dir
    } else {
        dir.join(file_name)
    })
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

    let install_root = install_root();
    let silent = apply_silently(install_root.as_deref());
    if !silent {
        log::info!(
            "zn-services: {install_root:?} cannot be replaced by this user; the updater will \
             ask for an administrator password"
        );
    }

    let um = open_manager(&staged.source)?;
    um.wait_exit_then_apply_updates(
        &staged.info,
        silent, /* no native progress window, unless a password is needed */
        true,   /* restart: relaunch Zinc after swap */
        Vec::<String>::new(),
    )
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
}
