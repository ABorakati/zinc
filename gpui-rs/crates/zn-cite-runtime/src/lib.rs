//! Unified native Citation Engine runtime for Zinc.
//!
//! Combines:
//! - Default engine: `citeproc-rs`, a pure-Rust port of `citeproc-js`, built into both desktop
//!   and browser (`wasm32`) builds with persistent per-document sessions (`ZincDocSession`).
//! - Optional engine: `citeproc-js` on a persistent warm background worker thread with LRU-cached
//!   `CSL.Engine` instances, running on V8 (cargo feature `v8`, see `v8_worker`) or pure-Rust
//!   Brimstone (`brimstone_core`, always built in; `ZN_CITE_JS_ENGINE=brimstone`, and the fallback
//!   if V8 cannot start). Enabled automatically whenever a user supplies `citeproc_commonjs.js` via
//!   `ZN_CITEPROC_JS`, `<data_dir>/vendor/citeproc_commonjs.js`,
//!   `<config_dir>/vendor/citeproc_commonjs.js`, or `<exe_dir>/vendor/citeproc_commonjs.js`. In
//!   the browser edition (`wasm32`), `citeproc-js` is enabled if the page loads `citeproc-web.js`
//!   before the wasm app starts (see `web_citeproc`).
//! - Quick-preview / fallback engine: `zn-cite` (pure-Rust Hayagriva CSL 1.0.2 processor).
//! - Better BibTeX citekey generation via `zn-bbt`.

pub mod cite_session;
#[cfg(not(target_arch = "wasm32"))]
mod cite_session_qjs;
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
mod cite_session_v8;
#[cfg(target_arch = "wasm32")]
mod cite_session_web;
pub mod citeproc_install;
pub mod citeproc_js;
pub mod clipboard_refresh;
#[cfg(not(target_arch = "wasm32"))]
mod collation;
pub mod csl_convert;
pub mod doc_scanner;
pub mod doc_scanner_ooxml;
#[cfg(not(target_arch = "wasm32"))]
pub mod js_bytecode;
#[cfg(not(target_arch = "wasm32"))]
mod js_host;
#[cfg(not(target_arch = "wasm32"))]
mod quickjs_worker;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod resilience_tests;
mod styles;
pub mod universal_cite;
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
mod v8_worker;
#[cfg(target_arch = "wasm32")]
mod web_citeproc;
#[cfg(not(target_arch = "wasm32"))]
mod worker_health;

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, RwLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use cite_session::{
    BibliographyDetail, BibliographyEntry, CiteCluster, CiteClusterItem, CiteSessionErrorKind,
    CiteSessionKey, CiteSessionUpdate, CiteStyleSummary, ClusterChange, ClusterRef,
    session_error_kind,
};
pub use citeproc_install::{
    CITEPROC_JS_FILENAME, CITEPROC_JS_TARBALL_SHA256, CITEPROC_JS_TARBALL_URL,
    CITEPROC_JS_VERSION, CiteprocJsInstallResult, CiteprocJsSource, CiteprocJsStatus,
    CiteprocSourceInfo, citeproc_js_status,
};
#[cfg(not(target_arch = "wasm32"))]
pub use citeproc_install::{
    download_and_install_citeproc_js, install_citeproc_js_from_tarball_bytes,
    remove_user_citeproc_js,
};
pub use clipboard_refresh::{ClipboardRefreshResult, refresh_clipboard_citations};
pub use csl_convert::{zotero_item_to_csl_json, zotero_item_to_csl_json_with};
pub use doc_scanner::{
    ScanDocumentKind, ScanDocumentOptions, ScanDocumentResult, ScanPreviewResult, ScanPreviewRow,
    ScannedCitationItem, ScannedCluster, UnmatchedMarker, default_scanned_output_path,
    escape_rtf_plain, html_to_markdown, html_to_rtf, parse_markdown_clusters,
    parse_pandoc_cluster_inner, parse_rtf_clusters, parse_scannable_cluster_inner,
    preview_document_bytes, scan_document_bytes, unescape_rtf_text,
};
#[cfg(not(target_arch = "wasm32"))]
pub use doc_scanner::{preview_document_file, scan_document_file};
pub use doc_scanner_ooxml::{
    html_to_odt_inline, html_to_ooxml_runs, preview_docx_bytes, preview_odt_bytes, scan_docx_bytes,
    scan_odt_bytes,
};
pub use universal_cite::{
    LATEX_CITE_COMMANDS, UniversalCiteFormat, UniversalCiteItem, UniversalCiteOptions,
    UniversalCiteOutput, ZN_CITE_HREF_PREFIX, ZN_CITE_TAG_PREFIX, decode_zn_cite_href,
    encode_zn_cite_href, format_latex_cluster, format_locator_short, format_pandoc_cluster,
    format_scannable_cluster, normalize_latex_command, wrap_citation_html_with_anchor,
};
#[cfg(not(target_arch = "wasm32"))]
pub use js_host::precompile_citeproc_files;
#[cfg(not(target_arch = "wasm32"))]
pub use quickjs_worker::compile_bytecode_cache;
pub use styles::{
    RepoStyleEntry, StyleCatalogEntry, StyleInfo, ZOTERO_STYLE_DOWNLOAD_BASE,
    ZOTERO_STYLES_INDEX_URL, citeproc_js_install_hint, csl_locale_xml,
    download_and_install_repo_style, fetch_or_load_repo_index, fetch_repo_style_for_preview,
    install_csl_from_file, install_csl_from_file_to_dir, install_csl_xml_to_dir,
    parse_zotero_styles_index, resolve_repo_preview_xml, resolve_style_xml, search_repo_styles,
    search_styles, styles_index_cache_path, user_styles_dir, user_vendor_dir,
};
#[cfg(not(target_arch = "wasm32"))]
pub use styles::{library_styles_dir, set_library_styles_dir};

use csl_convert::normalize_item_for_bbt;
#[cfg(not(target_arch = "wasm32"))]
use js_host::CiteprocHost;
use styles::StyleRegistry;
#[cfg(not(target_arch = "wasm32"))]
pub use styles::discover_citeproc_js;

/// Legacy bytecode compilation entry point; unavailable on `wasm32` targets.
#[cfg(target_arch = "wasm32")]
pub fn compile_bytecode_cache(_js_source: &str) -> Result<Vec<u8>> {
    Err(anyhow!(
        "bytecode compilation is not available on wasm32 targets"
    ))
}

#[cfg(not(target_arch = "wasm32"))]
struct ElapsedTimer(Instant);

#[cfg(not(target_arch = "wasm32"))]
impl ElapsedTimer {
    fn start() -> Self {
        Self(Instant::now())
    }

    fn elapsed_ms(&self) -> f64 {
        self.0.elapsed().as_secs_f64() * 1000.0
    }

    fn elapsed_millis_u64(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

#[cfg(target_arch = "wasm32")]
struct ElapsedTimer;

#[cfg(target_arch = "wasm32")]
impl ElapsedTimer {
    fn start() -> Self {
        Self
    }

    fn elapsed_ms(&self) -> f64 {
        0.0
    }

    fn elapsed_millis_u64(&self) -> u64 {
        0
    }
}

/// Log (once per page) that a browser citeproc-js call failed and Hayagriva took over.
#[cfg(target_arch = "wasm32")]
fn log_web_fallback_once(err: &anyhow::Error) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log::warn!("citeproc-js failed in the browser ({err}); falling back to Hayagriva");
    }
}

/// Which citation formatting backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CiteRuntimeEngine {
    /// Optional `citeproc-js` runtime: a persistent warm V8/Brimstone worker thread on desktop
    /// (when user-supplied `citeproc_commonjs.js` is present) or the page's JS engine in the
    /// browser (when `citeproc-web.js` is loaded).
    CiteprocJs,
    /// Pure-Rust Hayagriva CSL processor (`zn-cite`).
    Hayagriva,
    /// Pure-Rust port of `citeproc-js` (`citeproc-rs`), built into native and `wasm32` (default).
    #[default]
    CiteprocRs,
}

fn engine_code(engine: CiteRuntimeEngine) -> u8 {
    match engine {
        CiteRuntimeEngine::CiteprocJs => 0,
        CiteRuntimeEngine::Hayagriva => 1,
        CiteRuntimeEngine::CiteprocRs => 2,
    }
}

fn engine_from_code(code: u8) -> CiteRuntimeEngine {
    match code {
        0 => CiteRuntimeEngine::CiteprocJs,
        1 => CiteRuntimeEngine::Hayagriva,
        _ => CiteRuntimeEngine::CiteprocRs,
    }
}

/// JavaScript engine running citeproc-js on desktop (ignored in the browser, which uses the
/// page's engine). Both format identically; V8 is faster, Brimstone is pure Rust and always built
/// in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CiteJsBackend {
    /// V8 (cargo feature `v8`): the desktop default when built in.
    V8,
    /// Native pure-Rust Brimstone (`brimstone_core`): always built in; the fallback if V8 cannot
    /// start. Variant name preserved for saved-preferences compatibility.
    QuickJs,
}

/// Output representation for formatted citations and bibliographies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CiteOutputFormat {
    #[default]
    Text,
    Html,
}

impl CiteOutputFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Html => "html",
        }
    }
}

/// Result of formatting a batch of items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormattedCitation {
    pub engine_used: CiteRuntimeEngine,
    pub citation: String,
    pub bibliography: String,
    pub elapsed_ms: f64,
}

/// Formatted preview output and telemetry for a single citation engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnginePreviewOutput {
    pub engine: CiteRuntimeEngine,
    pub label: String,
    pub citation: String,
    pub bibliography: String,
    /// Whole milliseconds the `CiteRuntime::format_items` call took (rounded down): finding and
    /// parsing the style, converting the items, building the engine for the style, and
    /// formatting one citation and the reference list. With citeproc-js it also includes
    /// starting the worker when it was not running yet. Download time is not included.
    pub elapsed_ms: u64,
    pub error: Option<String>,
    pub matches_js: Option<bool>,
}

/// Side-by-side preview output across all three citation engines for a single CSL style.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreeEnginePreview {
    pub style_id: String,
    pub citeproc_js: EnginePreviewOutput,
    pub hayagriva: EnginePreviewOutput,
    pub citeproc_rs: EnginePreviewOutput,
}

/// Generate a Better BibTeX citation key for an item using `zn-bbt`.
///
/// When `pattern` is `None`, honors any pinned `Citation Key` in the item's `extra` field (or
/// `citationKey`) before evaluating `zn_bbt::types::DEFAULT_FORMULA`.
/// When `pattern` is `Some(formula)`, evaluates that BBT formula directly (falling back to the
/// default formula if the custom formula fails to compile).
pub fn generate_bbt_citekey(item: &Value, pattern: Option<&str>) -> String {
    let normalized = normalize_item_for_bbt(item);
    let mut settings = zn_bbt::types::BbtSettings::default();

    if pattern.is_none() {
        let pinned = zn_bbt::formula::pinned_key_of(&normalized);
        if !pinned.is_empty() {
            return pinned;
        }
    }

    if let Some(pat) = pattern.map(str::trim).filter(|s| !s.is_empty()) {
        settings.citekey_format = pat.to_owned();
    }

    let compiled = zn_bbt::formula::compile(&settings.citekey_format).unwrap_or_else(|err| {
        log::warn!(
            "invalid BBT citekey formula '{}': {}; falling back to default",
            settings.citekey_format,
            err
        );
        zn_bbt::formula::compile(zn_bbt::types::DEFAULT_FORMULA)
            .expect("default BBT formula must compile")
    });

    let cfg = zn_bbt::formula::formula_config_from_settings(&settings);
    match zn_bbt::formula::generate(&compiled, &normalized, &cfg) {
        Ok(generated) => {
            let key: String = generated
                .text
                .chars()
                .filter(|&ch| ch != zn_bbt::formula::MARK)
                .collect();
            if !key.is_empty() {
                return key;
            }
        }
        Err(err) => {
            log::warn!("BBT citekey generation failed: {err}");
        }
    }

    normalized
        .get("key")
        .or_else(|| normalized.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "untitled".to_owned())
}

/// Thread-safe (`Send + Sync`) native citation runtime, cheap to wrap in `Arc<CiteRuntime>`.
pub struct CiteRuntime {
    /// Engine for documents whose request names none (Word, LibreOffice, Google Docs and the
    /// browser connector): the app keeps it in step with its own citation engine setting.
    document_engine: std::sync::atomic::AtomicU8,
    /// Zotero's "Include URLs of paper articles in references" (off by default): keeps `URL` and
    /// `accessed` on journal, magazine and newspaper articles that have pages.
    include_paper_urls: std::sync::atomic::AtomicBool,
    styles: StyleRegistry,
    /// Open document citation sessions (`cite_session`).
    sessions: cite_session::SessionRegistry,
    #[cfg(not(target_arch = "wasm32"))]
    citeproc_path: RwLock<Option<PathBuf>>,
    /// The citeproc-js worker, started on first use and replaced when it dies (desktop).
    #[cfg(not(target_arch = "wasm32"))]
    citeproc: Mutex<WorkerSlot>,
    /// Engine to start citeproc-js on (desktop).
    #[cfg(not(target_arch = "wasm32"))]
    js_backend: CiteJsBackend,
    /// Time limit for one citeproc-js request (`ZN_CITE_JS_TIMEOUT_SECS`, default 30 s).
    #[cfg(not(target_arch = "wasm32"))]
    js_timeout: Duration,
    /// After a failed start, how long to use Hayagriva before trying to start citeproc-js again.
    #[cfg(not(target_arch = "wasm32"))]
    spawn_retry_after: Duration,
}

/// The running citeproc-js worker, or when starting one last failed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct WorkerSlot {
    host: Option<Arc<CiteprocHost>>,
    failed_at: Option<Instant>,
}

/// How long to wait before trying again to start a citeproc-js worker that failed to start.
#[cfg(not(target_arch = "wasm32"))]
const SPAWN_RETRY_AFTER: Duration = Duration::from_secs(10);

/// Whether a citeproc-js failure should be answered with Hayagriva output instead of an error.
///
/// Falls back: the engine itself failed — its worker stopped or could not be restarted, the
/// request crashed, ran past the time limit, or ran out of memory (after the worker's own
/// clean-up and retry). None of these say anything about the style or the items, and Hayagriva
/// can still produce a citation.
///
/// Does not fall back: an error citeproc-js raised while formatting (a broken or unsupported
/// style, item data it rejects). That is a genuine answer about this style and these items;
/// silently switching engines would hide it and format the document differently.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn citeproc_failure_falls_back(err: &anyhow::Error) -> bool {
    worker_health::engine_failure(err).is_some() || worker_health::is_out_of_memory(err)
}

/// In the browser the format calls fall back on any error themselves; sessions never do.
#[cfg(target_arch = "wasm32")]
pub(crate) fn citeproc_failure_falls_back(_err: &anyhow::Error) -> bool {
    false
}

/// A citation style could not be downloaded from the Zotero style repository (offline, unknown
/// style id, bad response). Tell it apart from a formatting error with
/// `anyhow::Error::downcast_ref::<StyleDownloadError>()`.
#[derive(Debug)]
pub struct StyleDownloadError(String);

impl std::fmt::Display for StyleDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StyleDownloadError {}

impl Default for CiteRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// Marks every name of every item `"parse-names": false` (unless the item says otherwise).
/// Zotero turns citeproc-js's `parse_names` off and parses names itself in `itemToCSLJSON`
/// (`parseParticles`). Zinc pre-parses the same way in `csl_convert.rs`, so citeproc-rs must not
/// parse again. citeproc-rs reads the flag per name.
pub(crate) fn keep_names_whole(items: &mut [Value]) {
    for item in items.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        for value in obj.values_mut() {
            let Some(list) = value.as_array_mut() else {
                continue;
            };
            for name in list.iter_mut() {
                let Some(n) = name.as_object_mut() else {
                    continue;
                };
                let is_name = ["family", "given", "literal"]
                    .iter()
                    .any(|k| n.contains_key(*k));
                if is_name && !n.contains_key("parse-names") {
                    n.insert("parse-names".to_owned(), Value::Bool(false));
                }
            }
        }
    }
}

/// Runs a citeproc-rs call, turning a panic inside it (for example a style whose macros call
/// each other in a loop) into an error, so a bad style cannot take the app down.
pub(crate) fn guard_citeproc_rs<T>(f: impl FnOnce() -> T) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| {
        anyhow!("citeproc-rs could not format with this style (it stopped unexpectedly)")
    })
}

/// Normalizes already-converted CSL-JSON items into the id-keyed map citeproc-rs expects, keeping
/// particle surnames whole and assigning a fallback id when an item lacks one.
pub(crate) fn csl_items_to_citeproc_rs_map(mut csl_items: Vec<Value>) -> HashMap<String, Value> {
    keep_names_whole(&mut csl_items);
    let mut items_map: HashMap<String, Value> = HashMap::with_capacity(csl_items.len());
    for (idx, mut item) in csl_items.into_iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("item_{idx}"));
        if let Some(obj) = item.as_object_mut() {
            obj.insert("id".to_owned(), Value::String(id.clone()));
        }
        items_map.insert(id, item);
    }
    items_map
}

/// Converts raw Zotero or CSL-JSON items into the id-keyed map citeproc-rs expects.
pub(crate) fn items_to_citeproc_rs_map(
    items: &[Value],
    include_paper_urls: bool,
) -> HashMap<String, Value> {
    csl_items_to_citeproc_rs_map(
        items
            .iter()
            .map(|item| zotero_item_to_csl_json_with(item, include_paper_urls))
            .collect(),
    )
}

/// Maps one Zinc citation cluster (with its locators, affixes, flags and note index) to the
/// citeproc-rs document citation input, under `citation_id`.
pub(crate) fn cluster_to_citeproc_rs_input(
    cluster: &CiteCluster,
    citation_id: String,
) -> citeproc::ZincDocCitationInput {
    citeproc::ZincDocCitationInput {
        citation_id,
        note_index: cluster.note_index.unwrap_or(0),
        unsorted: cluster.unsorted,
        items: cluster
            .items
            .iter()
            .map(|i| citeproc::ZincDocCitationItemInput {
                id: i.id.clone(),
                locator: i.locator.clone(),
                label: i.label.clone(),
                prefix: i.prefix.clone(),
                suffix: i.suffix.clone(),
                suppress_author: i.suppress_author,
                author_only: i.author_only,
            })
            .collect(),
    }
}

/// Renders one raw HTML string returned by citeproc-rs in the requested output format (trimmed
/// HTML, or stripped/decoded plain text), shared by both one-shot and persistent document paths.
pub(crate) fn format_citeproc_rs_html(raw_html: &str, format: CiteOutputFormat) -> String {
    match format {
        CiteOutputFormat::Html => raw_html.trim().to_owned(),
        CiteOutputFormat::Text => html_to_plain_text(raw_html),
    }
}

/// Builds the combined bibliography string and entry-by-entry [`BibliographyDetail`] from a
/// citeproc-rs bibliography response, shared by both one-shot and persistent document paths.
pub(crate) fn format_citeproc_rs_bibliography(
    bib: Option<&citeproc::ZincDocBibliographyOut>,
    format: CiteOutputFormat,
) -> (String, Option<cite_session::BibliographyDetail>) {
    let detail = bib.map(|bib| {
        let entries = bib
            .entries
            .iter()
            .map(|e| {
                let text = entry_plain_text(e);
                cite_session::BibliographyEntry {
                    ids: e.ids.clone(),
                    html: match format {
                        CiteOutputFormat::Html => format_citeproc_rs_html(&e.html, format),
                        CiteOutputFormat::Text => text,
                    },
                    trailing: e.trailing.clone(),
                }
            })
            .collect();
        let p = &bib.params;
        cite_session::BibliographyDetail {
            entries,
            params: serde_json::json!({
                "hangingindent": p.hangingindent,
                "second-field-align": p.second_field_align,
                "linespacing": p.linespacing,
                "entryspacing": p.entryspacing,
                "maxoffset": p.maxoffset,
            }),
        }
    });
    let bibliography = match bib {
        Some(bib) if !bib.entries.is_empty() => match format {
            CiteOutputFormat::Html => {
                let mut body = String::from("<div class=\"csl-bib-body\">");
                for entry in &bib.entries {
                    body.push_str("\n  ");
                    body.push_str(&entry.html);
                }
                body.push_str("\n</div>");
                body
            }
            CiteOutputFormat::Text => bib
                .entries
                .iter()
                .map(entry_plain_text)
                .collect::<Vec<_>>()
                .join("\n"),
        },
        _ => String::new(),
    };
    (bibliography, detail)
}

impl CiteRuntime {
    /// Initialize the citation runtime, discovering `citeproc_commonjs.js`, CSL styles, and
    /// locales. The desktop `citeproc-js` worker thread starts lazily on first citation call
    /// so application startup stays instantaneous and uses zero JS heap until needed.
    pub fn new() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::with_js_backend(CiteJsBackend::from_env())
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::with_js_backend(CiteJsBackend::QuickJs)
        }
    }

    /// Fast startup variant: seeds the built-in bundled styles immediately (zero disk I/O) and
    /// defers scanning user/Zotero style folders until [`Self::ensure_disk_styles_loaded`] runs
    /// (typically on the background services thread, or automatically on first style lookup).
    pub fn new_fast() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::with_js_backend_and_styles(
                CiteJsBackend::from_env(),
                StyleRegistry::bundled_deferred(),
            )
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::with_js_backend_and_styles(
                CiteJsBackend::QuickJs,
                StyleRegistry::bundled_deferred(),
            )
        }
    }

    /// Scans disk style directories once and merges them into the style catalogue.
    /// Idempotent and thread-safe; intended to run off the UI thread after fast startup.
    pub fn ensure_disk_styles_loaded(&self) {
        self.styles.ensure_disk_styles_loaded();
    }

    /// Like [`Self::new`], running citeproc-js on `backend` on desktop (QuickJS when `backend`
    /// is not built in or fails to start). Ignored in the browser.
    pub fn with_js_backend(backend: CiteJsBackend) -> Self {
        Self::with_js_backend_and_styles(backend, StyleRegistry::load())
    }

    fn with_js_backend_and_styles(backend: CiteJsBackend, styles: StyleRegistry) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let citeproc_path = discover_citeproc_js();
            if citeproc_path.is_none() {
                log::info!(
                    "optional citeproc_commonjs.js not found; using built-in citeproc-rs by default \
                     (set ZN_CITEPROC_JS or place citeproc_commonjs.js in {} to enable citeproc-js)",
                    user_vendor_dir().display()
                );
            }

            Self {
                document_engine: std::sync::atomic::AtomicU8::new(engine_code(
                    CiteRuntimeEngine::CiteprocRs,
                )),
                include_paper_urls: std::sync::atomic::AtomicBool::new(false),
                styles,
                sessions: Default::default(),
                citeproc_path: RwLock::new(citeproc_path),
                citeproc: Mutex::new(WorkerSlot::default()),
                js_backend: if backend.is_built_in() {
                    backend
                } else {
                    CiteJsBackend::QuickJs
                },
                js_timeout: worker_health::request_timeout_from_env(),
                spawn_retry_after: SPAWN_RETRY_AFTER,
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = backend;
            Self {
                document_engine: std::sync::atomic::AtomicU8::new(engine_code(
                    CiteRuntimeEngine::CiteprocRs,
                )),
                include_paper_urls: std::sync::atomic::AtomicBool::new(false),
                styles,
                sessions: Default::default(),
            }
        }
    }

    /// Engine for a document request that names none (the Word, LibreOffice and Google Docs
    /// add-ins and the browser connector leave the choice to the app). Citeproc-rs until the app
    /// sets it.
    pub fn document_engine(&self) -> CiteRuntimeEngine {
        engine_from_code(
            self.document_engine
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Follow the app's citation engine setting in documents. Quick preview (Hayagriva) is for
    /// previews only and does not match Zotero's output, so documents then use citeproc-rs.
    pub fn set_document_engine(&self, engine: CiteRuntimeEngine) {
        let engine = match engine {
            CiteRuntimeEngine::Hayagriva => CiteRuntimeEngine::CiteprocRs,
            other => other,
        };
        self.document_engine
            .store(engine_code(engine), std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether journal, magazine and newspaper articles with pages keep their URL in references
    /// (Zotero's "Include URLs of paper articles in references"). Off until the app sets it.
    pub fn include_paper_urls(&self) -> bool {
        self.include_paper_urls
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Follow the app's "Include URLs of paper articles in references" setting.
    pub fn set_include_paper_urls(&self, include: bool) {
        self.include_paper_urls
            .store(include, std::sync::atomic::Ordering::Relaxed);
    }

    /// Converts library items to CSL-JSON for formatting, with this runtime's URL setting.
    pub(crate) fn library_items_to_csl(&self, items: &[Value]) -> Vec<Value> {
        let include = self.include_paper_urls();
        items
            .iter()
            .map(|item| zotero_item_to_csl_json_with(item, include))
            .collect()
    }

    /// Engine citeproc-js runs on, starting it if needed (`None`: citeproc-js unavailable, or
    /// the browser edition).
    pub fn js_backend_in_use(&self) -> Option<CiteJsBackend> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.citeproc_worker().map(|h| h.backend())
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn current_citeproc_path(&self) -> Option<PathBuf> {
        self.citeproc_path
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Re-discover optional `citeproc_commonjs.js` on disk and reset the JS worker slot and cached
    /// document sessions so installing or removing `citeproc-js` takes effect immediately with no
    /// restart.
    pub fn reload_citeproc_js(&self) -> Option<std::path::PathBuf> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let discovered = discover_citeproc_js();
            self.set_citeproc_path(discovered.clone());
            discovered
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Replace the active `citeproc_commonjs.js` path, stopping any running worker, clearing retry
    /// backoff, and clearing cached document citation sessions.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_citeproc_path(&self, path: Option<PathBuf>) {
        {
            let mut guard = self
                .citeproc_path
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = path;
        }
        let old_host = {
            let mut slot = self.worker_slot();
            slot.failed_at = None;
            slot.host.take()
        };
        if let Some(old) = old_host {
            // Drop the previous JS worker off-thread so callers on the UI thread (such as
            // Settings -> Remove citeproc-js while a background prewarm is compiling the script)
            // never block waiting for the worker thread to join.
            let _ = std::thread::Builder::new()
                .name("zn-cite-drop".into())
                .spawn(move || drop(old));
        }
        self.sessions.clear();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn worker_slot(&self) -> std::sync::MutexGuard<'_, WorkerSlot> {
        self.citeproc.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The citeproc-js worker, starting it (or a replacement for one that died) if needed.
    /// `None`: no citeproc-js on disk, or starting it failed less than `spawn_retry_after` ago.
    /// Concurrent callers wait for one start.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn citeproc_worker(&self) -> Option<Arc<CiteprocHost>> {
        let path = self.current_citeproc_path()?;
        let mut slot = self.worker_slot();
        if let Some(host) = &slot.host {
            if host.is_alive() {
                return Some(Arc::clone(host));
            }
            log::warn!("the citeproc-js worker stopped; starting a new one");
            slot.host = None;
        }
        if slot
            .failed_at
            .is_some_and(|t| t.elapsed() < self.spawn_retry_after)
        {
            return None;
        }
        match CiteprocHost::spawn(
            &path,
            self.js_backend,
            self.v8_warm_styles(),
            self.js_timeout,
        ) {
            Ok(host) => {
                let host = Arc::new(host);
                slot.host = Some(Arc::clone(&host));
                slot.failed_at = None;
                Some(host)
            }
            Err(err) => {
                log::warn!(
                    "failed to start the citeproc-js worker from {}: {err:#}; falling back to Hayagriva",
                    path.display()
                );
                slot.failed_at = Some(Instant::now());
                None
            }
        }
    }

    /// The running worker, without starting one.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn live_citeproc_worker(&self) -> Option<Arc<CiteprocHost>> {
        self.worker_slot()
            .host
            .as_ref()
            .filter(|h| h.is_alive())
            .cloned()
    }

    /// Run `f` on the citeproc-js worker (`None`: no worker). If the worker turns out to have
    /// stopped, `f` runs once more on a freshly started one.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_citeproc<T>(
        &self,
        f: impl Fn(&CiteprocHost) -> Result<T>,
    ) -> Option<Result<T>> {
        let host = self.citeproc_worker()?;
        let res = f(&host);
        match &res {
            Err(err)
                if worker_health::engine_failure(err)
                    == Some(worker_health::FailureKind::Stopped)
                    && !host.is_alive() =>
            {
                drop(host);
                Some(match self.citeproc_worker() {
                    Some(fresh) => f(&fresh),
                    None => res,
                })
            }
            _ => Some(res),
        }
    }

    /// Styles whose engines the V8 cache snapshot holds prebuilt: opt-in with
    /// `ZN_CITE_V8_WARM_SNAPSHOT=<style id>[,<style id>...]` (`1` means `apa`), each in its
    /// default locale. Costs a few seconds once and ~30 MB of cache per APA-sized style.
    #[cfg(not(target_arch = "wasm32"))]
    fn v8_warm_styles(&self) -> Vec<(String, String)> {
        let Ok(spec) = std::env::var("ZN_CITE_V8_WARM_SNAPSHOT") else {
            return Vec::new();
        };
        spec.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "0" && *s != "off")
            .filter_map(|id| {
                let id = if id == "1" { "apa" } else { id };
                let (xml, locale) = self.styles.resolve_style(id).ok()?;
                Some((xml, self.styles.locale_xml(&locale).into_owned()))
            })
            .collect()
    }

    /// Warm up citeproc-js for `style_id` in the background so the next citation in that style is
    /// fast: starts the worker if needed (loading the precompiled bytecode), then builds and
    /// caches the `CSL.Engine` for the style and `locale` (`None`: the style's default locale,
    /// which is what [`Self::format_items`] uses). Returns at once; safe to call again (an
    /// already warm engine is reused). A format call that arrives mid-warm-up waits for the
    /// worker and reuses the engine instead of building a second one. Logs and gives up on an
    /// unknown style or a missing citeproc-js. No-op in the browser (the page's JS runs
    /// citeproc-js there).
    pub fn prewarm(self: &Arc<Self>, style_id: &str, locale: Option<&str>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.current_citeproc_path().is_none() {
                return;
            }
            let this = Arc::clone(self);
            let style_id = style_id.to_owned();
            let locale = locale.map(str::to_owned);
            let spawned = std::thread::Builder::new()
                .name("zn-cite-prewarm".to_owned())
                .spawn(move || {
                    if let Err(err) = this.prewarm_blocking(&style_id, locale.as_deref()) {
                        log::debug!("citeproc-js warm-up for '{style_id}' skipped: {err:#}");
                    }
                });
            if let Err(err) = spawned {
                log::debug!("could not start citeproc-js warm-up thread: {err}");
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (style_id, locale);
        }
    }

    /// Start the worker (blocking) and queue the warm-up request (not waiting for it).
    #[cfg(not(target_arch = "wasm32"))]
    fn prewarm_blocking(&self, style_id: &str, locale: Option<&str>) -> Result<()> {
        // Same style + locale choice as the document session, so the warm engine is the one used.
        let (style_xml, lang) = self.styles.resolve_style_and_locale(style_id, locale)?;
        let locale_xml = self.styles.locale_xml(&lang);
        self.with_citeproc(|worker| worker.prewarm(&style_xml, &locale_xml))
            .ok_or_else(|| anyhow!("citeproc-js worker unavailable"))?
    }

    /// `CSL.Engine`s built by the worker so far (`None`: no worker); waits for queued requests.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn citeproc_engine_builds(&self) -> Option<u64> {
        self.live_citeproc_worker().map(|h| h.engine_builds())
    }

    /// Returns `true` when citeproc-js is available: `citeproc_commonjs.js` found on disk on
    /// desktop (and its worker did not just fail to start), or the page's `citeproc-web.js` glue
    /// present (browser). Does not start the worker.
    pub fn citeproc_available(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.current_citeproc_path().is_some() && {
                let slot = self.worker_slot();
                slot.host.as_ref().is_some_and(|h| h.is_alive())
                    || !slot
                        .failed_at
                        .is_some_and(|t| t.elapsed() < self.spawn_retry_after)
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            web_citeproc::glue_present()
        }
    }

    /// List available CSL styles as `(id, title)` pairs.
    pub fn available_styles(&self) -> Vec<(String, String)> {
        self.styles.available_styles()
    }

    /// Return the full catalogue of available CSL styles with category metadata.
    pub fn style_catalog(&self) -> Vec<StyleCatalogEntry> {
        self.styles.catalog_entries()
    }

    /// Search available CSL styles by text query and optional category (`"author-date"`,
    /// `"numeric"`, `"note"`, or `"all"`).
    pub fn search_styles(&self, query: &str, category: Option<&str>) -> Vec<StyleCatalogEntry> {
        self.styles.search_styles(query, category)
    }

    /// Legacy bytecode compilation entry point; reports the install hint when `citeproc_commonjs.js`
    /// is absent, and explains that native Brimstone loads source directly when present.
    pub fn compile_citeproc_bytecode(&self) -> Result<Vec<u8>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = self
                .current_citeproc_path()
                .ok_or_else(|| anyhow!("{}", citeproc_js_install_hint()))?;
            let source = fs::read_to_string(&path)?;
            compile_bytecode_cache(&source)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(anyhow!(
                "citeproc_commonjs.js is not available on wasm32 targets"
            ))
        }
    }

    /// Resolve `style_id` from installed/bundled styles. When `download_if_missing` is true and
    /// the style is not found locally, downloads and installs it once from the Zotero style
    /// repository (`download_and_install_repo_style`), then resolves it again. Inline style XML
    /// (starting with `<`) is never downloaded. A failed download is a [`StyleDownloadError`].
    fn resolve_style_or_download(
        &self,
        style_id: &str,
        download_if_missing: bool,
    ) -> Result<(String, String)> {
        match self.styles.resolve_style(style_id) {
            Ok(resolved) => Ok(resolved),
            Err(first_err) => {
                let trimmed = style_id.trim();
                if !download_if_missing || trimmed.is_empty() || trimmed.starts_with('<') {
                    return Err(first_err);
                }
                download_and_install_repo_style(trimmed)
                    .map_err(|e| anyhow::Error::new(StyleDownloadError(e)))?;
                self.styles.resolve_style(style_id)
            }
        }
    }

    /// Format Zotero (or CSL-JSON) items with `citeproc-rs` for a single `mode`
    /// (`"bibliography"` or `"citation"`) and output `format` (`"text"`, `"html"`, or `"rtf"`).
    ///
    /// When `download_if_missing` is true, styles not installed locally or bundled are downloaded
    /// once from the Zotero style repository and installed into `user_styles_dir()`.
    pub fn format_items_citeproc_rs_for(
        &self,
        style_id: &str,
        items: &[Value],
        mode: &str,
        format: &str,
        download_if_missing: bool,
    ) -> Result<String> {
        let mode_norm = match mode.trim() {
            "bibliography" => "bibliography",
            "citation" => "citation",
            other => return Err(anyhow!("unsupported citation mode '{other}'")),
        };
        let fmt_norm = match format.trim() {
            "text" | "plain" => "text",
            "html" => "html",
            "rtf" => "rtf",
            other => return Err(anyhow!("unsupported output format '{other}'")),
        };
        let (style_xml, default_locale) =
            self.resolve_style_or_download(style_id, download_if_missing)?;
        let csl_items: Vec<Value> = self.library_items_to_csl(items);
        if csl_items.is_empty() {
            return Ok(String::new());
        }
        match self.run_zinc_format(&style_xml, &default_locale, csl_items, mode_norm, fmt_norm)? {
            // A reference list in text or RTF keeps each entry's trailing space, the way
            // citeproc-js writes it; only whitespace around the whole list is dropped.
            Some(out) if mode_norm == "bibliography" && fmt_norm != "html" => {
                Ok(out.trim_start().trim_end_matches(['\n', '\r']).to_owned())
            }
            Some(out) => Ok(out.trim().to_owned()),
            None => Err(anyhow!(
                "This citation style has no reference list, only in-text citations. \
                 Ask for mode \"citation\" instead of \"bibliography\"."
            )),
        }
    }

    /// One `citeproc-rs` call: `mode` is `"bibliography"` or `"citation"`, `fmt` is `"text"`,
    /// `"html"` or `"rtf"`. Returns the untrimmed output, or `None` when `mode` is
    /// `"bibliography"` and the style has no `<bibliography>` (some note-only styles).
    fn run_zinc_format(
        &self,
        style_xml: &str,
        lang: &str,
        mut items: Vec<Value>,
        mode: &str,
        fmt: &str,
    ) -> Result<Option<String>> {
        keep_names_whole(&mut items);
        let locales = self.styles.all_locales_map();

        let result = guard_citeproc_rs(|| {
            citeproc::zinc_format_items(citeproc::ZincFormatRequest {
                style_xml: style_xml.to_owned(),
                locales,
                lang: lang.to_owned(),
                items,
                mode: mode.to_owned(),
                formats: vec![fmt.to_owned()],
            })
        })?;

        match result {
            Ok(resp) => Ok(Some(match fmt {
                "text" => resp.text.unwrap_or_default(),
                "html" => resp.html.unwrap_or_default(),
                "rtf" => resp.rtf.unwrap_or_default(),
                _ => String::new(),
            })),
            Err(citeproc::ZincError::NoBibliography(_)) if mode == "bibliography" => Ok(None),
            Err(e) => Err(anyhow!("citeproc-rs {mode} formatting failed: {e}")),
        }
    }

    /// Format a list of Zotero (or CSL-JSON) items into an in-text citation and bibliography.
    ///
    /// Gracefully falls back to `CiteRuntimeEngine::Hayagriva` if `CiteprocJs` is requested
    /// while `citeproc_commonjs.js` is unavailable on disk, or when the citeproc-js engine fails
    /// (its worker stopped and could not be restarted, the request crashed, ran past the time
    /// limit or ran out of memory). An error citeproc-js raises for the style or the items is
    /// returned instead (see `citeproc_failure_falls_back`); `engine_used` says which ran.
    pub fn format_items(
        &self,
        engine: CiteRuntimeEngine,
        style_id: &str,
        items: &[Value],
        format: CiteOutputFormat,
    ) -> Result<FormattedCitation> {
        let started = ElapsedTimer::start();
        let (style_xml, default_locale) = self.styles.resolve_style(style_id)?;
        let csl_items: Vec<Value> = self.library_items_to_csl(items);

        if csl_items.is_empty() {
            let effective_engine = match engine {
                CiteRuntimeEngine::CiteprocJs if self.citeproc_available() => {
                    CiteRuntimeEngine::CiteprocJs
                }
                CiteRuntimeEngine::CiteprocRs => CiteRuntimeEngine::CiteprocRs,
                _ => CiteRuntimeEngine::Hayagriva,
            };
            return Ok(FormattedCitation {
                engine_used: effective_engine,
                citation: String::new(),
                bibliography: String::new(),
                elapsed_ms: started.elapsed_ms(),
            });
        }

        if engine == CiteRuntimeEngine::CiteprocRs {
            return self.format_items_citeproc_rs(
                &style_xml,
                &default_locale,
                csl_items,
                format,
                started,
            );
        }

        #[cfg(not(target_arch = "wasm32"))]
        if engine == CiteRuntimeEngine::CiteprocJs {
            let locale_xml = self.styles.locale_xml(&default_locale);
            let items_json = serde_json::to_string(&csl_items)?;
            let res = self.with_citeproc(|worker| {
                worker.format_items(&style_xml, &locale_xml, &items_json, "both", format.as_str())
            });
            match res {
                Some(Ok(out)) => {
                    let citation = out.citations.into_iter().next().unwrap_or_default();
                    return Ok(FormattedCitation {
                        engine_used: CiteRuntimeEngine::CiteprocJs,
                        citation,
                        bibliography: out.bibliography,
                        elapsed_ms: started.elapsed_ms(),
                    });
                }
                Some(Err(err)) if !citeproc_failure_falls_back(&err) => return Err(err),
                Some(Err(err)) => log::warn!(
                    "citeproc-js could not format ({err:#}); formatting with Hayagriva instead"
                ),
                None => {}
            }
        }
        #[cfg(target_arch = "wasm32")]
        if engine == CiteRuntimeEngine::CiteprocJs && web_citeproc::glue_present() {
            let locale_xml = self.styles.locale_xml(&default_locale);
            let items_json = serde_json::to_string(&csl_items)?;
            match web_citeproc::format_items(
                &style_xml,
                &locale_xml,
                &items_json,
                "both",
                format.as_str(),
            ) {
                Ok(out) => {
                    return Ok(FormattedCitation {
                        engine_used: CiteRuntimeEngine::CiteprocJs,
                        citation: out.citations.into_iter().next().unwrap_or_default(),
                        bibliography: out.bibliography,
                        elapsed_ms: started.elapsed_ms(),
                    });
                }
                Err(err) => log_web_fallback_once(&err),
            }
        }

        self.format_items_hayagriva(&style_xml, &default_locale, csl_items, format, started)
    }

    /// Format an ordered sequence of document citation clusters (`clusters[i]` = item IDs in
    /// cluster `i`) and the resulting document bibliography.
    ///
    /// Like [`Self::format_items`], citeproc-js falls back to Hayagriva when it is missing or
    /// its engine fails (see `citeproc_failure_falls_back`); an error citeproc-js raises for the
    /// style or items is returned.
    pub fn format_document(
        &self,
        engine: CiteRuntimeEngine,
        style_id: &str,
        items: &[Value],
        clusters: &[Vec<String>],
        format: CiteOutputFormat,
    ) -> Result<(Vec<String>, String)> {
        self.format_document_with_engine(engine, style_id, items, clusters, format)
            .map(|(citations, bibliography, _)| (citations, bibliography))
    }

    /// [`Self::format_document`], also returning the engine that produced the output.
    pub(crate) fn format_document_with_engine(
        &self,
        engine: CiteRuntimeEngine,
        style_id: &str,
        items: &[Value],
        clusters: &[Vec<String>],
        format: CiteOutputFormat,
    ) -> Result<(Vec<String>, String, CiteRuntimeEngine)> {
        let (style_xml, default_locale) = self.styles.resolve_style(style_id)?;
        let csl_items: Vec<Value> = self.library_items_to_csl(items);

        if clusters.is_empty() {
            return Ok((Vec::new(), String::new(), engine));
        }

        if engine == CiteRuntimeEngine::CiteprocRs {
            let full: Vec<CiteCluster> = clusters
                .iter()
                .enumerate()
                .map(|(i, ids)| CiteCluster::from_ids(format!("c{i}"), ids))
                .collect();
            return self
                .format_document_citeproc_rs(
                    &style_xml,
                    &default_locale,
                    csl_items,
                    &full,
                    &[],
                    format,
                )
                .map(|(c, b, _)| (c, b, CiteRuntimeEngine::CiteprocRs));
        }

        #[cfg(not(target_arch = "wasm32"))]
        if engine == CiteRuntimeEngine::CiteprocJs {
            let locale_xml = self.styles.locale_xml(&default_locale);
            let items_json = serde_json::to_string(&csl_items)?;
            let clusters_json = serde_json::to_string(clusters)?;
            let res = self.with_citeproc(|worker| {
                worker.format_document(
                    &style_xml,
                    &locale_xml,
                    &items_json,
                    &clusters_json,
                    format.as_str(),
                )
            });
            match res {
                Some(Ok(out)) => {
                    return Ok((
                        out.citations,
                        out.bibliography,
                        CiteRuntimeEngine::CiteprocJs,
                    ));
                }
                Some(Err(err)) if !citeproc_failure_falls_back(&err) => return Err(err),
                Some(Err(err)) => log::warn!(
                    "citeproc-js could not format the document ({err:#}); formatting with Hayagriva instead"
                ),
                None => {}
            }
        }
        #[cfg(target_arch = "wasm32")]
        if engine == CiteRuntimeEngine::CiteprocJs && web_citeproc::glue_present() {
            let locale_xml = self.styles.locale_xml(&default_locale);
            let items_json = serde_json::to_string(&csl_items)?;
            let clusters_json = serde_json::to_string(clusters)?;
            match web_citeproc::format_document(
                &style_xml,
                &locale_xml,
                &items_json,
                &clusters_json,
                format.as_str(),
            ) {
                Ok(out) => {
                    return Ok((
                        out.citations,
                        out.bibliography,
                        CiteRuntimeEngine::CiteprocJs,
                    ));
                }
                Err(err) => log_web_fallback_once(&err),
            }
        }

        self.format_document_hayagriva(&style_xml, &default_locale, csl_items, clusters, format)
            .map(|(c, b)| (c, b, CiteRuntimeEngine::Hayagriva))
    }

    /// Run all three citation engines (`citeproc-js`, `Hayagriva`, `citeproc-rs`) in plain text
    /// mode against `style_id` and `items`, measuring latency and computing parity against
    /// `citeproc-js` whenever `citeproc-js` succeeds.
    ///
    /// Never panics: errors and unexpected panics are captured per engine in `error`.
    pub fn preview_all_engines(&self, style_id: &str, items: &[Value]) -> ThreeEnginePreview {
        let citeproc_js = self.run_single_engine_preview(
            CiteRuntimeEngine::CiteprocJs,
            "citeproc-js",
            style_id,
            items,
        );
        let mut hayagriva = self.run_single_engine_preview(
            CiteRuntimeEngine::Hayagriva,
            "Hayagriva",
            style_id,
            items,
        );
        let mut citeproc_rs = self.run_single_engine_preview(
            CiteRuntimeEngine::CiteprocRs,
            "citeproc-rs",
            style_id,
            items,
        );

        if citeproc_js.error.is_none() {
            let js_cite_norm = normalize_preview_text(&citeproc_js.citation);
            let js_bib_norm = normalize_preview_text(&citeproc_js.bibliography);

            if hayagriva.error.is_none() {
                hayagriva.matches_js = Some(
                    normalize_preview_text(&hayagriva.citation) == js_cite_norm
                        && normalize_preview_text(&hayagriva.bibliography) == js_bib_norm,
                );
            }
            if citeproc_rs.error.is_none() {
                citeproc_rs.matches_js = Some(
                    normalize_preview_text(&citeproc_rs.citation) == js_cite_norm
                        && normalize_preview_text(&citeproc_rs.bibliography) == js_bib_norm,
                );
            }
        }

        ThreeEnginePreview {
            style_id: style_id.to_owned(),
            citeproc_js,
            hayagriva,
            citeproc_rs,
        }
    }

    fn run_single_engine_preview(
        &self,
        engine: CiteRuntimeEngine,
        label: &str,
        style_id: &str,
        items: &[Value],
    ) -> EnginePreviewOutput {
        #[cfg(target_arch = "wasm32")]
        if engine == CiteRuntimeEngine::CiteprocJs && !web_citeproc::glue_present() {
            return EnginePreviewOutput {
                engine,
                label: label.to_owned(),
                citation: String::new(),
                bibliography: String::new(),
                elapsed_ms: 0,
                error: Some(
                    "Optional citeproc-js runtime is not loaded in this browser build (citeproc-rs is built in)."
                        .to_owned(),
                ),
                matches_js: None,
            };
        }

        #[cfg(not(target_arch = "wasm32"))]
        if engine == CiteRuntimeEngine::CiteprocJs && !self.citeproc_available() {
            return EnginePreviewOutput {
                engine,
                label: label.to_owned(),
                citation: String::new(),
                bibliography: String::new(),
                elapsed_ms: 0,
                error: Some(citeproc_js_install_hint()),
                matches_js: None,
            };
        }

        let started = ElapsedTimer::start();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.format_items(engine, style_id, items, CiteOutputFormat::Text)
        }));
        let elapsed_ms = started.elapsed_millis_u64();

        match outcome {
            Ok(Ok(formatted)) => {
                if engine == CiteRuntimeEngine::CiteprocJs
                    && formatted.engine_used != CiteRuntimeEngine::CiteprocJs
                {
                    return EnginePreviewOutput {
                        engine,
                        label: label.to_owned(),
                        citation: String::new(),
                        bibliography: String::new(),
                        elapsed_ms,
                        error: Some("citeproc-js worker failed to initialize".to_owned()),
                        matches_js: None,
                    };
                }
                EnginePreviewOutput {
                    engine,
                    label: label.to_owned(),
                    citation: formatted.citation.trim().to_owned(),
                    bibliography: formatted.bibliography.trim().to_owned(),
                    elapsed_ms,
                    error: None,
                    matches_js: None,
                }
            }
            Ok(Err(err)) => EnginePreviewOutput {
                engine,
                label: label.to_owned(),
                citation: String::new(),
                bibliography: String::new(),
                elapsed_ms,
                error: Some(err.to_string()),
                matches_js: None,
            },
            Err(payload) => EnginePreviewOutput {
                engine,
                label: label.to_owned(),
                citation: String::new(),
                bibliography: String::new(),
                elapsed_ms,
                error: Some(format!("engine panic: {}", panic_payload_message(payload))),
                matches_js: None,
            },
        }
    }

    /// Generate a Better BibTeX citekey for `item` using the default BBT formula.
    pub fn generate_citekey(&self, item: &Value) -> String {
        generate_bbt_citekey(item, None)
    }

    fn format_items_citeproc_rs(
        &self,
        style_xml: &str,
        lang: &str,
        csl_items: Vec<Value>,
        format: CiteOutputFormat,
        started: ElapsedTimer,
    ) -> Result<FormattedCitation> {
        // One engine for both the citation and the bibliography (HTML and plain text): building
        // an engine works out how to disambiguate every pair of similar references, so building
        // two engines does that work twice.
        let mut seen = std::collections::HashSet::with_capacity(csl_items.len());
        let mut ids = Vec::with_capacity(csl_items.len());
        let mut items = Vec::with_capacity(csl_items.len());
        for (idx, item) in csl_items.into_iter().enumerate() {
            // the same id `format_document_citeproc_rs` gives the item; a repeated id keeps
            // its first item, as `zinc_format_items` does
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("item_{idx}"));
            if seen.insert(id.clone()) {
                ids.push(id);
                items.push(item);
            }
        }
        let cluster = CiteCluster::from_ids("items", &ids);
        let (citations, bibliography, _) =
            self.format_document_citeproc_rs(style_xml, lang, items, &[cluster], &[], format)?;
        Ok(FormattedCitation {
            engine_used: CiteRuntimeEngine::CiteprocRs,
            citation: citations
                .into_iter()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            bibliography: bibliography.trim().to_owned(),
            elapsed_ms: started.elapsed_ms(),
        })
    }

    /// Builds the `ZincFormatDocRequest` shared by both one-shot document formatting and opening a
    /// persistent `ZincDocSession`. When `use_cluster_ids` is true, each cluster keeps its real
    /// `id` so later incremental updates can address it; one-shot calls use `c{idx}`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_citeproc_rs_doc_request(
        &self,
        style_xml: &str,
        lang: &str,
        items_map: HashMap<String, Value>,
        clusters: &[CiteCluster],
        uncited: &[String],
        want_bibliography: bool,
        use_cluster_ids: bool,
    ) -> citeproc::ZincFormatDocRequest {
        let citations = clusters
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let cid = if use_cluster_ids {
                    c.id.clone()
                } else {
                    format!("c{idx}")
                };
                cluster_to_citeproc_rs_input(c, cid)
            })
            .collect();
        let uncited = uncited
            .iter()
            .filter(|id| items_map.contains_key(id.as_str()))
            .cloned()
            .collect();
        citeproc::ZincFormatDocRequest {
            style_xml: style_xml.to_owned(),
            locales: self.styles.all_locales_map(),
            lang: lang.to_owned(),
            uncited,
            citations,
            items: items_map,
            want_bibliography,
        }
    }

    /// Formats whole-document clusters with citeproc-rs, honouring locators, labels, prefixes,
    /// suffixes, suppress-author / author-only, explicit note numbers and uncited items (as the
    /// citeproc-js session path does). Also returns the bibliography entry by entry.
    pub(crate) fn format_document_citeproc_rs(
        &self,
        style_xml: &str,
        lang: &str,
        csl_items: Vec<Value>,
        clusters: &[CiteCluster],
        uncited: &[String],
        format: CiteOutputFormat,
    ) -> Result<(
        Vec<String>,
        String,
        Option<cite_session::BibliographyDetail>,
    )> {
        let items_map = csl_items_to_citeproc_rs_map(csl_items);
        let req = self.build_citeproc_rs_doc_request(
            style_xml, lang, items_map, clusters, uncited, true, false,
        );

        let resp = guard_citeproc_rs(|| citeproc::zinc_format_doc(req))?
            .map_err(|e| anyhow!("citeproc-rs document formatting failed: {e}"))?;

        let formatted_clusters: Vec<String> = (0..clusters.len())
            .map(|idx| {
                let raw_html = resp
                    .citations
                    .get(&format!("c{idx}"))
                    .map(String::as_str)
                    .unwrap_or("");
                format_citeproc_rs_html(raw_html, format)
            })
            .collect();

        let (bibliography, detail) =
            format_citeproc_rs_bibliography(resp.bibliography.as_ref(), format);

        Ok((formatted_clusters, bibliography, detail))
    }

    fn format_items_hayagriva(
        &self,
        style_xml: &str,
        lang: &str,
        csl_items: Vec<Value>,
        format: CiteOutputFormat,
        started: ElapsedTimer,
    ) -> Result<FormattedCitation> {
        let locales = self.styles.all_locales_map();
        let fmt_name = format.as_str().to_owned();

        let cite_resp = zn_cite::format_items(zn_cite::driver::FormatRequest {
            style_xml: style_xml.to_owned(),
            locales: locales.clone(),
            lang: lang.to_owned(),
            items: csl_items.clone(),
            mode: "citation".to_owned(),
            formats: vec![fmt_name.clone()],
        })
        .map_err(|e| anyhow!("Hayagriva citation formatting failed: {e}"))?;

        let citation = match format {
            CiteOutputFormat::Text => cite_resp.text.unwrap_or_default(),
            CiteOutputFormat::Html => cite_resp.html.unwrap_or_default(),
        };

        let bib_result = zn_cite::format_items(zn_cite::driver::FormatRequest {
            style_xml: style_xml.to_owned(),
            locales,
            lang: lang.to_owned(),
            items: csl_items,
            mode: "bibliography".to_owned(),
            formats: vec![fmt_name],
        });

        let bibliography = match bib_result {
            Ok(resp) => match format {
                CiteOutputFormat::Text => resp.text.unwrap_or_default(),
                CiteOutputFormat::Html => resp.html.unwrap_or_default(),
            },
            // Some note-only styles omit `<bibliography>`; return empty string rather than failing.
            Err(zn_base::error::CoreError::Http { status: 422, .. }) => String::new(),
            Err(e) => return Err(anyhow!("Hayagriva bibliography formatting failed: {e}")),
        };

        Ok(FormattedCitation {
            engine_used: CiteRuntimeEngine::Hayagriva,
            citation: citation.trim().to_owned(),
            bibliography: bibliography.trim().to_owned(),
            elapsed_ms: started.elapsed_ms(),
        })
    }

    fn format_document_hayagriva(
        &self,
        style_xml: &str,
        lang: &str,
        csl_items: Vec<Value>,
        clusters: &[Vec<String>],
        format: CiteOutputFormat,
    ) -> Result<(Vec<String>, String)> {
        let full_clusters: Vec<CiteCluster> = clusters
            .iter()
            .enumerate()
            .map(|(idx, ids)| CiteCluster::from_ids(format!("c{idx}"), ids))
            .collect();
        self.format_document_clusters_hayagriva(
            style_xml,
            lang,
            csl_items,
            &full_clusters,
            &[],
            format,
        )
    }

    pub(crate) fn format_document_clusters_hayagriva(
        &self,
        style_xml: &str,
        lang: &str,
        csl_items: Vec<Value>,
        clusters: &[CiteCluster],
        uncited: &[String],
        format: CiteOutputFormat,
    ) -> Result<(Vec<String>, String)> {
        let mut items_map: HashMap<String, Value> = HashMap::with_capacity(csl_items.len());
        for (idx, mut item) in csl_items.into_iter().enumerate() {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("item_{idx}"));
            if let Some(obj) = item.as_object_mut() {
                obj.insert("id".to_owned(), Value::String(id.clone()));
            }
            items_map.insert(id, item);
        }

        let citations_input: Vec<zn_cite::driver::DocCitationInput> = clusters
            .iter()
            .enumerate()
            .map(|(idx, c)| zn_cite::driver::DocCitationInput {
                citation_id: format!("c{idx}"),
                note_index: c.note_index.unwrap_or(0) as usize,
                unsorted: c.unsorted,
                items: c
                    .items
                    .iter()
                    .map(|i| zn_cite::driver::DocCitationItemInput {
                        id: i.id.clone(),
                        locator: i.locator.clone(),
                        label: i.label.clone(),
                        prefix: i.prefix.clone(),
                        suffix: i.suffix.clone(),
                        suppress_author: i.suppress_author,
                        author_only: i.author_only,
                    })
                    .collect(),
            })
            .collect();

        let uncited_ids: Vec<String> = uncited
            .iter()
            .filter(|id| items_map.contains_key(id.as_str()))
            .cloned()
            .collect();

        let resp = zn_cite::format_doc(zn_cite::driver::FormatDocRequest {
            style_xml: style_xml.to_owned(),
            locales: self.styles.all_locales_map(),
            lang: lang.to_owned(),
            citations: citations_input,
            items: items_map,
            uncited: uncited_ids,
            want_bibliography: true,
        })
        .map_err(|e| anyhow!("Hayagriva document formatting failed: {e}"))?;

        let formatted_clusters: Vec<String> = (0..clusters.len())
            .map(|idx| {
                let raw_html = resp
                    .citations
                    .get(&format!("c{idx}"))
                    .cloned()
                    .unwrap_or_default();
                match format {
                    CiteOutputFormat::Html => raw_html.trim().to_owned(),
                    CiteOutputFormat::Text => html_to_plain_text(&raw_html),
                }
            })
            .collect();

        let bibliography = match resp.bibliography {
            Some(bib) if !bib.entries.is_empty() => match format {
                CiteOutputFormat::Html => {
                    let mut body = String::from("<div class=\"csl-bib-body\">");
                    for entry in &bib.entries {
                        body.push_str("\n  ");
                        body.push_str(&entry.html);
                    }
                    body.push_str("\n</div>");
                    body
                }
                CiteOutputFormat::Text => bib
                    .entries
                    .iter()
                    .map(|e| html_to_plain_text(&e.html))
                    .collect::<Vec<_>>()
                    .join("\n"),
            },
            _ => String::new(),
        };

        Ok((formatted_clusters, bibliography))
    }
}

/// Strip simple inline/block HTML tags and decode common HTML entities for `CiteOutputFormat::Text`.
pub(crate) fn html_to_plain_text(html: &str) -> String {
    decode_html_entities(&strip_html_tags(html, false))
        .trim()
        .to_owned()
}

/// One bibliography entry as plain text: the entry's HTML stripped and trimmed, then the spaces
/// the style ends the entry with (citeproc-js: `"...1321. "`). citeproc-rs reports those spaces
/// in `trailing`, read from the same render tree as the HTML, so nothing is guessed from the
/// HTML's whitespace.
fn entry_plain_text(entry: &citeproc::ZincDocBibEntryOut) -> String {
    let text = decode_html_entities(&strip_html_tags(&entry.html, true));
    let body = text.trim();
    if body.is_empty() {
        return String::new();
    }
    format!("{body}{}", entry.trailing)
}

/// Strips HTML tags. A `</div>` adds a space before the next text (Vancouver `1.` + text); with
/// `defer_div_space` that space is skipped when the text already starts with whitespace or
/// nothing follows, otherwise it is added at once, as `html_to_plain_text` always did.
fn strip_html_tags(html: &str, defer_div_space: bool) -> String {
    let mut stripped = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut pending_space = false;

    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                // Add a space between adjacent margin/inline divs (e.g., Vancouver `1.` + text).
                if tag_buf.starts_with("/div")
                    && !stripped.is_empty()
                    && !stripped.ends_with(' ')
                    && !stripped.ends_with('\n')
                {
                    if defer_div_space {
                        pending_space = true;
                    } else {
                        stripped.push(' ');
                    }
                }
            }
            _ if in_tag => tag_buf.push(ch),
            _ => {
                if pending_space && !ch.is_whitespace() {
                    stripped.push(' ');
                }
                pending_space = false;
                stripped.push(ch);
            }
        }
    }
    stripped
}

/// Single-pass HTML entity decoder supporting named entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`,
/// `&apos;`, `&nbsp;`, `&ndash;`, `&mdash;`), decimal `&#...;`, and hex `&#x...;` / `&#X...;`.
///
/// Decodes in a single forward pass so `&amp;lt;` decodes to `&lt;` (never double-decoded to `<`).
pub(crate) fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            if semi > 0 && semi <= 16 {
                let entity = &after_amp[..semi];
                if !entity.contains('&') {
                    let decoded = match entity {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "nbsp" => Some(' '),
                        "ndash" => Some('\u{2013}'),
                        "mdash" => Some('\u{2014}'),
                        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                            u32::from_str_radix(&entity[2..], 16)
                                .ok()
                                .and_then(char::from_u32)
                        }
                        _ if entity.starts_with('#') => {
                            entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                        }
                        _ => None,
                    };
                    if let Some(ch) = decoded {
                        out.push(ch);
                        rest = &after_amp[semi + 1..];
                        continue;
                    }
                }
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

/// Normalize whitespace for cross-engine parity comparisons in `preview_all_engines`.
fn normalize_preview_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected panic".to_owned()
    }
}

/// Minimal linear-memory C-ABI bridge for standalone `wasm32` builds of `zn-cite-runtime`
/// (e.g. the website's live Word sidebar demo and `word/sidebar` unit tests). Exposes the exact
/// `/api/cite/document/*` session protocol backed by `citeproc-rs`, with zero `wasm-bindgen-cli`
/// glue required to instantiate the module.
#[cfg(target_arch = "wasm32")]
mod wasm_document_api {
    use std::cell::RefCell;

    use crate::CiteRuntime;

    thread_local! {
        static RUNTIME: RefCell<Option<CiteRuntime>> = const { RefCell::new(None) };
        static LAST_RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn zn_cite_alloc(len: usize) -> *mut u8 {
        if len == 0 {
            return std::ptr::dangling_mut();
        }
        let mut buf = Vec::<u8>::with_capacity(len);
        let ptr = buf.as_mut_ptr();
        std::mem::forget(buf);
        ptr
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn zn_cite_dealloc(ptr: *mut u8, len: usize) {
        if len == 0 || ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` and `len` were returned by `zn_cite_alloc(len)` from a `Vec::with_capacity(len)`
        // that was forgotten without modifying its capacity.
        unsafe {
            let _ = Vec::from_raw_parts(ptr, 0, len);
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn zn_cite_result_ptr() -> *const u8 {
        LAST_RESULT.with(|buf| buf.borrow().as_ptr())
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn zn_cite_document_api_call(
        action_ptr: *const u8,
        action_len: usize,
        body_ptr: *const u8,
        body_len: usize,
    ) -> usize {
        let action = read_utf8(action_ptr, action_len);
        let body = read_utf8(body_ptr, body_len);
        let (status, resp_body) = RUNTIME.with(|slot| {
            let mut guard = slot.borrow_mut();
            let rt = guard.get_or_insert_with(CiteRuntime::new);
            rt.dispatch_document_api_json(action, body)
        });
        let envelope = format!("{{\"status\":{status},\"body\":{resp_body}}}");
        let bytes = envelope.into_bytes();
        let len = bytes.len();
        LAST_RESULT.with(|buf| {
            *buf.borrow_mut() = bytes;
        });
        len
    }

    fn read_utf8<'a>(ptr: *const u8, len: usize) -> &'a str {
        if len == 0 || ptr.is_null() {
            return "";
        }
        // SAFETY: The JS host allocates a linear-memory buffer with `zn_cite_alloc(len)`, writes
        // `len` UTF-8 bytes into it, and keeps it valid for the duration of this synchronous call.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        std::str::from_utf8(slice).unwrap_or("")
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn require_citeproc_path() -> Option<PathBuf> {
    if let Some(path) = crate::styles::discover_citeproc_js() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some() || std::env::var_os("ZN_PARITY_REQUIRE_JS").is_some() {
        panic!(
            "citeproc_commonjs.js not found while CI or ZN_PARITY_REQUIRE_JS is set \
             (set ZN_CITEPROC_JS or install citeproc_commonjs.js)"
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;

    fn require_citeproc_available(runtime: &CiteRuntime) -> bool {
        if runtime.citeproc_available() {
            return true;
        }
        if std::env::var_os("CI").is_some() || std::env::var_os("ZN_PARITY_REQUIRE_JS").is_some() {
            panic!(
                "citeproc_commonjs.js not found while CI or ZN_PARITY_REQUIRE_JS is set \
                 (set ZN_CITEPROC_JS or install citeproc_commonjs.js)"
            );
        }
        false
    }

    fn sample_zotero_article() -> Value {
        json!({
            "key": "ART00001",
            "itemType": "journalArticle",
            "title": "Enhanced recovery after surgery in liver transplantation",
            "creators": [
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
            ],
            "publicationTitle": "New England Journal of Medicine",
            "journalAbbreviation": "N Engl J Med",
            "volume": "382",
            "issue": "5",
            "pages": "123-130",
            "date": "2020-03-15",
            "DOI": "10.1000/xyz123",
            "url": "https://example.org/articles/xyz123",
            "ISSN": "0028-4793"
        })
    }

    fn sample_zotero_book() -> Value {
        json!({
            "key": "BOOK0001",
            "itemType": "book",
            "title": "Principles of Surgery",
            "creators": [
                { "creatorType": "author", "firstName": "Seymour", "lastName": "Schwartz" },
                { "creatorType": "editor", "firstName": "Dana", "lastName": "Brunicardi" }
            ],
            "publisher": "McGraw-Hill",
            "place": "New York",
            "date": "2019",
            "edition": "11",
            "ISBN": "978-1-259-83535-3 1259835359"
        })
    }

    #[test]
    fn runtime_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CiteRuntime>();
        assert_send_sync::<Arc<CiteRuntime>>();
    }

    #[test]
    fn zotero_item_to_csl_json_maps_fields_creators_and_dates() {
        let csl = zotero_item_to_csl_json(&sample_zotero_article());
        assert_eq!(csl["id"], "ART00001");
        assert_eq!(csl["type"], "article-journal");
        assert_eq!(
            csl["title"],
            "Enhanced recovery after surgery in liver transplantation"
        );
        assert_eq!(csl["container-title"], "New England Journal of Medicine");
        assert_eq!(csl["container-title-short"], "N Engl J Med");
        assert_eq!(csl["volume"], "382");
        assert_eq!(csl["issue"], "5");
        assert_eq!(csl["page"], "123-130");
        assert_eq!(csl["DOI"], "10.1000/xyz123");
        // A paper article with pages is cited without its URL, as in Zotero.
        assert!(csl.get("URL").is_none(), "{csl}");
        let mut no_pages = sample_zotero_article();
        no_pages.as_object_mut().unwrap().remove("pages");
        assert_eq!(
            zotero_item_to_csl_json(&no_pages)["URL"],
            "https://example.org/articles/xyz123"
        );
        assert_eq!(csl["ISSN"], "0028-4793");
        assert_eq!(csl["issued"]["date-parts"], json!([[2020, 3, 15]]));
        assert_eq!(csl["author"][0]["family"], "Smith");
        assert_eq!(csl["author"][0]["given"], "Jane");
        assert_eq!(csl["author"][1]["family"], "Jones");

        let book_csl = zotero_item_to_csl_json(&sample_zotero_book());
        assert_eq!(book_csl["type"], "book");
        assert_eq!(book_csl["publisher"], "McGraw-Hill");
        assert_eq!(book_csl["publisher-place"], "New York");
        assert_eq!(book_csl["ISBN"], "978-1-259-83535-3");
        assert_eq!(book_csl["editor"][0]["family"], "Brunicardi");
        assert_eq!(book_csl["issued"]["date-parts"], json!([[2019]]));

        // Institutional author + natural language date + Extra override + {key, data} wrapper
        let wrapped = json!({
            "key": "ORG00001",
            "data": {
                "itemType": "report",
                "title": "Global Health Report",
                "creators": [{ "creatorType": "author", "name": "World Health Organization" }],
                "date": "May 4, 2021",
                "extra": "PMID: 12345678\nGeneral note line"
            }
        });
        let org_csl = zotero_item_to_csl_json(&wrapped);
        assert_eq!(org_csl["id"], "ORG00001");
        assert_eq!(org_csl["type"], "report");
        assert_eq!(org_csl["author"][0]["literal"], "World Health Organization");
        assert_eq!(org_csl["issued"]["date-parts"], json!([[2021, 5, 4]]));
        assert_eq!(org_csl["PMID"], "12345678");
        assert_eq!(org_csl["note"], "General note line");
    }

    #[test]
    fn citeproc_js_formats_apa_journal_article() {
        for backend in CiteJsBackend::built_in() {
            let runtime = CiteRuntime::with_js_backend(backend);
            if !require_citeproc_available(&runtime) {
                return;
            }

            let items = vec![sample_zotero_article()];
            let text_out = runtime
                .format_items(
                    CiteRuntimeEngine::CiteprocJs,
                    "apa",
                    &items,
                    CiteOutputFormat::Text,
                )
                .expect("citeproc-js APA text formatting should succeed");

            assert_eq!(text_out.engine_used, CiteRuntimeEngine::CiteprocJs);
            assert_eq!(
                runtime.js_backend_in_use(),
                Some(backend),
                "no silent engine fallback"
            );
            assert!(
                text_out.citation.contains("Smith")
                    && text_out.citation.contains("Jones")
                    && text_out.citation.contains("2020"),
                "unexpected APA citation: {}",
                text_out.citation
            );
            assert!(
                text_out.bibliography.contains("Smith")
                    && text_out.bibliography.contains("2020")
                    && text_out
                        .bibliography
                        .contains("Enhanced recovery after surgery in liver transplantation"),
                "unexpected APA bibliography: {}",
                text_out.bibliography
            );

            // Second warm call should reuse the cached CSL.Engine and also support HTML output.
            let html_out = runtime
                .format_items(
                    CiteRuntimeEngine::CiteprocJs,
                    "apa",
                    &items,
                    CiteOutputFormat::Html,
                )
                .expect("citeproc-js APA HTML formatting should succeed");
            assert_eq!(html_out.engine_used, CiteRuntimeEngine::CiteprocJs);
            assert!(
                html_out
                    .bibliography
                    .contains("<i>New England Journal of Medicine</i>"),
                "expected italicized journal title in APA HTML: {}",
                html_out.bibliography
            );
        }
    }

    #[test]
    fn hayagriva_formats_apa_and_vancouver() {
        let runtime = CiteRuntime::new();
        let items = vec![sample_zotero_article(), sample_zotero_book()];

        let apa = runtime
            .format_items(
                CiteRuntimeEngine::Hayagriva,
                "apa",
                &items,
                CiteOutputFormat::Text,
            )
            .expect("Hayagriva APA formatting should succeed");
        assert_eq!(apa.engine_used, CiteRuntimeEngine::Hayagriva);
        assert!(
            apa.citation.contains("Smith") && apa.citation.contains("2020"),
            "unexpected Hayagriva APA citation: {}",
            apa.citation
        );
        assert!(
            apa.bibliography.contains("Smith")
                && apa.bibliography.contains("Enhanced recovery after surgery")
                && apa.bibliography.contains("Principles of Surgery"),
            "unexpected Hayagriva APA bibliography: {}",
            apa.bibliography
        );

        let vancouver = runtime
            .format_items(
                CiteRuntimeEngine::Hayagriva,
                "vancouver",
                &items,
                CiteOutputFormat::Html,
            )
            .expect("Hayagriva Vancouver formatting should succeed");
        assert_eq!(vancouver.engine_used, CiteRuntimeEngine::Hayagriva);
        assert_eq!(vancouver.citation, "(1,2)");
        assert!(
            vancouver
                .bibliography
                .contains("<div class=\"csl-bib-body\">")
        );
    }

    #[test]
    fn format_document_works_with_both_engines() {
        for backend in CiteJsBackend::built_in() {
            let runtime = CiteRuntime::with_js_backend(backend);
            let items = vec![sample_zotero_article(), sample_zotero_book()];
            let clusters = vec![
                vec!["ART00001".to_owned()],
                vec!["BOOK0001".to_owned()],
                vec!["ART00001".to_owned(), "BOOK0001".to_owned()],
            ];

            let mut engines = vec![CiteRuntimeEngine::CiteprocRs, CiteRuntimeEngine::Hayagriva];
            if runtime.citeproc_available() {
                engines.insert(0, CiteRuntimeEngine::CiteprocJs);
            }
            for engine in engines {
                let (cites, bib) = runtime
                    .format_document(
                        engine,
                        "vancouver",
                        &items,
                        &clusters,
                        CiteOutputFormat::Text,
                    )
                    .expect("format_document should succeed");
                assert_eq!(cites.len(), 3);
                assert!(
                    cites[0].contains('1'),
                    "engine={engine:?}, cite0={}",
                    cites[0]
                );
                assert!(
                    cites[1].contains('2'),
                    "engine={engine:?}, cite1={}",
                    cites[1]
                );
                assert!(
                    bib.contains("Smith") && bib.contains("Schwartz"),
                    "engine={engine:?}, bib={bib}"
                );
            }
        }
    }

    #[test]
    fn generate_citekey_uses_zn_bbt() {
        let runtime = CiteRuntime::new();
        let article = sample_zotero_article();

        let default_key = runtime.generate_citekey(&article);
        assert_eq!(default_key, "smithEnhancedRecoverySurgery2020");

        let custom_key = generate_bbt_citekey(&article, Some("auth.upper + '_' + year"));
        assert_eq!(custom_key, "SMITH_2020");

        let pinned_item = json!({
            "key": "PIN1",
            "itemType": "book",
            "title": "Some Book",
            "extra": "Citation Key: myPinnedKey2025"
        });
        assert_eq!(generate_bbt_citekey(&pinned_item, None), "myPinnedKey2025");

        // Also works on CSL-JSON input directly.
        let csl = zotero_item_to_csl_json(&article);
        assert_eq!(
            runtime.generate_citekey(&csl),
            "smithEnhancedRecoverySurgery2020"
        );
    }

    #[test]
    fn available_styles_and_fallback_styles_format_cleanly() {
        for backend in CiteJsBackend::built_in() {
            let runtime = CiteRuntime::with_js_backend(backend);
            let styles = runtime.available_styles();
            for expected in [
                "apa",
                "vancouver",
                "chicago-author-date",
                "ieee",
                "mla",
                "harvard-cite-them-right",
            ] {
                assert!(
                    styles.iter().any(|(id, _)| id == expected),
                    "missing expected style '{expected}' in {styles:?}"
                );
            }

            let items = vec![sample_zotero_article()];
            let mut engines = vec![CiteRuntimeEngine::CiteprocRs, CiteRuntimeEngine::Hayagriva];
            if runtime.citeproc_available() {
                engines.insert(0, CiteRuntimeEngine::CiteprocJs);
            }
            for style_id in [
                "chicago-author-date",
                "ieee",
                "mla",
                "harvard-cite-them-right",
            ] {
                for &engine in &engines {
                    let res = runtime
                        .format_items(engine, style_id, &items, CiteOutputFormat::Text)
                        .unwrap_or_else(|e| {
                            panic!("style={style_id} engine={engine:?} failed: {e}")
                        });
                    assert!(
                        !res.citation.is_empty(),
                        "empty citation for {style_id} ({engine:?})"
                    );
                    assert!(
                        res.bibliography.contains("Smith"),
                        "missing author in {style_id} ({engine:?}): {}",
                        res.bibliography
                    );
                }
            }
        }
    }

    #[test]
    fn compile_bytecode_cache_reports_unsupported_for_brimstone() {
        let err = compile_bytecode_cache("module.exports = { version: '1.0' };")
            .expect_err("Brimstone loads source directly without QuickJS bytecode");
        assert!(
            err.to_string().contains("Brimstone"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn style_catalogue_has_35_plus_styles_and_supports_search_and_category_filter() {
        let all = search_styles("", None);
        assert!(
            all.len() >= 36,
            "expected at least 36 catalogue styles, found {}",
            all.len()
        );

        // Verify key academic styles exist
        for expected_id in [
            "apa",
            "vancouver",
            "ieee",
            "chicago-author-date",
            "chicago-note-bibliography",
            "nature",
            "science",
            "the-lancet",
            "bmj",
            "new-england-journal-of-medicine",
            "jama",
            "cell",
            "plos-one",
            "mla",
            "harvard-cite-them-right",
            "springer-basic-author-date",
            "elsevier-vancouver",
            "elsevier-harvard",
            "american-chemical-society",
            "american-institute-of-physics",
            "american-mathematical-society",
            "royal-society-of-chemistry",
            "oscola",
            "bluebook-law-review",
            "modern-humanities-research-association",
            "turabian-fullnote-bibliography",
            "pnas",
            "frontiers",
            "mdpi",
            "american-sociological-association",
            "american-political-science-association",
            "american-anthropological-association",
            "din-1505-2",
            "associacao-brasileira-de-normas-tecnicas",
            "china-national-standard-gb-t-7714-2015-numeric",
            "american-medical-association",
        ] {
            assert!(
                all.iter().any(|s| s.id == expected_id),
                "missing expected catalogue style '{expected_id}'"
            );
        }

        // Category filtering (case-insensitive)
        let author_date = search_styles("", Some("Author-Date"));
        let numeric = search_styles("", Some("numeric"));
        let notes = search_styles("", Some("Note"));
        assert!(!author_date.is_empty());
        assert!(!numeric.is_empty());
        assert!(!notes.is_empty());
        assert!(author_date.iter().all(|s| s.category == "author-date"));
        assert!(numeric.iter().all(|s| s.category == "numeric"));
        assert!(notes.iter().all(|s| s.category == "note"));
        assert_eq!(search_styles("", Some("all")).len(), all.len());

        // Keyword & abbreviation search
        let nejm = search_styles("NEJM", None);
        assert!(
            nejm.iter()
                .any(|s| s.id == "new-england-journal-of-medicine"),
            "NEJM search failed: {nejm:?}"
        );
        let legal_notes = search_styles("oscola", Some("note"));
        assert_eq!(legal_notes.len(), 1);
        assert_eq!(legal_notes[0].id, "oscola");
        assert_eq!(legal_notes[0].category_label(), "Note");

        // Runtime instance search matches free function
        let runtime = CiteRuntime::new();
        assert!(runtime.style_catalog().len() >= 36);
        assert!(!runtime.search_styles("lancet", Some("numeric")).is_empty());
    }

    #[test]
    fn all_catalogue_styles_format_cleanly_in_both_engines() {
        for backend in CiteJsBackend::built_in() {
            let runtime = CiteRuntime::with_js_backend(backend);
            let items = vec![sample_zotero_article(), sample_zotero_book()];
            let sample_styles = [
                "apa",
                "vancouver",
                "ieee",
                "chicago-author-date",
                "chicago-note-bibliography",
                "chicago-notes-bibliography",
                "nature",
                "science",
                "the-lancet",
                "bmj",
                "new-england-journal-of-medicine",
                "jama",
                "cell",
                "plos-one",
                "mla",
                "harvard-cite-them-right",
                "springer-basic-author-date",
                "elsevier-vancouver",
                "elsevier-harvard",
                "american-chemical-society",
                "american-institute-of-physics",
                "american-mathematical-society",
                "royal-society-of-chemistry",
                "oscola",
                "bluebook-law-review",
                "modern-humanities-research-association",
                "turabian-fullnote-bibliography",
                "pnas",
                "frontiers",
                "mdpi",
                "american-sociological-association",
                "american-political-science-association",
                "american-anthropological-association",
                "din-1505-2",
                "associacao-brasileira-de-normas-tecnicas",
                "china-national-standard-gb-t-7714-2015-numeric",
                "american-medical-association",
            ];

            let mut engines = vec![CiteRuntimeEngine::CiteprocRs, CiteRuntimeEngine::Hayagriva];
            if runtime.citeproc_available() {
                engines.insert(0, CiteRuntimeEngine::CiteprocJs);
            }
            for style_id in sample_styles {
                for &engine in &engines {
                    let res = runtime
                        .format_items(engine, style_id, &items, CiteOutputFormat::Text)
                        .unwrap_or_else(|e| {
                            panic!("style '{style_id}' with engine {engine:?} failed: {e}")
                        });
                    assert!(
                        !res.citation.trim().is_empty(),
                        "empty citation for '{style_id}' ({engine:?})"
                    );
                    // The official Bluebook style formats notes only (it has no bibliography).
                    let text = if style_id == "bluebook-law-review" {
                        &res.citation
                    } else {
                        &res.bibliography
                    };
                    // Some styles (ABNT) write family names in capitals.
                    assert!(
                        text.to_lowercase().contains("smith"),
                        "missing author in bibliography for '{style_id}' ({engine:?}): {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn install_csl_from_file_validates_and_copies_to_temp_dir() {
        let base =
            std::env::temp_dir().join(format!("zn_cite_runtime_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let dest_dir = base.join("styles");
        fs::create_dir_all(&src_dir).expect("create src dir");

        let custom_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-GB">
  <info>
    <title>Custom Surgical Journal Style</title>
    <id>http://www.zotero.org/styles/custom-surgical-journal</id>
    <category citation-format="numeric"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <citation>
    <layout prefix="[" suffix="]">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography>
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#;

        let valid_path = src_dir.join("my_upload.csl");
        fs::write(&valid_path, custom_xml).expect("write valid csl");

        let installed = install_csl_from_file_to_dir(&valid_path, &dest_dir)
            .expect("valid custom csl should install");
        assert_eq!(installed.id, "custom-surgical-journal");
        assert_eq!(installed.title, "Custom Surgical Journal Style");
        assert_eq!(installed.category, "numeric");
        assert_eq!(installed.default_locale, "en-GB");
        assert!(installed.is_custom);
        let copied = dest_dir.join("custom-surgical-journal.csl");
        assert!(
            copied.is_file(),
            "expected copied file at {}",
            copied.display()
        );

        // Malformed file should return an Err
        let invalid_path = src_dir.join("broken.csl");
        fs::write(&invalid_path, "<html>not a csl style</html>").expect("write invalid csl");
        let err = install_csl_from_file_to_dir(&invalid_path, &dest_dir)
            .expect_err("invalid csl should fail validation");
        assert!(err.contains("<style>"), "unexpected error: {err}");

        // Missing file should return an Err
        let missing_err = install_csl_from_file_to_dir(&src_dir.join("missing.csl"), &dest_dir)
            .expect_err("missing csl should fail");
        assert!(
            missing_err.contains("not found"),
            "unexpected error: {missing_err}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn zotero_repo_index_parsing_search_filtering_and_xml_validation_work_offline() {
        let sample_json = r#"[
            {
                "name": "the-lancet",
                "title": "The Lancet",
                "categories": { "format": "numeric", "fields": ["medicine"] },
                "updated": "2024-09-01T12:00:00Z",
                "dependent": 0
            },
            {
                "name": "the-lancet-oncology",
                "title": "The Lancet Oncology",
                "categories": { "format": "numeric", "fields": ["medicine", "oncology"] },
                "updated": "2024-09-02T12:00:00Z",
                "dependent": 1
            },
            {
                "name": "oxford-art-journal",
                "title": "Oxford Art Journal",
                "categories": { "format": "note", "fields": ["humanities"] },
                "updated": "2024-05-10T00:00:00Z",
                "dependent": 0
            },
            {
                "name": "bmj",
                "title": "BMJ",
                "categories": { "format": "numeric", "fields": ["medicine"] },
                "updated": "2024-06-15T00:00:00Z",
                "dependent": 0
            },
            {
                "name": "apa",
                "title": "American Psychological Association 7th edition",
                "categories": { "format": "author-date", "fields": ["psychology", "generic-base"] },
                "updated": "2024-11-01T00:00:00Z",
                "dependent": 0
            },
            {
                "name": "../bad-traversal",
                "title": "Malicious entry should be ignored"
            }
        ]"#;

        let mut installed = std::collections::HashSet::new();
        installed.insert("apa".to_owned());
        installed.insert("bmj".to_owned());

        let entries = parse_zotero_styles_index(sample_json, &installed)
            .expect("valid Zotero styles.json should parse");
        assert_eq!(
            entries.len(),
            5,
            "invalid path-traversal entry must be skipped"
        );

        // Independent styles come before dependent styles, then A-Z
        assert_eq!(entries[0].id, "apa");
        assert!(entries[0].installed);
        assert_eq!(entries[1].id, "bmj");
        assert!(entries[1].installed);
        assert_eq!(entries[4].id, "the-lancet-oncology");
        assert!(!entries[4].installed);

        // Search query ranking and limit
        let lancet = search_repo_styles(&entries, "lancet", None, 10);
        assert_eq!(lancet.len(), 2);
        assert_eq!(lancet[0].id, "the-lancet");
        assert_eq!(lancet[1].id, "the-lancet-oncology");

        let lancet_limited = search_repo_styles(&entries, "lancet", None, 1);
        assert_eq!(lancet_limited.len(), 1);
        assert_eq!(lancet_limited[0].id, "the-lancet");

        // Format filter
        let notes = search_repo_styles(&entries, "", Some("note"), 10);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, "oxford-art-journal");

        // Field search + format filter
        let med_numeric = search_repo_styles(&entries, "medicine", Some("numeric"), 10);
        assert_eq!(med_numeric.len(), 3);
        assert!(med_numeric.iter().all(|e| e.format == "numeric"));

        // XML validation & install_csl_xml_to_dir
        let base =
            std::env::temp_dir().join(format!("zn_cite_repo_install_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let dependent_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" default-locale="en-GB">
  <info>
    <title>The Lancet Oncology</title>
    <id>http://www.zotero.org/styles/the-lancet-oncology</id>
    <link href="http://www.zotero.org/styles/the-lancet" rel="independent-parent"/>
    <category citation-format="numeric"/>
  </info>
</style>"#;

        assert_eq!(
            styles::extract_independent_parent(dependent_xml).as_deref(),
            Some("the-lancet")
        );

        let installed_entry = install_csl_xml_to_dir("the-lancet-oncology", dependent_xml, &base)
            .expect("valid dependent CSL XML should install");
        assert_eq!(installed_entry.id, "the-lancet-oncology");
        assert_eq!(installed_entry.title, "The Lancet Oncology");
        assert_eq!(installed_entry.category, "numeric");
        assert!(base.join("the-lancet-oncology.csl").is_file());

        // Invalid XML rejected
        assert!(
            install_csl_xml_to_dir("broken", "<!DOCTYPE html><html>404</html>", &base).is_err()
        );

        // Invalid ID rejected before any network call
        assert!(download_and_install_repo_style("../evil").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    /// Regression: a long document (50 items, many clusters) formatted repeatedly used to exhaust
    /// the QuickJS heap limit and throw `citeproc-js error: null`.
    #[test]
    fn citeproc_js_survives_repeated_50_item_documents() {
        for backend in CiteJsBackend::built_in() {
            let runtime = CiteRuntime::with_js_backend(backend);
            if !require_citeproc_available(&runtime) {
                return;
            }
            let items: Vec<Value> = (0..50)
                .map(|i| {
                    json!({
                        "key": format!("LONG{i:04}"),
                        "itemType": if i % 5 == 0 { "book" } else { "journalArticle" },
                        "title": format!(
                            "A long and realistic title about subject number {i}: methods, results and open questions in the field"
                        ),
                        "creators": [
                            { "creatorType": "author", "firstName": format!("Given{i}"), "lastName": format!("Family{i}") },
                            { "creatorType": "author", "firstName": "Alan B", "lastName": format!("Coauthor{}", i * 7) },
                            { "creatorType": "author", "firstName": "Chris", "lastName": format!("Third{}", i * 3) }
                        ],
                        "publicationTitle": format!("Journal of Studies Volume {}", i % 11),
                        "publisher": "Example Press",
                        "volume": format!("{}", 10 + i),
                        "issue": format!("{}", 1 + i % 4),
                        "pages": format!("{}-{}", 100 + i, 120 + i),
                        "date": format!("{}-0{}-1{}", 1990 + (i % 33), 1 + i % 9, i % 9),
                        "DOI": format!("10.1000/long.{i}"),
                        "url": format!("https://example.org/articles/{i}")
                    })
                })
                .collect();
            let ids: Vec<String> = items
                .iter()
                .map(|v| v["key"].as_str().unwrap().to_owned())
                .collect();
            let clusters: Vec<Vec<String>> = (0..120)
                .map(|c| vec![ids[c % 50].clone(), ids[(c * 7 + 3) % 50].clone()])
                .collect();

            for round in 0..3 {
                for style in ["apa"] {
                    let out = runtime
                        .format_items(
                            CiteRuntimeEngine::CiteprocJs,
                            style,
                            &items,
                            CiteOutputFormat::Html,
                        )
                        .unwrap_or_else(|e| panic!("format_items {style} round {round}: {e}"));
                    assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocJs);
                    assert!(
                        out.bibliography.contains("Family49")
                            || out.bibliography.contains("Family0")
                    );
                    let (cites, bib) = runtime
                        .format_document(
                            CiteRuntimeEngine::CiteprocJs,
                            style,
                            &items,
                            &clusters,
                            CiteOutputFormat::Html,
                        )
                        .unwrap_or_else(|e| panic!("format_document {style} round {round}: {e}"));
                    assert_eq!(cites.len(), clusters.len());
                    assert!(!bib.is_empty());
                }
            }
        }
    }

    /// Warm-up racing real format calls: the worker starts once, the engine is built once, and
    /// every call returns what a runtime that was never warmed returns.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn concurrent_prewarm_and_format_build_one_engine_with_correct_output() {
        for backend in CiteJsBackend::built_in() {
            let cold = CiteRuntime::with_js_backend(backend);
            if !require_citeproc_available(&cold) {
                return;
            }
            let items = vec![sample_zotero_article(), sample_zotero_book()];
            let expected = cold
                .format_items(
                    CiteRuntimeEngine::CiteprocJs,
                    "apa",
                    &items,
                    CiteOutputFormat::Text,
                )
                .unwrap();
            assert_eq!(expected.engine_used, CiteRuntimeEngine::CiteprocJs);

            let runtime = Arc::new(CiteRuntime::with_js_backend(backend));
            let handles: Vec<_> = (0..6)
                .map(|i| {
                    let runtime = Arc::clone(&runtime);
                    let items = items.clone();
                    std::thread::spawn(move || {
                        if i % 2 == 0 {
                            runtime.prewarm("apa", None);
                            runtime.prewarm("apa", None);
                        }
                        runtime
                            .format_items(
                                CiteRuntimeEngine::CiteprocJs,
                                "apa",
                                &items,
                                CiteOutputFormat::Text,
                            )
                            .unwrap()
                    })
                })
                .collect();
            for h in handles {
                let got = h.join().unwrap();
                assert_eq!(got.citation, expected.citation);
                assert_eq!(got.bibliography, expected.bibliography);
            }
            // Each detached `zn-cite-prewarm` thread holds an `Arc<CiteRuntime>` until its
            // request is queued on the worker; poll until all prewarm threads exit, then let
            // `citeproc_engine_builds()` drain the FIFO worker queue.
            let deadline = Instant::now() + Duration::from_secs(10);
            while Arc::strong_count(&runtime) > 1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                Arc::strong_count(&runtime),
                1,
                "detached prewarm threads did not finish within deadline"
            );
            assert_eq!(runtime.citeproc_engine_builds(), Some(1));
        }
    }

    /// Timing only (`--release`): `cargo test --release -p zn-cite-runtime --lib
    /// prewarm_latency -- --ignored --nocapture`
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore]
    fn prewarm_latency() {
        for backend in CiteJsBackend::built_in() {
            if !CiteRuntime::with_js_backend(backend).citeproc_available() {
                return;
            }
            let items = vec![sample_zotero_article(), sample_zotero_book()];
            let time_first = |runtime: &CiteRuntime| {
                let t = Instant::now();
                runtime
                    .format_items(
                        CiteRuntimeEngine::CiteprocJs,
                        "apa",
                        &items,
                        CiteOutputFormat::Text,
                    )
                    .unwrap();
                t.elapsed().as_secs_f64() * 1e3
            };
            for round in 0..3 {
                let cold = time_first(&CiteRuntime::with_js_backend(backend));
                let runtime = Arc::new(CiteRuntime::with_js_backend(backend));
                let t = Instant::now();
                runtime.prewarm("apa", None);
                let call = t.elapsed().as_secs_f64() * 1e3;
                while runtime.live_citeproc_worker().is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                while runtime.citeproc_engine_builds() != Some(1) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let warm_done = t.elapsed().as_secs_f64() * 1e3;
                let warm = time_first(&runtime);
                println!(
                    "round {round}: cold first citation {cold:.1} ms | prewarm() returned in {call:.2} ms, \
                     warm-up finished after {warm_done:.1} ms | first citation after prewarm {warm:.1} ms"
                );
            }
        }
    }

    #[test]
    fn citeproc_rs_formats_apa_and_vancouver_text_html_and_document() {
        let runtime = CiteRuntime::new();
        let items = vec![sample_zotero_article(), sample_zotero_book()];

        let apa = runtime
            .format_items(
                CiteRuntimeEngine::CiteprocRs,
                "apa",
                &items,
                CiteOutputFormat::Text,
            )
            .expect("citeproc-rs APA text formatting should succeed");
        assert_eq!(apa.engine_used, CiteRuntimeEngine::CiteprocRs);
        assert!(
            apa.citation.contains("Smith") && apa.citation.contains("2020"),
            "unexpected citeproc-rs APA citation: {}",
            apa.citation
        );
        assert!(
            apa.bibliography.contains("Smith") && apa.bibliography.contains("Schwartz"),
            "unexpected citeproc-rs APA bibliography: {}",
            apa.bibliography
        );

        let apa_html = runtime
            .format_items(
                CiteRuntimeEngine::CiteprocRs,
                "apa",
                &[sample_zotero_article()],
                CiteOutputFormat::Html,
            )
            .expect("citeproc-rs APA HTML formatting should succeed");
        assert_eq!(apa_html.engine_used, CiteRuntimeEngine::CiteprocRs);
        assert!(
            apa_html
                .bibliography
                .contains("<i>New England Journal of Medicine</i>"),
            "expected italicized journal title in citeproc-rs APA HTML: {}",
            apa_html.bibliography
        );

        let vancouver = runtime
            .format_items(
                CiteRuntimeEngine::CiteprocRs,
                "vancouver",
                &items,
                CiteOutputFormat::Text,
            )
            .expect("citeproc-rs Vancouver formatting should succeed");
        assert_eq!(vancouver.engine_used, CiteRuntimeEngine::CiteprocRs);
        assert!(
            vancouver.citation.contains('1') && vancouver.citation.contains('2'),
            "unexpected citeproc-rs Vancouver citation: {}",
            vancouver.citation
        );
        assert!(
            vancouver.bibliography.contains("Smith"),
            "unexpected citeproc-rs Vancouver bibliography: {}",
            vancouver.bibliography
        );

        let clusters = vec![vec!["ART00001".to_owned()], vec!["BOOK0001".to_owned()]];
        let (doc_cites, doc_bib) = runtime
            .format_document(
                CiteRuntimeEngine::CiteprocRs,
                "vancouver",
                &items,
                &clusters,
                CiteOutputFormat::Text,
            )
            .expect("citeproc-rs document formatting should succeed");
        assert_eq!(doc_cites.len(), 2);
        assert!(doc_cites[0].contains('1'), "cluster 0: {}", doc_cites[0]);
        assert!(doc_cites[1].contains('2'), "cluster 1: {}", doc_cites[1]);
        assert!(doc_bib.contains("Smith") && doc_bib.contains("Schwartz"));
    }

    #[test]
    fn paper_article_urls_follow_the_runtime_setting() {
        let runtime = CiteRuntime::new();
        assert!(!runtime.include_paper_urls(), "Zotero's default is off");
        // Without a DOI, so Vancouver cites the URL when it is allowed to.
        let mut article = sample_zotero_article();
        article.as_object_mut().unwrap().remove("DOI");
        let items = vec![article];
        let bibliography = |runtime: &CiteRuntime| {
            runtime
                .format_items(
                    CiteRuntimeEngine::CiteprocRs,
                    "vancouver",
                    &items,
                    CiteOutputFormat::Text,
                )
                .expect("citeproc-rs Vancouver formatting should succeed")
                .bibliography
        };

        let without = bibliography(&runtime);
        assert!(
            !without.contains("Available from"),
            "a paper article with pages must not print its URL by default: {without}"
        );

        runtime.set_include_paper_urls(true);
        assert!(runtime.include_paper_urls());
        let with = bibliography(&runtime);
        assert!(
            with.contains("Available from") && with.contains("example.org/articles/xyz123"),
            "the URL must print once the setting is on: {with}"
        );

        runtime.set_include_paper_urls(false);
        assert!(!bibliography(&runtime).contains("Available from"));
    }

    #[test]
    fn preview_all_engines_runs_apa_and_vancouver_with_parity_checks() {
        let runtime = CiteRuntime::new();
        let items = vec![sample_zotero_article()];

        for style_id in ["apa", "vancouver"] {
            let preview = runtime.preview_all_engines(style_id, &items);
            assert_eq!(preview.style_id, style_id);

            assert_eq!(preview.citeproc_js.engine, CiteRuntimeEngine::CiteprocJs);
            assert_eq!(preview.hayagriva.engine, CiteRuntimeEngine::Hayagriva);
            assert_eq!(preview.citeproc_rs.engine, CiteRuntimeEngine::CiteprocRs);

            assert!(
                preview.hayagriva.error.is_none(),
                "hayagriva failed for {style_id}: {:?}",
                preview.hayagriva.error
            );
            assert!(
                preview.citeproc_rs.error.is_none(),
                "citeproc-rs failed for {style_id}: {:?}",
                preview.citeproc_rs.error
            );
            assert!(
                !preview.hayagriva.citation.is_empty()
                    && !preview.hayagriva.bibliography.is_empty(),
                "hayagriva produced empty output for {style_id}"
            );
            assert!(
                !preview.citeproc_rs.citation.is_empty()
                    && !preview.citeproc_rs.bibliography.is_empty(),
                "citeproc-rs produced empty output for {style_id}"
            );
            assert_eq!(preview.citeproc_js.matches_js, None);

            if runtime.citeproc_available() {
                assert!(
                    preview.citeproc_js.error.is_none(),
                    "citeproc-js failed for {style_id}: {:?}",
                    preview.citeproc_js.error
                );
                assert!(
                    !preview.citeproc_js.citation.is_empty()
                        && !preview.citeproc_js.bibliography.is_empty(),
                    "citeproc-js produced empty output for {style_id}"
                );
                assert!(preview.hayagriva.matches_js.is_some());
                assert!(preview.citeproc_rs.matches_js.is_some());
            } else {
                let msg = preview
                    .citeproc_js
                    .error
                    .as_deref()
                    .expect("expected helpful optional-runtime message when citeproc-js is absent");
                assert!(
                    msg.contains("ZN_CITEPROC_JS") && msg.contains("citeproc_commonjs.js"),
                    "unexpected missing citeproc-js message: {msg}"
                );
            }
        }
    }

    #[test]
    fn html_to_plain_text_decodes_hex_decimal_and_named_entities_in_single_pass() {
        // Hex apostrophe emitted by HtmlWriter
        assert_eq!(html_to_plain_text("<i>O&#x27;Connor</i>"), "O'Connor");
        assert_eq!(html_to_plain_text("O&#X27;Connor"), "O'Connor");
        // No double-decoding of escaped entities
        assert_eq!(html_to_plain_text("&amp;lt;tag&amp;gt;"), "&lt;tag&gt;");
        assert_eq!(html_to_plain_text("&amp;amp;"), "&amp;");
        // Decimal, hex Unicode, and named entities
        assert_eq!(
            html_to_plain_text(
                "pp. 10&ndash;20 &mdash; &#8220;Quote&#x201D; &amp; &#39;ok&#39;&nbsp;end"
            ),
            "pp. 10\u{2013}20 \u{2014} \u{201C}Quote\u{201D} & 'ok' end"
        );
        // Bare ampersand before a real entity and unknown/invalid entities preserved safely
        assert_eq!(
            html_to_plain_text("A & B &lt; C &unknown; &#999999999;"),
            "A & B < C &unknown; &#999999999;"
        );
    }

    #[test]
    fn entry_plain_text_ends_with_the_entrys_trailing_and_nothing_else() {
        let entry = |html: &str, trailing: &str| citeproc::ZincDocBibEntryOut {
            ids: vec!["x".to_owned()],
            html: html.to_owned(),
            trailing: trailing.to_owned(),
        };
        // citeproc-rs HTML for the "transplantation" style (`tests/data/zinc-whitespace` in the
        // citeproc-rs fork), whose last display div is followed by the entry's trailing space.
        let with_space = entry(
            "<div class=\"csl-entry\">\n    <div class=\"csl-left-margin\">1. </div><div class=\"csl-right-inline\"><span style=\"baseline\">Cho S</span>. Expanding outcomes. <i><i>American Journal of Transplantation</i> </i>2018; 18: 1321.</div>\n   </div>",
            " ",
        );
        let text = entry_plain_text(&with_space);
        assert!(text.starts_with("1. Cho S. Expanding"), "{text:?}");
        assert!(text.ends_with("2018; 18: 1321. "), "{text:?}");
        assert!(!text.ends_with("  "), "{text:?}");
        // The plain-text helper still trims the whole string.
        assert!(html_to_plain_text(&with_space.html).ends_with("1321."));

        // An entry that ends with a URL has no space to keep, whatever the HTML's indentation.
        let no_space = entry(
            "<div class=\"csl-entry\">\n    <div class=\"csl-left-margin\">2. </div><div class=\"csl-right-inline\">Rivera M. Overview. https://example.org/stats</div>\n  </div>",
            "",
        );
        assert!(entry_plain_text(&no_space).ends_with("stats"));

        // No display divs: line breaks around the entry go, `trailing` is the only trailing space.
        assert_eq!(
            entry_plain_text(&entry(
                "  <div class=\"csl-entry\">Smith J. Title. 2020; 1: 5. </div>\n",
                " "
            )),
            "Smith J. Title. 2020; 1: 5. "
        );
        assert_eq!(
            entry_plain_text(&entry(
                "  <div class=\"csl-entry\">Smith J. Title.</div>\n",
                ""
            )),
            "Smith J. Title."
        );

        // A margin div still gets its space before the text, and nothing is added at the end.
        assert_eq!(
            entry_plain_text(&entry(
                "<div class=\"csl-entry\"><div class=\"csl-left-margin\">1.</div><div class=\"csl-right-inline\">Smith</div></div>",
                ""
            )),
            "1. Smith"
        );
        assert_eq!(
            entry_plain_text(&entry("<div class=\"csl-entry\"> </div>", "")),
            ""
        );
    }

    #[test]
    fn reference_list_text_and_rtf_keep_each_entrys_trailing_space_like_citeproc_js() {
        // The `right-inline-a-groupsuffix` style of the citeproc-rs fork: every entry ends with a
        // space. citeproc-js writes `"1.  Title \n"` as text and `"1. \\tab Title\r\n "` as RTF.
        let style = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>trailing-space</title><id>http://example.org/trailing-space</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation><layout><text variable="citation-number"/></layout></citation>
  <bibliography>
    <layout>
<text variable="citation-number" display="left-margin" suffix=". "/><group display="right-inline" suffix=" "><text variable="title"/></group>
    </layout>
  </bibliography>
</style>"#;
        let runtime = CiteRuntime::new();
        let items = vec![sample_zotero_article(), sample_zotero_book()];
        let format = |fmt: &str| {
            runtime
                .format_items_citeproc_rs_for(style, &items, "bibliography", fmt, false)
                .unwrap_or_else(|e| panic!("{fmt}: {e}"))
        };

        let text = format("text");
        assert!(text.starts_with("1."), "{text:?}");
        assert!(
            text.contains("liver transplantation \n2."),
            "the first entry keeps its space: {text:?}"
        );
        assert!(
            text.ends_with("Principles of Surgery "),
            "the last entry keeps its space: {text:?}"
        );

        let rtf = format("rtf");
        assert!(
            rtf.contains("liver transplantation\r\n \\par\n2. \\tab "),
            "{rtf:?}"
        );
        assert!(
            rtf.trim_end_matches('}')
                .ends_with("Principles of Surgery\r\n "),
            "{rtf:?}"
        );

        // A citation is still trimmed whole.
        let citation = runtime
            .format_items_citeproc_rs_for(style, &items, "citation", "text", false)
            .unwrap();
        assert_eq!(citation, citation.trim());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn citeproc_js_absent_behaves_gracefully_with_clear_message() {
        assert_eq!(CiteRuntimeEngine::default(), CiteRuntimeEngine::CiteprocRs);

        let runtime = CiteRuntime::new();
        runtime.set_citeproc_path(None);
        assert!(!runtime.citeproc_available());
        assert_eq!(runtime.document_engine(), CiteRuntimeEngine::CiteprocRs);

        // Built-in citeproc-rs formatting works without citeproc_commonjs.js.
        let items = vec![sample_zotero_article()];
        let rs_out = runtime
            .format_items(
                CiteRuntimeEngine::CiteprocRs,
                "apa",
                &items,
                CiteOutputFormat::Text,
            )
            .expect("citeproc-rs should format without citeproc_commonjs.js");
        assert_eq!(rs_out.engine_used, CiteRuntimeEngine::CiteprocRs);
        assert!(rs_out.citation.contains("Smith"));

        // Requesting citeproc-js preview gives actionable install instructions.
        let preview = runtime.preview_all_engines("apa", &items);
        let err = preview
            .citeproc_js
            .error
            .as_deref()
            .expect("citeproc-js preview should report missing optional bundle");
        assert!(
            err.contains("citeproc-rs")
                && err.contains("citeproc_commonjs.js")
                && err.contains("ZN_CITEPROC_JS"),
            "unexpected hint: {err}"
        );
        assert!(preview.citeproc_rs.error.is_none());
        assert!(preview.hayagriva.error.is_none());

        // Bytecode compilation also reports the actionable hint.
        let bc_err = runtime
            .compile_citeproc_bytecode()
            .expect_err("compile_citeproc_bytecode should fail cleanly when absent");
        assert!(
            bc_err.to_string().contains("ZN_CITEPROC_JS")
                && bc_err.to_string().contains("citeproc_commonjs.js"),
            "unexpected bytecode error: {bc_err}"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn citeproc_js_hot_reload_toggles_availability_without_restart() {
        let runtime = CiteRuntime::new();
        runtime.set_citeproc_path(None);
        assert!(!runtime.citeproc_available());

        let fake_path = std::env::temp_dir().join(format!(
            "zn_citeproc_hot_reload_{}.js",
            std::process::id()
        ));
        runtime.set_citeproc_path(Some(fake_path.clone()));
        assert!(runtime.citeproc_available());

        runtime.set_citeproc_path(None);
        assert!(!runtime.citeproc_available());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn discover_citeproc_js_finds_user_data_dir_and_env_override() {
        let base = std::env::temp_dir().join(format!(
            "zn_citeproc_discover_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data");
        let exe_dir = base.join("bin");
        let env_dir = base.join("env");
        fs::create_dir_all(data_dir.join("vendor")).unwrap();
        fs::create_dir_all(exe_dir.join("vendor")).unwrap();
        fs::create_dir_all(&env_dir).unwrap();

        let data_js = data_dir.join("vendor/citeproc_commonjs.js");
        let exe_js = exe_dir.join("vendor/citeproc_commonjs.js");
        let env_js = env_dir.join("citeproc_commonjs.js");

        // Nothing present -> None.
        assert_eq!(
            styles::discover_citeproc_js_with(None, &[data_dir.clone()], Some(&exe_dir), None, None),
            None
        );

        // Exe vendor found when present.
        fs::write(&exe_js, "// exe").unwrap();
        assert_eq!(
            styles::discover_citeproc_js_with(None, &[data_dir.clone()], Some(&exe_dir), None, None),
            Some(exe_js.clone())
        );

        // User <data_dir>/vendor/citeproc_commonjs.js takes precedence over exe vendor.
        fs::write(&data_js, "// data").unwrap();
        assert_eq!(
            styles::discover_citeproc_js_with(None, &[data_dir.clone()], Some(&exe_dir), None, None),
            Some(data_js.clone())
        );

        // ZN_CITEPROC_JS takes precedence over everything.
        fs::write(&env_js, "// env").unwrap();
        assert_eq!(
            styles::discover_citeproc_js_with(
                Some(env_js.to_str().unwrap()),
                &[data_dir.clone()],
                Some(&exe_dir),
                None,
                None,
            ),
            Some(env_js)
        );

        // ZN_CITEPROC_JS=off explicitly disables discovery.
        assert_eq!(
            styles::discover_citeproc_js_with(
                Some("off"),
                &[data_dir],
                Some(&exe_dir),
                None,
                None,
            ),
            None
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn dispatch_document_api_json_handles_full_session_lifecycle() {
        let rt = CiteRuntime::new();
        let (st, style_raw) =
            rt.dispatch_document_api_json("style", r#"{"style":"vancouver"}"#);
        assert_eq!(st, 200, "{style_raw}");
        let style_v: Value = serde_json::from_str(&style_raw).unwrap();
        assert_eq!(style_v["class"], "in-text");
        assert_eq!(style_v["numbered"], true);
        assert_eq!(style_v["hasBibliography"], true);

        let open_body = json!({
            "docId": "demo-doc",
            "style": "vancouver",
            "format": "html",
            "items": [sample_zotero_article(), sample_zotero_book()],
            "clusters": [
                { "id": "c1", "items": [{ "id": "ART00001" }] }
            ],
            "wantBibliography": true
        });
        let (st, open_raw) = rt.dispatch_document_api_json("", &open_body.to_string());
        assert_eq!(st, 200, "{open_raw}");
        let open_v: Value = serde_json::from_str(&open_raw).unwrap();
        assert_eq!(open_v["engine"], "citeproc-rs");
        assert_eq!(open_v["session"], true);
        assert_eq!(open_v["citations"].as_array().unwrap().len(), 1);
        assert!(open_v["citations"][0].as_str().unwrap().contains('1'));
        assert!(open_v["bibliographyDetail"]["entries"].as_array().unwrap().len() == 1);

        let upd_body = json!({
            "docId": "demo-doc",
            "style": "vancouver",
            "format": "html",
            "cluster": { "id": "c2", "items": [{ "id": "BOOK0001" }] },
            "pre": [["c1", 0]],
            "post": [],
            "items": [sample_zotero_book()],
            "wantBibliography": true
        });
        let (st, upd_raw) = rt.dispatch_document_api_json("update", &upd_body.to_string());
        assert_eq!(st, 200, "{upd_raw}");
        let upd_v: Value = serde_json::from_str(&upd_raw).unwrap();
        assert_eq!(upd_v["engine"], "citeproc-rs");
        assert_eq!(upd_v["citationCount"], 2);
        assert!(upd_v["bibliographyDetail"]["entries"].as_array().unwrap().len() == 2);

        let (st, close_raw) = rt.dispatch_document_api_json(
            "close",
            r#"{"docId":"demo-doc","style":"vancouver","format":"html"}"#,
        );
        assert_eq!(st, 200, "{close_raw}");
        assert_eq!(serde_json::from_str::<Value>(&close_raw).unwrap()["closed"], true);

        let (st, missing_raw) = rt.dispatch_document_api_json(
            "bibliography",
            r#"{"docId":"demo-doc","style":"vancouver","format":"html"}"#,
        );
        assert_eq!(st, 409, "{missing_raw}");
        assert_eq!(
            serde_json::from_str::<Value>(&missing_raw).unwrap()["code"],
            "session-missing"
        );
    }
}
