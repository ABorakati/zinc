//! Background metadata lookup for identifiers entered in the dialog or pasted in the item list.

use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value, json};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::HttpBackend;
use zn_connector::additems::identifiers::{ParsedId, parse_identifiers};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::additems::html_meta::{ExtractedPageMetadata, extract_html_metadata};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::additems::sources::{
    UrlMetadataResult, extract_and_enrich_html, fetch_url_metadata,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::references::sources::{NetOptions, http_get_bytes};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_search::search::fts::index_item;
#[cfg(not(target_arch = "wasm32"))]
use zn_http_fetch::UreqHttpBackend;
use zn_wasm_runtime::is_safe_public_url;

fn is_allowed_web_url(url: &str) -> bool {
    is_safe_public_url(url) || zn_http_fetch::http_client::is_configured_address(url)
}
#[cfg(not(target_arch = "wasm32"))]
use zn_wasm_runtime::{
    CatalogWebExtractorAdapter, NATIVE_RICH_EXTRACTOR_PRIORITY, NATIVE_WEBPAGE_FALLBACK_PRIORITY,
    PluginHostRuntime, TranslatorCatalog, WebDetectResult, WebExtractInput, WebExtractedItem,
    WebExtractorCallError, WebExtractorHandler, WebExtractorRegistry, ZOTERO_CATALOG_EXTRACTOR_ID,
    ZOTERO_TRANSLATOR_PRIORITY_OFFSET, register_plugin_host_extractors, resolve_identifier_online,
    translator_js::translate_public_page,
};

use super::{AppState, add_items_full::AddItemsRun};
use crate::types::{LibraryView, ToastKind};

/// Browser WASM callback registered by `zn-gpui-web` to delegate "Add by Identifier" through
/// the extension bridge / Desktop HTTP when sync Rust HTTP is unavailable in WASM.
#[cfg(target_arch = "wasm32")]
pub type WebAddByIdentifierHook = fn(&str, Option<&str>) -> bool;

#[cfg(target_arch = "wasm32")]
static WEB_ADD_BY_IDENTIFIER_HOOK: std::sync::Mutex<Option<WebAddByIdentifierHook>> =
    std::sync::Mutex::new(None);

/// Register the browser WASM Add-by-Identifier delegate (called once by `zn-gpui-web`).
#[cfg(target_arch = "wasm32")]
pub fn register_web_add_by_identifier_hook(hook: WebAddByIdentifierHook) {
    *WEB_ADD_BY_IDENTIFIER_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
}

enum Identifier {
    Bibliographic(ParsedId),
    WebPage(String),
}

impl Identifier {
    fn value(&self) -> &str {
        match self {
            Self::Bibliographic(parsed) => &parsed.id,
            Self::WebPage(url) => url,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Bibliographic(parsed) => parsed.raw,
            Self::WebPage(url) => url,
        }
    }
}

fn parse_input(text: &str) -> (Vec<Identifier>, Vec<String>) {
    let parsed = parse_identifiers(text);
    let mut identifiers: Vec<_> = parsed
        .ids
        .into_iter()
        .map(Identifier::Bibliographic)
        .collect();
    let mut unknown = parsed.unknown;
    let mut urls = HashSet::new();
    unknown.retain(|token| {
        let url = token
            .trim_start_matches(['<', '"', '\''])
            .trim_end_matches(['>', '"', '\'']);
        if !is_allowed_web_url(url) {
            return true;
        }
        if urls.insert(url.to_owned()) {
            identifiers.push(Identifier::WebPage(url.to_owned()));
        }
        false
    });
    (identifiers, unknown)
}

type ItemData = Map<String, Value>;

#[derive(Debug)]
enum Lookup {
    Found(Vec<ItemData>),
    NotFound,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    UnsupportedUrl,
}

/// Registry ID for Zinc's built-in pure-Rust HTML metadata extractor inside [`WebExtractorRegistry`].
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_HTML_META_EXTRACTOR_ID: &str = "zinc:native-html-meta";

#[cfg(not(target_arch = "wasm32"))]
const HTML_ACCEPT_HEADER: &str =
    "text/html, application/xhtml+xml, application/xml;q=0.9, */*;q=0.8";

#[cfg(not(target_arch = "wasm32"))]
fn default_url_net_options() -> NetOptions {
    NetOptions {
        timeout_ms: 15_000,
        retries: 2,
        backoff_ms: 400,
    }
}

/// Returns `true` when a saved item fell back to sparse generic `webpage` metadata
/// (`itemType == "webpage"` with no creators, no publication date, and no DOI/ISBN/ISSN).
///
/// Rich articles (e.g. Lancet `journalArticle`, BBC `newspaperArticle`, Wikipedia
/// `encyclopediaArticle`, or authored/dated webpages) return `false`.
pub(crate) fn is_sparse_webpage_item(item: &ItemData) -> bool {
    let item_type = item
        .get("itemType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("webpage");
    if item_type != "webpage" {
        return false;
    }
    let has_creators = item
        .get("creators")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|c| {
                c.as_object().is_some_and(|obj| {
                    ["lastName", "firstName", "name"].iter().any(|k| {
                        obj.get(*k)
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
        item.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    !(has_field("DOI") || has_field("ISBN") || has_field("ISSN") || has_field("date"))
}

/// Primary title string for an item, honoring Zotero's `baseField = "title"` mappings
/// (`caseName` for `case`, `nameOfAct` for `statute`, `subject` for `email`).
fn item_title_str(item: &ItemData) -> Option<&str> {
    ["title", "caseName", "nameOfAct", "subject"]
        .into_iter()
        .find_map(|field| {
            item.get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

#[cfg(not(target_arch = "wasm32"))]
fn has_non_empty_title(item: &ItemData) -> bool {
    item_title_str(item).is_some()
}

/// True when pure HTML extraction already found structured/scholarly metadata (non-`webpage`
/// item type or Highwire/PRISM/COinS/Dublin Core tags) without requiring a network lookup.
#[cfg(not(target_arch = "wasm32"))]
fn has_rich_html_metadata(extracted: &ExtractedPageMetadata) -> bool {
    let item_type = extracted
        .item
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("webpage");
    if item_type != "webpage" {
        return true;
    }
    extracted.sources.iter().any(|source| {
        matches!(
            source.as_str(),
            "highwire" | "prism" | "coins" | "dublin-core"
        )
    })
}

/// True when native Rust extraction found authoritative or structured bibliographic metadata
/// (identifier API enrichment, a non-`webpage` item type, or scholarly meta standards) rather
/// than only a generic HTML `<title>` / OpenGraph webpage fallback.
#[cfg(not(target_arch = "wasm32"))]
fn has_rich_native_metadata(resolved: &UrlMetadataResult) -> bool {
    if resolved.enriched_via.is_some() {
        return true;
    }
    let item_type = resolved
        .item
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("webpage");
    if item_type != "webpage" {
        return true;
    }
    has_rich_html_metadata(&resolved.extracted)
}

/// Normalize a native `html_meta` item for `add_items_full` / `create_item`:
/// - Require a non-empty `title`.
/// - Remove the internal `pdf_url` field and promote any safe public PDF URL into a standard
///   `attachments` entry so `add_items_full` downloads and attaches the PDF automatically.
#[cfg(not(target_arch = "wasm32"))]
fn normalize_native_item(resolved: UrlMetadataResult) -> Option<ItemData> {
    let mut item = resolved.item;
    let pdf_url = item
        .remove("pdf_url")
        .and_then(|v| v.as_str().map(str::to_owned))
        .or(resolved.extracted.pdf_url);
    if !has_non_empty_title(&item) {
        return None;
    }
    if let Some(pdf_url) = pdf_url
        && is_allowed_web_url(&pdf_url)
        && !item.contains_key("attachments")
    {
        item.insert(
            "attachments".to_owned(),
            json!([{
                "title": "Full Text PDF",
                "url": pdf_url,
                "mimeType": "application/pdf",
            }]),
        );
    }
    Some(item)
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_translator_items(items: Vec<Value>) -> Vec<ItemData> {
    items
        .into_iter()
        .filter_map(|value| match value {
            // The translator's attachments stay on the item: `add_items_full` saves them with it.
            Value::Object(item) => Some(item),
            _ => None,
        })
        .collect()
}

/// Converts [`WebExtractedItem`] records returned from [`WebExtractorRegistry`] into Zinc
/// [`ItemData`] maps, promoting safe public `pdf_urls` into standard `attachments` entries when
/// the item does not already define `attachments`.
#[cfg(not(target_arch = "wasm32"))]
fn extracted_items_to_item_data(items: Vec<WebExtractedItem>) -> Vec<ItemData> {
    let mut out = Vec::with_capacity(items.len());
    for extracted in items {
        let Ok(Value::Object(mut item)) = extracted.parsed_item() else {
            continue;
        };
        let extra_pdf = item
            .remove("pdf_url")
            .and_then(|v| v.as_str().map(str::to_owned));
        if !item.contains_key("attachments") {
            let mut pdfs: Vec<String> = Vec::new();
            for candidate in extracted.pdf_urls.into_iter().chain(extra_pdf) {
                if is_allowed_web_url(&candidate) && !pdfs.contains(&candidate) {
                    pdfs.push(candidate);
                }
            }
            if !pdfs.is_empty() {
                let attachments: Vec<Value> = pdfs
                    .into_iter()
                    .map(|url| {
                        json!({
                            "title": "Full Text PDF",
                            "url": url,
                            "mimeType": "application/pdf",
                        })
                    })
                    .collect();
                item.insert("attachments".to_owned(), Value::Array(attachments));
            }
        }
        out.push(item);
    }
    out
}

/// Adapts Zinc's built-in pure-Rust HTML metadata extractor + Crossref/PubMed/arXiv/ISBN
/// enrichment to [`WebExtractorHandler`] so it participates in the same priority-sorted
/// [`WebExtractorRegistry`] pipeline as installed `.znplugin` WASM extractors and optional
/// user-installed Zotero translators.
///
/// Priority reported by `detect`:
/// - [`NATIVE_RICH_EXTRACTOR_PRIORITY`] (`500`) when structured/scholarly metadata or identifier
///   enrichment is present (runs after site-specific WASM plugins `< 500`, before optional Zotero
///   translators `1000..=1499`).
/// - [`NATIVE_WEBPAGE_FALLBACK_PRIORITY`] (`1500`) when only a titled generic `webpage` is found
///   (runs as final fallback after both WASM plugins and optional Zotero site translators).
#[cfg(not(target_arch = "wasm32"))]
struct NativeHtmlMetaExtractor {
    http: Arc<dyn HttpBackend + Send + Sync>,
    net_opts: NetOptions,
    cached_enriched: Option<(String, UrlMetadataResult)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeHtmlMetaExtractor {
    fn new(http: Arc<dyn HttpBackend + Send + Sync>, net_opts: NetOptions) -> Self {
        Self {
            http,
            net_opts,
            cached_enriched: None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl WebExtractorHandler for NativeHtmlMetaExtractor {
    fn detect(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
        let extracted = extract_html_metadata(&input.html, &input.url);
        let html_is_rich = has_rich_html_metadata(&extracted);
        let has_identifiers = !extracted.identifiers.to_parsed_ids().is_empty();

        // Fast zero-network path when HTML already provides structured scholarly metadata + title.
        if html_is_rich && has_non_empty_title(&extracted.item) {
            let item_type = extracted
                .item
                .get("itemType")
                .and_then(Value::as_str)
                .unwrap_or("webpage")
                .to_owned();
            return Ok(Some(WebDetectResult {
                item_type,
                label: Some("Zinc Built-in HTML Metadata".to_owned()),
                priority: NATIVE_RICH_EXTRACTOR_PRIORITY,
                multi_item: false,
            }));
        }

        // If identifiers exist on a sparse/untitled page, resolve once and cache so we know
        // accurately whether enrichment produced rich metadata before deciding priority.
        if has_identifiers
            && let Ok(resolved) =
                extract_and_enrich_html(&*self.http, &input.html, &input.url, None, &self.net_opts, true)
        {
            let rich = has_rich_native_metadata(&resolved);
            let titled = has_non_empty_title(&resolved.item);
            let item_type = resolved
                .item
                .get("itemType")
                .and_then(Value::as_str)
                .unwrap_or("webpage")
                .to_owned();
            self.cached_enriched = Some((input.url.clone(), resolved));
            if titled {
                return Ok(Some(WebDetectResult {
                    item_type,
                    label: Some("Zinc Built-in HTML Metadata".to_owned()),
                    priority: if rich {
                        NATIVE_RICH_EXTRACTOR_PRIORITY
                    } else {
                        NATIVE_WEBPAGE_FALLBACK_PRIORITY
                    },
                    multi_item: false,
                }));
            }
            return Ok(None);
        }

        if has_non_empty_title(&extracted.item) {
            return Ok(Some(WebDetectResult {
                item_type: "webpage".to_owned(),
                label: Some("Zinc Built-in Webpage".to_owned()),
                priority: NATIVE_WEBPAGE_FALLBACK_PRIORITY,
                multi_item: false,
            }));
        }

        Ok(None)
    }

    fn extract(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
        let resolved = match self.cached_enriched.take() {
            Some((url, cached)) if url == input.url => cached,
            _ => extract_and_enrich_html(
                &*self.http,
                &input.html,
                &input.url,
                None,
                &self.net_opts,
                true,
            )
            .map_err(|err| WebExtractorCallError::Trap(err.to_string()))?,
        };
        let Some(item) = normalize_native_item(resolved) else {
            return Ok(Vec::new());
        };
        let item_json = serde_json::to_string(&Value::Object(item))
            .map_err(|err| WebExtractorCallError::InvalidResponse(err.to_string()))?;
        Ok(vec![WebExtractedItem {
            item_json,
            pdf_urls: Vec::new(),
            snapshot_title: None,
        }])
    }
}

/// Resolve a public web URL into one or more Zinc items through one unified priority-sorted
/// [`WebExtractorRegistry`] pipeline:
///
/// 1. **Installed `.znplugin` WASM `web-extractor` plugins** (default priority `< 500`, e.g. `50`
///    or `100`): run first for sites where the user installed a dedicated plugin; traps, timeouts,
///    and empty results are isolated per plugin.
/// 2. **Built-in native Rust HTML metadata extraction + identifier enrichment**
///    ([`NATIVE_RICH_EXTRACTOR_PRIORITY`] = `500`): Highwire/Google Scholar/BEPress, PRISM,
///    Schema.org JSON-LD & microdata, COinS, Dublin Core, and Crossref/PubMed/Europe PMC/arXiv/ISBN
///    enrichment. When zero WASM extractors and zero optional Zotero site translators match the
///    URL, this runs directly with zero WASM/JS overhead.
/// 3. **Optional user-installed Zotero site translators** ([`ZOTERO_TRANSLATOR_PRIORITY_OFFSET`] =
///    `1000..=1499` via [`CatalogWebExtractorAdapter`]): run only when the user installed Zotero
///    translators and neither a WASM plugin nor rich native metadata handled the page.
/// 4. **Built-in native generic `webpage` fallback** ([`NATIVE_WEBPAGE_FALLBACK_PRIORITY`] = `1500`):
///    returns any valid titled webpage if higher-priority extractors returned nothing or failed.
#[cfg(not(target_arch = "wasm32"))]
fn resolve_web_url_with(
    plugin_host: Option<&Arc<Mutex<PluginHostRuntime>>>,
    catalog: &TranslatorCatalog,
    http: Arc<dyn HttpBackend + Send + Sync>,
    url: &str,
    net_opts: &NetOptions,
    allow_translator_network: bool,
    prefer_site_translators: bool,
) -> Lookup {
    let mut registry = WebExtractorRegistry::new();
    let matched_plugins = plugin_host.map_or(0, |host| {
        register_plugin_host_extractors(&mut registry, Arc::clone(host), url)
    });
    resolve_web_url_with_registry(
        registry,
        matched_plugins,
        catalog,
        http,
        url,
        net_opts,
        allow_translator_network,
        prefer_site_translators,
        None,
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn resolve_web_url_with_registry(
    registry: WebExtractorRegistry,
    matched_plugins: usize,
    catalog: &TranslatorCatalog,
    http: Arc<dyn HttpBackend + Send + Sync>,
    url: &str,
    net_opts: &NetOptions,
    allow_translator_network: bool,
    prefer_site_translators: bool,
    choices_sink: Option<zn_wasm_runtime::web_extractor::TranslatorChoicesSink>,
) -> Lookup {
    resolve_web_url_with_error(
        registry,
        matched_plugins,
        catalog,
        http,
        url,
        net_opts,
        allow_translator_network,
        prefer_site_translators,
        choices_sink,
    )
    .0
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn resolve_web_url_with_error(
    mut registry: WebExtractorRegistry,
    matched_plugins: usize,
    catalog: &TranslatorCatalog,
    http: Arc<dyn HttpBackend + Send + Sync>,
    url: &str,
    net_opts: &NetOptions,
    allow_translator_network: bool,
    prefer_site_translators: bool,
    choices_sink: Option<zn_wasm_runtime::web_extractor::TranslatorChoicesSink>,
) -> (Lookup, Option<String>) {
    let zotero_priority_offset = if prefer_site_translators {
        0
    } else {
        ZOTERO_TRANSLATOR_PRIORITY_OFFSET
    };
    let mut catalog_adapter = CatalogWebExtractorAdapter::new(catalog.clone(), allow_translator_network)
        .with_priority_offset(zotero_priority_offset);
    if let Some(sink) = choices_sink.clone() {
        catalog_adapter = catalog_adapter.with_choices_sink(sink);
    }
    let has_site_translators = catalog_adapter.has_matching_translators(url);

    // Default fast path: no installed WASM web-extractor plugin and no optional user-installed
    // Zotero site translator matches this URL.
    if matched_plugins == 0 && !has_site_translators {
        return match fetch_url_metadata(&*http, url, None, net_opts, true) {
            Ok(resolved) => match normalize_native_item(resolved) {
                Some(item) => (Lookup::Found(vec![item]), None),
                None => (Lookup::UnsupportedUrl, None),
            },
            Err(e) => (Lookup::NotFound, Some(e.to_string())),
        };
    }

    // Unified priority pipeline: fetch the HTML once and dispatch across WASM plugins,
    // built-in native Rust `html_meta`, and optional user-installed Zotero site translators.
    match http_get_bytes(&*http, url, HTML_ACCEPT_HEADER, net_opts) {
        Ok(Some(bytes)) => {
            let raw_html = String::from_utf8_lossy(&bytes);
            let html = raw_html.strip_prefix('\u{FEFF}').unwrap_or(&raw_html);
            registry.register(
                NATIVE_HTML_META_EXTRACTOR_ID,
                "Zinc Built-in HTML Metadata",
                Vec::new(),
                NATIVE_RICH_EXTRACTOR_PRIORITY,
                true,
                Box::new(NativeHtmlMetaExtractor::new(http, net_opts.clone())),
            );
            if has_site_translators {
                registry.register(
                    ZOTERO_CATALOG_EXTRACTOR_ID,
                    "Zotero Site Translators",
                    Vec::new(),
                    zotero_priority_offset,
                    true,
                    Box::new(catalog_adapter),
                );
            }

            let input = WebExtractInput::new(url, html).with_content_type("text/html");
            let report = registry.extract_best(&input);
            if let Some(outcome) = report.outcome {
                let items = extracted_items_to_item_data(outcome.items);
                if !items.is_empty() {
                    return (Lookup::Found(items), None);
                }
            }
            (Lookup::UnsupportedUrl, None)
        }
        other => {
            // Native fetch failed (e.g. 403/503/cookies/custom site API): let an optional
            // user-installed site translator try via its own guarded HTTP session.
            let native_err = match other {
                Err(e) => Some(e.to_string()),
                Ok(None) => Some("page not found (HTTP 404)".to_owned()),
                Ok(Some(_)) => None,
            };
            if has_site_translators && allow_translator_network {
                match translate_public_page(catalog, url) {
                    Ok(result) => {
                        let items = extract_translator_items(result.items);
                        if !items.is_empty() {
                            (Lookup::Found(items), None)
                        } else if !result.choices.is_empty() {
                            if let Some(sink) = choices_sink {
                                let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                                for c in result.choices {
                                    guard.push((c.title, c.key));
                                }
                            }
                            (Lookup::UnsupportedUrl, None)
                        } else {
                            (Lookup::UnsupportedUrl, native_err)
                        }
                    }
                    Err(e) => (Lookup::NotFound, Some(native_err.unwrap_or_else(|| e.to_string()))),
                }
            } else {
                (Lookup::NotFound, native_err)
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_online(
    plugin_host: Option<&Arc<Mutex<PluginHostRuntime>>>,
    catalog: &TranslatorCatalog,
    http: Arc<dyn HttpBackend + Send + Sync>,
    identifier: &Identifier,
    net_opts: &NetOptions,
    allow_translator_network: bool,
    prefer_site_translators: bool,
) -> Lookup {
    match identifier {
        Identifier::Bibliographic(parsed) => match resolve_identifier_online(&parsed.raw) {
            Ok(Value::Object(item)) => Lookup::Found(vec![item]),
            _ => Lookup::NotFound,
        },
        Identifier::WebPage(url) => resolve_web_url_with(
            plugin_host,
            catalog,
            http,
            url,
            net_opts,
            allow_translator_network,
            prefer_site_translators,
        ),
    }
}

/// MCP `add_items` page resolver reusing the app's exact web-connector pipeline
/// (installed plugins, site translators, built-in HTML metadata, and identifier enrichment)
/// while always refusing local and private addresses (including after redirects).
#[cfg(not(target_arch = "wasm32"))]
pub struct AppPageResolver {
    plugin_host: Option<Arc<Mutex<PluginHostRuntime>>>,
    catalog: TranslatorCatalog,
    prefer_site_translators: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl AppPageResolver {
    pub fn new(
        plugin_host: Option<Arc<Mutex<PluginHostRuntime>>>,
        catalog: TranslatorCatalog,
        prefer_site_translators: bool,
    ) -> Self {
        Self {
            plugin_host,
            catalog,
            prefer_site_translators,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn promote_first_pdf_url(item: &mut ItemData) {
    if item.contains_key("pdf_url") {
        return;
    }
    let pdf = item
        .get("attachments")
        .and_then(Value::as_array)
        .and_then(|atts| {
            atts.iter().find_map(|att| {
                let is_pdf = att
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.eq_ignore_ascii_case("application/pdf"));
                if !is_pdf {
                    return None;
                }
                att.get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
        });
    if let Some(url) = pdf {
        item.insert("pdf_url".to_owned(), Value::String(url));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn items_to_choices(items: Vec<ItemData>) -> Vec<zn_services::mcp_add::AddChoice> {
    items
        .into_iter()
        .map(|item| {
            let title = item_title_str(&item).unwrap_or("Untitled").to_owned();
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    item.get("DOI")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|d| format!("https://doi.org/{d}"))
                })
                .unwrap_or_default();
            zn_services::mcp_add::AddChoice { title, url }
        })
        .collect()
}

/// Extract a DOI only from unambiguous publisher URL patterns (e.g. Nature articles, `/doi/`
/// paths, or PLOS `?id=10.xxxx/...` query parameters) when the publisher page itself fails to load.
#[cfg(not(target_arch = "wasm32"))]
fn doi_from_publisher_url(url: &str) -> Option<String> {
    let parsed = zn_base::util::netguard::ParsedUrl::parse(url).ok()?;
    let host = parsed.hostname.to_ascii_lowercase();
    let path = parsed.path.trim_end_matches('/');
    if (host == "nature.com" || host.ends_with(".nature.com"))
        && let Some(suffix) = path.strip_prefix("/articles/")
    {
        let suffix = suffix.split('/').next().unwrap_or("");
        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
            return zn_connector::references::ids::normalize_doi(&format!("10.1038/{suffix}"));
        }
    }
    if (host == "bmj.com" || host == "www.bmj.com")
        && let Some(suffix) = path.strip_prefix("/content/").and_then(|p| p.split('/').nth(1))
        && suffix.starts_with("bmj.")
    {
        return zn_connector::references::ids::normalize_doi(&format!("10.1136/{suffix}"));
    }
    if let Some((_, after)) = path.split_once("/doi/") {
        let mut rest = after;
        for prefix in ["abs/", "full/", "pdf/", "epdf/", "citation/", "metadata/", "epub/"] {
            if let Some(stripped) = rest.strip_prefix(prefix) {
                rest = stripped;
                break;
            }
        }
        if rest.starts_with("10.")
            && let Some(doi) = zn_connector::references::ids::normalize_doi(rest)
        {
            return Some(doi);
        }
    }
    if let Some(query) = parsed.query.as_deref() {
        for pair in query.trim_start_matches('?').split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("id")
                && let Some(doi) = zn_connector::references::ids::normalize_doi(v)
            {
                return Some(doi);
            }
        }
    }
    None
}

/// The article number (PII) in a ScienceDirect address, which refuses programs other than browsers.
#[cfg(not(target_arch = "wasm32"))]
fn sciencedirect_pii(url: &str) -> Option<String> {
    let parsed = zn_base::util::netguard::ParsedUrl::parse(url).ok()?;
    let host = parsed.hostname.to_ascii_lowercase();
    if host != "sciencedirect.com" && !host.ends_with(".sciencedirect.com") {
        return None;
    }
    let pii = parsed.path.split_once("/pii/")?.1.split('/').next()?;
    (pii.len() >= 16 && pii.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| pii.to_owned())
}

/// The DOI that Crossref has for a ScienceDirect article number, when it has exactly one.
#[cfg(not(target_arch = "wasm32"))]
fn doi_from_pii(http: &dyn HttpBackend, pii: &str, net_opts: &NetOptions) -> Option<String> {
    let url = format!(
        "https://api.crossref.org/works?filter=alternative-id:{pii}&rows=2&select=DOI"
    );
    let bytes = http_get_bytes(http, &url, "application/json", net_opts).ok()??;
    let found: Value = serde_json::from_slice(&bytes).ok()?;
    match found.pointer("/message/items")?.as_array()?.as_slice() {
        [only] => only.get("DOI")?.as_str().map(str::to_owned),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl zn_services::mcp_add::PageResolver for AppPageResolver {
    fn resolve_page(&self, url: &str, timeout_ms: u64) -> zn_services::mcp_add::PageLookupOutcome {
        use zn_services::mcp_add::{AddChoice, PageLookupOutcome};
        if timeout_ms == 0 {
            return PageLookupOutcome::Error("not tried, call again with these".to_owned());
        }
        let Ok(parsed) = zn_base::util::netguard::ParsedUrl::parse(url) else {
            return PageLookupOutcome::Error("invalid url".to_owned());
        };
        if !matches!(parsed.scheme.as_str(), "http" | "https") || parsed.hostname.is_empty() {
            return PageLookupOutcome::Error("url must use http or https".to_owned());
        }
        // Strict public-web check for untrusted assistant URLs (never allows configured local hosts).
        if zn_base::util::netguard::is_private_host(&parsed.hostname) {
            return PageLookupOutcome::Error(format!(
                "refused local or private address: {}",
                parsed.hostname
            ));
        }

        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(UreqHttpBackend::public_web());
        let choices_sink = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let mut registry = WebExtractorRegistry::new();
        let matched_plugins = self.plugin_host.as_ref().map_or(0, |host| {
            register_plugin_host_extractors(&mut registry, Arc::clone(host), url)
        });
        let net_opts = NetOptions {
            timeout_ms: timeout_ms.min(15_000),
            retries: if timeout_ms >= 3_000 { 1 } else { 0 },
            backoff_ms: 400,
        };
        let (lookup, page_err) = resolve_web_url_with_error(
            registry,
            matched_plugins,
            &self.catalog,
            Arc::clone(&http),
            url,
            &net_opts,
            true,
            self.prefer_site_translators,
            Some(Arc::clone(&choices_sink)),
        );
        let choices = choices_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .map(|(title, key)| AddChoice { title, url: key })
            .collect::<Vec<_>>();
        if !choices.is_empty() {
            return PageLookupOutcome::Choose(choices);
        }

        let try_doi_fallback = || -> Option<ItemData> {
            let doi = doi_from_publisher_url(url).or_else(|| {
                doi_from_pii(&*http, &sciencedirect_pii(url)?, &net_opts)
            })?;
            let pid = ParsedId {
                kind: zn_connector::additems::identifiers::IdKind::Doi,
                id: doi.clone(),
                raw: doi,
            };
            zn_connector::additems::sources::fetch_by_identifier(&*http, &pid, None, &net_opts)
                .ok()
                .flatten()
        };

        match lookup {
            Lookup::Found(mut items) if items.len() == 1 => {
                let mut item = items.remove(0);
                if is_sparse_webpage_item(&item) {
                    if let Some(mut fallback) = try_doi_fallback() {
                        promote_first_pdf_url(&mut fallback);
                        return PageLookupOutcome::Found(fallback);
                    }
                    return PageLookupOutcome::NotFoundNote(
                        "no paper found on this page".to_owned(),
                    );
                }
                promote_first_pdf_url(&mut item);
                PageLookupOutcome::Found(item)
            }
            Lookup::Found(items) if items.len() > 1 => {
                PageLookupOutcome::Choose(items_to_choices(items))
            }
            Lookup::Found(_) | Lookup::NotFound | Lookup::UnsupportedUrl => {
                if let Some(mut fallback) = try_doi_fallback() {
                    promote_first_pdf_url(&mut fallback);
                    return PageLookupOutcome::Found(fallback);
                }
                if let Some(err) = page_err {
                    PageLookupOutcome::Error(format!(
                        "the site refused or failed the request ({err})"
                    ))
                } else {
                    PageLookupOutcome::NotFoundNote("no paper found on this page".to_owned())
                }
            }
        }
    }
}

impl AppState {
    /// Whether the input contains a recognized bibliographic identifier or public web address.
    pub fn has_addable_identifiers(text: &str) -> bool {
        !parse_input(text).0.is_empty()
    }

    #[doc(hidden)]
    pub fn parse_add_identifiers(text: &str) -> Vec<String> {
        parse_input(text)
            .0
            .into_iter()
            .map(|identifier| match identifier {
                Identifier::Bibliographic(parsed) => parsed.id,
                Identifier::WebPage(url) => url,
            })
            .collect()
    }

    /// Returns (completed, total) while a batch is active.
    pub fn add_identifier_progress(&self) -> Option<(usize, usize)> {
        self.add_identifier_progress
    }

    pub fn add_by_identifier_live(&mut self, identifier: &str, cx: &mut Context<Self>) {
        let (identifiers, mut unknown) = parse_input(identifier);
        if identifiers.is_empty() {
            let identifier = identifier.trim();
            if identifier.is_empty() {
                return;
            }
            if unknown.is_empty() {
                unknown.push(identifier.to_owned());
            }
        }
        self.add_identifiers_live(identifiers, unknown, cx);
    }

    /// Ignore prose in the clipboard. The list consumes paste only when a lookup can start.
    pub fn paste_identifiers(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let (identifiers, _) = parse_input(text);
        if identifiers.is_empty() {
            return false;
        }
        self.add_identifiers_live(identifiers, Vec::new(), cx);
        true
    }

    fn add_identifiers_live(
        &mut self,
        identifiers: Vec<Identifier>,
        unknown: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let plugin_host = self.plugin_host.clone();
            let catalog = self.translators.clone();
            let prefer_site_translators = self.prefer_site_translators;
            let using_hook = self.metadata_http_hook.is_some();
            let http: Arc<dyn HttpBackend + Send + Sync> = self
                .metadata_http_hook
                .clone()
                  .unwrap_or_else(|| Arc::new(UreqHttpBackend::public_web()));
            let net_opts = if using_hook {
                NetOptions {
                    timeout_ms: 5_000,
                    retries: 0,
                    backoff_ms: 0,
                }
            } else {
                default_url_net_options()
            };
            self.start_identifier_lookup(
                identifiers,
                unknown,
                move |id| {
                    resolve_online(
                        Some(&plugin_host),
                        &catalog,
                        Arc::clone(&http),
                        id,
                        &net_opts,
                        !using_hook,
                        prefer_site_translators,
                    )
                },
                Self::find_and_attach_pdf_quiet,
                cx,
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            let hook = *WEB_ADD_BY_IDENTIFIER_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(dispatch) = hook {
                let raw_list: Vec<String> = identifiers
                    .into_iter()
                    .map(Identifier::label)
                    .chain(unknown)
                    .collect();
                let joined = raw_list.join("\n");
                let col = match &self.view {
                    crate::types::LibraryView::Collection(k) => Some(k.as_str()),
                    _ => None,
                };
                if !joined.trim().is_empty() && dispatch(&joined, col) {
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastLookingUpIdentifier).to_string(), None, ToastKind::Info, cx);
                    return;
                }
            }
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastOnlineLookupNoBrowserApp).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Like `add_by_identifier_with`, for a lookup that can return several items (a page that lists results).
    #[doc(hidden)]
    pub fn add_by_identifier_with_many(
        &mut self,
        text: &str,
        mut resolve: impl FnMut(&str) -> Option<Vec<ItemData>> + Send + 'static,
        attach_pdf: impl FnMut(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let (identifiers, unknown) = parse_input(text);
        self.start_identifier_lookup(
            identifiers,
            unknown,
            move |id| match resolve(id.value()) {
                Some(items) => Lookup::Found(items),
                None => Lookup::NotFound,
            },
            attach_pdf,
            cx,
        );
    }

    /// Runs the same save and attachment flow with local test doubles instead of network access.
    #[doc(hidden)]
    pub fn add_by_identifier_with(
        &mut self,
        text: &str,
        mut resolve: impl FnMut(&str) -> Option<ItemData> + Send + 'static,
        attach_pdf: impl FnMut(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let (identifiers, unknown) = parse_input(text);
        self.start_identifier_lookup(
            identifiers,
            unknown,
            move |id| match resolve(id.value()) {
                Some(item) => Lookup::Found(vec![item]),
                None => Lookup::NotFound,
            },
            attach_pdf,
            cx,
        );
    }

    fn start_identifier_lookup(
        &mut self,
        identifiers: Vec<Identifier>,
        mut not_found: Vec<String>,
        mut resolve: impl FnMut(&Identifier) -> Lookup + Send + 'static,
        mut attach_pdf: impl FnMut(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.add_identifier_progress.is_some() || !self.guard_writable(cx) {
            return;
        }
        if identifiers.is_empty() {
            if !not_found.is_empty() {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastNoItemsAdded).to_string(),
                    Some(zn_i18n::tf(zn_i18n::MsgId::ToastNotFoundList, &[("items", zn_i18n::Arg::Text(&not_found.join(", ")))])),
                    ToastKind::Info,
                    cx,
                );
            }
            return;
        }

        let library_id = self.library_id;
        let collection = match &self.view {
            LibraryView::Collection(key) => Some(key.clone()),
            _ => None,
        };
        let total = identifiers.len();
        self.add_identifier_progress = Some((0, total));
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut unsupported = Vec::new();
            let mut run = AddItemsRun::default();
            let mut not_saved = Vec::new();
            let mut added = Vec::new();
            let mut saved_sparse_webpage = false;
            for (index, identifier) in identifiers.into_iter().enumerate() {
                let is_web_page = matches!(identifier, Identifier::WebPage(_));
                let (identifier, result, next_resolver) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = resolve(&identifier);
                        (identifier, result, resolve)
                    })
                    .await;
                resolve = next_resolver;

                if this
                    .update(cx, |st, cx| {
                        let previous_count = added.len();
                        match result {
                            Lookup::Found(items) => {
                                let mut missing_title = false;
                                let mut save_failed = false;
                                let items = st.screen_found_items(
                                    items,
                                    library_id,
                                    collection.as_deref(),
                                    &mut run,
                                );
                                for mut item in items {
                                    let sparse_webpage =
                                        is_web_page && is_sparse_webpage_item(&item);
                                    let info = run.begin_item(&mut item);
                                    let site = st.card_fetch_site_icons.then(|| site_of(&item));
                                    match st.save_identifier_item(
                                        item,
                                        library_id,
                                        collection.as_deref(),
                                    ) {
                                        Ok(key) => {
                                            if let Some((url, doi)) = &site {
                                                zn_http_fetch::favicon_cache::prewarm_favicon_for_url(
                                                    url.as_deref(),
                                                    doi.as_deref(),
                                                    None,
                                                );
                                            }
                                            if sparse_webpage {
                                                saved_sparse_webpage = true;
                                            }
                                            run.item_saved(&key, info);
                                            added.push(key);
                                        }
                                        Err(SaveError::MissingTitle) => missing_title = true,
                                        Err(SaveError::Database) => save_failed = true,
                                    }
                                }
                                if save_failed {
                                    not_saved.push(identifier.label());
                                } else if missing_title {
                                    not_found.push(identifier.label());
                                }
                            }
                            Lookup::NotFound => not_found.push(identifier.label()),
                            Lookup::UnsupportedUrl => unsupported.push(identifier.label()),
                        }
                        if added.len() > previous_count {
                            st.services.acknowledge_db_self_write();
                        }
                        st.add_identifier_progress = Some((index + 1, total));
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }

            let _ = this.update(cx, |st, cx| {
                st.add_identifier_progress = None;
                let count = added.len();
                if count > 0 {
                    st.record_cannot_undo(zn_i18n::MsgId::ToolbarAddItem, &added);
                    st.items_changed(&added);
                    st.reload_all_changed_sync();
                    if st.auto_attach_pdfs {
                        for key in added {
                            // A PDF the page itself offered is saved with the item; no need to search for one.
                            if !run.offers_pdf(&key) {
                                attach_pdf(st, key, cx);
                            }
                        }
                    }
                }
                let title = match count {
                    0 => "No items added".to_owned(),
                    1 => "Added 1 item".to_owned(),
                    _ => format!("Added {count} items"),
                };
                let details = [
                    ("Not found", not_found),
                    ("Unsupported web address", unsupported),
                    ("Could not save", not_saved),
                ]
                .into_iter()
                .filter(|(_, items)| !items.is_empty())
                .map(|(label, items)| format!("{label}: {}", items.join(", ")))
                .collect::<Vec<_>>()
                .join(". ");
                let kind = if count == 0 {
                    ToastKind::Info
                } else {
                    ToastKind::Success
                };
                // Questions waiting for the user say what happens next; "No items added" would contradict them.
                if !(count == 0 && details.is_empty() && run.has_prompts()) {
                    st.toast(title, (!details.is_empty()).then_some(details), kind, cx);
                }
                st.finish_add_items(run, cx);
                if saved_sparse_webpage {
                    st.handle_sparse_webpage_saved(cx);
                }
            });
        })
        .detach();
    }

    fn save_identifier_item(
        &self,
        mut item: ItemData,
        library_id: i64,
        collection: Option<&str>,
    ) -> Result<String, SaveError> {
        if item_title_str(&item).is_none() {
            return Err(SaveError::MissingTitle);
        }
        if !self.auto_tag {
            item.remove("tags");
        }
        if let Some(key) = collection {
            item.insert("collections".to_owned(), json!([key]));
        } else {
            item.remove("collections");
        }
        let detail = create_item(
            &*self.db,
            &item,
            Some(library_id),
            CreateItemOptions::default(),
        )
        .map_err(|_| SaveError::Database)?;
        let key = detail.data["key"]
            .as_str()
            .expect("a created item always has a key");
        let _ = index_item(&*self.db, key);
        Ok(key.to_owned())
    }
}

enum SaveError {
    MissingTitle,
    Database,
}

/// The web address and DOI of a found item: what the card view's site icon is looked up by.
fn site_of(item: &ItemData) -> (Option<String>, Option<String>) {
    let field = |name: &str| {
        item.get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    (field("url"), field("DOI"))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};
    use std::time::{SystemTime, UNIX_EPOCH};
    use zn_base::error::CoreResult;
    use zn_base::traits::{HttpRequest, HttpResponse};

    struct StubHttp {
        responses: HashMap<String, (u16, BTreeMap<String, String>, Vec<u8>)>,
    }

    impl StubHttp {
        fn new() -> Self {
            Self {
                responses: HashMap::new(),
            }
        }

        fn with_html(mut self, url: &str, html: &str) -> Self {
            self.responses.insert(
                url.to_owned(),
                (
                    200,
                    BTreeMap::from([("content-type".to_owned(), "text/html; charset=utf-8".to_owned())]),
                    html.as_bytes().to_vec(),
                ),
            );
            self
        }

        fn with_json(mut self, url: &str, body: Value) -> Self {
            self.responses.insert(
                url.to_owned(),
                (
                    200,
                    BTreeMap::from([("content-type".to_owned(), "application/json".to_owned())]),
                    body.to_string().into_bytes(),
                ),
            );
            self
        }
    }

    impl HttpBackend for StubHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            if let Some((status, headers, body)) = self.responses.get(&req.url) {
                Ok(HttpResponse {
                    status: *status,
                    headers: headers.clone(),
                    body: body.clone(),
                })
            } else {
                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                })
            }
        }
    }

    fn fast_net_opts() -> NetOptions {
        NetOptions {
            timeout_ms: 1_000,
            retries: 0,
            backoff_ms: 0,
        }
    }

    fn temp_translator_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-add-identifier-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp translator dir");
        dir
    }

    #[test]
    fn url_resolution_succeeds_with_empty_translator_catalog_via_native_html_meta_and_enrichment() {
        let catalog = TranslatorCatalog::empty();
        assert!(catalog.is_empty());

        let page_url = "https://journal.example.org/articles/liver-outcomes";
        let html = r#"<!doctype html>
        <html>
        <head>
            <title>Liver Transplant Outcomes — Example Journal</title>
            <meta name="citation_title" content="Long-Term Outcomes After Liver Transplantation">
            <meta name="citation_author" content="Smith, Jane">
            <meta name="citation_journal_title" content="Journal of Hepatology Research">
            <meta name="citation_publication_date" content="2025/02/10">
            <meta name="citation_doi" content="10.1234/jhr.2025.0042">
            <meta name="citation_pdf_url" content="/articles/liver-outcomes.pdf">
            <meta name="citation_abstract" content="Prospective cohort study of transplant outcomes.">
        </head>
        <body><article><h1>Long-Term Outcomes After Liver Transplantation</h1></article></body>
        </html>"#;

        let crossref_url = "https://api.crossref.org/works/10.1234/jhr.2025.0042";
        let crossref_body = json!({
            "message": {
                "type": "journal-article",
                "title": ["Long-Term Outcomes After Liver Transplantation"],
                "author": [
                    { "given": "Jane", "family": "Smith" },
                    { "given": "Alex", "family": "Patel" }
                ],
                "container-title": ["Journal of Hepatology Research"],
                "volume": "41",
                "issue": "3",
                "page": "210-224",
                "published": { "date-parts": [[2025, 2, 10]] },
                "DOI": "10.1234/jhr.2025.0042"
            }
        });

        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(
            StubHttp::new()
                .with_html(page_url, html)
                .with_json(crossref_url, crossref_body),
        );

        let lookup = resolve_web_url_with(None, &catalog, http, page_url, &fast_net_opts(), false, false);
        let Lookup::Found(items) = lookup else {
            panic!("expected Lookup::Found from native html_meta, got {lookup:?}");
        };
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.get("itemType").and_then(Value::as_str), Some("journalArticle"));
        assert_eq!(
            item.get("title").and_then(Value::as_str),
            Some("Long-Term Outcomes After Liver Transplantation")
        );
        // Enriched from Crossref while preserving HTML-only fields like abstractNote and PDF attachment.
        assert_eq!(item.get("volume").and_then(Value::as_str), Some("41"));
        assert_eq!(item.get("pages").and_then(Value::as_str), Some("210-224"));
        assert_eq!(item.get("DOI").and_then(Value::as_str), Some("10.1234/jhr.2025.0042"));
        assert_eq!(
            item.get("abstractNote").and_then(Value::as_str),
            Some("Prospective cohort study of transplant outcomes.")
        );
        assert!(
            !item.contains_key("pdf_url"),
            "internal pdf_url field should be converted into attachments before saving"
        );
        let attachments = item
            .get("attachments")
            .and_then(Value::as_array)
            .expect("citation_pdf_url should be promoted to a PDF attachment");
        assert_eq!(attachments.len(), 1);
        assert_eq!(
            attachments[0]["url"],
            "https://journal.example.org/articles/liver-outcomes.pdf"
        );
        assert_eq!(attachments[0]["mimeType"], "application/pdf");
    }

    #[test]
    fn url_resolution_handles_plain_webpage_and_empty_page_with_zero_translators() {
        let catalog = TranslatorCatalog::empty();
        let blog_url = "https://notes.example.org/post/1";
        let empty_url = "https://notes.example.org/blank";
        let missing_url = "https://notes.example.org/missing";

        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(
            StubHttp::new()
                .with_html(
                    blog_url,
                    r#"<!doctype html><html><head>
                    <meta property="og:title" content="Reference Managers in Rust">
                    <meta property="og:description" content="Notes on native HTML extraction.">
                </head><body><p>Hello</p></body></html>"#,
                )
                .with_html(empty_url, "<html><head></head><body></body></html>"),
        );

        let Lookup::Found(items) = resolve_web_url_with(
            None,
            &catalog,
            Arc::clone(&http),
            blog_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected plain webpage to resolve via native html_meta");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].get("itemType").and_then(Value::as_str), Some("webpage"));
        assert_eq!(
            items[0].get("title").and_then(Value::as_str),
            Some("Reference Managers in Rust")
        );

        assert!(matches!(
            resolve_web_url_with(
                None,
                &catalog,
                Arc::clone(&http),
                empty_url,
                &fast_net_opts(),
                false,
                false,
            ),
            Lookup::UnsupportedUrl
        ));
        assert!(matches!(
            resolve_web_url_with(None, &catalog, http, missing_url, &fast_net_opts(), false, false),
            Lookup::NotFound
        ));
    }

    #[test]
    fn optional_user_installed_site_translator_runs_for_sparse_pages_while_native_wins_for_scholarly_pages() {
        let dir = temp_translator_dir("fallback");
        let translator_path = dir.join("CustomCaseSite.js");
        std::fs::write(
            &translator_path,
            r#"{
                "translatorID": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                "label": "Custom Case Site",
                "target": "^https?://cases\\.example\\.org/",
                "priority": 100,
                "translatorType": 4
            }

            function detectWeb(doc, url) {
                if (doc.querySelector(".court-name")) return "case";
                return false;
            }

            function doWeb(doc, url) {
                var item = new Zotero.Item("case");
                item.title = doc.querySelector("h1").textContent;
                item.court = doc.querySelector(".court-name").textContent;
                item.url = url;
                item.complete();
            }
            "#,
        )
        .expect("write synthetic site translator");

        let catalog = TranslatorCatalog::from_dir(&dir);
        let sparse_url = "https://cases.example.org/2025/42";
        let scholarly_url = "https://cases.example.org/journal/99";

        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(
            StubHttp::new()
                .with_html(
                    sparse_url,
                    r#"<!doctype html><html><head><title>R v Example [2025]</title></head>
                <body><h1>R v Example [2025]</h1><span class="court-name">UKSC</span></body></html>"#,
                )
                .with_html(
                    scholarly_url,
                    r#"<!doctype html><html><head>
                    <meta name="citation_title" content="Structured Scholarly Case Note">
                    <meta name="citation_journal_title" content="Law Quarterly Review">
                    <meta name="citation_publication_date" content="2025">
                </head><body><h1>Ignored</h1><span class="court-name">UKSC</span></body></html>"#,
                ),
        );

        // 1. Sparse page with no scholarly meta tags falls back to the optional user-installed site translator.
        let Lookup::Found(case_items) = resolve_web_url_with(
            None,
            &catalog,
            Arc::clone(&http),
            sparse_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected optional user-installed site translator to produce a case item");
        };
        assert_eq!(case_items.len(), 1);
        assert_eq!(case_items[0].get("itemType").and_then(Value::as_str), Some("case"));
        assert_eq!(case_items[0].get("court").and_then(Value::as_str), Some("UKSC"));

        // 2. Page with scholarly Highwire metadata resolves directly via built-in native Rust extraction when prefer_site_translators is false.
        let Lookup::Found(article_items) = resolve_web_url_with(
            None,
            &catalog,
            Arc::clone(&http),
            scholarly_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected built-in native html_meta to resolve scholarly page");
        };
        assert_eq!(article_items.len(), 1);
        assert_eq!(
            article_items[0].get("itemType").and_then(Value::as_str),
            Some("journalArticle")
        );
        assert_eq!(
            article_items[0].get("title").and_then(Value::as_str),
            Some("Structured Scholarly Case Note")
        );

        // 3. When prefer_site_translators is true, the installed Zotero site translator runs before built-in native html_meta.
        let Lookup::Found(preferred_items) = resolve_web_url_with(
            None,
            &catalog,
            http,
            scholarly_url,
            &fast_net_opts(),
            false,
            true,
        ) else {
            panic!("expected preferred site translator to resolve scholarly page");
        };
        assert_eq!(preferred_items.len(), 1);
        assert_eq!(
            preferred_items[0].get("itemType").and_then(Value::as_str),
            Some("case")
        );
        assert_eq!(
            preferred_items[0].get("court").and_then(Value::as_str),
            Some("UKSC")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct ClosureWebExtractor {
        detect: Box<
            dyn FnMut(&WebExtractInput) -> Result<Option<WebDetectResult>, WebExtractorCallError>
                + Send
                + Sync,
        >,
        extract: Box<
            dyn FnMut(&WebExtractInput) -> Result<Vec<WebExtractedItem>, WebExtractorCallError>
                + Send
                + Sync,
        >,
    }

    impl WebExtractorHandler for ClosureWebExtractor {
        fn detect(
            &mut self,
            input: &WebExtractInput,
        ) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
            (self.detect)(input)
        }

        fn extract(
            &mut self,
            input: &WebExtractInput,
        ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
            (self.extract)(input)
        }
    }

    fn write_extractor_plugin_manifest(
        root: &std::path::Path,
        dir_name: &str,
        plugin_id: &str,
        label: &str,
        url_pattern: &str,
        priority: u16,
    ) {
        let plugin_dir = root.join(dir_name);
        std::fs::create_dir_all(&plugin_dir).expect("create plugin dir");
        std::fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": plugin_id,
                "name": label,
                "version": "0.1.0",
                "main": {
                    "wasm": "plugin.wasm",
                    "world": "plugin-extractor"
                },
                "activation_events": ["onWebExtract"],
                "permissions": { "capabilities": [] },
                "web_extractor": {
                    "label": label,
                    "url_patterns": [url_pattern],
                    "priority": priority
                }
            }))
            .unwrap(),
        )
        .expect("write plugin manifest");
    }

    #[test]
    fn installed_wasm_web_extractor_takes_precedence_and_promotes_pdf_urls() {
        let dir = temp_translator_dir("wasm-precedence");
        write_extractor_plugin_manifest(
            &dir,
            "youtube-extractor",
            "youtube-extractor@zinc.test",
            "YouTube Video Extractor",
            r"^https?://(www\.)?youtube\.com/watch",
            50,
        );

        let mut host = PluginHostRuntime::discover_with_options(
            &[(dir.clone(), false)],
            dir.join("cache"),
            None,
        )
        .expect("discover plugins");
        host.register_web_extractor_handler(
            "youtube-extractor@zinc.test",
            Box::new(ClosureWebExtractor {
                detect: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "videoRecording".to_owned(),
                        label: Some("YouTube Video Extractor".to_owned()),
                        priority: 50,
                        multi_item: false,
                    }))
                }),
                extract: Box::new(|input| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({
                            "itemType": "videoRecording",
                            "title": "Plugin Extracted Video",
                            "runningTime": "12:34",
                            "url": input.url,
                        })
                        .to_string(),
                        pdf_urls: vec!["https://slides.example.org/deck.pdf".to_owned()],
                        snapshot_title: None,
                    }])
                }),
            }),
        );
        let host = Arc::new(Mutex::new(host));
        let catalog = TranslatorCatalog::empty();
        let yt_url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(StubHttp::new().with_html(
            yt_url,
            r#"<!doctype html><html><head><title>Fallback HTML Title - YouTube</title></head><body></body></html>"#,
        ));

        let Lookup::Found(items) = resolve_web_url_with(
            Some(&host),
            &catalog,
            http,
            yt_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected installed WASM web-extractor to resolve YouTube page");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].get("itemType").and_then(Value::as_str),
            Some("videoRecording")
        );
        assert_eq!(
            items[0].get("title").and_then(Value::as_str),
            Some("Plugin Extracted Video")
        );
        assert_eq!(
            items[0].get("runningTime").and_then(Value::as_str),
            Some("12:34")
        );
        let attachments = items[0]
            .get("attachments")
            .and_then(Value::as_array)
            .expect("pdf_urls promoted to attachments");
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0]["url"], "https://slides.example.org/deck.pdf");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trapping_wasm_web_extractor_is_isolated_and_falls_back_to_native_and_zotero() {
        let plugin_dir = temp_translator_dir("wasm-trap-plugins");
        write_extractor_plugin_manifest(
            &plugin_dir,
            "broken-plugin",
            "broken-extractor@zinc.test",
            "Broken Site Plugin",
            r"^https?://mixed\.example\.org/",
            40,
        );
        let mut host = PluginHostRuntime::discover_with_options(
            &[(plugin_dir.clone(), false)],
            plugin_dir.join("cache"),
            None,
        )
        .expect("discover plugins");
        host.register_web_extractor_handler(
            "broken-extractor@zinc.test",
            Box::new(ClosureWebExtractor {
                detect: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "journalArticle".to_owned(),
                        label: Some("Broken Site Plugin".to_owned()),
                        priority: 40,
                        multi_item: false,
                    }))
                }),
                extract: Box::new(|_| Err(WebExtractorCallError::Trap("wasm trap".to_owned()))),
            }),
        );
        let host = Arc::new(Mutex::new(host));

        let trans_dir = temp_translator_dir("wasm-trap-translators");
        std::fs::write(
            trans_dir.join("MixedSite.js"),
            r#"{
                "translatorID": "22222222-3333-4444-5555-666666666666",
                "label": "Mixed Site Translator",
                "target": "^https?://mixed\\.example\\.org/",
                "priority": 100,
                "translatorType": 4
            }
            function detectWeb(doc) { return doc.querySelector(".statute-id") ? "statute" : false; }
            function doWeb(doc, url) {
                var item = new Zotero.Item("statute");
                item.title = doc.querySelector("h1").textContent;
                item.url = url;
                item.complete();
            }"#,
        )
        .expect("write translator");
        let catalog = TranslatorCatalog::from_dir(&trans_dir);

        let scholarly_url = "https://mixed.example.org/paper/1";
        let sparse_url = "https://mixed.example.org/statute/7";
        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(
            StubHttp::new()
                .with_html(
                    scholarly_url,
                    r#"<!doctype html><html><head>
                        <meta name="citation_title" content="Native Scholarly Fallback">
                        <meta name="citation_journal_title" content="Example Science">
                    </head><body><h1>Ignored</h1><span class="statute-id">S-7</span></body></html>"#,
                )
                .with_html(
                    sparse_url,
                    r#"<!doctype html><html><head><title>Finance Act 2025</title></head>
                    <body><h1>Finance Act 2025</h1><span class="statute-id">S-7</span></body></html>"#,
                ),
        );

        // 1. Trapping WASM plugin falls back to built-in native rich html_meta (priority 500) before Zotero (1100).
        let Lookup::Found(scholarly) = resolve_web_url_with(
            Some(&host),
            &catalog,
            Arc::clone(&http),
            scholarly_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected fallback to native html_meta after WASM trap");
        };
        assert_eq!(
            scholarly[0].get("itemType").and_then(Value::as_str),
            Some("journalArticle")
        );
        assert_eq!(
            scholarly[0].get("title").and_then(Value::as_str),
            Some("Native Scholarly Fallback")
        );

        // 2. On sparse page (native = generic webpage @ 1500), trapping WASM plugin falls back to optional Zotero translator (1100).
        let Lookup::Found(statute) = resolve_web_url_with(
            Some(&host),
            &catalog,
            http,
            sparse_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected fallback to optional Zotero site translator after WASM trap");
        };
        assert_eq!(
            statute[0].get("itemType").and_then(Value::as_str),
            Some("statute")
        );
        // When `core/vendor/zotero` is present, Zotero's schema maps `statute.title` -> `nameOfAct`.
        assert_eq!(item_title_str(&statute[0]), Some("Finance Act 2025"));

        let _ = std::fs::remove_dir_all(&plugin_dir);
        let _ = std::fs::remove_dir_all(&trans_dir);
    }

    #[test]
    fn low_priority_wasm_extractor_runs_after_rich_native_and_before_webpage_fallback() {
        let dir = temp_translator_dir("wasm-low-prio");
        write_extractor_plugin_manifest(
            &dir,
            "fallback-plugin",
            "fallback-extractor@zinc.test",
            "Fallback Custom Extractor",
            r"^https?://portal\.example\.org/",
            600,
        );
        let mut host = PluginHostRuntime::discover_with_options(
            &[(dir.clone(), false)],
            dir.join("cache"),
            None,
        )
        .expect("discover plugins");
        host.register_web_extractor_handler(
            "fallback-extractor@zinc.test",
            Box::new(ClosureWebExtractor {
                detect: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "report".to_owned(),
                        label: Some("Fallback Custom Extractor".to_owned()),
                        priority: 600,
                        multi_item: false,
                    }))
                }),
                extract: Box::new(|_| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({
                            "itemType": "report",
                            "title": "From Low-Priority Plugin",
                        })
                        .to_string(),
                        pdf_urls: vec![],
                        snapshot_title: None,
                    }])
                }),
            }),
        );
        let host = Arc::new(Mutex::new(host));
        let catalog = TranslatorCatalog::empty();
        let rich_url = "https://portal.example.org/paper";
        let sparse_url = "https://portal.example.org/brief";
        let http: Arc<dyn HttpBackend + Send + Sync> = Arc::new(
            StubHttp::new()
                .with_html(
                    rich_url,
                    r#"<!doctype html><html><head>
                        <meta name="citation_title" content="Rich Native Article">
                        <meta name="citation_journal_title" content="Journal">
                    </head><body></body></html>"#,
                )
                .with_html(
                    sparse_url,
                    r#"<!doctype html><html><head><title>Plain Portal Brief</title></head><body></body></html>"#,
                ),
        );

        // Rich native (500) beats low-priority WASM plugin (600).
        let Lookup::Found(rich_items) = resolve_web_url_with(
            Some(&host),
            &catalog,
            Arc::clone(&http),
            rich_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected rich native article");
        };
        assert_eq!(
            rich_items[0].get("title").and_then(Value::as_str),
            Some("Rich Native Article")
        );

        // Low-priority WASM plugin (600) beats generic webpage fallback (1500).
        let Lookup::Found(sparse_items) = resolve_web_url_with(
            Some(&host),
            &catalog,
            http,
            sparse_url,
            &fast_net_opts(),
            false,
            false,
        ) else {
            panic!("expected low-priority WASM plugin report");
        };
        assert_eq!(
            sparse_items[0].get("itemType").and_then(Value::as_str),
            Some("report")
        );
        assert_eq!(
            sparse_items[0].get("title").and_then(Value::as_str),
            Some("From Low-Priority Plugin")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sparse_webpage_detector_distinguishes_rich_articles_from_bare_webpages() {
        let to_item = |v: Value| match v {
            Value::Object(map) => map,
            _ => panic!("expected JSON object"),
        };

        // 1. Lancet scholarly article extracted from Highwire meta tags -> NOT sparse.
        let lancet = extract_html_metadata(
            r#"<!doctype html><html><head>
                <meta name="citation_title" content="Global burden of liver disease">
                <meta name="citation_author" content="Smith, Jane">
                <meta name="citation_journal_title" content="The Lancet">
                <meta name="citation_publication_date" content="2026/01/15">
                <meta name="citation_doi" content="10.1016/S0140-6736(26)00001-0">
            </head><body></body></html>"#,
            "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00001-0/fulltext",
        );
        assert!(
            !is_sparse_webpage_item(&lancet.item),
            "Lancet journalArticle must not be flagged as sparse: {:?}",
            lancet.item
        );

        // 2. BBC news article with NewsArticle JSON-LD -> NOT sparse.
        let bbc = extract_html_metadata(
            r#"<!doctype html><html><head>
                <title>UK health policy update - BBC News</title>
                <script type="application/ld+json">{
                    "@context": "https://schema.org",
                    "@type": "NewsArticle",
                    "headline": "UK health policy update",
                    "author": {"@type": "Person", "name": "Fergus Walsh"},
                    "datePublished": "2026-03-10",
                    "publisher": {"@type": "Organization", "name": "BBC News"}
                }</script>
            </head><body></body></html>"#,
            "https://www.bbc.co.uk/news/articles/c1234567890o",
        );
        assert!(
            !is_sparse_webpage_item(&bbc.item),
            "BBC news article must not be flagged as sparse: {:?}",
            bbc.item
        );

        // 3. Wikipedia encyclopedia article -> NOT sparse.
        let wikipedia = to_item(json!({
            "itemType": "encyclopediaArticle",
            "title": "Hepatocellular carcinoma",
            "encyclopediaTitle": "Wikipedia",
            "url": "https://en.wikipedia.org/wiki/Hepatocellular_carcinoma"
        }));
        assert!(
            !is_sparse_webpage_item(&wikipedia),
            "Wikipedia encyclopediaArticle must not be flagged as sparse"
        );

        // 4. Authored or dated webpage -> NOT sparse.
        let authored_webpage = to_item(json!({
            "itemType": "webpage",
            "title": "Engineering Deep Dive",
            "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Lovelace"}],
            "url": "https://blog.example.org/post"
        }));
        assert!(!is_sparse_webpage_item(&authored_webpage));

        let dated_webpage = to_item(json!({
            "itemType": "webpage",
            "title": "Release Notes",
            "date": "2026-06-01",
            "url": "https://blog.example.org/releases"
        }));
        assert!(!is_sparse_webpage_item(&dated_webpage));

        let doi_webpage = to_item(json!({
            "itemType": "webpage",
            "title": "Dataset Landing Page",
            "DOI": "10.5281/zenodo.1234567"
        }));
        assert!(!is_sparse_webpage_item(&doi_webpage));

        // 5. Bare webpage with only <title> / og:title and no creators/date/identifiers -> SPARSE.
        let bare = extract_html_metadata(
            r#"<!doctype html><html><head>
                <title>Bespoke Portal Entry 42</title>
                <meta property="og:title" content="Bespoke Portal Entry 42">
            </head><body><p>Minimal body</p></body></html>"#,
            "https://portal.example.org/entry/42",
        );
        assert!(
            is_sparse_webpage_item(&bare.item),
            "bare webpage without creators/date/identifiers must be flagged as sparse: {:?}",
            bare.item
        );

        // 6. Webpage with empty creators array and blank date -> SPARSE.
        let empty_fields = to_item(json!({
            "itemType": "webpage",
            "title": "Untitled Portal Page",
            "creators": [],
            "date": "   ",
            "DOI": ""
        }));
        assert!(is_sparse_webpage_item(&empty_fields));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn app_page_resolver_refuses_local_addresses_promotes_pdf_and_maps_choices() {
        use zn_services::mcp_add::{PageLookupOutcome, PageResolver};

        let resolver = AppPageResolver::new(None, TranslatorCatalog::empty(), false);
        for local in [
            "http://127.0.0.1:23120/api/items",
            "http://localhost:23120/api/items",
            "http://[::1]:23120/",
        ] {
            let out = resolver.resolve_page(local, 5_000);
            assert!(
                matches!(out, PageLookupOutcome::Error(ref m) if m.contains("refused")),
                "expected local refusal for {local}, got something else"
            );
        }
        assert!(matches!(
            resolver.resolve_page("https://example.org/paper", 0),
            PageLookupOutcome::Error(ref m) if m.contains("not tried")
        ));

        let mut item = json!({
            "itemType": "journalArticle",
            "title": "PDF Paper",
            "attachments": [
                { "title": "HTML", "url": "https://example.org/p.html", "mimeType": "text/html" },
                { "title": "Full Text PDF", "url": "https://example.org/p.pdf", "mimeType": "application/pdf" }
            ]
        })
        .as_object()
        .unwrap()
        .clone();
        promote_first_pdf_url(&mut item);
        assert_eq!(item["pdf_url"], "https://example.org/p.pdf");

        let many: Vec<ItemData> = (0..3)
            .map(|i| {
                json!({
                    "itemType": "journalArticle",
                    "title": format!("Item {i}"),
                    "url": format!("https://example.org/{i}")
                })
                .as_object()
                .unwrap()
                .clone()
            })
            .collect();
        let choices = items_to_choices(many);
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[0].title, "Item 0");
        assert_eq!(choices[0].url, "https://example.org/0");

        assert_eq!(
            doi_from_publisher_url("https://www.nature.com/articles/s41586-021-03819-2").as_deref(),
            Some("10.1038/s41586-021-03819-2")
        );
        assert_eq!(
            doi_from_publisher_url("https://www.nejm.org/doi/full/10.1056/NEJMoa2034577").as_deref(),
            Some("10.1056/nejmoa2034577")
        );
        assert_eq!(
            doi_from_publisher_url("https://journals.plos.org/plosone/article?id=10.1371/journal.pone.0111919").as_deref(),
            Some("10.1371/journal.pone.0111919")
        );
        assert_eq!(
            doi_from_publisher_url("https://www.bmj.com/content/372/bmj.n71").as_deref(),
            Some("10.1136/bmj.n71")
        );
        for no_doi in [
            "https://pubmed.ncbi.nlm.nih.gov/?term=transformer",
            "https://www.bmj.com/content/372",
            "https://www.bmj.com/content/372/8278",
        ] {
            assert_eq!(doi_from_publisher_url(no_doi), None, "{no_doi}");
        }
        assert_eq!(
            sciencedirect_pii("https://www.sciencedirect.com/science/article/pii/S0140673620301835?via%3Dihub").as_deref(),
            Some("S0140673620301835")
        );
        assert_eq!(sciencedirect_pii("https://www.sciencedirect.com/journal/the-lancet"), None);
        assert_eq!(sciencedirect_pii("https://example.org/pii/S0140673620301835"), None);
    }
}
