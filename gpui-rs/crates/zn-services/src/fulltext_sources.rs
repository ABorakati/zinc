//! Open-access resolver preferences and source adapters.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_base::traits::HttpBackend;
use zn_base::util::netguard::ParsedUrl;
use zn_connector::references::ids::normalize_doi;

use crate::fulltext_finder::FullTextMatch;
use crate::http_client::percent_encode;

pub use zn_connector::fulltext::host::InstitutionSettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullTextSource {
    OpenAlex,
    EuropePmc,
    BioRxiv,
    PubMedCentral,
    Arxiv,
    Unpaywall,
    SemanticScholar,
    Core,
    ItemPage,
}

impl FullTextSource {
    const ALL: [Self; 9] = [
        // Relative order of the open-access source labels in the legacy full-text host.
        Self::OpenAlex,
        Self::EuropePmc,
        Self::BioRxiv,
        Self::PubMedCentral,
        Self::Arxiv,
        Self::Unpaywall,
        Self::SemanticScholar,
        Self::Core,
        Self::ItemPage,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::OpenAlex => "openalex",
            Self::EuropePmc => "europepmc",
            Self::BioRxiv => "biorxiv",
            Self::PubMedCentral => "pmc",
            Self::Arxiv => "arxiv",
            Self::Unpaywall => "unpaywall",
            Self::SemanticScholar => "semantic_scholar",
            Self::Core => "core",
            Self::ItemPage => "landing_page",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAlex => "OpenAlex",
            Self::EuropePmc => "Europe PMC",
            Self::BioRxiv => "bioRxiv and medRxiv",
            Self::PubMedCentral => "PubMed Central",
            Self::Arxiv => "arXiv",
            Self::Unpaywall => "Unpaywall",
            Self::SemanticScholar => "Semantic Scholar",
            Self::Core => "CORE",
            Self::ItemPage => "Item page",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FullTextSettings {
    pub order: Vec<FullTextSource>,
    pub disabled: Vec<FullTextSource>,
    pub unpaywall_email: String,
    pub semantic_scholar_key: String,
    pub core_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub institution: Option<InstitutionSettings>,
}

impl Default for FullTextSettings {
    fn default() -> Self {
        Self {
            order: FullTextSource::ALL.to_vec(),
            disabled: Vec::new(),
            unpaywall_email: String::new(),
            semantic_scholar_key: String::new(),
            core_key: String::new(),
            institution: None,
        }
    }
}

pub(crate) fn is_configured_institution(inst: &InstitutionSettings) -> bool {
    let has_text = |opt: Option<&String>| opt.is_some_and(|s| !s.trim().is_empty());
    inst.id.as_deref() != Some("none")
        && (has_text(inst.openathens_domain.as_ref())
            || has_text(inst.shibboleth_entity_id.as_ref())
            || has_text(inst.proxy_prefix.as_ref()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstitutionSearchHit {
    pub id: Option<String>,
    pub name: String,
    pub openathens_domain: Option<String>,
    pub shibboleth_entity_id: Option<String>,
    pub proxy_prefix: Option<String>,
    pub methods: Vec<String>,
    pub source: &'static str,
}

impl InstitutionSearchHit {
    pub fn into_settings(self) -> InstitutionSettings {
        InstitutionSettings {
            id: self.id,
            name: self.name,
            realm: None,
            openathens_domain: self.openathens_domain,
            shibboleth_entity_id: self.shibboleth_entity_id,
            proxy_prefix: self.proxy_prefix,
            login_mode: None,
        }
    }
}

pub fn search_institutions(query: &str, online: bool) -> Vec<InstitutionSearchHit> {
    let trimmed = query.trim();
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut hits: Vec<InstitutionSearchHit> =
        zn_connector::fulltext::host::search_presets(trimmed)
            .into_iter()
            .map(|preset| InstitutionSearchHit {
                id: Some(preset.id),
                name: preset.name,
                openathens_domain: preset.openathens_domain,
                shibboleth_entity_id: preset.shibboleth_entity_id,
                proxy_prefix: preset.proxy_prefix,
                methods: preset
                    .methods
                    .into_iter()
                    .map(|m| m.as_str().to_owned())
                    .collect(),
                source: "preset",
            })
            .collect();

    #[cfg(not(target_arch = "wasm32"))]
    if online && trimmed.chars().count() >= 3 {
        let http = crate::http_client::UreqHttpBackend::new(4, std::time::Duration::from_secs(3));
        let url = format!(
            "https://md.seamlessaccess.org/entities/?q={}",
            percent_encode(trimmed)
        );
        let request = zn_base::traits::HttpRequest {
            method: "GET".to_owned(),
            url,
            headers: std::collections::BTreeMap::from([(
                "Accept".to_owned(),
                "application/json".to_owned(),
            )]),
            body: None,
            timeout_ms: Some(3_000),
        };
        if let Ok(response) = http.send(request)
            && (200..300).contains(&response.status)
            && let Ok(json) = serde_json::from_slice::<Value>(&response.body)
        {
            let mut seen: std::collections::HashSet<String> = hits
                .iter()
                .filter_map(|h| h.shibboleth_entity_id.as_deref())
                .map(|s| s.to_ascii_lowercase())
                .collect();
            for fed in zn_connector::fulltext::host::parse_federation_search(&json) {
                let key = fed.shibboleth_entity_id.to_ascii_lowercase();
                if seen.insert(key) {
                    hits.push(InstitutionSearchHit {
                        id: None,
                        name: fed.name,
                        openathens_domain: None,
                        shibboleth_entity_id: Some(fed.shibboleth_entity_id),
                        proxy_prefix: None,
                        methods: vec!["saml".to_owned()],
                        source: "federation",
                    });
                }
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    let _ = online;

    hits
}

impl FullTextSettings {
    /// Read the open-access credentials written by previous Zinc versions.
    pub fn load_legacy(fs: &dyn zn_base::traits::FsBackend, directory: &str) -> Self {
        let legacy = zn_connector::fulltext::host::load_settings_with(fs, directory);
        let institution = legacy.institution.filter(is_configured_institution);
        Self {
            unpaywall_email: legacy.unpaywall_email.unwrap_or_default(),
            semantic_scholar_key: legacy.semantic_scholar_key.unwrap_or_default(),
            core_key: legacy.core_key.unwrap_or_default(),
            institution,
            ..Self::default()
        }
    }

    /// Returns the configured institution only when it is active and has at least one access method.
    pub fn configured_institution(&self) -> Option<&InstitutionSettings> {
        self.institution
            .as_ref()
            .filter(|inst| is_configured_institution(inst))
    }

    /// Preserve the user's order and append any sources added by a newer version.
    pub fn ordered_sources(&self) -> Vec<FullTextSource> {
        let mut order = Vec::with_capacity(FullTextSource::ALL.len());
        for source in self.order.iter().copied().chain(FullTextSource::ALL) {
            if !order.contains(&source) {
                order.push(source);
            }
        }
        order
    }
}

fn json(http: &dyn HttpBackend, url: String, credential: Option<(&str, String)>) -> Option<Value> {
    let mut headers =
        std::collections::BTreeMap::from([("Accept".to_owned(), "application/json".to_owned())]);
    if let Some((name, value)) = credential {
        headers.insert(name.to_owned(), value);
    }
    let response = http
        .send(zn_base::traits::HttpRequest {
            method: "GET".to_owned(),
            url,
            headers,
            body: None,
            timeout_ms: Some(10_000),
        })
        .ok()?;
    if response.status != 200 {
        return None;
    }
    serde_json::from_slice(&response.body).ok()
}

fn pmcid(raw: &str) -> Option<String> {
    if !raw.get(..3)?.eq_ignore_ascii_case("PMC") {
        return None;
    }
    let id = raw.get(3..)?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| format!("PMC{id}"))
}

fn article_id(url: Option<&ParsedUrl>, host: &str, prefix: &str) -> Option<String> {
    let url = url.filter(|url| url.hostname.eq_ignore_ascii_case(host))?;
    let id = url.path.strip_prefix(prefix)?.split('/').next()?;
    (!id.is_empty()).then(|| id.to_owned())
}

fn europe_pmc(http: &dyn HttpBackend, doi: Option<&str>, title: &str) -> Option<Vec<String>> {
    let (field, value) = match doi {
        Some(doi) => ("DOI", doi),
        None if !title.trim().is_empty() => ("TITLE", title.trim()),
        None => return None,
    };
    let query = percent_encode(&format!(r#"{field}:"{}""#, value.replace('"', " ")));
    let data = json(
        http,
        format!(
            "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query={query}&format=json&resultType=core&pageSize=5"
        ),
        None,
    )?;
    let mut urls = Vec::new();
    for record in data.pointer("/resultList/result")?.as_array()? {
        let matches = match doi {
            Some(doi) => record["doi"].as_str().and_then(normalize_doi).as_deref() == Some(doi),
            None => equal_titles(record["title"].as_str().unwrap_or(""), title),
        };
        if !matches {
            continue;
        }
        if let Some(links) = record
            .pointer("/fullTextUrlList/fullTextUrl")
            .and_then(Value::as_array)
        {
            urls.extend(links.iter().filter_map(|link| {
                (link["documentStyle"].as_str()?.eq_ignore_ascii_case("pdf")
                    && link["availabilityCode"]
                        .as_str()?
                        .eq_ignore_ascii_case("OA"))
                .then(|| link["url"].as_str().map(str::to_owned))
                .flatten()
            }));
        }
        if record["isOpenAccess"].as_str() == Some("Y")
            && let Some(id) = record["pmcid"].as_str().and_then(pmcid)
        {
            urls.push(format!("https://europepmc.org/articles/{id}?pdf=render"));
        }
    }
    Some(urls)
}

fn equal_titles(left: &str, right: &str) -> bool {
    let words = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    words(left) == words(right)
}

fn preprint(
    http: &dyn HttpBackend,
    doi: Option<&str>,
    page: Option<&ParsedUrl>,
) -> Option<Vec<String>> {
    let from_page = page
        .filter(|url| {
            matches!(
                url.hostname.as_str(),
                "www.biorxiv.org" | "biorxiv.org" | "www.medrxiv.org" | "medrxiv.org"
            )
        })
        .and_then(|url| url.path.strip_prefix("/content/"))
        .and_then(|path| {
            let path = path.trim_end_matches('/');
            let path = path
                .strip_suffix(".full.pdf")
                .or_else(|| path.strip_suffix(".full"))
                .or_else(|| path.strip_suffix(".abstract"))
                .unwrap_or(path);
            let path = match path.rsplit_once('v') {
                Some((base, version))
                    if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    base
                }
                _ => path,
            };
            normalize_doi(path)
        });
    let doi = doi
        .filter(|doi| doi.starts_with("10.1101/"))
        .or(from_page.as_deref())?;
    if !doi.starts_with("10.1101/") {
        return None;
    }
    let preferred =
        if page.is_some_and(|u| u.hostname == "www.medrxiv.org" || u.hostname == "medrxiv.org") {
            ["medrxiv", "biorxiv"]
        } else {
            ["biorxiv", "medrxiv"]
        };
    let path = doi_path(doi);
    let mut urls = Vec::new();
    for server in preferred {
        if let Some(data) = json(
            http,
            format!("https://api.biorxiv.org/details/{server}/{path}"),
            None,
        ) && let Some(rows) = data["collection"].as_array()
            && let Some(version) = rows
                .iter()
                .filter_map(|row| {
                    let found = row["doi"].as_str().and_then(normalize_doi)?;
                    (found == doi)
                        .then(|| row["version"].as_str()?.parse::<u32>().ok())
                        .flatten()
                })
                .max()
        {
            urls.push(format!(
                "https://www.{server}.org/content/{path}v{version}.full.pdf"
            ));
            urls.push(format!("https://www.{server}.org/content/{path}.full.pdf"));
            return Some(urls);
        }
    }
    Some(
        preferred
            .into_iter()
            .map(|server| format!("https://www.{server}.org/content/{path}.full.pdf"))
            .collect(),
    )
}

pub(crate) fn doi_path(doi: &str) -> String {
    doi.split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn pubmed_central(
    http: &dyn HttpBackend,
    doi: Option<&str>,
    page: Option<&ParsedUrl>,
) -> Option<Vec<String>> {
    let id = article_id(page, "pmc.ncbi.nlm.nih.gov", "/articles/")
        .or_else(|| article_id(page, "www.ncbi.nlm.nih.gov", "/pmc/articles/"))
        .as_deref()
        .and_then(pmcid)
        .or_else(|| {
            let doi = doi?;
            let data = json(
                http,
                format!(
                    "https://pmc.ncbi.nlm.nih.gov/tools/idconv/api/v1/articles/?ids={}&format=json",
                    percent_encode(doi)
                ),
                None,
            )?;
            data["records"].as_array()?.iter().find_map(|row| {
                let found = row["doi"].as_str().and_then(normalize_doi)?;
                (found == doi)
                    .then(|| row["pmcid"].as_str().and_then(pmcid))
                    .flatten()
            })
        })?;
    Some(vec![format!(
        "https://pmc.ncbi.nlm.nih.gov/articles/{id}/pdf/"
    )])
}

fn arxiv(doi: Option<&str>, page: Option<&ParsedUrl>) -> Option<Vec<String>> {
    let id = doi
        .and_then(|doi| doi.strip_prefix("10.48550/arxiv."))
        .or_else(|| {
            let page = page.filter(|url| {
                matches!(
                    url.hostname.as_str(),
                    "arxiv.org" | "www.arxiv.org" | "export.arxiv.org"
                )
            })?;
            page.path
                .strip_prefix("/abs/")
                .or_else(|| page.path.strip_prefix("/pdf/"))
        })?;
    let id = id.strip_suffix(".pdf").unwrap_or(id);
    let (archive, number) = id.rsplit_once('/').unwrap_or(("", id));
    if !archive
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        || !number.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || !number
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'v'))
    {
        return None;
    }
    Some(vec![format!("https://arxiv.org/pdf/{id}")])
}

fn semantic_scholar(http: &dyn HttpBackend, doi: &str, key: &str) -> Option<Vec<String>> {
    let credential = (!key.is_empty()).then(|| ("x-api-key", key.to_owned()));
    let data = json(
        http,
        format!(
            "https://api.semanticscholar.org/graph/v1/paper/DOI:{}?fields=openAccessPdf",
            percent_encode(doi)
        ),
        credential,
    )?;
    Some(vec![
        data.pointer("/openAccessPdf/url")?.as_str()?.to_owned(),
    ])
}

fn core(http: &dyn HttpBackend, doi: &str, key: &str) -> Option<Vec<String>> {
    let credential = (!key.is_empty()).then(|| ("Authorization", format!("Bearer {key}")));
    let query = percent_encode(&format!(r#"doi:"{}""#, doi.replace('"', " ")));
    let data = json(
        http,
        format!("https://api.core.ac.uk/v3/search/works?q={query}&limit=5"),
        credential,
    )?;
    Some(
        data["results"]
            .as_array()?
            .iter()
            .filter_map(|row| {
                let found = row["doi"].as_str().and_then(normalize_doi)?;
                (found == doi)
                    .then(|| row["downloadUrl"].as_str().map(str::to_owned))
                    .flatten()
            })
            .collect(),
    )
}

pub(crate) fn query(
    source: FullTextSource,
    http: &dyn HttpBackend,
    settings: &FullTextSettings,
    doi: Option<&str>,
    title: &str,
    item_url: Option<&str>,
) -> Option<FullTextMatch> {
    use FullTextSource::*;
    let page = item_url.and_then(|url| ParsedUrl::parse(url).ok());
    let candidates = match source {
        EuropePmc => europe_pmc(http, doi, title),
        BioRxiv => preprint(http, doi, page.as_ref()),
        PubMedCentral => pubmed_central(http, doi, page.as_ref()),
        Arxiv => arxiv(doi, page.as_ref()),
        SemanticScholar => semantic_scholar(http, doi?, settings.semantic_scholar_key.trim()),
        Core => core(http, doi?, settings.core_key.trim()),
        OpenAlex | Unpaywall | ItemPage => None,
    }?;
    Some(FullTextMatch {
        pdf_url: candidates.first().cloned(),
        source: source.id().to_owned(),
        landing_url: None,
        candidates,
        message: format!("Found PDF candidates via {}", source.label()),
    })
}

/// Public-only requests for open-access lookups. Keep redirects manual so every destination
/// passes the same checks before a connection, and keep API keys on their original origin.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PublicFullTextHttp(crate::http_client::UreqHttpBackend);

#[cfg(not(target_arch = "wasm32"))]
impl PublicFullTextHttp {
    pub(crate) fn new() -> Self {
        Self(crate::http_client::UreqHttpBackend::new(
            0,
            std::time::Duration::from_secs(15),
        ))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpBackend for PublicFullTextHttp {
    fn send(
        &self,
        request: zn_base::traits::HttpRequest,
    ) -> zn_base::error::CoreResult<zn_base::traits::HttpResponse> {
        use zn_base::util::netguard::SystemResolver;
        send_public_request(request, &SystemResolver::default(), &self.0)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn send_public_request(
    mut request: zn_base::traits::HttpRequest,
    resolver: &dyn zn_base::util::netguard::NetResolver,
    http: &dyn HttpBackend,
) -> zn_base::error::CoreResult<zn_base::traits::HttpResponse> {
    use zn_base::error::CoreError;
    use zn_base::util::netguard::{is_private_host, resolve_public};

    let invalid = || CoreError::InvalidInput("Unsafe full-text URL".to_owned());
    let mut url = ParsedUrl::parse(&request.url).map_err(|_| invalid())?;
    for _ in 0..=8 {
        if !matches!(url.scheme.as_str(), "https" | "http")
            || url.userinfo.is_some()
            || is_private_host(&url.hostname)
        {
            return Err(invalid());
        }
        resolve_public(&url.hostname, resolver).map_err(CoreError::from)?;
        request.url = url.href();
        let mut response = http.send(request.clone())?;
        let redirect = matches!(response.status, 301 | 302 | 303 | 307 | 308);
        if redirect && let Some(location) = response.headers.get("location") {
            let next = url.resolve(location).map_err(|_| invalid())?;
            // Drop every header other than Accept before following a cross-origin redirect.
            if next.origin() != url.origin() {
                request
                    .headers
                    .retain(|name, _| name.eq_ignore_ascii_case("accept"));
            }
            url = next;
            continue;
        }
        response
            .headers
            .insert("x-zinc-final-url".to_owned(), url.href());
        return Ok(response);
    }
    Err(CoreError::Io("Too many full-text redirects".to_owned()))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::time::Duration;

    use tiny_http::{Response, Server};
    use zn_base::error::{CoreError, CoreResult};
    use zn_base::traits::{HttpRequest, HttpResponse};

    use super::*;
    use crate::fulltext_finder::download_open_access_pdf_with;
    use crate::http_client::UreqHttpBackend;

    const DOI: &str = "10.1234/example";
    const PDF: &str = "%PDF-1.4\n%%EOF\n";

    struct LocalHttp {
        address: String,
        http: UreqHttpBackend,
    }

    impl HttpBackend for LocalHttp {
        fn send(&self, mut request: HttpRequest) -> CoreResult<HttpResponse> {
            // Keep the request URL as written: parsing it would normalise the path.
            let Some((_, rest)) = request.url.split_once("://") else {
                return Err(CoreError::InvalidInput(format!(
                    "missing scheme in URL: {}",
                    request.url
                )));
            };
            request.url = format!("http://{}/{}", self.address, rest);
            self.http.send(request)
        }
    }

    struct Reply {
        path: &'static str,
        body: &'static str,
    }

    fn fixture(
        replies: Vec<Reply>,
        settings: &FullTextSettings,
        doi: Option<&str>,
        page: Option<&str>,
    ) -> (FullTextMatch, Option<Vec<u8>>) {
        let server = Server::http("127.0.0.1:0").unwrap();
        let address = server.server_addr().to_ip().unwrap().to_string();
        let worker = std::thread::spawn(move || {
            for Reply { path, body } in replies {
                let request = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert!(
                    request.url().starts_with(path),
                    "expected {path}, got {}",
                    request.url()
                );
                request
                    .respond(Response::from_data(body.as_bytes().to_vec()))
                    .unwrap();
            }
        });
        let http = LocalHttp {
            address,
            http: UreqHttpBackend::new(0, Duration::from_secs(2)),
        };
        let result = download_open_access_pdf_with(&http, settings, doi, "Example paper", page);
        worker.join().unwrap();
        result
    }

    fn one_source(
        source: FullTextSource,
        doi: Option<&str>,
        page: Option<&str>,
        replies: Vec<Reply>,
        pdf_path: &'static str,
    ) {
        let settings = FullTextSettings {
            disabled: FullTextSource::ALL
                .into_iter()
                .filter(|other| *other != source)
                .collect(),
            unpaywall_email: "reader@example.org".to_owned(),
            ..Default::default()
        };
        let mut replies = replies;
        replies.push(Reply {
            path: pdf_path,
            body: PDF,
        });
        let (matched, bytes) = fixture(replies, &settings, doi, page);
        assert!(matched.pdf_url.is_some());
        assert_eq!(matched.source, source.id());
        assert_eq!(bytes.as_deref(), Some(PDF.as_bytes()));
    }

    #[test]
    fn europe_pmc_uses_open_pdf_for_matching_record() {
        one_source(
            FullTextSource::EuropePmc,
            Some(DOI),
            None,
            vec![Reply {
                path: "/www.ebi.ac.uk/europepmc/webservices/rest/search?query=DOI",
                body: r#"{"resultList":{"result":[
                {"doi":"10.1234/unrelated","pmcid":"PMC999","isOpenAccess":"Y"},
                {"doi":"10.1234/example","fullTextUrlList":{"fullTextUrl":[
                    {"documentStyle":"pdf","availabilityCode":"Subscription","url":"https://other.example/closed.pdf"},
                    {"documentStyle":"pdf","availabilityCode":"OA","url":"https://papers.example/open.pdf"}]}}]}}"#,
            }],
            "/papers.example/open.pdf",
        );
    }

    #[test]
    fn biorxiv_chooses_latest_version() {
        one_source(
            FullTextSource::BioRxiv,
            Some("10.1101/2024.01.02.123456"),
            None,
            vec![Reply {
                path: "/api.biorxiv.org/details/biorxiv/10.1101/2024.01.02.123456",
                body: r#"{"messages":[{"status":"ok"}],"collection":[
                {"doi":"10.1101/2024.01.02.123456","version":"2"},
                {"doi":"10.1101/2024.01.02.123456","version":"10"}]}"#,
            }],
            "/www.biorxiv.org/content/10.1101/2024.01.02.123456v10.full.pdf",
        );
    }

    #[test]
    fn medrxiv_uses_its_server_after_biorxiv_misses() {
        one_source(
            FullTextSource::BioRxiv,
            Some("10.1101/2024.01.02.123456"),
            None,
            vec![
                Reply {
                    path: "/api.biorxiv.org/details/biorxiv/10.1101/2024.01.02.123456",
                    body: r#"{"messages":[{"status":"no posts found"}],"collection":[]}"#,
                },
                Reply {
                    path: "/api.biorxiv.org/details/medrxiv/10.1101/2024.01.02.123456",
                    body: r#"{"messages":[{"status":"ok"}],"collection":[{"doi":"10.1101/2024.01.02.123456","version":"2"}]}"#,
                },
            ],
            "/www.medrxiv.org/content/10.1101/2024.01.02.123456v2.full.pdf",
        );
    }

    #[test]
    fn pubmed_central_converts_the_doi_to_a_pmcid() {
        one_source(
            FullTextSource::PubMedCentral,
            Some(DOI),
            None,
            vec![Reply {
                path: "/pmc.ncbi.nlm.nih.gov/tools/idconv/api/v1/articles/?ids=10.1234%2Fexample",
                body: r#"{"records":[{"doi":"10.1234/example","pmcid":"PMC12345"}]}"#,
            }],
            "/pmc.ncbi.nlm.nih.gov/articles/PMC12345/pdf/",
        );
    }

    #[test]
    fn pubmed_central_falls_back_to_the_named_pdf_on_the_article() {
        one_source(
            FullTextSource::PubMedCentral,
            None,
            Some("https://pmc.ncbi.nlm.nih.gov/articles/PMC12345/"),
            vec![
                Reply {
                    path: "/pmc.ncbi.nlm.nih.gov/articles/PMC12345/pdf/",
                    body: "No redirect",
                },
                Reply {
                    path: "/pmc.ncbi.nlm.nih.gov/articles/PMC12345/",
                    body: r#"<html><head><meta name="citation_pdf_url" content="pdf/article.pdf"></head></html>"#,
                },
            ],
            "/pmc.ncbi.nlm.nih.gov/articles/PMC12345/pdf/article.pdf",
        );
    }

    #[test]
    fn arxiv_resolves_an_identifier_from_the_item_url() {
        one_source(
            FullTextSource::Arxiv,
            None,
            Some("https://arxiv.org/abs/hep-th/9901001v2"),
            vec![],
            "/arxiv.org/pdf/hep-th/9901001v2",
        );
    }

    #[test]
    fn arxiv_resolves_an_identifier_from_the_doi() {
        one_source(
            FullTextSource::Arxiv,
            Some("10.48550/arXiv.2401.01234"),
            None,
            vec![],
            "/arxiv.org/pdf/2401.01234",
        );
    }

    #[test]
    fn semantic_scholar_reads_its_open_access_pdf() {
        one_source(
            FullTextSource::SemanticScholar,
            Some(DOI),
            None,
            vec![Reply {
                path: "/api.semanticscholar.org/graph/v1/paper/DOI:10.1234%2Fexample",
                body: r#"{"paperId":"123","openAccessPdf":{"url":"https://papers.example/semantic.pdf","status":"GREEN"}}"#,
            }],
            "/papers.example/semantic.pdf",
        );
    }

    #[test]
    fn core_uses_the_matching_doi() {
        one_source(
            FullTextSource::Core,
            Some(DOI),
            None,
            vec![Reply {
                path: "/api.core.ac.uk/v3/search/works?q=",
                body: r#"{"totalHits":2,"results":[
                {"doi":"10.1234/different","downloadUrl":"https://papers.example/other.pdf"},
                {"doi":"10.1234/example","downloadUrl":"https://papers.example/core.pdf"}]}"#,
            }],
            "/papers.example/core.pdf",
        );
    }

    #[test]
    fn unpaywall_sends_the_saved_email() {
        one_source(
            FullTextSource::Unpaywall,
            Some(DOI),
            None,
            vec![Reply {
                path: "/api.unpaywall.org/v2/10.1234%2Fexample?email=reader%40example.org",
                body: r#"{"best_oa_location":{"url_for_pdf":"https://papers.example/unpaywall.pdf"}}"#,
            }],
            "/papers.example/unpaywall.pdf",
        );
    }

    #[test]
    fn configured_order_skips_disabled_sources_and_keeps_looking_after_html() {
        use FullTextSource::*;
        let settings = FullTextSettings {
            order: vec![EuropePmc, Unpaywall, SemanticScholar, OpenAlex],
            disabled: vec![EuropePmc],
            ..Default::default()
        };
        let (matched, bytes) = fixture(
            vec![
                Reply {
                    path: "/api.semanticscholar.org/graph/v1/paper/DOI:10.1234%2Fexample",
                    body: r#"{"openAccessPdf":{"url":"https://papers.example/wrong.pdf"}}"#,
                },
                Reply {
                    path: "/papers.example/wrong.pdf",
                    body: "<html>Sign in</html>",
                },
                Reply {
                    path: "/api.openalex.org/works/https://doi.org/10.1234%2Fexample",
                    body: r#"{"best_oa_location":{"pdf_url":"https://papers.example/openalex.pdf"}}"#,
                },
                Reply {
                    path: "/papers.example/openalex.pdf",
                    body: PDF,
                },
            ],
            &settings,
            Some(DOI),
            None,
        );
        assert_eq!(matched.source, OpenAlex.id());
        assert_eq!(bytes.as_deref(), Some(PDF.as_bytes()));
    }

    #[test]
    fn item_page_extracts_and_verifies_a_relative_pdf_link() {
        let settings = FullTextSettings {
            order: vec![FullTextSource::ItemPage],
            ..Default::default()
        };
        let (matched, bytes) = fixture(
            vec![
                Reply {
                    path: "/papers.example/record/article",
                    body: r#"<html><head><meta name="citation_pdf_url" content="open.pdf"></head></html>"#,
                },
                Reply {
                    path: "/papers.example/record/open.pdf",
                    body: PDF,
                },
            ],
            &settings,
            None,
            Some("https://papers.example/record/article"),
        );
        assert_eq!(matched.source, "citation_pdf_url");
        assert_eq!(bytes.as_deref(), Some(PDF.as_bytes()));
    }

    #[test]
    fn saved_order_deduplicates_and_appends_new_sources() {
        let preferences = r#"{"order":["arxiv","open_alex","arxiv"],"disabled":["item_page"]}"#;
        let loaded: FullTextSettings = serde_json::from_str(preferences).unwrap();
        let order = loaded.ordered_sources();
        assert_eq!(
            &order[..2],
            &[FullTextSource::Arxiv, FullTextSource::OpenAlex]
        );
        assert_eq!(order.len(), FullTextSource::ALL.len());
        assert_eq!(loaded.disabled, vec![FullTextSource::ItemPage]);
        assert_eq!(
            serde_json::from_str::<FullTextSettings>(&serde_json::to_string(&loaded).unwrap())
                .unwrap(),
            loaded
        );
    }

    #[test]
    fn public_client_rechecks_redirects_and_drops_cross_origin_credentials() {
        struct Resolver;
        impl zn_base::util::netguard::NetResolver for Resolver {
            fn resolve(&self, _host: &str) -> Result<Vec<String>, String> {
                Ok(vec!["8.8.8.8".to_owned()])
            }
        }

        struct Redirects;
        impl HttpBackend for Redirects {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                let location = match req.url.as_str() {
                    "https://api.example/article" => {
                        assert_eq!(req.headers["x-api-key"], "secret");
                        "https://files.example/article"
                    }
                    "https://files.example/article" => {
                        assert!(!req.headers.contains_key("x-api-key"));
                        "http://127.0.0.1/article"
                    }
                    _ => panic!("Unexpected request {}", req.url),
                };
                Ok(HttpResponse {
                    status: 302,
                    headers: std::collections::BTreeMap::from([(
                        "location".to_owned(),
                        location.to_owned(),
                    )]),
                    body: Vec::new(),
                })
            }
        }

        let result = send_public_request(
            HttpRequest {
                method: "GET".to_owned(),
                url: "https://api.example/article".to_owned(),
                headers: std::collections::BTreeMap::from([(
                    "x-api-key".to_owned(),
                    "secret".to_owned(),
                )]),
                body: None,
                timeout_ms: None,
            },
            &Resolver,
            &Redirects,
        );
        assert!(matches!(result, Err(CoreError::InvalidInput(_))));
    }

    #[test]
    fn public_client_blocks_local_destinations_before_connecting() {
        let result = PublicFullTextHttp::new().send(HttpRequest {
            method: "GET".to_owned(),
            url: "http://127.0.0.1/".to_owned(),
            headers: Default::default(),
            body: None,
            timeout_ms: None,
        });
        assert!(matches!(result, Err(CoreError::InvalidInput(_))));
    }

    #[test]
    fn configured_institution_rejects_none_and_blank_entries() {
        let mut settings = FullTextSettings::default();
        assert_eq!(settings.configured_institution(), None);

        settings.institution = Some(InstitutionSettings {
            id: Some("none".to_owned()),
            name: "No institution".to_owned(),
            openathens_domain: Some("kcl.ac.uk".to_owned()),
            ..Default::default()
        });
        assert_eq!(settings.configured_institution(), None);

        settings.institution = Some(InstitutionSettings {
            id: Some("custom".to_owned()),
            name: "Blank".to_owned(),
            openathens_domain: Some("   ".to_owned()),
            shibboleth_entity_id: Some(String::new()),
            proxy_prefix: None,
            ..Default::default()
        });
        assert_eq!(settings.configured_institution(), None);

        settings.institution = Some(InstitutionSettings {
            id: Some("kcl".to_owned()),
            name: "King's College London".to_owned(),
            openathens_domain: Some("kcl.ac.uk".to_owned()),
            ..Default::default()
        });
        assert_eq!(
            settings.configured_institution().map(|i| i.name.as_str()),
            Some("King's College London")
        );
    }

    #[test]
    fn search_institutions_offline_finds_presets_and_converts() {
        let hits = search_institutions("oxford", false);
        assert!(!hits.is_empty());
        let first = hits.into_iter().next().unwrap();
        assert_eq!(first.source, "preset");
        assert!(first.methods.iter().any(|m| m == "saml"));
        let settings = first.into_settings();
        assert!(is_configured_institution(&settings));
    }
}
