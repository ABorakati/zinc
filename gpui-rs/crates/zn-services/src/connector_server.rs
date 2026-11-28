//! In-process local HTTP server (`tiny_http`) for Zotero Browser Connector,
//! Better BibTeX JSON-RPC, MCP (`/mcp`), library API (`/api/items`), and UI reveal triggers.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tiny_http::{Header, ListenAddr, Request, Response, Server, StatusCode};
use zn_base::traits::SqlBackend;
use zn_base::types::{ApiRequest, ApiResponse};
use zn_connector::connector::handlers::{ConnectorCtx, DisabledHttpBackend, route_connector_api};
use zn_connector::connector::items::save_translated_item;
use zn_connector::connector::session::SessionManager;
use zn_connector::connector::state::ConnectorState;
use zn_core::http::route_core_api;
use zn_db::db::items::{ListOptions, list_items};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;
use zn_mcp::mcp::http::handle_mcp;
use zn_zport::bbt_rpc::{NoopBbtHost, handle_bbt_request, handle_rpc, rpc_parse_error};

/// Standard Zotero / Zinc local connector port.
pub const DEFAULT_CONNECTOR_PORT: u16 = 23119;

/// Maximum incoming HTTP request body size (32 MiB).
const MAX_REQUEST_BODY_BYTES: u64 = 32 * 1024 * 1024;

/// Request from Word, browser extension, or external tool to reveal/select an item in GPUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevealRequest {
    pub item_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_attachment: Option<String>,
}

/// Events produced by the local HTTP server for the GPUI UI thread to poll via `drain_events()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConnectorEvent {
    /// One or more items were saved via `POST /connector/saveItems`.
    ItemsSaved {
        keys: Vec<String>,
        titles: Vec<String>,
        raw_items: Vec<Value>,
    },
    /// An external tool requested revealing/opening an item via `POST /api/ui/reveal`.
    Reveal(RevealRequest),
}

/// Configuration for [`ConnectorServerHandle::start`].
#[derive(Debug, Clone)]
pub struct ConnectorServerConfig {
    /// Preferred loopback port (default: `23119`; pass `0` for an OS-assigned ephemeral port).
    pub port: u16,
    /// When `port != 0` is busy, automatically bind `127.0.0.1:0` instead of failing startup.
    pub fallback_ephemeral: bool,
    /// Optional SQLite database path. When `None` or `":memory:"`, uses an in-memory Zinc DB.
    pub db_path: Option<String>,
}

impl Default for ConnectorServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_CONNECTOR_PORT,
            fallback_ephemeral: true,
            db_path: None,
        }
    }
}

/// Running handle to Zinc's in-process background HTTP server.
///
/// Dropping the handle signals shutdown, unblocks the listener loop, and joins the worker thread.
pub struct ConnectorServerHandle {
    port: u16,
    bind_addr: String,
    db_path: Option<String>,
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    thread: Option<JoinHandle<()>>,
}

impl ConnectorServerHandle {
    /// Start the local HTTP server on `127.0.0.1:<cfg.port>` (falling back to an ephemeral port
    /// when `cfg.fallback_ephemeral` is true and the preferred port is occupied).
    pub fn start(cfg: ConnectorServerConfig) -> Result<Self> {
        let preferred_addr = format!("127.0.0.1:{}", cfg.port);
        let server = match Server::http(&preferred_addr) {
            Ok(srv) => srv,
            Err(primary_err) => {
                if cfg.fallback_ephemeral && cfg.port != 0 {
                    log::warn!(
                        "zn-services: port {} busy ({}); falling back to ephemeral loopback port",
                        cfg.port,
                        primary_err
                    );
                    Server::http("127.0.0.1:0")
                        .map_err(|e| anyhow::anyhow!("failed to bind fallback HTTP server: {e}"))?
                } else {
                    return Err(anyhow::anyhow!(
                        "failed to bind local HTTP server on {}: {}",
                        preferred_addr,
                        primary_err
                    ));
                }
            }
        };

        let port = match server.server_addr() {
            ListenAddr::IP(sock) => sock.port(),
            #[cfg(unix)]
            ListenAddr::Unix(_) => 0,
        };
        let bind_addr = format!("127.0.0.1:{port}");
        let server = Arc::new(server);
        let stop = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::<ConnectorEvent>::new()));

        let worker_server = Arc::clone(&server);
        let worker_stop = Arc::clone(&stop);
        let worker_events = Arc::clone(&events);
        let worker_db_path = cfg.db_path.clone();

        let thread = thread::Builder::new()
            .name(format!("zn-connector-http-{port}"))
            .spawn(move || {
                run_server_loop(worker_server, worker_stop, worker_events, worker_db_path);
            })
            .context("failed to spawn zn-services HTTP server thread")?;

        Ok(Self {
            port,
            bind_addr,
            db_path: cfg.db_path,
            stop,
            server,
            events,
            thread: Some(thread),
        })
    }

    /// The bound TCP port on `127.0.0.1`.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Base URL such as `http://127.0.0.1:23119`.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.bind_addr)
    }

    /// Configured database path, if file-backed.
    pub fn db_path(&self) -> Option<&str> {
        self.db_path.as_deref()
    }

    /// True while the background thread has not been stopped.
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.thread.is_some()
    }

    /// Number of queued events waiting to be drained by the UI.
    pub fn pending_events(&self) -> usize {
        self.events.lock().map(|q| q.len()).unwrap_or(0)
    }

    /// Drain all pending connector/reveal events accumulated since the last poll.
    pub fn drain_events(&self) -> Vec<ConnectorEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Signal the server thread to exit and wait for it to finish cleanly.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ConnectorServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn open_server_db(db_path: Option<&str>) -> Option<RusqliteBackend> {
    match db_path {
        Some(path) if !path.trim().is_empty() && path != ":memory:" => {
            match RusqliteBackend::open_library(path) {
                Ok(db) => Some(db),
                Err(e) => {
                    log::error!("zn-services: failed to open SQLite library at {path}: {e}");
                    RusqliteBackend::open_library(":memory:").ok()
                }
            }
        }
        _ => RusqliteBackend::open_library(":memory:").ok(),
    }
}

fn run_server_loop(
    server: Arc<Server>,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    db_path: Option<String>,
) {
    let Some(db) = open_server_db(db_path.as_deref()) else {
        log::error!("zn-services: unable to initialize SQLite backend for HTTP server");
        return;
    };
    let connector_state = ConnectorState::new();
    let sessions = SessionManager::new();

    while !stop.load(Ordering::Relaxed) {
        let request = match server.recv_timeout(Duration::from_millis(150)) {
            Ok(Some(req)) => req,
            Ok(None) => continue,
            Err(e) => {
                if !stop.load(Ordering::Relaxed) {
                    log::debug!("zn-services: HTTP recv loop ended: {e}");
                }
                break;
            }
        };

        let response = dispatch_http_request(
            &db,
            db_path.as_deref(),
            &connector_state,
            &sessions,
            &events,
            request,
        );
        if let Err(e) = response {
            log::debug!("zn-services: failed sending HTTP response: {e}");
        }
    }
}

fn dispatch_http_request(
    db: &RusqliteBackend,
    db_path: Option<&str>,
    connector_state: &ConnectorState,
    sessions: &SessionManager,
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    mut req: Request,
) -> std::io::Result<()> {
    let method = req.method().as_str().to_ascii_uppercase();
    let raw_url = req.url().to_owned();
    let (path, raw_query) = match raw_url.split_once('?') {
        Some((p, q)) => (p.to_owned(), Some(q.to_owned())),
        None => (raw_url, None),
    };
    let query = parse_query_map(raw_query.as_deref());

    let mut headers = BTreeMap::new();
    for h in req.headers() {
        headers.insert(h.field.to_string().to_ascii_lowercase(), h.value.to_string());
    }

    let mut body_bytes = Vec::new();
    let _ = req
        .as_reader()
        .take(MAX_REQUEST_BODY_BYTES)
        .read_to_end(&mut body_bytes);

    let api_req = ApiRequest {
        method: method.clone(),
        path: path.clone(),
        query: query.clone(),
        headers,
        body: if body_bytes.is_empty() {
            None
        } else {
            Some(body_bytes)
        },
    };

    let api_res = route_request(
        db,
        db_path,
        connector_state,
        sessions,
        events,
        &api_req,
        raw_query.as_deref(),
    );

    let mut resp = Response::from_data(api_res.body).with_status_code(StatusCode(api_res.status));
    for (k, v) in api_res.headers {
        if let Ok(hdr) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            resp = resp.with_header(hdr);
        }
    }
    req.respond(resp)
}

fn route_request(
    db: &RusqliteBackend,
    db_path: Option<&str>,
    connector_state: &ConnectorState,
    sessions: &SessionManager,
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    req: &ApiRequest,
    raw_query: Option<&str>,
) -> ApiResponse {
    let method = req.method.as_str();
    let path = req.path.as_str();

    // 1. Connector Ping (JSON response tailored for GPUI + Zotero Connector)
    if path == "/connector/ping" {
        if method == "GET" || method == "HEAD" {
            return json_resp(
                200,
                &json!({
                    "zinc": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "gpui": true
                }),
            );
        }
        if method == "POST" {
            return json_resp(
                200,
                &json!({
                    "zinc": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "gpui": true,
                    "prefs": {
                        "automaticSnapshots": true,
                        "downloadAssociatedFiles": true,
                        "supportsAttachmentUpload": true,
                        "supportsTagsAutocomplete": true,
                        "canUserAddNote": true
                    }
                }),
            );
        }
    }

    // 2. Connector Save Items -> persist to SQLite AND push ConnectorEvent::ItemsSaved
    if path == "/connector/saveItems" && method == "POST" {
        return handle_save_items(db, events, req);
    }

    // 3. Other /connector/* endpoints delegated to zn-connector
    if path.starts_with("/connector/") {
        let http = DisabledHttpBackend;
        let ctx = ConnectorCtx {
            db,
            fs: &NativeFs,
            http: &http,
            state: connector_state,
            sessions,
            db_file: db_path,
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: None,
            recognize: None,
        };
        if let Some(res) = route_connector_api(&ctx, req) {
            return res;
        }
    }

    // 4. Library Items listing (`GET /api/items?q=...&limit=...`)
    if path == "/api/items" && method == "GET" {
        return handle_list_items(db, req);
    }

    // 5. Better BibTeX JSON-RPC (`POST /api/bbt/rpc` and `/better-bibtex/*`)
    if path == "/api/bbt/rpc" && method == "POST" {
        return handle_bbt_json_rpc(db, req);
    }
    if path.starts_with("/better-bibtex/") {
        let mut host = NoopBbtHost;
        if let Some(res) = handle_bbt_request(db, &NativeFs, &mut host, req, raw_query) {
            return res;
        }
    }

    // 6. UI Reveal trigger (`POST /api/ui/reveal`)
    if path == "/api/ui/reveal" && method == "POST" {
        return handle_ui_reveal(events, req);
    }

    // 7. MCP Streamable HTTP (`POST /mcp`)
    if path == "/mcp" {
        if let Some(res) = handle_mcp(db, req) {
            return res;
        }
    }

    // 8. Remaining core library API routes (`/api/collections`, `/api/tags`, `/api/search`, `/api/duplicates`, etc.)
    if let Some(res) = route_core_api(db, req) {
        return res;
    }

    json_resp(404, &json!({ "error": "not found", "path": path }))
}

fn handle_save_items(
    db: &dyn SqlBackend,
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    req: &ApiRequest,
) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let parsed: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
        Err(e) => {
            return json_resp(400, &json!({ "error": format!("invalid JSON body: {e}") }));
        }
    };

    let items_slice: Vec<Value> = match &parsed {
        Value::Object(map) => match map.get("items").and_then(Value::as_array) {
            Some(arr) => arr.clone(),
            None => {
                if map.contains_key("itemType") || map.contains_key("title") {
                    vec![parsed.clone()]
                } else {
                    return json_resp(400, &json!({ "error": "items must be an array" }));
                }
            }
        },
        Value::Array(arr) => arr.clone(),
        _ => return json_resp(400, &json!({ "error": "items must be an array" })),
    };

    let mut saved_keys = Vec::with_capacity(items_slice.len());
    let mut saved_titles = Vec::with_capacity(items_slice.len());

    for raw in &items_slice {
        let Some(obj) = raw.as_object() else {
            continue;
        };
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match save_translated_item(db, obj, None, &[], None) {
            Ok(saved) => {
                saved_keys.push(saved.key);
                saved_titles.push(title);
            }
            Err(e) => {
                log::warn!("zn-services: failed saving connector item: {e}");
                return json_resp(500, &json!({ "error": format!("failed to save item: {e}") }));
            }
        }
    }

    if let Ok(mut queue) = events.lock() {
        queue.push(ConnectorEvent::ItemsSaved {
            keys: saved_keys.clone(),
            titles: saved_titles,
            raw_items: items_slice,
        });
    }

    json_resp(
        201,
        &json!({
            "saved": saved_keys,
            "count": saved_keys.len()
        }),
    )
}

fn handle_list_items(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let limit = req
        .query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|n| n.clamp(1, 1000));
    let offset = req
        .query
        .get("offset")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|n| n.max(0));
    let library = req
        .query
        .get("library")
        .and_then(|s| s.parse::<i64>().ok());

    let opts = ListOptions {
        library,
        collection: req.query.get("collection").cloned(),
        tag: req.query.get("tag").cloned(),
        q: req.query.get("q").cloned(),
        sort: req.query.get("sort").cloned(),
        dir: req.query.get("dir").cloned(),
        limit,
        offset,
        ..Default::default()
    };

    match list_items(db, &opts) {
        Ok(list) => json_resp(200, &list),
        Err(e) => json_resp(400, &json!({ "error": e.to_string() })),
    }
}

fn handle_bbt_json_rpc(db: &dyn SqlBackend, req: &ApiRequest) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let body: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
        Err(e) => return json_resp(200, &rpc_parse_error(&e.to_string())),
    };
    let mut host = NoopBbtHost;
    let rpc_resp = handle_rpc(db, &NativeFs, &mut host, &body, false);
    json_resp(200, &rpc_resp)
}

fn handle_ui_reveal(
    events: &Arc<Mutex<Vec<ConnectorEvent>>>,
    req: &ApiRequest,
) -> ApiResponse {
    let raw_bytes = req.body.as_deref().unwrap_or(&[]);
    let val: Value = match serde_json::from_slice(raw_bytes) {
        Ok(v) => v,
        Err(e) => return json_resp(400, &json!({ "error": format!("invalid JSON: {e}") })),
    };

    let item_key = val
        .get("itemKey")
        .or_else(|| val.get("item_key"))
        .or_else(|| val.get("key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let Some(item_key) = item_key else {
        return json_resp(400, &json!({ "error": "missing itemKey" }));
    };

    let open_attachment = val
        .get("openAttachment")
        .or_else(|| val.get("open_attachment"))
        .and_then(|v| match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Bool(true) => Some("primary".to_owned()),
            _ => None,
        });

    let reveal = RevealRequest {
        item_key: item_key.clone(),
        open_attachment,
    };

    if let Ok(mut queue) = events.lock() {
        queue.push(ConnectorEvent::Reveal(reveal.clone()));
    }

    json_resp(
        200,
        &json!({
            "ok": true,
            "itemKey": reveal.item_key,
            "openAttachment": reveal.open_attachment
        }),
    )
}

fn json_resp<T: Serialize>(status: u16, value: &T) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), "application/json; charset=utf-8".to_owned());
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    ApiResponse {
        status,
        headers,
        body,
    }
}

fn parse_query_map(raw_query: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(q) = raw_query else {
        return map;
    };
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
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
