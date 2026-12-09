//! Pure-Rust index of Zotero JavaScript translators (`core/vendor/zotero/translators/*.js`).
//!
//! Extracts the leading JSON metadata block from every `.js` translator without
//! executing any JavaScript, compiles target URL matchers, and supports priority-ordered
//! URL lookup and import/export discovery.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use crate::translator_js::{
    run_export_translator_source, run_import_translator_source, run_search_translator_source,
    run_web_translator_with_options, try_native_import_by_uuid,
};
use crate::translator_js::{
    JsExportResult, JsTranslatorResult, TranslatorRunOptions, extract_embedded_metadata_fallback,
};

/// Zotero translatorType bitmask: Import translator.
pub const TRANSLATOR_IMPORT: u32 = 1;
/// Zotero translatorType bitmask: Export translator.
pub const TRANSLATOR_EXPORT: u32 = 2;
/// Zotero translatorType bitmask: Web translator.
pub const TRANSLATOR_WEB: u32 = 4;
/// Zotero translatorType bitmask: Search translator.
pub const TRANSLATOR_SEARCH: u32 = 8;

/// Metadata extracted from the leading JSON object of a Zotero translator `.js` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatorMeta {
    #[serde(rename = "translatorID")]
    pub translator_id: String,
    pub label: String,
    #[serde(default)]
    pub creator: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(rename = "minVersion", default)]
    pub min_version: Option<String>,
    #[serde(rename = "maxVersion", default)]
    pub max_version: Option<String>,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(rename = "inRepository", default)]
    pub in_repository: bool,
    #[serde(rename = "translatorType", default)]
    pub translator_type: u32,
    #[serde(rename = "browserSupport", default)]
    pub browser_support: Option<String>,
    #[serde(rename = "lastUpdated", default)]
    pub last_updated: Option<String>,
    #[serde(rename = "configOptions", default)]
    pub config_options: Option<Value>,
    #[serde(rename = "displayOptions", default)]
    pub display_options: Option<Value>,
    /// Filesystem path to the `.js` translator source file.
    #[serde(skip)]
    pub path: PathBuf,
}

fn default_priority() -> i32 {
    100
}

impl TranslatorMeta {
    pub fn is_import(&self) -> bool {
        (self.translator_type & TRANSLATOR_IMPORT) != 0
    }

    pub fn is_export(&self) -> bool {
        (self.translator_type & TRANSLATOR_EXPORT) != 0
    }

    pub fn is_web(&self) -> bool {
        (self.translator_type & TRANSLATOR_WEB) != 0
    }

    pub fn is_search(&self) -> bool {
        (self.translator_type & TRANSLATOR_SEARCH) != 0
    }

    pub fn is_import_export(&self) -> bool {
        (self.translator_type & (TRANSLATOR_IMPORT | TRANSLATOR_EXPORT)) != 0
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum CompiledTarget {
    Regex(Regex),
    /// Fallback for JS-only regex features (e.g. lookaheads or backreferences):
    /// lowercase literal host/path tokens extracted from the pattern.
    FallbackTokens(Vec<String>),
}

impl CompiledTarget {
    #[cfg(not(target_arch = "wasm32"))]
    fn compile(pattern: &str) -> Option<Self> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Zotero translator targets are case-insensitive JS RegExps (`new RegExp(target, "i")`).
        let case_insensitive = format!("(?i){trimmed}");
        if let Ok(re) = Regex::new(&case_insensitive) {
            return Some(Self::Regex(re));
        }
        // Retry with unescaped forward slashes normalized (common in JS regex strings).
        let normalized = trimmed.replace("\\/", "/");
        if let Ok(re) = Regex::new(&format!("(?i){normalized}")) {
            return Some(Self::Regex(re));
        }
        let tokens = extract_literal_tokens(trimmed);
        if tokens.is_empty() {
            None
        } else {
            Some(Self::FallbackTokens(tokens))
        }
    }

    fn is_match(&self, url: &str) -> bool {
        match self {
            Self::Regex(re) => re.is_match(url),
            Self::FallbackTokens(tokens) => {
                let lower = url.to_ascii_lowercase();
                tokens.iter().any(|tok| lower.contains(tok))
            }
        }
    }
}

/// Extract meaningful literal domain/path substrings from a JS regex that Rust's
/// linear-time `regex` crate declined (for example, negative lookahead `(?!...)`).
#[cfg(not(target_arch = "wasm32"))]
fn extract_literal_tokens(pattern: &str) -> Vec<String> {
    let cleaned = pattern
        .replace("\\.", ".")
        .replace("\\/", "/")
        .replace("\\-", "-");
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in cleaned.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            cur.push(ch.to_ascii_lowercase());
        } else {
            if cur.contains('.') && cur.len() >= 4 && !cur.starts_with('.') && !cur.ends_with('.') {
                tokens.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.contains('.') && cur.len() >= 4 && !cur.starts_with('.') && !cur.ends_with('.') {
        tokens.push(cur);
    }
    tokens.sort();
    tokens.dedup();
    tokens
}

struct CatalogData {
    source_dir: Option<PathBuf>,
    translators: Vec<TranslatorMeta>,
    by_id: HashMap<String, usize>,
    web_matchers: Vec<(usize, CompiledTarget)>,
}

impl CatalogData {
    fn empty() -> Self {
        Self {
            source_dir: None,
            translators: Vec::new(),
            by_id: HashMap::new(),
            web_matchers: Vec::new(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn discover_sync() -> Self {
        for candidate in candidate_translator_dirs() {
            if candidate.is_dir() {
                let data = Self::from_dir(&candidate);
                if !data.translators.is_empty() {
                    return data;
                }
            }
        }
        Self::empty()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn from_dir(dir: &Path) -> Self {
        let Ok(entries) = fs::read_dir(dir) else {
            return Self::empty();
        };

        let mut translators = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_js = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("js"));
            if !is_js {
                continue;
            }
            match parse_translator_file(&path) {
                Ok(meta) => translators.push(meta),
                Err(err) => {
                    log::debug!("skipping translator {}: {err}", path.display());
                }
            }
        }

        // Canonical deterministic ordering: priority ascending, then label ascending.
        translators.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
                .then_with(|| a.translator_id.cmp(&b.translator_id))
        });

        let mut by_id = HashMap::with_capacity(translators.len());
        let mut web_matchers = Vec::new();
        for (idx, meta) in translators.iter().enumerate() {
            by_id.insert(meta.translator_id.clone(), idx);
            if meta.is_web() {
                if let Some(target) = meta.target.as_deref() {
                    if let Some(compiled) = CompiledTarget::compile(target) {
                        web_matchers.push((idx, compiled));
                    }
                }
            }
        }

        Self {
            source_dir: Some(dir.to_path_buf()),
            translators,
            by_id,
            web_matchers,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct LazyCatalogState {
    data: OnceLock<CatalogData>,
    done: (Mutex<bool>, Condvar),
}

#[cfg(not(target_arch = "wasm32"))]
impl LazyCatalogState {
    fn ready(data: CatalogData) -> Arc<Self> {
        let cell = OnceLock::new();
        let _ = cell.set(data);
        Arc::new(Self {
            data: cell,
            done: (Mutex::new(true), Condvar::new()),
        })
    }

    fn pending() -> Arc<Self> {
        Arc::new(Self {
            data: OnceLock::new(),
            done: (Mutex::new(false), Condvar::new()),
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct NotifyDone<'a>(&'a (Mutex<bool>, Condvar));

#[cfg(not(target_arch = "wasm32"))]
impl Drop for NotifyDone<'_> {
    fn drop(&mut self) {
        let (lock, cvar) = self.0;
        let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
        *finished = true;
        cvar.notify_all();
    }
}

/// Catalog of indexed Zotero translators with O(1) ID lookup and priority-sorted URL matching.
///
/// Supports both synchronous discovery ([`TranslatorCatalog::discover`]) and instant
/// background discovery ([`TranslatorCatalog::discover_background`] / [`TranslatorCatalog::lazy`]).
pub struct TranslatorCatalog {
    #[cfg(not(target_arch = "wasm32"))]
    inner: Arc<LazyCatalogState>,
    #[cfg(target_arch = "wasm32")]
    data: CatalogData,
}

#[cfg(not(target_arch = "wasm32"))]
impl Clone for TranslatorCatalog {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Default for TranslatorCatalog {
    fn default() -> Self {
        Self::empty()
    }
}

impl std::fmt::Debug for TranslatorCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(data) = self.inner.data.get() {
                f.debug_struct("TranslatorCatalog")
                    .field("ready", &true)
                    .field("source_dir", &data.source_dir)
                    .field("count", &data.translators.len())
                    .field("web_matchers", &data.web_matchers.len())
                    .finish()
            } else {
                f.debug_struct("TranslatorCatalog")
                    .field("ready", &false)
                    .field("count", &0usize)
                    .finish()
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            f.debug_struct("TranslatorCatalog")
                .field("ready", &true)
                .field("source_dir", &self.data.source_dir)
                .field("count", &self.data.translators.len())
                .field("web_matchers", &self.data.web_matchers.len())
                .finish()
        }
    }
}

impl TranslatorCatalog {
    /// Creates an empty catalog.
    pub fn empty() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                inner: LazyCatalogState::ready(CatalogData::empty()),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self {
                data: CatalogData::empty(),
            }
        }
    }

    /// Discovers and indexes Zotero translators synchronously from:
    /// 1. `ZN_TRANSLATORS_DIR` environment variable
    /// 2. Executable-adjacent `vendor/translators`
    /// 3. Repository paths: the compile-time source tree (development builds only) and, with
    ///    `ZN_TRANSLATORS_SEARCH_CWD=1`, `core/vendor/zotero/translators` under the working
    ///    directory and its parents
    pub fn discover() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                inner: LazyCatalogState::ready(CatalogData::discover_sync()),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::empty()
        }
    }

    /// Returns immediately (< 0.1 ms) and discovers all Zotero translators in a background thread.
    ///
    /// - [`Self::count`] and [`Self::is_empty`] are non-blocking and report `0` / `true` until
    ///   background indexing completes, after which they return the full indexed count.
    /// - Query/execution methods ([`Self::match_url`], [`Self::find_by_id`],
    ///   [`Self::run_web_translator`], [`Self::detect_and_translate_page`], etc.) wait for the
    ///   background scan only if called before it completes.
    pub fn discover_background() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let state = LazyCatalogState::pending();
            let bg = Arc::clone(&state);
            let spawn_res = std::thread::Builder::new()
                .name("zn-translators-discover".into())
                .spawn(move || {
                    let _notify = NotifyDone(&bg.done);
                    let discovered = CatalogData::discover_sync();
                    let _ = bg.data.set(discovered);
                });
            if spawn_res.is_err() {
                let _notify = NotifyDone(&state.done);
                let _ = state.data.set(CatalogData::discover_sync());
            }
            Self { inner: state }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::empty()
        }
    }

    /// Alias for [`Self::discover_background`]: returns immediately and indexes translators off-thread.
    pub fn lazy() -> Self {
        Self::discover_background()
    }

    /// Alias for [`Self::discover_background`]: returns immediately and indexes translators off-thread.
    pub fn discover_lazy() -> Self {
        Self::discover_background()
    }

    /// Indexes all `*.js` translator files in `dir` by parsing their leading JSON headers.
    pub fn from_dir(dir: impl AsRef<Path>) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                inner: LazyCatalogState::ready(CatalogData::from_dir(dir.as_ref())),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = dir.as_ref();
            Self::empty()
        }
    }

    fn wait_ready(&self) -> &CatalogData {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(data) = self.inner.data.get() {
                return data;
            }
            let (lock, cvar) = &self.inner.done;
            let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*finished {
                finished = cvar.wait(finished).unwrap_or_else(|e| e.into_inner());
            }
            self.inner.data.get_or_init(CatalogData::empty)
        }
        #[cfg(target_arch = "wasm32")]
        {
            &self.data
        }
    }

    /// Returns `true` if indexing has completed (always `true` for synchronous constructors).
    pub fn is_ready(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner.data.get().is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            true
        }
    }

    /// Directory from which translators were loaded, if any.
    pub fn source_dir(&self) -> Option<&Path> {
        self.wait_ready().source_dir.as_deref()
    }

    /// Number of indexed translators (non-blocking: returns `0` until background discovery finishes).
    pub fn count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner
                .data
                .get()
                .map_or(0, |d| d.translators.len())
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.data.translators.len()
        }
    }

    /// Returns `true` if no translators are indexed yet (non-blocking).
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Slice of all indexed translators (sorted by priority then label).
    pub fn all(&self) -> &[TranslatorMeta] {
        &self.wait_ready().translators
    }

    /// Matches a URL against all web translator `target` regex/substring patterns,
    /// returning matches sorted by ascending priority (highest precedence first).
    pub fn match_url(&self, url: &str) -> Vec<&TranslatorMeta> {
        if url.trim().is_empty() {
            return Vec::new();
        }
        let data = self.wait_ready();
        // `data.translators` is already sorted by (priority ASC, label ASC),
        // and `data.web_matchers` preserves that index order.
        let mut matched: Vec<&TranslatorMeta> = data
            .web_matchers
            .iter()
            .filter_map(|(idx, matcher)| {
                if matcher.is_match(url) {
                    Some(&data.translators[*idx])
                } else {
                    None
                }
            })
            .collect();
        matched.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
        });
        matched
    }

    /// Looks up a translator by its `translatorID` (UUID).
    pub fn find_by_id(&self, id: &str) -> Option<&TranslatorMeta> {
        let data = self.wait_ready();
        data.by_id
            .get(id)
            .and_then(|&idx| data.translators.get(idx))
    }

    /// Lists all import and/or export translators, sorted by priority then label.
    pub fn list_import_export(&self) -> Vec<&TranslatorMeta> {
        self.wait_ready()
            .translators
            .iter()
            .filter(|t| t.is_import_export())
            .collect()
    }

    /// Lists all web translators, sorted by priority then label.
    pub fn list_web(&self) -> Vec<&TranslatorMeta> {
        self.wait_ready()
            .translators
            .iter()
            .filter(|t| t.is_web())
            .collect()
    }

    /// Lists all import translators, sorted by priority then label.
    pub fn list_import(&self) -> Vec<&TranslatorMeta> {
        self.wait_ready()
            .translators
            .iter()
            .filter(|t| t.is_import())
            .collect()
    }

    /// Lists all export translators, sorted by priority then label.
    pub fn list_export(&self) -> Vec<&TranslatorMeta> {
        self.wait_ready()
            .translators
            .iter()
            .filter(|t| t.is_export())
            .collect()
    }

    /// Lists all search translators, sorted by priority then label.
    pub fn list_search(&self) -> Vec<&TranslatorMeta> {
        self.wait_ready()
            .translators
            .iter()
            .filter(|t| t.is_search())
            .collect()
    }

    /// Reads the full JavaScript source of a translator by ID.
    pub fn read_source(&self, id: &str) -> Result<String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let meta = self
                .find_by_id(id)
                .with_context(|| format!("translator not found: {id}"))?;
            fs::read_to_string(&meta.path)
                .with_context(|| format!("failed to read translator {}", meta.path.display()))
        }
        #[cfg(target_arch = "wasm32")]
        {
            anyhow::bail!("filesystem translator reading is unavailable on wasm32: {id}")
        }
    }

    /// Executes a specific Zotero web translator (by UUID) in QuickJS-NG against `(url, html)`,
    /// automatically wiring this catalog for `Zotero.loadTranslator` chaining.
    pub fn run_web_translator(
        &self,
        translator_id: &str,
        url: &str,
        html: &str,
        allow_network: bool,
    ) -> Result<JsTranslatorResult> {
        let mut opts = TranslatorRunOptions::default();
        opts.allow_network = allow_network;
        self.run_web_translator_with_options(translator_id, url, html, opts)
    }

    /// Executes a specific Zotero web translator (by UUID) with custom [`TranslatorRunOptions`].
    pub fn run_web_translator_with_options(
        &self,
        translator_id: &str,
        url: &str,
        html: &str,
        #[allow(unused_mut)] mut opts: TranslatorRunOptions,
    ) -> Result<JsTranslatorResult> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let meta = self
                .find_by_id(translator_id)
                .with_context(|| format!("translator not found: {translator_id}"))?;
            let source = fs::read_to_string(&meta.path)
                .with_context(|| format!("failed to read translator {}", meta.path.display()))?;
            if opts.catalog.is_none() {
                opts.catalog = Some(self.clone());
            }
            opts.source_path = Some(meta.path.clone());
            run_web_translator_with_options(
                &source,
                &meta.translator_id,
                &meta.label,
                url,
                html,
                opts,
            )
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (url, html, opts);
            anyhow::bail!("QuickJS web translator execution is unavailable on wasm32: {translator_id}")
        }
    }

    /// Matches candidate web translators by `target` regex in priority order, runs `detectWeb` +
    /// `doWeb` in QuickJS-NG, and falls back to `extract_embedded_metadata_fallback` if no
    /// site-specific translator yields items.
    pub fn detect_and_translate_page(
        &self,
        url: &str,
        html: &str,
        allow_network: bool,
    ) -> Result<JsTranslatorResult> {
        let mut opts = TranslatorRunOptions::default();
        opts.allow_network = allow_network;
        self.detect_and_translate_page_with_options(url, html, opts)
    }

    /// Matches candidate web translators by `target` regex in priority order with custom
    /// [`TranslatorRunOptions`] (including multi-item `{choices}` support and shared HTTP cache).
    pub fn detect_and_translate_page_with_options(
        &self,
        url: &str,
        html: &str,
        #[allow(unused_mut)] mut opts: TranslatorRunOptions,
    ) -> Result<JsTranslatorResult> {
        #[cfg(not(target_arch = "wasm32"))]
        let mut combined_logs = Vec::new();
        #[cfg(target_arch = "wasm32")]
        let combined_logs = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        let mut last_detected_type: Option<String> = None;
        #[cfg(target_arch = "wasm32")]
        let last_detected_type: Option<String> = None;

        #[cfg(not(target_arch = "wasm32"))]
        {
            if opts.catalog.is_none() {
                opts.catalog = Some(self.clone());
            }
            let candidates = self.match_url(url);
            for meta in candidates {
                let source = match fs::read_to_string(&meta.path) {
                    Ok(s) => s,
                    Err(err) => {
                        combined_logs.push(format!("failed reading {}: {err}", meta.label));
                        continue;
                    }
                };
                let mut run_opts = opts.clone();
                run_opts.source_path = Some(meta.path.clone());
                match run_web_translator_with_options(
                    &source,
                    &meta.translator_id,
                    &meta.label,
                    url,
                    html,
                    run_opts,
                ) {
                    Ok(mut res) => {
                        if !res.items.is_empty() || !res.choices.is_empty() {
                            return Ok(res);
                        }
                        if res.detected_type.is_some() && last_detected_type.is_none() {
                            last_detected_type = res.detected_type.take();
                        }
                        combined_logs.extend(res.logs);
                    }
                    Err(err) => {
                        combined_logs.push(format!("{} failed: {err}", meta.label));
                    }
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = opts;
        }

        if let Some(item) = extract_embedded_metadata_fallback(url, html) {
            let detected = item
                .get("itemType")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(last_detected_type);
            return Ok(JsTranslatorResult {
                translator_id: "951c027d-74ac-47d4-a107-9c3069ab7b48".to_owned(),
                translator_label: "Embedded Metadata".to_owned(),
                detected_type: detected,
                items: vec![item],
                choices: Vec::new(),
                logs: combined_logs,
            });
        }

        Ok(JsTranslatorResult {
            translator_id: String::new(),
            translator_label: String::new(),
            detected_type: last_detected_type,
            items: Vec::new(),
            choices: Vec::new(),
            logs: combined_logs,
        })
    }

    /// Imports bibliographic text using native `zn-io` first (when matching a supported format),
    /// falling back to Zotero JS import translators (`detectImport` + `doImport`) in priority order.
    pub fn import_text(
        &self,
        text: &str,
        translator_id: Option<&str>,
    ) -> Result<JsTranslatorResult> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            // 1. Native `zn-io` fast path (zero JS overhead for RIS/BibTeX/CSL-JSON/EndNote/PubMed/RDF/MODS).
            let uuid_key = translator_id.unwrap_or("");
            if let Some(items) = try_native_import_by_uuid(uuid_key, text) {
                if !items.is_empty() {
                    let label = translator_id
                        .and_then(|id| self.find_by_id(id).map(|m| m.label.clone()))
                        .unwrap_or_else(|| "Native zn-io".to_owned());
                    return Ok(JsTranslatorResult {
                        translator_id: uuid_key.to_owned(),
                        translator_label: label,
                        detected_type: Some("import".to_owned()),
                        items,
                        choices: Vec::new(),
                        logs: Vec::new(),
                    });
                }
            }

            let mut opts = TranslatorRunOptions::default();
            opts.catalog = Some(self.clone());

            // 2. Explicit JS import translator by UUID.
            if let Some(id) = translator_id {
                let meta = self
                    .find_by_id(id)
                    .with_context(|| format!("import translator not found: {id}"))?;
                let source = fs::read_to_string(&meta.path)
                    .with_context(|| format!("failed to read translator {}", meta.path.display()))?;
                return run_import_translator_source(
                    &source,
                    &meta.translator_id,
                    &meta.label,
                    text,
                    opts,
                );
            }

            // 3. Auto-detect across indexed JS import translators in priority order.
            let mut logs = Vec::new();
            for meta in self.list_import() {
                let Ok(source) = fs::read_to_string(&meta.path) else {
                    continue;
                };
                match run_import_translator_source(
                    &source,
                    &meta.translator_id,
                    &meta.label,
                    text,
                    opts.clone(),
                ) {
                    Ok(res) if !res.items.is_empty() => return Ok(res),
                    Ok(res) => logs.extend(res.logs),
                    Err(err) => logs.push(format!("{} failed: {err}", meta.label)),
                }
            }

            Ok(JsTranslatorResult {
                translator_id: String::new(),
                translator_label: String::new(),
                detected_type: None,
                items: Vec::new(),
                choices: Vec::new(),
                logs,
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (text, translator_id);
            anyhow::bail!("QuickJS import translator execution is unavailable on wasm32")
        }
    }

    /// Exports Zotero items using a specific Zotero JS export translator (by UUID).
    pub fn export_with_translator(
        &self,
        translator_id: &str,
        items: &[Value],
        display_options: serde_json::Map<String, Value>,
    ) -> Result<JsExportResult> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let meta = self
                .find_by_id(translator_id)
                .with_context(|| format!("export translator not found: {translator_id}"))?;
            let source = fs::read_to_string(&meta.path)
                .with_context(|| format!("failed to read translator {}", meta.path.display()))?;
            let mut opts = TranslatorRunOptions::default();
            opts.display_options = display_options;
            opts.catalog = Some(self.clone());
            run_export_translator_source(&source, &meta.translator_id, &meta.label, items, opts)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (items, display_options);
            anyhow::bail!("QuickJS export translator execution is unavailable on wasm32: {translator_id}")
        }
    }

    /// Runs a Zotero JS search translator (`detectSearch` + `doSearch`) against a search query item.
    pub fn run_search_translator(
        &self,
        search_item: &Value,
        translator_id: Option<&str>,
        allow_network: bool,
    ) -> Result<JsTranslatorResult> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut opts = TranslatorRunOptions::default();
            opts.allow_network = allow_network;
            opts.catalog = Some(self.clone());

            if let Some(id) = translator_id {
                let meta = self
                    .find_by_id(id)
                    .with_context(|| format!("search translator not found: {id}"))?;
                let source = fs::read_to_string(&meta.path)
                    .with_context(|| format!("failed to read translator {}", meta.path.display()))?;
                return run_search_translator_source(
                    &source,
                    &meta.translator_id,
                    &meta.label,
                    search_item,
                    opts,
                );
            }

            let mut logs = Vec::new();
            for meta in self.list_search() {
                let Ok(source) = fs::read_to_string(&meta.path) else {
                    continue;
                };
                match run_search_translator_source(
                    &source,
                    &meta.translator_id,
                    &meta.label,
                    search_item,
                    opts.clone(),
                ) {
                    Ok(res) if !res.items.is_empty() => return Ok(res),
                    Ok(res) => logs.extend(res.logs),
                    Err(err) => logs.push(format!("{} failed: {err}", meta.label)),
                }
            }

            Ok(JsTranslatorResult {
                translator_id: String::new(),
                translator_label: String::new(),
                detected_type: None,
                items: Vec::new(),
                choices: Vec::new(),
                logs,
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (search_item, translator_id, allow_network);
            anyhow::bail!("QuickJS search translator execution is unavailable on wasm32")
        }
    }
}

/// Parses the leading JSON metadata block of a Zotero translator `.js` file without executing JS.
#[cfg(not(target_arch = "wasm32"))]
pub fn parse_translator_file(path: &Path) -> Result<TranslatorMeta> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("failed to read translator {}", path.display()))?;
    // Zotero translator metadata headers are typically < 1 KiB at the top of the file;
    // read a 4 KiB prefix first to avoid loading the entire JS body during catalog indexing.
    let mut prefix_buf = [0u8; 4096];
    let n = file
        .read(&mut prefix_buf)
        .with_context(|| format!("failed to read translator {}", path.display()))?;
    let valid_prefix = match std::str::from_utf8(&prefix_buf[..n]) {
        Ok(s) => s,
        Err(err) => std::str::from_utf8(&prefix_buf[..err.valid_up_to()]).unwrap_or(""),
    };
    if let Some(json_slice) = extract_leading_json_object(valid_prefix) {
        let mut meta: TranslatorMeta = serde_json::from_str(json_slice)
            .with_context(|| format!("failed to parse metadata block in {}", path.display()))?;
        if meta.translator_id.is_empty() {
            anyhow::bail!("translator metadata missing translatorID");
        }
        meta.path = path.to_path_buf();
        return Ok(meta);
    }

    let mut full = Vec::with_capacity(n + 4096);
    full.extend_from_slice(&prefix_buf[..n]);
    file.read_to_end(&mut full)
        .with_context(|| format!("failed to read translator {}", path.display()))?;
    let raw = String::from_utf8(full)
        .with_context(|| format!("failed to read translator {}", path.display()))?;
    let mut meta = parse_translator_header(&raw)
        .with_context(|| format!("failed to parse metadata block in {}", path.display()))?;
    meta.path = path.to_path_buf();
    Ok(meta)
}

/// WebAssembly counterpart for [`parse_translator_file`].
#[cfg(target_arch = "wasm32")]
pub fn parse_translator_file(path: &Path) -> Result<TranslatorMeta> {
    anyhow::bail!(
        "filesystem translator parsing is unavailable on wasm32: {}",
        path.display()
    )
}

/// Extracts and deserializes the leading JSON object `{ ... }` from translator JS source text.
pub fn parse_translator_header(source: &str) -> Result<TranslatorMeta> {
    let json_slice = extract_leading_json_object(source)
        .ok_or_else(|| anyhow::anyhow!("missing leading JSON metadata object"))?;
    let meta: TranslatorMeta = serde_json::from_str(json_slice)
        .with_context(|| "invalid JSON in translator metadata header")?;
    if meta.translator_id.is_empty() {
        anyhow::bail!("translator metadata missing translatorID");
    }
    Ok(meta)
}

/// Scans the leading `{ ... }` JSON object at the top of a Zotero translator file.
/// Handles UTF-8 BOM, leading whitespace, nested objects, and escaped quotes inside strings.
pub fn extract_leading_json_object(source: &str) -> Option<&str> {
    let trimmed = source.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if !trimmed.starts_with('{') {
        return None;
    }

    let bytes = trimmed.as_bytes();
    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&trimmed[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

/// `ZN_TRANSLATORS_SEARCH_CWD=1` lets the catalog look for `core/vendor/zotero/translators`
/// under the working directory and its parents (development from a source checkout).
#[cfg(not(target_arch = "wasm32"))]
fn search_cwd_opted_in() -> bool {
    std::env::var("ZN_TRANSLATORS_SEARCH_CWD")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// Translator folders in order of preference: the user's configured folder
/// (`ZN_TRANSLATORS_DIR`), the refreshed copy in `<ZN_DATA_DIR>/translators`, then the app's own
/// bundled copy next to the executable. Source-tree
/// folders are only used in development builds or when opted in (see [`search_cwd_opted_in`]).
#[cfg(not(target_arch = "wasm32"))]
fn candidate_translator_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = std::env::var("ZN_TRANSLATORS_DIR") {
        if !env_dir.trim().is_empty() {
            dirs.push(PathBuf::from(env_dir));
        }
    }
    // `zinc-vendor update-translators` and Settings > Plugins write optional Zotero translators
    // to `<data folder>/translators`; they win over any bundled copy.
    if let Some(data) = zn_base::util::platform_dirs::data_dir_override() {
        dirs.push(data.join("translators"));
    } else {
        dirs.push(crate::translator_sync::default_user_translators_dir());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("vendor").join("translators"));
            dirs.push(exe_dir.join("vendor").join("zotero").join("translators"));
            // macOS `.app/Contents/MacOS/<exe>` -> `.app/Contents/Resources/vendor/translators`
            // Linux FHS & cargo-packager `.deb` / AppImage -> `../share/{zinc,zinc-gpui}/vendor` and `../lib/{zinc-gpui,zinc,Zinc}/vendor`
            if let Some(parent_dir) = exe_dir.parent() {
                for vendor_root in [
                    parent_dir.join("Resources").join("vendor"),
                    parent_dir.join("share").join("zinc").join("vendor"),
                    parent_dir.join("share").join("zinc-gpui").join("vendor"),
                    parent_dir.join("lib").join("zinc-gpui").join("vendor"),
                    parent_dir.join("lib").join("zinc").join("vendor"),
                    parent_dir.join("lib").join("Zinc").join("vendor"),
                ] {
                    dirs.push(vendor_root.join("translators"));
                    dirs.push(vendor_root.join("zotero").join("translators"));
                }
            }
            dirs.push(exe_dir.join("translators"));
        }
    }
    // Folders relative to the working directory are only searched on request: whoever controls
    // the folder the app is started from must not get to supply the translators it runs.
    if search_cwd_opted_in() {
        if let Ok(cwd) = std::env::current_dir() {
            for base in cwd.ancestors().take(4) {
                dirs.push(base.join("core").join("vendor").join("zotero").join("translators"));
            }
        }
    }
    // Compile-time workspace root fallback (`gpui-rs/crates/zn-wasm-runtime` -> repo root), for
    // development builds only: in a release binary that path belongs to the build machine and
    // could be created by anyone on the user's machine.
    #[cfg(debug_assertions)]
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    #[cfg(debug_assertions)]
    if let Some(repo_root) = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        dirs.push(
            repo_root
                .join("core")
                .join("vendor")
                .join("zotero")
                .join("translators"),
        );
    }
    dirs
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn discover_background_returns_immediately_and_serves_queries_once_ready() {
        let start = Instant::now();
        let catalog = TranslatorCatalog::discover_background();
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 200,
            "discover_background() should return immediately, took {}ms",
            elapsed.as_millis()
        );

        let repo_translators = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../core/vendor/zotero/translators");
        if repo_translators.is_dir() {
            // Blocking query waits for background indexing to finish and returns matches.
            let bibtex = catalog
                .find_by_id("9cb70025-a888-4a29-a210-93ec52da40d4")
                .expect("BibTeX translator should be found once ready");
            assert_eq!(bibtex.label, "BibTeX");
            assert!(catalog.is_ready());
            assert!(catalog.count() > 100);

            let matches = catalog.match_url("https://www.abc.net.au/news/2024-01-01/example");
            assert!(matches.iter().any(|t| t.label == "ABC News Australia"));
        }
    }

    #[test]
    fn working_directory_is_not_searched_by_default() {
        if search_cwd_opted_in() {
            return;
        }
        let compile_time_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(|r| r.join("core").join("vendor").join("zotero").join("translators"));
        let dirs = candidate_translator_dirs();
        let cwd = std::env::current_dir().unwrap();
        for base in cwd.ancestors().take(4) {
            let from_cwd = base.join("core").join("vendor").join("zotero").join("translators");
            if Some(&from_cwd) == compile_time_root.as_ref() {
                continue; // the development-build source tree, which may contain the cwd
            }
            assert!(
                !dirs.contains(&from_cwd),
                "working directory searched without opt-in: {}",
                from_cwd.display()
            );
        }
    }

    #[test]
    fn lazy_alias_matches_discover_background() {
        let catalog = TranslatorCatalog::lazy();
        let all = catalog.all();
        assert_eq!(all.len(), catalog.count());
        assert!(catalog.is_ready());
    }
}
