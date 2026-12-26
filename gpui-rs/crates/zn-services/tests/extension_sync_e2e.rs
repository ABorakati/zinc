// SPDX-License-Identifier: Apache-2.0
//! End-to-end integration test covering:
//! 1. Browser extension saving pages with the Zinc Desktop app open (`is_daemon = false`,
//!    `Origin: chrome-extension://...`, `POST /api/add/url`, `ConnectorEvent::ItemsSaved`,
//!    `POST /api/translators/sync` -> 202).
//! 2. Browser extension saving pages with ONLY the background host running:
//!    - `--serve` headless daemon (`is_daemon = true`, `POST /api/add/url` -> 201,
//!      `POST /api/translators/sync` -> 409 daemon).
//!    - `zn-connector-host` native messaging host (desktop & daemon both closed,
//!      `dispatch_api_with_http` `POST /api/add/url` -> 201 into the same SQLite DB).
//! 3. Full 3-way convergence between Desktop (DB A), a standalone Web Extension browser
//!    library (`zn_core::http::route_core_api` -> DB B), and a real HTTP `zotero.org` API v3
//!    server (bidirectional sync including items created on Desktop, Daemon, Native Host,
//!    Web Extension, and directly on zotero.org).

#![cfg(not(target_arch = "wasm32"))]

// This is `zn-services`' one in-process integration program; further suites join it as modules.
#[path = "extension_sync_e2e/connectors_and_wasm.rs"]
mod connectors_and_wasm;
#[path = "extension_sync_e2e/fuzz_parity.rs"]
mod fuzz_parity;
#[path = "extension_sync_e2e/web_sync.rs"]
mod web_sync;
#[path = "extension_sync_e2e/word_integration_coverage.rs"]
mod word_integration_coverage;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use tiny_http::{Header, Request, Response, Server, StatusCode};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_base::types::ApiRequest;
use zn_connector_host::api::dispatch_api_with_http;
use zn_core::http::route_core_api;
use zn_db::db::collections::{create_collection, list_collections, CreateCollectionOptions};
use zn_db::db::items::{get_item_detail, list_items, ListOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_services::{
    ConnectorEvent,
    ConnectorServerConfig,
    ConnectorServerHandle,
    ServicesManager,
    ZoteroSyncConfig,
};
use zn_http_fetch::UreqHttpBackend;

const API_KEY: &str = "e2e-zotero-sync-key";
const USER_ID: i64 = 77;
const EXT_ORIGIN: &str = "chrome-extension://eppaficedmefeepfigmgilmbfkdhcdol";

struct TempDb {
    dir: PathBuf,
    path: String,
}

impl TempDb {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zn-ext-sync-e2e-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp db dir");
        let path = dir.join("library.sqlite").to_string_lossy().into_owned();
        let _ = RusqliteBackend::open_library(&path).expect("init sqlite library");
        Self { dir, path }
    }

    fn open(&self) -> RusqliteBackend {
        RusqliteBackend::open_library(&self.path).expect("open sqlite library")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

// =================================================================================================
// Minimal real-HTTP Zotero API v3 server (`tiny_http`)
// =================================================================================================

#[derive(Default)]
struct ZoteroState {
    version: i64,
    items: BTreeMap<String, (i64, Map<String, Value>)>,
    collections: BTreeMap<String, (i64, Map<String, Value>)>,
    deleted_items: Vec<(String, i64)>,
    deleted_collections: Vec<(String, i64)>,
}

impl ZoteroState {
    fn put_item(&mut self, key: &str, fields: Value) -> i64 {
        self.version += 1;
        let version = self.version;
        let mut data = fields.as_object().cloned().unwrap_or_default();
        data.insert("key".to_owned(), json!(key));
        data.insert("version".to_owned(), json!(version));
        data.entry("itemType").or_insert_with(|| json!("webpage"));
        data.entry("title").or_insert_with(|| json!(key));
        data.entry("dateAdded")
            .or_insert_with(|| json!("2026-12-11T00:00:00Z"));
        data.entry("dateModified")
            .or_insert_with(|| json!("2026-12-11T00:00:00Z"));
        data.entry("tags").or_insert_with(|| json!([]));
        data.entry("collections").or_insert_with(|| json!([]));
        data.entry("relations").or_insert_with(|| json!({}));
        self.items.insert(key.to_owned(), (version, data));
        version
    }
}

struct FakeZoteroServer {
    base: String,
    state: Arc<Mutex<ZoteroState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeZoteroServer {
    fn start() -> Self {
        let server = Server::http("127.0.0.1:0").expect("bind fake zotero.org");
        let port = server.server_addr().to_ip().expect("ip").port();
        let base = format!("http://127.0.0.1:{port}");
        let state = Arc::new(Mutex::new(ZoteroState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let st_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let req = match server.recv_timeout(Duration::from_millis(25)) {
                    Ok(Some(r)) => r,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                handle_zotero_request(req, &st_bg);
            }
        });

        Self {
            base,
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut ZoteroState) -> R) -> R {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

impl Drop for FakeZoteroServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn parse_query(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in raw.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(k.to_owned(), v.replace("%2C", ",").replace("%2c", ","));
    }
    map
}

fn send_json(req: Request, status: u16, body: &Value, version: Option<i64>) {
    let bytes = serde_json::to_vec(body).expect("serialize json");
    let mut resp = Response::from_data(bytes).with_status_code(StatusCode(status));
    resp.add_header(Header::from_bytes("Content-Type", "application/json").unwrap());
    if let Some(v) = version {
        resp.add_header(Header::from_bytes("Last-Modified-Version", v.to_string()).unwrap());
    }
    let _ = req.respond(resp);
}

fn send_text(req: Request, status: u16, msg: &str, version: Option<i64>) {
    let mut resp = Response::from_data(msg.as_bytes().to_vec()).with_status_code(StatusCode(status));
    if let Some(v) = version {
        resp.add_header(Header::from_bytes("Last-Modified-Version", v.to_string()).unwrap());
    }
    let _ = req.respond(resp);
}

fn handle_zotero_request(mut req: Request, state: &Arc<Mutex<ZoteroState>>) {
    let method = req.method().as_str().to_owned();
    let full_url = req.url().to_owned();
    let (path, raw_query) = full_url.split_once('?').unwrap_or((&full_url, ""));
    let query = parse_query(raw_query);
    let mut headers = BTreeMap::new();
    for h in req.headers() {
        headers.insert(
            h.field.as_str().as_str().to_ascii_lowercase(),
            h.value.as_str().to_owned(),
        );
    }
    let mut body = Vec::new();
    let _ = req.as_reader().read_to_end(&mut body);

    if headers.get("zotero-api-key").map(String::as_str) != Some(API_KEY) {
        send_text(req, 403, "Forbidden", None);
        return;
    }

    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());

    match segs.as_slice() {
        ["keys", "current"] => {
            send_json(
                req,
                200,
                &json!({
                    "key": API_KEY,
                    "userID": USER_ID,
                    "username": "e2e-tester",
                    "access": {
                        "user": { "library": true, "files": false, "notes": true, "write": true },
                        "groups": { "all": { "library": true, "write": true } }
                    }
                }),
                None,
            );
        }
        ["users", uid, "groups"] if uid.parse::<i64>().ok() == Some(USER_ID) => {
            let v = st.version;
            if query.get("format").map(String::as_str) == Some("versions") {
                send_json(req, 200, &json!({}), Some(v));
            } else {
                send_json(req, 200, &json!([]), Some(v));
            }
        }
        ["users", uid, "deleted"] if uid.parse::<i64>().ok() == Some(USER_ID) => {
            let since = query
                .get("since")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let items: Vec<&str> = st
                .deleted_items
                .iter()
                .filter(|(_, ver)| *ver > since)
                .map(|(k, _)| k.as_str())
                .collect();
            let collections: Vec<&str> = st
                .deleted_collections
                .iter()
                .filter(|(_, ver)| *ver > since)
                .map(|(k, _)| k.as_str())
                .collect();
            send_json(
                req,
                200,
                &json!({
                    "collections": collections,
                    "items": items,
                    "searches": [],
                    "tags": [],
                    "settings": []
                }),
                Some(st.version),
            );
        }
        ["users", uid, kind @ ("items" | "collections")]
            if uid.parse::<i64>().ok() == Some(USER_ID) =>
        {
            let is_items = *kind == "items";
            if method == "GET" {
                let table = if is_items {
                    &st.items
                } else {
                    &st.collections
                };
                if query.get("format").map(String::as_str) == Some("versions") {
                    let since = query
                        .get("since")
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0);
                    let mut versions = Map::new();
                    for (k, (ver, _)) in table {
                        if *ver > since {
                            versions.insert(k.clone(), json!(*ver));
                        }
                    }
                    send_json(req, 200, &Value::Object(versions), Some(st.version));
                } else {
                    let param = if is_items { "itemKey" } else { "collectionKey" };
                    let wanted: HashSet<&str> = query
                        .get(param)
                        .map(|s| s.split(',').filter(|k| !k.is_empty()).collect())
                        .unwrap_or_default();
                    let list: Vec<Value> = table
                        .iter()
                        .filter(|(k, _)| wanted.is_empty() || wanted.contains(k.as_str()))
                        .map(|(k, (ver, data))| json!({ "key": k, "version": ver, "data": data }))
                        .collect();
                    send_json(req, 200, &Value::Array(list), Some(st.version));
                }
            } else if method == "POST" {
                let sent = headers
                    .get("if-unmodified-since-version")
                    .and_then(|s| s.trim().parse::<i64>().ok());
                if sent != Some(st.version) {
                    send_text(req, 412, "Library modified", Some(st.version));
                    return;
                }
                let payload: Vec<Map<String, Value>> = match serde_json::from_slice(&body) {
                    Ok(p) => p,
                    Err(_) => {
                        send_text(req, 400, "invalid json", None);
                        return;
                    }
                };
                let next = st.version + 1;
                let mut successful = Map::new();
                let mut failed = Map::new();
                let mut wrote = false;
                let table = if is_items {
                    &mut st.items
                } else {
                    &mut st.collections
                };
                for (i, mut obj) in payload.into_iter().enumerate() {
                    let key = obj
                        .get("key")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let sent_ver = obj.get("version").and_then(Value::as_i64).unwrap_or(0);
                    if let Some((existing, _)) = table.get(&key) {
                        if *existing != sent_ver {
                            failed.insert(
                                i.to_string(),
                                json!({ "key": key, "code": 412, "message": "version mismatch" }),
                            );
                            continue;
                        }
                    }
                    wrote = true;
                    obj.insert("version".to_owned(), json!(next));
                    table.insert(key.clone(), (next, obj.clone()));
                    successful.insert(
                        i.to_string(),
                        json!({ "key": key, "version": next, "data": obj }),
                    );
                }
                if wrote {
                    st.version = next;
                }
                send_json(
                    req,
                    200,
                    &json!({ "successful": successful, "unchanged": {}, "failed": failed }),
                    Some(st.version),
                );
            } else {
                send_text(req, 405, "method not allowed", None);
            }
        }
        _ => send_text(req, 404, "not found", None),
    }
}

struct LocalZoteroHttp {
    base: String,
    inner: UreqHttpBackend,
}

impl LocalZoteroHttp {
    fn new(base: &str) -> Self {
        Self {
            base: base.to_owned(),
            inner: UreqHttpBackend::zotero_api(),
        }
    }
}

impl HttpBackend for LocalZoteroHttp {
    fn send(&self, mut req: HttpRequest) -> CoreResult<HttpResponse> {
        if !req.url.starts_with(&self.base) {
            let rest = req
                .url
                .split_once("://")
                .map(|(_, r)| r)
                .unwrap_or(&req.url);
            let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
            req.url = format!("{}{}", self.base, path);
        }
        self.inner.send(req)
    }
}

fn sync_cfg() -> ZoteroSyncConfig {
    ZoteroSyncConfig {
        api_key: API_KEY.to_owned(),
        user_id: USER_ID.to_string(),
        username: "e2e-tester".to_owned(),
        files: zn_sync::websync::state::FilesMode::Sync,
        ..Default::default()
    }
}

fn extract_key(v: &Value, label: &str) -> String {
    v["item"]["data"]["key"]
        .as_str()
        .or_else(|| v["item"]["key"].as_str())
        .or_else(|| v["key"].as_str())
        .unwrap_or_else(|| panic!("missing key for {label} in response: {v}"))
        .to_owned()
}

fn post_extension_add_url(base_url: &str, token: &str, payload: &Value) -> Value {
    let mut resp = ureq::post(&format!("{base_url}/api/add/url"))
        .header("Content-Type", "application/json")
        .header("Origin", EXT_ORIGIN)
        .header("Authorization", &format!("Bearer {token}"))
        .send(payload.to_string())
        .expect("POST /api/add/url from extension origin");
    assert_eq!(resp.status().as_u16(), 201);
    serde_json::from_str(&resp.body_mut().read_to_string().expect("resp body")).expect("resp json")
}

#[test]
fn extension_works_with_app_open_and_background_host_only_and_syncs_desktop_web_and_zotero() {
    let desktop_db_tmp = TempDb::new("desktop");
    let web_ext_db_tmp = TempDb::new("webext");
    let fake_zotero = FakeZoteroServer::start();
    let http = LocalZoteroHttp::new(&fake_zotero.base);
    let services = ServicesManager::new();

    // Create a shared collection on Desktop DB so we also verify collection sync.
    let col_key = {
        let db = desktop_db_tmp.open();
        let created = create_collection(
            &db,
            "Clinical Reviews",
            None,
            None,
            CreateCollectionOptions::default(),
        )
        .expect("create collection");
        created.key
    };

    // =============================================================================================
    // PHASE 1: Desktop App OPEN (`is_daemon = false`) + Browser Extension (`Origin: chrome-extension://`)
    // =============================================================================================
    let lancet_key = {
        let mut app_server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(desktop_db_tmp.path.clone()),
        })
        .expect("start desktop app connector server");
        assert!(!app_server.ui_selection().is_daemon());
        let base = app_server.base_url();
        let token = app_server.access_token();

        // Extension health probe & translator sync accepted when Desktop app is open.
        let ping = ureq::get(&format!("{base}/connector/ping"))
            .header("Origin", EXT_ORIGIN)
            .call()
            .expect("GET /connector/ping");
        assert_eq!(ping.status().as_u16(), 200);

        let sync_resp = ureq::post(&format!("{base}/api/translators/sync"))
            .header("Content-Type", "application/json")
            .header("Origin", EXT_ORIGIN)
            .header("Authorization", &format!("Bearer {token}"))
            .send("{}")
            .expect("POST /api/translators/sync on open app");
        assert_eq!(sync_resp.status().as_u16(), 202);
        assert!(app_server.take_translator_sync_requested());

        // Extension saves a Lancet article while Desktop app is open.
        let lancet = post_extension_add_url(
            &base,
            &token,
            &json!({
                "url": "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00987-6/fulltext",
                "html": r#"<!DOCTYPE html><html><head>
                    <meta name="citation_title" content="Global surgery outcomes in 2026">
                    <meta name="citation_author" content="Borakati, Aditya">
                    <meta name="citation_author" content="Smith, Alice">
                    <meta name="citation_journal_title" content="The Lancet">
                    <meta name="citation_publication_date" content="2026-05-10">
                    <meta name="citation_doi" content="10.1016/S0140-6736(26)00987-6">
                    <meta name="citation_volume" content="407">
                    <meta name="citation_firstpage" content="1200">
                    <meta name="citation_lastpage" content="1212">
                </head><body></body></html>"#,
                "collectionKey": col_key,
                "tags": ["surgery"],
                "enrich": false
            }),
        );
        assert_eq!(lancet["item"]["data"]["itemType"], "journalArticle");
        assert_eq!(
            lancet["item"]["data"]["title"],
            "Global surgery outcomes in 2026"
        );
        assert_eq!(lancet["item"]["data"]["publicationTitle"], "The Lancet");
        assert_eq!(
            lancet["item"]["data"]["DOI"],
            "10.1016/s0140-6736(26)00987-6"
        );
        let key = extract_key(&lancet, "lancet");

        // GUI app receives ConnectorEvent::ItemsSaved immediately.
        let events = app_server.drain_events();
        assert!(
            events.iter().any(|ev| matches!(ev, ConnectorEvent::ItemsSaved { keys, .. } if keys.contains(&key))),
            "expected ItemsSaved for {key}, got {events:?}"
        );

        app_server.stop();
        key
    };

    // =============================================================================================
    // PHASE 2A: Background `--serve` Daemon ONLY (`is_daemon = true`, Desktop GUI closed)
    // =============================================================================================
    let bbc_key = {
        let mut daemon_server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(desktop_db_tmp.path.clone()),
        })
        .expect("start daemon connector server");
        daemon_server.ui_selection().set_is_daemon(true);
        let base = daemon_server.base_url();
        let token = daemon_server.access_token();

        // Daemon refuses interactive translator sync with 409 role=daemon...
        let sync_err = ureq::post(&format!("{base}/api/translators/sync"))
            .header("Content-Type", "application/json")
            .header("Origin", EXT_ORIGIN)
            .header("Authorization", &format!("Bearer {token}"))
            .config()
            .http_status_as_error(false)
            .build()
            .send("{}")
            .expect("POST /api/translators/sync on daemon");
        assert_eq!(sync_err.status().as_u16(), 409);

        // ...but accepts browser extension page saves with full metadata parsing!
        let bbc = post_extension_add_url(
            &base,
            &token,
            &json!({
                "url": "https://www.bbc.co.uk/news/articles/c1234567890o",
                "html": r#"<!DOCTYPE html><html><head>
                    <title>Breakthrough in battery storage - BBC News</title>
                    <script type="application/ld+json">{
                        "@context": "https://schema.org",
                        "@type": "NewsArticle",
                        "headline": "Breakthrough in battery storage",
                        "author": [{"@type": "Person", "name": "Dan Johnson"}],
                        "datePublished": "2026-12-11T09:30:00Z",
                        "publisher": {"@type": "Organization", "name": "BBC News"}
                    }</script>
                </head><body></body></html>"#,
                "enrich": false
            }),
        );
        assert_eq!(bbc["item"]["data"]["itemType"], "newspaperArticle");
        assert_eq!(
            bbc["item"]["data"]["title"],
            "Breakthrough in battery storage"
        );
        assert!(
            bbc["item"]["data"]["publicationTitle"] == "BBC News"
                || bbc["item"]["data"]["publisher"] == "BBC News",
            "expected BBC News venue/publisher, got: {}",
            bbc["item"]["data"]
        );
        let key = extract_key(&bbc, "bbc");

        daemon_server.stop();
        key
    };

    // =============================================================================================
    // PHASE 2B: Native Messaging Host ONLY (`zn-connector-host`, BOTH GUI and daemon closed)
    // =============================================================================================
    let nature_key = {
        let db = desktop_db_tmp.open();
        let nature_payload = json!({
            "url": "https://www.nature.com/articles/s41586-020-2649-2",
            "html": r#"<!DOCTYPE html><html><head>
                <meta name="citation_title" content="Array programming with NumPy">
                <meta name="citation_author" content="Harris, Charles R.">
                <meta name="citation_journal_title" content="Nature">
                <meta name="citation_publication_date" content="2020-09-16">
                <meta name="citation_doi" content="10.1038/s41586-020-2649-2">
                <meta name="citation_volume" content="585">
                <meta name="citation_firstpage" content="357">
                <meta name="citation_lastpage" content="362">
            </head><body></body></html>"#,
            "enrich": false
        });
        let req = ApiRequest {
            method: "POST".to_owned(),
            path: "/api/add/url".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            body: Some(serde_json::to_vec(&nature_payload).expect("serialize nature")),
        };
        let resp = dispatch_api_with_http(&db, &req, None, &http)
            .expect("native host dispatch POST /api/add/url")
            .expect("POST /api/add/url should match native host route");
        assert_eq!(resp.status, 201);
        let parsed: Value = serde_json::from_slice(&resp.body).expect("parse nature resp");
        assert_eq!(parsed["item"]["data"]["itemType"], "journalArticle");
        assert_eq!(
            parsed["item"]["data"]["title"],
            "Array programming with NumPy"
        );
        extract_key(&parsed, "nature")
    };

    // Verify Desktop DB A immediately sees all 3 items saved across App Open, Daemon Only, and Native Host Only.
    {
        let db = desktop_db_tmp.open();
        let all_a = list_items(&db, &ListOptions::default()).expect("list desktop items");
        let keys_a: HashSet<&str> = all_a.items.iter().map(|i| i.key.as_str()).collect();
        assert!(keys_a.contains(lancet_key.as_str()));
        assert!(keys_a.contains(bbc_key.as_str()));
        assert!(keys_a.contains(nature_key.as_str()));
    }

    // =============================================================================================
    // PHASE 3: 3-Way Sync — Desktop (DB A) <-> zotero.org v3 <-> Web Extension Library (DB B)
    // =============================================================================================

    // 3a. Desktop (DB A) syncs -> pushes Lancet, BBC, Nature, and Clinical Reviews collection to zotero.org.
    {
        let db_a = desktop_db_tmp.open();
        let sum_a = services
            .sync_zotero_with_http(&db_a, None, &sync_cfg(), &http)
            .expect("desktop initial push sync");
        assert!(
            sum_a.pushed_items >= 3,
            "expected >=3 pushed, got {sum_a:?}"
        );
    }

    // Verify zotero.org received all 3 items + the collection.
    fake_zotero.with_state(|st| {
        assert!(st.items.contains_key(&lancet_key), "zotero.org missing Lancet");
        assert!(st.items.contains_key(&bbc_key), "zotero.org missing BBC");
        assert!(st.items.contains_key(&nature_key), "zotero.org missing Nature");
        assert!(
            st.collections.contains_key(&col_key),
            "zotero.org missing collection"
        );
    });

    // 3b. Standalone Web Extension Library (DB B) syncs with zotero.org -> pulls all 3 Desktop/Host items + collection!
    {
        let db_b = web_ext_db_tmp.open();
        let sum_b = services
            .sync_zotero_with_http(&db_b, None, &sync_cfg(), &http)
            .expect("web extension initial pull sync");
        assert!(
            sum_b.pulled_items >= 3,
            "expected >=3 pulled, got {sum_b:?}"
        );

        let lancet_b = get_item_detail(&db_b, &lancet_key)
            .expect("get lancet")
            .expect("lancet present in web ext DB");
        assert_eq!(lancet_b.data["itemType"], "journalArticle");
        assert_eq!(lancet_b.data["title"], "Global surgery outcomes in 2026");
        assert_eq!(lancet_b.data["publicationTitle"], "The Lancet");
        assert_eq!(
            lancet_b.data["DOI"],
            "10.1016/s0140-6736(26)00987-6"
        );

        let bbc_b = get_item_detail(&db_b, &bbc_key)
            .expect("get bbc")
            .expect("bbc present in web ext DB");
        assert_eq!(bbc_b.data["itemType"], "newspaperArticle");
        assert_eq!(bbc_b.data["title"], "Breakthrough in battery storage");

        let nature_b = get_item_detail(&db_b, &nature_key)
            .expect("get nature")
            .expect("nature present in web ext DB");
        assert_eq!(nature_b.data["itemType"], "journalArticle");
        assert_eq!(nature_b.data["title"], "Array programming with NumPy");

        let cols_b = list_collections(&db_b, 1).expect("list web ext collections");
        assert!(
            cols_b.iter().any(|c| c.key == col_key && c.name == "Clinical Reviews"),
            "collection should sync to web extension library"
        );
    }

    // 3c. Web Extension saves Wikipedia offline via `zn_core::http::route_core_api` (exact zn-core-wasm entry point!)
    //     and pushes to zotero.org!
    let wiki_key = {
        let db_b = web_ext_db_tmp.open();
        let wiki_payload = json!({
            "url": "https://en.wikipedia.org/wiki/Mitochondrion",
            "html": r#"<!DOCTYPE html><html><head>
                <title>Mitochondrion - Wikipedia</title>
                <meta property="og:title" content="Mitochondrion">
                <meta property="og:site_name" content="Wikipedia">
            </head><body><h1>Mitochondrion</h1></body></html>"#,
            "enrich": false
        });
        let req = ApiRequest {
            method: "POST".to_owned(),
            path: "/api/add/url".to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            body: Some(serde_json::to_vec(&wiki_payload).expect("serialize wiki")),
        };
        let resp = route_core_api(&db_b, &req).expect("route_core_api handles POST /api/add/url");
        assert_eq!(resp.status, 201);
        let parsed: Value = serde_json::from_slice(&resp.body).expect("parse wiki resp");
        assert_eq!(parsed["item"]["data"]["itemType"], "encyclopediaArticle");
        assert_eq!(parsed["item"]["data"]["title"], "Mitochondrion");
        let key = extract_key(&parsed, "wiki");

        let sum_b2 = services
            .sync_zotero_with_http(&db_b, None, &sync_cfg(), &http)
            .expect("web extension push wikipedia to zotero.org");
        assert!(
            sum_b2.pushed_items >= 1,
            "expected wiki pushed, got {sum_b2:?}"
        );
        key
    };

    // 3d. zotero.org itself receives a 5th item (arXiv preprint added on zotero.org web library).
    let zotero_web_key = "ZOTARXV1".to_owned();
    fake_zotero.with_state(|st| {
        st.put_item(
            &zotero_web_key,
            json!({
                "itemType": "preprint",
                "title": "Attention Is All You Need",
                "creators": [
                    { "creatorType": "author", "firstName": "Ashish", "lastName": "Vaswani" }
                ],
                "repository": "arXiv",
                "date": "2017-06-12",
                "url": "https://arxiv.org/abs/1706.03762"
            }),
        );
    });

    // 3e. Both Desktop (DB A) and Web Extension (DB B) sync -> full 3-way convergence on all 5 items!
    {
        let db_a = desktop_db_tmp.open();
        let sum_a2 = services
            .sync_zotero_with_http(&db_a, None, &sync_cfg(), &http)
            .expect("desktop pull wiki + zotero.org arxiv");
        assert!(
            sum_a2.pulled_items >= 2,
            "desktop should pull wiki + arxiv: {sum_a2:?}"
        );
    }
    {
        let db_b = web_ext_db_tmp.open();
        let sum_b3 = services
            .sync_zotero_with_http(&db_b, None, &sync_cfg(), &http)
            .expect("web ext pull zotero.org arxiv");
        assert!(
            sum_b3.pulled_items >= 1,
            "web ext should pull arxiv: {sum_b3:?}"
        );
    }

    // Final convergence assertion: Desktop DB A, Web Extension DB B, and zotero.org ALL hold the exact same 5 items.
    let expected_keys = [
        (lancet_key.as_str(), "journalArticle", "Global surgery outcomes in 2026"),
        (bbc_key.as_str(), "newspaperArticle", "Breakthrough in battery storage"),
        (nature_key.as_str(), "journalArticle", "Array programming with NumPy"),
        (wiki_key.as_str(), "encyclopediaArticle", "Mitochondrion"),
        (zotero_web_key.as_str(), "preprint", "Attention Is All You Need"),
    ];

    let db_a = desktop_db_tmp.open();
    let db_b = web_ext_db_tmp.open();
    for (key, exp_type, exp_title) in expected_keys {
        let a = get_item_detail(&db_a, key)
            .expect("db_a get")
            .unwrap_or_else(|| panic!("Desktop DB A missing {key}"));
        let b = get_item_detail(&db_b, key)
            .expect("db_b get")
            .unwrap_or_else(|| panic!("Web Extension DB B missing {key}"));
        assert_eq!(
            a.data["itemType"], exp_type,
            "Desktop itemType mismatch for {key}"
        );
        assert_eq!(
            b.data["itemType"], exp_type,
            "WebExt itemType mismatch for {key}"
        );
        assert_eq!(a.data["title"], exp_title, "Desktop title mismatch for {key}");
        assert_eq!(b.data["title"], exp_title, "WebExt title mismatch for {key}");

        fake_zotero.with_state(|st| {
            let (_, z) = st
                .items
                .get(key)
                .unwrap_or_else(|| panic!("zotero.org missing {key}"));
            assert_eq!(z["itemType"], exp_type);
            assert_eq!(z["title"], exp_title);
        });
    }
}
