//! Cross-platform Watched Folders service (inspired by Mendeley Desktop & ReadCube Papers).
//!
//! Monitors one or more user-selected folders for newly arriving PDF and EPUB files using a
//! clean-room, zero-extra-dependency debounced polling watcher modeled on [`crate::db_watcher`].
//!
//! Safety guarantees:
//! - Ignores browser/OS partial downloads (`.crdownload`, `.part`, `.tmp`, `.download`, `~$*`,
//!   hidden dotfiles) and any configured post-import destination subfolder (e.g. `Imported/`).
//! - Requires a file's byte length and modification timestamp to stay unchanged across a settle
//!   window (default 1 s) and verifies the file's magic header (`%PDF-` for PDFs, `PK\x03\x04`
//!   for EPUBs) before queuing it for import.
//! - Tracks processed files by `(path, size, mtime_ms)` and streaming SHA-256 content hash in an
//!   atomically persisted JSON index so restarting Zinc never re-imports processed files and
//!   identical duplicate PDFs do not create duplicate library items.
//! - On first add with `import_existing = false`, records existing files as baseline-seen so
//!   adding `~/Downloads` does not unexpectedly bulk-import old files; clicking **Scan Now**
//!   explicitly imports unseen/baseline files while still skipping already-imported hashes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(target_arch = "wasm32"))]
use zn_engine_ctl::engine_activity::EngineActivity;

/// Default background scan cadence for watched folders.
pub const DEFAULT_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(750);

/// Default settle duration: a file's size and mtime must remain stable for at least this long
/// before its magic header and SHA-256 are verified and it is queued for import.
pub const DEFAULT_SETTLE_DURATION: Duration = Duration::from_millis(1_000);

/// Default subfolder name when [`WatchedFileAction::MoveToSubfolder`] is chosen.
pub const DEFAULT_IMPORTED_SUBFOLDER: &str = "Imported";

/// Default file extensions monitored by a watched folder.
pub fn default_watched_extensions() -> Vec<String> {
    vec!["pdf".to_owned(), "epub".to_owned()]
}

fn default_true() -> bool {
    true
}

/// What to do with the original file in the watched folder after it has been verified in Zinc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", content = "subfolder", rename_all = "camelCase")]
pub enum WatchedFileAction {
    /// Leave the original file untouched in the watched folder (Zinc keeps its own copy).
    #[default]
    KeepInPlace,
    /// Remove the original file after verifying the copy in Zinc's storage.
    MoveToStorage,
    /// Move the original file into a named subfolder inside the watched folder (e.g. `Imported`).
    MoveToSubfolder(String),
    /// Move the original file to the OS Trash / Recycle Bin after verifying the copy in Zinc.
    TrashOriginal,
}

impl WatchedFileAction {
    /// Default `MoveToSubfolder` variant pointing at `"Imported"`.
    pub fn move_to_imported() -> Self {
        Self::MoveToSubfolder(DEFAULT_IMPORTED_SUBFOLDER.to_owned())
    }

    /// Plain-language label for settings UI.
    pub fn label(&self) -> String {
        match self {
            Self::KeepInPlace => "Keep original".to_owned(),
            Self::MoveToStorage => "Move to Zinc storage".to_owned(),
            Self::MoveToSubfolder(name) => {
                let sub = if name.trim().is_empty() {
                    DEFAULT_IMPORTED_SUBFOLDER
                } else {
                    name.trim()
                };
                format!("Move to \"{sub}\" subfolder")
            }
            Self::TrashOriginal => "Move original to Trash".to_owned(),
        }
    }

    /// Stable key string for dropdown selectors.
    pub fn key(&self) -> &'static str {
        match self {
            Self::KeepInPlace => "keep",
            Self::MoveToStorage => "storage",
            Self::MoveToSubfolder(_) => "subfolder",
            Self::TrashOriginal => "trash",
        }
    }

    /// Construct an action from a dropdown key string.
    pub fn from_key(key: &str) -> Self {
        match key {
            "storage" => Self::MoveToStorage,
            "subfolder" => Self::move_to_imported(),
            "trash" => Self::TrashOriginal,
            _ => Self::KeepInPlace,
        }
    }
}

/// Configuration for a single watched folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolderConfig {
    pub id: String,
    pub path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_key: Option<String>,
    #[serde(default)]
    pub file_action: WatchedFileAction,
    #[serde(default = "default_true")]
    pub auto_retrieve_metadata: bool,
    #[serde(default = "default_watched_extensions")]
    pub extensions: Vec<String>,
    /// When `false` (the default on first add), existing files already present when the folder is
    /// first watched are marked as baseline-seen so adding `~/Downloads` does not unexpectedly
    /// bulk-import old files. Clicking **Scan Now** still imports them on demand.
    #[serde(default)]
    pub import_existing: bool,
}

impl WatchedFolderConfig {
    /// Create a sensible default configuration for a newly added watched folder.
    pub fn new(id: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
            enabled: true,
            recursive: false,
            collection_key: None,
            file_action: WatchedFileAction::KeepInPlace,
            auto_retrieve_metadata: true,
            extensions: default_watched_extensions(),
            import_existing: false,
        }
    }
}

/// Top-level persisted settings for Watched Folders.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFoldersSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub folders: Vec<WatchedFolderConfig>,
}

impl WatchedFoldersSettings {
    /// Returns `true` when watching is enabled globally and at least one folder is enabled.
    pub fn has_active_folders(&self) -> bool {
        self.enabled
            && self
                .folders
                .iter()
                .any(|f| f.enabled && !f.path.trim().is_empty())
    }
}

/// A settled, header-validated, deduplicated file ready to be imported into Zinc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolderCandidate {
    pub folder_id: String,
    pub folder_path: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ms: u64,
    pub sha256: String,
    pub collection_key: Option<String>,
    pub file_action: WatchedFileAction,
    pub auto_retrieve_metadata: bool,
}

/// Status recorded in the persistent watched-folder deduplication index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProcessedStatus {
    /// File was imported into Zinc.
    Imported,
    /// File was already present when a folder with `import_existing = false` was first watched.
    Baseline,
    /// File content matched an already-imported SHA-256 hash.
    Duplicate,
}

/// One entry in the persistent watched-folder index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessedFileRecord {
    pub path: String,
    pub size: u64,
    pub mtime_ms: u64,
    pub sha256: String,
    pub processed_at_ms: u64,
    pub folder_id: String,
    pub status: ProcessedStatus,
}

/// Persistent index tracking already-processed files and imported SHA-256 hashes across restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolderIndex {
    #[serde(default = "index_version")]
    pub version: u32,
    /// Folders that have already completed their initial baseline snapshot (`import_existing = false`).
    #[serde(default)]
    pub initialized_folders: HashSet<String>,
    /// Keyed by normalized path string.
    #[serde(default)]
    pub files: BTreeMap<String, ProcessedFileRecord>,
    /// Set of SHA-256 digests that have actually been imported into the library.
    #[serde(default)]
    pub imported_hashes: HashSet<String>,
}

fn index_version() -> u32 {
    1
}

impl WatchedFolderIndex {
    /// Load an index from disk, returning an empty index if missing or unreadable.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Atomically persist this index via a sibling temp file + rename.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        match fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(_) => {
                // On Windows, rename over an existing file can fail; remove and retry.
                let _ = fs::remove_file(path);
                fs::rename(&tmp, path)
            }
        }
    }

    /// Returns `true` if `path` with `(size, mtime_ms)` should be skipped during scanning.
    ///
    /// During normal background watching (`include_baseline == false`), `Baseline` entries are
    /// skipped so existing files aren't unexpectedly imported. During an explicit **Scan Now**
    /// (`include_baseline == true`), `Baseline` entries are NOT skipped so the user can pull in
    /// existing files on demand while still skipping `Imported` and `Duplicate` records.
    pub fn should_skip_path(
        &self,
        path_key: &str,
        size: u64,
        mtime_ms: u64,
        include_baseline: bool,
    ) -> bool {
        let Some(rec) = self.files.get(path_key) else {
            return false;
        };
        if rec.size != size || rec.mtime_ms != mtime_ms {
            return false;
        }
        match rec.status {
            ProcessedStatus::Imported | ProcessedStatus::Duplicate => true,
            ProcessedStatus::Baseline => !include_baseline,
        }
    }

    /// Returns `true` if a file with this SHA-256 content hash was already imported.
    pub fn is_hash_imported(&self, sha256: &str) -> bool {
        !sha256.is_empty() && self.imported_hashes.contains(sha256)
    }

    /// Record a file's outcome in the index.
    pub fn record(&mut self, record: ProcessedFileRecord) {
        if record.status == ProcessedStatus::Imported && !record.sha256.is_empty() {
            self.imported_hashes.insert(record.sha256.clone());
        }
        self.files.insert(record.path.clone(), record);
    }

    /// Remove folder initialization marker if a folder is removed so re-adding it starts fresh.
    pub fn forget_folder(&mut self, folder_id: &str) {
        self.initialized_folders.remove(folder_id);
        self.files
            .retain(|_, rec| rec.folder_id != folder_id || rec.status == ProcessedStatus::Imported);
    }
}

/// Partial-download / temporary file extensions that must NEVER be imported.
const IGNORED_TEMP_SUFFIXES: &[&str] = &[
    ".crdownload",
    ".part",
    ".tmp",
    ".temp",
    ".download",
    ".opdownload",
    ".partial",
    ".filepart",
    ".aria2",
    ".!qb",
    ".!ut",
    ".incomplete",
];

/// Returns `true` if a file name looks like a temporary, partial-download, lock, or hidden file.
pub fn is_ignored_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.starts_with("~$") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    IGNORED_TEMP_SUFFIXES.iter().any(|suf| lower.ends_with(suf))
}

/// Returns `true` if `path` has a file extension matching `extensions` (case-insensitive)
/// and is not an ignored temporary/hidden file.
pub fn is_supported_watched_file(path: &Path, extensions: &[String]) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if is_ignored_filename(name) {
        return false;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    extensions
        .iter()
        .any(|allowed| allowed.trim().trim_start_matches('.').eq_ignore_ascii_case(&ext_lower))
}

/// Verify magic bytes for known document formats so half-written, HTML error pages, or corrupt
/// files are never imported.
///
/// - PDF (`.pdf`): must start with `%PDF-` (at least 8 bytes).
/// - EPUB (`.epub`): must start with ZIP local header `PK\x03\x04` (at least 30 bytes).
/// - Other configured extensions: must be non-empty.
#[cfg(not(target_arch = "wasm32"))]
pub fn has_valid_magic_header(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let n = match file.read(&mut header) {
        Ok(n) => n,
        Err(_) => return false,
    };

    match ext.as_str() {
        "pdf" => meta.len() >= 8 && n >= 5 && &header[..5] == b"%PDF-",
        "epub" => meta.len() >= 30 && n >= 4 && &header[..4] == b"PK\x03\x04",
        _ => n > 0,
    }
}

/// Compute lowercase 64-character SHA-256 hex digest of a file using streaming 64 KiB reads.
#[cfg(not(target_arch = "wasm32"))]
pub fn sha256_file_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = zn_base::util::sha256::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

#[cfg(not(target_arch = "wasm32"))]
fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(not(target_arch = "wasm32"))]
fn normalize_path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn mtime_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(not(target_arch = "wasm32"))]
fn excluded_subfolder_path(folder: &WatchedFolderConfig) -> Option<PathBuf> {
    match &folder.file_action {
        WatchedFileAction::MoveToSubfolder(sub) => {
            let trimmed = sub.trim();
            let sub_name = if trimmed.is_empty() {
                DEFAULT_IMPORTED_SUBFOLDER
            } else {
                trimmed
            };
            Some(Path::new(&folder.path).join(sub_name))
        }
        WatchedFileAction::TrashOriginal => Some(Path::new(&folder.path).join(".zinc-trash")),
        WatchedFileAction::KeepInPlace | WatchedFileAction::MoveToStorage => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_matching_files(
    root: &Path,
    recursive: bool,
    extensions: &[String],
    excluded_dir: Option<&Path>,
) -> Vec<(PathBuf, u64, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited_dirs = 0usize;
    const MAX_DIRS: usize = 4_096;

    while let Some(dir) = stack.pop() {
        if visited_dirs >= MAX_DIRS {
            break;
        }
        visited_dirs += 1;

        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Always ignore hidden directories/files and temp prefixes.
            if name.starts_with('.') || name.starts_with("~$") {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if recursive {
                    if let Some(excl) = excluded_dir
                        && path == excl
                    {
                        continue;
                    }
                    stack.push(path);
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            if !is_supported_watched_file(&path, extensions) {
                continue;
            }
            if let Ok(meta) = fs::metadata(&path) {
                out.push((path, meta.len(), mtime_ms(&meta)));
            }
        }
    }

    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct PendingSettle {
    size: u64,
    mtime_ms: u64,
    stable_since: Instant,
    /// When the file settled with an invalid magic header, remember `(size, mtime_ms)` so we don't
    /// re-read it on every poll tick until it changes.
    rejected_invalid: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct SharedState {
    settings: WatchedFoldersSettings,
    index: WatchedFolderIndex,
    index_path: Option<PathBuf>,
    /// Files currently queued or being imported by the UI backend so they are not re-emitted.
    in_flight: HashSet<String>,
    /// Settled, validated candidates waiting to be drained by the UI/import pipeline.
    ready: Vec<WatchedFolderCandidate>,
    /// Pending explicit "Scan Now" request: `None` = no scan requested, `Some(None)` = scan all
    /// enabled folders, `Some(Some(id))` = scan only that folder.
    scan_now: Option<Option<String>>,
    /// Per-file settle state across poll ticks.
    pending: HashMap<PathBuf, PendingSettle>,
    stopped: bool,
    /// Told about every file that is ready.
    activity: Option<Arc<EngineActivity>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SharedState {
    fn persist_index(&self) {
        if let Some(ref path) = self.index_path
            && let Err(err) = self.index.save_atomic(path)
        {
            log::warn!(
                "zn-services: failed to save watched-folder index {}: {err}",
                path.display()
            );
        }
    }
}

/// Background watched-folder monitor with settle checks, magic-header validation, and
/// SHA-256 deduplication persisted across restarts.
#[cfg(not(target_arch = "wasm32"))]
pub struct WatchedFolderService {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    poll_interval: Duration,
    settle_duration: Duration,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WatchedFolderService {
    /// Start the watched-folder service using default poll (750 ms) and settle (1000 ms) timings.
    pub fn start(settings: WatchedFoldersSettings, index_path: Option<PathBuf>) -> Self {
        Self::start_with_timings(
            settings,
            index_path,
            DEFAULT_WATCH_POLL_INTERVAL,
            DEFAULT_SETTLE_DURATION,
        )
    }

    /// Start the watched-folder service telling `activity` whenever a file is ready to import.
    pub(crate) fn start_telling(
        settings: WatchedFoldersSettings,
        index_path: Option<PathBuf>,
        activity: Arc<EngineActivity>,
    ) -> Self {
        Self::start_inner(
            settings,
            index_path,
            DEFAULT_WATCH_POLL_INTERVAL,
            DEFAULT_SETTLE_DURATION,
            Some(activity),
        )
    }

    /// Start the watched-folder service with explicit poll and settle timings (useful in tests).
    pub fn start_with_timings(
        settings: WatchedFoldersSettings,
        index_path: Option<PathBuf>,
        poll_interval: Duration,
        settle_duration: Duration,
    ) -> Self {
        Self::start_inner(settings, index_path, poll_interval, settle_duration, None)
    }

    fn start_inner(
        settings: WatchedFoldersSettings,
        index_path: Option<PathBuf>,
        poll_interval: Duration,
        settle_duration: Duration,
        activity: Option<Arc<EngineActivity>>,
    ) -> Self {
        let mut index = index_path
            .as_deref()
            .map(WatchedFolderIndex::load)
            .unwrap_or_default();

        // Snapshot initial baselines synchronously before spawning so callers/tests immediately
        // observe that pre-existing files in `import_existing = false` folders are baseline-marked.
        if settings.enabled {
            let mut changed = false;
            for folder in &settings.folders {
                if folder.enabled
                    && !folder.import_existing
                    && snapshot_folder_baseline(folder, &mut index)
                {
                    changed = true;
                }
            }
            if changed
                && let Some(ref p) = index_path
            {
                let _ = index.save_atomic(p);
            }
        }

        let shared = Arc::new((
            Mutex::new(SharedState {
                settings,
                index,
                index_path,
                in_flight: HashSet::new(),
                ready: Vec::new(),
                scan_now: None,
                pending: HashMap::new(),
                stopped: false,
                activity,
            }),
            Condvar::new(),
        ));

        let mut svc = Self {
            shared,
            poll_interval,
            settle_duration,
            thread: None,
        };
        svc.ensure_thread_running();
        svc
    }

    fn ensure_thread_running(&mut self) {
        let should_run = {
            let (lock, _) = &*self.shared;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            !guard.stopped && (guard.settings.has_active_folders() || guard.scan_now.is_some())
        };
        if !should_run || self.thread.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let poll_interval = self.poll_interval;
        let settle_duration = self.settle_duration;
        self.thread = thread::Builder::new()
            .name("zn-watched-folders".to_owned())
            .spawn(move || watcher_loop(shared, poll_interval, settle_duration))
            .ok();
    }

    /// Update watched-folder settings live without restarting Zinc.
    pub fn reconfigure(&mut self, settings: WatchedFoldersSettings) {
        let should_stop_thread = {
            let (lock, cvar) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());

            // Forget removed folders from baseline tracking.
            let active_ids: HashSet<&str> = settings.folders.iter().map(|f| f.id.as_str()).collect();
            let stale_ids: Vec<String> = st
                .index
                .initialized_folders
                .iter()
                .filter(|id| !active_ids.contains(id.as_str()))
                .cloned()
                .collect();
            let mut index_changed = false;
            for stale in stale_ids {
                st.index.forget_folder(&stale);
                index_changed = true;
            }

            if settings.enabled {
                for folder in &settings.folders {
                    if folder.enabled
                        && !folder.import_existing
                        && snapshot_folder_baseline(folder, &mut st.index)
                    {
                        index_changed = true;
                    }
                }
            }
            if index_changed {
                st.persist_index();
            }

            st.settings = settings;
            st.pending.clear();
            let has_active = st.settings.has_active_folders();
            st.stopped = !has_active;
            cvar.notify_all();
            !has_active
        };

        if should_stop_thread {
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            // Reset stopped flag so a later reconfigure(enabled=true) can restart the thread.
            let (lock, _) = &*self.shared;
            if let Ok(mut st) = lock.lock() {
                st.stopped = false;
            }
        } else {
            self.ensure_thread_running();
        }
    }

    /// Trigger an immediate scan of all enabled folders (`None`) or one specific folder (`Some(id)`).
    ///
    /// Explicit scans include files previously marked as `Baseline` (from `import_existing = false`),
    /// while still skipping files already imported (by path or SHA-256 content hash).
    pub fn trigger_scan_now(&mut self, folder_id: Option<String>) {
        {
            let (lock, cvar) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.scan_now = Some(folder_id);
            st.stopped = false;
            cvar.notify_all();
        }
        self.ensure_thread_running();
    }

    /// Returns `true` when the background watcher thread is currently active.
    pub fn is_running(&self) -> bool {
        self.thread.is_some()
    }

    /// Drain all settled, validated candidates ready for import.
    pub fn drain_candidates(&self) -> Vec<WatchedFolderCandidate> {
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut st.ready)
    }

    /// Mark a candidate as processed (`Imported` or `Duplicate`) and persist the index atomically.
    pub fn mark_processed(&self, candidate: &WatchedFolderCandidate, status: ProcessedStatus) {
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let path_key = normalize_path_key(&candidate.path);
        st.in_flight.remove(&path_key);
        st.index.record(ProcessedFileRecord {
            path: path_key,
            size: candidate.size,
            mtime_ms: candidate.mtime_ms,
            sha256: candidate.sha256.clone(),
            processed_at_ms: now_epoch_ms(),
            folder_id: candidate.folder_id.clone(),
            status,
        });
        st.persist_index();
    }

    /// Release an in-flight file path after an import failure so a future scan or edit can retry.
    pub fn mark_failed(&self, path: &Path) {
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let path_key = normalize_path_key(path);
        st.in_flight.remove(&path_key);
    }

    /// Snapshot of the persistent index (for diagnostics/tests).
    pub fn index_snapshot(&self) -> WatchedFolderIndex {
        let (lock, _) = &*self.shared;
        lock.lock()
            .map(|st| st.index.clone())
            .unwrap_or_default()
    }

    /// Stop the background watcher thread cleanly.
    pub fn stop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WatchedFolderService {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Snapshot pre-existing files in a folder as `Baseline` on first watch when `import_existing` is
/// `false`. Returns `true` if the index was modified.
#[cfg(not(target_arch = "wasm32"))]
fn snapshot_folder_baseline(
    folder: &WatchedFolderConfig,
    index: &mut WatchedFolderIndex,
) -> bool {
    if folder.id.is_empty() || folder.path.trim().is_empty() {
        return false;
    }
    if index.initialized_folders.contains(&folder.id) {
        return false;
    }
    let root = Path::new(&folder.path);
    if !root.is_dir() {
        return false;
    }
    let excluded = excluded_subfolder_path(folder);
    let existing = collect_matching_files(
        root,
        folder.recursive,
        &folder.extensions,
        excluded.as_deref(),
    );
    let now_ms = now_epoch_ms();
    for (path, size, mtime) in existing {
        let path_key = normalize_path_key(&path);
        if index.files.contains_key(&path_key) {
            continue;
        }
        index.record(ProcessedFileRecord {
            path: path_key,
            size,
            mtime_ms: mtime,
            sha256: String::new(),
            processed_at_ms: now_ms,
            folder_id: folder.id.clone(),
            status: ProcessedStatus::Baseline,
        });
    }
    index.initialized_folders.insert(folder.id.clone());
    true
}

#[cfg(not(target_arch = "wasm32"))]
fn watcher_loop(
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    poll_interval: Duration,
    settle_duration: Duration,
) {
    let (lock, cvar) = &*shared;
    loop {
        let (folders_to_scan, explicit_scan) = {
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            if st.stopped {
                break;
            }
            if st.scan_now.is_none() {
                let wait_res = match cvar.wait_timeout(st, poll_interval) {
                    Ok((g, _)) => g,
                    Err(_) => break,
                };
                st = wait_res;
                if st.stopped {
                    break;
                }
            }

            let explicit = st.scan_now.take();
            let folders: Vec<WatchedFolderConfig> = match &explicit {
                Some(Some(target_id)) => st
                    .settings
                    .folders
                    .iter()
                    .filter(|f| f.id == *target_id && !f.path.trim().is_empty())
                    .cloned()
                    .collect(),
                Some(None) => st
                    .settings
                    .folders
                    .iter()
                    .filter(|f| f.enabled && !f.path.trim().is_empty())
                    .cloned()
                    .collect(),
                None => {
                    if !st.settings.enabled {
                        Vec::new()
                    } else {
                        st.settings
                            .folders
                            .iter()
                            .filter(|f| f.enabled && !f.path.trim().is_empty())
                            .cloned()
                            .collect()
                    }
                }
            };
            (folders, explicit.is_some())
        };

        if folders_to_scan.is_empty() {
            continue;
        }

        // Perform filesystem traversal outside the mutex lock.
        type ScannedFolder = (WatchedFolderConfig, Vec<(PathBuf, u64, u64)>);
        let mut scanned: Vec<ScannedFolder> = Vec::with_capacity(folders_to_scan.len());
        for folder in folders_to_scan {
            let root = Path::new(&folder.path);
            if !root.is_dir() {
                continue;
            }
            let excluded = excluded_subfolder_path(&folder);
            let files = collect_matching_files(
                root,
                folder.recursive,
                &folder.extensions,
                excluded.as_deref(),
            );
            scanned.push((folder, files));
        }

        let now = Instant::now();
        let mut to_verify: Vec<(WatchedFolderConfig, PathBuf, u64, u64)> = Vec::new();
        {
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            if st.stopped {
                break;
            }
            let mut seen_this_tick: HashSet<PathBuf> = HashSet::new();

            for (folder, files) in &scanned {
                for (path, size, mtime) in files {
                    seen_this_tick.insert(path.clone());
                    let path_key = normalize_path_key(path);
                    if st.in_flight.contains(&path_key) {
                        continue;
                    }
                    if st
                        .index
                        .should_skip_path(&path_key, *size, *mtime, explicit_scan)
                    {
                        st.pending.remove(path);
                        continue;
                    }
                    if *size == 0 {
                        // Still empty / being created; track as unsettled.
                        st.pending.insert(
                            path.clone(),
                            PendingSettle {
                                size: 0,
                                mtime_ms: *mtime,
                                stable_since: now,
                                rejected_invalid: false,
                            },
                        );
                        continue;
                    }

                    let ready_to_verify = if explicit_scan {
                        // On explicit Scan Now, still respect settle if the file is actively
                        // growing right now, or verify immediately if it hasn't changed in the
                        // last settle window based on mtime.
                        let file_age_ms = now_epoch_ms().saturating_sub(*mtime);
                        let settle_ms = settle_duration.as_millis() as u64;
                        match st.pending.get_mut(path) {
                            Some(entry) if entry.size == *size && entry.mtime_ms == *mtime => {
                                if entry.rejected_invalid {
                                    false
                                } else {
                                    now.duration_since(entry.stable_since) >= settle_duration
                                        || file_age_ms >= settle_ms
                                }
                            }
                            Some(entry) => {
                                entry.size = *size;
                                entry.mtime_ms = *mtime;
                                entry.stable_since = now;
                                entry.rejected_invalid = false;
                                false
                            }
                            None => {
                                st.pending.insert(
                                    path.clone(),
                                    PendingSettle {
                                        size: *size,
                                        mtime_ms: *mtime,
                                        stable_since: now,
                                        rejected_invalid: false,
                                    },
                                );
                                file_age_ms >= settle_ms
                            }
                        }
                    } else {
                        match st.pending.get_mut(path) {
                            Some(entry) if entry.size == *size && entry.mtime_ms == *mtime => {
                                !entry.rejected_invalid
                                    && now.duration_since(entry.stable_since) >= settle_duration
                            }
                            Some(entry) => {
                                entry.size = *size;
                                entry.mtime_ms = *mtime;
                                entry.stable_since = now;
                                entry.rejected_invalid = false;
                                false
                            }
                            None => {
                                st.pending.insert(
                                    path.clone(),
                                    PendingSettle {
                                        size: *size,
                                        mtime_ms: *mtime,
                                        stable_since: now,
                                        rejected_invalid: false,
                                    },
                                );
                                false
                            }
                        }
                    };

                    if ready_to_verify {
                        to_verify.push((folder.clone(), path.clone(), *size, *mtime));
                    }
                }
            }

            if !explicit_scan {
                st.pending.retain(|p, _| seen_this_tick.contains(p));
            }
        }

        // Verify magic headers and compute SHA-256 hashes outside the lock.
        for (folder, path, expected_size, expected_mtime) in to_verify {
            // Re-check metadata right before hashing so a concurrent write resets settle cleanly.
            let Ok(meta_before) = fs::metadata(&path) else {
                continue;
            };
            if meta_before.len() != expected_size || mtime_ms(&meta_before) != expected_mtime {
                let mut st = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                st.pending.insert(
                    path,
                    PendingSettle {
                        size: meta_before.len(),
                        mtime_ms: mtime_ms(&meta_before),
                        stable_since: Instant::now(),
                        rejected_invalid: false,
                    },
                );
                continue;
            }

            if !has_valid_magic_header(&path) {
                let mut st = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                if let Some(entry) = st.pending.get_mut(&path)
                    && entry.size == expected_size
                    && entry.mtime_ms == expected_mtime
                {
                    entry.rejected_invalid = true;
                }
                continue;
            }

            let Ok(sha256) = sha256_file_hex(&path) else {
                continue;
            };

            // Re-check size/mtime after hashing to guarantee no mid-hash modification.
            let Ok(meta_after) = fs::metadata(&path) else {
                continue;
            };
            if meta_after.len() != expected_size || mtime_ms(&meta_after) != expected_mtime {
                continue;
            }

            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            if st.stopped {
                break;
            }
            let path_key = normalize_path_key(&path);
            if st.in_flight.contains(&path_key) {
                continue;
            }

            if st.index.is_hash_imported(&sha256) {
                // Identical content already imported earlier -> mark duplicate and persist so we
                // don't re-hash it on future ticks.
                st.pending.remove(&path);
                st.index.record(ProcessedFileRecord {
                    path: path_key,
                    size: expected_size,
                    mtime_ms: expected_mtime,
                    sha256,
                    processed_at_ms: now_epoch_ms(),
                    folder_id: folder.id.clone(),
                    status: ProcessedStatus::Duplicate,
                });
                st.persist_index();
                continue;
            }

            st.pending.remove(&path);
            st.in_flight.insert(path_key);
            st.ready.push(WatchedFolderCandidate {
                folder_id: folder.id,
                folder_path: folder.path,
                path,
                size: expected_size,
                mtime_ms: expected_mtime,
                sha256,
                collection_key: folder.collection_key,
                file_action: folder.file_action,
                auto_retrieve_metadata: folder.auto_retrieve_metadata,
            });
            if let Some(activity) = &st.activity {
                activity.tell();
            }
        }
    }
}

/// No-op watched-folder service on `wasm32` where host filesystem watching is unavailable.
#[cfg(target_arch = "wasm32")]
pub struct WatchedFolderService;

#[cfg(target_arch = "wasm32")]
impl WatchedFolderService {
    pub fn start(_settings: WatchedFoldersSettings, _index_path: Option<PathBuf>) -> Self {
        Self
    }

    pub fn start_with_timings(
        _settings: WatchedFoldersSettings,
        _index_path: Option<PathBuf>,
        _poll_interval: Duration,
        _settle_duration: Duration,
    ) -> Self {
        Self
    }

    pub fn reconfigure(&mut self, _settings: WatchedFoldersSettings) {}

    pub fn trigger_scan_now(&mut self, _folder_id: Option<String>) {}

    pub fn is_running(&self) -> bool {
        false
    }

    pub fn drain_candidates(&self) -> Vec<WatchedFolderCandidate> {
        Vec::new()
    }

    pub fn mark_processed(&self, _candidate: &WatchedFolderCandidate, _status: ProcessedStatus) {}

    pub fn mark_failed(&self, _path: &Path) {}

    pub fn index_snapshot(&self) -> WatchedFolderIndex {
        WatchedFolderIndex::default()
    }

    pub fn stop(&mut self) {}
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zn-watched-folder-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn minimal_pdf_bytes(marker: &str) -> Vec<u8> {
        format!("%PDF-1.4\n% {marker}\n1 0 obj <<>> endobj\ntrailer <<>>\n%%EOF\n").into_bytes()
    }

    fn minimal_epub_bytes(marker: &str) -> Vec<u8> {
        let mut bytes = b"PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x08\x00\x00\x00mimetype".to_vec();
        bytes.extend_from_slice(marker.as_bytes());
        bytes
    }

    fn wait_for_candidates(
        svc: &WatchedFolderService,
        expected_at_least: usize,
        timeout: Duration,
    ) -> Vec<WatchedFolderCandidate> {
        let deadline = Instant::now() + timeout;
        let mut collected = Vec::new();
        while Instant::now() < deadline {
            collected.extend(svc.drain_candidates());
            if collected.len() >= expected_at_least {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        collected
    }

    #[test]
    fn ignores_temp_partial_and_hidden_filenames() {
        let exts = default_watched_extensions();
        for ignored in [
            "paper.pdf.crdownload",
            "paper.pdf.part",
            "paper.pdf.tmp",
            "paper.pdf.download",
            "paper.crdownload",
            "~$draft.pdf",
            ".hidden.pdf",
            ".DS_Store",
            "notes.txt",
        ] {
            assert!(
                !is_supported_watched_file(Path::new(ignored), &exts),
                "expected {ignored} to be ignored"
            );
        }
        for valid in ["paper.pdf", "PAPER.PDF", "book.epub", "Book.EPUB"] {
            assert!(
                is_supported_watched_file(Path::new(valid), &exts),
                "expected {valid} to be accepted"
            );
        }
    }

    #[test]
    fn waits_for_growing_file_to_settle_and_skips_corrupt_pdf() {
        let dir = temp_dir("settle-and-corrupt");
        let index_path = dir.join("index.json");
        let watch_dir = dir.join("inbox");
        fs::create_dir_all(&watch_dir).unwrap();

        let mut folder = WatchedFolderConfig::new("f1", watch_dir.to_string_lossy().into_owned());
        folder.import_existing = true;
        let settings = WatchedFoldersSettings {
            enabled: true,
            folders: vec![folder],
        };

        let mut svc = WatchedFolderService::start_with_timings(
            settings,
            Some(index_path),
            Duration::from_millis(25),
            Duration::from_millis(600),
        );

        // 1. Corrupt/HTML file masquerading as PDF must never be queued.
        let corrupt = watch_dir.join("paywall-error.pdf");
        fs::write(&corrupt, b"<html><body>403 Forbidden</body></html>").unwrap();

        // 2. Partial browser download must never be queued.
        let partial = watch_dir.join("downloading.pdf.crdownload");
        fs::write(&partial, minimal_pdf_bytes("partial")).unwrap();

        // 3. Actively growing PDF must NOT be emitted while bytes are still being appended.
        let growing = watch_dir.join("growing.pdf");
        fs::write(&growing, b"%PDF-1.4\n% chunk 1\n").unwrap();
        for chunk in 2..=5 {
            thread::sleep(Duration::from_millis(45));
            let mut content = fs::read(&growing).unwrap();
            content.extend_from_slice(format!("% chunk {chunk}\n").as_bytes());
            fs::write(&growing, &content).unwrap();
            assert!(
                svc.drain_candidates().is_empty(),
                "file should not be emitted while still growing (chunk {chunk})"
            );
        }

        // 4. Valid EPUB should also settle and be emitted.
        let epub = watch_dir.join("handbook.epub");
        fs::write(&epub, minimal_epub_bytes("chapter-1")).unwrap();

        let candidates = wait_for_candidates(&svc, 2, Duration::from_secs(4));
        let names: Vec<String> = candidates
            .iter()
            .filter_map(|c| c.path.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .collect();
        assert_eq!(names.len(), 2, "got candidates: {names:?}");
        assert!(names.contains(&"growing.pdf".to_owned()));
        assert!(names.contains(&"handbook.epub".to_owned()));
        assert!(!names.contains(&"paywall-error.pdf".to_owned()));
        assert!(!names.contains(&"downloading.pdf.crdownload".to_owned()));

        svc.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_deduplication_persists_across_restarts_and_duplicate_copies() {
        let dir = temp_dir("dedup");
        let index_path = dir.join("index.json");
        let watch_dir = dir.join("inbox");
        fs::create_dir_all(&watch_dir).unwrap();

        let pdf_bytes = minimal_pdf_bytes("unique-paper-content-42");
        let first_pdf = watch_dir.join("paper-a.pdf");
        fs::write(&first_pdf, &pdf_bytes).unwrap();

        let mut folder = WatchedFolderConfig::new("f1", watch_dir.to_string_lossy().into_owned());
        folder.import_existing = true;
        let settings = WatchedFoldersSettings {
            enabled: true,
            folders: vec![folder],
        };

        // First run: imports paper-a.pdf and marks it Imported.
        {
            let mut svc = WatchedFolderService::start_with_timings(
                settings.clone(),
                Some(index_path.clone()),
                Duration::from_millis(20),
                Duration::from_millis(60),
            );
            let candidates = wait_for_candidates(&svc, 1, Duration::from_secs(2));
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].path, first_pdf);
            svc.mark_processed(&candidates[0], ProcessedStatus::Imported);
            svc.stop();
        }

        // Second run (simulated restart):
        // - paper-a.pdf must NOT be re-imported.
        // - paper-a-copy.pdf (different filename, identical bytes) must be deduplicated by SHA-256.
        // - paper-b.pdf (different content) MUST be imported.
        let dup_copy = watch_dir.join("paper-a-copy.pdf");
        fs::write(&dup_copy, &pdf_bytes).unwrap();
        let new_pdf = watch_dir.join("paper-b.pdf");
        fs::write(&new_pdf, minimal_pdf_bytes("second-paper-content-99")).unwrap();

        let mut svc2 = WatchedFolderService::start_with_timings(
            settings,
            Some(index_path),
            Duration::from_millis(20),
            Duration::from_millis(60),
        );
        let candidates = wait_for_candidates(&svc2, 1, Duration::from_secs(2));
        // Give an extra beat to ensure no duplicate arrives.
        thread::sleep(Duration::from_millis(180));
        let mut all = candidates;
        all.extend(svc2.drain_candidates());

        assert_eq!(all.len(), 1, "only paper-b.pdf should be emitted: {all:?}");
        assert_eq!(all[0].path, new_pdf);

        let snap = svc2.index_snapshot();
        let dup_rec = snap
            .files
            .get(&normalize_path_key(&dup_copy))
            .expect("duplicate copy should be recorded in index");
        assert_eq!(dup_rec.status, ProcessedStatus::Duplicate);

        svc2.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn baseline_skips_preexisting_until_scan_now() {
        let dir = temp_dir("baseline-scan-now");
        let index_path = dir.join("index.json");
        let watch_dir = dir.join("downloads");
        fs::create_dir_all(&watch_dir).unwrap();

        let preexisting = watch_dir.join("old-paper.pdf");
        fs::write(&preexisting, minimal_pdf_bytes("old-paper")).unwrap();

        // Default import_existing = false.
        let folder = WatchedFolderConfig::new("dl", watch_dir.to_string_lossy().into_owned());
        assert!(!folder.import_existing);
        let settings = WatchedFoldersSettings {
            enabled: true,
            folders: vec![folder],
        };

        let mut svc = WatchedFolderService::start_with_timings(
            settings,
            Some(index_path),
            Duration::from_millis(20),
            Duration::from_millis(50),
        );

        // Preexisting file must NOT be auto-imported.
        thread::sleep(Duration::from_millis(160));
        assert!(
            svc.drain_candidates().is_empty(),
            "pre-existing PDF must not be imported when import_existing is false"
        );

        // Dropping a brand-new PDF DOES auto-import.
        let fresh = watch_dir.join("new-paper.pdf");
        fs::write(&fresh, minimal_pdf_bytes("new-paper")).unwrap();
        let got_fresh = wait_for_candidates(&svc, 1, Duration::from_secs(2));
        assert_eq!(got_fresh.len(), 1);
        assert_eq!(got_fresh[0].path, fresh);
        svc.mark_processed(&got_fresh[0], ProcessedStatus::Imported);

        // Clicking Scan Now DOES pick up the baseline old-paper.pdf (and does not re-import fresh).
        svc.trigger_scan_now(Some("dl".to_owned()));
        let got_scan = wait_for_candidates(&svc, 1, Duration::from_secs(2));
        assert_eq!(got_scan.len(), 1);
        assert_eq!(got_scan[0].path, preexisting);

        svc.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recursive_vs_non_recursive_and_skips_imported_subfolder() {
        let dir = temp_dir("recursive");
        let index_path = dir.join("index.json");
        let watch_dir = dir.join("papers");
        let nested_dir = watch_dir.join("2026");
        let imported_dir = watch_dir.join("Imported");
        fs::create_dir_all(&nested_dir).unwrap();
        fs::create_dir_all(&imported_dir).unwrap();

        let top_pdf = watch_dir.join("top.pdf");
        let nested_pdf = nested_dir.join("nested.pdf");
        let already_moved_pdf = imported_dir.join("already-moved.pdf");
        fs::write(&top_pdf, minimal_pdf_bytes("top")).unwrap();
        fs::write(&nested_pdf, minimal_pdf_bytes("nested")).unwrap();
        fs::write(&already_moved_pdf, minimal_pdf_bytes("moved")).unwrap();

        // 1. Non-recursive: only top.pdf.
        let mut folder = WatchedFolderConfig::new("f1", watch_dir.to_string_lossy().into_owned());
        folder.import_existing = true;
        folder.recursive = false;
        folder.file_action = WatchedFileAction::move_to_imported();

        let mut svc = WatchedFolderService::start_with_timings(
            WatchedFoldersSettings {
                enabled: true,
                folders: vec![folder.clone()],
            },
            Some(index_path.clone()),
            Duration::from_millis(20),
            Duration::from_millis(50),
        );
        let first = wait_for_candidates(&svc, 1, Duration::from_secs(2));
        thread::sleep(Duration::from_millis(120));
        let mut first_all = first;
        first_all.extend(svc.drain_candidates());
        assert_eq!(first_all.len(), 1);
        assert_eq!(first_all[0].path, top_pdf);
        svc.mark_processed(&first_all[0], ProcessedStatus::Imported);

        // 2. Reconfigure live to recursive = true: picks up nested.pdf, STILL ignores Imported/.
        folder.recursive = true;
        svc.reconfigure(WatchedFoldersSettings {
            enabled: true,
            folders: vec![folder],
        });
        let second = wait_for_candidates(&svc, 1, Duration::from_secs(2));
        thread::sleep(Duration::from_millis(120));
        let mut second_all = second;
        second_all.extend(svc.drain_candidates());
        assert_eq!(second_all.len(), 1);
        assert_eq!(second_all[0].path, nested_pdf);

        svc.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn services_manager_toggles_watched_folder_lifecycle_live() {
        let dir = temp_dir("services-mgr-live");
        let index_path = dir.join("index.json");
        let watch_dir = dir.join("inbox");
        fs::create_dir_all(&watch_dir).unwrap();

        let mut mgr = crate::ServicesManager::new();
        assert!(!mgr.watched_folders_running());

        let folder = WatchedFolderConfig::new("f1", watch_dir.to_string_lossy().into_owned());
        mgr.configure_watched_folders(
            WatchedFoldersSettings {
                enabled: true,
                folders: vec![folder.clone()],
            },
            Some(index_path.clone()),
        );
        assert!(
            mgr.watched_folders_running(),
            "enabling a watched folder should start the watcher immediately"
        );

        // Disable live without restarting ServicesManager.
        mgr.configure_watched_folders(
            WatchedFoldersSettings {
                enabled: false,
                folders: vec![folder.clone()],
            },
            Some(index_path.clone()),
        );
        assert!(
            !mgr.watched_folders_running(),
            "disabling watched folders should stop the background thread immediately"
        );

        // Re-enable live.
        mgr.configure_watched_folders(
            WatchedFoldersSettings {
                enabled: true,
                folders: vec![folder],
            },
            Some(index_path),
        );
        assert!(
            mgr.watched_folders_running(),
            "re-enabling watched folders should restart the background thread immediately"
        );

        mgr.stop_watched_folders();
        assert!(!mgr.watched_folders_running());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_inner_knows_whom_to_tell_before_the_thread_runs() {
        let dir = temp_dir("start-telling");
        let watch_dir = dir.join("inbox");
        fs::create_dir_all(&watch_dir).unwrap();
        fs::write(watch_dir.join("first.pdf"), minimal_pdf_bytes("first")).unwrap();

        let mut folder = WatchedFolderConfig::new("f1", watch_dir.to_string_lossy().into_owned());
        folder.import_existing = true;
        let settings = WatchedFoldersSettings {
            enabled: true,
            folders: vec![folder],
        };
        let activity = Arc::new(EngineActivity::default());
        let news = Arc::new(zn_base::wake_signal::WakeSignal::default());
        activity.tell_with(Arc::clone(&news));
        let seen = news.seen();

        let mut svc = WatchedFolderService::start_inner(
            settings,
            None,
            Duration::from_millis(10),
            Duration::from_millis(20),
            Some(activity),
        );
        let candidates = wait_for_candidates(&svc, 1, Duration::from_secs(2));
        assert_eq!(candidates.len(), 1);
        assert_ne!(
            news.seen(),
            seen,
            "the watcher must tell activity as soon as the first file is ready"
        );
        svc.stop();
        let _ = fs::remove_dir_all(&dir);
    }
}
