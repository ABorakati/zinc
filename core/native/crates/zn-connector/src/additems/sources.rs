//! Add-by-identifier metadata sources, `addByIdentifier`, `createParent`, and `retrieveMetadata`.
//!
//! Mirrors `core/src/additems/{sources,add,parent,retrieve}.ts` over `SqlBackend`, `HttpBackend`, and `FsBackend`.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::additems::api::{reparent_item, AddFileEnv};
use crate::additems::html_meta::{
    extract_html_metadata, merge_enriched_with_html, AlternateBibLink, ExtractedPageMetadata,
};
use crate::additems::identifiers::{find_arxiv_id, normalize_isbn, parse_identifiers, IdKind, ParsedId};
use zn_db::db::collections::add_items_to_collection;
use zn_db::db::item_ident::{KIND_ARXIV, KIND_DOI, KIND_ISBN, KIND_PMCID, KIND_PMID};
use zn_db::db::items::{
    create_item, find_existing_by_identifiers, get_item_detail, CreateItemOptions, ItemDetail,
};
use zn_db::db::keys::resolve_now_iso;
use zn_db::db::libraries::{
    assert_files_writable, assert_writable, library_of_collection, library_of_item, USER_LIBRARY,
};
use zn_base::error::{CoreError, CoreResult};
use zn_search::extract::pdf_hayro::extract_pdf_text;
use zn_db::files::storage::resolve_stored_path_with_base;
use zn_ops::maintenance::{rename_files_with_fs, RenameOptions, RenameStatus};
use crate::references::ids::{item_doi, normalize_doi};
use crate::references::sources::{
    compact_map, crossref_query, crossref_work, decode_page, encode_uri_component, get_json,
    http_get, http_get_bytes, strip_markup, with_mailto, NetOptions,
};
use zn_search::search::fts::index_item;
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend, SqlValue};
use zn_base::util::netguard::ParsedUrl;

const EUTILS: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils";
const HEAD_CHARS: usize = 20_000;

// -----------------------------------------------------------------------------
// API & internal types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddFailed {
    pub id: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddExisting {
    pub id: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddByIdentifierResult {
    pub added: Vec<ItemDetail>,
    pub failed: Vec<AddFailed>,
    pub existing: Vec<AddExisting>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateParentRequest {
    #[serde(default)]
    pub item_key: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub item_type: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub data: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateParentResult {
    pub parent: ItemDetail,
    pub item: ItemDetail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RetrieveStatus {
    Retrieved,
    Existing,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RetrieveVia {
    Doi,
    Isbn,
    Arxiv,
    Title,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrieveResult {
    pub attachment_key: String,
    pub status: RetrieveStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<RetrieveVia>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrieveOptions {
    #[serde(default = "default_true")]
    pub rename: bool,
    #[serde(default = "default_true")]
    pub auto_tag: bool,
    #[serde(skip)]
    pub mailto: Option<String>,
    #[serde(skip)]
    pub net: NetOptions,
}

fn default_true() -> bool {
    true
}

impl Default for RetrieveOptions {
    fn default() -> Self {
        Self {
            rename: true,
            auto_tag: true,
            mailto: None,
            net: NetOptions::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrieveResponse {
    pub results: Vec<RetrieveResult>,
    pub items: Vec<ItemDetail>,
}

/// Lightweight identifier hit extracted from a PDF's text layer without network I/O.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfHintIdentifier {
    pub kind: IdKind,
    pub id: String,
    pub raw: String,
}

/// Pure-Rust PDF text & identifier inspection output used by both desktop and browser-only
/// clients (e.g. `POST /api/add/inspect-pdf`) to look up bibliographic metadata for a PDF.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfInspectHints {
    pub attachment_key: String,
    pub identifiers: Vec<PdfHintIdentifier>,
    pub title_guess: String,
    pub text_len: usize,
}

/// Output of HTML metadata extraction and optional identifier-based enrichment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrlMetadataResult {
    /// Final Zinc item JSON map (enriched with authoritative API metadata when available).
    pub item: Map<String, Value>,
    /// Raw clean-room HTML extraction output (identifiers, PDF URL, canonical URL, alternate links).
    pub extracted: ExtractedPageMetadata,
    /// Identifier resolver that enriched the page metadata, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enriched_via: Option<IdKind>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddByUrlRequest {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub html: Option<String>,
    /// Optional fallback title used when HTML has no `<title>` or metadata title.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub collection_key: Option<String>,
    #[serde(default)]
    pub auto_tag: Option<bool>,
    #[serde(default)]
    pub enrich: Option<bool>,
    #[serde(default)]
    pub library_id: Option<i64>,
    /// Optional user tags to attach directly to the created item.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional PDF URL detected by the browser extension.
    #[serde(default)]
    pub pdf_url: Option<String>,
    /// When `true`, download the page's PDF and attach it to the newly created item.
    #[serde(default, alias = "includePdf")]
    pub attach_pdf: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddByUrlResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<ItemDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternate_links: Vec<AlternateBibLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enriched_via: Option<IdKind>,
    /// Set to `true` when explicit request `tags` were persisted on the created item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags_applied: Option<bool>,
    /// `true` when the PDF was downloaded and attached; `false` when an attachment was requested
    /// but none was stored. Absent when no attachment was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_attached: Option<bool>,
    /// Why a requested PDF attachment failed (the metadata item is still saved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_error: Option<String>,
    /// Key of the created PDF attachment item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_attachment_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct KnownIdentifiers {
    pub doi: HashMap<String, String>,
    pub pmid: HashMap<String, String>,
    pub pmcid: HashMap<String, String>,
    pub isbn: HashMap<String, String>,
    pub arxiv: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemIdentifiers {
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub isbns: Vec<String>,
    pub arxiv: Option<String>,
}

// -----------------------------------------------------------------------------
// XML & entity helpers (sources.ts)
// -----------------------------------------------------------------------------

fn code_point_char(n: u32) -> char {
    char::from_u32(n).unwrap_or('\u{FFFD}')
}

pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'&' {
            if let Some(rel_semi) = s[i..].find(';') {
                let ent = &s[i + 1..i + rel_semi];
                if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                    if !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                        if let Ok(cp) = u32::from_str_radix(hex, 16) {
                            out.push(code_point_char(cp));
                            i += rel_semi + 1;
                            continue;
                        }
                    }
                } else if let Some(dec) = ent.strip_prefix('#') {
                    if !dec.is_empty() && dec.bytes().all(|c| c.is_ascii_digit()) {
                        if let Ok(cp) = dec.parse::<u32>() {
                            out.push(code_point_char(cp));
                            i += rel_semi + 1;
                            continue;
                        }
                    }
                } else {
                    let named = match ent {
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "amp" => Some('&'),
                        _ => None,
                    };
                    if let Some(ch) = named {
                        out.push(ch);
                        i += rel_semi + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('>') {
            rest = &after[close + 1..];
        } else {
            out.push('<');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn collapse_ws_trim(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = true;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn find_tag_spans<'a>(xml: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let mut out = Vec::new();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find(&open_pat) {
        let start = pos + rel;
        let after_name = start + open_pat.len();
        if after_name >= xml.len() {
            break;
        }
        let next_b = xml.as_bytes()[after_name];
        if next_b != b'>' && !next_b.is_ascii_whitespace() {
            pos = after_name;
            continue;
        }
        let Some(rel_gt) = xml[after_name..].find('>') else {
            break;
        };
        let gt_pos = after_name + rel_gt;
        let attrs = &xml[after_name..gt_pos];
        let inner_start = gt_pos + 1;
        let Some(rel_close) = xml[inner_start..].find(&close_pat) else {
            break;
        };
        let close_pos = inner_start + rel_close;
        out.push((attrs, &xml[inner_start..close_pos]));
        pos = close_pos + close_pat.len();
    }
    out
}

/// Raw inner XML blocks of every `<tag ...>...</tag>`.
pub fn xml_blocks(xml: &str, tag: &str) -> Vec<String> {
    find_tag_spans(xml, tag)
        .into_iter()
        .map(|(_, inner)| inner.to_owned())
        .collect()
}

/// Text of every `<tag ...>...</tag>` (tags stripped, entities decoded, whitespace collapsed).
pub fn xml_all(xml: &str, tag: &str) -> Vec<String> {
    find_tag_spans(xml, tag)
        .into_iter()
        .map(|(_, inner)| collapse_ws_trim(&decode_entities(&strip_xml_tags(inner))))
        .collect()
}

pub fn xml_one(xml: &str, tag: &str) -> Option<String> {
    xml_all(xml, tag).into_iter().next().filter(|s| !s.is_empty())
}

fn extract_attr_ci(attrs: &str, attr_name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{}=\"", attr_name.to_ascii_lowercase());
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(&needle) {
        let idx = from + rel;
        let prev_ok = idx == 0
            || attrs[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if prev_ok {
            let val_start = idx + needle.len();
            if let Some(end_rel) = attrs[val_start..].find('"') {
                return Some(attrs[val_start..val_start + end_rel].to_owned());
            }
        }
        from = idx + needle.len();
    }
    None
}

fn xml_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let open_pat = format!("<{}", tag.to_ascii_lowercase());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(&open_pat) {
        let start = pos + rel;
        let after = start + open_pat.len();
        if after < xml.len() && xml.as_bytes()[after].is_ascii_whitespace() {
            if let Some(gt_rel) = xml[after..].find('>') {
                let attrs = &xml[after..after + gt_rel];
                if let Some(v) = extract_attr_ci(attrs, attr) {
                    return Some(v);
                }
            }
        }
        pos = after;
    }
    None
}

fn split_name(full: &str) -> Value {
    let t = full.trim();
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

fn month_code(m: &str) -> Option<&'static str> {
    if !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) {
        return match m.parse::<u32>().ok()? {
            1 => Some("01"),
            2 => Some("02"),
            3 => Some("03"),
            4 => Some("04"),
            5 => Some("05"),
            6 => Some("06"),
            7 => Some("07"),
            8 => Some("08"),
            9 => Some("09"),
            10 => Some("10"),
            11 => Some("11"),
            12 => Some("12"),
            _ => None,
        };
    }
    let prefix: String = m.chars().take(3).collect::<String>().to_ascii_lowercase();
    match prefix.as_str() {
        "jan" => Some("01"),
        "feb" => Some("02"),
        "mar" => Some("03"),
        "apr" => Some("04"),
        "may" => Some("05"),
        "jun" => Some("06"),
        "jul" => Some("07"),
        "aug" => Some("08"),
        "sep" => Some("09"),
        "oct" => Some("10"),
        "nov" => Some("11"),
        "dec" => Some("12"),
        _ => None,
    }
}

fn pubmed_date(article: &str) -> Option<String> {
    let d = xml_blocks(article, "PubDate").into_iter().next()?;
    if let Some(y) = xml_one(&d, "Year") {
        let mm = xml_one(&d, "Month").and_then(|m| month_code(&m));
        let day = xml_one(&d, "Day");
        let mut parts = vec![y];
        if let Some(m) = mm {
            parts.push(m.to_owned());
            if let Some(dy) = day {
                if dy.len() == 1 {
                    parts.push(format!("0{dy}"));
                } else {
                    parts.push(dy);
                }
            }
        }
        return Some(parts.join("-"));
    }
    let medline = xml_one(&d, "MedlineDate")?;
    let b = medline.as_bytes();
    for i in 0..=b.len().saturating_sub(4) {
        if b[i..i + 4].iter().all(u8::is_ascii_digit) {
            return Some(medline[i..i + 4].to_owned());
        }
    }
    None
}

pub fn pubmed_to_item(article: &str) -> Map<String, Value> {
    let med = xml_blocks(article, "MedlineCitation")
        .into_iter()
        .next()
        .unwrap_or_else(|| article.to_owned());
    let pmid = xml_one(&med, "PMID");
    let art = xml_blocks(&med, "Article")
        .into_iter()
        .next()
        .unwrap_or_else(|| med.clone());

    let mut creators = Vec::new();
    for a in xml_blocks(&art, "Author") {
        let last = xml_one(&a, "LastName");
        let first = xml_one(&a, "ForeName").or_else(|| xml_one(&a, "Initials"));
        let coll = xml_one(&a, "CollectiveName");
        if let Some(l) = last {
            creators.push(serde_json::json!({
                "creatorType": "author",
                "firstName": first.unwrap_or_default(),
                "lastName": l,
            }));
        } else if let Some(c) = coll {
            creators.push(serde_json::json!({
                "creatorType": "author",
                "name": c,
            }));
        }
    }

    let mut abstract_parts = Vec::new();
    for (attrs, inner) in find_tag_spans(&art, "AbstractText") {
        let label = extract_attr_ci(attrs, "Label");
        let text = collapse_ws_trim(&decode_entities(&strip_xml_tags(inner)));
        if !text.is_empty() {
            if let Some(lbl) = label {
                abstract_parts.push(format!("{}: {text}", decode_entities(&lbl)));
            } else {
                abstract_parts.push(text);
            }
        }
    }

    // The article's own ids come first; each paper in its reference list has an `ArticleIdList` too.
    let ids = xml_blocks(article, "ArticleIdList")
        .into_iter()
        .next()
        .unwrap_or_default();
    let doi_raw = find_tag_spans(&ids, "ArticleId")
        .into_iter()
        .find(|(attrs, _)| extract_attr_ci(attrs, "IdType").as_deref() == Some("doi"))
        .map(|(_, inner)| inner.trim().to_owned())
        .or_else(|| {
            find_tag_spans(&art, "ELocationId")
                .into_iter()
                .find(|(attrs, _)| extract_attr_ci(attrs, "EIdType").as_deref() == Some("doi"))
                .map(|(_, inner)| inner.trim().to_owned())
        });
    let doi = doi_raw.as_deref().and_then(normalize_doi);
    let pmcid = find_tag_spans(&ids, "ArticleId")
        .into_iter()
        .find(|(attrs, _)| extract_attr_ci(attrs, "IdType").as_deref() == Some("pmc"))
        .map(|(_, inner)| inner.trim().to_owned())
        .filter(|s| !s.is_empty());

    let journal = xml_blocks(&art, "Journal")
        .into_iter()
        .next()
        .unwrap_or_default();
    let issn = xml_one(&journal, "ISSN");
    let extra_lines = [
        pmid.as_ref().map(|p| format!("PMID: {p}")),
        pmcid.as_ref().map(|p| format!("PMCID: {p}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");

    let mut tags = Vec::new();
    let mut seen_tags = HashSet::new();
    for raw_tag in xml_all(&med, "DescriptorName")
        .into_iter()
        .chain(xml_all(&med, "Keyword"))
    {
        let t = raw_tag.trim();
        if !t.is_empty() && seen_tags.insert(t.to_lowercase()) {
            tags.push(serde_json::json!({ "tag": t, "type": 1 }));
        }
    }

    let title = strip_markup(xml_one(&art, "ArticleTitle").as_deref().unwrap_or(""));
    let title = title.strip_suffix('.').unwrap_or(&title).to_owned();

    let mut out = Map::new();
    out.insert("itemType".into(), Value::String("journalArticle".into()));
    out.insert("title".into(), Value::String(title));
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }
    if !abstract_parts.is_empty() {
        out.insert(
            "abstractNote".into(),
            Value::String(abstract_parts.join("\n\n")),
        );
    }
    if let Some(pt) = xml_one(&journal, "Title") {
        out.insert("publicationTitle".into(), Value::String(pt));
    }
    if let Some(iso) = xml_one(&med, "ISOAbbreviation").or_else(|| xml_one(&journal, "ISOAbbreviation")) {
        out.insert("journalAbbreviation".into(), Value::String(iso));
    }
    if let Some(v) = xml_one(&journal, "Volume") {
        out.insert("volume".into(), Value::String(v));
    }
    if let Some(i) = xml_one(&journal, "Issue") {
        out.insert("issue".into(), Value::String(i));
    }
    if let Some(p) = xml_one(&art, "MedlinePgn") {
        out.insert("pages".into(), Value::String(p));
    }
    if let Some(d) = pubmed_date(&art) {
        out.insert("date".into(), Value::String(d));
    }
    if let Some(d) = doi {
        out.insert("DOI".into(), Value::String(d));
    }
    if let Some(i) = issn {
        out.insert("ISSN".into(), Value::String(i));
    }
    if let Some(l) = xml_one(&art, "Language") {
        out.insert("language".into(), Value::String(l));
    }
    if let Some(p) = pmid {
        out.insert(
            "url".into(),
            Value::String(format!("https://pubmed.ncbi.nlm.nih.gov/{p}/")),
        );
    }
    if !extra_lines.is_empty() {
        out.insert("extra".into(), Value::String(extra_lines));
    }
    if !tags.is_empty() {
        out.insert("tags".into(), Value::Array(tags));
    }
    compact_map(out)
}

pub fn fetch_pubmed(
    http: &dyn HttpBackend,
    pmid: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let url = with_mailto(
        &format!(
            "{EUTILS}/efetch.fcgi?db=pubmed&id={}&retmode=xml",
            encode_uri_component(pmid)
        ),
        mailto,
    );
    let Some(bytes) = http_get_bytes(http, &url, "application/xml, text/xml, */*", opts)? else {
        return Ok(None);
    };
    let xml = String::from_utf8_lossy(&bytes);
    let art = xml_blocks(&xml, "PubmedArticle")
        .into_iter()
        .next()
        .or_else(|| xml_blocks(&xml, "PubmedBookArticle").into_iter().next());
    let Some(art) = art else {
        return Ok(None);
    };
    let item = pubmed_to_item(&art);
    if item
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        Ok(Some(item))
    } else {
        Ok(None)
    }
}

/// Fetch many PMIDs in one `efetch` request (PubMed allows ~3 req/s without a key).
/// Returns found items keyed by their normalized PMID digits.
pub fn fetch_pubmed_batch(
    http: &dyn HttpBackend,
    pmids: &[String],
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<HashMap<String, Map<String, Value>>> {
    let mut out = HashMap::new();
    if pmids.is_empty() {
        return Ok(out);
    }
    let joined = pmids.join(",");
    let url = with_mailto(
        &format!(
            "{EUTILS}/efetch.fcgi?db=pubmed&id={}&retmode=xml",
            encode_uri_component(&joined)
        ),
        mailto,
    );
    let Some(bytes) = http_get_bytes(http, &url, "application/xml, text/xml, */*", opts)? else {
        return Ok(out);
    };
    let xml = String::from_utf8_lossy(&bytes);
    for art in xml_blocks(&xml, "PubmedArticle")
        .into_iter()
        .chain(xml_blocks(&xml, "PubmedBookArticle"))
    {
        let med = xml_blocks(&art, "MedlineCitation")
            .into_iter()
            .next()
            .unwrap_or_else(|| art.clone());
        let Some(pmid) = xml_one(&med, "PMID").map(|s| s.trim().to_owned()) else {
            continue;
        };
        let item = pubmed_to_item(&art);
        if item
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            out.insert(pmid, item);
        }
    }
    Ok(out)
}

pub fn europe_pmc_to_item(r: &Value) -> Map<String, Value> {
    let creators: Vec<Value> = r
        .get("authorList")
        .and_then(|al| al.get("author"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| {
                    if let Some(last) = a.get("lastName").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        let first = a
                            .get("firstName")
                            .or_else(|| a.get("initials"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        serde_json::json!({
                            "creatorType": "author",
                            "firstName": first,
                            "lastName": last,
                        })
                    } else if let Some(coll) = a.get("collectiveName").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        serde_json::json!({
                            "creatorType": "author",
                            "name": coll,
                        })
                    } else {
                        split_name(a.get("fullName").and_then(Value::as_str).unwrap_or(""))
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let j = r.get("journalInfo");
    let doi = r.get("doi").and_then(Value::as_str).and_then(normalize_doi);
    let pmid = r.get("pmid").and_then(Value::as_str).filter(|s| !s.is_empty());
    let pmcid = r.get("pmcid").and_then(Value::as_str).filter(|s| !s.is_empty());
    let extra = [
        pmid.map(|p| format!("PMID: {p}")),
        pmcid.map(|p| format!("PMCID: {p}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");

    let tags: Vec<Value> = r
        .get("keywordList")
        .and_then(|kl| kl.get("keyword"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|k| match k {
                    Value::String(s) if !s.trim().is_empty() => {
                        Some(serde_json::json!({ "tag": s.trim(), "type": 1 }))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let title_raw = r.get("title").and_then(Value::as_str).unwrap_or("");
    let title = strip_markup(title_raw);
    let title = title.strip_suffix('.').unwrap_or(&title).to_owned();

    let mut out = Map::new();
    out.insert("itemType".into(), Value::String("journalArticle".into()));
    out.insert("title".into(), Value::String(title));
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }
    if let Some(abs) = r.get("abstractText").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert("abstractNote".into(), Value::String(strip_markup(abs)));
    }
    if let Some(pt) = j
        .and_then(|x| x.get("journal"))
        .and_then(|x| x.get("title"))
        .and_then(Value::as_str)
    {
        out.insert("publicationTitle".into(), Value::String(pt.to_owned()));
    }
    if let Some(iso) = j
        .and_then(|x| x.get("journal"))
        .and_then(|x| x.get("isoabbreviation"))
        .and_then(Value::as_str)
    {
        out.insert("journalAbbreviation".into(), Value::String(iso.to_owned()));
    }
    if let Some(v) = j.and_then(|x| x.get("volume")) {
        if let Some(s) = v.as_str() {
            out.insert("volume".into(), Value::String(s.to_owned()));
        } else if let Some(n) = v.as_i64() {
            out.insert("volume".into(), Value::String(n.to_string()));
        }
    }
    if let Some(i) = j.and_then(|x| x.get("issue")) {
        if let Some(s) = i.as_str() {
            out.insert("issue".into(), Value::String(s.to_owned()));
        } else if let Some(n) = i.as_i64() {
            out.insert("issue".into(), Value::String(n.to_string()));
        }
    }
    if let Some(p) = r.get("pageInfo").and_then(Value::as_str) {
        out.insert("pages".into(), Value::String(p.to_owned()));
    }
    let date = r
        .get("firstPublicationDate")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            j.and_then(|x| x.get("yearOfPublication"))
                .and_then(Value::as_i64)
                .map(|y| y.to_string())
        })
        .or_else(|| {
            r.get("pubYear").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => n.as_i64().map(|y| y.to_string()),
                _ => None,
            })
        });
    if let Some(d) = date {
        out.insert("date".into(), Value::String(d));
    }
    if let Some(ref d) = doi {
        out.insert("DOI".into(), Value::String(d.clone()));
    }
    if let Some(issn) = j
        .and_then(|x| x.get("journal"))
        .and_then(|x| x.get("issn"))
        .and_then(Value::as_str)
    {
        out.insert("ISSN".into(), Value::String(issn.to_owned()));
    }
    let url = pmcid
        .map(|p| format!("https://www.ncbi.nlm.nih.gov/pmc/articles/{p}/"))
        .or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));
    if let Some(u) = url {
        out.insert("url".into(), Value::String(u));
    }
    if !extra.is_empty() {
        out.insert("extra".into(), Value::String(extra));
    }
    if !tags.is_empty() {
        out.insert("tags".into(), Value::Array(tags));
    }
    compact_map(out)
}

pub fn fetch_pmc(
    http: &dyn HttpBackend,
    pmcid: &str,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let q = encode_uri_component(&format!("PMCID:{pmcid}"));
    let url = format!(
        "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query={q}&format=json&resultType=core&pageSize=1"
    );
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let Some(r) = res
        .get("resultList")
        .and_then(|rl| rl.get("result"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return Ok(None);
    };
    if r.get("title")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Ok(None);
    }
    Ok(Some(europe_pmc_to_item(r)))
}

pub fn arxiv_to_item(entry: &str, id: &str) -> Map<String, Value> {
    let creators: Vec<Value> = xml_blocks(entry, "author")
        .into_iter()
        .map(|a| split_name(xml_one(&a, "name").as_deref().unwrap_or("")))
        .filter(|c| {
            c.get("name").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                || c.get("lastName")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        })
        .collect();
    let doi = xml_one(entry, "arxiv:doi")
        .as_deref()
        .and_then(normalize_doi);
    let published = xml_one(entry, "published")
        .map(|s| s.chars().take(10).collect::<String>());
    let category = xml_attr(entry, "arxiv:primary_category", "term")
        .or_else(|| xml_attr(entry, "category", "term"));
    let journal_ref = xml_one(entry, "arxiv:journal_ref");
    let extra = [
        Some(format!(
            "arXiv:{id}{}",
            category
                .as_deref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default()
        )),
        journal_ref.map(|j| format!("Journal reference: {j}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");

    let mut tags = Vec::new();
    let lower = entry.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<category") {
        let start = pos + rel;
        let after = start + 9;
        if after < entry.len() && entry.as_bytes()[after].is_ascii_whitespace() {
            if let Some(gt_rel) = entry[after..].find('>') {
                let attrs = &entry[after..after + gt_rel];
                if let Some(term) = extract_attr_ci(attrs, "term") {
                    let t = term.trim();
                    if !t.is_empty() {
                        tags.push(serde_json::json!({ "tag": t, "type": 1 }));
                    }
                }
            }
        }
        pos = after;
    }

    let mut out = Map::new();
    out.insert("itemType".into(), Value::String("preprint".into()));
    if let Some(t) = xml_one(entry, "title") {
        out.insert("title".into(), Value::String(t));
    }
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }
    if let Some(s) = xml_one(entry, "summary") {
        out.insert("abstractNote".into(), Value::String(s));
    }
    if let Some(d) = published {
        out.insert("date".into(), Value::String(d));
    }
    out.insert("repository".into(), Value::String("arXiv".into()));
    out.insert("archiveID".into(), Value::String(format!("arXiv:{id}")));
    out.insert(
        "DOI".into(),
        Value::String(doi.unwrap_or_else(|| format!("10.48550/arXiv.{id}"))),
    );
    out.insert(
        "url".into(),
        Value::String(format!("https://arxiv.org/abs/{id}")),
    );
    out.insert("extra".into(), Value::String(extra));
    if !tags.is_empty() {
        out.insert("tags".into(), Value::Array(tags));
    }
    compact_map(out)
}

pub fn fetch_arxiv(
    http: &dyn HttpBackend,
    id: &str,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let url = format!(
        "https://export.arxiv.org/api/query?id_list={}&max_results=1",
        encode_uri_component(id)
    );
    let Some(bytes) = http_get_bytes(http, &url, "application/atom+xml, application/xml", opts)? else {
        return Ok(None);
    };
    let xml = String::from_utf8_lossy(&bytes);
    let Some(entry) = xml_blocks(&xml, "entry").into_iter().next() else {
        return Ok(None);
    };
    let Some(title) = xml_one(&entry, "title") else {
        return Ok(None);
    };
    if title.eq_ignore_ascii_case("error") || entry.contains("api/errors") {
        return Ok(None);
    }
    Ok(Some(arxiv_to_item(&entry, id)))
}

/// Fetch many arXiv IDs in one Atom query (arXiv asks for one request at a time).
/// Returns found items keyed by the matching requested ID.
pub fn fetch_arxiv_batch(
    http: &dyn HttpBackend,
    ids: &[String],
    opts: &NetOptions,
) -> CoreResult<HashMap<String, Map<String, Value>>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let joined = ids.join(",");
    let url = format!(
        "https://export.arxiv.org/api/query?id_list={}&max_results={}",
        encode_uri_component(&joined),
        ids.len()
    );
    let Some(bytes) = http_get_bytes(http, &url, "application/atom+xml, application/xml", opts)? else {
        return Ok(out);
    };
    let xml = String::from_utf8_lossy(&bytes);
    let wanted: HashMap<String, &str> = ids
        .iter()
        .map(|id| (id.to_ascii_lowercase(), id.as_str()))
        .collect();
    for entry in xml_blocks(&xml, "entry") {
        let Some(title) = xml_one(&entry, "title") else {
            continue;
        };
        if title.eq_ignore_ascii_case("error") || entry.contains("api/errors") {
            continue;
        }
        let raw_id = xml_one(&entry, "id").unwrap_or_default();
        let tail = raw_id
            .split_once("/abs/")
            .map(|(_, rest)| rest)
            .unwrap_or(&raw_id);
        let core = match tail.rfind('v') {
            Some(pos) if pos > 0 && tail[pos + 1..].chars().all(|c| c.is_ascii_digit()) => {
                &tail[..pos]
            }
            _ => tail,
        };
        if let Some(&req_id) = wanted.get(&core.to_ascii_lowercase()) {
            out.insert(req_id.to_owned(), arxiv_to_item(&entry, req_id));
        } else if let Some(found) = find_arxiv_id(&raw_id)
            && let Some(&req_id) = wanted.get(&found.to_ascii_lowercase())
        {
            out.insert(req_id.to_owned(), arxiv_to_item(&entry, req_id));
        }
    }
    Ok(out)
}

pub fn open_library_to_item(b: &Value, isbn: &str) -> Map<String, Value> {
    let creators: Vec<Value> = b
        .get("authors")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| split_name(a.get("name").and_then(Value::as_str).unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    let title = match (
        b.get("title").and_then(Value::as_str),
        b.get("subtitle").and_then(Value::as_str).filter(|s| !s.is_empty()),
    ) {
        (Some(t), Some(sub)) => Some(format!("{t}: {sub}")),
        (Some(t), None) => Some(t.to_owned()),
        _ => None,
    };
    let tags: Vec<Value> = b
        .get("subjects")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| match s {
                    Value::String(st) if !st.trim().is_empty() => {
                        Some(serde_json::json!({ "tag": st.trim(), "type": 1 }))
                    }
                    Value::Object(o) => o
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(|x| serde_json::json!({ "tag": x, "type": 1 })),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut out = Map::new();
    out.insert("itemType".into(), Value::String("book".into()));
    if let Some(t) = title {
        out.insert("title".into(), Value::String(t));
    }
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }
    if let Some(d) = b.get("publish_date").and_then(Value::as_str) {
        out.insert("date".into(), Value::String(d.to_owned()));
    }
    if let Some(p) = b
        .get("publishers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|x| x.get("name"))
        .and_then(Value::as_str)
    {
        out.insert("publisher".into(), Value::String(p.to_owned()));
    }
    if let Some(p) = b
        .get("publish_places")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|x| x.get("name"))
        .and_then(Value::as_str)
    {
        out.insert("place".into(), Value::String(p.to_owned()));
    }
    if let Some(n) = b.get("number_of_pages").and_then(Value::as_i64)
        && n != 0
    {
        out.insert("numPages".into(), Value::String(n.to_string()));
    }
    out.insert("ISBN".into(), Value::String(isbn.to_owned()));
    if let Some(u) = b.get("url").and_then(Value::as_str) {
        out.insert("url".into(), Value::String(u.to_owned()));
    }
    if !tags.is_empty() {
        out.insert("tags".into(), Value::Array(tags));
    }
    compact_map(out)
}

pub fn google_books_to_item(v: &Value, isbn: &str) -> Map<String, Value> {
    let creators: Vec<Value> = v
        .get("authors")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(split_name)
                .collect()
        })
        .unwrap_or_default();
    let title = match (
        v.get("title").and_then(Value::as_str),
        v.get("subtitle").and_then(Value::as_str).filter(|s| !s.is_empty()),
    ) {
        (Some(t), Some(sub)) => Some(format!("{t}: {sub}")),
        (Some(t), None) => Some(t.to_owned()),
        _ => None,
    };
    let tags: Vec<Value> = v
        .get("categories")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(|s| serde_json::json!({ "tag": s, "type": 1 }))
                .collect()
        })
        .unwrap_or_default();

    let mut out = Map::new();
    out.insert("itemType".into(), Value::String("book".into()));
    if let Some(t) = title {
        out.insert("title".into(), Value::String(t));
    }
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }
    if let Some(d) = v.get("publishedDate").and_then(Value::as_str) {
        out.insert("date".into(), Value::String(d.to_owned()));
    }
    if let Some(p) = v.get("publisher").and_then(Value::as_str) {
        out.insert("publisher".into(), Value::String(p.to_owned()));
    }
    if let Some(n) = v.get("pageCount").and_then(Value::as_i64)
        && n != 0
    {
        out.insert("numPages".into(), Value::String(n.to_string()));
    }
    if let Some(desc) = v.get("description").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert("abstractNote".into(), Value::String(strip_markup(desc)));
    }
    if let Some(lang) = v.get("language").and_then(Value::as_str) {
        out.insert("language".into(), Value::String(lang.to_owned()));
    }
    out.insert("ISBN".into(), Value::String(isbn.to_owned()));
    if let Some(u) = v
        .get("canonicalVolumeLink")
        .or_else(|| v.get("infoLink"))
        .and_then(Value::as_str)
    {
        out.insert("url".into(), Value::String(u.to_owned()));
    }
    if !tags.is_empty() {
        out.insert("tags".into(), Value::Array(tags));
    }
    compact_map(out)
}

pub fn fetch_isbn(
    http: &dyn HttpBackend,
    isbn: &str,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let ol_url = format!(
        "https://openlibrary.org/api/books?bibkeys=ISBN:{isbn}&format=json&jscmd=data"
    );
    if let Ok(Some(res)) = get_json(http, &ol_url, opts)
        && let Some(b) = res.get(format!("ISBN:{isbn}"))
        && b.get("title")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        return Ok(Some(open_library_to_item(b, isbn)));
    }
    let gb_url = format!("https://www.googleapis.com/books/v1/volumes?q=isbn:{isbn}&maxResults=1");
    let Some(g) = get_json(http, &gb_url, opts)? else {
        return Ok(None);
    };
    let Some(v) = g
        .get("items")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|x| x.get("volumeInfo"))
    else {
        return Ok(None);
    };
    if v.get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        Ok(Some(google_books_to_item(v, isbn)))
    } else {
        Ok(None)
    }
}

pub fn fetch_doi(
    http: &dyn HttpBackend,
    doi: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    let lower = doi.to_ascii_lowercase();
    if let Some(arx_id) = lower.strip_prefix("10.48550/arxiv.") {
        let orig_tail = &doi["10.48550/arxiv.".len()..];
        if !arx_id.is_empty()
            && let Ok(Some(item)) = fetch_arxiv(http, orig_tail, opts)
        {
            return Ok(Some(item));
        }
    }
    let Some(m) = crossref_work(http, doi, mailto, opts)? else {
        return Ok(None);
    };
    let item = crate::references::sources::crossref_to_item(&m, doi);
    if item
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        Ok(Some(item))
    } else {
        Ok(None)
    }
}

// -----------------------------------------------------------------------------
// add.ts
// -----------------------------------------------------------------------------

fn match_labelled_digits_line(text: &str, label: &str) -> Option<String> {
    for line in text.split(['\n', '\r']) {
        let trimmed = line.trim_start();
        if trimmed.len() >= label.len()
            && trimmed[..label.len()].eq_ignore_ascii_case(label)
        {
            let rest = trimmed[label.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}

fn match_labelled_pmcid_line(text: &str) -> Option<String> {
    for line in text.split(['\n', '\r']) {
        let trimmed = line.trim_start();
        if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("pmcid:") {
            let rest = trimmed[6..].trim_start();
            if rest.len() >= 4 && rest[..3].eq_ignore_ascii_case("pmc") {
                let digits: String = rest[3..].chars().take_while(|c| c.is_ascii_digit()).collect();
                if !digits.is_empty() {
                    return Some(format!("PMC{digits}"));
                }
            }
        }
    }
    None
}

fn find_pmid_in_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let idx = lower.find("pubmed.ncbi.nlm.nih.gov/")?;
    let start = idx + "pubmed.ncbi.nlm.nih.gov/".len();
    let digits: String = url[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
    (!digits.is_empty()).then_some(digits)
}

fn find_pmcid_in_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("pmc") {
        let idx = from + rel;
        let prev_ok = idx == 0
            || url[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if prev_ok {
            let digits: String = url[idx + 3..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                let end = idx + 3 + digits.len();
                let next_ok = end == url.len()
                    || url[end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
                if next_ok {
                    return Some(format!("PMC{digits}"));
                }
            }
        }
        from = idx + 3;
    }
    None
}

pub fn identifiers_of(data: &Map<String, Value>) -> ItemIdentifiers {
    let extra = data.get("extra").and_then(Value::as_str).unwrap_or("");
    let url = data.get("url").and_then(Value::as_str).unwrap_or("");
    let doi = item_doi(data);
    let pmid = match_labelled_digits_line(extra, "PMID:").or_else(|| find_pmid_in_url(url));
    let pmcid = match_labelled_pmcid_line(extra).or_else(|| find_pmcid_in_url(url));
    let isbns = data
        .get("ISBN")
        .and_then(Value::as_str)
        .map(|s| {
            s.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .filter_map(normalize_isbn)
                .collect()
        })
        .unwrap_or_default();
    let archive = data.get("archiveID").and_then(Value::as_str).unwrap_or("");
    let mut arxiv = find_arxiv_id(archive)
        .or_else(|| find_arxiv_id(extra))
        .or_else(|| find_arxiv_id(url));
    if arxiv.is_none()
        && let Some(ref d) = doi
        && d.to_ascii_lowercase().starts_with("10.48550/arxiv.")
    {
        arxiv = Some(d["10.48550/arxiv.".len()..].to_owned());
    }
    ItemIdentifiers {
        doi,
        pmid,
        pmcid,
        isbns,
        arxiv,
    }
}

fn set_if_new(m: &mut HashMap<String, String>, k: Option<&str>, key: &str) {
    if let Some(k) = k
        && !k.is_empty()
    {
        m.entry(k.to_owned()).or_insert_with(|| key.to_owned());
    }
}

pub fn register_known(known: &mut KnownIdentifiers, key: &str, data: &Map<String, Value>) {
    let ids = identifiers_of(data);
    set_if_new(&mut known.doi, ids.doi.as_deref(), key);
    set_if_new(&mut known.pmid, ids.pmid.as_deref(), key);
    set_if_new(&mut known.pmcid, ids.pmcid.as_deref(), key);
    for isbn in &ids.isbns {
        set_if_new(&mut known.isbn, Some(isbn.as_str()), key);
    }
    set_if_new(&mut known.arxiv, ids.arxiv.as_deref(), key);
}

fn find_existing(known: &KnownIdentifiers, data: &Map<String, Value>) -> Option<String> {
    let ids = identifiers_of(data);
    ids.doi
        .as_deref()
        .and_then(|d| known.doi.get(d))
        .or_else(|| ids.pmid.as_deref().and_then(|p| known.pmid.get(p)))
        .or_else(|| ids.pmcid.as_deref().and_then(|p| known.pmcid.get(p)))
        .or_else(|| ids.isbns.iter().find_map(|i| known.isbn.get(i)))
        .or_else(|| ids.arxiv.as_deref().and_then(|a| known.arxiv.get(a)))
        .cloned()
}

fn known_for(known: &KnownIdentifiers, p: &ParsedId) -> Option<String> {
    match p.kind {
        IdKind::Doi => known.doi.get(&p.id).cloned(),
        IdKind::Pmid => known.pmid.get(&p.id).cloned(),
        IdKind::Pmcid => known.pmcid.get(&p.id).cloned(),
        IdKind::Isbn => known.isbn.get(&p.id).cloned(),
        IdKind::Arxiv => known.arxiv.get(&p.id).cloned(),
    }
}

/// Fast single-item duplicate check for `add_by_url`: skips SQLite altogether when the item carries
/// no scholarly identifiers. Otherwise the `item_ident` index returns the few items sharing an
/// identifier (a primary-key lookup, independent of library size) and only those are parsed and
/// compared with the exact identifier rules used for batch imports.
fn find_existing_in_db(
    db: &dyn SqlBackend,
    library_id: i64,
    data: &Map<String, Value>,
) -> CoreResult<Option<String>> {
    let ids = identifiers_of(data);
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(d) = ids.doi.as_deref() {
        pairs.push((KIND_DOI, d));
    }
    if let Some(p) = ids.pmid.as_deref() {
        pairs.push((KIND_PMID, p));
    }
    if let Some(p) = ids.pmcid.as_deref() {
        pairs.push((KIND_PMCID, p));
    }
    for i in &ids.isbns {
        pairs.push((KIND_ISBN, i.as_str()));
    }
    if let Some(a) = ids.arxiv.as_deref() {
        pairs.push((KIND_ARXIV, a));
    }
    if pairs.is_empty() {
        return Ok(None);
    }

    let keys = find_existing_by_identifiers(db, library_id, &pairs)?;
    if keys.is_empty() {
        return Ok(None);
    }

    let placeholders = vec!["?"; keys.len()].join(", ");
    let sql = format!(
        "SELECT key, data FROM items \
         WHERE key IN ({placeholders}) AND parent_key IS NULL AND deleted = 0 AND library_id = ? \
           AND item_type NOT IN ('attachment','note','annotation') \
         ORDER BY rowid"
    );
    let mut params: Vec<SqlValue> = keys.into_iter().map(SqlValue::Text).collect();
    params.push(SqlValue::Integer(library_id));

    let rows = db.query_rows(&sql, &params)?;
    let mut known = KnownIdentifiers::default();
    for r in rows {
        let Some(key) = r.get_str("key") else {
            continue;
        };
        let Some(raw) = r.get_str("data") else {
            continue;
        };
        if let Ok(parsed) = serde_json::from_str::<Map<String, Value>>(raw) {
            register_known(&mut known, key, &parsed);
        }
    }
    Ok(find_existing(&known, data))
}

pub fn load_known(db: &dyn SqlBackend, library_id: i64) -> CoreResult<KnownIdentifiers> {
    let mut k = KnownIdentifiers::default();
    let rows = db.query_rows(
        "SELECT key, data FROM items
         WHERE parent_key IS NULL AND deleted = 0 AND library_id = ? AND item_type NOT IN ('attachment','note','annotation')",
        &[SqlValue::Integer(library_id)],
    )?;
    for r in rows {
        let Some(key) = r.get_str("key") else {
            continue;
        };
        let Some(raw) = r.get_str("data") else {
            continue;
        };
        if let Ok(data) = serde_json::from_str::<Map<String, Value>>(raw) {
            register_known(&mut k, key, &data);
        }
    }
    Ok(k)
}

pub fn fetch_by_identifier(
    http: &dyn HttpBackend,
    p: &ParsedId,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Map<String, Value>>> {
    match p.kind {
        IdKind::Doi => fetch_doi(http, &p.id, mailto, opts),
        IdKind::Pmid => fetch_pubmed(http, &p.id, mailto, opts),
        IdKind::Pmcid => fetch_pmc(http, &p.id, opts),
        IdKind::Arxiv => fetch_arxiv(http, &p.id, opts),
        IdKind::Isbn => fetch_isbn(http, &p.id, opts),
    }
}

fn kind_label(k: IdKind) -> &'static str {
    match k {
        IdKind::Doi => "DOI",
        IdKind::Pmid => "PMID",
        IdKind::Pmcid => "PMCID",
        IdKind::Arxiv => "arXiv ID",
        IdKind::Isbn => "ISBN",
    }
}

pub enum AddOneOutcome {
    Added(ItemDetail),
    Existing(String),
}

pub fn add_one(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    p: &ParsedId,
    known: &mut KnownIdentifiers,
    collection_key: Option<&str>,
    auto_tag: bool,
    library_id: Option<i64>,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<AddOneOutcome> {
    if let Some(have) = known_for(known, p) {
        return Ok(AddOneOutcome::Existing(have));
    }
    let Some(mut data) = fetch_by_identifier(http, p, mailto, opts)? else {
        return Err(CoreError::InvalidInput(format!(
            "no record found for this {}",
            kind_label(p.kind)
        )));
    };
    if let Some(dup) = find_existing(known, &data) {
        return Ok(AddOneOutcome::Existing(dup));
    }
    if let Some(ck) = collection_key
        && !ck.is_empty()
    {
        data.insert(
            "collections".into(),
            Value::Array(vec![Value::String(ck.to_owned())]),
        );
    }
    if !auto_tag {
        data.remove("tags");
    }
    let detail = create_item(db, &data, library_id, CreateItemOptions::default())?;
    let key = detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let _ = index_item(db, &key);
    register_known(known, &key, &detail.data);
    Ok(AddOneOutcome::Added(detail))
}

pub fn add_by_identifier(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    text: &str,
    collection_key: Option<&str>,
    auto_tag: bool,
    library_id: Option<i64>,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<AddByIdentifierResult> {
    if text.trim().is_empty() {
        return Err(CoreError::http(400, "text is required"));
    }
    let parsed = parse_identifiers(text);
    let mut result = AddByIdentifierResult {
        added: Vec::new(),
        failed: parsed
            .unknown
            .iter()
            .map(|id| AddFailed {
                id: id.clone(),
                error: "not a recognised identifier (DOI, PMID, PMCID, arXiv ID or ISBN)"
                    .to_owned(),
            })
            .collect(),
        existing: Vec::new(),
    };
    if parsed.ids.is_empty() && parsed.unknown.is_empty() {
        return Err(CoreError::http(400, "no identifiers found"));
    }
    let lib = match library_id {
        Some(l) => l,
        None => match collection_key.filter(|s| !s.is_empty()) {
            Some(ck) => library_of_collection(db, ck)?.unwrap_or(USER_LIBRARY),
            None => USER_LIBRARY,
        },
    };
    assert_writable(db, lib)?;
    let mut known = load_known(db, lib)?;
    for p in parsed.ids {
        match add_one(
            db,
            http,
            &p,
            &mut known,
            collection_key.filter(|s| !s.is_empty()),
            auto_tag,
            Some(lib),
            mailto,
            opts,
        ) {
            Ok(AddOneOutcome::Added(d)) => result.added.push(d),
            Ok(AddOneOutcome::Existing(k)) => result.existing.push(AddExisting { id: p.raw, key: k }),
            Err(e) => result.failed.push(AddFailed {
                id: p.raw,
                error: match e {
                    CoreError::InvalidInput(m) => m,
                    other => other.to_string(),
                },
            }),
        }
    }
    Ok(result)
}

// -----------------------------------------------------------------------------
// Native URL & HTML metadata capture (html_meta.rs + identifier enrichment)
// -----------------------------------------------------------------------------

pub(crate) fn validate_fetch_url(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::http(400, "url is required"));
    }
    let parsed = ParsedUrl::parse(trimmed).map_err(|_| CoreError::http(400, "invalid url"))?;
    if (parsed.scheme != "http" && parsed.scheme != "https") || parsed.hostname.is_empty() {
        return Err(CoreError::http(400, "url must use http or https"));
    }
    Ok(parsed.href())
}

/// Extract metadata from HTML and optionally enrich sparse pages using Zinc's
/// existing Crossref / PubMed / Europe PMC / arXiv / ISBN resolvers.
/// Returns true when the page HTML already yielded complete scholarly metadata (title, creators,
/// and venue/date) so a blocking external Crossref/PubMed enrichment round-trip is unnecessary.
fn has_complete_html_metadata(item: &Map<String, Value>) -> bool {
    let item_type = item.get("itemType").and_then(Value::as_str).unwrap_or("");
    if item_type.is_empty() || item_type == "webpage" {
        return false;
    }
    let has_title = item
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_creators = item
        .get("creators")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    let has_venue = ["publicationTitle", "bookTitle", "proceedingsTitle", "university", "repository"]
        .iter()
        .any(|k| {
            item.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        });
    let has_date = item
        .get("date")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !(has_title && has_creators && (has_venue || has_date)) {
        return false;
    }
    if item_type == "journalArticle" {
        // Journal pages that omit volume/issue/pages still benefit from Crossref enrichment.
        return ["volume", "issue", "pages"].iter().any(|k| {
            item.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        });
    }
    true
}

pub fn extract_and_enrich_html(
    http: &dyn HttpBackend,
    html: &str,
    page_url: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
    enrich: bool,
) -> CoreResult<UrlMetadataResult> {
    let extracted = extract_html_metadata(html, page_url);
    let mut item = extracted.item.clone();
    let mut enriched_via = None;

    // PubMed's pages cut the abstract short, leave out the page numbers and give only initials for
    // the authors, so its own record is used instead.
    if enrich && let Some(pmid) = find_pmid_in_url(page_url) {
        let opts = NetOptions {
            retries: 0,
            ..opts.clone()
        };
        if let Ok(Some(mut record)) = fetch_pubmed(http, &pmid, mailto, &opts) {
            record.insert("libraryCatalog".into(), Value::String("PubMed".into()));
            return Ok(UrlMetadataResult {
                item: record,
                extracted,
                enriched_via: Some(IdKind::Pmid),
            });
        }
    }

    if enrich && !has_complete_html_metadata(&extracted.item) {
        // Best-effort enrichment on sparse pages fails fast rather than sleeping on retries.
        let enrich_opts = NetOptions {
            retries: 0,
            ..opts.clone()
        };
        for pid in extracted.identifiers.to_parsed_ids() {
            if let Ok(Some(api_item)) = fetch_by_identifier(http, &pid, mailto, &enrich_opts) {
                item = merge_enriched_with_html(&api_item, &extracted);
                enriched_via = Some(pid.kind);
                break;
            }
        }
    }

    Ok(UrlMetadataResult {
        item,
        extracted,
        enriched_via,
    })
}

/// Returns true when the first 1024 bytes contain the `%PDF-` signature.
pub fn looks_like_pdf_bytes(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    head.windows(5).any(|w| w == b"%PDF-")
}

/// Extract scholarly identifiers and a fallback title guess from raw PDF bytes without network I/O.
pub fn inspect_pdf_bytes_hints(bytes: &[u8]) -> CoreResult<(PdfInspectHints, String)> {
    let extracted = extract_pdf_text(bytes, None, None)
        .map_err(|e| CoreError::InvalidInput(format!("could not read the PDF text: {e}")))?;
    let head: String = extracted.text.chars().take(HEAD_CHARS).collect();
    let identifiers = extract_pdf_identifiers(&head)
        .into_iter()
        .map(|p| PdfHintIdentifier {
            kind: p.kind,
            id: p.id,
            raw: p.raw,
        })
        .collect();
    let guess = title_guess(&head);
    let text_len = extracted.text.len();
    Ok((
        PdfInspectHints {
            attachment_key: String::new(),
            identifiers,
            title_guess: guess,
            text_len,
        },
        extracted.text,
    ))
}

/// Inspect a stored PDF attachment (standalone or child), caching extracted text in `fulltext`
/// and returning discovered identifiers and title guess without requiring outbound HTTP.
pub fn inspect_pdf_attachment(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    attachment_key: &str,
    env: &AddFileEnv,
) -> CoreResult<PdfInspectHints> {
    let rows = db.query_rows(
        "SELECT a.content_type, a.path FROM attachments a WHERE a.item_key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "attachment not found"));
    };
    let ct = row.get_str("content_type").unwrap_or("");
    let path = row.get_str("path").unwrap_or("");
    let is_pdf = ct.to_ascii_lowercase().contains("pdf")
        || path.to_ascii_lowercase().ends_with(".pdf");
    if !is_pdf {
        return Err(CoreError::http(400, "not a PDF"));
    }
    if path.is_empty() {
        return Err(CoreError::http(400, "the attachment has no file"));
    }

    let existing_ft = db
        .query_rows(
            "SELECT content FROM fulltext WHERE attachment_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )
        .ok()
        .and_then(|r| r.first().and_then(|x| x.get_str("content").map(str::to_owned)));

    let text = if let Some(cached) = existing_ft.filter(|s| !s.trim().is_empty()) {
        cached
    } else {
        let Some(resolved) = resolve_stored_path_with_base(Some(path), env.base_dir.as_deref())
        else {
            return Err(CoreError::http(404, "attachment path unresolved"));
        };
        let bytes = fs
            .read_bytes(&resolved)
            .map_err(|e| CoreError::http(404, format!("could not read attachment file: {e}")))?;
        let extracted = extract_pdf_text(&bytes, None, None)
            .map_err(|e| CoreError::http(422, format!("could not read the PDF text: {e}")))?;
        let now = resolve_now_iso(db, env.now_iso.as_deref());
        let _ = db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'pdf-hayro', ?)
             ON CONFLICT(attachment_key) DO UPDATE SET content = excluded.content, source = excluded.source, indexed_at = excluded.indexed_at",
            &[
                SqlValue::Text(attachment_key.to_owned()),
                SqlValue::Text(extracted.text.clone()),
                SqlValue::Text(now),
            ],
        );
        extracted.text
    };

    let head: String = text.chars().take(HEAD_CHARS).collect();
    let identifiers = extract_pdf_identifiers(&head)
        .into_iter()
        .map(|p| PdfHintIdentifier {
            kind: p.kind,
            id: p.id,
            raw: p.raw,
        })
        .collect();
    let guess = title_guess(&head);
    Ok(PdfInspectHints {
        attachment_key: attachment_key.to_owned(),
        identifiers,
        title_guess: guess,
        text_len: text.len(),
    })
}

fn clean_pdf_filename_title(url: &str) -> String {
    let raw_seg = ParsedUrl::parse(url)
        .ok()
        .and_then(|u| {
            u.path
                .rsplit('/')
                .find(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let stripped = raw_seg
        .strip_suffix(".pdf")
        .or_else(|| raw_seg.strip_suffix(".PDF"))
        .unwrap_or(&raw_seg);
    let cleaned = stripped
        .replace("%20", " ")
        .replace(['_', '+'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        "PDF Document".to_owned()
    } else {
        cleaned
    }
}

/// True when `html` is just a browser PDF-viewer wrapper (`<embed type="application/pdf">`)
/// with no real webpage metadata, so `add_by_url` should inspect the PDF instead of saving a webpage.
fn is_pdf_viewer_stub_html(html: &str) -> bool {
    if html.len() > 8192 {
        return false;
    }
    let lower = html.to_ascii_lowercase();
    lower.contains("application/pdf")
        && (lower.contains("<embed") || lower.contains("<object"))
        && !lower.contains("citation_title")
        && !lower.contains("citation_doi")
        && !lower.contains("application/ld+json")
}

/// Extract metadata directly from PDF bytes (identifiers in URL or PDF text + Crossref title
/// lookup), falling back to a `document` item (never a bare `webpage`) when no match is found.
fn extract_and_enrich_pdf_bytes(
    http: &dyn HttpBackend,
    bytes: &[u8],
    pdf_url: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
    enrich: bool,
) -> UrlMetadataResult {
    let head = extract_pdf_text(bytes, None, None)
        .map(|e| e.text.chars().take(HEAD_CHARS).collect::<String>())
        .unwrap_or_default();
    let guess = title_guess(&head);

    let mut candidates: Vec<ParsedId> = parse_identifiers(pdf_url).ids;
    for pid in extract_pdf_identifiers(&head) {
        if !candidates.iter().any(|c| c.kind == pid.kind && c.id == pid.id) {
            candidates.push(pid);
        }
    }

    let mut enriched_item: Option<Map<String, Value>> = None;
    let mut enriched_via: Option<IdKind> = None;

    if enrich {
        let enrich_opts = NetOptions {
            retries: 0,
            ..opts.clone()
        };
        for pid in &candidates {
            if let Ok(Some(api_item)) = fetch_by_identifier(http, pid, mailto, &enrich_opts) {
                enriched_item = Some(api_item);
                enriched_via = Some(pid.kind);
                break;
            }
        }
        if enriched_item.is_none() && !guess.is_empty() {
            if let Ok(Some(hit)) = crossref_query(http, &guess, mailto, &enrich_opts)
                && let Some(doi) = hit.doi
            {
                let pid = ParsedId {
                    kind: IdKind::Doi,
                    id: doi.clone(),
                    raw: doi,
                };
                if let Ok(Some(api_item)) = fetch_by_identifier(http, &pid, mailto, &enrich_opts) {
                    enriched_item = Some(api_item);
                    enriched_via = Some(IdKind::Doi);
                }
            }
        }
    }

    let mut item = if let Some(mut api_item) = enriched_item {
        let has_url = api_item
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_url {
            api_item.insert("url".into(), Value::String(pdf_url.to_owned()));
        }
        api_item
    } else {
        let mut fallback = Map::new();
        fallback.insert("itemType".into(), Value::String("document".into()));
        let title = if !guess.is_empty() {
            guess
        } else {
            clean_pdf_filename_title(pdf_url)
        };
        fallback.insert("title".into(), Value::String(title));
        fallback.insert("url".into(), Value::String(pdf_url.to_owned()));
        fallback
    };
    item.insert("pdf_url".into(), Value::String(pdf_url.to_owned()));

    let mut ids = crate::additems::html_meta::ExtractedIdentifiers::default();
    for pid in &candidates {
        match pid.kind {
            IdKind::Doi if ids.doi.is_none() => ids.doi = Some(pid.id.clone()),
            IdKind::Pmid if ids.pmid.is_none() => ids.pmid = Some(pid.id.clone()),
            IdKind::Pmcid if ids.pmcid.is_none() => ids.pmcid = Some(pid.id.clone()),
            IdKind::Arxiv if ids.arxiv_id.is_none() => ids.arxiv_id = Some(pid.id.clone()),
            IdKind::Isbn => {
                if !ids.isbns.contains(&pid.id) {
                    ids.isbns.push(pid.id.clone());
                }
            }
            _ => {}
        }
    }

    let extracted = ExtractedPageMetadata {
        item: item.clone(),
        identifiers: ids,
        pdf_url: Some(pdf_url.to_owned()),
        canonical_url: Some(pdf_url.to_owned()),
        alternate_links: Vec::new(),
        sources: vec!["pdf".to_owned()],
    };

    UrlMetadataResult {
        item,
        extracted,
        enriched_via,
    }
}

/// Fetch a web page over HTTP(S), extract its HTML metadata, and optionally enrich it
/// via discovered scholarly identifiers.
pub fn fetch_url_metadata(
    http: &dyn HttpBackend,
    url: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
    enrich: bool,
) -> CoreResult<UrlMetadataResult> {
    let normalized_url = validate_fetch_url(url)?;
    let Some(res) = http_get(
        http,
        &normalized_url,
        "text/html, application/xhtml+xml, application/pdf, application/xml;q=0.9, */*;q=0.8",
        opts,
    )?
    else {
        return Err(CoreError::http(404, "page not found"));
    };
    if looks_like_pdf_bytes(&res.body) {
        return Ok(extract_and_enrich_pdf_bytes(
            http,
            &res.body,
            &normalized_url,
            mailto,
            opts,
            enrich,
        ));
    }
    let page = decode_page(&res);
    extract_and_enrich_html(http, &page.html, &normalized_url, mailto, opts, enrich)
}

/// Capture an item into the library from a web URL and/or pre-fetched HTML document,
/// with optional identifier-based metadata enrichment and library deduplication.
pub fn add_by_url(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    req: &AddByUrlRequest,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<AddByUrlResult> {
    let url = req.url.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let html = req.html.as_deref().filter(|s| !s.trim().is_empty());
    if url.is_none() && html.is_none() {
        return Err(CoreError::http(400, "url or html is required"));
    }

    let collection_key = req.collection_key.as_deref().filter(|s| !s.is_empty());
    let lib = match req.library_id {
        Some(l) => l,
        None => match collection_key {
            Some(ck) => library_of_collection(db, ck)?.unwrap_or(USER_LIBRARY),
            None => USER_LIBRARY,
        },
    };
    assert_writable(db, lib)?;

    let enrich = req.enrich.unwrap_or(true);
    let effective_html = html.filter(|h| !(url.is_some() && is_pdf_viewer_stub_html(h)));
    let resolved = if let Some(h) = effective_html {
        let page_url = match url {
            Some(u) => validate_fetch_url(u)?,
            None => String::new(),
        };
        extract_and_enrich_html(http, h, &page_url, mailto, opts, enrich)?
    } else {
        fetch_url_metadata(http, url.unwrap(), mailto, opts, enrich)?
    };

    let pdf_url = resolved
        .item
        .get("pdf_url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| resolved.extracted.pdf_url.clone())
        .or_else(|| {
            req.pdf_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    if let Some(existing_key) = find_existing_in_db(db, lib, &resolved.item)? {
        return Ok(AddByUrlResult {
            item: None,
            existing_key: Some(existing_key),
            pdf_url,
            alternate_links: resolved.extracted.alternate_links,
            sources: resolved.extracted.sources,
            enriched_via: resolved.enriched_via,
            tags_applied: None,
            pdf_attached: None,
            pdf_error: None,
            pdf_attachment_key: None,
        });
    }

    let mut data = resolved.item;
    data.remove("pdf_url");
    let has_title = data
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !has_title {
        if let Some(fallback_title) = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            data.insert("title".into(), Value::String(fallback_title.to_owned()));
        }
    }
    if let Some(ck) = collection_key {
        data.insert(
            "collections".into(),
            Value::Array(vec![Value::String(ck.to_owned())]),
        );
    }
    if req.auto_tag == Some(false) {
        data.remove("tags");
    }
    let mut tags_applied = None;
    let user_tags: Vec<&str> = req
        .tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect();
    if !user_tags.is_empty() {
        let mut merged = match data.remove("tags") {
            Some(Value::Array(arr)) => arr,
            _ => Vec::new(),
        };
        let mut seen: std::collections::HashSet<String> = merged
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .or_else(|| v.get("tag").and_then(Value::as_str))
                    .map(|s| s.trim().to_ascii_lowercase())
            })
            .collect();
        for tag in user_tags {
            if seen.insert(tag.to_ascii_lowercase()) {
                merged.push(serde_json::json!({ "tag": tag, "type": 0 }));
            }
        }
        data.insert("tags".into(), Value::Array(merged));
        tags_applied = Some(true);
    }

    let detail = create_item(db, &data, Some(lib), CreateItemOptions::default())?;
    let key = detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let _ = index_item(db, &key);

    Ok(AddByUrlResult {
        item: Some(detail),
        existing_key: None,
        pdf_url,
        alternate_links: resolved.extracted.alternate_links,
        sources: resolved.extracted.sources,
        enriched_via: resolved.enriched_via,
        tags_applied,
        pdf_attached: None,
        pdf_error: None,
        pdf_attachment_key: None,
    })
}

// -----------------------------------------------------------------------------
// parent.ts
// -----------------------------------------------------------------------------

pub fn create_parent(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    req: &CreateParentRequest,
    mailto: Option<&str>,
    opts: &NetOptions,
    env: &AddFileEnv,
) -> CoreResult<CreateParentResult> {
    if req.item_key.is_empty() {
        return Err(CoreError::http(400, "itemKey is required"));
    }
    let rows = db.query_rows(
        "SELECT item_type, parent_key FROM items WHERE key = ?",
        &[SqlValue::Text(req.item_key.clone())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "item not found"));
    };
    let item_type = row.get_str("item_type").unwrap_or("");
    if item_type != "attachment" && item_type != "note" {
        return Err(CoreError::http(
            400,
            "only a standalone attachment or note can get a parent item",
        ));
    }
    if row.get_str("parent_key").is_some_and(|s| !s.is_empty()) {
        return Err(CoreError::http(400, "the item already has a parent"));
    }

    let collections: Vec<String> = db
        .query_rows(
            "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
            &[SqlValue::Text(req.item_key.clone())],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();

    let lib = library_of_item(db, &req.item_key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;

    let text = req.text.as_deref().map(str::trim).unwrap_or("");
    let parent_key = if !text.is_empty() {
        let parsed = parse_identifiers(text);
        if parsed.ids.is_empty() {
            let msg = if let Some(u) = parsed.unknown.first() {
                format!("{u} is not a recognised identifier (DOI, PMID, PMCID, arXiv ID or ISBN)")
            } else {
                "no identifier found".to_owned()
            };
            return Err(CoreError::http(400, msg));
        }
        if parsed.ids.len() > 1 {
            return Err(CoreError::http(400, "enter one identifier"));
        }
        let mut known = load_known(db, lib)?;
        let outcome = add_one(
            db,
            http,
            &parsed.ids[0],
            &mut known,
            collections.first().map(String::as_str),
            true,
            Some(lib),
            mailto,
            opts,
        )
        .map_err(|e| match e {
            CoreError::InvalidInput(m) => CoreError::http(404, m),
            other => other,
        })?;
        match outcome {
            AddOneOutcome::Added(d) => {
                let pk = d
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                for c in collections.iter().skip(1) {
                    add_items_to_collection(db, c, &[pk.clone()])?;
                }
                pk
            }
            AddOneOutcome::Existing(pk) => {
                for c in &collections {
                    add_items_to_collection(db, c, &[pk.clone()])?;
                }
                pk
            }
        }
    } else {
        let pt = req.item_type.as_deref().unwrap_or("");
        if pt.is_empty() {
            return Err(CoreError::http(
                400,
                "itemType is required when no identifier is given",
            ));
        }
        if matches!(pt, "attachment" | "note" | "annotation") {
            return Err(CoreError::http(
                400,
                format!("a {pt} cannot be a parent item"),
            ));
        }
        let mut data = req.data.clone().unwrap_or_default();
        data.insert("itemType".into(), Value::String(pt.to_owned()));
        if let Some(title) = req.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            data.entry("title".to_owned())
                .or_insert_with(|| Value::String(title.to_owned()));
        }
        if !collections.is_empty() || !data.contains_key("collections") {
            data.insert(
                "collections".into(),
                Value::Array(collections.iter().cloned().map(Value::String).collect()),
            );
        }
        let detail = create_item(db, &data, Some(lib), CreateItemOptions::default())?;
        let pk = detail
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let _ = index_item(db, &pk);
        pk
    };

    reparent_item(db, &req.item_key, &parent_key, env.now_iso.as_deref())?;
    let parent = get_item_detail(db, &parent_key)?
        .ok_or_else(|| CoreError::Sql("parent item missing".into()))?;
    let item = get_item_detail(db, &req.item_key)?
        .ok_or_else(|| CoreError::Sql("child item missing".into()))?;
    Ok(CreateParentResult { parent, item })
}

// -----------------------------------------------------------------------------
// retrieve.ts
// -----------------------------------------------------------------------------

pub fn doi_candidates(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut labelled = Vec::new();
    let b = text.as_bytes();
    let mut i = 0usize;
    while i + 8 <= b.len() {
        if b[i] == b'1' && b[i + 1] == b'0' && b[i + 2] == b'.' {
            let mut j = i + 3;
            let mut digits = 0usize;
            while j < b.len() && digits < 9 && b[j].is_ascii_digit() {
                digits += 1;
                j += 1;
            }
            if digits >= 4 && j < b.len() && b[j] == b'/' {
                let mut cur = j + 1;
                let mut raw_cand = text[i..cur].to_owned();
                let mut breaks = 0usize;
                loop {
                    let seg_start = cur;
                    while cur < b.len() {
                        let ch = text[cur..].chars().next().unwrap();
                        if ch.is_whitespace() || matches!(ch, '"' | '<' | '>') {
                            break;
                        }
                        cur += ch.len_utf8();
                    }
                    raw_cand.push_str(&text[seg_start..cur]);
                    if breaks >= 2 || cur >= b.len() {
                        break;
                    }
                    let next_pos = if b[cur] == b'\r' && cur + 1 < b.len() && b[cur + 1] == b'\n' {
                        Some(cur + 2)
                    } else if b[cur] == b'\n' || b[cur] == b'\r' {
                        Some(cur + 1)
                    } else {
                        None
                    };
                    let Some(mut after_nl) = next_pos else {
                        break;
                    };
                    while after_nl < b.len() && matches!(b[after_nl], b' ' | b'\t') {
                        after_nl += 1;
                    }
                    let Some(next_ch) = text[after_nl..].chars().next() else {
                        break;
                    };
                    if next_ch.is_whitespace() || matches!(next_ch, '"' | '<' | '>') {
                        break;
                    }
                    let join = raw_cand.ends_with('/')
                        || raw_cand.ends_with('-')
                        || (raw_cand.ends_with('.') && next_ch.is_ascii_digit());
                    if join {
                        breaks += 1;
                        cur = after_nl;
                        continue;
                    }
                    break;
                }
                if raw_cand.len() > (j + 1 - i) {
                    let trimmed_cand = raw_cand.trim_end_matches(|c| matches!(c, '\'' | '?' | '!'));
                    if let Some(doi) = normalize_doi(trimmed_cand)
                        && !out.contains(&doi)
                        && !labelled.contains(&doi)
                    {
                        let before_start = text[..i]
                            .char_indices()
                            .rev()
                            .nth(19)
                            .map(|(idx, _)| idx)
                            .unwrap_or(0);
                        let before = text[before_start..i].to_ascii_lowercase();
                        if before.contains("doi") {
                            labelled.push(doi);
                        } else {
                            out.push(doi);
                        }
                    }
                    i = cur;
                    continue;
                }
            }
        }
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    labelled.extend(out);
    labelled.truncate(4);
    labelled
}

fn is_isbn_dash(c: char) -> bool {
    matches!(c, '-' | '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2212}')
}

fn scan_isbn_at(s: &str, allow_isbn10: bool) -> Option<(String, usize)> {
    let mut digits = String::with_capacity(13);
    let mut last_digit_end = 0usize;
    let mut ten_snapshot: Option<(String, usize)> = None;
    let mut chars = s.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        let ch_end = idx + ch.len_utf8();
        if ch.is_ascii_digit() {
            digits.push(ch);
            last_digit_end = ch_end;
        } else if matches!(ch, 'X' | 'x') && digits.len() == 9 && allow_isbn10 {
            digits.push(ch);
            last_digit_end = ch_end;
            let next_alnum = chars.peek().is_some_and(|&(_, nc)| nc.is_ascii_alphanumeric());
            if !next_alnum {
                return normalize_isbn(&digits).map(|norm| (norm, last_digit_end));
            }
            return None;
        } else if (is_isbn_dash(ch) || matches!(ch, ' ' | '\t')) && !digits.is_empty() {
            if digits.len() == 10 && !(digits.starts_with("978") || digits.starts_with("979")) {
                break;
            }
            continue;
        } else {
            break;
        }

        if digits.len() == 10 && allow_isbn10 {
            let next_alnum = chars.peek().is_some_and(|&(_, nc)| nc.is_ascii_alphanumeric());
            if !(digits.starts_with("978") || digits.starts_with("979")) {
                if next_alnum {
                    return None;
                }
                return normalize_isbn(&digits).map(|norm| (norm, last_digit_end));
            }
            if !next_alnum {
                if let Some(norm) = normalize_isbn(&digits) {
                    ten_snapshot = Some((norm, last_digit_end));
                }
            }
        } else if digits.len() == 13 {
            let next_alnum = chars.peek().is_some_and(|&(_, nc)| nc.is_ascii_alphanumeric());
            if !next_alnum {
                if let Some(norm) = normalize_isbn(&digits) {
                    return Some((norm, last_digit_end));
                }
            }
            return None;
        }
    }

    if digits.len() == 13 {
        if let Some(norm) = normalize_isbn(&digits) {
            return Some((norm, last_digit_end));
        }
    }
    if allow_isbn10 && digits.len() == 10 {
        if let Some(norm) = normalize_isbn(&digits) {
            return Some((norm, last_digit_end));
        }
    }
    ten_snapshot
}

/// Extract valid ISBN-13 (and normalized ISBN-10) candidates from PDF text.
/// Labelled ISBN matches come before unlabelled ISBN-13 / hyphenated ISBN-10 matches.
pub fn isbn_candidates(text: &str) -> Vec<String> {
    let mut labelled = Vec::new();
    let mut unlabelled = Vec::new();
    let lower = text.to_ascii_lowercase();
    let b = text.as_bytes();

    // 1. Labelled: isbn(?:-?1[03])?s*:?s*<isbn>
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("isbn") {
        let idx = from + rel;
        let prev_ok = idx == 0
            || text[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
        if prev_ok {
            let mut rest = &text[idx + 4..];
            let rest_lower = &lower[idx + 4..];
            if let Some(first) = rest.chars().next()
                && is_isbn_dash(first)
            {
                let dlen = first.len_utf8();
                if rest_lower[dlen..].starts_with("10") || rest_lower[dlen..].starts_with("13") {
                    rest = &rest[dlen + 2..];
                }
            } else if rest_lower.starts_with("10") || rest_lower.starts_with("13") {
                rest = &rest[2..];
            }
            rest = rest.trim_start_matches(|c: char| matches!(c, ' ' | '\t'));
            if let Some(after_colon) = rest.strip_prefix(':') {
                rest = after_colon.trim_start_matches(|c: char| matches!(c, ' ' | '\t'));
            }
            if let Some((isbn, _)) = scan_isbn_at(rest, true)
                && !labelled.contains(&isbn)
            {
                labelled.push(isbn);
            }
        }
        from = idx + 4;
    }

    // 2. Unlabelled ISBN-13 starting with 978/979, or 3-hyphen ISBN-10 (e.g. 0-306-40615-2).
    let mut i = 0usize;
    while i < b.len() {
        let prev_ok = i == 0
            || text[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && !is_isbn_dash(c));
        if prev_ok && b[i].is_ascii_digit() {
            if i + 3 <= b.len() && (&b[i..i + 3] == b"978" || &b[i..i + 3] == b"979") {
                if let Some((isbn, consumed)) = scan_isbn_at(&text[i..], false) {
                    if !labelled.contains(&isbn) && !unlabelled.contains(&isbn) {
                        unlabelled.push(isbn);
                    }
                    i += consumed;
                    continue;
                }
            } else if let Some((isbn, consumed)) = scan_isbn_at(&text[i..], true) {
                let raw = &text[i..i + consumed];
                let dash_count = raw.chars().filter(|&c| is_isbn_dash(c)).count();
                let has_space = raw.chars().any(|c| matches!(c, ' ' | '\t'));
                if dash_count == 3 && !has_space {
                    if !labelled.contains(&isbn) && !unlabelled.contains(&isbn) {
                        unlabelled.push(isbn);
                    }
                    i += consumed;
                    continue;
                }
            }
        }
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }

    labelled.extend(unlabelled);
    labelled.truncate(4);
    labelled
}

const OLD_ARXIV_ARCHIVES: &[&str] = &[
    "astro-ph", "cond-mat", "gr-qc", "hep-ex", "hep-lat", "hep-ph", "hep-th", "math-ph", "nlin",
    "nucl-ex", "nucl-th", "physics", "quant-ph", "math", "cs", "q-bio", "q-fin", "stat", "eess",
    "econ", "chao-dyn", "alg-geom", "dg-ga", "funct-an", "q-alg", "solv-int", "patt-sol",
    "adap-org", "comp-gas", "chem-ph", "supr-con", "mtrl-th", "acc-phys", "ao-sci", "atom-ph",
    "bayes-an", "cmp-lg", "plasm-ph",
];

fn find_bare_old_arxiv_id(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = text[from..].find('/') {
        let slash = from + rel;
        from = slash + 1;
        if slash + 8 > b.len() || !b[slash + 1..slash + 8].iter().all(u8::is_ascii_digit) {
            continue;
        }
        if slash + 8 < b.len() && b[slash + 8].is_ascii_digit() {
            continue;
        }
        let mut start = slash;
        if start >= 3
            && b[start - 3] == b'.'
            && b[start - 2].is_ascii_alphabetic()
            && b[start - 1].is_ascii_alphabetic()
        {
            start -= 3;
        }
        let base_end = start;
        while start > 0 && (b[start - 1].is_ascii_alphabetic() || b[start - 1] == b'-') {
            start -= 1;
        }
        if start == base_end {
            continue;
        }
        let prev_ok = start == 0
            || text[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '/' && c != '-');
        if !prev_ok {
            continue;
        }
        let archive = text[start..base_end].to_ascii_lowercase();
        if OLD_ARXIV_ARCHIVES.contains(&archive.as_str()) {
            return Some(text[start..slash + 8].to_owned());
        }
    }
    None
}

/// Extract candidate identifiers from PDF text in priority order: DOI first, then ISBN, then arXiv ID.
pub fn extract_pdf_identifiers(text: &str) -> Vec<ParsedId> {
    let mut out = Vec::new();
    for doi in doi_candidates(text) {
        out.push(ParsedId {
            kind: IdKind::Doi,
            id: doi.clone(),
            raw: doi,
        });
    }
    for isbn in isbn_candidates(text) {
        out.push(ParsedId {
            kind: IdKind::Isbn,
            id: isbn.clone(),
            raw: isbn,
        });
    }
    if let Some(arx) = find_arxiv_id(text).or_else(|| find_bare_old_arxiv_id(text)) {
        out.push(ParsedId {
            kind: IdKind::Arxiv,
            id: arx.clone(),
            raw: arx,
        });
    }
    out
}

fn is_noise_title_line(l: &str) -> bool {
    let lower = l.to_ascii_lowercase();
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("www.")
        || l.contains('©')
    {
        return true;
    }
    // ^\W*\d+\W*$
    let non_ws: Vec<char> = l.chars().collect();
    if non_ws.iter().any(|c| c.is_ascii_digit())
        && non_ws
            .iter()
            .all(|c| c.is_ascii_digit() || !(c.is_ascii_alphanumeric() || *c == '_'))
    {
        return true;
    }
    // ^(abstract|keywords?|introduction)\b
    for kw in ["abstract", "keywords", "keyword", "introduction"] {
        if let Some(after) = lower.strip_prefix(kw) {
            if after
                .chars()
                .next()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
            {
                return true;
            }
        }
    }
    false
}

pub fn title_guess(text: &str) -> String {
    let head: String = text.chars().take(3000).collect();
    let lines: Vec<String> = head
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .map(collapse_ws_trim)
        .filter(|l| l.chars().count() >= 15 && !is_noise_title_line(l))
        .take(3)
        .collect();
    lines.join(" ").chars().take(300).collect()
}

pub fn retrieve_one(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: Option<&dyn FsBackend>,
    attachment_key: &str,
    known: Option<&mut KnownIdentifiers>,
    opts: &RetrieveOptions,
    env: &AddFileEnv,
    extract_hook: Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> (RetrieveResult, Option<ItemDetail>) {
    let fail = |err: String| -> (RetrieveResult, Option<ItemDetail>) {
        (
            RetrieveResult {
                attachment_key: attachment_key.to_owned(),
                status: RetrieveStatus::Failed,
                item_key: None,
                via: None,
                renamed: None,
                error: Some(err),
            },
            None,
        )
    };

    let Ok(rows) = db.query_rows(
        "SELECT i.parent_key, i.deleted, a.content_type, a.path FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    ) else {
        return fail("database error".to_owned());
    };
    let Some(row) = rows.first() else {
        return fail("attachment not found".to_owned());
    };
    if row.get_str("parent_key").is_some_and(|s| !s.is_empty()) {
        return fail("the attachment already has a parent item".to_owned());
    }
    let ct = row.get_str("content_type").unwrap_or("");
    let path = row.get_str("path").unwrap_or("");
    let is_pdf = ct.to_ascii_lowercase().contains("pdf")
        || path.to_ascii_lowercase().ends_with(".pdf");
    if !is_pdf {
        return fail("not a PDF".to_owned());
    }
    if path.is_empty() {
        return fail("the attachment has no file".to_owned());
    }

    let lib = library_of_item(db, attachment_key)
        .ok()
        .flatten()
        .unwrap_or(USER_LIBRARY);
    if let Err(e) = assert_writable(db, lib).and_then(|_| assert_files_writable(db, lib)) {
        return fail(match e {
            CoreError::Http { message, .. } => message,
            other => other.to_string(),
        });
    }

    let mut owned_known;
    let known_ref = match known {
        Some(k) => k,
        None => match load_known(db, lib) {
            Ok(k) => {
                owned_known = k;
                &mut owned_known
            }
            Err(e) => return fail(e.to_string()),
        },
    };

    let existing_ft = db
        .query_rows(
            "SELECT content FROM fulltext WHERE attachment_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )
        .ok()
        .and_then(|r| r.first().and_then(|x| x.get_str("content").map(str::to_owned)));

    let had_hook = extract_hook.is_some();
    let mut full_content = existing_ft.unwrap_or_default();
    if full_content.trim().is_empty()
        && let Some(hook) = extract_hook
    {
        if let Err(e) = hook(db, attachment_key) {
            return fail(format!("could not read the PDF text: {e}"));
        }
        full_content = db
            .query_rows(
                "SELECT content FROM fulltext WHERE attachment_key = ?",
                &[SqlValue::Text(attachment_key.to_owned())],
            )
            .ok()
            .and_then(|r| r.first().and_then(|x| x.get_str("content").map(str::to_owned)))
            .unwrap_or_default();
    }
    if full_content.trim().is_empty() {
        if let Some(fs) = fs {
            let Some(resolved) = resolve_stored_path_with_base(Some(path), env.base_dir.as_deref())
            else {
                return fail("could not read the PDF text: attachment path unresolved".to_owned());
            };
            let bytes = match fs.read_bytes(&resolved) {
                Ok(b) => b,
                Err(e) => return fail(format!("could not read the PDF text: {e}")),
            };
            let extracted = match extract_pdf_text(&bytes, None, None) {
                Ok(res) => res,
                Err(e) => return fail(format!("could not read the PDF text: {e}")),
            };
            let now = resolve_now_iso(db, env.now_iso.as_deref());
            let _ = db.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'pdf-hayro', ?)
                 ON CONFLICT(attachment_key) DO UPDATE SET content = excluded.content, source = excluded.source, indexed_at = excluded.indexed_at",
                &[
                    SqlValue::Text(attachment_key.to_owned()),
                    SqlValue::Text(extracted.text.clone()),
                    SqlValue::Text(now),
                ],
            );
            full_content = extracted.text;
        } else if !had_hook {
            return fail("could not read the PDF text: no filesystem backend".to_owned());
        }
    }

    let head: String = full_content.chars().take(HEAD_CHARS).collect();
    if head.trim().is_empty() {
        return fail("the PDF has no text layer (scanned?)".to_owned());
    }

    let colls: Vec<String> = db
        .query_rows(
            "SELECT collection_key FROM collection_items WHERE item_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();

    let candidates: Vec<(ParsedId, RetrieveVia)> = extract_pdf_identifiers(&head)
        .into_iter()
        .filter_map(|pid| {
            let via = match pid.kind {
                IdKind::Doi => RetrieveVia::Doi,
                IdKind::Isbn => RetrieveVia::Isbn,
                IdKind::Arxiv => RetrieveVia::Arxiv,
                _ => return None,
            };
            Some((pid, via))
        })
        .collect();

    let guess = title_guess(&head);
    let mut last_error = "no DOI, ISBN, arXiv ID or matching title found in the PDF".to_owned();

    let try_id = |known_ref: &mut KnownIdentifiers,
                  p: &ParsedId,
                  via: RetrieveVia|
     -> CoreResult<(RetrieveResult, Option<ItemDetail>)> {
        let outcome = add_one(
            db,
            http,
            p,
            known_ref,
            colls.first().map(String::as_str),
            opts.auto_tag,
            Some(lib),
            opts.mailto.as_deref(),
            &opts.net,
        )?;
        let (status, parent_key) = match outcome {
            AddOneOutcome::Added(d) => {
                let pk = d
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                (RetrieveStatus::Retrieved, pk)
            }
            AddOneOutcome::Existing(pk) => (RetrieveStatus::Existing, pk),
        };
        reparent_item(db, attachment_key, &parent_key, env.now_iso.as_deref())?;
        if status == RetrieveStatus::Retrieved {
            for c in colls.iter().skip(1) {
                add_items_to_collection(db, c, &[parent_key.clone()])?;
            }
        }
        let mut renamed = None;
        if opts.rename
            && let Some(fs) = fs
        {
            let ropts = RenameOptions {
                own_storage_dir: env.own_storage_dir.as_deref(),
                managed_dir: env.managed_dir.as_deref(),
                base_dir: env.base_dir.as_deref(),
                now_iso: env.now_iso.as_deref(),
            };
            if let Ok(r) = rename_files_with_fs(db, fs, &[attachment_key.to_owned()], &ropts)
                && r.first().is_some_and(|x| x.status == RenameStatus::Renamed)
            {
                renamed = Some(true);
            }
        }
        let detail = get_item_detail(db, &parent_key).ok().flatten();
        Ok((
            RetrieveResult {
                attachment_key: attachment_key.to_owned(),
                status,
                item_key: Some(parent_key),
                via: Some(via),
                renamed,
                error: None,
            },
            detail,
        ))
    };

    for (pid, via) in &candidates {
        match try_id(known_ref, pid, *via) {
            Ok(res) => return res,
            Err(CoreError::Http { message, .. }) => return fail(message),
            Err(e) => {
                last_error = match e {
                    CoreError::InvalidInput(m) => m,
                    other => other.to_string(),
                };
            }
        }
    }

    if !guess.is_empty() {
        match crossref_query(http, &guess, opts.mailto.as_deref(), &opts.net) {
            Ok(Some(hit)) => {
                if let Some(ref doi) = hit.doi {
                    let pid = ParsedId {
                        kind: IdKind::Doi,
                        id: doi.clone(),
                        raw: doi.clone(),
                    };
                    match try_id(known_ref, &pid, RetrieveVia::Title) {
                        Ok(res) => return res,
                        Err(e) => {
                            last_error = match e {
                                CoreError::InvalidInput(m) => m,
                                other => other.to_string(),
                            };
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                last_error = e.to_string();
            }
        }
    }

    fail(last_error)
}

pub fn retrieve_metadata(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: Option<&dyn FsBackend>,
    attachment_keys: &[String],
    opts: &RetrieveOptions,
    env: &AddFileEnv,
    mut extract_hook: Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> CoreResult<RetrieveResponse> {
    if attachment_keys.is_empty() {
        return Err(CoreError::http(
            400,
            "attachmentKeys must be a non-empty array of strings",
        ));
    }
    let mut known_by_lib: HashMap<i64, KnownIdentifiers> = HashMap::new();
    let mut results = Vec::with_capacity(attachment_keys.len());
    let mut items: Vec<ItemDetail> = Vec::new();
    let mut seen_item_keys: HashSet<String> = HashSet::new();

    for key in attachment_keys {
        let lib = library_of_item(db, key)?.unwrap_or(USER_LIBRARY);
        if !known_by_lib.contains_key(&lib) {
            known_by_lib.insert(lib, load_known(db, lib)?);
        }
        let known = known_by_lib.get_mut(&lib).unwrap();
        let hook_reborrow = extract_hook
            .as_deref_mut()
            .map(|f| f as &mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>);
        let (res, item) = retrieve_one(db, http, fs, key, Some(known), opts, env, hook_reborrow);
        results.push(res);
        if let Some(it) = item
            && let Some(ik) = it.data.get("key").and_then(Value::as_str)
            && seen_item_keys.insert(ik.to_owned())
        {
            items.push(it);
        }
    }

    Ok(RetrieveResponse { results, items })
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::additems::api::{add_file_with, AddFileRequest};
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_base::traits::HttpResponse;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    const PUBMED_XML: &str = r#"<?xml version="1.0"?><PubmedArticleSet><PubmedArticle><MedlineCitation><PMID Version="1">31452104</PMID>
<Article><Journal><ISSN>1469-0705</ISSN><JournalIssue><Volume>55</Volume><Issue>2</Issue><PubDate><Year>2020</Year><Month>Feb</Month></PubDate></JournalIssue><Title>Ultrasound in obstetrics &amp; gynecology</Title><ISOAbbreviation>Ultrasound Obstet Gynecol</ISOAbbreviation></Journal>
<ArticleTitle>Fetal growth: a <i>new</i> chart.</ArticleTitle><Pagination><MedlinePgn>150-160</MedlinePgn></Pagination>
<Abstract><AbstractText Label="OBJECTIVE">To build a chart.</AbstractText><AbstractText Label="METHODS">We measured.</AbstractText></Abstract>
<AuthorList><Author><LastName>Doe</LastName><ForeName>John</ForeName></Author><Author><CollectiveName>The Fetal Group</CollectiveName></Author></AuthorList><Language>eng</Language></Article></MedlineCitation>
<PubmedData><ArticleIdList><ArticleId IdType="pubmed">31452104</ArticleId><ArticleId IdType="doi">10.1002/UOG.20123</ArticleId><ArticleId IdType="pmc">PMC7000001</ArticleId></ArticleIdList></PubmedData></PubmedArticle></PubmedArticleSet>"#;

    /// What a PubMed page says about its article.
    const PUBMED_PAGE: &str = r#"<html><head><title>Fetal growth: a new chart - PubMed</title>
<meta name="description" content="To build a ...">
<meta name="citation_title" content="Fetal growth: a new chart">
<meta name="citation_authors" content="Doe J;The Fetal Group;">
<meta name="citation_journal_title" content="Ultrasound in obstetrics & gynecology">
<meta name="citation_publisher" content="Ultrasound Obstet Gynecol">
<meta name="citation_volume" content="55"><meta name="citation_issue" content="2">
<meta name="citation_date" content="02/2020"><meta name="citation_pmid" content="31452104">
</head><body></body></html>"#;

    #[test]
    fn a_pubmed_page_is_saved_with_pubmeds_own_record() {
        let http = MockHttp::new();
        let save = |url: &str, enrich: bool| {
            extract_and_enrich_html(&http, PUBMED_PAGE, url, None, &NetOptions::default(), enrich)
                .unwrap()
                .item
        };
        let item = save("https://pubmed.ncbi.nlm.nih.gov/31452104/?term=growth", true);
        assert_eq!(item["creators"][0]["lastName"], "Doe");
        assert_eq!(item["creators"][0]["firstName"], "John");
        assert_eq!(item["abstractNote"], "OBJECTIVE: To build a chart.\n\nMETHODS: We measured.");
        assert_eq!(item["pages"], "150-160");
        assert_eq!(item["libraryCatalog"], "PubMed");
        assert!(!item.contains_key("publisher"));
        assert_eq!(http.calls.borrow().len(), 1);

        // Without an answer, the page's own details, with the authors the right way round.
        for (url, enrich) in [
            ("https://pubmed.ncbi.nlm.nih.gov/31452104/", false),
            ("https://pubmed.ncbi.nlm.nih.gov/99999999/", true),
        ] {
            let item = save(url, enrich);
            assert_eq!(item["title"], "Fetal growth: a new chart");
            assert_eq!(item["creators"][0]["lastName"], "Doe", "{url}");
            assert_eq!(item["creators"][0]["firstName"], "J");
            assert_eq!(item["creators"][1]["name"], "The Fetal Group");
        }
    }

    #[test]
    fn a_pubmed_record_takes_no_id_from_its_reference_list() {
        let refs = r#"<ReferenceList><Reference><ArticleIdList><ArticleId IdType="doi">10.1/other</ArticleId><ArticleId IdType="pmc">PMC1</ArticleId></ArticleIdList></Reference></ReferenceList></PubmedData>"#;
        let xml = PUBMED_XML
            .replace(r#"<ArticleId IdType="doi">10.1002/UOG.20123</ArticleId>"#, "")
            .replace(r#"<ArticleId IdType="pmc">PMC7000001</ArticleId>"#, "")
            .replace("</PubmedData>", refs);
        let item = pubmed_to_item(&xml);
        assert!(!item.contains_key("DOI"));
        assert_eq!(item["extra"], "PMID: 31452104");
    }

    const ARXIV_XML: &str = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><entry><id>http://arxiv.org/abs/1706.03762v7</id><published>2017-06-12T17:57:34Z</published>
<title>Attention Is
 All You Need</title><summary>The dominant sequence transduction models.</summary><author><name>Ashish Vaswani</name></author><author><name>Noam Shazeer</name></author>
<arxiv:primary_category xmlns:arxiv="http://arxiv.org/schemas/atom" term="cs.CL" scheme="x"/></entry></feed>"#;

    struct MemFs {
        files: RefCell<HashMap<String, Vec<u8>>>,
    }

    impl MemFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(HashMap::new()),
            }
        }
        fn norm(p: &str) -> String {
            p.replace('\\', "/")
        }
    }

    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.files
                .borrow()
                .get(&Self::norm(path))
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.files.borrow_mut().insert(Self::norm(path), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.files.borrow().contains_key(&Self::norm(path))
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.files.borrow_mut().remove(&Self::norm(path));
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.files
                .borrow()
                .get(&Self::norm(path))
                .map(|b| b.len() as u64)
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
    }

    struct MockHttp {
        calls: RefCell<Vec<String>>,
    }

    impl MockHttp {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl HttpBackend for MockHttp {
        fn send(&self, req: zn_base::traits::HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
            self.calls.borrow_mut().push(req.url.clone());
            let ok_json = |v: Value| {
                Ok(zn_base::traits::HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::to_vec(&v).unwrap(),
                })
            };
            let ok_xml = |s: &str| {
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: s.as_bytes().to_vec(),
                })
            };
            if req.url.contains("api.crossref.org/works/10.1136/bmj-2023-078378") {
                ok_json(json!({
                    "message": {
                        "type": "journal-article",
                        "title": ["Outcomes after liver transplantation"],
                        "author": [
                            { "given": "Jane", "family": "Smith" },
                            { "given": "Raj", "family": "Patel" }
                        ],
                        "container-title": ["BMJ"],
                        "issued": { "date-parts": [[2023, 11, 2]] },
                        "volume": "383",
                        "page": "e078378",
                        "URL": "https://doi.org/10.1136/bmj-2023-078378"
                    }
                }))
            } else if req.url.contains("api.crossref.org/works/10.1000/pmc.1") {
                ok_json(json!({ "message": { "type": "journal-article", "title": ["Wrong"] } }))
            } else if req.url.contains("eutils.ncbi.nlm.nih.gov") && req.url.contains("id=31452104") {
                ok_xml(PUBMED_XML)
            } else if req.url.contains("europepmc") && req.url.contains("PMCID%3APMC1234567") {
                ok_json(json!({
                    "resultList": {
                        "result": [{
                            "title": "A PMC paper.",
                            "pmid": "111",
                            "pmcid": "PMC1234567",
                            "doi": "10.1000/pmc.1",
                            "authorList": { "author": [{ "firstName": "Ann", "lastName": "Lee" }] },
                            "journalInfo": { "volume": "5", "issue": "1", "yearOfPublication": 2021, "journal": { "title": "Gut" } },
                            "abstractText": "Abstract here"
                        }]
                    }
                }))
            } else if req.url.contains("export.arxiv.org") && req.url.contains("id_list=1706.03762") {
                ok_xml(ARXIV_XML)
            } else if req.url.contains("openlibrary.org") && req.url.contains("9780134685991") {
                ok_json(json!({
                    "ISBN:9780134685991": {
                        "title": "Effective Java",
                        "authors": [{ "name": "Joshua Bloch" }],
                        "publishers": [{ "name": "Addison-Wesley" }],
                        "publish_date": "2018",
                        "number_of_pages": 412,
                        "publish_places": [{ "name": "Boston" }]
                    }
                }))
            } else if req.url.contains("googleapis.com") && req.url.contains("9780306406157") {
                ok_json(json!({
                    "items": [{
                        "volumeInfo": {
                            "title": "Gb Book",
                            "subtitle": "Sub",
                            "authors": ["Zed Quill"],
                            "publisher": "P",
                            "publishedDate": "1999-01-01"
                        }
                    }]
                }))
            } else if req.url.contains("query.bibliographic") && req.url.contains("Outcomes") {
                ok_json(json!({
                    "message": {
                        "items": [{
                            "DOI": "10.1136/bmj-2023-078378",
                            "title": ["Outcomes after liver transplantation"],
                            "issued": { "date-parts": [[2023]] }
                        }]
                    }
                }))
            } else if req.url == "https://bmj.example/content/383/bmj-2023-078378" {
                ok_xml(concat!(
                    "<!doctype html><html><head>",
                    "<meta name=\"citation_title\" content=\"Sparse BMJ Landing\">",
                    "<meta name=\"citation_doi\" content=\"10.1136/bmj-2023-078378\">",
                    "<meta name=\"citation_abstract\" content=\"HTML abstract preserved across Crossref enrichment.\">",
                    "<meta name=\"citation_pdf_url\" content=\"/content/383/bmj-2023-078378.full.pdf\">",
                    "<link rel=\"alternate\" type=\"application/x-bibtex\" href=\"/cite/bmj.bib\">",
                    "</head></html>"
                ))
            } else if req.url == "https://blog.example/posts/rust-metadata" {
                ok_xml(concat!(
                    "<!doctype html><html lang=\"en\"><head>",
                    "<meta property=\"og:type\" content=\"article\">",
                    "<meta property=\"og:title\" content=\"Native Rust HTML Metadata\">",
                    "<meta property=\"og:site_name\" content=\"Zinc Engineering\">",
                    "<meta property=\"article:published_time\" content=\"2026-12-08T00:00:00Z\">",
                    "<meta property=\"article:author\" content=\"Grace Hopper\">",
                    "</head></html>"
                ))
            } else {
                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: b"not found".to_vec(),
                })
            }
        }
    }

    fn setup() -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_collection(
            &db,
            "Coll",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        db
    }

    #[test]
    fn add_by_identifier_all_sources_and_dedup() {
        let db = setup();
        let http = MockHttp::new();
        let opts = NetOptions {
            backoff_ms: 0,
            retries: 0,
            ..Default::default()
        };
        let r = add_by_identifier(
            &db,
            &http,
            "10.1136/bmj-2023-078378\n31452104\nPMC1234567\narXiv:1706.03762\n9780134685991\n0306406152",
            Some("COLLAAA1"),
            true,
            None,
            None,
            &opts,
        )
        .unwrap();
        assert!(r.failed.is_empty());
        assert_eq!(r.added.len(), 6);
        assert_eq!(r.added[0].data["title"], "Outcomes after liver transplantation");
        assert_eq!(r.added[0].collections, vec!["COLLAAA1"]);
        assert_eq!(r.added[1].data["title"], "Fetal growth: a new chart");
        assert_eq!(r.added[1].data["DOI"], "10.1002/uog.20123");
        assert_eq!(r.added[1].data["date"], "2020-02");
        assert_eq!(
            r.added[1].data["abstractNote"],
            "OBJECTIVE: To build a chart.\n\nMETHODS: We measured."
        );
        assert_eq!(r.added[2].data["title"], "A PMC paper");
        assert_eq!(r.added[3].data["itemType"], "preprint");
        assert_eq!(r.added[3].data["title"], "Attention Is All You Need");
        assert_eq!(r.added[4].data["itemType"], "book");
        assert_eq!(r.added[4].data["ISBN"], "9780134685991");
        assert_eq!(r.added[5].data["title"], "Gb Book: Sub");

        // Second call hits known cache without touching HTTP
        let before = http.calls.borrow().len();
        let r2 = add_by_identifier(
            &db,
            &http,
            "10.1136/bmj-2023-078378 31452104 9780134685991",
            None,
            true,
            None,
            None,
            &opts,
        )
        .unwrap();
        assert!(r2.added.is_empty());
        assert_eq!(r2.existing.len(), 3);
        assert_eq!(http.calls.borrow().len(), before);
    }

    #[test]
    fn create_parent_by_id_and_manual() {
        let db = setup();
        let http = MockHttp::new();
        let fs = MemFs::new();
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };
        let pdf = add_file_with(
            &db,
            &fs,
            &AddFileRequest {
                name: Some("scan.pdf".into()),
                content_type: Some("application/pdf".into()),
                data_base64: Some("JVBERi0xLjQK".into()),
                collection_key: Some("COLLAAA1".into()),
                ..Default::default()
            },
            None,
            &env,
        )
        .unwrap();
        let pk = pdf.data["key"].as_str().unwrap().to_owned();

        let res = create_parent(
            &db,
            &http,
            &CreateParentRequest {
                item_key: pk.clone(),
                text: Some("10.1136/bmj-2023-078378".into()),
                ..Default::default()
            },
            None,
            &NetOptions::default(),
            &env,
        )
        .unwrap();
        assert_eq!(res.parent.collections, vec!["COLLAAA1"]);
        assert!(res.item.collections.is_empty());
        assert_eq!(
            res.item.data["parentItem"].as_str(),
            res.parent.data["key"].as_str()
        );
        assert_eq!(res.parent.children.len(), 1);
    }

    #[test]
    fn retrieve_metadata_doi_arxiv_title_and_rename() {
        let db = setup();
        let http = MockHttp::new();
        let fs = MemFs::new();
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };
        let import_pdf = |name: &str| {
            add_file_with(
                &db,
                &fs,
                &AddFileRequest {
                    name: Some(name.into()),
                    content_type: Some("application/pdf".into()),
                    data_base64: Some("JVBERi0xLjQK".into()),
                    collection_key: Some("COLLAAA1".into()),
                    ..Default::default()
                },
                None,
                &env,
            )
            .unwrap()
            .data["key"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let a = import_pdf("scan1.pdf");
        let b = import_pdf("scan2.pdf");
        let c = import_pdf("scan3.pdf");

        let mut hook = |d: &dyn SqlBackend, k: &str| -> CoreResult<()> {
            let txt = if k == a {
                "Outcomes after liver transplantation\ndoi: 10.1136/bmj-2023-078378"
            } else if k == b {
                "Attention Is All You Need\narXiv:1706.03762v7 [cs.CL] 12 Jun 2017"
            } else {
                "Outcomes after liver transplantation\nJane Smith and Raj Patel\nDepartment of Surgery"
            };
            d.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'test', '2024')",
                &[SqlValue::Text(k.to_owned()), SqlValue::Text(txt.to_owned())],
            )?;
            Ok(())
        };

        let r1 = retrieve_metadata(
            &db,
            &http,
            Some(&fs),
            &[a.clone()],
            &RetrieveOptions::default(),
            &env,
            Some(&mut hook),
        )
        .unwrap();
        assert_eq!(r1.results[0].status, RetrieveStatus::Retrieved);
        assert_eq!(r1.results[0].via, Some(RetrieveVia::Doi));
        assert_eq!(r1.results[0].renamed, Some(true));
        let new_path = db
            .query_rows(
                "SELECT path FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(a.clone())],
            )
            .unwrap()[0]
            .get_str("path")
            .unwrap()
            .to_owned();
        assert!(new_path.ends_with("Smith and Patel - 2023 - Outcomes after liver transplantation.pdf"));
        assert!(fs.exists(&new_path));

        let r2 = retrieve_metadata(
            &db,
            &http,
            Some(&fs),
            &[b.clone()],
            &RetrieveOptions::default(),
            &env,
            Some(&mut hook),
        )
        .unwrap();
        assert_eq!(r2.results[0].status, RetrieveStatus::Retrieved);
        assert_eq!(r2.results[0].via, Some(RetrieveVia::Arxiv));

        let r3 = retrieve_metadata(
            &db,
            &http,
            Some(&fs),
            &[c.clone()],
            &RetrieveOptions::default(),
            &env,
            Some(&mut hook),
        )
        .unwrap();
        assert_eq!(r3.results[0].status, RetrieveStatus::Existing);
        assert_eq!(r3.results[0].via, Some(RetrieveVia::Title));
    }

    #[test]
    fn xml_and_utf8_safety() {
        for s in ["", "\0", "🦀 café 日本語", "<Author><LastName>Müller</LastName></Author>"] {
            let _ = decode_entities(s);
            let _ = xml_all(s, "Author");
            let _ = doi_candidates(s);
            let _ = isbn_candidates(s);
            let _ = extract_pdf_identifiers(s);
            let _ = title_guess(s);
        }
    }

    #[test]
    fn extract_pdf_identifiers_doi_trailing_punctuation_and_line_breaks() {
        // Trailing period, comma, semicolon, unbalanced brackets, and balanced parens preserved.
        assert_eq!(
            doi_candidates("Published at https://doi.org/10.1038/s41586-021-03819-2."),
            vec!["10.1038/s41586-021-03819-2"]
        );
        assert_eq!(
            doi_candidates("See (doi: 10.1038/s41586-021-03819-2), and [10.1016/S0140-6736(21)00001-X];"),
            vec![
                "10.1038/s41586-021-03819-2",
                "10.1016/s0140-6736(21)00001-x",
            ]
        );
        assert_eq!(
            doi_candidates("DOI: 10.1000/xyz123?!"),
            vec!["10.1000/xyz123"]
        );

        // DOI split over a line break after slash, hyphen, or dot + digit.
        assert_eq!(
            doi_candidates("doi: 10.1038/\ns41586-021-03819-2."),
            vec!["10.1038/s41586-021-03819-2"]
        );
        assert_eq!(
            doi_candidates("https://doi.org/10.1038/s41586-\n021-03819-2"),
            vec!["10.1038/s41586-021-03819-2"]
        );
        assert_eq!(
            doi_candidates("DOI 10.1038/s41586-\r\n  021-03819-2,"),
            vec!["10.1038/s41586-021-03819-2"]
        );
        assert_eq!(
            doi_candidates("10.1002/uog.\n20123"),
            vec!["10.1002/uog.20123"]
        );

        // A sentence-ending period before the next heading line must NOT be joined.
        assert_eq!(
            doi_candidates("Published as 10.1136/bmj-2023-078378.\nIntroduction"),
            vec!["10.1136/bmj-2023-078378"]
        );
    }

    #[test]
    fn extract_pdf_identifiers_isbn10_and_isbn13_with_hyphens() {
        assert_eq!(
            isbn_candidates("Copyright 2018. ISBN-13: 978-0-13-468599-1 (paperback)"),
            vec!["9780134685991"]
        );
        assert_eq!(
            isbn_candidates("Library of Congress. ISBN-10: 0-306-40615-2, 2005."),
            vec!["9780306406157"]
        );
        assert_eq!(
            isbn_candidates("ISBN 1-234-56789-X"),
            vec!["9781234567897"]
        );
        // Unicode en-dash hyphens and unlabelled hyphenated ISBNs.
        assert_eq!(
            isbn_candidates("978\u{2013}0\u{2013}13\u{2013}468599\u{2013}1"),
            vec!["9780134685991"]
        );
        assert_eq!(
            isbn_candidates("First edition 0-306-40615-2 printed in USA."),
            vec!["9780306406157"]
        );
        // Invalid checksum or over-long digit run rejected.
        assert!(isbn_candidates("ISBN 978-0-13-468599-9 and 97801346859914").is_empty());
    }

    #[test]
    fn extract_pdf_identifiers_arxiv_old_and_new() {
        let new_id = extract_pdf_identifiers("Preprint arXiv:2301.12345v2 [cs.LG] 15 Jan 2023");
        assert_eq!(new_id.len(), 1);
        assert_eq!(new_id[0].kind, IdKind::Arxiv);
        assert_eq!(new_id[0].id, "2301.12345");

        let space_new = extract_pdf_identifiers("arXiv 1706.03762 [cs.CL]");
        assert_eq!(space_new.len(), 1);
        assert_eq!(space_new[0].kind, IdKind::Arxiv);
        assert_eq!(space_new[0].id, "1706.03762");

        let old_labelled = extract_pdf_identifiers("arXiv:hep-th/9901001v1 4 Jan 1999");
        assert_eq!(old_labelled.len(), 1);
        assert_eq!(old_labelled[0].kind, IdKind::Arxiv);
        assert_eq!(old_labelled[0].id, "hep-th/9901001");

        let old_sub = extract_pdf_identifiers("See https://arxiv.org/abs/math.GT/0309135");
        assert_eq!(old_sub.len(), 1);
        assert_eq!(old_sub[0].kind, IdKind::Arxiv);
        assert_eq!(old_sub[0].id, "math.GT/0309135");

        let old_bare = extract_pdf_identifiers("Preprint hep-ex/9809001, September 1998.");
        assert_eq!(old_bare.len(), 1);
        assert_eq!(old_bare[0].kind, IdKind::Arxiv);
        assert_eq!(old_bare[0].id, "hep-ex/9809001");
    }

    #[test]
    fn extract_pdf_identifiers_priority_and_none() {
        // Priority: DOI first, then ISBN, then arXiv ID.
        let mixed = extract_pdf_identifiers(
            "arXiv:1706.03762v7\nISBN 978-0-13-468599-1\nDOI: 10.1136/bmj-2023-078378.",
        );
        let pairs: Vec<(IdKind, &str)> = mixed.iter().map(|p| (p.kind, p.id.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                (IdKind::Doi, "10.1136/bmj-2023-078378"),
                (IdKind::Isbn, "9780134685991"),
                (IdKind::Arxiv, "1706.03762"),
            ]
        );

        // PDF text with no identifiers returns empty.
        assert!(
            extract_pdf_identifiers(
                "Annual Report 2025\nDepartment of Surgery\nPage 1 of 12\nPhone: 555-019-2834"
            )
            .is_empty()
        );
    }

    #[test]
    fn retrieve_metadata_isbn_creates_book_parent() {
        let db = setup();
        let http = MockHttp::new();
        let fs = MemFs::new();
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };
        let key = add_file_with(
            &db,
            &fs,
            &AddFileRequest {
                name: Some("effective-java.pdf".into()),
                content_type: Some("application/pdf".into()),
                data_base64: Some("JVBERi0xLjQK".into()),
                collection_key: Some("COLLAAA1".into()),
                ..Default::default()
            },
            None,
            &env,
        )
        .unwrap()
        .data["key"]
            .as_str()
            .unwrap()
            .to_owned();

        let mut hook = |d: &dyn SqlBackend, k: &str| -> CoreResult<()> {
            d.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'test', '2024')",
                &[
                    SqlValue::Text(k.to_owned()),
                    SqlValue::Text("Effective Java\nISBN-13: 978-0-13-468599-1".to_owned()),
                ],
            )?;
            Ok(())
        };

        let r = retrieve_metadata(
            &db,
            &http,
            Some(&fs),
            &[key],
            &RetrieveOptions {
                rename: false,
                ..Default::default()
            },
            &env,
            Some(&mut hook),
        )
        .unwrap();
        assert_eq!(r.results[0].status, RetrieveStatus::Retrieved);
        assert_eq!(r.results[0].via, Some(RetrieveVia::Isbn));
        assert_eq!(r.items[0].data["itemType"], "book");
        assert_eq!(r.items[0].data["title"], "Effective Java");
        assert_eq!(r.items[0].collections, vec!["COLLAAA1"]);
    }

    #[test]
    fn add_by_url_fetches_enriches_preserves_pdf_and_deduplicates() {
        let db = setup();
        let http = MockHttp::new();
        let opts = NetOptions {
            backoff_ms: 0,
            retries: 0,
            ..Default::default()
        };

        // 1. Academic page with DOI -> enriched by Crossref while preserving HTML abstract, pdf_url & BibTeX link
        let r1 = add_by_url(
            &db,
            &http,
            &AddByUrlRequest {
                url: Some("https://bmj.example/content/383/bmj-2023-078378".into()),
                collection_key: Some("COLLAAA1".into()),
                ..Default::default()
            },
            None,
            &opts,
        )
        .unwrap();
        assert_eq!(r1.enriched_via, Some(IdKind::Doi));
        assert_eq!(
            r1.pdf_url.as_deref(),
            Some("https://bmj.example/content/383/bmj-2023-078378.full.pdf")
        );
        assert_eq!(r1.alternate_links.len(), 1);
        assert_eq!(r1.alternate_links[0].format, "bibtex");
        let created = r1.item.expect("item created");
        assert_eq!(created.data["title"], "Outcomes after liver transplantation");
        assert_eq!(created.data["publicationTitle"], "BMJ");
        assert_eq!(
            created.data["abstractNote"],
            "HTML abstract preserved across Crossref enrichment."
        );
        assert_eq!(created.collections, vec!["COLLAAA1"]);
        let created_key = created.data["key"].as_str().unwrap().to_owned();

        // 2. Second capture of the same DOI deduplicates cleanly
        let r2 = add_by_url(
            &db,
            &http,
            &AddByUrlRequest {
                url: Some("https://bmj.example/content/383/bmj-2023-078378".into()),
                ..Default::default()
            },
            None,
            &opts,
        )
        .unwrap();
        assert!(r2.item.is_none());
        assert_eq!(r2.existing_key.as_deref(), Some(created_key.as_str()));

        // 3. Non-scholarly blog page without DOI/ISBN still captures cleanly via OpenGraph
        let r3 = add_by_url(
            &db,
            &http,
            &AddByUrlRequest {
                url: Some("https://blog.example/posts/rust-metadata".into()),
                ..Default::default()
            },
            None,
            &opts,
        )
        .unwrap();
        assert_eq!(r3.enriched_via, None);
        let blog = r3.item.expect("blog item created");
        assert_eq!(blog.data["itemType"], "blogPost");
        assert_eq!(blog.data["title"], "Native Rust HTML Metadata");
        assert_eq!(blog.data["date"], "2026-12-08");
        assert_eq!(blog.data["creators"][0]["lastName"], "Hopper");
    }

    fn data_map(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn add_fixture(db: &dyn SqlBackend, key: &str, v: Value) {
        create_item(
            db,
            &data_map(v),
            None,
            CreateItemOptions {
                key: Some(key.to_owned()),
                now_iso: None,
            },
        )
        .unwrap();
    }

    fn existing(db: &dyn SqlBackend, library_id: i64, v: Value) -> Option<String> {
        find_existing_in_db(db, library_id, &data_map(v)).unwrap()
    }

    #[test]
    fn find_existing_in_db_uses_the_ident_index_with_connector_identifier_rules() {
        let db = setup();
        add_fixture(
            &db,
            "DOIITEM1",
            json!({ "itemType": "journalArticle", "title": "By doi", "DOI": "10.1000/Match.Doi" }),
        );
        add_fixture(
            &db,
            "PMIDITEM",
            json!({ "itemType": "journalArticle", "title": "By pmid", "extra": "PMID: 00123\nPMCID: PMC456" }),
        );
        add_fixture(
            &db,
            "ISBNITEM",
            json!({ "itemType": "book", "title": "By isbn", "ISBN": "0-306-40615-2" }),
        );
        add_fixture(
            &db,
            "ARXIVITM",
            json!({ "itemType": "webpage", "title": "By arxiv", "url": "https://arxiv.org/abs/2101.00001v3" }),
        );
        add_fixture(
            &db,
            "TRASHED1",
            json!({ "itemType": "journalArticle", "title": "Gone", "DOI": "10.1000/gone.1" }),
        );
        zn_db::db::items::patch_item(&db, "TRASHED1", &data_map(json!({ "deleted": 1 }))).unwrap();

        let hit = |v: Value| existing(&db, USER_LIBRARY, v);
        // Every identifier kind, in any spelling the connector normalizes.
        assert_eq!(hit(json!({ "DOI": "https://doi.org/10.1000/MATCH.DOI" })).as_deref(), Some("DOIITEM1"));
        assert_eq!(hit(json!({ "extra": "PMID: 00123" })).as_deref(), Some("PMIDITEM"));
        assert_eq!(hit(json!({ "url": "https://pubmed.ncbi.nlm.nih.gov/00123/" })).as_deref(), Some("PMIDITEM"));
        assert_eq!(hit(json!({ "extra": "PMCID: pmc456" })).as_deref(), Some("PMIDITEM"));
        assert_eq!(hit(json!({ "ISBN": "9780306406157" })).as_deref(), Some("ISBNITEM"));
        assert_eq!(hit(json!({ "ISBN": "0306406152" })).as_deref(), Some("ISBNITEM"));
        assert_eq!(hit(json!({ "url": "https://arxiv.org/abs/2101.00001" })).as_deref(), Some("ARXIVITM"));
        assert_eq!(hit(json!({ "archiveID": "arXiv:2101.00001v1" })).as_deref(), Some("ARXIVITM"));
        // DOI outranks PMID like the batch importer.
        assert_eq!(
            hit(json!({ "DOI": "10.1000/match.doi", "extra": "PMID: 00123" })).as_deref(),
            Some("DOIITEM1")
        );

        // Connector rules, not the lookup endpoint's: PMIDs compare as typed (no zero stripping).
        assert_eq!(hit(json!({ "extra": "PMID: 123" })), None);
        // Trashed items, unknown identifiers, and items without identifiers never match.
        assert_eq!(hit(json!({ "DOI": "10.1000/gone.1" })), None);
        assert_eq!(hit(json!({ "DOI": "10.1000/unknown" })), None);
        assert_eq!(hit(json!({ "title": "No identifiers" })), None);
        // Other libraries are separate namespaces.
        assert_eq!(existing(&db, 99, json!({ "DOI": "10.1000/match.doi" })), None);
    }

    #[test]
    fn find_existing_in_db_sees_edits_and_deletions_made_after_indexing() {
        let db = setup();
        add_fixture(
            &db,
            "EDITME01",
            json!({ "itemType": "journalArticle", "title": "Editable", "DOI": "10.1000/before.1" }),
        );
        let doi = |d: &str| existing(&db, USER_LIBRARY, json!({ "DOI": d }));
        assert_eq!(doi("10.1000/before.1").as_deref(), Some("EDITME01"));

        zn_db::db::items::patch_item(&db, "EDITME01", &data_map(json!({ "DOI": "10.1000/after.2" }))).unwrap();
        assert_eq!(doi("10.1000/before.1"), None);
        assert_eq!(doi("10.1000/after.2").as_deref(), Some("EDITME01"));

        db.execute("DELETE FROM items WHERE key = 'EDITME01'", &[]).unwrap();
        assert_eq!(doi("10.1000/after.2"), None);
    }

    #[test]
    fn zn_db_identifier_extractor_matches_identifiers_of() {
        let corpus = [
            json!({ "DOI": "https://doi.org/10.1000/ABC.Def)." }),
            json!({ "DOI": "doi:10.1234/Mixed%2FCase", "extra": "PMID: 042" }),
            json!({ "extra": "Citation Key: x\nDOI: 10.5555/Quartz-Loom,\nPMCID: PMC84271903" }),
            json!({ "url": "https://doi.org/10.1038/s41586-020-2649-2" }),
            json!({ "url": "https://pubmed.ncbi.nlm.nih.gov/814206731/?view=abstract" }),
            json!({ "url": "https://www.ncbi.nlm.nih.gov/pmc/articles/PMC7000001/" }),
            json!({ "ISBN": "0-306-40615-2; 978-1-976-40326-2, 9780134685991 not-an-isbn" }),
            json!({ "archiveID": "arXiv:2101.01234v2" }),
            json!({ "extra": "arXiv: hep-th/9901001v2" }),
            json!({ "url": "https://arxiv.org/pdf/1706.03762" }),
            json!({ "DOI": "10.48550/arXiv.2312.00001" }),
            json!({ "title": "Café résumé", "extra": "ünï DOI: 10.1000/ünï" }),
            json!({}),
        ];
        for v in corpus {
            let data = data_map(v);
            let mine = identifiers_of(&data);
            let theirs = zn_db::db::ident_extract::connector_identifiers(&data);
            assert_eq!(
                (mine.doi, mine.pmid, mine.pmcid, mine.isbns, mine.arxiv),
                (theirs.doi, theirs.pmid, theirs.pmcid, theirs.isbns, theirs.arxiv),
                "{data:?}"
            );
        }
    }

    #[test]
    fn fetch_url_metadata_treats_direct_pdf_bytes_as_document_never_webpage() {
        struct StaticPdfHttp;
        impl HttpBackend for StaticPdfHttp {
            fn send(
                &self,
                req: zn_base::traits::HttpRequest,
            ) -> CoreResult<zn_base::traits::HttpResponse> {
                if req.url == "https://example.org/files/Clinical_Protocol_2026.pdf" {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".to_owned(), "application/pdf".to_owned());
                    return Ok(zn_base::traits::HttpResponse {
                        status: 200,
                        headers,
                        body: b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF".to_vec(),
                    });
                }
                Ok(zn_base::traits::HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                })
            }
        }
        let http = StaticPdfHttp;
        let res = fetch_url_metadata(
            &http,
            "https://example.org/files/Clinical_Protocol_2026.pdf",
            None,
            &NetOptions::default(),
            false,
        )
        .expect("direct PDF fetch succeeds");
        assert_eq!(
            res.item.get("itemType").and_then(Value::as_str),
            Some("document"),
            "direct PDF must never be saved as a bare webpage"
        );
        assert_eq!(
            res.item.get("title").and_then(Value::as_str),
            Some("Clinical Protocol 2026")
        );
        assert_eq!(
            res.extracted.pdf_url.as_deref(),
            Some("https://example.org/files/Clinical_Protocol_2026.pdf")
        );
    }

    #[test]
    fn fetch_url_metadata_reads_the_charset_the_page_is_served_with() {
        struct Latin1Page;
        impl HttpBackend for Latin1Page {
            fn send(
                &self,
                _req: zn_base::traits::HttpRequest,
            ) -> CoreResult<zn_base::traits::HttpResponse> {
                let mut headers = BTreeMap::new();
                headers.insert("Content-Type".to_owned(), "text/html; charset=ISO-8859-1".to_owned());
                Ok(zn_base::traits::HttpResponse {
                    status: 200,
                    headers,
                    body: b"<html><head><title>\xc9tude des d\xe9cisions</title></head></html>".to_vec(),
                })
            }
        }
        let res = fetch_url_metadata(
            &Latin1Page,
            "https://example.org/etude",
            None,
            &NetOptions::default(),
            false,
        )
        .expect("page fetch succeeds");
        assert_eq!(
            res.item.get("title").and_then(Value::as_str),
            Some("Étude des décisions")
        );
    }

    #[test]
    fn pdf_viewer_stub_html_is_distinguished_from_real_scholarly_pages() {
        assert!(is_pdf_viewer_stub_html(
            "<html><body><embed type=\"application/pdf\" src=\"about:blank\"></body></html>"
        ));
        assert!(!is_pdf_viewer_stub_html(
            "<html><head><meta name=\"citation_title\" content=\"Real Paper\"></head><body><embed type=\"application/pdf\"></body></html>"
        ));
    }
}
