//! Pure-Rust fast-path bibliographic import/export (`zn-io`) and online identifier
//! resolution (`zn-connector::additems` + Crossref / arXiv / PubMed / OpenLibrary / OpenAlex via `ureq`).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::additems::identifiers::{IdKind, parse_identifiers};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::additems::sources::fetch_by_identifier;
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::references::sources::{NetOptions, encode_uri_component};
use zn_connector::references::sources::USER_AGENT;

const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 15;

/// Blocking HTTP backend backed by `ureq` 3 with explicit timeouts, clean User-Agent,
/// and status-code pass-through matching `zn_base::traits::HttpBackend`.
#[derive(Debug, Clone)]
pub struct UreqHttpBackend {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    default_timeout: Duration,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    user_agent: String,
}

impl Default for UreqHttpBackend {
    fn default() -> Self {
        Self {
            default_timeout: Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS),
            user_agent: USER_AGENT.to_owned(),
        }
    }
}

impl UreqHttpBackend {
    pub fn new(timeout: Duration, user_agent: impl Into<String>) -> Self {
        Self {
            default_timeout: timeout,
            user_agent: user_agent.into(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn build_agent(&self, timeout_ms: Option<u64>) -> ureq::Agent {
        let timeout = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.default_timeout);
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .user_agent(self.user_agent.as_str())
            .http_status_as_error(false)
            .build();
        ureq::Agent::new_with_config(config)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpBackend for UreqHttpBackend {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let agent = self.build_agent(req.timeout_ms);
        let method = req.method.to_ascii_uppercase();

        let mut response = match method.as_str() {
            "GET" => {
                let mut builder = agent.get(&req.url);
                for (k, v) in &req.headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                builder.call()
            }
            "HEAD" => {
                let mut builder = agent.head(&req.url);
                for (k, v) in &req.headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                builder.call()
            }
            "DELETE" => {
                let mut builder = agent.delete(&req.url);
                for (k, v) in &req.headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                builder.call()
            }
            "POST" => {
                let mut builder = agent.post(&req.url);
                for (k, v) in &req.headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                match req.body.as_deref() {
                    Some(bytes) => builder.send(bytes),
                    None => builder.send_empty(),
                }
            }
            "PUT" => {
                let mut builder = agent.put(&req.url);
                for (k, v) in &req.headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                match req.body.as_deref() {
                    Some(bytes) => builder.send(bytes),
                    None => builder.send_empty(),
                }
            }
            other => {
                let mut builder = ureq::http::Request::builder()
                    .method(other)
                    .uri(&req.url);
                for (k, v) in &req.headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                let http_req = builder
                    .body(req.body.unwrap_or_default())
                    .map_err(|e| CoreError::Io(format!("HTTP request build failed: {e}")))?;
                agent.run(http_req)
            }
        }
        .map_err(|e| CoreError::Io(format!("HTTP transport error: {e}")))?;

        let status = response.status().as_u16();
        let mut headers = BTreeMap::new();
        for (name, val) in response.headers() {
            if let Ok(s) = val.to_str() {
                headers.insert(name.as_str().to_ascii_lowercase(), s.to_owned());
            }
        }
        let body = response
            .body_mut()
            .read_to_vec()
            .map_err(|e| CoreError::Io(format!("HTTP body read error: {e}")))?;

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl HttpBackend for UreqHttpBackend {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        Err(CoreError::Io(format!(
            "blocking HTTP transport (ureq) is unavailable on wasm32 for {} {}",
            req.method, req.url
        )))
    }
}

/// What one HTTP exchange of a plugin request answered, before any redirect is followed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Hop {
    pub status: u16,
    /// Every header line, in order (names in lower case).
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// What one streamed HTTP exchange of a plugin request answered, holding the live body reader.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct StreamedHop {
    pub status: u16,
    /// Every header line, in order.
    pub headers: Vec<(String, String)>,
    pub reader: Box<dyn std::io::Read + Send>,
}

/// Answers for the request's host with the addresses the caller checked, so a second DNS answer
/// cannot move the connection. A configured proxy's own name is resolved normally.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct CheckedAddresses(Vec<std::net::SocketAddr>);

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::resolver::Resolver for CheckedAddresses {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        if let Some(proxy) = config.proxy() {
            if uri.host() == Some(proxy.host()) && uri.port_u16().is_none_or(|p| p == proxy.port()) {
                return ureq::unversioned::resolver::DefaultResolver::default()
                    .resolve(uri, config, timeout);
            }
        }
        let mut out = self.empty();
        for address in self.0.iter().take(16) {
            out.push(*address);
        }
        if out.is_empty() {
            Err(ureq::Error::HostNotFound)
        } else {
            Ok(out)
        }
    }
}

/// Sends one request to `addresses` and returns the answer without following redirects. With
/// `direct`, no proxy is used. A body over `max_body` bytes is an error.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_pinned(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: Duration,
    addresses: Vec<std::net::SocketAddr>,
    direct: bool,
    max_body: u64,
) -> std::result::Result<Hop, ureq::Error> {
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent(concat!("Zinc/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .max_redirects(0);
    if direct {
        config = config.proxy(None);
    }
    let agent = ureq::Agent::with_parts(
        config.build(),
        ureq::unversioned::transport::DefaultConnector::default(),
        CheckedAddresses(addresses),
    );
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let mut response = match body {
        Some(body) => agent.run(request.body(body)?),
        None if matches!(method, "POST" | "PUT" | "PATCH") => {
            let empty: &[u8] = &[];
            agent.run(request.body(empty)?)
        }
        None => agent.run(request.body(())?),
    }?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let body = response
        .body_mut()
        .with_config()
        .limit(max_body)
        .read_to_vec()?;
    Ok(Hop {
        status,
        headers,
        body,
    })
}

/// Sends one request to `addresses` without following redirects and returns the response headers
/// along with a streaming `Read` handle for the body.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_pinned_streamed(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: Duration,
    addresses: Vec<std::net::SocketAddr>,
    direct: bool,
) -> std::result::Result<StreamedHop, ureq::Error> {
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent(concat!("Zinc/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .max_redirects(0);
    if direct {
        config = config.proxy(None);
    }
    let agent = ureq::Agent::with_parts(
        config.build(),
        ureq::unversioned::transport::DefaultConnector::default(),
        CheckedAddresses(addresses),
    );
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = match body {
        Some(body) => agent.run(request.body(body)?),
        None if matches!(method, "POST" | "PUT" | "PATCH") => {
            let empty: &[u8] = &[];
            agent.run(request.body(empty)?)
        }
        None => agent.run(request.body(())?),
    }?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let reader = Box::new(response.into_body().into_reader());
    Ok(StreamedHop {
        status,
        headers,
        reader,
    })
}

/// Auto-detects bibliographic format (`bibtex`, `ris`, `csljson`, `endnote-xml`,
/// `pubmed-nbib`, `mods`, `rdf`, or Zotero `csv`) and parses into Zotero item JSON values.
pub fn import_text_auto(input: &str) -> Result<Vec<Value>> {
    let trimmed = input.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let raw_json = match zn_io::detect::detect_format(trimmed) {
        Some("bibtex") => zn_io::bibtex::parse_bibtex_json(trimmed),
        Some("ris") => zn_io::ris::parse_ris_json(trimmed),
        Some("csljson") => zn_io::csljson::parse_csl_json(trimmed),
        Some("endnote-xml") => zn_io::endnote::parse_endnote_xml_json(trimmed),
        Some("pubmed-nbib") => zn_io::pubmed::parse_nbib_json(trimmed),
        Some("mods") => zn_io::mods::parse_mods_json(trimmed),
        Some("rdf") => zn_io::rdf::parse_zotero_rdf_json(trimmed),
        Some("enw") => zn_io::enw::parse_enw_json(trimmed),
        Some("csv") => zn_io::csv::parse_csv_json(trimmed),
        Some(other) => bail!("unsupported detected import format: {other}"),
        None => {
            if looks_like_csv(trimmed) {
                return parse_zotero_csv(trimmed);
            }
            bail!("could not detect bibliographic format (expected BibTeX, RIS, CSL-JSON, EndNote XML, PubMed NBIB, MODS, RDF, or CSV)");
        }
    };

    let parsed: Value = serde_json::from_str(&raw_json)
        .context("internal error: zn-io returned invalid JSON")?;

    let items = parsed
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if items.is_empty() {
        if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
            if !errors.is_empty() {
                let msgs: Vec<String> = errors
                    .iter()
                    .map(|e| e.as_str().map(str::to_owned).unwrap_or_else(|| e.to_string()))
                    .collect();
                bail!("import failed: {}", msgs.join("; "));
            }
        }
    }

    Ok(items)
}

/// Exports Zotero item JSON values to `bibtex`, `biblatex`, `ris`, `csljson`, `csv`,
/// `endnote` (EndNote XML), `mods`, or `rdf`.
///
/// Accepts either `ExportItemInput`-shaped objects (`{"data": {...}, "tags": [...], "notes": [...]}`)
/// or bare Zotero item data objects (`{"itemType": "journalArticle", "title": "..."}`).
pub fn export_items(items: &[Value], format: &str) -> Result<String> {
    let normalized_format = match format.trim().to_ascii_lowercase().as_str() {
        "bibtex" | "bib" => "bibtex",
        "biblatex" => "biblatex",
        "ris" => "ris",
        "csljson" | "csl-json" | "csl" | "json" => "csljson",
        "csv" => "csv",
        "mods" => "mods",
        "rdf" | "zotero-rdf" => "rdf",
        "endnote" | "endnote-xml" | "enw" => "endnote",
        other => bail!(
            "unsupported export format '{other}' (expected bibtex, biblatex, ris, csljson, csv, endnote, mods, or rdf)"
        ),
    };

    let wrapped: Vec<Value> = items.iter().map(normalize_export_item).collect();
    if normalized_format == "endnote" {
        return Ok(export_endnote_xml(&wrapped));
    }

    let items_json = serde_json::to_string(&wrapped)
        .context("failed to serialize items for export")?;
    zn_io::export::export_items_json(normalized_format, &items_json, None)
        .map_err(|e| anyhow::anyhow!("export ({normalized_format}) failed: {e}"))
}

/// Resolves a DOI, arXiv ID, PMID, PMCID, or ISBN online via Crossref, arXiv, PubMed,
/// Europe PMC, Open Library / Google Books, and OpenAlex (fallback), returning Zotero item JSON.
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_identifier_online(identifier: &str) -> Result<Value> {
    let parsed = parse_identifiers(identifier);
    let first = parsed.ids.first().with_context(|| {
        format!("could not recognize identifier '{identifier}' as DOI, arXiv, PMID, PMCID, or ISBN")
    })?;

    let http = UreqHttpBackend::default();
    let opts = NetOptions {
        timeout_ms: DEFAULT_HTTP_TIMEOUT_SECS * 1000,
        retries: 2,
        backoff_ms: 400,
    };

    if let Ok(Some(item_map)) = fetch_by_identifier(&http, first, None, &opts) {
        return Ok(Value::Object(item_map));
    }

    // Fallback to OpenAlex for DOIs when Crossref misses or returns no record.
    if first.kind == IdKind::Doi {
        if let Some(oa_item) = fetch_openalex_doi(&http, &first.id, opts.timeout_ms)? {
            return Ok(Value::Object(oa_item));
        }
    }

    bail!("no metadata found online for {} ({})", format!("{:?}", first.kind).to_ascii_lowercase(), first.id)
}

/// WebAssembly counterpart for [`resolve_identifier_online`].
/// Blocking outbound HTTP requests via `ureq` are unavailable in browser WebAssembly.
#[cfg(target_arch = "wasm32")]
pub fn resolve_identifier_online(identifier: &str) -> Result<Value> {
    bail!("online identifier resolution is unavailable in browser WebAssembly ('{identifier}')")
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_openalex_doi(
    http: &dyn HttpBackend,
    doi: &str,
    timeout_ms: u64,
) -> Result<Option<Map<String, Value>>> {
    let encoded = encode_uri_component(doi);
    let url = format!("https://api.openalex.org/works/https://doi.org/{encoded}");
    let mut headers = BTreeMap::new();
    headers.insert("Accept".to_owned(), "application/json".to_owned());
    let resp = http
        .send(HttpRequest {
            method: "GET".to_owned(),
            url,
            headers,
            body: None,
            timeout_ms: Some(timeout_ms),
        })
        .map_err(|e| anyhow::anyhow!("OpenAlex request failed: {e}"))?;

    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status < 200 || resp.status >= 300 {
        bail!("OpenAlex returned HTTP {}", resp.status);
    }

    let work: Value = serde_json::from_slice(&resp.body)
        .context("failed to parse OpenAlex work JSON")?;
    Ok(Some(openalex_work_to_zotero_item(&work, doi)))
}

#[cfg(not(target_arch = "wasm32"))]
fn openalex_work_to_zotero_item(work: &Value, doi: &str) -> Map<String, Value> {
    let mut item = Map::new();
    let item_type = match work.get("type").and_then(Value::as_str).unwrap_or("") {
        "book" | "monograph" => "book",
        "book-chapter" => "bookSection",
        "proceedings-article" => "conferencePaper",
        "dissertation" => "thesis",
        "report" => "report",
        "preprint" => "preprint",
        "dataset" => "dataset",
        _ => "journalArticle",
    };
    item.insert("itemType".to_owned(), json!(item_type));

    if let Some(title) = work
        .get("display_name")
        .or_else(|| work.get("title"))
        .and_then(Value::as_str)
    {
        if !title.is_empty() {
            item.insert("title".to_owned(), json!(title));
        }
    }

    let mut creators = Vec::new();
    if let Some(authorships) = work.get("authorships").and_then(Value::as_array) {
        for auth in authorships {
            if let Some(name) = auth
                .pointer("/author/display_name")
                .and_then(Value::as_str)
            {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some((first, last)) = trimmed.rsplit_once(' ') {
                    creators.push(json!({
                        "creatorType": "author",
                        "firstName": first.trim(),
                        "lastName": last.trim(),
                    }));
                } else {
                    creators.push(json!({
                        "creatorType": "author",
                        "name": trimmed,
                    }));
                }
            }
        }
    }
    if !creators.is_empty() {
        item.insert("creators".to_owned(), Value::Array(creators));
    }

    if let Some(date) = work.get("publication_date").and_then(Value::as_str) {
        item.insert("date".to_owned(), json!(date));
    } else if let Some(year) = work.get("publication_year").and_then(Value::as_i64) {
        item.insert("date".to_owned(), json!(year.to_string()));
    }

    if let Some(venue) = work
        .pointer("/primary_location/source/display_name")
        .and_then(Value::as_str)
    {
        if !venue.is_empty() {
            item.insert("publicationTitle".to_owned(), json!(venue));
        }
    }

    if let Some(biblio) = work.get("biblio").and_then(Value::as_object) {
        if let Some(vol) = biblio.get("volume").and_then(Value::as_str) {
            if !vol.is_empty() {
                item.insert("volume".to_owned(), json!(vol));
            }
        }
        if let Some(issue) = biblio.get("issue").and_then(Value::as_str) {
            if !issue.is_empty() {
                item.insert("issue".to_owned(), json!(issue));
            }
        }
        let fp = biblio.get("first_page").and_then(Value::as_str).unwrap_or("");
        let lp = biblio.get("last_page").and_then(Value::as_str).unwrap_or("");
        if !fp.is_empty() && !lp.is_empty() {
            item.insert("pages".to_owned(), json!(format!("{fp}\u{2013}{lp}")));
        } else if !fp.is_empty() {
            item.insert("pages".to_owned(), json!(fp));
        }
    }

    item.insert("DOI".to_owned(), json!(doi));
    if let Some(url) = work
        .pointer("/primary_location/landing_page_url")
        .or_else(|| work.get("id"))
        .and_then(Value::as_str)
    {
        item.insert("url".to_owned(), json!(url));
    }

    if let Some(abs) = zn_connector::references::sources::reconstruct_abstract(
        work.get("abstract_inverted_index"),
    ) {
        if !abs.is_empty() {
            item.insert("abstractNote".to_owned(), json!(abs));
        }
    }

    item
}

fn normalize_export_item(v: &Value) -> Value {
    if let Some(obj) = v.as_object() {
        if obj.get("data").is_some_and(Value::is_object) {
            return v.clone();
        }
        // Bare item data map: lift into ExportItemInput shape (`{ data, tags, notes }`).
        let mut data = obj.clone();
        let tags: Vec<String> = data
            .remove("tags")
            .and_then(|t| t.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|e| {
                        e.as_str()
                            .map(str::to_owned)
                            .or_else(|| e.get("tag").and_then(Value::as_str).map(str::to_owned))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let notes: Vec<String> = data
            .remove("notes")
            .and_then(|n| n.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|e| e.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        return json!({
            "data": Value::Object(data),
            "tags": tags,
            "notes": notes,
        });
    }
    json!({ "data": {}, "tags": [], "notes": [] })
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn zotero_type_to_endnote(item_type: &str) -> (&'static str, &'static str) {
    match item_type {
        "journalArticle" => ("17", "Journal Article"),
        "book" => ("6", "Book"),
        "bookSection" => ("5", "Book Section"),
        "conferencePaper" => ("10", "Conference Paper"),
        "thesis" => ("32", "Thesis"),
        "report" => ("27", "Report"),
        "webpage" => ("12", "Web Page"),
        "magazineArticle" => ("19", "Magazine Article"),
        "newspaperArticle" => ("23", "Newspaper Article"),
        "patent" => ("25", "Patent"),
        "computerProgram" => ("9", "Computer Program"),
        "manuscript" => ("36", "Manuscript"),
        "dataset" => ("59", "Dataset"),
        "blogPost" => ("56", "Blog"),
        _ => ("13", "Generic"),
    }
}

fn export_endnote_xml(wrapped_items: &[Value]) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xml><records>\n");
    for item in wrapped_items {
        let Some(d) = item.get("data").and_then(Value::as_object) else {
            continue;
        };
        let item_type = d
            .get("itemType")
            .and_then(Value::as_str)
            .unwrap_or("journalArticle");
        let (type_num, type_name) = zotero_type_to_endnote(item_type);
        xml.push_str("  <record>\n");
        xml.push_str(&format!(
            "    <ref-type name=\"{type_name}\">{type_num}</ref-type>\n"
        ));

        if let Some(creators) = d.get("creators").and_then(Value::as_array) {
            if !creators.is_empty() {
                xml.push_str("    <contributors><authors>\n");
                for c in creators {
                    let name = if let Some(single) = c.get("name").and_then(Value::as_str) {
                        single.to_owned()
                    } else {
                        let last = c.get("lastName").and_then(Value::as_str).unwrap_or("");
                        let first = c.get("firstName").and_then(Value::as_str).unwrap_or("");
                        if first.is_empty() {
                            last.to_owned()
                        } else {
                            format!("{last}, {first}")
                        }
                    };
                    if !name.trim().is_empty() {
                        xml.push_str(&format!("      <author>{}</author>\n", xml_escape(name.trim())));
                    }
                }
                xml.push_str("    </authors></contributors>\n");
            }
        }

        let title = d.get("title").and_then(Value::as_str).unwrap_or("");
        let secondary = d
            .get("publicationTitle")
            .or_else(|| d.get("bookTitle"))
            .or_else(|| d.get("proceedingsTitle"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !title.is_empty() || !secondary.is_empty() {
            xml.push_str("    <titles>\n");
            if !title.is_empty() {
                xml.push_str(&format!("      <title>{}</title>\n", xml_escape(title)));
            }
            if !secondary.is_empty() {
                xml.push_str(&format!(
                    "      <secondary-title>{}</secondary-title>\n",
                    xml_escape(secondary)
                ));
            }
            xml.push_str("    </titles>\n");
        }

        if let Some(pages) = d.get("pages").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("    <pages>{}</pages>\n", xml_escape(pages)));
        }
        if let Some(vol) = d.get("volume").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("    <volume>{}</volume>\n", xml_escape(vol)));
        }
        if let Some(num) = d
            .get("issue")
            .or_else(|| d.get("number"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            xml.push_str(&format!("    <number>{}</number>\n", xml_escape(num)));
        }
        if let Some(date) = d.get("date").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let year: String = date.chars().take(4).collect();
            xml.push_str("    <dates>\n");
            if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) {
                xml.push_str(&format!("      <year>{year}</year>\n"));
            }
            xml.push_str(&format!("      <pub-dates><date>{}</date></pub-dates>\n", xml_escape(date)));
            xml.push_str("    </dates>\n");
        }
        if let Some(pub_name) = d.get("publisher").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("    <publisher>{}</publisher>\n", xml_escape(pub_name)));
        }
        if let Some(doi) = d.get("DOI").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            xml.push_str(&format!(
                "    <electronic-resource-num>{}</electronic-resource-num>\n",
                xml_escape(doi)
            ));
        }
        if let Some(abs) = d.get("abstractNote").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("    <abstract>{}</abstract>\n", xml_escape(abs)));
        }
        if let Some(url) = d.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            xml.push_str(&format!(
                "    <urls><related-urls><url>{}</url></related-urls></urls>\n",
                xml_escape(url)
            ));
        }
        if let Some(tags) = item.get("tags").and_then(Value::as_array) {
            if !tags.is_empty() {
                xml.push_str("    <keywords>\n");
                for t in tags {
                    if let Some(s) = t.as_str().filter(|s| !s.is_empty()) {
                        xml.push_str(&format!("      <keyword>{}</keyword>\n", xml_escape(s)));
                    }
                }
                xml.push_str("    </keywords>\n");
            }
        }
        xml.push_str("  </record>\n");
    }
    xml.push_str("</records></xml>\n");
    xml
}

fn looks_like_csv(input: &str) -> bool {
    let Some(first_line) = input.lines().next() else {
        return false;
    };
    let lower = first_line.to_ascii_lowercase();
    lower.contains(',')
        && (lower.contains("title")
            || lower.contains("item type")
            || lower.contains("author")
            || lower.contains("doi"))
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' && cur.is_empty() {
            in_quotes = true;
        } else if ch == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}

fn parse_zotero_csv(input: &str) -> Result<Vec<Value>> {
    let mut lines = input.lines().filter(|l| !l.trim().is_empty());
    let header_line = lines.next().context("empty CSV input")?;
    let headers: Vec<String> = parse_csv_line(header_line)
        .into_iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();

    let mut out = Vec::new();
    for line in lines {
        let cols = parse_csv_line(line);
        let mut data = Map::new();
        let mut tags = Vec::new();
        data.insert("itemType".to_owned(), json!("journalArticle"));

        for (idx, val) in cols.into_iter().enumerate() {
            let v = val.trim();
            if v.is_empty() {
                continue;
            }
            let Some(h) = headers.get(idx) else { continue };
            match h.as_str() {
                "item type" => {
                    data.insert("itemType".to_owned(), json!(v));
                }
                "title" => {
                    data.insert("title".to_owned(), json!(v));
                }
                "publication title" => {
                    data.insert("publicationTitle".to_owned(), json!(v));
                }
                "publication year" if !data.contains_key("date") => {
                    data.insert("date".to_owned(), json!(v));
                }
                "date" => {
                    data.insert("date".to_owned(), json!(v));
                }
                "doi" => {
                    data.insert("DOI".to_owned(), json!(v));
                }
                "isbn" => {
                    data.insert("ISBN".to_owned(), json!(v));
                }
                "issn" => {
                    data.insert("ISSN".to_owned(), json!(v));
                }
                "url" => {
                    data.insert("url".to_owned(), json!(v));
                }
                "pages" => {
                    data.insert("pages".to_owned(), json!(v));
                }
                "volume" => {
                    data.insert("volume".to_owned(), json!(v));
                }
                "issue" => {
                    data.insert("issue".to_owned(), json!(v));
                }
                "publisher" => {
                    data.insert("publisher".to_owned(), json!(v));
                }
                "abstract note" => {
                    data.insert("abstractNote".to_owned(), json!(v));
                }
                "author" => {
                    let creators: Vec<Value> = v
                        .split(';')
                        .filter_map(|a| {
                            let a = a.trim();
                            if a.is_empty() {
                                return None;
                            }
                            if let Some((last, first)) = a.split_once(',') {
                                Some(json!({
                                    "creatorType": "author",
                                    "lastName": last.trim(),
                                    "firstName": first.trim(),
                                }))
                            } else {
                                Some(json!({
                                    "creatorType": "author",
                                    "name": a,
                                }))
                            }
                        })
                        .collect();
                    if !creators.is_empty() {
                        data.insert("creators".to_owned(), Value::Array(creators));
                    }
                }
                "manual tags" | "automatic tags" => {
                    for t in v.split(';').map(str::trim).filter(|t| !t.is_empty()) {
                        tags.push(json!({ "tag": t }));
                    }
                }
                _ => {}
            }
        }
        if !tags.is_empty() {
            data.insert("tags".to_owned(), Value::Array(tags));
        }
        out.push(json!({ "data": Value::Object(data), "notes": [] }));
    }
    Ok(out)
}
