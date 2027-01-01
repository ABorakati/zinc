//! `/connector/*` endpoints, after Zotero 7's `server_connector.js` + `saveSession.js` (`core/src/connector/handlers.ts`).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::additems::api::AddFileEnv;
use crate::connector::attachments::{resolve_storage_context, store_web_attachment_with, StoreOpts};
use crate::connector::items::{convert_tags, resolve_iso_now, save_translated_item_at, val_to_str};
use crate::connector::proxy::{proxy_from, to_proper};
use crate::connector::session::{SaveSession, SessionAction, SessionManager};
use crate::connector::state::{current_epoch_ms, ConnectorState};
use crate::connector::targets::{
    resolve_target, save_target, selected_collection_response, ResolvedTarget, SaveTarget,
};
use crate::references::ids::item_doi;
use crate::references::sources::decode_page;
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::header;
use zn_base::traits::{Clock, FsBackend, HttpBackend, HttpRequest, SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_base::util::netguard::ParsedUrl;
use zn_base::util::platform_dirs::join_path;
use zn_db::db::items::{create_item, get_item_detail, CreateItemOptions};
use zn_db::files::replace::decode_base64;
use zn_db::db::libraries::{get_library, library_of_item};
use zn_db::files::storage::{effective_base_dir, own_storage_dir, path_dirname, FilesConfig, StorageView};
use zn_io::bibtex::parse_bibtex_json;
use zn_io::csljson::parse_csl_json;
use zn_io::csv::parse_csv_json;
use zn_io::decode::{decode_text, decode_windows_1252};
use zn_io::detect::detect_format;
use zn_io::endnote::parse_endnote_xml_json;
use zn_io::enw::parse_enw_json;
use zn_io::pubmed::parse_nbib_json;
use zn_io::ris::parse_ris_json;
use zn_search::search::fts::index_item;

pub const CONNECTOR_API_VERSION: u32 = 3;

pub type FindFullTextFn<'a> = dyn Fn(&dyn SqlBackend, &str) -> CoreResult<Option<String>> + 'a;
pub type RecognizeFn<'a> = dyn Fn(&dyn SqlBackend, &str) -> CoreResult<()> + 'a;

pub struct ConnectorCtx<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub http: &'a dyn HttpBackend,
    pub state: &'a ConnectorState,
    pub sessions: &'a SessionManager,
    pub db_file: Option<&'a str>,
    pub storage_cfg: Option<&'a StorageView>,
    pub files_cfg: Option<&'a FilesConfig>,
    pub zotero_base: Option<&'a str>,
    pub styles_dir: Option<&'a str>,
    pub clock: Option<&'a dyn Clock>,
    pub extra_integration_origins: Option<&'a str>,
    pub find_full_text: Option<&'a FindFullTextFn<'a>>,
    pub recognize: Option<&'a RecognizeFn<'a>>,
}

/// Default no-op `HttpBackend` for contexts without outbound network access.
pub struct DisabledHttpBackend;

impl HttpBackend for DisabledHttpBackend {
    fn send(&self, _req: HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
        Err(CoreError::Unsupported(
            "outbound HTTP backend not configured".into(),
        ))
    }
}

// ---------------------------------------------------------------- response & query helpers

fn reply(status: u16, content_type: Option<&str>, body: Option<&str>) -> ApiResponse {
    let mut headers = BTreeMap::new();
    if let Some(ct) = content_type {
        headers.insert("content-type".to_owned(), ct.to_owned());
    }
    let bytes = if status == 204 || status == 304 {
        Vec::new()
    } else {
        body.unwrap_or("").as_bytes().to_vec()
    };
    ApiResponse {
        status,
        headers,
        body: bytes,
    }
}

fn error_reply(status: u16, error: &str) -> ApiResponse {
    let body = serde_json::to_string(&json!({ "error": error })).unwrap_or_else(|_| "{}".into());
    reply(status, Some("application/json"), Some(&body))
}

fn json_reply<T: serde::Serialize>(status: u16, body: &T) -> ApiResponse {
    let s = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    reply(status, Some("application/json"), Some(&s))
}

/// SQLite refused the write because another process holds the library.
pub fn is_busy_error(err: &CoreError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("sqlite_busy")
        || msg.contains("sqlite_locked")
        || msg.contains("database is locked")
}

fn failure(err: &CoreError) -> ApiResponse {
    if is_busy_error(err) {
        error_reply(
            503,
            "The Zinc library is busy (another program is writing to it). Try again in a moment.",
        )
    } else {
        reply(500, None, None)
    }
}

fn media_type(req: &ApiRequest) -> String {
    header(req, "content-type")
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn decode_query_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(req: &ApiRequest, key: &str) -> Option<String> {
    if let Some(v) = req.query.get(key) {
        return Some(v.clone());
    }
    let (_, qs) = req.path.split_once('?')?;
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_query_component(k) == key {
            return Some(decode_query_component(v));
        }
    }
    None
}

fn pathname_of(req: &ApiRequest) -> &str {
    req.path.split('?').next().unwrap_or(&req.path)
}

fn read_json_map(req: &ApiRequest) -> Result<Map<String, Value>, ApiResponse> {
    let bytes = req.body.as_deref().unwrap_or(&[]);
    let text = String::from_utf8_lossy(bytes);
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Ok(Map::new()),
        Err(_) => Err(reply(400, Some("text/plain"), Some("Invalid JSON\n"))),
    }
}

// ---------------------------------------------------------------- RFC 2047 decoding

fn decode_charset(charset: &str, bytes: &[u8]) -> Option<String> {
    match charset.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" => String::from_utf8(bytes.to_vec()).ok(),
        "us-ascii" | "ascii" => {
            if bytes.iter().all(|&b| b < 0x80) {
                String::from_utf8(bytes.to_vec()).ok()
            } else {
                None
            }
        }
        "iso-8859-1" | "iso_8859-1" | "latin1" | "latin-1" => {
            Some(bytes.iter().map(|&b| b as char).collect())
        }
        "windows-1252" | "cp1252" => Some(decode_windows_1252(bytes)),
        _ => None,
    }
}

fn decode_q_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '_' {
            bytes.push(b' ');
            i += 1;
        } else if ch == '=' && i + 2 < chars.len() {
            if let (Some(hi), Some(lo)) = (chars[i + 1].to_digit(16), chars[i + 2].to_digit(16)) {
                bytes.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
            bytes.push((ch as u32 & 0xff) as u8);
            i += 1;
        } else {
            bytes.push((ch as u32 & 0xff) as u8);
            i += 1;
        }
    }
    bytes
}

/// RFC 2047 encoded words in header values (`"=?UTF-8?Q?...?="`).
pub fn decode_rfc2047(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pos = 0;
    while let Some(rel) = value[pos..].find("=?") {
        let start = pos + rel;
        out.push_str(&value[pos..start]);
        let rest = &value[start + 2..];

        let Some(q1) = rest.find('?') else {
            out.push_str("=?");
            pos = start + 2;
            continue;
        };
        let charset = &rest[..q1];
        if charset.is_empty()
            || !charset
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            out.push_str("=?");
            pos = start + 2;
            continue;
        }

        let after_q1 = &rest[q1 + 1..];
        let mut after_chars = after_q1.chars();
        let Some(enc) = after_chars.next() else {
            out.push_str("=?");
            pos = start + 2;
            continue;
        };
        if !matches!(enc, 'q' | 'Q' | 'b' | 'B') || after_chars.next() != Some('?') {
            out.push_str("=?");
            pos = start + 2;
            continue;
        }

        let text_start = start + 2 + q1 + 1 + 2;
        let text_slice = &value[text_start..];
        let bytes_slice = text_slice.as_bytes();
        let mut p = 0;
        let mut end_rel = None;
        while p < bytes_slice.len() {
            if bytes_slice[p] == b' ' {
                break;
            }
            if bytes_slice[p] == b'?' {
                if p + 1 < bytes_slice.len() && bytes_slice[p + 1] == b'=' {
                    end_rel = Some(p);
                    break;
                }
            }
            p += 1;
        }

        let Some(text_len) = end_rel else {
            out.push_str("=?");
            pos = start + 2;
            continue;
        };

        let encoded_text = &text_slice[..text_len];
        let decoded = if enc == 'q' || enc == 'Q' {
            let raw_bytes = decode_q_bytes(encoded_text);
            decode_charset(charset, &raw_bytes).unwrap_or_else(|| encoded_text.to_owned())
        } else {
            match decode_base64(encoded_text) {
                Ok(raw_bytes) => {
                    decode_charset(charset, &raw_bytes).unwrap_or_else(|| encoded_text.to_owned())
                }
                Err(_) => encoded_text.to_owned(),
            }
        };
        out.push_str(&decoded);
        pos = text_start + text_len + 2;
    }
    out.push_str(&value[pos..]);
    out
}

fn metadata(req: &ApiRequest) -> Result<Map<String, Value>, ApiResponse> {
    let Some(raw) = header(req, "x-metadata").filter(|s| !s.is_empty()) else {
        return Err(error_reply(400, "METADATA_NOT_PROVIDED"));
    };
    let decoded = decode_rfc2047(raw);
    if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&decoded) {
        return Ok(m);
    }
    Err(reply(400, Some("text/plain"), Some("Invalid X-Metadata\n")))
}

// ---------------------------------------------------------------- origin & browser guard

pub fn is_extension_origin(origin: Option<&str>) -> bool {
    let Some(o) = origin.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some((scheme, rest)) = o.split_once("://") else {
        return false;
    };
    let ok_scheme = scheme.eq_ignore_ascii_case("chrome-extension")
        || scheme.eq_ignore_ascii_case("moz-extension")
        || scheme.eq_ignore_ascii_case("safari-web-extension")
        || scheme.eq_ignore_ascii_case("ms-browser-extension");
    ok_scheme && !rest.is_empty() && !rest.contains('/')
}

pub fn is_integration_origin_with(origin: Option<&str>, extra_origins: Option<&str>) -> bool {
    let Some(origin) = origin.filter(|s| !s.is_empty()) else {
        return false;
    };
    if matches!(
        origin,
        "https://zotero.github.io" | "https://docs.google.com" | "https://script.google.com"
    ) {
        return true;
    }
    // /^https:\/\/[a-z0-9-]+-script\.googleusercontent\.com$/i
    // Byte-based so non-ASCII input can never hit a char-boundary panic.
    let ob = origin.as_bytes();
    if ob.len() > 8 && ob[..8].eq_ignore_ascii_case(b"https://") {
        let host = &ob[8..];
        let suffix = b"-script.googleusercontent.com";
        if host.len() > suffix.len()
            && host[host.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            let prefix = &host[..host.len() - suffix.len()];
            if !prefix.is_empty()
                && prefix
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
            {
                return true;
            }
        }
    }
    extra_origins.is_some_and(|extra| extra.split(',').any(|o| o.trim() == origin))
}

pub fn is_integration_origin(origin: Option<&str>) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    let extra = std::env::var("ZINC_INTEGRATION_ORIGINS").ok();
    #[cfg(target_arch = "wasm32")]
    let extra: Option<String> = None;
    is_integration_origin_with(origin, extra.as_deref())
}

pub fn is_web_request(req: &ApiRequest) -> bool {
    if let Some(origin) = header(req, "origin") {
        return !is_extension_origin(Some(origin));
    }
    let site = header(req, "sec-fetch-site")
        .unwrap_or("")
        .to_ascii_lowercase();
    site == "cross-site" || site == "same-site"
}

pub fn browser_guard_with(
    req: &ApiRequest,
    path: &str,
    extra_integration_origins: Option<&str>,
) -> Option<ApiResponse> {
    let pathname = path.split('?').next().unwrap_or(path);
    let origin = header(req, "origin");
    if is_web_request(req) {
        let sec_mode = header(req, "sec-fetch-mode").unwrap_or("");
        if pathname == "/connector/ping"
            && (sec_mode == "navigate"
                || is_integration_origin_with(origin, extra_integration_origins))
        {
            return None;
        }
        return Some(reply(403, None, None));
    }
    let ua = header(req, "user-agent").unwrap_or("");
    let is_browser = ua.starts_with("Mozilla/");
    if !is_browser
        || header(req, "x-zotero-connector-api-version").is_some()
        || header(req, "zotero-allowed-request").is_some()
        || is_extension_origin(origin)
    {
        return None;
    }
    if pathname == "/connector/ping" && header(req, "sec-fetch-mode") == Some("navigate") {
        return None;
    }
    Some(reply(403, None, None))
}

pub fn browser_guard(req: &ApiRequest, path: &str) -> Option<ApiResponse> {
    #[cfg(not(target_arch = "wasm32"))]
    let extra = std::env::var("ZINC_INTEGRATION_ORIGINS").ok();
    #[cfg(target_arch = "wasm32")]
    let extra: Option<String> = None;
    browser_guard_with(req, path, extra.as_deref())
}

fn version_outdated(req: &ApiRequest) -> Option<ApiResponse> {
    let raw = header(req, "x-zotero-connector-api-version")?;
    if raw.is_empty() {
        return None;
    }
    if let Ok(v) = raw.trim().parse::<f64>() {
        if v < CONNECTOR_API_VERSION as f64 {
            return Some(error_reply(400, "CONNECTOR_VERSION_OUTDATED"));
        }
    }
    None
}

fn new_session(
    ctx: &ConnectorCtx<'_>,
    id: Option<&str>,
    action: SessionAction,
) -> Result<std::sync::Arc<std::sync::Mutex<SaveSession>>, ApiResponse> {
    let now_ms = ctx
        .clock
        .map(|c| c.now_ms())
        .unwrap_or_else(current_epoch_ms);
    ctx.sessions
        .create_at(id, action, now_ms)
        .map_err(|_| error_reply(409, "SESSION_EXISTS"))
}

/// What the additems functions need to know about the folders of this library file.
fn add_file_env(ctx: &ConnectorCtx<'_>, now_iso: &str) -> AddFileEnv {
    let (files, storage) = resolve_storage_context(ctx.db_file, ctx.files_cfg, ctx.storage_cfg);
    AddFileEnv {
        db_file: ctx.db_file.map(str::to_owned),
        base_dir: effective_base_dir(&files, ctx.zotero_base),
        own_storage_dir: own_storage_dir(ctx.db_file),
        managed_dir: storage.dir.clone(),
        storage_view: Some(storage),
        files_config: Some(files),
        zotero_base: ctx.zotero_base.map(str::to_owned),
        now_iso: Some(now_iso.to_owned()),
    }
}

/// The answer when the library of a saved item takes no files. The Connector then marks the file as not saved, and
/// sends it again when the user picks a library that takes files.
fn no_files_allowed(ctx: &ConnectorCtx<'_>, parent_key: &str) -> CoreResult<Option<ApiResponse>> {
    let library = library_of_item(ctx.db, parent_key)?.map(|id| get_library(ctx.db, id)).transpose()?.flatten();
    let refused = library.is_some_and(|library| !library.files_editable);
    Ok(refused.then(|| reply(200, Some("text/plain"), Some("Library files are not editable."))))
}

fn current_target(ctx: &ConnectorCtx<'_>, with_file: bool) -> CoreResult<SaveTarget> {
    save_target(ctx.db, ctx.state, with_file)
}

fn find_session(
    ctx: &ConnectorCtx<'_>,
    data: Option<&Map<String, Value>>,
    req: Option<&ApiRequest>,
    meta_session: Option<&str>,
) -> Result<std::sync::Arc<std::sync::Mutex<SaveSession>>, ApiResponse> {
    let data_sid = data
        .and_then(|m| m.get("sessionID"))
        .map(val_to_str)
        .filter(|s| !s.is_empty());
    let query_sid = req
        .and_then(|r| query_param(r, "sessionID"))
        .filter(|s| !s.is_empty());
    let id = meta_session
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(data_sid)
        .or(query_sid);

    let Some(sid) = id else {
        return Err(error_reply(400, "SESSION_ID_NOT_PROVIDED"));
    };
    ctx.sessions
        .get(&sid)
        .ok_or_else(|| error_reply(400, "SESSION_NOT_FOUND"))
}

// ---------------------------------------------------------------- multipart & URL helpers

fn parse_multipart_form(content_type: &str, body: &[u8]) -> Map<String, Value> {
    let mut map = Map::new();
    let Some(boundary) = extract_boundary(content_type) else {
        return map;
    };
    let delim = format!("--{boundary}").into_bytes();
    let mut pos = 0;
    while let Some(idx) = find_bytes(&body[pos..], &delim) {
        let after = pos + idx + delim.len();
        if body[after..].starts_with(b"--") {
            break;
        }
        let part_start = if body[after..].starts_with(b"\r\n") {
            after + 2
        } else if body[after..].starts_with(b"\n") {
            after + 1
        } else {
            after
        };
        let next = find_bytes(&body[part_start..], &delim);
        let part_end_raw = match next {
            Some(rel) => part_start + rel,
            None => body.len(),
        };
        let mut part_end = part_end_raw;
        if body[part_start..part_end].ends_with(b"\r\n") {
            part_end -= 2;
        } else if body[part_start..part_end].ends_with(b"\n") {
            part_end -= 1;
        }
        let part = &body[part_start..part_end];
        if let Some((hdr_len, sep_len)) = find_header_end(part) {
            let hdr_str = String::from_utf8_lossy(&part[..hdr_len]);
            let val_bytes = &part[hdr_len + sep_len..];
            if let Some(name) = extract_disposition_name(&hdr_str) {
                let text = String::from_utf8_lossy(val_bytes).into_owned();
                map.insert(name, Value::String(text));
            }
        }
        pos = part_end_raw;
    }
    if let Some(Value::String(s)) = map.get("items").cloned() {
        if let Ok(parsed) = serde_json::from_str::<Value>(&s) {
            map.insert("items".into(), parsed);
        }
    }
    map
}

fn extract_boundary(ct: &str) -> Option<String> {
    for part in ct.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("boundary") {
                let val = v.trim().trim_matches('"');
                if !val.is_empty() {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_header_end(part: &[u8]) -> Option<(usize, usize)> {
    for i in 0..part.len() {
        if part[i..].starts_with(b"\r\n\r\n") {
            return Some((i, 4));
        }
        if part[i..].starts_with(b"\n\n") {
            return Some((i, 2));
        }
    }
    None
}

fn extract_disposition_name(headers: &str) -> Option<String> {
    for line in headers.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("content-disposition:") {
            for seg in line.split(';') {
                let t = seg.trim();
                if let Some((k, v)) = t.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("name") {
                        return Some(v.trim().trim_matches('"').to_owned());
                    }
                }
            }
        }
    }
    None
}

fn is_page_url(db: &dyn SqlBackend, parent_key: &str, url: Option<&str>) -> bool {
    let Some(u) = url else {
        return false;
    };
    let Ok(mut wanted) = ParsedUrl::parse(u) else {
        return false;
    };
    if wanted.scheme != "http" && wanted.scheme != "https" {
        return false;
    }
    let Ok(Some(detail)) = get_item_detail(db, parent_key) else {
        return false;
    };
    let Some(own) = detail.data.get("url").and_then(Value::as_str) else {
        return false;
    };
    let Ok(mut have) = ParsedUrl::parse(own) else {
        return false;
    };
    wanted.fragment = None;
    have.fragment = None;
    wanted.href() == have.href()
}

// ---------------------------------------------------------------- endpoints

pub fn ping(req: &ApiRequest) -> ApiResponse {
    if req.method == "GET" {
        return reply(
            200,
            Some("text/html"),
            Some("<!DOCTYPE html><html><body>Zotero is running</body></html>"),
        );
    }
    json_reply(
        200,
        &json!({
            "prefs": {
                "automaticSnapshots": true,
                "downloadAssociatedFiles": true,
                "supportsAttachmentUpload": true,
                "supportsTagsAutocomplete": true,
                "googleDocsAddNoteEnabled": false,
                "googleDocsAddAnnotationEnabled": false,
                "canUserAddNote": true,
                "googleDocsCitationExplorerEnabled": false,
                "reportActiveURL": false,
            }
        }),
    )
}

pub fn get_selected_collection(ctx: &ConnectorCtx<'_>) -> ApiResponse {
    match selected_collection_response(ctx.db, ctx.state) {
        Ok(resp) => json_reply(200, &resp),
        Err(e) => failure(&e),
    }
}

pub fn save_items(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    if let Some(outdated) = version_outdated(req) {
        return outdated;
    }
    let data = match read_json_map(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let Some(items_arr) = data.get("items").and_then(Value::as_array) else {
        return reply(400, Some("text/plain"), Some("items must be an array\n"));
    };
    let sid_owned = data
        .get("sessionID")
        .map(val_to_str)
        .filter(|s| !s.is_empty());
    let session_arc = match new_session(ctx, sid_owned.as_deref(), SessionAction::SaveItems) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let session_id = session_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .id
        .clone();

    let res = (|| -> CoreResult<()> {
        let target = current_target(ctx, false)?;
        let now = resolve_iso_now(ctx.db, ctx.clock);
        let proxy = proxy_from(data.get("proxy"));
        {
            let mut s = session_arc.lock().unwrap_or_else(|e| e.into_inner());
            s.update_at(
                ctx.db,
                ctx.state,
                &target.id(),
                None,
                None,
                &now,
            )?;
            s.proxy = proxy.clone();
        }
        for raw in items_arr {
            let Some(raw_obj) = raw.as_object() else {
                continue;
            };
            let saved = save_translated_item_at(
                ctx.db,
                raw_obj,
                Some(target.library.id),
                target.collection_key(),
                &[],
                proxy.as_ref(),
                &now,
            )?;
            let mut s = session_arc.lock().unwrap_or_else(|e| e.into_inner());
            let conn_key = if saved.connector_id.is_empty() {
                saved.key.as_str()
            } else {
                saved.connector_id.as_str()
            };
            s.add_item(ctx.db, ctx.state, conn_key, &saved.key)?;
            for (aid, key) in saved.attachments {
                s.set_item(&aid, &key);
            }
        }
        ctx.state.bump_rev();
        Ok(())
    })();

    match res {
        Ok(()) => reply(201, Some("application/json"), None),
        Err(e) => {
            ctx.sessions.remove(&session_id);
            failure(&e)
        }
    }
}

pub fn save_snapshot(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    if let Some(outdated) = version_outdated(req) {
        return outdated;
    }
    let data = match read_json_map(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let sid_owned = data
        .get("sessionID")
        .map(val_to_str)
        .filter(|s| !s.is_empty());
    let session_arc = match new_session(ctx, sid_owned.as_deref(), SessionAction::SaveSnapshot) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let session_id = session_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .id
        .clone();

    let res = (|| -> CoreResult<()> {
        let target = current_target(ctx, false)?;
        let now = resolve_iso_now(ctx.db, ctx.clock);
        {
            let mut s = session_arc.lock().unwrap_or_else(|e| e.into_inner());
            s.update_at(
                ctx.db,
                ctx.state,
                &target.id(),
                None,
                None,
                &now,
            )?;
        }
        let url = data.get("url").map(val_to_str).unwrap_or_default();
        let title_raw = data.get("title").map(val_to_str).unwrap_or_default();
        let title = if title_raw.is_empty() {
            url.clone()
        } else {
            title_raw
        };

        let mut item_data = Map::new();
        item_data.insert("itemType".into(), Value::String("webpage".into()));
        item_data.insert("title".into(), Value::String(title));
        item_data.insert("url".into(), Value::String(url.clone()));
        item_data.insert("accessDate".into(), Value::String(now.clone()));
        item_data.insert(
            "collections".into(),
            Value::Array(
                target
                    .collection_key()
                    .map(|c| vec![Value::String(c.to_owned())])
                    .unwrap_or_default(),
            ),
        );
        let detail = create_item(
            ctx.db,
            &item_data,
            Some(target.library.id),
            CreateItemOptions {
                key: None,
                now_iso: Some(now),
            },
        )?;
        let key = detail
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        index_item(ctx.db, &key)?;
        {
            let mut s = session_arc.lock().unwrap_or_else(|e| e.into_inner());
            s.add_item(ctx.db, ctx.state, &url, &key)?;
        }
        ctx.state.bump_rev();
        Ok(())
    })();

    match res {
        Ok(()) => reply(201, Some("application/json"), None),
        Err(e) => {
            ctx.sessions.remove(&session_id);
            failure(&e)
        }
    }
}

pub fn save_single_file(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let ct_header = header(req, "content-type").unwrap_or("");
    let data = if media_type(req) == "multipart/form-data" {
        parse_multipart_form(ct_header, req.body.as_deref().unwrap_or(&[]))
    } else {
        match read_json_map(req) {
            Ok(m) => m,
            Err(r) => return r,
        }
    };

    let s_arc = match find_session(ctx, Some(&data), None, None) {
        Ok(s) => s,
        Err(r) => return r,
    };

    let parent_of = |s: &SaveSession| {
        match s.action {
            SessionAction::SaveSnapshot => {
                let u = data.get("url").map(val_to_str).unwrap_or_default();
                s.get_item(&u)
                    .or_else(|| u.split('#').next().and_then(|base| s.get_item(base)))
                    .map(str::to_owned)
            }
            SessionAction::SaveItems => {
                let first_id = data
                    .get("items")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("id"))
                    .map(val_to_str);
                first_id.and_then(|id| s.get_item(&id).map(str::to_owned))
            }
            _ => None,
        }
    };
    let (action, proxy, parent_key) = {
        let s = s_arc.lock().unwrap_or_else(|e| e.into_inner());
        (s.action, s.proxy.clone(), parent_of(&s))
    };

    let Some(parent_key) = parent_key else {
        return if matches!(
            action,
            SessionAction::SaveSnapshot | SessionAction::SaveItems
        ) {
            error_reply(400, "PARENT_ITEM_NOT_FOUND")
        } else {
            reply(201, None, None)
        };
    };

    let mut html = data
        .get("snapshotContent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let url_str = data.get("url").map(val_to_str).unwrap_or_default();
    if html.trim().is_empty()
        && is_page_url(ctx.db, &parent_key, data.get("url").and_then(Value::as_str))
    {
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_owned(), "zinc".to_owned());
        if let Ok(resp) = ctx.http.send(HttpRequest {
            method: "GET".to_owned(),
            url: url_str.clone(),
            headers,
            body: None,
            timeout_ms: None,
        }) {
            if (200..300).contains(&resp.status) {
                let page = decode_page(&resp);
                html = page.html;
                if page.charset != "utf-8" {
                    // the copy is stored as UTF-8: a byte order mark outranks the page's own claim
                    html.insert(0, '\u{FEFF}');
                }
            }
        }
    }

    if html.trim().is_empty() {
        return reply(500, Some("text/plain"), Some("Snapshot content is empty\n"));
    }

    let proper_url = to_proper(proxy.as_ref(), &url_str);
    let title_raw = data.get("title").map(val_to_str).unwrap_or_default();
    let title = if title_raw.is_empty() {
        "Snapshot".to_owned()
    } else {
        title_raw
    };
    let now = resolve_iso_now(ctx.db, ctx.clock);
    // Another target may have moved the item while the page was fetched. It stays there until the file is stored.
    let session = s_arc.lock().unwrap_or_else(|e| e.into_inner());
    let parent_key = parent_of(&session).unwrap_or(parent_key);
    match no_files_allowed(ctx, &parent_key) {
        Ok(None) => {}
        Ok(Some(refused)) => return refused,
        Err(e) => return failure(&e),
    }

    match store_web_attachment_with(
        ctx.db,
        ctx.fs,
        ctx.db_file,
        ctx.files_cfg,
        ctx.storage_cfg,
        ctx.zotero_base,
        &StoreOpts {
            parent_key: Some(&parent_key),
            library_id: None,
            collection_key: None,
            bytes: html.as_bytes(),
            url: &proper_url,
            title: Some(&title),
            content_type: "text/html",
            filename: None,
        },
        Some(&now),
    ) {
        Ok(_) => {
            ctx.state.bump_rev();
            reply(201, None, None)
        }
        Err(e) => failure(&e),
    }
}

pub fn save_attachment(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let meta = match metadata(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let meta_sid = meta
        .get("sessionID")
        .map(val_to_str)
        .filter(|s| !s.is_empty());
    let s_arc = match find_session(ctx, None, Some(req), meta_sid.as_deref()) {
        Ok(s) => s,
        Err(r) => return r,
    };

    let parent_item_id = meta.get("parentItemID").map(val_to_str).unwrap_or_default();
    // Held until the file is stored: another target must not move the item meanwhile.
    let mut session = s_arc.lock().unwrap_or_else(|e| e.into_inner());
    let proxy = session.proxy.clone();
    let Some(parent_key) = session.get_item(&parent_item_id).map(str::to_owned) else {
        return error_reply(400, "PARENT_ITEM_NOT_FOUND");
    };
    match no_files_allowed(ctx, &parent_key) {
        Ok(None) => {}
        Ok(Some(refused)) => return refused,
        Err(e) => return failure(&e),
    }

    let bytes = req.body.as_deref().unwrap_or(&[]);
    if bytes.is_empty() {
        return reply(400, Some("text/plain"), Some("Empty attachment\n"));
    }

    let raw_url = meta.get("url").map(val_to_str).unwrap_or_default();
    let proper_url = to_proper(proxy.as_ref(), &raw_url);
    let title = meta.get("title").and_then(Value::as_str);
    let ct_req = media_type(req);
    let ct = if !ct_req.is_empty() {
        ct_req
    } else {
        meta.get("contentType").map(val_to_str).unwrap_or_default()
    };
    let now = resolve_iso_now(ctx.db, ctx.clock);

    match store_web_attachment_with(
        ctx.db,
        ctx.fs,
        ctx.db_file,
        ctx.files_cfg,
        ctx.storage_cfg,
        ctx.zotero_base,
        &StoreOpts {
            parent_key: Some(&parent_key),
            library_id: None,
            collection_key: None,
            bytes,
            url: &proper_url,
            title,
            content_type: &ct,
            filename: None,
        },
        Some(&now),
    ) {
        Ok(key) => {
            if let Some(id_val) = meta.get("id") {
                let id_str = val_to_str(id_val);
                if !id_str.is_empty() {
                    session.set_item(&id_str, &key);
                }
            }
            ctx.state.bump_rev();
            reply(201, None, None)
        }
        Err(e) => failure(&e),
    }
}

pub fn save_standalone_attachment(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let meta = match metadata(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let meta_sid = meta
        .get("sessionID")
        .map(val_to_str)
        .filter(|s| !s.is_empty());
    let query_sid = query_param(req, "sessionID").filter(|s| !s.is_empty());
    let Some(session_id) = meta_sid.or(query_sid) else {
        return error_reply(400, "SESSION_ID_NOT_PROVIDED");
    };

    let session_arc = match new_session(
        ctx,
        Some(&session_id),
        SessionAction::SaveStandaloneAttachment,
    ) {
        Ok(s) => s,
        Err(r) => return r,
    };

    let target = match current_target(ctx, true) {
        Ok(c) => c,
        Err(e) => {
            ctx.sessions.remove(&session_id);
            return failure(&e);
        }
    };
    let now = resolve_iso_now(ctx.db, ctx.clock);
    if let Err(e) = session_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update_at(
            ctx.db,
            ctx.state,
            &target.id(),
            None,
            None,
            &now,
        )
    {
        ctx.sessions.remove(&session_id);
        return failure(&e);
    }

    let bytes = req.body.as_deref().unwrap_or(&[]);
    if bytes.is_empty() {
        ctx.sessions.remove(&session_id);
        return reply(400, Some("text/plain"), Some("Empty attachment\n"));
    }

    let ct_req = media_type(req);
    let content_type = if !ct_req.is_empty() {
        ct_req
    } else {
        meta.get("contentType")
            .map(val_to_str)
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let url = meta.get("url").map(val_to_str).unwrap_or_default();
    let title = meta.get("title").and_then(Value::as_str);

    let key = match store_web_attachment_with(
        ctx.db,
        ctx.fs,
        ctx.db_file,
        ctx.files_cfg,
        ctx.storage_cfg,
        ctx.zotero_base,
        &StoreOpts {
            parent_key: None,
            library_id: Some(target.library.id),
            collection_key: target.collection_key(),
            bytes,
            url: &url,
            title,
            content_type: &content_type,
            filename: None,
        },
        Some(&now),
    ) {
        Ok(k) => k,
        Err(e) => {
            ctx.sessions.remove(&session_id);
            return failure(&e);
        }
    };

    let conn_key = if !url.is_empty() {
        url.clone()
    } else {
        key.clone()
    };
    if let Err(e) = session_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .add_item(ctx.db, ctx.state, &conn_key, &key)
    {
        ctx.sessions.remove(&session_id);
        return failure(&e);
    }

    let can_recognize = content_type == "application/pdf";
    if can_recognize {
        if let Some(recognize_fn) = ctx.recognize {
            if recognize_fn(ctx.db, &key).is_ok() {
                ctx.state.bump_rev();
            }
        }
    }
    ctx.state.bump_rev();
    json_reply(201, &json!({ "canRecognize": can_recognize }))
}

pub fn get_recognized_item(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let data = match read_json_map(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let Some(sid) = data
        .get("sessionID")
        .map(val_to_str)
        .filter(|s| !s.is_empty())
    else {
        return error_reply(400, "SESSION_ID_NOT_PROVIDED");
    };
    let Some(s_arc) = ctx.sessions.get(&sid) else {
        return error_reply(400, "SESSION_NOT_FOUND");
    };
    let first = s_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .first_item_value()
        .map(str::to_owned);

    let parent = match first {
        Some(k) => match ctx.db.query_rows(
            "SELECT parent_key FROM items WHERE key = ?",
            &[SqlValue::Text(k)],
        ) {
            Ok(rows) => rows
                .first()
                .and_then(|r| r.get_str("parent_key"))
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            Err(e) => return failure(&e),
        },
        None => None,
    };

    let detail = match parent {
        Some(pk) => match get_item_detail(ctx.db, &pk) {
            Ok(d) => d,
            Err(e) => return failure(&e),
        },
        None => None,
    };

    let Some(d) = detail else {
        return reply(204, None, None);
    };
    let title = d.data.get("title").map(val_to_str).unwrap_or_default();
    let item_type = d.data.get("itemType").and_then(Value::as_str).unwrap_or("");
    json_reply(200, &json!({ "title": title, "itemType": item_type }))
}

pub fn has_attachment_resolvers(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let data = match read_json_map(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let sid = data.get("sessionID").map(val_to_str).unwrap_or_default();
    let Some(s_arc) = ctx.sessions.get(&sid) else {
        return error_reply(400, "SESSION_NOT_FOUND");
    };
    let item_id = data.get("itemID").map(val_to_str).unwrap_or_default();
    let key = s_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_item(&item_id)
        .map(str::to_owned);
    let has_doi = match key {
        Some(k) => match get_item_detail(ctx.db, &k) {
            Ok(Some(d)) => item_doi(&d.data).is_some(),
            Ok(None) => false,
            Err(e) => return failure(&e),
        },
        None => false,
    };
    json_reply(200, &has_doi)
}

pub fn save_attachment_from_resolver(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let data = match read_json_map(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let sid = data.get("sessionID").map(val_to_str).unwrap_or_default();
    let Some(s_arc) = ctx.sessions.get(&sid) else {
        return error_reply(400, "SESSION_NOT_FOUND");
    };
    let item_id = data.get("itemID").map(val_to_str).unwrap_or_default();
    let key = s_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_item(&item_id)
        .map(str::to_owned);
    let Some(key) = key else {
        return reply(
            500,
            Some("text/plain"),
            Some("Failed to save an attachment"),
        );
    };

    if let Some(fft) = ctx.find_full_text {
        if let Ok(Some(att_key)) = fft(ctx.db, &key) {
            ctx.state.bump_rev();
            let title = get_item_detail(ctx.db, &att_key)
                .ok()
                .flatten()
                .and_then(|d| d.data.get("title").map(val_to_str))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Full Text PDF".to_owned());
            return reply(201, Some("text/plain"), Some(&title));
        }
    }
    reply(
        500,
        Some("text/plain"),
        Some("Failed to save an attachment"),
    )
}

pub fn update_session(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let data = match read_json_map(req) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let Some(sid) = data
        .get("sessionID")
        .map(val_to_str)
        .filter(|s| !s.is_empty())
    else {
        return error_reply(400, "SESSION_ID_NOT_PROVIDED");
    };
    let Some(s_arc) = ctx.sessions.get(&sid) else {
        return error_reply(400, "SESSION_NOT_FOUND");
    };
    let target_str = data.get("target").and_then(Value::as_str);
    let library_id = match resolve_target(ctx.db, target_str) {
        Ok(ResolvedTarget::Ok { library_id, .. }) => library_id,
        Ok(ResolvedTarget::Err(e)) => return error_reply(400, e.as_str()),
        Err(e) => return failure(&e),
    };

    let tags: Vec<String> = match data.get("tags") {
        Some(Value::String(s)) => s.split(',').map(str::to_owned).collect(),
        Some(Value::Array(arr)) => arr.iter().map(val_to_str).collect(),
        _ => Vec::new(),
    };
    let note = data.get("note").and_then(Value::as_str).unwrap_or("");
    let now = resolve_iso_now(ctx.db, ctx.clock);

    let mut session = s_arc.lock().unwrap_or_else(|e| e.into_inner());
    let moved = session.move_to_library(ctx.db, ctx.fs, &add_file_env(ctx, &now), library_id);
    // What could not move, such as a PDF alone into a group without files, still gets the tags and the note.
    let target = if moved.is_ok() { target_str.unwrap_or("").to_owned() } else { session.target_id.clone() };
    let updated = session.update_at(ctx.db, ctx.state, &target, Some(&tags), Some(note), &now);
    match moved.and(updated) {
        Ok(()) => json_reply(200, &json!({})),
        Err(e) => failure(&e),
    }
}

pub fn delay_sync() -> ApiResponse {
    reply(204, None, None)
}

#[derive(Debug, Deserialize)]
struct ParsedOutput {
    items: Vec<ParsedEntry>,
}

#[derive(Debug, Deserialize)]
struct ParsedEntry {
    data: Map<String, Value>,
    #[serde(default)]
    notes: Vec<String>,
}

pub fn import_handler(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let text = decode_text(req.body.as_deref().unwrap_or_default().to_vec());
    let Some(format) = detect_format(&text) else {
        return reply(400, None, None);
    };
    let parsed_json = match format {
        "bibtex" => parse_bibtex_json(&text),
        "ris" => parse_ris_json(&text),
        "csljson" => parse_csl_json(&text),
        "pubmed-nbib" => parse_nbib_json(&text),
        "enw" => parse_enw_json(&text),
        "csv" => parse_csv_json(&text),
        _ => parse_endnote_xml_json(&text),
    };
    let parsed: ParsedOutput =
        serde_json::from_str(&parsed_json).unwrap_or(ParsedOutput { items: Vec::new() });
    if parsed.items.is_empty() {
        return reply(400, None, None);
    }

    let sid = query_param(req, "session");
    let session_arc = match new_session(ctx, sid.as_deref(), SessionAction::Import) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let session_id = session_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .id
        .clone();

    let res = (|| -> CoreResult<Vec<Value>> {
        let target = current_target(ctx, false)?;
        let now = resolve_iso_now(ctx.db, ctx.clock);
        session_arc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update_at(
                ctx.db,
                ctx.state,
                &target.id(),
                None,
                None,
                &now,
            )?;

        let mut out = Vec::with_capacity(parsed.items.len());
        let mut keys = Vec::with_capacity(parsed.items.len());
        for it in parsed.items {
            let mut data = it.data;
            let tags = convert_tags(data.get("tags"), 1);
            data.insert("tags".into(), serde_json::to_value(&tags)?);
            data.insert(
                "collections".into(),
                Value::Array(
                    target
                        .collection_key()
                        .map(|c| vec![Value::String(c.to_owned())])
                        .unwrap_or_default(),
                ),
            );
            let d = create_item(
                ctx.db,
                &data,
                Some(target.library.id),
                CreateItemOptions {
                    key: None,
                    now_iso: Some(now.clone()),
                },
            )?;
            let key = d
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            for html in it.notes {
                let mut note_data = Map::new();
                note_data.insert("itemType".into(), Value::String("note".into()));
                note_data.insert("note".into(), Value::String(html));
                note_data.insert("parentItem".into(), Value::String(key.clone()));
                create_item(
                    ctx.db,
                    &note_data,
                    None,
                    CreateItemOptions {
                        key: None,
                        now_iso: Some(now.clone()),
                    },
                )?;
            }
            let title = d.data.get("title").map(val_to_str).unwrap_or_default();
            let item_type = d
                .data
                .get("itemType")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            keys.push(key.clone());
            out.push(json!({
                "id": key,
                "key": key,
                "title": title,
                "itemType": item_type,
            }));
        }

        for k in &keys {
            index_item(ctx.db, k)?;
            session_arc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .add_item(ctx.db, ctx.state, k, k)?;
        }
        ctx.state.bump_rev();
        Ok(out)
    })();

    match res {
        Ok(out) => json_reply(201, &out),
        Err(e) => {
            ctx.sessions.remove(&session_id);
            failure(&e)
        }
    }
}

fn has_style_open_tag(xml: &str) -> bool {
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find("<style") {
        let after = pos + rel + 6;
        if let Some(ch) = xml[after..].chars().next() {
            if ch == '>' || ch.is_whitespace() {
                return true;
            }
        }
        pos += rel + 6;
    }
    false
}

fn extract_tag_inner<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    let inner = &xml[start..start + end];
    if inner.contains('<') {
        return None;
    }
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn is_valid_style_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 121 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn resolve_styles_dir(ctx: &ConnectorCtx<'_>) -> String {
    if let Some(d) = ctx.styles_dir.filter(|s| !s.is_empty()) {
        return d.to_owned();
    }
    if let Some(f) = ctx.db_file.filter(|s| !s.is_empty() && *s != ":memory:") {
        return join_path(&path_dirname(f), &["styles"]);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        join_path(
            &std::env::temp_dir().to_string_lossy(),
            &["zotero-next-cite", "styles"],
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        "zotero-next-cite/styles".to_owned()
    }
}

pub fn install_style(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let xml = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[])).into_owned();
    let id = extract_tag_inner(&xml, "id");
    let title = xml
        .find("<info>")
        .and_then(|idx| extract_tag_inner(&xml[idx + 6..], "title"));
    let style_id = id
        .map(|s| s.trim_end_matches('/').rsplit('/').next().unwrap_or(""))
        .unwrap_or("");

    if !has_style_open_tag(&xml) || title.is_none() || !is_valid_style_id(style_id) {
        return reply(400, Some("text/plain"), Some("Invalid style\n"));
    }

    let dir = resolve_styles_dir(ctx);
    let file_path = join_path(&dir, &[&format!("{style_id}.csl")]);
    if let Err(e) = ctx
        .fs
        .create_dir_all(&dir)
        .and_then(|()| ctx.fs.write_bytes(&file_path, xml.as_bytes()))
    {
        return failure(&e);
    }
    let name = title
        .unwrap()
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    json_reply(201, &json!({ "name": name }))
}

pub fn get_client_hostnames() -> ApiResponse {
    json_reply(200, &Vec::<String>::new())
}

pub fn proxies() -> ApiResponse {
    json_reply(200, &Vec::<String>::new())
}

/// Dispatches `/connector/*` requests (enforcing `browserGuard`).
/// Returns `None` if `req.path` / `req.method` does not match one of the 16 Connector endpoints.
pub fn route_connector_api(ctx: &ConnectorCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let pathname = pathname_of(req);
    let method = req.method.as_str();

    enum Route {
        Ping,
        GetSelectedCollection,
        SaveItems,
        SaveSnapshot,
        SaveSingleFile,
        SaveAttachment,
        SaveStandaloneAttachment,
        GetRecognizedItem,
        HasAttachmentResolvers,
        SaveAttachmentFromResolver,
        UpdateSession,
        DelaySync,
        Import,
        InstallStyle,
        GetClientHostnames,
        Proxies,
    }

    // CORS preflight from the extension: answered like Zotero (the HTTP layer adds the CORS headers).
    if method == "OPTIONS" && pathname.starts_with("/connector/") {
        if let Some(refused) = browser_guard_with(req, pathname, ctx.extra_integration_origins) {
            return Some(refused);
        }
        return Some(reply(200, None, None));
    }

    let route = match pathname {
        "/connector/ping" if method == "GET" || method == "HEAD" || method == "POST" => Route::Ping,
        "/connector/getSelectedCollection" if method == "POST" => Route::GetSelectedCollection,
        "/connector/saveItems" if method == "POST" => Route::SaveItems,
        "/connector/saveSnapshot" if method == "POST" => Route::SaveSnapshot,
        "/connector/saveSingleFile" if method == "POST" => Route::SaveSingleFile,
        "/connector/saveAttachment" if method == "POST" => Route::SaveAttachment,
        "/connector/saveStandaloneAttachment" if method == "POST" => {
            Route::SaveStandaloneAttachment
        }
        "/connector/getRecognizedItem" if method == "POST" => Route::GetRecognizedItem,
        "/connector/hasAttachmentResolvers" if method == "POST" => Route::HasAttachmentResolvers,
        "/connector/saveAttachmentFromResolver" if method == "POST" => {
            Route::SaveAttachmentFromResolver
        }
        "/connector/updateSession" if method == "POST" => Route::UpdateSession,
        "/connector/delaySync" if method == "POST" => Route::DelaySync,
        "/connector/import" if method == "POST" => Route::Import,
        "/connector/installStyle" if method == "POST" => Route::InstallStyle,
        "/connector/getClientHostnames" if method == "POST" => Route::GetClientHostnames,
        "/connector/proxies" if method == "POST" => Route::Proxies,
        _ => return None,
    };

    if let Some(refused) = browser_guard_with(req, pathname, ctx.extra_integration_origins) {
        return Some(refused);
    }

    let res = match route {
        Route::Ping => ping(req),
        Route::GetSelectedCollection => get_selected_collection(ctx),
        Route::SaveItems => save_items(ctx, req),
        Route::SaveSnapshot => save_snapshot(ctx, req),
        Route::SaveSingleFile => save_single_file(ctx, req),
        Route::SaveAttachment => save_attachment(ctx, req),
        Route::SaveStandaloneAttachment => save_standalone_attachment(ctx, req),
        Route::GetRecognizedItem => get_recognized_item(ctx, req),
        Route::HasAttachmentResolvers => has_attachment_resolvers(ctx, req),
        Route::SaveAttachmentFromResolver => save_attachment_from_resolver(ctx, req),
        Route::UpdateSession => update_session(ctx, req),
        Route::DelaySync => delay_sync(),
        Route::Import => import_handler(ctx, req),
        Route::InstallStyle => install_style(ctx, req),
        Route::GetClientHostnames => get_client_hostnames(),
        Route::Proxies => proxies(),
    };
    Some(res)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn integration_origin_non_ascii_does_not_panic() {
        assert!(!is_integration_origin_with(
            Some("a\u{20ac}\u{20ac}\u{20ac}"),
            None
        ));
        assert!(!is_integration_origin_with(
            Some("https:/\u{20ac}\u{20ac}x"),
            None
        ));
        assert!(!is_integration_origin_with(
            Some("https://\u{20ac}-script.googleusercontent.com"),
            None
        ));
        assert!(is_integration_origin_with(
            Some("HTTPS://abc-1-script.googleusercontent.com"),
            None
        ));
    }

    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zn_base::traits::HttpResponse;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::items::{get_item_detail, patch_item_at};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MockHttp {
        calls: RefCell<Vec<String>>,
        status: u16,
        body: Vec<u8>,
    }

    impl MockHttp {
        fn new(status: u16, body: &[u8]) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                status,
                body: body.to_vec(),
            }
        }
    }

    impl HttpBackend for MockHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            self.calls.borrow_mut().push(req.url);
            Ok(HttpResponse {
                status: self.status,
                headers: BTreeMap::new(),
                body: self.body.clone(),
            })
        }
    }

    fn make_req(
        method: &str,
        path: &str,
        json_body: Option<Value>,
        extra_headers: &[(&str, &str)],
    ) -> ApiRequest {
        let mut headers = BTreeMap::new();
        headers.insert("X-Zotero-Connector-API-Version".into(), "3".into());
        headers.insert("X-Zotero-Version".into(), "5.0.0".into());
        let body = json_body.map(|v| {
            headers.insert("Content-Type".into(), "application/json".into());
            serde_json::to_vec(&v).unwrap()
        });
        for (k, v) in extra_headers {
            headers.insert((*k).to_owned(), (*v).to_owned());
        }
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers,
            body,
        }
    }

    fn article_json() -> Value {
        json!({
            "id": "item1",
            "itemType": "journalArticle",
            "title": "Outcomes after liver transplantation",
            "creators": [
                { "firstName": "Jane", "lastName": "Smith", "creatorType": "author" },
                { "firstName": "Raj", "lastName": "Patel", "creatorType": "author" }
            ],
            "date": "2023-11-02",
            "publicationTitle": "BMJ",
            "volume": "383",
            "DOI": "10.1136/bmj-2023-078378",
            "url": "https://www.bmj.com/content/383/bmj-2023-078378",
            "accessDate": "CURRENT_TIMESTAMP",
            "tags": ["liver", { "tag": "transplant", "type": 0 }],
            "notes": [{ "note": "<p>Translator note</p>" }],
            "attachments": [
                { "id": "att1", "title": "Full Text PDF", "url": "https://www.bmj.com/x.pdf", "mimeType": "application/pdf", "parentItem": "item1" },
                {
                    "id": "att2",
                    "title": "Publisher link",
                    "url": "https://www.bmj.com/content/383/bmj-2023-078378",
                    "mimeType": "text/html",
                    "snapshot": false,
                    "parentItem": "item1"
                }
            ],
            "seeAlso": []
        })
    }

    fn top_by_title(db: &dyn SqlBackend, title: &str) -> zn_db::db::items::ItemDetail {
        let rows = db
            .query_rows(
                "SELECT key FROM items WHERE title = ? AND parent_key IS NULL",
                &[SqlValue::Text(title.to_owned())],
            )
            .unwrap();
        let key = rows[0].get_str("key").unwrap();
        get_item_detail(db, key).unwrap().unwrap()
    }

    #[test]
    fn ping_and_browser_guard() {
        let dir = TempDir::new("zn-conn-ping");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let state = ConnectorState::new();
        let sessions = SessionManager::new();
        let http = DisabledHttpBackend;
        let ctx = ConnectorCtx {
            db: &db,
            fs: &NativeFs,
            http: &http,
            state: &state,
            sessions: &sessions,
            db_file: Some(&db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };

        let g = route_connector_api(&ctx, &make_req("GET", "/connector/ping", None, &[])).unwrap();
        assert_eq!(g.status, 200);
        assert!(String::from_utf8_lossy(&g.body).contains("Zotero is running"));

        let p = route_connector_api(
            &ctx,
            &make_req("POST", "/connector/ping", Some(json!({})), &[]),
        )
        .unwrap();
        assert_eq!(p.status, 200);
        let pj: Value = serde_json::from_slice(&p.body).unwrap();
        assert_eq!(pj["prefs"]["automaticSnapshots"], true);
        assert_eq!(pj["prefs"]["canUserAddNote"], true);

        // Web page Origin refused on saveItems
        let evil = ApiRequest {
            method: "POST".into(),
            path: "/connector/saveItems".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([
                ("Content-Type".into(), "application/json".into()),
                ("Origin".into(), "https://evil.example".into()),
            ]),
            body: Some(
                serde_json::to_vec(&json!({ "sessionID": "S1", "items": [article_json()] }))
                    .unwrap(),
            ),
        };
        assert_eq!(route_connector_api(&ctx, &evil).unwrap().status, 403);
    }

    #[test]
    fn save_items_attachment_rfc2047_and_update_session() {
        let dir = TempDir::new("zn-conn-save");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        create_collection(
            &db,
            "Root",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
            },
        )
        .unwrap();
        create_collection(
            &db,
            "Sub",
            Some("COLLAAA1"),
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA2".into()),
            },
        )
        .unwrap();

        let state = ConnectorState::new();
        let sessions = SessionManager::new();
        let http = DisabledHttpBackend;
        let ctx = ConnectorCtx {
            db: &db,
            fs: &NativeFs,
            http: &http,
            state: &state,
            sessions: &sessions,
            db_file: Some(&db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };

        state.set_selection(&json!({ "kind": "collection", "key": "COLLAAA1" }));
        let res = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "S1", "items": [article_json()] })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(res.status, 201);
        assert!(res.body.is_empty());

        // Duplicate session -> 409
        let dup = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "S1", "items": [article_json()] })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(dup.status, 409);

        // Outdated version -> 400
        let old = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "S10", "items": [article_json()] })),
                &[("X-Zotero-Connector-API-Version", "2")],
            ),
        )
        .unwrap();
        assert_eq!(old.status, 400);

        // Save PDF attachment with RFC 2047 title
        let meta = json!({
            "id": "att1",
            "url": "https://www.bmj.com/x.pdf",
            "contentType": "application/pdf",
            "parentItemID": "item1",
            "title": "=?UTF-8?Q?Full_Text_PDF_=E2=80=93_caf=C3=A9?="
        });
        let pdf = b"%PDF-1.4\n% fake\n%%EOF\n";
        let mut att_req = make_req(
            "POST",
            "/connector/saveAttachment?sessionID=S1",
            None,
            &[
                ("Content-Type", "application/pdf"),
                ("X-Metadata", &meta.to_string()),
            ],
        );
        att_req.body = Some(pdf.to_vec());
        let att_res = route_connector_api(&ctx, &att_req).unwrap();
        assert_eq!(att_res.status, 201);

        let it = top_by_title(&db, "Outcomes after liver transplantation");
        assert!(it
            .children
            .iter()
            .any(|c| c.title == "Full Text PDF \u{2013} caf\u{e9}"));

        // updateSession: move to COLLAAA2, add tags & note, then erase note
        let upd = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/updateSession",
                Some(json!({
                    "sessionID": "S1",
                    "target": "CCOLLAAA2",
                    "tags": ["alpha", "beta, gamma"],
                    "note": "My *comment*"
                })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(upd.status, 200);
        let updated = get_item_detail(&db, it.data["key"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(updated.collections, vec!["COLLAAA2"]);
        assert_eq!(updated.tags.len(), 4);

        route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/updateSession",
                Some(json!({ "sessionID": "S1", "target": "L1", "tags": [], "note": "" })),
                &[],
            ),
        )
        .unwrap();
        let after = get_item_detail(&db, it.data["key"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert!(after.collections.is_empty());
        assert_eq!(after.tags.len(), 2); // automatic tags preserved
        assert_eq!(
            after
                .children
                .iter()
                .filter(|c| c.item_type == "note")
                .count(),
            1
        );
    }

    #[test]
    fn save_snapshot_and_single_file_fallback_guard() {
        let dir = TempDir::new("zn-conn-snap");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let state = ConnectorState::new();
        let sessions = SessionManager::new();
        let http = MockHttp::new(200, b"<html><body>fetched</body></html>");
        let ctx = ConnectorCtx {
            db: &db,
            fs: &NativeFs,
            http: &http,
            state: &state,
            sessions: &sessions,
            db_file: Some(&db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };

        let url = "https://example.org/a/page";
        let snap = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveSnapshot",
                Some(json!({ "sessionID": "W1", "url": url, "title": "An example page" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(snap.status, 201);

        // Evil URL must NOT be fetched
        let evil_sf = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveSingleFile",
                Some(json!({ "sessionID": "W1", "snapshotContent": "", "url": "https://evil.example/" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(evil_sf.status, 400);
        assert!(http.calls.borrow().is_empty());

        // Same URL with fragment IS fetched
        let ok_sf = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveSingleFile",
                Some(json!({ "sessionID": "W1", "snapshotContent": "", "url": "https://example.org/a/page#sec" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(ok_sf.status, 201);
        assert_eq!(
            *http.calls.borrow(),
            vec!["https://example.org/a/page#sec".to_owned()]
        );
    }

    #[test]
    fn standalone_recognize_resolvers_import_and_install_style() {
        let dir = TempDir::new("zn-conn-misc");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let state = ConnectorState::new();
        let sessions = SessionManager::new();
        let http = DisabledHttpBackend;
        let recognize_cb = |d: &dyn SqlBackend, att_key: &str| -> CoreResult<()> {
            let p_input: Map<String, Value> = serde_json::from_value(json!({
                "itemType": "journalArticle",
                "title": "Recognized paper"
            }))
            .unwrap();
            let p = create_item(d, &p_input, None, CreateItemOptions::default())?;
            let pk = p.data["key"].as_str().unwrap();
            d.execute(
                "UPDATE items SET parent_key = ? WHERE key = ?",
                &[
                    SqlValue::Text(pk.to_owned()),
                    SqlValue::Text(att_key.to_owned()),
                ],
            )?;
            let mut patch = Map::new();
            patch.insert("parentItem".into(), Value::String(pk.to_owned()));
            patch_item_at(d, att_key, &patch, None)?;
            Ok(())
        };
        let styles_dir = dir.0.join("styles").to_string_lossy().into_owned();
        let ctx = ConnectorCtx {
            db: &db,
            fs: &NativeFs,
            http: &http,
            state: &state,
            sessions: &sessions,
            db_file: Some(&db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: Some(&styles_dir),
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: Some(&recognize_cb),
        };

        let meta = json!({ "url": "https://arxiv.org/pdf/1234.pdf", "contentType": "application/pdf", "title": "1234.pdf" });
        let mut req = make_req(
            "POST",
            "/connector/saveStandaloneAttachment?sessionID=P1",
            None,
            &[
                ("Content-Type", "application/pdf"),
                ("X-Metadata", &meta.to_string()),
            ],
        );
        req.body = Some(b"%PDF-1.4\n%%EOF".to_vec());
        let res = route_connector_api(&ctx, &req).unwrap();
        assert_eq!(res.status, 201);
        let j: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(j["canRecognize"], true);

        let rec = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/getRecognizedItem",
                Some(json!({ "sessionID": "P1" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(rec.status, 200);
        let rec_j: Value = serde_json::from_slice(&rec.body).unwrap();
        assert_eq!(rec_j["title"], "Recognized paper");

        // Import RIS
        let ris = "TY  - JOUR\nTI  - Imported via RIS\nAU  - Doe, John\nPY  - 2021\nJO  - Journal of Tests\nKW  - imported\nER  - \n";
        let mut imp_req = make_req(
            "POST",
            "/connector/import?session=I1",
            None,
            &[("Content-Type", "application/x-research-info-systems")],
        );
        imp_req.body = Some(ris.as_bytes().to_vec());
        let imp = route_connector_api(&ctx, &imp_req).unwrap();
        assert_eq!(imp.status, 201);
        let imp_j: Value = serde_json::from_slice(&imp.body).unwrap();
        assert_eq!(imp_j[0]["title"], "Imported via RIS");

        // Install style
        let csl = r#"<?xml version="1.0" encoding="utf-8"?><style xmlns="http://purl.org/net/xbiblio/csl" version="1.0"><info><title>Test &amp; Style</title><id>http://www.zotero.org/styles/test-style</id></info><citation><layout><text variable="title"/></layout></citation></style>"#;
        let mut sty_req = make_req(
            "POST",
            "/connector/installStyle",
            None,
            &[("Content-Type", "application/vnd.citationstyles.style+xml")],
        );
        sty_req.body = Some(csl.as_bytes().to_vec());
        let sty = route_connector_api(&ctx, &sty_req).unwrap();
        assert_eq!(sty.status, 201);
        let sty_j: Value = serde_json::from_slice(&sty.body).unwrap();
        assert_eq!(sty_j["name"], "Test & Style");
        assert!(PathBuf::from(&styles_dir).join("test-style.csl").exists());

        // delaySync & unknown route
        assert_eq!(
            route_connector_api(
                &ctx,
                &make_req("POST", "/connector/delaySync", Some(json!({})), &[])
            )
            .unwrap()
            .status,
            204
        );
        assert!(route_connector_api(
            &ctx,
            &make_req("POST", "/connector/nothing", Some(json!({})), &[])
        )
        .is_none());
    }

    #[test]
    fn rfc2047_and_utf8_fuzz_safety() {
        assert_eq!(
            decode_rfc2047("=?UTF-8?Q?Full_Text_PDF_=E2=80=93_caf=C3=A9?="),
            "Full Text PDF \u{2013} caf\u{e9}"
        );
        assert_eq!(decode_rfc2047("=?UTF-8?B?Y2Fmw6k=?="), "caf\u{e9}");
        // Malformed / UTF-8 edge cases must not panic
        for s in [
            "=?",
            "=?UTF-8?Q?=ZZ?=",
            "=?UTF-8?Q?🦀?=",
            "=?bad?X?abc?=",
            "\0=?UTF-8?B?bad!?=",
        ] {
            let _ = decode_rfc2047(s);
        }
    }

    #[test]
    fn failed_save_snapshot_frees_session_id_for_retry() {
        let dir = TempDir::new("zn-conn-retry");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let state = ConnectorState::new();
        let sessions = SessionManager::new();
        let http = DisabledHttpBackend;
        let ctx = ConnectorCtx {
            db: &db,
            fs: &NativeFs,
            http: &http,
            state: &state,
            sessions: &sessions,
            db_file: Some(&db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };

        db.execute_batch("CREATE TRIGGER refuse_items BEFORE INSERT ON items BEGIN SELECT RAISE(ABORT, 'refused'); END").unwrap();
        let failed = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveSnapshot",
                Some(json!({ "sessionID": "RETRY1", "url": "https://example.org/r", "title": "Retry me" })),
                &[],
            ),
        )
        .unwrap();
        assert!(failed.status >= 400);
        db.execute_batch("DROP TRIGGER refuse_items").unwrap();

        let again = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveSnapshot",
                Some(json!({ "sessionID": "RETRY1", "url": "https://example.org/r", "title": "Retry me" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(again.status, 201);
        assert_eq!(top_by_title(&db, "Retry me").data["title"], "Retry me");
    }

    #[test]
    fn multipart_save_single_file_and_resolvers_and_errors() {
        let dir = TempDir::new("zn-conn-multi");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let state = ConnectorState::new();
        let sessions = SessionManager::new();
        let http = DisabledHttpBackend;
        let fft_cb = |d: &dyn SqlBackend, item_key: &str| -> CoreResult<Option<String>> {
            let att_key = store_web_attachment_with(
                d,
                &NativeFs,
                None,
                None,
                None,
                None,
                &StoreOpts {
                    parent_key: Some(item_key),
                    library_id: None,
                    collection_key: None,
                    bytes: &[1, 2, 3],
                    url: "https://oa.example/paper.pdf",
                    title: Some("oa.pdf"),
                    content_type: "application/pdf",
                    filename: Some("oa.pdf"),
                },
                None,
            )?;
            Ok(Some(att_key))
        };
        let ctx = ConnectorCtx {
            db: &db,
            fs: &NativeFs,
            http: &http,
            state: &state,
            sessions: &sessions,
            db_file: Some(&db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: Some(&fft_cb),
            recognize: None,
        };

        let mut no_doi = article_json();
        no_doi["id"] = json!("nodoi");
        no_doi["title"] = json!("No doi here");
        no_doi.as_object_mut().unwrap().remove("DOI");
        no_doi["url"] = json!("");

        route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "R1", "items": [article_json(), no_doi] })),
                &[],
            ),
        )
        .unwrap();

        // hasAttachmentResolvers
        let has_yes = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/hasAttachmentResolvers",
                Some(json!({ "sessionID": "R1", "itemID": "item1" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&has_yes.body).unwrap(),
            json!(true)
        );
        let has_no = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/hasAttachmentResolvers",
                Some(json!({ "sessionID": "R1", "itemID": "nodoi" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&has_no.body).unwrap(),
            json!(false)
        );

        // saveAttachmentFromResolver
        let res_oa = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/saveAttachmentFromResolver",
                Some(json!({ "sessionID": "R1", "itemID": "item1" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(res_oa.status, 201);
        assert_eq!(String::from_utf8_lossy(&res_oa.body), "oa.pdf");

        // Multipart saveSingleFile after saveItems
        let boundary = "----ZnBoundary123";
        let mp_body = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"sessionID\"\r\n\r\nR1\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"items\"\r\n\r\n[{{\"id\":\"item1\"}}]\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"url\"\r\n\r\nhttps://www.bmj.com/content/383/bmj-2023-078378\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"snapshotContent\"; filename=\"snap.html\"\r\n\r\n<html><body>mp</body></html>\r\n\
             --{b}--\r\n",
            b = boundary
        );
        let mut mp_req = make_req(
            "POST",
            "/connector/saveSingleFile",
            None,
            &[(
                "Content-Type",
                "multipart/form-data; boundary=----ZnBoundary123",
            )],
        );
        mp_req.body = Some(mp_body.into_bytes());
        let mp_res = route_connector_api(&ctx, &mp_req).unwrap();
        assert_eq!(mp_res.status, 201);

        // Comma-separated tags and error codes on updateSession
        route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/updateSession",
                Some(json!({ "sessionID": "R1", "target": "L1", "tags": "one,two", "note": "" })),
                &[],
            ),
        )
        .unwrap();
        let it = top_by_title(&db, "Outcomes after liver transplantation");
        assert!(it.tags.iter().any(|t| t.tag == "one"));
        assert!(it.tags.iter().any(|t| t.tag == "two"));

        let missing_sid = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/updateSession",
                Some(json!({ "target": "L1" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&missing_sid.body).unwrap(),
            json!({ "error": "SESSION_ID_NOT_PROVIDED" })
        );
        let bad_coll = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/updateSession",
                Some(json!({ "sessionID": "R1", "target": "CNOSUCH123" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(bad_coll.status, 400);
        assert_eq!(
            serde_json::from_slice::<Value>(&bad_coll.body).unwrap(),
            json!({ "error": "COLLECTION_NOT_FOUND" })
        );

        // Non-PDF standalone -> canRecognize: false, getRecognizedItem -> 204
        let png_meta = json!({ "url": "https://example.org/pic.png", "contentType": "image/png", "title": "pic" });
        let mut png_req = make_req(
            "POST",
            "/connector/saveStandaloneAttachment?sessionID=P2",
            None,
            &[
                ("Content-Type", "image/png"),
                ("X-Metadata", &png_meta.to_string()),
            ],
        );
        png_req.body = Some(vec![137, 80, 78, 71, 1, 2, 3]);
        let png_res = route_connector_api(&ctx, &png_req).unwrap();
        assert_eq!(png_res.status, 201);
        assert_eq!(
            serde_json::from_slice::<Value>(&png_res.body).unwrap(),
            json!({ "canRecognize": false })
        );
        let rec204 = route_connector_api(
            &ctx,
            &make_req(
                "POST",
                "/connector/getRecognizedItem",
                Some(json!({ "sessionID": "P2" })),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(rec204.status, 204);

        // getClientHostnames, proxies, bad JSON, invalid import/style
        assert_eq!(
            serde_json::from_slice::<Value>(
                &route_connector_api(
                    &ctx,
                    &make_req(
                        "POST",
                        "/connector/getClientHostnames",
                        Some(json!({})),
                        &[]
                    )
                )
                .unwrap()
                .body
            )
            .unwrap(),
            json!([])
        );
        assert_eq!(
            serde_json::from_slice::<Value>(
                &route_connector_api(
                    &ctx,
                    &make_req("POST", "/connector/proxies", Some(json!({})), &[])
                )
                .unwrap()
                .body
            )
            .unwrap(),
            json!([])
        );
        let mut bad_json = make_req(
            "POST",
            "/connector/updateSession",
            None,
            &[("Content-Type", "application/json")],
        );
        bad_json.body = Some(b"{nope".to_vec());
        assert_eq!(route_connector_api(&ctx, &bad_json).unwrap().status, 400);
        let mut bad_imp = make_req(
            "POST",
            "/connector/import?session=I2",
            None,
            &[("Content-Type", "text/plain")],
        );
        bad_imp.body = Some(b"not a bibliography".to_vec());
        assert_eq!(route_connector_api(&ctx, &bad_imp).unwrap().status, 400);
        let mut bad_sty = make_req(
            "POST",
            "/connector/installStyle",
            None,
            &[("Content-Type", "text/xml")],
        );
        bad_sty.body = Some(b"<html/>".to_vec());
        assert_eq!(route_connector_api(&ctx, &bad_sty).unwrap().status, 400);
    }

    #[test]
    fn browser_guard_policies() {
        // Extension origin allowed
        let ext_req = ApiRequest {
            method: "POST".into(),
            path: "/connector/saveItems".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("Origin".into(), "chrome-extension://abcdef".into())]),
            body: None,
        };
        assert!(browser_guard(&ext_req, "/connector/saveItems").is_none());

        // Mozilla UA without connector headers or extension origin is refused
        let mozilla_req = ApiRequest {
            method: "POST".into(),
            path: "/connector/saveItems".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("User-Agent".into(), "Mozilla/5.0".into())]),
            body: None,
        };
        assert_eq!(
            browser_guard(&mozilla_req, "/connector/saveItems")
                .unwrap()
                .status,
            403
        );

        // Integration origin allowed on /connector/ping
        let docs_ping = ApiRequest {
            method: "POST".into(),
            path: "/connector/ping".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("Origin".into(), "https://docs.google.com".into())]),
            body: None,
        };
        assert!(browser_guard(&docs_ping, "/connector/ping").is_none());
        assert_eq!(
            browser_guard(&docs_ping, "/connector/saveItems")
                .unwrap()
                .status,
            403
        );
    }
}
