#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex, OnceLock};
#[cfg(target_arch = "wasm32")]
use std::sync::{Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::pdf_engine::{PdfDocumentData, ReaderAnnotation};
use crate::reading_view::{build_structured_blocks_for_page, ReflowBlock};

/// Maximum number of per-document reader sessions persisted in `reader_sessions.json`.
pub const MAX_RECENT_SESSIONS: usize = 200;

// ------------------------------------------------------------------------------------------------
// 1. Per-Document Reader Session Persistence
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderSession {
    pub current_page: usize,
    /// `"fit-width"` | `"fit-page"` | `"fixed"`
    pub zoom_mode: String,
    pub zoom_scale: f32,
    pub rotation: u16,
    /// `"normal"` | `"dark"` | `"sepia"`
    pub appearance: String,
    /// The appearance was chosen for this document in the toolbar. Otherwise the document follows
    /// the setting. Older sessions have no such mark and follow the setting too: they saved every
    /// document's appearance, chosen or not.
    pub appearance_chosen: bool,
    pub spread_two_up: bool,
    /// `"vertical"` | `"horizontal"` | `"wrapped"` (View menu; default in Settings › Reader)
    pub scroll_mode: String,
    /// `"none"` | `"odd"` | `"even"` (new); `spread_two_up` stays for legacy sessions
    pub spread_mode: String,
    /// Per-page own rotations in degrees, by raw page index (Rotate Pages writes the file).
    pub page_rotations: Vec<(usize, u16)>,
    /// Display order of raw page indexes after Delete Pages wrote the file.
    pub page_order: Vec<usize>,
    /// Main-axis scroll offset where the reader left off, in css px (same zoom).
    pub scroll_y: f32,
    pub sidebar_open: bool,
    /// `"thumbnails"` | `"outline"` | `"annotations"` | `"find"` | `"references"` | `"cited-by"` | `"figures"` | `"info"`
    /// `None` in legacy sessions saved before the right panel merged into the left sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_tab: Option<String>,
    /// Legacy persisted visibility of the former right panel (mapped into the left sidebar on load).
    pub right_panel_open: bool,
    /// Legacy `"references"` | `"cited-by"` | `"figures"` | `"info"`
    pub right_panel_tab: String,
    pub reading_view: bool,
    /// `"Source Serif 4"` | `"Literata"` | `"Inter"`
    pub reading_font: String,
    pub reading_font_size: f32,
    pub reading_measure: f32,
    /// `(page, word)` where Read Aloud last was, to carry on from there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_aloud_at: Option<(usize, usize)>,
    /// The bar that offers to recognise scanned pages was closed, or has done its work.
    pub text_bar_dismissed: bool,
}

impl ReaderSession {
    /// The page appearance chosen for this document, or `None` when it follows the setting.
    pub fn own_appearance(&self) -> Option<&str> {
        self.appearance_chosen.then_some(self.appearance.as_str())
    }

    /// Resolve `(sidebar_open, sidebar_tab_id)` for the merged left sidebar.
    ///
    /// Legacy sessions saved before the right panel merged into the left sidebar have
    /// `sidebar_tab == None`: if `right_panel_open` was true, open the left sidebar on
    /// the mapped former right-panel tab so saved settings keep working.
    pub fn resolved_sidebar_state(&self) -> (bool, &str) {
        if let Some(tab) = self.sidebar_tab.as_deref().filter(|s| !s.is_empty()) {
            return (self.sidebar_open, tab);
        }
        if self.right_panel_open {
            let mapped = match self.right_panel_tab.as_str() {
                "cited-by" => "cited-by",
                "figures" => "figures",
                "info" => "info",
                _ => "references",
            };
            return (true, mapped);
        }
        (self.sidebar_open, "thumbnails")
    }
}

impl Default for ReaderSession {
    fn default() -> Self {
        Self {
            current_page: 0,
            zoom_mode: "fit-width".to_owned(),
            zoom_scale: 1.0,
            rotation: 0,
            appearance: "normal".to_owned(),
            appearance_chosen: false,
            spread_two_up: false,
            scroll_mode: "vertical".to_owned(),
            spread_mode: "none".to_owned(),
            page_rotations: Vec::new(),
            page_order: Vec::new(),
            scroll_y: 0.0,
            sidebar_open: true,
            sidebar_tab: None,
            right_panel_open: false,
            right_panel_tab: "references".to_owned(),
            reading_view: false,
            reading_font: "Literata".to_owned(),
            reading_font_size: 17.0,
            reading_measure: 720.0,
            read_aloud_at: None,
            text_bar_dismissed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionEntry {
    doc_id: String,
    updated_ms: u64,
    session: ReaderSession,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SessionStore {
    entries: Vec<SessionEntry>,
}

#[cfg(not(target_arch = "wasm32"))]
fn sessions_file_path() -> Option<PathBuf> {
    if let Some(dir) = zn_ui_theme::platform::config_dir_override() {
        return Some(dir.join("reader_sessions.json"));
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
            })?;
        Some(base.join("zotero-next-gpui").join("reader_sessions.json"))
    }
    #[cfg(target_os = "macos")]
    {
        let base = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|p| PathBuf::from(p).join("Library").join("Application Support"))?;
        Some(base.join("zotero-next-gpui").join("reader_sessions.json"))
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|p| PathBuf::from(p).join(".config"))
            })?;
        Some(base.join("zotero-next-gpui").join("reader_sessions.json"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(target_arch = "wasm32")]
fn now_epoch_ms() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static MONOTONIC_TICK: AtomicU64 = AtomicU64::new(1);
    MONOTONIC_TICK.fetch_add(1, Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_store_from_path(path: &Path) -> SessionStore {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return SessionStore::default();
    };
    serde_json::from_str::<SessionStore>(&raw).unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
fn write_store_atomic(path: &Path, store: &SessionStore) {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Ok(json) = serde_json::to_string_pretty(store) else {
        return;
    };

    let tmp_path = path.with_extension("json.tmp");
    if std::fs::write(&tmp_path, &json).is_ok() {
        if std::fs::rename(&tmp_path, path).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(&tmp_path);
    }
    let _ = std::fs::write(path, json);
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
fn load_reader_session_from_path(path: &Path, doc_id: &str) -> Option<ReaderSession> {
    let key = doc_id.trim();
    if key.is_empty() {
        return None;
    }
    let store = read_store_from_path(path);
    store
        .entries
        .into_iter()
        .find(|e| e.doc_id == key)
        .map(|e| e.session)
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
fn save_reader_session_to_path(path: &Path, doc_id: &str, session: &ReaderSession) {
    let key = doc_id.trim();
    if key.is_empty() {
        return;
    }

    let mut store = read_store_from_path(path);
    store.entries.retain(|e| e.doc_id != key);
    store.entries.insert(
        0,
        SessionEntry {
            doc_id: key.to_owned(),
            updated_ms: now_epoch_ms(),
            session: session.clone(),
        },
    );
    if store.entries.len() > MAX_RECENT_SESSIONS {
        store.entries.truncate(MAX_RECENT_SESSIONS);
    }

    write_store_atomic(path, &store);
}

#[cfg(not(target_arch = "wasm32"))]
const SESSION_DEBOUNCE: Duration = Duration::from_millis(800);

#[cfg(not(target_arch = "wasm32"))]
struct CachedSessionStore {
    path: PathBuf,
    entries: HashMap<String, (u64, ReaderSession)>,
    dirty: bool,
    dirty_gen: u64,
    last_dirty_at: Option<Instant>,
    flusher_running: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl CachedSessionStore {
    fn load_for(path: &Path) -> Self {
        let disk = read_store_from_path(path);
        let mut entries = HashMap::with_capacity(disk.entries.len());
        for entry in disk.entries {
            entries
                .entry(entry.doc_id)
                .or_insert((entry.updated_ms, entry.session));
        }
        Self {
            path: path.to_path_buf(),
            entries,
            dirty: false,
            dirty_gen: 0,
            last_dirty_at: None,
            flusher_running: false,
        }
    }

    fn to_session_store(&self) -> SessionStore {
        let mut entries: Vec<SessionEntry> = self
            .entries
            .iter()
            .map(|(doc_id, (updated_ms, session))| SessionEntry {
                doc_id: doc_id.clone(),
                updated_ms: *updated_ms,
                session: session.clone(),
            })
            .collect();
        entries.sort_by(|a, b| {
            b.updated_ms
                .cmp(&a.updated_ms)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        if entries.len() > MAX_RECENT_SESSIONS {
            entries.truncate(MAX_RECENT_SESSIONS);
        }
        SessionStore { entries }
    }

    fn upsert(&mut self, key: &str, session: &ReaderSession) {
        let ts = now_epoch_ms();
        let prev_max = self
            .entries
            .values()
            .map(|(ms, _)| *ms)
            .max()
            .unwrap_or(0);
        let updated_ms = ts.max(prev_max.saturating_add(1));
        self.entries
            .insert(key.to_owned(), (updated_ms, session.clone()));
        if self.entries.len() > MAX_RECENT_SESSIONS {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (ms, _))| *ms)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.dirty = true;
        self.dirty_gen = self.dirty_gen.wrapping_add(1);
        self.last_dirty_at = Some(Instant::now());
    }
}

#[cfg(not(target_arch = "wasm32"))]
static SESSION_STORE: OnceLock<(Mutex<Option<CachedSessionStore>>, Condvar)> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn session_store() -> &'static (Mutex<Option<CachedSessionStore>>, Condvar) {
    SESSION_STORE.get_or_init(|| (Mutex::new(None), Condvar::new()))
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_store_loaded_for(path: &Path) {
    let (lock, _cvar) = session_store();
    let old_dirty: Option<(PathBuf, SessionStore)> = {
        let guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        match guard.as_ref() {
            Some(cache) if cache.path == path => return,
            Some(cache) if cache.dirty => Some((cache.path.clone(), cache.to_session_store())),
            _ => None,
        }
    };
    if let Some((old_path, old_store)) = old_dirty {
        write_store_atomic(&old_path, &old_store);
    }
    let loaded = CachedSessionStore::load_for(path);
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if guard.as_ref().is_none_or(|c| c.path != path) {
        *guard = Some(loaded);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_session_flusher() {
    let spawned = std::thread::Builder::new()
        .name("zinc-session-save".into())
        .spawn(|| {
            let (lock, cvar) = session_store();
            loop {
                let snapshot = {
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    let Some(cache) = guard.as_mut() else {
                        break;
                    };
                    if !cache.dirty {
                        cache.flusher_running = false;
                        break;
                    }
                    let elapsed = cache
                        .last_dirty_at
                        .map_or(SESSION_DEBOUNCE, |t| t.elapsed());
                    if elapsed < SESSION_DEBOUNCE {
                        let wait = SESSION_DEBOUNCE - elapsed;
                        let _ = cvar.wait_timeout(guard, wait);
                        continue;
                    }
                    let path = cache.path.clone();
                    let store = cache.to_session_store();
                    let dirty_gen = cache.dirty_gen;
                    (path, store, dirty_gen)
                };
                write_store_atomic(&snapshot.0, &snapshot.1);
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                if let Some(cache) = guard.as_mut() {
                    if cache.path == snapshot.0 && cache.dirty_gen == snapshot.2 {
                        cache.dirty = false;
                        cache.last_dirty_at = None;
                        cache.flusher_running = false;
                        break;
                    }
                } else {
                    break;
                }
            }
        });
    if spawned.is_err() {
        let (lock, _) = session_store();
        if let Ok(mut guard) = lock.lock()
            && let Some(cache) = guard.as_mut()
        {
            cache.flusher_running = false;
        }
        flush_reader_sessions_now();
    }
}

/// Immediately flush any pending in-memory reader session changes to disk.
///
/// Called on reader release, app shutdown, and tests that verify on-disk persistence.
pub fn flush_reader_sessions_now() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (lock, cvar) = session_store();
        let snapshot = {
            let guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let Some(cache) = guard.as_ref() else {
                return;
            };
            if !cache.dirty {
                return;
            }
            (cache.path.clone(), cache.to_session_store(), cache.dirty_gen)
        };
        write_store_atomic(&snapshot.0, &snapshot.1);
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(cache) = guard.as_mut()
            && cache.path == snapshot.0
            && cache.dirty_gen == snapshot.2
        {
            cache.dirty = false;
            cache.last_dirty_at = None;
        }
        cvar.notify_all();
    }
}

#[cfg(target_arch = "wasm32")]
fn memory_session_store() -> &'static Mutex<SessionStore> {
    static STORE: OnceLock<Mutex<SessionStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(SessionStore::default()))
}

/// Load a previously saved reader session for `doc_id` from the process-wide in-memory cache
/// (lazily hydrated once from `reader_sessions.json` on desktop, or in-memory on `wasm32`).
pub fn load_reader_session(doc_id: &str) -> Option<ReaderSession> {
    let key = doc_id.trim();
    if key.is_empty() {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = sessions_file_path()?;
        ensure_store_loaded_for(&path);
        let (lock, _) = session_store();
        let guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard
            .as_ref()
            .and_then(|cache| cache.entries.get(key))
            .map(|(_, session)| session.clone())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let store = memory_session_store().lock().ok()?;
        store
            .entries
            .iter()
            .find(|e| e.doc_id == key)
            .map(|e| e.session.clone())
    }
}

/// Persist the reader session for `doc_id`, keeping up to `MAX_RECENT_SESSIONS` (200) recent documents.
///
/// Updates the in-memory session cache in O(1) and coalesces disk writes onto a background thread
/// after 800 ms idle so rapid zoom/page/view changes never block the UI thread.
pub fn save_reader_session(doc_id: &str, session: &ReaderSession) {
    let key = doc_id.trim();
    if key.is_empty() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(path) = sessions_file_path() else {
            return;
        };
        ensure_store_loaded_for(&path);
        let should_spawn = {
            let (lock, cvar) = session_store();
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let Some(cache) = guard.as_mut() else {
                return;
            };
            cache.upsert(key, session);
            cvar.notify_all();
            if !cache.flusher_running {
                cache.flusher_running = true;
                true
            } else {
                false
            }
        };
        if should_spawn {
            spawn_session_flusher();
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Ok(mut store) = memory_session_store().lock() {
            store.entries.retain(|e| e.doc_id != key);
            store.entries.insert(
                0,
                SessionEntry {
                    doc_id: key.to_owned(),
                    updated_ms: now_epoch_ms(),
                    session: session.clone(),
                },
            );
            if store.entries.len() > MAX_RECENT_SESSIONS {
                store.entries.truncate(MAX_RECENT_SESSIONS);
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// 2. Annotation Filter Model
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnnotationFilter {
    pub color: Option<String>,
    pub tag: Option<String>,
    pub query: String,
}

impl AnnotationFilter {
    /// Returns `true` if the annotation satisfies all active color, tag, and text-query predicates.
    pub fn matches(&self, ann: &ReaderAnnotation) -> bool {
        if let Some(filter_color) = self
            .color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !colors_match(filter_color, &ann.color) {
                return false;
            }
        }

        if let Some(filter_tag) = self.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let has_tag = ann
                .tags
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case(filter_tag));
            if !has_tag {
                return false;
            }
        }

        let q = self.query.trim().to_lowercase();
        if !q.is_empty() {
            let in_text = ann
                .text
                .as_deref()
                .is_some_and(|t| t.to_lowercase().contains(&q));
            let in_comment = ann.comment.to_lowercase().contains(&q);
            let in_author = ann.author_name.to_lowercase().contains(&q);
            let in_tags = ann.tags.iter().any(|t| t.to_lowercase().contains(&q));
            if !(in_text || in_comment || in_author || in_tags) {
                return false;
            }
        }

        true
    }

    /// Returns `true` when at least one filter criterion is set.
    pub fn is_active(&self) -> bool {
        self.color.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.tag.as_deref().is_some_and(|s| !s.trim().is_empty())
            || !self.query.trim().is_empty()
    }

    /// Reset all filter criteria.
    pub fn clear(&mut self) {
        self.color = None;
        self.tag = None;
        self.query.clear();
    }
}

fn canonical_hex_for_color(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "yellow" => "#ffd400".to_owned(),
        "red" => "#ff6666".to_owned(),
        "green" => "#5fb236".to_owned(),
        "blue" => "#2ea8e5".to_owned(),
        "purple" | "magenta" => "#a28ae5".to_owned(),
        "orange" => "#f19837".to_owned(),
        "gray" | "grey" => "#aaaaaa".to_owned(),
        other => {
            if other.starts_with('#') {
                other.to_owned()
            } else if other.len() == 6 && other.chars().all(|c| c.is_ascii_hexdigit()) {
                format!("#{other}")
            } else {
                other.to_owned()
            }
        }
    }
}

fn colors_match(filter_color: &str, ann_color: &str) -> bool {
    canonical_hex_for_color(filter_color) == canonical_hex_for_color(ann_color)
}

// ------------------------------------------------------------------------------------------------
// 3. PDF Page Info & Page Ops Summary
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageOpsSummary {
    pub page_count: usize,
    pub dimensions_label: String,
    pub file_size_label: String,
}

/// Summarize page count, physical page dimensions, and raw PDF file size for the reader info panel.
pub fn summarize_pdf_pages(doc: &PdfDocumentData) -> PageOpsSummary {
    let page_count = doc.page_count();
    let dimensions_label = format_page_dimensions_label(&doc.page_dims);
    let file_size_label = format_file_size(doc.bytes.len());
    PageOpsSummary {
        page_count,
        dimensions_label,
        file_size_label,
    }
}

fn format_page_dimensions_label(page_dims: &[(f32, f32)]) -> String {
    let Some(&(w, h)) = page_dims.first() else {
        return "Unknown".to_owned();
    };
    let varied = page_dims
        .iter()
        .skip(1)
        .any(|&(pw, ph)| (pw - w).abs() > 4.0 || (ph - h).abs() > 4.0);

    let (short, long) = if w <= h { (w, h) } else { (h, w) };
    let orientation = if w > h + 4.0 { " landscape" } else { "" };

    let base = if (short - 612.0).abs() <= 4.0 && (long - 792.0).abs() <= 4.0 {
        format!("US Letter{orientation} (8.5 × 11 in)")
    } else if (short - 595.28).abs() <= 4.5 && (long - 841.89).abs() <= 4.5 {
        format!("A4{orientation} (210 × 297 mm)")
    } else if (short - 612.0).abs() <= 4.0 && (long - 1008.0).abs() <= 4.0 {
        format!("US Legal{orientation} (8.5 × 14 in)")
    } else if (short - 419.53).abs() <= 4.5 && (long - 595.28).abs() <= 4.5 {
        format!("A5{orientation} (148 × 210 mm)")
    } else {
        let w_in = w / 72.0;
        let h_in = h / 72.0;
        format!(
            "{w_in:.1} × {h_in:.1} in ({:.0} × {:.0} pt)",
            w.round(),
            h.round()
        )
    };

    if varied {
        format!("{base} (varied)")
    } else {
        base
    }
}

fn format_file_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.2} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Export a single PDF page's reflowed content as clean Markdown suitable for copying or notes.
pub fn export_page_text_markdown(doc: &PdfDocumentData, page_index: usize) -> String {
    if page_index >= doc.page_count() {
        return String::new();
    }

    let blocks = build_structured_blocks_for_page(doc, page_index);
    if blocks.is_empty() {
        return doc
            .page_texts
            .get(page_index)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
    }

    let mut sections: Vec<String> = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            ReflowBlock::Heading { level, text, .. } => {
                let hashes = "#".repeat(level.clamp(1, 4) as usize);
                sections.push(format!("{hashes} {text}"));
            }
            ReflowBlock::Paragraph { text, .. } => {
                sections.push(text);
            }
            ReflowBlock::FigureCallout { label, caption, .. } => {
                if caption.trim().is_empty() {
                    sections.push(format!("> **{label}**"));
                } else {
                    sections.push(format!("> **{label}.** {caption}"));
                }
            }
            ReflowBlock::Table {
                label,
                caption,
                headers,
                rows,
                ..
            } => {
                let mut md = String::new();
                if let Some(lbl) = label {
                    md.push_str(&format!("**{lbl}**"));
                    if let Some(cap) = caption {
                        if !cap.trim().is_empty() {
                            md.push_str(&format!(" — {}", cap.trim()));
                        }
                    }
                    md.push_str("\n\n");
                }
                if !headers.is_empty() {
                    md.push_str("| ");
                    md.push_str(&headers.join(" | "));
                    md.push_str(" |\n| ");
                    md.push_str(
                        &headers
                            .iter()
                            .map(|_| "---")
                            .collect::<Vec<_>>()
                            .join(" | "),
                    );
                    md.push_str(" |\n");
                }
                for row in rows {
                    md.push_str("| ");
                    md.push_str(&row.join(" | "));
                    md.push_str(" |\n");
                }
                if !md.trim().is_empty() {
                    sections.push(md.trim_end().to_owned());
                }
            }
            ReflowBlock::ReferenceListItem { index, text, .. } => {
                sections.push(format!("{index}. {text}"));
            }
        }
    }
    sections.join("\n\n")
}

// ------------------------------------------------------------------------------------------------
// 4. Unit Tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pdf_engine::{NormalizedRect, TextWord};
    use crate::reading_view::{build_structured_blocks, detect_two_column_layout};

    fn sample_annotation(
        id: &str,
        color: &str,
        text: Option<&str>,
        comment: &str,
        tags: &[&str],
    ) -> ReaderAnnotation {
        ReaderAnnotation {
            id: id.to_owned(),
            annotation_type: "highlight".to_owned(),
            text: text.map(str::to_owned),
            comment: comment.to_owned(),
            color: color.to_owned(),
            page_index: 0,
            rects: vec![NormalizedRect {
                x: 0.1,
                y: 0.2,
                w: 0.3,
                h: 0.02,
            }],
            author_name: "Ada Lovelace".to_owned(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            ink_paths: Vec::new(),
        }
    }

    fn word(text: &str, x: f32, y: f32, w: f32, h: f32, line: u32) -> TextWord {
        TextWord {
            text: text.to_owned(),
            x,
            y,
            w,
            h,
            line,
            vertical: false,
            style: Default::default(),
        }
    }

    #[test]
    fn annotation_filter_matches_color_tag_and_query() {
        let ann = sample_annotation(
            "A1",
            "#FFD400",
            Some("Transformer attention scales quadratically"),
            "Check memory footprint in Section 3",
            &["methods", "Important"],
        );

        let empty = AnnotationFilter::default();
        assert!(!empty.is_active());
        assert!(empty.matches(&ann));

        // Color match (case-insensitive hex & Zotero color name)
        let f_hex = AnnotationFilter {
            color: Some("#ffd400".to_owned()),
            ..Default::default()
        };
        assert!(f_hex.is_active());
        assert!(f_hex.matches(&ann));

        let f_name = AnnotationFilter {
            color: Some("yellow".to_owned()),
            ..Default::default()
        };
        assert!(f_name.matches(&ann));

        let f_wrong_color = AnnotationFilter {
            color: Some("#2ea8e5".to_owned()),
            ..Default::default()
        };
        assert!(!f_wrong_color.matches(&ann));

        // Tag match (case-insensitive)
        let f_tag = AnnotationFilter {
            tag: Some("important".to_owned()),
            ..Default::default()
        };
        assert!(f_tag.matches(&ann));

        let f_missing_tag = AnnotationFilter {
            tag: Some("results".to_owned()),
            ..Default::default()
        };
        assert!(!f_missing_tag.matches(&ann));

        // Query match across quote, comment, author, and tags
        let f_quote = AnnotationFilter {
            query: "QUADRATICALLY".to_owned(),
            ..Default::default()
        };
        assert!(f_quote.matches(&ann));

        let f_comment = AnnotationFilter {
            query: "memory footprint".to_owned(),
            ..Default::default()
        };
        assert!(f_comment.matches(&ann));

        let f_author = AnnotationFilter {
            query: "lovelace".to_owned(),
            ..Default::default()
        };
        assert!(f_author.matches(&ann));

        let f_no_hit = AnnotationFilter {
            query: "nonexistent phrase".to_owned(),
            ..Default::default()
        };
        assert!(!f_no_hit.matches(&ann));

        // Combined predicates
        let f_combo = AnnotationFilter {
            color: Some("#ffd400".to_owned()),
            tag: Some("methods".to_owned()),
            query: "section 3".to_owned(),
        };
        assert!(f_combo.matches(&ann));
    }

    #[test]
    fn reader_session_serde_round_trip() {
        let original = ReaderSession {
            current_page: 7,
            zoom_mode: "fixed".to_owned(),
            zoom_scale: 1.35,
            rotation: 90,
            appearance: "sepia".to_owned(),
            appearance_chosen: true,
            spread_two_up: true,
            scroll_mode: "wrapped".to_owned(),
            spread_mode: "odd".to_owned(),
            page_rotations: vec![(4, 90)],
            page_order: vec![0, 2, 4, 6],
            scroll_y: 0.35,
            sidebar_open: false,
            sidebar_tab: Some("figures".to_owned()),
            right_panel_open: false,
            right_panel_tab: "figures".to_owned(),
            reading_view: true,
            reading_font: "Source Serif 4".to_owned(),
            reading_font_size: 19.0,
            reading_measure: 860.0,
            read_aloud_at: Some((3, 41)),
            text_bar_dismissed: true,
        };

        let json = serde_json::to_string_pretty(&original).expect("serialize ReaderSession");
        let decoded: ReaderSession =
            serde_json::from_str(&json).expect("deserialize ReaderSession");
        assert_eq!(decoded, original);
        assert_eq!(decoded.scroll_mode, "wrapped");
        assert_eq!(decoded.spread_mode, "odd");
        assert_eq!(decoded.page_rotations, vec![(4, 90)]);
        assert_eq!(decoded.page_order, vec![0, 2, 4, 6]);
        assert_eq!(decoded.scroll_y, 0.35);

        // Partial JSON fills missing fields from Default cleanly
        let partial: ReaderSession =
            serde_json::from_str(r#"{"current_page": 3, "appearance": "dark"}"#)
                .expect("partial deserialize");
        assert_eq!(partial.current_page, 3);
        assert_eq!(partial.own_appearance(), None, "an old session follows the setting");
        let chosen: ReaderSession =
            serde_json::from_str(r#"{"appearance": "normal", "appearance_chosen": true}"#)
                .expect("chosen");
        assert_eq!(chosen.own_appearance(), Some("normal"));
        assert_eq!(partial.reading_font, "Literata");
        assert_eq!(partial.reading_font_size, 17.0);
        assert_eq!(partial.reading_measure, 720.0);
        assert_eq!(partial.scroll_mode, "vertical");
        assert_eq!(partial.spread_mode, "none");
        assert!(partial.page_rotations.is_empty());
        assert!(partial.page_order.is_empty());
        assert_eq!(partial.scroll_y, 0.0);
        assert_eq!(partial.resolved_sidebar_state(), (true, "thumbnails"));
    }

    #[test]
    fn legacy_right_panel_session_maps_to_merged_sidebar_tab() {
        for (legacy_tab, expected) in [
            ("references", "references"),
            ("cited-by", "cited-by"),
            ("figures", "figures"),
            ("info", "info"),
            ("unknown-legacy", "references"),
        ] {
            let json = format!(
                r#"{{"sidebar_open": false, "right_panel_open": true, "right_panel_tab": "{legacy_tab}"}}"#
            );
            let decoded: ReaderSession = serde_json::from_str(&json).expect("decode legacy");
            assert_eq!(decoded.sidebar_tab, None);
            assert_eq!(decoded.resolved_sidebar_state(), (true, expected));
        }

        // Legacy session with the right panel closed preserves the left sidebar's open flag.
        let closed: ReaderSession = serde_json::from_str(
            r#"{"sidebar_open": false, "right_panel_open": false, "right_panel_tab": "figures"}"#,
        )
        .expect("decode closed legacy");
        assert_eq!(closed.resolved_sidebar_state(), (false, "thumbnails"));

        // New sessions with an explicit sidebar_tab take precedence over legacy fields.
        let explicit: ReaderSession = serde_json::from_str(
            r#"{"sidebar_open": false, "sidebar_tab": "outline", "right_panel_open": true, "right_panel_tab": "figures"}"#,
        )
        .expect("decode explicit");
        assert_eq!(explicit.resolved_sidebar_state(), (false, "outline"));
    }

    #[test]
    fn reader_session_persistence_caps_at_200_recent_docs() {
        let dir = std::env::temp_dir().join(format!(
            "zn_reader_session_test_{}_{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let path = dir.join("reader_sessions.json");

        for i in 0..210usize {
            let mut s = ReaderSession::default();
            s.current_page = i;
            save_reader_session_to_path(&path, &format!("doc-{i}"), &s);
        }

        // Most recent doc should be present; oldest evicted beyond 200
        let newest = load_reader_session_from_path(&path, "doc-209").expect("newest saved");
        assert_eq!(newest.current_page, 209);
        assert!(load_reader_session_from_path(&path, "doc-0").is_none());

        let store = read_store_from_path(&path);
        assert_eq!(store.entries.len(), MAX_RECENT_SESSIONS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sessions_file_path_uses_zotero_next_gpui_config_dir() {
        let p = sessions_file_path().expect("resolved sessions path");
        assert_eq!(
            p.file_name().and_then(|s| s.to_str()),
            Some("reader_sessions.json")
        );
        assert_eq!(p.parent(), Some(zn_ui_theme::platform::app_config_dir().as_path()));
    }

    #[test]
    fn multi_column_reflow_orders_left_column_then_right_column() {
        // Interleaved PDF extraction order (typical of 2-column academic PDFs where left and right
        // column words appear on the same visual y-band).
        let words = vec![
            // Full-width title spanning across x = 0.48..0.52
            word("Scholarly", 0.24, 0.08, 0.14, 0.032, 0),
            word("Reflow", 0.40, 0.08, 0.12, 0.032, 0),
            word("Analysis", 0.54, 0.08, 0.14, 0.032, 0),
            // Row 1: left column + right column
            word("Left", 0.08, 0.20, 0.08, 0.016, 1),
            word("first", 0.17, 0.20, 0.08, 0.016, 1),
            word("line", 0.26, 0.20, 0.08, 0.016, 1),
            word("Right", 0.55, 0.20, 0.08, 0.016, 1),
            word("first", 0.64, 0.20, 0.08, 0.016, 1),
            word("line", 0.73, 0.20, 0.08, 0.016, 1),
            // Row 2: left column + right column
            word("Left", 0.08, 0.225, 0.08, 0.016, 2),
            word("second", 0.17, 0.225, 0.10, 0.016, 2),
            word("[1].", 0.28, 0.225, 0.06, 0.016, 2),
            word("Right", 0.55, 0.225, 0.08, 0.016, 2),
            word("second", 0.64, 0.225, 0.10, 0.016, 2),
            word("[2].", 0.75, 0.225, 0.06, 0.016, 2),
            // Row 3: Figure caption in right column
            word("Figure", 0.55, 0.30, 0.09, 0.015, 3),
            word("1.", 0.65, 0.30, 0.04, 0.015, 3),
            word("Pipeline", 0.70, 0.30, 0.10, 0.015, 3),
            word("overview.", 0.81, 0.30, 0.10, 0.015, 3),
        ];

        assert!(detect_two_column_layout(&words));

        let doc = PdfDocumentData {
            bytes: Arc::new(vec![0u8; 2048]),
            is_demo: false,
            page_dims: vec![(612.0, 792.0)],
            page_labels: Vec::new(),
            page_words: vec![words],
            page_texts: vec![String::new()],
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        };

        let blocks = build_structured_blocks(&doc);
        assert!(
            matches!(
                blocks.first(),
                Some(ReflowBlock::Heading { text, level: 1, .. }) if text == "Scholarly Reflow Analysis"
            ),
            "expected full-width title heading first, got: {blocks:?}"
        );

        let paragraphs: Vec<(&str, &[usize])> = blocks
            .iter()
            .filter_map(|b| match b {
                ReflowBlock::Paragraph {
                    text,
                    inline_citations,
                    ..
                } => Some((text.as_str(), inline_citations.as_slice())),
                _ => None,
            })
            .collect();
        assert_eq!(
            paragraphs.len(),
            2,
            "expected left & right column paragraphs: {blocks:?}"
        );
        assert!(paragraphs[0].0.contains("Left first line"));
        assert!(paragraphs[0].0.contains("Left second [1]."));
        assert_eq!(paragraphs[0].1, &[1]);
        assert!(paragraphs[1].0.contains("Right first line"));
        assert!(paragraphs[1].0.contains("Right second [2]."));
        assert_eq!(paragraphs[1].1, &[2]);

        assert!(
            blocks.iter().any(|b| matches!(
                b,
                ReflowBlock::FigureCallout { label, caption, .. }
                    if label == "Figure 1" && caption == "Pipeline overview."
            )),
            "expected FigureCallout block in: {blocks:?}"
        );

        let summary = summarize_pdf_pages(&doc);
        assert_eq!(summary.page_count, 1);
        assert_eq!(summary.dimensions_label, "US Letter (8.5 × 11 in)");
        assert_eq!(summary.file_size_label, "2.0 KB");

        let md = export_page_text_markdown(&doc, 0);
        assert!(md.contains("# Scholarly Reflow Analysis"));
        assert!(md.contains("Left first line Left second [1]."));
        assert!(md.contains("> **Figure 1.** Pipeline overview."));
    }
}
