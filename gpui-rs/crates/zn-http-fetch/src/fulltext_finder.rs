//! Ordered open-access PDF lookup and landing-page scraping.

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::HttpResponse;
use zn_base::traits::{HttpBackend, HttpRequest};
use zn_base::util::netguard::{ParsedUrl, is_private_host};
use zn_connector::fulltext::scrape::{SniffKind, extract_pdf_candidates, sniff_pdf_or_html};
use zn_connector::references::ids::normalize_doi;

#[cfg(not(target_arch = "wasm32"))]
use crate::http_client::UreqHttpBackend;
#[cfg(not(target_arch = "wasm32"))]
use crate::fulltext_sources::PublicFullTextHttp;
use crate::fulltext_sources::{
    self, FullTextSettings, FullTextSource, InstitutionSettings, is_configured_institution,
};
use crate::http_client::percent_encode;
use crate::proxies::{ProxyConfig, ProxyRule};

/// Contact sent with OpenAlex lookups.
const POLITE_EMAIL: &str = "zinc@zinc.local";

/// Snapshot of a background Find-Full-Text batch job's progress.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextJobProgress {
    pub active: bool,
    pub total: usize,
    pub completed: usize,
    pub found: usize,
    pub failed: usize,
    pub current_title: String,
}

/// Runs a batch of Find-Full-Text lookups with a caller-supplied [`HttpBackend`], updating
/// `progress` as each `(item_key, title, doi, url)` entry completes.
pub fn run_fulltext_batch_with(
    http: &dyn HttpBackend,
    items: Vec<(String, String, Option<String>, Option<String>)>,
    progress: &std::sync::Mutex<FullTextJobProgress>,
) -> Vec<(String, FullTextMatch)> {
    run_fulltext_batch(items, progress, |doi, title, url| {
        find_open_access_pdf_with(http, doi, title, url)
    })
}

pub fn run_fulltext_batch(
    items: Vec<(String, String, Option<String>, Option<String>)>,
    progress: &std::sync::Mutex<FullTextJobProgress>,
    mut resolve: impl FnMut(Option<&str>, &str, Option<&str>) -> Result<FullTextMatch>,
) -> Vec<(String, FullTextMatch)> {
    let total = items.len();
    if let Ok(mut guard) = progress.lock() {
        *guard = FullTextJobProgress {
            active: total > 0,
            total,
            completed: 0,
            found: 0,
            failed: 0,
            current_title: String::new(),
        };
    }

    let mut results = Vec::with_capacity(total);
    for (item_key, title, doi, url) in items {
        if let Ok(mut guard) = progress.lock() {
            guard.current_title = title.clone();
        }
        let outcome = resolve(doi.as_deref(), &title, url.as_deref());
        let (matched, found_pdf) = match outcome {
            Ok(m) => {
                let ok = m.pdf_url.is_some();
                (m, ok)
            }
            Err(err) => (
                FullTextMatch {
                    pdf_url: None,
                    source: "error".to_owned(),
                    landing_url: url,
                    candidates: Vec::new(),
                    message: err.to_string(),
                },
                false,
            ),
        };
        if let Ok(mut guard) = progress.lock() {
            guard.completed += 1;
            if found_pdf {
                guard.found += 1;
            } else {
                guard.failed += 1;
            }
        }
        results.push((item_key, matched));
    }

    if let Ok(mut guard) = progress.lock() {
        guard.active = false;
        guard.current_title.clear();
    }
    results
}

/// Result of resolving an open-access full-text PDF for a bibliographic item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextMatch {
    /// Best resolved PDF URL, if found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_url: Option<String>,
    /// Source that supplied `pdf_url` (e.g. `"unpaywall"`, `"openalex"`, `"citation_pdf_url"`,
    /// `"landing_page"`, `"direct_pdf"`, or `"none"`).
    pub source: String,
    /// Landing page URL discovered or inspected, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_url: Option<String>,
    /// All ranked candidate PDF URLs discovered.
    #[serde(default)]
    pub candidates: Vec<String>,
    /// Human-readable diagnostic summary.
    pub message: String,
}

/// Offline HTML scraper helper using `zn_connector::fulltext::scrape::extract_pdf_candidates`.
///
/// Inspects `<meta name="citation_pdf_url">`, `<meta name="bepress_citation_pdf_url">`,
/// `<link rel="alternate" type="application/pdf">`, and scored PDF anchor links.
pub fn extract_pdf_from_html(html: &str, base_url: &str) -> FullTextMatch {
    let scraped = extract_pdf_candidates(html, base_url);
    let mut candidates: Vec<String> = scraped.candidates.iter().map(|c| c.url.clone()).collect();

    if let Some(meta_pdf) = scraped.meta.citation_pdf_url.clone() {
        if !candidates.contains(&meta_pdf) {
            candidates.insert(0, meta_pdf.clone());
        }
        return FullTextMatch {
            pdf_url: Some(meta_pdf),
            source: "citation_pdf_url".to_owned(),
            landing_url: scraped.meta.canonical_url.or_else(|| Some(base_url.to_owned())),
            candidates,
            message: "Found PDF via <meta name=\"citation_pdf_url\">".to_owned(),
        };
    }

    if let Some(best) = scraped.candidates.first() {
        return FullTextMatch {
            pdf_url: Some(best.url.clone()),
            source: "landing_page".to_owned(),
            landing_url: scraped.meta.canonical_url.or_else(|| Some(base_url.to_owned())),
            candidates,
            message: format!("Found PDF candidate on landing page (score {})", best.score),
        };
    }

    FullTextMatch {
        pdf_url: None,
        source: "none".to_owned(),
        landing_url: Some(base_url.to_owned()),
        candidates: Vec::new(),
        message: "No PDF link found on landing page".to_owned(),
    }
}

/// Resolve an open-access PDF URL for an item given its optional DOI, title, and landing URL.
///
/// Tries enabled sources in their default order and verifies the returned PDF.
#[cfg(not(target_arch = "wasm32"))]
pub fn find_open_access_pdf(
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> Result<FullTextMatch> {
    Ok(download_open_access_pdf(&FullTextSettings::default(), doi, title, url).0)
}

/// Resolve an open-access PDF URL for an item (unavailable on `wasm32` without a native HTTP client).
#[cfg(target_arch = "wasm32")]
pub fn find_open_access_pdf(
    _doi: Option<&str>,
    _title: &str,
    _url: Option<&str>,
) -> Result<FullTextMatch> {
    anyhow::bail!("Open-access PDF lookup is not available in browser WASM builds")
}

/// Testable variant accepting any [`HttpBackend`].
pub fn find_open_access_pdf_with(
    http: &dyn HttpBackend,
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> Result<FullTextMatch> {
    Ok(resolve_open_access(http, &FullTextSettings::default(), PageLinks::All, doi, title, url, |_| true))
}

/// Which PDF links of a paper's web page are followed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PageLinks {
    /// Every likely link, best first. Some may lead to a supplement or to another paper.
    All,
    /// Only the PDF that the page names as its own, or the page itself when it is a PDF.
    OwnPdf,
}

fn resolve_open_access(
    http: &dyn HttpBackend,
    settings: &FullTextSettings,
    links: PageLinks,
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
    mut accept: impl FnMut(&str) -> bool,
) -> FullTextMatch {
    let norm_doi = doi.and_then(normalize_doi);
    let doi_landing = norm_doi.as_deref()
        .map(|doi| format!("https://doi.org/{}", fulltext_sources::doi_path(doi)));
    let mut landing = url.map(str::trim).filter(|url| {
        url.starts_with("https://") || url.starts_with("http://")
    }).map(str::to_owned);

    for source in settings.ordered_sources() {
        if settings.disabled.contains(&source) {
            continue;
        }
        let matched = match source {
            FullTextSource::Unpaywall => {
                let email = settings.unpaywall_email.trim();
                norm_doi.as_deref().filter(|_| !email.is_empty())
                    .and_then(|doi| query_unpaywall(http, doi, email))
            }
            FullTextSource::OpenAlex => query_openalex(http, norm_doi.as_deref(), title),
            FullTextSource::ItemPage => landing.as_deref().or(doi_landing.as_deref())
                .and_then(|page| fetch_and_scrape_landing(http, page))
                .and_then(|page| match links {
                    PageLinks::All => Some(page),
                    PageLinks::OwnPdf => own_pdf(page),
                }),
            _ => fulltext_sources::query(source, http, settings, norm_doi.as_deref(), title, url),
        };
        let Some(mut matched) = matched else { continue };
        if landing.is_none() {
            landing = matched.landing_url.clone();
        }
        let mut selected = matched.candidates.iter().find(|url| accept(url)).cloned();
        if selected.is_none()
            && source == FullTextSource::PubMedCentral
            && let Some(root) = matched.candidates.first().cloned()
            && let Some(article) = root.strip_suffix("pdf/")
            && let Some(page) = fetch_and_scrape_landing(http, article)
        {
            // Some PMC articles publish a named PDF link instead of redirecting /pdf/.
            let links = page.candidates.into_iter().filter(|url| *url != root && url.starts_with(&root));
            for url in links {
                let valid = accept(&url);
                matched.candidates.push(url.clone());
                if valid {
                    selected = Some(url);
                    break;
                }
            }
        }
        if let Some(pdf) = selected {
            matched.pdf_url = Some(pdf);
            matched.landing_url = matched.landing_url.or(landing);
            return matched;
        }
    }

    FullTextMatch {
        pdf_url: None,
        source: "none".to_owned(),
        landing_url: landing.or(doi_landing),
        candidates: Vec::new(),
        message: "No open-access PDF found".to_owned(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn download_open_access_pdf(
    settings: &FullTextSettings,
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> (FullTextMatch, Option<Vec<u8>>) {
    download_open_access_pdf_with(&PublicFullTextHttp::new(), settings, doi, title, url)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn download_open_access_pdf_with(
    http: &dyn HttpBackend,
    settings: &FullTextSettings,
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> (FullTextMatch, Option<Vec<u8>>) {
    download(http, settings, PageLinks::All, doi, title, url)
}

/// Looks for the PDF of a DOI without a person watching, so only where it cannot be another
/// paper's: nothing is searched by title, and a web page counts only for the PDF it names as its
/// own. Starts no further request `limit` after the first.
#[cfg(not(target_arch = "wasm32"))]
pub fn download_pdf_unattended(
    http: &dyn HttpBackend,
    settings: &FullTextSettings,
    doi: &str,
    url: Option<&str>,
    limit: Duration,
) -> (FullTextMatch, Option<Vec<u8>>) {
    let http = Until { http, end: Instant::now() + limit };
    download(&http, settings, PageLinks::OwnPdf, normalize_doi(doi).as_deref(), "", url)
}

/// Refuses requests after `end`.
#[cfg(not(target_arch = "wasm32"))]
struct Until<'a> {
    http: &'a dyn HttpBackend,
    end: Instant,
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpBackend for Until<'_> {
    fn send(&self, request: HttpRequest) -> CoreResult<HttpResponse> {
        if Instant::now() >= self.end {
            return Err(CoreError::Io("the search for a PDF took too long".to_owned()));
        }
        self.http.send(request)
    }
}

fn own_pdf(page: FullTextMatch) -> Option<FullTextMatch> {
    if !matches!(page.source.as_str(), "citation_pdf_url" | "direct_pdf") {
        return None;
    }
    let pdf = page.pdf_url.clone()?;
    Some(FullTextMatch { candidates: vec![pdf], ..page })
}

#[cfg(not(target_arch = "wasm32"))]
fn download(
    http: &dyn HttpBackend,
    settings: &FullTextSettings,
    links: PageLinks,
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> (FullTextMatch, Option<Vec<u8>>) {
    let mut bytes = None;
    let matched = resolve_open_access(http, settings, links, doi, title, url, |candidate| {
        let response = http.send(HttpRequest {
            method: "GET".to_owned(),
            url: candidate.to_owned(),
            headers: BTreeMap::from([("Accept".to_owned(), "application/pdf".to_owned())]),
            body: None,
            timeout_ms: None,
        });
        match response {
            Ok(response) if response.status == 200 && response.body.starts_with(b"%PDF-") => {
                bytes = Some(response.body);
                true
            }
            _ => false,
        }
    });
    (matched, bytes)
}

fn http_get_json(http: &dyn HttpBackend, url: &str) -> Option<Value> {
    let mut headers = BTreeMap::new();
    headers.insert("Accept".to_owned(), "application/json".to_owned());
    let resp = http
        .send(HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers,
            body: None,
            timeout_ms: Some(10_000),
        })
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    serde_json::from_slice(&resp.body).ok()
}

fn query_unpaywall(http: &dyn HttpBackend, doi: &str, email: &str) -> Option<FullTextMatch> {
    let url = format!(
        "https://api.unpaywall.org/v2/{}?email={}",
        percent_encode(doi),
        percent_encode(email)
    );
    let data = http_get_json(http, &url)?;
    let mut candidates = Vec::new();
    let mut landing = None;

    if let Some(best) = data.get("best_oa_location").and_then(Value::as_object) {
        if let Some(u) = best.get("url_for_pdf").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            candidates.push(u.to_owned());
        }
        if let Some(l) = best
            .get("url_for_landing_page")
            .or_else(|| best.get("url"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            landing = Some(l.to_owned());
        }
    }
    if let Some(locs) = data.get("oa_locations").and_then(Value::as_array) {
        for loc in locs {
            if let Some(u) = loc.get("url_for_pdf").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                if !candidates.iter().any(|c| c == u) {
                    candidates.push(u.to_owned());
                }
            }
        }
    }

    let pdf_url = candidates.first().cloned();
    if pdf_url.is_none() && landing.is_none() {
        return None;
    }
    Some(FullTextMatch {
        pdf_url: pdf_url.clone(),
        source: if pdf_url.is_some() {
            "unpaywall".to_owned()
        } else {
            "none".to_owned()
        },
        landing_url: landing,
        candidates,
        message: if pdf_url.is_some() {
            "Resolved open-access PDF via Unpaywall".to_owned()
        } else {
            "Unpaywall returned landing page without direct PDF".to_owned()
        },
    })
}

fn query_openalex(
    http: &dyn HttpBackend,
    doi: Option<&str>,
    title: &str,
) -> Option<FullTextMatch> {
    let work: Value = if let Some(d) = doi {
        let url = format!(
            "https://api.openalex.org/works/https://doi.org/{}?mailto={}",
            percent_encode(d),
            percent_encode(POLITE_EMAIL)
        );
        http_get_json(http, &url)?
    } else {
        let q = title.trim();
        if q.is_empty() {
            return None;
        }
        let url = format!(
            "https://api.openalex.org/works?search={}&per-page=5&mailto={}",
            percent_encode(q),
            percent_encode(POLITE_EMAIL)
        );
        let list = http_get_json(http, &url)?;
        // The search also finds papers that only have some words in common.
        let same = |work: &&Value| {
            work["title"].as_str().is_some_and(|t| crate::fulltext_sources::equal_titles(t, q))
        };
        list.get("results")?.as_array()?.iter().find(same)?.clone()
    };

    let mut candidates = Vec::new();
    let mut push_url = |v: Option<&Value>| {
        if let Some(s) = v.and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if !candidates.iter().any(|c| c == s) {
                candidates.push(s.to_owned());
            }
        }
    };

    push_url(work.pointer("/best_oa_location/pdf_url"));
    push_url(work.pointer("/primary_location/pdf_url"));
    if let Some(oa) = work.pointer("/open_access/oa_url").and_then(Value::as_str) {
        if oa.to_ascii_lowercase().contains("pdf") {
            push_url(Some(&Value::String(oa.to_owned())));
        }
    }

    let landing = work
        .pointer("/best_oa_location/landing_page_url")
        .or_else(|| work.pointer("/primary_location/landing_page_url"))
        .or_else(|| work.pointer("/open_access/oa_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let pdf_url = candidates.first().cloned();
    if pdf_url.is_none() && landing.is_none() {
        return None;
    }
    Some(FullTextMatch {
        pdf_url: pdf_url.clone(),
        source: if pdf_url.is_some() {
            "openalex".to_owned()
        } else {
            "none".to_owned()
        },
        landing_url: landing,
        candidates,
        message: if pdf_url.is_some() {
            "Resolved open-access PDF via OpenAlex".to_owned()
        } else {
            "OpenAlex returned landing page without direct PDF".to_owned()
        },
    })
}

fn fetch_and_scrape_landing(http: &dyn HttpBackend, url: &str) -> Option<FullTextMatch> {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Accept".to_owned(),
        "text/html,application/xhtml+xml,application/pdf;q=0.9,*/*;q=0.8".to_owned(),
    );
    let resp = http
        .send(HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers,
            body: None,
            timeout_ms: Some(12_000),
        })
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }

    let content_type = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());

    let sniff = sniff_pdf_or_html(&resp.body, content_type);
    if sniff.is_pdf || sniff.kind == SniffKind::Pdf {
        return Some(FullTextMatch {
            pdf_url: Some(url.to_owned()),
            source: "direct_pdf".to_owned(),
            landing_url: Some(url.to_owned()),
            candidates: vec![url.to_owned()],
            message: "Landing URL directly returned a PDF document".to_owned(),
        });
    }

    let html = String::from_utf8_lossy(&resp.body);
    let final_url = resp.headers.get("x-zinc-final-url").map_or(url, String::as_str);
    let matched = extract_pdf_from_html(&html, final_url);
    if matched.pdf_url.is_some() {
        Some(matched)
    } else {
        None
    }
}

// ============================================================================
// Institutional (library proxy) full text
// ============================================================================

/// Outcome of fetching a PDF through the library proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstitutionalPdf {
    /// A PDF came back (HTTP 200, body starts with `%PDF-`).
    Found { bytes: Vec<u8> },
    /// The proxy or publisher asked for a sign-in (HTTP 401/407, a sign-in address, or a login page).
    NeedsSignIn,
    /// The page loaded but no PDF could be found or downloaded.
    NotFound,
}

/// PDF links followed from one landing page.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PDF_LINKS_TRIED: usize = 3;

/// Host labels of sign-in services (`login.ezproxy.edu`, `idp.example.edu`).
#[cfg(not(target_arch = "wasm32"))]
const LOGIN_HOST_LABELS: &[&str] = &[
    "login", "signin", "sso", "idp", "shibboleth", "wayf", "adfs", "openathens", "cas", "authn",
];

/// Whole path segments of sign-in pages (`/cas/login`, `/idp/profile/SAML2/...`).
#[cfg(not(target_arch = "wasm32"))]
const LOGIN_PATH_WORDS: &[&str] = &[
    "login", "logon", "signin", "sign-in", "sso", "saml", "saml2", "shibboleth", "idp", "wayf",
    "authenticate", "authn", "openathens", "adfs", "cas",
];

/// Parses `raw` as an http(s) URL without credentials, or returns `None`. A private or loopback
/// host is accepted only for an address of the configured proxy itself (an administrator's
/// choice, or a test server); any other address, including one a page links to, must be public.
fn safe_http_url(config: &ProxyConfig, raw: &str) -> Option<ParsedUrl> {
    let raw = raw.trim();
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let parsed = ParsedUrl::parse(raw).ok()?;
    let ok = matches!(parsed.scheme.as_str(), "http" | "https")
        && parsed.userinfo.is_none()
        && !parsed.hostname.is_empty()
        && (!is_private_host(&parsed.hostname) || config.from_proxy(raw).is_some());
    ok.then_some(parsed)
}

/// True when the query carries a signature, so changing the host would break the link.
fn looks_signed(url: &ParsedUrl) -> bool {
    url.query.as_deref().is_some_and(|query| {
        query.split('&').any(|pair| {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            key.starts_with("x-amz-")
                || key.starts_with("x-goog-")
                || matches!(key.as_str(), "signature" | "sig" | "hmac" | "hdnea" | "expires")
        })
    })
}

fn is_doi_resolver(url: &str) -> bool {
    ParsedUrl::parse(url).is_ok_and(|u| {
        let host = u.hostname.to_ascii_lowercase();
        host == "doi.org" || host.ends_with(".doi.org")
    })
}

fn landing_candidates<'a>(
    doi: Option<&'a str>,
    url: Option<&'a str>,
    discovered_landing: Option<&'a str>,
) -> ([Option<&'a str>; 3], Option<String>) {
    let url = url.map(str::trim).filter(|u| !u.is_empty());
    let (item, item_doi) = match url {
        Some(u) if is_doi_resolver(u) => (None, Some(u)),
        other => (other, None),
    };
    let doi_url = doi.and_then(normalize_doi).map(|d| {
        let path: Vec<String> = d.split('/').map(percent_encode).collect();
        format!("https://doi.org/{}", path.join("/"))
    });
    ([item, discovered_landing, item_doi], doi_url)
}

fn normalize_openathens_domain(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            rest
        } else {
            return None;
        }
    } else {
        trimmed
    };
    let host = without_scheme.trim_end_matches('/').trim();
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '#' | '@'))
    {
        return None;
    }
    let parsed = ParsedUrl::parse(&format!("https://{host}/")).ok()?;
    if parsed.hostname.is_empty() || is_private_host(&parsed.hostname) {
        return None;
    }
    Some(parsed.hostname)
}

fn openathens_redirector_url(domain: &str, target: &str) -> Option<String> {
    let host = normalize_openathens_domain(domain)?;
    Some(format!(
        "https://go.openathens.net/redirector/{}?url={}",
        percent_encode(&host),
        percent_encode(target)
    ))
}

fn route_via_proxy_prefix(prefix: &str, candidate: &str) -> Option<String> {
    let prefix = prefix.trim();
    if prefix.is_empty() || prefix.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if ["%u", "%h", "%p", "%d", "%f"]
        .iter()
        .any(|token| prefix.contains(token))
    {
        let temp = ProxyConfig {
            enabled: true,
            auto_detect: false,
            proxies: vec![ProxyRule {
                scheme: prefix.to_owned(),
                hosts: Vec::new(),
                auto_associate: false,
            }],
        };
        if temp.from_proxy(candidate).is_some() {
            return safe_http_url(&temp, candidate).map(|_| candidate.to_owned());
        }
        let proxied = temp.to_proxy(candidate)?;
        return safe_http_url(&temp, &proxied).map(|_| proxied);
    }
    let lower = prefix.to_ascii_lowercase();
    let routed = if lower.starts_with("http://") || lower.starts_with("https://") {
        if prefix.contains('?') {
            if prefix.ends_with('=') || prefix.ends_with('&') {
                format!("{prefix}{}", percent_encode(candidate))
            } else {
                format!("{prefix}&url={}", percent_encode(candidate))
            }
        } else {
            let base = prefix.trim_end_matches('/');
            if base.to_ascii_lowercase().ends_with("/login") {
                format!("{base}?url={}", percent_encode(candidate))
            } else {
                format!("{base}/login?url={}", percent_encode(candidate))
            }
        }
    } else {
        let trimmed = prefix.trim_end_matches('/');
        let host = if trimmed.to_ascii_lowercase().ends_with("/login") {
            &trimmed[..trimmed.len() - "/login".len()]
        } else {
            trimmed
        };
        if host.is_empty() || host.chars().any(|c| matches!(c, '/' | '?' | '#' | '@')) {
            return None;
        }
        format!("https://{host}/login?url={}", percent_encode(candidate))
    };
    let empty = ProxyConfig {
        enabled: false,
        auto_detect: false,
        proxies: Vec::new(),
    };
    safe_http_url(&empty, &routed).map(|_| routed)
}

/// Landing-page address to open through the library proxy.
///
/// Tries the item URL, then a landing page found by the open-access lookup, then the DOI
/// resolver (`https://doi.org/<doi>`), and returns the first one a proxy rule covers (an
/// already proxied address is returned as is). `None` when proxying is off or nothing
/// qualifies. A DOI-only item needs a discovered landing page or a rule covering `doi.org`.
pub fn institutional_landing_url(
    config: &ProxyConfig,
    doi: Option<&str>,
    url: Option<&str>,
    discovered_landing: Option<&str>,
) -> Option<String> {
    if !config.enabled {
        return None;
    }
    let ([item, discovered, item_doi], doi_url) =
        landing_candidates(doi, url, discovered_landing);
    let candidates = [item, discovered, item_doi, doi_url.as_deref()];
    for candidate in candidates.into_iter().flatten() {
        if safe_http_url(config, candidate).is_none() {
            continue;
        }
        if config.from_proxy(candidate).is_some() {
            return Some(candidate.trim().to_owned());
        }
        if let Some(proxied) = config.to_proxy(candidate) {
            if safe_http_url(config, &proxied).is_some() {
                return Some(proxied);
            }
        }
    }
    None
}

/// Landing-page address to open through either a configured library proxy rule or the
/// user's saved institutional access settings (OpenAthens, EZproxy, or Shibboleth).
pub fn institutional_access_landing_url(
    config: &ProxyConfig,
    institution: Option<&InstitutionSettings>,
    doi: Option<&str>,
    url: Option<&str>,
    discovered_landing: Option<&str>,
) -> Option<String> {
    if let Some(proxied) = institutional_landing_url(config, doi, url, discovered_landing) {
        return Some(proxied);
    }
    let inst = institution.filter(|i| is_configured_institution(i))?;
    let ([item, discovered, item_doi], doi_url) =
        landing_candidates(doi, url, discovered_landing);
    let candidate = [item, discovered, item_doi, doi_url.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|c| safe_http_url(config, c).is_some())?;

    if let Some(domain) = inst.openathens_domain.as_deref()
        && let Some(routed) = openathens_redirector_url(domain, candidate)
    {
        return Some(routed);
    }
    if let Some(prefix) = inst.proxy_prefix.as_deref()
        && let Some(routed) = route_via_proxy_prefix(prefix, candidate)
    {
        return Some(routed);
    }
    if inst
        .shibboleth_entity_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Some(candidate.to_owned());
    }
    None
}

/// Starting address for a standalone library sign-in session (from Settings) so the
/// embedded web view can save institutional SSO cookies before running Find Full Text.
pub fn institutional_sign_in_warmup_url(
    config: &ProxyConfig,
    institution: Option<&InstitutionSettings>,
) -> Option<String> {
    let warm_target = zn_connector::fulltext::host::WARM_TARGET;
    if let Some(inst) = institution.filter(|i| is_configured_institution(i)) {
        if let Some(domain) = inst.openathens_domain.as_deref()
            && let Some(routed) = openathens_redirector_url(domain, warm_target)
        {
            return Some(routed);
        }
        if let Some(prefix) = inst.proxy_prefix.as_deref()
            && let Some(routed) = route_via_proxy_prefix(prefix, warm_target)
        {
            return Some(routed);
        }
        if let Some(entity_id) = inst
            .shibboleth_entity_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut trimmed_inst = inst.clone();
            trimmed_inst.openathens_domain = Some(String::new());
            trimmed_inst.proxy_prefix = Some(String::new());
            trimmed_inst.shibboleth_entity_id = Some(entity_id.to_owned());
            let resolved = zn_connector::fulltext::host::resolve_institution(Some(&trimmed_inst));
            if let Some(target) = zn_connector::fulltext::host::warmup_target(&resolved.engine) {
                return Some(target.url);
            }
        }
    }

    if config.enabled && !config.proxies.is_empty() {
        if let Some(proxied) = config.to_proxy(warm_target)
            && safe_http_url(config, &proxied).is_some()
        {
            return Some(proxied);
        }
        for rule in &config.proxies {
            for host in &rule.hosts {
                let host = host.trim();
                if host.is_empty() {
                    continue;
                }
                let candidate = format!("https://{host}/");
                if let Some(proxied) = config.to_proxy(&candidate)
                    && safe_http_url(config, &proxied).is_some()
                {
                    return Some(proxied);
                }
            }
        }
        for rule in &config.proxies {
            if rule.scheme.to_ascii_lowercase().contains("login") {
                let temp = ProxyConfig {
                    enabled: true,
                    auto_detect: false,
                    proxies: vec![ProxyRule {
                        scheme: rule.scheme.clone(),
                        hosts: Vec::new(),
                        auto_associate: false,
                    }],
                };
                if let Some(proxied) = temp.to_proxy(warm_target)
                    && safe_http_url(&temp, &proxied).is_some()
                {
                    return Some(proxied);
                }
            }
        }
    }

    None
}

/// Address to fetch for a PDF link: an already proxied link stays, a link a proxy rule covers
/// is proxied, and any other valid http(s) link (including a signed CDN link, whose host must
/// not change) is returned as is. `None` for anything that is not a safe http(s) address.
pub fn institutional_pdf_url(config: &ProxyConfig, url: &str) -> Option<String> {
    let parsed = safe_http_url(config, url)?;
    if !looks_signed(&parsed) {
        if let Some(proxied) = config.to_proxy(url) {
            if safe_http_url(config, &proxied).is_some() {
                return Some(proxied);
            }
        }
    }
    Some(url.trim().to_owned())
}

/// True when `url` is on a sign-in service: a login host label or a login path segment.
#[cfg(not(target_arch = "wasm32"))]
fn url_looks_like_login(url: &str) -> bool {
    let Ok(parsed) = ParsedUrl::parse(url) else {
        return false;
    };
    let host = parsed.hostname.to_ascii_lowercase();
    host.split('.').any(|label| LOGIN_HOST_LABELS.contains(&label))
        || parsed.path.split('/').any(|segment| {
            let lower = segment.to_ascii_lowercase();
            let base = lower.split('.').next().unwrap_or("");
            LOGIN_PATH_WORDS.contains(&base) || base.starts_with("login")
        })
}

/// One fetched page with the address it finally came from.
#[cfg(not(target_arch = "wasm32"))]
struct Page {
    final_url: String,
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
}

#[cfg(not(target_arch = "wasm32"))]
enum Step {
    Done(InstitutionalPdf),
    /// A landing page with PDF links, best first.
    Links(Vec<String>),
}

#[cfg(not(target_arch = "wasm32"))]
fn classify(page: Page) -> Step {
    if page.status == 200 && page.body.starts_with(b"%PDF-") {
        return Step::Done(InstitutionalPdf::Found { bytes: page.body });
    }
    if matches!(page.status, 401 | 407) || url_looks_like_login(&page.final_url) {
        return Step::Done(InstitutionalPdf::NeedsSignIn);
    }
    let sniff = sniff_pdf_or_html(&page.body, page.content_type.as_deref());
    if sniff.is_html && (200..300).contains(&page.status) {
        // Links first: an article page may mention "Institutional Login" and still link its PDF.
        let html = String::from_utf8_lossy(&page.body);
        let links = extract_pdf_from_html(&html, &page.final_url).candidates;
        if !links.is_empty() {
            return Step::Links(links);
        }
    }
    Step::Done(if sniff.kind == SniffKind::Login {
        InstitutionalPdf::NeedsSignIn
    } else {
        InstitutionalPdf::NotFound
    })
}

/// Redirects followed per PDF download.
#[cfg(not(target_arch = "wasm32"))]
const MAX_REDIRECT_HOPS: usize = 8;

/// GET `url` with a client that does not follow redirects, following them here instead so each
/// `Location` is checked before it is requested. A hop to a sign-in address ends the chain
/// as a sign-in (even on a local proxy, which [`safe_http_url`] allows only for proxied
/// addresses); a hop to an unsafe address (a private address a page redirected to) is not
/// requested and the chain ends with an empty page.
#[cfg(not(target_arch = "wasm32"))]
fn fetch(http: &UreqHttpBackend, config: &ProxyConfig, url: &str) -> Result<Page> {
    let mut current = url.to_owned();
    for _ in 0..=MAX_REDIRECT_HOPS {
        let resp = http
            .send(HttpRequest {
                method: "GET".to_owned(),
                url: current.clone(),
                headers: BTreeMap::from([(
                    "Accept".to_owned(),
                    "application/pdf,text/html;q=0.9,*/*;q=0.5".to_owned(),
                )]),
                body: None,
                timeout_ms: Some(30_000),
            })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let header = |name: &str| {
            resp.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        if (300..400).contains(&resp.status) {
            if let Some(next) = header("location").and_then(|location| {
                ParsedUrl::parse(&current)
                    .and_then(|base| base.resolve(&location))
                    .ok()
                    .map(|u| u.href())
            }) {
                if url_looks_like_login(&next) {
                    return Ok(Page {
                        final_url: next,
                        status: resp.status,
                        content_type: None,
                        body: Vec::new(),
                    });
                }
                if safe_http_url(config, &next).is_none() {
                    return Ok(Page {
                        final_url: current,
                        status: resp.status,
                        content_type: None,
                        body: Vec::new(),
                    });
                }
                current = next;
                continue;
            }
        }
        return Ok(Page {
            final_url: current,
            status: resp.status,
            content_type: header("content-type"),
            body: resp.body,
        });
    }
    anyhow::bail!("too many redirects")
}

/// Fetch a PDF through the library proxy (blocking; run it off the UI thread).
///
/// Starts at `proxied_url` (see [`institutional_landing_url`]) and decides from the final
/// address and body: a 200 response starting with `%PDF-` is a PDF; HTTP 401/407, a sign-in
/// address, or a login page needs a sign-in; a landing page with PDF links is followed (up to
/// three links, via [`institutional_pdf_url`]). Every request goes through one client that does
/// not follow redirects; each `Location` is checked first (see [`fetch`]). The client has no sign-in cookies, so a proxy that needs a session cookie reports
/// `NeedsSignIn`. A connection failure is an `Err`.
#[cfg(not(target_arch = "wasm32"))]
pub fn find_institutional_pdf(
    config: &ProxyConfig,
    proxied_url: &str,
) -> Result<InstitutionalPdf> {
    let start = proxied_url.trim();
    if safe_http_url(config, start).is_none() {
        anyhow::bail!("not a valid web address: {start}");
    }
    let http = &UreqHttpBackend::new(0, std::time::Duration::from_secs(30));
    let links = match classify(fetch(http, config, start)?) {
        Step::Done(result) => return Ok(result),
        Step::Links(links) => links,
    };

    let mut seen = vec![start.to_owned()];
    let mut fetched_any = false;
    let mut last_err = None;
    for link in links {
        if seen.len() > MAX_PDF_LINKS_TRIED {
            break;
        }
        let Some(target) = institutional_pdf_url(config, &link) else {
            continue;
        };
        if seen.contains(&target) {
            continue;
        }
        seen.push(target.clone());
        match fetch(http, config, &target) {
            Ok(page) => {
                fetched_any = true;
                if let Step::Done(
                    result @ (InstitutionalPdf::Found { .. } | InstitutionalPdf::NeedsSignIn),
                ) = classify(page)
                {
                    return Ok(result);
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    match last_err {
        Some(e) if !fetched_any => Err(e),
        _ => Ok(InstitutionalPdf::NotFound),
    }
}

/// Publisher page a DOI link points to: the first `Location` of a no-redirect HEAD to the DOI
/// resolver (blocking; run it off the UI thread; one request). `None` when the request fails,
/// there is no redirect, or the target is not a public, non-sign-in, non-DOI-resolver address.
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_doi_landing(doi: &str) -> Option<String> {
    let doi = normalize_doi(doi)?;
    let path: Vec<String> = doi.split('/').map(percent_encode).collect();
    let doi_url = format!("https://doi.org/{}", path.join("/"));
    let resp = UreqHttpBackend::new(0, std::time::Duration::from_secs(12))
        .send(HttpRequest {
            method: "HEAD".to_owned(),
            url: doi_url.clone(),
            headers: BTreeMap::new(),
            body: None,
            timeout_ms: Some(12_000),
        })
        .ok()?;
    if !(300..400).contains(&resp.status) {
        return None;
    }
    let location = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))?
        .1
        .as_str();
    let next = ParsedUrl::parse(&doi_url).ok()?.resolve(location).ok()?;
    let usable = matches!(next.scheme.as_str(), "http" | "https")
        && next.userinfo.is_none()
        && !next.hostname.is_empty()
        && !is_private_host(&next.hostname);
    let href = next.href();
    (usable && !is_doi_resolver(&href) && !url_looks_like_login(&href)).then_some(href)
}

#[cfg(test)]
mod institutional_tests {
    use super::*;

    fn config(hosts: &[&str]) -> ProxyConfig {
        ProxyConfig {
            enabled: true,
            auto_detect: false,
            proxies: vec![ProxyRule {
                scheme: "http://127.0.0.1:8080/%h/%p".to_owned(),
                hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
                auto_associate: true,
            }],
        }
    }

    fn page(final_url: &str, status: u16, content_type: &str, body: &str) -> Page {
        Page {
            final_url: final_url.to_owned(),
            status,
            content_type: Some(content_type.to_owned()),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn landing_url_orders_candidates_and_needs_a_covering_rule() {
        let cfg = config(&["publisher.test"]);
        let proxied = institutional_landing_url(&cfg, None, Some("https://publisher.test/a"), None)
            .unwrap();
        assert!(proxied.starts_with("http://127.0.0.1:8080/"), "{proxied}");
        assert_eq!(
            institutional_landing_url(&cfg, None, Some(&proxied), None).as_deref(),
            Some(proxied.as_str())
        );
        // A DOI link no rule covers falls back to the discovered landing page.
        let from_oa = institutional_landing_url(
            &cfg,
            Some("10.1000/x"),
            Some("https://doi.org/10.1000/x"),
            Some("https://publisher.test/paper"),
        )
        .unwrap();
        assert!(cfg.from_proxy(&from_oa).is_some());
        // DOI only, no `doi.org` rule: nothing to open. With the rule: the DOI resolver.
        assert_eq!(institutional_landing_url(&cfg, Some("10.1000/x"), None, None), None);
        let with_doi = config(&["doi.org"]);
        assert!(institutional_landing_url(&with_doi, Some("10.1000/x"), None, None).is_some());
        let mut off = config(&[]);
        off.enabled = false;
        assert_eq!(institutional_landing_url(&off, None, Some("https://publisher.test/a"), None), None);
    }

    #[test]
    fn pdf_url_proxies_when_a_rule_matches_and_falls_back_to_the_link() {
        let cfg = config(&["publisher.test"]);
        let pdf = institutional_pdf_url(&cfg, "https://publisher.test/paper.pdf").unwrap();
        assert!(pdf.starts_with("http://127.0.0.1:8080/"), "{pdf}");
        assert_eq!(institutional_pdf_url(&cfg, &pdf).as_deref(), Some(pdf.as_str()));
        for same in [
            "https://other.test/a.pdf",
            "https://publisher.test/a.pdf?X-Amz-Signature=abc&X-Amz-Expires=60",
        ] {
            assert_eq!(institutional_pdf_url(&cfg, same).as_deref(), Some(same));
        }
        for bad in [
            "ftp://publisher.test/a.pdf",
            "https://user:pw@publisher.test/a.pdf",
            "http://127.0.0.1:9999/a.pdf",
            "http://10.0.0.5/a.pdf",
        ] {
            assert_eq!(institutional_pdf_url(&cfg, bad), None, "{bad}");
        }
    }

    #[test]
    fn sign_in_addresses_are_recognised_and_article_addresses_are_not() {
        for url in [
            "https://login.ezproxy.example.edu/login?url=x",
            "https://idp.example.edu/idp/profile/SAML2/Redirect/SSO",
            "https://www.publisher.com/action/login.do",
        ] {
            assert!(url_looks_like_login(url), "{url}");
        }
        for url in [
            "https://www.publisher.com/doi/10.1000/x",
            "https://www.publisher.com/author/jones",
            "https://www.publisher.com/doi/pdf/10.1000/blogin",
        ] {
            assert!(!url_looks_like_login(url), "{url}");
        }
    }

    #[test]
    fn only_a_200_response_with_the_pdf_header_is_a_pdf() {
        let u = "http://127.0.0.1:8080/publisher.test/p.pdf";
        match classify(page(u, 200, "text/html", "%PDF-1.7 data")) {
            Step::Done(InstitutionalPdf::Found { bytes }) => assert!(bytes.starts_with(b"%PDF-")),
            _ => panic!("expected a PDF"),
        }
        for (status, body) in [(200, "<html>Not a PDF</html>"), (206, "%PDF-1.7"), (404, "%PDF-1.7")] {
            assert!(!matches!(
                classify(page(u, status, "application/pdf", body)),
                Step::Done(InstitutionalPdf::Found { .. })
            ));
        }
    }

    #[test]
    fn sign_in_pages_are_told_apart_from_articles_with_a_pdf_link() {
        let u = "http://127.0.0.1:8080/publisher.test/gate";
        let saml = r#"<html><head><title>Sign in</title></head><body><form>
<input type="hidden" name="SAMLRequest" value="a"><input type="password" name="pw"></form></body></html>"#;
        assert!(matches!(
            classify(page(u, 200, "text/html", saml)),
            Step::Done(InstitutionalPdf::NeedsSignIn)
        ));
        assert!(matches!(
            classify(page(u, 401, "text/plain", "denied")),
            Step::Done(InstitutionalPdf::NeedsSignIn)
        ));
        assert!(matches!(
            classify(page("https://sso.example.edu/start", 200, "text/html", "<html>hi</html>")),
            Step::Done(InstitutionalPdf::NeedsSignIn)
        ));
        let article = r#"<html><head><title>Sign in | Paper</title>
<meta name="citation_pdf_url" content="https://publisher.test/paper.pdf"></head>
<body><form><input type="password" name="pw"> Sign in</form></body></html>"#;
        match classify(page(u, 200, "text/html", article)) {
            Step::Links(links) => assert_eq!(links[0], "https://publisher.test/paper.pdf"),
            _ => panic!("expected PDF links"),
        }
        assert!(matches!(
            classify(page(u, 200, "text/html", "<html><body>Abstract only.</body></html>")),
            Step::Done(InstitutionalPdf::NotFound)
        ));
    }

    #[test]
    fn institutional_access_supports_openathens_redirector() {
        let empty = ProxyConfig::default();
        let inst = InstitutionSettings {
            id: Some("kcl".to_owned()),
            name: "King's College London".to_owned(),
            openathens_domain: Some("https://kcl.ac.uk/".to_owned()),
            ..Default::default()
        };
        let landing = institutional_access_landing_url(
            &empty,
            Some(&inst),
            Some("10.1038/nature12373"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            landing,
            "https://go.openathens.net/redirector/kcl.ac.uk?url=https%3A%2F%2Fdoi.org%2F10.1038%2Fnature12373"
        );
        let warmup = institutional_sign_in_warmup_url(&empty, Some(&inst)).unwrap();
        assert_eq!(
            warmup,
            "https://go.openathens.net/redirector/kcl.ac.uk?url=https%3A%2F%2Fwww.nature.com%2F"
        );
    }

    #[test]
    fn institutional_access_supports_ezproxy_prefix_and_templates() {
        let empty = ProxyConfig::default();
        let login_prefix = InstitutionSettings {
            name: "Example U".to_owned(),
            proxy_prefix: Some("https://login.ezproxy.example.edu/login?url=".to_owned()),
            ..Default::default()
        };
        let routed = institutional_access_landing_url(
            &empty,
            Some(&login_prefix),
            None,
            Some("https://www.nature.com/articles/s41586"),
            None,
        )
        .unwrap();
        assert_eq!(
            routed,
            "https://login.ezproxy.example.edu/login?url=https%3A%2F%2Fwww.nature.com%2Farticles%2Fs41586"
        );
        assert_eq!(
            institutional_sign_in_warmup_url(&empty, Some(&login_prefix)).as_deref(),
            Some("https://login.ezproxy.example.edu/login?url=https%3A%2F%2Fwww.nature.com%2F")
        );

        let bare_host = InstitutionSettings {
            name: "Bare Host U".to_owned(),
            proxy_prefix: Some("login.ezproxy.example.edu".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            institutional_access_landing_url(
                &empty,
                Some(&bare_host),
                None,
                Some("https://www.nature.com/articles/s41586"),
                None,
            )
            .as_deref(),
            Some("https://login.ezproxy.example.edu/login?url=https%3A%2F%2Fwww.nature.com%2Farticles%2Fs41586")
        );

        let template = InstitutionSettings {
            name: "Template U".to_owned(),
            proxy_prefix: Some("%h.ezproxy.example.edu/%p".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            institutional_access_landing_url(
                &empty,
                Some(&template),
                None,
                Some("https://www.nature.com/articles/s41586"),
                None,
            )
            .as_deref(),
            Some("https://www-nature-com.ezproxy.example.edu/articles/s41586")
        );
        assert_eq!(
            institutional_sign_in_warmup_url(&empty, Some(&template)).as_deref(),
            Some("https://www-nature-com.ezproxy.example.edu/")
        );
    }

    #[test]
    fn institutional_access_supports_shibboleth_and_proxy_config_fallback() {
        let empty = ProxyConfig::default();
        let shib = InstitutionSettings {
            id: Some("oxford".to_owned()),
            name: "University of Oxford".to_owned(),
            shibboleth_entity_id: Some("https://registry.shibboleth.ox.ac.uk/idp".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            institutional_access_landing_url(
                &empty,
                Some(&shib),
                Some("10.1038/nature12373"),
                Some("https://www.nature.com/articles/nature12373"),
                None,
            )
            .as_deref(),
            Some("https://www.nature.com/articles/nature12373")
        );
        let warmup = institutional_sign_in_warmup_url(&empty, Some(&shib)).unwrap();
        assert!(
            warmup.starts_with("https://sp.nature.com/saml/login?idp=https%3A%2F%2Fregistry.shibboleth.ox.ac.uk%2Fidp&targetUrl="),
            "{warmup}"
        );

        // ProxyConfig takes precedence when it matches, and supplies warmup when no institution is set.
        let cfg = config(&["publisher.test"]);
        let via_proxy = institutional_access_landing_url(
            &cfg,
            Some(&shib),
            None,
            Some("https://publisher.test/paper"),
            None,
        )
        .unwrap();
        assert!(via_proxy.starts_with("http://127.0.0.1:8080/"), "{via_proxy}");

        let proxy_warmup = institutional_sign_in_warmup_url(&cfg, None).unwrap();
        assert_eq!(proxy_warmup, "http://127.0.0.1:8080/publisher.test/");

        let disabled = InstitutionSettings {
            id: Some("none".to_owned()),
            name: "No institution".to_owned(),
            openathens_domain: Some("kcl.ac.uk".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            institutional_access_landing_url(
                &empty,
                Some(&disabled),
                None,
                Some("https://www.nature.com/articles/1"),
                None,
            ),
            None
        );
        assert_eq!(institutional_sign_in_warmup_url(&empty, Some(&disabled)), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fulltext_html_scraper_finds_citation_pdf_meta() {
        let html = r#"<!doctype html><html><head>
            <meta name="citation_title" content="Sample Paper">
            <meta name="citation_pdf_url" content="/articles/sample-2026.pdf">
        </head><body><a href="/articles/sample-2026.pdf">Download PDF</a></body></html>"#;
        let matched = extract_pdf_from_html(html, "https://journal.example.org/articles/sample");
        assert_eq!(
            matched.pdf_url.as_deref(),
            Some("https://journal.example.org/articles/sample-2026.pdf")
        );
        assert_eq!(matched.source, "citation_pdf_url");
    }

    /// Answers with the page or PDF at an address, and 404 elsewhere.
    #[cfg(not(target_arch = "wasm32"))]
    struct Site(&'static [(&'static str, &'static str)]);

    #[cfg(not(target_arch = "wasm32"))]
    impl HttpBackend for Site {
        fn send(&self, request: HttpRequest) -> CoreResult<HttpResponse> {
            assert!(!request.url.contains("search="), "searched by title: {}", request.url);
            let body = self.0.iter().find(|(url, _)| *url == request.url).map(|(_, body)| *body);
            Ok(HttpResponse {
                status: if body.is_some() { 200 } else { 404 },
                headers: BTreeMap::new(),
                body: body.unwrap_or("").as_bytes().to_vec(),
            })
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn unattended(site: &Site, limit: Duration) -> Option<Vec<u8>> {
        let page = Some("https://journal.example/a");
        download_pdf_unattended(site, &FullTextSettings::default(), "10.1234/a", page, limit).1
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_search_nobody_watches_takes_only_the_pdf_the_page_names_as_its_own() {
        const MINUTE: Duration = Duration::from_secs(60);
        let linked = Site(&[
            ("https://journal.example/a", r#"<a href="/other.pdf">Download PDF</a>"#),
            ("https://journal.example/other.pdf", "%PDF-other"),
        ]);
        let page = Some("https://journal.example/a");
        let asked = download_open_access_pdf_with(
            &linked, &FullTextSettings::default(), Some("10.1234/a"), "", page,
        );
        assert_eq!(asked.1.as_deref(), Some(b"%PDF-other".as_slice()));
        assert_eq!(unattended(&linked, MINUTE), None);

        let named = Site(&[
            (
                "https://journal.example/a",
                r#"<meta name="citation_pdf_url" content="/a.pdf"><a href="/other.pdf">Download PDF</a>"#,
            ),
            ("https://journal.example/a.pdf", "%PDF-a"),
            ("https://journal.example/other.pdf", "%PDF-other"),
        ]);
        assert_eq!(unattended(&named, MINUTE).as_deref(), Some(b"%PDF-a".as_slice()));
        assert_eq!(unattended(&named, Duration::ZERO), None, "asked after the time limit");
    }
}
