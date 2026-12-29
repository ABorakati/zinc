//! Find Reference Updates & Preprint → Published Version-of-Record upgrade engine.
//!
//! Built natively over Zinc's synchronous, WASM-compatible `HttpBackend` trait and
//! `zn_connector` Crossref / OpenAlex / arXiv / PubMed / Europe PMC / Open Library resolvers.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, SqlBackend};
use zn_base::util::venue::preprint_server;
use zn_db::db::items::get_item_detail;

use crate::additems::identifiers::{find_arxiv_id, normalize_isbn};
use crate::additems::sources::{
    europe_pmc_to_item, fetch_arxiv, fetch_isbn, fetch_pmc, fetch_pubmed, identifiers_of,
};
use crate::references::ids::{normalize_doi, normalize_title, word_overlap};
use crate::references::sources::{
    compact_map, crossref_to_item, crossref_work, doi_in_path, encode_uri_component, get_json,
    reconstruct_abstract, strip_markup, with_mailto, NetOptions,
};

const OPENALEX_API: &str = "https://api.openalex.org";
const CROSSREF_API: &str = "https://api.crossref.org";
const EUROPE_PMC_API: &str = "https://www.ebi.ac.uk/europepmc/webservices/rest/search";

// -----------------------------------------------------------------------------
// Public types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeKind {
    Added,
    Updated,
    PreprintUpgrade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateCheckStatus {
    UpToDate,
    UpdatesAvailable,
    PreprintUpgraded,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldDiff {
    pub field: String,
    pub label: String,
    pub current: String,
    pub proposed: String,
    pub proposed_value: Value,
    pub change_kind: ChangeKind,
    pub selected_by_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreprintUpgradeInfo {
    pub preprint_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preprint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preprint_url: Option<String>,
    pub published_doi: String,
    pub resolved_via: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceUpdateProposal {
    pub item_key: String,
    pub item_title: String,
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preprint_upgrade: Option<PreprintUpgradeInfo>,
    pub diffs: Vec<FieldDiff>,
    pub matched_metadata: Map<String, Value>,
    pub status: UpdateCheckStatus,
}

#[derive(Debug, Clone, Default)]
pub struct ReferenceUpdateOptions {
    pub mailto: Option<String>,
    pub net: NetOptions,
}

// -----------------------------------------------------------------------------
// Preprint detection
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PreprintContext {
    source: String,
    preprint_doi: Option<String>,
    arxiv_id: Option<String>,
    preprint_url: Option<String>,
}

/// Returns true if a normalized lowercase DOI belongs to a known preprint server.
pub fn is_preprint_doi(doi: &str) -> bool {
    let d = doi.trim().to_ascii_lowercase();
    d.starts_with("10.48550/arxiv.")
        || d.starts_with("10.1101/")
        || d.starts_with("10.31219/")
        || d.starts_with("10.31234/")
        || d.starts_with("10.31235/")
        || d.starts_with("10.26434/")
        || d.starts_with("10.2139/ssrn")
        || d.starts_with("10.21203/")
        || d.starts_with("10.20944/")
        || d.starts_with("10.36227/")
        || d.starts_with("10.22541/")
        || d.starts_with("10.32388/")
}

fn preprint_source_from_doi(doi: &str) -> Option<&'static str> {
    let d = doi.trim().to_ascii_lowercase();
    if d.starts_with("10.48550/arxiv.") {
        Some("arXiv")
    } else if d.starts_with("10.1101/") {
        Some("bioRxiv / medRxiv")
    } else if d.starts_with("10.31234/") {
        Some("PsyArXiv")
    } else if d.starts_with("10.31235/") {
        Some("SocArXiv")
    } else if d.starts_with("10.31219/") {
        Some("OSF Preprints")
    } else if d.starts_with("10.26434/") {
        Some("ChemRxiv")
    } else if d.starts_with("10.2139/ssrn") {
        Some("SSRN")
    } else if d.starts_with("10.21203/") {
        Some("Research Square")
    } else if d.starts_with("10.20944/") {
        Some("Preprints.org")
    } else if d.starts_with("10.36227/") {
        Some("TechRxiv")
    } else if d.starts_with("10.22541/") {
        Some("Authorea")
    } else if d.starts_with("10.32388/") {
        Some("Qeios")
    } else {
        None
    }
}

fn detect_preprint(data: &Map<String, Value>) -> Option<PreprintContext> {
    let ids = identifiers_of(data);
    let item_type = field_str(data, "itemType");
    let url = non_empty_owned(field_str(data, "url"));

    // If the item is already a journalArticle with a non-preprint DOI and a publicationTitle,
    // treat it as already published unless its DOI itself is a preprint DOI.
    let doi_is_preprint = ids.doi.as_deref().is_some_and(is_preprint_doi);
    if item_type == "journalArticle"
        && !doi_is_preprint
        && ids.doi.is_some()
        && !field_str(data, "publicationTitle").is_empty()
    {
        return None;
    }

    let server_from_venue = preprint_server(data);
    let server_from_doi = ids.doi.as_deref().and_then(preprint_source_from_doi);
    let has_arxiv = ids.arxiv.is_some();
    let is_preprint_type = matches!(item_type, "preprint" | "report" | "manuscript");

    if server_from_venue.is_none() && server_from_doi.is_none() && !has_arxiv && !is_preprint_type {
        return None;
    }

    let source = server_from_venue
        .or(if has_arxiv { Some("arXiv") } else { None })
        .or(server_from_doi)
        .or_else(|| {
            let repo = field_str(data, "repository");
            (!repo.is_empty()).then_some(repo)
        })
        .unwrap_or("Preprint")
        .to_owned();

    let preprint_doi = ids.doi.filter(|d| is_preprint_doi(d) || is_preprint_type);

    Some(PreprintContext {
        source,
        preprint_doi,
        arxiv_id: ids.arxiv,
        preprint_url: url,
    })
}

// -----------------------------------------------------------------------------
// OpenAlex & Europe PMC helpers
// -----------------------------------------------------------------------------

fn oa_split_name(display: &str) -> Value {
    let t = display.trim();
    if let Some((last, first)) = t.split_once(',') {
        return serde_json::json!({
            "creatorType": "author",
            "firstName": first.trim(),
            "lastName": last.trim(),
        });
    }
    let parts: Vec<&str> = t.split_whitespace().collect();
    if parts.len() < 2 {
        return serde_json::json!({
            "creatorType": "author",
            "name": t,
        });
    }
    serde_json::json!({
        "creatorType": "author",
        "firstName": parts[..parts.len() - 1].join(" "),
        "lastName": parts[parts.len() - 1],
    })
}

fn oa_extract_pmid(ids: &Value) -> Option<String> {
    let raw = ids.get("pmid")?.as_str()?;
    let trimmed = raw.trim().trim_end_matches('/');
    let digits = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let digits: String = digits.chars().filter(|c| c.is_ascii_digit()).collect();
    (!digits.is_empty()).then_some(digits)
}

fn oa_extract_pmcid(ids: &Value) -> Option<String> {
    let raw = ids.get("pmcid")?.as_str()?;
    let upper = raw.to_ascii_uppercase();
    let idx = upper.find("PMC")?;
    let digits: String = upper[idx + 3..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then(|| format!("PMC{digits}"))
}

fn oa_work_type_to_item_type(oa_type: Option<&str>) -> &'static str {
    match oa_type.unwrap_or("") {
        "article" | "review" | "letter" | "editorial" | "erratum" => "journalArticle",
        "preprint" => "preprint",
        "book" | "monograph" => "book",
        "book-chapter" => "bookSection",
        "proceedings-article" => "conferencePaper",
        "dissertation" => "thesis",
        "report" => "report",
        "dataset" => "dataset",
        _ => "journalArticle",
    }
}

fn oa_published_location(w: &Value) -> Option<&Value> {
    let is_published_loc = |loc: &Value| -> bool {
        let ver = loc.get("version").and_then(Value::as_str).unwrap_or("");
        let src_type = loc
            .get("source")
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let src_name = loc
            .get("source")
            .and_then(|s| s.get("display_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_pub_flag = loc
            .get("is_published")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let looks_journal = src_type == "journal"
            || (!src_name.is_empty() && src_type != "repository" && ver == "publishedVersion");
        (ver == "publishedVersion" || is_pub_flag) && looks_journal
    };

    if let Some(pl) = w.get("primary_location").filter(|l| is_published_loc(l)) {
        return Some(pl);
    }
    if let Some(bl) = w.get("best_oa_location").filter(|l| is_published_loc(l)) {
        return Some(bl);
    }
    if let Some(locs) = w.get("locations").and_then(Value::as_array) {
        for loc in locs {
            if is_published_loc(loc) {
                return Some(loc);
            }
        }
    }
    None
}

fn oa_published_doi(w: &Value, preprint_doi: Option<&str>) -> Option<String> {
    let pre_norm = preprint_doi.and_then(normalize_doi);
    let is_better_doi = |cand: &str| -> bool {
        !is_preprint_doi(cand) && pre_norm.as_deref() != Some(cand)
    };

    // Check top-level `doi` and `ids.doi`.
    let top_doi = w
        .get("doi")
        .and_then(Value::as_str)
        .and_then(normalize_doi)
        .or_else(|| {
            w.get("ids")
                .and_then(|ids| ids.get("doi"))
                .and_then(Value::as_str)
                .and_then(normalize_doi)
        });

    let pub_loc = oa_published_location(w);

    if let Some(ref d) = top_doi
        && is_better_doi(d)
    {
        // Confirm work is either a published article or has a publishedVersion location.
        let work_type = w.get("type").and_then(Value::as_str).unwrap_or("");
        if pub_loc.is_some()
            || matches!(
                work_type,
                "article" | "review" | "letter" | "editorial" | "proceedings-article" | "book-chapter"
            )
        {
            return Some(d.clone());
        }
    }

    // Check landing_page_url / doi inside published location or locations list.
    if let Some(loc) = pub_loc {
        if let Some(d) = loc
            .get("doi")
            .and_then(Value::as_str)
            .and_then(normalize_doi)
            .filter(|d| is_better_doi(d))
        {
            return Some(d);
        }
        if let Some(d) = loc
            .get("landing_page_url")
            .and_then(Value::as_str)
            .and_then(normalize_doi)
            .filter(|d| is_better_doi(d))
        {
            return Some(d);
        }
    }

    None
}

pub fn openalex_work_to_item(w: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let pub_loc = oa_published_location(w);
    let loc = pub_loc.or_else(|| w.get("primary_location"));

    let mut item_type = oa_work_type_to_item_type(w.get("type").and_then(Value::as_str));
    if pub_loc.is_some() && item_type == "preprint" {
        item_type = "journalArticle";
    }
    out.insert("itemType".into(), Value::String(item_type.to_owned()));

    if let Some(title) = w
        .get("title")
        .or_else(|| w.get("display_name"))
        .and_then(Value::as_str)
        .map(strip_markup)
        .filter(|s| !s.is_empty())
    {
        out.insert("title".into(), Value::String(title));
    }

    let creators: Vec<Value> = w
        .get("authorships")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("author")
                        .and_then(|au| au.get("display_name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(oa_split_name)
                })
                .collect()
        })
        .unwrap_or_default();
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }

    if let Some(doi) = w
        .get("doi")
        .and_then(Value::as_str)
        .and_then(normalize_doi)
        .or_else(|| {
            w.get("ids")
                .and_then(|i| i.get("doi"))
                .and_then(Value::as_str)
                .and_then(normalize_doi)
        })
    {
        out.insert("DOI".into(), Value::String(doi.clone()));
        out.insert("url".into(), Value::String(format!("https://doi.org/{doi}")));
    } else if let Some(u) = loc
        .and_then(|l| l.get("landing_page_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.insert("url".into(), Value::String(u.to_owned()));
    }

    if let Some(src) = loc.and_then(|l| l.get("source")) {
        if let Some(venue) = src
            .get("display_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if item_type == "preprint" {
                out.insert("repository".into(), Value::String(venue.to_owned()));
            } else {
                out.insert("publicationTitle".into(), Value::String(venue.to_owned()));
            }
        }
        if let Some(issn) = src
            .get("issn_l")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                src.get("issn")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
        {
            out.insert("ISSN".into(), Value::String(issn.to_owned()));
        }
        if let Some(pub_org) = src
            .get("host_organization_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert("publisher".into(), Value::String(pub_org.to_owned()));
        }
    }

    if let Some(biblio) = w.get("biblio") {
        if let Some(vol) = biblio.get("volume").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.insert("volume".into(), Value::String(vol.to_owned()));
        }
        if let Some(iss) = biblio.get("issue").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.insert("issue".into(), Value::String(iss.to_owned()));
        }
        let fp = biblio
            .get("first_page")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let lp = biblio
            .get("last_page")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        match (fp, lp) {
            (Some(f), Some(l)) if f != l => {
                out.insert("pages".into(), Value::String(format!("{f}-{l}")));
            }
            (Some(f), _) => {
                out.insert("pages".into(), Value::String(f.to_owned()));
            }
            _ => {}
        }
    }

    if let Some(date) = w
        .get("publication_date")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            w.get("publication_year")
                .and_then(Value::as_i64)
                .map(|y| y.to_string())
        })
    {
        out.insert("date".into(), Value::String(date));
    }

    if let Some(lang) = w.get("language").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert("language".into(), Value::String(lang.to_owned()));
    }

    if let Some(abs) = reconstruct_abstract(w.get("abstract_inverted_index")) {
        out.insert("abstractNote".into(), Value::String(abs));
    }

    if let Some(ids) = w.get("ids") {
        let mut extra_lines = Vec::new();
        if let Some(pmid) = oa_extract_pmid(ids) {
            extra_lines.push(format!("PMID: {pmid}"));
        }
        if let Some(pmcid) = oa_extract_pmcid(ids) {
            extra_lines.push(format!("PMCID: {pmcid}"));
        }
        if !extra_lines.is_empty() {
            out.insert("extra".into(), Value::String(extra_lines.join("\n")));
        }
    }

    compact_map(out)
}

fn fetch_openalex_by_doi(
    http: &dyn HttpBackend,
    doi: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Value>> {
    let url = with_mailto(
        &format!("{OPENALEX_API}/works/https://doi.org/{}", doi_in_path(doi)),
        mailto,
    );
    get_json(http, &url, opts)
}

fn first_author_surname(data: &Map<String, Value>) -> Option<String> {
    let first = data.get("creators")?.as_array()?.first()?.as_object()?;
    if let Some(last) = first
        .get("lastName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(last.to_lowercase());
    }
    let name = first.get("name").and_then(Value::as_str)?.trim();
    name.split_whitespace()
        .last()
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

fn oa_work_matches_author(w: &Value, surname_lower: &str) -> bool {
    let Some(arr) = w.get("authorships").and_then(Value::as_array) else {
        return true;
    };
    if arr.is_empty() {
        return true;
    }
    arr.iter().any(|a| {
        a.get("author")
            .and_then(|au| au.get("display_name"))
            .and_then(Value::as_str)
            .is_some_and(|n| n.to_lowercase().contains(surname_lower))
    })
}

fn titles_match(a: &str, b: &str) -> bool {
    let na = normalize_title(a);
    let nb = normalize_title(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    let count_a = na.split(' ').filter(|w| !w.is_empty()).count();
    let count_b = nb.split(' ').filter(|w| !w.is_empty()).count();
    if count_a < 3 || count_b < 3 {
        return false;
    }
    word_overlap(&na, &nb) >= 0.85 && word_overlap(&nb, &na) >= 0.85
}

fn fetch_openalex_by_title(
    http: &dyn HttpBackend,
    title: &str,
    first_author: Option<&str>,
    prefer_published: bool,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Value>> {
    let query = match first_author {
        Some(au) if !au.is_empty() => format!("{title} {au}"),
        _ => title.to_owned(),
    };
    let url = with_mailto(
        &format!(
            "{OPENALEX_API}/works?search={}&per-page=5",
            encode_uri_component(&query)
        ),
        mailto,
    );
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let Some(results) = res.get("results").and_then(Value::as_array) else {
        return Ok(None);
    };
    let mut fallback: Option<Value> = None;
    for w in results {
        let got_title = w
            .get("title")
            .or_else(|| w.get("display_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !titles_match(title, got_title) {
            continue;
        }
        if let Some(au) = first_author
            && !oa_work_matches_author(w, au)
        {
            continue;
        }
        if prefer_published && oa_published_doi(w, None).is_some() {
            return Ok(Some(w.clone()));
        }
        if fallback.is_none() {
            fallback = Some(w.clone());
        }
    }
    Ok(fallback)
}

fn fetch_europe_pmc_by_doi(
    http: &dyn HttpBackend,
    doi: &str,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let q = encode_uri_component(&format!("DOI:\"{doi}\""));
    let url = format!("{EUROPE_PMC_API}?query={q}&format=json&resultType=core&pageSize=3");
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let Some(results) = res
        .get("resultList")
        .and_then(|rl| rl.get("result"))
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    let picked = results
        .iter()
        .find(|r| r.get("source").and_then(Value::as_str) == Some("MED"))
        .or_else(|| results.first());
    Ok(picked
        .filter(|r| r.get("title").and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
        .map(europe_pmc_to_item))
}

fn fetch_europe_pmc_by_title(
    http: &dyn HttpBackend,
    title: &str,
    first_author: Option<&str>,
    require_published: bool,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let norm = normalize_title(title);
    if norm.split(' ').filter(|w| !w.is_empty()).count() < 3 {
        return Ok(None);
    }
    let raw_q = format!("TITLE:\"{}\"", title.replace('"', ""));
    let q = encode_uri_component(&raw_q);
    let url = format!("{EUROPE_PMC_API}?query={q}&format=json&resultType=core&pageSize=5");
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let Some(results) = res
        .get("resultList")
        .and_then(|rl| rl.get("result"))
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    for r in results {
        let got_title = r.get("title").and_then(Value::as_str).unwrap_or("");
        if !titles_match(title, got_title) {
            continue;
        }
        if let Some(au) = first_author {
            let author_str = r
                .get("authorString")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            if !author_str.is_empty() && !author_str.contains(au) {
                continue;
            }
        }
        let source = r.get("source").and_then(Value::as_str).unwrap_or("");
        let is_preprint_rec = source.eq_ignore_ascii_case("PPR");
        let doi = r.get("doi").and_then(Value::as_str).and_then(normalize_doi);
        if require_published {
            if is_preprint_rec {
                continue;
            }
            if doi.as_deref().is_some_and(is_preprint_doi) {
                continue;
            }
            if doi.is_none() && r.get("pmid").and_then(Value::as_str).is_none() {
                continue;
            }
        }
        return Ok(Some(europe_pmc_to_item(r)));
    }
    Ok(None)
}

fn fetch_crossref_by_title(
    http: &dyn HttpBackend,
    title: &str,
    first_author: Option<&str>,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<(String, Value)>> {
    let norm = normalize_title(title);
    if norm.split(' ').filter(|w| !w.is_empty()).count() < 3 {
        return Ok(None);
    }
    let head: String = title.chars().take(300).collect();
    let mut url = format!(
        "{CROSSREF_API}/works?query.title={}&rows=3",
        encode_uri_component(&head)
    );
    if let Some(au) = first_author
        && !au.is_empty()
    {
        url.push_str("&query.author=");
        url.push_str(&encode_uri_component(au));
    }
    let url = with_mailto(&url, mailto);
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let Some(items) = res
        .get("message")
        .and_then(|m| m.get("items"))
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    for it in items {
        let got_title = it
            .get("title")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(strip_markup)
            .unwrap_or_default();
        if !titles_match(title, &got_title) {
            continue;
        }
        if let Some(au) = first_author
            && let Some(authors) = it.get("author").and_then(Value::as_array)
            && !authors.is_empty()
        {
            let matched = authors.iter().any(|a| {
                a.get("family")
                    .and_then(Value::as_str)
                    .or_else(|| a.get("name").and_then(Value::as_str))
                    .is_some_and(|s| s.to_lowercase().contains(au))
            });
            if !matched {
                continue;
            }
        }
        if let Some(doi) = it.get("DOI").and_then(Value::as_str).and_then(normalize_doi) {
            return Ok(Some((doi, it.clone())));
        }
    }
    Ok(None)
}

// -----------------------------------------------------------------------------
// Preprint -> Published resolution
// -----------------------------------------------------------------------------

struct ResolvedPublished {
    info: PreprintUpgradeInfo,
    crossref_work: Option<Value>,
    openalex_work: Option<Value>,
    europe_pmc_item: Option<Map<String, Value>>,
}

fn extract_relation_dois(rel: &Value, key: &str) -> Vec<String> {
    rel.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|entry| {
                    entry
                        .get("id-type")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t.eq_ignore_ascii_case("doi"))
                })
                .filter_map(|entry| entry.get("id").and_then(Value::as_str))
                .filter_map(normalize_doi)
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_published_version(
    http: &dyn HttpBackend,
    data: &Map<String, Value>,
    pre: &PreprintContext,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> Option<ResolvedPublished> {
    let preprint_id = pre
        .arxiv_id
        .as_ref()
        .map(|id| format!("arXiv:{id}"))
        .or_else(|| pre.preprint_doi.clone());
    let title = field_str(data, "title");
    let first_au = first_author_surname(data);

    // 1. Crossref `/works/{doi}` `message.relation["is-preprint-of"]` (and `is-version-of`/`has-version`).
    if let Some(ref pdoi) = pre.preprint_doi
        && let Ok(Some(msg)) = crossref_work(http, pdoi, mailto, opts)
        && let Some(rel) = msg.get("relation")
    {
        for cand in extract_relation_dois(rel, "is-preprint-of") {
            if cand != *pdoi && !is_preprint_doi(&cand) {
                return Some(ResolvedPublished {
                    info: PreprintUpgradeInfo {
                        preprint_source: pre.source.clone(),
                        preprint_id,
                        preprint_url: pre.preprint_url.clone(),
                        published_doi: cand,
                        resolved_via: "Crossref (is-preprint-of)".to_owned(),
                    },
                    crossref_work: None,
                    openalex_work: None,
                    europe_pmc_item: None,
                });
            }
        }
        for rel_key in ["is-version-of", "has-version"] {
            for cand in extract_relation_dois(rel, rel_key) {
                if cand == *pdoi || is_preprint_doi(&cand) {
                    continue;
                }
                if let Ok(Some(target)) = crossref_work(http, &cand, mailto, opts) {
                    let ty = target.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(ty, "journal-article" | "proceedings-article" | "book-chapter") {
                        return Some(ResolvedPublished {
                            info: PreprintUpgradeInfo {
                                preprint_source: pre.source.clone(),
                                preprint_id,
                                preprint_url: pre.preprint_url.clone(),
                                published_doi: cand,
                                resolved_via: format!("Crossref ({rel_key})"),
                            },
                            crossref_work: Some(target),
                            openalex_work: None,
                            europe_pmc_item: None,
                        });
                    }
                }
            }
        }
    }

    // 2. arXiv Atom `<arxiv:doi>`.
    if let Some(ref aid) = pre.arxiv_id
        && let Ok(Some(arx_item)) = fetch_arxiv(http, aid, opts)
        && let Some(cand) = arx_item
            .get("DOI")
            .and_then(Value::as_str)
            .and_then(normalize_doi)
        && !is_preprint_doi(&cand)
    {
        return Some(ResolvedPublished {
            info: PreprintUpgradeInfo {
                preprint_source: pre.source.clone(),
                preprint_id,
                preprint_url: pre.preprint_url.clone(),
                published_doi: cand,
                resolved_via: "arXiv".to_owned(),
            },
            crossref_work: None,
            openalex_work: None,
            europe_pmc_item: None,
        });
    }

    // 3. OpenAlex `/works/https://doi.org/{doi}` or title + first-author query.
    let oa_by_doi = pre
        .preprint_doi
        .as_deref()
        .and_then(|d| fetch_openalex_by_doi(http, d, mailto, opts).ok().flatten());
    if let Some(work) = oa_by_doi
        && let Some(pub_doi) = oa_published_doi(&work, pre.preprint_doi.as_deref())
    {
        return Some(ResolvedPublished {
            info: PreprintUpgradeInfo {
                preprint_source: pre.source.clone(),
                preprint_id,
                preprint_url: pre.preprint_url.clone(),
                published_doi: pub_doi,
                resolved_via: "OpenAlex".to_owned(),
            },
            crossref_work: None,
            openalex_work: Some(work),
            europe_pmc_item: None,
        });
    }
    if !title.is_empty()
        && let Ok(Some(work)) =
            fetch_openalex_by_title(http, title, first_au.as_deref(), true, mailto, opts)
        && let Some(pub_doi) = oa_published_doi(&work, pre.preprint_doi.as_deref())
    {
        return Some(ResolvedPublished {
            info: PreprintUpgradeInfo {
                preprint_source: pre.source.clone(),
                preprint_id,
                preprint_url: pre.preprint_url.clone(),
                published_doi: pub_doi,
                resolved_via: "OpenAlex".to_owned(),
            },
            crossref_work: None,
            openalex_work: Some(work),
            europe_pmc_item: None,
        });
    }

    // 4. Europe PMC / PubMed DOI or title fallback.
    if !title.is_empty()
        && let Ok(Some(epmc)) =
            fetch_europe_pmc_by_title(http, title, first_au.as_deref(), true, opts)
        && let Some(pub_doi) = epmc
            .get("DOI")
            .and_then(Value::as_str)
            .and_then(normalize_doi)
            .filter(|d| !is_preprint_doi(d) && pre.preprint_doi.as_deref() != Some(d.as_str()))
    {
        return Some(ResolvedPublished {
            info: PreprintUpgradeInfo {
                preprint_source: pre.source.clone(),
                preprint_id,
                preprint_url: pre.preprint_url.clone(),
                published_doi: pub_doi,
                resolved_via: "Europe PMC".to_owned(),
            },
            crossref_work: None,
            openalex_work: None,
            europe_pmc_item: Some(epmc),
        });
    }

    None
}

// -----------------------------------------------------------------------------
// Merging authoritative metadata across sources
// -----------------------------------------------------------------------------

fn merge_extra_field(target: &mut Map<String, Value>, incoming_extra: &str) {
    let current = target
        .get("extra")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let merged = merge_extra_lines(&current, incoming_extra, false);
    if !merged.is_empty() {
        target.insert("extra".into(), Value::String(merged));
    }
}

/// Merge candidate metadata into `acc`, filling missing fields (and enriching `extra` identifiers).
fn merge_candidate(acc: &mut Map<String, Value>, cand: &Map<String, Value>) {
    for (k, v) in cand {
        if k == "tags" {
            continue;
        }
        if k == "extra" {
            if let Some(s) = v.as_str()
                && !s.trim().is_empty()
            {
                merge_extra_field(acc, s);
            }
            continue;
        }
        if k == "creators" {
            let acc_empty = acc
                .get("creators")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if acc_empty && v.as_array().is_some_and(|a| !a.is_empty()) {
                acc.insert(k.clone(), v.clone());
            }
            continue;
        }
        let acc_missing = acc
            .get(k)
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty());
        let cand_present = v.as_str().is_some_and(|s| !s.trim().is_empty());
        if acc_missing && cand_present {
            acc.insert(k.clone(), v.clone());
        } else if k == "date"
            && let (Some(old_d), Some(new_d)) = (acc.get(k).and_then(Value::as_str), v.as_str())
            && new_d.len() > old_d.len()
            && new_d.starts_with(old_d)
        {
            acc.insert(k.clone(), Value::String(new_d.to_owned()));
        }
    }
}

fn push_unique_source(sources: &mut Vec<String>, name: &str) {
    if !sources.iter().any(|s| s == name) {
        sources.push(name.to_owned());
    }
}

// -----------------------------------------------------------------------------
// Main entry point: find_reference_updates
// -----------------------------------------------------------------------------

/// Query scholarly metadata APIs for updates to `current_item` (including preprint → published
/// upgrades) and compute field-level diffs. Runs synchronously over `http: &dyn HttpBackend`.
pub fn find_reference_updates(
    http: &dyn HttpBackend,
    current_item: &Map<String, Value>,
    opts: &ReferenceUpdateOptions,
) -> CoreResult<ReferenceUpdateProposal> {
    let item_key = field_str(current_item, "key").to_owned();
    let current_title = field_str(current_item, "title").to_owned();
    let mailto = opts.mailto.as_deref();
    let net = &opts.net;

    let ids = identifiers_of(current_item);
    let preprint_ctx = detect_preprint(current_item);

    let mut sources: Vec<String> = Vec::new();
    let mut merged: Map<String, Value> = Map::new();
    let mut preprint_upgrade: Option<PreprintUpgradeInfo> = None;

    // 1. Preprint -> Published Version-of-Record upgrade check.
    let mut resolved_doi = ids.doi.clone();
    let mut cached_cr: Option<Value> = None;
    let mut cached_oa: Option<Value> = None;
    let mut cached_epmc: Option<Map<String, Value>> = None;

    if let Some(ref pre) = preprint_ctx
        && let Some(resolved) = resolve_published_version(http, current_item, pre, mailto, net)
    {
        resolved_doi = Some(resolved.info.published_doi.clone());
        cached_cr = resolved.crossref_work;
        cached_oa = resolved.openalex_work;
        cached_epmc = resolved.europe_pmc_item;
        preprint_upgrade = Some(resolved.info);
    }

    let item_type = field_str(current_item, "itemType");
    let is_book = item_type == "book" || !ids.isbns.is_empty();

    // 2. Book / ISBN path (Open Library / Google Books first).
    if is_book {
        for isbn in &ids.isbns {
            if let Ok(Some(book_item)) = fetch_isbn(http, isbn, net) {
                let src = if book_item
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|u| u.contains("openlibrary.org"))
                {
                    "Open Library"
                } else {
                    "Google Books"
                };
                push_unique_source(&mut sources, src);
                merge_candidate(&mut merged, &book_item);
                break;
            }
        }
    }

    // 3. Crossref by DOI (primary for articles & upgraded preprints).
    if let Some(ref doi) = resolved_doi
        && !doi.to_ascii_lowercase().starts_with("10.48550/arxiv.")
    {
        let cr_msg = match cached_cr.take() {
            Some(m) => Some(m),
            None => crossref_work(http, doi, mailto, net).ok().flatten(),
        };
        if let Some(msg) = cr_msg {
            let item = crossref_to_item(&msg, doi);
            if !item.is_empty() {
                push_unique_source(&mut sources, "Crossref");
                merge_candidate(&mut merged, &item);
            }
        }
    }

    // 4. PubMed by existing PMID.
    if let Some(ref pmid) = ids.pmid
        && let Ok(Some(pm_item)) = fetch_pubmed(http, pmid, mailto, net)
    {
        push_unique_source(&mut sources, "PubMed");
        merge_candidate(&mut merged, &pm_item);
        if resolved_doi.is_none() {
            resolved_doi = pm_item
                .get("DOI")
                .and_then(Value::as_str)
                .and_then(normalize_doi);
        }
    }

    // 5. Europe PMC by PMCID, DOI, or cached upgrade result (fills PMID/PMCID/journalAbbreviation/pages/abstract).
    if let Some(epmc) = cached_epmc.take() {
        push_unique_source(&mut sources, "Europe PMC");
        merge_candidate(&mut merged, &epmc);
    } else if let Some(ref pmcid) = ids.pmcid
        && let Ok(Some(epmc)) = fetch_pmc(http, pmcid, net)
    {
        push_unique_source(&mut sources, "Europe PMC");
        merge_candidate(&mut merged, &epmc);
    } else if let Some(ref doi) = resolved_doi
        && !is_preprint_doi(doi)
        && let Ok(Some(epmc)) = fetch_europe_pmc_by_doi(http, doi, net)
    {
        push_unique_source(&mut sources, "Europe PMC");
        merge_candidate(&mut merged, &epmc);
    }

    // 6. OpenAlex by DOI (or cached upgrade result) to fill any remaining fields (PMID, PMCID, ISSN, pages, abstract).
    let oa_work = match cached_oa.take() {
        Some(w) => Some(w),
        None => resolved_doi
            .as_deref()
            .filter(|d| !is_preprint_doi(d) || preprint_upgrade.is_none())
            .and_then(|d| fetch_openalex_by_doi(http, d, mailto, net).ok().flatten()),
    };
    if let Some(w) = oa_work {
        let oa_item = openalex_work_to_item(&w);
        if !oa_item.is_empty() {
            push_unique_source(&mut sources, "OpenAlex");
            merge_candidate(&mut merged, &oa_item);
        }
    }

    // 7. If an arXiv preprint did NOT upgrade to a published version, enrich directly from arXiv.
    if preprint_upgrade.is_none()
        && let Some(ref aid) = ids.arxiv
        && let Ok(Some(arx_item)) = fetch_arxiv(http, aid, net)
    {
        push_unique_source(&mut sources, "arXiv");
        merge_candidate(&mut merged, &arx_item);
    }

    // 8. If we still haven't found metadata (no DOI/ISBN/PMID/arXiv), fall back to title + author lookup.
    if merged.is_empty() && !current_title.is_empty() {
        let first_au = first_author_surname(current_item);
        if let Ok(Some((found_doi, cr_item_raw))) =
            fetch_crossref_by_title(http, &current_title, first_au.as_deref(), mailto, net)
        {
            push_unique_source(&mut sources, "Crossref");
            let cr_item = crossref_to_item(&cr_item_raw, &found_doi);
            merge_candidate(&mut merged, &cr_item);
            if !is_preprint_doi(&found_doi)
                && let Ok(Some(epmc)) = fetch_europe_pmc_by_doi(http, &found_doi, net)
            {
                push_unique_source(&mut sources, "Europe PMC");
                merge_candidate(&mut merged, &epmc);
            }
        }
        if merged.is_empty()
            && let Ok(Some(oa_w)) = fetch_openalex_by_title(
                http,
                &current_title,
                first_au.as_deref(),
                false,
                mailto,
                net,
            )
        {
            push_unique_source(&mut sources, "OpenAlex");
            let oa_item = openalex_work_to_item(&oa_w);
            merge_candidate(&mut merged, &oa_item);
        }
        if merged.is_empty()
            && let Ok(Some(epmc)) =
                fetch_europe_pmc_by_title(http, &current_title, first_au.as_deref(), false, net)
        {
            push_unique_source(&mut sources, "Europe PMC");
            merge_candidate(&mut merged, &epmc);
        }
    }

    // 9. If Europe PMC or OpenAlex discovered a PMID we didn't have, optionally enrich from PubMed
    // when journalAbbreviation or pages/abstract is still missing.
    let merged_ids = identifiers_of(&merged);
    let need_pubmed_enrich = merged.get("journalAbbreviation").is_none()
        || merged.get("pages").is_none()
        || merged.get("abstractNote").is_none();
    if need_pubmed_enrich
        && let Some(ref discovered_pmid) = merged_ids.pmid
        && ids.pmid.as_deref() != Some(discovered_pmid.as_str())
        && let Ok(Some(pm_item)) = fetch_pubmed(http, discovered_pmid, mailto, net)
    {
        push_unique_source(&mut sources, "PubMed");
        merge_candidate(&mut merged, &pm_item);
    }

    // For a preprint upgrade, force target itemType to `journalArticle` if Crossref/OpenAlex left it as `preprint` or empty.
    if let Some(ref up) = preprint_upgrade {
        if merged
            .get("itemType")
            .and_then(Value::as_str)
            .is_none_or(|t| t.is_empty() || t == "preprint")
        {
            merged.insert("itemType".into(), Value::String("journalArticle".into()));
        }
        if merged
            .get("DOI")
            .and_then(Value::as_str)
            .is_none_or(|d| d.is_empty() || is_preprint_doi(d))
        {
            merged.insert("DOI".into(), Value::String(up.published_doi.clone()));
        }
    }

    if merged.is_empty() {
        return Ok(ReferenceUpdateProposal {
            item_key,
            item_title: current_title,
            sources,
            preprint_upgrade,
            diffs: Vec::new(),
            matched_metadata: merged,
            status: UpdateCheckStatus::NotFound,
        });
    }

    let diffs = compute_field_diffs(current_item, &merged, preprint_upgrade.as_ref());
    let status = if diffs.is_empty() {
        UpdateCheckStatus::UpToDate
    } else if preprint_upgrade.is_some() {
        UpdateCheckStatus::PreprintUpgraded
    } else {
        UpdateCheckStatus::UpdatesAvailable
    };

    let display_title = if !current_title.is_empty() {
        current_title
    } else {
        field_str(&merged, "title").to_owned()
    };

    Ok(ReferenceUpdateProposal {
        item_key,
        item_title: display_title,
        sources,
        preprint_upgrade,
        diffs,
        matched_metadata: merged,
        status,
    })
}

// -----------------------------------------------------------------------------
// Diff computation
// -----------------------------------------------------------------------------

fn field_str<'a>(m: &'a Map<String, Value>, key: &str) -> &'a str {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn non_empty_owned(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn item_type_display(ty: &str) -> &str {
    match ty {
        "journalArticle" => "Journal Article",
        "preprint" => "Preprint",
        "book" => "Book",
        "bookSection" => "Book Section",
        "conferencePaper" => "Conference Paper",
        "thesis" => "Thesis",
        "report" => "Report",
        "manuscript" => "Manuscript",
        "dataset" => "Dataset",
        "webpage" => "Web Page",
        other => other,
    }
}

fn field_label(field: &str) -> &'static str {
    match field {
        "itemType" => "Item Type",
        "title" => "Title",
        "creators" => "Creators",
        "publicationTitle" => "Publication",
        "bookTitle" => "Book Title",
        "proceedingsTitle" => "Proceedings Title",
        "journalAbbreviation" => "Journal Abbr.",
        "volume" => "Volume",
        "issue" => "Issue",
        "pages" => "Pages",
        "date" => "Date",
        "DOI" => "DOI",
        "PMID" => "PMID",
        "PMCID" => "PMCID",
        "ISSN" => "ISSN",
        "ISBN" => "ISBN",
        "publisher" => "Publisher",
        "place" => "Place",
        "edition" => "Edition",
        "numPages" => "# of Pages",
        "language" => "Language",
        "abstractNote" => "Abstract",
        "url" => "URL",
        "extra" => "Extra (Preprint Archive)",
        _ => "Field",
    }
}

fn values_effectively_equal(field: &str, cur: &str, prop: &str) -> bool {
    if cur == prop {
        return true;
    }
    match field {
        "DOI" => normalize_doi(cur) == normalize_doi(prop),
        "ISBN" => normalize_isbn(cur) == normalize_isbn(prop),
        "ISSN" => {
            cur.replace('-', "").eq_ignore_ascii_case(&prop.replace('-', ""))
        }
        "title" | "publicationTitle" | "abstractNote" | "publisher" => {
            collapse_ws(cur).trim_end_matches('.') == collapse_ws(prop).trim_end_matches('.')
        }
        "url" => {
            let strip_scheme = |u: &str| {
                u.trim()
                    .trim_end_matches('/')
                    .strip_prefix("https://")
                    .or_else(|| u.trim().trim_end_matches('/').strip_prefix("http://"))
                    .unwrap_or(u.trim())
                    .to_ascii_lowercase()
            };
            strip_scheme(cur) == strip_scheme(prop)
        }
        _ => collapse_ws(cur) == collapse_ws(prop),
    }
}

fn format_creators(arr: &[Value]) -> String {
    arr.iter()
        .filter_map(|c| {
            let obj = c.as_object()?;
            let last = obj.get("lastName").and_then(Value::as_str).unwrap_or("").trim();
            let first = obj.get("firstName").and_then(Value::as_str).unwrap_or("").trim();
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if !last.is_empty() {
                if !first.is_empty() {
                    Some(format!("{last}, {first}"))
                } else {
                    Some(last.to_owned())
                }
            } else if !name.is_empty() {
                Some(name.to_owned())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn creator_surname(c: &Value) -> String {
    let Some(obj) = c.as_object() else {
        return String::new();
    };
    if let Some(last) = obj
        .get("lastName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return last.to_lowercase();
    }
    obj.get("name")
        .and_then(Value::as_str)
        .and_then(|n| n.split_whitespace().last())
        .map(str::to_lowercase)
        .unwrap_or_default()
}

fn is_initials_only(first: &str) -> bool {
    let cleaned: String = first
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '.' && *c != '-')
        .collect();
    !cleaned.is_empty() && cleaned.chars().count() <= 3 && cleaned.chars().all(|c| c.is_uppercase())
}

/// Only propose replacing creators when current creators are missing or clearly incomplete
/// (truncated list of the same authors, or initials-only / single-string names upgraded to full names).
fn should_propose_creators(current: &[Value], proposed: &[Value]) -> bool {
    if proposed.is_empty() {
        return false;
    }
    if current.is_empty() {
        return true;
    }
    if format_creators(current) == format_creators(proposed) {
        return false;
    }
    let cur_surnames: Vec<String> = current.iter().map(creator_surname).collect();
    let prop_surnames: Vec<String> = proposed.iter().map(creator_surname).collect();

    // Case 1: Current list is strictly shorter and every existing surname is in proposed.
    if current.len() < proposed.len()
        && cur_surnames
            .iter()
            .filter(|s| !s.is_empty())
            .all(|s| prop_surnames.iter().any(|p| p == s))
    {
        return true;
    }

    // Case 2: Same count & same surnames, and proposed fills missing/initials-only firstName.
    if current.len() == proposed.len() && cur_surnames == prop_surnames {
        let mut improved = false;
        for (c, p) in current.iter().zip(proposed.iter()) {
            let cf = c
                .get("firstName")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let pf = p
                .get("firstName")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let c_single = c.get("lastName").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty());
            let p_split = p.get("lastName").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
                && !pf.is_empty();
            if (c_single && p_split)
                || (cf.is_empty() && !pf.is_empty())
                || (is_initials_only(cf) && pf.chars().count() > cf.chars().count() + 1 && !is_initials_only(pf))
            {
                improved = true;
            }
        }
        return improved;
    }

    false
}

fn is_preprint_upgrade_field(field: &str) -> bool {
    matches!(
        field,
        "itemType"
            | "DOI"
            | "publicationTitle"
            | "journalAbbreviation"
            | "volume"
            | "issue"
            | "pages"
            | "date"
            | "PMID"
            | "PMCID"
            | "ISSN"
            | "url"
            | "extra"
    )
}

fn compute_preprint_provenance_lines(
    current: &Map<String, Value>,
    upgrade: &PreprintUpgradeInfo,
) -> Vec<String> {
    let mut lines = Vec::new();
    let existing_extra = field_str(current, "extra");
    let existing_lower = existing_extra.to_ascii_lowercase();

    if let Some(ref pid) = upgrade.preprint_id {
        if let Some(aid) = find_arxiv_id(pid) {
            let line = format!("arXiv: {aid}");
            if !existing_lower.contains(&aid.to_ascii_lowercase()) {
                lines.push(line);
            }
        } else if let Some(pdoi) = normalize_doi(pid) {
            let line = format!("Preprint-DOI: {pdoi}");
            if !existing_lower.contains(&pdoi) {
                lines.push(line);
            }
        }
    }
    if let Some(ref purl) = upgrade.preprint_url
        && !purl.is_empty()
        && !existing_lower.contains(&purl.to_ascii_lowercase())
        && lines.is_empty()
    {
        lines.push(format!("Preprint-URL: {purl}"));
    }
    lines
}

fn compute_field_diffs(
    current: &Map<String, Value>,
    proposed: &Map<String, Value>,
    preprint_upgrade: Option<&PreprintUpgradeInfo>,
) -> Vec<FieldDiff> {
    let mut diffs = Vec::new();
    let is_upgrade = preprint_upgrade.is_some();

    let scalar_fields: &[&str] = &[
        "itemType",
        "title",
        "publicationTitle",
        "bookTitle",
        "proceedingsTitle",
        "journalAbbreviation",
        "volume",
        "issue",
        "pages",
        "date",
        "DOI",
        "ISSN",
        "ISBN",
        "publisher",
        "place",
        "edition",
        "numPages",
        "language",
        "abstractNote",
        "url",
    ];

    for &field in scalar_fields {
        let cur = field_str(current, field);
        let prop = field_str(proposed, field);
        if prop.is_empty() {
            continue;
        }
        // Only propose `itemType` change on a preprint upgrade or when current itemType is empty.
        if field == "itemType" && !cur.is_empty() && !is_upgrade {
            continue;
        }
        // Never downgrade a more specific date (e.g., "2024-05-12") to a bare year ("2024") unless upgrading a preprint.
        if field == "date"
            && !is_upgrade
            && !cur.is_empty()
            && cur.len() > prop.len()
            && cur.starts_with(prop)
        {
            continue;
        }
        // Don't propose replacing a non-empty URL with a doi.org URL unless upgrading a preprint.
        if field == "url"
            && !is_upgrade
            && !cur.is_empty()
            && prop.to_ascii_lowercase().starts_with("https://doi.org/")
        {
            continue;
        }
        if values_effectively_equal(field, cur, prop) {
            continue;
        }

        let (change_kind, selected_by_default) = if is_upgrade && is_preprint_upgrade_field(field) {
            (ChangeKind::PreprintUpgrade, true)
        } else if cur.is_empty() {
            (ChangeKind::Added, true)
        } else {
            (ChangeKind::Updated, false)
        };

        let cur_display = if field == "itemType" && !cur.is_empty() {
            item_type_display(cur).to_owned()
        } else {
            cur.to_owned()
        };
        let prop_display = if field == "itemType" {
            item_type_display(prop).to_owned()
        } else {
            prop.to_owned()
        };

        diffs.push(FieldDiff {
            field: field.to_owned(),
            label: field_label(field).to_owned(),
            current: cur_display,
            proposed: prop_display,
            proposed_value: Value::String(prop.to_owned()),
            change_kind,
            selected_by_default,
        });
    }

    // Creators diff (inserted right after title if present).
    let cur_creators = current
        .get("creators")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let prop_creators = proposed
        .get("creators")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if should_propose_creators(cur_creators, prop_creators) {
        let change_kind = if cur_creators.is_empty() {
            ChangeKind::Added
        } else {
            ChangeKind::Updated
        };
        let selected_by_default = cur_creators.is_empty();
        let diff = FieldDiff {
            field: "creators".to_owned(),
            label: field_label("creators").to_owned(),
            current: format_creators(cur_creators),
            proposed: format_creators(prop_creators),
            proposed_value: Value::Array(prop_creators.to_vec()),
            change_kind,
            selected_by_default,
        };
        let insert_at = diffs
            .iter()
            .position(|d| d.field == "title")
            .map(|i| i + 1)
            .unwrap_or(0);
        diffs.insert(insert_at, diff);
    }

    // Virtual PMID & PMCID diffs (extracted from / written into `extra`).
    let cur_ids = identifiers_of(current);
    let prop_ids = identifiers_of(proposed);
    for (field, cur_opt, prop_opt) in [
        ("PMID", cur_ids.pmid.as_deref(), prop_ids.pmid.as_deref()),
        ("PMCID", cur_ids.pmcid.as_deref(), prop_ids.pmcid.as_deref()),
    ] {
        let Some(prop_val) = prop_opt.filter(|s| !s.is_empty()) else {
            continue;
        };
        let cur_val = cur_opt.unwrap_or("");
        if cur_val.eq_ignore_ascii_case(prop_val) {
            continue;
        }
        let (change_kind, selected_by_default) = if is_upgrade {
            (ChangeKind::PreprintUpgrade, true)
        } else if cur_val.is_empty() {
            (ChangeKind::Added, true)
        } else {
            (ChangeKind::Updated, false)
        };
        let insert_at = diffs
            .iter()
            .position(|d| d.field == "DOI")
            .map(|i| i + 1)
            .unwrap_or(diffs.len());
        diffs.insert(
            insert_at,
            FieldDiff {
                field: field.to_owned(),
                label: field_label(field).to_owned(),
                current: cur_val.to_owned(),
                proposed: prop_val.to_owned(),
                proposed_value: Value::String(prop_val.to_owned()),
                change_kind,
                selected_by_default,
            },
        );
    }

    // Preprint provenance preservation in `extra`.
    if let Some(upgrade) = preprint_upgrade {
        let prov_lines = compute_preprint_provenance_lines(current, upgrade);
        if !prov_lines.is_empty() {
            let cur_extra = field_str(current, "extra");
            let added_block = prov_lines.join("\n");
            let new_extra = merge_extra_lines(cur_extra, &added_block, false);
            diffs.push(FieldDiff {
                field: "extra".to_owned(),
                label: field_label("extra").to_owned(),
                current: cur_extra.to_owned(),
                proposed: new_extra.clone(),
                proposed_value: Value::String(new_extra),
                change_kind: ChangeKind::PreprintUpgrade,
                selected_by_default: true,
            });
        }
    }

    diffs
}

// -----------------------------------------------------------------------------
// Applying selected diffs -> DB patch map
// -----------------------------------------------------------------------------

/// Merge key-value lines (like `PMID: 12345`, `PMCID: PMC12345`, `Preprint-DOI: ...`, `arXiv: ...`)
/// into an existing Zotero/Zinc `extra` string without losing user-authored lines.
pub fn merge_extra_lines(existing: &str, incoming: &str, replace_labelled: bool) -> String {
    let mut lines: Vec<String> = existing
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    for raw in incoming.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if lines.iter().any(|l| l.trim().eq_ignore_ascii_case(trimmed)) {
            continue;
        }
        if let Some((prefix, _)) = trimmed.split_once(':') {
            let key_lower = prefix.trim().to_ascii_lowercase();
            let existing_idx = lines.iter().position(|l| {
                l.split_once(':')
                    .is_some_and(|(p, _)| p.trim().to_ascii_lowercase() == key_lower)
            });
            if let Some(idx) = existing_idx {
                if replace_labelled {
                    lines[idx] = trimmed.to_owned();
                }
                continue;
            }
        }
        lines.push(trimmed.to_owned());
    }

    lines.join("\n")
}

/// Resolved regular (top-level) library item ready for reference-update lookup.
#[derive(Debug, Clone)]
pub struct UpdateLookupInput {
    pub item_key: String,
    pub title: String,
    pub data: Map<String, Value>,
}

/// Resolve one item key (following attachment/note/annotation parents) into its regular item.
pub fn resolve_regular_item(db: &dyn SqlBackend, raw_key: &str) -> Result<UpdateLookupInput, String> {
    let detail = get_item_detail(db, raw_key)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("item not found: {raw_key}"))?;
    let item_type = detail
        .data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("");
    let resolved_detail = if matches!(item_type, "attachment" | "note" | "annotation") {
        let parent_key = detail
            .data
            .get("parentItem")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{raw_key} is a {item_type} without a parent item"))?;
        get_item_detail(db, parent_key)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("parent item not found for {raw_key}: {parent_key}"))?
    } else {
        detail
    };

    let resolved_type = resolved_detail
        .data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(resolved_type, "attachment" | "note" | "annotation") {
        return Err(format!("{raw_key} is a {resolved_type}, not a reference item"));
    }
    let key = resolved_detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if key.is_empty() {
        return Err(format!("item missing key: {raw_key}"));
    }
    let title = resolved_detail
        .data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    Ok(UpdateLookupInput {
        item_key: key,
        title,
        data: resolved_detail.data,
    })
}

/// Resolve one or more keys into unique regular items, skipping missing or non-reference items.
pub fn resolve_regular_item_keys(db: &dyn SqlBackend, keys: &[String]) -> Vec<UpdateLookupInput> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw_key in keys {
        let Ok(input) = resolve_regular_item(db, raw_key) else {
            continue;
        };
        if seen.insert(input.item_key.clone()) {
            out.push(input);
        }
    }
    out
}

/// Return the field names marked `selected_by_default` in a reference-update proposal.
pub fn default_selected_fields(proposal: &ReferenceUpdateProposal) -> HashSet<String> {
    proposal
        .diffs
        .iter()
        .filter(|d| d.selected_by_default)
        .map(|d| d.field.clone())
        .collect()
}

/// Build a `patch_item`-compatible JSON patch from the user's selected field keys.
/// Preserves collections, tags, notes, PDF attachments, and citation keys untouched.
pub fn build_update_patch(
    current: &Map<String, Value>,
    proposal: &ReferenceUpdateProposal,
    selected_fields: &HashSet<String>,
) -> Map<String, Value> {
    let mut patch = Map::new();
    let mut extra_state = field_str(current, "extra").to_owned();
    let mut extra_changed = false;

    for diff in &proposal.diffs {
        if !selected_fields.contains(&diff.field) {
            continue;
        }
        match diff.field.as_str() {
            "PMID" => {
                if let Some(v) = diff.proposed_value.as_str() {
                    extra_state = merge_extra_lines(&extra_state, &format!("PMID: {v}"), true);
                    extra_changed = true;
                }
            }
            "PMCID" => {
                if let Some(v) = diff.proposed_value.as_str() {
                    extra_state = merge_extra_lines(&extra_state, &format!("PMCID: {v}"), true);
                    extra_changed = true;
                }
            }
            "extra" => {
                if let Some(v) = diff.proposed_value.as_str() {
                    extra_state = merge_extra_lines(&extra_state, v, false);
                    extra_changed = true;
                }
            }
            other => {
                patch.insert(other.to_owned(), diff.proposed_value.clone());
            }
        }
    }

    // If upgrading a preprint's itemType or DOI, always preserve preprint provenance in `extra`
    // even if the user didn't separately toggle `extra`, unless already present.
    if let Some(ref upgrade) = proposal.preprint_upgrade
        && (selected_fields.contains("itemType") || selected_fields.contains("DOI"))
    {
        let prov = compute_preprint_provenance_lines(current, upgrade);
        if !prov.is_empty() {
            let block = prov.join("\n");
            let merged = merge_extra_lines(&extra_state, &block, false);
            if merged != extra_state {
                extra_state = merged;
                extra_changed = true;
            }
        }
    }

    if extra_changed {
        patch.insert("extra".into(), Value::String(extra_state));
    }

    patch
}

// -----------------------------------------------------------------------------
// Unit tests (100% offline with mock HttpBackend)
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use serde_json::json;
    use zn_base::error::CoreError;
    use zn_base::traits::{HttpRequest, HttpResponse};

    struct MockHttp {
        routes: Vec<(String, u16, Vec<u8>)>,
    }

    impl MockHttp {
        fn new() -> Self {
            Self { routes: Vec::new() }
        }

        fn json(mut self, needle: &str, body: Value) -> Self {
            self.routes
                .push((needle.to_owned(), 200, body.to_string().into_bytes()));
            self
        }

        fn text(mut self, needle: &str, body: &str) -> Self {
            self.routes
                .push((needle.to_owned(), 200, body.as_bytes().to_vec()));
            self
        }
    }

    impl HttpBackend for MockHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            for (needle, status, body) in &self.routes {
                if req.url.contains(needle) {
                    return Ok(HttpResponse {
                        status: *status,
                        headers: BTreeMap::new(),
                        body: body.clone(),
                    });
                }
            }
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    fn fast_opts() -> ReferenceUpdateOptions {
        ReferenceUpdateOptions {
            mailto: None,
            net: NetOptions {
                timeout_ms: 2_000,
                retries: 0,
                backoff_ms: 0,
            },
        }
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn preprint_upgrade_via_crossref_is_preprint_of() {
        let http = MockHttp::new()
            .json(
                "api.crossref.org/works/10.1101/2023.01.15.524100",
                json!({
                    "message": {
                        "type": "posted-content",
                        "DOI": "10.1101/2023.01.15.524100",
                        "title": ["Single-cell atlas of human liver regeneration"],
                        "relation": {
                            "is-preprint-of": [
                                { "id-type": "doi", "id": "10.1038/s41586-024-07123-4" }
                            ]
                        }
                    }
                }),
            )
            .json(
                "api.crossref.org/works/10.1038/s41586-024-07123-4",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1038/s41586-024-07123-4",
                        "title": ["Single-cell atlas of human liver regeneration"],
                        "container-title": ["Nature"],
                        "short-container-title": ["Nature"],
                        "volume": "628",
                        "issue": "8007",
                        "page": "345-355",
                        "ISSN": ["0028-0836"],
                        "issued": { "date-parts": [[2024, 4, 11]] },
                        "author": [
                            { "given": "Ada", "family": "Lovelace" },
                            { "given": "Alan", "family": "Turing" }
                        ]
                    }
                }),
            )
            .json(
                "europepmc/webservices/rest/search?query=DOI",
                json!({
                    "resultList": {
                        "result": [{
                            "source": "MED",
                            "pmid": "38600123",
                            "pmcid": "PMC11012345",
                            "doi": "10.1038/s41586-024-07123-4",
                            "title": "Single-cell atlas of human liver regeneration"
                        }]
                    }
                }),
            );

        let item = obj(json!({
            "key": "PRE00001",
            "itemType": "preprint",
            "title": "Single-cell atlas of human liver regeneration",
            "DOI": "10.1101/2023.01.15.524100",
            "url": "https://www.biorxiv.org/content/10.1101/2023.01.15.524100v1",
            "date": "2023-01-15",
            "creators": [
                { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                { "creatorType": "author", "firstName": "Alan", "lastName": "Turing" }
            ],
            "extra": "Citation Key: lovelace2023atlas"
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::PreprintUpgraded);
        let up = prop.preprint_upgrade.as_ref().expect("preprint upgrade");
        assert_eq!(up.published_doi, "10.1038/s41586-024-07123-4");
        assert_eq!(up.preprint_source, "bioRxiv");
        assert!(up.resolved_via.contains("is-preprint-of"));

        let by_field = |f: &str| prop.diffs.iter().find(|d| d.field == f);
        assert_eq!(by_field("itemType").unwrap().proposed_value, json!("journalArticle"));
        assert_eq!(by_field("itemType").unwrap().change_kind, ChangeKind::PreprintUpgrade);
        assert!(by_field("itemType").unwrap().selected_by_default);
        assert_eq!(by_field("DOI").unwrap().proposed, "10.1038/s41586-024-07123-4");
        assert_eq!(by_field("publicationTitle").unwrap().proposed, "Nature");
        assert_eq!(by_field("volume").unwrap().proposed, "628");
        assert_eq!(by_field("issue").unwrap().proposed, "8007");
        assert_eq!(by_field("pages").unwrap().proposed, "345-355");
        assert_eq!(by_field("PMID").unwrap().proposed, "38600123");
        assert_eq!(by_field("PMCID").unwrap().proposed, "PMC11012345");
        assert!(by_field("extra").unwrap().proposed.contains("Preprint-DOI: 10.1101/2023.01.15.524100"));

        let selected: HashSet<String> = prop
            .diffs
            .iter()
            .filter(|d| d.selected_by_default)
            .map(|d| d.field.clone())
            .collect();
        let patch = build_update_patch(&item, &prop, &selected);
        assert_eq!(patch.get("itemType").and_then(Value::as_str), Some("journalArticle"));
        assert_eq!(patch.get("DOI").and_then(Value::as_str), Some("10.1038/s41586-024-07123-4"));
        let extra_out = patch.get("extra").and_then(Value::as_str).unwrap();
        assert!(extra_out.contains("Citation Key: lovelace2023atlas"));
        assert!(extra_out.contains("Preprint-DOI: 10.1101/2023.01.15.524100"));
        assert!(extra_out.contains("PMID: 38600123"));
        assert!(extra_out.contains("PMCID: PMC11012345"));
    }

    #[test]
    fn preprint_upgrade_via_arxiv_atom_doi() {
        let arxiv_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <entry>
    <title>Fast Sparse Attention for Long Sequences</title>
    <published>2023-05-01T00:00:00Z</published>
    <author><name>Grace Hopper</name></author>
    <arxiv:doi>10.1145/3600001.3600099</arxiv:doi>
  </entry>
</feed>"#;

        let http = MockHttp::new()
            .text("export.arxiv.org/api/query?id_list=2305.00123", arxiv_xml)
            .json(
                "api.crossref.org/works/10.1145/3600001.3600099",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1145/3600001.3600099",
                        "title": ["Fast Sparse Attention for Long Sequences"],
                        "container-title": ["Journal of the ACM"],
                        "volume": "71",
                        "issue": "2",
                        "page": "1-28",
                        "issued": { "date-parts": [[2024, 3]] }
                    }
                }),
            );

        let item = obj(json!({
            "key": "ARX00001",
            "itemType": "preprint",
            "title": "Fast Sparse Attention for Long Sequences",
            "url": "https://arxiv.org/abs/2305.00123",
            "DOI": "10.48550/arXiv.2305.00123"
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::PreprintUpgraded);
        let up = prop.preprint_upgrade.as_ref().unwrap();
        assert_eq!(up.resolved_via, "arXiv");
        assert_eq!(up.published_doi, "10.1145/3600001.3600099");
        let extra = prop.diffs.iter().find(|d| d.field == "extra").unwrap();
        assert!(extra.proposed.contains("arXiv: 2305.00123"));
    }

    #[test]
    fn preprint_upgrade_via_openalex_published_version() {
        let http = MockHttp::new()
            .json(
                "api.openalex.org/works/https://doi.org/10.31234/osf.io/xyz99",
                json!({
                    "id": "https://openalex.org/W999999",
                    "type": "article",
                    "doi": "https://doi.org/10.1037/pspa0000399",
                    "title": "Decision Making Under Clinical Uncertainty",
                    "publication_date": "2024-09-01",
                    "primary_location": {
                        "version": "publishedVersion",
                        "is_published": true,
                        "source": {
                            "display_name": "Journal of Personality and Social Psychology",
                            "type": "journal",
                            "issn_l": "0022-3514"
                        }
                    },
                    "biblio": {
                        "volume": "127",
                        "issue": "3",
                        "first_page": "510",
                        "last_page": "529"
                    },
                    "ids": {
                        "doi": "https://doi.org/10.1037/pspa0000399",
                        "pmid": "https://pubmed.ncbi.nlm.nih.gov/39100999"
                    }
                }),
            );

        let item = obj(json!({
            "key": "PSY00001",
            "itemType": "preprint",
            "title": "Decision Making Under Clinical Uncertainty",
            "DOI": "10.31234/osf.io/xyz99",
            "url": "https://psyarxiv.com/xyz99"
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::PreprintUpgraded);
        let up = prop.preprint_upgrade.as_ref().unwrap();
        assert_eq!(up.resolved_via, "OpenAlex");
        assert_eq!(up.preprint_source, "PsyArXiv");
        assert_eq!(up.published_doi, "10.1037/pspa0000399");
        assert!(prop.diffs.iter().any(|d| d.field == "publicationTitle" && d.proposed == "Journal of Personality and Social Psychology"));
        assert!(prop.diffs.iter().any(|d| d.field == "pages" && d.proposed == "510-529"));
        assert!(prop.diffs.iter().any(|d| d.field == "PMID" && d.proposed == "39100999"));
    }

    #[test]
    fn fills_missing_fields_and_preserves_user_edited_fields_by_default() {
        let http = MockHttp::new()
            .json(
                "api.crossref.org/works/10.1001/jama.2024.1234",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1001/jama.2024.1234",
                        "title": ["Original Publisher Title With Extra Subtitle"],
                        "container-title": ["JAMA"],
                        "volume": "331",
                        "issue": "12",
                        "page": "1010-1018",
                        "ISSN": ["0098-7484"],
                        "issued": { "date-parts": [[2024, 3, 26]] },
                        "author": [
                            { "given": "Jane", "family": "Doe" }
                        ]
                    }
                }),
            )
            .json(
                "europepmc/webservices/rest/search?query=DOI",
                json!({
                    "resultList": {
                        "result": [{
                            "source": "MED",
                            "pmid": "38500001",
                            "doi": "10.1001/jama.2024.1234",
                            "title": "Original Publisher Title With Extra Subtitle"
                        }]
                    }
                }),
            );

        let item = obj(json!({
            "key": "ART00001",
            "itemType": "journalArticle",
            "title": "My Custom Edited Title",
            "publicationTitle": "JAMA",
            "DOI": "10.1001/jama.2024.1234",
            "date": "2024-03-26",
            "creators": [
                { "creatorType": "author", "firstName": "J. A.", "lastName": "CustomAuthor" }
            ]
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::UpdatesAvailable);
        assert!(prop.preprint_upgrade.is_none());

        // Missing fields are Added & selected by default.
        for f in ["volume", "issue", "pages", "ISSN", "PMID"] {
            let d = prop.diffs.iter().find(|d| d.field == f).unwrap_or_else(|| panic!("missing {f}"));
            assert_eq!(d.change_kind, ChangeKind::Added);
            assert!(d.selected_by_default);
        }

        // User-edited title is proposed as Updated, NOT selected by default.
        let title_diff = prop.diffs.iter().find(|d| d.field == "title").unwrap();
        assert_eq!(title_diff.change_kind, ChangeKind::Updated);
        assert!(!title_diff.selected_by_default);

        // User-curated author with different surname is NOT silently replaced!
        assert!(!prop.diffs.iter().any(|d| d.field == "creators"));
    }

    #[test]
    fn up_to_date_item_returns_no_diffs() {
        let http = MockHttp::new().json(
            "api.crossref.org/works/10.1056/nejmoa2400001",
            json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1056/NEJMoa2400001",
                    "title": ["Complete Clinical Trial"],
                    "container-title": ["New England Journal of Medicine"],
                    "volume": "390",
                    "issue": "4",
                    "page": "301-312",
                    "ISSN": ["0028-4793"],
                    "issued": { "date-parts": [[2024, 1, 25]] },
                    "author": [{ "given": "Marie", "family": "Curie" }]
                }
            }),
        );

        let item = obj(json!({
            "key": "OK000001",
            "itemType": "journalArticle",
            "title": "Complete Clinical Trial",
            "publicationTitle": "New England Journal of Medicine",
            "volume": "390",
            "issue": "4",
            "pages": "301-312",
            "date": "2024-01-25",
            "DOI": "10.1056/nejmoa2400001",
            "ISSN": "0028-4793",
            "url": "https://www.nejm.org/doi/full/10.1056/NEJMoa2400001",
            "creators": [{ "creatorType": "author", "firstName": "Marie", "lastName": "Curie" }]
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::UpToDate);
        assert!(prop.diffs.is_empty());
    }

    #[test]
    fn isbn_book_enrichment_from_open_library() {
        let http = MockHttp::new().json(
            "openlibrary.org/api/books?bibkeys=ISBN:9780262033848",
            json!({
                "ISBN:9780262033848": {
                    "title": "Introduction to Algorithms",
                    "authors": [
                        { "name": "Thomas H. Cormen" },
                        { "name": "Charles E. Leiserson" }
                    ],
                    "publishers": [{ "name": "MIT Press" }],
                    "publish_places": [{ "name": "Cambridge, MA" }],
                    "publish_date": "2009",
                    "number_of_pages": 1292,
                    "url": "https://openlibrary.org/books/OL23615331M"
                }
            }),
        );

        let item = obj(json!({
            "key": "BK000001",
            "itemType": "book",
            "title": "Introduction to Algorithms",
            "ISBN": "978-0-262-03384-8"
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::UpdatesAvailable);
        assert!(prop.sources.contains(&"Open Library".to_owned()));
        assert!(prop.diffs.iter().any(|d| d.field == "publisher" && d.proposed == "MIT Press"));
        assert!(prop.diffs.iter().any(|d| d.field == "place" && d.proposed == "Cambridge, MA"));
        assert!(prop.diffs.iter().any(|d| d.field == "numPages" && d.proposed == "1292"));
        assert!(prop.diffs.iter().any(|d| d.field == "creators" && d.selected_by_default));
    }

    #[test]
    fn transport_errors_are_gracefully_handled_as_not_found() {
        struct FailHttp;
        impl HttpBackend for FailHttp {
            fn send(&self, _req: HttpRequest) -> CoreResult<HttpResponse> {
                Err(CoreError::Io("offline".into()))
            }
        }
        let item = obj(json!({
            "key": "OFF00001",
            "itemType": "journalArticle",
            "title": "Offline Paper",
            "DOI": "10.1000/offline"
        }));
        let prop = find_reference_updates(&FailHttp, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::NotFound);
        assert!(prop.diffs.is_empty());
    }

    #[test]
    fn preprint_upgrade_via_crossref_is_version_of_and_europe_pmc_fallback() {
        let http = MockHttp::new()
            .json(
                "api.crossref.org/works/10.21203/rs.3.rs-100001/v1",
                json!({
                    "message": {
                        "type": "posted-content",
                        "DOI": "10.21203/rs.3.rs-100001/v1",
                        "title": ["Rapid Diagnostics in Sepsis"],
                        "relation": {
                            "is-version-of": [
                                { "id-type": "doi", "id": "10.1186/s13054-024-04999-1" }
                            ]
                        }
                    }
                }),
            )
            .json(
                "api.crossref.org/works/10.1186/s13054-024-04999-1",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1186/s13054-024-04999-1",
                        "title": ["Rapid Diagnostics in Sepsis"],
                        "container-title": ["Critical Care"],
                        "volume": "28",
                        "page": "142",
                        "issued": { "date-parts": [[2024, 5, 2]] }
                    }
                }),
            );

        let item = obj(json!({
            "key": "RS000001",
            "itemType": "preprint",
            "title": "Rapid Diagnostics in Sepsis",
            "DOI": "10.21203/rs.3.rs-100001/v1"
        }));

        let prop = find_reference_updates(&http, &item, &fast_opts()).expect("proposal");
        assert_eq!(prop.status, UpdateCheckStatus::PreprintUpgraded);
        let up = prop.preprint_upgrade.as_ref().unwrap();
        assert_eq!(up.preprint_source, "Research Square");
        assert_eq!(up.published_doi, "10.1186/s13054-024-04999-1");
        assert!(up.resolved_via.contains("is-version-of"));

        // Europe PMC title fallback when DOI is absent on a manuscript/preprint.
        let epmc_http = MockHttp::new().json(
            "europepmc/webservices/rest/search?query=TITLE",
            json!({
                "resultList": {
                    "result": [{
                        "source": "MED",
                        "pmid": "39991111",
                        "doi": "10.1016/j.jhep.2024.08.001",
                        "title": "Biomarkers of Acute Liver Failure",
                        "authorString": "Smith A, Patel R.",
                        "journalInfo": {
                            "volume": "81",
                            "issue": "5",
                            "yearOfPublication": 2024,
                            "journal": {
                                "title": "Journal of Hepatology",
                                "isoabbreviation": "J Hepatol",
                                "issn": "0168-8278"
                            }
                        },
                        "pageInfo": "801-812"
                    }]
                }
            }),
        );
        let manuscript = obj(json!({
            "key": "MS000001",
            "itemType": "manuscript",
            "title": "Biomarkers of Acute Liver Failure",
            "creators": [{ "creatorType": "author", "firstName": "A.", "lastName": "Smith" }]
        }));
        let prop2 = find_reference_updates(&epmc_http, &manuscript, &fast_opts()).expect("epmc");
        assert_eq!(prop2.status, UpdateCheckStatus::PreprintUpgraded);
        assert_eq!(
            prop2.preprint_upgrade.as_ref().unwrap().published_doi,
            "10.1016/j.jhep.2024.08.001"
        );
        assert!(prop2.diffs.iter().any(|d| d.field == "journalAbbreviation" && d.proposed == "J Hepatol"));
        assert!(prop2.diffs.iter().any(|d| d.field == "PMID" && d.proposed == "39991111"));
    }

    #[test]
    fn incomplete_creators_proposed_as_opt_in_while_missing_creators_default_selected() {
        let http = MockHttp::new().json(
            "api.crossref.org/works/10.1000/creators-test",
            json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1000/creators-test",
                    "title": ["Multi-Author Study"],
                    "container-title": ["Lancet"],
                    "author": [
                        { "given": "Alice", "family": "Smith" },
                        { "given": "Bob", "family": "Jones" }
                    ]
                }
            }),
        );

        let truncated = obj(json!({
            "key": "CR000001",
            "itemType": "journalArticle",
            "title": "Multi-Author Study",
            "publicationTitle": "Lancet",
            "DOI": "10.1000/creators-test",
            "creators": [
                { "creatorType": "author", "firstName": "A.", "lastName": "Smith" }
            ]
        }));
        let p1 = find_reference_updates(&http, &truncated, &fast_opts()).expect("p1");
        let c1 = p1.diffs.iter().find(|d| d.field == "creators").expect("creators diff");
        assert_eq!(c1.change_kind, ChangeKind::Updated);
        assert!(!c1.selected_by_default);

        let empty = obj(json!({
            "key": "CR000002",
            "itemType": "journalArticle",
            "title": "Multi-Author Study",
            "publicationTitle": "Lancet",
            "DOI": "10.1000/creators-test"
        }));
        let p2 = find_reference_updates(&http, &empty, &fast_opts()).expect("p2");
        let c2 = p2.diffs.iter().find(|d| d.field == "creators").expect("creators diff");
        assert_eq!(c2.change_kind, ChangeKind::Added);
        assert!(c2.selected_by_default);
    }

    #[test]
    fn shared_resolve_regular_item_and_default_selected_fields() {
        use zn_db::db::items::{CreateItemOptions, create_item};
        use zn_db::db::rusqlite_backend::RusqliteBackend;

        let db = RusqliteBackend::open_library(":memory:").expect("db");
        let created = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Parent Paper",
                "DOI": "10.1000/parent"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions::default(),
        )
        .expect("parent");
        let parent_key = created.data.get("key").and_then(Value::as_str).unwrap().to_owned();
        let note = create_item(
            &db,
            json!({
                "itemType": "note",
                "parentItem": parent_key,
                "note": "<p>child</p>"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions::default(),
        )
        .expect("note");
        let note_key = note.data.get("key").and_then(Value::as_str).unwrap().to_owned();

        let resolved = resolve_regular_item(&db, &note_key).expect("resolves parent");
        assert_eq!(resolved.item_key, parent_key);
        let deduped = resolve_regular_item_keys(&db, &[parent_key.clone(), note_key]);
        assert_eq!(deduped.len(), 1);
        assert!(resolve_regular_item(&db, "NOPE0000").is_err());

        let prop = ReferenceUpdateProposal {
            item_key: parent_key,
            item_title: "Parent Paper".to_owned(),
            sources: vec![],
            preprint_upgrade: None,
            diffs: vec![
                FieldDiff {
                    field: "volume".to_owned(),
                    label: "Volume".to_owned(),
                    current: String::new(),
                    proposed: "12".to_owned(),
                    proposed_value: json!("12"),
                    change_kind: ChangeKind::Added,
                    selected_by_default: true,
                },
                FieldDiff {
                    field: "title".to_owned(),
                    label: "Title".to_owned(),
                    current: "Old".to_owned(),
                    proposed: "New".to_owned(),
                    proposed_value: json!("New"),
                    change_kind: ChangeKind::Updated,
                    selected_by_default: false,
                },
            ],
            matched_metadata: Map::new(),
            status: UpdateCheckStatus::UpdatesAvailable,
        };
        let defaults = default_selected_fields(&prop);
        assert!(defaults.contains("volume"));
        assert!(!defaults.contains("title"));
    }
}
