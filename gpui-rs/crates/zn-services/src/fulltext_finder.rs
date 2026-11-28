//! Open-access PDF resolver and landing-page scraper powered by `zn-connector::fulltext::scrape`
//! and `ureq` (Unpaywall -> OpenAlex -> landing page `<meta name="citation_pdf_url">` & link scoring).

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_base::traits::{HttpBackend, HttpRequest};
use zn_connector::fulltext::scrape::{SniffKind, extract_pdf_candidates, sniff_pdf_or_html};
use zn_connector::references::ids::normalize_doi;

#[cfg(not(target_arch = "wasm32"))]
use crate::http_client::UreqHttpBackend;
use crate::http_client::percent_encode;

/// Default email sent to Unpaywall / OpenAlex polite pools when none is customized.
const POLITE_EMAIL: &str = "zinc@zotero-next.local";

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
        let outcome = find_open_access_pdf_with(http, doi.as_deref(), &title, url.as_deref());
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
/// Resolution waterfall:
/// 1. Unpaywall API (when a valid DOI is provided)
/// 2. OpenAlex Works API (by DOI, or by title search fallback)
/// 3. Direct landing page fetch + `zn-connector::fulltext::scrape` (`citation_pdf_url` & link scoring)
#[cfg(not(target_arch = "wasm32"))]
pub fn find_open_access_pdf(
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> Result<FullTextMatch> {
    let http = UreqHttpBackend::web();
    find_open_access_pdf_with(&http, doi, title, url)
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
    let norm_doi = doi.and_then(normalize_doi);
    let mut best_landing = url
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(str::to_owned);

    // 1. Unpaywall (DOI required)
    if let Some(ref d) = norm_doi {
        if let Some(m) = query_unpaywall(http, d) {
            if m.pdf_url.is_some() {
                return Ok(m);
            }
            if best_landing.is_none() {
                best_landing = m.landing_url;
            }
        }
    }

    // 2. OpenAlex (by DOI or title search)
    if let Some(m) = query_openalex(http, norm_doi.as_deref(), title) {
        if m.pdf_url.is_some() {
            return Ok(m);
        }
        if best_landing.is_none() {
            best_landing = m.landing_url;
        }
    }

    // 3. Landing page fetch + HTML scraper / PDF sniffer
    let target_url = best_landing
        .clone()
        .or_else(|| norm_doi.as_ref().map(|d| format!("https://doi.org/{d}")));

    if let Some(ref page_url) = target_url {
        if let Some(m) = fetch_and_scrape_landing(http, page_url) {
            return Ok(m);
        }
    }

    Ok(FullTextMatch {
        pdf_url: None,
        source: "none".to_owned(),
        landing_url: target_url,
        candidates: Vec::new(),
        message: "No open-access PDF found across Unpaywall, OpenAlex, or landing page".to_owned(),
    })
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

fn query_unpaywall(http: &dyn HttpBackend, doi: &str) -> Option<FullTextMatch> {
    let url = format!(
        "https://api.unpaywall.org/v2/{}?email={}",
        percent_encode(doi),
        percent_encode(POLITE_EMAIL)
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
            "https://api.openalex.org/works?search={}&per-page=1&mailto={}",
            percent_encode(q),
            percent_encode(POLITE_EMAIL)
        );
        let list = http_get_json(http, &url)?;
        list.get("results")?.as_array()?.first()?.clone()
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
    let matched = extract_pdf_from_html(&html, url);
    if matched.pdf_url.is_some() {
        Some(matched)
    } else {
        None
    }
}
