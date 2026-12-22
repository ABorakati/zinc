//! `core/src/cite/api.ts`: the citation routes of the old local API.
//!
//! - `GET    /api/cite/styles?q&format&field&installed&quick&limit&offset` -> style list, headers
//!   `X-Total` and `X-Styles-Index` (`fresh` | `cached` | `none`)
//! - `POST   /api/cite/styles` and `/api/cite/styles/install {id}` -> the installed style
//! - `GET    /api/cite/styles/preview?id&items&locale&engine` -> sample citations and bibliography
//! - `GET    /api/cite/styles/:id` -> `{id, xml}` (raw XML with `?raw=1`, `?format=xml` or an XML `Accept`)
//! - `DELETE /api/cite/styles/:id` -> `{id, removed: true}` (409 for the Quick Copy style)
//! - `GET    /api/cite/locales/:lang` -> `{lang, xml}`
//! - `POST   /api/cite/format {keys, style?, locale?, mode?, format?, engine?}` -> `{keys, html?, text?, rtf?}`
//! - `GET | PUT /api/cite/settings` -> `{quickCopy, engine, hayagrivaAvailable}`
//!
//! The style catalogue is the styles built into the app plus the ones in the user's style folder,
//! plus the Zotero Style Repository index. The index is only consulted when a list request needs
//! it (a search text, `format` or `field`), is never fetched when `ZN_OFFLINE=1`, and a fetch
//! holds the server thread for at most five seconds. Built-in styles count as installed and cannot be removed. Formatting runs on
//! the app's own citation engine (`zn_cite_runtime`): `citeproc` is citeproc-rs, `hayagriva` is
//! Hayagriva. Quick Copy settings live in `cite-settings.json` beside the library file.
//!
//! `POST /api/cite/format` with the app's older request shape (`itemKeys` or inline `items`, no
//! `keys`) is not answered here: the server's own route keeps serving it.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use zn_base::error::CoreError;
use zn_base::http::{json_response, text_response};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_cite_runtime::{
    csl_locale_xml, download_and_install_repo_style, fetch_or_load_repo_index,
    fetch_repo_style_for_preview, resolve_style_xml, search_styles, styles_index_cache_path,
    user_styles_dir, CiteRuntime, CiteSessionKey, RepoStyleEntry, StyleCatalogEntry,
};
use zn_cite_format::{CiteCluster, CiteOutputFormat, CiteRuntimeEngine};

use super::{body_json, core_error, error_json, RouteCtx};

const MAX_KEYS: usize = 5000;
const MAX_PREVIEW: usize = 3;
const MODES: [&str; 2] = ["bibliography", "citation"];
const FORMATS: [&str; 3] = ["html", "text", "rtf"];
const ENGINES: [&str; 2] = ["citeproc", "hayagriva"];
/// The well-known styles: ranked first in an empty search and in `quick=1` lists.
const DEFAULT_STYLE_IDS: [&str; 8] = [
    "vancouver",
    "apa",
    "nature",
    "the-lancet",
    "bmj",
    "american-medical-association",
    "harvard-cite-them-right",
    "chicago-author-date",
];
/// How long a loaded repository index (or the failure to load one) is reused.
const REPO_INDEX_REUSE: Duration = Duration::from_secs(10 * 60);
/// The longest a request waits for the repository index (a download in progress goes on in the
/// background and leaves the index file for the next request).
const REPO_INDEX_WAIT: Duration = Duration::from_secs(5);
/// How long a timed-out fetch is left alone before the next request asks again.
const REPO_INDEX_RETRY_SOON: Duration = Duration::from_secs(30);
/// An on-disk index younger than this counts as `fresh`.
const REPO_INDEX_FRESH: Duration = Duration::from_secs(24 * 60 * 60);
/// How many parent links to follow from a requested key: annotation -> attachment -> item.
const MAX_PARENT_HOPS: usize = 2;

/// A finished error answer, so `?` can leave a route at any point.
struct ApiErr(ApiResponse);

impl ApiErr {
    fn new(status: u16, message: impl AsRef<str>) -> Self {
        Self(error_json(status, message.as_ref()))
    }
}

impl From<CoreError> for ApiErr {
    fn from(err: CoreError) -> Self {
        Self(core_error(&err))
    }
}

type Res<T> = Result<T, ApiErr>;

fn method_not_allowed<T>() -> Res<T> {
    Err(ApiErr::new(405, "method not allowed"))
}

pub(super) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let parts: Vec<&str> = req
        .path
        .split('/')
        .filter(|s| !s.is_empty())
        .skip(2)
        .collect();
    let method = req.method.to_ascii_uppercase();
    match route(ctx, req, &method, &parts) {
        Ok(res) => res,
        Err(ApiErr(res)) => Some(res),
    }
}

fn route(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    method: &str,
    parts: &[&str],
) -> Res<Option<ApiResponse>> {
    match parts {
        ["styles", "install"] => {
            if method != "POST" {
                return method_not_allowed();
            }
            install_route(req).map(Some)
        }
        ["styles", "preview"] => {
            if method != "GET" {
                return method_not_allowed();
            }
            preview_route(ctx, req).map(Some)
        }
        ["styles", id] if method == "GET" => style_xml_route(req, &decode_segment(id)).map(Some),
        ["locales", lang] => {
            if method != "GET" {
                return method_not_allowed();
            }
            locale_route(req, &decode_segment(lang)).map(Some)
        }
        ["styles", id] => {
            if method != "DELETE" {
                return method_not_allowed();
            }
            remove_route(ctx, &decode_segment(id)).map(Some)
        }
        ["styles"] => match method {
            "GET" => Ok(Some(list_route(req))),
            "POST" => install_route(req).map(Some),
            _ => method_not_allowed(),
        },
        ["format"] => {
            if method != "POST" {
                return method_not_allowed();
            }
            format_route(ctx, req)
        }
        ["settings"] => match method {
            "GET" => Ok(Some(settings_response(&load_settings(&settings_file(ctx))))),
            "PUT" => settings_put_route(ctx, req).map(Some),
            _ => method_not_allowed(),
        },
        _ => Err(ApiErr::new(404, "not found")),
    }
}

// ------------------------------------------------------------------ small helpers

/// `decodeURIComponent` for one path segment (`+` stays a plus).
fn decode_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn offline() -> bool {
    std::env::var("ZN_OFFLINE").as_deref() == Ok("1")
}

/// A style id as the repository and the style folder know it.
fn valid_style_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    id.len() <= 121
        && first.is_ascii_alphanumeric()
        && !id.contains("..")
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `en`, `en-GB`, `zh-Hant` style language tags as CSL locale files name them.
fn valid_locale_tag(tag: &str) -> bool {
    let mut it = tag.split('-');
    let Some(primary) = it.next() else {
        return false;
    };
    let rest: Vec<&str> = it.collect();
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_lowercase())
        && match rest.as_slice() {
            [] => true,
            [region] => {
                (2..=4).contains(&region.len())
                    && region
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            }
            _ => false,
        }
}

/// JavaScript truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn invalid_body() -> ApiErr {
    ApiErr::new(400, "invalid JSON body")
}

/// A query number; `None` for absent, empty, non-numeric and zero (the old `Number(x) || default`).
fn query_number(req: &ApiRequest, key: &str) -> Option<f64> {
    req.query
        .get(key)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n != 0.0)
}

fn query_flag(req: &ApiRequest, key: &str) -> bool {
    matches!(req.query.get(key).map(String::as_str), Some("1" | "true"))
}

fn query_text<'a>(req: &'a ApiRequest, key: &str) -> Option<&'a str> {
    req.query
        .get(key)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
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

fn decode_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Value of `name="..."` inside one tag's text (`head` is `<tag attr="x" ...`).
fn attr_of(head: &str, name: &str) -> Option<String> {
    let pat = format!(" {name}=\"");
    let at = head.find(&pat)? + pat.len();
    let len = head[at..].find('"')?;
    Some(decode_xml(&head[at..at + len]))
}

/// The opening-tag text (`<tag ...`, without the `>`) of every `<tag` in `xml`.
fn tag_heads<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(pos) = xml[from..].find(&open) {
        let start = from + pos;
        let after = start + open.len();
        from = after;
        let boundary = xml[after..]
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c == '/' || c.is_whitespace());
        if !boundary {
            continue;
        }
        if let Some(gt) = xml[after..].find('>') {
            out.push(&xml[start..after + gt]);
        }
    }
    out
}

/// Text between `<tag ...>` and `</tag>` (the first one), trimmed and decoded.
fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let head = tag_heads(xml, tag).into_iter().next()?;
    if head.ends_with('/') {
        return None;
    }
    let start = head.as_ptr() as usize - xml.as_ptr() as usize;
    let body = &xml[start + head.len() + 1..];
    let end = body.find(&format!("</{tag}>"))?;
    Some(decode_xml(body[..end].trim()))
}

/// The id of the independent parent a dependent style points to.
fn parent_of(xml: &str) -> Option<String> {
    tag_heads(xml, "link")
        .into_iter()
        .filter(|head| attr_of(head, "rel").as_deref() == Some("independent-parent"))
        .find_map(|head| {
            let href = attr_of(head, "href")?;
            href.trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

// ------------------------------------------------------------------ settings

#[derive(Clone)]
struct QuickCopy {
    style: String,
    locale: String,
    mode: String,
    format: String,
}

#[derive(Clone)]
struct Settings {
    quick: QuickCopy,
    engine: String,
}

fn default_settings() -> Settings {
    Settings {
        quick: QuickCopy {
            style: "vancouver".to_owned(),
            locale: String::new(),
            mode: "bibliography".to_owned(),
            format: "html".to_owned(),
        },
        engine: "citeproc".to_owned(),
    }
}

/// The folder the cite settings live in: beside the library file (a temp folder for an
/// in-memory library).
fn data_dir(ctx: &RouteCtx<'_>) -> PathBuf {
    match ctx.db_path {
        Some(p) if p != ":memory:" && !p.is_empty() => Path::new(p)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        _ => std::env::temp_dir().join("zotero-next-cite"),
    }
}

fn settings_file(ctx: &RouteCtx<'_>) -> PathBuf {
    data_dir(ctx).join("cite-settings.json")
}

fn load_settings(file: &Path) -> Settings {
    let raw = fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    merge_settings(&default_settings(), raw.as_ref(), false).unwrap_or_else(|_| default_settings())
}

/// `base` with `patch` applied. `strict` (a PUT) rejects what it cannot use; a file that is read
/// back keeps what is valid and drops the rest.
fn merge_settings(base: &Settings, patch: Option<&Value>, strict: bool) -> Res<Settings> {
    let mut quick = base.quick.clone();
    let mut engine = base.engine.clone();
    let obj = patch.and_then(Value::as_object);
    let qc = obj.and_then(|o| o.get("quickCopy")).filter(|v| truthy(v));
    if strict {
        if let Some(o) = obj {
            if qc.is_none() && !o.contains_key("engine") && !o.is_empty() {
                return Err(ApiErr::new(
                    400,
                    "expected {quickCopy?: {...}, engine?: 'citeproc' | 'hayagriva'}",
                ));
            }
        }
    }
    if let Some(e) = obj.and_then(|o| o.get("engine")) {
        match e.as_str() {
            Some(s) if ENGINES.contains(&s) => engine = s.to_owned(),
            _ if strict => return Err(ApiErr::new(400, "invalid engine")),
            _ => {}
        }
    }
    if let Some(Value::Object(p)) = qc {
        let bad = |field: &str| -> Res<()> {
            if strict {
                Err(ApiErr::new(400, format!("invalid quickCopy.{field}")))
            } else {
                Ok(())
            }
        };
        if let Some(v) = p.get("style") {
            match v.as_str() {
                Some(s) if valid_style_id(s) => quick.style = s.to_owned(),
                _ => bad("style")?,
            }
        }
        if let Some(v) = p.get("locale") {
            match v.as_str() {
                Some(s) if s.is_empty() || valid_locale_tag(s) => quick.locale = s.to_owned(),
                _ => bad("locale")?,
            }
        }
        if let Some(v) = p.get("mode") {
            match v.as_str() {
                Some(s) if MODES.contains(&s) => quick.mode = s.to_owned(),
                _ => bad("mode")?,
            }
        }
        if let Some(v) = p.get("format") {
            match v.as_str() {
                Some(s) if FORMATS.contains(&s) => quick.format = s.to_owned(),
                _ => bad("format")?,
            }
        }
    }
    Ok(Settings { quick, engine })
}

fn settings_response(s: &Settings) -> ApiResponse {
    json_response(
        200,
        &json!({
            "quickCopy": {
                "style": s.quick.style,
                "locale": s.quick.locale,
                "mode": s.quick.mode,
                "format": s.quick.format,
            },
            "engine": s.engine,
            "hayagrivaAvailable": true,
        }),
    )
}

fn settings_put_route(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<ApiResponse> {
    let body = body_json(req).ok_or_else(invalid_body)?;
    let file = settings_file(ctx);
    let next = merge_settings(&load_settings(&file), Some(&body), true)?;
    let text = serde_json::to_string_pretty(&json!({
        "quickCopy": {
            "style": next.quick.style,
            "locale": next.quick.locale,
            "mode": next.quick.mode,
            "format": next.quick.format,
        },
        "engine": next.engine,
    }))
    .unwrap_or_default();
    if let Some(dir) = file.parent() {
        let _ = fs::create_dir_all(dir);
    }
    fs::write(&file, text)
        .map_err(|e| ApiErr::new(500, format!("could not save the citation settings: {e}")))?;
    Ok(settings_response(&next))
}

// ------------------------------------------------------------------ style catalogue

/// One row of the style catalogue (built-in, installed or only in the repository).
struct Rec {
    id: String,
    title: String,
    short: Option<String>,
    format: Option<String>,
    fields: Vec<String>,
    updated: Option<String>,
    dependent: bool,
    installed: bool,
    bundled: bool,
    removable: bool,
    default_locale: Option<String>,
}

fn rec_json(r: &Rec) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(r.id));
    m.insert("title".into(), json!(r.title));
    if let Some(s) = &r.short {
        m.insert("titleShort".into(), json!(s));
    }
    if let Some(f) = &r.format {
        m.insert("format".into(), json!(f));
    }
    if !r.fields.is_empty() {
        m.insert("fields".into(), json!(r.fields));
    }
    if let Some(u) = &r.updated {
        m.insert("updated".into(), json!(u));
    }
    if let Some(l) = &r.default_locale {
        m.insert("defaultLocale".into(), json!(l));
    }
    m.insert("dependent".into(), json!(r.dependent));
    m.insert("installed".into(), json!(r.installed));
    if r.bundled {
        m.insert("bundled".into(), json!(true));
    }
    m.insert("removable".into(), json!(r.removable));
    Value::Object(m)
}

/// A catalogue row for a style the app can format with. Styles from a file are read for their
/// short title, fields, update date and whether they are dependent.
fn rec_from_entry(e: &StyleCatalogEntry, user_dir: &Path) -> Rec {
    let mut r = Rec {
        id: e.id.clone(),
        title: e.title.clone(),
        short: None,
        format: Some(e.category.clone()),
        fields: Vec::new(),
        updated: None,
        dependent: false,
        installed: true,
        bundled: !e.is_custom,
        removable: false,
        default_locale: Some(e.default_locale.clone()),
    };
    if let Some(path) = &e.path {
        if let Ok(xml) = fs::read_to_string(path) {
            r.short = tag_text(&xml, "title-short").filter(|s| !s.is_empty());
            r.fields = tag_heads(&xml, "category")
                .into_iter()
                .filter_map(|h| attr_of(h, "field"))
                .collect();
            r.updated = tag_text(&xml, "updated").filter(|s| !s.is_empty());
            r.dependent = parent_of(&xml).is_some();
        }
        r.removable = e.is_custom && path.parent().is_some_and(|p| same_dir(p, user_dir));
    }
    r
}

struct RepoIndex {
    at: Instant,
    /// How long this answer is reused.
    ttl: Duration,
    state: &'static str,
    entries: Arc<Vec<RepoStyleEntry>>,
    dependent: Arc<HashSet<String>>,
}

static REPO_INDEX: Mutex<Option<RepoIndex>> = Mutex::new(None);

type IndexView = (Arc<Vec<RepoStyleEntry>>, Arc<HashSet<String>>, &'static str);

/// The Zotero Style Repository index (entries, ids of dependent styles, `fresh` / `cached` /
/// `none`). Reused for ten minutes, a failure to load it too, so an offline machine does not
/// try the network on every request. A fetch that takes over five seconds gives `none` for now.
fn repo_index() -> IndexView {
    {
        let guard = REPO_INDEX.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ix) = guard.as_ref() {
            if ix.at.elapsed() < ix.ttl {
                return (Arc::clone(&ix.entries), Arc::clone(&ix.dependent), ix.state);
            }
        }
    }
    let ix = load_repo_index();
    let view = (Arc::clone(&ix.entries), Arc::clone(&ix.dependent), ix.state);
    *REPO_INDEX.lock().unwrap_or_else(|e| e.into_inner()) = Some(ix);
    view
}

fn load_repo_index() -> RepoIndex {
    let none = |ttl: Duration| RepoIndex {
        at: Instant::now(),
        ttl,
        state: "none",
        entries: Arc::new(Vec::new()),
        dependent: Arc::new(HashSet::new()),
    };
    if offline() {
        return none(REPO_INDEX_REUSE);
    }
    // The load runs on its own thread, so a slow network cannot hold the server thread past
    // `REPO_INDEX_WAIT`. It finishes in the background and writes the index file.
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(fetch_or_load_repo_index(false));
    });
    match rx.recv_timeout(REPO_INDEX_WAIT) {
        Ok(Ok(entries)) if !entries.is_empty() => {
            let path = styles_index_cache_path();
            let fresh = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < REPO_INDEX_FRESH);
            RepoIndex {
                at: Instant::now(),
                ttl: REPO_INDEX_REUSE,
                state: if fresh { "fresh" } else { "cached" },
                entries: Arc::new(entries),
                dependent: Arc::new(dependent_ids(&path)),
            }
        }
        Err(_) => none(REPO_INDEX_RETRY_SOON),
        Ok(_) => none(REPO_INDEX_REUSE),
    }
}

/// Lower-case ids of the dependent styles in the cached repository index file.
fn dependent_ids(path: &Path) -> HashSet<String> {
    let Some(Value::Array(items)) = fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return HashSet::new();
    };
    items
        .iter()
        .filter(|item| match item.get("dependent") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
            _ => false,
        })
        .filter_map(|item| {
            item.get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
        })
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Every style the app knows, installed ones first in catalogue order, then (with
/// `use_index`) the repository. Without it the repository is not looked at and the state is
/// `none`.
fn catalogue(use_index: bool) -> (Vec<Rec>, &'static str) {
    let user_dir = user_styles_dir();
    let mut recs: Vec<Rec> = search_styles("", None)
        .iter()
        .map(|e| rec_from_entry(e, &user_dir))
        .collect();
    let known: HashMap<String, usize> = recs
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.to_ascii_lowercase(), i))
        .collect();
    if !use_index {
        return (recs, "none");
    }
    let (entries, dependent, state) = repo_index();
    for e in entries.iter() {
        let lid = e.id.to_ascii_lowercase();
        let is_dependent = dependent.contains(&lid);
        match known.get(&lid) {
            Some(&i) => {
                let r = &mut recs[i];
                r.format = Some(e.format.clone());
                if !e.fields.is_empty() {
                    r.fields = e.fields.clone();
                }
                if e.updated.is_some() {
                    r.updated = e.updated.clone();
                }
                r.dependent = is_dependent;
            }
            None => recs.push(Rec {
                id: e.id.clone(),
                title: e.title.clone(),
                short: None,
                format: Some(e.format.clone()),
                fields: e.fields.clone(),
                updated: e.updated.clone(),
                dependent: is_dependent,
                installed: false,
                bundled: false,
                removable: false,
                default_locale: None,
            }),
        }
    }
    (recs, state)
}

struct Query {
    q: String,
    format: Option<String>,
    field: Option<String>,
    installed: bool,
    quick: bool,
    limit: usize,
    offset: usize,
}

fn default_rank(id: &str) -> usize {
    DEFAULT_STYLE_IDS
        .iter()
        .position(|d| *d == id)
        .unwrap_or(999)
}

/// Matching styles ranked as the old catalogue did: exact, prefix, word prefix, substring, all
/// words; installed first; the well-known defaults near the top. Returns the page and the total.
fn search<'a>(recs: &'a [Rec], q: &Query) -> (Vec<&'a Rec>, usize) {
    let needle = q.q.trim().to_lowercase();
    let tokens: Vec<&str> = needle.split_whitespace().collect();
    let space = format!(" {needle}");
    let dash = format!("-{needle}");
    let mut hits: Vec<(&Rec, f64)> = Vec::new();
    for r in recs {
        if q.installed && !r.installed {
            continue;
        }
        if let Some(f) = &q.format {
            if r.format.as_deref() != Some(f.as_str()) {
                continue;
            }
        }
        if let Some(f) = &q.field {
            if !r.fields.iter().any(|x| x == f) {
                continue;
            }
        }
        let is_default = default_rank(&r.id) < 999;
        let mut score = 0.0;
        if !needle.is_empty() {
            let t = r.title.to_lowercase();
            let sh = r.short.as_deref().unwrap_or("").to_lowercase();
            let i = r.id.to_lowercase();
            score = if i == needle || sh == needle || t == needle {
                0.0
            } else if t.starts_with(&needle) || i.starts_with(&needle) || sh.starts_with(&needle) {
                1.0
            } else if t.contains(&space) || sh.contains(&space) || i.contains(&dash) {
                2.0
            } else if t.contains(&needle) || i.contains(&needle) || sh.contains(&needle) {
                3.0
            } else if tokens.len() > 1 {
                let hay = format!("{t} {sh} {i}");
                if !tokens.iter().all(|w| hay.contains(w)) {
                    continue;
                }
                4.0
            } else {
                continue;
            };
        } else if q.quick && !(r.installed && !r.bundled) && !is_default {
            continue;
        }
        if !needle.is_empty() && score > 0.5 && is_default {
            score = (score - 2.0_f64).max(0.5);
        }
        hits.push((r, score));
    }
    hits.sort_by(|(a, sa), (b, sb)| {
        b.installed
            .cmp(&a.installed)
            .then_with(|| sa.partial_cmp(sb).unwrap_or(Ordering::Equal))
            .then_with(|| {
                if needle.is_empty() {
                    default_rank(&a.id).cmp(&default_rank(&b.id))
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| a.dependent.cmp(&b.dependent))
            .then_with(|| {
                if needle.is_empty() {
                    Ordering::Equal
                } else {
                    a.title.chars().count().cmp(&b.title.chars().count())
                }
            })
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    let total = hits.len();
    let page = hits
        .into_iter()
        .skip(q.offset)
        .take(q.limit)
        .map(|(r, _)| r)
        .collect();
    (page, total)
}

fn list_route(req: &ApiRequest) -> ApiResponse {
    let query = Query {
        q: req.query.get("q").cloned().unwrap_or_default(),
        format: query_text(req, "format").map(str::to_owned),
        field: query_text(req, "field").map(str::to_owned),
        installed: query_flag(req, "installed"),
        quick: query_flag(req, "quick"),
        limit: query_number(req, "limit").unwrap_or(50.0).clamp(1.0, 500.0) as usize,
        offset: query_number(req, "offset").unwrap_or(0.0).max(0.0) as usize,
    };
    // Only a search text or a format / field filter can need a style from the repository.
    let needs_index = !query.q.trim().is_empty() || query.format.is_some() || query.field.is_some();
    let (recs, state) = catalogue(needs_index);
    let (page, total) = search(&recs, &query);
    let body: Vec<Value> = page.into_iter().map(rec_json).collect();
    let mut res = json_response(200, &body);
    res.headers.insert("X-Total".to_owned(), total.to_string());
    res.headers
        .insert("X-Styles-Index".to_owned(), state.to_owned());
    res
}

// ------------------------------------------------------------------ downloads

/// A failed download of style `id` as an answer: 404 when zotero.org has no such style, 400 for
/// a bad id, 502 for everything else (no network, not a CSL file).
fn download_error(id: &str, message: &str) -> ApiErr {
    if message.contains("Invalid citation style identifier") {
        ApiErr::new(400, format!("invalid style id: {id}"))
    } else if message.contains("404") {
        ApiErr::new(404, format!("style \"{id}\" not found on zotero.org"))
    } else {
        ApiErr::new(502, message)
    }
}

fn not_found_style(id: &str) -> ApiErr {
    ApiErr::new(404, format!("style \"{id}\" not found"))
}

/// Makes sure the app can format with style `id`, downloading it into the user's style folder
/// when it is neither built in nor installed (not when offline).
fn ensure_style(rt: &CiteRuntime, id: &str) -> Res<()> {
    if rt.style_summary(id, None).is_ok() {
        return Ok(());
    }
    if offline() {
        return Err(not_found_style(id));
    }
    download_and_install_repo_style(id).map_err(|m| download_error(id, &m))?;
    rt.style_summary(id, None)
        .map(|_| ())
        .map_err(|e| ApiErr::new(502, format!("{e:#}")))
}

// ------------------------------------------------------------------ install / remove / xml / locale

fn install_route(req: &ApiRequest) -> Res<ApiResponse> {
    let body = body_json(req).ok_or_else(invalid_body)?;
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiErr::new(400, "id required"))?;
    if !valid_style_id(id) {
        return Err(ApiErr::new(400, format!("invalid style id: {id}")));
    }
    let user_dir = user_styles_dir();
    let known = search_styles("", None)
        .into_iter()
        .find(|e| e.id.eq_ignore_ascii_case(id));
    let entry = match known {
        Some(e) => e,
        None => {
            if offline() {
                return Err(ApiErr::new(
                    502,
                    format!("Zinc is offline, so style \"{id}\" cannot be downloaded."),
                ));
            }
            download_and_install_repo_style(id).map_err(|m| download_error(id, &m))?
        }
    };
    Ok(json_response(
        200,
        &rec_json(&rec_from_entry(&entry, &user_dir)),
    ))
}

fn remove_route(ctx: &RouteCtx<'_>, id: &str) -> Res<ApiResponse> {
    if load_settings(&settings_file(ctx))
        .quick
        .style
        .eq_ignore_ascii_case(id)
    {
        return Err(ApiErr::new(
            409,
            format!("\"{id}\" is the Quick Copy style; choose another style first"),
        ));
    }
    if !valid_style_id(id) {
        return Err(ApiErr::new(400, format!("invalid style id: {id}")));
    }
    let Some(entry) = search_styles("", None)
        .into_iter()
        .find(|e| e.id.eq_ignore_ascii_case(id))
    else {
        return Err(ApiErr::new(404, format!("style \"{id}\" is not installed")));
    };
    if !entry.is_custom {
        return Err(ApiErr::new(
            409,
            format!("\"{id}\" is a built-in default style and cannot be removed"),
        ));
    }
    let user_dir = user_styles_dir();
    let Some(file) = entry
        .path
        .filter(|p| p.is_file() && p.parent().is_some_and(|d| same_dir(d, &user_dir)))
    else {
        return Err(ApiErr::new(
            409,
            format!("\"{id}\" is installed outside Zinc's own style folder, so Zinc cannot remove it"),
        ));
    };
    // a parent that installed dependent styles still use stays
    let mut users: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&user_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".csl"))
            else {
                continue;
            };
            if stem.eq_ignore_ascii_case(id) {
                continue;
            }
            let depends = fs::read_to_string(&path)
                .ok()
                .and_then(|xml| parent_of(&xml))
                .is_some_and(|p| p.eq_ignore_ascii_case(id));
            if depends {
                users.push(stem.to_owned());
            }
        }
    }
    if !users.is_empty() {
        users.sort();
        let plural = users.len() != 1;
        let shown = users.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        return Err(ApiErr::new(
            409,
            format!(
                "\"{id}\" is the parent of installed style{} {shown}{}; remove {} first",
                if plural { "s" } else { "" },
                if users.len() > 3 { ", ..." } else { "" },
                if plural { "them" } else { "it" },
            ),
        ));
    }
    fs::remove_file(&file)
        .map_err(|e| ApiErr::new(500, format!("could not remove style \"{id}\": {e}")))?;
    Ok(json_response(200, &json!({ "id": id, "removed": true })))
}

fn style_xml_route(req: &ApiRequest, id: &str) -> Res<ApiResponse> {
    if !valid_style_id(id) {
        return Err(ApiErr::new(400, format!("invalid style id: {id}")));
    }
    // The XML the citation engines format with (a dependent style gives its parent's). A style
    // the app does not have is read through the preview download without installing it.
    let xml = match resolve_style_xml(id) {
        Some(xml) => xml,
        None if offline() => return Err(not_found_style(id)),
        None => fetch_repo_style_for_preview(id).map_err(|_| not_found_style(id))?,
    };
    if wants_raw_xml(req) {
        Ok(text_response(200, "application/xml; charset=utf-8", xml))
    } else {
        Ok(json_response(200, &json!({ "id": id, "xml": xml })))
    }
}

/// True when `xml` is the locale for `lang` itself or its language's main dialect, not the
/// US English the engine falls back to for a language it does not have.
fn locale_matches(lang: &str, xml: &str) -> bool {
    let Some(head) = tag_heads(xml, "locale").into_iter().next() else {
        return true;
    };
    let Some(found) = attr_of(head, "xml:lang") else {
        return true;
    };
    let primary = |tag: &str| tag.split('-').next().unwrap_or("").to_ascii_lowercase();
    primary(&found) == primary(lang)
}

fn locale_route(req: &ApiRequest, lang: &str) -> Res<ApiResponse> {
    let raw = wants_raw_xml(req);
    if !valid_locale_tag(lang) {
        return if raw {
            Err(ApiErr::new(400, format!("invalid locale: {lang}")))
        } else {
            Ok(json_response(
                200,
                &json!({ "lang": lang, "xml": Value::Null }),
            ))
        };
    }
    let xml = csl_locale_xml(lang);
    if !locale_matches(lang, &xml) {
        return if raw {
            Err(ApiErr::new(404, format!("locale \"{lang}\" not found")))
        } else {
            Ok(json_response(
                200,
                &json!({ "lang": lang, "xml": Value::Null }),
            ))
        };
    }
    if raw {
        Ok(text_response(200, "application/xml; charset=utf-8", xml))
    } else {
        Ok(json_response(200, &json!({ "lang": lang, "xml": xml })))
    }
}

// ------------------------------------------------------------------ items

struct ItemRow {
    key: String,
    item_type: String,
    parent_key: Option<String>,
    data: String,
    deleted: i64,
}

fn fetch_row(db: &dyn SqlBackend, key: &str) -> Result<Option<ItemRow>, CoreError> {
    let rows = db.query_rows(
        "SELECT key, item_type, parent_key, data, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let (Some(row_key), Some(data)) = (r.get_str("key"), r.get_str("data")) else {
        return Ok(None);
    };
    Ok(Some(ItemRow {
        key: row_key.to_owned(),
        item_type: r.get_str("item_type").unwrap_or("").to_owned(),
        parent_key: r.get_str("parent_key").map(str::to_owned),
        data: data.to_owned(),
        deleted: r.get_i64("deleted").unwrap_or(0),
    }))
}

/// Top-level item data for each key, in order. A child (attachment, note, annotation) resolves
/// to its parent; repeats, missing keys, standalone notes and trashed items are dropped. Each
/// item carries its key as `key` and `id` (what the formatter cites it by).
fn load_items(db: &dyn SqlBackend, keys: &[String]) -> Result<Vec<Value>, CoreError> {
    let mut out = Vec::with_capacity(keys.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(keys.len());
    for key in keys {
        if key.is_empty() {
            continue;
        }
        let mut current = fetch_row(db, key)?;
        for _ in 0..MAX_PARENT_HOPS {
            let Some(parent) = current
                .as_ref()
                .and_then(|r| r.parent_key.as_deref())
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
            else {
                break;
            };
            current = fetch_row(db, &parent)?;
        }
        let Some(row) = current else {
            continue;
        };
        if row.deleted != 0 || row.item_type == "note" || !seen.insert(row.key.clone()) {
            continue;
        }
        let Ok(Value::Object(mut data)) = serde_json::from_str::<Value>(&row.data) else {
            continue;
        };
        data.insert("key".to_owned(), Value::String(row.key.clone()));
        data.insert("id".to_owned(), Value::String(row.key));
        out.push(Value::Object(data));
    }
    Ok(out)
}

fn item_keys(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| i.get("key").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

// ------------------------------------------------------------------ format

fn rs_engine(engine: &str) -> CiteRuntimeEngine {
    if engine == "hayagriva" {
        CiteRuntimeEngine::Hayagriva
    } else {
        CiteRuntimeEngine::CiteprocRs
    }
}

/// Every cluster's text of a one-off document, in document order.
fn cluster_texts(update: zn_cite_runtime::CiteSessionUpdate) -> Vec<String> {
    match update.citations {
        Some(texts) => texts,
        None => {
            let mut changes = update.changes;
            changes.sort_by_key(|c| c.index);
            changes.into_iter().map(|c| c.text).collect()
        }
    }
}

/// One output (`html`, `text` or `rtf`) of `mode` for `items`.
///
/// RTF, and citeproc output without a locale, come straight from citeproc-rs (which formats
/// the style in its own default locale). Hayagriva, and citeproc with a locale, go through a
/// one-cluster document so the locale applies (Hayagriva always uses the style's own locale).
fn format_one(
    rt: &CiteRuntime,
    items: &[Value],
    style: &str,
    locale: &str,
    mode: &str,
    format: &str,
    engine: &str,
) -> Res<String> {
    if format == "rtf" || (engine == "citeproc" && locale.is_empty()) {
        return rt
            .format_items_citeproc_rs_for(style, items, mode, format, false)
            .map_err(|e| ApiErr::new(422, format!("{e:#}")));
    }
    let output = if format == "text" {
        CiteOutputFormat::Text
    } else {
        CiteOutputFormat::Html
    };
    let ids = item_keys(items);
    let clusters = [CiteCluster::from_ids("c1", &ids)];
    let key = CiteSessionKey::new("", style, Some(locale), output);
    let update = rt
        .format_document_once(
            &key,
            rs_engine(engine),
            items,
            &clusters,
            &[],
            mode == "bibliography",
        )
        .map_err(|e| ApiErr::new(422, format!("{e:#}")))?;
    let text = if mode == "citation" {
        cluster_texts(update).into_iter().next().unwrap_or_default()
    } else {
        update.bibliography.unwrap_or_default()
    };
    Ok(text.trim().to_owned())
}

fn format_route(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Option<ApiResponse>> {
    let body = body_json(req).ok_or_else(invalid_body)?;
    let obj = body.as_object();
    // The app's older request shape: the server's own route answers it.
    if let Some(o) = obj {
        if !o.contains_key("keys") && (o.contains_key("itemKeys") || o.contains_key("items")) {
            return Ok(None);
        }
    }
    let keys_err = || ApiErr::new(400, "keys must be an array of strings");
    let raw_keys = obj
        .and_then(|o| o.get("keys"))
        .and_then(Value::as_array)
        .ok_or_else(keys_err)?;
    let keys: Vec<String> = raw_keys
        .iter()
        .map(|k| k.as_str().map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or_else(keys_err)?;
    if keys.is_empty() {
        return Err(ApiErr::new(400, "keys must not be empty"));
    }
    if keys.len() > MAX_KEYS {
        return Err(ApiErr::new(
            400,
            format!("at most {MAX_KEYS} items per request"),
        ));
    }
    let settings = load_settings(&settings_file(ctx));
    let field = |name: &str| obj.and_then(|o| o.get(name)).filter(|v| !v.is_null());

    let mode = match field("mode") {
        None => "bibliography".to_owned(),
        Some(Value::String(s)) if MODES.contains(&s.as_str()) => s.clone(),
        Some(_) => {
            return Err(ApiErr::new(
                400,
                "mode must be 'bibliography' or 'citation'",
            ));
        }
    };
    let formats_err = || ApiErr::new(400, "format must be html, text or rtf");
    let formats: Vec<String> = match field("format") {
        None => vec!["html".to_owned()],
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .map(|f| f.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(formats_err)?,
        Some(_) => return Err(formats_err()),
    };
    if formats.is_empty() || formats.iter().any(|f| !FORMATS.contains(&f.as_str())) {
        return Err(formats_err());
    }
    // the engine is checked when it is present, even as null (the old route did)
    let engine = match obj.and_then(|o| o.get("engine")) {
        None => settings.engine.clone(),
        Some(Value::String(s)) if ENGINES.contains(&s.as_str()) => s.clone(),
        Some(_) => {
            return Err(ApiErr::new(400, "engine must be 'citeproc' or 'hayagriva'"));
        }
    };

    let items = load_items(ctx.db, &keys)?;
    if items.is_empty() {
        return Err(ApiErr::new(
            404,
            "none of the items exist (or they are notes / in the trash)",
        ));
    }

    let style = match field("style") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => settings.quick.style.clone(),
    };
    let locale = match field("locale") {
        None => settings.quick.locale.clone(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => return Err(ApiErr::new(400, format!("invalid locale: {other}"))),
    };
    if !valid_style_id(&style) {
        return Err(ApiErr::new(400, format!("invalid style id: {style}")));
    }
    let rt = ctx.ui_selection.cite_runtime();
    ensure_style(rt, &style)?;
    if !locale.is_empty() && !valid_locale_tag(&locale) {
        return Err(ApiErr::new(400, format!("invalid locale: {locale}")));
    }
    let summary = rt
        .style_summary(&style, Some(locale.as_str()))
        .map_err(|e| ApiErr::new(502, format!("{e:#}")))?;
    if mode == "bibliography" && !summary.has_bibliography {
        return Err(ApiErr::new(
            422,
            "this style does not define a bibliography",
        ));
    }

    let mut result = Map::new();
    result.insert("keys".to_owned(), json!(item_keys(&items)));
    let mut done: HashMap<&str, String> = HashMap::new();
    for f in &formats {
        let text = match done.get(f.as_str()) {
            Some(t) => t.clone(),
            None => {
                let t = format_one(rt, &items, &style, &locale, &mode, f, &engine)?;
                done.insert(f.as_str(), t.clone());
                t
            }
        };
        result.insert(f.clone(), Value::String(text));
    }
    Ok(Some(json_response(200, &Value::Object(result))))
}

// ------------------------------------------------------------------ preview

/// Built-in references, used when the library has nothing suitable to show.
fn sample_items() -> Vec<Value> {
    vec![
        json!({
            "key": "SAMPLE01", "id": "SAMPLE01",
            "itemType": "journalArticle",
            "title": "Enhanced recovery after surgery in liver transplantation",
            "creators": [
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
            ],
            "publicationTitle": "Journal of Transplant Medicine",
            "journalAbbreviation": "J Transplant Med",
            "volume": "38", "issue": "5", "pages": "123-130",
            "date": "2020-03-15", "DOI": "10.1000/xyz123"
        }),
        json!({
            "key": "SAMPLE02", "id": "SAMPLE02",
            "itemType": "book",
            "title": "Principles of Clinical Research",
            "creators": [{ "creatorType": "author", "firstName": "Maria", "lastName": "Garcia" }],
            "publisher": "Academic Press", "place": "London",
            "date": "2018", "edition": "3"
        }),
        json!({
            "key": "SAMPLE03", "id": "SAMPLE03",
            "itemType": "journalArticle",
            "title": "Citation practices across scientific disciplines",
            "creators": [
                { "creatorType": "author", "firstName": "Chen", "lastName": "Wei" },
                { "creatorType": "author", "firstName": "Robert", "lastName": "Miller" },
                { "creatorType": "author", "firstName": "Aisha", "lastName": "Khan" }
            ],
            "publicationTitle": "Scholarly Communication Review",
            "volume": "12", "issue": "2", "pages": "45-61",
            "date": "2022-06", "DOI": "10.1000/abc456"
        }),
    ]
}

const PREFERRED_TYPES: [&str; 6] = [
    "journalArticle",
    "book",
    "bookSection",
    "conferencePaper",
    "webpage",
    "report",
];

/// A few varied, well-filled library items to show a style on.
fn library_samples(db: &dyn SqlBackend) -> Vec<Value> {
    let Ok(rows) = db.query_rows(
        "SELECT key, data FROM items WHERE deleted = 0 AND parent_key IS NULL \
         AND item_type NOT IN ('note','attachment','annotation') ORDER BY rowid DESC LIMIT 120",
        &[],
    ) else {
        return Vec::new();
    };
    let mut good: Vec<Value> = Vec::new();
    for r in &rows {
        let (Some(key), Some(data)) = (r.get_str("key"), r.get_str("data")) else {
            continue;
        };
        let Ok(Value::Object(mut d)) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let has_title = d
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty());
        let has_creators = d
            .get("creators")
            .and_then(Value::as_array)
            .is_some_and(|c| !c.is_empty());
        let has_date = d
            .get("date")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty());
        if has_title && has_creators && has_date {
            d.insert("key".to_owned(), Value::String(key.to_owned()));
            d.insert("id".to_owned(), Value::String(key.to_owned()));
            good.push(Value::Object(d));
        }
    }
    let mut picked: Vec<usize> = Vec::new();
    for t in PREFERRED_TYPES {
        if let Some(i) = good.iter().enumerate().position(|(i, d)| {
            d.get("itemType").and_then(Value::as_str) == Some(t) && !picked.contains(&i)
        }) {
            picked.push(i);
        }
        if picked.len() == MAX_PREVIEW {
            break;
        }
    }
    for i in 0..good.len() {
        if picked.len() == MAX_PREVIEW {
            break;
        }
        if !picked.contains(&i) {
            picked.push(i);
        }
    }
    picked.into_iter().map(|i| good[i].clone()).collect()
}

fn preview_route(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<ApiResponse> {
    let id = req.query.get("id").map(String::as_str).unwrap_or("");
    if id.is_empty() {
        return Err(ApiErr::new(400, "id required"));
    }
    let settings = load_settings(&settings_file(ctx));
    let engine = match query_text(req, "engine") {
        None => settings.engine.clone(),
        Some(e) if ENGINES.contains(&e) => e.to_owned(),
        Some(_) => {
            return Err(ApiErr::new(400, "engine must be 'citeproc' or 'hayagriva'"));
        }
    };
    let keys: Vec<String> = req
        .query
        .get("items")
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
        .collect();
    if keys.len() > MAX_KEYS {
        return Err(ApiErr::new(400, format!("at most {MAX_KEYS} items")));
    }
    let mut items: Vec<Value> = if keys.is_empty() {
        Vec::new()
    } else {
        let mut loaded = load_items(ctx.db, &keys[..keys.len().min(50)])?;
        loaded.truncate(MAX_PREVIEW);
        loaded
    };
    let mut sample = false;
    if items.is_empty() {
        items = library_samples(ctx.db);
    }
    if items.is_empty() {
        items = sample_items();
        sample = true;
    }
    if !valid_style_id(id) {
        return Err(ApiErr::new(400, format!("invalid style id: {id}")));
    }
    let locale = query_text(req, "locale")
        .map(str::to_owned)
        .unwrap_or_else(|| settings.quick.locale.clone());
    if !locale.is_empty() && !valid_locale_tag(&locale) {
        return Err(ApiErr::new(400, format!("invalid locale: {locale}")));
    }

    // A style the app does not have is previewed from the repository without installing it.
    let rt = ctx.ui_selection.cite_runtime();
    let (style_arg, summary) = match rt.style_summary(id, Some(locale.as_str())) {
        Ok(summary) => (id.to_owned(), summary),
        Err(_) => {
            if offline() {
                return Err(not_found_style(id));
            }
            let xml = fetch_repo_style_for_preview(id).map_err(|m| download_error(id, &m))?;
            let summary = rt
                .style_summary(&xml, Some(locale.as_str()))
                .map_err(|e| ApiErr::new(502, format!("{e:#}")))?;
            (xml, summary)
        }
    };
    let installed = search_styles("", None)
        .iter()
        .any(|e| e.id.eq_ignore_ascii_case(id));

    // one citation per item, cited one after the other, so numbers count up and repeats behave
    let ids = item_keys(&items);
    let clusters: Vec<CiteCluster> = ids
        .iter()
        .enumerate()
        .map(|(i, key)| CiteCluster::from_ids(format!("pv{i}"), std::slice::from_ref(key)))
        .collect();
    let session = CiteSessionKey::new(
        "",
        &style_arg,
        Some(locale.as_str()),
        CiteOutputFormat::Html,
    );
    let update = rt
        .format_document_once(&session, rs_engine(&engine), &items, &clusters, &[], true)
        .map_err(|e| ApiErr::new(422, format!("{e:#}")))?;
    let bibliography = update.bibliography.clone().unwrap_or_default();
    let citations = cluster_texts(update);
    Ok(json_response(
        200,
        &json!({
            "id": id,
            "title": summary.title,
            "note": summary.class == "note",
            "installed": installed,
            "citations": citations,
            "bibliography": bibliography.trim(),
            "keys": ids,
            "sample": sample,
        }),
    ))
}

#[cfg(test)]
fn seed_repo_index_for_tests() {
    let entries = vec![RepoStyleEntry {
        id: "obscure-journal".to_owned(),
        title: "Journal of Obscure Studies".to_owned(),
        format: "author-date".to_owned(),
        fields: vec!["medicine".to_owned()],
        updated: Some("2020-01-01".to_owned()),
        installed: false,
    }];
    *REPO_INDEX.lock().unwrap_or_else(|e| e.into_inner()) = Some(RepoIndex {
        at: Instant::now(),
        ttl: REPO_INDEX_REUSE,
        state: "fresh",
        entries: Arc::new(entries),
        dependent: Arc::new(["obscure-journal".to_owned()].into_iter().collect()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_routes::test_support::TestServer;
    use std::sync::{MutexGuard, Once};

    static ISOLATE: Once = Once::new();
    static STYLES_LOCK: Mutex<()> = Mutex::new(());

    /// Points the style folder, the config folder and the repository index file at one
    /// throw-away folder for the whole test process, so no test reads or writes the user's real
    /// styles. Set once and never removed, since environment variables are process-wide and
    /// tests run in parallel.
    fn isolate() -> PathBuf {
        let root = std::env::temp_dir().join(format!("zn-cite-routes-{}", std::process::id()));
        ISOLATE.call_once(|| {
            let styles = root.join("styles");
            fs::create_dir_all(&styles).expect("create styles folder");
            // SAFETY: runs once, before this module's tests start a server or read these
            // variables; nothing else changes them.
            unsafe {
                std::env::set_var("ZN_CONFIG_DIR", &root);
                std::env::set_var("ZN_STYLES_DIR", &styles);
                std::env::set_var("ZN_STYLES_INDEX_PATH", root.join("styles-index.json"));
            }
        });
        root
    }

    /// `isolate()`, plus exclusive use of the style folder for a test that adds or removes
    /// styles or counts them.
    fn styles_exclusive() -> (PathBuf, MutexGuard<'static, ()>) {
        let root = isolate();
        (root, STYLES_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn make_item(srv: &TestServer, data: Value) -> String {
        let res = srv.post("/api/items", &json!({ "data": data }));
        assert_eq!(res.status, 201, "{}", res.text());
        res.json()["data"]["key"]
            .as_str()
            .expect("item key")
            .to_owned()
    }

    fn article(srv: &TestServer) -> String {
        make_item(
            srv,
            json!({
                "itemType": "journalArticle",
                "title": "Zebra migration across the savanna",
                "creators": [{ "creatorType": "author", "firstName": "Stephen", "lastName": "Hawking" }],
                "publicationTitle": "Journal of Plains",
                "volume": "12", "issue": "3", "pages": "100-110",
                "date": "2020"
            }),
        )
    }

    fn rec(id: &str, title: &str, installed: bool) -> Rec {
        Rec {
            id: id.to_owned(),
            title: title.to_owned(),
            short: None,
            format: Some("author-date".to_owned()),
            fields: Vec::new(),
            updated: None,
            dependent: false,
            installed,
            bundled: installed,
            removable: false,
            default_locale: None,
        }
    }

    fn query(q: &str) -> Query {
        Query {
            q: q.to_owned(),
            format: None,
            field: None,
            installed: false,
            quick: false,
            limit: 50,
            offset: 0,
        }
    }

    #[test]
    fn settings_merge_is_strict_for_puts_and_forgiving_for_the_file() {
        let base = default_settings();
        let strict = |v: Value| merge_settings(&base, Some(&v), true).map(|s| s.engine);
        let msg = |r: Res<String>| match r {
            Ok(_) => String::new(),
            Err(ApiErr(res)) => String::from_utf8_lossy(&res.body).into_owned(),
        };
        assert!(msg(strict(json!({ "foo": 1 }))).contains("expected {quickCopy?"));
        assert!(msg(strict(json!({ "engine": "x" }))).contains("invalid engine"));
        assert!(
            msg(strict(json!({ "quickCopy": { "mode": "x" } }))).contains("invalid quickCopy.mode")
        );
        assert!(msg(strict(json!({ "quickCopy": { "locale": "EN" } })))
            .contains("invalid quickCopy.locale"));
        assert_eq!(strict(json!({})).ok().as_deref(), Some("citeproc"));
        assert_eq!(
            strict(json!({ "engine": "hayagriva" })).ok().as_deref(),
            Some("hayagriva")
        );

        let lenient = merge_settings(
            &base,
            Some(&json!({ "engine": "x", "quickCopy": { "style": "apa", "format": "pdf", "locale": "en-GB" } })),
            false,
        )
        .ok()
        .expect("lenient merge");
        assert_eq!(lenient.engine, "citeproc");
        assert_eq!(lenient.quick.style, "apa");
        assert_eq!(lenient.quick.locale, "en-GB");
        assert_eq!(lenient.quick.format, "html");
    }

    #[test]
    fn search_ranks_exact_before_prefix_and_defaults_first() {
        let recs = vec![
            rec("zzz-vancouver-variant", "Vancouver Variant", true),
            rec("vancouver", "Vancouver", true),
            rec(
                "apa",
                "American Psychological Association 7th edition",
                true,
            ),
            rec("obscure", "Journal of Obscure Studies", false),
        ];
        let (page, total) = search(&recs, &query("vancouver"));
        assert_eq!(total, 2);
        assert_eq!(page[0].id, "vancouver");

        // an empty search lists the installed defaults first, then the rest
        let (page, total) = search(&recs, &query(""));
        assert_eq!(total, 4);
        assert_eq!(page[0].id, "vancouver");
        assert_eq!(page[1].id, "apa");
        assert_eq!(page[3].id, "obscure");

        // several words match across title and id
        let (page, _) = search(&recs, &query("psychological association"));
        assert_eq!(page[0].id, "apa");

        let mut q = query("");
        q.limit = 1;
        q.offset = 1;
        let (page, total) = search(&recs, &q);
        assert_eq!((page.len(), total, page[0].id.as_str()), (1, 4, "apa"));
    }

    #[test]
    fn dependent_styles_name_their_parent() {
        let xml = r#"<style><info><title>Dep</title>
            <link href="http://www.zotero.org/styles/vancouver-dep" rel="self"/>
            <link href="http://www.zotero.org/styles/vancouver/" rel="independent-parent"/>
            <category field="medicine"/><updated>2020-01-01T00:00:00+00:00</updated></info></style>"#;
        assert_eq!(parent_of(xml).as_deref(), Some("vancouver"));
        assert_eq!(
            tag_text(xml, "updated").as_deref(),
            Some("2020-01-01T00:00:00+00:00")
        );
        assert_eq!(
            tag_heads(xml, "category")
                .into_iter()
                .filter_map(|h| attr_of(h, "field"))
                .collect::<Vec<_>>(),
            vec!["medicine".to_owned()]
        );
        assert_eq!(
            parent_of("<style><info><title>x</title></info></style>"),
            None
        );
    }

    #[test]
    fn style_list_has_the_old_shape_and_headers() {
        let (_root, _styles) = styles_exclusive();
        seed_repo_index_for_tests();
        let srv = TestServer::start("cite-list");
        let res = srv.get("/api/cite/styles");
        assert_eq!(res.status, 200, "{}", res.text());
        let list = res.json();
        let list = list.as_array().expect("array of styles");
        assert!(list.len() >= 35, "got {}", list.len());
        let total: usize = res
            .header("x-total")
            .expect("X-Total")
            .parse()
            .expect("number");
        assert!(total >= list.len());
        // a plain list is answered from the built-in and installed styles, no index involved
        assert_eq!(res.header("x-styles-index"), Some("none"));
        assert!(list.iter().all(|s| s["id"] != json!("obscure-journal")));
        assert_eq!(list[0]["id"], json!("vancouver"));
        assert_eq!(list[0]["installed"], json!(true));
        assert_eq!(list[0]["bundled"], json!(true));
        assert_eq!(list[0]["removable"], json!(false));
        assert_eq!(list[0]["dependent"], json!(false));
        assert!(list[0]["title"].as_str().is_some_and(|t| !t.is_empty()));

        // a repository-only style
        let hit = srv.get("/api/cite/styles?q=obscure");
        assert_eq!(hit.header("x-styles-index"), Some("fresh"));
        let hit = hit.json();
        assert_eq!(hit[0]["id"], json!("obscure-journal"));
        assert_eq!(hit[0]["installed"], json!(false));
        assert_eq!(hit[0]["dependent"], json!(true));
        assert_eq!(hit[0]["format"], json!("author-date"));
        assert_eq!(hit[0]["fields"], json!(["medicine"]));
        assert!(hit[0].get("bundled").is_none());

        // filters
        let by_field = srv.get("/api/cite/styles?field=medicine").json();
        let by_field = by_field.as_array().expect("array");
        assert!(by_field.iter().any(|s| s["id"] == json!("obscure-journal")));
        assert!(by_field
            .iter()
            .all(|s| s["fields"].as_array().is_some_and(|f| f.contains(&json!("medicine")))));
        let installed = srv.get("/api/cite/styles?installed=1&q=apa").json();
        assert_eq!(installed[0]["id"], json!("apa"));
        assert!(installed
            .as_array()
            .expect("array")
            .iter()
            .all(|s| s["installed"] == json!(true)));
        let quick = srv.get("/api/cite/styles?quick=1").json();
        assert_eq!(quick[0]["id"], json!("vancouver"));
        assert!(quick
            .as_array()
            .expect("array")
            .iter()
            .any(|s| s["id"] == json!("apa")));

        // paging: the total counts matches before limit and offset
        let page = srv.get("/api/cite/styles?limit=2&offset=1");
        assert_eq!(page.json().as_array().map(Vec::len), Some(2));
        assert_eq!(
            page.header("x-total").and_then(|t| t.parse::<usize>().ok()),
            Some(total)
        );
        assert_eq!(page.json()[0]["id"], json!("apa"));
    }

    #[test]
    fn a_style_in_the_style_folder_is_listed_formatted_and_removable() {
        let (root, _styles) = styles_exclusive();
        seed_repo_index_for_tests();
        let dir = root.join("styles");
        let custom = |id: &str, title: &str, body: &str| {
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
                 <style xmlns=\"http://purl.org/net/xbiblio/csl\" class=\"in-text\" version=\"1.0\" default-locale=\"en-US\">\n\
                 <info><title>{title}</title><title-short>ZNT</title-short>\
                 <id>http://www.zotero.org/styles/{id}</id>\
                 <link href=\"http://www.zotero.org/styles/{id}\" rel=\"self\"/>\
                 <category field=\"zntest\"/><updated>2020-01-01T00:00:00+00:00</updated></info>\n\
                 {body}</style>"
            );
            fs::write(dir.join(format!("{id}.csl")), xml).expect("write style");
        };
        custom(
            "zn-test-parent",
            "ZN Test Parent Style",
            "<citation><layout><text variable=\"title\"/></layout></citation>\
             <bibliography><layout><text variable=\"title\"/></layout></bibliography>",
        );
        let srv = TestServer::start("cite-custom");

        let listed = srv.get("/api/cite/styles?q=zn-test-parent").json();
        assert_eq!(listed[0]["id"], json!("zn-test-parent"), "{listed}");
        assert_eq!(listed[0]["title"], json!("ZN Test Parent Style"));
        assert_eq!(listed[0]["titleShort"], json!("ZNT"));
        assert_eq!(listed[0]["fields"], json!(["zntest"]));
        assert_eq!(listed[0]["installed"], json!(true));
        assert_eq!(listed[0]["removable"], json!(true));
        assert!(listed[0].get("bundled").is_none());
        // the field filter reaches it too
        let by_field = srv.get("/api/cite/styles?field=zntest").json();
        assert_eq!(by_field[0]["id"], json!("zn-test-parent"));

        let xml = srv.get("/api/cite/styles/zn-test-parent").json();
        assert!(xml["xml"].as_str().is_some_and(|x| x.contains("ZN Test Parent Style")));

        let key = article(&srv);
        let formatted = srv
            .post(
                "/api/cite/format",
                &json!({ "keys": [key], "style": "zn-test-parent", "format": "text" }),
            )
            .json();
        assert!(
            formatted["text"].as_str().is_some_and(|t| t.contains("Zebra migration")),
            "{formatted}"
        );

        // a style other installed styles point to stays until they are gone
        fs::write(
            dir.join("zn-test-dep.csl"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <style xmlns=\"http://purl.org/net/xbiblio/csl\" class=\"in-text\" version=\"1.0\">\
             <info><title>ZN Test Dependent</title><id>http://www.zotero.org/styles/zn-test-dep</id>\
             <link href=\"http://www.zotero.org/styles/zn-test-dep\" rel=\"self\"/>\
             <link href=\"http://www.zotero.org/styles/zn-test-parent\" rel=\"independent-parent\"/>\
             <updated>2020-01-01T00:00:00+00:00</updated></info></style>",
        )
        .expect("write dependent style");
        let blocked = srv.call("DELETE", "/api/cite/styles/zn-test-parent", None);
        assert_eq!(blocked.status, 409, "{}", blocked.text());
        assert!(blocked.json()["error"].as_str().is_some_and(|e| e.contains("zn-test-dep")));
        assert!(dir.join("zn-test-parent.csl").is_file());

        let removed = srv.call("DELETE", "/api/cite/styles/zn-test-dep", None);
        assert_eq!(removed.status, 200, "{}", removed.text());
        assert_eq!(removed.json(), json!({ "id": "zn-test-dep", "removed": true }));
        assert!(!dir.join("zn-test-dep.csl").exists());
        let removed = srv.call("DELETE", "/api/cite/styles/zn-test-parent", None);
        assert_eq!(removed.status, 200, "{}", removed.text());
        assert!(!dir.join("zn-test-parent.csl").exists());
        assert_eq!(srv.call("DELETE", "/api/cite/styles/zn-test-parent", None).status, 404);
    }

    #[test]
    fn style_xml_is_json_by_default_and_raw_on_request() {
        isolate();
        let srv = TestServer::start("cite-style-xml");
        let res = srv.get("/api/cite/styles/apa");
        assert_eq!(res.status, 200, "{}", res.text());
        let body = res.json();
        assert_eq!(body["id"], json!("apa"));
        assert!(body["xml"].as_str().is_some_and(|x| x.contains("<style")));

        let raw = srv.call_raw(
            "GET",
            "/api/cite/styles/apa",
            None,
            &[("Accept", "application/xml")],
        );
        assert_eq!(raw.status, 200);
        assert!(raw
            .header("content-type")
            .is_some_and(|c| c.starts_with("application/xml")));
        assert!(raw.text().contains("<style"));
        let raw = srv.get("/api/cite/styles/apa?raw=1");
        assert!(raw
            .header("content-type")
            .is_some_and(|c| c.starts_with("application/xml")));

        let bad = srv.get("/api/cite/styles/bad%20id");
        assert_eq!(bad.status, 400);
        assert_eq!(bad.json()["error"], json!("invalid style id: bad id"));
    }

    #[test]
    fn locales_answer_lang_and_xml() {
        isolate();
        let srv = TestServer::start("cite-locales");
        let en = srv.get("/api/cite/locales/en-US").json();
        assert_eq!(en["lang"], json!("en-US"));
        assert!(en["xml"].as_str().is_some_and(|x| x.contains("<locale")));

        let raw = srv.call_raw(
            "GET",
            "/api/cite/locales/fr-FR",
            None,
            &[("Accept", "application/xml")],
        );
        assert_eq!(raw.status, 200);
        assert!(raw
            .header("content-type")
            .is_some_and(|c| c.starts_with("application/xml")));
        assert!(raw.text().contains("xml:lang=\"fr-FR\""));

        // a language the app has no file for, and a malformed tag, have no XML
        for lang in ["zz-ZZ", "not_a_locale"] {
            let res = srv.get(&format!("/api/cite/locales/{lang}"));
            assert_eq!(res.status, 200, "{lang}");
            assert_eq!(res.json(), json!({ "lang": lang, "xml": null }), "{lang}");
        }
        assert_eq!(
            srv.call("POST", "/api/cite/locales/en-US", None).status,
            405
        );
    }

    #[test]
    fn format_returns_the_requested_outputs_for_a_created_item() {
        isolate();
        let srv = TestServer::start("cite-format");
        let key = article(&srv);

        let html = srv.post(
            "/api/cite/format",
            &json!({ "keys": [key], "format": "html" }),
        );
        assert_eq!(html.status, 200, "{}", html.text());
        let html = html.json();
        assert_eq!(html["keys"], json!([key]));
        assert!(
            html["html"]
                .as_str()
                .is_some_and(|h| h.contains("csl-entry")),
            "{html}"
        );
        assert!(html.get("text").is_none() && html.get("rtf").is_none());

        // html is the default format
        let default = srv
            .post("/api/cite/format", &json!({ "keys": [key] }))
            .json();
        assert!(default.get("html").is_some());

        let multi = srv
            .post(
                "/api/cite/format",
                &json!({ "keys": [key, key], "style": "apa", "format": ["text", "rtf"] }),
            )
            .json();
        assert_eq!(
            multi["keys"],
            json!([key]),
            "repeated keys are formatted once"
        );
        assert!(
            multi["text"]
                .as_str()
                .is_some_and(|t| t.contains("Hawking")),
            "{multi}"
        );
        assert!(
            multi["rtf"]
                .as_str()
                .is_some_and(|r| r.starts_with("{\\rtf")),
            "{multi}"
        );
        assert!(multi.get("html").is_none());

        let citation = srv
            .post(
                "/api/cite/format",
                &json!({ "keys": [key], "style": "apa", "mode": "citation", "format": "text" }),
            )
            .json();
        let text = citation["text"].as_str().expect("citation text");
        assert!(text.contains("Hawking") && text.contains("2020"), "{text}");

        let hayagriva = srv
            .post(
                "/api/cite/format",
                &json!({ "keys": [key], "style": "apa", "engine": "hayagriva", "format": "text" }),
            )
            .json();
        assert!(
            hayagriva["text"]
                .as_str()
                .is_some_and(|t| t.contains("Hawking")),
            "{hayagriva}"
        );

        let locale = srv
            .post(
                "/api/cite/format",
                &json!({ "keys": [key], "style": "apa", "locale": "de-DE", "format": "text" }),
            )
            .json();
        assert!(
            locale["text"]
                .as_str()
                .is_some_and(|t| t.contains("Hawking")),
            "{locale}"
        );
    }

    #[test]
    fn format_errors_match_the_old_route() {
        isolate();
        let srv = TestServer::start("cite-format-errors");
        let error = |body: Value| {
            let res = srv.post("/api/cite/format", &body);
            (
                res.status,
                res.json()["error"].as_str().unwrap_or("").to_owned(),
            )
        };
        assert_eq!(
            error(json!({})),
            (400, "keys must be an array of strings".into())
        );
        assert_eq!(
            error(json!({ "keys": "x" })),
            (400, "keys must be an array of strings".into())
        );
        assert_eq!(
            error(json!({ "keys": [1] })),
            (400, "keys must be an array of strings".into())
        );
        assert_eq!(
            error(json!({ "keys": [] })),
            (400, "keys must not be empty".into())
        );
        let many: Vec<String> = (0..5001).map(|i| format!("K{i:07}")).collect();
        assert_eq!(
            error(json!({ "keys": many })),
            (400, "at most 5000 items per request".into())
        );
        assert_eq!(
            error(json!({ "keys": ["ABCD2345"], "mode": "nope" })),
            (400, "mode must be 'bibliography' or 'citation'".into())
        );
        assert_eq!(
            error(json!({ "keys": ["ABCD2345"], "format": "pdf" })),
            (400, "format must be html, text or rtf".into())
        );
        assert_eq!(
            error(json!({ "keys": ["ABCD2345"], "format": [] })),
            (400, "format must be html, text or rtf".into())
        );
        assert_eq!(
            error(json!({ "keys": ["ABCD2345"], "engine": "nope" })),
            (400, "engine must be 'citeproc' or 'hayagriva'".into())
        );
        assert_eq!(
            error(json!({ "keys": ["ABCD2345"] })),
            (
                404,
                "none of the items exist (or they are notes / in the trash)".into()
            )
        );

        let note = make_item(&srv, json!({ "itemType": "note", "note": "<p>hello</p>" }));
        assert_eq!(
            error(json!({ "keys": [note] })),
            (
                404,
                "none of the items exist (or they are notes / in the trash)".into()
            )
        );

        let key = article(&srv);
        assert_eq!(
            error(json!({ "keys": [key], "locale": "EN_us" })),
            (400, "invalid locale: EN_us".into())
        );
        assert_eq!(
            error(json!({ "keys": [key], "style": "../etc/passwd" })),
            (400, "invalid style id: ../etc/passwd".into())
        );

        let not_json = srv.call_raw("POST", "/api/cite/format", Some(b"not json".to_vec()), &[]);
        assert_eq!(not_json.status, 400);
        assert_eq!(not_json.json()["error"], json!("invalid JSON body"));
        assert_eq!(srv.get("/api/cite/format").status, 405);
    }

    #[test]
    fn format_leaves_the_older_request_shape_to_the_servers_own_route() {
        isolate();
        let srv = TestServer::start("cite-format-legacy");
        let key = article(&srv);
        let res = srv.post(
            "/api/cite/format",
            &json!({ "itemKeys": [key], "style": "apa", "format": "text" }),
        );
        assert_eq!(res.status, 200, "{}", res.text());
        let body = res.json();
        assert!(
            body["bibliography"]
                .as_str()
                .is_some_and(|b| b.contains("Hawking")),
            "{body}"
        );
        assert!(body.get("citation").is_some());
    }

    #[test]
    fn settings_round_trip_and_validation() {
        isolate();
        let srv = TestServer::start("cite-settings");
        let defaults = srv.get("/api/cite/settings").json();
        assert_eq!(
            defaults,
            json!({
                "quickCopy": { "style": "vancouver", "locale": "", "mode": "bibliography", "format": "html" },
                "engine": "citeproc",
                "hayagrivaAvailable": true
            })
        );

        let put = srv.call(
            "PUT",
            "/api/cite/settings",
            Some(&json!({ "quickCopy": { "style": "apa", "locale": "en-GB", "mode": "citation", "format": "text" }, "engine": "hayagriva" })),
        );
        assert_eq!(put.status, 200, "{}", put.text());
        let expected = json!({
            "quickCopy": { "style": "apa", "locale": "en-GB", "mode": "citation", "format": "text" },
            "engine": "hayagriva",
            "hayagrivaAvailable": true
        });
        assert_eq!(put.json(), expected);
        assert_eq!(srv.get("/api/cite/settings").json(), expected);
        assert!(srv.dir.join("cite-settings.json").is_file());

        // a partial patch keeps the rest
        let partial = srv
            .call(
                "PUT",
                "/api/cite/settings",
                Some(&json!({ "quickCopy": { "locale": "" } })),
            )
            .json();
        assert_eq!(partial["quickCopy"]["style"], json!("apa"));
        assert_eq!(partial["quickCopy"]["locale"], json!(""));
        assert_eq!(partial["engine"], json!("hayagriva"));

        let error = |body: Value| {
            let res = srv.call("PUT", "/api/cite/settings", Some(&body));
            (
                res.status,
                res.json()["error"].as_str().unwrap_or("").to_owned(),
            )
        };
        assert_eq!(
            error(json!({ "engine": "x" })),
            (400, "invalid engine".into())
        );
        assert_eq!(
            error(json!({ "quickCopy": { "style": "bad style!" } })),
            (400, "invalid quickCopy.style".into())
        );
        assert_eq!(
            error(json!({ "quickCopy": { "format": "pdf" } })),
            (400, "invalid quickCopy.format".into())
        );
        assert_eq!(
            error(json!({ "foo": 1 })),
            (
                400,
                "expected {quickCopy?: {...}, engine?: 'citeproc' | 'hayagriva'}".into()
            )
        );
        // nothing from the rejected requests was kept
        assert_eq!(
            srv.get("/api/cite/settings").json()["quickCopy"]["style"],
            json!("apa")
        );
        assert_eq!(srv.call("DELETE", "/api/cite/settings", None).status, 405);
    }

    #[test]
    fn removing_styles_refuses_the_quick_copy_style_and_built_ins() {
        let (_root, _styles) = styles_exclusive();
        let srv = TestServer::start("cite-remove");
        // vancouver is the Quick Copy style until settings say otherwise
        let quick = srv.call("DELETE", "/api/cite/styles/vancouver", None);
        assert_eq!(quick.status, 409);
        assert!(quick.json()["error"]
            .as_str()
            .is_some_and(|e| e.contains("Quick Copy style")));

        let built_in = srv.call("DELETE", "/api/cite/styles/apa", None);
        assert_eq!(built_in.status, 409);
        assert!(built_in.json()["error"]
            .as_str()
            .is_some_and(|e| e.contains("built-in")));

        // once another style is the Quick Copy style, vancouver is still built in
        srv.call(
            "PUT",
            "/api/cite/settings",
            Some(&json!({ "quickCopy": { "style": "apa" } })),
        );
        assert_eq!(srv.call("DELETE", "/api/cite/styles/apa", None).status, 409);
        assert_eq!(
            srv.call("DELETE", "/api/cite/styles/vancouver", None)
                .status,
            409
        );

        assert_eq!(
            srv.call("DELETE", "/api/cite/styles/no-such-style-here", None)
                .status,
            404
        );
        assert_eq!(
            srv.call("DELETE", "/api/cite/styles/bad%20id", None).status,
            400
        );
        assert_eq!(srv.call("POST", "/api/cite/styles/apa", None).status, 405);
        assert_eq!(srv.call("PUT", "/api/cite/styles", None).status, 405);
    }

    #[test]
    fn installing_a_built_in_style_needs_no_download() {
        isolate();
        let srv = TestServer::start("cite-install");
        for path in ["/api/cite/styles/install", "/api/cite/styles"] {
            let res = srv.post(path, &json!({ "id": "apa" }));
            assert_eq!(res.status, 200, "{path}: {}", res.text());
            let info = res.json();
            assert_eq!(info["id"], json!("apa"));
            assert_eq!(info["installed"], json!(true));
            assert_eq!(info["bundled"], json!(true));
            assert_eq!(info["removable"], json!(false));
            assert_eq!(info["title"], json!("APA Style 7th edition"));
        }
        let missing = srv.post("/api/cite/styles/install", &json!({}));
        assert_eq!(
            (missing.status, missing.json()["error"].clone()),
            (400, json!("id required"))
        );
        let bad = srv.post("/api/cite/styles/install", &json!({ "id": "../x" }));
        assert_eq!(
            (bad.status, bad.json()["error"].clone()),
            (400, json!("invalid style id: ../x"))
        );
        assert_eq!(srv.get("/api/cite/styles/install").status, 405);
    }

    #[test]
    fn preview_uses_samples_for_an_empty_library_and_library_items_when_named() {
        isolate();
        let srv = TestServer::start("cite-preview");
        let missing = srv.get("/api/cite/styles/preview");
        assert_eq!(
            (missing.status, missing.json()["error"].clone()),
            (400, json!("id required"))
        );
        assert_eq!(
            srv.get("/api/cite/styles/preview?id=apa&engine=nope")
                .status,
            400
        );

        let sample = srv.get("/api/cite/styles/preview?id=apa");
        assert_eq!(sample.status, 200, "{}", sample.text());
        let sample = sample.json();
        assert_eq!(sample["id"], json!("apa"));
        assert_eq!(sample["sample"], json!(true));
        assert_eq!(sample["note"], json!(false));
        assert_eq!(sample["installed"], json!(true));
        assert_eq!(sample["title"], json!("APA Style 7th edition"));
        assert_eq!(sample["keys"], json!(["SAMPLE01", "SAMPLE02", "SAMPLE03"]));
        assert_eq!(sample["citations"].as_array().map(Vec::len), Some(3));
        assert!(
            sample["citations"][0]
                .as_str()
                .is_some_and(|c| c.contains("Smith")),
            "{sample}"
        );
        assert!(
            sample["bibliography"]
                .as_str()
                .is_some_and(|b| b.contains("Smith")),
            "{sample}"
        );

        let key = article(&srv);
        let own = srv
            .get(&format!(
                "/api/cite/styles/preview?id=vancouver&items={key}"
            ))
            .json();
        assert_eq!(own["keys"], json!([key]));
        assert_eq!(own["sample"], json!(false));
        assert_eq!(own["citations"].as_array().map(Vec::len), Some(1));

        // without `items`, a well-filled library item is shown instead of the samples
        let auto = srv.get("/api/cite/styles/preview?id=apa").json();
        assert_eq!(auto["keys"], json!([key]));
        assert_eq!(auto["sample"], json!(false));

        assert_eq!(srv.post("/api/cite/styles/preview", &json!({})).status, 405);
    }
}
