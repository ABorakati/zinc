//! Connector-host request dispatcher (`connector-host/src/dispatch.ts`).
//!
//! Routes wire requests onto `zn_core::connector::handlers`, `api::forward_api`,
//! `import_browser::import_browser_library`, `reveal::reveal_in_app`, `sessions`, and
//! `translators`, plus pure-Rust `hayro` PDF & HTML full-text indexing whenever attachments
//! are saved while Zinc is closed.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zn_core::connector::handlers::{
    decode_rfc2047, is_busy_error, route_connector_api, ConnectorCtx, DisabledHttpBackend,
};
use zn_core::connector::session::global_sessions;
use zn_core::connector::state::global_state;
use zn_core::connector::targets::{leave_group_selection, resolve_target, ResolvedTarget};
use zn_core::db::rusqlite_backend::RusqliteBackend;
use zn_core::error::{CoreError, CoreResult};
use zn_core::extract::service::{extract_fulltext, ExtractOptions};
use zn_core::files::replace::decode_base64;
use zn_core::files::storage::NativeFs;
use zn_core::searches::store::SystemClock;
use zn_core::traits::{SqlBackend, SqlRow, SqlValue};
use zn_core::types::ApiRequest;

use crate::api::{forward_api, ApiCall, DbSource};
use crate::import_browser::{import_browser_library, ImportFailure};
use crate::reveal::{reveal_in_app, RevealOptions};
use crate::sessions::{cancel_session, is_cancelled, session_items, trash_session};
use crate::store::{merge_sessions, read_state, write_state};
use crate::translators::{translator_code, translator_metadata};

pub const HOST_VERSION: &str = "0.1.0";
pub const ZOTERO_VERSION_HEADER: &str = "7.0.0-zotero-next";
const BUSY_MESSAGE: &str =
    "The Zinc library is busy (another program is writing to it). Try again in a moment.";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum WireField {
    Text {
        text: String,
    },
    Upload {
        upload: String,
        #[serde(default, rename = "type")]
        content_type: Option<String>,
        #[serde(default)]
        filename: Option<String>,
        #[serde(default, rename = "asText")]
        as_text: Option<bool>,
    },
    B64 {
        b64: String,
        #[serde(default, rename = "type")]
        content_type: Option<String>,
        #[serde(default)]
        filename: Option<String>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum WireBody {
    Text { text: String },
    B64 { data: String },
    Upload { uid: String },
    Form { fields: BTreeMap<String, WireField> },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WireRequest {
    #[serde(default)]
    pub t: String,
    pub id: Value,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub http: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    /// Request headers. Zotero's connector code sends some as numbers
    /// (`X-Zotero-Connector-API-Version: 3`), so numbers and booleans are read as their text and
    /// null values are dropped, as an HTTP client would send them.
    #[serde(default, deserialize_with = "headers_as_text")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub body: Option<WireBody>,
}

fn headers_as_text<'de, D>(de: D) -> Result<Option<BTreeMap<String, String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<BTreeMap<String, Value>> = Option::deserialize(de)?;
    Ok(raw.map(|m| {
        m.into_iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some((k, s)),
                Value::Null => None,
                Value::Number(n) => Some((k, n.to_string())),
                Value::Bool(b) => Some((k, b.to_string())),
                other => Some((k, other.to_string())),
            })
            .collect()
    }))
}

#[derive(Debug, Clone)]
pub struct HostResult {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// Tracks background full-text extraction threads so the host can drain them on exit.
#[derive(Debug, Default)]
pub struct ExtractionTracker {
    active: Mutex<usize>,
    cv: Condvar,
}

impl ExtractionTracker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn active_count(&self) -> usize {
        *self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Increment active count for testing or external jobs; returns a guard that decrements on drop.
    pub fn enter(self: &Arc<Self>) -> ExtractionGuard {
        let mut g = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
        ExtractionGuard {
            tracker: Arc::clone(self),
        }
    }

    /// Wait up to `timeout` for all running extractions to complete. Returns `true` if drained.
    pub fn wait_drain(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *guard > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, res) = self
                .cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
            if res.timed_out() && *guard > 0 {
                return false;
            }
        }
        true
    }
}

pub struct ExtractionGuard {
    tracker: Arc<ExtractionTracker>,
}

impl Drop for ExtractionGuard {
    fn drop(&mut self) {
        let mut g = self.tracker.active.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.saturating_sub(1);
        if *g == 0 {
            self.tracker.cv.notify_all();
        }
    }
}

pub struct HostEnv<'a> {
    pub db: &'a mut dyn DbSource,
    pub db_path: Option<&'a str>,
    pub app_port: u16,
    pub extractions: Option<Arc<ExtractionTracker>>,
}

/// No-op SQL backend used for library-free routes (`ping`, `getClientHostnames`, `proxies`).
struct NoopSqlBackend;

impl SqlBackend for NoopSqlBackend {
    fn query_rows(&self, _sql: &str, _params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        Err(CoreError::Unsupported("library not opened".into()))
    }
    fn execute(&self, _sql: &str, _params: &[SqlValue]) -> CoreResult<usize> {
        Err(CoreError::Unsupported("library not opened".into()))
    }
    fn execute_batch(&self, _sql: &str) -> CoreResult<()> {
        Err(CoreError::Unsupported("library not opened".into()))
    }
    fn last_insert_rowid(&self) -> CoreResult<i64> {
        Err(CoreError::Unsupported("library not opened".into()))
    }
}

fn is_indexable_content_type(ct: Option<&str>) -> bool {
    let lower = ct.unwrap_or("").to_ascii_lowercase();
    lower.contains("html") || lower.contains("pdf")
}

/// Run `hayro` PDF / HTML full-text extraction for a newly saved attachment.
pub fn schedule_fulltext_extraction(
    db: &RusqliteBackend,
    db_path: Option<&str>,
    tracker: Option<&Arc<ExtractionTracker>>,
    attachment_key: &str,
) {
    let ct = db
        .query_rows(
            "SELECT content_type FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_str("content_type").map(str::to_owned)));

    if !is_indexable_content_type(ct.as_deref()) {
        return;
    }

    let real_path = db_path.filter(|p| !p.is_empty() && *p != ":memory:");
    let Some(path) = real_path else {
        if let Err(e) = extract_fulltext(db, None, attachment_key, ExtractOptions::default()) {
            eprintln!("[host] full-text extraction failed: {e}");
        }
        return;
    };

    let path_owned = path.to_owned();
    let key_owned = attachment_key.to_owned();
    let guard = tracker.map(|t| t.enter());
    std::thread::spawn(move || {
        static EXTRACT_SERIAL: Mutex<()> = Mutex::new(());
        let _guard = guard;
        let _serial = EXTRACT_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        match RusqliteBackend::open_existing(&path_owned) {
            Ok(bg_db) => {
                if let Err(e) = extract_fulltext(
                    &bg_db,
                    Some(&path_owned),
                    &key_owned,
                    ExtractOptions::default(),
                ) {
                    eprintln!("[host] full-text extraction failed: {e}");
                }
            }
            Err(e) => {
                eprintln!("[host] full-text extraction failed opening db: {e}");
            }
        }
    });
}

fn fetch_app_selection(app_port: u16) -> Option<Value> {
    if app_port == 0 {
        return None;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], app_port));
    let timeout = Duration::from_millis(400);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let auth_header = crate::token::load_api_token()
        .map(|tok| format!("Authorization: Bearer {tok}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "GET /api/ui/selection HTTP/1.1\r\nHost: 127.0.0.1:{app_port}\r\n{auth_header}Connection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line).ok()? == 0 {
        return None;
    }
    let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;
    if !(200..300).contains(&status) {
        return None;
    }

    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().ok();
        }
    }

    // Peer-controlled: never allocate/read more than 1 MiB.
    const MAX_SELECTION_BODY: usize = 1 << 20;
    let body = if let Some(len) = content_length {
        if len > MAX_SELECTION_BODY {
            return None;
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).ok()?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .by_ref()
            .take(MAX_SELECTION_BODY as u64 + 1)
            .read_to_end(&mut buf)
            .ok()?;
        if buf.len() > MAX_SELECTION_BODY {
            return None;
        }
        buf
    };
    serde_json::from_slice(&body).ok()
}

pub fn refresh_selection(db: &dyn SqlBackend, db_path: Option<&str>, app_port: u16) {
    if let Some(j) = fetch_app_selection(app_port)
        && j.get("rev").is_some_and(Value::is_number)
        && let Some(sel) = j.get("selection")
        && global_state().set_selection(sel)
    {
        return;
    }

    let last = db_path.and_then(|p| read_state(p).last_target);
    let resolved = last
        .as_deref()
        .and_then(|l| resolve_target(db, Some(l)).ok());
    let sel = match resolved {
        Some(ResolvedTarget::Ok {
            collection_key: Some(ck),
            ..
        }) => json!({ "kind": "collection", "key": ck }),
        _ => json!({ "kind": "library" }),
    };
    global_state().set_selection(&sel);
}

fn is_library_free(method: &str) -> bool {
    matches!(method, "ping" | "getClientHostnames" | "proxies")
}

fn is_translator_method(method: &str) -> bool {
    matches!(method, "getTranslators" | "getTranslatorCode")
}

fn is_session_mutating(method: &str) -> bool {
    matches!(
        method,
        "saveItems"
            | "saveSnapshot"
            | "saveSingleFile"
            | "saveAttachment"
            | "saveStandaloneAttachment"
            | "saveAttachmentFromResolver"
            | "updateSession"
            | "import"
    )
}

fn is_session_action(method: &str) -> bool {
    matches!(method, "sessionItems" | "trashSession" | "cancelSession")
}

fn is_session_reading(method: &str) -> bool {
    matches!(
        method,
        "saveSingleFile"
            | "saveAttachment"
            | "saveAttachmentFromResolver"
            | "updateSession"
            | "getRecognizedItem"
    )
}

fn is_selection_method(method: &str) -> bool {
    matches!(
        method,
        "getSelectedCollection"
            | "saveItems"
            | "saveSnapshot"
            | "saveStandaloneAttachment"
            | "import"
    )
}

fn is_attachment_creating_method(method: &str) -> bool {
    matches!(
        method,
        "saveSingleFile" | "saveAttachment" | "saveStandaloneAttachment"
    )
}

fn parse_query_map(query: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(q) = query.map(|s| s.trim_start_matches('?')).filter(|s| !s.is_empty()) else {
        return map;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(decode_query(k), decode_query(v));
    }
    map
}

fn decode_query(s: &str) -> String {
    let bytes = s.replace('+', " ");
    let b = bytes.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(hi), Some(lo)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn json_str_or_num(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn session_id_of(msg: &WireRequest) -> Option<String> {
    let q = parse_query_map(msg.query.as_deref());
    if let Some(s) = q
        .get("sessionID")
        .or_else(|| q.get("session"))
        .filter(|s| !s.is_empty())
    {
        return Some(s.clone());
    }
    if let Some(hdrs) = &msg.headers
        && let Some((_, meta_raw)) = hdrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("x-metadata"))
    {
        let decoded = decode_rfc2047(meta_raw);
        if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&decoded)
            && let Some(sid) = m.get("sessionID").and_then(json_str_or_num)
        {
            return Some(sid);
        }
    }
    if let Some(WireBody::Text { text }) = &msg.body
        && let Ok(Value::Object(m)) = serde_json::from_str::<Value>(text)
        && let Some(sid) = m.get("sessionID").and_then(json_str_or_num)
    {
        return Some(sid);
    }
    None
}

fn load_sessions_for(db_path: Option<&str>, msg: &WireRequest) {
    let Some(path) = db_path else {
        return;
    };
    let Some(id) = session_id_of(msg) else {
        return;
    };
    if global_sessions().get(&id).is_some() {
        return;
    }
    if let Some(saved) = read_state(path).sessions
        && !saved.is_empty()
    {
        global_sessions().import_all(saved);
    }
}

fn save_sessions(db_path: Option<&str>) {
    let Some(path) = db_path else {
        return;
    };
    let mine = global_sessions().export_all();
    write_state(path, |mut cur| {
        cur.sessions = Some(merge_sessions(cur.sessions.as_deref(), &mine));
        cur
    });
}

/// Every upload uid a body refers to (so the host can free the ones a request never consumed).
pub fn upload_ids_of(body: Option<&WireBody>) -> Vec<String> {
    let Some(b) = body else {
        return Vec::new();
    };
    match b {
        WireBody::Upload { uid } => vec![uid.clone()],
        WireBody::Form { fields } => fields
            .values()
            .filter_map(|f| match f {
                WireField::Upload { upload, .. } => Some(upload.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn take_upload(uploads: &mut HashMap<String, Vec<u8>>, uid: &str) -> Result<Vec<u8>, String> {
    uploads
        .remove(uid)
        .ok_or_else(|| format!("unknown upload {uid}"))
}

/// Percent-escape `"`, CR and LF so a name/filename cannot break out of the
/// quoted Content-Disposition parameter or inject headers (browser behaviour).
fn no_crlf(s: &str) -> bool {
    !s.contains(|c| c == '\r' || c == '\n')
}

fn escape_disposition_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("%22"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            c => out.push(c),
        }
    }
    out
}

fn build_multipart_body(
    fields: &BTreeMap<String, WireField>,
    uploads: &mut HashMap<String, Vec<u8>>,
) -> Result<(String, Vec<u8>), String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let boundary = format!("----ZnHostBoundary{}", SEQ.fetch_add(1, Ordering::Relaxed));
    let mut out = Vec::new();

    for (name, field) in fields {
        let name = &escape_disposition_param(name);
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\n");

        match field {
            WireField::Text { text } => {
                out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                );
                out.extend_from_slice(text.as_bytes());
            }
            WireField::Upload {
                upload,
                content_type,
                filename,
                as_text,
            } => {
                let bytes = take_upload(uploads, upload)?;
                if as_text == &Some(true) {
                    out.extend_from_slice(
                        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                            .as_bytes(),
                    );
                    out.extend_from_slice(String::from_utf8_lossy(&bytes).as_bytes());
                } else {
                    let fname = escape_disposition_param(filename.as_deref().unwrap_or(name.as_str()));
                    out.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\n"
                        )
                        .as_bytes(),
                    );
                    if let Some(ct) = content_type.as_deref().filter(|s| !s.is_empty() && no_crlf(s)) {
                        out.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
                    }
                    out.extend_from_slice(b"\r\n");
                    out.extend_from_slice(&bytes);
                }
            }
            WireField::B64 {
                b64,
                content_type,
                filename,
            } => {
                let bytes = decode_base64(b64).map_err(|e| e.to_string())?;
                let fname = escape_disposition_param(filename.as_deref().unwrap_or(name.as_str()));
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\n"
                    )
                    .as_bytes(),
                );
                if let Some(ct) = content_type.as_deref().filter(|s| !s.is_empty() && no_crlf(s)) {
                    out.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
                }
                out.extend_from_slice(b"\r\n");
                out.extend_from_slice(&bytes);
            }
        }
        out.extend_from_slice(b"\r\n");
    }

    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    Ok((format!("multipart/form-data; boundary={boundary}"), out))
}

fn body_to_bytes(
    body: Option<&WireBody>,
    uploads: &mut HashMap<String, Vec<u8>>,
) -> Result<(Option<Vec<u8>>, Option<String>), String> {
    let Some(b) = body else {
        return Ok((None, None));
    };
    match b {
        WireBody::Text { text } => Ok((Some(text.as_bytes().to_vec()), None)),
        WireBody::B64 { data } => {
            let bytes = decode_base64(data).map_err(|e| e.to_string())?;
            Ok((Some(bytes), None))
        }
        WireBody::Upload { uid } => {
            let bytes = take_upload(uploads, uid)?;
            Ok((Some(bytes), None))
        }
        WireBody::Form { fields } => {
            let (ct, bytes) = build_multipart_body(fields, uploads)?;
            Ok((Some(bytes), Some(ct)))
        }
    }
}

fn done_result(status: u16, text: impl Into<Vec<u8>>, content_type: &str) -> HostResult {
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".to_owned(), content_type.to_owned());
    headers.insert(
        "X-Zotero-Version".to_owned(),
        ZOTERO_VERSION_HEADER.to_owned(),
    );
    HostResult {
        status,
        headers,
        body: text.into(),
    }
}

fn done_json(status: u16, val: &Value) -> HostResult {
    done_result(
        status,
        serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec()),
        "application/json",
    )
}

/// Reveal options from a `revealInApp` body: `open` plus an optional `openAttachment` key.
/// A named attachment implies `open`, because the app only opens an attachment on `open`.
pub(crate) fn reveal_options_from_body(parsed: &Value) -> RevealOptions<'static> {
    let open_attachment = parsed
        .get("openAttachment")
        .or_else(|| parsed.get("open_attachment"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned);
    let open =
        parsed.get("open").and_then(Value::as_bool) == Some(true) || open_attachment.is_some();
    RevealOptions {
        open,
        open_attachment,
        ..Default::default()
    }
}

fn max_item_rowid(db: &dyn SqlBackend) -> i64 {
    db.query_rows("SELECT COALESCE(MAX(rowid), 0) AS m FROM items", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_i64("m")))
        .unwrap_or(0)
}

fn newly_created_attachments(db: &dyn SqlBackend, after_rowid: i64) -> Vec<String> {
    db.query_rows(
        "SELECT a.item_key FROM attachments a JOIN items i ON i.key = a.item_key WHERE i.rowid > ? AND a.path IS NOT NULL",
        &[SqlValue::Integer(after_rowid)],
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|r| r.get_str("item_key").map(str::to_owned))
    .collect()
}

pub fn handle_request(
    env: &mut HostEnv<'_>,
    msg: &WireRequest,
    uploads: &mut HashMap<String, Vec<u8>>,
) -> HostResult {
    let method = msg.method.as_str();
    let http = if msg.http.as_deref() == Some("GET") {
        "GET"
    } else {
        "POST"
    };
    let path = format!("/connector/{method}");

    // 1. Browser library / reader /api/* requests
    if method == "api" {
        let mut headers = msg.headers.clone().unwrap_or_default();
        let (body, multipart_ct) = match body_to_bytes(msg.body.as_ref(), uploads) {
            Ok(v) => v,
            Err(e) => return done_json(400, &json!({ "error": e })),
        };
        if let Some(ct) = multipart_ct {
            headers.retain(|k, _| !k.eq_ignore_ascii_case("content-type"));
            headers.insert("Content-Type".to_owned(), ct);
        }
        let db_path_copy = env.db_path.map(str::to_owned);
        let tracker = env.extractions.clone();
        let mut extract_cb = |db: &RusqliteBackend, key: &str| {
            schedule_fulltext_extraction(db, db_path_copy.as_deref(), tracker.as_ref(), key);
        };
        let res = forward_api(
            env.db,
            ApiCall {
                http: msg.http.clone().unwrap_or_else(|| "GET".to_owned()),
                path: msg.path.clone().unwrap_or_default(),
                headers,
                body,
            },
            Some(&mut extract_cb),
        );
        return HostResult {
            status: res.status,
            headers: res.headers,
            body: res.body,
        };
    }

    // 2. "Open in Zinc"
    if method == "revealInApp" {
        let parsed: Value = match &msg.body {
            Some(WireBody::Text { text }) => serde_json::from_str(text).unwrap_or(Value::Null),
            _ => Value::Null,
        };
        let key = parsed.get("key").and_then(Value::as_str);
        let r = reveal_in_app(env.app_port, key, reveal_options_from_body(&parsed));
        return done_json(r.status, &serde_json::to_value(r.body).unwrap_or(Value::Null));
    }

    // 2b. Per-user local HTTP API access token for the paired Zinc browser extension.
    if method == "apiToken" {
        return match crate::token::load_api_token() {
            Some(token) => done_json(200, &json!({ "token": token })),
            None => done_json(
                404,
                &json!({ "error": "Zinc Desktop access token not found" }),
            ),
        };
    }

    // 3. "Move your browser library into Zinc"
    if method == "importBrowserLibrary" {
        let zip = match &msg.body {
            Some(WireBody::Upload { uid }) => match take_upload(uploads, uid) {
                Ok(b) => b,
                Err(e) => return done_json(400, &json!({ "error": e })),
            },
            Some(WireBody::B64 { data }) => match decode_base64(data) {
                Ok(b) => b,
                Err(e) => return done_json(400, &json!({ "error": e.to_string() })),
            },
            _ => {
                return done_json(
                    400,
                    &json!({ "error": "the zip must be sent as an upload" }),
                )
            }
        };
        let db = match env.db.get_db() {
            Ok(d) => d,
            Err(e) => return done_json(500, &json!({ "error": e })),
        };
        return match import_browser_library(db, &zip) {
            Ok(res) => done_json(200, &serde_json::to_value(res).unwrap_or(Value::Null)),
            Err(ImportFailure::Import(e)) => done_json(e.status, &json!({ "error": e.message })),
            Err(ImportFailure::Core(e)) => {
                if is_busy_error(&e) {
                    done_json(503, &json!({ "error": BUSY_MESSAGE }))
                } else {
                    eprintln!("[host] importBrowserLibrary failed: {e}");
                    done_json(500, &json!({ "error": e.to_string() }))
                }
            }
        };
    }

    // 4. Save popup actions
    if is_session_action(method) {
        let Some(id) = session_id_of(msg) else {
            return done_json(400, &json!({ "error": "sessionID required" }));
        };
        let db = match env.db.get_db() {
            Ok(d) => d,
            Err(e) => return done_json(500, &json!({ "error": e })),
        };
        load_sessions_for(env.db_path, msg);
        let r = match method {
            "sessionItems" => session_items(db, &id),
            "trashSession" => trash_session(db, &id),
            _ => cancel_session(db, &id),
        };
        return match r {
            Ok(res) => done_json(res.status, &res.body),
            Err(e) => {
                if is_busy_error(&e) {
                    done_json(503, &json!({ "error": BUSY_MESSAGE }))
                } else {
                    done_json(500, &json!({ "error": e.to_string() }))
                }
            }
        };
    }

    // 5. Bundled translators
    if is_translator_method(method) {
        if method == "getTranslators" {
            return match translator_metadata(env.db_path) {
                None => done_json(
                    404,
                    &json!({ "error": "NOT_IMPLEMENTED", "method": method }),
                ),
                Some(meta) => done_result(200, meta.into_bytes(), "application/json"),
            };
        }
        let id = match &msg.body {
            Some(WireBody::Text { text }) => serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|v| v.get("translatorID").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let code = if id.is_empty() {
            None
        } else {
            translator_code(env.db_path, &id)
        };
        return match code {
            None => done_json(
                404,
                &json!({ "error": "TRANSLATOR_NOT_FOUND", "method": method }),
            ),
            Some(c) => done_result(200, c.into_bytes(), "text/plain"),
        };
    }

    // 6. Standard Zotero connector endpoints
    let sid = if is_session_mutating(method) {
        session_id_of(msg)
    } else {
        None
    };
    if is_cancelled(sid.as_deref()) {
        return done_json(
            409,
            &json!({ "error": "SESSION_CANCELLED", "sessionID": sid }),
        );
    }

    let mut headers = msg.headers.clone().unwrap_or_default();
    let (body_bytes, multipart_ct) = match body_to_bytes(msg.body.as_ref(), uploads) {
        Ok(v) => v,
        Err(e) => return done_json(400, &json!({ "error": e })),
    };
    if let Some(ct) = multipart_ct {
        headers.retain(|k, _| !k.eq_ignore_ascii_case("content-type"));
        headers.insert("Content-Type".to_owned(), ct);
    }

    let api_req = ApiRequest {
        method: http.to_owned(),
        path: path.clone(),
        query: parse_query_map(msg.query.as_deref()),
        headers,
        body: if http == "GET" { None } else { body_bytes },
    };

    let noop = NoopSqlBackend;
    let res = if is_library_free(method) {
        let clock = SystemClock;
        let ctx = ConnectorCtx {
            db: &noop,
            fs: &NativeFs,
            http: &DisabledHttpBackend,
            state: global_state(),
            sessions: global_sessions(),
            db_file: env.db_path,
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: Some(&clock),
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };
        match route_connector_api(&ctx, &api_req) {
            Some(r) => r,
            None => {
                return done_json(
                    404,
                    &json!({ "error": "NOT_IMPLEMENTED", "method": method }),
                )
            }
        }
    } else {
        let db = match env.db.get_db() {
            Ok(d) => d,
            Err(e) => return done_json(500, &json!({ "error": e })),
        };
        if is_session_reading(method) {
            load_sessions_for(env.db_path, msg);
        }
        if is_selection_method(method) {
            refresh_selection(db, env.db_path, env.app_port);
            leave_group_selection(db, global_state());
        }
        let before_rowid = if is_attachment_creating_method(method) {
            max_item_rowid(db)
        } else {
            0
        };

        let clock = SystemClock;
        let ctx = ConnectorCtx {
            db,
            fs: &NativeFs,
            http: &DisabledHttpBackend,
            state: global_state(),
            sessions: global_sessions(),
            db_file: env.db_path,
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: Some(&clock),
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };
        let r = match route_connector_api(&ctx, &api_req) {
            Some(r) => r,
            None => {
                return done_json(
                    404,
                    &json!({ "error": "NOT_IMPLEMENTED", "method": method }),
                )
            }
        };

        if r.status == 201 && is_attachment_creating_method(method) {
            for att_key in newly_created_attachments(db, before_rowid) {
                schedule_fulltext_extraction(db, env.db_path, env.extractions.as_ref(), &att_key);
            }
        }

        if method == "updateSession" && r.status == 200
            && let Some(dbp) = env.db_path
        {
            let target = match &msg.body {
                Some(WireBody::Text { text }) => serde_json::from_str::<Value>(text)
                    .ok()
                    .and_then(|v| v.get("target").and_then(Value::as_str).map(str::to_owned)),
                _ => None,
            };
            if let Ok(ResolvedTarget::Ok { collection_key, .. }) =
                resolve_target(db, target.as_deref())
            {
                let next_target = match collection_key {
                    Some(ck) => format!("C{ck}"),
                    None => "L1".to_owned(),
                };
                write_state(dbp, |mut cur| {
                    cur.last_target = Some(next_target);
                    cur
                });
            }
        }

        if is_cancelled(sid.as_deref())
            && let Some(ref s) = sid
        {
            let _ = trash_session(db, s);
        }
        if is_session_mutating(method) {
            save_sessions(env.db_path);
        }

        r
    };

    let mut out_headers = res.headers;
    out_headers.insert(
        "X-Zotero-Version".to_owned(),
        ZOTERO_VERSION_HEADER.to_owned(),
    );
    HostResult {
        status: res.status,
        headers: out_headers,
        body: res.body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn header_values_sent_as_numbers_are_read_as_text() {
        // what the extension sends: Zotero's connector code has the API version as a number
        let req: WireRequest = serde_json::from_value(json!({
            "t": "req", "id": 3, "method": "ping", "http": "GET", "query": "",
            "headers": {"X-Zotero-Connector-API-Version": 3, "X-Flag": true, "X-None": null, "Content-Type": "application/json"}
        }))
        .expect("a request with number headers is accepted");
        let h = req.headers.unwrap();
        assert_eq!(h["X-Zotero-Connector-API-Version"], "3");
        assert_eq!(h["X-Flag"], "true");
        assert!(!h.contains_key("X-None"));
        assert_eq!(h["Content-Type"], "application/json");
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zn-host-dispatch-{tag}-{}-{id}",
                std::process::id()
            ));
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

    fn tiny_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 18 Tf 72 700 Td ({text}) Tj ET");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.length_or_len());
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1));
        for off in offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }

    trait StrLen {
        fn length_or_len(&self) -> usize;
    }
    impl StrLen for String {
        fn length_or_len(&self) -> usize {
            self.len()
        }
    }

    fn req(method: &str) -> WireRequest {
        WireRequest {
            t: "req".into(),
            id: json!(1),
            method: method.into(),
            http: Some("POST".into()),
            path: None,
            query: None,
            headers: Some(BTreeMap::from([(
                "X-Zotero-Connector-API-Version".into(),
                "3".into(),
            )])),
            body: None,
        }
    }

    #[test]
    fn reveal_in_app_body_keeps_open_attachment() {
        let opts =
            reveal_options_from_body(&json!({"key": "ABCD2345", "openAttachment": " PDF0001 "}));
        assert!(opts.open);
        assert_eq!(opts.open_attachment.as_deref(), Some("PDF0001"));

        let snake =
            reveal_options_from_body(&json!({"key": "ABCD2345", "open_attachment": "PDF0002"}));
        assert_eq!(snake.open_attachment.as_deref(), Some("PDF0002"));

        let plain = reveal_options_from_body(&json!({"key": "ABCD2345", "open": true}));
        assert!(plain.open);
        assert_eq!(plain.open_attachment, None);

        let blank = reveal_options_from_body(&json!({"key": "ABCD2345", "openAttachment": "  "}));
        assert!(!blank.open);
        assert_eq!(blank.open_attachment, None);
    }

    #[test]
    fn library_free_calls_never_open_db() {
        let tmp = TempDir::new("libfree");
        let db_path = tmp.0.join("never.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        struct PanicDb(bool);
        impl DbSource for PanicDb {
            fn get_db(&mut self) -> Result<&RusqliteBackend, String> {
                self.0 = true;
                Err("should not open".into())
            }
        }
        let mut pdb = PanicDb(false);
        let mut env = HostEnv {
            db: &mut pdb,
            db_path: Some(&db_str),
            app_port: 0,
            extractions: None,
        };
        let mut uploads = HashMap::new();

        let mut ping_req = req("ping");
        ping_req.http = Some("GET".into());
        assert_eq!(handle_request(&mut env, &ping_req, &mut uploads).status, 200);

        let mut ping_post = req("ping");
        ping_post.body = Some(WireBody::Text { text: "{}".into() });
        let r = handle_request(&mut env, &ping_post, &mut uploads);
        assert_eq!(r.status, 200);
        let j: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(j["prefs"]["supportsAttachmentUpload"], true);

        let hosts = handle_request(&mut env, &req("getClientHostnames"), &mut uploads);
        assert_eq!(hosts.status, 200);
        assert_eq!(hosts.body, b"[]");
        assert!(!pdb.0);
        assert!(!db_path.exists());
    }

    #[test]
    fn a_save_stays_in_my_library_when_the_last_target_is_in_a_group() {
        let dir = TempDir::new("group");
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        db.execute_batch(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable) VALUES(2, 'group', 98, 'Lab', 1, 1);
             INSERT INTO collections(key, name, library_id) VALUES('GROUPCO1', 'Papers', 2);",
        )
        .unwrap();
        write_state(&db_str, |mut state| {
            state.last_target = Some("CGROUPCO1".into());
            state
        });
        let mut source = &db;
        let mut env = HostEnv { db: &mut source, db_path: Some(&db_str), app_port: 0, extractions: None };
        let mut save = req("saveItems");
        let item = json!({ "id": "i1", "itemType": "book", "title": "Kept private" });
        save.body = Some(WireBody::Text { text: json!({ "sessionID": "S_GROUP", "items": [item] }).to_string() });
        assert_eq!(handle_request(&mut env, &save, &mut HashMap::new()).status, 201);
        let rows = db.query_rows("SELECT library_id FROM items WHERE title = 'Kept private'", &[]).unwrap();
        assert_eq!(rows[0].get_i64("library_id"), Some(1));
    }

    #[test]
    fn save_items_attachment_and_hayro_fulltext_extraction() {
        let tmp = TempDir::new("save");
        let db_path = tmp.0.join("library.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let tracker = ExtractionTracker::new();

        let mut db_src = &db;
        let mut env = HostEnv {
            db: &mut db_src,
            db_path: Some(&db_str),
            app_port: 0,
            extractions: Some(Arc::clone(&tracker)),
        };
        let mut uploads = HashMap::new();

        let mut save_r = req("saveItems");
        save_r.body = Some(WireBody::Text {
            text: json!({
                "sessionID": "S_HAYRO",
                "items": [{
                    "id": "i1",
                    "itemType": "journalArticle",
                    "title": "Hayro Test Article",
                    "attachments": []
                }]
            })
            .to_string(),
        });
        assert_eq!(handle_request(&mut env, &save_r, &mut uploads).status, 201);

        uploads.insert("u_pdf".into(), tiny_pdf("Zebra pangolin xylophone"));
        let mut att_r = req("saveAttachment");
        att_r.query = Some("sessionID=S_HAYRO".into());
        att_r.headers.as_mut().unwrap().insert(
            "X-Metadata".into(),
            json!({
                "id": "att1",
                "url": "https://example.org/ft.pdf",
                "contentType": "application/pdf",
                "parentItemID": "i1",
                "title": "FT"
            })
            .to_string(),
        );
        att_r.headers
            .as_mut()
            .unwrap()
            .insert("Content-Type".into(), "application/pdf".into());
        att_r.body = Some(WireBody::Upload {
            uid: "u_pdf".into(),
        });
        assert_eq!(handle_request(&mut env, &att_r, &mut uploads).status, 201);

        assert!(tracker.wait_drain(Duration::from_secs(10)));
        let rows = db
            .query_rows("SELECT content FROM fulltext", &[])
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]
            .get_str("content")
            .unwrap()
            .contains("pangolin"));
    }

    #[test]
    fn api_token_method_never_opens_db() {
        struct PanicDb(bool);
        impl DbSource for PanicDb {
            fn get_db(&mut self) -> Result<&RusqliteBackend, String> {
                self.0 = true;
                Err("db must not be opened for apiToken".to_owned())
            }
        }
        let mut pdb = PanicDb(false);
        let mut env = HostEnv {
            db: &mut pdb,
            db_path: None,
            app_port: 0,
            extractions: None,
        };
        let mut uploads = HashMap::new();
        let res = handle_request(&mut env, &req("apiToken"), &mut uploads);
        assert!(res.status == 200 || res.status == 404, "status {}", res.status);
        assert!(!pdb.0, "apiToken must not touch the SQLite database");
    }
}
