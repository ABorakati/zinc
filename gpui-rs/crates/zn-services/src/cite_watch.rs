//! Keeps the citations of watched documents and note folders current, with or without a window.
//!
//! The desktop app and the background engine (`zinc-gpui --serve`) both run [`CiteWatchService`].
//! A lock file next to the settings lets exactly one of them do the work: the other one waits and
//! takes over when the lock is free, also after a crash.
//!
//! A note folder (an Obsidian vault, say) is walked every couple of seconds, comparing names, sizes
//! and times; files are read only when one of those changed. There is no file-event library in Zinc,
//! and a walk also works on network and cloud folders, where events do not arrive.
//!
//! What keeps notes safe:
//! - hidden files and folders (`.obsidian`, `.trash`, `.git`), symbolic links, files over
//!   [`MAX_NOTE_BYTES`] and cloud files that are not on this computer are never opened;
//! - a note is touched only after it was left alone for [`NOTE_QUIET_MS`], only when it holds a Zinc
//!   citation link or reference list, and only when the result differs
//!   ([`zn_doc_cite::refresh_note`]);
//! - the original is saved first, on the drive the note is on, and the new text is swapped in so
//!   that a save at the same moment is never lost ([`zn_doc_cite::note_write`]);
//! - when another program puts a note back to what Zinc just updated it from, Zinc stops there, so
//!   two programs never take turns rewriting a file.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use zn_doc_cite::doc_watch_service::{DocWatchConfig, DocWatchEntry};

/// A folder of Markdown notes, with everything below it, whose citations are kept current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiteFolderConfig {
    pub path: PathBuf,
    /// CSL style; empty follows the style chosen in Settings.
    #[serde(default)]
    pub style_id: String,
    #[serde(default)]
    pub paused: bool,
    /// The library the folder was added from. Another library would not know its citations.
    #[serde(default)]
    pub library: Option<PathBuf>,
}

/// Everything to watch, as saved in the preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiteWatchConfig {
    pub documents: Vec<DocWatchConfig>,
    pub folders: Vec<CiteFolderConfig>,
    pub default_style: String,
    /// The "Include URLs of paper articles" setting, which changes reference lists.
    pub include_paper_urls: bool,
}

impl CiteWatchConfig {
    /// Whether any document or folder is watched and not paused.
    pub fn is_active(&self) -> bool {
        self.documents.iter().any(|doc| !doc.paused)
            || self.folders.iter().any(|folder| !folder.paused)
    }
}

/// How a watched folder is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiteFolderStatus {
    pub path: PathBuf,
    /// Markdown notes in the folder.
    pub notes: usize,
    /// Notes with a Zinc citation link or reference list.
    pub citing: usize,
    /// Notes with something Zinc left as it is.
    pub with_problems: usize,
    /// The first few of them, as "Note.md: what is wrong".
    pub problems: Vec<String>,
    /// Why the folder cannot be watched right now.
    pub error: Option<String>,
}

/// What the service is doing, for the window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiteWatchStatus {
    /// `false` while another Zinc does the watching.
    pub active: bool,
    pub documents: Vec<DocWatchEntry>,
    pub folders: Vec<CiteFolderStatus>,
    /// Where text is that another program saved while Zinc updated a note, when it could not go
    /// back into the note.
    pub notices: Vec<String>,
    /// Why nothing at all is updated for now.
    pub stopped: Option<String>,
}

/// A watched document was brought up to date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiteDocumentUpdate {
    pub output_path: PathBuf,
    pub matched: usize,
    pub total: usize,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::tidy_originals;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{CiteWatchEngine, CiteWatchService, MAX_NOTE_BYTES};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::fs::{self, File, Metadata};
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError, mpsc};
    use std::time::{Duration, Instant, SystemTime};

    use anyhow::{Context as _, Result, bail};
    use serde_json::Value;
    use zn_cite_runtime::CiteRuntime;
    use zn_doc_cite::{
        NoteLibrary, NoteRefresh, ScanDocumentOptions, note_may_be_maintained, refresh_note,
        scan_document_bytes,
    };
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    use super::{
        CiteDocumentUpdate, CiteFolderConfig, CiteFolderStatus, CiteWatchConfig, CiteWatchStatus,
    };
    use crate::cite_items::load_citable_items;
    use crate::db_watcher::{DbStamp, snapshot_db, wal_path_for};
    use zn_doc_cite::doc_watch_service::{
        DocFileMeta, DocWatchManager, DocWatchMode, DocWatchPollEvent, NOTE_QUIET_MS,
        atomic_write_bytes, fnv1a_hash, is_markdown_path, is_note_kept_in_place, metadata_stamp,
    };
    use zn_doc_cite::note_write::{Change, NoteWriter, Replaced, is_left_behind, left_behind_in};

    /// Larger Markdown files are exports and logs, not notes.
    pub const MAX_NOTE_BYTES: u64 = 4 * 1024 * 1024;

    /// How often watched documents are looked at.
    const DOCUMENT_POLL_MS: u64 = 800;
    /// How often a folder is walked, at most.
    const WALK_MS: u64 = 2_000;
    /// A walk may take one part in this many of the time, so a huge or slow folder is walked less.
    const WALK_SHARE: u64 = 200;
    /// How long the library must be unchanged before notes are checked against it.
    const LIBRARY_QUIET_MS: u64 = 3_000;
    /// How long loaded library items are kept for the next note.
    const LIBRARY_KEEP_MS: u64 = 60_000;
    const LISTED_PROBLEMS: usize = 5;
    const IN_USE: &str = "another program has it open, so Zinc waits";
    const UNDONE: &str = "another program undid Zinc's update, so Zinc left it";
    /// How often the service looks whether the Zinc that does the watching has ended.
    const LOCK_RETRY: Duration = Duration::from_secs(2);
    /// The longest the window waits for a write or for the thread to end.
    const UI_WAIT: Duration = Duration::from_millis(400);

    // -------------------------------------------------------------------------
    // Library
    // -------------------------------------------------------------------------

    struct Library {
        path: PathBuf,
        wal_path: PathBuf,
        stamp: DbStamp,
        /// When the library file last changed, until the notes were checked against it.
        changed_ms: Option<u64>,
        items: Option<Vec<Value>>,
        used_ms: u64,
        /// Hash of the items last loaded.
        contents: Option<u64>,
        /// Hash of the items every note was checked against.
        checked: Option<u64>,
    }

    impl Library {
        fn new(path: PathBuf) -> Self {
            let wal_path = wal_path_for(&path);
            Self {
                stamp: snapshot_db(&path, &wal_path),
                path,
                wal_path,
                changed_ms: None,
                items: None,
                used_ms: 0,
                contents: None,
                checked: None,
            }
        }

        fn poll(&mut self, now_ms: u64) {
            let stamp = snapshot_db(&self.path, &self.wal_path);
            if stamp != self.stamp {
                self.stamp = stamp;
                self.changed_ms = Some(now_ms);
                self.items = None;
            } else if now_ms.saturating_sub(self.used_ms) > LIBRARY_KEEP_MS {
                self.items = None;
            }
        }

        fn items(&mut self, now_ms: u64) -> Result<&[Value]> {
            self.used_ms = now_ms;
            if self.items.is_none() {
                let path = self.path.to_string_lossy();
                // Not read-only: an item added without a citation key gets its key stored here.
                let db = RusqliteBackend::open_existing(&path)?;
                let items = load_citable_items(&db)?;
                drop(db);
                // Opening and closing a database can touch its files.
                self.stamp = snapshot_db(&self.path, &self.wal_path);
                let mut hasher = DefaultHasher::new();
                items.hash(&mut hasher);
                self.contents = Some(hasher.finish());
                self.checked = self.checked.or(self.contents);
                self.items = Some(items);
            }
            Ok(self.items.as_deref().unwrap_or_default())
        }

        /// Whether the items differ from the ones every note was checked against. Looks only once
        /// the library has settled after a change.
        fn items_changed(&mut self, now_ms: u64) -> bool {
            let settled = self
                .changed_ms
                .is_some_and(|at| now_ms.saturating_sub(at) >= LIBRARY_QUIET_MS);
            if !settled {
                return false;
            }
            self.changed_ms = None;
            // Nothing was formatted yet, so nothing can be out of date.
            if self.checked.is_none() {
                return false;
            }
            if let Err(err) = self.items(now_ms) {
                log::warn!("cite watch: cannot read the library: {err:#}");
                self.changed_ms = Some(now_ms);
                return false;
            }
            std::mem::replace(&mut self.checked, self.contents) != self.contents
        }
    }

    // -------------------------------------------------------------------------
    // Note folders
    // -------------------------------------------------------------------------

    #[derive(Default)]
    struct Note {
        stamp: (u128, u64),
        /// Last walk that saw the file.
        walk: u64,
        /// The file has to be read, once it has been left alone since this time.
        changed_ms: Option<u64>,
        maintained: bool,
        updated_from: UpdatedFrom,
        problem: Option<String>,
    }

    /// Hashes of the texts Zinc's last updates of a file started from. When the file is back at one
    /// of them, another program or another computer undid the update, and doing it again would go on
    /// forever.
    #[derive(Default)]
    struct UpdatedFrom(VecDeque<u64>);

    impl UpdatedFrom {
        fn has(&self, hash: u64) -> bool {
            self.0.contains(&hash)
        }

        fn add(&mut self, hash: u64) {
            self.0.truncate(15);
            self.0.push_front(hash);
        }
    }

    struct Folder {
        config: CiteFolderConfig,
        /// The folder belongs to a library other than the open one.
        other_library: bool,
        notes: HashMap<PathBuf, Note>,
        walks: u64,
        next_walk_ms: u64,
        error: Option<String>,
    }

    impl Folder {
        fn new(config: CiteFolderConfig, library: &Path) -> Self {
            let other_library = config
                .library
                .as_deref()
                .is_some_and(|own| !same_file(own, library));
            Self {
                error: other_library.then(|| {
                    format!(
                        "belongs to another library ({})",
                        config.library.as_deref().unwrap_or(Path::new("")).display()
                    )
                }),
                other_library,
                config,
                notes: HashMap::new(),
                walks: 0,
                next_walk_ms: 0,
            }
        }

        fn is_watched(&self) -> bool {
            !self.config.paused && !self.other_library
        }

        /// Have every note Zinc keeps current refreshed again.
        fn recheck(&mut self) {
            for note in self.notes.values_mut().filter(|note| note.maintained) {
                note.updated_from = UpdatedFrom::default();
                note.changed_ms.get_or_insert(0);
            }
            self.next_walk_ms = 0;
        }

        /// Look for new, changed and removed notes. Returns files earlier runs of Zinc left there.
        fn walk(&mut self, now_ms: u64, skip: &[PathBuf], stop: &AtomicBool) -> Vec<PathBuf> {
            let mut left_behind = Vec::new();
            let started = Instant::now();
            self.walks += 1;
            let first = self.walks == 1;
            let walk = self.walks;
            let notes = &mut self.notes;
            let walked = fs::canonicalize(&self.config.path).and_then(|root| {
                walk_notes(&root, skip, stop, &mut left_behind, &mut |path, meta| {
                    let stamp = metadata_stamp(meta);
                    let note = notes.entry(path).or_default();
                    note.walk = walk;
                    if note.stamp == stamp {
                        return;
                    }
                    note.stamp = stamp;
                    // A note nobody has touched for a while needs no waiting when Zinc starts.
                    let settled = first
                        && meta
                            .modified()
                            .ok()
                            .and_then(|at| SystemTime::now().duration_since(at).ok())
                            .is_some_and(|age| age.as_millis() >= u128::from(NOTE_QUIET_MS));
                    note.changed_ms = Some(if settled { 0 } else { now_ms });
                })
            });
            let took = started.elapsed().as_millis() as u64;
            self.next_walk_ms = now_ms + WALK_MS.max(took * WALK_SHARE);
            match walked {
                Ok(()) if stop.load(Ordering::Relaxed) => {}
                Ok(()) => {
                    self.error = None;
                    self.notes.retain(|_, note| note.walk == walk);
                }
                // A drive that is not connected: keep what is known for when it is back.
                Err(err) => self.error = Some(err.to_string()),
            }
            left_behind
        }

        /// The notes that changed and have been left alone since.
        fn due(&self, now_ms: u64) -> Vec<PathBuf> {
            self.notes
                .iter()
                .filter(|(_, note)| {
                    note.changed_ms
                        .is_some_and(|at| at == 0 || now_ms.saturating_sub(at) >= NOTE_QUIET_MS)
                })
                .map(|(path, _)| path.clone())
                .collect()
        }

        fn status(&self) -> CiteFolderStatus {
            let mut with_problem: Vec<(&PathBuf, &String)> = self
                .notes
                .iter()
                .filter_map(|(path, note)| Some((path, note.problem.as_ref()?)))
                .collect();
            with_problem.sort_unstable();
            CiteFolderStatus {
                path: self.config.path.clone(),
                notes: self.notes.len(),
                citing: self.notes.values().filter(|note| note.maintained).count(),
                with_problems: with_problem.len(),
                problems: with_problem
                    .iter()
                    .take(LISTED_PROBLEMS)
                    .map(|(path, problem)| {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        format!("{name}: {problem}")
                    })
                    .collect(),
                error: self.error.clone(),
            }
        }
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        a == b
            || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
    }

    /// Call `visit` with every Markdown file below `root`. Hidden entries, symbolic links and the
    /// files and folders in `skip` are left out; folders that cannot be read are passed over.
    /// Files that Zinc may have left there are added to `left_behind`.
    fn walk_notes(
        root: &Path,
        skip: &[PathBuf],
        stop: &AtomicBool,
        left_behind: &mut Vec<PathBuf>,
        visit: &mut dyn FnMut(PathBuf, &Metadata),
    ) -> std::io::Result<()> {
        let mut folders = Vec::new();
        let mut entries = fs::read_dir(root)?;
        loop {
            for entry in entries.flatten() {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let name = entry.file_name();
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_file() && is_left_behind(&name) {
                    left_behind.push(entry.path());
                    continue;
                }
                let wanted = kind.is_dir() || (kind.is_file() && is_markdown_path(Path::new(&name)));
                if !wanted || name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let path = entry.path();
                if skip.contains(&path) {
                    continue;
                }
                if kind.is_dir() {
                    folders.push(path);
                } else if let Ok(meta) = entry.metadata() {
                    visit(path, &meta);
                }
            }
            entries = loop {
                let Some(next) = folders.pop() else {
                    return Ok(());
                };
                if let Ok(entries) = fs::read_dir(next) {
                    break entries;
                }
            };
        }
    }

    /// Whether the contents of a file are still in the cloud: reading it would download it.
    #[cfg(windows)]
    fn is_cloud_placeholder(meta: &Metadata) -> bool {
        use std::os::windows::fs::MetadataExt as _;
        const OFFLINE: u32 = 0x1000;
        const RECALL_ON_OPEN: u32 = 0x4_0000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
    }

    #[cfg(target_os = "macos")]
    fn is_cloud_placeholder(meta: &Metadata) -> bool {
        use std::os::macos::fs::MetadataExt as _;
        const SF_DATALESS: u32 = 0x4000_0000;
        meta.st_flags() & SF_DATALESS != 0
    }

    // Linux sync clients mark such files in their name, which then does not end in `.md`.
    #[cfg(not(any(windows, target_os = "macos")))]
    fn is_cloud_placeholder(_meta: &Metadata) -> bool {
        false
    }

    enum NoteText {
        /// It changed again since it was last looked at.
        Changed,
        /// Not a note Zinc reads, with the reason when the user should know it.
        Skipped(Option<String>),
        Read(String),
    }

    fn read_note(path: &Path, stamp: (u128, u64)) -> std::io::Result<NoteText> {
        let meta = fs::metadata(path)?;
        if metadata_stamp(&meta) != stamp {
            return Ok(NoteText::Changed);
        }
        if meta.len() > MAX_NOTE_BYTES || is_cloud_placeholder(&meta) {
            return Ok(NoteText::Skipped(None));
        }
        Ok(match String::from_utf8(fs::read(path)?) {
            Ok(text) => NoteText::Read(text),
            Err(err) => {
                let cites = err.as_bytes().windows(9).any(|part| part == b"#zn-cite:");
                NoteText::Skipped(cites.then(|| "the file is not saved as UTF-8".to_owned()))
            }
        })
    }

    fn problem_text(refresh: &NoteRefresh) -> Option<String> {
        let first = refresh.problems.first()?;
        Some(match refresh.problems.len() - 1 {
            0 => first.to_string(),
            more => format!("{first} (and {more} more)"),
        })
    }

    // -------------------------------------------------------------------------
    // Engine
    // -------------------------------------------------------------------------

    /// The folders and documents that may be written to right now.
    #[derive(Clone, Default)]
    pub(super) struct Gate(Arc<GateState>);

    #[derive(Default)]
    struct GateState {
        /// Never held while a file is read or written.
        open: Mutex<HashSet<PathBuf>>,
        /// Held while a file changes.
        writing: Mutex<()>,
    }

    impl Gate {
        /// Let through what `config` watches, and nothing else. A write that is going on is waited
        /// for, so nothing `config` leaves out is touched once this returns. Only a drive that has
        /// stopped answering takes longer than [`UI_WAIT`]; the window is not held up by it.
        pub(super) fn set(&self, config: &CiteWatchConfig) {
            let documents = config.documents.iter().filter(|doc| !doc.paused);
            let folders = config.folders.iter().filter(|folder| !folder.paused);
            let open = documents
                .map(|doc| doc.source_path.clone())
                .chain(folders.map(|folder| folder.path.clone()))
                .collect();
            *self.0.open.lock().unwrap_or_else(|e| e.into_inner()) = open;
            let deadline = Instant::now() + UI_WAIT;
            while matches!(self.0.writing.try_lock(), Err(TryLockError::WouldBlock))
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn is_open(&self, path: &Path) -> bool {
            let open = self.0.open.lock().unwrap_or_else(|e| e.into_inner());
            open.contains(path)
        }

        /// Whoever changes a file of `path` holds this meanwhile.
        fn pass(&self, path: &Path) -> Option<MutexGuard<'_, ()>> {
            let writing = self.0.writing.lock().unwrap_or_else(|e| e.into_inner());
            self.is_open(path).then_some(writing)
        }
    }

    /// The work itself, driven by [`CiteWatchEngine::tick`] with an explicit clock.
    pub struct CiteWatchEngine {
        runtime: Arc<CiteRuntime>,
        library: Library,
        config: CiteWatchConfig,
        documents: DocWatchManager,
        folders: Vec<Folder>,
        next_document_ms: u64,
        documents_updated_from: HashMap<PathBuf, UpdatedFrom>,
        pub(super) writer: NoteWriter,
        /// What earlier runs left in Zinc's own folder was looked for.
        adopted: bool,
        /// There is no room for more originals.
        is_full: bool,
        pub(super) gate: Gate,
        /// Checked between files, so closing Zinc never waits for a slow drive.
        stop: Arc<AtomicBool>,
        /// Called with a note that was read and is about to be written.
        #[cfg(test)]
        pub(super) before_write: Option<Box<dyn FnMut(&Path) + Send>>,
    }

    impl CiteWatchEngine {
        /// `originals` is the folder that keeps the text of notes from before they were changed.
        pub fn new(library: PathBuf, runtime: Arc<CiteRuntime>, originals: PathBuf) -> Self {
            Self {
                runtime,
                library: Library::new(library),
                config: CiteWatchConfig::default(),
                documents: DocWatchManager::new(),
                folders: Vec::new(),
                next_document_ms: 0,
                documents_updated_from: HashMap::new(),
                writer: NoteWriter::new(originals),
                adopted: false,
                is_full: false,
                gate: Gate::default(),
                stop: Arc::new(AtomicBool::new(false)),
                #[cfg(test)]
                before_write: None,
            }
        }

        /// Watch what `config` says from now on. What stays watched keeps its state.
        pub fn configure(&mut self, config: CiteWatchConfig) {
            self.gate.set(&config);
            self.apply(config);
        }

        /// [`CiteWatchEngine::configure`] for a gate that was set when `config` was handed in, and
        /// may have been set again since.
        fn apply(&mut self, config: CiteWatchConfig) {
            let restyled = config.default_style != self.config.default_style
                || config.include_paper_urls != self.config.include_paper_urls;
            self.runtime
                .set_include_paper_urls(config.include_paper_urls);

            self.documents.restore_configs(config.documents.clone());
            for doc in &config.documents {
                let output = zn_doc_cite::default_live_cited_output_path(&doc.source_path);
                let catch_up = if is_note_kept_in_place(&doc.source_path, doc.mode) {
                    restyled || !self.config.documents.contains(doc)
                } else {
                    // Saved while nothing was watching.
                    let modified = |path: &Path| fs::metadata(path).and_then(|m| m.modified()).ok();
                    !self.config.documents.contains(doc)
                        && doc.mode == DocWatchMode::LiveCitedCopy
                        && modified(&output).is_some_and(|at| modified(&doc.source_path) > Some(at))
                };
                if catch_up {
                    self.recheck_document(&doc.source_path);
                }
                if let Some(folder) = doc.source_path.parent()
                    && !self.config.documents.contains(doc)
                {
                    for file in left_behind_in(folder) {
                        self.writer.adopt(file, 0);
                    }
                    self.writer.adopt_local(&doc.source_path, 0);
                }
            }
            for folder in &config.folders {
                self.writer.adopt_local(&folder.path, 0);
            }

            let mut old = std::mem::take(&mut self.folders);
            for folder in &config.folders {
                let known = old.iter().position(|f| {
                    f.config.path == folder.path && f.config.library == folder.library
                });
                let folder = match known {
                    Some(at) => {
                        let mut known = old.swap_remove(at);
                        if restyled || known.config.style_id != folder.style_id {
                            known.recheck();
                        }
                        known.config = folder.clone();
                        known
                    }
                    None => Folder::new(folder.clone(), &self.library.path),
                };
                self.folders.push(folder);
            }
            self.config = config;
        }

        fn recheck_document(&mut self, path: &Path) {
            self.documents_updated_from.remove(path);
            self.documents.recheck(path);
        }

        /// Scan a watched document at the next tick, without waiting for a change.
        pub fn scan_now(&mut self, path: &Path) {
            self.documents_updated_from.remove(path);
            self.documents.trigger_scan_now(path);
            self.next_document_ms = 0;
        }

        /// Do everything that is due at `now_ms`; returns the documents brought up to date.
        pub fn tick(&mut self, now_ms: u64) -> Vec<CiteDocumentUpdate> {
            if !self.adopted {
                self.adopted = true;
                self.writer.adopt_own(now_ms);
            }
            self.writer.settle(now_ms, |owner| self.gate.pass(owner));
            let today = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            self.writer.tidy(today.map_or(0, |now| now.as_secs() / (24 * 60 * 60)));
            self.is_full = self.writer.is_full();
            if self.is_full || !self.config.is_active() {
                return Vec::new();
            }
            self.library.poll(now_ms);
            if self.library.items_changed(now_ms) {
                for folder in &mut self.folders {
                    folder.recheck();
                }
                for doc in self.config.documents.clone() {
                    if is_note_kept_in_place(&doc.source_path, doc.mode) {
                        self.recheck_document(&doc.source_path);
                    }
                }
            }
            let updates = if now_ms >= self.next_document_ms {
                self.next_document_ms = now_ms + DOCUMENT_POLL_MS;
                self.scan_documents(now_ms)
            } else {
                Vec::new()
            };
            self.refresh_folders(now_ms);
            updates
        }

        /// Milliseconds until [`CiteWatchEngine::tick`] has something to do.
        fn idle_ms(&self, now_ms: u64) -> u64 {
            if self.is_full {
                return WALK_MS;
            }
            let documents = (!self.documents.is_empty()).then_some(self.next_document_ms);
            let folders = self.folders.iter().filter(|f| f.is_watched());
            folders
                .map(|folder| folder.next_walk_ms)
                .chain(documents)
                .chain(self.writer.next_ms())
                .min()
                .map_or(LIBRARY_KEEP_MS, |at| at.saturating_sub(now_ms).max(50))
        }

        pub fn status(&self) -> CiteWatchStatus {
            CiteWatchStatus {
                active: true,
                documents: self.documents.entries().to_vec(),
                folders: self.folders.iter().map(Folder::status).collect(),
                notices: self.writer.notices(),
                stopped: self.writer.why_stopped(),
            }
        }

        fn style_or_default<'s>(&'s self, style: &'s str) -> &'s str {
            match style.trim() {
                "" => &self.config.default_style,
                style => style,
            }
        }

        fn scan_documents(&mut self, now_ms: u64) -> Vec<CiteDocumentUpdate> {
            let mut updates = Vec::new();
            for event in self.documents.poll(now_ms) {
                let DocWatchPollEvent::ReadyToScan {
                    source_path,
                    output_path,
                    style_id,
                    mode,
                    source_meta,
                } = event
                else {
                    continue;
                };
                let style = self.style_or_default(&style_id).to_owned();
                match self.scan_document(&source_path, &output_path, &style, mode, now_ms) {
                    Ok(Some(done)) => {
                        self.record_scan(&source_path, source_meta, &done, now_ms);
                        if done.wrote {
                            updates.push(CiteDocumentUpdate {
                                output_path,
                                matched: done.matched,
                                total: done.total,
                            });
                        }
                    }
                    // Saved again meanwhile: the next poll sees the change.
                    Ok(None) => {}
                    Err(err) => self
                        .documents
                        .record_scan_error(&source_path, format!("{err:#}")),
                }
            }
            updates
        }

        fn record_scan(&mut self, path: &Path, meta: DocFileMeta, done: &ScannedFile, now_ms: u64) {
            self.documents
                .record_scan_success(path, meta, done.hash, done.matched, now_ms);
            if let Some(problem) = &done.problem {
                self.documents.record_scan_error(path, problem.clone());
            }
        }

        /// `None` when the document changed, or stopped being watched, while it was being formatted.
        fn scan_document(
            &mut self,
            source: &Path,
            output: &Path,
            style: &str,
            mode: DocWatchMode,
            now_ms: u64,
        ) -> Result<Option<ScannedFile>> {
            let bytes =
                fs::read(source).with_context(|| format!("failed to read {}", source.display()))?;
            let items = self.library.items(now_ms)?;
            let mut done = ScannedFile::default();
            let new = if is_note_kept_in_place(source, mode) {
                let text = std::str::from_utf8(&bytes).context("the file is not saved as UTF-8")?;
                let refresh = refresh_note(
                    &*self.runtime,
                    text,
                    &NoteLibrary::new(items).until(&self.stop),
                    style,
                )?;
                if self.stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                done.problem = problem_text(&refresh);
                done.total = refresh.citations;
                done.matched = refresh.citations.saturating_sub(refresh.problems.len());
                refresh.text.map(String::into_bytes)
            } else {
                let options = ScanDocumentOptions {
                    style_id: style.to_owned(),
                    ..ScanDocumentOptions::default()
                };
                let (new, result) =
                    scan_document_bytes(Some(source), &bytes, items, &*self.runtime, &options)?;
                done.total = result.total_clusters;
                done.matched = result.matched_clusters;
                Some(new)
            };
            let new = match new {
                Some(new) if mode == DocWatchMode::LiveCitedCopy || new != bytes => new,
                _ => {
                    done.hash = fnv1a_hash(&bytes);
                    return Ok(Some(done));
                }
            };
            let read_hash = fnv1a_hash(&bytes);
            let in_place = mode == DocWatchMode::InPlaceWhenUnlocked;
            let updated_from = self.documents_updated_from.get(source);
            if in_place && updated_from.is_some_and(|texts| texts.has(read_hash)) {
                done.hash = read_hash;
                done.problem = Some(UNDONE.to_owned());
                return Ok(Some(done));
            }
            done.wrote = true;
            done.hash = fnv1a_hash(&new);
            let permit = || self.gate.pass(source);
            let written = if in_place {
                let change = Change {
                    owner: source,
                    note: source,
                    expected: &bytes,
                    new: &new,
                    now_ms,
                };
                self.writer
                    .replace(&change, permit)
                    .map(|replaced| matches!(replaced, Replaced::Done(_)))
            } else {
                match permit() {
                    Some(_permit) => atomic_write_bytes(output, &new).map(|_| true),
                    None => Ok(false),
                }
            }
            .with_context(|| format!("failed to write {}", output.display()))?;
            if in_place && written {
                self.documents_updated_from
                    .entry(source.to_path_buf())
                    .or_default()
                    .add(read_hash);
            }
            Ok(written.then_some(done))
        }

        fn refresh_folders(&mut self, now_ms: u64) {
            let is_due = |folder: &Folder| folder.is_watched() && now_ms >= folder.next_walk_ms;
            if !self.folders.iter().any(is_due) {
                return;
            }
            let mut folders = std::mem::take(&mut self.folders);
            // A folder inside another one follows its own settings, and so does a single document.
            let roots: Vec<Option<PathBuf>> = folders
                .iter()
                .map(|f| fs::canonicalize(&f.config.path).ok())
                .collect();
            let documents: Vec<PathBuf> = self
                .documents
                .entries()
                .iter()
                .flat_map(|doc| [&doc.source_path, &doc.output_path])
                .filter_map(|path| fs::canonicalize(path).ok())
                .collect();
            let mut due = Vec::new();
            for (at, folder) in folders.iter_mut().enumerate() {
                if !is_due(folder) {
                    continue;
                }
                let mut skip = documents.clone();
                skip.extend(roots.iter().flatten().filter(|&r| Some(r) != roots[at].as_ref()).cloned());
                for file in folder.walk(now_ms, &skip, &self.stop) {
                    self.writer.adopt(file, now_ms);
                }
                due.extend(folder.due(now_ms).into_iter().map(|path| (at, path)));
            }
            // Read first: the library is loaded only when some note needs it.
            let mut texts = Vec::new();
            for (at, path) in due {
                if self.stop.load(Ordering::Relaxed) {
                    break;
                }
                let Some(note) = folders[at].notes.get_mut(&path) else {
                    continue;
                };
                note.changed_ms = None;
                note.problem = None;
                note.maintained = false;
                match read_note(&path, note.stamp) {
                    Ok(NoteText::Read(text)) if note_may_be_maintained(&text) => {
                        texts.push((at, path, text));
                    }
                    Ok(NoteText::Read(_)) => {}
                    Ok(NoteText::Changed) => note.changed_ms = Some(now_ms),
                    Ok(NoteText::Skipped(problem)) => note.problem = problem,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => note.problem = Some(err.to_string()),
                }
            }
            if !texts.is_empty() {
                self.refresh_notes(&mut folders, texts, now_ms);
            }
            self.folders = folders;
        }

        fn refresh_notes(
            &mut self,
            folders: &mut [Folder],
            texts: Vec<(usize, PathBuf, String)>,
            now_ms: u64,
        ) {
            let items = match self.library.items(now_ms) {
                Ok(items) => items,
                Err(err) => {
                    for (at, path, _) in texts {
                        folders[at].error = Some(format!("cannot read the library: {err:#}"));
                        if let Some(note) = folders[at].notes.get_mut(&path) {
                            note.changed_ms = Some(now_ms);
                        }
                    }
                    return;
                }
            };
            let library = NoteLibrary::new(items).until(&self.stop);
            for (at, path, text) in texts {
                let folder = &mut folders[at];
                let Some(note) = folder.notes.get_mut(&path) else {
                    continue;
                };
                if !self.gate.is_open(&folder.config.path) {
                    // Removed or paused: what is left is done if the folder is watched again.
                    note.changed_ms = Some(now_ms);
                    continue;
                }
                let style = match folder.config.style_id.trim() {
                    "" => &self.config.default_style,
                    style => style,
                };
                let refresh = match refresh_note(&*self.runtime, &text, &library, style) {
                    Ok(refresh) => refresh,
                    Err(err) => {
                        note.problem = Some(format!("{err:#}"));
                        continue;
                    }
                };
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                note.maintained = refresh.maintained;
                note.problem = problem_text(&refresh);
                let Some(new) = refresh.text else { continue };
                let read_hash = fnv1a_hash(text.as_bytes());
                if note.updated_from.has(read_hash) {
                    note.problem = Some(UNDONE.to_owned());
                    continue;
                }
                #[cfg(test)]
                if let Some(before_write) = &mut self.before_write {
                    before_write(&path);
                }
                let change = Change {
                    owner: &folder.config.path,
                    note: &path,
                    expected: text.as_bytes(),
                    new: new.as_bytes(),
                    now_ms,
                };
                match self.writer.replace(&change, || self.gate.pass(change.owner)) {
                    Ok(Replaced::Done(stamp)) => {
                        note.stamp = stamp;
                        note.updated_from.add(read_hash);
                    }
                    Ok(Replaced::Changed | Replaced::NotAllowed) => note.changed_ms = Some(now_ms),
                    Ok(Replaced::InUse) => {
                        note.changed_ms = Some(now_ms);
                        note.problem = Some(IN_USE.to_owned());
                    }
                    // Said once for everything ([`CiteWatchStatus::stopped`]).
                    Err(_) if self.writer.why_stopped().is_some() => note.changed_ms = Some(now_ms),
                    Err(err) => note.problem = Some(format!("cannot be updated: {err}")),
                }
            }
        }
    }

    #[derive(Default)]
    struct ScannedFile {
        hash: u64,
        matched: usize,
        total: usize,
        wrote: bool,
        problem: Option<String>,
    }

    // -------------------------------------------------------------------------
    // Service
    // -------------------------------------------------------------------------

    #[derive(Default)]
    struct Mailbox {
        config: Option<CiteWatchConfig>,
        scan_now: Vec<PathBuf>,
        updates: Vec<CiteDocumentUpdate>,
        status: CiteWatchStatus,
        /// The status changed since it was last taken.
        news: bool,
    }

    struct Shared {
        mailbox: Mutex<Mailbox>,
        wake: Condvar,
        gate: Gate,
        stop: Arc<AtomicBool>,
        activity: std::sync::OnceLock<Arc<zn_engine_ctl::engine_activity::EngineActivity>>,
    }

    impl Shared {
        fn mailbox(&self) -> MutexGuard<'_, Mailbox> {
            self.mailbox.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn publish(&self, status: CiteWatchStatus, updates: Vec<CiteDocumentUpdate>) {
            let notify = {
                let mut mailbox = self.mailbox();
                let had_updates = !updates.is_empty();
                mailbox.updates.extend(updates);
                let status_changed = mailbox.status != status;
                if status_changed {
                    mailbox.status = status;
                    mailbox.news = true;
                }
                had_updates || status_changed
            };
            if notify && let Some(activity) = self.activity.get() {
                activity.tell();
            }
        }
    }

    /// A [`CiteWatchEngine`] on its own thread, working while it holds the lock file.
    pub struct CiteWatchService {
        shared: Arc<Shared>,
        /// Closed when the thread ends.
        ended: mpsc::Receiver<()>,
    }

    impl CiteWatchService {
        pub fn start(
            library: PathBuf,
            runtime: Arc<CiteRuntime>,
            lock_path: PathBuf,
            originals: PathBuf,
            config: CiteWatchConfig,
        ) -> std::io::Result<Self> {
            let engine = CiteWatchEngine::new(library, runtime, originals);
            Self::start_engine(engine, lock_path, config)
        }

        pub(super) fn start_engine(
            mut engine: CiteWatchEngine,
            lock_path: PathBuf,
            config: CiteWatchConfig,
        ) -> std::io::Result<Self> {
            engine.gate.set(&config);
            let shared = Arc::new(Shared {
                mailbox: Mutex::new(Mailbox {
                    config: Some(config),
                    ..Mailbox::default()
                }),
                wake: Condvar::new(),
                gate: engine.gate.clone(),
                stop: Arc::clone(&engine.stop),
                activity: std::sync::OnceLock::new(),
            });
            let for_thread = Arc::clone(&shared);
            let (running, ended) = mpsc::channel();
            std::thread::Builder::new()
                .name("zn-cite-watch".to_owned())
                .spawn(move || {
                    run(&for_thread, &mut engine, &lock_path);
                    drop(engine);
                    drop(running);
                })?;
            Ok(Self { shared, ended })
        }

        /// Tells `activity` whenever watched-document status or updates change, and now, because
        /// the first ones may be there already.
        pub fn tell(&self, activity: Arc<zn_engine_ctl::engine_activity::EngineActivity>) {
            let _ = self.shared.activity.set(Arc::clone(&activity));
            activity.tell();
        }

        /// Watch what `config` says. Once this returns, nothing it leaves out is written to.
        pub fn configure(&self, config: CiteWatchConfig) {
            self.shared.gate.set(&config);
            self.shared.mailbox().config = Some(config);
            self.shared.wake.notify_all();
        }

        pub fn scan_now(&self, path: PathBuf) {
            self.shared.mailbox().scan_now.push(path);
            self.shared.wake.notify_all();
        }

        /// The status, when it changed since the last call.
        pub fn take_status(&self) -> Option<CiteWatchStatus> {
            let mut mailbox = self.shared.mailbox();
            std::mem::take(&mut mailbox.news).then(|| mailbox.status.clone())
        }

        pub fn take_updates(&self) -> Vec<CiteDocumentUpdate> {
            std::mem::take(&mut self.shared.mailbox().updates)
        }
    }

    impl Drop for CiteWatchService {
        /// Nothing is written once this returns. A thread that does not end in time, because a drive
        /// does not answer or it is formatting a large document, ends by itself later.
        fn drop(&mut self) {
            self.shared.gate.set(&CiteWatchConfig::default());
            self.shared.stop.store(true, Ordering::Relaxed);
            // Taking the lock once makes sure the thread is waiting or has yet to look at `stop`.
            drop(self.shared.mailbox());
            self.shared.wake.notify_all();
            let _ = self.ended.recv_timeout(UI_WAIT);
        }
    }

    /// Hold the lock file, or `None` while another process does. The system lets go of it when the
    /// process ends, however that happens.
    fn try_hold(path: &Path) -> Result<Option<File>> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(err)) => bail!(err),
        }
    }

    /// Look after the copies of notes from before while nothing is watched: once, on a thread of its
    /// own, unless another Zinc does the watching.
    pub(crate) fn tidy_originals(originals: PathBuf, lock_path: PathBuf) {
        if !originals.is_dir() {
            return;
        }
        let spawned = std::thread::Builder::new().name("zn-cite-tidy".to_owned()).spawn(move || {
            let Ok(Some(_lock)) = try_hold(&lock_path) else { return };
            let mut writer = NoteWriter::new(originals);
            writer.adopt_own(0);
            writer.tidy(0);
            writer.settle(u64::MAX, |_| None::<()>);
        });
        if let Err(err) = spawned {
            log::warn!("cite watch: cannot clean up: {err}");
        }
    }

    fn run(shared: &Shared, engine: &mut CiteWatchEngine, lock_path: &Path) {
        let started = Instant::now();
        let mut lock = None;
        let mut wait = Duration::ZERO;
        loop {
            let (config, scan_now) = {
                let mut mailbox = shared.mailbox();
                if !wait.is_zero() && mailbox.config.is_none() && mailbox.scan_now.is_empty() {
                    if shared.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    mailbox = shared
                        .wake
                        .wait_timeout(mailbox, wait)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                (mailbox.config.take(), std::mem::take(&mut mailbox.scan_now))
            };
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            // Both look at files, so the window must be able to use the mailbox meanwhile.
            if let Some(config) = config {
                engine.apply(config);
            }
            for path in scan_now {
                engine.scan_now(&path);
            }
            if lock.is_none() {
                lock = try_hold(lock_path).unwrap_or_else(|err| {
                    log::warn!("cite watch: cannot lock {}: {err:#}", lock_path.display());
                    None
                });
                if lock.is_none() {
                    let status = CiteWatchStatus {
                        active: false,
                        ..engine.status()
                    };
                    shared.publish(status, Vec::new());
                    wait = LOCK_RETRY;
                    continue;
                }
            }
            let now_ms = started.elapsed().as_millis() as u64;
            let updates = engine.tick(now_ms);
            shared.publish(engine.status(), updates);
            wait = Duration::from_millis(engine.idle_ms(started.elapsed().as_millis() as u64));
        }
    }
}
