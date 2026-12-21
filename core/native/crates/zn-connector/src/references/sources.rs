//! References data sources, HTTP helpers, bibliography resolution cache, and hover-card / add-reference logic.
//!
//! Mirrors `core/src/references/{net,sources,resolve,add}.ts` over `SqlBackend`, `HttpBackend`, and `FsBackend`.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::items::{create_item, get_item_detail, CreateItemOptions, ItemDetail};
use zn_db::db::keys::resolve_now_iso;
use zn_base::error::{CoreError, CoreResult};
use zn_search::extract::pdf_hayro::extract_pdf_text;
use zn_db::files::storage::resolve_stored_path_with_base;
use crate::references::ids::{
    build_library_index, item_doi, normalize_doi, normalize_title, word_overlap, LibraryIndex,
};
use crate::references::parse::parse_bibliography;
use zn_search::search::fts::index_item;
use zn_base::traits::{FsBackend, HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};

pub const USER_AGENT: &str = "zinc/0.1 (local reference manager)";
pub const CACHE_MAX_AGE_MS: i64 = 30 * 24 * 3600 * 1000;
pub const DETAIL_TTL_MS: i64 = 30 * 86_400_000;
pub const MISS_TTL_MS: i64 = 86_400_000;
const MAX_PDF_REFS: usize = 150;

const OA: &str = "https://api.openalex.org";
const CR: &str = "https://api.crossref.org";
pub const OA_SELECT: &str =
    "id,doi,title,authorships,publication_year,primary_location,open_access,cited_by_count";
pub const OA_DETAIL_SELECT: &str =
    "id,doi,title,authorships,publication_year,primary_location,open_access,cited_by_count,referenced_works_count,abstract_inverted_index,type";

// -----------------------------------------------------------------------------
// API & internal types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefCore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_access_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cited_by_count: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_access_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cited_by_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_library_key: Option<String>,
}

impl Reference {
    pub fn from_core(core: RefCore, index: usize, in_library_key: Option<String>) -> Self {
        Self {
            index,
            raw: core.raw,
            doi: core.doi,
            title: core.title,
            authors: core.authors,
            year: core.year,
            venue: core.venue,
            url: core.url,
            open_access_url: core.open_access_url,
            cited_by_count: core.cited_by_count,
            in_library_key,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceList {
    pub item_key: String,
    pub source: String,
    pub fetched_at: String,
    pub references: Vec<Reference>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceDetail {
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_access_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cited_by_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_library_key: Option<String>,
    #[serde(rename = "abstract", default, skip_serializing_if = "Option::is_none")]
    pub r#abstract: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_count: Option<i64>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddReferenceRequest {
    #[serde(default)]
    pub doi: Option<String>,
    #[serde(default)]
    pub reference: Option<Reference>,
    #[serde(default)]
    pub collection_key: Option<String>,
    #[serde(default)]
    pub find_full_text: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct NetOptions {
    pub timeout_ms: u64,
    pub retries: usize,
    pub backoff_ms: u64,
}

impl Default for NetOptions {
    fn default() -> Self {
        Self {
            timeout_ms: 15_000,
            retries: 3,
            backoff_ms: 600,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    pub refresh: bool,
    pub mailto: Option<String>,
    pub now_ms: Option<i64>,
    pub base_dir: Option<String>,
    pub net: NetOptions,
}

// -----------------------------------------------------------------------------
// Portable HTTP, URL encoding, mailto, and time helpers
// -----------------------------------------------------------------------------

pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper((b >> 4) & 0x0f));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

pub fn encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'\''
                    | b'('
                    | b')'
                    | b';'
                    | b','
                    | b'/'
                    | b'?'
                    | b':'
                    | b'@'
                    | b'&'
                    | b'='
                    | b'+'
                    | b'$'
                    | b'#'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper((b >> 4) & 0x0f));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

#[inline]
fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'A' + (n - 10)) as char,
    }
}

pub fn doi_in_path(doi: &str) -> String {
    let enc = encode_uri(doi);
    let mut out = String::with_capacity(enc.len());
    for c in enc.chars() {
        match c {
            '?' => out.push_str("%3F"),
            '#' => out.push_str("%23"),
            _ => out.push(c),
        }
    }
    out
}

pub fn doi_in_query(doi: &str) -> String {
    let enc = encode_uri(doi);
    let mut out = String::with_capacity(enc.len());
    for c in enc.chars() {
        match c {
            '?' => out.push_str("%3F"),
            '#' => out.push_str("%23"),
            '&' => out.push_str("%26"),
            '+' => out.push_str("%2B"),
            ';' => out.push_str("%3B"),
            _ => out.push(c),
        }
    }
    out
}

pub fn with_mailto(url: &str, mailto: Option<&str>) -> String {
    let Some(m) = mailto.filter(|s| !s.is_empty()) else {
        return url.to_owned();
    };
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}mailto={}", encode_uri_component(m))
}

/// Extract `unpaywallEmail` from `<db_dir>/fulltext-settings.json` when available.
pub fn mailto_for(db_file: Option<&str>, fs: Option<&dyn FsBackend>) -> Option<String> {
    let file = db_file.filter(|f| !f.is_empty() && *f != ":memory:")?;
    let fs = fs?;
    let dir = match file.rfind(['/', '\\']) {
        Some(idx) => &file[..idx],
        None => ".",
    };
    let sep = if file.contains('\\') && !file.contains('/') {
        '\\'
    } else {
        '/'
    };
    let path = format!("{dir}{sep}fulltext-settings.json");
    let raw = fs.read_to_string(&path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let email = val.get("unpaywallEmail")?.as_str()?;
    email.contains('@').then(|| email.to_owned())
}

fn url_host(url: &str) -> &str {
    let rest = url
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    let after_at = auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth);
    if after_at.starts_with('[') {
        after_at
            .find(']')
            .map(|i| &after_at[..=i])
            .unwrap_or(after_at)
    } else {
        after_at.split(':').next().unwrap_or(after_at)
    }
}

fn header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn sleep_ms(ms: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ms;
    }
}

/// Text of a fetched web page, read with the charset the server or the page declares.
pub(crate) fn decode_page(res: &HttpResponse) -> zn_epub::DecodedSnapshot {
    zn_epub::decode_snapshot_bytes(&res.body, header_ci(&res.headers, "content-type"))
}

/// GET a URL with retries on 429/5xx/transport errors. Returns `Ok(None)` on 404.
pub fn http_get_bytes(
    http: &dyn HttpBackend,
    url: &str,
    accept: &str,
    opts: &NetOptions,
) -> CoreResult<Option<Vec<u8>>> {
    Ok(http_get(http, url, accept, opts)?.map(|res| res.body))
}

/// [`http_get_bytes`] with the response headers.
pub(crate) fn http_get(
    http: &dyn HttpBackend,
    url: &str,
    accept: &str,
    opts: &NetOptions,
) -> CoreResult<Option<HttpResponse>> {
    let mut last_err: Option<CoreError> = None;
    let host = url_host(url).to_owned();
    for attempt in 0..=opts.retries {
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_owned(), USER_AGENT.to_owned());
        headers.insert("Accept".to_owned(), accept.to_owned());
        let req = HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers,
            body: None,
            timeout_ms: Some(opts.timeout_ms),
        };
        match http.send(req) {
            Ok(res) => {
                if res.status == 404 {
                    return Ok(None);
                }
                if res.status == 429 || res.status >= 500 {
                    let ra = header_ci(&res.headers, "retry-after")
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .map(|v| (v * 1000.0).min(10_000.0) as u64);
                    let wait = ra.unwrap_or_else(|| {
                        opts.backoff_ms
                            .saturating_mul(1u64.checked_shl(attempt as u32).unwrap_or(u64::MAX))
                    });
                    last_err = Some(CoreError::http(
                        res.status,
                        format!("{} from {host}", res.status),
                    ));
                    if attempt < opts.retries {
                        sleep_ms(wait);
                    }
                    continue;
                }
                if !(200..300).contains(&res.status) {
                    return Err(CoreError::http(
                        res.status,
                        format!("{} from {host}", res.status),
                    ));
                }
                return Ok(Some(res));
            }
            Err(e) => {
                if matches!(e, CoreError::Unsupported(_)) {
                    return Err(e);
                }
                if let CoreError::Http { status, .. } = &e
                    && *status < 500
                    && *status != 429
                {
                    return Err(e);
                }
                last_err = Some(e);
                if attempt < opts.retries {
                    let wait = opts
                        .backoff_ms
                        .saturating_mul(1u64.checked_shl(attempt as u32).unwrap_or(u64::MAX));
                    sleep_ms(wait);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| CoreError::Io("HTTP request failed".to_owned())))
}

/// GET JSON and parse it, retrying transient parse/network failures like `net.ts`. Returns `Ok(None)` on 404.
pub fn get_json(http: &dyn HttpBackend, url: &str, opts: &NetOptions) -> CoreResult<Option<Value>> {
    let mut last_err: Option<CoreError> = None;
    let host = url_host(url).to_owned();
    for attempt in 0..=opts.retries {
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_owned(), USER_AGENT.to_owned());
        headers.insert("Accept".to_owned(), "application/json".to_owned());
        let req = HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers,
            body: None,
            timeout_ms: Some(opts.timeout_ms),
        };
        match http.send(req) {
            Ok(res) => {
                if res.status == 404 {
                    return Ok(None);
                }
                if res.status == 429 || res.status >= 500 {
                    let ra = header_ci(&res.headers, "retry-after")
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .map(|v| (v * 1000.0).min(10_000.0) as u64);
                    let wait = ra.unwrap_or_else(|| {
                        opts.backoff_ms
                            .saturating_mul(1u64.checked_shl(attempt as u32).unwrap_or(u64::MAX))
                    });
                    last_err = Some(CoreError::http(
                        res.status,
                        format!("{} from {host}", res.status),
                    ));
                    if attempt < opts.retries {
                        sleep_ms(wait);
                    }
                    continue;
                }
                if !(200..300).contains(&res.status) {
                    return Err(CoreError::http(
                        res.status,
                        format!("{} from {host}", res.status),
                    ));
                }
                match serde_json::from_slice::<Value>(&res.body) {
                    Ok(v) => return Ok(Some(v)),
                    Err(e) => {
                        last_err = Some(CoreError::Json(e.to_string()));
                        if attempt < opts.retries {
                            let wait = opts
                                .backoff_ms
                                .saturating_mul(1u64.checked_shl(attempt as u32).unwrap_or(u64::MAX));
                            sleep_ms(wait);
                        }
                    }
                }
            }
            Err(e) => {
                if matches!(e, CoreError::Unsupported(_)) {
                    return Err(e);
                }
                if let CoreError::Http { status, .. } = &e
                    && *status < 500
                    && *status != 429
                {
                    return Err(e);
                }
                last_err = Some(e);
                if attempt < opts.retries {
                    let wait = opts
                        .backoff_ms
                        .saturating_mul(1u64.checked_shl(attempt as u32).unwrap_or(u64::MAX));
                    sleep_ms(wait);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| CoreError::Io("HTTP request failed".to_owned())))
}

/// Howard Hinnant's `days_from_civil` for UTC ISO-8601 parsing without `std::time`.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m64 = m as u64;
    let doy = (153 * (if m64 > 2 { m64 - 3 } else { m64 + 9 }) + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Parse `YYYY-MM-DDTHH:MM:SS(.sss)?Z` into epoch milliseconds.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm, ss, ms) = if b.len() >= 19 && matches!(b[10], b'T' | b' ') && b[13] == b':' && b[16] == b':' {
        let hh: i64 = s[11..13].parse().ok()?;
        let mm: i64 = s[14..16].parse().ok()?;
        let ss: i64 = s[17..19].parse().ok()?;
        let mut ms = 0i64;
        if b.len() > 19 && b[19] == b'.' {
            let mut end = 20;
            while end < b.len() && b[end].is_ascii_digit() {
                end += 1;
            }
            let frac = &s[20..end];
            if !frac.is_empty() {
                let mut padded = frac.chars().take(3).collect::<String>();
                while padded.len() < 3 {
                    padded.push('0');
                }
                ms = padded.parse::<i64>().unwrap_or(0);
            }
        }
        (hh, mm, ss, ms)
    } else {
        (0, 0, 0, 0)
    };
    let days = days_from_civil(y, m, d);
    Some((days * 86_400 + hh * 3600 + mm * 60 + ss) * 1000 + ms)
}

fn current_now_ms(db: &dyn SqlBackend, override_ms: Option<i64>) -> i64 {
    if let Some(ms) = override_ms {
        return ms;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = db;
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        db.query_rows("SELECT CAST(strftime('%s', 'now') AS INTEGER) * 1000 AS ms", &[])
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("ms")))
            .unwrap_or(0)
    }
}

// -----------------------------------------------------------------------------
// Formatting & normalization helpers (sources.ts)
// -----------------------------------------------------------------------------

/// Strip empty/null/empty-array properties from a JSON object.
pub fn compact_map(mut m: Map<String, Value>) -> Map<String, Value> {
    m.retain(|_, v| match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => true,
    });
    m
}

/// `"Jane A. Smith"` -> `"Smith JA"`.
pub fn format_name(display: &str) -> String {
    let parts: Vec<&str> = display.split_whitespace().collect();
    if parts.len() < 2 {
        return display.trim().to_owned();
    }
    let family = parts[parts.len() - 1];
    let mut initials = String::new();
    for p in &parts[..parts.len() - 1] {
        if let Some(first_letter) = p.chars().find(|c| c.is_alphabetic()) {
            for uc in first_letter.to_uppercase() {
                initials.push(uc);
            }
        }
    }
    if initials.is_empty() {
        family.to_owned()
    } else {
        format!("{family} {initials}")
    }
}

pub fn initials_of(given: &str) -> String {
    let mut out = String::new();
    for part in given.split(|c: char| c.is_whitespace() || c == '.' || c == '-') {
        if let Some(ch) = part.chars().next() {
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
        }
    }
    out
}

pub fn short_oa_id(id: &str) -> &str {
    id.strip_prefix("https://openalex.org/")
        .or_else(|| id.strip_prefix("http://openalex.org/"))
        .unwrap_or(id)
}

pub fn strip_markup(s: &str) -> String {
    let mut no_tags = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('<') {
        no_tags.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('>') {
            no_tags.push(' ');
            rest = &after[close + 1..];
        } else {
            no_tags.push('<');
            rest = after;
        }
    }
    no_tags.push_str(rest);
    let decoded = no_tags
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");
    let mut out = String::with_capacity(decoded.len());
    let mut in_ws = true;
    for c in decoded.chars() {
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

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// -----------------------------------------------------------------------------
// OpenAlex
// -----------------------------------------------------------------------------

pub fn oa_work_to_ref(w: &Value) -> RefCore {
    let doi = w.get("doi").and_then(Value::as_str).and_then(normalize_doi);
    let loc = w.get("primary_location");
    let authors: Vec<String> = w
        .get("authorships")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(6)
                .filter_map(|a| {
                    a.get("author")
                        .and_then(|au| au.get("display_name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(format_name)
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let title = non_empty_str(w.get("title")).or_else(|| non_empty_str(w.get("display_name")));
    let year = w.get("publication_year").and_then(Value::as_i64);
    let venue = loc
        .and_then(|l| l.get("source"))
        .and_then(|s| s.get("display_name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let url = if let Some(ref d) = doi {
        Some(format!("https://doi.org/{d}"))
    } else {
        loc.and_then(|l| non_empty_str(l.get("landing_page_url")))
            .or_else(|| non_empty_str(w.get("id")))
    };
    let open_access_url = w
        .get("open_access")
        .and_then(|oa| non_empty_str(oa.get("oa_url")));
    let cited_by_count = w.get("cited_by_count").and_then(Value::as_i64);

    RefCore {
        raw: None,
        doi,
        title,
        authors: if authors.is_empty() { None } else { Some(authors) },
        year,
        venue,
        url,
        open_access_url,
        cited_by_count,
    }
}

pub fn reconstruct_abstract(inv: Option<&Value>) -> Option<String> {
    let obj = inv?.as_object()?;
    let mut positioned: BTreeMap<usize, &str> = BTreeMap::new();
    for (word, positions) in obj {
        let Some(arr) = positions.as_array() else {
            continue;
        };
        for p in arr {
            if let Some(idx) = p.as_u64().and_then(|n| usize::try_from(n).ok()) {
                positioned.insert(idx, word.as_str());
            }
        }
    }
    let joined: String = positioned
        .into_values()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

pub fn oa_work_to_detail(w: &Value) -> ReferenceDetail {
    let core = oa_work_to_ref(w);
    ReferenceDetail {
        index: 0,
        raw: core.raw,
        doi: core.doi,
        title: core.title,
        authors: core.authors,
        year: core.year,
        venue: core.venue,
        url: core.url,
        open_access_url: core.open_access_url,
        cited_by_count: core.cited_by_count,
        in_library_key: None,
        r#abstract: reconstruct_abstract(w.get("abstract_inverted_index")),
        reference_count: w.get("referenced_works_count").and_then(Value::as_i64),
        work_type: non_empty_str(w.get("type")),
    }
}

pub fn open_alex_references(
    http: &dyn HttpBackend,
    doi: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Vec<RefCore>>> {
    let work_url = with_mailto(
        &format!("{OA}/works/doi:{}?select=id,referenced_works", doi_in_path(doi)),
        mailto,
    );
    let Some(work) = get_json(http, &work_url, opts)? else {
        return Ok(None);
    };
    let ids: Vec<String> = work
        .get("referenced_works")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| short_oa_id(s).to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Ok(None);
    }

    let mut by_id: HashMap<String, Value> = HashMap::new();
    for chunk in ids.chunks(50) {
        let joined = chunk.join("|");
        let url = with_mailto(
            &format!("{OA}/works?filter=openalex_id:{joined}&per-page=50&select={OA_SELECT}"),
            mailto,
        );
        if let Some(page) = get_json(http, &url, opts)?
            && let Some(results) = page.get("results").and_then(Value::as_array)
        {
            for w in results {
                if let Some(id) = w.get("id").and_then(Value::as_str) {
                    by_id.insert(short_oa_id(id).to_owned(), w.clone());
                }
            }
        }
    }

    Ok(Some(
        ids.into_iter()
            .map(|id| match by_id.get(&id) {
                Some(w) => oa_work_to_ref(w),
                None => RefCore {
                    url: Some(format!("https://openalex.org/{id}")),
                    ..Default::default()
                },
            })
            .collect(),
    ))
}

pub fn open_alex_by_dois(
    http: &dyn HttpBackend,
    dois: &[String],
    mailto: Option<&str>,
    opts: &NetOptions,
) -> HashMap<String, RefCore> {
    let mut out = HashMap::new();
    let mut seen = HashSet::new();
    let uniq: Vec<&str> = dois
        .iter()
        .map(String::as_str)
        .filter(|d| !d.contains(',') && !d.contains('|') && seen.insert(*d))
        .collect();
    for chunk in uniq.chunks(50) {
        let filter_vals: Vec<String> = chunk
            .iter()
            .map(|d| format!("https://doi.org/{}", doi_in_query(d)))
            .collect();
        let url = with_mailto(
            &format!(
                "{OA}/works?filter=doi:{}&per-page=50&select={OA_SELECT}",
                filter_vals.join("|")
            ),
            mailto,
        );
        if let Ok(Some(page)) = get_json(http, &url, opts)
            && let Some(results) = page.get("results").and_then(Value::as_array)
        {
            for w in results {
                let r = oa_work_to_ref(w);
                if let Some(ref d) = r.doi {
                    out.insert(d.clone(), r);
                }
            }
        }
    }
    out
}

pub fn enrich(refs: &mut [RefCore], meta: &HashMap<String, RefCore>) {
    for r in refs {
        let Some(m) = r.doi.as_deref().and_then(|d| meta.get(d)) else {
            continue;
        };
        if r.title.as_deref().is_none_or(str::is_empty) {
            r.title = m.title.clone();
        }
        if r.authors.as_ref().is_none_or(Vec::is_empty) {
            r.authors = m.authors.clone();
        }
        if r.year.is_none() {
            r.year = m.year;
        }
        if r.venue.as_deref().is_none_or(str::is_empty) {
            r.venue = m.venue.clone();
        }
        if r.url.as_deref().is_none_or(str::is_empty) {
            r.url = m.url.clone();
        }
        if r.open_access_url.as_deref().is_none_or(str::is_empty) {
            r.open_access_url = m.open_access_url.clone();
        }
        if r.cited_by_count.is_none() {
            r.cited_by_count = m.cited_by_count;
        }
    }
}

pub fn open_alex_lookup(
    http: &dyn HttpBackend,
    doi: Option<&str>,
    title: Option<&str>,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Value>> {
    if let Some(d) = doi {
        let url = with_mailto(
            &format!("{OA}/works/doi:{}?select={OA_DETAIL_SELECT}", doi_in_path(d)),
            mailto,
        );
        if let Some(w) = get_json(http, &url, opts)? {
            return Ok(Some(w));
        }
    }
    if let Some(t) = title {
        let url = with_mailto(
            &format!(
                "{OA}/works?search={}&per-page=5&select={OA_DETAIL_SELECT}",
                encode_uri_component(t)
            ),
            mailto,
        );
        if let Some(res) = get_json(http, &url, opts)? {
            let want = normalize_title(t);
            if let Some(results) = res.get("results").and_then(Value::as_array) {
                for w in results {
                    let raw_t = w
                        .get("title")
                        .or_else(|| w.get("display_name"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let got = normalize_title(raw_t);
                    if !got.is_empty()
                        && (got == want
                            || (word_overlap(&want, &got) >= 0.85
                                && word_overlap(&got, &want) >= 0.85))
                    {
                        return Ok(Some(w.clone()));
                    }
                }
            }
        }
    }
    Ok(None)
}

// -----------------------------------------------------------------------------
// Crossref
// -----------------------------------------------------------------------------

pub fn crossref_ref_to_core(r: &Value) -> RefCore {
    let raw = r
        .get("unstructured")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let parsed = raw.as_deref().map(crate::references::parse::parse_entry);
    let doi = r
        .get("DOI")
        .and_then(Value::as_str)
        .and_then(normalize_doi)
        .or_else(|| parsed.as_ref().and_then(|p| p.doi.clone()));
    let year = r
        .get("year")
        .and_then(|v| match v {
            Value::Number(n) => n.as_i64().map(|x| x.to_string()),
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .and_then(|s| {
            let b = s.as_bytes();
            if b.len() >= 4 && b[..4].iter().all(u8::is_ascii_digit) {
                s[..4].parse::<i64>().ok()
            } else {
                None
            }
        })
        .or_else(|| parsed.as_ref().and_then(|p| p.year));
    let title = non_empty_str(r.get("article-title"))
        .or_else(|| non_empty_str(r.get("volume-title")))
        .or_else(|| non_empty_str(r.get("series-title")))
        .or_else(|| parsed.as_ref().and_then(|p| p.title.clone()));
    let authors = r
        .get("author")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| vec![s.to_owned()])
        .or_else(|| parsed.and_then(|p| p.authors));
    let venue = non_empty_str(r.get("journal-title"));
    let url = doi.as_ref().map(|d| format!("https://doi.org/{d}"));

    RefCore {
        raw,
        doi,
        title,
        authors,
        year,
        venue,
        url,
        open_access_url: None,
        cited_by_count: None,
    }
}

pub fn crossref_work(
    http: &dyn HttpBackend,
    doi: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Value>> {
    let url = with_mailto(&format!("{CR}/works/{}", doi_in_path(doi)), mailto);
    Ok(get_json(http, &url, opts)?
        .and_then(|v| v.get("message").cloned())
        .filter(|v| !v.is_null()))
}

pub fn crossref_references(
    http: &dyn HttpBackend,
    doi: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<Vec<RefCore>>> {
    let Some(msg) = crossref_work(http, doi, mailto, opts)? else {
        return Ok(None);
    };
    let Some(list) = msg.get("reference").and_then(Value::as_array) else {
        return Ok(None);
    };
    if list.is_empty() {
        return Ok(None);
    }
    Ok(Some(list.iter().map(crossref_ref_to_core).collect()))
}

pub fn crossref_year(m: &Value) -> Option<i64> {
    let date_obj = m
        .get("issued")
        .or_else(|| m.get("published-print"))
        .or_else(|| m.get("published-online"))
        .or_else(|| m.get("created"))?;
    date_obj
        .get("date-parts")?
        .as_array()?
        .first()?
        .as_array()?
        .first()?
        .as_i64()
}

pub fn crossref_query(
    http: &dyn HttpBackend,
    raw: &str,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> CoreResult<Option<RefCore>> {
    let head: String = raw.chars().take(400).collect();
    let url = with_mailto(
        &format!(
            "{CR}/works?query.bibliographic={}&rows=2&select=DOI,title,author,issued,container-title,is-referenced-by-count,URL",
            encode_uri_component(&head)
        ),
        mailto,
    );
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let raw_norm = normalize_title(raw);
    let Some(items) = res
        .get("message")
        .and_then(|m| m.get("items"))
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    for it in items {
        let title = it
            .get("title")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(strip_markup)
            .filter(|s| !s.is_empty());
        let t = title.as_deref().map(normalize_title).unwrap_or_default();
        if t.split(' ').filter(|w| !w.is_empty()).count() < 3 {
            continue;
        }
        if word_overlap(&t, &raw_norm) < 0.85 {
            continue;
        }
        let doi = it.get("DOI").and_then(Value::as_str).and_then(normalize_doi);
        let authors: Vec<String> = it
            .get("author")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(6)
                    .filter_map(|a| {
                        if let Some(fam) = a.get("family").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            let init = initials_of(a.get("given").and_then(Value::as_str).unwrap_or(""));
                            Some(if init.is_empty() {
                                fam.to_owned()
                            } else {
                                format!("{fam} {init}")
                            })
                        } else {
                            non_empty_str(a.get("name"))
                        }
                    })
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let venue = it
            .get("container-title")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let url = doi.as_ref().map(|d| format!("https://doi.org/{d}"));
        let cited_by_count = it.get("is-referenced-by-count").and_then(Value::as_i64);
        return Ok(Some(RefCore {
            raw: None,
            doi,
            title,
            authors: if authors.is_empty() { None } else { Some(authors) },
            year: crossref_year(it),
            venue,
            url,
            open_access_url: None,
            cited_by_count,
        }));
    }
    Ok(None)
}

// -----------------------------------------------------------------------------
// Semantic Scholar
// -----------------------------------------------------------------------------

pub fn semantic_scholar_references(
    http: &dyn HttpBackend,
    doi: &str,
    opts: &NetOptions,
) -> CoreResult<Option<Vec<RefCore>>> {
    let fields = "title,year,authors,externalIds,venue,openAccessPdf,citationCount,url";
    let url = format!(
        "https://api.semanticscholar.org/graph/v1/paper/DOI:{}/references?fields={fields}&limit=1000",
        doi_in_path(doi)
    );
    let Some(res) = get_json(http, &url, opts)? else {
        return Ok(None);
    };
    let Some(data) = res.get("data").and_then(Value::as_array) else {
        return Ok(None);
    };
    if data.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        data.iter()
            .map(|entry| {
                let p = entry.get("citedPaper");
                let d = p
                    .and_then(|x| x.get("externalIds"))
                    .and_then(|e| e.get("DOI"))
                    .and_then(Value::as_str)
                    .and_then(normalize_doi);
                let authors: Vec<String> = p
                    .and_then(|x| x.get("authors"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .take(6)
                            .filter_map(|a| non_empty_str(a.get("name")).map(|n| format_name(&n)))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                let url = if let Some(ref doi_str) = d {
                    Some(format!("https://doi.org/{doi_str}"))
                } else {
                    p.and_then(|x| non_empty_str(x.get("url")))
                };
                RefCore {
                    raw: None,
                    doi: d,
                    title: p.and_then(|x| non_empty_str(x.get("title"))),
                    authors: if authors.is_empty() { None } else { Some(authors) },
                    year: p.and_then(|x| x.get("year")).and_then(Value::as_i64),
                    venue: p.and_then(|x| non_empty_str(x.get("venue"))),
                    url,
                    open_access_url: p
                        .and_then(|x| x.get("openAccessPdf"))
                        .and_then(|o| non_empty_str(o.get("url"))),
                    cited_by_count: p.and_then(|x| x.get("citationCount")).and_then(Value::as_i64),
                }
            })
            .collect(),
    ))
}

// -----------------------------------------------------------------------------
// Bibliography resolution & cache (resolve.ts)
// -----------------------------------------------------------------------------

pub fn ensure_cache(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS reference_cache(item_key TEXT PRIMARY KEY, data TEXT, fetched_at TEXT)",
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedList {
    source: String,
    references: Vec<RefCore>,
}

fn read_cache(db: &dyn SqlBackend, key: &str, now_ms: i64) -> Option<(String, String, Vec<RefCore>)> {
    let rows = db
        .query_rows(
            "SELECT data, fetched_at FROM reference_cache WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .ok()?;
    let row = rows.first()?;
    let data_str = row.get_str("data")?;
    let fetched_at = row.get_str("fetched_at")?.to_owned();
    let fetched_ms = parse_iso_ms(&fetched_at)?;
    if now_ms - fetched_ms > CACHE_MAX_AGE_MS {
        return None;
    }
    let parsed: CachedList = serde_json::from_str(data_str).ok()?;
    Some((parsed.source, fetched_at, parsed.references))
}

fn write_cache(
    db: &dyn SqlBackend,
    key: &str,
    source: &str,
    fetched_at: &str,
    references: &[RefCore],
) -> CoreResult<()> {
    let payload = serde_json::to_string(&CachedList {
        source: source.to_owned(),
        references: references.to_vec(),
    })?;
    db.execute(
        "INSERT INTO reference_cache(item_key, data, fetched_at) VALUES(?, ?, ?)
         ON CONFLICT(item_key) DO UPDATE SET data = excluded.data, fetched_at = excluded.fetched_at",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(payload),
            SqlValue::Text(fetched_at.to_owned()),
        ],
    )?;
    Ok(())
}

struct ItemRef {
    key: String,
    doi: Option<String>,
    pdfs: Vec<String>,
}

fn resolve_item(db: &dyn SqlBackend, key: &str, depth: usize) -> CoreResult<ItemRef> {
    if depth > 4 {
        return Err(CoreError::http(400, "item has no references"));
    }
    let rows = db.query_rows(
        "SELECT key, item_type, parent_key, data, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "item not found"));
    };
    let item_type = row.get_str("item_type").unwrap_or("");
    if item_type == "attachment"
        && let Some(pk) = row.get_str("parent_key").filter(|s| !s.is_empty())
    {
        return resolve_item(db, pk, depth + 1);
    }
    if item_type == "note" || item_type == "annotation" {
        return Err(CoreError::http(400, "item has no references"));
    }
    let data: Map<String, Value> = row
        .get_str("data")
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let pdf_rows = db.query_rows(
        "SELECT a.item_key FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE i.parent_key = ? AND i.deleted = 0 AND (a.content_type = 'application/pdf' OR lower(coalesce(a.path, '')) LIKE '%.pdf')
         ORDER BY (a.path IS NULL), a.item_key",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let mut pdfs: Vec<String> = pdf_rows
        .into_iter()
        .filter_map(|r| r.get_str("item_key").map(str::to_owned))
        .collect();
    let row_key = row.get_str("key").unwrap_or(key).to_owned();
    if item_type == "attachment" {
        pdfs.push(row_key.clone());
    }
    Ok(ItemRef {
        key: row_key,
        doi: item_doi(&data),
        pdfs,
    })
}

pub fn extract_attachment_to_fulltext(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    attachment_key: &str,
    base_dir: Option<&str>,
) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT path FROM attachments WHERE item_key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let raw_path = rows.first().and_then(|r| r.get_str("path"));
    let Some(path) = resolve_stored_path_with_base(raw_path, base_dir) else {
        return Err(CoreError::Io("attachment has no resolvable path".to_owned()));
    };
    let bytes = fs.read_bytes(&path)?;
    let extracted = extract_pdf_text(&bytes, None, None)?;
    let now = resolve_now_iso(db, None);
    db.execute(
        "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'pdf-hayro', ?)
         ON CONFLICT(attachment_key) DO UPDATE SET content = excluded.content, source = excluded.source, indexed_at = excluded.indexed_at",
        &[
            SqlValue::Text(attachment_key.to_owned()),
            SqlValue::Text(extracted.text),
            SqlValue::Text(now),
        ],
    )?;
    Ok(())
}

fn pdf_text(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    attachment_key: &str,
    base_dir: Option<&str>,
    extract_hook: &mut Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> Option<String> {
    let get = || -> Option<String> {
        db.query_rows(
            "SELECT content FROM fulltext WHERE attachment_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )
        .ok()?
        .first()
        .and_then(|r| r.get_str("content").map(str::to_owned))
    };
    if let Some(text) = get() {
        return Some(text);
    }
    if let Some(hook) = extract_hook.as_mut() {
        if hook(db, attachment_key).is_err() {
            return None;
        }
    } else if let Some(fs) = fs {
        if extract_attachment_to_fulltext(db, fs, attachment_key, base_dir).is_err() {
            return None;
        }
    } else {
        return None;
    }
    get()
}

fn from_pdf(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: Option<&dyn FsBackend>,
    pdfs: &[String],
    opts: &ResolveOptions,
    extract_hook: &mut Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> Option<Vec<RefCore>> {
    for att in pdfs {
        let Some(text) = pdf_text(db, fs, att, opts.base_dir.as_deref(), extract_hook) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let entries: Vec<_> = parse_bibliography(&text).into_iter().take(MAX_PDF_REFS).collect();
        if entries.is_empty() {
            continue;
        }
        let mailto = opts.mailto.as_deref();
        let mut refs: Vec<RefCore> = entries
            .into_iter()
            .map(|e| {
                let base = RefCore {
                    raw: Some(e.raw.clone()),
                    doi: e.doi.clone(),
                    title: e.title,
                    authors: e.authors,
                    year: e.year,
                    venue: None,
                    url: e.doi.as_ref().map(|d| format!("https://doi.org/{d}")),
                    open_access_url: None,
                    cited_by_count: None,
                };
                if e.doi.is_some() {
                    return base;
                }
                if let Ok(Some(hit)) = crossref_query(http, &e.raw, mailto, &opts.net) {
                    return RefCore {
                        raw: base.raw,
                        doi: hit.doi.or(base.doi),
                        title: hit.title.or(base.title),
                        authors: hit.authors.or(base.authors),
                        year: hit.year.or(base.year),
                        venue: hit.venue.or(base.venue),
                        url: hit.url.or(base.url),
                        open_access_url: hit.open_access_url.or(base.open_access_url),
                        cited_by_count: hit.cited_by_count.or(base.cited_by_count),
                    };
                }
                base
            })
            .collect();
        let dois: Vec<String> = refs.iter().filter_map(|r| r.doi.clone()).collect();
        let doi_meta = open_alex_by_dois(http, &dois, mailto, &opts.net);
        enrich(&mut refs, &doi_meta);
        return Some(refs);
    }
    None
}

fn fetch_fresh(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: Option<&dyn FsBackend>,
    item: &ItemRef,
    opts: &ResolveOptions,
    extract_hook: &mut Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> Option<(String, Vec<RefCore>)> {
    let mailto = opts.mailto.as_deref();
    if let Some(ref doi) = item.doi {
        if let Ok(Some(refs)) = open_alex_references(http, doi, mailto, &opts.net)
            && !refs.is_empty()
        {
            return Some(("openalex".to_owned(), refs));
        }
        if let Ok(Some(mut refs)) = crossref_references(http, doi, mailto, &opts.net)
            && !refs.is_empty()
        {
            let dois: Vec<String> = refs.iter().filter_map(|r| r.doi.clone()).collect();
            let meta = open_alex_by_dois(http, &dois, mailto, &opts.net);
            enrich(&mut refs, &meta);
            return Some(("crossref".to_owned(), refs));
        }
        if let Ok(Some(refs)) = semantic_scholar_references(http, doi, &opts.net)
            && !refs.is_empty()
        {
            return Some(("semanticscholar".to_owned(), refs));
        }
    }
    if let Some(refs) = from_pdf(db, http, fs, &item.pdfs, opts, extract_hook)
        && !refs.is_empty()
    {
        return Some(("pdf".to_owned(), refs));
    }
    None
}

pub fn get_references(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: Option<&dyn FsBackend>,
    item_key: &str,
    opts: &ResolveOptions,
    mut extract_hook: Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> CoreResult<ReferenceList> {
    ensure_cache(db)?;
    let item = resolve_item(db, item_key, 0)?;
    let now_ms = current_now_ms(db, opts.now_ms);
    let cached = if opts.refresh {
        None
    } else {
        read_cache(db, &item.key, now_ms)
    };
    let (source, fetched_at, raw_refs) = if let Some(hit) = cached {
        hit
    } else if let Some((src, refs)) = fetch_fresh(db, http, fs, &item, opts, &mut extract_hook) {
        let now_iso = resolve_now_iso(db, None);
        write_cache(db, &item.key, &src, &now_iso, &refs)?;
        (src, now_iso, refs)
    } else {
        ("none".to_owned(), resolve_now_iso(db, None), Vec::new())
    };

    let lib = build_library_index(db, Some(&item.key))?;
    let references = raw_refs
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let in_lib = lib
                .match_ref(r.doi.as_deref(), r.title.as_deref(), r.year)
                .map(str::to_owned);
            Reference::from_core(r, i + 1, in_lib)
        })
        .collect();

    Ok(ReferenceList {
        item_key: item.key,
        source,
        fetched_at,
        references,
    })
}

// -----------------------------------------------------------------------------
// Hover-card lookup & add reference (add.ts)
// -----------------------------------------------------------------------------

fn ensure_detail_cache(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS reference_detail_cache(k TEXT PRIMARY KEY, data TEXT, fetched_at INTEGER)",
    )
}

enum DetailCacheHit {
    Miss,          // no valid cache entry
    NotFound,      // cached negative result (null)
    Found(ReferenceDetail),
}

fn read_detail_cache(db: &dyn SqlBackend, k: &str, now_ms: i64) -> DetailCacheHit {
    let Ok(rows) = db.query_rows(
        "SELECT data, fetched_at FROM reference_detail_cache WHERE k = ?",
        &[SqlValue::Text(k.to_owned())],
    ) else {
        return DetailCacheHit::Miss;
    };
    let Some(row) = rows.first() else {
        return DetailCacheHit::Miss;
    };
    let Some(fetched_at) = row
        .get_i64("fetched_at")
        .or_else(|| row.get_f64("fetched_at").map(|f| f as i64))
    else {
        return DetailCacheHit::Miss;
    };
    let data_str = row.get_str("data");
    let ttl = if data_str.is_some() {
        DETAIL_TTL_MS
    } else {
        MISS_TTL_MS
    };
    if now_ms - fetched_at > ttl {
        return DetailCacheHit::Miss;
    }
    match data_str {
        None => DetailCacheHit::NotFound,
        Some(s) => match serde_json::from_str::<ReferenceDetail>(s) {
            Ok(d) => DetailCacheHit::Found(d),
            Err(_) => DetailCacheHit::Miss,
        },
    }
}

fn write_detail_cache(
    db: &dyn SqlBackend,
    k: &str,
    detail: Option<&ReferenceDetail>,
    now_ms: i64,
) -> CoreResult<()> {
    let data_val = match detail {
        Some(d) => SqlValue::Text(serde_json::to_string(d)?),
        None => SqlValue::Null,
    };
    db.execute(
        "INSERT OR REPLACE INTO reference_detail_cache(k, data, fetched_at) VALUES(?, ?, ?)",
        &[
            SqlValue::Text(k.to_owned()),
            data_val,
            SqlValue::Integer(now_ms),
        ],
    )?;
    Ok(())
}

fn strip_abstract_prefix(s: &str) -> String {
    let cleaned = strip_markup(s);
    if cleaned.len() >= 8 && cleaned.as_bytes()[..8].eq_ignore_ascii_case(b"abstract") {
        let rest = cleaned[8..].trim_start_matches(char::is_whitespace);
        return rest.to_owned();
    }
    cleaned
}

fn fetch_detail(
    http: &dyn HttpBackend,
    doi: Option<&str>,
    title: Option<&str>,
    mailto: Option<&str>,
    opts: &NetOptions,
) -> Option<ReferenceDetail> {
    if let Ok(Some(w)) = open_alex_lookup(http, doi, title, mailto, opts) {
        return Some(oa_work_to_detail(&w));
    }
    if let Some(d) = doi
        && let Ok(Some(m)) = crossref_work(http, d, mailto, opts)
    {
        let title_str = m
            .get("title")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(strip_markup)
            .filter(|s| !s.is_empty());
        let authors: Vec<String> = m
            .get("author")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(6)
                    .filter_map(|a| {
                        if let Some(fam) = a.get("family").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            let init = initials_of(a.get("given").and_then(Value::as_str).unwrap_or(""));
                            Some(if init.is_empty() {
                                fam.to_owned()
                            } else {
                                format!("{fam} {init}")
                            })
                        } else {
                            non_empty_str(a.get("name"))
                        }
                    })
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let venue = m
            .get("container-title")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let abstract_text = m
            .get("abstract")
            .and_then(Value::as_str)
            .map(strip_abstract_prefix)
            .filter(|s| !s.is_empty());
        return Some(ReferenceDetail {
            index: 0,
            raw: None,
            doi: Some(d.to_owned()),
            title: title_str,
            authors: if authors.is_empty() { None } else { Some(authors) },
            year: crossref_year(&m),
            venue,
            url: Some(format!("https://doi.org/{d}")),
            open_access_url: None,
            cited_by_count: m.get("is-referenced-by-count").and_then(Value::as_i64),
            in_library_key: None,
            r#abstract: abstract_text,
            reference_count: m.get("references-count").and_then(Value::as_i64),
            work_type: non_empty_str(m.get("type")),
        });
    }
    None
}

pub fn lookup_reference(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    raw_doi: Option<&str>,
    raw_title: Option<&str>,
    opts: &ResolveOptions,
) -> CoreResult<ReferenceDetail> {
    let doi = raw_doi.and_then(normalize_doi);
    let title = raw_title.map(str::trim).filter(|s| !s.is_empty());
    if doi.is_none() && title.is_none() {
        return Err(CoreError::http(400, "doi or title is required"));
    }
    ensure_detail_cache(db)?;
    let ck = if let Some(ref d) = doi {
        format!("doi:{d}")
    } else {
        format!("title:{}", title.unwrap().to_lowercase())
    };
    let now_ms = current_now_ms(db, opts.now_ms);
    let idx: LibraryIndex;
    match read_detail_cache(db, &ck, now_ms) {
        DetailCacheHit::NotFound => return Err(CoreError::http(404, "work not found")),
        DetailCacheHit::Found(mut hit) => {
            idx = build_library_index(db, None)?;
            if let Some(k) = idx.match_ref(hit.doi.as_deref(), hit.title.as_deref(), hit.year) {
                hit.in_library_key = Some(k.to_owned());
            }
            return Ok(hit);
        }
        DetailCacheHit::Miss => {}
    }

    let detail = fetch_detail(http, doi.as_deref(), title, opts.mailto.as_deref(), &opts.net);
    write_detail_cache(db, &ck, detail.as_ref(), now_ms)?;
    let Some(mut d) = detail else {
        return Err(CoreError::http(404, "work not found"));
    };
    idx = build_library_index(db, None)?;
    if let Some(k) = idx.match_ref(d.doi.as_deref(), d.title.as_deref(), d.year) {
        d.in_library_key = Some(k.to_owned());
    }
    Ok(d)
}

fn crossref_type_map(cr_type: Option<&str>) -> &'static str {
    match cr_type.unwrap_or("") {
        "book-chapter" | "book-part" | "book-section" => "bookSection",
        "book" | "monograph" | "edited-book" | "reference-book" => "book",
        "proceedings-article" => "conferencePaper",
        "posted-content" => "preprint",
        "dissertation" => "thesis",
        "report" | "report-component" => "report",
        "dataset" => "dataset",
        "standard" => "standard",
        _ => "journalArticle",
    }
}

fn creators_from_crossref(m: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for (field, creator_type) in [("author", "author"), ("editor", "editor")] {
        if let Some(arr) = m.get(field).and_then(Value::as_array) {
            for a in arr {
                if let Some(fam) = a.get("family").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    let given = a.get("given").and_then(Value::as_str).unwrap_or("");
                    let mut obj = Map::new();
                    obj.insert("creatorType".into(), Value::String(creator_type.to_owned()));
                    obj.insert("firstName".into(), Value::String(given.to_owned()));
                    obj.insert("lastName".into(), Value::String(fam.to_owned()));
                    out.push(Value::Object(obj));
                } else if let Some(name) = a.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    let mut obj = Map::new();
                    obj.insert("creatorType".into(), Value::String(creator_type.to_owned()));
                    obj.insert("name".into(), Value::String(name.to_owned()));
                    out.push(Value::Object(obj));
                }
            }
        }
    }
    out
}

fn date_from_crossref(m: &Value) -> Option<String> {
    let date_obj = m
        .get("issued")
        .or_else(|| m.get("published-print"))
        .or_else(|| m.get("published-online"))
        .or_else(|| m.get("created"))?;
    let parts = date_obj.get("date-parts")?.as_array()?.first()?.as_array()?;
    let year = parts.first()?.as_i64()?;
    let mut segs = vec![year.to_string()];
    for p in &parts[1..] {
        if let Some(n) = p.as_i64() {
            segs.push(format!("{n:02}"));
        }
    }
    Some(segs.join("-"))
}

fn insert_opt_str(m: &mut Map<String, Value>, k: &str, v: Option<String>) {
    if let Some(s) = v.filter(|x| !x.is_empty()) {
        m.insert(k.to_owned(), Value::String(s));
    }
}

fn insert_opt_val(m: &mut Map<String, Value>, k: &str, v: Option<&Value>) {
    if let Some(val) = v {
        match val {
            Value::Null => {}
            Value::String(s) if s.is_empty() => {}
            _ => {
                m.insert(k.to_owned(), val.clone());
            }
        }
    }
}

pub fn crossref_to_item(m: &Value, doi: &str) -> Map<String, Value> {
    let item_type = crossref_type_map(m.get("type").and_then(Value::as_str));
    let container = m
        .get("container-title")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(strip_markup)
        .filter(|s| !s.is_empty());
    let short = m
        .get("short-container-title")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let tags: Vec<Value> = m
        .get("subject")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| match s {
                    Value::String(st) => {
                        let t = st.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(serde_json::json!({ "tag": t, "type": 1 }))
                        }
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut out = Map::new();
    out.insert("itemType".into(), Value::String(item_type.to_owned()));
    let title = m
        .get("title")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(strip_markup)
        .unwrap_or_default();
    if !title.is_empty() {
        out.insert("title".into(), Value::String(title));
    }
    let creators = creators_from_crossref(m);
    if !creators.is_empty() {
        out.insert("creators".into(), Value::Array(creators));
    }
    insert_opt_str(&mut out, "date", date_from_crossref(m));
    out.insert("DOI".into(), Value::String(doi.to_owned()));
    let url = non_empty_str(m.get("URL")).unwrap_or_else(|| format!("https://doi.org/{doi}"));
    out.insert("url".into(), Value::String(url));
    insert_opt_str(
        &mut out,
        "abstractNote",
        m.get("abstract")
            .and_then(Value::as_str)
            .map(strip_abstract_prefix),
    );
    insert_opt_val(&mut out, "language", m.get("language"));
    if !tags.is_empty() {
        out.insert("tags".into(), Value::Array(tags));
    }

    let issn = m
        .get("ISSN")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_owned);
    let isbn = m
        .get("ISBN")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_owned);
    let inst_name = m
        .get("institution")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|o| o.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let publisher = non_empty_str(m.get("publisher"));

    match item_type {
        "bookSection" => {
            insert_opt_str(&mut out, "bookTitle", container);
            insert_opt_str(&mut out, "publisher", publisher);
            insert_opt_val(&mut out, "pages", m.get("page"));
            insert_opt_str(&mut out, "ISBN", isbn);
            insert_opt_val(&mut out, "place", m.get("publisher-location"));
        }
        "book" => {
            insert_opt_str(&mut out, "publisher", publisher);
            insert_opt_val(&mut out, "place", m.get("publisher-location"));
            insert_opt_str(&mut out, "ISBN", isbn);
            insert_opt_val(&mut out, "volume", m.get("volume"));
            insert_opt_val(&mut out, "edition", m.get("edition-number"));
        }
        "conferencePaper" => {
            insert_opt_str(&mut out, "proceedingsTitle", container);
            insert_opt_str(&mut out, "publisher", publisher);
            insert_opt_val(&mut out, "volume", m.get("volume"));
            insert_opt_val(&mut out, "pages", m.get("page"));
            insert_opt_str(&mut out, "ISBN", isbn);
            insert_opt_str(&mut out, "ISSN", issn);
        }
        "preprint" => {
            insert_opt_str(&mut out, "repository", inst_name.or(publisher).or(container));
        }
        "thesis" => {
            insert_opt_str(&mut out, "university", inst_name.or(publisher));
        }
        "report" => {
            insert_opt_str(&mut out, "institution", inst_name.or(publisher));
            insert_opt_val(&mut out, "reportNumber", m.get("number"));
        }
        "dataset" => {
            insert_opt_str(&mut out, "repository", publisher);
        }
        "standard" => {
            insert_opt_str(&mut out, "organization", publisher);
        }
        _ => {
            insert_opt_str(&mut out, "publicationTitle", container);
            insert_opt_val(&mut out, "volume", m.get("volume"));
            insert_opt_val(&mut out, "issue", m.get("issue"));
            insert_opt_val(&mut out, "pages", m.get("page"));
            insert_opt_str(&mut out, "ISSN", issn);
            insert_opt_str(&mut out, "journalAbbreviation", short);
        }
    }
    compact_map(out)
}

fn creator_from_author(a: &str) -> Value {
    let t = a.trim();
    if let Some((last_ws_idx, _)) = t.char_indices().rfind(|&(_, c)| c.is_whitespace()) {
        let family = t[..last_ws_idx].trim_end();
        let rest = &t[last_ws_idx..].trim_start();
        let char_count = rest.chars().count();
        if !family.is_empty()
            && (1..=4).contains(&char_count)
            && rest.chars().all(char::is_uppercase)
        {
            return serde_json::json!({
                "creatorType": "author",
                "lastName": family,
                "firstName": rest,
            });
        }
    }
    serde_json::json!({ "creatorType": "author", "name": t })
}

fn item_from_reference(r: &Reference) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("itemType".into(), Value::String("journalArticle".into()));
    let title = r
        .title
        .as_deref()
        .or(r.raw.as_deref())
        .unwrap_or("")
        .to_owned();
    out.insert("title".into(), Value::String(title));
    let creators: Vec<Value> = r
        .authors
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|a| creator_from_author(a))
        .collect();
    out.insert("creators".into(), Value::Array(creators));
    if let Some(y) = r.year {
        out.insert("date".into(), Value::String(y.to_string()));
    }
    if let Some(ref v) = r.venue {
        out.insert("publicationTitle".into(), Value::String(v.clone()));
    }
    if let Some(ref d) = r.doi {
        out.insert("DOI".into(), Value::String(d.clone()));
    }
    if let Some(url) = r
        .url
        .clone()
        .or_else(|| r.doi.as_ref().map(|d| format!("https://doi.org/{d}")))
    {
        out.insert("url".into(), Value::String(url));
    }
    if let Some(ref raw) = r.raw
        && Some(raw.as_str()) != r.title.as_deref()
    {
        out.insert("extra".into(), Value::String(format!("Reference: {raw}")));
    }
    out
}

pub fn add_reference(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    req: &AddReferenceRequest,
    opts: &ResolveOptions,
    find_full_text_hook: Option<&mut dyn FnMut(&dyn SqlBackend, &str)>,
) -> CoreResult<ItemDetail> {
    let r#ref = req.reference.as_ref();
    let doi = req
        .doi
        .as_deref()
        .and_then(normalize_doi)
        .or_else(|| r#ref.and_then(|r| r.doi.as_deref()).and_then(normalize_doi));
    if doi.is_none() && r#ref.is_none() {
        return Err(CoreError::http(400, "doi or reference is required"));
    }

    let idx = build_library_index(db, None)?;
    if let Some(existing) = idx.match_ref(
        doi.as_deref(),
        r#ref.and_then(|r| r.title.as_deref()),
        r#ref.and_then(|r| r.year),
    ) {
        return Err(CoreError::http_code(
            409,
            existing,
            "already in the library",
        ));
    }

    let mailto = opts.mailto.as_deref();
    let mut data: Option<Map<String, Value>> = None;
    if let Some(ref d) = doi
        && let Ok(Some(m)) = crossref_work(http, d, mailto, &opts.net)
    {
        data = Some(crossref_to_item(&m, d));
    }
    if data.is_none()
        && let Some(ref d) = doi
        && let Ok(Some(w)) = open_alex_lookup(http, Some(d), None, mailto, &opts.net)
    {
        let det = oa_work_to_detail(&w);
        let ref_obj = Reference {
            index: det.index,
            raw: det.raw,
            doi: Some(d.clone()),
            title: det.title,
            authors: det.authors,
            year: det.year,
            venue: det.venue,
            url: det.url,
            open_access_url: det.open_access_url,
            cited_by_count: det.cited_by_count,
            in_library_key: None,
        };
        let mut item = item_from_reference(&ref_obj);
        if let Some(abs) = det.r#abstract {
            item.insert("abstractNote".into(), Value::String(abs));
        }
        data = Some(item);
    }
    if data.is_none()
        && let Some(r) = r#ref
    {
        data = Some(item_from_reference(r));
    }

    let mut data = data.ok_or_else(|| CoreError::http(404, "no metadata found for that DOI"))?;
    let has_title = data
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_title {
        return Err(CoreError::http(
            422,
            "the source has no title for this work",
        ));
    }
    if let Some(ref ck) = req.collection_key
        && !ck.is_empty()
    {
        data.insert(
            "collections".into(),
            Value::Array(vec![Value::String(ck.clone())]),
        );
    }

    let detail = create_item(db, &data, None, CreateItemOptions::default())?;
    let item_key = detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let _ = index_item(db, &item_key);
    if req.find_full_text == Some(true)
        && let Some(hook) = find_full_text_hook
    {
        hook(db, &item_key);
    }
    get_item_detail(db, &item_key)?.ok_or_else(|| CoreError::Sql("created item missing".into()))
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_base::traits::HttpResponse;
    use serde_json::json;
    use std::cell::RefCell;

    struct MockHttp {
        calls: RefCell<Vec<String>>,
        handler: Box<dyn Fn(&str) -> CoreResult<HttpResponse>>,
    }

    impl MockHttp {
        fn new(handler: impl Fn(&str) -> CoreResult<HttpResponse> + 'static) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                handler: Box::new(handler),
            }
        }
    }

    impl HttpBackend for MockHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            self.calls.borrow_mut().push(req.url.clone());
            (self.handler)(&req.url)
        }
    }

    fn json_resp(status: u16, v: &Value) -> HttpResponse {
        HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(v).unwrap(),
        }
    }

    fn not_found_resp() -> HttpResponse {
        HttpResponse {
            status: 404,
            headers: BTreeMap::new(),
            body: b"not found".to_vec(),
        }
    }

    fn setup_db() -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, data) in [
            (
                "PAPER001",
                json!({ "itemType": "journalArticle", "title": "The citing paper", "DOI": "10.1234/Citing.1", "date": "2023" }),
            ),
            (
                "LIBDOI01",
                json!({ "itemType": "journalArticle", "title": "Different title entirely", "DOI": "10.1000/aaa", "date": "2020" }),
            ),
            (
                "LIBTIT01",
                json!({ "itemType": "journalArticle", "title": "Machine Learning in Liver Transplantation: Outcomes!", "date": "2019-03" }),
            ),
        ] {
            create_item(
                &db,
                data.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.to_owned()),
                    now_iso: Some("2024-01-01T00:00:00Z".into()),
                },
            )
            .unwrap();
        }
        db
    }

    fn oa_w1() -> Value {
        json!({
            "id": "https://openalex.org/W1",
            "doi": "https://doi.org/10.1000/AAA",
            "title": "Alpha paper",
            "publication_year": 2020,
            "authorships": [{ "author": { "display_name": "Jane Q. Smith" } }],
            "primary_location": { "source": { "display_name": "Journal A" } },
            "open_access": { "oa_url": "https://oa.example/alpha.pdf" },
            "cited_by_count": 12
        })
    }

    fn oa_w2() -> Value {
        json!({
            "id": "https://openalex.org/W2",
            "doi": null,
            "title": "Machine learning in liver transplantation outcomes",
            "publication_year": 2020,
            "authorships": [],
            "primary_location": null,
            "open_access": {},
            "cited_by_count": 3
        })
    }

    fn oa_w3() -> Value {
        json!({
            "id": "https://openalex.org/W3",
            "doi": "https://doi.org/10.1000/ccc",
            "title": "Gamma paper",
            "publication_year": 2018,
            "authorships": [{ "author": { "display_name": "Ana Lopez" } }],
            "primary_location": null,
            "open_access": {},
            "cited_by_count": 0
        })
    }

    #[test]
    fn openalex_order_library_match_and_cache() {
        let db = setup_db();
        let http = MockHttp::new(|url| {
            if url.contains("works/doi:10.1234/citing.1") {
                Ok(json_resp(
                    200,
                    &json!({
                        "id": "https://openalex.org/W9",
                        "referenced_works": [
                            "https://openalex.org/W3",
                            "https://openalex.org/W1",
                            "https://openalex.org/W2"
                        ]
                    }),
                ))
            } else if url.contains("filter=openalex_id") {
                Ok(json_resp(200, &json!({ "results": [oa_w1(), oa_w2(), oa_w3()] })))
            } else {
                Ok(not_found_resp())
            }
        });
        let opts = ResolveOptions {
            net: NetOptions {
                backoff_ms: 0,
                retries: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let list = get_references(&db, &http, None, "PAPER001", &opts, None).unwrap();
        assert_eq!(list.source, "openalex");
        let titles: Vec<_> = list
            .references
            .iter()
            .map(|r| r.title.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(
            titles,
            vec![
                "Gamma paper",
                "Alpha paper",
                "Machine learning in liver transplantation outcomes"
            ]
        );
        assert_eq!(list.references[1].doi.as_deref(), Some("10.1000/aaa"));
        assert_eq!(
            list.references[1].authors.as_deref(),
            Some(&["Smith JQ".to_owned()][..])
        );
        assert_eq!(list.references[1].venue.as_deref(), Some("Journal A"));
        assert_eq!(
            list.references[1].open_access_url.as_deref(),
            Some("https://oa.example/alpha.pdf")
        );
        assert_eq!(list.references[1].cited_by_count, Some(12));
        assert_eq!(list.references[1].in_library_key.as_deref(), Some("LIBDOI01"));
        assert_eq!(list.references[2].in_library_key.as_deref(), Some("LIBTIT01"));
        assert_eq!(list.references[0].in_library_key, None);

        let before = http.calls.borrow().len();
        let cached = get_references(&db, &http, None, "PAPER001", &opts, None).unwrap();
        assert_eq!(http.calls.borrow().len(), before);
        assert_eq!(cached.references.len(), 3);

        let refresh_opts = ResolveOptions {
            refresh: true,
            ..opts
        };
        let _ = get_references(&db, &http, None, "PAPER001", &refresh_opts, None).unwrap();
        assert!(http.calls.borrow().len() > before);
    }

    #[test]
    fn crossref_and_semanticscholar_fallbacks_and_retries() {
        let db = setup_db();
        let hits = RefCell::new(0usize);
        let http = MockHttp::new(move |url| {
            if url.contains("openalex.org/works/doi:") {
                Ok(not_found_resp())
            } else if url.contains("crossref.org/works/10.1234/citing.1") {
                Ok(json_resp(
                    200,
                    &json!({
                        "message": {
                            "reference": [
                                { "key": "r1", "DOI": "10.1000/ccc" },
                                { "key": "r2", "unstructured": "Doe J. A study of livers. J Hepatol. 2017;66:1-9." }
                            ]
                        }
                    }),
                ))
            } else if url.contains("filter=doi:") {
                Ok(json_resp(200, &json!({ "results": [oa_w3()] })))
            } else {
                Ok(not_found_resp())
            }
        });
        let opts = ResolveOptions {
            net: NetOptions {
                backoff_ms: 0,
                retries: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        let list = get_references(&db, &http, None, "PAPER001", &opts, None).unwrap();
        assert_eq!(list.source, "crossref");
        assert_eq!(list.references[0].title.as_deref(), Some("Gamma paper"));
        assert_eq!(list.references[0].cited_by_count, Some(0));
        assert_eq!(list.references[1].year, Some(2017));

        let http_s2 = MockHttp::new(move |url| {
            if url.contains("works/doi:10.1234") {
                let mut h = hits.borrow_mut();
                *h += 1;
                if *h <= 2 {
                    return Ok(HttpResponse {
                        status: 429,
                        headers: BTreeMap::new(),
                        body: b"slow down".to_vec(),
                    });
                }
            }
            if url.contains("semanticscholar.org") {
                Ok(json_resp(
                    200,
                    &json!({
                        "data": [{
                            "citedPaper": {
                                "title": "S2 paper",
                                "year": 2015,
                                "externalIds": { "DOI": "10.5555/X" },
                                "authors": [{ "name": "Bo Li" }],
                                "citationCount": 7,
                                "openAccessPdf": { "url": "https://pdf" }
                            }
                        }]
                    }),
                ))
            } else {
                Ok(not_found_resp())
            }
        });
        let list2 = get_references(
            &db,
            &http_s2,
            None,
            "PAPER001",
            &ResolveOptions {
                refresh: true,
                ..opts
            },
            None,
        )
        .unwrap();
        assert_eq!(list2.source, "semanticscholar");
        assert_eq!(list2.references[0].doi.as_deref(), Some("10.5555/x"));
        assert_eq!(
            list2.references[0].authors.as_deref(),
            Some(&["Li B".to_owned()][..])
        );
    }

    #[test]
    fn pdf_bibliography_fallback_and_extract_hook() {
        let db = setup_db();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Paper without DOI" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("NODOI001".into()),
                ..Default::default()
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({
                "itemType": "attachment",
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "parentItem": "NODOI001",
                "title": "pdf"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("NODOIPDF".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let http = MockHttp::new(|url| {
            if url.contains("filter=doi:") {
                Ok(json_resp(200, &json!({ "results": [oa_w3()] })))
            } else if url.contains("query.bibliographic=") && url.contains("Machine") {
                Ok(json_resp(
                    200,
                    &json!({
                        "message": {
                            "items": [{
                                "DOI": "10.7777/mlt",
                                "title": ["Machine learning in liver transplantation outcomes"],
                                "issued": { "date-parts": [[2020]] },
                                "container-title": ["J Hepatol"],
                                "is-referenced-by-count": 5
                            }]
                        }
                    }),
                ))
            } else {
                Ok(json_resp(200, &json!({ "message": { "items": [] } })))
            }
        });
        let mut hook = |d: &dyn SqlBackend, k: &str| -> CoreResult<()> {
            let text = [
                "Abstract blah",
                "References",
                "1. Smith J, Jones A. Hepatic regeneration after resection. Hepatology. 2019;70:11-20. doi:10.1000/ccc",
                "2. Lee K, Park S. Machine learning in liver transplantation outcomes.",
                "J Hepatol. 2020;73:100-110.",
                "3. Wu X. Something with no match whatsoever in any index. Nature. 2001;1:1-2.",
            ]
            .join("\n");
            d.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'test', '2024')",
                &[SqlValue::Text(k.to_owned()), SqlValue::Text(text)],
            )?;
            Ok(())
        };
        let list = get_references(
            &db,
            &http,
            None,
            "NODOI001",
            &ResolveOptions::default(),
            Some(&mut hook),
        )
        .unwrap();
        assert_eq!(list.source, "pdf");
        assert_eq!(list.references.len(), 3);
        assert_eq!(list.references[0].doi.as_deref(), Some("10.1000/ccc"));
        assert_eq!(list.references[0].cited_by_count, Some(0));
        assert_eq!(list.references[1].doi.as_deref(), Some("10.7777/mlt"));
        assert_eq!(
            list.references[1].in_library_key.as_deref(),
            Some("LIBTIT01")
        );
        assert!(list.references[2].doi.is_none());
    }

    #[test]
    fn lookup_and_add_reference() {
        let db = setup_db();
        create_collection(
            &db,
            "Reading",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLL0001".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            reconstruct_abstract(Some(&json!({ "World": [1], "Hello": [0], "again": [2] }))).as_deref(),
            Some("Hello World again")
        );
        let http = MockHttp::new(|url| {
            if url.contains("works/doi:10.1000/aaa") {
                let mut w = oa_w1();
                w["referenced_works_count"] = json!(40);
                w["type"] = json!("article");
                w["abstract_inverted_index"] = json!({ "We": [0], "study": [1], "livers": [2] });
                Ok(json_resp(200, &w))
            } else if url.contains("works?search=") {
                Ok(json_resp(200, &json!({ "results": [oa_w3()] })))
            } else if url.contains("crossref.org/works/10.1000/new.1") {
                Ok(json_resp(
                    200,
                    &json!({
                        "message": {
                            "DOI": "10.1000/new.1",
                            "type": "journal-article",
                            "title": ["A <i>new</i> study of things"],
                            "author": [{ "given": "Ada", "family": "Lovelace" }, { "name": "The Consortium" }],
                            "container-title": ["Journal of Things"],
                            "volume": "12",
                            "issue": "3",
                            "page": "45-67",
                            "ISSN": ["1234-5678"],
                            "issued": { "date-parts": [[2021, 5]] },
                            "abstract": "<jats:p>An abstract.</jats:p>",
                            "URL": "https://doi.org/10.1000/new.1"
                        }
                    }),
                ))
            } else {
                Ok(not_found_resp())
            }
        });
        let opts = ResolveOptions::default();
        let det = lookup_reference(&db, &http, Some("10.1000/AAA"), None, &opts).unwrap();
        assert_eq!(det.r#abstract.as_deref(), Some("We study livers"));
        assert_eq!(det.reference_count, Some(40));
        assert_eq!(det.in_library_key.as_deref(), Some("LIBDOI01"));

        let by_title = lookup_reference(&db, &http, None, Some("Gamma paper"), &opts).unwrap();
        assert_eq!(by_title.doi.as_deref(), Some("10.1000/ccc"));

        let err_miss = lookup_reference(&db, &http, None, Some("Something else completely"), &opts)
            .unwrap_err();
        assert!(matches!(err_miss, CoreError::Http { status: 404, .. }));

        let mut ft_key = String::new();
        let mut ft_hook = |_d: &dyn SqlBackend, k: &str| {
            ft_key = k.to_owned();
        };
        let added = add_reference(
            &db,
            &http,
            &AddReferenceRequest {
                doi: Some("https://doi.org/10.1000/NEW.1".into()),
                collection_key: Some("COLL0001".into()),
                find_full_text: Some(true),
                ..Default::default()
            },
            &opts,
            Some(&mut ft_hook),
        )
        .unwrap();
        let k = added.data["key"].as_str().unwrap().to_owned();
        assert_eq!(ft_key, k);
        assert_eq!(added.data["title"], "A new study of things");
        assert_eq!(added.data["date"], "2021-05");
        assert_eq!(added.data["abstractNote"], "An abstract.");
        assert_eq!(added.collections, vec!["COLL0001"]);

        let dup = add_reference(
            &db,
            &http,
            &AddReferenceRequest {
                doi: Some("10.1000/new.1".into()),
                ..Default::default()
            },
            &opts,
            None,
        )
        .unwrap_err();
        assert!(matches!(
            dup,
            CoreError::Http {
                status: 409,
                code: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn url_encoding_and_utf8_safety() {
        assert_eq!(doi_in_path("10.1000/a?b#c"), "10.1000/a%3Fb%23c");
        assert_eq!(doi_in_query("10.1000/a&b+c;d"), "10.1000/a%26b%2Bc%3Bd");
        assert_eq!(format_name("Jane Q. Smith"), "Smith JQ");
        assert_eq!(format_name("Élodie Müller-Kahn"), "Müller-Kahn É");
        assert_eq!(strip_markup("<jats:p>Hi &amp; bye</jats:p>"), "Hi & bye");
    }

    // -------------------------------------------------------------------------
    // core/test/references/doi-urls.test.ts and the remaining references.test.ts rows
    // -------------------------------------------------------------------------

    fn pct_decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && let Some(Ok(v)) = s.get(i + 1..i + 3).map(|h| u8::from_str_radix(h, 16))
            {
                out.push(v);
                i += 3;
                continue;
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The query of `url` (after the first `?`) as decoded key/value pairs.
    fn query_pairs(url: &str) -> Vec<(String, String)> {
        let Some((_, q)) = url.split_once('?') else {
            return Vec::new();
        };
        q.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| match p.split_once('=') {
                Some((k, v)) => (pct_decode(k), pct_decode(v)),
                None => (pct_decode(p), String::new()),
            })
            .collect()
    }

    fn query_get(url: &str, key: &str) -> Option<String> {
        query_pairs(url)
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn quiet_net() -> NetOptions {
        NetOptions {
            retries: 0,
            backoff_ms: 0,
            ..Default::default()
        }
    }

    fn fast_opts(retries: usize) -> ResolveOptions {
        ResolveOptions {
            net: NetOptions {
                backoff_ms: 0,
                retries,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn http_status(e: &CoreError) -> Option<u16> {
        match e {
            CoreError::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    fn openalex_refs_http() -> MockHttp {
        MockHttp::new(|url| {
            if url.contains("works/doi:10.1234/citing.1") {
                Ok(json_resp(
                    200,
                    &json!({
                        "id": "https://openalex.org/W9",
                        "referenced_works": [
                            "https://openalex.org/W3",
                            "https://openalex.org/W1",
                            "https://openalex.org/W2"
                        ]
                    }),
                ))
            } else if url.contains("filter=openalex_id") {
                Ok(json_resp(200, &json!({ "results": [oa_w1(), oa_w2(), oa_w3()] })))
            } else {
                Ok(not_found_resp())
            }
        })
    }

    #[test]
    fn doi_in_path_apis_escape_query_characters_and_keep_the_slash() {
        let http = MockHttp::new(|_| Ok(not_found_resp()));
        let net = quiet_net();
        let doi = "10.1002/abc#def?x&y+z";
        let me = Some("me@example.org");
        assert!(open_alex_references(&http, doi, me, &net).unwrap().is_none());
        assert!(open_alex_lookup(&http, Some(doi), None, me, &net).unwrap().is_none());
        assert!(crossref_work(&http, doi, me, &net).unwrap().is_none());
        assert!(semantic_scholar_references(&http, doi, &net).unwrap().is_none());

        let calls = http.calls.borrow().clone();
        assert_eq!(calls.len(), 4);
        for c in &calls {
            assert!(!c.contains('#'), "no fragment: {c}");
            let path = c.split('?').next().unwrap();
            assert!(path.contains("10.1002/abc%23def%3Fx&y+z"), "{c}");
        }
        // OpenAlex and Crossref keep the e-mail as a query parameter and add nothing else.
        for c in &calls[..3] {
            assert_eq!(query_get(c, "mailto").as_deref(), Some("me@example.org"), "{c}");
            let extra: Vec<String> = query_pairs(c)
                .into_iter()
                .map(|(k, _)| k)
                .filter(|k| k != "mailto" && k != "select")
                .collect();
            assert!(extra.is_empty(), "{c}: {extra:?}");
        }
    }

    #[test]
    fn an_ordinary_doi_is_requested_unchanged() {
        let http = MockHttp::new(|_| Ok(not_found_resp()));
        crossref_work(&http, "10.1371/journal.pmed.1000097", None, &quiet_net()).unwrap();
        assert_eq!(
            *http.calls.borrow(),
            vec!["https://api.crossref.org/works/10.1371/journal.pmed.1000097".to_owned()]
        );
    }

    #[test]
    fn openalex_filter_keeps_each_doi_as_one_value() {
        let http = MockHttp::new(|_| Ok(not_found_resp()));
        let dois: Vec<String> = [
            "10.1/a#b",
            "10.1/c&d=e",
            "10.1/plain",
            "10.1/has,comma",
            "10.1/has|bar",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let found = open_alex_by_dois(&http, &dois, Some("me@example.org"), &quiet_net());
        assert!(found.is_empty());

        let calls = http.calls.borrow().clone();
        assert_eq!(calls.len(), 1, "one request for all usable DOIs");
        assert!(!calls[0].contains('#'), "{}", calls[0]);
        assert_eq!(
            query_get(&calls[0], "filter").as_deref(),
            Some("doi:https://doi.org/10.1/a#b|https://doi.org/10.1/c&d=e|https://doi.org/10.1/plain"),
            "DOIs with a comma or a pipe are dropped, the rest stay whole"
        );
        assert_eq!(query_get(&calls[0], "per-page").as_deref(), Some("50"));
        assert_eq!(query_get(&calls[0], "mailto").as_deref(), Some("me@example.org"));
    }

    #[test]
    fn references_are_numbered_and_an_attachment_key_maps_to_its_parent() {
        let db = setup_db();
        let http = openalex_refs_http();
        let opts = fast_opts(1);
        let list = get_references(&db, &http, None, "PAPER001", &opts, None).unwrap();
        let indexes: Vec<usize> = list.references.iter().map(|r| r.index).collect();
        assert_eq!(indexes, vec![1, 2, 3]);

        create_item(
            &db,
            json!({
                "itemType": "attachment",
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "parentItem": "PAPER001",
                "title": "pdf"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("ATTPDF01".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let via_attachment = get_references(&db, &http, None, "ATTPDF01", &opts, None).unwrap();
        assert_eq!(via_attachment.item_key, "PAPER001");
        assert_eq!(via_attachment.references.len(), 3);

        let err = get_references(&db, &http, None, "NOPE0000", &opts, None).unwrap_err();
        assert_eq!(http_status(&err), Some(404), "unknown item: {err}");
    }

    #[test]
    fn references_retry_on_429_and_then_succeed() {
        use std::cell::Cell;
        use std::rc::Rc;
        let db = setup_db();
        let hits = Rc::new(Cell::new(0usize));
        let seen = hits.clone();
        let http = MockHttp::new(move |url| {
            if url.contains("works/doi:10.1234") {
                seen.set(seen.get() + 1);
                if seen.get() <= 2 {
                    return Ok(HttpResponse {
                        status: 429,
                        headers: BTreeMap::new(),
                        body: b"slow down".to_vec(),
                    });
                }
                return Ok(json_resp(
                    200,
                    &json!({
                        "id": "https://openalex.org/W9",
                        "referenced_works": ["https://openalex.org/W3", "https://openalex.org/W1"]
                    }),
                ));
            }
            if url.contains("filter=openalex_id") {
                return Ok(json_resp(200, &json!({ "results": [oa_w1(), oa_w3()] })));
            }
            Ok(not_found_resp())
        });
        let list = get_references(&db, &http, None, "PAPER001", &fast_opts(3), None).unwrap();
        assert_eq!(list.source, "openalex");
        assert_eq!(hits.get(), 3, "two 429 answers, then the real one");
        assert_eq!(list.references.len(), 2);
    }

    #[test]
    fn crossref_and_semantic_scholar_fallbacks_fill_every_field() {
        let db = setup_db();
        let http = MockHttp::new(|url| {
            if url.contains("openalex.org/works/doi:") {
                Ok(not_found_resp())
            } else if url.contains("crossref.org/works/10.1234/citing.1") {
                Ok(json_resp(
                    200,
                    &json!({
                        "message": {
                            "reference": [
                                { "key": "r1", "DOI": "10.1000/ccc" },
                                { "key": "r2", "unstructured": "Doe J. A study of livers. J Hepatol. 2017;66:1-9." }
                            ]
                        }
                    }),
                ))
            } else if url.contains("filter=doi:") {
                Ok(json_resp(200, &json!({ "results": [oa_w3()] })))
            } else {
                Ok(not_found_resp())
            }
        });
        let list = get_references(&db, &http, None, "PAPER001", &fast_opts(1), None).unwrap();
        assert_eq!(list.source, "crossref");
        assert_eq!(list.references[0].doi.as_deref(), Some("10.1000/ccc"));
        assert_eq!(list.references[0].title.as_deref(), Some("Gamma paper"));
        assert_eq!(list.references[0].cited_by_count, Some(0));
        assert_eq!(list.references[1].year, Some(2017));
        assert_eq!(
            list.references[1].raw.as_deref(),
            Some("Doe J. A study of livers. J Hepatol. 2017;66:1-9.")
        );

        let s2 = MockHttp::new(|url| {
            if url.contains("openalex.org/works/doi:") {
                Ok(not_found_resp())
            } else if url.contains("crossref.org/works/") {
                Ok(json_resp(200, &json!({ "message": {} })))
            } else if url.contains("semanticscholar.org") {
                Ok(json_resp(
                    200,
                    &json!({
                        "data": [{
                            "citedPaper": {
                                "title": "S2 paper",
                                "year": 2015,
                                "externalIds": { "DOI": "10.5555/X" },
                                "authors": [{ "name": "Bo Li" }],
                                "citationCount": 7,
                                "openAccessPdf": { "url": "https://pdf" }
                            }
                        }]
                    }),
                ))
            } else {
                Ok(not_found_resp())
            }
        });
        let opts = ResolveOptions {
            refresh: true,
            ..fast_opts(1)
        };
        let list2 = get_references(&db, &s2, None, "PAPER001", &opts, None).unwrap();
        assert_eq!(list2.source, "semanticscholar");
        let r = &list2.references[0];
        assert_eq!(r.doi.as_deref(), Some("10.5555/x"));
        assert_eq!(r.authors.as_deref(), Some(&["Li B".to_owned()][..]));
        assert_eq!(r.cited_by_count, Some(7));
        assert_eq!(r.open_access_url.as_deref(), Some("https://pdf"));
    }

    #[test]
    fn lookup_reports_counts_type_and_the_open_access_link() {
        let db = setup_db();
        let http = MockHttp::new(|url| {
            if url.contains("works/doi:10.1000/aaa") {
                let mut w = oa_w1();
                w["referenced_works_count"] = json!(40);
                w["type"] = json!("article");
                w["abstract_inverted_index"] =
                    json!({ "We": [0], "study": [1], "livers": [2], "livers.": [3] });
                Ok(json_resp(200, &w))
            } else {
                Ok(not_found_resp())
            }
        });
        let det = lookup_reference(&db, &http, Some("10.1000/AAA"), None, &ResolveOptions::default())
            .unwrap();
        assert_eq!(det.doi.as_deref(), Some("10.1000/aaa"));
        assert_eq!(det.r#abstract.as_deref(), Some("We study livers livers."));
        assert_eq!(det.cited_by_count, Some(12));
        assert_eq!(det.reference_count, Some(40));
        assert_eq!(det.open_access_url.as_deref(), Some("https://oa.example/alpha.pdf"));
        assert_eq!(det.work_type.as_deref(), Some("article"));
        assert_eq!(det.in_library_key.as_deref(), Some("LIBDOI01"));
    }

    #[test]
    fn lookup_results_and_misses_are_cached_so_a_second_hover_needs_no_network() {
        use std::cell::Cell;
        use std::rc::Rc;
        let db = setup_db();
        let hits = Rc::new(Cell::new(0usize));
        let seen = hits.clone();
        let http = MockHttp::new(move |url| {
            if url.contains("works/doi:10.1000/cache1") {
                seen.set(seen.get() + 1);
                let mut w = oa_w1();
                w["doi"] = json!("https://doi.org/10.1000/cache1");
                w["abstract_inverted_index"] = json!({ "Cached": [0] });
                Ok(json_resp(200, &w))
            } else {
                Ok(not_found_resp())
            }
        });
        let opts = ResolveOptions::default();
        let first = lookup_reference(&db, &http, Some("10.1000/cache1"), None, &opts).unwrap();
        assert_eq!(first.r#abstract.as_deref(), Some("Cached"));

        // The network is gone: the cached copy still answers.
        let gone = MockHttp::new(|_| Ok(not_found_resp()));
        let again = lookup_reference(&db, &gone, Some("10.1000/cache1"), None, &opts).unwrap();
        assert_eq!(again.r#abstract.as_deref(), Some("Cached"));
        assert!(gone.calls.borrow().is_empty());
        assert_eq!(hits.get(), 1);

        // A miss is cached too.
        let miss = lookup_reference(&db, &gone, Some("10.1000/nothing-here"), None, &opts).unwrap_err();
        assert_eq!(http_status(&miss), Some(404));
        let after_first_miss = gone.calls.borrow().len();
        assert!(after_first_miss > 0, "the first miss asked the network");
        let miss_again =
            lookup_reference(&db, &gone, Some("10.1000/nothing-here"), None, &opts).unwrap_err();
        assert_eq!(http_status(&miss_again), Some(404));
        assert_eq!(gone.calls.borrow().len(), after_first_miss, "the second miss did not");
    }

    #[test]
    fn add_reference_maps_crossref_fields_creators_and_indexes_the_item() {
        let db = setup_db();
        let http = MockHttp::new(|url| {
            if url.contains("crossref.org/works/10.1000/new.1") {
                Ok(json_resp(
                    200,
                    &json!({
                        "message": {
                            "DOI": "10.1000/new.1",
                            "type": "journal-article",
                            "title": ["A <i>new</i> study of things"],
                            "author": [{ "given": "Ada", "family": "Lovelace" }, { "name": "The Consortium" }],
                            "container-title": ["Journal of Things"],
                            "volume": "12",
                            "issue": "3",
                            "page": "45-67",
                            "ISSN": ["1234-5678"],
                            "issued": { "date-parts": [[2021, 5]] },
                            "abstract": "<jats:p>An abstract.</jats:p>",
                            "URL": "https://doi.org/10.1000/new.1"
                        }
                    }),
                ))
            } else {
                Ok(not_found_resp())
            }
        });
        let added = add_reference(
            &db,
            &http,
            &AddReferenceRequest {
                doi: Some("https://doi.org/10.1000/NEW.1".into()),
                ..Default::default()
            },
            &ResolveOptions::default(),
            None,
        )
        .unwrap();
        let d = &added.data;
        assert_eq!(d["itemType"], "journalArticle");
        assert_eq!(d["publicationTitle"], "Journal of Things");
        assert_eq!(d["volume"], "12");
        assert_eq!(d["issue"], "3");
        assert_eq!(d["pages"], "45-67");
        assert_eq!(d["DOI"], "10.1000/new.1");
        assert_eq!(d["ISSN"], "1234-5678");
        assert_eq!(
            d["creators"][0],
            json!({ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" })
        );
        assert_eq!(
            d["creators"][1],
            json!({ "creatorType": "author", "name": "The Consortium" })
        );
        let key = d["key"].as_str().unwrap().to_owned();

        let hit = zn_search::search::fts::search_items(
            &db,
            "lovelace",
            zn_search::search::fts::SearchOpts::default(),
        )
        .unwrap();
        assert!(hit.hits.iter().any(|h| h.key == key), "the new item is searchable");

        let dup = add_reference(
            &db,
            &http,
            &AddReferenceRequest {
                doi: Some("10.1000/new.1".into()),
                ..Default::default()
            },
            &ResolveOptions::default(),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(&dup, CoreError::Http { status: 409, code: Some(c), .. } if *c == key),
            "{dup}"
        );
    }

    #[test]
    fn add_reference_from_a_reference_object_and_an_empty_request_is_400() {
        let db = setup_db();
        let http = MockHttp::new(|_| Ok(not_found_resp()));
        let added = add_reference(
            &db,
            &http,
            &AddReferenceRequest {
                reference: Some(Reference {
                    index: 1,
                    title: Some("A reference only paper".into()),
                    authors: Some(vec!["Smith JQ".into()]),
                    year: Some(2012),
                    venue: Some("Old Journal".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            &ResolveOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(added.data["title"], "A reference only paper");
        assert_eq!(added.data["date"], "2012");
        assert_eq!(added.data["publicationTitle"], "Old Journal");
        assert_eq!(added.data["creators"][0]["lastName"], "Smith");
        assert_eq!(added.data["creators"][0]["firstName"], "JQ");

        let err = add_reference(
            &db,
            &http,
            &AddReferenceRequest::default(),
            &ResolveOptions::default(),
            None,
        )
        .unwrap_err();
        assert_eq!(http_status(&err), Some(400), "{err}");
    }
}
