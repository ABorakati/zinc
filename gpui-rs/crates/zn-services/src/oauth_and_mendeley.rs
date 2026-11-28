//! Zotero OAuth 1.0a browser callback listener and Mendeley Desktop SQLite importer.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Map, Value, json};
#[cfg(not(target_arch = "wasm32"))]
use tiny_http::{Header, ListenAddr, Response, Server, StatusCode};
use zn_base::traits::SqlBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlValue;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::collections::{
    CreateCollectionOptions, add_items_to_collection, create_collection,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::items::{CreateItemOptions, create_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::libraries::USER_LIBRARY;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::tags::add_tags;
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::import::zotero::rebuild_search_index;

use crate::http_client::percent_encode;

/// Configuration for building Zotero OAuth 1.0a authorization URLs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroOAuthConfig {
    pub consumer_key: String,
    pub consumer_secret: String,
    pub app_name: String,
    pub library_access: bool,
    pub notes_access: bool,
    pub write_access: bool,
    pub all_groups: String,
}

impl Default for ZoteroOAuthConfig {
    fn default() -> Self {
        Self {
            consumer_key: String::new(),
            consumer_secret: String::new(),
            app_name: "Zinc".to_owned(),
            library_access: true,
            notes_access: true,
            write_access: true,
            all_groups: "write".to_owned(),
        }
    }
}

/// Captured OAuth 1.0a callback tokens received from Zotero's browser redirect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthCallbackPayload {
    pub oauth_token: String,
    pub oauth_verifier: String,
}

/// Builds the Zotero OAuth 1.0a browser authorization URL using Zinc's default permissions.
pub fn build_zotero_authorize_url(request_token: &str, callback_port: u16) -> String {
    build_zotero_authorize_url_with_config(
        request_token,
        callback_port,
        &ZoteroOAuthConfig::default(),
    )
}

/// Builds the Zotero OAuth 1.0a browser authorization URL with an explicit [`ZoteroOAuthConfig`].
pub fn build_zotero_authorize_url_with_config(
    request_token: &str,
    callback_port: u16,
    cfg: &ZoteroOAuthConfig,
) -> String {
    let callback = format!("http://127.0.0.1:{callback_port}/callback");
    let app_name = if cfg.app_name.trim().is_empty() {
        "Zinc"
    } else {
        cfg.app_name.trim()
    };
    let groups = if cfg.all_groups.trim().is_empty() {
        "none"
    } else {
        cfg.all_groups.trim()
    };
    format!(
        "https://www.zotero.org/oauth/authorize?oauth_token={}&oauth_callback={}&name={}&library_access={}&notes_access={}&write_access={}&all_groups={}",
        percent_encode(request_token.trim()),
        percent_encode(&callback),
        percent_encode(app_name),
        if cfg.library_access { 1 } else { 0 },
        if cfg.notes_access { 1 } else { 0 },
        if cfg.write_access { 1 } else { 0 },
        percent_encode(groups),
    )
}

/// Running loopback HTTP listener capturing Zotero's OAuth 1.0a callback on `127.0.0.1:<port>/callback`.
#[cfg(not(target_arch = "wasm32"))]
pub struct OAuthCallbackHandle {
    port: u16,
    callback_url: String,
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
    result: Arc<Mutex<Option<OAuthCallbackPayload>>>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl OAuthCallbackHandle {
    /// Ephemeral loopback port bound by the callback listener.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Full callback URL (`http://127.0.0.1:<port>/callback`).
    pub fn callback_url(&self) -> &str {
        &self.callback_url
    }

    /// Non-blocking poll for captured `(oauth_token, oauth_verifier)`.
    pub fn poll_result(&self) -> Option<OAuthCallbackPayload> {
        self.result.lock().ok().and_then(|g| g.clone())
    }

    /// Waits up to `timeout` for the browser OAuth callback to arrive.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<OAuthCallbackPayload> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(payload) = self.poll_result() {
                return Some(payload);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    /// Stops the loopback listener and joins its worker thread.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OAuthCallbackHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(target_arch = "wasm32"))]
const QUIET_PAPER_CALLBACK_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Signed in to Zinc</title>
<style>
  :root { color-scheme: light; }
  body {
    margin: 0;
    min-height: 100vh;
    display: flex;
    align-items: center;
    justify-content: center;
    background: #FAF8F5;
    color: #1F1D1A;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  }
  .card {
    max-width: 440px;
    padding: 32px 36px;
    background: #FFFFFF;
    border: 1px solid #E7E2D8;
    border-radius: 12px;
    box-shadow: 0 8px 28px rgba(31, 29, 26, 0.06);
    text-align: center;
  }
  h1 {
    margin: 0 0 10px 0;
    font-size: 20px;
    font-weight: 600;
    letter-spacing: -0.01em;
  }
  p {
    margin: 0;
    font-size: 14px;
    line-height: 1.55;
    color: #5C574F;
  }
</style>
</head>
<body>
  <main class="card">
    <h1>Signed in to Zinc — you may close this tab</h1>
    <p>Your Zotero account authorization has been received by Zinc.</p>
  </main>
</body>
</html>"#;

/// Starts a lightweight `tiny_http` listener on `127.0.0.1:0` waiting for
/// `GET /callback?oauth_token=...&oauth_verifier=...` and responding with a Quiet Paper HTML page.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_local_oauth_callback_listener() -> Result<OAuthCallbackHandle, String> {
    let server = Server::http("127.0.0.1:0")
        .map_err(|e| format!("failed to bind local OAuth callback listener: {e}"))?;
    let port = match server.server_addr() {
        ListenAddr::IP(sock) => sock.port(),
        #[cfg(unix)]
        ListenAddr::Unix(_) => 0,
    };
    let callback_url = format!("http://127.0.0.1:{port}/callback");
    let server = Arc::new(server);
    let stop = Arc::new(AtomicBool::new(false));
    let result: Arc<Mutex<Option<OAuthCallbackPayload>>> = Arc::new(Mutex::new(None));

    let srv_bg = Arc::clone(&server);
    let stop_bg = Arc::clone(&stop);
    let res_bg = Arc::clone(&result);

    let thread = thread::Builder::new()
        .name("zn-oauth-callback".to_owned())
        .spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                let req = match srv_bg.recv_timeout(Duration::from_millis(200)) {
                    Ok(Some(r)) => r,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                let url = req.url().to_owned();
                let (path, query) = url.split_once('?').unwrap_or((&url, ""));
                if path != "/callback" {
                    let resp = Response::from_string("Not Found")
                        .with_status_code(StatusCode(404));
                    let _ = req.respond(resp);
                    continue;
                }
                let params = parse_query_params(query);
                let token = params.get("oauth_token").cloned().unwrap_or_default();
                let verifier = params.get("oauth_verifier").cloned().unwrap_or_default();
                if token.is_empty() || verifier.is_empty() {
                    let html = "<!doctype html><html><body><p>Missing oauth_token or oauth_verifier.</p></body></html>";
                    let mut resp = Response::from_string(html).with_status_code(StatusCode(400));
                    if let Ok(h) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
                        resp.add_header(h);
                    }
                    let _ = req.respond(resp);
                    continue;
                }
                if let Ok(mut guard) = res_bg.lock() {
                    *guard = Some(OAuthCallbackPayload {
                        oauth_token: token,
                        oauth_verifier: verifier,
                    });
                }
                let mut resp = Response::from_string(QUIET_PAPER_CALLBACK_HTML)
                    .with_status_code(StatusCode(200));
                if let Ok(h) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
                    resp.add_header(h);
                }
                let _ = req.respond(resp);
                break;
            }
        })
        .map_err(|e| format!("failed to spawn OAuth callback listener thread: {e}"))?;

    Ok(OAuthCallbackHandle {
        port,
        callback_url,
        stop,
        server,
        result,
        thread: Some(thread),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

#[cfg(not(target_arch = "wasm32"))]
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Stub OAuth loopback callback handle on `wasm32` targets where loopback HTTP listeners are unavailable.
#[cfg(target_arch = "wasm32")]
pub struct OAuthCallbackHandle {
    port: u16,
    callback_url: String,
}

#[cfg(target_arch = "wasm32")]
impl OAuthCallbackHandle {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn callback_url(&self) -> &str {
        &self.callback_url
    }

    pub fn poll_result(&self) -> Option<OAuthCallbackPayload> {
        None
    }

    pub fn wait_timeout(&self, _timeout: Duration) -> Option<OAuthCallbackPayload> {
        None
    }

    pub fn stop(&mut self) {}
}

#[cfg(target_arch = "wasm32")]
impl Drop for OAuthCallbackHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts a local OAuth callback listener (unavailable on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn start_local_oauth_callback_listener() -> Result<OAuthCallbackHandle, String> {
    Err(
        "Local OAuth loopback listener is not available in browser WASM builds; paste a Zotero API key directly."
            .to_owned(),
    )
}

// -----------------------------------------------------------------------------
// Mendeley Desktop SQLite Importer
// -----------------------------------------------------------------------------

/// Summary of items, authors, tags, and collections imported from a Mendeley Desktop SQLite DB.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MendeleyImportReport {
    pub items_imported: usize,
    pub authors_imported: usize,
    pub tags_imported: usize,
    pub folders_imported: usize,
    pub folder_links_imported: usize,
    pub skipped: usize,
    pub message: String,
}

/// Scans default OS locations across Windows, macOS, and Linux for Mendeley Desktop SQLite
/// library databases:
/// - Windows: `%LOCALAPPDATA%/Mendeley Ltd/Mendeley Desktop`
/// - macOS: `~/Library/Application Support/Mendeley Desktop`
/// - Linux: `~/.local/share/data/Mendeley Ltd./Mendeley Desktop`
#[cfg(not(target_arch = "wasm32"))]
pub fn detect_default_mendeley_databases() -> Vec<PathBuf> {
    let local_app_data = std::env::var("LOCALAPPDATA").ok();
    let user_profile = std::env::var("USERPROFILE").ok();
    let home = std::env::var("HOME").ok();
    let xdg_data_home = std::env::var("XDG_DATA_HOME").ok();
    let roots = default_mendeley_roots(
        local_app_data.as_deref(),
        user_profile.as_deref(),
        home.as_deref(),
        xdg_data_home.as_deref(),
    );
    detect_mendeley_databases_in_roots(&roots)
}

#[cfg(target_arch = "wasm32")]
pub fn detect_default_mendeley_databases() -> Vec<PathBuf> {
    Vec::new()
}

/// Computes the candidate Mendeley Desktop database directories for Windows, macOS, and Linux.
pub fn default_mendeley_roots(
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
    home: Option<&str>,
    xdg_data_home: Option<&str>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    // Windows: %LOCALAPPDATA%/Mendeley Ltd/Mendeley Desktop
    if let Some(local) = local_app_data.map(str::trim).filter(|s| !s.is_empty()) {
        roots.push(
            PathBuf::from(local)
                .join("Mendeley Ltd")
                .join("Mendeley Desktop"),
        );
    } else if let Some(profile) = user_profile.map(str::trim).filter(|s| !s.is_empty()) {
        roots.push(
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("Mendeley Ltd")
                .join("Mendeley Desktop"),
        );
    }

    // Linux XDG override: $XDG_DATA_HOME/data/Mendeley Ltd./Mendeley Desktop
    if let Some(xdg) = xdg_data_home.map(str::trim).filter(|s| !s.is_empty()) {
        let base = PathBuf::from(xdg).join("data");
        roots.push(base.join("Mendeley Ltd.").join("Mendeley Desktop"));
        roots.push(base.join("Mendeley Ltd").join("Mendeley Desktop"));
    }

    // macOS & Linux home-relative defaults
    if let Some(h_raw) = home.map(str::trim).filter(|s| !s.is_empty()) {
        let h = PathBuf::from(h_raw);
        // macOS: ~/Library/Application Support/Mendeley Desktop
        roots.push(
            h.join("Library")
                .join("Application Support")
                .join("Mendeley Desktop"),
        );
        // Linux: ~/.local/share/data/Mendeley Ltd./Mendeley Desktop (and non-dotted fallback)
        let linux_data = h.join(".local").join("share").join("data");
        roots.push(linux_data.join("Mendeley Ltd.").join("Mendeley Desktop"));
        roots.push(linux_data.join("Mendeley Ltd").join("Mendeley Desktop"));
    }

    roots
}

/// Scans an explicit list of candidate directories for Mendeley `.sqlite` library databases.
#[cfg(not(target_arch = "wasm32"))]
pub fn detect_mendeley_databases_in_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for dir in roots {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("sqlite") {
                continue;
            }
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if fname == "monitor.sqlite" || fname.contains("cache") {
                continue;
            }
            let dedup_key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen.insert(dedup_key) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[cfg(target_arch = "wasm32")]
pub fn detect_mendeley_databases_in_roots(_roots: &[PathBuf]) -> Vec<PathBuf> {
    Vec::new()
}

/// Imports documents, authors, tags, and folder hierarchies from a Mendeley Desktop SQLite database
/// (`Documents`, `DocumentContributors`, `DocumentTags`, `Folders`, `DocumentFolders`) into `target_db`.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_mendeley_sqlite(
    mendeley_db_path: &Path,
    target_db: &dyn SqlBackend,
) -> Result<MendeleyImportReport, String> {
    if !mendeley_db_path.exists() {
        return Err(format!(
            "Mendeley SQLite database not found: {}",
            mendeley_db_path.display()
        ));
    }

    // Open read-only; if Mendeley Desktop holds a lock, snapshot to a temporary file first.
    let mut temp_copy: Option<PathBuf> = None;
    let src_path_str = mendeley_db_path.to_string_lossy().into_owned();
    let src_db = match RusqliteBackend::open_readonly(&src_path_str) {
        Ok(db) => db,
        Err(_) => {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let tmp = std::env::temp_dir().join(format!(
                "zn-mendeley-import-{}-{nanos}.sqlite",
                std::process::id()
            ));
            std::fs::copy(mendeley_db_path, &tmp).map_err(|e| {
                format!(
                    "failed to copy locked Mendeley database {}: {e}",
                    mendeley_db_path.display()
                )
            })?;
            let db = RusqliteBackend::open_readonly(&tmp.to_string_lossy())
                .map_err(|e| format!("failed to open Mendeley database copy: {e}"))?;
            temp_copy = Some(tmp);
            db
        }
    };

    let res = mendeley_native::run_mendeley_import(&src_db, target_db, mendeley_db_path);
    drop(src_db);
    if let Some(tmp) = temp_copy {
        let _ = std::fs::remove_file(tmp);
    }
    res
}

#[cfg(target_arch = "wasm32")]
pub fn import_mendeley_sqlite(
    _mendeley_db_path: &Path,
    _target_db: &dyn SqlBackend,
) -> Result<MendeleyImportReport, String> {
    Err("Importing a local Mendeley SQLite database is not available in browser WASM builds.".to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
mod mendeley_native {
    use super::*;

pub(super) fn run_mendeley_import(
    src_db: &dyn SqlBackend,
    target_db: &dyn SqlBackend,
    src_path: &Path,
) -> Result<MendeleyImportReport, String> {
    run_mendeley_import_inner(src_db, target_db, src_path)
}

fn table_exists(db: &dyn SqlBackend, table: &str) -> bool {
    db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND lower(name) = lower(?)",
        &[SqlValue::Text(table.to_owned())],
    )
    .map(|r| !r.is_empty())
    .unwrap_or(false)
}

fn table_columns(db: &dyn SqlBackend, table: &str) -> HashSet<String> {
    let sql = format!("PRAGMA table_info({table})");
    db.query_rows(&sql, &[])
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| r.get_str("name").map(|s| s.to_ascii_lowercase()))
        .collect()
}

fn select_col<'a>(cols: &HashSet<String>, name: &'a str, alias: &'a str) -> String {
    if cols.contains(&name.to_ascii_lowercase()) {
        format!("\"{name}\" AS {alias}")
    } else {
        format!("NULL AS {alias}")
    }
}

fn sql_val_to_string(v: Option<&SqlValue>) -> Option<String> {
    match v? {
        SqlValue::Text(s) => {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_owned()) }
        }
        SqlValue::Integer(i) => Some(i.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        _ => None,
    }
}

fn run_mendeley_import_inner(
    src_db: &dyn SqlBackend,
    target_db: &dyn SqlBackend,
    src_path: &Path,
) -> Result<MendeleyImportReport, String> {
    if !table_exists(src_db, "Documents") {
        return Err(format!(
            "{} is not a Mendeley Desktop SQLite database (missing Documents table)",
            src_path.display()
        ));
    }

    let mut report = MendeleyImportReport::default();

    // 1. Load contributors grouped by documentId.
    let mut contributors_by_doc: HashMap<i64, Vec<Value>> = HashMap::new();
    if table_exists(src_db, "DocumentContributors") {
        let cols = table_columns(src_db, "DocumentContributors");
        let sql = format!(
            "SELECT {}, {}, {}, {} FROM DocumentContributors",
            select_col(&cols, "documentId", "document_id"),
            select_col(&cols, "contribution", "contribution"),
            select_col(&cols, "firstNames", "first_names"),
            select_col(&cols, "lastName", "last_name"),
        );
        let rows = src_db
            .query_rows(&sql, &[])
            .map_err(|e| format!("failed reading DocumentContributors: {e}"))?;
        for r in rows {
            let Some(doc_id) = r.get_i64("document_id") else {
                continue;
            };
            let first = sql_val_to_string(r.get("first_names")).unwrap_or_default();
            let last = sql_val_to_string(r.get("last_name")).unwrap_or_default();
            if first.is_empty() && last.is_empty() {
                continue;
            }
            let ctype = map_mendeley_contributor_type(
                sql_val_to_string(r.get("contribution")).as_deref(),
            );
            let creator = if last.is_empty() {
                json!({ "creatorType": ctype, "name": first })
            } else {
                json!({ "creatorType": ctype, "firstName": first, "lastName": last })
            };
            contributors_by_doc.entry(doc_id).or_default().push(creator);
        }
    }

    // 2. Load tags grouped by documentId.
    let mut tags_by_doc: HashMap<i64, Vec<String>> = HashMap::new();
    if table_exists(src_db, "DocumentTags") {
        let cols = table_columns(src_db, "DocumentTags");
        let sql = format!(
            "SELECT {}, {} FROM DocumentTags",
            select_col(&cols, "documentId", "document_id"),
            select_col(&cols, "tag", "tag"),
        );
        let rows = src_db
            .query_rows(&sql, &[])
            .map_err(|e| format!("failed reading DocumentTags: {e}"))?;
        for r in rows {
            if let (Some(doc_id), Some(tag)) =
                (r.get_i64("document_id"), sql_val_to_string(r.get("tag")))
            {
                tags_by_doc.entry(doc_id).or_default().push(tag);
            }
        }
    }

    // 3. Optional DocumentUrls table.
    let mut urls_by_doc: HashMap<i64, String> = HashMap::new();
    if table_exists(src_db, "DocumentUrls") {
        let cols = table_columns(src_db, "DocumentUrls");
        let sql = format!(
            "SELECT {}, {} FROM DocumentUrls",
            select_col(&cols, "documentId", "document_id"),
            select_col(&cols, "url", "url"),
        );
        if let Ok(rows) = src_db.query_rows(&sql, &[]) {
            for r in rows {
                if let (Some(doc_id), Some(url)) =
                    (r.get_i64("document_id"), sql_val_to_string(r.get("url")))
                {
                    urls_by_doc.entry(doc_id).or_insert(url);
                }
            }
        }
    }

    // 4. Import Documents into Zinc items.
    let doc_cols = table_columns(src_db, "Documents");
    let doc_sql = format!(
        "SELECT {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM Documents ORDER BY id",
        select_col(&doc_cols, "id", "id"),
        select_col(&doc_cols, "type", "doc_type"),
        select_col(&doc_cols, "title", "title"),
        select_col(&doc_cols, "abstract", "abstract_note"),
        select_col(&doc_cols, "doi", "doi"),
        select_col(&doc_cols, "isbn", "isbn"),
        select_col(&doc_cols, "issn", "issn"),
        select_col(&doc_cols, "year", "year"),
        select_col(&doc_cols, "publication", "publication"),
        select_col(&doc_cols, "volume", "volume"),
        select_col(&doc_cols, "issue", "issue"),
        select_col(&doc_cols, "pages", "pages"),
        select_col(&doc_cols, "publisher", "publisher"),
        select_col(&doc_cols, "city", "city"),
        select_col(&doc_cols, "edition", "edition"),
        select_col(&doc_cols, "language", "language"),
        select_col(&doc_cols, "citationKey", "citation_key"),
        select_col(&doc_cols, "deletionPending", "deletion_pending"),
    );

    let doc_rows = src_db
        .query_rows(&doc_sql, &[])
        .map_err(|e| format!("failed reading Mendeley Documents: {e}"))?;

    let mut doc_id_to_zinc_key: HashMap<i64, String> = HashMap::new();
    for r in doc_rows {
        let Some(doc_id) = r.get_i64("id") else {
            report.skipped += 1;
            continue;
        };
        if is_deleted_flag(r.get("deletion_pending")) {
            report.skipped += 1;
            continue;
        }

        let item_type = map_mendeley_item_type(
            sql_val_to_string(r.get("doc_type")).as_deref(),
        );
        let mut map = Map::new();
        map.insert("itemType".to_owned(), Value::String(item_type.to_owned()));

        let title = sql_val_to_string(r.get("title")).unwrap_or_else(|| "Untitled".to_owned());
        map.insert("title".to_owned(), Value::String(title));

        if let Some(abs) = sql_val_to_string(r.get("abstract_note")) {
            map.insert("abstractNote".to_owned(), Value::String(abs));
        }
        if let Some(doi) = sql_val_to_string(r.get("doi")) {
            map.insert("DOI".to_owned(), Value::String(doi));
        }
        if let Some(isbn) = sql_val_to_string(r.get("isbn")) {
            map.insert("ISBN".to_owned(), Value::String(isbn));
        }
        if let Some(issn) = sql_val_to_string(r.get("issn")) {
            map.insert("ISSN".to_owned(), Value::String(issn));
        }
        if let Some(year) = sql_val_to_string(r.get("year")) {
            if year != "0" {
                map.insert("date".to_owned(), Value::String(year));
            }
        }
        if let Some(pub_title) = sql_val_to_string(r.get("publication")) {
            let field = match item_type {
                "conferencePaper" => "proceedingsTitle",
                "bookSection" => "bookTitle",
                _ => "publicationTitle",
            };
            map.insert(field.to_owned(), Value::String(pub_title));
        }
        if let Some(v) = sql_val_to_string(r.get("volume")) {
            map.insert("volume".to_owned(), Value::String(v));
        }
        if let Some(v) = sql_val_to_string(r.get("issue")) {
            map.insert("issue".to_owned(), Value::String(v));
        }
        if let Some(v) = sql_val_to_string(r.get("pages")) {
            map.insert("pages".to_owned(), Value::String(v));
        }
        if let Some(v) = sql_val_to_string(r.get("publisher")) {
            map.insert("publisher".to_owned(), Value::String(v));
        }
        if let Some(v) = sql_val_to_string(r.get("city")) {
            map.insert("place".to_owned(), Value::String(v));
        }
        if let Some(v) = sql_val_to_string(r.get("edition")) {
            map.insert("edition".to_owned(), Value::String(v));
        }
        if let Some(v) = sql_val_to_string(r.get("language")) {
            map.insert("language".to_owned(), Value::String(v));
        }
        if let Some(ck) = sql_val_to_string(r.get("citation_key")) {
            map.insert("extra".to_owned(), Value::String(format!("Citation Key: {ck}")));
        }
        if let Some(url) = urls_by_doc.remove(&doc_id) {
            map.insert("url".to_owned(), Value::String(url));
        }

        if let Some(creators) = contributors_by_doc.remove(&doc_id) {
            report.authors_imported += creators.len();
            map.insert("creators".to_owned(), Value::Array(creators));
        }

        let created = create_item(
            target_db,
            &map,
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .map_err(|e| format!("failed creating Zinc item for Mendeley doc {doc_id}: {e}"))?;

        let zinc_key = created
            .data
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("created item for Mendeley doc {doc_id} missing key"))?
            .to_owned();

        if let Some(tags) = tags_by_doc.remove(&doc_id) {
            if !tags.is_empty() {
                add_tags(target_db, &zinc_key, &tags)
                    .map_err(|e| format!("failed importing tags for doc {doc_id}: {e}"))?;
                report.tags_imported += tags.len();
            }
        }

        doc_id_to_zinc_key.insert(doc_id, zinc_key);
        report.items_imported += 1;
    }

    // 5. Import Folders hierarchy into Zinc collections (parents before children).
    let mut folder_id_to_zinc_key: HashMap<i64, String> = HashMap::new();
    if table_exists(src_db, "Folders") {
        let fcols = table_columns(src_db, "Folders");
        let fsql = format!(
            "SELECT {}, {}, {} FROM Folders ORDER BY id",
            select_col(&fcols, "id", "id"),
            select_col(&fcols, "name", "name"),
            select_col(&fcols, "parentId", "parent_id"),
        );
        let frows = src_db
            .query_rows(&fsql, &[])
            .map_err(|e| format!("failed reading Mendeley Folders: {e}"))?;

        struct PendingFolder {
            id: i64,
            name: String,
            parent_id: Option<i64>,
        }

        let mut pending: Vec<PendingFolder> = frows
            .into_iter()
            .filter_map(|r| {
                let id = r.get_i64("id")?;
                let name = sql_val_to_string(r.get("name"))?;
                let parent_id = r.get_i64("parent_id").filter(|&p| p > 0 && p != id);
                Some(PendingFolder {
                    id,
                    name,
                    parent_id,
                })
            })
            .collect();

        let all_ids: HashSet<i64> = pending.iter().map(|f| f.id).collect();
        // Normalize dangling parent IDs to root so every folder can be created cleanly.
        for f in &mut pending {
            if let Some(pid) = f.parent_id {
                if !all_ids.contains(&pid) {
                    f.parent_id = None;
                }
            }
        }

        // Iteratively insert folders whose parent is either None or already inserted.
        while !pending.is_empty() {
            let mut next_round = Vec::new();
            let mut progressed = false;
            for folder in pending {
                let parent_key_opt = match folder.parent_id {
                    None => Some(None),
                    Some(pid) => folder_id_to_zinc_key.get(&pid).map(|k| Some(k.as_str())),
                };
                match parent_key_opt {
                    Some(parent_key) => {
                        let col = create_collection(
                            target_db,
                            &folder.name,
                            parent_key,
                            Some(USER_LIBRARY),
                            CreateCollectionOptions::default(),
                        )
                        .map_err(|e| {
                            format!("failed creating Zinc collection '{}': {e}", folder.name)
                        })?;
                        folder_id_to_zinc_key.insert(folder.id, col.key);
                        report.folders_imported += 1;
                        progressed = true;
                    }
                    None => next_round.push(folder),
                }
            }
            if !progressed {
                // Break any cycle by importing remaining folders at top level.
                for folder in next_round {
                    let col = create_collection(
                        target_db,
                        &folder.name,
                        None,
                        Some(USER_LIBRARY),
                        CreateCollectionOptions::default(),
                    )
                    .map_err(|e| {
                        format!("failed creating Zinc collection '{}': {e}", folder.name)
                    })?;
                    folder_id_to_zinc_key.insert(folder.id, col.key);
                    report.folders_imported += 1;
                }
                break;
            }
            pending = next_round;
        }
    }

    // 6. Link imported items to imported collections via DocumentFolders.
    if table_exists(src_db, "DocumentFolders") && !folder_id_to_zinc_key.is_empty() {
        let dfcols = table_columns(src_db, "DocumentFolders");
        let dfsql = format!(
            "SELECT {}, {} FROM DocumentFolders",
            select_col(&dfcols, "documentId", "document_id"),
            select_col(&dfcols, "folderId", "folder_id"),
        );
        let dfrows = src_db
            .query_rows(&dfsql, &[])
            .map_err(|e| format!("failed reading Mendeley DocumentFolders: {e}"))?;
        let mut items_by_col: HashMap<String, Vec<String>> = HashMap::new();
        for r in dfrows {
            if let (Some(doc_id), Some(folder_id)) =
                (r.get_i64("document_id"), r.get_i64("folder_id"))
            {
                if let (Some(item_key), Some(col_key)) = (
                    doc_id_to_zinc_key.get(&doc_id),
                    folder_id_to_zinc_key.get(&folder_id),
                ) {
                    items_by_col
                        .entry(col_key.clone())
                        .or_default()
                        .push(item_key.clone());
                }
            }
        }
        for (col_key, item_keys) in items_by_col {
            add_items_to_collection(target_db, &col_key, &item_keys)
                .map_err(|e| format!("failed linking items into collection {col_key}: {e}"))?;
            report.folder_links_imported += item_keys.len();
        }
    }

    let _ = rebuild_search_index(target_db);

    report.message = format!(
        "Imported {} item(s), {} author(s), {} tag(s), and {} folder(s) from {}",
        report.items_imported,
        report.authors_imported,
        report.tags_imported,
        report.folders_imported,
        src_path.display()
    );
    Ok(report)
}

fn is_deleted_flag(v: Option<&SqlValue>) -> bool {
    match v {
        Some(SqlValue::Integer(i)) => *i != 0,
        Some(SqlValue::Text(s)) => {
            let t = s.trim();
            t.eq_ignore_ascii_case("true") || t == "1"
        }
        _ => false,
    }
}

fn map_mendeley_item_type(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or("").trim() {
        "JournalArticle" | "journalArticle" => "journalArticle",
        "Book" | "book" => "book",
        "BookSection" | "bookSection" => "bookSection",
        "ConferenceProceedings" | "conferencePaper" => "conferencePaper",
        "Thesis" | "thesis" => "thesis",
        "WebPage" | "webpage" => "webpage",
        "Report" | "report" => "report",
        "MagazineArticle" | "magazineArticle" => "magazineArticle",
        "NewspaperArticle" | "newspaperArticle" => "newspaperArticle",
        "Patent" | "patent" => "patent",
        "ComputerProgram" | "computerProgram" => "computerProgram",
        "Bill" | "bill" => "bill",
        "Case" | "case" => "case",
        "EncyclopediaArticle" | "encyclopediaArticle" => "encyclopediaArticle",
        "Film" | "film" => "film",
        "Hearing" | "hearing" => "hearing",
        "Statute" | "statute" => "statute",
        "TelevisionBroadcast" | "tvBroadcast" => "tvBroadcast",
        "WorkingPaper" | "manuscript" => "manuscript",
        _ => "document",
    }
}

fn map_mendeley_contributor_type(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or("").trim() {
        "DocumentEditor" | "Editor" | "editor" => "editor",
        "DocumentTranslator" | "Translator" | "translator" => "translator",
        _ => "author",
    }
}
} // mod mendeley_native

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::list_collections;
    use zn_db::db::items::{ListOptions, get_item_detail, list_items};

    #[test]
    fn zotero_oauth_authorize_url_and_callback_listener_work() {
        let url = build_zotero_authorize_url("req_tok+123", 45678);
        assert!(url.starts_with("https://www.zotero.org/oauth/authorize?"));
        assert!(url.contains("oauth_token=req_tok%2B123"));
        assert!(url.contains("oauth_callback=http%3A%2F%2F127.0.0.1%3A45678%2Fcallback"));
        assert!(url.contains("name=Zinc"));
        assert!(url.contains("library_access=1"));
        assert!(url.contains("write_access=1"));

        let mut listener = start_local_oauth_callback_listener()
            .expect("callback listener should bind ephemeral port");
        assert!(listener.port() > 0);
        let cb_url = format!(
            "{}?oauth_token=tok_abc&oauth_verifier=ver_xyz",
            listener.callback_url()
        );
        let body = ureq::get(&cb_url)
            .call()
            .expect("GET /callback")
            .body_mut()
            .read_to_string()
            .expect("callback HTML body");
        assert!(body.contains("Signed in to Zinc"));

        let payload = listener
            .wait_timeout(Duration::from_secs(2))
            .expect("should capture OAuth payload");
        assert_eq!(payload.oauth_token, "tok_abc");
        assert_eq!(payload.oauth_verifier, "ver_xyz");
        listener.stop();
    }

    #[test]
    fn import_mendeley_sqlite_imports_items_authors_tags_and_folders() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mendeley_path = std::env::temp_dir().join(format!(
            "zn-mendeley-test-{}-{nanos}.sqlite",
            std::process::id()
        ));

        // Build synthetic Mendeley Desktop SQLite DB.
        {
            let mdb = RusqliteBackend::open_file(&mendeley_path.to_string_lossy())
                .expect("create synthetic mendeley sqlite");
            mdb.execute_batch(
                "CREATE TABLE Documents (
                    id INTEGER PRIMARY KEY,
                    type TEXT,
                    title TEXT,
                    abstract TEXT,
                    doi TEXT,
                    isbn TEXT,
                    year INTEGER,
                    publication TEXT,
                    volume TEXT,
                    pages TEXT,
                    deletionPending TEXT
                );
                CREATE TABLE DocumentContributors (
                    id INTEGER PRIMARY KEY,
                    documentId INTEGER,
                    contribution TEXT,
                    firstNames TEXT,
                    lastName TEXT
                );
                CREATE TABLE DocumentTags (
                    documentId INTEGER,
                    tag TEXT
                );
                CREATE TABLE Folders (
                    id INTEGER PRIMARY KEY,
                    name TEXT,
                    parentId INTEGER
                );
                CREATE TABLE DocumentFolders (
                    documentId INTEGER,
                    folderId INTEGER
                );

                INSERT INTO Documents (id, type, title, abstract, doi, isbn, year, publication, volume, pages, deletionPending) VALUES
                  (1, 'JournalArticle', 'Attention Is All You Need', 'Transformer architecture.', '10.48550/arXiv.1706.03762', NULL, 2017, 'NeurIPS', '30', '5998-6008', 'false'),
                  (2, 'Book', 'The Art of Computer Programming', 'Foundational algorithms.', NULL, '978-0201896831', 1997, 'Addison-Wesley', '1', NULL, 'false'),
                  (3, 'WebPage', 'Deleted Draft', NULL, NULL, NULL, 2024, NULL, NULL, NULL, 'true');

                INSERT INTO DocumentContributors (id, documentId, contribution, firstNames, lastName) VALUES
                  (1, 1, 'DocumentAuthor', 'Ashish', 'Vaswani'),
                  (2, 1, 'DocumentAuthor', 'Noam', 'Shazeer'),
                  (3, 2, 'DocumentAuthor', 'Donald E.', 'Knuth');

                INSERT INTO DocumentTags (documentId, tag) VALUES
                  (1, 'transformers'),
                  (1, 'deep-learning'),
                  (2, 'algorithms');

                INSERT INTO Folders (id, name, parentId) VALUES
                  (10, 'Computer Science', NULL),
                  (11, 'Machine Learning', 10);

                INSERT INTO DocumentFolders (documentId, folderId) VALUES
                  (1, 11),
                  (2, 10);",
            )
            .expect("seed synthetic mendeley tables");
        }

        let target_db = RusqliteBackend::open_library(":memory:").expect("open temp Zinc DB");
        let report = import_mendeley_sqlite(&mendeley_path, &target_db)
            .expect("Mendeley import should succeed");

        assert_eq!(report.items_imported, 2);
        assert_eq!(report.authors_imported, 3);
        assert_eq!(report.tags_imported, 3);
        assert_eq!(report.folders_imported, 2);
        assert_eq!(report.folder_links_imported, 2);
        assert_eq!(report.skipped, 1);

        // Verify items, authors, and tags in Zinc DB
        let listed = list_items(
            &target_db,
            &ListOptions {
                library: Some(USER_LIBRARY),
                limit: Some(50),
                include: vec!["creators".into(), "tags".into()],
                ..Default::default()
            },
        )
        .expect("list imported items");
        assert_eq!(listed.total, 2);

        let paper = listed
            .items
            .iter()
            .find(|i| i.title == "Attention Is All You Need")
            .expect("journalArticle imported");
        assert_eq!(paper.item_type, "journalArticle");
        assert_eq!(paper.year, Some(2017));

        let detail = get_item_detail(&target_db, &paper.key)
            .expect("get detail")
            .expect("detail present");
        assert_eq!(
            detail.data.get("DOI").and_then(Value::as_str),
            Some("10.48550/arXiv.1706.03762")
        );
        let creators = detail
            .data
            .get("creators")
            .and_then(Value::as_array)
            .expect("creators array");
        assert_eq!(creators.len(), 2);
        assert_eq!(creators[0]["lastName"], "Vaswani");
        assert_eq!(creators[1]["lastName"], "Shazeer");
        assert_eq!(detail.tags.len(), 2);
        assert!(detail.tags.iter().any(|t| t.tag == "transformers"));

        // Verify collection hierarchy & membership
        let cols = list_collections(&target_db, USER_LIBRARY).expect("list collections");
        assert_eq!(cols.len(), 2);
        let cs = cols
            .iter()
            .find(|c| c.name == "Computer Science")
            .expect("root folder imported");
        let ml = cols
            .iter()
            .find(|c| c.name == "Machine Learning")
            .expect("child folder imported");
        assert_eq!(cs.parent_key, None);
        assert_eq!(ml.parent_key.as_deref(), Some(cs.key.as_str()));
        assert_eq!(ml.item_count, 1);
        assert_eq!(cs.item_count, 1);

        let _ = std::fs::remove_file(&mendeley_path);
    }

    #[test]
    fn default_mendeley_roots_cover_windows_macos_and_linux() {
        let roots = default_mendeley_roots(
            Some(r"C:\Users\alice\AppData\Local"),
            None,
            Some("/home/alice"),
            Some("/home/alice/.xdg-data"),
        );

        let normalized: Vec<String> = roots
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();

        assert!(
            normalized
                .iter()
                .any(|p| p.ends_with("Mendeley Ltd/Mendeley Desktop")),
            "expected Windows %LOCALAPPDATA%/Mendeley Ltd/Mendeley Desktop in {normalized:?}"
        );
        assert!(
            normalized
                .iter()
                .any(|p| p.ends_with("Library/Application Support/Mendeley Desktop")),
            "expected macOS ~/Library/Application Support/Mendeley Desktop in {normalized:?}"
        );
        assert!(
            normalized
                .iter()
                .any(|p| p.ends_with(".local/share/data/Mendeley Ltd./Mendeley Desktop")),
            "expected Linux ~/.local/share/data/Mendeley Ltd./Mendeley Desktop in {normalized:?}"
        );

        // Verify scanning a synthetic cross-platform directory picks up user DBs and ignores monitor/cache DBs.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "zn-mendeley-roots-{}-{nanos}",
            std::process::id()
        ));
        let linux_dir = tmp
            .join(".local")
            .join("share")
            .join("data")
            .join("Mendeley Ltd.")
            .join("Mendeley Desktop");
        std::fs::create_dir_all(&linux_dir).expect("create synthetic linux mendeley dir");
        let user_db = linux_dir.join("alice@example.org@www.mendeley.com.sqlite");
        let monitor_db = linux_dir.join("monitor.sqlite");
        let cache_db = linux_dir.join("pdf-cache.sqlite");
        std::fs::write(&user_db, b"").unwrap();
        std::fs::write(&monitor_db, b"").unwrap();
        std::fs::write(&cache_db, b"").unwrap();

        let roots_tmp = default_mendeley_roots(None, None, Some(&tmp.to_string_lossy()), None);
        let detected = detect_mendeley_databases_in_roots(&roots_tmp);
        assert_eq!(detected, vec![user_db]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
