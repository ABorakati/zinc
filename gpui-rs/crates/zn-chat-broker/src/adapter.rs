//! Real scoped Zinc library read and approval-commit adapters backed by
//! `zn-db`, `zn-search`, and `zn-ops`.
//!
//! Security & concurrency guarantees:
//! - **Single live connection**: The broker never opens a second writable
//!   SQLite connection to a live library. All reads and approved commits run
//!   through the host's [`LibraryExecutor`].
//! - **Atomic version-checked commits**: `commit_proposal` verifies resource
//!   existence, scope ownership, library writability, and the authoritative
//!   [`ResourceVersion`] inside the same [`LibraryExecutor::with_backend`] call
//!   that executes the write through `zn-ops::changes::run_batch` or `zn-db`.
//! - **Zero path leakage**: Resolved local attachment paths stay strictly
//!   inside host-only [`PdfBackend`] calls and never enter projections.
//! - **No production mocks**: When no optional [`PdfBackend`] is attached,
//!   `pdf_inspect` falls back to real `\x0c`-paginated `fulltext` rows when
//!   indexed and fails honestly with [`HostError::Unavailable`] otherwise;
//!   `pdf_render_page` fails honestly with [`HostError::Unavailable`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::catch_unwind;
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::format_iso_utc;
use zn_db::db::annotations::{get_annotations, new_annotation_key, upsert_annotations_at};
use zn_db::db::attachments::{
    FILE_NAME_COLUMN, is_agent_file, is_new_agent_file_in_group, row_file_name,
    get_attachment_with_base, pick_primary, resolve_stored_path_with_base,
};
use zn_db::db::items::get_item_detail_with;
use zn_db::db::libraries::{assert_item_writable, assert_writable, library_of_item};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_ops::changes::{BatchChange, BatchError, BatchOptions, run_batch};
use zn_search::search::fts::{SearchHit, index_item};
use zn_search::search::query::{MatchedIn, SNIPPET_SQL, parse_query, term_to_fts};
use zn_search::semantic::simd::{ChunkMeta, VectorArena, quantize_i8_256};
use zn_search::semantic::store::fuse_rrf;
use zn_search::semantic::{EMBED_DIM, LEXICAL_HASH_MODEL};

use crate::evidence::{EvidenceRef, annotation_page_number, split_fulltext_pages};
use crate::host::{
    AnnotationProjection, AnnotationsProjection, AttachmentSummaryProjection, CommitOutcome,
    CommitRequest, CreatorProjection, FulltextProjection, HostCommitPort, HostError,
    HostReadOutput, HostReadPort, ItemProjection, LibraryKeys, MappedPassageLines, NoteSummaryProjection,
    PaperFigureProjection, PaperFindHitProjection, PaperFindProjection, PaperReadProjection,
    PassageHitProjection, PassagesSearchProjection, PdfInspectProjection, PdfPageImageProjection,
    PlaceRequest, ReadPaperRequest, ResolvedResource, ResourceLookup, ScopedReadRequest,
    SearchHitKind, SpeechPlace,
    SearchHitProjection, SearchProjection,
};
use crate::proposal::ProposalAction;
use crate::scope::{AttachmentKey, ItemKey, LibraryId, ResourceTarget, ResourceVersion};

/// Maximum characters returned per note summary inside `get_item`.
pub const MAX_NOTE_SUMMARY_CHARS: usize = 4_000;

/// Extract `(title, preview_text)` from a note's HTML body using `zn-notes`.
///
/// The returned preview text is bounded to `max_chars` Unicode scalar values.
pub fn format_note_preview(html: &str, max_chars: usize) -> (Option<String>, String) {
    let (plain, raw_title) = zn_notes::note_plain_text_and_title(html);
    let title = (!raw_title.trim().is_empty()).then(|| raw_title.trim().to_owned());
    let collapsed = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let preview = if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let head: String = collapsed.chars().take(max_chars).collect();
        format!("{head}…")
    };
    (title, preview)
}

fn format_note_markdown_and_title(html: &str) -> (String, Option<String>) {
    let md = zn_notes::html_to_markdown(html);
    let (_, raw_title) = zn_notes::note_plain_text_and_title(html);
    let title = (!raw_title.trim().is_empty()).then(|| raw_title.trim().to_owned());
    (md, title)
}

fn clip_note_summary(text: &str, max_chars: usize) -> (String, u64, bool) {
    let total_chars = text.chars().count() as u64;
    if total_chars <= max_chars as u64 {
        (text.to_owned(), total_chars, false)
    } else {
        (text.chars().take(max_chars).collect(), total_chars, true)
    }
}

fn is_excluded_metadata_field(key: &str) -> bool {
    matches!(
        key,
        "itemType"
            | "title"
            | "creators"
            | "date"
            | "publicationTitle"
            | "DOI"
            | "abstractNote"
            | "url"
            | "tags"
            | "note"
            | "attachments"
            | "notes"
            | "key"
            | "version"
            | "deleted"
            | "parentItem"
            | "libraryID"
            | "libraryId"
            | "collections"
            | "relations"
            | "dateAdded"
            | "dateModified"
            | "citationKey"
            | "path"
            | "localPath"
            | "filePath"
            | "storedPath"
            | "resolvedPath"
            | "storagePath"
            | "linkMode"
            | "contentType"
            | "charset"
            | "md5"
            | "mtime"
            | "indexedPages"
            | "totalPages"
            | "schemaVersion"
            | "syncStatus"
            | "syncVersion"
            | "clientDateModified"
            | "parsedDate"
    )
}

/// Default `change_log.origin` recorded for approved broker commits.
pub const DEFAULT_BROKER_ORIGIN: &str = "chat-broker";
/// Message returned when semantic search is off, empty, or uses a different model version.
pub const SEMANTIC_OFF_NOTICE: &str = "Search by meaning is off in Settings";
/// Maximum number of top `search_passages` hits mapped to exact `PaperMarkdown` line numbers.
pub const MAX_PASSAGE_LINE_MAPPINGS: usize = 3;
/// Shown when search cannot see some papers because their text was never extracted.
pub const UNSEARCHABLE_PAPERS_NOTICE: &str = "Some papers in this chat have no extracted text yet, \
     so this search cannot see them. Use find_in_paper or read_paper with their key.";

/// Host-supplied query embedder for semantic passage search.
///
/// Return `None` when semantic search is disabled, unavailable, or not downloaded.
/// Implementations must never start indexing or model downloads from a chat call.
pub trait QueryEmbedder: Send + Sync {
    /// Embed `text` and return `(vector, model_version)`.
    fn embed_query(&self, text: &str) -> Option<(Vec<f32>, String)>;
}

/// Host-owned serialized access to Zinc's single live [`SqlBackend`] connection.
///
/// The desktop app implements this by acquiring its existing library connection
/// lock or dispatching to its single DB actor thread. Standalone tests can use
/// [`SingleConnDb`].
pub trait LibraryExecutor: Send + Sync {
    /// Run `f` once with exclusive access to the single live SQLite backend.
    fn with_backend(&self, f: DbJob);
}

/// Run a typed closure against a [`LibraryExecutor`] without opening a second connection.
pub fn exec_on<R: Send + 'static>(
    executor: &dyn LibraryExecutor,
    f: impl FnOnce(&dyn SqlBackend) -> Result<R, HostError> + Send + 'static,
) -> Result<R, HostError> {
    let (tx, rx) = mpsc::sync_channel::<Result<R, HostError>>(1);
    executor.with_backend(Box::new(move |db| {
        let _ = tx.send(f(db));
    }));
    rx.recv()
        .unwrap_or_else(|_| Err(HostError::Unavailable("library executor closed".to_owned())))
}

/// Work for the owner of the live connection.
pub type DbJob = Box<dyn FnOnce(&dyn SqlBackend) + Send + 'static>;

/// Safe single-owner-thread [`RusqliteBackend`] wrapper implementing [`LibraryExecutor`].
///
/// Owns exactly **one** SQLite connection on a dedicated thread so there is
/// zero `unsafe impl Send` and no second writable connection. Intended for
/// synthetic in-memory or throwaway temp-file databases in tests and standalone
/// hosts; the live desktop app should wrap its existing shared DB owner instead.
pub struct SingleConnDb {
    tx: Mutex<Option<mpsc::Sender<DbJob>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl SingleConnDb {
    /// Open a synthetic migrated in-memory Zinc database on a single owner thread.
    pub fn open_in_memory() -> Result<Self, HostError> {
        Self::spawn(|| RusqliteBackend::open_library(":memory:"))
    }

    /// A second, read-only connection to the library at `path`, for [`ZincAdapterConfig::reader`].
    pub fn open_readonly(path: &str) -> Result<Self, HostError> {
        let path = path.to_owned();
        Self::spawn(move || RusqliteBackend::open_readonly(&path))
    }

    /// Spawn a single owner thread running `open` to construct one [`RusqliteBackend`].
    ///
    /// Callers must pass a throwaway temp path or `:memory:` for tests — never
    /// open a second writable handle to a live user library.
    pub fn spawn<F>(open: F) -> Result<Self, HostError>
    where
        F: FnOnce() -> CoreResult<RusqliteBackend> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<DbJob>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let handle = thread::Builder::new()
            .name("zn-chat-broker-db".to_owned())
            .spawn(move || {
                let db = match open() {
                    Ok(db) => {
                        let _ = ready_tx.send(Ok(()));
                        db
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                while let Ok(job) = rx.recv() {
                    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| job(&db)));
                }
            })
            .map_err(|e| HostError::Internal(format!("failed to spawn db thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Mutex::new(Some(tx)),
                join: Mutex::new(Some(handle)),
            }),
            Ok(Err(msg)) => {
                let _ = handle.join();
                Err(HostError::Internal(msg))
            }
            Err(_) => {
                let _ = handle.join();
                Err(HostError::Internal(
                    "db thread exited before ready".to_owned(),
                ))
            }
        }
    }

    /// Execute a closure directly on the single owned `SqlBackend` (useful for seeding).
    pub fn with_conn<R: Send + 'static>(
        &self,
        f: impl FnOnce(&dyn SqlBackend) -> Result<R, HostError> + Send + 'static,
    ) -> Result<R, HostError> {
        exec_on(self, f)
    }

    /// Shut down the owner thread and wait for the single SQLite connection to close.
    pub fn close(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            guard.take();
        }
        if let Ok(mut join) = self.join.lock()
            && let Some(h) = join.take()
        {
            let _ = h.join();
        }
    }
}

impl LibraryExecutor for SingleConnDb {
    fn with_backend(&self, f: Box<dyn FnOnce(&dyn SqlBackend) + Send + 'static>) {
        if let Ok(guard) = self.tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(f);
        }
    }
}

impl Drop for SingleConnDb {
    fn drop(&mut self) {
        self.close();
    }
}

/// Optional host-supplied PDF backend (e.g. wired to `zn-mcp` / `hayro` inside
/// the desktop app). Local paths passed here never escape the host adapter.
pub trait PdfBackend: Send + Sync {
    /// Inspect PDF metadata, outline, or page text for an already-authorized attachment.
    fn inspect_pdf(
        &self,
        target: &ResourceTarget,
        resolved_path: &str,
        page: Option<u32>,
        mode: Option<&str>,
    ) -> Result<PdfInspectProjection, HostError>;

    /// A 1-based page as a base64 PNG, about 1000 pixels wide.
    fn page_picture(
        &self,
        target: &ResourceTarget,
        resolved_path: &str,
        page: u32,
    ) -> Result<String, HostError> {
        self.render_page(target, resolved_path, page)
            .map(|p| p.data_base64)
    }

    /// Where Read Aloud starts and stops for `at`.
    fn speech_place(
        &self,
        _resolved_path: &str,
        _at: &PlaceRequest,
    ) -> Result<SpeechPlace, HostError> {
        Err(HostError::Unavailable("Zinc cannot read aloud here.".to_owned()))
    }

    /// Render a single 1-based page image (`image/png`, `image/jpeg`, or `image/webp`).
    fn render_page(
        &self,
        target: &ResourceTarget,
        resolved_path: &str,
        page: u32,
    ) -> Result<PdfPageImageProjection, HostError>;

    /// Read a paper as numbered Markdown lines (or outline/abstract/figures when no filter is set).
    fn read_paper(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _req: &ReadPaperRequest,
    ) -> Result<PaperReadProjection, HostError> {
        Err(HostError::Unavailable(
            "read_paper requires a PdfBackend that supports Reading View lines".to_owned(),
        ))
    }

    /// Find matching numbered lines in a paper.
    fn find_in_paper(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _query: &str,
        _limit: u32,
    ) -> Result<PaperFindProjection, HostError> {
        Err(HostError::Unavailable(
            "find_in_paper requires a PdfBackend that supports Reading View lines".to_owned(),
        ))
    }

    /// Retrieve caption, optional Markdown table, citation, and cropped image for a figure or table.
    fn get_figure(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _label: &str,
    ) -> Result<PaperFigureProjection, HostError> {
        Err(HostError::Unavailable(
            "get_figure requires a PdfBackend that supports figure extraction".to_owned(),
        ))
    }

    /// Optional fast line mapper used for at most the top 3 hits of `search_passages`.
    /// Default returns `Ok(None)` so hits fall back cleanly to `cite:KEY#p=N`.
    fn map_passage_to_lines(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _page: u32,
        _passage: &str,
    ) -> Result<Option<MappedPassageLines>, HostError> {
        Ok(None)
    }
}

/// The folder that `attachments:<rel>` paths are in. Clones share it, so that the host can change it while a
/// conversation is open.
#[derive(Clone, Default)]
pub struct LinkedBaseDir(Arc<RwLock<Option<String>>>);

impl LinkedBaseDir {
    pub fn new(dir: Option<String>) -> Self {
        Self(Arc::new(RwLock::new(dir)))
    }

    pub fn get(&self) -> Option<String> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, dir: Option<&str>) {
        if self.0.read().unwrap_or_else(|e| e.into_inner()).as_deref() != dir {
            *self.0.write().unwrap_or_else(|e| e.into_inner()) = dir.map(str::to_owned);
        }
    }
}

/// Configuration for [`ZincHostAdapter`].
#[derive(Clone)]
pub struct ZincAdapterConfig {
    /// Optional base directory for resolving `attachments:<rel>` paths (host-only; never leaked).
    pub base_dir: LinkedBaseDir,
    /// `change_log.origin` recorded for approved broker commits.
    pub origin: String,
    /// Optional deterministic ISO-8601 UTC timestamp provider for tests.
    pub now_iso: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// Second, read-only connection for reads. Without it they use the live one.
    pub reader: Option<Arc<dyn LibraryExecutor>>,
}

impl Default for ZincAdapterConfig {
    fn default() -> Self {
        Self {
            base_dir: LinkedBaseDir::default(),
            origin: DEFAULT_BROKER_ORIGIN.to_owned(),
            now_iso: None,
            reader: None,
        }
    }
}

impl std::fmt::Debug for ZincAdapterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZincAdapterConfig")
            .field("has_base_dir", &self.base_dir.get().is_some())
            .field("origin", &self.origin)
            .finish()
    }
}

impl ZincAdapterConfig {
    fn current_iso(&self) -> String {
        if let Some(ref f) = self.now_iso {
            return f();
        }
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        format_iso_utc(ms)
    }
}

/// Real Zinc adapter implementing [`HostReadPort`] and [`HostCommitPort`] over
/// a host-owned [`LibraryExecutor`] using `zn-db`, `zn-search`, and `zn-ops`.
pub struct ZincHostAdapter {
    executor: Arc<dyn LibraryExecutor>,
    reader: Arc<dyn LibraryExecutor>,
    config: ZincAdapterConfig,
    pdf_backend: Option<Arc<dyn PdfBackend>>,
    embedder: Option<Arc<dyn QueryEmbedder>>,
}

impl ZincHostAdapter {
    /// Construct an adapter backed by the host's single live [`LibraryExecutor`].
    pub fn new(
        executor: Arc<dyn LibraryExecutor>,
        config: ZincAdapterConfig,
        pdf_backend: Option<Arc<dyn PdfBackend>>,
    ) -> Self {
        Self::new_with_embedder(executor, config, pdf_backend, None)
    }

    /// Construct an adapter with an optional [`QueryEmbedder`] for hybrid passage search.
    pub fn new_with_embedder(
        executor: Arc<dyn LibraryExecutor>,
        config: ZincAdapterConfig,
        pdf_backend: Option<Arc<dyn PdfBackend>>,
        embedder: Option<Arc<dyn QueryEmbedder>>,
    ) -> Self {
        let reader = config
            .reader
            .clone()
            .unwrap_or_else(|| Arc::clone(&executor));
        Self {
            executor,
            reader,
            config,
            pdf_backend,
            embedder,
        }
    }
}

impl HostReadPort for ZincHostAdapter {
    fn resolve_resource(&self, lookup: &ResourceLookup) -> Result<ResolvedResource, HostError> {
        let key = lookup.key.clone();
        let expected_lib = lookup.expected_library_id;
        exec_on(self.reader.as_ref(), move |db| {
            let resolved = resolve_resource_db(db, &key)?;
            if resolved.library_id != expected_lib {
                return Err(HostError::Denied(
                    "resource belongs to another library".to_owned(),
                ));
            }
            Ok(resolved)
        })
    }

    fn paper_attachment(
        &self,
        candidates: &[AttachmentKey],
    ) -> Result<Option<AttachmentKey>, HostError> {
        let keys = keys_json(candidates)?;
        exec_on(self.reader.as_ref(), move |db| {
            Ok(read_scoped_pdfs(db, &keys, None, true, 1)?
                .into_iter()
                .next()
                .and_then(|pdf| AttachmentKey::new(&pdf.attachment_key).ok()))
        })
    }

    fn library_keys(&self, library_id: LibraryId) -> Result<LibraryKeys, HostError> {
        let library = i64::try_from(library_id.get())
            .map_err(|_| HostError::Internal("library id overflow".to_owned()))?;
        exec_on(self.reader.as_ref(), move |db| {
            let rows = db
                .query_rows(
                    "SELECT key, item_type, parent_key IS NOT NULL AND parent_key != '' AS child
                     FROM items
                     WHERE library_id = ? AND deleted = 0 AND item_type != 'annotation'",
                    &[SqlValue::Integer(library)],
                )
                .map_err(core_err_to_host)?;
            let mut keys = LibraryKeys::default();
            for row in rows {
                let key = row.get_str("key").unwrap_or_default();
                match row.get_str("item_type") {
                    Some("attachment") => {
                        keys.attachments.extend(AttachmentKey::new(key).ok());
                    }
                    // A paper's row in the index holds the text of its notes.
                    Some("note") if row.get_i64("child") == Some(1) => {}
                    Some("note") => keys.notes.extend(ItemKey::new(key).ok()),
                    _ => keys.items.extend(ItemKey::new(key).ok()),
                }
            }
            Ok(keys)
        })
    }

    fn attachments_of(&self, item: &ItemKey) -> Result<Vec<AttachmentKey>, HostError> {
        let item = item.as_str().to_owned();
        exec_on(self.reader.as_ref(), move |db| {
            let rows = db
                .query_rows(
                    "SELECT key FROM items
                     WHERE parent_key = ? AND deleted = 0 AND item_type = 'attachment'",
                    &[SqlValue::Text(item)],
                )
                .map_err(core_err_to_host)?;
            Ok(rows
                .iter()
                .filter_map(|r| AttachmentKey::new(r.get_str("key")?).ok())
                .collect())
        })
    }

    fn paper_pages(&self, target: &ResourceTarget) -> Result<u32, HostError> {
        let (pdf, path) = self.resolve_attachment_pdf_path(target, "look_at_pages")?;
        Ok(pdf
            .inspect_pdf(target, &path, None, Some("info"))?
            .page_count)
    }

    fn page_picture(&self, target: &ResourceTarget, page: u32) -> Result<String, HostError> {
        let (pdf, path) = self.resolve_attachment_pdf_path(target, "look_at_pages")?;
        pdf.page_picture(target, &path, page)
    }

    fn speech_place(
        &self,
        target: &ResourceTarget,
        at: &PlaceRequest,
    ) -> Result<SpeechPlace, HostError> {
        let (pdf, path) = self.resolve_attachment_pdf_path(target, "read_aloud")?;
        pdf.speech_place(&path, at)
    }

    fn names(&self, keys: Vec<String>) -> Result<HashMap<String, String>, HostError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        exec_on(self.reader.as_ref(), move |db| {
            crate::library_tools::names_of(db, &keys).map_err(core_err_to_host)
        })
    }

    fn is_new_agent_file_in_group(&self, place: String, file: String) -> Result<bool, HostError> {
        exec_on(self.reader.as_ref(), move |db| {
            is_new_agent_file_in_group(db, &place, &file).map_err(core_err_to_host)
        })
    }

    fn execute_read(&self, req: &ScopedReadRequest) -> Result<HostReadOutput, HostError> {
        match req {
            ScopedReadRequest::GetItem { target } => {
                let target = target.clone();
                let base_dir = self.config.base_dir.get();
                exec_on(self.reader.as_ref(), move |db| {
                    read_item_or_attachment(db, &target, base_dir.as_deref())
                })
            }
            ScopedReadRequest::GetFulltext {
                target,
                max_chars,
                offset,
            } => {
                let target = target.clone();
                let max_chars = *max_chars;
                let offset = *offset;
                exec_on(self.reader.as_ref(), move |db| {
                    read_fulltext(db, &target, max_chars, offset)
                })
            }
            ScopedReadRequest::GetAnnotations { target } => {
                let target = target.clone();
                exec_on(self.reader.as_ref(), move |db| {
                    read_annotations(db, &target)
                })
            }
            ScopedReadRequest::PdfInspect { target, page, mode } => {
                self.handle_pdf_inspect(target, *page, mode.as_deref())
            }
            ScopedReadRequest::PdfRenderPage { target, page } => {
                self.handle_pdf_render(target, *page)
            }
            ScopedReadRequest::ReadPaper {
                target,
                from_line,
                to_line,
                section,
                page,
            } => self.handle_read_paper(
                target,
                &ReadPaperRequest {
                    from_line: *from_line,
                    to_line: *to_line,
                    section: section.clone(),
                    page: *page,
                },
            ),
            ScopedReadRequest::FindInPaper {
                target,
                query,
                limit,
            } => self.handle_find_in_paper(target, query, *limit),
            ScopedReadRequest::GetFigure { target, label } => self.handle_get_figure(target, label),
            ScopedReadRequest::SearchLibrary { .. } | ScopedReadRequest::SearchPassages { .. } => {
                Err(HostError::Denied(
                    "scoped search requires explicit session allowlists".to_owned(),
                ))
            }
        }
    }

    fn execute_scoped_search(
        &self,
        req: &ScopedReadRequest,
        allowed_items: &BTreeSet<ItemKey>,
        allowed_attachments: &BTreeSet<AttachmentKey>,
    ) -> Result<HostReadOutput, HostError> {
        let empty_notes = BTreeSet::new();
        self.execute_scoped_search_with_notes(req, allowed_items, allowed_attachments, &empty_notes)
    }

    fn execute_scoped_search_with_notes(
        &self,
        req: &ScopedReadRequest,
        allowed_items: &BTreeSet<ItemKey>,
        allowed_attachments: &BTreeSet<AttachmentKey>,
        allowed_notes: &BTreeSet<ItemKey>,
    ) -> Result<HostReadOutput, HostError> {
        match req {
            ScopedReadRequest::SearchLibrary {
                library_id,
                query,
                limit,
                offset,
            } => {
                let library_id = *library_id;
                let query = query.clone();
                let limit = *limit as usize;
                let offset = *offset as usize;
                let allowed_items = allowed_items.clone();
                let allowed_attachments = allowed_attachments.clone();
                let allowed_notes = allowed_notes.clone();
                exec_on(self.reader.as_ref(), move |db| {
                    read_scoped_search(
                        db,
                        library_id,
                        &query,
                        limit,
                        offset,
                        &allowed_items,
                        &allowed_attachments,
                        &allowed_notes,
                    )
                })
            }
            ScopedReadRequest::SearchPassages {
                library_id,
                query,
                limit,
                keys,
            } => self.handle_search_passages(
                *library_id,
                query,
                *limit as usize,
                keys.as_deref(),
                allowed_items,
                allowed_attachments,
                allowed_notes,
            ),
            _ => self.execute_read(req),
        }
    }
}

impl ZincHostAdapter {
    fn handle_pdf_inspect(
        &self,
        target: &ResourceTarget,
        page: Option<u32>,
        mode: Option<&str>,
    ) -> Result<HostReadOutput, HostError> {
        let ResourceTarget::Attachment {
            library_id,
            attachment_key,
            parent_item_key,
        } = target
        else {
            return Err(HostError::Denied(
                "pdf_inspect requires an attachment target".to_owned(),
            ));
        };

        if let Some(ref pdf) = self.pdf_backend {
            let att_key = attachment_key.as_str().to_owned();
            let base_dir = self.config.base_dir.get();
            let resolved_path = exec_on(self.reader.as_ref(), move |db| {
                let row = get_attachment_with_base(db, &att_key, base_dir.as_deref())
                    .map_err(core_err_to_host)?
                    .ok_or(HostError::NotFound)?;
                row.path.ok_or_else(|| {
                    HostError::Unavailable("attachment has no local PDF file".to_owned())
                })
            })?;
            let proj = pdf.inspect_pdf(target, &resolved_path, page, mode)?;
            return Ok(HostReadOutput::PdfInspect(proj));
        }

        // Honest fallback without a live PDF renderer: serve real `\x0c`-paginated
        // fulltext from Zinc's database if indexed; otherwise report Unavailable.
        let lib = *library_id;
        let att_key = attachment_key.clone();
        let parent = parent_item_key.clone();
        let mode_owned = mode.map(str::to_owned);
        exec_on(self.reader.as_ref(), move |db| {
            read_pdf_inspect_from_fulltext(
                db,
                lib,
                &att_key,
                parent.as_ref(),
                page,
                mode_owned.as_deref(),
            )
        })
    }

    fn resolve_attachment_pdf_path(
        &self,
        target: &ResourceTarget,
        tool_name: &str,
    ) -> Result<(&Arc<dyn PdfBackend>, String), HostError> {
        if !matches!(target, ResourceTarget::Attachment { .. }) {
            return Err(HostError::Denied(format!(
                "{tool_name} requires an attachment target"
            )));
        }
        let Some(ref pdf) = self.pdf_backend else {
            return Err(HostError::Unavailable(format!(
                "{tool_name} requires a host PdfBackend"
            )));
        };
        let att_key = target.primary_key().to_owned();
        let base_dir = self.config.base_dir.get();
        let resolved_path = exec_on(self.reader.as_ref(), move |db| {
            let row = get_attachment_with_base(db, &att_key, base_dir.as_deref())
                .map_err(core_err_to_host)?
                .ok_or(HostError::NotFound)?;
            row.path.ok_or_else(|| {
                HostError::Unavailable("attachment has no local PDF file".to_owned())
            })
        })?;
        Ok((pdf, resolved_path))
    }

    fn handle_pdf_render(
        &self,
        target: &ResourceTarget,
        page: u32,
    ) -> Result<HostReadOutput, HostError> {
        let (pdf, resolved_path) = self.resolve_attachment_pdf_path(target, "pdf_render_page")?;
        let img = pdf.render_page(target, &resolved_path, page)?;
        Ok(HostReadOutput::PdfRenderPage(img))
    }

    fn handle_read_paper(
        &self,
        target: &ResourceTarget,
        req: &ReadPaperRequest,
    ) -> Result<HostReadOutput, HostError> {
        let (pdf, resolved_path) = self.resolve_attachment_pdf_path(target, "read_paper")?;
        let proj = pdf.read_paper(target, &resolved_path, req)?;
        Ok(HostReadOutput::PaperRead(proj))
    }

    fn handle_find_in_paper(
        &self,
        target: &ResourceTarget,
        query: &str,
        limit: u32,
    ) -> Result<HostReadOutput, HostError> {
        let (pdf, resolved_path) = self.resolve_attachment_pdf_path(target, "find_in_paper")?;
        let mut proj = pdf.find_in_paper(target, &resolved_path, query, limit)?;
        if proj.matches.is_empty() && !proj.needs_ocr {
            // Fall back to this paper's own stored fulltext chunks when word search finds nothing.
            let lib = target.library_id();
            let att_key = target.primary_key().to_owned();
            let parent = match target {
                ResourceTarget::Attachment {
                    parent_item_key, ..
                } => parent_item_key.clone(),
                ResourceTarget::Item { item_key, .. } => Some(item_key.clone()),
            };
            let q = query.to_owned();
            let fallback = exec_on(self.reader.as_ref(), move |db| {
                fallback_find_in_paper_chunks(
                    db,
                    lib,
                    &att_key,
                    parent.as_ref(),
                    &q,
                    limit as usize,
                )
            })?;
            if !fallback.is_empty() {
                proj.matches = fallback;
            }
        }
        Ok(HostReadOutput::PaperFind(proj))
    }

    fn handle_search_passages(
        &self,
        library_id: LibraryId,
        query: &str,
        limit: usize,
        requested_keys: Option<&[String]>,
        allowed_items: &BTreeSet<ItemKey>,
        allowed_attachments: &BTreeSet<AttachmentKey>,
        allowed_notes: &BTreeSet<ItemKey>,
    ) -> Result<HostReadOutput, HostError> {
        let scope_keys: Vec<String> = if let Some(req_keys) = requested_keys {
            req_keys.to_vec()
        } else {
            scope_key_strings(allowed_items, allowed_attachments, allowed_notes)
        };
        if scope_keys.is_empty() {
            return Ok(HostReadOutput::Passages(PassagesSearchProjection {
                library_id,
                query: query.to_owned(),
                semantic_used: false,
                notice: self
                    .embedder
                    .is_none()
                    .then(|| SEMANTIC_OFF_NOTICE.to_owned()),
                hits: Vec::new(),
            }));
        }

        // Phase 1: hold the single DB connection only to pull scoped FTS hits, scoped chunks,
        // and candidate fulltext pages — release it BEFORE scoring/ranking/passage extraction.
        let q_owned = query.to_owned();
        let keys_for_db = scope_keys.clone();
        let base_dir = self.config.base_dir.get();
        let need_embeddings = self.embedder.is_some();
        let snapshot = exec_on(self.reader.as_ref(), move |db| {
            read_passage_search_snapshot(
                db,
                library_id,
                &q_owned,
                &keys_for_db,
                limit,
                need_embeddings,
                base_dir.as_deref(),
            )
        })?;

        // Phase 2: pure CPU ranking (no DB lock held).
        let (semantic_used, mut notice, fused_hits) = {
            let query_term_count = parse_query(query).len().max(1);
            let mut sem_used = false;
            let mut sem_notice: Option<String> = None;
            let mut sem_hits = Vec::new();

            match self.embedder.as_deref() {
                None => {
                    sem_notice = Some(SEMANTIC_OFF_NOTICE.to_owned());
                }
                Some(embedder) => {
                    if snapshot.chunks.is_empty() || snapshot.stored_model_version.is_none() {
                        sem_notice = Some(SEMANTIC_OFF_NOTICE.to_owned());
                    } else if let Some((vec, model_ver)) = embedder.embed_query(query) {
                        if vec.len() != EMBED_DIM
                            || snapshot.stored_model_version.as_deref() != Some(model_ver.as_str())
                        {
                            sem_notice = Some(SEMANTIC_OFF_NOTICE.to_owned());
                        } else {
                            let q_i8 = quantize_i8_256(&vec, None);
                            let mut arena = VectorArena::with_capacity(snapshot.chunks.len());
                            for (meta, emb) in &snapshot.chunks {
                                arena.push(meta.clone(), emb);
                            }
                            sem_hits = arena.score_query(&q_i8, 0.0, limit.max(20));
                            sem_used = true;
                        }
                    } else {
                        sem_notice = Some(SEMANTIC_OFF_NOTICE.to_owned());
                    }
                }
            }

            let fused = fuse_rrf(
                &snapshot.lexical_hits,
                &sem_hits,
                query_term_count,
                LEXICAL_HASH_MODEL,
                limit,
            );
            (sem_used, sem_notice, fused)
        };

        let lex_by_key: HashMap<&str, &SearchHit> = snapshot
            .lexical_hits
            .iter()
            .map(|h| (h.key.as_str(), h))
            .collect();
        let terms = parse_query(query);

        let mut hits = Vec::with_capacity(fused_hits.len());
        for (idx, fh) in fused_hits.iter().enumerate() {
            let meta = snapshot.item_meta.get(&fh.key);
            let title = meta
                .and_then(|m| m.title.clone())
                .or_else(|| (!fh.title.is_empty()).then(|| fh.title.clone()));
            let att_key = fh
                .matched_attachment_key
                .clone()
                .or_else(|| meta.and_then(|m| m.primary_attachment_key.clone()));
            let fulltext_pages = meta
                .and_then(|m| m.fulltext.as_deref())
                .map(split_fulltext_pages)
                .unwrap_or_default();

            let lex_hit = lex_by_key.get(fh.key.as_str()).copied();
            let note_key = snapshot.note_keys.get(&fh.key).cloned();
            let note_only_match = lex_hit.is_some_and(|h| {
                h.matched_in.contains(&MatchedIn::Notes)
                    && !h.matched_in.contains(&MatchedIn::Fulltext)
            }) || note_key.as_deref() == Some(fh.key.as_str());

            let (mut page, mut passage) = if note_only_match {
                let clean_snip = lex_hit
                    .map(|h| {
                        h.snippet
                            .replace("<mark>", "")
                            .replace("</mark>", "")
                    })
                    .unwrap_or_default();
                (0, clean_snip)
            } else {
                choose_best_page_and_passage(
                    &fulltext_pages,
                    fh.matched_page,
                    lex_hit.map(|h| h.snippet.as_str()),
                    &terms,
                )
            };

            let matched_by = match (fh.lexical_rank.is_some(), fh.semantic_score.is_some()) {
                (true, true) => "hybrid",
                (true, false) if note_only_match => "notes",
                (true, false) => "fulltext",
                (false, true) => "semantic",
                (false, false) => "fulltext",
            };

            let mut section: Option<String> = None;
            let mut citation = if note_only_match {
                note_key.as_ref().map(|nk| format!("cite:{nk}"))
            } else {
                EvidenceRef::from_raw(&fh.key, page)
                    .ok()
                    .map(|e| e.format_ref())
            };
            let mut hint: Option<String> = if note_only_match {
                Some("Call get_item or get_fulltext on noteKey to read the full note.".to_owned())
            } else {
                Some(
                    "Call find_in_paper or read_paper around this page for exact line citations."
                        .to_owned(),
                )
            };

            // Map at most the top 3 hits to exact PaperMarkdown line numbers via PdfBackend.
            if !note_only_match
                && idx < MAX_PASSAGE_LINE_MAPPINGS
                && let Some(ref pdf) = self.pdf_backend
                && let Some(ref ak) = att_key
                && let Some(path) = meta.and_then(|m| m.resolved_path.as_deref())
                && let Ok(ak_valid) = AttachmentKey::new(ak)
            {
                let target = ResourceTarget::Attachment {
                    library_id,
                    attachment_key: ak_valid,
                    parent_item_key: ItemKey::new(&fh.key).ok().filter(|pk| pk.as_str() != ak),
                };
                if let Ok(Some(mapped)) = pdf.map_passage_to_lines(&target, path, page, &passage) {
                    if let Some(p) = mapped.passage.filter(|s| !s.is_empty()) {
                        passage = p;
                    }
                    page = mapped.page;
                    section = mapped.section;
                    citation = Some(if mapped.start_line == mapped.end_line {
                        format!("cite:{}#L{}", fh.key, mapped.start_line)
                    } else {
                        format!(
                            "cite:{}#L{}-L{}",
                            fh.key, mapped.start_line, mapped.end_line
                        )
                    });
                    hint = None;
                }
            }

            hits.push(PassageHitProjection {
                library_id,
                key: fh.key.clone(),
                attachment_key: if note_only_match { None } else { att_key },
                title,
                page,
                section,
                passage,
                matched_by: matched_by.to_owned(),
                score: fh
                    .hybrid_score
                    .is_finite()
                    .then_some(fh.hybrid_score as f64),
                citation,
                hint,
                note_key,
            });
        }

        if hits.len() < limit
            && let Some(pdf) = &self.pdf_backend
        {
            // The index holds nothing for papers without extracted text. Read a few of them
            // directly; for more, say so instead of returning a partial search as complete.
            let keys = keys_json(allowed_attachments)?;
            let scope_json = keys_json(&scope_keys)?;
            let include_indexed = hits.is_empty();
            let pdfs = exec_on(self.reader.as_ref(), move |db| {
                read_scoped_pdfs(
                    db,
                    &keys,
                    Some(&scope_json),
                    include_indexed,
                    MAX_PASSAGE_LINE_MAPPINGS + 1,
                )
            })?;
            if pdfs.len() > MAX_PASSAGE_LINE_MAPPINGS {
                if pdfs.iter().any(|p| !p.has_text) {
                    notice = Some(match notice {
                        Some(n) => format!("{n}. {UNSEARCHABLE_PAPERS_NOTICE}"),
                        None => UNSEARCHABLE_PAPERS_NOTICE.to_owned(),
                    });
                }
            } else {
                let base_dir = self.config.base_dir.get();
                for paper in pdfs {
                    let Ok(attachment_key) = AttachmentKey::new(&paper.attachment_key) else {
                        continue;
                    };
                    let Some(path) = resolve_stored_path_with_base(
                        Some(&paper.path),
                        base_dir.as_deref(),
                    ) else {
                        continue;
                    };
                    let target = ResourceTarget::Attachment {
                        library_id,
                        attachment_key,
                        parent_item_key: paper
                            .parent_key
                            .as_deref()
                            .and_then(|k| ItemKey::new(k).ok()),
                    };
                    // An unreadable file must not fail the search over the other papers.
                    let Ok(found) = pdf.find_in_paper(&target, &path, query, limit as u32) else {
                        continue;
                    };
                    let room = limit - hits.len();
                    hits.extend(found.matches.into_iter().take(room).map(|m| {
                        PassageHitProjection {
                            library_id,
                            key: paper
                                .parent_key
                                .clone()
                                .unwrap_or_else(|| paper.attachment_key.clone()),
                            attachment_key: Some(paper.attachment_key.clone()),
                            title: paper.title.clone(),
                            page: m.page,
                            section: m.section,
                            passage: m.text,
                            matched_by: "fulltext".to_owned(),
                            score: None,
                            citation: m.citation,
                            hint: None,
                            note_key: None,
                        }
                    }));
                }
            }
        }

        Ok(HostReadOutput::Passages(PassagesSearchProjection {
            library_id,
            query: query.to_owned(),
            semantic_used,
            notice,
            hits,
        }))
    }

    fn handle_get_figure(
        &self,
        target: &ResourceTarget,
        label: &str,
    ) -> Result<HostReadOutput, HostError> {
        let (pdf, resolved_path) = self.resolve_attachment_pdf_path(target, "get_figure")?;
        let proj = pdf.get_figure(target, &resolved_path, label)?;
        Ok(HostReadOutput::PaperFigure(proj))
    }
}

impl HostCommitPort for ZincHostAdapter {
    fn current_version(&self, target: &ResourceTarget) -> Result<ResourceVersion, HostError> {
        let target = target.clone();
        exec_on(self.executor.as_ref(), move |db| {
            let resolved = resolve_resource_db(db, target.primary_key())?;
            if resolved.target != target {
                return Err(HostError::Denied("resource target changed".to_owned()));
            }
            Ok(resolved.version)
        })
    }

    fn commit_proposal(&self, req: &CommitRequest) -> Result<CommitOutcome, HostError> {
        let req = req.clone();
        let origin = self.config.origin.clone();
        let now_iso = self.config.current_iso();
        exec_on(self.executor.as_ref(), move |db| {
            commit_proposal_atomic(db, &req, &origin, &now_iso)
        })
    }
}

fn core_err_to_host(err: CoreError) -> HostError {
    match err {
        CoreError::Http { status: 404, .. } => HostError::NotFound,
        CoreError::Http { status: 409, .. } => HostError::Conflict,
        CoreError::Http {
            status: 403,
            message,
            ..
        } => HostError::Denied(message),
        CoreError::Http { message, .. } => HostError::Internal(message),
        other => HostError::Internal(sanitize_host_msg(&other.to_string())),
    }
}

fn batch_err_to_host(err: BatchError) -> HostError {
    match err.status {
        404 => HostError::NotFound,
        409 => HostError::Conflict,
        403 => HostError::Denied(sanitize_host_msg(&err.message)),
        _ => HostError::Internal(sanitize_host_msg(&err.message)),
    }
}

fn sanitize_host_msg(msg: &str) -> String {
    // Keep error text short and free of control chars; never propagate huge SQL dumps.
    msg.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(240)
        .collect()
}

/// Resolve an item or attachment row and compute its authoritative [`ResourceVersion`].
fn resolve_resource_db(db: &dyn SqlBackend, key: &str) -> Result<ResolvedResource, HostError> {
    let rows = db
        .query_rows(
            "SELECT key, item_type, parent_key, library_id, deleted, version, date_modified, data
             FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .map_err(core_err_to_host)?;
    let Some(row) = rows.first() else {
        return Err(HostError::NotFound);
    };
    if row.get_i64("deleted").unwrap_or(0) != 0 {
        return Err(HostError::NotFound);
    }
    let lib_raw = row.get_i64("library_id").unwrap_or(1);
    let lib_u64 =
        u64::try_from(lib_raw).map_err(|_| HostError::Internal("invalid library id".to_owned()))?;
    let library_id = LibraryId::new(lib_u64)
        .map_err(|_| HostError::Internal("invalid library id".to_owned()))?;
    let item_type = row.get_str("item_type").unwrap_or("");
    let parent_raw = row.get_str("parent_key").filter(|s| !s.is_empty());
    let db_version = row.get_i64("version").unwrap_or(0).max(0) as u64;
    let date_modified = row.get_str("date_modified").unwrap_or("");
    let data_json = row.get_str("data").unwrap_or("{}");

    let target = if item_type == "attachment" {
        let attachment_key = AttachmentKey::new(key)
            .map_err(|_| HostError::Internal("invalid attachment key".to_owned()))?;
        let parent_item_key = match parent_raw {
            Some(pk) => Some(
                ItemKey::new(pk)
                    .map_err(|_| HostError::Internal("invalid parent key".to_owned()))?,
            ),
            None => None,
        };
        ResourceTarget::Attachment {
            library_id,
            attachment_key,
            parent_item_key,
        }
    } else {
        let item_key =
            ItemKey::new(key).map_err(|_| HostError::Internal("invalid item key".to_owned()))?;
        ResourceTarget::Item {
            library_id,
            item_key,
        }
    };

    let content_hash = compute_resource_hash(
        db,
        library_id,
        key,
        item_type,
        parent_raw,
        date_modified,
        db_version,
        data_json,
    )?;

    Ok(ResolvedResource {
        library_id,
        target,
        version: ResourceVersion::with_hash(db_version, content_hash),
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "hashes every authoritative column defining a resource snapshot"
)]
fn compute_resource_hash(
    db: &dyn SqlBackend,
    library_id: LibraryId,
    key: &str,
    item_type: &str,
    parent_key: Option<&str>,
    date_modified: &str,
    db_version: u64,
    data_json: &str,
) -> Result<String, HostError> {
    let mut hasher = Sha256::new();
    hasher.update(b"zn-chat-broker:resource-ver:v1:");
    let header = json!({
        "libraryId": library_id.get(),
        "key": key,
        "itemType": item_type,
        "parentKey": parent_key,
        "dateModified": date_modified,
        "version": db_version,
        "data": data_json,
    });
    hasher.update(header.to_string().as_bytes());

    if item_type == "attachment" {
        let att_rows = db
            .query_rows(
                "SELECT link_mode, content_type, url FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .map_err(core_err_to_host)?;
        if let Some(r) = att_rows.first() {
            let meta = json!({
                "linkMode": r.get_str("link_mode"),
                "contentType": r.get_str("content_type"),
                "url": r.get_str("url"),
            });
            hasher.update(b"|att:");
            hasher.update(meta.to_string().as_bytes());
        }
        let ann_rows = db
            .query_rows(
                "SELECT key, date_modified, data FROM annotations WHERE attachment_key = ? ORDER BY key",
                &[SqlValue::Text(key.to_owned())],
            )
            .map_err(core_err_to_host)?;
        for r in ann_rows {
            hasher.update(b"|ann:");
            hasher.update(r.get_str("key").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("date_modified").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("data").unwrap_or("").as_bytes());
        }
        let ft_rows = db
            .query_rows(
                "SELECT length(content) AS len, indexed_at, content FROM fulltext WHERE attachment_key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .map_err(core_err_to_host)?;
        if let Some(r) = ft_rows.first() {
            hasher.update(b"|ft:");
            hasher.update(r.get_i64("len").unwrap_or(0).to_string().as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("indexed_at").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("content").unwrap_or("").as_bytes());
        }
    } else {
        let tag_rows = db
            .query_rows(
                "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
                &[SqlValue::Text(key.to_owned())],
            )
            .map_err(core_err_to_host)?;
        for r in tag_rows {
            hasher.update(b"|tag:");
            hasher.update(r.get_str("tag").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_i64("type").unwrap_or(0).to_string().as_bytes());
        }
        let child_rows = db
            .query_rows(
                "SELECT key, item_type, date_modified, deleted, data FROM items WHERE parent_key = ? ORDER BY key",
                &[SqlValue::Text(key.to_owned())],
            )
            .map_err(core_err_to_host)?;
        for r in child_rows {
            hasher.update(b"|child:");
            hasher.update(r.get_str("key").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("item_type").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("date_modified").unwrap_or("").as_bytes());
            hasher.update(b":");
            hasher.update(r.get_i64("deleted").unwrap_or(0).to_string().as_bytes());
            hasher.update(b":");
            hasher.update(r.get_str("data").unwrap_or("").as_bytes());
        }
    }

    Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
}

fn read_item_or_attachment(
    db: &dyn SqlBackend,
    target: &ResourceTarget,
    base_dir: Option<&str>,
) -> Result<HostReadOutput, HostError> {
    match target {
        ResourceTarget::Attachment {
            library_id,
            attachment_key,
            ..
        } => {
            let row = get_attachment_with_base(db, attachment_key.as_str(), base_dir)
                .map_err(core_err_to_host)?
                .ok_or(HostError::NotFound)?;
            let item_rows = db
                .query_rows(
                    "SELECT title, deleted FROM items WHERE key = ?",
                    &[SqlValue::Text(attachment_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?;
            let Some(ir) = item_rows.first() else {
                return Err(HostError::NotFound);
            };
            if ir.get_i64("deleted").unwrap_or(0) != 0 {
                return Err(HostError::NotFound);
            }
            let has_text = !db
                .query_rows(
                    "SELECT 1 FROM fulltext WHERE attachment_key = ? AND length(content) > 0",
                    &[SqlValue::Text(attachment_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?
                .is_empty();
            let ann_count = db
                .query_rows(
                    "SELECT count(*) AS n FROM annotations WHERE attachment_key = ?",
                    &[SqlValue::Text(attachment_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?
                .first()
                .and_then(|r| r.get_i64("n"))
                .unwrap_or(0) as u32;
            let has_file = row
                .path
                .as_deref()
                .is_some_and(|p| !p.is_empty() && std::path::Path::new(p).exists());
            Ok(HostReadOutput::Attachment(AttachmentSummaryProjection {
                library_id: *library_id,
                key: attachment_key.clone(),
                title: ir
                    .get_str("title")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                content_type: row.content_type,
                has_file,
                has_text,
                annotation_count: ann_count,
            }))
        }
        ResourceTarget::Item {
            library_id,
            item_key,
        } => {
            let resolved = resolve_resource_db(db, item_key.as_str())?;
            if resolved.library_id != *library_id {
                return Err(HostError::Denied("resource library mismatch".to_owned()));
            }
            let detail = get_item_detail_with(db, item_key.as_str(), base_dir, &|p| {
                std::path::Path::new(p).exists()
            })
            .map_err(core_err_to_host)?
            .ok_or(HostError::NotFound)?;

            let str_field = |name: &str| -> Option<String> {
                detail
                    .data
                    .get(name)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };

            let creators = detail
                .data
                .get("creators")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_object)
                        .map(|c| CreatorProjection {
                            creator_type: c
                                .get("creatorType")
                                .and_then(Value::as_str)
                                .unwrap_or("author")
                                .to_owned(),
                            first_name: c
                                .get("firstName")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                            last_name: c
                                .get("lastName")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                            name: c
                                .get("name")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                        })
                        .collect()
                })
                .unwrap_or_default();

            let mut attachments = Vec::new();
            let mut notes = Vec::new();
            for child in detail.children {
                if child.item_type == "attachment" {
                    let Ok(ak) = AttachmentKey::new(&child.key) else {
                        continue;
                    };
                    let has_text = !db
                        .query_rows(
                            "SELECT 1 FROM fulltext WHERE attachment_key = ? AND length(content) > 0",
                            &[SqlValue::Text(child.key)],
                        )
                        .map_err(core_err_to_host)?
                        .is_empty();
                    attachments.push(AttachmentSummaryProjection {
                        library_id: *library_id,
                        key: ak,
                        title: (!child.title.is_empty()).then_some(child.title),
                        content_type: child.content_type,
                        has_file: child.has_file,
                        has_text,
                        annotation_count: child.annotation_count.max(0) as u32,
                    });
                } else if child.item_type == "note" {
                    let Ok(nk) = ItemKey::new(&child.key) else {
                        continue;
                    };
                    let note_rows = db
                        .query_rows(
                            "SELECT data FROM items WHERE key = ? AND deleted = 0",
                            &[SqlValue::Text(child.key)],
                        )
                        .map_err(core_err_to_host)?;
                    let Some(raw) = note_rows.first().and_then(|r| r.get_str("data")) else {
                        continue;
                    };
                    let html = serde_json::from_str::<Value>(raw)
                        .ok()
                        .and_then(|v| v.get("note").and_then(Value::as_str).map(str::to_owned))
                        .unwrap_or_default();
                    let (md, note_title) = format_note_markdown_and_title(&html);
                    let (text, total_chars, truncated) =
                        clip_note_summary(&md, MAX_NOTE_SUMMARY_CHARS);
                    notes.push(NoteSummaryProjection {
                        library_id: *library_id,
                        key: nk,
                        title: note_title,
                        text,
                        total_chars,
                        truncated,
                    });
                }
            }

            let item_type = str_field("itemType").unwrap_or_else(|| "document".to_owned());
            let mut item_title = str_field("title");
            if item_type == "note" {
                let html = detail
                    .data
                    .get("note")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (md, note_title) = format_note_markdown_and_title(html);
                if item_title.is_none() {
                    item_title = note_title.clone();
                }
                let (text, total_chars, truncated) =
                    clip_note_summary(&md, MAX_NOTE_SUMMARY_CHARS);
                notes.push(NoteSummaryProjection {
                    library_id: *library_id,
                    key: item_key.clone(),
                    title: note_title,
                    text,
                    total_chars,
                    truncated,
                });
            }

            let mut fields = BTreeMap::new();
            for (k, v) in &detail.data {
                if is_excluded_metadata_field(k) || crate::sanitize::looks_like_forbidden_key(k) {
                    continue;
                }
                let Some(s) = v.as_str() else {
                    continue;
                };
                if s.trim().is_empty() || crate::sanitize::looks_like_local_path_or_file_uri(s) {
                    continue;
                }
                fields.insert(k.clone(), s.to_owned());
            }

            // Citation key: pinned field first, otherwise stored Better BibTeX key.
            let citation_key = detail
                .data
                .get("citationKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let citation_key = match citation_key {
                Some(ck) => Some(ck),
                None => db
                    .query_rows(
                        "SELECT key FROM bbt_keys WHERE item_key = ?",
                        &[SqlValue::Text(item_key.as_str().to_owned())],
                    )
                    .map_err(core_err_to_host)?
                    .first()
                    .and_then(|r| r.get_str("key"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            };
            if let Some(ck) = citation_key {
                fields.insert("citationKey".to_owned(), ck);
            }

            if let Ok(date_rows) = db.query_rows(
                "SELECT date_added, date_modified FROM items WHERE key = ?",
                &[SqlValue::Text(item_key.as_str().to_owned())],
            ) && let Some(dr) = date_rows.first()
            {
                if let Some(da) = dr.get_str("date_added").filter(|s| !s.trim().is_empty()) {
                    fields.insert("dateAdded".to_owned(), da.to_owned());
                }
                if let Some(dm) = dr.get_str("date_modified").filter(|s| !s.trim().is_empty()) {
                    fields.insert("dateModified".to_owned(), dm.to_owned());
                }
            }

            let collections = db
                .query_rows(
                    "SELECT c.name FROM collection_items ci
                     JOIN collections c ON c.key = ci.collection_key
                     WHERE ci.item_key = ?
                     ORDER BY c.name COLLATE NOCASE",
                    &[SqlValue::Text(item_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?
                .into_iter()
                .filter_map(|r| {
                    let name = r.get_str("name")?.trim();
                    (!name.is_empty() && !crate::sanitize::looks_like_local_path_or_file_uri(name))
                        .then(|| name.to_owned())
                })
                .collect::<Vec<_>>();

            let url = str_field("url").filter(|u| {
                let lower = u.trim_start().to_ascii_lowercase();
                lower.starts_with("https://") || lower.starts_with("http://")
            });

            Ok(HostReadOutput::Item(ItemProjection {
                library_id: *library_id,
                key: item_key.clone(),
                item_type,
                title: item_title,
                creators,
                date: str_field("date"),
                publication_title: str_field("publicationTitle"),
                doi: str_field("DOI"),
                abstract_note: str_field("abstractNote"),
                url,
                tags: detail.tags.into_iter().map(|t| t.tag).collect(),
                fields,
                collections,
                attachments,
                notes,
                version: resolved.version,
            }))
        }
    }
}

fn read_fulltext(
    db: &dyn SqlBackend,
    target: &ResourceTarget,
    max_chars: u64,
    offset: u64,
) -> Result<HostReadOutput, HostError> {
    let content = match target {
        ResourceTarget::Item { item_key, .. } => {
            let item_rows = db
                .query_rows(
                    "SELECT item_type, data FROM items WHERE key = ? AND deleted = 0",
                    &[SqlValue::Text(item_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?;
            let Some(ir) = item_rows.first() else {
                return Err(HostError::NotFound);
            };
            if ir.get_str("item_type") == Some("note") {
                let raw = ir.get_str("data").unwrap_or("{}");
                let html = serde_json::from_str::<Value>(raw)
                    .ok()
                    .and_then(|v| v.get("note").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                zn_notes::html_to_markdown(&html)
            } else {
                let rows = db
                    .query_rows(
                        &format!(
                            "SELECT i.key, a.content_type, {FILE_NAME_COLUMN}
                             FROM items i
                             LEFT JOIN attachments a ON a.item_key = i.key
                             JOIN fulltext f ON f.attachment_key = i.key
                             WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0
                               AND length(f.content) > 0"
                        ),
                        &[SqlValue::Text(item_key.as_str().to_owned())],
                    )
                    .map_err(core_err_to_host)?;
                let candidates: Vec<(&str, Option<&str>)> = rows
                    .iter()
                    // Agent files hold what assistants wrote, not the paper.
                    .filter(|r| !is_agent_file(row_file_name(r)))
                    .filter_map(|r| Some((r.get_str("key")?, r.get_str("content_type"))))
                    .collect();
                let att_key = pick_primary(&candidates)
                    .map(|p| p.key)
                    .or_else(|| candidates.first().map(|(k, _)| (*k).to_owned()))
                    .ok_or(HostError::NotFound)?;
                let ft_rows = db
                    .query_rows(
                        "SELECT content FROM fulltext WHERE attachment_key = ?",
                        &[SqlValue::Text(att_key)],
                    )
                    .map_err(core_err_to_host)?;
                ft_rows
                    .first()
                    .and_then(|r| r.get_str("content").map(str::to_owned))
                    .ok_or(HostError::NotFound)?
            }
        }
        ResourceTarget::Attachment { attachment_key, .. } => {
            let ft_rows = db
                .query_rows(
                    "SELECT content FROM fulltext WHERE attachment_key = ?",
                    &[SqlValue::Text(attachment_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?;
            ft_rows
                .first()
                .and_then(|r| r.get_str("content").map(str::to_owned))
                .ok_or(HostError::NotFound)?
        }
    };
    let total_chars = content.chars().count() as u64;
    let start = offset.min(total_chars) as usize;
    let take = (max_chars as usize).min((total_chars as usize).saturating_sub(start));
    let slice: String = content.chars().skip(start).take(take).collect();
    let end = (start + take) as u64;
    let next_offset = (end < total_chars).then_some(end);

    Ok(HostReadOutput::Fulltext(FulltextProjection {
        library_id: target.library_id(),
        target: target.clone(),
        text: slice,
        total_chars,
        offset: start as u64,
        next_offset,
    }))
}

fn read_annotations(
    db: &dyn SqlBackend,
    target: &ResourceTarget,
) -> Result<HostReadOutput, HostError> {
    let library_id = target.library_id();
    let attachments: Vec<(AttachmentKey, Option<ItemKey>)> = match target {
        ResourceTarget::Attachment {
            attachment_key,
            parent_item_key,
            ..
        } => vec![(attachment_key.clone(), parent_item_key.clone())],
        ResourceTarget::Item { item_key, .. } => {
            let rows = db
                .query_rows(
                    "SELECT key FROM items
                     WHERE parent_key = ? AND item_type = 'attachment' AND deleted = 0
                     ORDER BY date_added, key",
                    &[SqlValue::Text(item_key.as_str().to_owned())],
                )
                .map_err(core_err_to_host)?;
            rows.into_iter()
                .filter_map(|r| AttachmentKey::new(r.get_str("key")?).ok())
                .map(|ak| (ak, Some(item_key.clone())))
                .collect()
        }
    };

    let mut out = Vec::new();
    for (att_key, parent_item_key) in attachments {
        let anns = get_annotations(db, att_key.as_str()).map_err(core_err_to_host)?;
        let evidence_key = parent_item_key
            .as_ref()
            .map(ItemKey::as_str)
            .unwrap_or_else(|| att_key.as_str());
        for ann in anns {
            let Some(ann_id) = ann
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let page_num = annotation_page_number(&ann);
            let evidence = page_num
                .and_then(|p| EvidenceRef::from_raw(evidence_key, p).ok())
                .map(|e| e.format_ref());
            out.push(AnnotationProjection {
                library_id,
                annotation_id: ann_id.to_owned(),
                attachment_key: att_key.clone(),
                parent_item_key: parent_item_key.clone(),
                annotation_type: ann
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("highlight")
                    .to_owned(),
                text: ann
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                comment: ann
                    .get("comment")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                page_label: ann
                    .get("pageLabel")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| page_num.map(|p| p.to_string())),
                color: ann
                    .get("color")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                evidence,
            });
        }
    }

    Ok(HostReadOutput::Annotations(AnnotationsProjection {
        library_id,
        annotations: out,
    }))
}

fn read_pdf_inspect_from_fulltext(
    db: &dyn SqlBackend,
    library_id: LibraryId,
    attachment_key: &AttachmentKey,
    parent_item_key: Option<&ItemKey>,
    page: Option<u32>,
    mode: Option<&str>,
) -> Result<HostReadOutput, HostError> {
    let ft_rows = db
        .query_rows(
            "SELECT f.content, i.title
             FROM fulltext f
             JOIN items i ON i.key = f.attachment_key
             WHERE f.attachment_key = ? AND i.deleted = 0",
            &[SqlValue::Text(attachment_key.as_str().to_owned())],
        )
        .map_err(core_err_to_host)?;
    let Some(row) = ft_rows.first() else {
        return Err(HostError::Unavailable(
            "PDF inspection requires a host PdfBackend or indexed fulltext".to_owned(),
        ));
    };
    let content = row.get_str("content").unwrap_or("");
    let pages = split_fulltext_pages(content);
    if pages.is_empty() {
        return Err(HostError::Unavailable(
            "attachment has empty indexed text".to_owned(),
        ));
    }
    let page_count = pages.len() as u32;
    let title = row
        .get_str("title")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let requested_page = page.or_else(|| (mode == Some("page_text")).then_some(1));
    let (resolved_page, page_text, evidence) = if let Some(p) = requested_page {
        if p == 0 || p > page_count {
            return Err(HostError::NotFound);
        }
        let ev_key = parent_item_key
            .map(ItemKey::as_str)
            .unwrap_or_else(|| attachment_key.as_str());
        let ev = EvidenceRef::from_raw(ev_key, p)
            .ok()
            .map(|e| e.format_ref());
        (Some(p), Some(pages[(p - 1) as usize].to_owned()), ev)
    } else {
        (None, None, None)
    };

    Ok(HostReadOutput::PdfInspect(PdfInspectProjection {
        library_id,
        attachment_key: attachment_key.clone(),
        parent_item_key: parent_item_key.cloned(),
        page_count,
        title,
        author: None,
        outline: Vec::new(),
        page: resolved_page,
        page_text,
        evidence,
    }))
}

fn read_scoped_search(
    db: &dyn SqlBackend,
    library_id: LibraryId,
    query: &str,
    limit: usize,
    offset: usize,
    allowed_items: &BTreeSet<ItemKey>,
    allowed_attachments: &BTreeSet<AttachmentKey>,
    allowed_notes: &BTreeSet<ItemKey>,
) -> Result<HostReadOutput, HostError> {
    let scope_keys = scope_key_strings(allowed_items, allowed_attachments, allowed_notes);
    if scope_keys.is_empty() {
        return Ok(HostReadOutput::Search(SearchProjection {
            library_id,
            hits: Vec::new(),
        }));
    }

    // Restrict inside the FTS SQL query via `json_each` (no post-filtering of a 200-hit cap!).
    let (fts_hits, note_keys) =
        query_scoped_fts_with_notes(db, library_id, query, &scope_keys, limit, offset)?;
    let mut page_hits = Vec::with_capacity(fts_hits.len());
    for hit in fts_hits {
        let is_att = allowed_attachments.iter().any(|k| k.as_str() == hit.key)
            && !allowed_items.iter().any(|k| k.as_str() == hit.key)
            && !allowed_notes.iter().any(|k| k.as_str() == hit.key);
        let kind = if is_att {
            SearchHitKind::Attachment
        } else {
            SearchHitKind::Item
        };
        let note_key = note_keys.get(&hit.key).cloned();
        let matched_in = (!hit.matched_in.is_empty()).then(|| {
            hit.matched_in
                .iter()
                .map(|m| match m {
                    MatchedIn::Metadata => "metadata".to_owned(),
                    MatchedIn::Notes => "notes".to_owned(),
                    MatchedIn::Fulltext => "fulltext".to_owned(),
                })
                .collect::<Vec<_>>()
        });
        let evidence = hit
            .matched_page
            .and_then(|p| EvidenceRef::from_raw(&hit.key, p).ok())
            .map(|e| e.format_ref());
        let snippet = hit.snippet.replace("<mark>", "**").replace("</mark>", "**");
        page_hits.push(SearchHitProjection {
            library_id,
            kind,
            key: hit.key,
            title: (!hit.title.is_empty()).then_some(hit.title),
            snippet: (!snippet.is_empty()).then_some(snippet),
            score: hit.rank.is_finite().then_some(hit.rank),
            evidence,
            matched_in,
            note_key,
        });
    }

    Ok(HostReadOutput::Search(SearchProjection {
        library_id,
        hits: page_hits,
    }))
}

struct PassageItemMeta {
    title: Option<String>,
    primary_attachment_key: Option<String>,
    resolved_path: Option<String>,
    fulltext: Option<String>,
}

struct PassageSearchSnapshot {
    lexical_hits: Vec<SearchHit>,
    note_keys: HashMap<String, String>,
    stored_model_version: Option<String>,
    chunks: Vec<(ChunkMeta, [i8; EMBED_DIM])>,
    item_meta: HashMap<String, PassageItemMeta>,
}

/// Every key the session may search, each once.
fn scope_key_strings(
    items: &BTreeSet<ItemKey>,
    attachments: &BTreeSet<AttachmentKey>,
    notes: &BTreeSet<ItemKey>,
) -> Vec<String> {
    items
        .iter()
        .chain(notes)
        .map(ItemKey::as_str)
        .chain(attachments.iter().map(AttachmentKey::as_str))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Standalone notes among the scope (a JSON array) that hold every search term, newest first.
/// The search index has no rows for them, so their text is read here.
fn matching_standalone_notes(
    db: &dyn SqlBackend,
    library_id: i64,
    scope_keys: &str,
    term_lowers: &[String],
) -> Result<Vec<SearchHit>, HostError> {
    let rows = db
        .query_rows(
            "SELECT i.key, i.title, i.data FROM json_each(?1) j
             JOIN items i ON i.key = j.value
             WHERE i.item_type = 'note' AND (i.parent_key IS NULL OR i.parent_key = '')
               AND i.deleted = 0 AND i.library_id = ?2
             ORDER BY i.date_modified DESC, i.key",
            &[
                SqlValue::Text(scope_keys.to_owned()),
                SqlValue::Integer(library_id),
            ],
        )
        .map_err(core_err_to_host)?;
    let mut hits = Vec::new();
    for row in rows {
        let html = row
            .get_str("data")
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v.get("note").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        let (plain, note_title) = zn_notes::note_plain_text_and_title(&html);
        let lower = plain.to_lowercase();
        if !term_lowers.iter().all(|t| lower.contains(t.as_str())) {
            continue;
        }
        // Lowercasing can change the length, so the match is located in characters.
        let before = term_lowers
            .iter()
            .filter_map(|t| lower.find(t.as_str()))
            .min()
            .map_or(0, |at| lower[..at].chars().count());
        let snippet: String = plain
            .chars()
            .skip(before.saturating_sub(60))
            .take(240)
            .collect();
        hits.push(SearchHit {
            key: row.get_str("key").unwrap_or_default().to_owned(),
            title: row
                .get_str("title")
                .filter(|t| !t.is_empty())
                .map_or(note_title, str::to_owned),
            creators_summary: String::new(),
            year: None,
            snippet: snippet.split_whitespace().collect::<Vec<_>>().join(" "),
            matched_in: vec![MatchedIn::Notes],
            rank: 0.0,
            matched_attachment_key: None,
            matched_page: None,
        });
    }
    Ok(hits)
}

/// Drive FTS5 matching strictly over `scope_keys` using `json_each(?)` — no global 200-hit cap.
fn query_scoped_fts_with_notes(
    db: &dyn SqlBackend,
    library_id: LibraryId,
    query: &str,
    scope_keys: &[String],
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchHit>, HashMap<String, String>), HostError> {
    let terms = parse_query(query);
    if terms.is_empty() || scope_keys.is_empty() || limit == 0 {
        return Ok((Vec::new(), HashMap::new()));
    }
    let match_expr = terms.iter().map(term_to_fts).collect::<Vec<_>>().join(" ");
    let lib_i64 = i64::try_from(library_id.get())
        .map_err(|_| HostError::Internal("library id overflow".to_owned()))?;
    let keys_json = serde_json::to_string(scope_keys)
        .map_err(|_| HostError::Internal("failed to encode scope keys".to_owned()))?;

    let term_lowers: Vec<String> = terms.iter().map(|t| t.text.to_lowercase()).collect();

    // The user's own standalone notes come first, then the index hits, as one paged list.
    let notes = matching_standalone_notes(db, lib_i64, &keys_json, &term_lowers)?;
    let note_total = notes.len();
    let mut out: Vec<SearchHit> = notes.into_iter().skip(offset).take(limit).collect();
    let mut note_keys: HashMap<String, String> =
        out.iter().map(|h| (h.key.clone(), h.key.clone())).collect();
    let (limit, offset) = (limit - out.len(), offset.saturating_sub(note_total));
    if limit == 0 {
        return Ok((out, note_keys));
    }

    // Rank first and mark up only the page asked for: `snippet` and `highlight` read the whole
    // indexed text, so doing them for every match takes seconds in a large library. The search
    // table leads the join, because a MATCH per scope key is just as slow.
    let sql = format!(
        "SELECT i.key, i.title, i.creators_summary, i.year, {SNIPPET_SQL},
                best.score AS rank,
                highlight(search, 0, '\x01', '\x02') AS c0,
                highlight(search, 1, '\x01', '\x02') AS c1,
                highlight(search, 2, '\x01', '\x02') AS c2,
                highlight(search, 3, '\x01', '\x02') AS c3,
                highlight(search, 4, '\x01', '\x02') AS c4,
                highlight(search, 5, '\x01', '\x02') AS c5,
                highlight(search, 6, '\x01', '\x02') AS c6
         FROM (SELECT s.rowid AS id,
                      bm25(search, 10.0, 5.0, 3.0, 2.0, 2.0, 1.0, 1.0) AS score
               FROM search s
               CROSS JOIN items i ON i.rowid = s.rowid
               WHERE search MATCH ?2
                 AND i.deleted = 0
                 AND i.library_id = ?3
                 AND i.key IN (SELECT value FROM json_each(?1))
               ORDER BY score, s.rowid
               LIMIT ?4 OFFSET ?5) best
         CROSS JOIN search ON search.rowid = best.id
         JOIN items i ON i.rowid = best.id
         WHERE search MATCH ?2
         ORDER BY best.score, best.id"
    );
    let rows = db
        .query_rows(
            &sql,
            &[
                SqlValue::Text(keys_json),
                SqlValue::Text(match_expr),
                SqlValue::Integer(lib_i64),
                SqlValue::Integer(limit as i64),
                SqlValue::Integer(offset as i64),
            ],
        )
        .map_err(core_err_to_host)?;

    for r in rows {
        let Some(key) = r.get_str("key").map(str::to_owned) else {
            continue;
        };
        let title = r.get_str("title").unwrap_or("").to_owned();
        let creators_summary = r.get_str("creators_summary").unwrap_or("").to_owned();
        let year = r.get_i64("year");
        let snippet = r.get_str("snippet").unwrap_or("").to_owned();
        let rank = r.get_f64("rank").unwrap_or(0.0);
        let has_col = |name: &str| r.get_str(name).is_some_and(|s| s.contains('\x01'));
        let mut matched_in = Vec::with_capacity(3);
        if ["c0", "c1", "c2", "c3", "c4"].into_iter().any(has_col) {
            matched_in.push(MatchedIn::Metadata);
        }
        if has_col("c5") {
            matched_in.push(MatchedIn::Notes);
            if let Some(nk) = resolve_matching_child_note_key(db, &key, &term_lowers)? {
                note_keys.insert(key.clone(), nk);
            }
        }
        if has_col("c6") {
            matched_in.push(MatchedIn::Fulltext);
        }
        if matched_in.is_empty() {
            matched_in.push(MatchedIn::Fulltext);
        }
        let matched_page = if matched_in.contains(&MatchedIn::Fulltext) {
            resolve_fts_matched_page(db, &key, &term_lowers)
        } else {
            None
        };
        out.push(SearchHit {
            key,
            title,
            creators_summary,
            year,
            snippet,
            matched_in,
            rank,
            matched_attachment_key: None,
            matched_page,
        });
    }
    Ok((out, note_keys))
}

fn resolve_matching_child_note_key(
    db: &dyn SqlBackend,
    parent_key: &str,
    term_lowers: &[String],
) -> Result<Option<String>, HostError> {
    let rows = db
        .query_rows(
            "SELECT key, data FROM items
             WHERE parent_key = ?1 AND item_type = 'note' AND deleted = 0
             ORDER BY date_added, key",
            &[SqlValue::Text(parent_key.to_owned())],
        )
        .map_err(core_err_to_host)?;
    for row in rows {
        let Some(nk) = row.get_str("key") else {
            continue;
        };
        let raw = row.get_str("data").unwrap_or("{}");
        let html = serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v.get("note").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        let (plain, _) = zn_notes::note_plain_text_and_title(&html);
        let lower = plain.to_lowercase();
        if term_lowers.iter().any(|t| lower.contains(t.as_str())) {
            return Ok(Some(nk.to_owned()));
        }
    }
    Ok(None)
}

fn resolve_fts_matched_page(
    db: &dyn SqlBackend,
    item_key: &str,
    term_lowers: &[String],
) -> Option<u32> {
    if term_lowers.is_empty() {
        return None;
    }
    let ft_rows = db
        .query_rows(
            "SELECT f.content FROM items i JOIN fulltext f ON f.attachment_key = i.key
             WHERE (i.parent_key = ?1 OR i.key = ?1) AND i.deleted = 0 AND length(f.content) > 0",
            &[SqlValue::Text(item_key.to_owned())],
        )
        .ok()?;
    for row in ft_rows {
        let Some(content) = row.get_str("content") else {
            continue;
        };
        let pages = split_fulltext_pages(content);
        let mut best: Option<(usize, usize)> = None;
        for (idx, page_text) in pages.iter().enumerate() {
            let lower = page_text.to_ascii_lowercase();
            let hits = term_lowers
                .iter()
                .filter(|t| lower.contains(t.as_str()))
                .count();
            if hits > 0 && best.is_none_or(|(bh, _)| hits > bh) {
                best = Some((hits, idx + 1));
            }
        }
        if let Some((_, p)) = best {
            return Some(p as u32);
        }
    }
    None
}

/// A PDF inside the session scope.
struct ScopedPdf {
    attachment_key: String,
    parent_key: Option<String>,
    title: Option<String>,
    path: String,
    has_text: bool,
}

fn keys_json<K: serde::Serialize>(keys: impl IntoIterator<Item = K>) -> Result<String, HostError> {
    let keys: Vec<K> = keys.into_iter().collect();
    serde_json::to_string(&keys)
        .map_err(|_| HostError::Internal("failed to encode scope keys".to_owned()))
}

/// PDFs among `attachment_keys` (a JSON array), oldest first. `requested` (a JSON array)
/// narrows them to those papers or attachments; `include_indexed` keeps the ones whose
/// text the search index already holds.
fn read_scoped_pdfs(
    db: &dyn SqlBackend,
    attachment_keys: &str,
    requested: Option<&str>,
    include_indexed: bool,
    limit: usize,
) -> Result<Vec<ScopedPdf>, HostError> {
    let rows = db
        .query_rows(
            "SELECT i.key, i.parent_key, a.path, COALESCE(p.title, i.title) AS title,
                    EXISTS (SELECT 1 FROM fulltext f
                            WHERE f.attachment_key = i.key AND f.content <> '') AS has_text
             FROM json_each(?1) j
             JOIN items i ON i.key = j.value AND i.deleted = 0
             JOIN attachments a ON a.item_key = i.key
             LEFT JOIN items p ON p.key = i.parent_key
             WHERE a.path IS NOT NULL
               AND (a.content_type = 'application/pdf'
                    OR (a.content_type IS NULL AND a.path LIKE '%.pdf'))
               AND (?2 IS NULL OR i.key IN (SELECT value FROM json_each(?2))
                    OR i.parent_key IN (SELECT value FROM json_each(?2)))
               AND (?3 OR NOT has_text)
             ORDER BY i.date_added, i.key
             LIMIT ?4",
            &[
                SqlValue::Text(attachment_keys.to_owned()),
                requested.map_or(SqlValue::Null, |r| SqlValue::Text(r.to_owned())),
                SqlValue::Integer(i64::from(include_indexed)),
                SqlValue::Integer(limit as i64),
            ],
        )
        .map_err(core_err_to_host)?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(ScopedPdf {
                attachment_key: r.get_str("key")?.to_owned(),
                parent_key: r.get_str("parent_key").map(str::to_owned),
                title: r
                    .get_str("title")
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned),
                path: r.get_str("path")?.to_owned(),
                has_text: r.get_i64("has_text") == Some(1),
            })
        })
        .collect())
}

fn read_passage_search_snapshot(
    db: &dyn SqlBackend,
    library_id: LibraryId,
    query: &str,
    scope_keys: &[String],
    limit: usize,
    need_embeddings: bool,
    base_dir: Option<&str>,
) -> Result<PassageSearchSnapshot, HostError> {
    let lex_limit = limit.clamp(20, 100);
    let (lexical_hits, note_keys) =
        query_scoped_fts_with_notes(db, library_id, query, scope_keys, lex_limit, 0)?;

    let mut stored_model_version = None;
    let mut chunks: Vec<(ChunkMeta, [i8; EMBED_DIM])> = Vec::new();
    if need_embeddings {
        let has_emb = !db
            .query_rows(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'itemEmbeddings'",
                &[],
            )
            .map_err(core_err_to_host)?
            .is_empty();
        if has_emb {
            stored_model_version = db
                .query_rows(
                    "SELECT value FROM embeddingsMeta WHERE key = 'modelVersion'",
                    &[],
                )
                .map_err(core_err_to_host)?
                .into_iter()
                .next()
                .and_then(|r| r.get_str("value").map(str::to_owned));
            let keys_json = serde_json::to_string(scope_keys)
                .map_err(|_| HostError::Internal("failed to encode scope keys".to_owned()))?;
            let emb_rows = db
                .query_rows(
                    "SELECT e.item_key, e.chunk_index, e.embedding, e.attachment_key, e.page_num
                     FROM json_each(?1) j
                     JOIN itemEmbeddings e ON e.item_key = j.value
                     WHERE e.embedding IS NOT NULL
                     ORDER BY e.item_key ASC, e.chunk_index ASC",
                    &[SqlValue::Text(keys_json)],
                )
                .map_err(core_err_to_host)?;
            for row in emb_rows {
                let Some(item_key) = row.get_str("item_key") else {
                    continue;
                };
                let Some(blob) = row.get_blob("embedding") else {
                    continue;
                };
                if blob.len() != EMBED_DIM {
                    continue;
                }
                let mut vec = [0i8; EMBED_DIM];
                for (dst, &src) in vec.iter_mut().zip(blob.iter()) {
                    *dst = src as i8;
                }
                chunks.push((
                    ChunkMeta {
                        item_key: item_key.to_owned(),
                        chunk_index: row.get_i64("chunk_index").unwrap_or(0) as i32,
                        attachment_key: row.get_str("attachment_key").map(str::to_owned),
                        page_num: row.get_i64("page_num").and_then(|p| u32::try_from(p).ok()),
                    },
                    vec,
                ));
            }
        }
    }

    // Load metadata & fulltext only for lexical hits and distinct chunk items (bounded).
    let mut candidate_keys: BTreeSet<String> = lexical_hits.iter().map(|h| h.key.clone()).collect();
    for (m, _) in &chunks {
        candidate_keys.insert(m.item_key.clone());
    }
    let mut item_meta = HashMap::with_capacity(candidate_keys.len());
    for key in candidate_keys.into_iter().take(64) {
        let title = db
            .query_rows(
                "SELECT title FROM items WHERE key = ? AND deleted = 0",
                &[SqlValue::Text(key.clone())],
            )
            .map_err(core_err_to_host)?
            .first()
            .and_then(|r| {
                r.get_str("title")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        let att_rows = db
            .query_rows(
                "SELECT i.key, f.content
                 FROM items i
                 LEFT JOIN fulltext f ON f.attachment_key = i.key
                 WHERE (i.parent_key = ?1 OR i.key = ?1)
                   AND i.item_type = 'attachment'
                   AND i.deleted = 0
                 ORDER BY (CASE WHEN f.content IS NOT NULL AND length(f.content) > 0 THEN 0 ELSE 1 END), i.date_added, i.key
                 LIMIT 1",
                &[SqlValue::Text(key.clone())],
            )
            .map_err(core_err_to_host)?;
        let (primary_attachment_key, fulltext) = match att_rows.first() {
            Some(r) => (
                r.get_str("key").map(str::to_owned),
                r.get_str("content")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            ),
            None => (None, None),
        };
        let resolved_path = match primary_attachment_key.as_deref() {
            Some(ak) => get_attachment_with_base(db, ak, base_dir)
                .ok()
                .flatten()
                .and_then(|a| a.path),
            None => None,
        };
        item_meta.insert(
            key,
            PassageItemMeta {
                title,
                primary_attachment_key,
                resolved_path,
                fulltext,
            },
        );
    }

    Ok(PassageSearchSnapshot {
        lexical_hits,
        note_keys,
        stored_model_version,
        chunks,
        item_meta,
    })
}

fn choose_best_page_and_passage(
    pages: &[&str],
    preferred_page: Option<u32>,
    fts_snippet: Option<&str>,
    terms: &[zn_search::search::query::Term],
) -> (u32, String) {
    let term_lowers: Vec<String> = terms.iter().map(|t| t.text.to_ascii_lowercase()).collect();
    let best_page_idx = if let Some(p) = preferred_page.filter(|&p| p >= 1) {
        (p as usize)
            .saturating_sub(1)
            .min(pages.len().saturating_sub(1))
    } else if !pages.is_empty() && !term_lowers.is_empty() {
        let mut best = (0usize, 0usize);
        for (idx, content) in pages.iter().enumerate() {
            let lower = content.to_ascii_lowercase();
            let score: usize = term_lowers
                .iter()
                .filter(|t| lower.contains(t.as_str()))
                .count();
            if score > best.0 {
                best = (score, idx);
            }
        }
        best.1
    } else {
        0
    };

    let page_num = (best_page_idx + 1) as u32;
    if let Some(page_text) = pages.get(best_page_idx).filter(|s| !s.trim().is_empty()) {
        let passage = extract_short_passage(page_text, &term_lowers, 320);
        if !passage.is_empty() {
            return (page_num, passage);
        }
    }
    let clean_snip = fts_snippet
        .unwrap_or("")
        .replace("<mark>", "")
        .replace("</mark>", "");
    (page_num, clean_snip)
}

fn extract_short_passage(page_text: &str, term_lowers: &[String], max_chars: usize) -> String {
    let collapsed = page_text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let lower = collapsed.to_ascii_lowercase();
    let hit_byte = term_lowers
        .iter()
        .filter_map(|t| lower.find(t.as_str()))
        .min()
        .unwrap_or(0);
    let hit_char = collapsed[..hit_byte.min(collapsed.len())].chars().count();
    let start_char = hit_char.saturating_sub(max_chars / 3);
    let slice: String = collapsed.chars().skip(start_char).take(max_chars).collect();
    if start_char > 0 {
        format!("…{slice}…")
    } else {
        format!("{slice}…")
    }
}

fn fallback_find_in_paper_chunks(
    db: &dyn SqlBackend,
    _library_id: LibraryId,
    attachment_key: &str,
    parent_item_key: Option<&ItemKey>,
    query: &str,
    limit: usize,
) -> Result<Vec<PaperFindHitProjection>, HostError> {
    let rows = db
        .query_rows(
            "SELECT content FROM fulltext WHERE attachment_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )
        .map_err(core_err_to_host)?;
    let Some(content) = rows.first().and_then(|r| r.get_str("content")) else {
        return Ok(Vec::new());
    };
    let pages = split_fulltext_pages(content);
    let q_words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 2)
        .collect();
    if q_words.is_empty() {
        return Ok(Vec::new());
    }
    let cite_key = parent_item_key
        .map(ItemKey::as_str)
        .unwrap_or(attachment_key);
    let mut scored: Vec<(usize, usize, String)> = Vec::new();
    for (idx, page_text) in pages.iter().enumerate() {
        let lower = page_text.to_ascii_lowercase();
        let hits = q_words
            .iter()
            .filter(|w| lower.contains(w.as_str()))
            .count();
        if hits > 0 {
            scored.push((
                hits,
                idx + 1,
                extract_short_passage(page_text, &q_words, 260),
            ));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(scored
        .into_iter()
        .take(limit)
        .map(|(_, page, text)| PaperFindHitProjection {
            line: page as u32,
            page: page as u32,
            page_label: page.to_string(),
            kind: "chunk".to_owned(),
            section: None,
            text,
            citation: EvidenceRef::from_raw(cite_key, page as u32)
                .ok()
                .map(|e| e.format_ref()),
        })
        .collect())
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("<br/>"),
            _ => out.push(ch),
        }
    }
    out
}

fn commit_proposal_atomic(
    db: &dyn SqlBackend,
    req: &CommitRequest,
    origin: &str,
    now_iso: &str,
) -> Result<CommitOutcome, HostError> {
    let key = req.target.primary_key();
    let current = resolve_resource_db(db, key)?;
    if current.target != req.target {
        return Ok(CommitOutcome::Denied("resource target changed".to_owned()));
    }
    if current.version != req.expected_version {
        return Ok(CommitOutcome::Stale {
            actual_version: current.version,
        });
    }

    let lib_i64 = library_of_item(db, key)
        .map_err(core_err_to_host)?
        .ok_or(HostError::NotFound)?;
    if let Err(err) = assert_writable(db, lib_i64) {
        return Ok(CommitOutcome::Denied(sanitize_host_msg(&err.to_string())));
    }
    if let Err(err) = assert_item_writable(db, key) {
        return Ok(CommitOutcome::Denied(sanitize_host_msg(&err.to_string())));
    }

    let batch_opts = BatchOptions {
        origin: Some(origin.to_owned()),
        skip_notify: false,
        own_storage_dir: None,
        storage_cfg: None,
        now_iso: Some(now_iso.to_owned()),
    };

    match &req.action {
        ProposalAction::UpdateItem { fields } => {
            if !matches!(req.target, ResourceTarget::Item { .. }) {
                return Ok(CommitOutcome::Denied(
                    "update_item requires an item target".to_owned(),
                ));
            }
            let patch = build_item_patch(fields)?;
            let expected_modified = db
                .query_rows(
                    "SELECT date_modified FROM items WHERE key = ?",
                    &[SqlValue::Text(key.to_owned())],
                )
                .map_err(core_err_to_host)?
                .first()
                .and_then(|r| r.get_str("date_modified").map(str::to_owned));
            let mut val = json!({
                "key": key,
                "patch": patch,
            });
            if let Some(exp) = expected_modified
                && let Some(m) = val.as_object_mut()
            {
                m.insert("expectedModified".to_owned(), Value::String(exp));
            }
            run_batch(
                db,
                &[BatchChange {
                    tag: "update-item".to_owned(),
                    val,
                }],
                &batch_opts,
            )
            .map_err(batch_err_to_host)?;
        }
        ProposalAction::AddTags { tags } => {
            let tag_objs: Vec<Value> = tags
                .iter()
                .map(|t| json!({ "name": t, "kind": "manual" }))
                .collect();
            run_batch(
                db,
                &[BatchChange {
                    tag: "add-tags".to_owned(),
                    val: json!({ "items": [key], "tags": tag_objs }),
                }],
                &batch_opts,
            )
            .map_err(batch_err_to_host)?;
        }
        ProposalAction::RemoveTags { tags } => {
            let tag_objs: Vec<Value> = tags.iter().map(|t| json!({ "name": t })).collect();
            run_batch(
                db,
                &[BatchChange {
                    tag: "remove-tags".to_owned(),
                    val: json!({ "items": [key], "tags": tag_objs }),
                }],
                &batch_opts,
            )
            .map_err(batch_err_to_host)?;
        }
        ProposalAction::AddNote { body } => {
            if !matches!(req.target, ResourceTarget::Item { .. }) {
                return Ok(CommitOutcome::Denied(
                    "add_note requires an item target".to_owned(),
                ));
            }
            let note_html = format!(
                "<div data-schema-version=\"9\"><p>{}</p></div>",
                escape_html(body)
            );
            run_batch(
                db,
                &[BatchChange {
                    tag: "create-item".to_owned(),
                    val: json!({
                        "library": lib_i64,
                        "data": {
                            "itemType": "note",
                            "parentItem": key,
                            "note": note_html,
                        }
                    }),
                }],
                &batch_opts,
            )
            .map_err(batch_err_to_host)?;
        }
        ProposalAction::CreateAnnotation {
            page,
            annotation_type,
            text,
            comment,
            color,
        } => {
            if !matches!(req.target, ResourceTarget::Attachment { .. }) {
                return Ok(CommitOutcome::Denied(
                    "create_annotation requires an attachment target".to_owned(),
                ));
            }
            let ann_id = new_annotation_key(db).map_err(core_err_to_host)?;
            let page_index = page.saturating_sub(1);
            let sort_index = format!("{page_index:05}|000000|00000");
            let mut ann_obj = Map::new();
            ann_obj.insert("id".to_owned(), Value::String(ann_id));
            ann_obj.insert("type".to_owned(), Value::String(annotation_type.clone()));
            ann_obj.insert("sortIndex".to_owned(), Value::String(sort_index));
            ann_obj.insert("pageLabel".to_owned(), Value::String(page.to_string()));
            ann_obj.insert("position".to_owned(), json!({ "pageIndex": page_index }));
            ann_obj.insert("dateModified".to_owned(), Value::String(now_iso.to_owned()));
            if let Some(t) = text {
                ann_obj.insert("text".to_owned(), Value::String(t.clone()));
            }
            if let Some(c) = comment {
                ann_obj.insert("comment".to_owned(), Value::String(c.clone()));
            }
            if let Some(col) = color {
                ann_obj.insert("color".to_owned(), Value::String(col.clone()));
            }
            upsert_annotations_at(db, key, &[Value::Object(ann_obj)], Some(now_iso))
                .map_err(core_err_to_host)?;
            // Re-index parent (or standalone attachment) so search picks up annotation text/comment.
            let parent_key = db
                .query_rows(
                    "SELECT parent_key FROM items WHERE key = ?",
                    &[SqlValue::Text(key.to_owned())],
                )
                .map_err(core_err_to_host)?
                .first()
                .and_then(|r| r.get_str("parent_key").map(str::to_owned));
            let index_target = parent_key.as_deref().unwrap_or(key);
            index_item(db, index_target).map_err(core_err_to_host)?;
        }
    }

    let updated = resolve_resource_db(db, key)?;
    Ok(CommitOutcome::Committed {
        new_version: updated.version,
    })
}

fn build_item_patch(fields: &BTreeMap<String, String>) -> Result<Map<String, Value>, HostError> {
    let mut patch = Map::new();
    for (k, v) in fields {
        if matches!(
            k.as_str(),
            "key"
                | "itemType"
                | "parentItem"
                | "dateAdded"
                | "dateModified"
                | "deleted"
                | "version"
                | "collections"
                | "tags"
        ) {
            return Err(HostError::Denied(
                "protected item field cannot be modified".to_owned(),
            ));
        }
        patch.insert(k.clone(), Value::String(v.clone()));
    }
    Ok(patch)
}
