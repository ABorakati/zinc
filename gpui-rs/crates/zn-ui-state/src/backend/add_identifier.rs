//! Background metadata lookup for identifiers entered in the dialog or pasted in the item list.

use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value, json};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::netguard::{
    NetResolver, ParsedUrl, SystemResolver, is_private_host, resolve_public,
};
use zn_connector::additems::identifiers::{ParsedId, parse_identifiers};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::additems::sources::{
    UrlMetadataResult, extract_and_enrich_html, fetch_url_metadata,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::references::sources::{NetOptions, http_get_bytes};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_search::search::fts::index_item;
#[cfg(not(target_arch = "wasm32"))]
use zn_services::UreqHttpBackend;
use zn_wasm_runtime::is_safe_public_url;
#[cfg(not(target_arch = "wasm32"))]
use zn_wasm_runtime::{
    TranslatorCatalog, TranslatorMeta, TranslatorRunOptions, resolve_identifier_online,
    translator_js::translate_public_page,
};

use super::{AppState, add_items_full::AddItemsRun};
use crate::types::{LibraryView, ToastKind};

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
        if !is_safe_public_url(url) {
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

/// Built-in generic Zotero web translators superseded by Zinc's native Rust HTML metadata
/// extractor (`zn_connector::additems::html_meta`).
#[cfg(not(target_arch = "wasm32"))]
const GENERIC_ZOTERO_TRANSLATOR_IDS: &[&str] = &[
    "951c027d-74ac-47d4-a107-9c3069ab7b48", // Embedded Metadata
    "c159dcfe-8a53-4301-a499-30f6549c340d", // DOI
    "05d07af9-105a-4572-99f6-a8e231c0daef", // COinS
];

#[cfg(not(target_arch = "wasm32"))]
const HTML_ACCEPT_HEADER: &str =
    "text/html, application/xhtml+xml, application/xml;q=0.9, */*;q=0.8";

#[cfg(not(target_arch = "wasm32"))]
const MAX_PUBLIC_REDIRECTS: usize = 8;

#[cfg(not(target_arch = "wasm32"))]
const CROSS_ORIGIN_SAFE_HEADERS: &[&str] = &["accept", "accept-language", "user-agent"];

#[cfg(not(target_arch = "wasm32"))]
fn default_url_net_options() -> NetOptions {
    NetOptions {
        timeout_ms: 15_000,
        retries: 2,
        backoff_ms: 400,
    }
}

/// SSRF-guarded HTTP backend for public web page metadata fetching and enrichment.
///
/// Validates every URL and redirect hop against [`is_private_host`] and [`resolve_public`],
/// refuses HTTPS -> HTTP downgrades, and strips non-safe headers when crossing origins.
#[cfg(not(target_arch = "wasm32"))]
struct PublicUrlHttp {
    inner: UreqHttpBackend,
}

#[cfg(not(target_arch = "wasm32"))]
impl PublicUrlHttp {
    fn new() -> Self {
        Self {
            inner: UreqHttpBackend::new(0, Duration::from_secs(15)),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpBackend for PublicUrlHttp {
    fn send(&self, request: HttpRequest) -> CoreResult<HttpResponse> {
        send_public_http_request(request, &SystemResolver::default(), &self.inner)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn send_public_http_request(
    mut request: HttpRequest,
    resolver: &dyn NetResolver,
    http: &dyn HttpBackend,
) -> CoreResult<HttpResponse> {
    let invalid = |msg: &str| CoreError::InvalidInput(msg.to_owned());
    let mut url = ParsedUrl::parse(&request.url).map_err(|_| invalid("Unsafe web address"))?;
    let mut prev_scheme: Option<String> = None;

    for _ in 0..=MAX_PUBLIC_REDIRECTS {
        if !matches!(url.scheme.as_str(), "https" | "http")
            || url.userinfo.is_some()
            || is_private_host(&url.hostname)
        {
            return Err(invalid("Unsafe web address"));
        }
        if prev_scheme.as_deref() == Some("https") && url.scheme != "https" {
            return Err(invalid("Refused HTTPS to HTTP redirect"));
        }
        resolve_public(&url.hostname, resolver).map_err(CoreError::from)?;
        request.url = url.href();
        let mut response = http.send(request.clone())?;
        let is_redirect = matches!(response.status, 301 | 302 | 303 | 307 | 308);
        let location = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.clone());
        if is_redirect && let Some(loc) = location {
            let next = url
                .resolve(&loc)
                .map_err(|_| invalid("Invalid redirect URL"))?;
            if next.origin() != url.origin() {
                request.headers.retain(|name, _| {
                    CROSS_ORIGIN_SAFE_HEADERS
                        .iter()
                        .any(|safe| name.eq_ignore_ascii_case(safe))
                });
            }
            prev_scheme = Some(url.scheme);
            url = next;
            continue;
        }
        response
            .headers
            .insert("x-zinc-final-url".to_owned(), url.href());
        return Ok(response);
    }
    Err(CoreError::Io("Too many HTTP redirects".to_owned()))
}

/// Optional user-installed site-specific Zotero web translators matching `url`, in priority order.
/// Generic fallback translators (Embedded Metadata, DOI, COinS) are excluded because Zinc's
/// built-in native Rust extractor handles those standards natively.
#[cfg(not(target_arch = "wasm32"))]
fn matching_site_translators<'a>(
    catalog: &'a TranslatorCatalog,
    url: &str,
) -> Vec<&'a TranslatorMeta> {
    catalog
        .match_url(url)
        .into_iter()
        .filter(|meta| !GENERIC_ZOTERO_TRANSLATOR_IDS.contains(&meta.translator_id.as_str()))
        .collect()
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
    resolved.extracted.sources.iter().any(|source| {
        matches!(
            source.as_str(),
            "highwire" | "prism" | "coins" | "dublin-core"
        )
    })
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
    let has_title = item
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|title| !title.trim().is_empty());
    if !has_title {
        return None;
    }
    if let Some(pdf_url) = pdf_url
        && is_safe_public_url(&pdf_url)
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

/// Try optional user-installed site-specific Zotero translators against already-fetched HTML.
#[cfg(not(target_arch = "wasm32"))]
fn run_optional_site_translators(
    catalog: &TranslatorCatalog,
    site_translators: &[&TranslatorMeta],
    url: &str,
    html: &str,
    allow_network: bool,
) -> Option<Vec<ItemData>> {
    for meta in site_translators {
        let mut opts = TranslatorRunOptions::default();
        opts.allow_network = allow_network;
        if let Ok(result) =
            catalog.run_web_translator_with_options(&meta.translator_id, url, html, opts)
        {
            let items = extract_translator_items(result.items);
            if !items.is_empty() {
                return Some(items);
            }
        }
    }
    None
}

/// Resolve a public web URL into one or more Zinc items.
///
/// Priority order:
/// 1. **Built-in native Rust HTML metadata extraction + identifier enrichment (default)**:
///    Uses `zn_connector::additems::{html_meta, sources}` (`fetch_url_metadata` /
///    `extract_and_enrich_html`) to extract Highwire/Google Scholar/BEPress, PRISM, Schema.org
///    JSON-LD, COinS, Dublin Core, OpenGraph, and HTML fallbacks, and enriches discovered
///    DOI/PMID/PMCID/arXiv/ISBN identifiers via Crossref/PubMed/Europe PMC/arXiv/Open Library.
///    - When zero optional Zotero translators are installed (or none match the site), this is
///      the complete path and succeeds cleanly without running any JavaScript.
///    - When native extraction produces structured/scholarly metadata (identifier enrichment,
///      non-`webpage` type, or Highwire/PRISM/COinS/Dublin Core tags), it returns immediately.
/// 2. **Optional user-installed Zotero site translator fallback (`TranslatorCatalog`)**:
///    If the user has installed optional Zotero translators (in `<data_dir>/translators`,
///    Zotero's folder, or `ZN_TRANSLATORS_DIR`) and a non-generic site translator matches the
///    URL, it runs when native extraction only found a generic `webpage`, found no title, or
///    could not fetch the page directly (e.g., multi-item search results or sites without
///    embedded scholarly meta tags).
/// 3. **Native generic `webpage` fallback**:
///    If optional site translators produce no items, any valid titled `webpage` extracted in
///    step 1 is still returned.
#[cfg(not(target_arch = "wasm32"))]
fn resolve_web_url_with(
    catalog: &TranslatorCatalog,
    http: &dyn HttpBackend,
    url: &str,
    net_opts: &NetOptions,
    allow_translator_network: bool,
) -> Lookup {
    let site_translators = matching_site_translators(catalog, url);

    // Default fast path: no optional user-installed site translator matches this URL
    // (always true when zero Zotero translators are installed).
    if site_translators.is_empty() {
        return match fetch_url_metadata(http, url, None, net_opts, true) {
            Ok(resolved) => match normalize_native_item(resolved) {
                Some(item) => Lookup::Found(vec![item]),
                None => Lookup::UnsupportedUrl,
            },
            Err(_) => Lookup::NotFound,
        };
    }

    // Optional user-installed site translator(s) match this URL:
    // Fetch the HTML once so native extraction runs first and any site-translator fallback
    // reuses the same HTML without a second round-trip.
    match http_get_bytes(http, url, HTML_ACCEPT_HEADER, net_opts) {
        Ok(Some(bytes)) => {
            let raw_html = String::from_utf8_lossy(&bytes);
            let html = raw_html.strip_prefix('\u{FEFF}').unwrap_or(&raw_html);
            let native = extract_and_enrich_html(http, html, url, None, net_opts, true).ok();
            let native_is_rich = native.as_ref().is_some_and(has_rich_native_metadata);
            let native_item = native.and_then(normalize_native_item);

            if native_is_rich && let Some(item) = native_item {
                return Lookup::Found(vec![item]);
            }

            if let Some(items) = run_optional_site_translators(
                catalog,
                &site_translators,
                url,
                html,
                allow_translator_network,
            ) {
                return Lookup::Found(items);
            }

            match native_item {
                Some(item) => Lookup::Found(vec![item]),
                None => Lookup::UnsupportedUrl,
            }
        }
        Ok(None) | Err(_) => {
            // Native fetch failed (e.g. 403/cookies/custom site API): let an optional
            // user-installed site translator try via its own guarded HTTP session.
            if allow_translator_network {
                match translate_public_page(catalog, url) {
                    Ok(result) => {
                        let items = extract_translator_items(result.items);
                        if items.is_empty() {
                            Lookup::UnsupportedUrl
                        } else {
                            Lookup::Found(items)
                        }
                    }
                    Err(_) => Lookup::NotFound,
                }
            } else {
                Lookup::NotFound
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_online(
    catalog: &TranslatorCatalog,
    http: &dyn HttpBackend,
    identifier: &Identifier,
    net_opts: &NetOptions,
    allow_translator_network: bool,
) -> Lookup {
    match identifier {
        Identifier::Bibliographic(parsed) => match resolve_identifier_online(&parsed.raw) {
            Ok(Value::Object(item)) => Lookup::Found(vec![item]),
            _ => Lookup::NotFound,
        },
        Identifier::WebPage(url) => {
            resolve_web_url_with(catalog, http, url, net_opts, allow_translator_network)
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
            let catalog = self.translators.clone();
            let using_hook = self.metadata_http_hook.is_some();
            let http: Arc<dyn HttpBackend + Send + Sync> = self
                .metadata_http_hook
                .clone()
                .unwrap_or_else(|| Arc::new(PublicUrlHttp::new()));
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
                move |id| resolve_online(&catalog, &*http, id, &net_opts, !using_hook),
                Self::find_and_attach_pdf_quiet,
                cx,
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (identifiers, unknown);
            self.toast(
                "Online identifier lookup is not available in the browser app",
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
                    "No items added",
                    Some(format!("Not found: {}", not_found.join(", "))),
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
            for (index, identifier) in identifiers.into_iter().enumerate() {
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
                                    let info = run.begin_item(&mut item);
                                    match st.save_identifier_item(
                                        item,
                                        library_id,
                                        collection.as_deref(),
                                    ) {
                                        Ok(key) => {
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
                    st.reload_all_sync();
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
        if item
            .get("title")
            .and_then(Value::as_str)
            .is_none_or(|title| title.trim().is_empty())
        {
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};
    use std::time::{SystemTime, UNIX_EPOCH};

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

        fn with_redirect(mut self, url: &str, status: u16, location: &str) -> Self {
            self.responses.insert(
                url.to_owned(),
                (
                    status,
                    BTreeMap::from([("location".to_owned(), location.to_owned())]),
                    Vec::new(),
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

        let http = StubHttp::new()
            .with_html(page_url, html)
            .with_json(crossref_url, crossref_body);

        let lookup = resolve_web_url_with(&catalog, &http, page_url, &fast_net_opts(), false);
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

        let http = StubHttp::new()
            .with_html(
                blog_url,
                r#"<!doctype html><html><head>
                    <meta property="og:title" content="Reference Managers in Rust">
                    <meta property="og:description" content="Notes on native HTML extraction.">
                </head><body><p>Hello</p></body></html>"#,
            )
            .with_html(empty_url, "<html><head></head><body></body></html>");

        let Lookup::Found(items) =
            resolve_web_url_with(&catalog, &http, blog_url, &fast_net_opts(), false)
        else {
            panic!("expected plain webpage to resolve via native html_meta");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].get("itemType").and_then(Value::as_str), Some("webpage"));
        assert_eq!(
            items[0].get("title").and_then(Value::as_str),
            Some("Reference Managers in Rust")
        );

        assert!(matches!(
            resolve_web_url_with(&catalog, &http, empty_url, &fast_net_opts(), false),
            Lookup::UnsupportedUrl
        ));
        assert!(matches!(
            resolve_web_url_with(&catalog, &http, missing_url, &fast_net_opts(), false),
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

        let http = StubHttp::new()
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
            );

        // 1. Sparse page with no scholarly meta tags falls back to the optional user-installed site translator.
        let Lookup::Found(case_items) =
            resolve_web_url_with(&catalog, &http, sparse_url, &fast_net_opts(), false)
        else {
            panic!("expected optional user-installed site translator to produce a case item");
        };
        assert_eq!(case_items.len(), 1);
        assert_eq!(case_items[0].get("itemType").and_then(Value::as_str), Some("case"));
        assert_eq!(case_items[0].get("court").and_then(Value::as_str), Some("UKSC"));

        // 2. Page with scholarly Highwire metadata resolves directly via built-in native Rust extraction.
        let Lookup::Found(article_items) =
            resolve_web_url_with(&catalog, &http, scholarly_url, &fast_net_opts(), false)
        else {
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

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn public_http_guard_blocks_private_targets_and_https_downgrade_redirects() {
        struct PublicResolver;
        impl NetResolver for PublicResolver {
            fn resolve(&self, _host: &str) -> Result<Vec<String>, String> {
                Ok(vec!["93.184.216.34".to_owned()])
            }
        }

        let http = StubHttp::new()
            .with_redirect(
                "https://example.org/to-local",
                302,
                "http://127.0.0.1/secret",
            )
            .with_redirect(
                "https://example.org/downgrade",
                302,
                "http://example.org/plain",
            );

        let mk = |url: &str| HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers: BTreeMap::new(),
            body: None,
            timeout_ms: Some(1_000),
        };

        assert!(send_public_http_request(mk("http://127.0.0.1/"), &PublicResolver, &http).is_err());
        assert!(
            send_public_http_request(mk("https://example.org/to-local"), &PublicResolver, &http)
                .is_err()
        );
        assert!(
            send_public_http_request(mk("https://example.org/downgrade"), &PublicResolver, &http)
                .is_err()
        );
    }
}
