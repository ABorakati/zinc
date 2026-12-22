//! Lightweight, zero-idle-overhead Watch-on-Save service for `.docx`, `.odt`, `.md`,
//! and `.rtf` document citation scanning.
//!
//! Idle polls return in O(1) with zero syscalls when no active watches exist, and active
//! watches use a `(mtime_nanos, byte_len)` `stat` fast-path so unchanged files never read
//! bytes from disk. Changes are debounced across a configurable settle window to tolerate
//! multi-step Office saves, and in-place updates defer while Word or LibreOffice lock files
//! are present while suppressing self-write echoes via `FNV-1a` content hashes.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Default settle window in milliseconds used to debounce multi-step editor saves.
pub const DEFAULT_SETTLE_MS: u64 = 400;

/// How long a Markdown file must be left alone before Zinc writes into it. Obsidian saves about
/// every two seconds while the user types, so anything shorter would write under their fingers.
pub const NOTE_QUIET_MS: u64 = 4_000;

/// Output strategy for a watched document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocWatchMode {
    /// Keeps a single live cited sibling file (`<stem> (cited).<ext>`) updated atomically
    /// on every save of the source document without creating `(cited 2)` copies or
    /// contending with Word/LibreOffice locks.
    #[default]
    LiveCitedCopy,
    /// Updates the source document atomically in place only when no Office lock file exists,
    /// deferring cleanly while Word/LibreOffice holds a lock and suppressing self-write
    /// echoes via `last_written_hash`.
    InPlaceWhenUnlocked,
}

/// Lightweight on-disk snapshot metadata used for the `stat` fast-path and echo suppression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocFileMeta {
    pub mtime_nanos: u128,
    pub byte_len: u64,
    pub content_hash: u64,
}

/// Live watch state for a single tracked document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocWatchEntry {
    pub source_path: PathBuf,
    pub output_path: PathBuf,
    pub style_id: String,
    pub mode: DocWatchMode,
    pub paused: bool,
    pub last_source_meta: Option<DocFileMeta>,
    pub last_written_hash: Option<u64>,
    pub pending_change_since_ms: Option<u64>,
    pub last_scan_citations: usize,
    pub last_scan_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// Persistable configuration subset of a [`DocWatchEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocWatchConfig {
    pub source_path: PathBuf,
    pub style_id: String,
    #[serde(default)]
    pub mode: DocWatchMode,
    #[serde(default)]
    pub paused: bool,
}

/// Actionable event emitted by [`DocWatchManager::poll`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocWatchPollEvent {
    /// A watched document changed, settled, and is ready to be scanned for citations.
    ReadyToScan {
        source_path: PathBuf,
        output_path: PathBuf,
        style_id: String,
        mode: DocWatchMode,
        source_meta: DocFileMeta,
    },
    /// An in-place watched document settled, but an Office lock file is currently held.
    SkippedLocked {
        source_path: PathBuf,
        lock_path: PathBuf,
    },
    /// A watched source file is no longer present on disk (emitted once per disappearance).
    SourceMissing { source_path: PathBuf },
}

/// Computes the 64-bit FNV-1a hash of `bytes`.
pub fn fnv1a_hash(bytes: &[u8]) -> u64 {
    fnv1a_update(FNV_OFFSET_BASIS, bytes)
}

#[inline]
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// How many numbered "(cited)" copies a scan tries before it gives up.
const MAX_CITED_COPIES: u32 = 999;

/// Returns the default sibling cited copy path `<stem> (cited).<ext>` for `source_path`.
///
/// Files without an extension map cleanly to `<stem> (cited)`.
pub fn default_live_cited_output_path(source_path: &Path) -> PathBuf {
    cited_copy_path(source_path, 1)
}

/// `<stem> (cited).<ext>` for the first copy, `<stem> (cited <copy>).<ext>` after that.
fn cited_copy_path(source_path: &Path, copy: u32) -> PathBuf {
    let mut file_name = source_path
        .file_stem()
        .map_or_else(|| OsString::from("document"), OsString::from);
    if copy > 1 {
        file_name.push(format!(" (cited {copy})"));
    } else {
        file_name.push(" (cited)");
    }
    if let Some(ext) = source_path.extension() {
        file_name.push(".");
        file_name.push(ext);
    }
    match source_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

/// Where a citation scan writes: the named output, the input itself for `in_place`, else the
/// first free "(cited)" copy next to it. The only file a scan replaces is its own input, in
/// place. Write the result with [`write_scan_output`].
pub fn scan_output_path(
    input_path: Option<&Path>,
    explicit_output: Option<&str>,
    in_place: bool,
    dry_run: bool,
) -> zn_base::error::CoreResult<Option<PathBuf>> {
    let destination = match (explicit_output.map(str::trim).filter(|s| !s.is_empty()), input_path) {
        (Some(output), _) => {
            let output = PathBuf::from(output);
            let rewrites_input = in_place && input_path == Some(output.as_path());
            if !dry_run && !rewrites_input && output.exists() {
                return Err(zn_base::error::CoreError::InvalidInput(format!(
                    "{} already exists; name another output_path, or use in_place to rewrite the input",
                    output.display()
                )));
            }
            output
        }
        (None, Some(input)) if in_place => input.to_path_buf(),
        (None, Some(input)) => (1..=MAX_CITED_COPIES)
            .map(|copy| cited_copy_path(input, copy))
            .find(|path| !path.exists())
            .ok_or_else(|| {
                zn_base::error::CoreError::InvalidInput(format!(
                    "too many cited copies of {} exist; remove some, or name an output_path",
                    input.display()
                ))
            })?,
        (None, None) => return Ok(None),
    };
    Ok(Some(destination))
}

/// Writes a scan result to the path [`scan_output_path`] gave. Without `in_place` the file
/// must still not exist, so nothing made in the meantime is overwritten.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_scan_output(dest: &Path, bytes: &[u8], in_place: bool) -> std::io::Result<()> {
    if in_place {
        return atomic_write_bytes(dest, bytes).map(|_| ());
    }
    if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        cleanup_temp_file(dest);
    }
    written
}

/// Whether `path` is a Markdown file (`.md` or `.markdown`, ignoring case).
pub fn is_markdown_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
    })
}

/// Whether a document watched in `mode` is a note Zinc refreshes inside the file itself, leaving
/// Pandoc citations as typed, instead of replacing its markers with formatted text.
pub(crate) fn is_note_kept_in_place(path: &Path, mode: DocWatchMode) -> bool {
    mode == DocWatchMode::InPlaceWhenUnlocked
        && (is_markdown_path(path)
            || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")))
}

/// Returns `true` when `path` has a supported watchable document extension
/// (`.docx`, `.odt`, `.rtf`, `.md`, `.markdown`, `.txt`, case-insensitive).
pub fn is_watchable_document_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("docx")
        || ext.eq_ignore_ascii_case("odt")
        || ext.eq_ignore_ascii_case("rtf")
        || ext.eq_ignore_ascii_case("md")
        || ext.eq_ignore_ascii_case("markdown")
        || ext.eq_ignore_ascii_case("txt")
}

fn output_path_for_mode(source_path: &Path, mode: DocWatchMode) -> PathBuf {
    match mode {
        DocWatchMode::LiveCitedCopy => default_live_cited_output_path(source_path),
        DocWatchMode::InPlaceWhenUnlocked => source_path.to_path_buf(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn metadata_stamp(meta: &std::fs::Metadata) -> (u128, u64) {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    (mtime_nanos, meta.len())
}

/// Reads file metadata (`mtime_nanos`, `byte_len`) and streams file contents in fixed 64 KiB
/// chunks into [`fnv1a_hash`] without allocating the whole document in memory.
#[cfg(not(target_arch = "wasm32"))]
pub fn stat_and_hash_file(path: &Path) -> std::io::Result<DocFileMeta> {
    use std::io::Read as _;

    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    let (mtime_nanos, byte_len) = metadata_stamp(&meta);
    let mut hash = FNV_OFFSET_BASIS;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash = fnv1a_update(hash, &buf[..n]);
    }
    Ok(DocFileMeta {
        mtime_nanos,
        byte_len,
        content_hash: hash,
    })
}

/// Checks whether a Microsoft Word or LibreOffice sibling lock file exists for `path`.
///
/// Recognizes:
/// - Microsoft Word: `~$<filename>` and (for filenames longer than 6 characters) `~$<filename[2..]>`.
/// - LibreOffice: `.~lock.<filename>#`.
#[cfg(not(target_arch = "wasm32"))]
pub fn has_office_lock_file(path: &Path) -> Option<PathBuf> {
    let file_name = path.file_name()?.to_str()?;
    let sibling = |name: String| match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    };

    let word_full = sibling(format!("~${file_name}"));
    if word_full.exists() {
        return Some(word_full);
    }

    if file_name.chars().count() > 6
        && let Some((idx, _)) = file_name.char_indices().nth(2)
    {
        let word_trimmed = sibling(format!("~${}", &file_name[idx..]));
        if word_trimmed.exists() {
            return Some(word_trimmed);
        }
    }

    let libreoffice = sibling(format!(".~lock.{file_name}#"));
    if libreoffice.exists() {
        return Some(libreoffice);
    }

    None
}

#[cfg(not(target_arch = "wasm32"))]
fn cleanup_temp_file(path: &Path) {
    if let Err(err) = std::fs::remove_file(path) {
        log::debug!(
            "doc_watch_service: failed to remove temp file {}: {err}",
            path.display()
        );
    }
}

/// Atomically writes `bytes` to `dest` via a sibling temporary file
/// (`.zinc-watch-tmp-<pid>-<counter>`) created with `create_new`, synced, closed, and renamed
/// into place, returning `fnv1a_hash(bytes)`.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_bytes(dest: &Path, bytes: &[u8]) -> std::io::Result<u64> {
    let tmp_path = write_temp_sibling(dest, bytes, None)?;
    if let Err(err) = std::fs::rename(&tmp_path, dest) {
        cleanup_temp_file(&tmp_path);
        return Err(err);
    }
    Ok(fnv1a_hash(bytes))
}

/// Atomically replaces the contents of `path`, which the caller read as `expected`, keeping its
/// permissions. Returns the new file's `(mtime_nanos, byte_len)`, or `None` without touching the
/// file when somebody else changed it since it was read.
#[cfg(not(target_arch = "wasm32"))]
pub fn replace_unchanged(
    path: &Path,
    expected: &[u8],
    bytes: &[u8],
) -> std::io::Result<Option<(u128, u64)>> {
    // Renaming over a symbolic link would replace the link and leave its target stale.
    let path = &std::fs::canonicalize(path)?;
    let permissions = std::fs::metadata(path)?.permissions();
    if permissions.readonly() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the file is read-only",
        ));
    }
    let tmp_path = write_temp_sibling(path, bytes, Some(permissions))?;
    let replaced = (|| {
        let stamp = metadata_stamp(&std::fs::metadata(&tmp_path)?);
        // The last thing before the rename, so an edit made while formatting is never lost.
        if std::fs::read(path)? != expected {
            return Ok(None);
        }
        std::fs::rename(&tmp_path, path)?;
        Ok(Some(stamp))
    })();
    if !matches!(replaced, Ok(Some(_))) {
        cleanup_temp_file(&tmp_path);
    }
    replaced
}

/// Writes and syncs `bytes` to a new temporary file next to `dest`, with `permissions` if given.
#[cfg(not(target_arch = "wasm32"))]
fn write_temp_sibling(
    dest: &Path,
    bytes: &[u8],
    permissions: Option<std::fs::Permissions>,
) -> std::io::Result<PathBuf> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let dir = dest
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;

    let tmp_path = dir.join(format!(
        ".zinc-watch-tmp-{}-{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;

    let write_res = (|| -> std::io::Result<()> {
        // Before the contents, so a private file is never readable by others.
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);

    if let Err(err) = write_res {
        cleanup_temp_file(&tmp_path);
        return Err(err);
    }
    Ok(tmp_path)
}

/// Manages a collection of watched documents and polls them for settled save events.
#[derive(Debug, Clone)]
pub struct DocWatchManager {
    entries: Vec<DocWatchEntry>,
    settle_ms: u64,
    #[cfg(not(target_arch = "wasm32"))]
    force_scan: HashSet<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    missing_reported: HashSet<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    pending_observed: HashMap<PathBuf, DocFileMeta>,
}

impl Default for DocWatchManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DocWatchManager {
    /// Creates an empty [`DocWatchManager`] using [`DEFAULT_SETTLE_MS`].
    pub fn new() -> Self {
        Self::with_settle_ms(DEFAULT_SETTLE_MS)
    }

    /// Creates an empty [`DocWatchManager`] with a custom debounce settle window in milliseconds.
    pub fn with_settle_ms(settle_ms: u64) -> Self {
        Self {
            entries: Vec::new(),
            settle_ms,
            #[cfg(not(target_arch = "wasm32"))]
            force_scan: HashSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            missing_reported: HashSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            pending_observed: HashMap::new(),
        }
    }

    /// Returns the configured settle window in milliseconds.
    pub fn settle_ms(&self) -> u64 {
        self.settle_ms
    }

    /// Returns `true` when no documents are currently watched.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a slice of all tracked watch entries.
    pub fn entries(&self) -> &[DocWatchEntry] {
        &self.entries
    }

    /// Starts watching `source_path` with `style_id` and `mode`, replacing any existing watch
    /// for the same path.
    ///
    /// On native targets, captures initial file metadata if the file exists so adding a watch
    /// does not trigger a spurious scan until the next save (call [`Self::trigger_scan_now`]
    /// to request an immediate scan).
    pub fn watch(
        &mut self,
        source_path: PathBuf,
        style_id: String,
        mode: DocWatchMode,
    ) -> &DocWatchEntry {
        #[cfg(not(target_arch = "wasm32"))]
        let last_source_meta = stat_and_hash_file(&source_path).ok();
        #[cfg(target_arch = "wasm32")]
        let last_source_meta = None;

        #[cfg(not(target_arch = "wasm32"))]
        {
            self.force_scan.remove(&source_path);
            self.missing_reported.remove(&source_path);
            self.pending_observed.remove(&source_path);
        }

        let output_path = output_path_for_mode(&source_path, mode);
        let entry = DocWatchEntry {
            source_path,
            output_path,
            style_id,
            mode,
            paused: false,
            last_source_meta,
            last_written_hash: None,
            pending_change_since_ms: None,
            last_scan_citations: 0,
            last_scan_ms: None,
            last_error: None,
        };

        if let Some(idx) = self
            .entries
            .iter()
            .position(|existing| existing.source_path == entry.source_path)
        {
            self.entries[idx] = entry;
            &self.entries[idx]
        } else {
            let idx = self.entries.len();
            self.entries.push(entry);
            &self.entries[idx]
        }
    }

    /// Requests an immediate scan of `source_path` on the next poll, bypassing the
    /// unchanged-stat fast-path and settle window.
    pub fn trigger_scan_now(&mut self, source_path: &Path) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.source_path == source_path)
            {
                entry.pending_change_since_ms = None;
                self.pending_observed.remove(source_path);
                self.force_scan.insert(source_path.to_path_buf());
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = source_path;
        }
    }

    /// Treats `source_path` as changed, also when Zinc wrote it last, so the next polls scan it
    /// once it has settled.
    pub fn recheck(&mut self, source_path: &Path) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == source_path)
        {
            entry.last_source_meta = None;
            entry.last_written_hash = None;
        }
    }

    /// Stops watching `source_path`. Returns `true` if a matching entry was removed.
    pub fn unwatch(&mut self, source_path: &Path) -> bool {
        let Some(idx) = self
            .entries
            .iter()
            .position(|entry| entry.source_path == source_path)
        else {
            return false;
        };
        self.entries.remove(idx);
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.force_scan.remove(source_path);
            self.missing_reported.remove(source_path);
            self.pending_observed.remove(source_path);
        }
        true
    }

    /// Pauses or resumes watching `source_path`. Returns `true` if the entry was found.
    pub fn set_paused(&mut self, source_path: &Path, paused: bool) -> bool {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == source_path)
        else {
            return false;
        };
        entry.paused = paused;
        true
    }

    /// Updates the CSL style ID for `source_path`. Returns `true` if the entry was found.
    pub fn set_style(&mut self, source_path: &Path, style_id: String) -> bool {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == source_path)
        else {
            return false;
        };
        entry.style_id = style_id;
        true
    }

    /// Updates the watch mode and derived `output_path` for `source_path`. Returns `true` if found.
    pub fn set_mode(&mut self, source_path: &Path, mode: DocWatchMode) -> bool {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == source_path)
        else {
            return false;
        };
        entry.mode = mode;
        entry.output_path = output_path_for_mode(&entry.source_path, mode);
        true
    }

    /// Exports the persistable configuration subset for every tracked document.
    pub fn configs(&self) -> Vec<DocWatchConfig> {
        self.entries
            .iter()
            .map(|entry| DocWatchConfig {
                source_path: entry.source_path.clone(),
                style_id: entry.style_id.clone(),
                mode: entry.mode,
                paused: entry.paused,
            })
            .collect()
    }

    /// Makes the active watches match the persisted `configs`. Watches that stay keep their state.
    pub fn restore_configs(&mut self, configs: Vec<DocWatchConfig>) {
        let gone: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|entry| configs.iter().all(|c| c.source_path != entry.source_path))
            .map(|entry| entry.source_path.clone())
            .collect();
        for path in gone {
            self.unwatch(&path);
        }
        for cfg in configs {
            let known = self
                .entries
                .iter()
                .find(|entry| entry.source_path == cfg.source_path);
            match known {
                Some(entry) => {
                    if entry.mode != cfg.mode {
                        self.set_mode(&cfg.source_path, cfg.mode);
                    }
                    self.set_style(&cfg.source_path, cfg.style_id);
                }
                None => {
                    self.watch(cfg.source_path.clone(), cfg.style_id, cfg.mode);
                }
            }
            self.set_paused(&cfg.source_path, cfg.paused);
        }
    }

    /// Polls all active watches at timestamp `now_ms` and returns any actionable events.
    ///
    /// Returns immediately in O(1) with zero filesystem syscalls when there are no entries
    /// or every entry is paused.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll(&mut self, now_ms: u64) -> Vec<DocWatchPollEvent> {
        if self.entries.is_empty() || self.entries.iter().all(|entry| entry.paused) {
            return Vec::new();
        }

        let mut events = Vec::new();

        for entry in &mut self.entries {
            if entry.paused {
                continue;
            }

            let fs_meta = match std::fs::metadata(&entry.source_path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    entry.pending_change_since_ms = None;
                    self.pending_observed.remove(&entry.source_path);
                    self.force_scan.remove(&entry.source_path);
                    if self.missing_reported.insert(entry.source_path.clone()) {
                        events.push(DocWatchPollEvent::SourceMissing {
                            source_path: entry.source_path.clone(),
                        });
                    }
                    continue;
                }
                Err(err) => {
                    entry.last_error = Some(err.to_string());
                    continue;
                }
            };

            self.missing_reported.remove(&entry.source_path);
            let (mtime_nanos, byte_len) = metadata_stamp(&fs_meta);
            let force = self.force_scan.contains(&entry.source_path);

            let stat_matches_last = entry
                .last_source_meta
                .as_ref()
                .is_some_and(|m| m.mtime_nanos == mtime_nanos && m.byte_len == byte_len);

            if !force && stat_matches_last && entry.pending_change_since_ms.is_none() {
                continue;
            }

            let observed_meta = if force {
                None
            } else {
                self.pending_observed
                    .get(&entry.source_path)
                    .copied()
                    .filter(|m| m.mtime_nanos == mtime_nanos && m.byte_len == byte_len)
            };
            let observed_unchanged = observed_meta.is_some();

            let current_meta = if let Some(meta) = observed_meta {
                meta
            } else {
                let bytes = match std::fs::read(&entry.source_path) {
                    Ok(bytes) => bytes,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        entry.pending_change_since_ms = None;
                        self.pending_observed.remove(&entry.source_path);
                        self.force_scan.remove(&entry.source_path);
                        if self.missing_reported.insert(entry.source_path.clone()) {
                            events.push(DocWatchPollEvent::SourceMissing {
                                source_path: entry.source_path.clone(),
                            });
                        }
                        continue;
                    }
                    Err(err) => {
                        entry.last_error = Some(err.to_string());
                        continue;
                    }
                };
                DocFileMeta {
                    mtime_nanos,
                    byte_len,
                    content_hash: fnv1a_hash(&bytes),
                }
            };

            if !force {
                if entry.mode == DocWatchMode::InPlaceWhenUnlocked
                    && entry.last_written_hash == Some(current_meta.content_hash)
                {
                    entry.last_source_meta = Some(current_meta);
                    entry.pending_change_since_ms = None;
                    self.pending_observed.remove(&entry.source_path);
                    continue;
                }

                if entry
                    .last_source_meta
                    .as_ref()
                    .is_some_and(|m| m.content_hash == current_meta.content_hash)
                {
                    entry.last_source_meta = Some(current_meta);
                    entry.pending_change_since_ms = None;
                    self.pending_observed.remove(&entry.source_path);
                    continue;
                }

                let change_started = match (entry.pending_change_since_ms, observed_unchanged) {
                    (Some(since), true) => since,
                    _ => {
                        entry.pending_change_since_ms = Some(now_ms);
                        self.pending_observed
                            .insert(entry.source_path.clone(), current_meta);
                        now_ms
                    }
                };

                let settle_ms = if is_note_kept_in_place(&entry.source_path, entry.mode) {
                    self.settle_ms.max(NOTE_QUIET_MS)
                } else {
                    self.settle_ms
                };
                if now_ms.saturating_sub(change_started) < settle_ms {
                    continue;
                }
            }

            if entry.mode == DocWatchMode::InPlaceWhenUnlocked
                && let Some(lock_path) = has_office_lock_file(&entry.source_path)
            {
                if entry.pending_change_since_ms.is_none() && !force {
                    entry.pending_change_since_ms = Some(now_ms);
                }
                self.pending_observed
                    .insert(entry.source_path.clone(), current_meta);
                events.push(DocWatchPollEvent::SkippedLocked {
                    source_path: entry.source_path.clone(),
                    lock_path,
                });
                continue;
            }

            entry.pending_change_since_ms = None;
            self.pending_observed.remove(&entry.source_path);
            self.force_scan.remove(&entry.source_path);
            events.push(DocWatchPollEvent::ReadyToScan {
                source_path: entry.source_path.clone(),
                output_path: entry.output_path.clone(),
                style_id: entry.style_id.clone(),
                mode: entry.mode,
                source_meta: current_meta,
            });
        }

        events
    }

    /// Records a completed scan for `source_path`, updating its baseline metadata,
    /// self-write echo hash, citation count, timestamp, and clearing any previous error.
    pub fn record_scan_success(
        &mut self,
        source_path: &Path,
        source_meta: DocFileMeta,
        written_hash: u64,
        citation_count: usize,
        now_ms: u64,
    ) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == source_path)
        {
            entry.last_source_meta = Some(source_meta);
            entry.last_written_hash = Some(written_hash);
            entry.pending_change_since_ms = None;
            entry.last_scan_citations = citation_count;
            entry.last_scan_ms = Some(now_ms);
            entry.last_error = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pending_observed.remove(source_path);
            self.force_scan.remove(source_path);
            self.missing_reported.remove(source_path);
        }
    }

    /// Records a scan failure for `source_path`.
    pub fn record_scan_error(&mut self, source_path: &Path, error: String) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source_path == source_path)
        {
            entry.last_error = Some(error);
            entry.pending_change_since_ms = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pending_observed.remove(source_path);
            self.force_scan.remove(source_path);
        }
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "zn-doc-watch-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_second_scan_takes_the_next_free_name_and_overwrites_nothing() {
        let dir = TempDir::new();
        let input = dir.file("paper.md");
        fs::write(&input, "source").unwrap();
        let next = || {
            scan_output_path(Some(&input), None, false, false)
                .expect("a free name")
                .expect("a destination")
        };
        for name in ["paper (cited).md", "paper (cited 2).md", "paper (cited 3).md"] {
            let dest = next();
            assert_eq!(dest, dir.file(name));
            write_scan_output(&dest, name.as_bytes(), false).expect("write");
        }
        let first = dir.file("paper (cited).md");
        assert!(write_scan_output(&first, b"other", false).is_err());
        assert_eq!(fs::read_to_string(&first).unwrap(), "paper (cited).md");
        // a named output that exists is refused, in place too unless it is the input
        let named = first.to_string_lossy();
        assert!(scan_output_path(Some(&input), Some(&*named), true, false).is_err());
        let own = input.to_string_lossy();
        assert!(scan_output_path(Some(&input), Some(&*own), true, false).is_ok());
    }

    #[test]
    fn live_cited_output_path_and_extensions() {
        assert_eq!(
            default_live_cited_output_path(Path::new("/papers/manuscript.docx")),
            PathBuf::from("/papers/manuscript (cited).docx")
        );
        assert_eq!(
            default_live_cited_output_path(Path::new("notes.v2.md")),
            PathBuf::from("notes.v2 (cited).md")
        );
        assert_eq!(
            default_live_cited_output_path(Path::new("/papers/draft")),
            PathBuf::from("/papers/draft (cited)")
        );
        assert_eq!(
            default_live_cited_output_path(Path::new("draft")),
            PathBuf::from("draft (cited)")
        );

        for ok in [
            "a.docx",
            "A.DOCX",
            "b.odt",
            "B.Odt",
            "c.rtf",
            "C.RTF",
            "d.md",
            "D.MD",
            "e.markdown",
            "E.MARKDOWN",
            "f.txt",
            "F.TXT",
        ] {
            assert!(
                is_watchable_document_path(Path::new(ok)),
                "expected watchable: {ok}"
            );
        }

        for nope in ["paper.pdf", "refs.bib", "lib.rs", "no_extension", ".hidden"] {
            assert!(
                !is_watchable_document_path(Path::new(nope)),
                "expected not watchable: {nope}"
            );
        }
    }

    #[test]
    fn office_lock_file_detection_word_and_libreoffice() {
        let dir = TempDir::new();

        // Short Word filename (<= 6 chars): only `~$<filename>` applies.
        let short_doc = dir.file("a.docx");
        fs::write(&short_doc, b"short").expect("write short doc");
        assert_eq!(has_office_lock_file(&short_doc), None);

        let short_lock = dir.file("~$a.docx");
        fs::write(&short_lock, b"lock").expect("write short Word lock");
        assert_eq!(has_office_lock_file(&short_doc), Some(short_lock.clone()));
        fs::remove_file(&short_lock).expect("remove short Word lock");
        assert_eq!(has_office_lock_file(&short_doc), None);

        // Long Word filename (> 6 chars): detects both `~$<filename>` and `~$<filename[2..]>`.
        let long_doc = dir.file("manuscript.docx");
        fs::write(&long_doc, b"long").expect("write long doc");
        assert_eq!(has_office_lock_file(&long_doc), None);

        let trimmed_lock = dir.file("~$nuscript.docx");
        fs::write(&trimmed_lock, b"lock").expect("write trimmed Word lock");
        assert_eq!(has_office_lock_file(&long_doc), Some(trimmed_lock.clone()));
        fs::remove_file(&trimmed_lock).expect("remove trimmed Word lock");
        assert_eq!(has_office_lock_file(&long_doc), None);

        let full_lock = dir.file("~$manuscript.docx");
        fs::write(&full_lock, b"lock").expect("write full Word lock");
        assert_eq!(has_office_lock_file(&long_doc), Some(full_lock.clone()));
        fs::remove_file(&full_lock).expect("remove full Word lock");

        // LibreOffice lock file: `.~lock.<filename>#`.
        let odt_doc = dir.file("thesis.odt");
        fs::write(&odt_doc, b"odt").expect("write odt doc");
        assert_eq!(has_office_lock_file(&odt_doc), None);

        let lo_lock = dir.file(".~lock.thesis.odt#");
        fs::write(&lo_lock, b"lock").expect("write LibreOffice lock");
        assert_eq!(has_office_lock_file(&odt_doc), Some(lo_lock.clone()));
        fs::remove_file(&lo_lock).expect("remove LibreOffice lock");
        assert_eq!(has_office_lock_file(&odt_doc), None);
    }

    #[test]
    fn poll_debounces_settle_window_and_emits_ready() {
        let dir = TempDir::new();
        let doc = dir.file("chapter1.md");
        fs::write(&doc, b"Initial draft.").expect("write initial doc");

        let mut manager = DocWatchManager::new();
        assert!(manager.is_empty());
        assert!(manager.poll(0).is_empty());

        let expected_output = default_live_cited_output_path(&doc);
        let entry = manager.watch(doc.clone(), "apa".to_owned(), DocWatchMode::LiveCitedCopy);
        assert_eq!(entry.output_path, expected_output);
        assert!(entry.last_source_meta.is_some());

        // Watching an existing file must not spurious-fire before a save occurs.
        assert!(manager.poll(100).is_empty());

        // Modify file with a distinct byte length so stat detects it deterministically.
        let edited = b"Initial draft with citation [@smith2020].";
        fs::write(&doc, edited).expect("write edited doc");

        // First poll starts the settle window.
        assert!(manager.poll(1_000).is_empty());
        assert_eq!(manager.entries()[0].pending_change_since_ms, Some(1_000));

        // Still inside DEFAULT_SETTLE_MS (400 ms).
        assert!(manager.poll(1_399).is_empty());

        // Once settled, poll emits ReadyToScan and clears pending_change_since_ms.
        let events = manager.poll(1_400);
        assert_eq!(events.len(), 1);
        let source_meta = match &events[0] {
            DocWatchPollEvent::ReadyToScan {
                source_path,
                output_path,
                style_id,
                mode,
                source_meta,
            } => {
                assert_eq!(source_path, &doc);
                assert_eq!(output_path, &expected_output);
                assert_eq!(style_id, "apa");
                assert_eq!(*mode, DocWatchMode::LiveCitedCopy);
                assert_eq!(source_meta.content_hash, fnv1a_hash(edited));
                *source_meta
            }
            other => panic!("expected ReadyToScan, got {other:?}"),
        };
        assert_eq!(manager.entries()[0].pending_change_since_ms, None);

        // Recording success updates baseline so subsequent polls return empty.
        let written_hash = fnv1a_hash(b"Initial draft with citation (Smith, 2020).");
        manager.record_scan_success(&doc, source_meta, written_hash, 1, 1_410);
        assert_eq!(manager.entries()[0].last_scan_citations, 1);
        assert_eq!(manager.entries()[0].last_scan_ms, Some(1_410));
        assert_eq!(manager.entries()[0].last_error, None);
        assert!(manager.poll(2_000).is_empty());

        // trigger_scan_now bypasses unchanged stat and settle window.
        manager.trigger_scan_now(&doc);
        let forced = manager.poll(2_010);
        assert_eq!(forced.len(), 1);
        assert!(matches!(forced[0], DocWatchPollEvent::ReadyToScan { .. }));

        // Removing the source emits SourceMissing exactly once (no per-tick spam).
        fs::remove_file(&doc).expect("remove source doc");
        let missing = manager.poll(3_000);
        assert_eq!(
            missing,
            vec![DocWatchPollEvent::SourceMissing {
                source_path: doc.clone()
            }]
        );
        assert!(manager.poll(3_500).is_empty());
    }

    #[test]
    fn in_place_mode_defers_while_locked_and_suppresses_self_write_echo() {
        let dir = TempDir::new();
        let doc = dir.file("report.docx");
        fs::write(&doc, b"v1 report").expect("write initial report");

        let mut manager = DocWatchManager::with_settle_ms(200);
        let entry = manager.watch(
            doc.clone(),
            "ieee".to_owned(),
            DocWatchMode::InPlaceWhenUnlocked,
        );
        assert_eq!(entry.output_path, doc);

        // Simulate Microsoft Word holding a lock file while saving an edit.
        let lock_path = dir.file("~$port.docx");
        fs::write(&lock_path, b"word lock").expect("write Word lock");
        let user_edit = b"v2 report with [1] placeholder citation";
        fs::write(&doc, user_edit).expect("write user edit");

        // First poll starts settle window.
        assert!(manager.poll(1_000).is_empty());

        // Settled, but locked -> SkippedLocked, keeping pending change alive.
        let locked_events = manager.poll(1_200);
        assert_eq!(
            locked_events,
            vec![DocWatchPollEvent::SkippedLocked {
                source_path: doc.clone(),
                lock_path: lock_path.clone(),
            }]
        );
        assert!(manager.entries()[0].pending_change_since_ms.is_some());

        // User closes Word (lock file disappears) -> next poll immediately emits ReadyToScan.
        fs::remove_file(&lock_path).expect("remove Word lock");
        let ready_events = manager.poll(1_250);
        assert_eq!(ready_events.len(), 1);
        let source_meta = match &ready_events[0] {
            DocWatchPollEvent::ReadyToScan {
                source_path,
                output_path,
                style_id,
                mode,
                source_meta,
            } => {
                assert_eq!(source_path, &doc);
                assert_eq!(output_path, &doc);
                assert_eq!(style_id, "ieee");
                assert_eq!(*mode, DocWatchMode::InPlaceWhenUnlocked);
                *source_meta
            }
            other => panic!("expected ReadyToScan after unlock, got {other:?}"),
        };

        // Atomically overwrite source in place with cited bytes of a different length.
        let cited_bytes = b"v2 report with formatted IEEE citation [1] and full reference list.";
        let written_hash = atomic_write_bytes(&doc, cited_bytes).expect("atomic in-place write");
        manager.record_scan_success(&doc, source_meta, written_hash, 1, 1_260);

        // Next poll observes the self-written bytes and suppresses the echo completely.
        assert!(manager.poll(1_500).is_empty());
        assert_eq!(
            manager.entries()[0]
                .last_source_meta
                .map(|m| m.content_hash),
            Some(written_hash)
        );
        assert!(manager.poll(2_000).is_empty());
    }

    #[test]
    fn atomic_write_bytes_replaces_existing_file_cleanly() {
        let dir = TempDir::new();
        let target = dir.file("output.rtf");
        fs::write(&target, b"old rtf content").expect("write existing target");

        let payload = b"{\\rtf1\\ansi updated cited document}";
        let hash = atomic_write_bytes(&target, payload).expect("atomic_write_bytes");
        assert_eq!(hash, fnv1a_hash(payload));
        assert_eq!(fs::read(&target).expect("read replaced target"), payload);

        // Ensure no leftover temporary files remain in the directory.
        let remaining: Vec<String> = fs::read_dir(&dir.0)
            .expect("read temp dir")
            .filter_map(|res| res.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(remaining, vec!["output.rtf".to_owned()]);
    }

    #[test]
    fn configs_round_trip_serde() {
        let dir = TempDir::new();
        let first = dir.file("paper.docx");
        let second = dir.file("notes.md");

        let mut manager = DocWatchManager::new();
        manager.watch(first.clone(), "apa".to_owned(), DocWatchMode::LiveCitedCopy);
        manager.watch(
            second.clone(),
            "chicago-author-date".to_owned(),
            DocWatchMode::InPlaceWhenUnlocked,
        );
        assert!(manager.set_paused(&second, true));

        let configs = manager.configs();
        assert_eq!(configs.len(), 2);

        let json = serde_json::to_string(&configs).expect("serialize configs");
        assert!(json.contains("\"live_cited_copy\""));
        assert!(json.contains("\"in_place_when_unlocked\""));

        let decoded: Vec<DocWatchConfig> =
            serde_json::from_str(&json).expect("deserialize configs");
        assert_eq!(decoded, configs);

        let mut restored = DocWatchManager::new();
        restored.restore_configs(decoded);
        assert_eq!(restored.configs(), configs);
        assert_eq!(restored.entries().len(), 2);
        assert!(!restored.entries()[0].paused);
        assert_eq!(
            restored.entries()[0].output_path,
            default_live_cited_output_path(&first)
        );
        assert!(restored.entries()[1].paused);
        assert_eq!(restored.entries()[1].output_path, second);
    }
}
