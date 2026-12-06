//! Bibliography and whole-document formatter for `zinc-gpui --mcp-stdio`, backed by `zn-cite-runtime`.
//!
//! The citation engine (citeproc-rs, citeproc-js or Hayagriva), the Quick Copy style and the
//! "Include URLs of paper articles" option follow Settings > Citations. `prefs.json` is read on
//! every call, so a Settings change applies without restarting `--mcp-stdio`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};

use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_cite_runtime::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
    StyleDownloadError,
};
use zn_mcp::mcp::tools::{
    BibliographyFormatter, BibliographyRequest, DocumentBibliographyEntry, DocumentCitation,
    DocumentFormatted, DocumentRequest,
};
use zn_ui_state::backend::runtime_engine;
use zn_ui_state::PersistedPrefs;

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;
    use zn_db::db::items::create_item;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_mcp::mcp::stdio::serve_reader_writer;
    use zn_mcp::mcp::tools::{DocumentCitationItem, DocumentCluster, McpOptions};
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
}
