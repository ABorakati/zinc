//! In-process local HTTP server for Zotero Browser Connector,
//! Better BibTeX JSON-RPC, MCP (`/mcp`), library API (`/api/items`), and UI reveal triggers.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Map, json};
#[cfg(not(target_arch = "wasm32"))]
use zn_http_server::{HttpServer, Request, Response};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::{HttpBackend, HttpRequest, SqlBackend, SqlValue};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::types::{ApiRequest, ApiResponse};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::netguard::ParsedUrl;
#[cfg(not(target_arch = "wasm32"))]
use zn_cite_format::{CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntimeEngine};
#[cfg(not(target_arch = "wasm32"))]
use zn_cite_runtime::{
    CiteRuntime, CiteSessionKey, StyleDownloadError, csl_locale_xml, resolve_style_xml,
    search_styles,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_doc_cite::{
    ScanDocumentKind, ScanDocumentOptions, UniversalCiteFormat, UniversalCiteItem, UniversalCiteOptions, UnmatchedMarker, encode_zn_cite_href, normalize_latex_command, preview_document_bytes, refresh_clipboard_citations, scan_document_bytes, format_universal_cluster,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::connector::handlers::{
    ConnectorCtx, DisabledHttpBackend, route_connector_api, save_items as connector_save_items,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::connector::proxy::{ProxyScheme, proxy_from};
use zn_connector::connector::session::SessionManager;
use zn_connector::connector::state::{
    ConnectorState, RevealOpen, SelectionKind, UiSelection, is_valid_key_token,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_core::http::route_core_api;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::items::{
    ExtraFilter, ListOptions, LookupItemQuery, get_item_detail, item_index, list_items,
    lookup_existing_item,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::libraries::{LibraryType, list_libraries};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::library_write::LibraryWrite;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::NativeFs;
#[cfg(not(target_arch = "wasm32"))]
use zn_mcp::mcp::http::{check_request_origin, handle_mcp_with};
#[cfg(not(target_arch = "wasm32"))]
use zn_mcp::mcp::plugin_tools::{
    PluginTool, PluginToolAnnotations, PluginToolProvider, PluginToolSource,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_mcp::mcp::tools::{
    ADD_ITEMS_DEADLINE_MS, ADD_PDF_DEADLINE_MS, BibliographyFormatter, BibliographyRequest,
    CiteClusterFormatted, CiteClusterRequest, DocumentBibliographyEntry, DocumentCitation,
    DocumentFormatted, DocumentRequest, ItemAdder, McpOptions, REFERENCE_UPDATE_DEADLINE_MS,
    ReferenceUpdateSnapshot, ReferenceUpdater, RefreshRichFormatted, RefreshRichRequest,
    ScanDocumentRequest, ScanDocumentToolResult, ToolResult, check_add_items_target,
    finish_find_reference_updates, list_all_tools, parse_add_items_args, parse_find_reference_updates_args,
    prepare_find_reference_updates, run_add_pdf_phase, save_add_items,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_search::searches::eval::{compile_search_now, normalize_search};
#[cfg(not(target_arch = "wasm32"))]
use zn_zport::bbt_rpc::{handle_bbt_request, handle_rpc, rpc_parse_error};
#[cfg(not(target_arch = "wasm32"))]
use crate::bbt_service::{handle_bbt_api, fill_stored_citation_keys, AppBbtHost};
#[cfg(not(target_arch = "wasm32"))]
use zn_doc_cite::doc_watch_service::{has_office_lock_file, scan_output_path, write_scan_output};

#[cfg(not(target_arch = "wasm32"))]
use crate::cite_items::{citable_item, ensure_item_citekey, load_citable_items, resolve_cite_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_http_fetch::http_client::{UreqHttpBackend, percent_encode};
#[cfg(not(target_arch = "wasm32"))]
use zn_http_fetch::fulltext_sources::FullTextSettings;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::base64::encode_base64;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::sha256::Sha256;
#[cfg(not(target_arch = "wasm32"))]
use zn_engine_ctl::integrations::handle_integrations_api;
use zn_engine_ctl::{DEFAULT_CONNECTOR_PORT, PendingPrompt, PromptAnswer};
#[cfg(not(target_arch = "wasm32"))]
use zn_engine_ctl::{PendingClientPairing, PendingProgramOpen};

#[cfg(target_arch = "wasm32")]
use zn_cite_runtime as _;
#[cfg(target_arch = "wasm32")]
use zn_core as _;

/// Live UI selection & reveal snapshot shared across GPUI and both loopback listeners (`23119` & `23120`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSelectionSnapshot {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_key: Option<String>,
    pub library_id: i64,
    pub rev: u64,
    pub reveal_seq: u64,
}

impl Default for UiSelectionSnapshot {
    fn default() -> Self {
        Self {
            kind: "library".to_owned(),
            key: None,
            collection_key: None,
            library_id: 1,
            rev: 0,
            reveal_seq: 0,
        }
    }
}

/// Specification of one exposed plugin MCP tool bridged into `/mcp` without creating a
/// crate dependency from `zn-services` on `zn-wasm-runtime`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMcpToolSpec {
    pub plugin_id: String,
    pub plugin_name: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposed_name: Option<String>,
    pub description: String,
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub destructive: Option<bool>,
    #[serde(default)]
    pub idempotent: Option<bool>,
}

/// Decoupled host hook bridging exposed plugin MCP tools into `/mcp` (`tools/list` and `tools/call`).
pub trait PluginMcpBridge: Send + Sync {
    fn list_tools(&self) -> Vec<PluginMcpToolSpec>;
    fn call_tool(
        &self,
        plugin_id: &str,
        tool_name: &str,
        args: Value,
    ) -> std::result::Result<Value, String>;
}

/// Closure-backed [`PluginMcpBridge`] helper for easy registration from `zn-ui-state` and tests.
pub struct FnPluginMcpBridge {
    list_fn: Box<dyn Fn() -> Vec<PluginMcpToolSpec> + Send + Sync>,
    call_fn: Box<dyn Fn(&str, &str, Value) -> std::result::Result<Value, String> + Send + Sync>,
}

impl FnPluginMcpBridge {
    pub fn new<L, C>(list_fn: L, call_fn: C) -> Self
    where
        L: Fn() -> Vec<PluginMcpToolSpec> + Send + Sync + 'static,
        C: Fn(&str, &str, Value) -> std::result::Result<Value, String> + Send + Sync + 'static,
    {
        Self {
            list_fn: Box::new(list_fn),
            call_fn: Box::new(call_fn),
        }
    }
}

impl PluginMcpBridge for FnPluginMcpBridge {
    fn list_tools(&self) -> Vec<PluginMcpToolSpec> {
        (self.list_fn)()
    }

    fn call_tool(
        &self,
        plugin_id: &str,
        tool_name: &str,
        args: Value,
    ) -> std::result::Result<Value, String> {
        (self.call_fn)(plugin_id, tool_name, args)
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct PluginMcpProviderAdapter {
    bridge: Arc<dyn PluginMcpBridge>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PluginToolProvider for PluginMcpProviderAdapter {
    fn list(&self) -> zn_base::error::CoreResult<Vec<PluginToolSource>> {
        let specs = self.bridge.list_tools();
        let mut by_plugin: BTreeMap<String, PluginToolSource> = BTreeMap::new();
        for spec in specs {
            let entry = by_plugin
                .entry(spec.plugin_id.clone())
                .or_insert_with(|| PluginToolSource {
                    id: spec.plugin_id.clone(),
                    name: if spec.plugin_name.trim().is_empty() {
                        spec.plugin_id.clone()
                    } else {
                        spec.plugin_name.clone()
                    },
                    tools: Vec::new(),
                });
            entry.tools.push(PluginTool {
                name: spec.tool_name,
                description: spec.description,
                input_schema: spec.input_schema,
                output_schema: spec.output_schema,
                annotations: Some(PluginToolAnnotations {
                    read_only: spec.read_only,
                    destructive: spec.destructive,
                    idempotent: spec.idempotent,
                }),
            });
        }
        Ok(by_plugin.into_values().collect())
    }

    fn call(
        &self,
        plugin: &str,
        tool: &str,
        args: &Map<String, Value>,
    ) -> zn_base::error::CoreResult<String> {
        let res = self
            .bridge
            .call_tool(plugin, tool, Value::Object(args.clone()))
            .map_err(CoreError::InvalidInput)?;
        match res {
            Value::String(s) => Ok(s),
            other => Ok(other.to_string()),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct CiteBibliographyFormatter {
    runtime: Arc<CiteRuntime>,
    default_style: String,
    failed_downloads: Mutex<HashSet<String>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl CiteBibliographyFormatter {
    fn new(runtime: Arc<CiteRuntime>, default_style: String) -> Self {
        let style = default_style.trim();
        Self {
            runtime,
            default_style: if style.is_empty() {
                "vancouver".to_owned()
            } else {
                style.to_owned()
            },
            failed_downloads: Mutex::new(HashSet::new()),
        }
    }

    fn with_style_download<T>(
        &self,
        style: &str,
        run: impl FnOnce(bool) -> anyhow::Result<T>,
    ) -> CoreResult<T> {
        let style_key = mcp_style_cache_key(style);
        let allow_download = !self
            .failed_downloads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&style_key);
        run(allow_download).map_err(|e| {
            if e.downcast_ref::<StyleDownloadError>().is_some() {
                self.failed_downloads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(style_key);
            }
            CoreError::InvalidInput(e.to_string())
        })
    }

    fn ensure_style(&self, style: &str) -> CoreResult<()> {
        self.with_style_download(style, |allow| {
            self.runtime
                .format_items_citeproc_rs_for(style, &[], "citation", "text", allow)
                .map(|_| ())
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn mcp_style_cache_key(style: &str) -> String {
    let trimmed = style.trim();
    trimmed
        .strip_suffix(".csl")
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

#[cfg(not(target_arch = "wasm32"))]
fn mcp_engine_name(engine: CiteRuntimeEngine) -> &'static str {
    match engine {
        CiteRuntimeEngine::CiteprocJs => "citeproc-js",
        CiteRuntimeEngine::Hayagriva => "hayagriva",
        CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct McpDocumentItems {
    items: Vec<Value>,
    by_key: HashMap<String, String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn mcp_item_key(item: &Value) -> String {
    item.get("key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn load_mcp_items_for_citation(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<Value>> {
    let mut out = Vec::with_capacity(keys.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(keys.len());

    for raw_key in keys {
        let k = raw_key.trim();
        if k.is_empty() {
            continue;
        }
        let Some(item) = citable_item(db, k)? else {
            continue;
        };
        if seen.insert(mcp_item_key(&item)) {
            out.push(item);
        }
    }

    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_mcp_document_items(
    db: &dyn SqlBackend,
    req: &DocumentRequest,
) -> CoreResult<McpDocumentItems> {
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
        match citable_item(db, k)? {
            None => missing.push(k.to_owned()),
            Some(item) => {
                let key = mcp_item_key(&item);
                by_key.insert(k.to_owned(), key.clone());
                if have_item.insert(key) {
                    items.push(item);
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
    Ok(McpDocumentItems { items, by_key })
}

#[cfg(not(target_arch = "wasm32"))]
fn mcp_extract_short_author(item: &Value) -> String {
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

#[cfg(not(target_arch = "wasm32"))]
fn mcp_extract_year_str(item: &Value) -> String {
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

#[cfg(not(target_arch = "wasm32"))]
fn mcp_parse_scan_kind(raw: Option<&str>) -> CoreResult<Option<ScanDocumentKind>> {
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

#[cfg(not(target_arch = "wasm32"))]
fn mcp_scan_kind_name(kind: ScanDocumentKind) -> &'static str {
    match kind {
        ScanDocumentKind::Markdown => "markdown",
        ScanDocumentKind::Rtf => "rtf",
        ScanDocumentKind::Docx => "docx",
        ScanDocumentKind::Odt => "odt",
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn mcp_format_unmatched_marker(m: UnmatchedMarker) -> String {
    if m.raw_marker.trim().is_empty() {
        m.query
    } else if m.query.trim().is_empty() || m.raw_marker.contains(&m.query) {
        m.raw_marker
    } else {
        format!("{} ({})", m.query, m.raw_marker)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl BibliographyFormatter for CiteBibliographyFormatter {
    fn format(&self, db: &dyn SqlBackend, req: &BibliographyRequest) -> CoreResult<String> {
        let items = load_mcp_items_for_citation(db, &req.keys)?;
        if items.is_empty() {
            return Err(CoreError::http(
                404,
                "none of the items exist (or they are notes / in the trash)",
            ));
        }

        let style = req
            .style
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_style.clone());

        let mode = req
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("bibliography");

        let engine = self.runtime.document_engine();
        let format = req.format.trim();
        if engine == CiteRuntimeEngine::CiteprocRs || format == "rtf" {
            return self.with_style_download(&style, |allow| {
                self.runtime
                    .format_items_citeproc_rs_for(&style, &items, mode, &req.format, allow)
            });
        }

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
        self.ensure_style(&style)?;
        let formatted = self
            .runtime
            .format_items(engine, &style, &items, output)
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
        let resolved = resolve_mcp_document_items(db, req)?;

        let style = req
            .style
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_style.clone());
        let engine = match self.runtime.document_engine() {
            CiteRuntimeEngine::Hayagriva => CiteRuntimeEngine::CiteprocRs,
            other => other,
        };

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

        self.ensure_style(&style)?;
        let session = CiteSessionKey::new("", &style, None, output);
        let update = self
            .runtime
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
            engine: mcp_engine_name(update.engine_used).to_owned(),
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
        let style = req
            .style
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_style.clone());

        let mut library_cache: Option<Vec<Value>> = None;
        let mut items_json: Vec<Value> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut cluster_items: Vec<UniversalCiteItem> = Vec::with_capacity(req.items.len());
        let mut missing: Vec<String> = Vec::new();

        for input in &req.items {
            let query = input.key_or_citekey.trim();
            match resolve_cite_item(db, query, &mut library_cache)? {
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
                    let author = mcp_extract_short_author(&item_val);
                    let year = mcp_extract_year_str(&item_val);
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

        if matches!(
            format,
            UniversalCiteFormat::PlainText
                | UniversalCiteFormat::Formatted
                | UniversalCiteFormat::Bibliography
        ) {
            self.ensure_style(&style)?;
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
        let rendered = format_universal_cluster(&*self.runtime, &items_json, &cluster_items, &opts)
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

        let explicit_kind = mcp_parse_scan_kind(req.kind.as_deref())?;
        let style = req
            .style
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_style.clone());
        let locale = req
            .locale
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let dest_path = scan_output_path(
            input_path.as_deref(),
            req.output_path.as_deref(),
            req.in_place,
            req.dry_run,
        )?;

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

        let library_items = load_citable_items(db)?;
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
                kind: mcp_scan_kind_name(preview.kind).to_owned(),
                dry_run: true,
                output_path: dest_path.map(|p| p.to_string_lossy().into_owned()),
                output_text: None,
                total_clusters: preview.total_clusters,
                matched_clusters: preview.matched_clusters,
                partial_clusters: preview.partial_clusters,
                unmatched_markers: preview
                    .unmatched_markers
                    .into_iter()
                    .map(mcp_format_unmatched_marker)
                    .collect(),
                bibliography_inserted: false,
            });
        }

        self.ensure_style(&style)?;
        let (out_bytes, scanned) = scan_document_bytes(
            input_path.as_deref(),
            &bytes,
            &library_items,
            &*self.runtime,
            &options,
        )
        .map_err(|e| CoreError::InvalidInput(format!("{e:#}")))?;

        let written_path = if let Some(ref dest) = dest_path {
            write_scan_output(dest, &out_bytes, req.in_place)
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
            kind: mcp_scan_kind_name(scanned.kind).to_owned(),
            dry_run: false,
            output_path: written_path,
            output_text,
            total_clusters: scanned.total_clusters,
            matched_clusters: scanned.matched_clusters,
            partial_clusters: scanned.partial_clusters,
            unmatched_markers: scanned
                .unmatched_markers
                .into_iter()
                .map(mcp_format_unmatched_marker)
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

        let style = req
            .style
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_style.clone());
        let locale = req
            .locale
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        self.ensure_style(&style)?;
        let library_items = load_citable_items(db)?;
        let options = ScanDocumentOptions {
            style_id: style,
            locale,
            kind: None,
            include_bibliography: req.include_bibliography,
        };
        let refreshed =
            refresh_clipboard_citations(plain_in, html_in, &library_items, &*self.runtime, &options)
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

/// Snapshot of Desktop's optional Zotero translators state, served by
/// `GET /api/translators/status` without creating a dependency from `zn-services`
/// on `zn-wasm-runtime`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatorStatusSnapshot {
    pub installed: bool,
    pub translator_count: usize,
    pub web_translator_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translator_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    pub sync_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_error: Option<String>,
    pub auto_download_enabled: bool,
    pub prefer_site_translators: bool,
}

/// Outcome of asking the Zinc desktop UI to confirm opening a program or script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramOpenDecision {
    Approved,
    Denied,
    TimedOut,
    NoUiAttached,
    /// The engine asked recently and was not approved, so it does not ask again yet.
    CoolingDown,
}

/// Outcome of asking the Zinc desktop UI to approve a one-time client pairing request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientPairingDecision {
    Approved(String),
    Denied,
    TimedOut,
    NoUiAttached,
    Busy,
    /// The engine asked recently and was not approved, so it does not ask again yet.
    CoolingDown,
}

/// Thread-safe UI selection, reveal, plugin MCP bridge and citation engine state shared between
/// GPUI, the `23119` connector server, and the `23120` API server.
pub struct UiSelectionState {
    inner: Mutex<UiSelectionSnapshot>,
    connector_state: ConnectorState,
    plugin_mcp_bridge: Mutex<Option<Arc<dyn PluginMcpBridge>>>,
    #[cfg(not(target_arch = "wasm32"))]
    page_resolver: Mutex<Option<Arc<dyn crate::mcp_add::PageResolver>>>,
    /// Where to look for the PDF that a browser save could not download itself.
    #[cfg(not(target_arch = "wasm32"))]
    fulltext_settings: Mutex<FullTextSettings>,
    translator_status: Mutex<TranslatorStatusSnapshot>,
    /// Live resolved Desktop theme JSON exposed via `GET /api/ui/theme` so browser UIs match.
    ui_theme: Mutex<Option<Value>>,
    /// Better BibTeX selection, style and clipboard hints from the window.
    pub(crate) bbt_hints: Mutex<crate::bbt_service::BbtUiHints>,
    /// Per-user local API access token required on `/api` writes, `/mcp`, and `/api/browser/db`.
    access_token: Mutex<String>,
    /// See [`Self::chat_key`].
    #[cfg(not(target_arch = "wasm32"))]
    chat_key: std::sync::OnceLock<String>,
    /// Where the "Other AI apps" switch is saved. Tests set their own file.
    #[cfg(not(target_arch = "wasm32"))]
    ai_settings_file: std::sync::OnceLock<PathBuf>,
    /// The one open question to the person, see `prompts.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    prompts: PromptGate,
    #[cfg(not(target_arch = "wasm32"))]
    local_api_keys: zn_engine_ctl::local_api_keys::LocalApiKeys,
    /// Whether Zotero 10 Local API endpoints (`/api/users/...`, `/api/groups/...`) are enabled.
    zotero_local_api_enabled: AtomicBool,
    /// What the servers sharing this state are doing, for the on-demand engine's idle exit.
    #[cfg(not(target_arch = "wasm32"))]
    activity: Arc<zn_engine_ctl::engine_activity::EngineActivity>,
    /// Whether this server belongs to the headless background daemon (vs. interactive app).
    is_daemon: AtomicBool,
    /// Set by `POST /api/internal/handoff` when an interactive app asks the daemon to yield ports.
    handoff_requested: AtomicBool,
    /// Set by `POST /api/internal/open-cite-picker` when `zinc-gpui --cite-picker` wakes a running GUI app.
    open_cite_picker_requested: AtomicBool,
    /// Set by `POST /api/internal/show-window` when a second launch asks for this window.
    show_window_requested: AtomicBool,
    /// `zinc://` links that later starts of Zinc handed over with `POST /api/internal/show-window`.
    links_to_open: Mutex<Vec<String>>,
    /// Set by `POST /api/translators/sync` when the browser extension or local client requests
    /// an optional Zotero translator sync on Desktop.
    translator_sync_requested: AtomicBool,
    /// Set by `POST /api/add/url` when a saved URL falls back to sparse generic `webpage` metadata.
    sparse_webpage_saved: AtomicBool,
    /// One citation engine for both servers, normally the app's own (see
    /// [`Self::set_cite_runtime`]), so a single citeproc worker is started and kept warm.
    #[cfg(not(target_arch = "wasm32"))]
    cite_runtime: std::sync::OnceLock<Arc<CiteRuntime>>,
    /// See [`Self::set_self_writes`].
    #[cfg(not(target_arch = "wasm32"))]
    self_writes: Mutex<Option<crate::DbSelfWriteState>>,
}

impl std::fmt::Debug for UiSelectionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiSelectionState")
            .field("snapshot", &self.snapshot())
            .field(
                "has_plugin_mcp_bridge",
                &self
                    .plugin_mcp_bridge
                    .lock()
                    .map(|g| g.is_some())
                    .unwrap_or(false),
            )
            .field("translator_status", &self.translator_status())
            .field("zotero_local_api_enabled", &self.zotero_local_api_enabled())
            .field("is_daemon", &self.is_daemon())
            .field("handoff_requested", &self.handoff_requested())
            .finish()
    }
}

impl Default for UiSelectionState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(UiSelectionSnapshot::default()),
            connector_state: ConnectorState::default(),
            plugin_mcp_bridge: Mutex::new(None),
            #[cfg(not(target_arch = "wasm32"))]
            page_resolver: Mutex::new(None),
            #[cfg(not(target_arch = "wasm32"))]
            fulltext_settings: Mutex::new(FullTextSettings::default()),
            translator_status: Mutex::new(TranslatorStatusSnapshot::default()),
            ui_theme: Mutex::new(None),
            bbt_hints: Mutex::new(crate::bbt_service::BbtUiHints::default()),
            access_token: Mutex::new(zn_engine_ctl::local_auth::resolve_server_token()),
            #[cfg(not(target_arch = "wasm32"))]
            chat_key: std::sync::OnceLock::new(),
            #[cfg(not(target_arch = "wasm32"))]
            ai_settings_file: std::sync::OnceLock::new(),
            #[cfg(not(target_arch = "wasm32"))]
            prompts: PromptGate::default(),
            #[cfg(not(target_arch = "wasm32"))]
            local_api_keys: Default::default(),
            zotero_local_api_enabled: AtomicBool::new(true),
            #[cfg(not(target_arch = "wasm32"))]
            activity: Arc::default(),
            is_daemon: AtomicBool::new(false),
            handoff_requested: AtomicBool::new(false),
            open_cite_picker_requested: AtomicBool::new(false),
            show_window_requested: AtomicBool::new(false),
            links_to_open: Mutex::default(),
            translator_sync_requested: AtomicBool::new(false),
            sparse_webpage_saved: AtomicBool::new(false),
            #[cfg(not(target_arch = "wasm32"))]
            cite_runtime: std::sync::OnceLock::new(),
            #[cfg(not(target_arch = "wasm32"))]
            self_writes: Mutex::default(),
        }
    }
}

impl UiSelectionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current per-user local API access token required on `/api` writes, `/mcp`, and `/api/browser/db`.
    pub fn access_token(&self) -> String {
        self.access_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces the active local API access token (used for tests or manual token rotation).
    pub fn set_access_token(&self, token: impl Into<String>) {
        let mut guard = self.access_token.lock().unwrap_or_else(|e| e.into_inner());
        *guard = token.into();
    }

    /// Verifies a caller-supplied bearer token in constant time.
    pub fn verify_access_token(&self, candidate: &str) -> bool {
        let expected = self.access_token.lock().unwrap_or_else(|e| e.into_inner());
        zn_engine_ctl::local_auth::verify_token(&expected, candidate)
    }

    /// Key of AI Chat for `/mcp`, and for nothing else. It is made when the chat first needs it,
    /// is never written down and ends with the program. With it the chat keeps its tools while the
    /// "Other AI apps" switch is off. Empty (and never accepted) if the system has no random numbers.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn chat_key(&self) -> String {
        self.chat_key
            .get_or_init(|| {
                zn_engine_ctl::local_auth::generate_token().unwrap_or_else(|err| {
                    log::error!("zn-services: AI Chat has no tools: {err:#}");
                    String::new()
                })
            })
            .clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn verify_chat_key(&self, candidate: &str) -> bool {
        self.chat_key
            .get()
            .is_some_and(|key| zn_engine_ctl::local_auth::verify_token(key, candidate))
    }

    /// May AI apps other than Zinc's own chat use `/mcp`? Read from the settings file each time,
    /// so the switch counts at once, also in the background service and in other open windows.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn other_ai_apps_allowed(&self) -> bool {
        zn_engine_ctl::ai_apps::allowed_in(
            self.ai_settings_file
                .get_or_init(zn_engine_ctl::ai_apps::settings_file_path),
        )
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn set_ai_settings_file(&self, file: PathBuf) {
        self.ai_settings_file.set(file).expect("set before the first request");
    }

    /// The question that waits for the person, for the window to show. Calling this tells the
    /// servers that there is a window.
    pub fn poll_pending_prompt(&self) -> Option<PendingPrompt> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.prompts.poll()
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Answers the question `id`. `false` when it no longer waits.
    pub fn answer_pending_prompt(&self, id: &str, answer: PromptAnswer) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.prompts.resolve(id, answer)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (id, answer);
            false
        }
    }

    /// The keys with which other programs change the library over Zotero's local API.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn local_api_keys(&self) -> &zn_engine_ctl::local_api_keys::LocalApiKeys {
        &self.local_api_keys
    }

    /// Asks the running Zinc desktop UI to confirm opening an executable or script attachment.
    pub fn request_program_open_confirmation(
        &self,
        attachment_key: &str,
        title: &str,
        path: &str,
    ) -> ProgramOpenDecision {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.prompts.ask(|id| {
                PendingPrompt::ProgramOpen(PendingProgramOpen {
                    id,
                    attachment_key: attachment_key.to_owned(),
                    title: title.to_owned(),
                    path: path.to_owned(),
                })
            }) {
                PromptOutcome::Approved { .. } => ProgramOpenDecision::Approved,
                PromptOutcome::Denied => ProgramOpenDecision::Denied,
                PromptOutcome::TimedOut | PromptOutcome::Busy => ProgramOpenDecision::TimedOut,
                PromptOutcome::NoUiAttached => ProgramOpenDecision::NoUiAttached,
                PromptOutcome::CoolingDown(_) => ProgramOpenDecision::CoolingDown,
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (attachment_key, title, path);
            ProgramOpenDecision::NoUiAttached
        }
    }

    /// Asks the running Zinc desktop UI to approve a one-time pairing request (`POST /api/auth/pair`).
    pub fn request_client_pairing(
        &self,
        client_name: &str,
        origin: Option<&str>,
    ) -> ClientPairingDecision {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.prompts.ask(|id| {
                PendingPrompt::ClientPairing(PendingClientPairing {
                    id,
                    client_name: client_name.to_owned(),
                    origin: origin.map(str::to_owned),
                })
            }) {
                PromptOutcome::Approved { .. } => ClientPairingDecision::Approved(self.access_token()),
                PromptOutcome::Denied => ClientPairingDecision::Denied,
                PromptOutcome::TimedOut => ClientPairingDecision::TimedOut,
                PromptOutcome::NoUiAttached => ClientPairingDecision::NoUiAttached,
                PromptOutcome::Busy => ClientPairingDecision::Busy,
                PromptOutcome::CoolingDown(_) => ClientPairingDecision::CoolingDown,
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (client_name, origin);
            ClientPairingDecision::NoUiAttached
        }
    }

    /// Lets the headless engine ask its questions in a window that `wake` opens.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_prompt_windows_with(&self, wake: PromptWake) -> Result<()> {
        self.prompts.open_windows_with(wake)
    }

    /// Ends the open question without an approval, when the servers are about to stop.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn cancel_prompt(&self) {
        self.prompts.cancel();
    }

    /// Updates Desktop's live resolved theme JSON served by `GET /api/ui/theme`.
    pub fn set_ui_theme(&self, theme: Value) {
        let mut guard = self.ui_theme.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(theme);
    }

    /// Returns Desktop's live resolved theme JSON, if published.
    pub fn ui_theme(&self) -> Option<Value> {
        self.ui_theme
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Registers or clears the decoupled plugin MCP bridge served via `POST /mcp`.
    pub fn set_plugin_mcp_bridge(&self, bridge: Option<Arc<dyn PluginMcpBridge>>) {
        let mut guard = self
            .plugin_mcp_bridge
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = bridge;
    }

    /// Shares `runtime` (normally the app's own) with the HTTP servers' citation routes.
    /// Returns `false` if the servers already built or received an engine; that one is kept.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_cite_runtime(&self, runtime: Arc<CiteRuntime>) -> bool {
        self.cite_runtime.set(runtime).is_ok()
    }

    /// The shared citation engine, built on first use when none was set.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cite_runtime(&self) -> &Arc<CiteRuntime> {
        self.cite_runtime.get_or_init(|| Arc::new(CiteRuntime::new()))
    }

    /// Returns the currently registered plugin MCP bridge, if any.
    pub fn plugin_mcp_bridge(&self) -> Option<Arc<dyn PluginMcpBridge>> {
        self.plugin_mcp_bridge
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Registers or clears the decoupled site-translator page resolver used by MCP `add_items`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_page_resolver(&self, resolver: Option<Arc<dyn crate::mcp_add::PageResolver>>) {
        *self
            .page_resolver
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = resolver;
    }

    /// Returns the currently registered site-translator page resolver, if any.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn page_resolver(&self) -> Option<Arc<dyn crate::mcp_add::PageResolver>> {
        self.page_resolver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The PDF sources chosen in Settings, used when a browser save has no PDF of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_fulltext_settings(&self, settings: FullTextSettings) {
        *self
            .fulltext_settings
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = settings;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fulltext_settings(&self) -> FullTextSettings {
        self.fulltext_settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Current live selection snapshot.
    pub fn snapshot(&self) -> UiSelectionSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Borrow the underlying `zn_connector` state synced with this UI selection.
    pub fn connector_state(&self) -> &ConnectorState {
        &self.connector_state
    }

    /// Update active view/collection/item/library state from GPUI.
    pub fn set_from_ui(
        &self,
        kind: &str,
        key: Option<&str>,
        collection_key: Option<&str>,
        library_id: i64,
    ) {
        let normalized_kind = normalize_selection_kind(kind).unwrap_or("library");
        let clean_key = key.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let clean_col = collection_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let connector_sel = to_connector_selection(
            normalized_kind,
            clean_key.as_deref(),
            clean_col.as_deref(),
            library_id.max(1),
        );
        let _ = self.connector_state.set_selection_typed(connector_sel);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.kind = normalized_kind.to_owned();
        guard.key = clean_key;
        guard.collection_key = clean_col;
        guard.library_id = library_id.max(1);
    }

    /// Validate and apply a `POST /api/ui/selection` JSON payload.
    pub fn apply_http_selection(&self, body: &Value) -> std::result::Result<UiSelectionSnapshot, &'static str> {
        let Some(obj) = body.as_object() else {
            return Err("invalid selection");
        };
        let Some(raw_kind) = obj.get("kind").and_then(Value::as_str) else {
            return Err("invalid selection");
        };
        let Some(kind) = normalize_selection_kind(raw_kind) else {
            return Err("invalid selection");
        };

        let raw_key = obj
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_col = obj
            .get("collectionKey")
            .or_else(|| obj.get("collection_key"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (key, collection_key) = match kind {
            "collection" => {
                let col = raw_col.or(raw_key).ok_or("invalid selection")?;
                if !is_valid_key_token(col) {
                    return Err("invalid selection");
                }
                let k = raw_key.unwrap_or(col);
                if !is_valid_key_token(k) {
                    return Err("invalid selection");
                }
                (Some(k.to_owned()), Some(col.to_owned()))
            }
            "search" => {
                let k = raw_key.ok_or("invalid selection")?;
                if !is_valid_key_token(k) {
                    return Err("invalid selection");
                }
                (Some(k.to_owned()), None)
            }
            _ => {
                if let Some(k) = raw_key {
                    if !is_valid_key_token(k) {
                        return Err("invalid selection");
                    }
                }
                if let Some(c) = raw_col {
                    if !is_valid_key_token(c) {
                        return Err("invalid selection");
                    }
                }
                (raw_key.map(str::to_owned), raw_col.map(str::to_owned))
            }
        };

        let next_lib = obj
            .get("libraryId")
            .or_else(|| obj.get("library_id"))
            .and_then(Value::as_i64)
            .filter(|&n| n >= 1);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let connector_sel = to_connector_selection(
            kind,
            key.as_deref(),
            collection_key.as_deref(),
            next_lib.unwrap_or(guard.library_id),
        );
        let _ = self.connector_state.set_selection_typed(connector_sel);

        guard.kind = kind.to_owned();
        guard.key = key;
        guard.collection_key = collection_key;
        if let Some(lib_id) = next_lib {
            guard.library_id = lib_id;
        }
        guard.rev = self.connector_state.get_rev().max(guard.rev);
        Ok(guard.clone())
    }

    /// Record a `POST /api/ui/reveal` event, advancing `reveal_seq` and `rev`.
    pub fn record_reveal(&self, key: &str, title: &str, open: Option<RevealOpen>) -> (u64, u64) {
        let req = self.connector_state.request_reveal(key, title, open);
        let rev = self.connector_state.get_rev();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.reveal_seq = req.seq;
        guard.rev = rev;
        (rev, req.seq)
    }

    /// The app's own-write leases, so that a browser save does not look like another program's
    /// change to its file watcher.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_self_writes(&self, state: crate::DbSelfWriteState) {
        *self.self_writes.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn begin_self_write(&self) -> Option<crate::DbSelfWriteGuard> {
        let state = self.self_writes.lock().unwrap_or_else(|e| e.into_inner());
        state.as_ref().map(crate::DbSelfWriteState::begin)
    }

    /// Runs `call`, a call of an assistant. A change that it makes counts like one of a plugin: the app loads the list
    /// again, and does not take it for a change by another program.
    #[cfg(not(target_arch = "wasm32"))]
    fn count_change<B: SqlBackend + ?Sized, T>(&self, db: &B, call: impl FnOnce(&B) -> T) -> T {
        let writes = {
            let state = self.self_writes.lock().unwrap_or_else(|e| e.into_inner());
            state.as_ref().map(crate::DbSelfWriteState::plugin_writes)
        };
        let mut write = writes.as_deref().map(LibraryWrite::begin);
        LibraryWrite::watch(write.as_mut(), db, call)
    }

    /// Bump the shared revision counter (e.g. after `/connector/saveItems`).
    pub fn bump_rev(&self) -> u64 {
        let rev = self.connector_state.bump_rev();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.rev = rev;
        rev
    }

    /// Enable or disable the Zotero 10 Local API endpoints.
    pub fn set_zotero_local_api_enabled(&self, enabled: bool) {
        self.zotero_local_api_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Whether the Zotero 10 Local API endpoints are enabled (default: `true`).
    pub fn zotero_local_api_enabled(&self) -> bool {
        self.zotero_local_api_enabled.load(Ordering::Relaxed)
    }

    /// Mark whether this server belongs to the headless background daemon (default: `false`).
    pub fn set_is_daemon(&self, is_daemon: bool) {
        self.is_daemon.store(is_daemon, Ordering::Relaxed);
    }

    /// Whether this server belongs to the headless background daemon.
    pub fn is_daemon(&self) -> bool {
        self.is_daemon.load(Ordering::Relaxed)
    }

    /// What the servers sharing this state are doing.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn activity(&self) -> &Arc<zn_engine_ctl::engine_activity::EngineActivity> {
        &self.activity
    }

    /// Record a port-handoff request from an interactive Zinc app instance.
    pub fn request_handoff(&self) {
        self.handoff_requested.store(true, Ordering::SeqCst);
    }

    /// Returns `true` once a daemon handoff has been requested via `POST /api/internal/handoff`.
    pub fn handoff_requested(&self) -> bool {
        self.handoff_requested.load(Ordering::SeqCst)
    }

    /// Record a request from `zinc-gpui --cite-picker` to open the Universal floating citation picker.
    pub fn request_open_cite_picker(&self) {
        self.open_cite_picker_requested.store(true, Ordering::SeqCst);
    }

    /// Consume a pending request to open the Universal floating citation picker.
    pub fn take_open_cite_picker_requested(&self) -> bool {
        self.open_cite_picker_requested.swap(false, Ordering::SeqCst)
    }

    /// Record a request from a second launch to bring the window to the front.
    pub fn request_show_window(&self) {
        self.show_window_requested.store(true, Ordering::SeqCst);
    }

    /// Consume a pending request to show the window.
    pub fn take_show_window_requested(&self) -> bool {
        self.show_window_requested.swap(false, Ordering::SeqCst)
    }

    /// Keep a `zinc://` link for the window to open.
    pub fn request_open_link(&self, link: &str) {
        if let Ok(mut links) = self.links_to_open.lock() {
            links.push(link.to_owned());
        }
    }

    /// Consume the links waiting for the window.
    pub fn take_links_to_open(&self) -> Vec<String> {
        self.links_to_open
            .lock()
            .map(|mut links| std::mem::take(&mut *links))
            .unwrap_or_default()
    }

    /// Update the live optional Zotero translators status snapshot served by
    /// `GET /api/translators/status`.
    pub fn set_translator_status(&self, status: TranslatorStatusSnapshot) {
        let mut guard = self
            .translator_status
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = status;
    }

    /// Current snapshot of Desktop's optional Zotero translators status.
    pub fn translator_status(&self) -> TranslatorStatusSnapshot {
        self.translator_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Record a `POST /api/translators/sync` request from a local client or browser extension.
    pub fn request_translator_sync(&self) {
        self.translator_sync_requested.store(true, Ordering::SeqCst);
    }

    /// Consume a pending `POST /api/translators/sync` request.
    pub fn take_translator_sync_requested(&self) -> bool {
        self.translator_sync_requested.swap(false, Ordering::SeqCst)
    }

    /// Record that `POST /api/add/url` saved a sparse generic `webpage` item.
    pub fn notify_sparse_webpage_saved(&self) {
        self.sparse_webpage_saved.store(true, Ordering::SeqCst);
    }

    /// Consume a pending sparse-webpage notification from `POST /api/add/url`.
    pub fn take_sparse_webpage_saved(&self) -> bool {
        self.sparse_webpage_saved.swap(false, Ordering::SeqCst)
    }
}

fn normalize_selection_kind(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "library" => Some("library"),
        "unfiled" => Some("unfiled"),
        "trash" => Some("trash"),
        "collection" => Some("collection"),
        "search" => Some("search"),
        "publications" => Some("publications"),
        "duplicates" => Some("duplicates"),
        _ => None,
    }
}

fn to_connector_selection(
    kind: &str,
    key: Option<&str>,
    collection_key: Option<&str>,
    library_id: i64,
) -> UiSelection {
    let (kind, key) = match kind {
        "collection" => (SelectionKind::Collection, collection_key.or(key)),
        "search" => (SelectionKind::Search, key),
        "unfiled" => (SelectionKind::Unfiled, None),
        "trash" => (SelectionKind::Trash, None),
        _ => (SelectionKind::Library, None),
    };
    let key = key.filter(|k| is_valid_key_token(k)).map(str::to_owned);
    let needs_key = matches!(kind, SelectionKind::Collection | SelectionKind::Search);
    UiSelection {
        kind: if needs_key && key.is_none() { SelectionKind::Library } else { kind },
        key,
        library_id: Some(library_id),
    }
}

/// Request from Word, browser extension, or external tool to reveal/select an item in GPUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevealRequest {
    pub item_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_attachment: Option<String>,
}

/// Events produced by the local HTTP server for the GPUI UI thread to poll via `drain_events()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConnectorEvent {
    /// One or more items were saved via `POST /connector/saveItems`.
    ItemsSaved {
        keys: Vec<String>,
        titles: Vec<String>,
        raw_items: Vec<Value>,
    },
    /// A successful browser save reported a library proxy and its publisher host.
    ProxyDetected { scheme: String, host: String },
    /// A later request of a browser save changed the saved items: a PDF or snapshot was attached,
    /// or tags or the collection were set.
    SavedItemsUpdated,
    /// An external tool requested revealing/opening an item via `POST /api/ui/reveal`.
    Reveal(RevealRequest),
    /// `POST /api/add/url` or `POST /api/add/file` stored these PDF attachments; the desktop
    /// card view renders their page-1 thumbnails ahead of time.
    PdfThumbPrewarm { att_keys: Vec<String> },
}

/// Configuration for [`ConnectorServerHandle::start`].
#[derive(Debug, Clone)]
pub struct ConnectorServerConfig {
    /// Preferred loopback port (default: `23119`; pass `0` for an OS-assigned ephemeral port).
    pub port: u16,
    /// When `port != 0` is busy, automatically bind `127.0.0.1:0` instead of failing startup.
    pub fallback_ephemeral: bool,
    /// When `port != 0` was initially busy and we fell back to an ephemeral port, keep retrying
    /// in the background until `port` becomes available.
    pub retry_preferred: bool,
    /// Optional SQLite database path. When `None` or `":memory:"`, uses an in-memory Zinc DB.
    pub db_path: Option<String>,
}

impl Default for ConnectorServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_CONNECTOR_PORT,
            fallback_ephemeral: true,
            retry_preferred: true,
            db_path: None,
        }
    }
}

/// One listening socket and the HTTP server that accepts from it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Listening {
    server: Arc<HttpServer>,
    /// A second handle to the server's socket, taken when it stops accepting.
    socket: Mutex<Option<std::net::TcpListener>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Listening {
    /// Listens on `127.0.0.1:<port>`, on the socket the supervisor passed for it if there is one.
    fn on(port: u16) -> Result<Self> {
        let socket = zn_engine_ctl::listen_sockets::listen_on(port)?;
        let copy = socket.try_clone()?;
        Ok(Self {
            server: Arc::new(HttpServer::new(socket)?),
            socket: Mutex::new(Some(copy)),
        })
    }

    fn port(&self) -> u16 {
        self.server.port()
    }

    /// Stops accepting connections. Those made before are served. With `keep`, returns the
    /// socket, still listening: later clients stay in its queue for whoever accepts from it next.
    /// Otherwise the port closes as soon as the queue is empty.
    fn stop_accepting(&self, keep: bool) -> Option<std::net::TcpListener> {
        let socket = self
            .socket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()?;
        // Without this handle the port closes the moment the server's own is gone, so hardly any
        // client can get into a queue that nobody reads any more.
        let kept = keep.then_some(socket);
        self.server.drain();
        kept
    }

    /// Closes the port and every connection that has no request being answered.
    fn stop(&self) {
        drop(self.socket.lock().unwrap_or_else(|e| e.into_inner()).take());
        self.server.stop();
    }
}

/// Running handle to Zinc's in-process background HTTP server.
///
/// Dropping the handle signals shutdown, unblocks the listener loop, and joins the worker thread.
#[cfg(not(target_arch = "wasm32"))]
pub struct ConnectorServerHandle {
    live_port: Arc<AtomicU16>,
    preferred_port: u16,
    db_path: Option<String>,
    stop: Arc<AtomicBool>,
    /// Finish what was accepted, then end; see [`Self::begin_drain`].
    draining: Arc<AtomicBool>,
    listening: Arc<Listening>,
    retry_listening: Arc<Mutex<Option<Arc<Listening>>>>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    thread: Option<JoinHandle<()>>,
    retry_thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ConnectorServerHandle {
    /// Start the local HTTP server on `127.0.0.1:<cfg.port>` (falling back to an ephemeral port
    /// when `cfg.fallback_ephemeral` is true and the preferred port is occupied).
    pub fn start(cfg: ConnectorServerConfig) -> Result<Self> {
        Self::start_with_shared(
            cfg,
            Arc::new(Mutex::new(Vec::<ConnectorEvent>::new())),
            Arc::new(UiSelectionState::new()),
            Arc::new(SessionManager::new()),
        )
    }

    /// Start a local HTTP server listener sharing an existing event queue, UI selection state,
    /// and connector session manager (used for dual-port `23119` + `23120` binding).
    pub fn start_with_shared(
        cfg: ConnectorServerConfig,
        events: Arc<Mutex<Vec<ConnectorEvent>>>,
        ui_selection: Arc<UiSelectionState>,
        sessions: Arc<SessionManager>,
    ) -> Result<Self> {
        let listening = match Listening::on(cfg.port) {
            Ok(listening) => listening,
            Err(primary_err) => {
                if cfg.fallback_ephemeral && cfg.port != 0 {
                    log::warn!(
                        "zn-services: port {} busy ({}); falling back to ephemeral loopback port",
                        cfg.port,
                        primary_err
                    );
                    Listening::on(0).context("failed to bind fallback HTTP server")?
                } else {
                    return Err(anyhow::anyhow!(
                        "failed to bind local HTTP server on 127.0.0.1:{}: {}",
                        cfg.port,
                        primary_err
                    ));
                }
            }
        };

        let port = listening.port();
        let live_port = Arc::new(AtomicU16::new(port));
        let preferred_port = cfg.port;
        let listening = Arc::new(listening);
        let retry_listening: Arc<Mutex<Option<Arc<Listening>>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let draining = Arc::new(AtomicBool::new(false));

        let worker_listening = Arc::clone(&listening);
        let worker_events = Arc::clone(&events);
        let worker_ui = Arc::clone(&ui_selection);
        let worker_sessions = Arc::clone(&sessions);
        let worker_db_path = cfg.db_path.clone();

        let thread = thread::Builder::new()
            .name(format!("zn-connector-http-{port}"))
            .spawn(move || {
                native_impl::run_server_loop(
                    worker_listening,
                    worker_events,
                    worker_ui,
                    worker_sessions,
                    worker_db_path,
                );
            })
            .context("failed to spawn zn-services HTTP server thread")?;

        let retry_thread = if cfg.retry_preferred && cfg.port != 0 && port != cfg.port {
            Some(native_impl::connector_security::retry_connector_port(
                cfg.port,
                Arc::clone(&live_port),
                Arc::clone(&retry_listening),
                Arc::clone(&stop),
                Arc::clone(&draining),
                Arc::clone(&events),
                Arc::clone(&ui_selection),
                Arc::clone(&sessions),
                cfg.db_path.clone(),
            ))
        } else {
            None
        };

        Ok(Self {
            live_port,
            preferred_port,
            db_path: cfg.db_path,
            stop,
            draining,
            listening,
            retry_listening,
            events,
            ui_selection,
            thread: Some(thread),
            retry_thread,
        })
    }

    /// The bound TCP port on `127.0.0.1` (updates dynamically once the retry thread acquires the
    /// preferred port).
    pub fn port(&self) -> u16 {
        self.live_port.load(Ordering::Relaxed)
    }

    /// The preferred TCP port requested at startup (`0` for ephemeral).
    pub fn preferred_port(&self) -> u16 {
        self.preferred_port
    }

    /// True when a non-zero preferred port was requested and is currently bound.
    pub fn is_on_preferred_port(&self) -> bool {
        self.preferred_port != 0 && self.port() == self.preferred_port
    }

    /// Base URL such as `http://127.0.0.1:23119`.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    /// Configured database path, if file-backed.
    pub fn db_path(&self) -> Option<&str> {
        self.db_path.as_deref()
    }

    /// Shared live UI selection state.
    pub fn ui_selection(&self) -> &Arc<UiSelectionState> {
        &self.ui_selection
    }

    /// Per-user access token required for protected local API routes and `/mcp`.
    pub fn access_token(&self) -> String {
        self.ui_selection.access_token()
    }

    /// See [`UiSelectionState::poll_pending_prompt`].
    pub fn poll_pending_prompt(&self) -> Option<PendingPrompt> {
        self.ui_selection.poll_pending_prompt()
    }

    /// See [`UiSelectionState::answer_pending_prompt`].
    pub fn answer_pending_prompt(&self, id: &str, answer: PromptAnswer) -> bool {
        self.ui_selection.answer_pending_prompt(id, answer)
    }

    /// Registers or clears the plugin MCP bridge served on this server's `/mcp` endpoint.
    pub fn set_plugin_mcp_bridge(&self, bridge: Option<Arc<dyn PluginMcpBridge>>) {
        self.ui_selection.set_plugin_mcp_bridge(bridge);
    }

    /// Update Desktop's live theme snapshot served by `GET /api/ui/theme`.
    pub fn set_ui_theme(&self, theme: Value) {
        self.ui_selection.set_ui_theme(theme);
    }

    /// Update the live optional Zotero translators status served by `GET /api/translators/status`.
    pub fn set_translator_status(&self, status: TranslatorStatusSnapshot) {
        self.ui_selection.set_translator_status(status);
    }

    /// Current optional Zotero translators status snapshot.
    pub fn translator_status(&self) -> TranslatorStatusSnapshot {
        self.ui_selection.translator_status()
    }

    /// Consume a pending `POST /api/translators/sync` request.
    pub fn take_translator_sync_requested(&self) -> bool {
        self.ui_selection.take_translator_sync_requested()
    }

    /// Consume a pending sparse-webpage save signal from `POST /api/add/url`.
    pub fn take_sparse_webpage_saved(&self) -> bool {
        self.ui_selection.take_sparse_webpage_saved()
    }

    /// True while the background thread has not been stopped.
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.thread.is_some()
    }

    /// Number of queued events waiting to be drained by the UI.
    pub fn pending_events(&self) -> usize {
        self.events.lock().map(|q| q.len()).unwrap_or(0)
    }

    /// Drain all pending connector/reveal events accumulated since the last poll.
    pub fn drain_events(&self) -> Vec<ConnectorEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Stops accepting connections. Those already accepted are still served; call
    /// [`Self::finish_drain`] to wait for them. Closes the port, or with `keep` returns the
    /// socket of the preferred port, still open, so that clients can wait in its queue.
    pub(crate) fn begin_drain(&self, keep: bool) -> Option<std::net::TcpListener> {
        self.draining.store(true, Ordering::SeqCst);
        let retry = self
            .retry_listening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let main = self.listening.stop_accepting(keep);
        match retry {
            Some(retry) => retry.stop_accepting(keep),
            None => main.filter(|_| self.is_on_preferred_port()),
        }
    }

    /// Waits until every accepted request is answered and the server threads have ended.
    pub(crate) fn finish_drain(&mut self) {
        self.begin_drain(false);
        self.join(native_impl::DRAIN_ENDS_WITHIN);
        self.stop.store(true, Ordering::SeqCst);
    }

    fn join(&mut self, limit: Duration) {
        for handle in [self.thread.take(), self.retry_thread.take()]
            .into_iter()
            .flatten()
        {
            if zn_engine_ctl::listen_sockets::ends_within(&handle, limit) {
                let _ = handle.join();
            } else {
                log::warn!("zn-services: leaving an HTTP server that does not end");
            }
        }
    }

    /// Signal the server thread to exit and wait for it to finish cleanly.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.listening.stop();
        if let Some(retry) = self
            .retry_listening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            retry.stop();
        }
        self.join(native_impl::STOP_ENDS_WITHIN);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ConnectorServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Stub HTTP server handle on `wasm32` where loopback TCP listeners are unavailable.
#[cfg(target_arch = "wasm32")]
pub struct ConnectorServerHandle {
    live_port: Arc<AtomicU16>,
    preferred_port: u16,
    db_path: Option<String>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
}

#[cfg(target_arch = "wasm32")]
impl ConnectorServerHandle {
    pub fn start(_cfg: ConnectorServerConfig) -> Result<Self> {
        anyhow::bail!("local HTTP connector server is not available on wasm32")
    }

    pub fn start_with_shared(
        _cfg: ConnectorServerConfig,
        _events: Arc<Mutex<Vec<ConnectorEvent>>>,
        _ui_selection: Arc<UiSelectionState>,
        _sessions: Arc<SessionManager>,
    ) -> Result<Self> {
        anyhow::bail!("local HTTP connector server is not available on wasm32")
    }

    pub fn port(&self) -> u16 {
        self.live_port.load(Ordering::Relaxed)
    }

    pub fn preferred_port(&self) -> u16 {
        self.preferred_port
    }

    pub fn is_on_preferred_port(&self) -> bool {
        self.preferred_port != 0 && self.port() == self.preferred_port
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    pub fn db_path(&self) -> Option<&str> {
        self.db_path.as_deref()
    }

    pub fn ui_selection(&self) -> &Arc<UiSelectionState> {
        &self.ui_selection
    }

    pub fn access_token(&self) -> String {
        self.ui_selection.access_token()
    }

    /// See [`UiSelectionState::poll_pending_prompt`].
    pub fn poll_pending_prompt(&self) -> Option<PendingPrompt> {
        self.ui_selection.poll_pending_prompt()
    }

    /// See [`UiSelectionState::answer_pending_prompt`].
    pub fn answer_pending_prompt(&self, id: &str, answer: PromptAnswer) -> bool {
        self.ui_selection.answer_pending_prompt(id, answer)
    }

    pub fn set_plugin_mcp_bridge(&self, bridge: Option<Arc<dyn PluginMcpBridge>>) {
        self.ui_selection.set_plugin_mcp_bridge(bridge);
    }

    pub fn set_ui_theme(&self, theme: Value) {
        self.ui_selection.set_ui_theme(theme);
    }

    pub fn set_translator_status(&self, status: TranslatorStatusSnapshot) {
        self.ui_selection.set_translator_status(status);
    }

    pub fn translator_status(&self) -> TranslatorStatusSnapshot {
        self.ui_selection.translator_status()
    }

    pub fn take_translator_sync_requested(&self) -> bool {
        self.ui_selection.take_translator_sync_requested()
    }

    pub fn take_sparse_webpage_saved(&self) -> bool {
        self.ui_selection.take_sparse_webpage_saved()
    }

    pub fn is_running(&self) -> bool {
        false
    }

    pub fn pending_events(&self) -> usize {
        self.events.lock().map(|q| q.len()).unwrap_or(0)
    }

    pub fn drain_events(&self) -> Vec<ConnectorEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    pub fn stop(&mut self) {}
}

#[cfg(target_arch = "wasm32")]
impl Drop for ConnectorServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

impl crate::ServicesManager {
    /// Registers or clears a decoupled [`PluginMcpBridge`] so both `:23119/mcp` and `:23120/mcp`
    /// append exposed plugin MCP tools (`<short>__<name>`) to `tools/list` and route `tools/call`
    /// straight to the plugin host runtime.
    pub fn set_plugin_mcp_bridge(&self, bridge: Option<Arc<dyn PluginMcpBridge>>) {
        self.ui_selection.set_plugin_mcp_bridge(bridge);
    }

    /// Shares the app's citation engine with both local servers' `/api/cite/format`, so they
    /// reuse its warm citeproc worker instead of each starting their own. Call before the
    /// servers format their first citation; returns `false` if they already have an engine.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_cite_runtime(&self, runtime: Arc<CiteRuntime>) -> bool {
        self.ui_selection.set_cite_runtime(runtime)
    }

    /// Returns the currently registered [`PluginMcpBridge`], if any.
    pub fn plugin_mcp_bridge(&self) -> Option<Arc<dyn PluginMcpBridge>> {
        self.ui_selection.plugin_mcp_bridge()
    }

    /// Registers or clears the site-translator page resolver used by MCP `add_items`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_page_resolver(&self, resolver: Option<Arc<dyn crate::mcp_add::PageResolver>>) {
        self.ui_selection.set_page_resolver(resolver);
    }

    /// The PDF sources chosen in Settings, used when a browser save has no PDF of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_fulltext_settings(&self, settings: FullTextSettings) {
        self.ui_selection.set_fulltext_settings(settings);
    }

    /// Updates Desktop's live theme snapshot exposed via `GET /api/ui/theme`.
    pub fn set_ui_theme(&self, theme: Value) {
        self.ui_selection.set_ui_theme(theme);
    }

    /// Updates Desktop's live optional Zotero translators status snapshot exposed via
    /// `GET /api/translators/status`.
    pub fn set_translator_status(&self, status: TranslatorStatusSnapshot) {
        self.ui_selection.set_translator_status(status);
    }

    /// Returns Desktop's current optional Zotero translators status snapshot.
    pub fn translator_status(&self) -> TranslatorStatusSnapshot {
        self.ui_selection.translator_status()
    }

    /// Consumes a pending `POST /api/translators/sync` request from a local client.
    pub fn take_translator_sync_requested(&self) -> bool {
        self.ui_selection.take_translator_sync_requested()
    }

    /// Consumes a pending sparse-webpage save signal from `POST /api/add/url`.
    pub fn take_sparse_webpage_saved(&self) -> bool {
        self.ui_selection.take_sparse_webpage_saved()
    }

    /// Current per-user local API access token required for `/api` writes, `/mcp`, and `/api/browser/db`.
    pub fn access_token(&self) -> String {
        self.ui_selection.access_token()
    }

    /// See [`UiSelectionState::poll_pending_prompt`].
    pub fn poll_pending_prompt(&self) -> Option<PendingPrompt> {
        self.ui_selection.poll_pending_prompt()
    }

    /// See [`UiSelectionState::answer_pending_prompt`].
    pub fn answer_pending_prompt(&self, id: &str, answer: PromptAnswer) -> bool {
        self.ui_selection.answer_pending_prompt(id, answer)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod library_changes;
#[cfg(not(target_arch = "wasm32"))]
mod prompts;
#[cfg(not(target_arch = "wasm32"))]
pub use prompts::PromptWake;
#[cfg(not(target_arch = "wasm32"))]
use prompts::{PromptGate, PromptOutcome};

#[cfg(not(target_arch = "wasm32"))]
mod native_impl {
    use super::*;
    use std::sync::mpsc;
    pub(super) mod connector_security;
    mod pdf_resolver;
    mod reader_access;
    #[cfg(test)]
    mod reveal_tests;

fn open_server_db(db_path: Option<&str>) -> Option<RusqliteBackend> {
    match db_path {
        Some(path) if !path.trim().is_empty() && path != ":memory:" => {
            // Multiple local listeners (:23120, :23119, :23116) open the same SQLite file
            // concurrently at daemon/app startup; retry briefly on transient SQLITE_BUSY /
            // schema-initialization lock contention rather than silently falling back to :memory:.
            let mut last_err = None;
            for attempt in 0..6u64 {
                match RusqliteBackend::open_library(path) {
                    Ok(db) => return Some(db),
                    Err(e) => {
                        last_err = Some(e);
                        std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
                    }
                }
            }
            if let Some(e) = last_err {
                log::error!("zn-services: failed to open SQLite library at {path} after retries: {e}");
            }
            RusqliteBackend::open_library(":memory:").ok()
        }
        _ => RusqliteBackend::open_library(":memory:").ok(),
    }
}

/// Worker threads that answer read-only requests, each on its own SQLite reader connection.
const READ_WORKERS: usize = 4;
/// Requests queued per lane before the server answers `503 Retry-After` instead of waiting.
const READ_QUEUE: usize = 64;
const WRITE_QUEUE: usize = 32;
/// A body this small comes with its request, so receiving it takes no upload slot.
const BUFFERED_BODY_BYTES: u64 = 1024;
/// Larger bodies being received at once; further ones are answered `503`.
const MAX_UPLOADS: usize = 16;
/// How long a stopping server waits for its workers.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// More than a draining server takes with all of its limits (`http_server.rs`) and its workers.
pub(super) const DRAIN_ENDS_WITHIN: Duration = Duration::from_secs(320);
/// The same for a server that stops at once.
pub(super) const STOP_ENDS_WITHIN: Duration = Duration::from_secs(10);

/// Which worker pool and SQLite connection serves a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    /// Read-only endpoints (and ones that never touch the library) on a worker's own reader.
    Read,
    /// `GET /api/ui/selection` reports `PRAGMA data_version`, which is counted per connection,
    /// so every worker asks the same shared reader to keep the value consistent.
    Selection,
    /// `POST /connector/document/respond`, which waits while a person uses a dialog: its own
    /// worker and connection, so nothing else waits with it.
    Dialog,
    /// Everything else, serialized through the single writer connection.
    Write,
}

/// Picks the lane from the method and raw request target, before the body is read.
///
/// Only endpoints that never write may leave the writer lane: a slow `/api/add/url` fetch or a
/// snapshot export must not stall `/connector/ping`, library reads or the UI selection poll.
fn classify_lane(method: &str, raw_url: &str) -> Lane {
    let path = raw_url.split(['?', '#']).next().unwrap_or(raw_url);
    let is_get = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");

    if method.eq_ignore_ascii_case("OPTIONS")
        || path == "/connector/ping"
        || path == "/api/ui/theme"
        || path.starts_with("/api/internal/")
        || path.starts_with("/api/translators/")
    {
        return Lane::Read;
    }
    if path == "/api/ui/selection" {
        // POST only updates in-memory state; other methods answer 405 without the library.
        return if is_get { Lane::Selection } else { Lane::Read };
    }
    if !is_get
        && (path == "/connector/document/respond"
            || path == "/api/auth/pair"
            || (path.starts_with("/api/attachments/") && path.ends_with("/open-external")))
    {
        return Lane::Dialog;
    }
    if is_get {
        let single_item = path
            .strip_prefix("/api/items/")
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'));
        if single_item
            || path.starts_with("/reader/")
            || matches!(
                path,
                "/api/collections" | "/api/items" | "/api/items/lookup" | "/api/browser/db"
            )
        {
            return Lane::Read;
        }
    }
    Lane::Write
}

/// State shared by the connections and every worker of one listener.
struct ServerShared {
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    db_path: Option<String>,
    /// The single writer: every mutating request runs under this lock.
    writer: Mutex<RusqliteBackend>,
    /// Shared reader for [`Lane::Selection`]; `None` for in-memory libraries.
    selection_reader: Option<Mutex<RusqliteBackend>>,
    /// File path the workers open their readers on; `None` for in-memory libraries, where reads
    /// share the writer connection.
    reader_path: Option<String>,
    /// Ensures at most one `add_items` lookup runs at a time per server (no unbounded threads).
    mcp_add_busy: AtomicBool,
    /// Shared in-memory reference-update proposal store for HTTP `/mcp`.
    ref_updates: Arc<crate::mcp_ref_updates::ServiceReferenceUpdater>,
    /// Ensures at most one `find_reference_updates` lookup runs at a time per server.
    mcp_ref_update_busy: AtomicBool,
}

impl ServerShared {
    /// The library's `Zotero-Server-ID`. Waits for the writer only the first time, to make one.
    fn server_id(&self) -> CoreResult<String> {
        if let Some(reader) = &self.selection_reader
            && let Some(id) = crate::api_routes::zotero_local_api::saved_server_id(
                &*lock_ignoring_poison(reader),
            )?
        {
            return Ok(id);
        }
        crate::api_routes::zotero_local_api::server_id(&*lock_ignoring_poison(&self.writer), &self.ui_selection)
    }
}

/// A request on its way to a worker, checked and with its body.
struct Job {
    lane: Lane,
    api: ApiRequest,
    raw_query: Option<String>,
    /// To the connection, which waits.
    answer: mpsc::SyncSender<Response>,
}

/// The senders of the lanes' queues. The workers end when the server has dropped them.
struct Queues {
    read: mpsc::SyncSender<Job>,
    write: mpsc::SyncSender<Job>,
    dialog: mpsc::SyncSender<Job>,
}

/// What every connection of one listener uses. Its methods run on the connection's own thread, so
/// a client that stops sending holds only itself.
struct Front {
    shared: Arc<ServerShared>,
    queues: Queues,
    uploads: AtomicUsize,
}

impl Front {
    fn answer(&self, request: Request<'_>) -> Response {
        let Request {
            method,
            path,
            query: raw_query,
            headers,
            mut body,
        } = request;
        // Keeps an on-demand engine running until there is an answer.
        let _busy = self.shared.ui_selection.activity().hold();
        let has_body = !body.is_ended();
        let length = body.len();
        let mut api = ApiRequest {
            query: parse_query_map(raw_query.as_deref()),
            method,
            path,
            headers,
            body: has_body.then(Vec::new),
        };
        let has_unknown_length = has_body && length.is_none();
        if let Some(refused) = guard(&mut api, has_unknown_length, &self.shared.ui_selection) {
            return refused;
        }

        if has_body {
            let is_upload = api.headers.contains_key("expect")
                || length.is_none_or(|length| length > BUFFERED_BODY_BYTES);
            let slot = is_upload.then(|| UploadSlot::take(&self.uploads));
            if slot.as_ref().is_some_and(Option::is_none) {
                return busy();
            }
            // Before any database lock is taken.
            let limit = connector_security::body_limit(&api.path);
            match connector_security::read_body(&mut body, limit) {
                Ok(body) => api.body = (!body.is_empty()).then_some(body),
                Err(error) => return connector_security::body_error(error),
            }
            if has_unknown_length
                && api.body.is_some()
                && let Some(early) = connector_security::reject_request(&api)
            {
                return refusal(&api, early);
            }
        }
        self.enqueue(api, raw_query)
    }

    /// Hands the request to its lane and waits, or answers `503` when the lane is full.
    fn enqueue(&self, mut api: ApiRequest, raw_query: Option<String>) -> Response {
        // `add_items` runs phase 1 network lookups (and phase 3 PDF downloads) off the writer
        // lane so a slow lookup never stalls browser saves, Word calls, or app writes.
        if let Some(mcp_add_call) = parse_mcp_add_items_call(&api) {
            let adder = crate::mcp_add::ServiceItemAdder::public_web(self.shared.db_path.clone())
                .with_page_resolver(self.shared.ui_selection.page_resolver())
                .with_fulltext_settings(self.shared.ui_selection.fulltext_settings());
            return serve_mcp_add(&self.shared, &api, mcp_add_call, &adder);
        }
        // `find_reference_updates` also runs network lookups off the writer lane with no DB lock held.
        if let Some(ref_upd_call) = parse_mcp_tool_call(&api, "find_reference_updates") {
            return serve_mcp_find_ref_updates(
                &self.shared,
                &api,
                ref_upd_call,
                self.shared.ref_updates.as_ref(),
            );
        }
        // Questions to the person wait on the connection's own thread, never in a lane.
        if api.path == super::library_changes::AUTHORIZE_PATH {
            let server_id = self.shared.server_id();
            let res = super::library_changes::authorize(&self.shared.ui_selection, &api, server_id);
            return http_response(&api, res);
        }
        if api.path == zn_engine_ctl::assistant_command::ASK_PATH {
            let res = super::library_changes::allow_command(&self.shared.ui_selection, &api);
            return http_response(&api, res);
        }
        if let Some(refused) = super::library_changes::ask_before(&self.shared.ui_selection, &api) {
            return http_response(&api, refused);
        }
        // The search for an open-access PDF asks several websites, so it also stays off the lane.
        if api.method == "POST" && api.path == pdf_resolver::PATH {
            let res = pdf_resolver::serve(&self.shared, &api, &pdf_resolver::find_on_the_web);
            return http_response(&api, res);
        }
        // The Zinc Connector saves the paper in the lane and its PDF from here.
        if pdf_resolver::take_attach_pdf(&mut api) {
            let saved = self.run_in_lane(api, raw_query);
            return pdf_resolver::attach_to_saved(&self.shared, saved, &pdf_resolver::find_on_the_web);
        }
        self.run_in_lane(api, raw_query)
    }

    fn run_in_lane(&self, api: ApiRequest, raw_query: Option<String>) -> Response {
        let lane = classify_lane(&api.method, &api.path);
        let queue = match lane {
            Lane::Write => &self.queues.write,
            Lane::Dialog => &self.queues.dialog,
            Lane::Read | Lane::Selection => &self.queues.read,
        };
        let (answer, answered) = mpsc::sync_channel(1);
        let job = Job {
            lane,
            api,
            raw_query,
            answer,
        };
        if queue.try_send(job).is_err() {
            return busy();
        }
        // The worker drops the sender without an answer when the handler panicked.
        answered
            .recv()
            .unwrap_or_else(|_| Response::new(500, Vec::new()))
    }
}

struct McpAddCall {
    id: Value,
    args: Map<String, Value>,
}

fn parse_mcp_add_items_call(api: &ApiRequest) -> Option<McpAddCall> {
    parse_mcp_tool_call(api, "add_items")
}

fn parse_mcp_tool_call(api: &ApiRequest, tool_name: &str) -> Option<McpAddCall> {
    if !api.method.eq_ignore_ascii_case("POST") || api.path != "/mcp" {
        return None;
    }
    let val: Value = serde_json::from_slice(api.body.as_deref()?).ok()?;
    let obj = val.as_object()?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || obj.get("method").and_then(Value::as_str) != Some("tools/call")
    {
        return None;
    }
    let id = obj.get("id")?.clone();
    let params = obj.get("params")?.as_object()?;
    if params.get("name").and_then(Value::as_str) != Some(tool_name) {
        return None;
    }
    let args = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return None,
    };
    Some(McpAddCall { id, args })
}

/// Whether an MCP request calls a tool that can change something. The others can take long, and a change by another
/// program in that time is not one of the assistant.
fn calls_a_writing_tool(req: &ApiRequest, opts: &McpOptions<'_>) -> bool {
    let body: Option<Value> = req.body.as_deref().and_then(|body| serde_json::from_slice(body).ok());
    let messages = match body {
        Some(Value::Array(messages)) => messages,
        message => Vec::from_iter(message),
    };
    let names = messages.iter().filter(|m| m["method"] == "tools/call").filter_map(|m| m["params"]["name"].as_str());
    let names: Vec<&str> = names.collect();
    if names.is_empty() {
        return false;
    }
    let tools = list_all_tools(opts);
    let only_reads = |name: &str| tools.iter().any(|tool| tool.name == name && tool.annotations.read_only_hint);
    !names.into_iter().all(only_reads)
}

fn mcp_add_jsonrpc_response(id: Value, result: ToolResult) -> ApiResponse {
    let body = json!({
        "jsonrpc": "2.0",
        "result": result,
        "id": id
    });
    json_resp(200, &body)
}

struct McpAddBusyGuard<'a>(&'a AtomicBool);

impl Drop for McpAddBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn serve_mcp_add(
    shared: &ServerShared,
    api: &ApiRequest,
    call: McpAddCall,
    adder: &dyn ItemAdder,
) -> Response {
    http_response(api, serve_mcp_add_api(shared, api, call, adder))
}

fn serve_mcp_add_api(
    shared: &ServerShared,
    api: &ApiRequest,
    call: McpAddCall,
    adder: &dyn ItemAdder,
) -> ApiResponse {
    if let Some(denied) = check_request_origin(api) {
        return denied;
    }
    if shared
        .mcp_add_busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return mcp_add_jsonrpc_response(
            call.id,
            ToolResult::fail("busy, another add_items lookup is already running; try again"),
        );
    }
    let _busy_guard = McpAddBusyGuard(&shared.mcp_add_busy);
    let parsed = match parse_add_items_args(&call.args) {
        Ok(p) => p,
        Err(e) => return mcp_add_jsonrpc_response(call.id, ToolResult::fail(e.to_string())),
    };

    // Phase 0: check library/collection writability without holding the writer lock on WAL files.
    let target_check = match shared.selection_reader.as_ref() {
        Some(reader) => {
            let db = lock_ignoring_poison(reader);
            check_add_items_target(&*db, &parsed)
        }
        None => {
            let db = lock_ignoring_poison(&shared.writer);
            check_add_items_target(&*db, &parsed)
        }
    };
    let library_id = match target_check {
        Ok(lib) => lib,
        Err(e) => {
            let msg = match e {
                CoreError::Http { message, .. } => message,
                other => other.to_string(),
            };
            return mcp_add_jsonrpc_response(call.id, ToolResult::fail(msg));
        }
    };

    // Phase 1: parallel network lookup with zero database connection, lock, or transaction held.
    let lookups = if parsed.identifiers.is_empty() {
        Vec::new()
    } else {
        adder.lookup_batch(&parsed.identifiers, ADD_ITEMS_DEADLINE_MS)
    };

    // Phase 2: single transaction + single FTS index update under a brief writer lock.
    let mut outcome = {
        let db = lock_ignoring_poison(&shared.writer);
        let saved = shared.ui_selection.count_change(&*db, |db| save_add_items(db, &parsed, library_id, lookups));
        let outcome = match saved {
            Ok(o) => o,
            Err(e) => return mcp_add_jsonrpc_response(call.id, ToolResult::fail(e.to_string())),
        };
        if !outcome.added_items.is_empty() {
            shared.ui_selection.bump_rev();
            let (keys, titles): (Vec<String>, Vec<String>) =
                outcome.added_items.iter().cloned().unzip();
            if let Ok(mut queue) = shared.events.lock() {
                queue.push(ConnectorEvent::ItemsSaved {
                    keys,
                    titles,
                    raw_items: Vec::new(),
                });
            }
        }
        outcome
    };

    // Phase 3: download PDFs in parallel with a 45 s budget outside the writer lock, then lock
    // briefly only to store each downloaded PDF.
    if parsed.attach_pdf {
        run_add_pdf_phase(adder, &mut outcome, ADD_PDF_DEADLINE_MS, |parent_key, name, bytes| {
            let db = lock_ignoring_poison(&shared.writer);
            let att_key = shared.ui_selection.count_change(&*db, |db| adder.store_pdf(db, parent_key, name, bytes))?;
            if let Ok(mut queue) = shared.events.lock() {
                queue.push(ConnectorEvent::PdfThumbPrewarm {
                    att_keys: vec![att_key.clone()],
                });
            }
            Ok(att_key)
        });
    }

    mcp_add_jsonrpc_response(
        call.id,
        ToolResult::json_value(&serde_json::to_value(&outcome.response).unwrap_or(Value::Null)),
    )
}

fn serve_mcp_find_ref_updates(
    shared: &ServerShared,
    api: &ApiRequest,
    call: McpAddCall,
    updater: &dyn ReferenceUpdater,
) -> Response {
    http_response(api, serve_mcp_find_ref_updates_api(shared, api, call, updater))
}

fn serve_mcp_find_ref_updates_api(
    shared: &ServerShared,
    api: &ApiRequest,
    call: McpAddCall,
    updater: &dyn ReferenceUpdater,
) -> ApiResponse {
    if let Some(denied) = check_request_origin(api) {
        return denied;
    }
    if shared
        .mcp_ref_update_busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return mcp_add_jsonrpc_response(
            call.id,
            ToolResult::fail(
                "busy, another find_reference_updates lookup is already running; try again",
            ),
        );
    }
    let _busy_guard = McpAddBusyGuard(&shared.mcp_ref_update_busy);
    let parsed = match parse_find_reference_updates_args(&call.args) {
        Ok(p) => p,
        Err(e) => return mcp_add_jsonrpc_response(call.id, ToolResult::fail(e.to_string())),
    };

    // Phase 0: snapshot items under a brief read lock (never hold a DB lock during HTTP calls).
    let slots = {
        let prepared = match shared.selection_reader.as_ref() {
            Some(reader) => {
                let db = lock_ignoring_poison(reader);
                prepare_find_reference_updates(&*db, &parsed, updater)
            }
            None => {
                let db = lock_ignoring_poison(&shared.writer);
                prepare_find_reference_updates(&*db, &parsed, updater)
            }
        };
        match prepared {
            Ok(s) => s,
            Err(e) => {
                let msg = match e {
                    CoreError::Http { message, .. } => message,
                    other => other.to_string(),
                };
                return mcp_add_jsonrpc_response(call.id, ToolResult::fail(msg));
            }
        }
    };

    // Phase 1: run online reference update lookups with zero database lock held.
    let snaps: Vec<ReferenceUpdateSnapshot> = slots
        .iter()
        .filter_map(|s| s.as_ref().ok().cloned())
        .collect();
    let lookups = if snaps.is_empty() {
        Vec::new()
    } else {
        updater.lookup_snapshots(snaps, REFERENCE_UPDATE_DEADLINE_MS)
    };
    let response = finish_find_reference_updates(slots, lookups);
    mcp_add_jsonrpc_response(
        call.id,
        ToolResult::json_value(&serde_json::to_value(&response).unwrap_or(Value::Null)),
    )
}

/// One of the [`MAX_UPLOADS`].
struct UploadSlot<'a>(&'a AtomicUsize);

impl<'a> UploadSlot<'a> {
    fn take(uploads: &'a AtomicUsize) -> Option<Self> {
        let slot = Self(uploads);
        (uploads.fetch_add(1, Ordering::SeqCst) < MAX_UPLOADS).then_some(slot)
    }
}

impl Drop for UploadSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs the Host, origin, content-type and access-token guards on the request line and headers,
/// before any of the body is read. The answer, if they refuse.
fn guard(
    api: &mut ApiRequest,
    has_unknown_length: bool,
    ui_selection: &UiSelectionState,
) -> Option<Response> {
    // A chunked request may be an empty POST/DELETE (e.g. ureq `body(())`), so the Content-Type
    // check waits until its body was read. Host, Origin, and access-token checks still run
    // before reading any byte.
    let body = api.body.take_if(|_| has_unknown_length);
    if let Some(rejected) = connector_security::reject_request_with_auth(api, ui_selection) {
        return Some(refusal(api, rejected));
    }
    if let Some(preflight) = handle_cors_preflight(api) {
        // Preflight responses already carry the exact CORS headers (and omit
        // Access-Control-Allow-Origin on 403 method rejections).
        return Some(raw_http_response(preflight));
    }
    if body.is_some() {
        api.body = body;
    }
    None
}

/// Attaches task-pane CORS headers on 401/415 rejections from allowed task-pane origins so 0.8.0
/// Office.js clients can read the JSON `error` message (never on 403 Host/Origin rejections).
fn refusal(api: &ApiRequest, rejected: ApiResponse) -> Response {
    if rejected.status == 403 {
        raw_http_response(rejected)
    } else {
        http_response(api, rejected)
    }
}

fn lock_ignoring_poison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens a connection that is only used for read-only endpoints on the (already migrated)
/// library, with a small page cache so several of them stay cheap.
fn open_reader(path: &str) -> Option<RusqliteBackend> {
    let db = match RusqliteBackend::open_existing(path) {
        Ok(db) => db,
        Err(e) => {
            log::warn!("zn-services: read-only connection unavailable ({e}); reads use the writer");
            return None;
        }
    };
    if let Err(e) = db.execute_batch("PRAGMA cache_size = -16384; PRAGMA query_only = ON;") {
        log::warn!("zn-services: could not restrict read-only connection ({e}); reads use the writer");
        return None;
    }
    Some(db)
}

fn busy() -> Response {
    Response::new(503, *br#"{"error":"the Zinc server is busy"}"#)
        .with_header("Content-Type", "application/json")
        .with_header("Retry-After", "1")
}

fn dispatch_on(
    shared: &ServerShared,
    db: &RusqliteBackend,
    http_backend: &UreqHttpBackend,
    job: &Job,
) -> Response {
    let res = route_request(
        db,
        shared.db_path.as_deref(),
        &shared.ui_selection,
        &shared.sessions,
        &shared.events,
        http_backend,
        shared.ref_updates.as_ref(),
        &job.api,
        job.raw_query.as_deref(),
    );
    http_response(&job.api, res)
}

fn dispatch_on_writer(
    shared: &ServerShared,
    http_backend: &UreqHttpBackend,
    job: &Job,
) -> Response {
    let db = lock_ignoring_poison(&shared.writer);
    dispatch_on(shared, &db, http_backend, job)
}

fn serve_job(
    shared: &ServerShared,
    own: Option<&RusqliteBackend>,
    http_backend: &UreqHttpBackend,
    job: &Job,
) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job.lane {
        // Without a connection of its own (in-memory library) a worker uses the writer's.
        Lane::Read | Lane::Dialog => match own {
            Some(db) => dispatch_on(shared, db, http_backend, job),
            None => dispatch_on_writer(shared, http_backend, job),
        },
        Lane::Selection => match shared.selection_reader.as_ref() {
            Some(conn) => {
                let db = lock_ignoring_poison(conn);
                dispatch_on(shared, &db, http_backend, job)
            }
            None => dispatch_on_writer(shared, http_backend, job),
        },
        Lane::Write => dispatch_on_writer(shared, http_backend, job),
    }));
    match outcome {
        // Nobody waits any more when the server gave up on the connection.
        Ok(response) => drop(job.answer.send(response)),
        Err(_) => log::error!("zn-services: HTTP request handler panicked"),
    }
}

/// The connection a worker answers from.
#[derive(Clone, Copy)]
enum WorkerDb {
    /// The shared writer.
    Writer,
    /// Its own read-only connection.
    Reader,
    /// Its own writable connection, so a request held for a dialog keeps nobody waiting.
    Dialog,
}

fn worker_loop(
    shared: Arc<ServerShared>,
    queue: Arc<Mutex<mpsc::Receiver<Job>>>,
    http_backend: UreqHttpBackend,
    db: WorkerDb,
) {
    let path = shared.reader_path.as_deref();
    let own = match db {
        WorkerDb::Writer => None,
        WorkerDb::Reader => path.and_then(open_reader),
        WorkerDb::Dialog => path.and_then(|path| {
            RusqliteBackend::open_existing(path)
                .map_err(|e| log::warn!("zn-services: dialog connection unavailable ({e})"))
                .ok()
        }),
    };
    loop {
        let job = {
            let rx = lock_ignoring_poison(&queue);
            match rx.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        serve_job(&shared, own.as_ref(), &http_backend, &job);
    }
}

fn spawn_worker(
    name: String,
    shared: &Arc<ServerShared>,
    queue: &Arc<Mutex<mpsc::Receiver<Job>>>,
    http_backend: &UreqHttpBackend,
    db: WorkerDb,
) -> Option<JoinHandle<()>> {
    let shared = Arc::clone(shared);
    let queue = Arc::clone(queue);
    let http_backend = http_backend.clone();
    match thread::Builder::new()
        .name(name)
        .spawn(move || worker_loop(shared, queue, http_backend, db))
    {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::error!("zn-services: failed to spawn HTTP worker thread: {e}");
            None
        }
    }
}

/// Waits up to [`STOP_TIMEOUT`] for the workers, leaving one that is still busy (a slow client
/// or fetch, or a dialog) to finish on its own.
fn join_workers(workers: Vec<JoinHandle<()>>) {
    let deadline = std::time::Instant::now() + STOP_TIMEOUT;
    for handle in workers {
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        } else {
            log::warn!("zn-services: leaving a busy HTTP worker to finish on its own");
        }
    }
}

/// Runs the server and hands each request to a small fixed worker pool.
///
/// Read-only endpoints run on [`READ_WORKERS`] threads with their own reader connections (the
/// library is in WAL mode, so readers never wait on the writer); `respond` requests of the word
/// processor, which wait for a dialog, run on their own thread; every other request runs on one
/// writer thread under the single writer connection. A slow write, such as an `/api/add/url`
/// fetch, therefore cannot stall reads. In-memory libraries have one connection, so all lanes
/// share it through the writer lock. Request bodies are read before that lock is taken.
pub(super) fn run_server_loop(
    listening: Arc<Listening>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
    db_path: Option<String>,
) {
    let Some(writer) = open_server_db(db_path.as_deref()) else {
        log::error!("zn-services: unable to initialize SQLite backend for HTTP server");
        return;
    };
    let reader_path = (writer.path() != ":memory:").then(|| writer.path().to_owned());
    let selection_reader = reader_path
        .as_deref()
        .and_then(open_reader)
        .map(Mutex::new);
    let ref_updates = Arc::new(crate::mcp_ref_updates::ServiceReferenceUpdater::public_web(
        db_path.clone(),
    ));
    let shared = Arc::new(ServerShared {
        ui_selection,
        sessions,
        events,
        db_path,
        writer: Mutex::new(writer),
        selection_reader,
        reader_path,
        mcp_add_busy: AtomicBool::new(false),
        ref_updates,
        mcp_ref_update_busy: AtomicBool::new(false),
    });
    // What a request or a web page asks to be fetched must be public. The server's own tests
    // serve their fixtures from this computer.
    let http_backend = if cfg!(test) {
        UreqHttpBackend::web()
    } else {
        UreqHttpBackend::public_web()
    };

    let (read_tx, read_rx) = mpsc::sync_channel::<Job>(READ_QUEUE);
    let (write_tx, write_rx) = mpsc::sync_channel::<Job>(WRITE_QUEUE);
    let (dialog_tx, dialog_rx) = mpsc::sync_channel::<Job>(WRITE_QUEUE);
    let read_rx = Arc::new(Mutex::new(read_rx));
    let write_rx = Arc::new(Mutex::new(write_rx));
    let dialog_rx = Arc::new(Mutex::new(dialog_rx));

    let mut workers: Vec<JoinHandle<()>> = Vec::with_capacity(READ_WORKERS + 2);
    let write_worker = spawn_worker(
        "zn-connector-write".to_owned(),
        &shared,
        &write_rx,
        &http_backend,
        WorkerDb::Writer,
    );
    let dialog_worker = spawn_worker(
        "zn-connector-dialog".to_owned(),
        &shared,
        &dialog_rx,
        &http_backend,
        WorkerDb::Dialog,
    );
    let mut read_workers = 0usize;
    for i in 0..READ_WORKERS {
        if let Some(handle) = spawn_worker(
            format!("zn-connector-read-{i}"),
            &shared,
            &read_rx,
            &http_backend,
            WorkerDb::Reader,
        ) {
            workers.push(handle);
            read_workers += 1;
        }
    }
    let have_single_workers = write_worker.is_some() && dialog_worker.is_some();
    workers.extend(write_worker);
    workers.extend(dialog_worker);
    if !have_single_workers || read_workers == 0 {
        // Dropping the senders ends the workers that did start.
        drop((read_tx, write_tx, dialog_tx));
        join_workers(workers);
        return;
    }
    let front = Front {
        shared,
        queues: Queues {
            read: read_tx,
            write: write_tx,
            dialog: dialog_tx,
        },
        uploads: AtomicUsize::new(0),
    };
    listening.server.serve(move |request| front.answer(request));
    join_workers(workers);
}

fn raw_http_response(res: ApiResponse) -> Response {
    res.headers
        .iter()
        .fold(Response::new(res.status, res.body), |response, (k, v)| {
            response.with_header(k, v)
        })
}

fn http_response(req: &ApiRequest, mut res: ApiResponse) -> Response {
    attach_cors_headers(req, &mut res);
    raw_http_response(res)
}

fn handle_cors_preflight(req: &ApiRequest) -> Option<ApiResponse> {
    connector_security::handle_cors_preflight(req)
}

fn attach_cors_headers(req: &ApiRequest, res: &mut ApiResponse) {
    connector_security::attach_cors_headers(req, res)
}

#[allow(clippy::too_many_arguments)]
fn route_request(
    db: &RusqliteBackend,
    db_path: Option<&str>,
    ui_selection: &Arc<UiSelectionState>,
    sessions: &Arc<SessionManager>,
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    http_backend: &UreqHttpBackend,
    ref_updates: &dyn ReferenceUpdater,
    req: &ApiRequest,
    raw_query: Option<&str>,
) -> ApiResponse {
    let method = req.method.as_str();
    let path = req.path.as_str();

    // 1. Connector Ping (JSON response tailored for GPUI + Zotero Connector; HTML when requested)
    if path == "/connector/ping" {
        if method == "GET" || method == "HEAD" {
            let wants_html = zn_base::http::header(req, "accept").is_some_and(|accept| {
                let lower = accept.to_ascii_lowercase();
                lower.contains("text/html") && !lower.contains("application/json")
            });
            let mut res = if wants_html {
                zn_base::http::text_response(
                    200,
                    "text/html; charset=utf-8",
                    "<!DOCTYPE html><html><body>Zotero is running</body></html>",
                )
            } else {
                json_resp(
                    200,
                    &json!({
                        "zinc": true,
                        "version": env!("CARGO_PKG_VERSION"),
                        "gpui": true
                    }),
                )
            };
            if method == "HEAD" {
                res.body.clear();
            }
            return zn_zport::index::with_cors(
                res,
                zn_zport::index::allowed_cors_origin(req, path).as_deref(),
            );
        }
        if method == "POST" {
            let res = json_resp(
                200,
                &json!({
                    "zinc": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "gpui": true,
                    "prefs": {
                        "automaticSnapshots": true,
                        "downloadAssociatedFiles": true,
                        "supportsAttachmentUpload": true,
                        "supportsTagsAutocomplete": true,
                        "canUserAddNote": true
                    }
                }),
            );
            return zn_zport::index::with_cors(
                res,
                zn_zport::index::allowed_cors_origin(req, path).as_deref(),
            );
        }
    }

    // Held until the event for the window is queued: the window reloads because of the event.
    // Only for requests that save: letting go also forgets a change another program just made.
    let _self_write = (method == "POST"
        && (path.starts_with("/connector/save")
            || path == "/connector/updateSession"
            || path == "/connector/import"))
        .then(|| ui_selection.begin_self_write());

    // 2. Connector Save Items -> delegate to zn-connector's save_items so a Connector
    // session is created and registered for follow-up /connector/saveSingleFile and
    // /connector/saveAttachment requests, while preserving ConnectorEvent::ItemsSaved,
    // ProxyDetected, ui_selection.bump_rev(), and the JSON response body.
    if path == "/connector/saveItems" && method == "POST" {
        let res = handle_save_items(db, db_path, ui_selection, sessions, events, http_backend, req);
        return zn_zport::index::with_cors(
            res,
            zn_zport::index::allowed_cors_origin(req, path).as_deref(),
        );
    }

    // 2a. Loopback-guarded internal process role & daemon handoff endpoints
    if path == "/api/internal/role" {
        if method == "GET" {
            let role = if ui_selection.is_daemon() {
                "daemon"
            } else {
                "app"
            };
            return json_resp(
                200,
                &json!({
                    "role": role,
                    "pid": std::process::id(),
                    "leaving": ui_selection.handoff_requested(),
                }),
            );
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }
    if path == "/api/internal/handoff" {
        if method == "POST" {
            if ui_selection.is_daemon() {
                ui_selection.request_handoff();
                return json_resp(200, &json!({ "handoff": true }));
            }
            return json_resp(409, &json!({ "handoff": false, "role": "app" }));
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }
    if path == "/api/internal/open-cite-picker" {
        if method == "POST" {
            if !ui_selection.is_daemon() {
                ui_selection.request_open_cite_picker();
                return json_resp(200, &json!({ "opened": true }));
            }
            return json_resp(409, &json!({ "opened": false, "role": "daemon" }));
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }
    if path == "/api/internal/show-window" {
        if method == "POST" {
            // The background daemon has no window to show.
            let shown = !ui_selection.is_daemon();
            if shown {
                ui_selection.request_show_window();
                let body = serde_json::from_slice::<Value>(req.body.as_deref().unwrap_or(&[]));
                if let Some(link) = body.ok().as_ref().and_then(|b| b["link"].as_str()) {
                    ui_selection.request_open_link(link);
                }
            }
            return json_resp(200, &json!({ "shown": shown }));
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }

    // The engine's question window reads the open question here and answers it. The access token
    // is not enough: programs that have one must not approve their own requests.
    if path == "/api/internal/prompt" {
        let key = zn_base::http::header(req, "x-zinc-prompt-key").unwrap_or("");
        if !ui_selection.prompts.is_window_key(key) {
            return json_resp(403, &json!({ "error": "only Zinc's own window may do this" }));
        }
        return match method {
            "GET" => json_resp(200, &json!({ "prompt": ui_selection.prompts.poll() })),
            "POST" => {
                let body: Value = req
                    .body
                    .as_deref()
                    .and_then(|body| serde_json::from_slice(body).ok())
                    .unwrap_or_default();
                let answer = (
                    body.get("id").and_then(Value::as_str),
                    body.get("answer")
                        .and_then(|answer| PromptAnswer::deserialize(answer).ok()),
                );
                match answer {
                    (Some(id), Some(answer)) if ui_selection.prompts.resolve(id, answer) => {
                        json_resp(200, &json!({ "ok": true }))
                    }
                    (Some(_), Some(_)) => {
                        json_resp(409, &json!({ "error": "this question is no longer open" }))
                    }
                    _ => json_resp(400, &json!({ "error": "id and answer are required" })),
                }
            }
            _ => json_resp(405, &json!({ "error": "method not allowed" })),
        };
    }

    // 2a1. One-time in-app confirmed pairing (`POST /api/auth/pair`) for extensions and local clients.
    if path == "/api/auth/pair" {
        if method != "POST" {
            return json_resp(405, &json!({ "error": "method not allowed" }));
        }
        let origin = zn_base::http::header(req, "origin").map(str::trim);
        if let Some(orig) = origin {
            let same_origin = zn_base::http::header(req, "host")
                .is_some_and(|host| format!("http://{host}").eq_ignore_ascii_case(orig));
            if !same_origin
                && !zn_base::http::is_extension_origin(Some(orig))
                && !zn_base::util::taskpane_cors::is_task_pane_origin(Some(orig))
            {
                return json_resp(403, &json!({ "error": "forbidden origin" }));
            }
        }
        let client_name = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
            .and_then(|v| v.get("client").and_then(Value::as_str).map(str::to_owned))
            .map(|raw| zn_engine_ctl::clean_claim(&raw, 80))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Local client".to_owned());
        return match ui_selection.request_client_pairing(&client_name, origin) {
            ClientPairingDecision::Approved(token) => {
                json_resp(200, &json!({ "ok": true, "token": token }))
            }
            ClientPairingDecision::Denied => {
                json_resp(403, &json!({ "error": "pairing was declined in Zinc" }))
            }
            ClientPairingDecision::NoUiAttached => json_resp(
                409,
                &json!({
                    "error": "open Zinc Desktop to approve pairing, or copy the access token from Zinc's config folder"
                }),
            ),
            ClientPairingDecision::Busy => json_resp(
                429,
                &json!({ "error": "another request is already waiting for approval in Zinc" }),
            ),
            ClientPairingDecision::CoolingDown => json_resp(
                429,
                &json!({
                    "error": "Zinc asked a short while ago and access was not allowed. Open Zinc and try again, or wait a few minutes"
                }),
            ),
            ClientPairingDecision::TimedOut => json_resp(
                408,
                &json!({ "error": "pairing timed out waiting for approval in Zinc" }),
            ),
        };
    }

    // 2a2. Optional Zotero translators status & on-demand sync endpoints for the browser extension.
    if path == "/api/translators/status" {
        if method == "GET" {
            let status = ui_selection.translator_status();
            return json_resp(200, &status);
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }
    if path == "/api/translators/sync" {
        if method == "POST" {
            if ui_selection.is_daemon() {
                return json_resp(
                    409,
                    &json!({
                        "accepted": false,
                        "error": "translator sync requires the desktop app",
                        "role": "daemon",
                    }),
                );
            }
            let status = ui_selection.translator_status();
            let already_syncing = status.sync_busy;
            if !already_syncing {
                ui_selection.request_translator_sync();
            }
            return json_resp(
                202,
                &json!({
                    "accepted": true,
                    "alreadySyncing": already_syncing,
                    "status": status,
                }),
            );
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }

    // 2b. Old local-API contract: Word / Office.js integration, cite, files, changes, sync and
    // the write routes (`api_routes.rs`). Answers `None` for paths it does not own.
    {
        let offline = is_offline_env();
        let disabled = DisabledHttpBackend;
        let http_ref: &dyn HttpBackend = if offline { &disabled } else { http_backend };
        let ctx = crate::api_routes::RouteCtx {
            db,
            db_path,
            ui_selection,
            http: http_ref,
        };
        if let Some(res) = crate::api_routes::handle(&ctx, req) {
            if path.starts_with("/api/add/")
                && (200..300).contains(&res.status)
                && let Ok(val) = serde_json::from_slice::<Value>(&res.body)
            {
                let mut keys = Vec::new();
                let mut titles = Vec::new();
                let url_hints = (path == "/api/add/url")
                    .then(|| AddUrlHints::from_request(req))
                    .unwrap_or_default();
                if let Some(item) = val.get("item")
                    && let Some(data) = item.get("data")
                    && let Some(key) = data.get("key").and_then(Value::as_str)
                {
                    if path == "/api/add/url" && is_sparse_webpage_json(data) {
                        ui_selection.notify_sparse_webpage_saved();
                    }
                    prewarm_saved_item_favicon(data, &url_hints);
                    keys.push(key.to_owned());
                    titles.push(
                        data.get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("Untitled")
                            .to_owned(),
                    );
                }
                if let Some(added) = val.get("added").and_then(Value::as_array) {
                    for entry in added {
                        let data = entry.get("data").unwrap_or(entry);
                        if let Some(key) = data.get("key").and_then(Value::as_str) {
                            prewarm_saved_item_favicon(data, &AddUrlHints::default());
                            keys.push(key.to_owned());
                            titles.push(
                                data.get("title")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Untitled")
                                    .to_owned(),
                            );
                        }
                    }
                }
                let pdf_keys = added_pdf_attachment_keys(path, &val);
                if (!keys.is_empty() || !pdf_keys.is_empty())
                    && let Ok(mut queue) = events.lock()
                {
                    if !keys.is_empty() {
                        queue.push(ConnectorEvent::ItemsSaved {
                            keys,
                            titles,
                            raw_items: Vec::new(),
                        });
                    }
                    if !pdf_keys.is_empty() {
                        queue.push(ConnectorEvent::PdfThumbPrewarm { att_keys: pdf_keys });
                    }
                }
            }
            return if path.starts_with("/connector/") {
                zn_zport::index::with_cors(
                    res,
                    zn_zport::index::allowed_cors_origin(req, path).as_deref(),
                )
            } else {
                res
            };
        }
    }

    // 3. Other /connector/* endpoints delegated to zn-connector with live outbound HTTP.
    if path.starts_with("/connector/") {
        let offline = is_offline_env();
        let disabled = DisabledHttpBackend;
        let http_ref: &dyn HttpBackend = if offline { &disabled } else { http_backend };
        let ctx = ConnectorCtx {
            db,
            fs: &NativeFs,
            http: http_ref,
            state: ui_selection.connector_state(),
            sessions: sessions.as_ref(),
            db_file: db_path,
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };
        let rev = ui_selection.connector_state().get_rev();
        let last_row = last_item_row(db);
        if let Some(res) = route_connector_api(&ctx, req) {
            // Every connector route that changes the library bumps the revision.
            if ui_selection.connector_state().get_rev() != rev
                && let Ok(mut queue) = events.lock()
            {
                queue.push(saved_after(db, last_row));
            }
            return zn_zport::index::with_cors(
                res,
                zn_zport::index::allowed_cors_origin(req, path).as_deref(),
            );
        }
    }

    // 4. Word / Office.js / Chrome / Edge integrations (`/api/integrations*`)
    if path == "/api/integrations" || path.starts_with("/api/integrations/") {
        if let Some(res) = handle_integrations_api(req) {
            return res;
        }
    }

    // 5. Citation HTTP endpoints (`/api/cite/styles`, `/api/cite/styles/:id`, `/api/cite/locales/:lang`, `/api/cite/format`, `/api/cite/search`)
    if path == "/api/cite/styles" && method == "GET" {
        return handle_cite_styles(req);
    }
    if let Some(style_id_raw) = path.strip_prefix("/api/cite/styles/") {
        if !style_id_raw.is_empty() && !style_id_raw.contains('/') && method == "GET" {
            let style_id = percent_decode(style_id_raw);
            return handle_cite_style_xml(&style_id, req);
        }
    }
    if let Some(lang_raw) = path.strip_prefix("/api/cite/locales/") {
        if !lang_raw.is_empty() && !lang_raw.contains('/') && method == "GET" {
            let lang = percent_decode(lang_raw);
            return handle_cite_locale_xml(&lang, req);
        }
    }
    if path == "/api/cite/format" && method == "POST" {
        return handle_cite_format(db, ui_selection.cite_runtime(), req);
    }
    if path == "/api/cite/search" && method == "GET" {
        return handle_cite_search(db, req);
    }
    // Whole-document formatting and per-document sessions (`cite_document_api`).
    if path == "/api/cite/document" || path.starts_with("/api/cite/document/") {
        if let Some(res) = crate::cite_document_api::handle_cite_document_api(
            db,
            ui_selection.cite_runtime(),
            req,
        ) {
            return res;
        }
    }

    // 6. Library metadata, libraries, items, index, by-uri, searches, references, files/websync status
    if path == "/api/library" && method == "GET" {
        return handle_get_library(db, db_path, req);
    }
    if path == "/api/libraries" && method == "GET" {
        return handle_get_libraries(db);
    }
    if path == "/api/items/index" && method == "GET" {
        return handle_items_index(db, req);
    }
    if path == "/api/items/by-uri" && method == "POST" {
        return handle_items_by_uri(db, req);
    }
    if path == "/api/items/lookup" && method == "GET" {
        return handle_items_lookup(db, req);
    }
    if path == "/api/items" && method == "GET" {
        return handle_list_items(db, req);
    }
    if let Some(item_key_raw) = path.strip_prefix("/api/items/") {
        if !item_key_raw.is_empty() && !item_key_raw.contains('/') && method == "GET" {
            let item_key = percent_decode(item_key_raw);
            return handle_get_item_detail(db, &item_key);
        }
    }
    if path == "/api/searches/run" && method == "POST" {
        return handle_searches_run(db, req);
    }
    if path == "/api/references/lookup" && method == "GET" {
        return handle_references_lookup(db, http_backend, req);
    }
    if path == "/api/files/settings" && method == "GET" {
        return handle_files_settings(db_path);
    }
    if path == "/api/websync/status" && method == "GET" {
        return handle_websync_status(db);
    }

    // 7. Better BibTeX JSON-RPC and export routes.
    if path == "/api/bbt/rpc" && method == "POST" {
        return handle_bbt_json_rpc(db, ui_selection, req);
    }
    if path.starts_with("/api/bbt/") {
        if let Some(res) = handle_bbt_api(db, req) {
            return res;
        }
    }
    if path.starts_with("/better-bibtex/") {
        let mut host = AppBbtHost::new(ui_selection);
        if let Some(res) = handle_bbt_request(db, &NativeFs, &mut host, req, raw_query) {
            return res;
        }
    }

    if path == "/api/ui/theme" {
        if method == "GET" {
            let payload = ui_selection
                .ui_theme()
                .unwrap_or_else(|| json!({ "available": false }));
            return json_resp(200, &payload);
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }

    // 8. UI Selection & Reveal (`GET/POST /api/ui/selection`, `POST /api/ui/reveal`)
    if path == "/api/ui/selection" {
        if method == "GET" {
            return handle_get_ui_selection(db, ui_selection);
        }
        if method == "POST" {
            return handle_post_ui_selection(ui_selection, req);
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }
    if path == "/api/ui/reveal" {
        if method == "POST" {
            return handle_ui_reveal(db, ui_selection, events, req);
        }
        return json_resp(405, &json!({ "error": "method not allowed" }));
    }

    // 8b. Local embedded reader endpoints (`GET /reader/snapshot`, `/reader/asset`, `/reader/epub`)
    if method == "GET" || method == "HEAD" {
        let handler: Option<ReaderHandler> = match path {
            "/reader/snapshot" => Some(handle_reader_snapshot),
            "/reader/asset" => Some(handle_reader_asset),
            "/reader/epub" => Some(handle_reader_epub),
            _ => None,
        };
        if let Some(handler) = handler {
            let mut res = handler(db, db_path, req);
            if method == "HEAD" {
                res.body.clear();
            }
            return res;
        }
    }

    // 9. MCP Streamable HTTP (`POST /mcp`)
    if path == "/mcp" {
        let default_style = ui_selection
            .bbt_hints
            .lock()
            .ok()
            .map(|h| h.quick_copy_style.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "vancouver".to_owned());
        let cite = CiteBibliographyFormatter::new(
            Arc::clone(ui_selection.cite_runtime()),
            default_style,
        );
        let adder = crate::mcp_add::ServiceItemAdder::public_web(db_path.map(str::to_owned))
            .with_page_resolver(ui_selection.page_resolver())
            .with_fulltext_settings(ui_selection.fulltext_settings());
        let base_dir_resolver = || crate::mcp_effective_base_dir(db_path, None);
        let forbidden_dirs = || crate::mcp_forbidden_output_dirs(db_path, None);
        let adapter = ui_selection
            .plugin_mcp_bridge()
            .map(|bridge| PluginMcpProviderAdapter { bridge });
        let opts = McpOptions {
            base_dir_resolver: Some(&base_dir_resolver),
            forbidden_output_dirs: Some(&forbidden_dirs),
            allow_relative_output_paths: false,
            cite: Some(&cite),
            add: Some(&adder),
            ref_updates: Some(ref_updates),
            plugin_tools: adapter.as_ref().map(|a| a as &dyn PluginToolProvider),
            use_global_plugin_tools: false,
            ..Default::default()
        };
        let answer = if calls_a_writing_tool(req, &opts) {
            ui_selection.count_change(db, |db| handle_mcp_with(db, req, &opts))
        } else {
            handle_mcp_with(db, req, &opts)
        };
        if let Some(res) = answer {
            return res;
        }
    }

    // 10. Remaining core library API routes (`/api/collections`, `/api/tags`, `/api/search`, `/api/duplicates`, etc.)
    if let Some(res) = route_core_api(db, req) {
        return res;
    }

    json_resp(404, &json!({ "error": "not found", "path": path }))
}

fn is_sparse_webpage_json(data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    let item_type = obj
        .get("itemType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("webpage");
    if item_type != "webpage" {
        return false;
    }
    let has_creators = obj
        .get("creators")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|c| {
                c.as_object().is_some_and(|m| {
                    ["lastName", "firstName", "name"].iter().any(|k| {
                        m.get(*k)
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty())
                    })
                })
            })
        });
    if has_creators {
        return false;
    }
    let has_field = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    !(has_field("DOI") || has_field("ISBN") || has_field("ISSN") || has_field("date"))
}

fn handle_cite_styles(req: &ApiRequest) -> ApiResponse {
    let q = req.query.get("q").map(String::as_str).unwrap_or("");
    let category = req
        .query
        .get("category")
        .or_else(|| req.query.get("format"))
        .map(String::as_str);

    let all = search_styles(q, category);
    let total = all.len();
    let offset = req
        .query
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = req
        .query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .map(|n| n.clamp(1, 500));

    let iter = all.into_iter().skip(offset);
    let styles: Vec<Value> = match limit {
        Some(n) => iter.take(n).map(style_entry_to_json).collect(),
        None => iter.map(style_entry_to_json).collect(),
    };

    let mut res = json_resp(200, &styles);
        res.headers.insert("x-total".to_owned(), total.to_string());
    res.headers
        .insert("x-styles-index".to_owned(), "bundled".to_owned());
    res
}

fn style_entry_to_json(entry: zn_cite_runtime::StyleCatalogEntry) -> Value {
    json!({
        "id": entry.id,
        "title": entry.title,
        "format": entry.category,
        "category": entry.category,
        "defaultLocale": entry.default_locale,
        "dependent": false,
        "installed": true,
        "bundled": !entry.is_custom,
        "isCustom": entry.is_custom,
    })
}

fn handle_cite_format(
    db: &dyn SqlBackend,
    cite_runtime: &CiteRuntime,
    req: &ApiRequest,
) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let body: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
            Err(e) => {
                return json_resp(400, &json!({ "error": format!("invalid JSON body: {e}") }));
            }
    };
    let Some(obj) = body.as_object() else {
            return json_resp(
                400,
                &json!({ "error": "request body must be a JSON object" }),
            );
    };

    let style = obj
        .get("style")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("apa");

    let engine = match obj
        .get("engine")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("hayagriva") => CiteRuntimeEngine::Hayagriva,
        Some("citeproc-rs") | Some("citeproc_rs") => CiteRuntimeEngine::CiteprocRs,
            Some("citeproc-js") | Some("citeproc_js") | Some("citeproc") => {
                CiteRuntimeEngine::CiteprocJs
            }
        // no engine named (or one we do not know): the app's choice
        _ => cite_runtime.document_engine(),
    };

    let format = match obj
        .get("format")
        .and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            Value::Array(arr) => arr.first().and_then(Value::as_str),
            _ => None,
        })
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => CiteOutputFormat::Html,
        _ => CiteOutputFormat::Text,
    };

    let mut resolved_keys: Vec<String> = Vec::new();
    let mut resolved_items: Vec<Value> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    if let Some(key_arr) = obj
        .get("itemKeys")
        .or_else(|| obj.get("keys"))
        .and_then(Value::as_array)
    {
        for raw_k in key_arr {
            let Some(k) = raw_k.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let detail = match get_item_detail(db, k) {
                Ok(Some(det)) => {
                    let parent_key = det
                        .data
                        .get("parentItem")
                        .and_then(Value::as_str)
                        .filter(|p| !p.is_empty());
                    if let Some(pk) = parent_key {
                        get_item_detail(db, pk).ok().flatten().unwrap_or(det)
                    } else {
                        det
                    }
                }
                _ => continue,
            };
            let resolved_key = detail
                .data
                .get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(k)
                .to_owned();
            if !seen_keys.insert(resolved_key.clone()) {
                continue;
            }
            let mut item_map = detail.data.clone();
            item_map.insert("key".to_owned(), Value::String(resolved_key.clone()));
            resolved_keys.push(resolved_key);
            resolved_items.push(Value::Object(item_map));
        }
    }

    if resolved_items.is_empty() {
        if let Some(inline_items) = obj.get("items").and_then(Value::as_array) {
            for item in inline_items {
                if let Some(k) = item
                    .get("key")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                {
                    resolved_keys.push(k.to_owned());
                }
                resolved_items.push(item.clone());
            }
        }
    }

    let rt = cite_runtime;
    match rt.format_items(engine, style, &resolved_items, format) {
        Ok(formatted) => {
            let engine_name = match formatted.engine_used {
                CiteRuntimeEngine::CiteprocJs => "citeproc-js",
                CiteRuntimeEngine::Hayagriva => "hayagriva",
                CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
            };
            let format_name = match format {
                CiteOutputFormat::Text => "text",
                CiteOutputFormat::Html => "html",
            };
            let mut payload = json!({
                "style": style,
                "engine": engine_name,
                "format": format_name,
                "keys": resolved_keys,
                "citation": formatted.citation,
                "bibliography": formatted.bibliography,
                "elapsedMs": formatted.elapsed_ms,
            });
            if let Some(map) = payload.as_object_mut() {
                match format {
                    CiteOutputFormat::Text => {
                        map.insert(
                            "text".to_owned(),
                            Value::String(formatted.bibliography.clone()),
                        );
                    }
                    CiteOutputFormat::Html => {
                        map.insert(
                            "html".to_owned(),
                            Value::String(formatted.bibliography.clone()),
                        );
                    }
                }
            }
            json_resp(200, &payload)
        }
        Err(e) => json_resp(422, &json!({ "error": e.to_string() })),
    }
}

fn handle_cite_search(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let q = req.query.get("q").cloned().unwrap_or_default();
    let limit = req
        .query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|n| n.clamp(1, 200))
        .unwrap_or(20);

    let opts = ListOptions {
        q: if q.trim().is_empty() {
            None
        } else {
            Some(q.clone())
        },
        limit: Some(limit),
        include: vec!["creators".to_owned()],
        ..Default::default()
    };

    match list_items(db, &opts) {
        Ok(list) => {
            let matches: Vec<Value> = list
                .items
                .into_iter()
                .map(|item| {
                    // The key the library stores, as the cite tools and exports use it.
                    let citekey = citable_item(db, &item.key)
                        .and_then(|found| {
                            let Some(mut found) = found else {
                                return Ok(None);
                            };
                            fill_stored_citation_keys(db, std::slice::from_mut(&mut found))?;
                            Ok(Some(ensure_item_citekey(&mut found)))
                        })
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| item.key.to_ascii_lowercase());
                    json!({
                        "key": item.key,
                        "title": item.title,
                        "itemType": item.item_type,
                        "creators": item.creators_summary,
                        "year": item.year,
                        "publication": item.publication,
                        "citekey": citekey,
                    })
                })
                .collect();
            json_resp(
                200,
                &json!({
                    "query": q,
                    "total": list.total,
                    "items": matches,
                }),
            )
        }
        Err(e) => json_resp(400, &json!({ "error": e.to_string() })),
    }
}

fn last_item_row(db: &dyn SqlBackend) -> i64 {
    db.query_rows("SELECT MAX(rowid) AS last FROM items", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|row| row.get_i64("last")))
        .unwrap_or(0)
}

/// What a connector request changed: new items (a saved web page or PDF), or only items that an
/// earlier request saved.
fn saved_after(db: &dyn SqlBackend, last_row: i64) -> ConnectorEvent {
    let new = db
        .query_rows(
            "SELECT key, title FROM items WHERE rowid > ? AND parent_key IS NULL AND deleted = 0",
            &[SqlValue::Integer(last_row)],
        )
        .unwrap_or_default();
    if new.is_empty() {
        return ConnectorEvent::SavedItemsUpdated;
    }
    let column = |name: &str| {
        new.iter()
            .map(|row| row.get_str(name).unwrap_or("").to_owned())
            .collect()
    };
    ConnectorEvent::ItemsSaved {
        keys: column("key"),
        titles: column("title"),
        raw_items: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_save_items(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    ui_selection: &Arc<UiSelectionState>,
    sessions: &Arc<SessionManager>,
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    http_backend: &UreqHttpBackend,
    req: &ApiRequest,
) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let parsed: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
        Err(e) => {
            return json_resp(400, &json!({ "error": format!("invalid JSON body: {e}") }));
        }
    };

    let (items_slice, mut payload_obj, needs_rewrite) = match &parsed {
        Value::Object(map) => match map.get("items").and_then(Value::as_array) {
            Some(arr) => (arr.clone(), map.clone(), false),
            None => {
                if map.contains_key("itemType") || map.contains_key("title") {
                    let items = vec![parsed.clone()];
                    let mut obj = Map::new();
                    obj.insert("items".into(), Value::Array(items.clone()));
                    (items, obj, true)
                } else {
                    return json_resp(400, &json!({ "error": "items must be an array" }));
                }
            }
        },
        Value::Array(arr) => {
            let mut obj = Map::new();
            obj.insert("items".into(), Value::Array(arr.clone()));
            (arr.clone(), obj, true)
        }
        _ => return json_resp(400, &json!({ "error": "items must be an array" })),
    };

    let existing_sid = payload_obj
        .get("sessionID")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => {
                if *b {
                    "true".to_owned()
                } else {
                    "false".to_owned()
                }
            }
            _ => String::new(),
        })
        .filter(|s| !s.is_empty());

    let (session_id, rewritten_req) = if let Some(sid) = existing_sid {
        if needs_rewrite {
            let mut forwarded = req.clone();
            forwarded.body =
                Some(serde_json::to_vec(&Value::Object(payload_obj)).unwrap_or_default());
            (sid, Some(forwarded))
        } else {
            (sid, None)
        }
    } else {
        static SYNTH_SESSION_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let mut sid = format!(
            "zn-save-{}",
            SYNTH_SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        while sessions.get(&sid).is_some() {
            sid = format!(
                "zn-save-{}",
                SYNTH_SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
            );
        }
        payload_obj.insert("sessionID".into(), Value::String(sid.clone()));
        let mut forwarded = req.clone();
        forwarded.body = Some(serde_json::to_vec(&Value::Object(payload_obj)).unwrap_or_default());
        (sid, Some(forwarded))
    };

    let offline = is_offline_env();
    let disabled = DisabledHttpBackend;
    let http_ref: &dyn HttpBackend = if offline { &disabled } else { http_backend };
    let ctx = ConnectorCtx {
        db,
        fs: &NativeFs,
        http: http_ref,
        state: ui_selection.connector_state(),
        sessions: sessions.as_ref(),
        db_file: db_path,
        storage_cfg: None,
        files_cfg: None,
        zotero_base: None,
        styles_dir: None,
        clock: None,
        extra_integration_origins: None,
        find_full_text: None,
        recognize: None,
    };

    let effective_req = rewritten_req.as_ref().unwrap_or(req);
    let res = connector_save_items(&ctx, effective_req);
    if res.status != 201 {
        return res;
    }

    let saved_keys = sessions
        .get(&session_id)
        .and_then(|s_arc| {
            let s = s_arc.lock().unwrap_or_else(|e| e.into_inner());
            s.top_level_keys(db).ok()
        })
        .unwrap_or_default();
    let saved_titles: Vec<String> = items_slice
        .iter()
        .filter_map(Value::as_object)
        .map(|obj| {
            obj.get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        })
        .collect();

    if !saved_keys.is_empty() {
        ui_selection.bump_rev();
        prewarm_saved_items_favicons(&parsed, &items_slice);
    }
    let proxy_event = if saved_keys.is_empty() {
        None
    } else {
        detected_proxy(&parsed, &items_slice)
    };

    if let Ok(mut queue) = events.lock() {
        queue.push(ConnectorEvent::ItemsSaved {
            keys: saved_keys.clone(),
            titles: saved_titles,
            raw_items: items_slice,
        });
        queue.extend(proxy_event);
    }

    let mut out = json_resp(
        201,
        &json!({
            "saved": saved_keys,
            "count": saved_keys.len()
        }),
    );
    for (k, v) in res.headers {
        if !k.eq_ignore_ascii_case("content-type") {
            out.headers.entry(k).or_insert(v);
        }
    }
    out
}

    fn detected_proxy(payload: &Value, items: &[Value]) -> Option<ConnectorEvent> {
        let proxy = proxy_from(payload.get("proxy"))?;
        let scheme = ProxyScheme::parse(&proxy.scheme)?;
        let proxy_host = scheme.proxy_host()?;
        let publisher_host = |url: &str| {
            let proper = scheme.from_proxy(url, &proxy.hosts);
            let parsed = ParsedUrl::parse(proper.as_deref().unwrap_or(url)).ok()?;
            if !matches!(parsed.scheme.as_str(), "http" | "https") || parsed.userinfo.is_some() {
                return None;
            }
            let host = parsed.hostname;
            (host != proxy_host
                && !host
                    .strip_suffix(proxy_host.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.')))
            .then_some(host)
        };
        let sources = payload
            .get("uri")
            .into_iter()
            .chain(items.iter().filter_map(|item| item.get("url")));
        let host = sources
            .filter_map(Value::as_str)
            .find_map(publisher_host)
            .or_else(|| {
                proxy
                    .hosts
                    .iter()
                    .find(|host| !host.trim().is_empty())
                    .cloned()
            })?;
        Some(ConnectorEvent::ProxyDetected {
            scheme: proxy.scheme,
            host,
        })
}

/// The fields of a `POST /api/add/url` body that help pre-warm the saved page's favicon.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddUrlHints {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    doi: Option<String>,
    /// The browser tab's `favIconUrl`.
    #[serde(default, alias = "faviconUrl")]
    fav_icon_url: Option<String>,
}

impl AddUrlHints {
    /// Reads the hints; a body that does not parse gives none (the add itself already succeeded).
    fn from_request(req: &ApiRequest) -> Self {
        req.body
            .as_deref()
            .and_then(|body| serde_json::from_slice(body).ok())
            .unwrap_or_default()
    }
}

fn non_empty_str<'a>(value: Option<&'a Value>) -> Option<&'a str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Queues a background favicon fetch for a saved item's site (never blocks the request).
fn prewarm_saved_item_favicon(data: &Value, hints: &AddUrlHints) {
    let url = non_empty_str(data.get("url")).or(hints.url.as_deref());
    let doi = non_empty_str(data.get("DOI")).or(hints.doi.as_deref());
    zn_http_fetch::favicon_cache::prewarm_favicon_for_url(url, doi, hints.fav_icon_url.as_deref());
}

/// `POST /connector/saveItems`: one favicon pre-warm per saved item, using the item's own
/// `favIconUrl` or the request's top-level one.
fn prewarm_saved_items_favicons(payload: &Value, items: &[Value]) {
    let shared_icon = non_empty_str(payload.get("favIconUrl"))
        .or_else(|| non_empty_str(payload.get("faviconUrl")));
    for item in items {
        let icon = non_empty_str(item.get("favIconUrl"))
            .or_else(|| non_empty_str(item.get("faviconUrl")))
            .or(shared_icon);
        zn_http_fetch::favicon_cache::prewarm_favicon_for_url(
            non_empty_str(item.get("url")),
            non_empty_str(item.get("DOI")),
            icon,
        );
    }
}

/// PDF attachment keys a successful `/api/add/*` response created: `pdfAttachmentKey` of
/// `POST /api/add/url`, or the stored PDF of `POST /api/add/file`.
fn added_pdf_attachment_keys(path: &str, response: &Value) -> Vec<String> {
    match path.trim_end_matches('/') {
        "/api/add/url" => non_empty_str(response.get("pdfAttachmentKey"))
            .map(|key| vec![key.to_owned()])
            .unwrap_or_default(),
        "/api/add/file" => {
            let Some(data) = response.get("data") else {
                return Vec::new();
            };
            let is_pdf = non_empty_str(data.get("contentType"))
                .is_some_and(|ct| ct.eq_ignore_ascii_case("application/pdf"));
            match non_empty_str(data.get("key")) {
                Some(key) if is_pdf => vec![key.to_owned()],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod prewarm_hint_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pdf_keys_come_from_add_url_and_pdf_add_file_responses() {
        let keys = |path: &str, response: Value| added_pdf_attachment_keys(path, &response);
        assert_eq!(
            keys("/api/add/url", json!({ "item": {}, "pdfAttachmentKey": "PDF1" })),
            vec!["PDF1"]
        );
        assert!(keys("/api/add/url", json!({ "pdfAttached": false, "pdfAttachmentKey": "" })).is_empty());
        assert_eq!(
            keys(
                "/api/add/file/",
                json!({ "data": { "key": "ATT1", "contentType": "application/pdf" } })
            ),
            vec!["ATT1"]
        );
        assert!(
            keys(
                "/api/add/file",
                json!({ "data": { "key": "ATT2", "contentType": "text/html" } })
            )
            .is_empty()
        );
        assert!(keys("/api/add/identifier", json!({ "pdfAttachmentKey": "X" })).is_empty());
    }

    #[test]
    fn add_url_hints_read_the_tab_favicon_and_ignore_bad_bodies() {
        let req = |body: &[u8]| ApiRequest {
            method: "POST".into(),
            path: "/api/add/url".into(),
            query: Default::default(),
            headers: Default::default(),
            body: Some(body.to_vec()),
        };
        let hints = AddUrlHints::from_request(&req(
            br#"{"url":"https://a.org/x","faviconUrl":"https://a.org/f.png","html":"<p>","tags":["t"]}"#,
        ));
        assert_eq!(hints.url.as_deref(), Some("https://a.org/x"));
        assert_eq!(hints.fav_icon_url.as_deref(), Some("https://a.org/f.png"));
        let hints = AddUrlHints::from_request(&req(br#"{"favIconUrl":"data:image/png;base64,AA=="}"#));
        assert_eq!(hints.fav_icon_url.as_deref(), Some("data:image/png;base64,AA=="));
        assert!(AddUrlHints::from_request(&req(b"not json")).url.is_none());
    }
}

fn parse_csv_query(req: &ApiRequest, key: &str) -> Vec<String> {
    req.query
        .get(key)
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn build_list_options_from_query(req: &ApiRequest) -> ListOptions {
    let limit = req
        .query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|n| n.clamp(1, 1000));
    let offset = req
        .query
        .get("offset")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|n| n.max(0));
        let library = req.query.get("library").and_then(|s| s.parse::<i64>().ok());

    ListOptions {
        library,
        collection: req
            .query
            .get("collection")
            .filter(|s| !s.is_empty())
            .cloned(),
        tag: req.query.get("tag").filter(|s| !s.is_empty()).cloned(),
        tags: None,
        q: req.query.get("q").filter(|s| !s.is_empty()).cloned(),
        qmode: req.query.get("qmode").filter(|s| !s.is_empty()).cloned(),
        sort: req.query.get("sort").filter(|s| !s.is_empty()).cloned(),
        dir: req.query.get("dir").filter(|s| !s.is_empty()).cloned(),
        then: req.query.get("then").filter(|s| !s.is_empty()).cloned(),
        limit,
        offset,
            unfiled: req
                .query
                .get("unfiled")
                .is_some_and(|v| v == "1" || v == "true"),
        publications: req
            .query
            .get("publications")
            .is_some_and(|v| v == "1" || v == "true"),
            trash: req
                .query
                .get("trash")
                .is_some_and(|v| v == "1" || v == "true"),
        fields: parse_csv_query(req, "fields"),
        include: parse_csv_query(req, "include"),
        extra_filter: None,
    }
}

fn handle_list_items(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let opts = build_list_options_from_query(req);
    match list_items(db, &opts) {
        Ok(list) => json_resp(200, &list),
        Err(e) => json_resp(400, &json!({ "error": e.to_string() })),
    }
}

fn handle_get_item_detail(db: &dyn SqlBackend, key: &str) -> ApiResponse {
    if !is_valid_key_token(key) {
        return json_resp(400, &json!({ "error": "invalid item key" }));
    }
    match get_item_detail(db, key) {
        Ok(Some(detail)) => json_resp(200, &detail),
        Ok(None) => json_resp(404, &json!({ "error": "item not found" })),
        Err(e) => json_resp(500, &json!({ "error": e.to_string() })),
    }
}

fn handle_items_index(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let opts = build_list_options_from_query(req);
    if let Some(key) = req
        .query
        .get("key")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_valid_key_token(key) {
            return json_resp(400, &json!({ "error": "key is required" }));
        }
        return match item_index(db, key, &opts) {
            Ok(idx) => json_resp(200, &json!({ "index": idx })),
            Err(e) => json_resp(400, &json!({ "error": e.to_string() })),
        };
    }

    // When `key` is omitted, return a lightweight item index for fast Office.js citation search.
    let mut index_opts = opts;
    if index_opts.limit.is_none() {
        index_opts.limit = Some(500);
    }
    if !index_opts.fields.iter().any(|f| f == "DOI") {
        index_opts.fields.push("DOI".to_owned());
    }
    match list_items(db, &index_opts) {
        Ok(list) => {
            let entries: Vec<Value> = list
                .items
                .into_iter()
                .filter(|it| {
                        !matches!(it.item_type.as_str(), "attachment" | "note" | "annotation")
                })
                .map(|it| {
                    let doi = it
                        .fields
                        .as_ref()
                        .and_then(|f| f.get("DOI"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    json!({
                        "key": it.key,
                        "itemType": it.item_type,
                        "title": it.title,
                        "creatorsSummary": it.creators_summary,
                        "year": it.year,
                        "publication": it.publication,
                        "dateAdded": it.date_added,
                        "doi": doi,
                    })
                })
                .collect();
            json_resp(
                200,
                &json!({
                    "total": list.total,
                    "items": entries,
                }),
            )
        }
        Err(e) => json_resp(400, &json!({ "error": e.to_string() })),
    }
}

/// `GET /api/items/lookup?url=&doi=&pmid=&arxiv=&library=`: the saved top-level item that matches.
fn handle_items_lookup(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let param = |name: &str| {
        req.query
            .get(name)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    };
    let (url, canonical_url, doi, pmid, arxiv) = (
        param("url"),
        param("canonicalUrl"),
        param("doi"),
        param("pmid"),
        param("arxiv"),
    );
    if url.is_none()
        && canonical_url.is_none()
        && doi.is_none()
        && pmid.is_none()
        && arxiv.is_none()
    {
        return json_resp(
            400,
            &json!({ "error": "url, doi, pmid, or arxiv is required" }),
        );
    }
    let library_id = match param("library") {
        Some(v) => match zn_db::db::libraries::resolve_library_str(db, Some(v)) {
            Ok(id) => Some(id),
            Err(e) => return zn_base::http::error_response(&e),
        },
        None => None,
    };
    let mut item = match lookup_existing_item(
        db,
        &LookupItemQuery {
            url: url.or(canonical_url),
            doi,
            pmid,
            arxiv,
            library_id,
        },
    ) {
        Ok(found) => found,
        Err(e) => return zn_base::http::error_response(&e),
    };
    if item.is_none()
        && url.is_some()
        && let Some(canon) = canonical_url
        && url != Some(canon)
    {
        match lookup_existing_item(
            db,
            &LookupItemQuery {
                url: Some(canon),
                doi: None,
                pmid: None,
                arxiv: None,
                library_id,
            },
        ) {
            Ok(found) => item = found,
            Err(e) => return zn_base::http::error_response(&e),
        }
    }
    json_resp(200, &json!({ "found": item.is_some(), "item": item }))
}

fn query_single_text(db: &dyn SqlBackend, sql: &str) -> Option<String> {
    db.query_rows(sql, &[])
        .ok()
            .and_then(|rows| {
                rows.first()
                    .and_then(|r| r.get_str("value"))
                    .map(str::to_owned)
            })
        .filter(|s| !s.trim().is_empty())
}

fn detect_user_id_from_db(db: &dyn SqlBackend) -> Option<String> {
        if let Some(linked) = query_single_text(
            db,
            "SELECT value FROM sync_state WHERE name = 'web_user_id'",
        ) {
        let trimmed = linked.trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Some(trimmed.to_owned());
        }
    }
    let Ok(rows) = db.query_rows(
        "SELECT json_extract(data, '$.relations') AS r FROM items WHERE data LIKE '%zotero.org/users/%' LIMIT 400",
        &[],
    ) else {
        return None;
    };
    let mut votes: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let Some(rel) = row.get_str("r") else {
            continue;
        };
        let mut search = rel;
        while let Some(pos) = search.find("zotero.org/users/") {
            let after = &search[pos + "zotero.org/users/".len()..];
            let digits_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 && after.as_bytes().get(digits_len) == Some(&b'/') {
                let uid = &after[..digits_len];
                *votes.entry(uid.to_owned()).or_insert(0) += 1;
            }
            search = after;
        }
    }
    votes
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(uid, _)| uid)
}

    fn handle_get_library(
        db: &dyn SqlBackend,
        db_path: Option<&str>,
        req: &ApiRequest,
    ) -> ApiResponse {
        let include_count = match req
            .query
            .get("count")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
        Some("0" | "false" | "no") => false,
        _ => true,
    };
    let effective_path = db_path.filter(|p| !p.trim().is_empty() && *p != ":memory:");
        let library_key =
            query_single_text(db, "SELECT value FROM meta WHERE name = 'library_key'");
    let user_id = detect_user_id_from_db(db);

    let mut payload = Map::new();
    payload.insert(
        "dbPath".to_owned(),
        effective_path
            .map(|p| Value::String(p.to_owned()))
            .unwrap_or(Value::Null),
    );
    payload.insert(
        "libraryKey".to_owned(),
        library_key.map(Value::String).unwrap_or(Value::Null),
    );
    payload.insert(
        "userId".to_owned(),
        user_id.map(Value::String).unwrap_or(Value::Null),
    );
    payload.insert(
        "version".to_owned(),
        Value::String(env!("CARGO_PKG_VERSION").to_owned()),
    );
    if include_count {
        let top_count = db
            .query_rows(
                "SELECT COUNT(*) AS n FROM items WHERE deleted = 0 AND parent_key IS NULL AND item_type NOT IN ('attachment','note','annotation')",
                &[],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("n")))
            .unwrap_or(0);
        payload.insert("items".to_owned(), Value::Number(top_count.into()));
    }
    json_resp(200, &Value::Object(payload))
}

fn handle_get_libraries(db: &dyn SqlBackend) -> ApiResponse {
    match list_libraries(db, false) {
        Ok(libs) => {
            let entries: Vec<Value> = libs
                .into_iter()
                .map(|l| {
                    let mut m = serde_json::to_value(&l)
                        .ok()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default();
                    m.insert("pending".to_owned(), json!(0));
                    Value::Object(m)
                })
                .collect();
            json_resp(200, &json!({ "libraries": entries }))
        }
        Err(e) => json_resp(500, &json!({ "error": e.to_string() })),
    }
}

fn parse_zotero_uri(uri: &str) -> Option<(String, String)> {
    let trimmed = uri.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let rest = rest
        .strip_prefix("www.zotero.org/")
        .or_else(|| rest.strip_prefix("zotero.org/"))?;
    let (scope, key) = rest.rsplit_once("/items/")?;
    if !is_valid_key_token(key) {
        return None;
    }
    let valid_scope = if let Some(u) = scope.strip_prefix("users/local/") {
        !u.is_empty()
            && u.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    } else if let Some(u) = scope.strip_prefix("users/") {
        !u.is_empty()
            && u.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    } else if let Some(g) = scope.strip_prefix("groups/") {
        !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit())
    } else {
        false
    };
    if !valid_scope {
        return None;
    }
    Some((scope.to_owned(), key.to_owned()))
}

    fn identity_aliases(
        uri: &str,
        library_key: Option<&str>,
        user_id: Option<&str>,
    ) -> Vec<String> {
    let Some((scope, key)) = parse_zotero_uri(uri) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(3);
    let primary = format!("http://zotero.org/{scope}/items/{key}");
    out.push(primary);
    if scope.starts_with("users/") {
        if let Some(lk) = library_key.filter(|s| !s.is_empty()) {
            let local = format!("http://zotero.org/users/local/{lk}/items/{key}");
            if !out.contains(&local) {
                out.push(local);
            }
        }
        if let Some(uid) = user_id.filter(|s| !s.is_empty()) {
            let user = format!("http://zotero.org/users/{uid}/items/{key}");
            if !out.contains(&user) {
                out.push(user);
            }
        }
    }
    out
}

fn like_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn handle_items_by_uri(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let body: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
            Err(e) => {
                return json_resp(400, &json!({ "error": format!("invalid JSON body: {e}") }));
            }
    };
    let Some(uris) = body.get("uris").and_then(Value::as_array) else {
        return json_resp(200, &json!({}));
    };

        let library_key =
            query_single_text(db, "SELECT value FROM meta WHERE name = 'library_key'");
    let explicit_uid = body
        .get("userId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_owned);
    let uid = explicit_uid.or_else(|| detect_user_id_from_db(db));

    let mut out = Map::new();
    for raw_u in uris.iter().take(50) {
        let Some(u) = raw_u.as_str() else {
            continue;
        };
        let aliases = identity_aliases(u, library_key.as_deref(), uid.as_deref());
        let mut matched: Option<String> = None;
        for alias in &aliases {
            let pat = format!("%\"dc:replaces\":%{}\"%", like_literal(alias));
            if let Ok(rows) = db.query_rows(
                "SELECT key FROM items WHERE deleted = 0 AND parent_key IS NULL AND data LIKE ? ESCAPE '\\' LIMIT 1",
                &[SqlValue::Text(pat)],
            ) {
                if let Some(found) = rows.first().and_then(|r| r.get_str("key")) {
                    matched = Some(found.to_owned());
                    break;
                }
            }
        }
        if matched.is_none() {
            if let Some((_, key)) = parse_zotero_uri(u) {
                if let Ok(rows) = db.query_rows(
                    "SELECT key FROM items WHERE key = ? AND deleted = 0 AND parent_key IS NULL LIMIT 1",
                    &[SqlValue::Text(key)],
                ) {
                    if let Some(found) = rows.first().and_then(|r| r.get_str("key")) {
                        matched = Some(found.to_owned());
                    }
                }
            }
        }
        if let Some(item_key) = matched {
            out.insert(u.to_owned(), Value::String(item_key));
        }
    }

    json_resp(200, &Value::Object(out))
}

fn handle_searches_run(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let body: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
            Err(e) => {
                return json_resp(400, &json!({ "error": format!("invalid JSON body: {e}") }));
            }
    };
    let Some(obj) = body.as_object() else {
        return json_resp(400, &json!({ "error": "body must be an object" }));
    };

    let def = match normalize_search(&body) {
        Ok(d) => d,
        Err(e) => return json_resp(400, &json!({ "error": e.to_string() })),
    };
    let compiled = match compile_search_now(db, &def) {
        Ok(c) => c,
        Err(e) => return json_resp(400, &json!({ "error": e.to_string() })),
    };

    let str_list = |k: &str| -> Vec<String> {
        obj.get(k)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };

    let library = obj.get("library").and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    });
    let limit = obj
        .get("limit")
        .and_then(Value::as_i64)
        .map(|n| n.clamp(1, 1000));
    let offset = obj.get("offset").and_then(Value::as_i64).map(|n| n.max(0));

    let opts = ListOptions {
        library,
        sort: obj.get("sort").and_then(Value::as_str).map(str::to_owned),
        dir: obj.get("dir").and_then(Value::as_str).map(str::to_owned),
        then: obj.get("then").and_then(Value::as_str).map(str::to_owned),
        limit,
        offset,
        fields: str_list("fields"),
        include: str_list("include"),
        extra_filter: Some(ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        }),
        ..Default::default()
    };

    match list_items(db, &opts) {
        Ok(list) => json_resp(200, &list),
        Err(e) => json_resp(400, &json!({ "error": e.to_string() })),
    }
}

fn handle_files_settings(db_path: Option<&str>) -> ApiResponse {
    let effective_path = db_path.filter(|p| !p.trim().is_empty() && *p != ":memory:");
    let size_bytes = effective_path
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    json_resp(
        200,
        &json!({
            "library": {
                "dbPath": effective_path,
                "configPath": Value::Null,
                "sizeBytes": size_bytes,
            },
            "zotero": {
                "dataDir": "",
                "source": "zotero",
                "configured": Value::Null,
            },
            "baseDir": {
                "mode": "none",
                "configured": Value::Null,
                "effective": Value::Null,
                "stored": { "relative": 0, "absolute": 0 },
            },
            "storage": {},
        }),
    )
}

fn handle_websync_status(db: &dyn SqlBackend) -> ApiResponse {
    let user_id = detect_user_id_from_db(db);
        let key_set = query_single_text(
            db,
            "SELECT value FROM sync_state WHERE name = 'web_api_key'",
        )
        .is_some();
    let account = match user_id.as_deref().and_then(|u| u.parse::<i64>().ok()) {
        Some(uid) => json!({ "keySet": key_set, "userId": uid }),
        None => json!({ "keySet": key_set }),
    };
    let groups: Vec<Value> = list_libraries(db, false)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.library_type == LibraryType::Group)
        .map(|g| {
            json!({
                "id": g.id,
                "groupId": g.group_id,
                "name": g.name,
            })
        })
        .collect();
    json_resp(
        200,
        &json!({
            "mode": "zotero-org",
            "account": account,
            "push": false,
            "files": "off",
            "pending": 0,
            "conflicts": 0,
            "busy": false,
            "groups": groups,
        }),
    )
}

fn is_offline_env() -> bool {
    std::env::var("ZN_OFFLINE").as_deref() == Ok("1")
}

fn wants_raw_xml(req: &ApiRequest) -> bool {
    if req
        .query
        .get("format")
        .is_some_and(|v| v.eq_ignore_ascii_case("xml"))
        || req
            .query
            .get("raw")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if let Some(accept) = req.headers.get("accept") {
        let lower = accept.to_ascii_lowercase();
        let asks_xml = lower.contains("application/xml")
            || lower.contains("text/xml")
            || lower.contains("application/vnd.citationstyles.style+xml");
        let asks_json = lower.contains("application/json");
        if asks_xml && !asks_json {
            return true;
        }
    }
    false
}

fn is_valid_style_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || id.len() > 121 || id.contains("..") {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_locale_tag(lang: &str) -> bool {
    let parts: Vec<&str> = lang.split('-').collect();
    match parts.as_slice() {
        [primary] => {
            (2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_lowercase())
        }
        [primary, region] => {
            (2..=3).contains(&primary.len())
                && primary.bytes().all(|b| b.is_ascii_lowercase())
                && (2..=4).contains(&region.len())
                && region
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        }
        _ => false,
    }
}

fn xml_resp(status: u16, xml: String) -> ApiResponse {
    let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_owned(),
            "application/xml; charset=utf-8".to_owned(),
        );
    ApiResponse {
        status,
        headers,
        body: xml.into_bytes(),
    }
}

fn handle_cite_style_xml(style_id: &str, req: &ApiRequest) -> ApiResponse {
    if !is_valid_style_id(style_id) {
            return json_resp(
                400,
                &json!({ "error": format!("invalid style id: {style_id}") }),
            );
    }
    // The same XML the citation engines use (user folders first, then the bundled official
    // styles), so a formatter in the add-in matches Zinc's own output.
    let Some(xml) = resolve_style_xml(style_id) else {
        return json_resp(
            404,
            &json!({ "error": format!("style \"{style_id}\" not found") }),
        );
    };
    if wants_raw_xml(req) {
        xml_resp(200, xml)
    } else {
        json_resp(200, &json!({ "id": style_id, "xml": xml }))
    }
}

fn handle_cite_locale_xml(lang: &str, req: &ApiRequest) -> ApiResponse {
    if !is_valid_locale_tag(lang) {
        return if wants_raw_xml(req) {
            json_resp(400, &json!({ "error": format!("invalid locale: {lang}") }))
        } else {
            json_resp(200, &json!({ "lang": lang, "xml": Value::Null }))
        };
    }

    let xml = csl_locale_xml(lang);
    if wants_raw_xml(req) {
        xml_resp(200, xml)
    } else {
        json_resp(200, &json!({ "lang": lang, "xml": xml }))
    }
}

fn normalize_doi_param(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
        "DOI:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    if s.is_empty() || !s.starts_with("10.") || !s.contains('/') {
        return None;
    }
    Some(s.to_owned())
}

fn doi_in_url_path(doi: &str) -> String {
    doi.split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn reconstruct_oa_abstract(inv: &Map<String, Value>) -> Option<String> {
    let mut positioned: Vec<(usize, &str)> = Vec::new();
    for (word, positions) in inv {
        if let Some(arr) = positions.as_array() {
            for p in arr {
                if let Some(idx) = p.as_u64() {
                    positioned.push((idx as usize, word.as_str()));
                }
            }
        }
    }
    if positioned.is_empty() {
        return None;
    }
    positioned.sort_by_key(|(idx, _)| *idx);
    let text = positioned
        .into_iter()
        .map(|(_, w)| w)
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn format_display_author_initials(display: &str) -> String {
    let parts: Vec<&str> = display.split_whitespace().collect();
    if parts.len() < 2 {
        return display.trim().to_owned();
    }
    let family = parts[parts.len() - 1];
    let initials: String = parts[..parts.len() - 1]
        .iter()
        .filter_map(|p| p.chars().find(|c| c.is_alphabetic()))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    format!("{family} {initials}").trim().to_owned()
}

    fn oa_work_to_reference_detail(
        w: &Value,
        fallback_doi: Option<&str>,
    ) -> Option<Map<String, Value>> {
    let obj = w.as_object()?;
    let doi = obj
        .get("doi")
        .and_then(Value::as_str)
        .and_then(normalize_doi_param)
        .or_else(|| fallback_doi.map(str::to_owned));
    let title = obj
        .get("title")
        .or_else(|| obj.get("display_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let authors: Vec<String> = obj
        .get("authorships")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(6)
                .filter_map(|a| a.get("author")?.get("display_name")?.as_str())
                .map(format_display_author_initials)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let year = obj.get("publication_year").and_then(Value::as_i64);
    let venue = obj
        .get("primary_location")
        .and_then(|l| l.get("source"))
        .and_then(|s| s.get("display_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let url = doi
        .as_ref()
        .map(|d| format!("https://doi.org/{d}"))
        .or_else(|| {
            obj.get("primary_location")
                .and_then(|l| l.get("landing_page_url"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let oa_url = obj
        .get("open_access")
        .and_then(|oa| oa.get("oa_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let abstract_text = obj
        .get("abstract_inverted_index")
        .and_then(Value::as_object)
        .and_then(reconstruct_oa_abstract);

    let mut out = Map::new();
    out.insert("index".to_owned(), json!(0));
    if let Some(d) = doi {
        out.insert("doi".to_owned(), Value::String(d));
    }
    if let Some(t) = title {
        out.insert("title".to_owned(), Value::String(t));
    }
    if !authors.is_empty() {
        out.insert("authors".to_owned(), json!(authors));
    }
    if let Some(y) = year {
        out.insert("year".to_owned(), json!(y));
    }
    if let Some(v) = venue {
        out.insert("venue".to_owned(), Value::String(v));
    }
    if let Some(u) = url {
        out.insert("url".to_owned(), Value::String(u));
    }
    if let Some(oau) = oa_url {
        out.insert("openAccessUrl".to_owned(), Value::String(oau));
    }
    if let Some(abs) = abstract_text {
        out.insert("abstract".to_owned(), Value::String(abs));
    }
    if let Some(c) = obj.get("cited_by_count").and_then(Value::as_i64) {
        out.insert("citedByCount".to_owned(), json!(c));
    }
    if let Some(r) = obj.get("referenced_works_count").and_then(Value::as_i64) {
        out.insert("referenceCount".to_owned(), json!(r));
    }
        if let Some(ty) = obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
        out.insert("type".to_owned(), Value::String(ty.to_owned()));
    }
    Some(out)
}

fn crossref_work_to_reference_detail(msg: &Value, doi: &str) -> Option<Map<String, Value>> {
    let obj = msg.as_object()?;
    let title = obj
        .get("title")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(strip_html_tags)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let authors: Vec<String> = obj
        .get("author")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(6)
                .filter_map(|a| {
                    if let Some(family) = a.get("family").and_then(Value::as_str) {
                        let given = a.get("given").and_then(Value::as_str).unwrap_or("");
                        let initials: String = given
                            .split(|c: char| c.is_whitespace() || c == '.' || c == '-')
                            .filter_map(|p| p.chars().next())
                            .map(|c| c.to_ascii_uppercase())
                            .collect();
                        Some(format!("{family} {initials}").trim().to_owned())
                    } else {
                        a.get("name").and_then(Value::as_str).map(str::to_owned)
                    }
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let year = obj
        .get("issued")
        .or_else(|| obj.get("published-print"))
        .or_else(|| obj.get("published-online"))
        .and_then(|d| d.get("date-parts"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_i64);
    let venue = obj
        .get("container-title")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let abstract_text = obj
        .get("abstract")
        .and_then(Value::as_str)
        .map(|raw| {
            let cleaned = strip_html_tags(raw);
            let trimmed = cleaned.trim();
            trimmed
                .strip_prefix("Abstract")
                .or_else(|| trimmed.strip_prefix("ABSTRACT"))
                .unwrap_or(trimmed)
                .trim()
                .to_owned()
        })
        .filter(|s| !s.is_empty());

    let mut out = Map::new();
    out.insert("index".to_owned(), json!(0));
    out.insert("doi".to_owned(), Value::String(doi.to_owned()));
        out.insert(
            "url".to_owned(),
            Value::String(format!("https://doi.org/{doi}")),
        );
    if let Some(t) = title {
        out.insert("title".to_owned(), Value::String(t));
    }
    if !authors.is_empty() {
        out.insert("authors".to_owned(), json!(authors));
    }
    if let Some(y) = year {
        out.insert("year".to_owned(), json!(y));
    }
    if let Some(v) = venue {
        out.insert("venue".to_owned(), Value::String(v));
    }
    if let Some(abs) = abstract_text {
        out.insert("abstract".to_owned(), Value::String(abs));
    }
    if let Some(c) = obj.get("is-referenced-by-count").and_then(Value::as_i64) {
        out.insert("citedByCount".to_owned(), json!(c));
    }
    if let Some(r) = obj.get("references-count").and_then(Value::as_i64) {
        out.insert("referenceCount".to_owned(), json!(r));
    }
        if let Some(ty) = obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
        out.insert("type".to_owned(), Value::String(ty.to_owned()));
    }
    Some(out)
}

fn handle_references_lookup(
    db: &dyn SqlBackend,
    http_backend: &UreqHttpBackend,
    req: &ApiRequest,
) -> ApiResponse {
    handle_references_lookup_with_offline(db, http_backend, req, is_offline_env())
}

fn handle_references_lookup_with_offline(
    db: &dyn SqlBackend,
    http_backend: &UreqHttpBackend,
    req: &ApiRequest,
    offline: bool,
) -> ApiResponse {
    let raw_doi = req.query.get("doi").map(String::as_str).unwrap_or("");
    let doi = normalize_doi_param(raw_doi);
    let title = req
        .query
        .get("title")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    if doi.is_none() && title.is_none() {
        return json_resp(400, &json!({ "error": "doi or title is required" }));
    }

    if offline {
        return json_resp(
            503,
            &json!({
                "error": "reference lookup unavailable in offline mode (ZN_OFFLINE=1)",
                "offline": true
            }),
        );
    }

    let oa_select = "id,doi,title,authorships,publication_year,primary_location,open_access,cited_by_count,referenced_works_count,abstract_inverted_index,type";
    let mut detail: Option<Map<String, Value>> = None;
    let mut network_error: Option<String> = None;

    if let Some(ref d) = doi {
        let oa_url = format!(
            "https://api.openalex.org/works/doi:{}?select={oa_select}",
            doi_in_url_path(d)
        );
        match http_backend.send(HttpRequest {
            method: "GET".to_owned(),
            url: oa_url,
            headers: BTreeMap::from([("Accept".to_owned(), "application/json".to_owned())]),
            body: None,
            timeout_ms: Some(5000),
        }) {
            Ok(resp) if resp.status == 200 => {
                if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                    detail = oa_work_to_reference_detail(&val, Some(d));
                }
            }
            Ok(_) => {}
            Err(e) => {
                network_error = Some(e.to_string());
            }
        }

        if detail.is_none() {
            let cr_url = format!("https://api.crossref.org/works/{}", doi_in_url_path(d));
            match http_backend.send(HttpRequest {
                method: "GET".to_owned(),
                url: cr_url,
                headers: BTreeMap::from([("Accept".to_owned(), "application/json".to_owned())]),
                body: None,
                timeout_ms: Some(5000),
            }) {
                Ok(resp) if resp.status == 200 => {
                    if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                        if let Some(msg) = val.get("message") {
                            detail = crossref_work_to_reference_detail(msg, d);
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    network_error = Some(e.to_string());
                }
            }
        }
    } else if let Some(t) = title {
        let oa_url = format!(
            "https://api.openalex.org/works?search={}&per-page=1&select={oa_select}",
            percent_encode(t)
        );
        match http_backend.send(HttpRequest {
            method: "GET".to_owned(),
            url: oa_url,
            headers: BTreeMap::from([("Accept".to_owned(), "application/json".to_owned())]),
            body: None,
            timeout_ms: Some(5000),
        }) {
            Ok(resp) if resp.status == 200 => {
                if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                    if let Some(first) = val
                        .get("results")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                    {
                        detail = oa_work_to_reference_detail(first, None);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                network_error = Some(e.to_string());
            }
        }
    }

    let Some(mut found) = detail else {
        return if let Some(err) = network_error {
                json_resp(
                    503,
                    &json!({ "error": format!("upstream lookup failed: {err}") }),
                )
        } else {
            json_resp(404, &json!({ "error": "reference not found" }))
        };
    };

    if let Some(found_doi) = found.get("doi").and_then(Value::as_str).map(str::to_owned) {
        if let Ok(rows) = db.query_rows(
            "SELECT key FROM items WHERE deleted = 0 AND parent_key IS NULL AND lower(json_extract(data, '$.DOI')) = lower(?) LIMIT 1",
            &[SqlValue::Text(found_doi)],
        ) {
            if let Some(in_lib_key) = rows.first().and_then(|r| r.get_str("key")) {
                found.insert("inLibraryKey".to_owned(), Value::String(in_lib_key.to_owned()));
            }
        }
    }

    json_resp(200, &Value::Object(found))
}

    fn handle_bbt_json_rpc(
        db: &dyn SqlBackend,
        ui_selection: &UiSelectionState,
        req: &ApiRequest,
    ) -> ApiResponse {
        let raw_bytes = req.body.as_deref().unwrap_or(&[]);
        let body: Value = match serde_json::from_slice(raw_bytes) {
            Ok(v) => v,
            Err(e) => return json_resp(200, &rpc_parse_error(&e.to_string())),
        };
        let mut host = AppBbtHost::new(ui_selection);
        let rpc_resp = handle_rpc(db, &NativeFs, &mut host, &body, false);
        json_resp(200, &rpc_resp)
    }

fn read_sqlite_data_version(db: &dyn SqlBackend) -> i64 {
    db.query_rows("PRAGMA data_version", &[])
        .ok()
        .and_then(|rows| {
            rows.first().and_then(|r| {
                r.get_i64("data_version").or_else(|| {
                    r.values().first().and_then(|v| match v {
                        SqlValue::Integer(n) => Some(*n),
                        _ => None,
                    })
                })
            })
        })
        .unwrap_or(0)
}

fn handle_get_ui_selection(
    db: &dyn SqlBackend,
    ui_selection: &Arc<UiSelectionState>,
) -> ApiResponse {
    let snap = ui_selection.snapshot();
    let ext = read_sqlite_data_version(db);
    let selection = ui_selection.connector_state().get_selection();
    let reveal = ui_selection.connector_state().get_reveal();

    json_resp(
        200,
        &json!({
            "kind": snap.kind,
            "key": snap.key,
            "collectionKey": snap.collection_key,
            "libraryId": snap.library_id,
            "ext": ext,
            "revealSeq": snap.reveal_seq,
            "rev": snap.rev,
            "selection": selection,
            "reveal": reveal,
        }),
    )
}

fn handle_post_ui_selection(
    ui_selection: &Arc<UiSelectionState>,
    req: &ApiRequest,
) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let body: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
            Err(e) => {
                return json_resp(400, &json!({ "error": format!("invalid JSON body: {e}") }));
            }
    };
    match ui_selection.apply_http_selection(&body) {
        Ok(snap) => json_resp(
            200,
            &json!({
                "ok": true,
                "rev": snap.rev,
                "kind": snap.kind,
                "key": snap.key,
                "collectionKey": snap.collection_key,
                "libraryId": snap.library_id,
                "revealSeq": snap.reveal_seq,
            }),
        ),
        Err(msg) => json_resp(400, &json!({ "error": msg })),
    }
}

fn readable_attachment_for_item(
    db: &dyn SqlBackend,
    asked: Option<&str>,
    parent: &str,
) -> Option<RevealOpen> {
    let rows = db
        .query_rows(
            "SELECT i.key, i.title, a.content_type
             FROM items i JOIN attachments a ON a.item_key = i.key
             WHERE i.parent_key = ? AND i.deleted = 0
               AND a.link_mode IN ('imported_file', 'imported_url', 'linked_file')",
            &[SqlValue::Text(parent.to_owned())],
        )
        .ok()?;
    let rank = |ct: &str| -> u8 {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("pdf") {
            0
        } else if lower.contains("epub") {
            1
        } else if lower.contains("html") {
            2
        } else {
            9
        }
    };
    let mut candidates: Vec<(u8, String, String)> = rows
        .into_iter()
        .filter_map(|r| {
            let key = r.get_str("key")?.to_owned();
            if let Some(want) = asked {
                if key != want {
                    return None;
                }
            }
            let ct = r.get_str("content_type").unwrap_or("");
            let rk = rank(ct);
            if rk >= 9 {
                return None;
            }
            let title = r.get_str("title").unwrap_or("").to_owned();
            Some((rk, key, title))
        })
        .collect();
    candidates.sort_by_key(|(rk, _, _)| *rk);
    candidates
        .into_iter()
        .next()
        .map(|(_, key, title)| RevealOpen { key, title })
}

fn handle_ui_reveal(
    db: &dyn SqlBackend,
    ui_selection: &Arc<UiSelectionState>,
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    req: &ApiRequest,
) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let val: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
        Err(e) => return json_resp(400, &json!({ "error": format!("invalid JSON: {e}") })),
    };

    let raw_key = val
        .get("key")
        .or_else(|| val.get("itemKey"))
        .or_else(|| val.get("item_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_key_token(s))
        .map(str::to_owned);

    let Some(raw_key) = raw_key else {
        return json_resp(400, &json!({ "error": "key required" }));
    };

    // Resolve item in SQLite (following child -> parent if an attachment/note key was passed).
    let lookup_row = |k: &str| -> Option<(String, String, Option<String>, bool)> {
        let rows = db
            .query_rows(
                "SELECT key, title, parent_key, deleted FROM items WHERE key = ?",
                &[SqlValue::Text(k.to_owned())],
            )
            .ok()?;
        let row = rows.first()?;
        let key = row.get_str("key")?.to_owned();
        let title = row.get_str("title").unwrap_or("").to_owned();
        let parent_key = row
            .get_str("parent_key")
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let deleted = row.get_i64("deleted").unwrap_or(0) != 0;
        Some((key, title, parent_key, deleted))
    };

    let Some(asked_row) = lookup_row(&raw_key) else {
        return json_resp(404, &json!({ "error": "item not found" }));
    };
    let (resolved_key, resolved_title, asked_child_key) = if let Some(ref pk) = asked_row.2 {
        let Some(parent_row) = lookup_row(pk) else {
            return json_resp(404, &json!({ "error": "item not found" }));
        };
        if parent_row.3 {
            return json_resp(404, &json!({ "error": "item not found" }));
        }
        (parent_row.0, parent_row.1, Some(asked_row.0))
    } else {
        if asked_row.3 {
            return json_resp(404, &json!({ "error": "item not found" }));
        }
        (asked_row.0, asked_row.1, None)
    };

    let open_bool = val.get("open").and_then(Value::as_bool) == Some(true);
    let explicit_open_att = val
        .get("openAttachment")
        .or_else(|| val.get("open_attachment"))
        .and_then(|v| match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Bool(true) => Some("primary".to_owned()),
            _ => None,
        });
    let open_requested = open_bool || explicit_open_att.is_some();

    let preferred_att = explicit_open_att
        .as_deref()
        .filter(|s| *s != "primary")
        .or(asked_child_key.as_deref());
    let opened_info = if open_requested {
        readable_attachment_for_item(db, preferred_att, &resolved_key)
    } else {
        None
    };

    let opened_key = opened_info.as_ref().map(|o| o.key.clone());
    let event_open_attachment = if open_requested {
        opened_key
            .clone()
            .or(explicit_open_att)
            .or_else(|| Some("primary".to_owned()))
    } else {
        None
    };

    let (rev, seq) = ui_selection.record_reveal(&resolved_key, &resolved_title, opened_info);

    let reveal = RevealRequest {
        item_key: resolved_key,
        open_attachment: event_open_attachment,
    };

    if let Ok(mut queue) = events.lock() {
        queue.push(ConnectorEvent::Reveal(reveal.clone()));
    }

    json_resp(
        200,
        &json!({
            "ok": true,
            "rev": rev,
            "seq": seq,
            "opened": opened_key,
            "itemKey": reveal.item_key,
            "openAttachment": reveal.open_attachment
        }),
    )
}

fn json_resp<T: Serialize>(status: u16, value: &T) -> ApiResponse {
    let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_owned(),
            "application/json; charset=utf-8".to_owned(),
        );
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    ApiResponse {
        status,
        headers,
        body,
    }
}

fn parse_query_map(raw_query: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(q) = raw_query else {
        return map;
    };
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Maximum size for a local snapshot or EPUB file served to the embedded reader (128 MiB).
const MAX_READER_FILE_BYTES: u64 = 128 * 1024 * 1024;

fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for &b in raw.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn mime_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("xhtml" | "xht") => "application/xhtml+xml; charset=utf-8",
        Some("mhtml" | "mht") => "multipart/related",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("xml" | "opf" | "ncx") => "application/xml; charset=utf-8",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("pdf") => "application/pdf",
        Some("epub") => "application/epub+zip",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

fn binary_resp(status: u16, content_type: &str, body: Vec<u8>) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), content_type.to_owned());
    headers.insert("cache-control".to_owned(), "no-store".to_owned());
    ApiResponse {
        status,
        headers,
        body,
    }
}

const DESKTOP_SNAPSHOT_CSP: &str = "default-src 'none'; img-src 'self' data: blob: https: http:; style-src 'self' 'unsafe-inline' data: blob:; font-src 'self' data: blob:; form-action 'none';";

/// A `/reader/*` route.
type ReaderHandler = fn(&dyn SqlBackend, Option<&str>, &ApiRequest) -> ApiResponse;

/// For the files a saved page or book loads: they never run script, even opened on their own.
const ASSET_CSP: &str = "default-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; media-src 'self' data:; form-action 'none'; sandbox allow-same-origin";

/// A `200` from a `/reader/*` route, limited by the Content-Security-Policy `csp`.
fn reader_resp(content_type: &str, body: Vec<u8>, csp: &str) -> ApiResponse {
    let mut res = binary_resp(200, content_type, body);
    res.headers
        .insert("content-security-policy".to_owned(), csp.to_owned());
    res.headers
        .insert("x-content-type-options".to_owned(), "nosniff".to_owned());
    res
}

/// Reads a file [`reader_access`] allowed, up to [`MAX_READER_FILE_BYTES`].
fn read_reader_file(file: &Path) -> std::result::Result<Vec<u8>, ApiResponse> {
    let failed =
        |e: std::io::Error| json_resp(500, &json!({ "error": format!("failed to read file: {e}") }));
    if std::fs::metadata(file).map_err(failed)?.len() > MAX_READER_FILE_BYTES {
        return Err(json_resp(413, &json!({ "error": "file is too large" })));
    }
    std::fs::read(file).map_err(failed)
}

fn handle_reader_snapshot(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    req: &ApiRequest,
) -> ApiResponse {
    let Some(raw_path) = req
        .query
        .get("path")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return json_resp(400, &json!({ "error": "missing path query parameter" }));
    };

    let file = match reader_access::attachment_file(db, db_path, raw_path) {
        Ok(file) => file,
        Err(refusal) => return refusal.response(),
    };
    let mime = mime_type_for_path(&file);
    let bytes = match read_reader_file(&file) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };

    if mime.starts_with("text/html") || mime.starts_with("application/xhtml+xml") {
        let decoded = zn_epub::decode_snapshot_bytes(&bytes, None);
        let sanitized = zn_epub::sanitize_snapshot_html(
            &decoded.html,
            &zn_epub::SnapshotSanitizeOptions {
                csp: Some(DESKTOP_SNAPSHOT_CSP.to_owned()),
                extra_css: None,
            },
        );
        // The folder as the request named it: the canonical form is `\\?\…` on Windows.
        let html_out = if let Some(parent_dir) = Path::new(raw_path).parent() {
            let base_str = parent_dir.to_string_lossy();
            rewrite_html_relative_urls(&sanitized.html, |rel| {
                let (clean_rel, frag) = split_url_fragment(rel);
                let (path_only, _q) = clean_rel.split_once('?').unwrap_or((clean_rel, ""));
                if path_only.is_empty() || is_unsafe_relative_asset(path_only) {
                    return None;
                }
                let encoded = format!(
                    "/reader/asset?base={}&rel={}",
                    percent_encode_query_value(&base_str),
                    percent_encode_query_value(path_only)
                );
                if let Some(f) = frag {
                    Some(format!("{encoded}#{f}"))
                } else {
                    Some(encoded)
                }
            })
        } else {
            sanitized.html
        };
        return reader_resp(
            "text/html; charset=utf-8",
            html_out.into_bytes(),
            DESKTOP_SNAPSHOT_CSP,
        );
    }

    reader_resp(mime, bytes, ASSET_CSP)
}

fn is_unsafe_relative_asset(rel: &str) -> bool {
    let trimmed = rel.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        return true;
    }
    let normalized = trimmed.replace('\\', "/");
    let mut chars = normalized.chars();
    if matches!((chars.next(), chars.next()), (Some(c), Some(':')) if c.is_ascii_alphabetic()) {
        return true;
    }
    for seg in normalized.split('/') {
        let stripped = seg.trim_end_matches(['.', ' ']);
        if seg == ".." || stripped == ".." || seg.contains(':') {
            return true;
        }
    }
    false
}

fn clean_relative_asset_path(rel: &str) -> Option<PathBuf> {
    let (without_frag, _) = split_url_fragment(rel);
    let (path_only, _) = without_frag.split_once('?').unwrap_or((without_frag, ""));
    let decoded = percent_decode(path_only);
    if is_unsafe_relative_asset(&decoded) {
        return None;
    }
    let normalized = decoded.replace('\\', "/");
    let mut rel_buf = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.trim_end_matches(['.', ' ']) == ".." {
            return None;
        }
        rel_buf.push(seg);
    }
    if rel_buf.as_os_str().is_empty() {
        return None;
    }
    Some(rel_buf)
}

fn handle_reader_asset(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    req: &ApiRequest,
) -> ApiResponse {
    let Some(raw_base) = req
        .query
        .get("base")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return json_resp(400, &json!({ "error": "missing base query parameter" }));
    };
    let Some(raw_rel) = req
        .query
        .get("rel")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return json_resp(400, &json!({ "error": "missing rel query parameter" }));
    };

    let Some(clean_rel) = clean_relative_asset_path(raw_rel) else {
        return json_resp(403, &json!({ "error": "invalid relative asset path" }));
    };

    let file = match reader_access::attachment_asset(db, db_path, raw_base, &clean_rel) {
        Ok(file) => file,
        Err(refusal) => return refusal.response(),
    };
    match read_reader_file(&file) {
        Ok(bytes) => reader_resp(mime_type_for_path(&file), bytes, ASSET_CSP),
        Err(response) => response,
    }
}

fn handle_reader_epub(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    req: &ApiRequest,
) -> ApiResponse {
    let Some(raw_path) = req
        .query
        .get("path")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return json_resp(400, &json!({ "error": "missing path query parameter" }));
    };

    let file = match reader_access::attachment_file(db, db_path, raw_path) {
        Ok(file) => file,
        Err(refusal) => return refusal.response(),
    };
    let bytes = match read_reader_file(&file) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };

    let limits = zn_epub::ZipLimits {
        max_entry_bytes: 32 * 1024 * 1024,
        max_total_uncompressed_bytes: 128 * 1024 * 1024,
        max_entries: 10_000,
    };
    let archive = match zn_epub::ZipArchive::from_bytes_with_limits(bytes, limits) {
        Ok(zip) => zip,
        Err(e) => {
            return json_resp(
                422,
                &json!({ "error": format!("unable to unpack EPUB archive: {e}") }),
            );
        }
    };

    // Serve embedded resources (images, CSS, fonts) referenced by chapters with traversal protection.
    if let Some(res_raw) = req
        .query
        .get("resource")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let Ok(norm) = zn_epub::normalize_zip_path(res_raw) else {
            return json_resp(403, &json!({ "error": "invalid EPUB resource path" }));
        };
        return match archive.read_bytes_case_insensitive(&norm) {
            Ok(data) => reader_resp(zn_epub::guess_mime_type_for_path(&norm), data, ASSET_CSP),
            Err(zn_epub::EpubError::NotFound(_)) => {
                json_resp(404, &json!({ "error": "EPUB resource not found" }))
            }
            Err(zn_epub::EpubError::ZipPath(_)) => {
                json_resp(403, &json!({ "error": "invalid EPUB resource path" }))
            }
            Err(e) => json_resp(
                422,
                &json!({ "error": format!("unable to read EPUB resource: {e}") }),
            ),
        };
    }

    let book = match zn_epub::parse_epub_from_archive(archive) {
        Ok(book) => book,
        Err(e) => {
            return json_resp(
                422,
                &json!({ "error": format!("unable to parse EPUB: {e}") }),
            );
        }
    };

    let fallback_title = Path::new(raw_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Book");

    let html = render_epub_quiet_paper_html(&book, raw_path, fallback_title);
    reader_resp("text/html; charset=utf-8", html.into_bytes(), &epub_page_csp())
}

/// The only script an e-book page may run: chapter navigation.
const EPUB_NAV_SCRIPT: &str = r#"
    (function() {
      var total = Number(document.body.getAttribute('data-chapters'));
      var current = 1;
      var select = document.getElementById('toc-select');
      function jumpTo(n) {
        var clamped = Math.max(1, Math.min(total, n));
        current = clamped;
        if (select) select.value = 'ch-' + clamped;
        var el = document.getElementById('ch-' + clamped);
        if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
      }
      if (select) {
        select.addEventListener('change', function() {
          var m = /^ch-(\d+)$/.exec(select.value);
          if (m) jumpTo(parseInt(m[1], 10));
        });
      }
      var prev = document.getElementById('prev-ch');
      var next = document.getElementById('next-ch');
      if (prev) prev.addEventListener('click', function() { jumpTo(current - 1); });
      if (next) next.addEventListener('click', function() { jumpTo(current + 1); });
    })();
  "#;

/// Lets [`EPUB_NAV_SCRIPT`] run by its hash and nothing else, so a script smuggled in by a book
/// does not run on the server's origin.
fn epub_page_csp() -> String {
    let mut hasher = Sha256::new();
    hasher.update(EPUB_NAV_SCRIPT.as_bytes());
    format!(
        "default-src 'none'; script-src 'sha256-{}'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; media-src 'self' data:; form-action 'none'; base-uri 'none'",
        encode_base64(&hasher.finalize())
    )
}

fn append_epub_toc_options(
    entries: &[zn_epub::EpubTocEntry],
    depth: usize,
    out: &mut String,
) {
    let indent = "— ".repeat(depth);
    for entry in entries {
        let escaped_label = escape_html(&entry.label);
        if let Some(spine_idx) = entry.spine_index {
            let ch_num = spine_idx + 1;
            out.push_str(&format!(
                "<option value=\"ch-{ch_num}\">{indent}{escaped_label}</option>"
            ));
        } else {
            out.push_str(&format!(
                "<option disabled>{indent}{escaped_label}</option>"
            ));
        }
        if !entry.children.is_empty() {
            append_epub_toc_options(&entry.children, depth + 1, out);
        }
    }
}

fn render_epub_quiet_paper_html(
    book: &zn_epub::EpubBook,
    epub_path_str: &str,
    fallback_title: &str,
) -> String {
    let book_title = if book.metadata.title == "Untitled Book" && !fallback_title.is_empty() {
        fallback_title.to_owned()
    } else {
        book.metadata.title.clone()
    };
    let book_author = book.metadata.creators.join(", ");

    let enc_epub = percent_encode_query_value(epub_path_str);
    let mut chapters_html = String::new();
    let mut chapter_titles: Vec<String> = Vec::with_capacity(book.spine.len());

    for idx in 0..book.spine.len() {
        let ch_num = idx + 1;
        let Ok(sanitized) = book.sanitize_chapter_body(idx, |resolved, frag, is_anchor| {
            // If an anchor points to another spine chapter, jump within this page.
            if is_anchor {
                if let Some(target_idx) = book.find_spine_index(resolved) {
                    if let Some(f) = frag {
                        return Some(format!("#{f}"));
                    }
                    return Some(format!("#ch-{}", target_idx + 1));
                }
            }
            let url = format!(
                "/reader/epub?path={enc_epub}&resource={}",
                percent_encode_query_value(resolved)
            );
            if let Some(f) = frag {
                Some(format!("{url}#{f}"))
            } else {
                Some(url)
            }
        }) else {
            continue;
        };

        chapter_titles.push(sanitized.title);
        chapters_html.push_str(&format!(
            "<article class=\"chapter\" id=\"ch-{ch_num}\" data-chapter=\"{ch_num}\" dir=\"auto\">{}</article>",
            sanitized.body_html
        ));
    }

    let mut toc_options = String::new();
    if !book.toc.is_empty() {
        append_epub_toc_options(&book.toc, 0, &mut toc_options);
    } else {
        for (idx, title) in chapter_titles.iter().enumerate() {
            let ch_num = idx + 1;
            let escaped_ch_title = escape_html(title);
            toc_options.push_str(&format!(
                "<option value=\"ch-{ch_num}\">{ch_num}. {escaped_ch_title}</option>"
            ));
        }
    }

    if chapters_html.is_empty() {
        chapters_html.push_str(
            "<article class=\"chapter\" dir=\"auto\"><p class=\"empty\">No readable chapters were found in this book.</p></article>",
        );
    }

    let escaped_title = escape_html(&book_title);
    let escaped_author = escape_html(&book_author);
    let author_html = if book_author.is_empty() {
        String::new()
    } else {
        format!("<div class=\"book-author\" dir=\"auto\">{escaped_author}</div>")
    };
    let chapter_count = book.spine.len().max(1);

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{escaped_title}</title>
<style>
  :root {{
    --canvas: #F7F6F3;
    --sheet: #FFFFFF;
    --ink: #23221F;
    --muted: #6B675F;
    --border: #E4E1DA;
    --accent: #2B5FA8;
    --accent-soft: #EEF3FA;
    --bar: #F1EFEA;
  }}
  @media (prefers-color-scheme: dark) {{
    :root {{
      --canvas: #171716;
      --sheet: #1F1F1D;
      --ink: #EAE7E1;
      --muted: #A39E95;
      --border: #32312E;
      --accent: #7BA3E6;
      --accent-soft: #222B3B;
      --bar: #1B1B19;
    }}
  }}
  * {{ box-sizing: border-box; }}
  html, body {{
    margin: 0;
    padding: 0;
    background: var(--canvas);
    color: var(--ink);
    font-family: "Source Serif 4", "Literata", Georgia, Cambria, "Times New Roman", serif;
    font-size: 18px;
    line-height: 1.75;
    -webkit-font-smoothing: antialiased;
  }}
  .reader-nav {{
    position: sticky;
    top: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 20px;
    background: var(--bar);
    border-bottom: 1px solid var(--border);
    font-family: "Inter", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    font-size: 13px;
  }}
  .nav-meta {{ min-width: 0; flex: 1; }}
  .book-title {{
    font-weight: 600;
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }}
  .book-author {{
    font-size: 12px;
    color: var(--muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }}
  .nav-controls {{
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }}
  select.toc-select {{
    max-width: 260px;
    padding: 5px 10px;
    border-radius: 7px;
    border: 1px solid var(--border);
    background: var(--sheet);
    color: var(--ink);
    font-size: 12.5px;
    font-family: inherit;
  }}
  button.nav-btn {{
    padding: 5px 11px;
    border-radius: 7px;
    border: 1px solid var(--border);
    background: var(--sheet);
    color: var(--ink);
    font-size: 12.5px;
    font-family: inherit;
    cursor: pointer;
  }}
  button.nav-btn:hover {{
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
  }}
  main.book-sheet {{
    max-width: 740px;
    margin: 28px auto 64px auto;
    padding: 44px 52px;
    background: var(--sheet);
    border: 1px solid var(--border);
    border-radius: 14px;
    box-shadow: 0 2px 10px rgba(0, 0, 0, 0.04);
  }}
  @media (max-width: 760px) {{
    main.book-sheet {{
      margin: 0;
      border-radius: 0;
      border-left: none;
      border-right: none;
      padding: 24px 20px;
    }}
  }}
  article.chapter {{
    padding-bottom: 36px;
    margin-bottom: 36px;
    border-bottom: 1px solid var(--border);
  }}
  article.chapter:last-child {{
    border-bottom: none;
    margin-bottom: 0;
    padding-bottom: 0;
  }}
  article.chapter h1, article.chapter h2, article.chapter h3 {{
    line-height: 1.3;
    margin-top: 1.4em;
    margin-bottom: 0.6em;
    font-weight: 600;
  }}
  article.chapter p {{ margin: 0 0 1em 0; }}
  article.chapter img, article.chapter svg {{
    max-width: 100%;
    height: auto;
    display: block;
    margin: 1.2em auto;
    border-radius: 6px;
  }}
  article.chapter blockquote {{
    margin: 1.2em 0;
    padding: 0.4em 1.2em;
    border-inline-start: 3px solid var(--accent);
    color: var(--muted);
  }}
  article.chapter a {{ color: var(--accent); }}
  article.chapter pre, article.chapter code {{
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: 0.88em;
  }}
  article.chapter table {{
    width: 100%;
    border-collapse: collapse;
    margin: 1.2em 0;
  }}
  article.chapter th, article.chapter td {{
    border: 1px solid var(--border);
    padding: 6px 10px;
  }}
  .empty {{ color: var(--muted); text-align: center; padding: 32px 0; }}
</style>
</head>
<body data-chapters="{chapter_count}">
  <header class="reader-nav">
    <div class="nav-meta">
      <div class="book-title" dir="auto">{escaped_title}</div>
      {author_html}
    </div>
    <div class="nav-controls">
      <button class="nav-btn" type="button" id="prev-ch" title="Previous chapter">Previous</button>
      <select class="toc-select" id="toc-select" aria-label="Chapters">{toc_options}</select>
      <button class="nav-btn" type="button" id="next-ch" title="Next chapter">Next</button>
    </div>
  </header>
  <main class="book-sheet">
    {chapters_html}
  </main>
  <script>{EPUB_NAV_SCRIPT}</script>
</body>
</html>"#
    )
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn split_url_fragment(url: &str) -> (&str, Option<&str>) {
    match url.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (url, None),
    }
}

fn is_external_or_special_url(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with('/') || t.starts_with("//") {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
        || lower.starts_with("javascript:")
        || lower.starts_with("tel:")
        || lower.starts_with("blob:")
        || lower.starts_with("about:")
}

/// Rewrites relative `src="..."` and `href="..."` attribute values inside HTML using `rewrite_fn`.
    fn rewrite_html_relative_urls(
        html: &str,
        rewrite_fn: impl Fn(&str) -> Option<String>,
    ) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 64);
    let mut i = 0;

    while i < bytes.len() {
        let matched_attr =
            if bytes[i..].len() >= 4 && bytes[i..i + 4].eq_ignore_ascii_case(b"src=") {
                Some(4usize)
            } else if bytes[i..].len() >= 5 && bytes[i..i + 5].eq_ignore_ascii_case(b"href=") {
                Some(5usize)
            } else {
                None
            };

        if let Some(attr_len) = matched_attr {
            let prev_ok = i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b'<' | b'/');
            if prev_ok && i + attr_len < bytes.len() {
                let quote = bytes[i + attr_len];
                if quote == b'"' || quote == b'\'' {
                    let val_start = i + attr_len + 1;
                    if let Some(rel_end) = html[val_start..].find(quote as char) {
                        let val_end = val_start + rel_end;
                        let orig_val = &html[val_start..val_end];
                        out.push_str(&html[i..val_start]);
                        if !is_external_or_special_url(orig_val) {
                            if let Some(replaced) = rewrite_fn(orig_val) {
                                out.push_str(&replaced);
                            } else {
                                out.push_str(orig_val);
                            }
                        } else {
                            out.push_str(orig_val);
                        }
                        out.push(quote as char);
                        i = val_end + 1;
                        continue;
                    }
                }
            }
        }

        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod reader_tests {
    use super::*;
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_sync::websync::zip::{ZipWriteEntry, write_zip};

    /// A server over a library in `dir` whose one attachment is the linked `file`.
    fn serving(dir: &Path, file: &Path, content_type: &str) -> ConnectorServerHandle {
        let db_path = dir.join("library.sqlite").to_string_lossy().into_owned();
        {
            let db = RusqliteBackend::open_library(&db_path).expect("library");
            let input = json!({
                "itemType": "attachment",
                "title": "Attached file",
                "linkMode": "linked_file",
                "contentType": content_type,
            });
            let item = create_item(
                &db,
                input.as_object().expect("object"),
                None,
                CreateItemOptions::default(),
            )
            .expect("attachment item");
            let key = item.data["key"].as_str().expect("key").to_owned();
            db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[
                    SqlValue::Text(file.to_string_lossy().into_owned()),
                    SqlValue::Text(key),
                ],
            )
            .expect("record the path");
        }
        ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path),
        })
        .expect("start connector server")
    }

    #[test]
    fn serves_temp_html_snapshot_and_sibling_assets_and_blocks_traversal() {
            let tmp_dir = std::env::temp_dir()
                .join(format!("zn-reader-snapshot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let html_path = tmp_dir.join("index.html");
        let css_path = tmp_dir.join("style.css");
        std::fs::write(
            &html_path,
            "<!doctype html><html><head><link rel=\"stylesheet\" href=\"style.css\"></head><body><h1>Quiet Paper</h1></body></html>",
        )
        .unwrap();
        std::fs::write(&css_path, "body { color: #23221F; }").unwrap();

        let mut server = serving(&tmp_dir, &html_path, "text/html");

        let enc_html = percent_encode_query_value(&html_path.to_string_lossy());
        let snap_url = format!("{}/reader/snapshot?path={enc_html}", server.base_url());
        let resp = ureq::get(&snap_url).call().expect("GET /reader/snapshot");
        assert_eq!(resp.status().as_u16(), 200);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(
            content_type.starts_with("text/html"),
            "expected text/html content-type, got: {content_type}"
        );
        let body = resp.into_body().read_to_string().unwrap();
        assert!(body.contains("<h1>Quiet Paper</h1>"));
        assert!(
            body.contains("/reader/asset?base=") && body.contains("&rel=style.css"),
            "expected relative stylesheet href to rewrite to /reader/asset, got: {body}"
        );

        // Fetch sibling CSS via /reader/asset
        let enc_base = percent_encode_query_value(&tmp_dir.to_string_lossy());
        let asset_url = format!(
            "{}/reader/asset?base={enc_base}&rel=style.css",
            server.base_url()
        );
        let asset_resp = ureq::get(&asset_url).call().expect("GET /reader/asset");
        assert_eq!(asset_resp.status().as_u16(), 200);
        let asset_ct = asset_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(asset_ct.starts_with("text/css"), "got {asset_ct}");
        assert!(asset_resp
            .into_body()
            .read_to_string()
            .unwrap()
            .contains("#23221F"));

        // Block path traversal (`..`)
        let traversal_url = format!(
            "{}/reader/asset?base={enc_base}&rel=..%2Fsecret.txt",
            server.base_url()
        );
        let traversal_err = ureq::get(&traversal_url).call();
        assert!(
            traversal_err.is_err(),
            "expected path traversal to be rejected with 4xx"
        );

        // Only files of attachments are served, and no network address is opened.
        let secret = tmp_dir.join("secret.html");
        std::fs::write(&secret, "<p>not in the library</p>").unwrap();
        std::fs::write(tmp_dir.join("id_rsa"), "key").unwrap();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();
        let status = |route: String| {
            agent
                .get(&format!("{}/reader/{route}", server.base_url()))
                .call()
                .expect("GET")
                .status()
                .as_u16()
        };
        let enc_secret = percent_encode_query_value(&secret.to_string_lossy());
        assert_eq!(status(format!("snapshot?path={enc_secret}")), 403);
        assert_eq!(status(format!("epub?path={enc_secret}")), 403);
        assert_eq!(status(format!("asset?base={enc_base}&rel=secret.html")), 403);
        assert_eq!(status(format!("asset?base={enc_base}&rel=id_rsa")), 403);
        assert_eq!(status(format!("asset?base={enc_base}&rel=library.sqlite")), 403);
        for network in [r"\\attacker\share\a.html", "//attacker/share/a.html"] {
            let enc = percent_encode_query_value(network);
            assert_eq!(status(format!("snapshot?path={enc}")), 403);
            assert_eq!(status(format!("asset?base={enc}&rel=a.css")), 403);
        }

        // A file in the storage folder of an attachment of this library is served.
        let stored_key = {
            let db = RusqliteBackend::open_library(
                &tmp_dir.join("library.sqlite").to_string_lossy(),
            )
            .expect("library");
            db.query_rows("SELECT item_key FROM attachments", &[]).expect("rows")[0]
                .get_str("item_key")
                .expect("key")
                .to_owned()
        };
        for (key, expected) in [(stored_key.as_str(), 200), ("NOTAKEY1", 403)] {
            let folder = tmp_dir.join("storage").join(key);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("page.html"), "<p>stored</p>").unwrap();
            let enc = percent_encode_query_value(&folder.join("page.html").to_string_lossy());
            assert_eq!(status(format!("snapshot?path={enc}")), expected, "{key}");
        }

        server.stop();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn serves_epub_archive_as_quiet_paper_html() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "zn-reader-epub-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let container_xml = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
        let opf_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Sample Monograph</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#;
        let ch1_xhtml = br#"<html xmlns="http://www.w3.org/1999/xhtml">
<body><h1>Introduction</h1><p>Hello from an EPUB chapter.</p><script>alert(1)</script></body>
</html>"#;

        let epub_bytes = write_zip(&[
            ZipWriteEntry {
                name: "META-INF/container.xml",
                data: container_xml,
                deflate: false,
            },
            ZipWriteEntry {
                name: "OEBPS/content.opf",
                data: opf_xml,
                deflate: true,
            },
            ZipWriteEntry {
                name: "OEBPS/ch1.xhtml",
                data: ch1_xhtml,
                deflate: true,
            },
        ])
        .expect("write epub zip");

        let epub_path = tmp_dir.join("book.epub");
        std::fs::write(&epub_path, &epub_bytes).unwrap();

        let mut server = serving(&tmp_dir, &epub_path, "application/epub+zip");

        let enc_epub = percent_encode_query_value(&epub_path.to_string_lossy());
        let url = format!("{}/reader/epub?path={enc_epub}", server.base_url());
        let resp = ureq::get(&url).call().expect("GET /reader/epub");
        assert_eq!(resp.status().as_u16(), 200);
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(ct.starts_with("text/html"), "expected text/html, got {ct}");
        let csp = resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let html = resp.into_body().read_to_string().unwrap();
        // The page's one script is the only one its policy lets run.
        let script = html
            .split_once("<script>")
            .and_then(|(_, rest)| rest.split_once("</script>"))
            .expect("navigation script")
            .0;
        let mut hasher = Sha256::new();
        hasher.update(script.as_bytes());
        let allowed = format!("script-src 'sha256-{}';", encode_base64(&hasher.finalize()));
        assert!(csp.contains(&allowed), "{csp}");
        assert!(csp.starts_with("default-src 'none';"), "{csp}");
        assert!(html.contains("Sample Monograph"));
        assert!(html.contains("Ada Lovelace"));
        assert!(html.contains("Hello from an EPUB chapter."));
        assert!(html.contains("dir=\"auto\""));
        assert!(!html.contains("alert(1)"), "script tags must be stripped");

        server.stop();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn snapshot_endpoint_strips_xss_injects_csp_and_decodes_meta_charset() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "zn-reader-snapshot-xss-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let html_path = tmp_dir.join("hostile.html");
        let raw_bytes = concat!(
            "<!doctype html><html><head>",
            "<meta charset=\"iso-8859-1\">",
            "<meta http-equiv=\"refresh\" content=\"0;url=https://evil.example\">",
            "<base href=\"https://evil.example/\">",
            "<style>body { width: expression(alert(1)); }</style>",
            "<script>alert('xss')</script>",
            "</head><body onload=\"evil()\">",
            "<p>Caf\u{00e9}</p>",
            "<img/onerror=alert(2) src=\"fig.png\">",
            "<a href=\"&#x6a;&#x61;vascript:alert(3)\">bad</a>",
            "<iframe src=\"https://evil.example\"></iframe>",
            "</body></html>"
        );
        // Encode as Latin-1 bytes so 0xE9 must be decoded via `<meta charset="iso-8859-1">`.
        let latin1_bytes: Vec<u8> = raw_bytes.chars().map(|c| c as u8).collect();
        std::fs::write(&html_path, &latin1_bytes).unwrap();

        let mut server = serving(&tmp_dir, &html_path, "text/html");

        let enc_html = percent_encode_query_value(&html_path.to_string_lossy());
        let snap_url = format!("{}/reader/snapshot?path={enc_html}", server.base_url());
        let resp = ureq::get(&snap_url).call().expect("GET /reader/snapshot");
        assert_eq!(resp.status().as_u16(), 200);
        let body = resp.into_body().read_to_string().unwrap();

        assert!(body.contains("Café"), "expected Latin-1 decode to UTF-8 Café: {body}");
        assert!(body.contains("Content-Security-Policy"));
        assert!(body.contains("/reader/asset?base=") && body.contains("&rel=fig.png"));
        for forbidden in [
            "<script",
            "alert('xss')",
            "onload",
            "onerror",
            "javascript:",
            "<iframe",
            "<base",
            "http-equiv=\"refresh\"",
            "expression(",
        ] {
            assert!(
                !body.to_ascii_lowercase().contains(forbidden),
                "snapshot XSS vector {forbidden:?} survived: {body}"
            );
        }

        server.stop();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn epub_endpoint_renders_epub3_nav_toc_and_blocks_resource_traversal() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "zn-reader-epub3-nav-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let container_xml = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
        let opf_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>EPUB 3 Nav Guide</dc:title>
    <dc:creator>Grace Hopper</dc:creator>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="fig1" href="images/fig1.png" media-type="image/png"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#;
        let nav_xhtml = br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body>
  <nav epub:type="toc">
    <ol>
      <li>
        <a href="text/ch1.xhtml">Part One: Compilers</a>
        <ol>
          <li><a href="text/ch1.xhtml#s1">Sub-section Alpha</a></li>
        </ol>
      </li>
    </ol>
  </nav>
</body>
</html>"#;
        let ch1_xhtml = br#"<html xmlns="http://www.w3.org/1999/xhtml">
<body>
  <h1 id="s1" onclick="evil()">Compilers</h1>
  <img src="../images/fig1.png" onerror="alert(1)"/>
  <a href="javascript:alert(2)">bad</a>
</body>
</html>"#;

        let epub_bytes = write_zip(&[
            ZipWriteEntry {
                name: "META-INF/container.xml",
                data: container_xml,
                deflate: false,
            },
            ZipWriteEntry {
                name: "OEBPS/content.opf",
                data: opf_xml,
                deflate: true,
            },
            ZipWriteEntry {
                name: "OEBPS/nav.xhtml",
                data: nav_xhtml,
                deflate: true,
            },
            ZipWriteEntry {
                name: "OEBPS/text/ch1.xhtml",
                data: ch1_xhtml,
                deflate: true,
            },
            ZipWriteEntry {
                name: "OEBPS/images/fig1.png",
                data: b"\x89PNG\r\n\x1a\npng-data",
                deflate: false,
            },
        ])
        .expect("write epub3 zip");

        let epub_path = tmp_dir.join("epub3.epub");
        std::fs::write(&epub_path, &epub_bytes).unwrap();

        let mut server = serving(&tmp_dir, &epub_path, "application/epub+zip");

        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();

        let enc_epub = percent_encode_query_value(&epub_path.to_string_lossy());
        let resp = agent
            .get(&format!("{}/reader/epub?path={enc_epub}", server.base_url()))
            .call()
            .expect("GET /reader/epub");
        assert_eq!(resp.status().as_u16(), 200);
        let html = resp.into_body().read_to_string().unwrap();

        assert!(html.contains("Part One: Compilers"));
        assert!(html.contains("— Sub-section Alpha"));
        assert!(html.contains("OEBPS%2Fimages%2Ffig1.png"));
        assert!(!html.contains("onclick"));
        assert!(!html.contains("onerror"));
        assert!(!html.contains("javascript:alert"));

        // Safe resource fetch succeeds with image/png
        let res_ok = agent
            .get(&format!(
                "{}/reader/epub?path={enc_epub}&resource=OEBPS%2Fimages%2Ffig1.png",
                server.base_url()
            ))
            .call()
            .expect("GET valid resource");
        assert_eq!(res_ok.status().as_u16(), 200);
        assert_eq!(
            res_ok
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );

        // Traversal resource fetch must be rejected with 403
        let res_trav = agent
            .get(&format!(
                "{}/reader/epub?path={enc_epub}&resource=..%2F..%2Fetc%2Fpasswd",
                server.base_url()
            ))
            .call()
            .expect("GET traversal resource");
        assert_eq!(res_trav.status().as_u16(), 403);

        server.stop();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn references_lookup_returns_clean_503_when_offline_and_400_without_query() {
        let db = RusqliteBackend::open_library(":memory:").expect("memory db");
        let http = UreqHttpBackend::web();

        let empty_req = ApiRequest {
            method: "GET".to_owned(),
            path: "/api/references/lookup".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
        };
        let r400 = handle_references_lookup_with_offline(&db, &http, &empty_req, true);
        assert_eq!(r400.status, 400);

        let mut doi_query = BTreeMap::new();
        doi_query.insert("doi".to_owned(), "https://doi.org/10.1000/tx.2021.001".to_owned());
        let doi_req = ApiRequest {
            method: "GET".to_owned(),
            path: "/api/references/lookup".to_owned(),
            query: doi_query,
            headers: BTreeMap::new(),
            body: None,
        };
        let r503 = handle_references_lookup_with_offline(&db, &http, &doi_req, true);
        assert_eq!(r503.status, 503);
        let parsed: Value = serde_json::from_slice(&r503.body).expect("json body");
        assert_eq!(parsed["offline"], true);
    }

    #[test]
    fn mcp_endpoint_exposes_and_dispatches_bridged_plugin_tools() {
        let mut mgr = crate::ServicesManager::new();
        let bridge = Arc::new(FnPluginMcpBridge::new(
            || {
                vec![PluginMcpToolSpec {
                    plugin_id: "mcp-tools@zinc.example".to_owned(),
                    plugin_name: "MCP Tools".to_owned(),
                    tool_name: "count_tagged".to_owned(),
                    exposed_name: Some("mcp-tools__count_tagged".to_owned()),
                    description: "Count items matching a tag.".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "tag": { "type": "string" } },
                        "required": ["tag"]
                    }),
                    output_schema: None,
                    read_only: Some(true),
                    destructive: Some(false),
                    idempotent: Some(true),
                }]
            },
            |plugin_id, tool_name, args| {
                Ok(json!({
                    "plugin": plugin_id,
                    "tool": tool_name,
                    "tag": args["tag"],
                    "count": 7
                }))
            },
        ));
        mgr.set_plugin_mcp_bridge(Some(bridge));

        let (conn_port, api_port) = mgr
            .start_dual(0, 0, None)
            .expect("start dual connector + api servers");
        assert!(conn_port > 0 && api_port > 0);
        let auth = format!("Bearer {}", mgr.access_token());

        for base in [
            mgr.connector_base_url().expect("connector base"),
            mgr.api_base_url().expect("api base"),
        ] {
            // 1. tools/list appends `mcp-tools__count_tagged` alongside the 17 built-in tools
            let list_req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list"
            });
            let list_body = ureq::post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(list_req.to_string())
                .expect("POST /mcp tools/list")
                .body_mut()
                .read_to_string()
                .expect("list body");
            let list_json: Value = serde_json::from_str(&list_body).expect("list json");
            let tools = list_json["result"]["tools"]
                .as_array()
                .expect("tools array");
            assert!(
                tools.iter().any(|t| t["name"] == "mcp-tools__count_tagged"),
                "expected plugin tool mcp-tools__count_tagged in {tools:?}"
            );

            // 2. tools/call dispatches `mcp-tools__count_tagged` straight to the PluginMcpBridge
            let call_req = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "mcp-tools__count_tagged",
                    "arguments": { "tag": "hepatology" }
                }
            });
            let call_body = ureq::post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(call_req.to_string())
                .expect("POST /mcp tools/call")
                .body_mut()
                .read_to_string()
                .expect("call body");
            let call_json: Value = serde_json::from_str(&call_body).expect("call json");
            assert!(call_json["result"]["isError"].is_null());
            let content_text = call_json["result"]["content"][0]["text"]
                .as_str()
                .expect("tool content text");
            let inner: Value = serde_json::from_str(content_text).expect("inner tool json");
            assert_eq!(inner["plugin"], "mcp-tools@zinc.example");
            assert_eq!(inner["tool"], "count_tagged");
            assert_eq!(inner["tag"], "hepatology");
            assert_eq!(inner["count"], 7);
        }

        // Clearing the bridge removes the plugin tool dynamically
        mgr.set_plugin_mcp_bridge(None);
        let base = mgr.connector_base_url().expect("connector base");
        let list_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }).to_string())
            .expect("POST /mcp tools/list after clear")
            .body_mut()
            .read_to_string()
            .expect("list body");
        let list_json: Value = serde_json::from_str(&list_body).expect("list json");
            let tools = list_json["result"]["tools"]
                .as_array()
                .expect("tools array");
        assert!(
            !tools.iter().any(|t| t["name"] == "mcp-tools__count_tagged"),
            "plugin tool should disappear after clearing bridge"
        );

        mgr.stop_connector();
    }

    #[test]
    fn connector_ping_save_items_and_options_return_zotero_10_headers_and_extension_cors() {
        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start connector server");
        let base = server.base_url();
        let origin = "chrome-extension://abcdefghijklmnop";
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();

        // 1. GET /connector/ping with extension Origin -> JSON + Zotero 10 + CORS
        let get_ping = agent
            .get(&format!("{base}/connector/ping"))
            .header("Origin", origin)
            .call()
            .expect("GET /connector/ping");
        assert_eq!(get_ping.status().as_u16(), 200);
        assert_eq!(
            get_ping
                .headers()
                .get("x-zotero-version")
                .and_then(|v| v.to_str().ok()),
            Some(zn_zport::index::ZOTERO_COMPAT_VERSION)
        );
        assert_eq!(
            get_ping
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(origin)
        );
        let get_body: Value = serde_json::from_str(
            &get_ping.into_body().read_to_string().expect("get ping body"),
        )
        .expect("get ping json");
        assert_eq!(get_body["zinc"], true);
        assert_eq!(get_body["gpui"], true);

        // 2. GET /connector/ping with Accept: text/html -> HTML "Zotero is running" + Zotero 10
        let html_ping = agent
            .get(&format!("{base}/connector/ping"))
            .header("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")
            .call()
            .expect("GET /connector/ping html");
        assert_eq!(html_ping.status().as_u16(), 200);
        assert_eq!(
            html_ping
                .headers()
                .get("x-zotero-version")
                .and_then(|v| v.to_str().ok()),
            Some(zn_zport::index::ZOTERO_COMPAT_VERSION)
        );
        let html_body = html_ping.into_body().read_to_string().expect("html body");
        assert!(
            html_body.contains("Zotero is running"),
            "expected 'Zotero is running', got: {html_body}"
        );

        // 3. POST /connector/ping with extension Origin -> JSON prefs + Zotero 10 + CORS
        let post_ping = agent
            .post(&format!("{base}/connector/ping"))
            .header("Origin", origin)
            .header("Content-Type", "application/json")
            .send("{}")
            .expect("POST /connector/ping");
        assert_eq!(post_ping.status().as_u16(), 200);
        assert_eq!(
            post_ping
                .headers()
                .get("x-zotero-version")
                .and_then(|v| v.to_str().ok()),
            Some(zn_zport::index::ZOTERO_COMPAT_VERSION)
        );
        assert_eq!(
            post_ping
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(origin)
        );
        let post_body: Value = serde_json::from_str(
            &post_ping.into_body().read_to_string().expect("post ping body"),
        )
        .expect("post ping json");
        assert_eq!(post_body["zinc"], true);
        assert_eq!(post_body["prefs"]["automaticSnapshots"], true);

        // 4. OPTIONS /connector/ping and /connector/saveItems with extension Origin
        for path in ["/connector/ping", "/connector/saveItems"] {
            let preflight = ureq::http::Request::builder()
                .method("OPTIONS")
                .uri(format!("{base}{path}"))
                .header("Origin", origin)
                .body(())
                .expect("build OPTIONS request");
            let resp = agent.run(preflight).expect("OPTIONS preflight");
            assert!(
                matches!(resp.status().as_u16(), 200 | 204),
                "unexpected OPTIONS {path} status: {}",
                resp.status().as_u16()
            );
            assert_eq!(
                resp.headers()
                    .get("x-zotero-version")
                    .and_then(|v| v.to_str().ok()),
                Some(zn_zport::index::ZOTERO_COMPAT_VERSION)
            );
            assert_eq!(
                resp.headers()
                    .get("access-control-allow-origin")
                    .and_then(|v| v.to_str().ok()),
                Some(origin)
            );
        }

        // 5. POST /connector/saveItems with extension Origin -> 201 + Zotero 10 + CORS
        let save_payload = json!({
            "items": [{
                "itemType": "journalArticle",
                "title": "Zotero 10 Connector Header Verification"
            }]
        });
        let save_resp = agent
            .post(&format!("{base}/connector/saveItems"))
            .header("Origin", origin)
            .header("Content-Type", "application/json")
            .send(save_payload.to_string())
            .expect("POST /connector/saveItems");
        assert_eq!(save_resp.status().as_u16(), 201);
        assert_eq!(
            save_resp
                .headers()
                .get("x-zotero-version")
                .and_then(|v| v.to_str().ok()),
            Some(zn_zport::index::ZOTERO_COMPAT_VERSION)
        );
        assert_eq!(
            save_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(origin)
        );

        server.stop();
    }

    #[test]
    fn internal_role_and_handoff_routes_reflect_app_vs_daemon() {
        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start connector server");
        let base = server.base_url();
        let auth = format!("Bearer {}", server.access_token());
        let ui = Arc::clone(server.ui_selection());
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();

        // Default flags
        assert!(ui.zotero_local_api_enabled());
        assert!(!ui.is_daemon());
        assert!(!ui.handoff_requested());
        ui.set_zotero_local_api_enabled(false);
        assert!(!ui.zotero_local_api_enabled());
        ui.set_zotero_local_api_enabled(true);
        assert!(ui.zotero_local_api_enabled());

        // App role: GET /api/internal/role -> "app", POST /api/internal/handoff -> 409
        let role_resp = agent
            .get(&format!("{base}/api/internal/role"))
            .call()
            .expect("GET /api/internal/role");
        assert_eq!(role_resp.status().as_u16(), 200);
        let role_json: Value = serde_json::from_str(
            &role_resp.into_body().read_to_string().expect("role body"),
        )
        .expect("role json");
        assert_eq!(role_json["role"], "app");
        assert_eq!(role_json["pid"], std::process::id());

        let app_handoff_req = ureq::http::Request::builder()
            .method("POST")
            .uri(format!("{base}/api/internal/handoff"))
            .header("Authorization", &auth)
            .body(())
            .expect("build handoff request");
        let app_handoff = agent.run(app_handoff_req).expect("POST handoff (app)");
        assert_eq!(app_handoff.status().as_u16(), 409);
        let app_handoff_json: Value = serde_json::from_str(
            &app_handoff
                .into_body()
                .read_to_string()
                .expect("app handoff body"),
        )
        .expect("app handoff json");
        assert_eq!(app_handoff_json["handoff"], false);
        assert_eq!(app_handoff_json["role"], "app");
        assert!(!ui.handoff_requested());

        // App role: POST /api/internal/open-cite-picker -> 200 and flags UI
        assert!(!ui.take_open_cite_picker_requested());
        let app_picker_req = ureq::http::Request::builder()
            .method("POST")
            .uri(format!("{base}/api/internal/open-cite-picker"))
            .header("Authorization", &auth)
            .body(())
            .expect("build open-cite-picker request");
        let app_picker = agent
            .run(app_picker_req)
            .expect("POST open-cite-picker (app)");
        assert_eq!(app_picker.status().as_u16(), 200);
        let app_picker_json: Value = serde_json::from_str(
            &app_picker
                .into_body()
                .read_to_string()
                .expect("app picker body"),
        )
        .expect("app picker json");
        assert_eq!(app_picker_json["opened"], true);
        assert!(ui.take_open_cite_picker_requested());
        assert!(!ui.take_open_cite_picker_requested());

        let show_window = |daemon: bool| -> Value {
            ui.set_is_daemon(daemon);
            let request = ureq::http::Request::builder()
                .method("POST")
                .uri(format!("{base}/api/internal/show-window"))
                .header("Authorization", &auth)
                .body(())
                .expect("build show-window request");
            let response = agent.run(request).expect("POST show-window");
            assert_eq!(response.status().as_u16(), 200);
            serde_json::from_str(&response.into_body().read_to_string().expect("body"))
                .expect("json")
        };
        assert_eq!(show_window(true)["shown"], false);
        assert!(!ui.take_show_window_requested());
        assert_eq!(show_window(false)["shown"], true);
        assert!(ui.take_show_window_requested());
        assert!(ui.take_links_to_open().is_empty());

        // A later start with a link hands it over.
        let link = "zinc://select/library/items/ABCD1234";
        let response = agent
            .post(&format!("{base}/api/internal/show-window"))
            .header("Authorization", &auth)
            .content_type("application/json")
            .send(&json!({ "link": link }).to_string())
            .expect("POST show-window with a link");
        assert_eq!(response.status().as_u16(), 200);
        assert!(ui.take_show_window_requested());
        assert_eq!(ui.take_links_to_open(), [link]);

        // Daemon role: GET /api/internal/role -> "daemon", POST /api/internal/handoff -> 200
        ui.set_is_daemon(true);
        let daemon_role_resp = agent
            .get(&format!("{base}/api/internal/role"))
            .call()
            .expect("GET /api/internal/role (daemon)");
        assert_eq!(daemon_role_resp.status().as_u16(), 200);
        let daemon_role_json: Value = serde_json::from_str(
            &daemon_role_resp
                .into_body()
                .read_to_string()
                .expect("daemon role body"),
        )
        .expect("daemon role json");
        assert_eq!(daemon_role_json["role"], "daemon");
        assert_eq!(daemon_role_json["pid"], std::process::id());

        let daemon_handoff_req = ureq::http::Request::builder()
            .method("POST")
            .uri(format!("{base}/api/internal/handoff"))
            .header("Authorization", &auth)
            .body(())
            .expect("build daemon handoff request");
        let daemon_handoff = agent
            .run(daemon_handoff_req)
            .expect("POST handoff (daemon)");
        assert_eq!(daemon_handoff.status().as_u16(), 200);
        let daemon_handoff_json: Value = serde_json::from_str(
            &daemon_handoff
                .into_body()
                .read_to_string()
                .expect("daemon handoff body"),
        )
        .expect("daemon handoff json");
        assert_eq!(daemon_handoff_json["handoff"], true);
        assert!(ui.handoff_requested());

        server.stop();
    }

    #[test]
    fn connector_server_acquires_preferred_port_dynamically_when_released() {
        let blocker = std::net::TcpListener::bind("127.0.0.1:0").expect("bind dummy blocker");
        let preferred = blocker.local_addr().expect("blocker addr").port();

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: preferred,
            fallback_ephemeral: true,
            retry_preferred: true,
            db_path: None,
        })
        .expect("start server with busy preferred port");

        assert_eq!(server.preferred_port(), preferred);
        assert_ne!(server.port(), preferred);
        assert!(!server.is_on_preferred_port());

        drop(blocker);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !server.is_on_preferred_port() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }

        assert!(
            server.is_on_preferred_port(),
            "expected server to acquire preferred port {preferred}, still on {}",
            server.port()
        );
        assert_eq!(server.port(), preferred);
        assert_eq!(server.base_url(), format!("http://127.0.0.1:{preferred}"));

        let ping = ureq::get(&format!("{}/connector/ping", server.base_url()))
            .call()
            .expect("GET /connector/ping on newly acquired preferred port");
        assert_eq!(ping.status().as_u16(), 200);
        assert_eq!(
            ping.headers()
                .get("x-zotero-version")
                .and_then(|v| v.to_str().ok()),
            Some(zn_zport::index::ZOTERO_COMPAT_VERSION)
        );

        server.stop();
    }

    #[test]
    fn mcp_http_exposes_and_executes_format_bibliography_and_format_document() {
        let db_file = std::env::temp_dir().join(format!(
            "zn-mcp-http-cite-parity-{}.sqlite",
            std::process::id()
        ));
        let db_path_str = db_file.to_string_lossy().into_owned();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }

        let item_key = {
            let db = RusqliteBackend::open_library(&db_path_str).expect("open temp sqlite");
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
            let created = zn_db::db::items::create_item(&db, &item, None, Default::default())
                .expect("create test item");
            created
                .data
                .get("key")
                .and_then(Value::as_str)
                .expect("item key")
                .to_owned()
        };

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path_str.clone()),
        })
        .expect("start connector server");
        let base = server.base_url();
        let auth = format!("Bearer {}", server.access_token());

        // 1. tools/list includes both format_bibliography and format_document
        let list_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string())
            .expect("POST /mcp tools/list")
            .body_mut()
            .read_to_string()
            .expect("list body");
        let list_json: Value = serde_json::from_str(&list_body).expect("list json");
        let tools = list_json["result"]["tools"]
            .as_array()
            .expect("tools array");
        assert!(
            tools.iter().any(|t| t["name"] == "format_bibliography"),
            "expected format_bibliography in HTTP /mcp tools/list"
        );
        assert!(
            tools.iter().any(|t| t["name"] == "format_document"),
            "expected format_document in HTTP /mcp tools/list"
        );
        for tool_name in [
            "cite_cluster",
            "scan_document_citations",
            "refresh_rich_citations",
        ] {
            assert!(
                tools.iter().any(|t| t["name"] == tool_name),
                "expected {tool_name} in HTTP /mcp tools/list"
            );
        }

        // 2. tools/call format_bibliography formats using ui_selection.cite_runtime()
        let bib_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "format_bibliography",
                "arguments": {
                    "keys": [&item_key],
                    "style": "apa",
                    "format": "text",
                    "mode": "bibliography"
                }
            }
        });
        let bib_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(bib_req.to_string())
            .expect("POST /mcp format_bibliography")
            .body_mut()
            .read_to_string()
            .expect("bib body");
        let bib_json: Value = serde_json::from_str(&bib_body).expect("bib json");
        assert!(
            bib_json["result"]["isError"].is_null(),
            "unexpected MCP error on format_bibliography: {bib_json}"
        );
        let bib_text = bib_json["result"]["content"][0]["text"]
            .as_str()
            .expect("bib text");
        assert!(
            bib_text.contains("Smith") && bib_text.contains("2020"),
            "expected formatted bibliography containing Smith & 2020, got: {bib_text}"
        );

        // 3. tools/call format_document formats citations and bibliography over HTTP /mcp
        let doc_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "format_document",
                "arguments": {
                    "style": "apa",
                    "format": "text",
                    "bibliography": true,
                    "clusters": [
                        { "id": "c0", "items": [{ "key": &item_key }] }
                    ]
                }
            }
        });
        let doc_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(doc_req.to_string())
            .expect("POST /mcp format_document")
            .body_mut()
            .read_to_string()
            .expect("doc body");
        let doc_json: Value = serde_json::from_str(&doc_body).expect("doc json");
        assert!(
            doc_json["result"]["isError"].is_null(),
            "unexpected MCP error on format_document: {doc_json}"
        );
        let doc_text = doc_json["result"]["content"][0]["text"]
            .as_str()
            .expect("doc text");
        let parsed_doc: Value = serde_json::from_str(doc_text).expect("parsed format_document");
        assert!(
            parsed_doc["citations"][0]["text"]
                .as_str()
                .is_some_and(|s| s.contains("Smith") && s.contains("2020")),
            "expected APA citation in format_document result: {parsed_doc}"
        );
        assert!(
            parsed_doc["bibliography"]
                .as_str()
                .is_some_and(|s| s.contains("Smith")),
            "expected bibliography in format_document result: {parsed_doc}"
        );

        // 4. tools/call cite_cluster returns formatted plain + #zn-cite:v1: HTML anchor
        let cluster_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "cite_cluster",
                "arguments": {
                    "items": [{ "key": &item_key, "locator": "12", "label": "page" }],
                    "format": "formatted",
                    "style": "apa"
                }
            }
        });
        let cluster_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(cluster_req.to_string())
            .expect("POST /mcp cite_cluster")
            .body_mut()
            .read_to_string()
            .expect("cluster body");
        let cluster_json: Value = serde_json::from_str(&cluster_body).expect("cluster json");
        assert!(
            cluster_json["result"]["isError"].is_null(),
            "unexpected MCP error on cite_cluster: {cluster_json}"
        );
        let parsed_cluster: Value = serde_json::from_str(
            cluster_json["result"]["content"][0]["text"]
                .as_str()
                .expect("cluster text"),
        )
        .expect("parsed cite_cluster");
        assert!(
            parsed_cluster["html"]
                .as_str()
                .is_some_and(|h| h.contains("#zn-cite:v1:")),
            "expected #zn-cite:v1: anchor in cite_cluster HTML: {parsed_cluster}"
        );
        assert!(
            parsed_cluster["zn_cite_href"]
                .as_str()
                .is_some_and(|h| h.starts_with("#zn-cite:v1:")),
            "expected zn_cite_href in cite_cluster result: {parsed_cluster}"
        );

        // 5. tools/call scan_document_citations formats inline Markdown
        let scan_req = json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "scan_document_citations",
                "arguments": {
                    "content": format!("Results confirmed [@{item_key}]."),
                    "kind": "markdown",
                    "style": "apa",
                    "include_bibliography": true
                }
            }
        });
        let scan_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(scan_req.to_string())
            .expect("POST /mcp scan_document_citations")
            .body_mut()
            .read_to_string()
            .expect("scan body");
        let scan_json: Value = serde_json::from_str(&scan_body).expect("scan json");
        assert!(
            scan_json["result"]["isError"].is_null(),
            "unexpected MCP error on scan_document_citations: {scan_json}"
        );
        let parsed_scan: Value = serde_json::from_str(
            scan_json["result"]["content"][0]["text"]
                .as_str()
                .expect("scan text"),
        )
        .expect("parsed scan_document_citations");
        assert_eq!(parsed_scan["matched_clusters"], 1);
        assert!(
            parsed_scan["output_text"]
                .as_str()
                .is_some_and(|s| s.contains("Smith") && s.contains("2020")),
            "expected formatted markdown output: {parsed_scan}"
        );

        // 6. tools/call refresh_rich_citations restyles #zn-cite:v1: anchor APA -> Vancouver
        let initial_html = parsed_cluster["html"].as_str().expect("cluster html");
        let refresh_req = json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "refresh_rich_citations",
                "arguments": {
                    "html": format!("<p>Evidence {initial_html}.</p>"),
                    "style": "vancouver",
                    "include_bibliography": true
                }
            }
        });
        let refresh_body = ureq::post(&format!("{base}/mcp"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(refresh_req.to_string())
            .expect("POST /mcp refresh_rich_citations")
            .body_mut()
            .read_to_string()
            .expect("refresh body");
        let refresh_json: Value = serde_json::from_str(&refresh_body).expect("refresh json");
        assert!(
            refresh_json["result"]["isError"].is_null(),
            "unexpected MCP error on refresh_rich_citations: {refresh_json}"
        );
        let parsed_refresh: Value = serde_json::from_str(
            refresh_json["result"]["content"][0]["text"]
                .as_str()
                .expect("refresh text"),
        )
        .expect("parsed refresh_rich_citations");
        assert_eq!(parsed_refresh["citations_found"], 1);
        assert_eq!(parsed_refresh["bibliography_updated"], true);
        assert!(
            parsed_refresh["plain"]
                .as_str()
                .is_some_and(|s| s.contains("(1") && s.contains("Smith")),
            "expected Vancouver numbering and bibliography: {parsed_refresh}"
        );

        server.stop();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
    }

    #[test]
    fn desktop_http_add_url_parses_html_and_emits_items_saved() {
        let db_file = std::env::temp_dir().join(format!(
            "zn-desktop-http-add-url-{}.sqlite",
            std::process::id()
        ));
        let db_path_str = db_file.to_string_lossy().into_owned();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
        {
            let _ = RusqliteBackend::open_library(&db_path_str).expect("init sqlite");
        }

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path_str.clone()),
        })
        .expect("start connector server");
        let base = server.base_url();

        let payload = json!({
            "url": "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
            "html": r#"<!DOCTYPE html><html><head>
                <meta name="citation_title" content="Global health outcomes in 2026">
                <meta name="citation_author" content="Smith, Alice">
                <meta name="citation_journal_title" content="The Lancet">
                <meta name="citation_publication_date" content="2026/05/10">
                <meta name="citation_doi" content="10.1016/S0140-6736(26)00123-4">
                <meta name="citation_volume" content="407">
                <meta name="citation_firstpage" content="1200">
                <meta name="citation_lastpage" content="1212">
            </head><body></body></html>"#,
            "tags": ["lancet-test"],
            "enrich": false
        });

        let auth = format!("Bearer {}", server.access_token());
        let mut resp = ureq::post(&format!("{base}/api/add/url"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(payload.to_string())
            .expect("POST /api/add/url");
        assert_eq!(resp.status().as_u16(), 201);
        let body: Value =
            serde_json::from_str(&resp.body_mut().read_to_string().expect("body")).expect("json");
        assert_eq!(body["item"]["data"]["itemType"], "journalArticle");
        assert_eq!(body["item"]["data"]["title"], "Global health outcomes in 2026");
        assert_eq!(body["item"]["data"]["publicationTitle"], "The Lancet");
        assert_eq!(body["tagsApplied"], true);

        let events = server.drain_events();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, ConnectorEvent::ItemsSaved { keys, .. } if !keys.is_empty())),
            "expected ItemsSaved event after POST /api/add/url, got: {events:?}"
        );

        server.stop();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
    }

    /// Serve `/files/paper.pdf` (real PDF bytes), `/files/page.pdf` (HTML, not a PDF) and 404 for
    /// everything else on a loopback port. Returns the base URL; the thread ends after `requests` hits.
    fn spawn_pdf_fixture(requests: usize) -> (String, std::thread::JoinHandle<()>) {
        use tiny_http::{Header, Response, Server, StatusCode};

        let server = Server::http("127.0.0.1:0").expect("fixture server");
        let base = format!("http://{}", server.server_addr().to_ip().expect("ip"));
        let worker = std::thread::spawn(move || {
            for request in server.incoming_requests().take(requests) {
                let response = match request.url() {
                    "/files/paper.pdf" => Response::from_data(b"%PDF-1.4\n%%EOF\n".to_vec())
                        .with_header(
                            Header::from_bytes(&b"Content-Type"[..], &b"application/pdf"[..])
                                .unwrap(),
                        ),
                    "/files/page.pdf" => Response::from_data(b"<html>login</html>".to_vec()),
                    _ => Response::from_data(Vec::new()).with_status_code(StatusCode(404)),
                };
                let _ = request.respond(response);
            }
        });
        (base, worker)
    }

    #[test]
    fn desktop_http_add_url_attach_pdf_downloads_the_pdf_and_reports_failures() {
        use zn_base::traits::{SqlBackend, SqlValue};

        let dir = std::env::temp_dir().join(format!(
            "zn-desktop-http-add-url-pdf-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path_str = dir.join("library.sqlite").to_string_lossy().into_owned();
        {
            let _ = RusqliteBackend::open_library(&db_path_str).expect("init sqlite");
        }

        let (fixture, worker) = spawn_pdf_fixture(3);
        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path_str.clone()),
        })
        .expect("start connector server");
        let base = server.base_url();
        let auth = format!("Bearer {}", server.access_token());

        let add = |title: &str, pdf_path: &str| -> Value {
            let payload = json!({
                "url": format!("https://journal.example/{title}"),
                "html": format!(
                    "<meta name=\"citation_title\" content=\"{title}\">\
                     <meta name=\"citation_author\" content=\"Smith, Alice\">\
                     <meta name=\"citation_pdf_url\" content=\"{fixture}{pdf_path}\">"
                ),
                "enrich": false,
                "attachPdf": true
            });
            let mut resp = ureq::post(&format!("{base}/api/add/url"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(payload.to_string())
                .expect("POST /api/add/url");
            assert_eq!(resp.status().as_u16(), 201);
            serde_json::from_str(&resp.body_mut().read_to_string().expect("body")).expect("json")
        };

        let ok = add("Good Paper", "/files/paper.pdf");
        let missing = add("Missing Paper", "/files/missing.pdf");
        let not_pdf = add("Login Wall", "/files/page.pdf");
        worker.join().expect("fixture thread");

        assert_eq!(ok["pdfAttached"], true);
        assert!(ok.get("pdfError").is_none(), "{ok}");
        for failed in [&missing, &not_pdf] {
            // The metadata item is still saved; only the attachment failed.
            assert!(failed["item"]["data"]["key"].is_string(), "{failed}");
            assert_eq!(failed["pdfAttached"], false);
        }
        assert!(
            missing["pdfError"].as_str().is_some_and(|e| e.contains("404")),
            "{missing}"
        );
        assert!(
            not_pdf["pdfError"].as_str().is_some_and(|e| e.contains("did not return a PDF")),
            "{not_pdf}"
        );

        // The downloaded bytes are stored as a child attachment of the saved item.
        let db = RusqliteBackend::open_library(&db_path_str).expect("reopen sqlite");
        let parent = ok["item"]["data"]["key"].as_str().expect("parent key");
        let kids = db
            .query_rows(
                "SELECT i.key, a.content_type, a.path FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ?",
                &[SqlValue::Text(parent.to_owned())],
            )
            .expect("children");
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].get_str("key"), ok["pdfAttachmentKey"].as_str());
        assert_eq!(kids[0].get_str("content_type"), Some("application/pdf"));
        let stored = std::fs::read(
            dir.join("storage")
                .join(ok["pdfAttachmentKey"].as_str().unwrap())
                .join("paper.pdf"),
        )
        .expect("stored PDF file");
        assert_eq!(stored, b"%PDF-1.4\n%%EOF\n");
        for key in [&missing, &not_pdf].map(|v| v["item"]["data"]["key"].as_str().unwrap().to_owned()) {
            let n = db
                .query_rows(
                    "SELECT key FROM items WHERE parent_key = ?",
                    &[SqlValue::Text(key)],
                )
                .expect("children")
                .len();
            assert_eq!(n, 0);
        }

        server.stop();
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn translators_status_and_sync_endpoints_roundtrip() {
        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start connector server");
        let base = server.base_url();

        // 1. Default status reports not installed & autoDownloadEnabled=false.
        let mut resp = ureq::get(&format!("{base}/api/translators/status"))
            .call()
            .expect("GET /api/translators/status");
        assert_eq!(resp.status().as_u16(), 200);
        let initial: Value =
            serde_json::from_str(&resp.body_mut().read_to_string().expect("body")).expect("json");
        assert_eq!(initial["installed"], false);
        assert_eq!(initial["translatorCount"], 0);
        assert_eq!(initial["autoDownloadEnabled"], false);
        assert_eq!(initial["syncBusy"], false);

        // 2. Updating TranslatorStatusSnapshot is immediately visible over HTTP.
        server.set_translator_status(TranslatorStatusSnapshot {
            installed: true,
            translator_count: 753,
            web_translator_count: 705,
            translator_dir: Some("/tmp/translators".into()),
            commit: Some("abcdef1234567".into()),
            fetched_at: Some("2026-12-11T00:00:00Z".into()),
            sync_busy: false,
            last_sync_error: None,
            auto_download_enabled: true,
            prefer_site_translators: true,
        });
        let mut resp2 = ureq::get(&format!("{base}/api/translators/status"))
            .call()
            .expect("GET /api/translators/status updated");
        assert_eq!(resp2.status().as_u16(), 200);
        let updated: Value =
            serde_json::from_str(&resp2.body_mut().read_to_string().expect("body")).expect("json");
        assert_eq!(updated["installed"], true);
        assert_eq!(updated["translatorCount"], 753);
        assert_eq!(updated["webTranslatorCount"], 705);
        assert_eq!(updated["autoDownloadEnabled"], true);
        assert_eq!(updated["preferSiteTranslators"], true);

        // 3. POST /api/translators/sync queues a sync request on the desktop app.
        let auth = format!("Bearer {}", server.access_token());
        assert!(!server.take_translator_sync_requested());
        let mut sync_resp = ureq::post(&format!("{base}/api/translators/sync"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send("{}")
            .expect("POST /api/translators/sync");
        assert_eq!(sync_resp.status().as_u16(), 202);
        let sync_body: Value = serde_json::from_str(
            &sync_resp.body_mut().read_to_string().expect("body"),
        )
        .expect("json");
        assert_eq!(sync_body["accepted"], true);
        assert_eq!(sync_body["alreadySyncing"], false);
        assert!(server.take_translator_sync_requested());
        assert!(!server.take_translator_sync_requested());

        // 4. When already syncing, POST /api/translators/sync reports alreadySyncing=true without re-queueing.
        server.set_translator_status(TranslatorStatusSnapshot {
            sync_busy: true,
            ..Default::default()
        });
        let mut busy_resp = ureq::post(&format!("{base}/api/translators/sync"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send("{}")
            .expect("POST /api/translators/sync while busy");
        assert_eq!(busy_resp.status().as_u16(), 202);
        let busy_body: Value = serde_json::from_str(
            &busy_resp.body_mut().read_to_string().expect("body"),
        )
        .expect("json");
        assert_eq!(busy_body["alreadySyncing"], true);
        assert!(!server.take_translator_sync_requested());

        // 5. Daemon role refuses sync with 409.
        server.ui_selection().set_is_daemon(true);
        let daemon_resp = ureq::post(&format!("{base}/api/translators/sync"))
            .config()
            .http_status_as_error(false)
            .build()
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send("{}")
            .expect("POST /api/translators/sync on daemon");
        assert_eq!(daemon_resp.status().as_u16(), 409);

        server.stop();
    }

    #[test]
    fn desktop_http_add_url_flags_sparse_webpage_only_for_bare_pages() {
        let db_file = std::env::temp_dir().join(format!(
            "zn-desktop-http-sparse-url-{}.sqlite",
            std::process::id()
        ));
        let db_path_str = db_file.to_string_lossy().into_owned();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
        {
            let _ = RusqliteBackend::open_library(&db_path_str).expect("init sqlite");
        }

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path_str.clone()),
        })
        .expect("start connector server");
        let base = server.base_url();

        // 1. Rich scholarly article must NOT trigger sparse_webpage_saved.
        let rich = json!({
            "url": "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00999-1/fulltext",
            "html": r#"<!DOCTYPE html><html><head>
                <meta name="citation_title" content="Rich Lancet Article">
                <meta name="citation_author" content="Patel, Priya">
                <meta name="citation_journal_title" content="The Lancet">
                <meta name="citation_publication_date" content="2026/04/01">
            </head><body></body></html>"#,
            "enrich": false
        });
        let rich_auth = format!("Bearer {}", server.access_token());
        let rich_resp = ureq::post(&format!("{base}/api/add/url"))
            .header("Content-Type", "application/json")
            .header("Authorization", &rich_auth)
            .send(rich.to_string())
            .expect("POST rich /api/add/url");
        assert_eq!(rich_resp.status().as_u16(), 201);
        assert!(
            !server.take_sparse_webpage_saved(),
            "rich journalArticle must not set sparse_webpage_saved"
        );

        // 2. Bare webpage with only <title> MUST trigger sparse_webpage_saved.
        let bare = json!({
            "url": "https://bespoke.example.org/entry/42",
            "html": r#"<!DOCTYPE html><html><head><title>Bespoke Entry 42</title></head><body><p>Minimal</p></body></html>"#,
            "enrich": false
        });
        let bare_resp = ureq::post(&format!("{base}/api/add/url"))
            .header("Content-Type", "application/json")
            .header("Authorization", &rich_auth)
            .send(bare.to_string())
            .expect("POST bare /api/add/url");
        assert_eq!(bare_resp.status().as_u16(), 201);
        assert!(
            server.take_sparse_webpage_saved(),
            "bare webpage without creators/date/identifiers must set sparse_webpage_saved"
        );
        assert!(!server.take_sparse_webpage_saved());

        server.stop();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
    }

    #[test]
    fn desktop_http_add_url_allows_browser_extension_origin_and_blocks_web_origin() {
        let db_file = std::env::temp_dir().join(format!(
            "zn-desktop-http-ext-origin-{}.sqlite",
            std::process::id()
        ));
        let db_path_str = db_file.to_string_lossy().into_owned();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
        {
            let _ = RusqliteBackend::open_library(&db_path_str).expect("init sqlite");
        }

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path_str.clone()),
        })
        .expect("start connector server");
        let base = server.base_url();

        let bbc = json!({
            "url": "https://www.bbc.co.uk/news/articles/c1234567890o",
            "html": r#"<!DOCTYPE html><html><head>
                <title>Breakthrough in battery storage - BBC News</title>
                <script type="application/ld+json">{
                    "@context": "https://schema.org",
                    "@type": "NewsArticle",
                    "headline": "Breakthrough in battery storage",
                    "publisher": {"@type": "Organization", "name": "BBC News"}
                }</script>
            </head><body></body></html>"#,
            "enrich": false
        });

        // 0. Unpaired browser extension without token is rejected with 401.
        let ext_unauth = ureq::post(&format!("{base}/api/add/url"))
            .header("Content-Type", "application/json")
            .header("Origin", "chrome-extension://eppaficedmefeepfigmgilmbfkdhcdol")
            .config()
            .http_status_as_error(false)
            .build()
            .send(bbc.to_string())
            .expect("unauthenticated extension POST /api/add/url");
        assert_eq!(ext_unauth.status().as_u16(), 401);

        // 1. Paired browser extension POST /api/add/url succeeds and parses BBC HTML.
        let auth = format!("Bearer {}", server.access_token());
        let mut ext_resp = ureq::post(&format!("{base}/api/add/url"))
            .header("Content-Type", "application/json")
            .header("Origin", "chrome-extension://eppaficedmefeepfigmgilmbfkdhcdol")
            .header("Authorization", &auth)
            .send(bbc.to_string())
            .expect("extension POST /api/add/url");
        assert_eq!(ext_resp.status().as_u16(), 201);
        let saved: Value = serde_json::from_str(
            &ext_resp.body_mut().read_to_string().expect("ext body"),
        )
        .expect("ext json");
        assert_eq!(saved["item"]["data"]["itemType"], "newspaperArticle");
        assert_eq!(
            saved["item"]["data"]["title"],
            "Breakthrough in battery storage"
        );

        // 2. Arbitrary cross-origin web page is still rejected with 403 forbidden origin.
        let web_err = ureq::post(&format!("{base}/api/add/url"))
            .header("Content-Type", "application/json")
            .header("Origin", "https://evil.example")
            .config()
            .http_status_as_error(false)
            .build()
            .send(bbc.to_string())
            .expect("web POST /api/add/url");
        assert_eq!(web_err.status().as_u16(), 403);

        // 3. Internal routes remain blocked even for extension origins.
        let internal_err = ureq::post(&format!("{base}/api/internal/handoff"))
            .header("Content-Type", "application/json")
            .header("Origin", "chrome-extension://eppaficedmefeepfigmgilmbfkdhcdol")
            .config()
            .http_status_as_error(false)
            .build()
            .send("{}")
            .expect("extension POST /api/internal/handoff");
        assert_eq!(internal_err.status().as_u16(), 403);

        server.stop();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db_path_str}{suffix}"));
        }
    }

    #[test]
    fn a_pdf_from_the_zotero_connector_is_stored() {
        let dir = std::env::temp_dir().join(format!("zn-connector-save-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("library.sqlite").to_string_lossy().into_owned();
        drop(RusqliteBackend::open_library(&db_path).expect("init temp sqlite"));
        let server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path.clone()),
        })
        .expect("start connector server");
        let agent = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
        // The requests of the Zotero Connector 5.0.218 in Firefox, in its order.
        let send = |path: &str, content_type: &str, metadata: Option<&str>, body: &[u8]| {
            let mut request = agent
                .post(format!("{}/connector/{path}", server.base_url()))
                .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:150.0) Gecko/20100101 Firefox/150.0")
                .header("Origin", "moz-extension://11111111-2222-3333-4444-555555555555")
                .header("X-Zotero-Version", "5.0.218")
                .header("X-Zotero-Connector-API-Version", "3")
                .header("Content-Type", content_type);
            if let Some(metadata) = metadata {
                request = request.header("X-Metadata", metadata);
            }
            let answer = request.send(body).expect(path);
            let status = answer.status().as_u16();
            (status, answer.into_body().read_to_string().expect(path))
        };
        let json = "application/json";
        let paper = json!({ "id": "a1", "itemType": "journalArticle", "title": "Quiet rooms", "attachments": [], "tags": [], "notes": [] });
        let saved = send("saveItems", json, None, json!({ "sessionID": "S1", "uri": "https://example.org/", "items": [paper] }).to_string().as_bytes());
        assert_eq!(saved.0, 201, "{saved:?}");
        let (_, target) = send("getSelectedCollection", json, None, b"{}");
        assert_eq!(serde_json::from_str::<Value>(&target).expect("json")["filesEditable"], true);
        let mut pdf = b"%PDF-1.4\n".to_vec();
        pdf.resize(3_000_000, b' ');
        let metadata = r#"{"id":"b1","url":"https://example.org/paper.pdf","contentType":"application/pdf","parentItemID":"a1","title":"Full Text PDF"}"#;
        let stored = send("saveAttachment?sessionID=S1", "application/pdf", Some(metadata), &pdf);
        assert_eq!(stored.0, 201, "{stored:?}");
        let db = RusqliteBackend::open_existing(&db_path).expect("open");
        let files = db.query_rows("SELECT path FROM attachments WHERE content_type = 'application/pdf'", &[]).expect("rows");
        assert_eq!(files.len(), 1);
        let path = files[0].get_str("path").expect("path").replace("storage:", "");
        assert_eq!(std::fs::read(&path).expect("the file").len(), pdf.len());
        drop((db, server));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_items_registers_session_for_followup_save_single_file_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "zn-connector-save-snapshot-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("library.sqlite");
        let db_path_str = db_path.to_string_lossy().into_owned();
        {
            let _db = RusqliteBackend::open_library(&db_path_str).expect("init temp sqlite");
        }

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path_str.clone()),
        })
        .expect("start connector server");
        let base = server.base_url();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();

        // 1. POST /connector/saveItems with a sessionID and connector item id
        let save_resp = agent
            .post(&format!("{base}/connector/saveItems"))
            .header("Content-Type", "application/json")
            .send(
                json!({
                    "sessionID": "S-snap-1",
                    "items": [{
                        "id": "conn-item-1",
                        "itemType": "journalArticle",
                        "title": "Snapshot Followup Verification",
                        "url": "https://example.org/articles/snap-1"
                    }]
                })
                .to_string(),
            )
            .expect("POST /connector/saveItems");
        assert_eq!(save_resp.status().as_u16(), 201);
        let save_json: Value = serde_json::from_str(
            &save_resp
                .into_body()
                .read_to_string()
                .expect("saveItems body"),
        )
        .expect("saveItems json");
        assert_eq!(save_json["count"], 1);
        let parent_key = save_json["saved"][0]
            .as_str()
            .expect("saved parent key")
            .to_owned();

        let events = server.drain_events();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                ConnectorEvent::ItemsSaved { keys, .. } if keys == &vec![parent_key.clone()]
            )),
            "expected ConnectorEvent::ItemsSaved for {parent_key}, got {events:?}"
        );

        // 2. Follow-up POST /connector/saveSingleFile using the same sessionID
        let html = "<!DOCTYPE html><html><body><h1>Saved Web Snapshot</h1></body></html>";
        let snap_resp = agent
            .post(&format!("{base}/connector/saveSingleFile"))
            .header("Content-Type", "application/json")
            .send(
                json!({
                    "sessionID": "S-snap-1",
                    "url": "https://example.org/articles/snap-1",
                    "title": "Snapshot",
                    "snapshotContent": html,
                    "items": [{ "id": "conn-item-1" }]
                })
                .to_string(),
            )
            .expect("POST /connector/saveSingleFile");
        assert_eq!(
            snap_resp.status().as_u16(),
            201,
            "saveSingleFile must find the session created by saveItems"
        );

        // 3. Verify the HTML snapshot attachment was stored under parent_key and written to disk
        let db = RusqliteBackend::open_library(&db_path_str).expect("reopen temp sqlite");
        let rows = db
            .query_rows(
                "SELECT i.key, a.content_type, a.path FROM items i \
                 JOIN attachments a ON a.item_key = i.key \
                 WHERE i.parent_key = ?",
                &[SqlValue::Text(parent_key.clone())],
            )
            .expect("query child attachments");
        assert_eq!(
            rows.len(),
            1,
            "expected 1 HTML snapshot attachment under {parent_key}"
        );
        assert_eq!(rows[0].get_str("content_type"), Some("text/html"));
        let stored_path = rows[0]
            .get_str("path")
            .expect("snapshot attachment path must be populated");
        let disk_html = std::fs::read_to_string(stored_path)
            .expect("snapshot HTML file must exist on disk");
        assert_eq!(disk_html, html);

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
#[cfg(test)]
mod items_lookup_tests {
    use super::*;
    use zn_db::db::items::{CreateItemOptions, create_item};

    fn lookup(db: &RusqliteBackend, query: &[(&str, &str)]) -> (u16, Value) {
        let req = ApiRequest {
            method: "GET".to_owned(),
            path: "/api/items/lookup".to_owned(),
            query: query
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            headers: BTreeMap::new(),
            body: None,
        };
        let res = handle_items_lookup(db, &req);
        (res.status, serde_json::from_slice(&res.body).expect("json body"))
    }

    #[test]
    fn items_lookup_reports_found_item_and_misses() {
        let db = RusqliteBackend::open_library(":memory:").expect("open library");
        create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Saved article",
                "DOI": "10.1000/saved.2",
                "url": "https://journal.example/saved-2"
            })
            .as_object()
            .expect("object"),
            None,
            CreateItemOptions {
                key: Some("SAVED002".into()),
                ..Default::default()
            },
        )
        .expect("create item");

        let (status, body) = lookup(&db, &[("doi", "doi:10.1000/SAVED.2")]);
        assert_eq!(status, 200);
        assert_eq!(body["found"], true);
        assert_eq!(body["item"]["key"], "SAVED002");
        assert_eq!(body["item"]["title"], "Saved article");

        let (status, body) = lookup(&db, &[("url", "http://www.journal.example/saved-2/#frag")]);
        assert_eq!(status, 200);
        assert_eq!(body["item"]["key"], "SAVED002");

        let (status, body) = lookup(&db, &[("arxiv", "2401.00001")]);
        assert_eq!(status, 200);
        assert_eq!(body, json!({ "found": false, "item": null }));

        assert_eq!(lookup(&db, &[]).0, 400);
        assert_eq!(lookup(&db, &[("doi", "10.1000/saved.2"), ("library", "999")]).0, 404);
    }
}
#[cfg(test)]
mod worker_pool_tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpStream;

    fn temp_library(tag: &str) -> String {
        let path = std::env::temp_dir()
            .join(format!("zn-pool-{tag}-{}.sqlite", std::process::id()))
            .to_string_lossy()
            .into_owned();
        remove_library(&path);
        drop(RusqliteBackend::open_library(&path).expect("init library"));
        path
    }

    fn remove_library(path: &str) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
    }

    fn start(db_path: &str) -> ConnectorServerHandle {
        ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_path.to_owned()),
        })
        .expect("start connector server")
    }

    fn get(url: &str, headers: &[(&str, &str)]) -> ureq::http::Response<ureq::Body> {
        let mut req = ureq::get(url);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        req.config()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .call()
            .expect("GET")
    }

    fn header(resp: &ureq::http::Response<ureq::Body>, name: &str) -> String {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    }

    #[test]
    fn requests_of_unclear_length_are_refused() {
        use std::io::{Read as _, Write as _};

        let server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start connector server");
        let port = server.port();
        // What follows the headers is a second request if the server gets the length wrong.
        let answers = |headers: &str, body: &str| {
            let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
            client
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            // In one piece: closing a connection with bytes still on their way resets it, and the
            // client may then not see the answer.
            let request = format!(
                "GET /connector/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                 {headers}\r\n{body}"
            );
            client.write_all(request.as_bytes()).expect("send");
            let mut answer = String::new();
            client.read_to_string(&mut answer).expect("an answer");
            answer
        };
        for headers in [
            "Transfer-Encoding: identity\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: identity\r\n",
            "Transfer-Encoding: chunked\r\nContent-Length: 5\r\n",
            "Content-Length: 5\r\nContent-Length: 6\r\n",
            "Content-Length: +5\r\n",
            "Content-Length: five\r\n",
            "Content-Length:\r\n",
            "X-Note: one\nTransfer-Encoding: chunked\r\n",
        ] {
            let answer = answers(headers, "0\r\n\r\nGET /connector/ping HTTP/1.1\r\n\r\n");
            assert!(answer.starts_with("HTTP/1.1 400"), "{headers:?}: {answer}");
            assert_eq!(answer.matches("HTTP/1.1 ").count(), 1, "{headers:?}: {answer}");
        }
        for (headers, body) in [
            ("", ""),
            ("Content-Length: 5\r\n", "hello"),
            ("Content-Length: 5\r\nContent-Length: 5\r\n", "hello"),
            ("Transfer-Encoding: Chunked\r\n", "5\r\nhello\r\n0\r\n\r\n"),
        ] {
            let answer = answers(headers, body);
            assert!(answer.starts_with("HTTP/1.1 200"), "{headers:?}: {answer}");
        }
    }

    #[test]
    fn a_server_that_cannot_stop_accepting_still_ends() {
        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start connector server");
        let started = std::time::Instant::now();
        // As if the first word to the accepting thread got lost.
        server.draining.store(true, Ordering::SeqCst);
        server.finish_drain();
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    /// Sends `count` requests at once and returns how many answers came.
    fn pipelined(port: u16, path: &str, count: usize) -> usize {
        use std::io::Read as _;

        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        client
            .write_all(request.repeat(count).as_bytes())
            .expect("send");
        let mut answers = Vec::new();
        let mut part = [0; 16 * 1024];
        let seen = |answers: &[u8]| String::from_utf8_lossy(answers).matches("HTTP/1.1 200").count();
        while seen(&answers) < count {
            match client.read(&mut part) {
                Ok(read) if read > 0 => answers.extend(&part[..read]),
                _ => break,
            }
        }
        seen(&answers)
    }

    /// A worker must not keep the connection to the library while it waits for its answer's turn:
    /// the answer before it may need that connection.
    #[test]
    fn pipelined_requests_do_not_wait_for_each_other() {
        let db_path = temp_library("pipelined");
        // An in-memory library has one connection for everything.
        for (library, path) in [
            (db_path.as_str(), "/api/ui/selection"),
            (db_path.as_str(), "/api/items?limit=1"),
            (":memory:", "/api/ui/selection"),
            (":memory:", "/connector/ping"),
        ] {
            let mut server = start(library);
            for round in 0..200 {
                let answered = pipelined(server.port(), path, 8);
                assert_eq!(answered, 8, "{library} {path}, round {round}");
            }
            server.stop();
        }
        remove_library(&db_path);
    }

    #[test]
    fn a_client_that_does_not_read_its_answer_keeps_nobody_from_writing() {
        use std::io::Read as _;

        let db_path = temp_library("unread");
        let mut server = start(&db_path);
        let base = server.base_url();
        let save = |session: &str, note: &str| {
            let item = json!({ "itemType": "book", "title": session, "abstractNote": note });
            ureq::post(&format!("{base}/connector/saveItems"))
                .config()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(20)))
                .build()
                .header("Content-Type", "application/json")
                .send(
                    json!({ "sessionID": session, "uri": "https://e.org", "items": [item] })
                        .to_string(),
                )
                .map(|answer| answer.status().as_u16())
        };
        // More than the system keeps for a client that does not read.
        const SIZE: usize = 8 * 1024 * 1024;
        for n in 0..4 {
            assert_eq!(save(&format!("large{n}"), &"a".repeat(SIZE)).expect("save"), 201);
        }
        let path = "/api/users/0/items";
        assert_eq!(classify_lane("GET", path), Lane::Write);
        let mut unread = TcpStream::connect(("127.0.0.1", server.port())).expect("connect");
        write!(unread, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .expect("send");
        let mut start_of_answer = [0; 12];
        unread.read_exact(&mut start_of_answer).expect("an answer");
        assert_eq!(&start_of_answer, b"HTTP/1.1 200");

        assert_eq!(save("other", "").expect("answered in time"), 201);

        let mut rest = Vec::new();
        unread.read_to_end(&mut rest).expect("the rest");
        assert!(rest.len() > 4 * SIZE, "{}", rest.len());
        server.stop();
        remove_library(&db_path);
    }

    #[test]
    fn classify_lane_keeps_only_read_endpoints_off_the_writer() {
        for (method, url) in [
            ("GET", "/connector/ping"),
            ("POST", "/connector/ping"),
            ("GET", "/api/internal/role"),
            ("GET", "/api/collections"),
            ("GET", "/api/items?limit=5"),
            ("GET", "/api/items/lookup?doi=10.1/x"),
            ("GET", "/api/items/ABCD2345"),
            ("GET", "/api/browser/db?raw=1"),
            ("POST", "/api/ui/selection"),
            ("OPTIONS", "/api/add/url"),
            ("GET", "/reader/snapshot?path=a.html"),
        ] {
            assert_eq!(classify_lane(method, url), Lane::Read, "{method} {url}");
        }
        assert_eq!(classify_lane("GET", "/api/ui/selection"), Lane::Selection);
        assert_eq!(
            classify_lane("POST", "/connector/document/respond"),
            Lane::Dialog
        );
        assert_eq!(classify_lane("POST", "/api/auth/pair"), Lane::Dialog);
        assert_eq!(
            classify_lane("POST", "/api/attachments/ATT12345/open-external"),
            Lane::Dialog
        );
        for (method, url) in [
            ("POST", "/api/add/url"),
            ("POST", "/connector/saveItems"),
            ("POST", "/api/ui/reveal"),
            ("POST", "/api/items"),
            ("GET", "/api/items/ABCD2345/children"),
            ("GET", "/api/cite/styles"),
        ] {
            assert_eq!(classify_lane(method, url), Lane::Write, "{method} {url}");
        }
    }

    #[test]
    fn stalled_upload_blocks_neither_reads_nor_writes() {
        let db_path = temp_library("stalled-write");
        let mut server = start(&db_path);
        let base = server.base_url();

        // An upload whose body never arrives keeps one thread waiting and no lane.
        let addr = base.trim_start_matches("http://").to_owned();
        let mut stalled = TcpStream::connect(&addr).expect("connect");
        stalled
            .write_all(
                b"POST /connector/saveItems HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                  Content-Type: application/json\r\nContent-Length: 1048576\r\n\r\n",
            )
            .expect("send headers");
        std::thread::sleep(Duration::from_millis(300));

        let auth = format!("Bearer {}", server.access_token());
        for path in [
            "/api/internal/role",
            "/api/ui/selection",
            "/api/collections",
            "/api/items",
            "/api/browser/db",
        ] {
            let started = std::time::Instant::now();
            let resp = get(&format!("{base}{path}"), &[("Authorization", auth.as_str())]);
            assert_eq!(resp.status().as_u16(), 200, "{path}");
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "{path} waited behind the stalled write"
            );
        }
        let written = ureq::post(format!("{base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .config()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .send(r#"{"key":"ABCD2345"}"#)
            .expect("a write is answered while the upload stalls");
        assert_eq!(written.status().as_u16(), 404);

        // A web page is refused on its headers, large body or not.
        let mut foreign = TcpStream::connect(&addr).expect("connect");
        foreign
            .set_read_timeout(Some(Duration::from_secs(4)))
            .expect("read timeout");
        foreign
            .write_all(
                b"POST /api/items HTTP/1.1\r\nHost: evil.example\r\n\
                  Content-Type: application/json\r\nContent-Length: 4096\r\n\r\n",
            )
            .expect("send headers");
        foreign.write_all(&[b' '; 4096]).expect("send body");
        let mut status = [0u8; 12];
        std::io::Read::read_exact(&mut foreign, &mut status).expect("status line");
        assert_eq!(&status, b"HTTP/1.1 403");

        let started = std::time::Instant::now();
        server.stop();
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "the stalled upload held up shutdown"
        );
        drop(stalled);
        remove_library(&db_path);
    }

    #[test]
    fn browser_db_serves_raw_gzip_and_not_modified_over_http() {
        let db_path = temp_library("browser-db");
        let mut server = start(&db_path);
        let url = format!("{}/api/browser/db", server.base_url());
        let auth = format!("Bearer {}", server.access_token());

        // Unauthenticated requests cannot dump the SQLite library.
        let unauth = get(&url, &[]);
        assert_eq!(unauth.status().as_u16(), 401);

        let mut plain = get(
            &url,
            &[("Accept-Encoding", "identity"), ("Authorization", auth.as_str())],
        );
        assert_eq!(plain.status().as_u16(), 200);
        assert_eq!(header(&plain, "content-type"), "application/vnd.sqlite3");
        let etag = header(&plain, "etag");
        assert!(etag.starts_with("W/\""), "etag: {etag}");
        let raw = plain.body_mut().read_to_vec().expect("raw body");
        assert!(raw.starts_with(b"SQLite format 3\0"));

        let mut gz = get(
            &url,
            &[("Accept-Encoding", "gzip"), ("Authorization", auth.as_str())],
        );
        assert_eq!(header(&gz, "content-type"), "application/x-sqlite3+gzip");
        let gz_etag = header(&gz, "etag");
        assert_ne!(gz_etag, etag);
        let gz_body = gz.body_mut().read_to_vec().expect("gzip body");
        assert!(gz_body.starts_with(&[0x1f, 0x8b]));

        // `?raw=1` wins over an `Accept-Encoding` that lists gzip.
        let mut forced = get(
            &format!("{url}?raw=1"),
            &[("Accept-Encoding", "gzip"), ("Authorization", auth.as_str())],
        );
        assert_eq!(header(&forced, "content-type"), "application/vnd.sqlite3");
        assert!(forced
            .body_mut()
            .read_to_vec()
            .expect("forced raw body")
            .starts_with(b"SQLite format 3\0"));

        let mut again = get(
            &url,
            &[
                ("Accept-Encoding", "identity"),
                ("If-None-Match", etag.as_str()),
                ("Authorization", auth.as_str()),
            ],
        );
        assert_eq!(again.status().as_u16(), 304);
        assert_eq!(header(&again, "etag"), etag);
        assert!(again.body_mut().read_to_vec().expect("304 body").is_empty());

        server.stop();
        remove_library(&db_path);
    }

    #[test]
    fn with_only_the_engine_a_window_with_the_key_answers_and_a_token_is_not_enough() {
        let db_path = temp_library("auth-pair-engine");
        let mut server = start(&db_path);
        let port = server.port();
        let base = server.base_url();
        let token = server.access_token();
        let ui = Arc::clone(server.ui_selection());
        ui.set_is_daemon(true);
        let (key_tx, keys) = mpsc::channel::<String>();
        let keys = Mutex::new(keys);
        ui.open_prompt_windows_with(Box::new(move |key| Ok(key_tx.send(key.to_owned())?)))
            .expect("prompt windows");
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();
        let pair = |origin: &str| {
            agent
                .post(&format!("{base}/api/auth/pair"))
                .header("Content-Type", "application/json")
                .header("Origin", origin)
                .send(r#"{"client":"Zinc Browser Extension"}"#)
                .expect("pair")
        };

        // A web page is refused before anything opens.
        assert_eq!(pair("https://evil.example").status().as_u16(), 403);
        assert!(keys.lock().unwrap().try_recv().is_err(), "no window opened");

        std::thread::scope(|scope| {
            let window = scope.spawn(|| {
                let key = keys
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20))
                    .expect("window");
                let prompt = zn_engine_ctl::zotero_compat::engine_prompt(port, &key).expect("question");
                let PendingPrompt::ClientPairing(pairing) = &prompt else {
                    panic!("{prompt:?}");
                };
                assert_eq!(pairing.origin.as_deref(), Some("chrome-extension://testext"));

                // A program with the access token can neither read nor answer the question.
                let answer = json!({ "id": prompt.id(), "answer": "allow" }).to_string();
                for guess in ["", token.as_str()] {
                    let refused = agent
                        .post(&format!("{base}/api/internal/prompt"))
                        .header("Content-Type", "application/json")
                        .header("Authorization", &format!("Bearer {token}"))
                        .header("X-Zinc-Prompt-Key", guess)
                        .send(&answer)
                        .expect("answer without the key");
                    assert_eq!(refused.status().as_u16(), 403);
                }
                assert!(zn_engine_ctl::zotero_compat::engine_prompt(port, &token).is_none());

                let approved = agent
                    .post(&format!("{base}/api/internal/prompt"))
                    .header("Content-Type", "application/json")
                    .header("Authorization", &format!("Bearer {token}"))
                    .header("X-Zinc-Prompt-Key", &key)
                    .send(&answer)
                    .expect("answer");
                assert_eq!(approved.status().as_u16(), 200);
                key
            });
            let mut answer = pair("chrome-extension://testext");
            let key = window.join().expect("window");
            assert_eq!(answer.status().as_u16(), 200);
            let body: Value =
                serde_json::from_str(&answer.body_mut().read_to_string().unwrap()).unwrap();
            assert_eq!(body["token"].as_str(), Some(token.as_str()));
            assert!(zn_engine_ctl::zotero_compat::engine_prompt(port, &key).is_none(), "nothing is open");
        });
        assert!(keys.lock().unwrap().try_recv().is_err(), "one window for one question");

        server.stop();
        remove_library(&db_path);
    }

    #[test]
    fn auth_pair_requires_in_app_approval_and_issues_token_once_approved() {
        let db_path = temp_library("auth-pair");
        let mut server = start(&db_path);
        let base = server.base_url();
        let expected_token = server.access_token();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();

        // Without an attached desktop UI, pairing fails with 409 and never returns the token.
        let no_ui = agent
            .post(&format!("{base}/api/auth/pair"))
            .header("Content-Type", "application/json")
            .header("Origin", "chrome-extension://testext")
            .send(r#"{"client":"Zinc Browser Extension"}"#)
            .expect("POST /api/auth/pair without UI");
        assert_eq!(no_ui.status().as_u16(), 409);

        // A web page origin cannot initiate pairing.
        let web_err = agent
            .post(&format!("{base}/api/auth/pair"))
            .header("Content-Type", "application/json")
            .header("Origin", "https://evil.example")
            .send(r#"{"client":"Evil"}"#)
            .expect("POST /api/auth/pair from web");
        assert_eq!(web_err.status().as_u16(), 403);

        // With UI polling: declining returns 403 and no token.
        let ui = Arc::clone(server.ui_selection());
        assert!(ui.poll_pending_prompt().is_none());
        let ui_deny = Arc::clone(&ui);
        let deny_t = std::thread::spawn(move || {
            for _ in 0..200 {
                if let Some(PendingPrompt::ClientPairing(p)) = ui_deny.poll_pending_prompt() {
                    assert_eq!(p.client_name, "Zinc Browser Extension");
                    assert_eq!(p.origin.as_deref(), Some("chrome-extension://testext"));
                    assert!(ui_deny.answer_pending_prompt(&p.id, PromptAnswer::Refuse));
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out waiting for pairing prompt (deny)");
        });
        let declined = agent
            .post(&format!("{base}/api/auth/pair"))
            .header("Content-Type", "application/json")
            .header("Origin", "chrome-extension://testext")
            .send(r#"{"client":"Zinc Browser Extension"}"#)
            .expect("POST /api/auth/pair declined");
        deny_t.join().unwrap();
        assert_eq!(declined.status().as_u16(), 403);

        // With UI polling: approving returns 200 with the active access token.
        let ui_allow = Arc::clone(&ui);
        let allow_t = std::thread::spawn(move || {
            for _ in 0..200 {
                if let Some(p) = ui_allow.poll_pending_prompt() {
                    assert!(ui_allow.answer_pending_prompt(p.id(), PromptAnswer::Allow));
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out waiting for pairing prompt (allow)");
        });
        let mut approved = agent
            .post(&format!("{base}/api/auth/pair"))
            .header("Content-Type", "application/json")
            .header("Origin", "chrome-extension://testext")
            .send(r#"{"client":"Zinc Browser Extension"}"#)
            .expect("POST /api/auth/pair approved");
        allow_t.join().unwrap();
        assert_eq!(approved.status().as_u16(), 200);
        let body: Value =
            serde_json::from_str(&approved.body_mut().read_to_string().unwrap()).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["token"].as_str(), Some(expected_token.as_str()));

        server.stop();
        remove_library(&db_path);
    }

    #[test]
    fn parse_mcp_add_items_call_matches_only_single_add_items() {
        let mk = |method: &str, path: &str, body: Value| ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: Some(serde_json::to_vec(&body).unwrap()),
        };
        let add_req = mk(
            "POST",
            "/mcp",
            json!({
                "jsonrpc": "2.0",
                "id": 42,
                "method": "tools/call",
                "params": { "name": "add_items", "arguments": { "identifiers": ["10.1000/x"] } }
            }),
        );
        let parsed = parse_mcp_add_items_call(&add_req).expect("should match add_items");
        assert_eq!(parsed.id, json!(42));
        assert_eq!(parsed.args["identifiers"], json!(["10.1000/x"]));

        let other_tool = mk(
            "POST",
            "/mcp",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "list_items", "arguments": {} }
            }),
        );
        assert!(parse_mcp_add_items_call(&other_tool).is_none());
        let get_req = mk("GET", "/mcp", json!({}));
        assert!(parse_mcp_add_items_call(&get_req).is_none());

        // While a tool only reads, the change of another program is not the assistant's.
        let opts = McpOptions::default();
        let call = |tool: &str| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool } });
        assert!(calls_a_writing_tool(&mk("POST", "/mcp", call("update_item")), &opts));
        assert!(calls_a_writing_tool(&mk("POST", "/mcp", json!([call("list_items"), call("update_item")])), &opts));
        assert!(!calls_a_writing_tool(&other_tool, &opts));
        assert!(!calls_a_writing_tool(&mk("POST", "/mcp", json!({ "method": "tools/list" })), &opts));
    }

    #[test]
    fn mcp_add_items_does_not_hold_writer_lock_during_lookup_and_emits_saved_event() {
        struct BlockingAdder {
            started: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl ItemAdder for BlockingAdder {
            fn lookup_batch(
                &self,
                _inputs: &[String],
                _deadline_ms: u64,
            ) -> Vec<zn_mcp::mcp::tools::AddLookupResult> {
                let _ = self.started.send(());
                let _ = self.release.lock().unwrap().recv();
                vec![zn_mcp::mcp::tools::AddLookupResult::Found(
                    json!({
                        "itemType": "journalArticle",
                        "title": "Async Added Paper",
                        "DOI": "10.1000/async-add"
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                )]
            }

            fn fetch_pdf(
                &self,
                _item: &Map<String, Value>,
                _pdf_url: Option<&str>,
            ) -> Result<(String, Vec<u8>), String> {
                Ok(("paper.pdf".to_owned(), b"%PDF-1.4".to_vec()))
            }

            fn store_pdf(&self, db: &dyn SqlBackend, key: &str, _: &str, _: &[u8]) -> Result<String, String> {
                db.execute("UPDATE items SET year = 2026 WHERE key = ?", &[SqlValue::Text(key.to_owned())])
                    .map_err(|e| e.to_string())?;
                Ok("PDFAAAA2".to_owned())
            }
        }

        let dir = std::env::temp_dir().join(format!("zn-mcp-add-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.sqlite").to_string_lossy().into_owned();
        let writer = RusqliteBackend::open_library(&db_path).unwrap();
        let selection_reader = open_reader(&db_path).map(Mutex::new);
        let ui_selection = Arc::new(UiSelectionState::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::new(ServerShared {
            ui_selection: Arc::clone(&ui_selection),
            sessions: Arc::new(SessionManager::default()),
            events: Arc::clone(&events),
            db_path: Some(db_path.clone()),
            writer: Mutex::new(writer),
            selection_reader,
            reader_path: Some(db_path.clone()),
            mcp_add_busy: AtomicBool::new(false),
            ref_updates: Arc::new(crate::mcp_ref_updates::ServiceReferenceUpdater::public_web(
                Some(db_path.clone()),
            )),
            mcp_ref_update_busy: AtomicBool::new(false),
        });
        let rev_before = ui_selection.snapshot().rev;
        let self_writes = crate::DbSelfWriteState::new();
        ui_selection.set_self_writes(self_writes.clone());
        let changes = || self_writes.plugin_writes().load(Ordering::SeqCst);

        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let adder = BlockingAdder {
            started: started_tx,
            release: Mutex::new(release_rx),
        };
        let api = ApiRequest {
            method: "POST".to_owned(),
            path: "/mcp".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("host".to_owned(), "127.0.0.1:23120".to_owned())]),
            body: Some(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "method": "tools/call",
                    "params": { "name": "add_items", "arguments": { "identifiers": ["10.1000/async-add"], "attachPdf": true } }
                }))
                .unwrap(),
            ),
        };
        let call = parse_mcp_add_items_call(&api).unwrap();

        let shared_bg = Arc::clone(&shared);
        let bg = std::thread::spawn(move || serve_mcp_add_api(&shared_bg, &api, call, &adder));

        // Wait until phase 1 lookup is actively blocked.
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // A second concurrent add_items call must immediately report busy without blocking.
        let busy_api = ApiRequest {
            method: "POST".to_owned(),
            path: "/mcp".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("host".to_owned(), "127.0.0.1:23120".to_owned())]),
            body: Some(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 8,
                    "method": "tools/call",
                    "params": { "name": "add_items", "arguments": { "identifiers": ["10.1000/second"] } }
                }))
                .unwrap(),
            ),
        };
        let busy_call = parse_mcp_add_items_call(&busy_api).unwrap();
        let busy_resp = serve_mcp_add_api(&shared, &busy_api, busy_call, &BlockingAdder {
            started: mpsc::sync_channel(1).0,
            release: Mutex::new(mpsc::sync_channel(1).1),
        });
        let busy_json: Value = serde_json::from_slice(&busy_resp.body).unwrap();
        assert_eq!(busy_json["result"]["isError"], true);
        assert!(
            busy_json["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("busy"),
            "{busy_json}"
        );

        // While the lookup is waiting, another thread must be able to write to the DB immediately.
        let shared_w = Arc::clone(&shared);
        let writer_res = std::thread::spawn(move || {
            let db = shared_w.writer.try_lock().expect("writer lock must NOT be held during lookup");
            zn_db::db::items::create_item(
                &*db,
                json!({ "itemType": "book", "title": "Concurrent Write" })
                    .as_object()
                    .unwrap(),
                None,
                zn_db::db::items::CreateItemOptions::default(),
            )
            .unwrap();
        })
        .join();
        assert!(writer_res.is_ok(), "concurrent write failed during lookup");

        assert_eq!(changes(), 0, "a lookup does not hide a change by another program");
        release_tx.send(()).unwrap();
        let resp = bg.join().unwrap();
        assert_eq!(changes(), 2 << 32, "the paper and its PDF count as changes of Zinc");
        assert_eq!(resp.status, 200);
        let resp_json: Value = serde_json::from_slice(&resp.body).unwrap();
        let inner: Value = serde_json::from_str(
            resp_json["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(inner["added"], 1);
        let added_key = inner["results"][0]["key"].as_str().unwrap().to_owned();

        assert!(ui_selection.snapshot().rev > rev_before);
        let evs = events.lock().unwrap();
        assert!(
            evs.iter().any(|e| matches!(e, ConnectorEvent::ItemsSaved { keys, .. } if keys == &vec![added_key.clone()])),
            "expected ItemsSaved for {added_key}, got {evs:?}"
        );
        drop(evs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_find_reference_updates_does_not_hold_writer_lock_and_apply_works_over_http() {
        struct BlockingUpdater {
            started: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            inner: crate::mcp_ref_updates::ServiceReferenceUpdater,
        }
        impl ReferenceUpdater for BlockingUpdater {
            fn resolve_snapshot(
                &self,
                db: &dyn zn_base::traits::SqlBackend,
                raw_key: &str,
                expected_library: Option<i64>,
            ) -> Result<ReferenceUpdateSnapshot, String> {
                self.inner.resolve_snapshot(db, raw_key, expected_library)
            }
            fn lookup_snapshots(
                &self,
                snapshots: Vec<ReferenceUpdateSnapshot>,
                deadline_ms: u64,
            ) -> Vec<zn_mcp::mcp::tools::ReferenceUpdateItemOut> {
                let _ = self.started.send(());
                let _ = self.release.lock().unwrap().recv();
                self.inner.lookup_snapshots(snapshots, deadline_ms)
            }
            fn apply_proposal(
                &self,
                db: &dyn zn_base::traits::SqlBackend,
                proposal_id: &str,
                fields: &[String],
            ) -> CoreResult<zn_mcp::mcp::tools::ReferenceUpdateApplied> {
                self.inner.apply_proposal(db, proposal_id, fields)
            }
        }
        struct StubHttp;
        impl zn_base::traits::HttpBackend for StubHttp {
            fn send(&self, req: zn_base::traits::HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
                let body = if req.url.contains("api.crossref.org/works/10.1000/http-ru") {
                    Some(json!({
                        "message": {
                            "type": "journal-article",
                            "DOI": "10.1000/http-ru",
                            "title": ["HTTP Ref Paper"],
                            "volume": "42"
                        }
                    }))
                } else {
                    None
                };
                Ok(match body {
                    Some(v) => zn_base::traits::HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: v.to_string().into_bytes(),
                    },
                    None => zn_base::traits::HttpResponse {
                        status: 404,
                        headers: BTreeMap::new(),
                        body: Vec::new(),
                    },
                })
            }
        }

        let dir = std::env::temp_dir().join(format!("zn-mcp-ru-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.sqlite").to_string_lossy().into_owned();
        let writer = RusqliteBackend::open_library(&db_path).unwrap();
        let created = zn_db::db::items::create_item(
            &writer,
            json!({
                "itemType": "journalArticle",
                "title": "HTTP Ref Paper",
                "DOI": "10.1000/http-ru"
            })
            .as_object()
            .unwrap(),
            None,
            zn_db::db::items::CreateItemOptions::default(),
        )
        .unwrap();
        let key = created.data["key"].as_str().unwrap().to_owned();
        let selection_reader = open_reader(&db_path).map(Mutex::new);
        let ui_selection = Arc::new(UiSelectionState::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let updater = Arc::new(BlockingUpdater {
            started: started_tx,
            release: Mutex::new(release_rx),
            inner: crate::mcp_ref_updates::ServiceReferenceUpdater::with_http(
                Arc::new(StubHttp),
                false,
            ),
        });
        let shared = Arc::new(ServerShared {
            ui_selection: Arc::clone(&ui_selection),
            sessions: Arc::new(SessionManager::default()),
            events: Arc::clone(&events),
            db_path: Some(db_path.clone()),
            writer: Mutex::new(writer),
            selection_reader,
            reader_path: Some(db_path.clone()),
            mcp_add_busy: AtomicBool::new(false),
            ref_updates: Arc::new(crate::mcp_ref_updates::ServiceReferenceUpdater::with_http(
                Arc::new(StubHttp),
                false,
            )),
            mcp_ref_update_busy: AtomicBool::new(false),
        });

        let api = ApiRequest {
            method: "POST".to_owned(),
            path: "/mcp".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("host".to_owned(), "127.0.0.1:23120".to_owned())]),
            body: Some(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "tools/call",
                    "params": { "name": "find_reference_updates", "arguments": { "itemKeys": [key] } }
                }))
                .unwrap(),
            ),
        };
        let call = parse_mcp_tool_call(&api, "find_reference_updates").unwrap();
        let shared_bg = Arc::clone(&shared);
        let updater_bg = Arc::clone(&updater);
        let bg = std::thread::spawn(move || {
            serve_mcp_find_ref_updates_api(&shared_bg, &api, call, updater_bg.as_ref())
        });

        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Concurrent find_reference_updates must report busy immediately.
        let busy_api = ApiRequest {
            method: "POST".to_owned(),
            path: "/mcp".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("host".to_owned(), "127.0.0.1:23120".to_owned())]),
            body: Some(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "tools/call",
                    "params": { "name": "find_reference_updates", "arguments": { "itemKeys": [key] } }
                }))
                .unwrap(),
            ),
        };
        let busy_call = parse_mcp_tool_call(&busy_api, "find_reference_updates").unwrap();
        let busy_resp = serve_mcp_find_ref_updates_api(&shared, &busy_api, busy_call, updater.as_ref());
        let busy_json: Value = serde_json::from_slice(&busy_resp.body).unwrap();
        assert_eq!(busy_json["result"]["isError"], true);
        assert!(busy_json["result"]["content"][0]["text"].as_str().unwrap().contains("busy"));

        // Writer lock must NOT be held during network lookup.
        {
            let _guard = shared.writer.try_lock().expect("writer lock must NOT be held during lookup");
        }

        release_tx.send(()).unwrap();
        let resp = bg.join().unwrap();
        assert_eq!(resp.status, 200);
        let resp_json: Value = serde_json::from_slice(&resp.body).unwrap();
        let found: Value = serde_json::from_str(
            resp_json["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        let proposal_id = found["items"][0]["proposalId"].as_str().unwrap().to_owned();

        // Apply through route_request -> handle_mcp_with (exact HTTP /mcp write path).
        let apply_api = ApiRequest {
            method: "POST".to_owned(),
            path: "/mcp".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("host".to_owned(), "127.0.0.1:23120".to_owned())]),
            body: Some(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "tools/call",
                    "params": {
                        "name": "apply_reference_updates",
                        "arguments": { "proposalId": proposal_id, "fields": ["volume"] }
                    }
                }))
                .unwrap(),
            ),
        };
        let db = lock_ignoring_poison(&shared.writer);
        let apply_resp = route_request(
            &db,
            shared.db_path.as_deref(),
            &shared.ui_selection,
            &shared.sessions,
            &shared.events,
            &UreqHttpBackend::public_web(),
            updater.as_ref(),
            &apply_api,
            None,
        );
        drop(db);
        assert_eq!(apply_resp.status, 200);
        let apply_json: Value = serde_json::from_slice(&apply_resp.body).unwrap();
        assert!(apply_json["result"]["isError"].is_null(), "{apply_json}");
        let body: Value = serde_json::from_str(
            apply_json["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(body["updatedItem"]["volume"], "42");
        assert_eq!(body["appliedFields"], json!(["volume"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn minimal_valid_pdf_bytes(text: &str) -> Vec<u8> {
        let content = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &str| {
            offsets.push(out.len());
            out.extend_from_slice(body.as_bytes());
        };
        push_obj("1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        push_obj("2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        push_obj("3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n");
        push_obj(&format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        ));
        push_obj("5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n");
        let xref_pos = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n", offsets.len()).as_bytes(),
        );
        out
    }

    #[test]
    fn mcp_linked_relative_attachment_resolves_all_tools_and_tracks_setting_changes() {
        let dir = std::env::temp_dir().join(format!("zn-mcp-basedir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib_dir = dir.join("library");
        let base_a = dir.join("base-a");
        let base_b = dir.join("base-b");
        let out_dir = dir.join("exports");
        let fake_profiles = dir.join("zotero-profiles");
        for d in [&lib_dir, &base_a.join("sub"), &base_b.join("sub"), &out_dir, &fake_profiles] {
            std::fs::create_dir_all(d).unwrap();
        }
        let pdf_a = base_a.join("sub").join("paper.pdf");
        let pdf_b = base_b.join("sub").join("paper.pdf");
        std::fs::write(&pdf_a, minimal_valid_pdf_bytes("Hello from base A")).unwrap();
        std::fs::write(&pdf_b, minimal_valid_pdf_bytes("Hello from base B")).unwrap();

        let db_path = lib_dir.join("library.sqlite").to_string_lossy().into_owned();
        let cfg_path = lib_dir.join("zotero-next.config.json");
        std::fs::write(&cfg_path, json!({ "baseDir": base_a.to_string_lossy() }).to_string()).unwrap();

        let db = RusqliteBackend::open_library(&db_path).unwrap();
        let parent = zn_db::db::items::create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Linked Relative Paper" })
                .as_object()
                .unwrap(),
            None,
            zn_db::db::items::CreateItemOptions::default(),
        )
        .unwrap();
        let parent_key = parent.data["key"].as_str().unwrap().to_owned();
        let att_key = "LNKPDF01";
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES(?, 'attachment', ?, 'paper.pdf', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 1)",
            &[
                zn_base::traits::SqlValue::Text(att_key.to_owned()),
                zn_base::traits::SqlValue::Text(parent_key.clone()),
                zn_base::traits::SqlValue::Text(
                    json!({
                        "key": att_key,
                        "itemType": "attachment",
                        "parentItem": parent_key,
                        "title": "paper.pdf",
                        "linkMode": "linked_file",
                        "contentType": "application/pdf",
                        "path": "attachments:sub/paper.pdf"
                    })
                    .to_string(),
                ),
            ],
        )
        .unwrap();
        zn_db::db::attachments::insert_attachment_row(
            &db,
            att_key,
            "linked_file",
            Some("application/pdf"),
            Some("attachments:sub/paper.pdf"),
            None,
        )
        .unwrap();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
             VALUES(?, 'indexed text from linked paper', 'pdf', '2024-01-01T00:00:00Z')",
            &[zn_base::traits::SqlValue::Text(att_key.to_owned())],
        )
        .unwrap();

        let resolver_calls = AtomicUsize::new(0);
        let base_resolver = || {
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            crate::mcp_effective_base_dir(Some(&db_path), Some(&fake_profiles.to_string_lossy()))
        };
        let forbidden = || {
            crate::mcp_forbidden_output_dirs(Some(&db_path), Some(&fake_profiles.to_string_lossy()))
        };
        let opts = McpOptions {
            base_dir_resolver: Some(&base_resolver),
            forbidden_output_dirs: Some(&forbidden),
            allow_relative_output_paths: false,
            ..Default::default()
        };

        // Non-attachment calls must NOT invoke base_dir_resolver.
        let r_libs = zn_mcp::mcp::tools::call_builtin_tool(&db, "list_libraries", &json!({}), &opts);
        assert!(r_libs.is_error.is_none());
        let r_list = zn_mcp::mcp::tools::call_builtin_tool(&db, "list_items", &json!({}), &opts);
        assert!(r_list.is_error.is_none());
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 0);

        let call_http = |id: u64, name: &str, args: Value| -> Value {
            let api = ApiRequest {
                method: "POST".to_owned(),
                path: "/mcp".to_owned(),
                query: BTreeMap::new(),
                headers: BTreeMap::from([("host".to_owned(), "127.0.0.1:23120".to_owned())]),
                body: Some(
                    serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "tools/call",
                        "params": { "name": name, "arguments": args }
                    }))
                    .unwrap(),
                ),
            };
            let res = handle_mcp_with(&db, &api, &opts).expect("handled /mcp");
            let v: Value = serde_json::from_slice(&res.body).unwrap();
            v["result"].clone()
        };

        // All 7 tools over HTTP on base_a.
        let norm_a = pdf_a.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let gi = call_http(1, "get_item", json!({ "key": parent_key }));
        assert!(gi["isError"].is_null(), "{gi}");
        let gi_body: Value = serde_json::from_str(gi["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(gi_body["children"][0]["hasFile"], true);
        assert_eq!(
            gi_body["children"][0]["path"].as_str().unwrap().replace('\\', "/").to_ascii_lowercase(),
            norm_a
        );

        let gf = call_http(2, "get_file_path", json!({ "key": parent_key }));
        assert!(gf["isError"].is_null(), "{gf}");
        let gf_body: Value = serde_json::from_str(gf["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            gf_body["path"].as_str().unwrap().replace('\\', "/").to_ascii_lowercase(),
            norm_a
        );

        let ft = call_http(3, "get_fulltext", json!({ "key": parent_key }));
        assert!(ft["isError"].is_null(), "{ft}");
        assert!(ft["content"][0]["text"].as_str().unwrap().contains("indexed text from linked paper"));

        let pi = call_http(4, "pdf_inspect", json!({ "op": "info", "key": parent_key }));
        assert!(pi["isError"].is_null(), "{pi}");
        let pi_body: Value = serde_json::from_str(pi["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(pi_body["pageCount"], 1);

        let pr = call_http(5, "pdf_render_page", json!({ "key": parent_key, "page": 1 }));
        assert!(pr["isError"].is_null(), "{pr}");
        assert!(pr["content"].as_array().unwrap().iter().any(|c| c["type"] == "image"));

        let pa = call_http(
            6,
            "pdf_annotate",
            json!({
                "op": "create",
                "key": parent_key,
                "type": "highlight",
                "page": 1,
                "rects": [[72, 710, 180, 725]],
                "text": "Hello"
            }),
        );
        assert!(pa["isError"].is_null(), "{pa}");

        let extracted = out_dir.join("http_out.pdf");
        let pe = call_http(
            7,
            "pdf_edit",
            json!({
                "op": "extract_pages",
                "key": parent_key,
                "pages": "1",
                "output_path": extracted.to_string_lossy()
            }),
        );
        assert!(pe["isError"].is_null(), "{pe}");
        assert!(extracted.is_file());

        // Change config to base_b without restarting -> resolves immediately to base_b!
        std::fs::write(&cfg_path, json!({ "baseDir": base_b.to_string_lossy() }).to_string()).unwrap();
        let norm_b = pdf_b.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let gf_b = call_http(8, "get_file_path", json!({ "key": parent_key }));
        let gf_b_body: Value = serde_json::from_str(gf_b["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            gf_b_body["path"].as_str().unwrap().replace('\\', "/").to_ascii_lowercase(),
            norm_b
        );

        // Verify same over stdio (--mcp-stdio path) on base_b.
        let stdio_req = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "pdf_inspect", "arguments": { "op": "info", "key": parent_key } }
        })
        .to_string()
            + "\n";
        let mut stdio_out = Vec::new();
        zn_mcp::mcp::stdio::serve_reader_writer(
            &db,
            &opts,
            std::io::Cursor::new(stdio_req.as_bytes()),
            &mut stdio_out,
        )
        .unwrap();
        let stdio_json: Value = serde_json::from_slice(&stdio_out).unwrap();
        assert!(stdio_json["result"]["isError"].is_null(), "{stdio_json}");
        let stdio_body: Value =
            serde_json::from_str(stdio_json["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(stdio_body["pageCount"], 1);

        // Change config to null (mode: none) -> reports no local file path immediately.
        std::fs::write(&cfg_path, json!({ "baseDir": Value::Null }).to_string()).unwrap();
        let gf_none = call_http(10, "get_file_path", json!({ "key": parent_key }));
        assert!(
            gf_none["content"][0]["text"].as_str().unwrap().contains("no local file path"),
            "{gf_none}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
} // mod native_impl
