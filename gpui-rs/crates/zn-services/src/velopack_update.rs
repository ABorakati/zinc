//! Velopack desktop auto-updater backend (behind the `velopack` feature; off by default).
//!
//! Bridges Velopack's [`velopack::UpdateManager`] into Zinc's existing Settings > Updates
//! flow (`UpdateCheckOutcome`, `UpdateManifest`, `(received, total)` progress callback,
//! and Restart to Update):
//! - Source comes from [`VELOPACK_SOURCE_ENV`] (`ZN_VELOPACK_SOURCE`): an `http(s)://` URL
//!   uses [`velopack::sources::HttpSource`]; any other non-empty value is treated as a local
//!   releases folder via [`velopack::sources::FileSource`].
//! - [`check_for_update`] caches the returned [`velopack::UpdateInfo`] so [`download_update`]
//!   and [`wait_exit_then_apply_updates`] reuse it without leaking Velopack types into UI crates.

use std::path::PathBuf;
use std::sync::{Mutex, mpsc};

use crate::updater::{
    UpdateCheckOutcome, UpdateError, UpdateManifest, current_platform, default_updates_dir,
};

/// Environment variable naming the Velopack update source for this build:
/// either a local releases directory (for the trial) or an `http(s)://` feed URL.
pub const VELOPACK_SOURCE_ENV: &str = "ZN_VELOPACK_SOURCE";

#[derive(Clone)]
struct StagedUpdate {
    source: String,
    info: velopack::UpdateInfo,
    total_bytes: u64,
}

static STAGED_UPDATE: Mutex<Option<StagedUpdate>> = Mutex::new(None);

/// Configured Velopack update source from [`VELOPACK_SOURCE_ENV`], if non-empty.
pub fn configured_source() -> Option<String> {
    std::env::var(VELOPACK_SOURCE_ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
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

/// Velopack's sibling `packages/` directory next to `current/<exe>`, when present.
fn velopack_packages_dir() -> Option<PathBuf> {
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

/// Spawn Velopack's `Update.exe apply --silent --waitPid <pid>` so it waits for Zinc to exit
/// cleanly, swaps `current/` with zero progress dialog or installer window, and relaunches Zinc.
///
/// Uses [`velopack::UpdateManager::wait_exit_then_apply_updates`] with `silent = true` rather
/// than `apply_updates_and_restart` (which hardcodes `silent = false`, showing a Win32
/// TaskDialog progress window, and calls `process::exit(0)` without letting GPUI run quit
/// hooks). Requires a per-user install (`%LOCALAPPDATA%\Zinc`, never `Program Files`, where
/// UAC elevation would break silence). `Update.exe` automatically force-kills any other
/// processes running from the install root (including `--mcp-stdio` servers).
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

    let um = open_manager(&staged.source)?;
    um.wait_exit_then_apply_updates(
        &staged.info,
        true, /* silent: no TaskDialog progress window */
        true, /* restart: relaunch Zinc after swap */
        Vec::<String>::new(),
    )
    .map_err(|e| UpdateError::Installer(format!("Velopack apply failed: {e}")))
}
