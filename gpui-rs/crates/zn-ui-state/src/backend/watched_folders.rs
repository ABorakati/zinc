//! Watched Folders import + auto-match pipeline.
//!
//! Drains settled, header-validated, deduplicated file candidates from
//! [`zn_services::WatchedFolderService`], imports them into Zinc via the shared
//! `zn-connector` / `drop_files` pipeline, optionally extracts PDF identifiers and fetches
//! parent bibliographic metadata via [`super::pdf_metadata`] (Crossref / ISBN / arXiv +
//! OpenAlex fallback), applies configured post-import file actions (`KeepInPlace`,
//! `MoveToStorage`, `MoveToSubfolder`, `TrashOriginal`), triggers ZotMoov/storage renaming
//! rules when configured, emits unobtrusive toast notifications, and records a compact
//! recent-activity log for Settings > Files & Storage.

use std::collections::VecDeque;

use gpui::Context;
use serde::{Deserialize, Serialize};
use zn_services::{WatchedFolderConfig, WatchedFoldersSettings};

#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::{SqlBackend, SqlValue};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::additems::api::{AddFileEnv, AddFileRequest, add_file_with};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::attachments::get_attachment_with_base;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::NativeFs;
#[cfg(not(target_arch = "wasm32"))]
use zn_services::{
    DEFAULT_IMPORTED_SUBFOLDER, ProcessedStatus, WatchedFileAction, WatchedFolderCandidate,
};

use crate::types::ToastKind;

use super::AppState;
#[cfg(not(target_arch = "wasm32"))]
use super::{drop_files, fulltext_index, locate_stored_attachment_file, pdf_metadata};

/// Maximum number of recent watched-folder activity entries retained for Settings UI.
pub const WATCHED_ACTIVITY_LIMIT: usize = 20;

/// Outcome status of an automatic watched-folder import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatchedImportStatus {
    /// Imported as a standalone attachment (or EPUB / metadata lookup disabled or unmatched).
    Imported,
    /// Imported and matched to a bibliographic parent item via PDF identifier lookup.
    Matched,
    /// Import failed (file left untouched; retryable on next scan).
    Error,
}

/// One recent watched-folder import record displayed in Settings > Files & Storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedImportActivity {
    pub file_name: String,
    pub folder_path: String,
    pub title: String,
    pub item_key: Option<String>,
    pub status: WatchedImportStatus,
    pub note: Option<String>,
    pub timestamp_ms: u64,
}

/// Runtime state held inside [`AppState`] for watched-folder imports and activity.
#[derive(Debug, Default)]
pub(crate) struct WatchedFoldersRuntime {
    pub(crate) activity: Vec<WatchedImportActivity>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) queue: VecDeque<WatchedFolderCandidate>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) worker_busy: bool,
    #[cfg(target_arch = "wasm32")]
    _phantom: VecDeque<()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WatchedFoldersRuntime {
    pub(crate) fn is_importing(&self) -> bool {
        self.worker_busy || !self.queue.is_empty()
    }

    pub(crate) fn push_activity(&mut self, entry: WatchedImportActivity) {
        self.activity.insert(0, entry);
        if self.activity.len() > WATCHED_ACTIVITY_LIMIT {
            self.activity.truncate(WATCHED_ACTIVITY_LIMIT);
        }
    }
}

/// Shortens the user's home directory prefix to `~` for unobtrusive toast/UI labels.
pub fn abbreviate_folder_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let home = std::env::var("HOME")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .or_else(|| std::env::var("USERPROFILE").ok().filter(|h| !h.trim().is_empty()));
        if let Some(home) = home {
            let home_clean = home.trim_end_matches(['/', '\\']);
            if trimmed == home_clean {
                return "~".to_owned();
            }
            if let Some(rest) = trimmed.strip_prefix(home_clean)
                && (rest.starts_with('/') || rest.starts_with('\\'))
            {
                return format!("~{rest}");
            }
        }
    }
    trimmed.to_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(target_arch = "wasm32")]
fn now_ms() -> u64 {
    0
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub(crate) struct WatchedFileImportResult {
    pub(crate) attachment_key: String,
    pub(crate) title: String,
    pub(crate) is_pdf: bool,
    pub(crate) action_note: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn unique_dest_path(dest_dir: &Path, file_name: &str) -> PathBuf {
    let direct = dest_dir.join(file_name);
    if !direct.exists() {
        return direct;
    }
    let p = Path::new(file_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|e| e.to_str());
    for n in 2..=9_999 {
        let candidate_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let candidate = dest_dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dest_dir.join(format!("{stem}-{}.bin", now_ms()))
}

#[cfg(not(target_arch = "wasm32"))]
fn move_file_cross_device(src: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(_) => {
            let expected_len = fs::metadata(src)?.len();
            fs::copy(src, dest)?;
            let copied_len = fs::metadata(dest)?.len();
            if copied_len != expected_len {
                let _ = fs::remove_file(dest);
                return Err(std::io::Error::other(
                    "copied file size did not match source",
                ));
            }
            fs::remove_file(src)?;
            Ok(())
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn move_to_subfolder(src: &Path, folder_root: &Path, subfolder: &str) -> std::io::Result<PathBuf> {
    let sub = subfolder.trim();
    let sub_name = if sub.is_empty() {
        DEFAULT_IMPORTED_SUBFOLDER
    } else {
        sub
    };
    let dest_dir = folder_root.join(sub_name);
    fs::create_dir_all(&dest_dir)?;
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("imported-file");
    let dest = unique_dest_path(&dest_dir, file_name);
    move_file_cross_device(src, &dest)?;
    Ok(dest)
}

#[cfg(all(not(target_arch = "wasm32"), not(target_os = "macos"), not(target_os = "windows")))]
fn percent_encode_trash_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(all(not(target_arch = "wasm32"), not(target_os = "macos"), not(target_os = "windows")))]
fn move_file_to_freedesktop_trash(src: &Path, trash_base: &Path) -> std::io::Result<String> {
    let files_dir = trash_base.join("files");
    let info_dir = trash_base.join("info");
    fs::create_dir_all(&files_dir)?;
    fs::create_dir_all(&info_dir)?;
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("imported-file");
    let dest = unique_dest_path(&files_dir, file_name);
    let dest_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::other("invalid trash destination filename"))?;
    let info_path = info_dir.join(format!("{dest_name}.trashinfo"));
    let abs_src = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let encoded = percent_encode_trash_path(&abs_src.to_string_lossy());
    let deletion_date = zn_base::util::format_iso_utc(now_ms() as i64)
        .trim_end_matches('Z')
        .to_owned();
    let info_body = format!("[Trash Info]\nPath={encoded}\nDeletionDate={deletion_date}\n");
    fs::write(&info_path, info_body)?;
    if let Err(err) = move_file_cross_device(src, &dest) {
        let _ = fs::remove_file(&info_path);
        return Err(err);
    }
    Ok("Moved original to Trash".to_owned())
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "windows", test)))]
const WINDOWS_TRASH_PATH_ENV: &str = "ZN_TRASH_PATH";

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "windows", test)))]
const WINDOWS_TRASH_POWERSHELL_SCRIPT: &str = "\
Add-Type -AssemblyName Microsoft.VisualBasic; \
[Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile(\
$env:ZN_TRASH_PATH, \
[Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs, \
[Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin)";

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "windows", test)))]
fn build_windows_trash_command(src: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("powershell");
    // Pass the path via an environment variable so PowerShell 5.1 never parses
    // path characters (including Unicode smart quotes U+2018/U+2019) as script syntax.
    cmd.args(["-NoProfile", "-Command", WINDOWS_TRASH_POWERSHELL_SCRIPT])
        .env(WINDOWS_TRASH_PATH_ENV, src);
    cmd
}

#[cfg(not(target_arch = "wasm32"))]
fn move_file_to_os_trash(src: &Path, fallback_root: &Path) -> std::io::Result<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trash_dir = PathBuf::from(home).join(".Trash");
            if trash_dir.is_dir() {
                let file_name = src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("imported-file");
                let dest = unique_dest_path(&trash_dir, file_name);
                if move_file_cross_device(src, &dest).is_ok() {
                    return Ok("Moved original to Trash".to_owned());
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let status = build_windows_trash_command(src)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.is_ok_and(|s| s.success()) && !src.exists() {
            return Ok("Moved original to Recycle Bin".to_owned());
        }
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        // FreeDesktop Trash spec: $XDG_DATA_HOME/Trash or $HOME/.local/share/Trash.
        let trash_base = std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|d| PathBuf::from(d).join("Trash"))
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("share").join("Trash"))
            });
        if let Some(trash_base) = trash_base
            && let Ok(note) = move_file_to_freedesktop_trash(src, &trash_base)
        {
            return Ok(note);
        }
    }

    // Safe fallback if the platform trash directory is unavailable: never delete permanently.
    let _ = move_to_subfolder(src, fallback_root, ".zinc-trash")?;
    Ok("Moved original to .zinc-trash".to_owned())
}

/// Apply the configured post-import action to the source file after verifying Zinc's stored copy.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn apply_post_import_file_action(
    src: &Path,
    folder_root: &Path,
    action: &WatchedFileAction,
    verified_stored_path: Option<&Path>,
    expected_size: u64,
) -> std::io::Result<Option<String>> {
    match action {
        WatchedFileAction::KeepInPlace => Ok(None),
        WatchedFileAction::MoveToStorage => {
            let stored = verified_stored_path.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "cannot remove source before stored copy is verified",
                )
            })?;
            let stored_meta = fs::metadata(stored)?;
            if !stored_meta.is_file() || stored_meta.len() != expected_size {
                return Err(std::io::Error::other(
                    "stored attachment verification failed; original kept",
                ));
            }
            fs::remove_file(src)?;
            Ok(Some("Moved to Zinc storage".to_owned()))
        }
        WatchedFileAction::MoveToSubfolder(sub) => {
            let dest = move_to_subfolder(src, folder_root, sub)?;
            let sub_label = dest
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or(DEFAULT_IMPORTED_SUBFOLDER);
            Ok(Some(format!("Moved original to {sub_label}/")))
        }
        WatchedFileAction::TrashOriginal => {
            let stored = verified_stored_path.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "cannot trash source before stored copy is verified",
                )
            })?;
            let stored_meta = fs::metadata(stored)?;
            if !stored_meta.is_file() || stored_meta.len() != expected_size {
                return Err(std::io::Error::other(
                    "stored attachment verification failed; original kept",
                ));
            }
            let note = move_file_to_os_trash(src, folder_root)?;
            Ok(Some(note))
        }
    }
}

/// Import a single watched-folder candidate into `db_path`, index its full text, and apply its
/// configured [`WatchedFileAction`]. Runs off the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn import_watched_file_blocking(
    db_path: &str,
    library_id: i64,
    attachments_base_dir: Option<&str>,
    candidate: &WatchedFolderCandidate,
) -> CoreResult<WatchedFileImportResult> {
    let _import_guard = drop_files::IMPORT_LOCK
        .lock()
        .map_err(|_| CoreError::Io("file import interrupted".into()))?;

    let db = RusqliteBackend::open_existing(db_path)?;

    // Validate target collection; if the user deleted it, fall back cleanly to My Library.
    let valid_collection = candidate
        .collection_key
        .as_deref()
        .map(str::trim)
        .filter(|ck| !ck.is_empty())
        .filter(|ck| {
            db.query_rows(
                "SELECT 1 FROM collections WHERE key = ? AND library_id = ?",
                &[
                    SqlValue::Text((*ck).to_owned()),
                    SqlValue::Integer(library_id),
                ],
            )
            .map(|rows| !rows.is_empty())
            .unwrap_or(false)
        })
        .map(str::to_owned);

    let mut env = AddFileEnv::native(Some(db_path));
    if let Some(storage) = &mut env.storage_view {
        // Keep initial copy in library storage first; ZotMoov auto-organize runs after PDF
        // metadata parent-matching so filenames use the matched author/year/title.
        storage.auto = false;
    }

    let path_str = candidate
        .path
        .to_str()
        .ok_or_else(|| CoreError::Io("non-UTF-8 watched file path".into()))?
        .to_owned();

    let request = AddFileRequest {
        library_id: Some(library_id),
        collection_key: valid_collection,
        path: Some(path_str),
        ..Default::default()
    };

    let item = add_file_with(&db, &NativeFs, &request, None, &env)?;
    let attachment_key = item
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if attachment_key.is_empty() {
        return Err(CoreError::Io("imported attachment returned empty key".into()));
    }

    let filename = item
        .data
        .get("filename")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            candidate
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned)
        });
    let title = item
        .data
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| filename.clone())
        .unwrap_or_else(|| "Attachment".to_owned());
    let content_type = item
        .data
        .get("contentType")
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_pdf = content_type.eq_ignore_ascii_case("application/pdf")
        || candidate
            .path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    fulltext_index::index_attachment(&db, db_path, &attachment_key);

    // Resolve stored file path to verify the copy before applying MoveToStorage / TrashOriginal.
    let stored_path: Option<PathBuf> = get_attachment_with_base(&db, &attachment_key, attachments_base_dir)
        .ok()
        .flatten()
        .and_then(|a| a.path)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            locate_stored_attachment_file(db_path, &attachment_key, filename.as_deref())
                .map(PathBuf::from)
        });

    let action_note = match apply_post_import_file_action(
        &candidate.path,
        Path::new(&candidate.folder_path),
        &candidate.file_action,
        stored_path.as_deref(),
        candidate.size,
    ) {
        Ok(note) => note,
        Err(err) => Some(format!("Kept original ({err})")),
    };

    Ok(WatchedFileImportResult {
        attachment_key,
        title,
        is_pdf,
        action_note,
    })
}

impl AppState {
    /// Current persisted Watched Folders configuration.
    pub fn watched_folders_settings(&self) -> &WatchedFoldersSettings {
        &self.watched_folders
    }

    /// Recent auto-imported files from watched folders (newest first, up to 20).
    pub fn watched_folder_activity(&self) -> &[WatchedImportActivity] {
        &self.watched_folders_rt.activity
    }

    /// Returns `true` when the background watched-folder monitor thread is currently running.
    pub fn watched_folders_running(&self) -> bool {
        self.services.watched_folders_running()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn watched_folder_index_path(&self) -> Option<PathBuf> {
        if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
            return None;
        }
        Path::new(&self.db_path)
            .parent()
            .map(|dir| dir.join("watched-folders-index.json"))
    }

    /// Synchronize [`ServicesManager`]'s background watched-folder thread with
    /// `self.watched_folders` without restarting Zinc.
    pub(crate) fn sync_watched_folders_service(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
                self.services.stop_watched_folders();
                return;
            }
            let index_path = self.watched_folder_index_path();
            self.services
                .configure_watched_folders(self.watched_folders.clone(), index_path);
        }
    }

    /// Toggle the master Watched Folders switch, persisting preferences and starting/stopping
    /// the background watcher immediately.
    pub fn set_watched_folders_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.watched_folders.enabled == enabled {
            return;
        }
        self.watched_folders.enabled = enabled;
        self.save_prefs_now();
        self.sync_watched_folders_service();
        cx.notify();
    }

    /// Open a native folder picker to add a new watched folder.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn choose_watched_folder_to_add(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::StatePromptChooseWatchFolder)),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let _ = this.update(cx, |state, cx| {
                let Some(dir) = chosen else {
                    return;
                };
                state.add_watched_folder(dir.to_string_lossy().into_owned(), cx);
            });
        })
        .detach();
    }

    /// Add a watched folder by path (ignoring duplicates) and sync the background monitor.
    pub fn add_watched_folder(&mut self, path: String, cx: &mut Context<Self>) {
        let cleaned = path.trim().to_owned();
        if cleaned.is_empty() {
            return;
        }
        if self
            .watched_folders
            .folders
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(&cleaned))
        {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastFolderAlreadyWatched).to_string(),
                Some(abbreviate_folder_path(&cleaned)),
                ToastKind::Info,
                cx,
            );
            return;
        }
        let id = format!("wf-{}-{}", now_ms(), self.watched_folders.folders.len() + 1);
        let cfg = WatchedFolderConfig::new(id, cleaned.clone());
        self.watched_folders.folders.push(cfg);
        if !self.watched_folders.enabled {
            self.watched_folders.enabled = true;
        }
        self.save_prefs_now();
        self.sync_watched_folders_service();
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastAddedWatchedFolder).to_string(),
            Some(zn_i18n::tf(
                zn_i18n::MsgId::ToastWatchingFolderForDocs,
                &[("path", zn_i18n::Arg::Ltr(&abbreviate_folder_path(&cleaned)))],
            )),
            ToastKind::Success,
            cx,
        );
        cx.notify();
    }

    /// Update a single watched folder's configuration in-place and apply it live.
    pub fn update_watched_folder(
        &mut self,
        folder_id: &str,
        mutate: impl FnOnce(&mut WatchedFolderConfig),
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self
            .watched_folders
            .folders
            .iter_mut()
            .find(|f| f.id == folder_id)
        else {
            return;
        };
        mutate(folder);
        self.save_prefs_now();
        self.sync_watched_folders_service();
        cx.notify();
    }

    /// Remove a watched folder by ID and update the background monitor live.
    pub fn remove_watched_folder(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        let before = self.watched_folders.folders.len();
        self.watched_folders.folders.retain(|f| f.id != folder_id);
        if self.watched_folders.folders.len() == before {
            return;
        }
        self.save_prefs_now();
        self.sync_watched_folders_service();
        cx.notify();
    }

    /// Trigger an immediate scan of all enabled watched folders (`None`) or one folder (`Some(id)`).
    pub fn scan_watched_folder_now(
        &mut self,
        folder_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastOpenLocalLibScanWatched).to_string(),
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            }
            let index_path = self.watched_folder_index_path();
            self.services.trigger_watched_folder_scan(
                self.watched_folders.clone(),
                index_path,
                folder_id,
            );
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastScanningWatchedFolder).to_string(), None, ToastKind::Info, cx);
            cx.notify();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = folder_id;
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastWatchedFoldersDesktopOnly).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Drain newly settled watched-folder files and kick off sequential off-UI-thread imports.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_watched_folders(&mut self, cx: &mut Context<Self>) {
        let drained = self.services.drain_watched_folder_candidates();
        if !drained.is_empty() {
            for cand in drained {
                self.watched_folders_rt.queue.push_back(cand);
            }
        }
        // Queued files wait while nothing may be added.
        if !self.library_read_only
            && !self.watched_folders_rt.worker_busy
            && !self.watched_folders_rt.queue.is_empty()
        {
            self.process_next_watched_candidate(cx);
        }
    }

    /// Enqueue a specific candidate directly (used by tests to verify end-to-end auto-import +
    /// mock HTTP metadata matching without waiting on OS poll intervals).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn enqueue_watched_candidate_for_test(
        &mut self,
        candidate: WatchedFolderCandidate,
        cx: &mut Context<Self>,
    ) {
        self.watched_folders_rt.queue.push_back(candidate);
        if !self.watched_folders_rt.worker_busy {
            self.process_next_watched_candidate(cx);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn process_next_watched_candidate(&mut self, cx: &mut Context<Self>) {
        let Some(candidate) = self.watched_folders_rt.queue.pop_front() else {
            self.watched_folders_rt.worker_busy = false;
            return;
        };
        if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
            self.services.mark_watched_file_failed(&candidate.path);
            self.watched_folders_rt.worker_busy = false;
            return;
        }
        self.watched_folders_rt.worker_busy = true;

        let db_path = self.db_path.clone();
        let library_id = self.library_id;
        let base_dir = self.attachments_base_dir.clone();
        let cand_bg = candidate.clone();
        let file_name = candidate
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let short_folder = abbreviate_folder_path(&candidate.folder_path);

        let db_guard = self.services.begin_db_self_write();
        let import_job = cx.background_executor().spawn(async move {
            let _db_guard = db_guard;
            import_watched_file_blocking(&db_path, library_id, base_dir.as_deref(), &cand_bg)
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let import_res = import_job.await;

            // Step 1: Handle import result and optionally prepare off-UI-thread PDF metadata lookup.
            let mut metadata_step: Option<(
                pdf_metadata::PdfLookupInput,
                Option<pdf_metadata::MetadataHttpHook>,
                zn_connector::references::sources::NetOptions,
                WatchedFileImportResult,
            )> = None;

            let updated = this.update(cx, |state, cx| match import_res {
                Ok(outcome) => {
                    state
                        .services
                        .mark_watched_file_processed(&candidate, ProcessedStatus::Imported);
                    state.services.acknowledge_db_self_write();
                    state.reload_all_async(cx);

                    if candidate.auto_retrieve_metadata && outcome.is_pdf {
                        let inputs =
                            state.collect_pdf_lookup_inputs(std::slice::from_ref(&outcome.attachment_key));
                        if let Some(input) = inputs.into_iter().next() {
                            let (http, net) = state.metadata_http_client();
                            metadata_step = Some((input, http, net, outcome));
                            return;
                        }
                    }

                    // No metadata lookup needed or available -> finish immediately.
                    state.auto_organize_new_attachments(vec![outcome.attachment_key.clone()], cx);
                    state.watched_folders_rt.push_activity(WatchedImportActivity {
                        file_name: file_name.clone(),
                        folder_path: short_folder.clone(),
                        title: outcome.title.clone(),
                        item_key: Some(outcome.attachment_key.clone()),
                        status: WatchedImportStatus::Imported,
                        note: outcome.action_note.clone(),
                        timestamp_ms: now_ms(),
                    });
                    state.toast(
                        zn_i18n::tf(zn_i18n::MsgId::ToastImportedFromFolder, &[("title", zn_i18n::Arg::Text(&outcome.title)), ("folder", zn_i18n::Arg::Ltr(&short_folder))]),
                        outcome.action_note,
                        ToastKind::Success,
                        cx,
                    );
                    state.watched_folders_rt.worker_busy = false;
                    state.process_next_watched_candidate(cx);
                }
                Err(err) => {
                    state.services.mark_watched_file_failed(&candidate.path);
                    state.watched_folders_rt.push_activity(WatchedImportActivity {
                        file_name: file_name.clone(),
                        folder_path: short_folder.clone(),
                        title: file_name.clone(),
                        item_key: None,
                        status: WatchedImportStatus::Error,
                        note: Some(err.to_string()),
                        timestamp_ms: now_ms(),
                    });
                    state.toast(
                        zn_i18n::tf(zn_i18n::MsgId::ToastCouldNotImportFile, &[("name", zn_i18n::Arg::Ltr(&file_name))]),
                        Some(err.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                    state.watched_folders_rt.worker_busy = false;
                    state.process_next_watched_candidate(cx);
                }
            });

            if updated.is_err() {
                return;
            }

            // Step 2: Run off-UI-thread PDF identifier extraction + metadata lookup if requested.
            let Some((input, http, net, outcome)) = metadata_step else {
                return;
            };

            let lookup_job = cx.background_executor().spawn(async move {
                let output = pdf_metadata::lookup_one_pdf_off_ui(&input, http.as_deref(), &net);
                (input, output)
            });
            let (input, output) = lookup_job.await;

            let _ = this.update(cx, |state, cx| {
                match state.apply_pdf_metadata_result(&input, output, cx) {
                    Ok((parent_key, parent_title)) => {
                        let display_title = if parent_title.trim().is_empty() {
                            outcome.title.clone()
                        } else {
                            parent_title
                        };
                        state.reload_all_async(cx);
                        state.auto_organize_new_attachments(vec![parent_key.clone()], cx);
                        state.watched_folders_rt.push_activity(WatchedImportActivity {
                            file_name: file_name.clone(),
                            folder_path: short_folder.clone(),
                            title: display_title.clone(),
                            item_key: Some(parent_key),
                            status: WatchedImportStatus::Matched,
                            note: outcome.action_note.clone(),
                            timestamp_ms: now_ms(),
                        });
                        state.toast(
                            zn_i18n::tf(zn_i18n::MsgId::ToastImportedFromFolder, &[("title", zn_i18n::Arg::Text(&display_title)), ("folder", zn_i18n::Arg::Ltr(&short_folder))]),
                            outcome.action_note,
                            ToastKind::Success,
                            cx,
                        );
                    }
                    Err(_reason) => {
                        // Metadata wasn't found (e.g. scanned PDF without DOI); the PDF is still
                        // safely imported as a standalone attachment.
                        state.auto_organize_new_attachments(
                            vec![outcome.attachment_key.clone()],
                            cx,
                        );
                        state.watched_folders_rt.push_activity(WatchedImportActivity {
                            file_name: file_name.clone(),
                            folder_path: short_folder.clone(),
                            title: outcome.title.clone(),
                            item_key: Some(outcome.attachment_key.clone()),
                            status: WatchedImportStatus::Imported,
                            note: outcome.action_note.clone(),
                            timestamp_ms: now_ms(),
                        });
                        state.toast(
                            zn_i18n::tf(zn_i18n::MsgId::ToastImportedFromFolder, &[("title", zn_i18n::Arg::Text(&outcome.title)), ("folder", zn_i18n::Arg::Ltr(&short_folder))]),
                            outcome.action_note,
                            ToastKind::Success,
                            cx,
                        );
                    }
                }
                state.watched_folders_rt.worker_busy = false;
                state.process_next_watched_candidate(cx);
            });
        })
        .detach();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use zn_base::error::CoreResult;
    use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
    use zn_db::db::collections::{CreateCollectionOptions, create_collection};
    use zn_db::db::libraries::USER_LIBRARY;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zn-watched-import-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Minimal valid PDF containing a real text stream with a DOI that `hayro` can extract.
    fn pdf_with_text(text: &str) -> Vec<u8> {
        let escaped = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let stream = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET\n");
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();

        let objs: Vec<String> = vec![
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_owned(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_owned(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n".to_owned(),
            "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_owned(),
            format!(
                "5 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                stream.len(),
                stream
            ),
        ];
        for obj in &objs {
            offsets.push(pdf.len());
            pdf.extend_from_slice(obj.as_bytes());
        }
        let xref_pos = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    fn make_candidate(
        folder_root: &Path,
        file_path: &Path,
        collection_key: Option<String>,
        file_action: WatchedFileAction,
        auto_retrieve_metadata: bool,
    ) -> WatchedFolderCandidate {
        let meta = fs::metadata(file_path).expect("stat file");
        let sha = zn_services::watched_folder::sha256_file_hex(file_path).expect("sha256");
        WatchedFolderCandidate {
            folder_id: "wf-test".to_owned(),
            folder_path: folder_root.to_string_lossy().into_owned(),
            path: file_path.to_path_buf(),
            size: meta.len(),
            mtime_ms: 1_700_000_000_000,
            sha256: sha,
            collection_key,
            file_action,
            auto_retrieve_metadata,
        }
    }

    #[test]
    fn post_import_actions_keep_subfolder_and_move_to_storage() {
        let dir = temp_dir("file-actions");
        let db_path = dir.join("library.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).expect("open temp db");
        let col = create_collection(
            &db,
            "Watched Inbox",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .expect("create collection");
        drop(db);

        let watch_dir = dir.join("inbox");
        fs::create_dir_all(&watch_dir).unwrap();

        // 1. KeepInPlace: source file stays, item lands in target collection.
        let keep_src = watch_dir.join("keep.pdf");
        fs::write(&keep_src, pdf_with_text("Keep in place test")).unwrap();
        let keep_cand = make_candidate(
            &watch_dir,
            &keep_src,
            Some(col.key.clone()),
            WatchedFileAction::KeepInPlace,
            false,
        );
        let keep_res =
            import_watched_file_blocking(&db_str, USER_LIBRARY, None, &keep_cand).unwrap();
        assert!(keep_src.exists(), "KeepInPlace must leave original file");
        assert!(keep_res.is_pdf);

        // Verify collection assignment in DB.
        let db = RusqliteBackend::open_existing(&db_str).unwrap();
        let col_rows = db
            .query_rows(
                "SELECT collection_key FROM collection_items WHERE item_key = ?",
                &[SqlValue::Text(keep_res.attachment_key.clone())],
            )
            .unwrap();
        assert_eq!(
            col_rows.first().and_then(|r| r.get_str("collection_key")),
            Some(col.key.as_str())
        );
        drop(db);

        // 2. MoveToSubfolder("Imported"): source moves into inbox/Imported/paper.pdf.
        let sub_src = watch_dir.join("sub.pdf");
        fs::write(&sub_src, pdf_with_text("Move to subfolder test")).unwrap();
        let sub_cand = make_candidate(
            &watch_dir,
            &sub_src,
            None,
            WatchedFileAction::move_to_imported(),
            false,
        );
        let sub_res = import_watched_file_blocking(&db_str, USER_LIBRARY, None, &sub_cand).unwrap();
        assert!(!sub_src.exists(), "MoveToSubfolder must move original out");
        assert!(
            watch_dir.join("Imported").join("sub.pdf").is_file(),
            "original must exist inside Imported/"
        );
        assert!(sub_res.action_note.as_deref().unwrap_or("").contains("Imported"));

        // 3. MoveToStorage: source is removed AFTER verified copy in storage/<key>/.
        let mv_src = watch_dir.join("move-storage.pdf");
        fs::write(&mv_src, pdf_with_text("Move to storage test")).unwrap();
        let mv_cand = make_candidate(
            &watch_dir,
            &mv_src,
            None,
            WatchedFileAction::MoveToStorage,
            false,
        );
        let mv_res = import_watched_file_blocking(&db_str, USER_LIBRARY, None, &mv_cand).unwrap();
        assert!(!mv_src.exists(), "MoveToStorage must remove original");
        let stored = locate_stored_attachment_file(&db_str, &mv_res.attachment_key, Some("move-storage.pdf"))
            .expect("stored copy must exist in Zinc storage");
        assert!(Path::new(&stored).is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    struct MockCrossrefHttp;

    impl HttpBackend for MockCrossrefHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            if req.url.contains("10.48550") {
                let body = serde_json::json!({
                    "status": "ok",
                    "message": {
                        "type": "journal-article",
                        "title": ["Attention Is All You Need"],
                        "DOI": "10.48550/arXiv.1706.03762",
                        "author": [
                            {"given": "Ashish", "family": "Vaswani"}
                        ],
                        "published-print": {"date-parts": [[2017]]},
                        "container-title": ["NeurIPS"]
                    }
                })
                .to_string();
                return Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: body.into_bytes(),
                });
            }
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    #[test]
    fn end_to_end_import_and_mock_http_metadata_parent_matching() {
        let dir = temp_dir("e2e-metadata");
        let db_path = dir.join("library.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).expect("open temp db");
        let col = create_collection(
            &db,
            "Transformers",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .expect("create collection");
        drop(db);

        let watch_dir = dir.join("downloads");
        fs::create_dir_all(&watch_dir).unwrap();
        let pdf_path = watch_dir.join("vaswani2017.pdf");
        fs::write(
            &pdf_path,
            pdf_with_text("Attention Is All You Need DOI: 10.48550/arXiv.1706.03762"),
        )
        .unwrap();

        let cand = make_candidate(
            &watch_dir,
            &pdf_path,
            Some(col.key.clone()),
            WatchedFileAction::move_to_imported(),
            true,
        );

        // Step 1: Import file into DB + move original to Imported/.
        let imported =
            import_watched_file_blocking(&db_str, USER_LIBRARY, None, &cand).expect("import pdf");
        assert!(watch_dir.join("Imported").join("vaswani2017.pdf").is_file());

        // Step 2: Open AppState with mock HTTP hook and run the exact lookup_one_pdf_off_ui +
        // apply_pdf_metadata_result path used by Watched Folders.
        let mut state = AppState::open(Some(db_str.clone()), false).expect("open AppState");
        state.metadata_http_hook = Some(Arc::new(MockCrossrefHttp));
        let inputs = state.collect_pdf_lookup_inputs(std::slice::from_ref(&imported.attachment_key));
        assert_eq!(inputs.len(), 1, "imported PDF must be retrievable");
        assert_eq!(inputs[0].collections, vec![col.key.clone()]);

        let (http, net) = state.metadata_http_client();
        let output = pdf_metadata::lookup_one_pdf_off_ui(&inputs[0], http.as_deref(), &net);
        let (parent_key, parent_title) = state
            .apply_pdf_metadata_result_sync(&inputs[0], output)
            .expect("apply matched parent item and reparent PDF");
        assert_eq!(parent_title, "Attention Is All You Need");

        state.reload_all_sync();
        assert!(
            state
                .items
                .iter()
                .any(|it| it.key == parent_key && it.title == "Attention Is All You Need"),
            "matched parent item must appear in library items"
        );

        // Verify the created parent item is assigned to the watched folder's target collection
        // and the imported PDF is reparented under it.
        let db = RusqliteBackend::open_existing(&db_str).unwrap();
        let col_rows = db
            .query_rows(
                "SELECT collection_key FROM collection_items WHERE item_key = ?",
                &[SqlValue::Text(parent_key.clone())],
            )
            .unwrap();
        assert_eq!(
            col_rows.first().and_then(|r| r.get_str("collection_key")),
            Some(col.key.as_str()),
            "matched parent item must belong to the watched folder's target collection"
        );
        let att_rows = db
            .query_rows(
                "SELECT parent_key FROM items WHERE key = ?",
                &[SqlValue::Text(imported.attachment_key.clone())],
            )
            .unwrap();
        assert_eq!(
            att_rows.first().and_then(|r| r.get_str("parent_key")),
            Some(parent_key.as_str()),
            "PDF attachment must be reparented under the newly matched parent item"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_prefs_watched_folders_round_trip_and_backcompat() {
        // 1. Old prefs JSON without `watched_folders` deserializes cleanly with defaults.
        let empty = serde_json::to_string(&crate::types::PersistedPrefs::default()).unwrap();
        let mut val: Value = serde_json::from_str(&empty).unwrap();
        val.as_object_mut().unwrap().remove("watched_folders");
        let parsed: crate::types::PersistedPrefs = serde_json::from_value(val).unwrap();
        assert!(!parsed.watched_folders.enabled);
        assert!(parsed.watched_folders.folders.is_empty());

        // 2. Round-trip with configured watched folders preserves every field.
        let mut folder = WatchedFolderConfig::new("wf-1", "/home/user/Downloads");
        folder.recursive = true;
        folder.collection_key = Some("COL12345".to_owned());
        folder.file_action = WatchedFileAction::MoveToSubfolder("Imported".to_owned());
        folder.auto_retrieve_metadata = true;
        folder.import_existing = true;

        let prefs = crate::types::PersistedPrefs {
            watched_folders: WatchedFoldersSettings {
                enabled: true,
                folders: vec![folder.clone()],
            },
            ..Default::default()
        };
        let encoded = serde_json::to_string_pretty(&prefs).unwrap();
        let decoded: crate::types::PersistedPrefs = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.watched_folders.enabled);
        assert_eq!(decoded.watched_folders.folders, vec![folder]);
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    #[test]
    fn freedesktop_trash_helper_writes_trashinfo_and_moves_file() {
        let dir = temp_dir("trash-spec");
        let src = dir.join("my paper.pdf");
        fs::write(&src, pdf_with_text("trash test")).unwrap();
        let trash_base = dir.join("Trash");

        let note = move_file_to_freedesktop_trash(&src, &trash_base).unwrap();
        assert_eq!(note, "Moved original to Trash");
        assert!(!src.exists());
        assert!(trash_base.join("files").join("my paper.pdf").is_file());
        let info = fs::read_to_string(trash_base.join("info").join("my paper.pdf.trashinfo"))
            .expect("trashinfo must exist");
        assert!(info.contains("[Trash Info]"));
        assert!(info.contains("my%20paper.pdf"));
        assert!(info.contains("DeletionDate="));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn windows_trash_command_uses_env_var_without_interpolating_smart_quotes() {
        let tricky = Path::new("C:\\Users\\Alice\\\u{2018}O\u{2019}Connor's $(calc).pdf");
        let cmd = build_windows_trash_command(tricky);
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert_eq!(args.len(), 3);
        assert_eq!(args[0], "-NoProfile");
        assert_eq!(args[1], "-Command");
        let script = args[2].to_string_lossy();
        assert_eq!(script, WINDOWS_TRASH_POWERSHELL_SCRIPT);
        assert!(script.contains("$env:ZN_TRASH_PATH"));
        assert!(!script.contains('\u{2018}'));
        assert!(!script.contains('\u{2019}'));
        assert!(!script.contains("O'Connor"));
        assert!(!script.contains("$(calc)"));
        assert!(!script.contains("Alice"));
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == WINDOWS_TRASH_PATH_ENV && v == Some(tricky.as_os_str())),
            "path must be passed verbatim via {WINDOWS_TRASH_PATH_ENV} env var"
        );
    }
}
