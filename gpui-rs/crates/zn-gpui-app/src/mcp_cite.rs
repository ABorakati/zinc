//! Bibliography and whole-document formatter for `zinc-gpui --mcp-stdio`, backed by `zn-cite-runtime`.
//!
//! The citation engine (citeproc-rs, citeproc-js or Hayagriva), the Quick Copy style and the
//! "Include URLs of paper articles" option follow Settings > Citations. `prefs.json` is read on
//! every call, so a Settings change applies without restarting `--mcp-stdio`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_cite_runtime::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
    ScanDocumentKind, ScanDocumentOptions, StyleDownloadError, UniversalCiteFormat,
    UniversalCiteItem, UniversalCiteOptions, UnmatchedMarker, encode_zn_cite_href,
    generate_bbt_citekey, normalize_latex_command, preview_document_bytes,
    refresh_clipboard_citations, scan_document_bytes,
};
use zn_mcp::mcp::tools::{
    BibliographyFormatter, BibliographyRequest, CiteClusterFormatted, CiteClusterRequest,
    DocumentBibliographyEntry, DocumentCitation, DocumentFormatted, DocumentRequest,
    RefreshRichFormatted, RefreshRichRequest, ScanDocumentRequest, ScanDocumentToolResult,
};
use zn_services::{atomic_write_bytes, default_live_cited_output_path, has_office_lock_file};
use zn_ui_state::PersistedPrefs;
use zn_ui_state::backend::runtime_engine;

const FALLBACK_STYLE: &str = "vancouver";

/// The Settings > Citations choices the MCP tools follow.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CitePrefs {
    /// Engine for `format_bibliography`.
    engine: CiteRuntimeEngine,
    /// Quick Copy style (`cite_style`), used when a request names no style.
    quick_copy_style: String,
    /// "Include URLs of paper articles in references" (`cite_paper_article_urls`).
    include_paper_urls: bool,
}

impl CitePrefs {
    /// `None` (no readable `prefs.json`): the app's default engine, no paper URLs and the
    /// fallback style.
    fn from_prefs(prefs: Option<&PersistedPrefs>) -> Self {
        let Some(prefs) = prefs else {
            return Self {
                engine: runtime_engine(PersistedPrefs::default().cite_engine),
                quick_copy_style: FALLBACK_STYLE.to_owned(),
                include_paper_urls: false,
            };
        };
        let style = prefs.cite_style.trim();
        Self {
            engine: runtime_engine(prefs.cite_engine),
            quick_copy_style: if style.is_empty() {
                FALLBACK_STYLE
            } else {
                style
            }
            .to_owned(),
            include_paper_urls: prefs.cite_paper_article_urls,
        }
    }

    /// Engine for `format_document`. Like the app's documents, "Quick preview" (Hayagriva) is
    /// for previews only and does not match Zotero's output, so documents use citeproc-rs then.
    fn document_engine(&self) -> CiteRuntimeEngine {
        match self.engine {
            CiteRuntimeEngine::Hayagriva => CiteRuntimeEngine::CiteprocRs,
            other => other,
        }
    }
}

fn engine_name(engine: CiteRuntimeEngine) -> &'static str {
    match engine {
        CiteRuntimeEngine::CiteprocJs => "citeproc-js",
        CiteRuntimeEngine::Hayagriva => "hayagriva",
        CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
    }
}

/// Implements `zn-mcp`'s [`BibliographyFormatter`] (`format_bibliography` and `format_document`)
/// using `zn-cite-runtime`.
///
/// Engine: the one chosen in Settings > Citations, read from `prefs.json` on every call.
/// `format_bibliography` makes RTF with citeproc-rs whatever the setting (the other engines make
/// text and HTML only). `format_document` uses citeproc-rs when the setting is Hayagriva.
///
/// Style resolution order:
/// 1. Explicit `req.style` if provided and non-empty.
/// 2. The user's saved Quick Copy style (`cite_style` in `prefs.json`), else `"vancouver"`.
/// 3. Bundled and user-installed styles resolve locally; missing styles are downloaded once from
///    the Zotero style repository into `user_styles_dir()`. A style whose download failed is not
///    requested again until the process restarts, so a typo costs one network request.
#[derive(Default)]
pub struct CiteBibliographyFormatter {
    runtime: OnceLock<CiteRuntime>,
    /// Normalised ids (see [`style_cache_key`]) of styles whose download failed.
    failed_downloads: Mutex<HashSet<String>>,
    /// Tests: use these instead of reading the user's `prefs.json`.
    fixed_prefs: Option<CitePrefs>,
}

impl CiteBibliographyFormatter {
    /// Formatter for production `--mcp-stdio`: follows the saved Settings > Citations choices
    /// and downloads missing styles from zotero.org on first use.
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn with_prefs(prefs: CitePrefs) -> Self {
        Self {
            fixed_prefs: Some(prefs),
            ..Self::default()
        }
    }

    fn prefs(&self) -> CitePrefs {
        self.fixed_prefs
            .clone()
            .unwrap_or_else(|| CitePrefs::from_prefs(load_saved_prefs().as_ref()))
    }

    /// Run `run(allow_download)`, remembering a failed style download so it is not tried again.
    fn with_style_download<T>(
        &self,
        style: &str,
        run: impl FnOnce(bool) -> anyhow::Result<T>,
    ) -> CoreResult<T> {
        let style_key = style_cache_key(style);
        let allow_download = !self
            .failed_downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&style_key);
        run(allow_download).map_err(|e| {
            if e.downcast_ref::<StyleDownloadError>().is_some() {
                self.failed_downloads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(style_key);
            }
            CoreError::InvalidInput(e.to_string())
        })
    }

    /// Make sure `style` is installed (downloading it once if it is missing). The formatting
    /// calls that do not download need this first. A call with no items resolves the style and
    /// stops there.
    fn ensure_style(&self, runtime: &CiteRuntime, style: &str) -> CoreResult<()> {
        self.with_style_download(style, |allow| {
            runtime
                .format_items_citeproc_rs_for(style, &[], "citation", "text", allow)
                .map(|_| ())
        })
    }
}

/// Key for `failed_downloads`: the style id as the style registry reads it (no `.csl`, lowercase).
fn style_cache_key(style: &str) -> String {
    let trimmed = style.trim();
    trimmed
        .strip_suffix(".csl")
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

fn explicit_style(style: Option<&str>) -> Option<String> {
    style
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl BibliographyFormatter for CiteBibliographyFormatter {
    fn format(&self, db: &dyn SqlBackend, req: &BibliographyRequest) -> CoreResult<String> {
        let items = load_items_for_citation(db, &req.keys)?;
        if items.is_empty() {
            return Err(CoreError::http(
                404,
                "none of the items exist (or they are notes / in the trash)",
            ));
        }

        let prefs = self.prefs();
        let style = explicit_style(req.style.as_deref()).unwrap_or(prefs.quick_copy_style.clone());

        let mode = req
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("bibliography");

        let runtime = self.runtime.get_or_init(CiteRuntime::new);
        runtime.set_include_paper_urls(prefs.include_paper_urls);

        let format = req.format.trim();
        if prefs.engine == CiteRuntimeEngine::CiteprocRs || format == "rtf" {
            return self.with_style_download(&style, |allow| {
                runtime.format_items_citeproc_rs_for(&style, &items, mode, &req.format, allow)
            });
        }

        // citeproc-js and Hayagriva: text and HTML only.
        let output = match format {
            "text" | "plain" => CiteOutputFormat::Text,
            "html" => CiteOutputFormat::Html,
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "unsupported output format '{other}'"
                )));
            }
        };
        if !matches!(mode, "bibliography" | "citation") {
            return Err(CoreError::InvalidInput(format!(
                "unsupported citation mode '{mode}'"
            )));
        }
        self.ensure_style(runtime, &style)?;
        let formatted = runtime
            .format_items(prefs.engine, &style, &items, output)
            .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
        let text = if mode == "citation" {
            formatted.citation
        } else {
            formatted.bibliography
        };
        let text = text.trim();
        if text.is_empty() && mode == "bibliography" {
            return Err(CoreError::InvalidInput(
                "This citation style has no reference list, only in-text citations. \
                 Ask for mode \"citation\" instead of \"bibliography\"."
                    .into(),
            ));
        }
        Ok(text.to_owned())
    }

    fn format_document(
        &self,
        db: &dyn SqlBackend,
        req: &DocumentRequest,
    ) -> CoreResult<DocumentFormatted> {
        let (output, format_name) = match req.format.trim() {
            "" | "text" | "plain" => (CiteOutputFormat::Text, "text"),
            "html" => (CiteOutputFormat::Html, "html"),
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "unsupported output format '{other}' for a document; use text or html"
                )));
            }
        };
        let resolved = resolve_document_items(db, req)?;

        let prefs = self.prefs();
        let style = explicit_style(req.style.as_deref()).unwrap_or(prefs.quick_copy_style.clone());
        let engine = prefs.document_engine();

        let clusters: Vec<CiteCluster> = req
            .clusters
            .iter()
            .map(|c| CiteCluster {
                id: c.id.clone(),
                items: c
                    .items
                    .iter()
                    .map(|i| CiteClusterItem {
                        id: resolved.by_key[i.key.trim()].clone(),
                        locator: i.locator.clone(),
                        label: i.label.clone(),
                        prefix: i.prefix.clone(),
                        suffix: i.suffix.clone(),
                        suppress_author: i.suppress_author,
                        author_only: i.author_only,
                    })
                    .collect(),
                note_index: c.note_index,
                unsorted: false,
            })
            .collect();
        let mut seen_uncited = HashSet::new();
        let uncited: Vec<String> = req
            .uncited
            .iter()
            .map(|k| resolved.by_key[k.trim()].clone())
            .filter(|k| seen_uncited.insert(k.clone()))
            .collect();

        let runtime = self.runtime.get_or_init(CiteRuntime::new);
        runtime.set_include_paper_urls(prefs.include_paper_urls);
        self.ensure_style(runtime, &style)?;
        let session = CiteSessionKey::new("", &style, None, output);
        let update = runtime
            .format_document_once(
                &session,
                engine,
                &resolved.items,
                &clusters,
                &uncited,
                req.bibliography,
            )
            .map_err(|e| CoreError::InvalidInput(format!("{e:#}")))?;

        let texts = match update.citations {
            Some(texts) => texts,
            None => {
                let mut changes = update.changes;
                changes.sort_by_key(|c| c.index);
                changes.into_iter().map(|c| c.text).collect()
            }
        };
        if texts.len() != req.clusters.len() {
            return Err(CoreError::InvalidInput(format!(
                "the citation engine returned {} citations for {} clusters",
                texts.len(),
                req.clusters.len()
            )));
        }
        let citations = req
            .clusters
            .iter()
            .zip(texts)
            .map(|(c, text)| DocumentCitation {
                id: c.id.clone(),
                text,
            })
            .collect();

        let (bibliography, bibliography_entries) = if req.bibliography {
            (
                update
                    .bibliography
                    .map(|b| b.trim().to_owned())
                    .filter(|b| !b.is_empty()),
                update
                    .bibliography_detail
                    .map(|d| {
                        d.entries
                            .into_iter()
                            .map(|e| DocumentBibliographyEntry {
                                keys: e.ids,
                                text: e.html,
                            })
                            .collect::<Vec<_>>()
                    })
                    .filter(|entries| !entries.is_empty()),
            )
        } else {
            (None, None)
        };

        Ok(DocumentFormatted {
            engine: engine_name(update.engine_used).to_owned(),
            style,
            format: format_name.to_owned(),
            citations,
            bibliography,
            bibliography_entries,
        })
    }

    fn cite_cluster(
        &self,
        db: &dyn SqlBackend,
        req: &CiteClusterRequest,
    ) -> CoreResult<CiteClusterFormatted> {
        if req.items.is_empty() {
            return Err(CoreError::InvalidInput("items must not be empty".into()));
        }
        let format = UniversalCiteFormat::from_id(&req.format).ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "unsupported cite_cluster format '{}'; use formatted, pandoc, latex, scannable, or bibliography",
                req.format
            ))
        })?;

        let prefs = self.prefs();
        let style = explicit_style(req.style.as_deref()).unwrap_or(prefs.quick_copy_style.clone());

        let mut library_cache: Option<Vec<Value>> = None;
        let mut items_json: Vec<Value> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut cluster_items: Vec<UniversalCiteItem> = Vec::with_capacity(req.items.len());
        let mut missing: Vec<String> = Vec::new();

        for input in &req.items {
            let query = input.key_or_citekey.trim();
            match resolve_cite_cluster_item(db, query, &mut library_cache)? {
                None => {
                    if !missing.iter().any(|m| m == query) {
                        missing.push(query.to_owned());
                    }
                }
                Some(mut item_val) => {
                    let item_key = item_val
                        .get("key")
                        .and_then(Value::as_str)
                        .unwrap_or(query)
                        .to_owned();
                    let citekey = ensure_item_citekey(&mut item_val);
                    let author = extract_short_author(&item_val);
                    let year = extract_year_str(&item_val);
                    if seen_keys.insert(item_key.clone()) {
                        items_json.push(item_val);
                    }
                    cluster_items.push(UniversalCiteItem {
                        id: item_key,
                        citekey,
                        author,
                        year,
                        locator: input.locator.clone(),
                        label: input.label.clone(),
                        prefix: input.prefix.clone(),
                        suffix: input.suffix.clone(),
                        suppress_author: input.suppress_author,
                        author_only: input.author_only,
                    });
                }
            }
        }
        if !missing.is_empty() {
            return Err(CoreError::http(
                404,
                format!(
                    "these keys or citekeys do not exist, are notes, or are in the trash: {}",
                    missing.join(", ")
                ),
            ));
        }

        let runtime = self.runtime.get_or_init(CiteRuntime::new);
        runtime.set_include_paper_urls(prefs.include_paper_urls);
        if matches!(
            format,
            UniversalCiteFormat::PlainText
                | UniversalCiteFormat::Formatted
                | UniversalCiteFormat::Bibliography
        ) {
            self.ensure_style(runtime, &style)?;
        }

        let opts = UniversalCiteOptions {
            format,
            style_id: style.clone(),
            locale: req
                .locale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            latex_command: req
                .latex_command
                .as_deref()
                .map(normalize_latex_command)
                .unwrap_or_else(|| "\\cite".to_owned()),
        };
        let rendered = runtime
            .format_universal_cluster(&items_json, &cluster_items, &opts)
            .map_err(|e| CoreError::InvalidInput(format!("{e:#}")))?;
        let zn_cite_href =
            (format == UniversalCiteFormat::Formatted).then(|| encode_zn_cite_href(&cluster_items));

        Ok(CiteClusterFormatted {
            format: format.id().to_owned(),
            style,
            plain: rendered.plain,
            html: rendered.html,
            zn_cite_href,
        })
    }

    fn scan_document(
        &self,
        db: &dyn SqlBackend,
        req: &ScanDocumentRequest,
    ) -> CoreResult<ScanDocumentToolResult> {
        let input_path = req
            .input_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let inline_content = req.content.as_deref().filter(|s| !s.trim().is_empty());
        if input_path.is_none() && inline_content.is_none() {
            return Err(CoreError::InvalidInput(
                "either input_path or content must be provided".into(),
            ));
        }
        if req.in_place && input_path.is_none() {
            return Err(CoreError::InvalidInput(
                "in_place requires input_path".into(),
            ));
        }

        let explicit_kind = parse_scan_kind(req.kind.as_deref())?;
        let prefs = self.prefs();
        let style = explicit_style(req.style.as_deref()).unwrap_or(prefs.quick_copy_style.clone());
        let locale = req
            .locale
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let dest_path = resolve_scan_output_path(
            input_path.as_deref(),
            req.output_path.as_deref(),
            req.in_place,
        );

        if !req.dry_run
            && let Some(ref dest) = dest_path
            && let Some(lock_path) = has_office_lock_file(dest)
        {
            return Err(CoreError::InvalidInput(format!(
                "document is currently open/locked by Word or LibreOffice ({}); \
                 close it or omit in_place to write a live cited copy",
                lock_path.display()
            )));
        }

        let bytes = if let Some(ref path) = input_path {
            std::fs::read(path)
                .map_err(|e| CoreError::Io(format!("failed to read {}: {e}", path.display())))?
        } else {
            if matches!(
                explicit_kind,
                Some(ScanDocumentKind::Docx | ScanDocumentKind::Odt)
            ) {
                return Err(CoreError::InvalidInput(
                    "docx and odt scanning requires input_path".into(),
                ));
            }
            inline_content.unwrap_or("").as_bytes().to_vec()
        };

        let library_items = load_all_citable_items(db)?;
        let options = ScanDocumentOptions {
            style_id: style.clone(),
            locale,
            kind: explicit_kind,
            include_bibliography: req.include_bibliography,
        };

        if req.dry_run {
            let preview =
                preview_document_bytes(input_path.as_deref(), &bytes, &library_items, &options)
                    .map_err(|e| CoreError::InvalidInput(format!("{e:#}")))?;
            return Ok(ScanDocumentToolResult {
                kind: scan_kind_name(preview.kind).to_owned(),
                dry_run: true,
                output_path: dest_path.map(|p| p.to_string_lossy().into_owned()),
                output_text: None,
                total_clusters: preview.total_clusters,
                matched_clusters: preview.matched_clusters,
                partial_clusters: preview.partial_clusters,
                unmatched_markers: preview
                    .unmatched_markers
                    .into_iter()
                    .map(format_unmatched_marker)
                    .collect(),
                bibliography_inserted: false,
            });
        }

        let runtime = self.runtime.get_or_init(CiteRuntime::new);
        runtime.set_include_paper_urls(prefs.include_paper_urls);
        self.ensure_style(runtime, &style)?;
        let (out_bytes, scanned) = scan_document_bytes(
            input_path.as_deref(),
            &bytes,
            &library_items,
            runtime,
            &options,
        )
        .map_err(|e| CoreError::InvalidInput(format!("{e:#}")))?;

        let written_path = if let Some(ref dest) = dest_path {
            atomic_write_bytes(dest, &out_bytes)
                .map_err(|e| CoreError::Io(format!("failed to write {}: {e}", dest.display())))?;
            Some(dest.to_string_lossy().into_owned())
        } else {
            None
        };
        let output_text = if input_path.is_none() {
            Some(scanned.output)
        } else {
            None
        };

        Ok(ScanDocumentToolResult {
            kind: scan_kind_name(scanned.kind).to_owned(),
            dry_run: false,
            output_path: written_path,
            output_text,
            total_clusters: scanned.total_clusters,
            matched_clusters: scanned.matched_clusters,
            partial_clusters: scanned.partial_clusters,
            unmatched_markers: scanned
                .unmatched_markers
                .into_iter()
                .map(format_unmatched_marker)
                .collect(),
            bibliography_inserted: scanned.bibliography_inserted,
        })
    }

    fn refresh_rich_citations(
        &self,
        db: &dyn SqlBackend,
        req: &RefreshRichRequest,
    ) -> CoreResult<RefreshRichFormatted> {
        let plain_in = req.plain.as_deref().unwrap_or("");
        let html_in = req.html.as_deref().filter(|s| !s.trim().is_empty());
        if plain_in.trim().is_empty() && html_in.is_none() {
            return Err(CoreError::InvalidInput(
                "either plain or html must be provided".into(),
            ));
        }

        let prefs = self.prefs();
        let style = explicit_style(req.style.as_deref()).unwrap_or(prefs.quick_copy_style.clone());
        let locale = req
            .locale
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let runtime = self.runtime.get_or_init(CiteRuntime::new);
        runtime.set_include_paper_urls(prefs.include_paper_urls);
        self.ensure_style(runtime, &style)?;
        let library_items = load_all_citable_items(db)?;
        let options = ScanDocumentOptions {
            style_id: style,
            locale,
            kind: None,
            include_bibliography: req.include_bibliography,
        };
        let refreshed =
            refresh_clipboard_citations(plain_in, html_in, &library_items, runtime, &options)
                .map_err(|e| CoreError::InvalidInput(format!("{e:#}")))?;

        Ok(RefreshRichFormatted {
            plain: refreshed.plain,
            html: refreshed.html,
            citations_found: refreshed.citations_found,
            unique_items: refreshed.unique_items,
            unresolved: refreshed.unresolved,
            bibliography_updated: refreshed.bibliography_updated,
        })
    }
}

/// The app's saved preferences (`prefs.json` in the current config folder, else the legacy
/// folder), read with the app's own type. `None` when neither file reads as preferences.
fn load_saved_prefs() -> Option<PersistedPrefs> {
    if let Some(prefs) = zn_ui_state::backend::prefs_path().and_then(|p| read_prefs_from(&p)) {
        return Some(prefs);
    }
    let legacy_dir = zn_ui_state::backend::platform_config_dir("zotero-next-gpui-rs")?;
    read_prefs_from(&legacy_dir.join("prefs.json"))
}

/// Parse a `prefs.json` file; `None` when it is missing or not valid preferences.
pub(crate) fn read_prefs_from(path: &Path) -> Option<PersistedPrefs> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// How many parent links to follow from a requested key: annotation -> attachment -> item.
const MAX_PARENT_HOPS: usize = 2;

/// Load top-level item JSON objects for `keys` in request order. Child attachments, notes and
/// annotations resolve to their top-level item (up to [`MAX_PARENT_HOPS`] links). Missing keys,
/// trashed entries (the requested row or any parent), standalone notes and repeats are skipped.
fn load_items_for_citation(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<Value>> {
    let mut out = Vec::with_capacity(keys.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(keys.len());

    for raw_key in keys {
        let k = raw_key.trim();
        if k.is_empty() {
            continue;
        }
        let Some(row) = resolve_top_level_row(db, k)? else {
            continue;
        };
        if !seen.insert(row.key.clone()) {
            continue;
        }
        out.push(row_to_item(row)?);
    }

    Ok(out)
}

/// The items a `format_document` request cites, and which item each requested key stands for.
struct DocumentItems {
    /// Top-level items, each once, in order of first mention.
    items: Vec<Value>,
    /// Requested key (trimmed) -> key of its top-level item (a child key maps to its parent).
    by_key: HashMap<String, String>,
}

/// Resolve every key of `req` like [`load_items_for_citation`] does (child -> parent, trash and
/// standalone notes do not count). Keys that do not resolve fail the request, all named at once.
fn resolve_document_items(db: &dyn SqlBackend, req: &DocumentRequest) -> CoreResult<DocumentItems> {
    let requested = req
        .clusters
        .iter()
        .flat_map(|c| c.items.iter().map(|i| i.key.as_str()))
        .chain(req.uncited.iter().map(String::as_str));
    let mut by_key: HashMap<String, String> = HashMap::new();
    let mut items = Vec::new();
    let mut have_item: HashSet<String> = HashSet::new();
    let mut missing: Vec<String> = Vec::new();

    for raw in requested {
        let k = raw.trim();
        if by_key.contains_key(k) || missing.iter().any(|m| m == k) {
            continue;
        }
        match resolve_top_level_row(db, k)? {
            None => missing.push(k.to_owned()),
            Some(row) => {
                by_key.insert(k.to_owned(), row.key.clone());
                if have_item.insert(row.key.clone()) {
                    items.push(row_to_item(row)?);
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(CoreError::http(
            404,
            format!(
                "these keys do not exist, are notes, or are in the trash: {}",
                missing.join(", ")
            ),
        ));
    }
    Ok(DocumentItems { items, by_key })
}

/// The item's data with its `key` set (the id the formatter cites it by).
fn row_to_item(row: ItemRow) -> CoreResult<Value> {
    let mut data: Map<String, Value> = serde_json::from_str(&row.data)?;
    data.insert("key".to_owned(), Value::String(row.key));
    Ok(Value::Object(data))
}

/// The citable top-level row for `key`, or `None` when it is missing, trashed, a standalone note,
/// has a trashed or missing parent, or sits more than [`MAX_PARENT_HOPS`] links below its item.
fn resolve_top_level_row(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<ItemRow>> {
    let Some(mut row) = fetch_item_row(db, key)? else {
        return Ok(None);
    };
    for hop in 0..=MAX_PARENT_HOPS {
        if row.deleted != 0 {
            return Ok(None);
        }
        let Some(parent_key) = row.parent_key.as_deref().filter(|p| !p.is_empty()) else {
            return Ok((row.item_type != "note").then_some(row));
        };
        if hop == MAX_PARENT_HOPS {
            return Ok(None);
        }
        let Some(parent) = fetch_item_row(db, parent_key)? else {
            return Ok(None);
        };
        row = parent;
    }
    Ok(None)
}

struct ItemRow {
    key: String,
    item_type: String,
    parent_key: Option<String>,
    data: String,
    deleted: i64,
}

fn fetch_item_row(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<ItemRow>> {
    let rows = db.query_rows(
        "SELECT key, item_type, parent_key, data, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let Some(row_key) = r.get_str("key") else {
        return Ok(None);
    };
    let Some(data) = r.get_str("data") else {
        return Ok(None);
    };
    Ok(Some(ItemRow {
        key: row_key.to_owned(),
        item_type: r.get_str("item_type").unwrap_or("").to_owned(),
        parent_key: r.get_str("parent_key").map(str::to_owned),
        data: data.to_owned(),
        deleted: r.get_i64("deleted").unwrap_or(0),
    }))
}

fn extract_short_author(item: &Value) -> String {
    let Some(creators) = item.get("creators").and_then(Value::as_array) else {
        return String::new();
    };
    let collect_names = |authors_only: bool| -> Vec<String> {
        creators
            .iter()
            .filter(|c| {
                !authors_only
                    || c.get("creatorType")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t == "author")
            })
            .filter_map(|c| {
                c.get("lastName")
                    .or_else(|| c.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect()
    };
    let mut names = collect_names(true);
    if names.is_empty() {
        names = collect_names(false);
    }
    match names.as_slice() {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} & {b}"),
        [a, ..] => format!("{a} et al."),
    }
}

fn extract_year_str(item: &Value) -> String {
    let Some(date) = item.get("date").and_then(Value::as_str) else {
        return String::new();
    };
    let bytes = date.as_bytes();
    if bytes.len() < 4 {
        return String::new();
    }
    for i in 0..=(bytes.len() - 4) {
        let slice = &bytes[i..i + 4];
        if slice.iter().all(u8::is_ascii_digit) && (slice[0] == b'1' || slice[0] == b'2') {
            let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_digit = i + 4 < bytes.len() && bytes[i + 4].is_ascii_digit();
            if !prev_digit && !next_digit {
                return String::from_utf8_lossy(slice).into_owned();
            }
        }
    }
    String::new()
}

fn ensure_item_citekey(item: &mut Value) -> String {
    if let Some(existing) = item
        .get("citationKey")
        .or_else(|| item.get("citation_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return existing.to_owned();
    }
    let generated = generate_bbt_citekey(item, None);
    if !generated.trim().is_empty()
        && let Some(obj) = item.as_object_mut()
    {
        obj.insert("citationKey".to_owned(), Value::String(generated.clone()));
    }
    generated
}

fn normalize_citekey_lookup(raw: &str) -> String {
    raw.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn load_all_citable_items(db: &dyn SqlBackend) -> CoreResult<Vec<Value>> {
    let rows = db.query_rows(
        "SELECT key, data FROM items \
         WHERE deleted = 0 \
           AND (parent_key IS NULL OR parent_key = '') \
           AND item_type NOT IN ('attachment', 'note', 'annotation') \
         ORDER BY date_added, key",
        &[],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let Some(key) = r.get_str("key") else {
            continue;
        };
        let Some(raw) = r.get_str("data") else {
            continue;
        };
        let Ok(mut map) = serde_json::from_str::<Map<String, Value>>(raw) else {
            continue;
        };
        map.insert("key".to_owned(), Value::String(key.to_owned()));
        let mut val = Value::Object(map);
        let _ = ensure_item_citekey(&mut val);
        out.push(val);
    }
    Ok(out)
}

fn resolve_cite_cluster_item(
    db: &dyn SqlBackend,
    raw_query: &str,
    library_cache: &mut Option<Vec<Value>>,
) -> CoreResult<Option<Value>> {
    let q = raw_query.trim();
    if q.is_empty() {
        return Ok(None);
    }
    if let Some(row) = resolve_top_level_row(db, q)? {
        let mut val = row_to_item(row)?;
        let _ = ensure_item_citekey(&mut val);
        return Ok(Some(val));
    }
    if library_cache.is_none() {
        *library_cache = Some(load_all_citable_items(db)?);
    }
    let items = library_cache.as_deref().unwrap_or(&[]);
    let q_lower = q.to_ascii_lowercase();
    for item in items {
        for field in ["key", "citationKey", "citation_key", "id"] {
            if item
                .get(field)
                .and_then(Value::as_str)
                .is_some_and(|s| s.trim().eq_ignore_ascii_case(&q_lower))
            {
                return Ok(Some(item.clone()));
            }
        }
    }
    let q_norm = normalize_citekey_lookup(&q_lower);
    if !q_norm.is_empty() {
        for item in items {
            for field in ["citationKey", "citation_key", "key"] {
                if item
                    .get(field)
                    .and_then(Value::as_str)
                    .is_some_and(|s| normalize_citekey_lookup(s) == q_norm)
                {
                    return Ok(Some(item.clone()));
                }
            }
        }
    }
    Ok(None)
}

fn parse_scan_kind(raw: Option<&str>) -> CoreResult<Option<ScanDocumentKind>> {
    match raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None => Ok(None),
        Some("docx") => Ok(Some(ScanDocumentKind::Docx)),
        Some("odt") => Ok(Some(ScanDocumentKind::Odt)),
        Some("rtf") => Ok(Some(ScanDocumentKind::Rtf)),
        Some("markdown" | "md" | "txt" | "text") => Ok(Some(ScanDocumentKind::Markdown)),
        Some(other) => Err(CoreError::InvalidInput(format!(
            "unsupported document kind '{other}'; use docx, odt, rtf, or markdown"
        ))),
    }
}

fn scan_kind_name(kind: ScanDocumentKind) -> &'static str {
    match kind {
        ScanDocumentKind::Markdown => "markdown",
        ScanDocumentKind::Rtf => "rtf",
        ScanDocumentKind::Docx => "docx",
        ScanDocumentKind::Odt => "odt",
    }
}

fn resolve_scan_output_path(
    input_path: Option<&Path>,
    explicit_output: Option<&str>,
    in_place: bool,
) -> Option<PathBuf> {
    if let Some(out) = explicit_output.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(out));
    }
    let input = input_path?;
    if in_place {
        Some(input.to_path_buf())
    } else {
        Some(default_live_cited_output_path(input))
    }
}

fn format_unmatched_marker(m: UnmatchedMarker) -> String {
    if m.raw_marker.trim().is_empty() {
        m.query
    } else if m.query.trim().is_empty() || m.raw_marker.contains(&m.query) {
        m.raw_marker
    } else {
        format!("{} ({})", m.query, m.raw_marker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;
    use zn_db::db::items::create_item;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_mcp::mcp::stdio::serve_reader_writer;
    use zn_mcp::mcp::tools::{
        CiteClusterItemInput, DocumentCitationItem, DocumentCluster, McpOptions,
    };
    use zn_ui_state::CiteEngine;

    /// The app's defaults (citeproc-rs), whatever the user's own prefs.json says.
    fn test_formatter() -> CiteBibliographyFormatter {
        CiteBibliographyFormatter::with_prefs(CitePrefs::from_prefs(None))
    }

    fn formatter_with_engine(engine: CiteEngine) -> CiteBibliographyFormatter {
        let prefs = PersistedPrefs {
            cite_engine: engine,
            ..Default::default()
        };
        CiteBibliographyFormatter::with_prefs(CitePrefs::from_prefs(Some(&prefs)))
    }

    fn seed_two_items(db: &dyn SqlBackend) -> (String, String) {
        let mut item1 = Map::new();
        item1.insert("itemType".into(), json!("journalArticle"));
        item1.insert("title".into(), json!("Hepatic graft survival trends"));
        item1.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
        );
        item1.insert("publicationTitle".into(), json!("Lancet"));
        item1.insert("volume".into(), json!("395"));
        item1.insert("pages".into(), json!("100-110"));
        item1.insert("date".into(), json!("2020"));
        let d1 = create_item(db, &item1, None, Default::default()).unwrap();
        let k1 = d1.data.get("key").unwrap().as_str().unwrap().to_owned();

        let mut item2 = Map::new();
        item2.insert("itemType".into(), json!("journalArticle"));
        item2.insert("title".into(), json!("Normothermic perfusion outcomes"));
        item2.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }]),
        );
        item2.insert("publicationTitle".into(), json!("Nature Medicine"));
        item2.insert("volume".into(), json!("27"));
        item2.insert("pages".into(), json!("412-420"));
        item2.insert("date".into(), json!("2021"));
        let d2 = create_item(db, &item2, None, Default::default()).unwrap();
        let k2 = d2.data.get("key").unwrap().as_str().unwrap().to_owned();

        (k1, k2)
    }

    #[test]
    fn formats_apa_bibliography_and_citation_from_temp_library() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = test_formatter();

        // APA text bibliography
        let bib = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1.clone(), k2.clone()],
                    style: Some("apa".into()),
                    format: "text".into(),
                    mode: Some("bibliography".into()),
                },
            )
            .unwrap();
        assert!(bib.contains("Smith"), "expected Smith in bibliography: {bib}");
        assert!(bib.contains("2020"), "expected 2020 in bibliography: {bib}");
        assert!(bib.contains("Jones"), "expected Jones in bibliography: {bib}");
        assert!(bib.contains("2021"), "expected 2021 in bibliography: {bib}");

        // APA text citation (one in-text citation covering both items)
        let cite = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1.clone(), k2.clone()],
                    style: Some("apa".into()),
                    format: "text".into(),
                    mode: Some("citation".into()),
                },
            )
            .unwrap();
        assert!(cite.contains("Smith, 2020"), "expected Smith, 2020 in citation: {cite}");
        assert!(cite.contains("Jones, 2021"), "expected Jones, 2021 in citation: {cite}");
        assert!(
            cite.starts_with('(') && cite.ends_with(')') && cite.contains("; "),
            "expected combined APA in-text citation: {cite}"
        );

        // HTML and RTF formats also succeed
        let html_bib = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1.clone(), k2.clone()],
                    style: Some("apa".into()),
                    format: "html".into(),
                    mode: None,
                },
            )
            .unwrap();
        assert!(html_bib.contains("csl-entry"), "expected HTML csl-entry: {html_bib}");

        let rtf_bib = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1, k2],
                    style: Some("apa".into()),
                    format: "rtf".into(),
                    mode: None,
                },
            )
            .unwrap();
        assert!(rtf_bib.starts_with("{\\rtf1"), "expected RTF header: {rtf_bib}");
        assert!(rtf_bib.ends_with('}'), "expected RTF closing brace: {rtf_bib}");
    }

    #[test]
    fn stdio_serve_reader_writer_formats_bibliography_with_citeproc_rs() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = test_formatter();
        let opts = McpOptions {
            cite: Some(&formatter),
            ..Default::default()
        };

        let input = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "format_bibliography",
                    "arguments": {
                        "keys": [k1, k2],
                        "style": "apa",
                        "format": "text",
                        "mode": "bibliography"
                    }
                }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "format_bibliography",
                    "arguments": {
                        "keys": [k1, k2],
                        "style": "apa",
                        "format": "text",
                        "mode": "citation"
                    }
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(input.as_bytes()), &mut out).unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);

        let bib_res = &lines[1]["result"];
        assert!(bib_res["isError"].is_null(), "unexpected MCP error: {bib_res}");
        let bib_text = bib_res["content"][0]["text"].as_str().unwrap();
        assert!(
            !bib_text.contains("not configured"),
            "unexpected unconfigured message: {bib_text}"
        );
        assert!(bib_text.contains("Smith") && bib_text.contains("2020"), "{bib_text}");
        assert!(bib_text.contains("Jones") && bib_text.contains("2021"), "{bib_text}");

        let cite_res = &lines[2]["result"];
        assert!(cite_res["isError"].is_null(), "unexpected MCP error: {cite_res}");
        let cite_text = cite_res["content"][0]["text"].as_str().unwrap();
        assert!(cite_text.contains("Smith, 2020") && cite_text.contains("Jones, 2021"), "{cite_text}");
    }

    #[test]
    fn saved_prefs_decide_engine_style_and_paper_urls() {
        // Every Settings choice maps to the runtime engine the app uses.
        assert_eq!(runtime_engine(CiteEngine::Citeproc), CiteRuntimeEngine::CiteprocJs);
        assert_eq!(runtime_engine(CiteEngine::CiteprocRs), CiteRuntimeEngine::CiteprocRs);
        assert_eq!(runtime_engine(CiteEngine::Hayagriva), CiteRuntimeEngine::Hayagriva);

        // No readable prefs.json: the app's default engine, the fallback style, no paper URLs.
        let none = CitePrefs::from_prefs(None);
        assert_eq!(none.engine, CiteRuntimeEngine::CiteprocRs);
        assert_eq!(none.quick_copy_style, "vancouver");
        assert!(!none.include_paper_urls);

        let saved = PersistedPrefs {
            cite_engine: CiteEngine::Hayagriva,
            cite_style: " nature ".into(),
            cite_paper_article_urls: true,
            ..Default::default()
        };
        let prefs = CitePrefs::from_prefs(Some(&saved));
        assert_eq!(prefs.engine, CiteRuntimeEngine::Hayagriva);
        assert_eq!(prefs.quick_copy_style, "nature");
        assert!(prefs.include_paper_urls);

        // Documents never use Hayagriva (preview quality only); the other engines stay.
        assert_eq!(prefs.document_engine(), CiteRuntimeEngine::CiteprocRs);
        let js = PersistedPrefs {
            cite_engine: CiteEngine::Citeproc,
            ..Default::default()
        };
        assert_eq!(
            CitePrefs::from_prefs(Some(&js)).document_engine(),
            CiteRuntimeEngine::CiteprocJs
        );

        // An empty Quick Copy style falls back.
        let blank = PersistedPrefs {
            cite_style: "  ".into(),
            ..Default::default()
        };
        assert_eq!(CitePrefs::from_prefs(Some(&blank)).quick_copy_style, "vancouver");
    }

    #[test]
    fn prefs_json_is_read_with_the_apps_own_type() {
        let tmp = std::env::temp_dir().join(format!(
            "zinc-mcp-cite-prefs-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let path = tmp.join("prefs.json");
        assert!(read_prefs_from(&path).is_none());

        let saved = PersistedPrefs {
            cite_engine: CiteEngine::Citeproc,
            cite_style: "nature".into(),
            cite_paper_article_urls: true,
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(
            CitePrefs::from_prefs(read_prefs_from(&path).as_ref()),
            CitePrefs {
                engine: CiteRuntimeEngine::CiteprocJs,
                quick_copy_style: "nature".into(),
                include_paper_urls: true,
            }
        );

        std::fs::write(&path, "{ not json").unwrap();
        assert!(read_prefs_from(&path).is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn an_unknown_item_key_is_reported() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let formatter = test_formatter();
        let err = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec!["NOPE0001".into()],
                    style: None,
                    format: "text".into(),
                    mode: None,
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("none of the items exist"), "{err}");
    }

    const NO_BIBLIOGRAPHY_STYLE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">
  <info>
    <title>Title only</title>
    <id>http://www.example.org/styles/title-only</id>
    <updated>2020-01-01T00:00:00+00:00</updated>
  </info>
  <citation>
    <layout>
      <text variable="title"/>
    </layout>
  </citation>
</style>"#;

    /// Insert a child row (attachment, annotation, note) directly; `deleted` is 0 or 1.
    fn insert_child(db: &dyn SqlBackend, key: &str, item_type: &str, parent: &str, deleted: i64) {
        let data = json!({ "itemType": item_type, "title": format!("child {key}") }).to_string();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, data, date_added, date_modified, deleted) \
             VALUES(?, ?, ?, ?, '', ?, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(item_type.to_owned()),
                SqlValue::Text(parent.to_owned()),
                SqlValue::Text(format!("child {key}")),
                SqlValue::Text(data),
                SqlValue::Integer(deleted),
            ],
        )
        .unwrap();
    }

    fn trash(db: &dyn SqlBackend, key: &str) {
        db.execute(
            "UPDATE items SET deleted = 1 WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    }

    fn bibliography_request(keys: Vec<String>, style: &str, mode: &str) -> BibliographyRequest {
        BibliographyRequest {
            keys,
            style: Some(style.into()),
            format: "text".into(),
            mode: Some(mode.into()),
        }
    }

    fn loaded_keys(db: &dyn SqlBackend, keys: &[&str]) -> Vec<String> {
        let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        load_items_for_citation(db, &keys)
            .unwrap()
            .iter()
            .map(|v| v["key"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn bibliography_follows_the_requested_key_order() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = test_formatter();

        // k2 (Jones) first, then k1 (Smith): the numbered list must follow that order.
        let bib = formatter
            .format(&db, &bibliography_request(vec![k2, k1], "vancouver", "bibliography"))
            .unwrap();
        let one = bib.find("1.").expect(&bib);
        let jones = bib.find("Jones").expect(&bib);
        let two = bib.find("2.").expect(&bib);
        let smith = bib.find("Smith").expect(&bib);
        assert!(one < jones && jones < two && two < smith, "wrong order: {bib}");
    }

    #[test]
    fn trashed_items_and_trashed_children_are_skipped() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        insert_child(&db, "TRASHATT", "attachment", &k2, 1);
        trash(&db, &k1);

        // k1 is trashed; the trashed attachment of the live item k2 must not resolve to k2.
        assert_eq!(loaded_keys(&db, &[k1.as_str(), "TRASHATT"]), Vec::<String>::new());
        assert_eq!(loaded_keys(&db, &[k1.as_str(), k2.as_str()]), vec![k2.clone()]);

        // A live child of a trashed parent is skipped too.
        insert_child(&db, "LIVEATT1", "attachment", &k1, 0);
        assert_eq!(loaded_keys(&db, &["LIVEATT1"]), Vec::<String>::new());

        let err = test_formatter()
            .format(&db, &bibliography_request(vec![k1, "TRASHATT".into()], "vancouver", "bibliography"))
            .unwrap_err();
        assert!(err.to_string().contains("none of the items exist"), "{err}");
    }

    #[test]
    fn child_attachment_and_annotation_format_their_parent_item() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        insert_child(&db, "ATTACH01", "attachment", &k1, 0);
        insert_child(&db, "ANNOT001", "annotation", "ATTACH01", 0);
        insert_child(&db, "NOTE0001", "note", &k1, 0);

        assert_eq!(loaded_keys(&db, &["ATTACH01"]), vec![k1.clone()]);
        assert_eq!(loaded_keys(&db, &["ANNOT001"]), vec![k1.clone()]);
        assert_eq!(loaded_keys(&db, &["NOTE0001"]), vec![k1.clone()]);

        let bib = test_formatter()
            .format(&db, &bibliography_request(vec!["ATTACH01".into()], "vancouver", "bibliography"))
            .unwrap();
        assert!(bib.contains("Smith"), "expected the parent's author: {bib}");
    }

    #[test]
    fn a_repeated_key_appears_once() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        insert_child(&db, "ATTACH01", "attachment", &k1, 0);

        // The same item, once directly (twice) and once through its attachment.
        assert_eq!(
            loaded_keys(&db, &[k1.as_str(), k1.as_str(), "ATTACH01"]),
            vec![k1.clone()]
        );
        let bib = test_formatter()
            .format(
                &db,
                &bibliography_request(vec![k1.clone(), k1, "ATTACH01".into()], "vancouver", "bibliography"),
            )
            .unwrap();
        assert_eq!(bib.matches("Smith").count(), 1, "expected one entry: {bib}");
    }

    #[test]
    fn journal_article_with_pages_and_url_prints_no_available_from() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!("Hepatic graft survival trends"));
        item.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
        );
        item.insert("publicationTitle".into(), json!("Lancet"));
        item.insert("volume".into(), json!("395"));
        item.insert("pages".into(), json!("100-110"));
        item.insert("date".into(), json!("2020"));
        item.insert("url".into(), json!("https://example.org/graft-survival"));
        let detail = create_item(&db, &item, None, Default::default()).unwrap();
        let key = detail.data.get("key").unwrap().as_str().unwrap().to_owned();

        let bib = test_formatter()
            .format(&db, &bibliography_request(vec![key], "vancouver", "bibliography"))
            .unwrap();
        assert!(bib.contains("Smith"), "{bib}");
        assert!(!bib.contains("Available from"), "unexpected URL text: {bib}");
    }

    #[test]
    fn style_without_bibliography_asks_for_citation_mode() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        let formatter = test_formatter();

        let err = formatter
            .format(
                &db,
                &bibliography_request(vec![k1.clone()], NO_BIBLIOGRAPHY_STYLE, "bibliography"),
            )
            .unwrap_err();
        assert!(err.to_string().contains("mode \"citation\""), "{err}");

        let cite = formatter
            .format(&db, &bibliography_request(vec![k1], NO_BIBLIOGRAPHY_STYLE, "citation"))
            .unwrap();
        assert!(cite.contains("Hepatic"), "{cite}");
    }

    fn seed_item(db: &dyn SqlBackend, given: &str, family: &str, title: &str, year: &str) -> String {
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!(title));
        item.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": given, "lastName": family }]),
        );
        item.insert("publicationTitle".into(), json!("Lancet"));
        item.insert("volume".into(), json!("395"));
        item.insert("pages".into(), json!("100-110"));
        item.insert("date".into(), json!(year));
        let detail = create_item(db, &item, None, Default::default()).unwrap();
        detail.data.get("key").unwrap().as_str().unwrap().to_owned()
    }

    fn cluster(id: &str, keys: &[&str]) -> DocumentCluster {
        DocumentCluster {
            id: id.into(),
            note_index: None,
            items: keys
                .iter()
                .map(|k| DocumentCitationItem {
                    key: (*k).into(),
                    ..Default::default()
                })
                .collect(),
        }
    }

    fn document(style: &str, clusters: Vec<DocumentCluster>) -> DocumentRequest {
        DocumentRequest {
            style: Some(style.into()),
            format: "text".into(),
            clusters,
            uncited: vec![],
            bibliography: true,
        }
    }

    fn citation_texts(out: &DocumentFormatted) -> Vec<&str> {
        out.citations.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn document_adds_year_letters_to_same_author_and_year_across_clusters() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let a = seed_item(&db, "Jane", "Smith", "Hepatic graft survival trends", "2020");
        let b = seed_item(&db, "Jane", "Smith", "Normothermic perfusion outcomes", "2020");

        let out = test_formatter()
            .format_document(
                &db,
                &document(
                    "apa",
                    vec![cluster("first", &[a.as_str()]), cluster("second", &[b.as_str()])],
                ),
            )
            .unwrap();

        assert_eq!(out.engine, "citeproc-rs");
        assert_eq!(out.style, "apa");
        assert_eq!(out.format, "text");
        let ids: Vec<&str> = out.citations.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["first", "second"]);
        let texts = citation_texts(&out);
        assert!(texts[0].contains("Smith") && texts[0].contains("2020a"), "{texts:?}");
        assert!(texts[1].contains("Smith") && texts[1].contains("2020b"), "{texts:?}");
        let bib = out.bibliography.expect("a reference list");
        assert!(bib.contains("2020a") && bib.contains("2020b"), "{bib}");
    }

    #[test]
    fn document_prints_locators_prefixes_and_suppressed_authors() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);

        let mut with_locator = cluster("c1", &[k1.as_str()]);
        with_locator.items[0].locator = Some("12".into());
        with_locator.items[0].label = Some("page".into());
        with_locator.items[0].prefix = Some("see ".into());
        let mut without_author = cluster("c3", &[k1.as_str()]);
        without_author.items[0].suppress_author = true;

        let out = test_formatter()
            .format_document(
                &db,
                &document(
                    "apa",
                    vec![with_locator, cluster("c2", &[k1.as_str()]), without_author],
                ),
            )
            .unwrap();
        let texts = citation_texts(&out);

        assert!(
            texts[0].contains("see ") && texts[0].contains("Smith") && texts[0].contains("p. 12"),
            "{texts:?}"
        );
        // The same item cited again without a locator shows none.
        assert!(texts[1].contains("Smith") && !texts[1].contains("p. 12"), "{texts:?}");
        // suppress_author leaves the year only.
        assert!(texts[2].contains("2020") && !texts[2].contains("Smith"), "{texts:?}");
    }

    #[test]
    fn document_numbers_vancouver_by_first_citation_and_reuses_numbers() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);

        // Jones (k2) is cited first, then Smith (k1), then Jones again.
        let out = test_formatter()
            .format_document(
                &db,
                &document(
                    "vancouver",
                    vec![
                        cluster("a", &[k2.as_str()]),
                        cluster("b", &[k1.as_str()]),
                        cluster("c", &[k2.as_str()]),
                    ],
                ),
            )
            .unwrap();
        let texts = citation_texts(&out);

        assert!(texts[0].contains('1') && !texts[0].contains('2'), "{texts:?}");
        assert!(texts[1].contains('2') && !texts[1].contains('1'), "{texts:?}");
        assert_eq!(texts[2], texts[0], "a repeated item reuses its number");
        let bib = out.bibliography.expect("a reference list");
        let (jones, smith) = (bib.find("Jones").expect(&bib), bib.find("Smith").expect(&bib));
        assert!(jones < smith, "numbered list follows first citation: {bib}");
    }

    #[test]
    fn document_in_a_note_style_says_ibid_for_the_same_item_twice_in_a_row() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);

        let out = test_formatter()
            .format_document(
                &db,
                // OSCOLA: Chicago's 18th edition (the bundled one) no longer uses "Ibid."
                &document(
                    "oscola",
                    vec![cluster("n1", &[k1.as_str()]), cluster("n2", &[k1.as_str()])],
                ),
            )
            .unwrap();
        let texts = citation_texts(&out);

        assert!(texts[0].contains("Smith"), "first note is the full note: {texts:?}");
        assert!(texts[1].trim_start().to_lowercase().starts_with("ibid"), "{texts:?}");
        assert!(out.bibliography.expect("a reference list").contains("Smith"));
    }

    #[test]
    fn document_bibliography_can_be_left_out_and_lists_uncited_items() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let mut req = document("apa", vec![cluster("c1", &[k1.as_str()])]);
        req.uncited = vec![k2.clone(), k2.clone()];

        req.bibliography = false;
        let out = test_formatter().format_document(&db, &req).unwrap();
        assert_eq!(out.citations.len(), 1);
        assert!(out.citations[0].text.contains("Smith"));
        assert_eq!(out.bibliography, None);
        assert_eq!(out.bibliography_entries, None);

        // With the list: the uncited item is listed without being cited.
        req.bibliography = true;
        let out = test_formatter().format_document(&db, &req).unwrap();
        let bib = out.bibliography.expect("a reference list");
        assert!(bib.contains("Smith") && bib.contains("Jones"), "{bib}");
        assert!(!out.citations[0].text.contains("Jones"));
        if let Some(entries) = out.bibliography_entries {
            assert_eq!(entries.len(), 2, "{entries:?}");
            assert!(entries.iter().any(|e| e.keys == vec![k2.clone()]), "{entries:?}");
        }
    }

    #[test]
    fn document_html_output_and_child_keys() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        insert_child(&db, "ATTACH01", "attachment", &k1, 0);

        let mut req = document("apa", vec![cluster("c1", &["ATTACH01"])]);
        req.format = "html".into();
        let out = test_formatter().format_document(&db, &req).unwrap();
        assert_eq!(out.format, "html");
        assert!(out.citations[0].text.contains("Smith"), "a child key cites its parent item");
        assert!(out.bibliography.expect("a reference list").contains("Smith"));

        req.format = "rtf".into();
        let err = test_formatter().format_document(&db, &req).unwrap_err();
        assert!(err.to_string().contains("use text or html"), "{err}");
    }

    #[test]
    fn document_names_every_missing_key_once() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        insert_child(&db, "NOTE0001", "note", &k1, 0);
        trash(&db, &k2);

        let mut req = document(
            "apa",
            vec![
                cluster("c1", &[k1.as_str(), "NOPE0001"]),
                cluster("c2", &[k2.as_str(), "NOPE0002", "NOPE0001"]),
            ],
        );
        req.uncited = vec!["NOTE0001".into(), "NOPE0003".into()];
        let err = test_formatter().format_document(&db, &req).unwrap_err().to_string();

        assert!(err.contains("do not exist"), "{err}");
        // "NOTE0001" is a note of a live item: it resolves to that item, so it is not missing.
        for missing in ["NOPE0001", "NOPE0002", "NOPE0003", k2.as_str()] {
            assert_eq!(err.matches(missing).count(), 1, "{missing} in {err}");
        }
        assert!(!err.contains("NOTE0001"), "{err}");
    }

    #[test]
    fn engine_setting_applies_to_both_tools() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        let quick_preview = formatter_with_engine(CiteEngine::Hayagriva);

        // format_bibliography runs the chosen engine.
        let bib = quick_preview
            .format(&db, &bibliography_request(vec![k1.clone()], "apa", "bibliography"))
            .unwrap();
        assert!(bib.contains("Smith") && bib.contains("2020"), "{bib}");

        // Documents use citeproc-rs when the choice is the quick preview, and report it.
        let req = document("apa", vec![cluster("c1", &[k1.as_str()])]);
        assert_eq!(quick_preview.format_document(&db, &req).unwrap().engine, "citeproc-rs");
        assert_eq!(test_formatter().format_document(&db, &req).unwrap().engine, "citeproc-rs");
    }

    #[test]
    fn stdio_lists_and_runs_format_document() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = test_formatter();
        let opts = McpOptions {
            cite: Some(&formatter),
            ..Default::default()
        };
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "format_document",
                    "arguments": {
                        "style": "apa",
                        "clusters": [
                            { "id": "a", "items": [{ "key": k1, "locator": "12", "label": "page" }] },
                            { "id": "b", "items": [{ "key": k2 }] }
                        ]
                    }
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(input.as_bytes()), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        let names: Vec<&str> = lines[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"format_document"), "{names:?}");

        let res = &lines[1]["result"];
        assert!(res["isError"].is_null(), "unexpected MCP error: {res}");
        let doc: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(doc["engine"], "citeproc-rs");
        assert_eq!(doc["citations"][0]["id"], "a");
        assert!(doc["citations"][0]["text"].as_str().unwrap().contains("p. 12"), "{doc}");
        assert_eq!(doc["citations"][1]["id"], "b");
        let bib = doc["bibliography"].as_str().unwrap();
        assert!(bib.contains("Smith") && bib.contains("Jones"), "{bib}");
    }

    fn seed_item_with_citekey(
        db: &dyn SqlBackend,
        given: &str,
        family: &str,
        title: &str,
        year: &str,
        citekey: &str,
    ) -> String {
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!(title));
        item.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": given, "lastName": family }]),
        );
        item.insert("publicationTitle".into(), json!("Lancet"));
        item.insert("volume".into(), json!("395"));
        item.insert("pages".into(), json!("100-110"));
        item.insert("date".into(), json!(year));
        item.insert("extra".into(), json!(format!("Citation Key: {citekey}")));
        let detail = create_item(db, &item, None, Default::default()).unwrap();
        detail.data.get("key").unwrap().as_str().unwrap().to_owned()
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    /// Minimal spec-compliant stored-entry PKZIP builder for creating real `.docx` test files
    /// without adding a `zip` dev-dependency to `zn-gpui-app`.
    fn build_minimal_docx_bytes(body_text: &str) -> Vec<u8> {
        let content_types =
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>";
        let doc_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
               <w:body>\
                 <w:p><w:r><w:t>{body_text}</w:t></w:r></w:p>\
               </w:body>\
             </w:document>"
        );
        let entries: [(&str, &[u8]); 2] = [
            ("[Content_Types].xml", content_types),
            ("word/document.xml", doc_xml.as_bytes()),
        ];
        let mut buf: Vec<u8> = Vec::new();
        let mut central: Vec<u8> = Vec::new();
        for (name, data) in entries {
            let offset = buf.len() as u32;
            let crc = crc32_ieee(data);
            let len = data.len() as u32;
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len() as u16;

            buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            buf.extend_from_slice(&20u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(&name_len.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(name_bytes);
            buf.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = buf.len() as u32;
        let cd_size = central.len() as u32;
        buf.extend_from_slice(&central);
        let count = entries.len() as u16;
        buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_offset.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    #[test]
    fn cite_cluster_formats_formatted_pandoc_and_latex_by_key_and_citekey() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let k1 = seed_item_with_citekey(
            &db,
            "Jane",
            "Smith",
            "Hepatic graft survival trends",
            "2020",
            "smith2020",
        );
        let k2 = seed_item_with_citekey(
            &db,
            "Alan",
            "Jones",
            "Normothermic perfusion outcomes",
            "2021",
            "jones2021",
        );
        let formatter = test_formatter();

        // Formatted APA resolved via citekey + item key, with #zn-cite:v1: live refresh anchor.
        let formatted = formatter
            .cite_cluster(
                &db,
                &CiteClusterRequest {
                    items: vec![
                        CiteClusterItemInput {
                            key_or_citekey: "smith2020".into(),
                            locator: Some("12".into()),
                            label: Some("page".into()),
                            prefix: Some("see ".into()),
                            ..Default::default()
                        },
                        CiteClusterItemInput {
                            key_or_citekey: k2.clone(),
                            ..Default::default()
                        },
                    ],
                    format: "formatted".into(),
                    style: Some("apa".into()),
                    locale: None,
                    latex_command: None,
                },
            )
            .unwrap();
        assert_eq!(formatted.format, "formatted");
        assert_eq!(formatted.style, "apa");
        assert!(
            formatted.plain.contains("Smith") && formatted.plain.contains("2020"),
            "{formatted:?}"
        );
        assert!(formatted.plain.contains("Jones"), "{formatted:?}");
        let html = formatted.html.as_deref().expect("rich HTML");
        assert!(html.contains("#zn-cite:v1:"), "{html}");
        let href = formatted.zn_cite_href.as_deref().expect("zn_cite_href");
        assert!(href.starts_with("#zn-cite:v1:"), "{href}");
        assert!(
            href.contains("smith2020") && href.contains("jones2021"),
            "{href}"
        );

        // Pandoc syntax
        let pandoc = formatter
            .cite_cluster(
                &db,
                &CiteClusterRequest {
                    items: vec![CiteClusterItemInput {
                        key_or_citekey: k1,
                        locator: Some("12".into()),
                        label: Some("page".into()),
                        ..Default::default()
                    }],
                    format: "pandoc".into(),
                    style: Some("apa".into()),
                    locale: None,
                    latex_command: None,
                },
            )
            .unwrap();
        assert_eq!(pandoc.plain, "[@smith2020, p. 12]");
        assert_eq!(pandoc.html, None);
        assert_eq!(pandoc.zn_cite_href, None);

        // LaTeX syntax with custom command
        let latex = formatter
            .cite_cluster(
                &db,
                &CiteClusterRequest {
                    items: vec![CiteClusterItemInput {
                        key_or_citekey: "smith2020".into(),
                        locator: Some("12".into()),
                        label: Some("page".into()),
                        ..Default::default()
                    }],
                    format: "latex".into(),
                    style: Some("apa".into()),
                    locale: None,
                    latex_command: Some("\\parencite".into()),
                },
            )
            .unwrap();
        assert_eq!(latex.plain, "\\parencite[p. 12]{smith2020}");
        assert_eq!(latex.html, None);
    }

    #[test]
    fn scan_document_handles_inline_markdown_real_docx_dry_run_and_lock_guard() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let _k1 = seed_item_with_citekey(
            &db,
            "Jane",
            "Smith",
            "Hepatic graft survival trends",
            "2020",
            "smith2020",
        );
        let formatter = test_formatter();

        // 1. Inline Markdown
        let md = formatter
            .scan_document(
                &db,
                &ScanDocumentRequest {
                    input_path: None,
                    output_path: None,
                    content: Some("Outcomes improved [@smith2020].".into()),
                    kind: Some("markdown".into()),
                    style: Some("apa".into()),
                    locale: None,
                    include_bibliography: true,
                    in_place: false,
                    dry_run: false,
                },
            )
            .unwrap();
        assert_eq!(md.kind, "markdown");
        assert!(!md.dry_run);
        assert_eq!(md.total_clusters, 1);
        assert_eq!(md.matched_clusters, 1);
        assert!(md.bibliography_inserted);
        let md_text = md.output_text.as_deref().expect("inline output_text");
        assert!(md_text.contains("Smith, 2020"), "{md_text}");

        // 2. Real .docx in temp dir: dry_run then write
        let tmp =
            std::env::temp_dir().join(format!("zinc-mcp-scan-docx-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let docx_path = tmp.join("manuscript.docx");
        std::fs::write(
            &docx_path,
            build_minimal_docx_bytes("Trial results [@smith2020]."),
        )
        .unwrap();
        let expected_out = default_live_cited_output_path(&docx_path);

        let preview = formatter
            .scan_document(
                &db,
                &ScanDocumentRequest {
                    input_path: Some(docx_path.to_string_lossy().into_owned()),
                    output_path: None,
                    content: None,
                    kind: None,
                    style: Some("apa".into()),
                    locale: None,
                    include_bibliography: true,
                    in_place: false,
                    dry_run: true,
                },
            )
            .unwrap();
        assert_eq!(preview.kind, "docx");
        assert!(preview.dry_run);
        assert_eq!(preview.total_clusters, 1);
        assert_eq!(preview.matched_clusters, 1);
        assert!(!expected_out.exists(), "dry_run must not write output file");

        let written = formatter
            .scan_document(
                &db,
                &ScanDocumentRequest {
                    input_path: Some(docx_path.to_string_lossy().into_owned()),
                    output_path: None,
                    content: None,
                    kind: None,
                    style: Some("apa".into()),
                    locale: None,
                    include_bibliography: true,
                    in_place: false,
                    dry_run: false,
                },
            )
            .unwrap();
        assert_eq!(written.kind, "docx");
        assert!(!written.dry_run);
        assert_eq!(written.matched_clusters, 1);
        assert!(written.bibliography_inserted);
        assert_eq!(
            written.output_path.as_deref(),
            Some(expected_out.to_string_lossy().as_ref())
        );
        let written_bytes = std::fs::read(&expected_out).expect("cited docx exists");
        assert!(written_bytes.starts_with(b"PK\x03\x04"));

        // Re-scanning the cited .docx detects the embedded native <w:sdt> citation tag.
        let rescan = formatter
            .scan_document(
                &db,
                &ScanDocumentRequest {
                    input_path: Some(expected_out.to_string_lossy().into_owned()),
                    output_path: None,
                    content: None,
                    kind: None,
                    style: Some("vancouver".into()),
                    locale: None,
                    include_bibliography: true,
                    in_place: false,
                    dry_run: true,
                },
            )
            .unwrap();
        assert_eq!(rescan.matched_clusters, 1);

        // 3. in_place refuses when a Word lock file (~$manuscript.docx) is present.
        let lock_file = tmp.join("~$manuscript.docx");
        std::fs::write(&lock_file, b"lock").unwrap();
        let locked_err = formatter
            .scan_document(
                &db,
                &ScanDocumentRequest {
                    input_path: Some(docx_path.to_string_lossy().into_owned()),
                    output_path: None,
                    content: None,
                    kind: None,
                    style: Some("apa".into()),
                    locale: None,
                    include_bibliography: true,
                    in_place: true,
                    dry_run: false,
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            locked_err.contains("open/locked"),
            "expected lock error, got: {locked_err}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refresh_rich_citations_reorders_and_switches_apa_to_vancouver_with_bibliography() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let _k1 = seed_item_with_citekey(
            &db,
            "Jane",
            "Smith",
            "Hepatic graft survival trends",
            "2020",
            "smith2020",
        );
        let _k2 = seed_item_with_citekey(
            &db,
            "Alan",
            "Jones",
            "Normothermic perfusion outcomes",
            "2021",
            "jones2021",
        );
        let formatter = test_formatter();

        // Format initial APA anchors via cite_cluster.
        let smith_apa = formatter
            .cite_cluster(
                &db,
                &CiteClusterRequest {
                    items: vec![CiteClusterItemInput {
                        key_or_citekey: "smith2020".into(),
                        ..Default::default()
                    }],
                    format: "formatted".into(),
                    style: Some("apa".into()),
                    locale: None,
                    latex_command: None,
                },
            )
            .unwrap();
        let jones_apa = formatter
            .cite_cluster(
                &db,
                &CiteClusterRequest {
                    items: vec![CiteClusterItemInput {
                        key_or_citekey: "jones2021".into(),
                        ..Default::default()
                    }],
                    format: "formatted".into(),
                    style: Some("apa".into()),
                    locale: None,
                    latex_command: None,
                },
            )
            .unwrap();

        // Reorder so Jones is cited FIRST, then Smith, and restyle APA -> Vancouver.
        let reordered_html = format!(
            "<p>First claim {}.</p><p>Second claim {}.</p>",
            jones_apa.html.as_deref().unwrap(),
            smith_apa.html.as_deref().unwrap(),
        );
        let refreshed = formatter
            .refresh_rich_citations(
                &db,
                &RefreshRichRequest {
                    plain: None,
                    html: Some(reordered_html),
                    style: Some("vancouver".into()),
                    locale: Some("en-US".into()),
                    include_bibliography: true,
                },
            )
            .unwrap();

        assert_eq!(refreshed.citations_found, 2);
        assert_eq!(refreshed.unique_items, 2);
        assert!(
            refreshed.unresolved.is_empty(),
            "{:?}",
            refreshed.unresolved
        );
        assert!(refreshed.bibliography_updated);

        let pos_1 = refreshed.plain.find("(1)").expect(&refreshed.plain);
        let pos_2 = refreshed.plain.find("(2)").expect(&refreshed.plain);
        assert!(pos_1 < pos_2, "{}", refreshed.plain);
        let jones_bib = refreshed
            .plain
            .find("Normothermic perfusion outcomes")
            .expect(&refreshed.plain);
        let smith_bib = refreshed
            .plain
            .find("Hepatic graft survival trends")
            .expect(&refreshed.plain);
        assert!(
            jones_bib < smith_bib,
            "Vancouver bibliography must follow reordered citations: {}",
            refreshed.plain
        );
        assert!(
            refreshed.html.contains("#zn-cite:v1:"),
            "{}",
            refreshed.html
        );
        assert!(
            refreshed.html.contains(r#"data-zn-bib="1""#),
            "{}",
            refreshed.html
        );
    }

    #[test]
    fn stdio_lists_and_runs_universal_citation_tools() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let _k1 = seed_item_with_citekey(
            &db,
            "Jane",
            "Smith",
            "Hepatic graft survival trends",
            "2020",
            "smith2020",
        );
        let formatter = test_formatter();
        let opts = McpOptions {
            cite: Some(&formatter),
            ..Default::default()
        };
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "cite_cluster",
                    "arguments": {
                        "items": [{ "citekey": "smith2020" }],
                        "format": "pandoc"
                    }
                }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "scan_document_citations",
                    "arguments": {
                        "content": "Finding [@smith2020].",
                        "style": "apa"
                    }
                }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "refresh_rich_citations",
                    "arguments": {
                        "plain": "Finding [@smith2020].",
                        "style": "vancouver"
                    }
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(input.as_bytes()), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);

        let names: Vec<&str> = lines[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for expected in [
            "cite_cluster",
            "scan_document_citations",
            "refresh_rich_citations",
        ] {
            assert!(names.contains(&expected), "missing {expected} in {names:?}");
        }

        let cite_res: Value =
            serde_json::from_str(lines[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(cite_res["plain"], "[@smith2020]");

        let scan_res: Value =
            serde_json::from_str(lines[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(scan_res["matched_clusters"], 1);
        assert!(
            scan_res["output_text"]
                .as_str()
                .unwrap()
                .contains("Smith, 2020")
        );

        let refresh_res: Value =
            serde_json::from_str(lines[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(refresh_res["citations_found"], 1);
        assert!(refresh_res["plain"].as_str().unwrap().contains("(1)"));
    }
}
