use super::*;
use std::io::Read;
use zn_http_server::{Body, Response};
use zn_base::http::api_request_rejected;
use zn_base::types::{ApiRequest, ApiResponse};

/// Body limit of the routes that receive files.
const MAX_UPLOAD_BODY_BYTES: u64 = 512 * 1024 * 1024;
/// Body limit of every other route.
const MAX_REQUEST_BODY_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) enum BodyReadError {
    Invalid,
    TooLarge,
}

/// The largest body `path` takes.
pub(super) fn body_limit(path: &str) -> u64 {
    let takes_files = matches!(
        path,
        "/connector/saveItems"
            | "/connector/saveSnapshot"
            | "/connector/saveSingleFile"
            | "/connector/saveAttachment"
            | "/connector/saveStandaloneAttachment"
            | "/connector/import"
            | "/api/add/file"
            | "/api/add/inspect-pdf"
            | "/api/io/import"
            | "/api/translate/import"
    ) || (path.starts_with("/api/attachments/") && path.ends_with("/file"));
    if takes_files {
        MAX_UPLOAD_BODY_BYTES
    } else {
        MAX_REQUEST_BODY_BYTES
    }
}

pub(super) fn read_body(body: &mut Body<'_>, limit: u64) -> Result<Vec<u8>, BodyReadError> {
    if body.len().is_some_and(|len| len > limit) {
        return Err(BodyReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    body.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| BodyReadError::Invalid)?;
    if bytes.len() as u64 > limit {
        return Err(BodyReadError::TooLarge);
    }
    Ok(bytes)
}

pub(super) fn body_error(error: BodyReadError) -> Response {
    let (status, body) = match error {
        BodyReadError::Invalid => (400, b"{\"error\":\"invalid request body\"}".as_slice()),
        BodyReadError::TooLarge => (413, b"{\"error\":\"request body too large\"}".as_slice()),
    };
    Response::new(status, body)
}

fn is_zotero_local_api_path(path: &str) -> bool {
    path == "/api/users"
        || path.starts_with("/api/users/")
        || path == "/api/groups"
        || path.starts_with("/api/groups/")
}

fn is_internal_api_path(path: &str) -> bool {
    path == "/api/internal" || path.starts_with("/api/internal/")
}

pub(super) fn reject_request(req: &ApiRequest) -> Option<ApiResponse> {
    if let Some(api_rejected) = api_request_rejected(req) {
        return Some(api_rejected);
    }
    if req.path.starts_with("/connector/")
        || req.path.starts_with("/better-bibtex/")
        || is_zotero_local_api_path(&req.path)
    {
        return zn_zport::index::gate(req);
    }
    // Internal routes are for Zinc's own processes; `/reader/*` answers with files, for the
    // app's own pages and web view only.
    let is_reader = req.path.starts_with("/reader/");
    if is_reader || is_internal_api_path(&req.path) {
        let own_origin = |origin: &str| {
            is_reader
                && zn_base::http::header(req, "host").is_some_and(|host| {
                    format!("http://{host}").eq_ignore_ascii_case(origin.trim())
                })
        };
        let foreign_origin =
            zn_base::http::header(req, "origin").is_some_and(|origin| !own_origin(origin));
        let site = zn_base::http::header(req, "sec-fetch-site")
            .unwrap_or("")
            .to_ascii_lowercase();
        if foreign_origin || site == "cross-site" || site == "same-site" {
            return Some(zn_base::http::json_response(
                403,
                &serde_json::json!({ "error": "forbidden origin" }),
            ));
        }
    }
    None
}

/// Runs the Host/Origin/Content-Type guards and, for protected routes (`/api` writes, `/mcp`,
/// `/api/browser/db`, `/zotero-next/integration/*`), enforces the per-user access token. `/mcp`
/// also takes the key of AI Chat, and refuses everybody else while other AI apps are turned off.
pub(super) fn reject_request_with_auth(
    req: &ApiRequest,
    ui_selection: &UiSelectionState,
) -> Option<ApiResponse> {
    if let Some(rejected) = reject_request(req) {
        return Some(rejected);
    }
    if zn_engine_ctl::local_auth::requires_access_token(req) {
        let token = zn_engine_ctl::local_auth::extract_request_token(req);
        let is_mcp = zn_engine_ctl::local_auth::is_mcp_path(&req.path);
        if is_mcp && token.is_some_and(|candidate| ui_selection.verify_chat_key(candidate)) {
            return None;
        }
        if !token.is_some_and(|candidate| ui_selection.verify_access_token(candidate)) {
            return Some(zn_engine_ctl::local_auth::unauthorized_response_for(req));
        }
        if is_mcp && !ui_selection.other_ai_apps_allowed() {
            return Some(zn_base::http::json_response(
                403,
                &serde_json::json!({
                    "error": zn_engine_ctl::ai_apps::OTHER_APPS_OFF,
                    "code": "OTHER_AI_APPS_OFF",
                }),
            ));
        }
    }
    None
}

pub(super) fn handle_cors_preflight(req: &ApiRequest) -> Option<ApiResponse> {
    let mut res = zn_base::util::taskpane_cors::task_pane_preflight(req)?;
    if res.status == 204 {
        res.headers.insert(
            "Access-Control-Allow-Headers".into(),
            "Content-Type, Authorization, X-Zinc-Token".into(),
        );
    }
    Some(res)
}

pub(super) fn attach_cors_headers(req: &ApiRequest, res: &mut ApiResponse) {
    let origin = zn_base::util::taskpane_cors::task_pane_origin(req);
    zn_base::util::taskpane_cors::apply_task_pane_cors(res, origin.as_deref());
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn retry_connector_port(
    preferred_port: u16,
    live_port: Arc<AtomicU16>,
    retry_slot: Arc<Mutex<Option<Arc<Listening>>>>,
    stop: Arc<AtomicBool>,
    draining: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
    db_path: Option<String>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name(format!("zn-connector-port-retry-{preferred_port}"))
        .spawn(move || {
            let ending = || stop.load(Ordering::SeqCst) || draining.load(Ordering::SeqCst);
            while !ending() {
                if let Ok(listening) = Listening::on(preferred_port) {
                    let listening = Arc::new(listening);
                    {
                        // Checked under the lock: a drain that starts later finds the server here.
                        let mut slot = retry_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if ending() {
                            return;
                        }
                        *slot = Some(Arc::clone(&listening));
                    }
                    live_port.store(preferred_port, Ordering::SeqCst);
                    log::info!("zn-services: acquired preferred port {preferred_port}");
                    super::run_server_loop(
                        listening,
                        events,
                        ui_selection,
                        sessions,
                        db_path,
                    );
                    return;
                }
                for _ in 0..5 {
                    if ending() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
        })
        .expect("failed to spawn connector port retry thread")
}

#[cfg(test)]
mod tests {
    use super::super::super::{ConnectorServerConfig, ConnectorServerHandle};
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpStream};
    use zn_base::types::ApiRequest;

    fn request(server: &ConnectorServerHandle, request: &str) -> String {
        let address = server
            .base_url()
            .strip_prefix("http://")
            .unwrap()
            .to_owned();
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    fn parse_http_response(
        raw: &str,
    ) -> (u16, std::collections::BTreeMap<String, String>, String) {
        let (head, body) = raw
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("malformed HTTP response: {raw}"));
        let mut lines = head.split("\r\n");
        let status_line = lines.next().expect("status line");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("missing status code in: {status_line}"));
        let mut headers = std::collections::BTreeMap::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        (status, headers, body.to_owned())
    }

    #[test]
    fn turning_other_ai_apps_off_closes_mcp_on_both_ports_for_all_but_ai_chat() {
        let file = std::env::temp_dir().join(format!("zn_other_ai_apps_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut services = crate::ServicesManager::new();
        services.ui_selection.set_ai_settings_file(file.clone());
        let ports = services.start_dual(0, 0, None).expect("local servers");
        let (token, chat) = (services.access_token(), services.chat_key());
        assert!(!chat.is_empty() && chat != token);

        let send = |port: u16, method: &str, path: &str, key: &str, body: &str| {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                stream,
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).unwrap();
            let (status, _, body) = parse_http_response(&String::from_utf8_lossy(&raw));
            (status, body)
        };
        let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let selection = r#"{"kind":"library"}"#;

        // No saved choice (somebody who used Zinc before the switch), off, and on again.
        for (choice, allowed) in [(None, true), (Some(false), false), (Some(true), true)] {
            if let Some(choice) = choice {
                zn_engine_ctl::ai_apps::set_allowed_in(&file, choice).unwrap();
            }
            for port in [ports.0, ports.1] {
                let (status, body) = send(port, "POST", "/mcp", &token, list);
                assert_eq!(status, if allowed { 200 } else { 403 }, "{choice:?}: {body}");
                assert_eq!(body.contains("search_library"), allowed);
                assert_eq!(body.contains("Settings > AI > Other AI apps"), !allowed, "{body}");

                let (status, body) = send(port, "POST", "/mcp", &chat, list);
                assert_eq!(status, 200, "AI Chat keeps its tools: {body}");
                assert!(body.contains("search_library"));
                let (status, body) = send(port, "POST", "/mcp", "wrong", list);
                assert_eq!(status, 401, "says nothing about the switch: {body}");

                // Word, the browser and Zotero's programs do not notice the switch.
                assert_eq!(send(port, "POST", "/api/ui/selection", &token, selection).0, 200);
                for path in ["/api/ui/selection", "/connector/ping", "/api/users/0/items"] {
                    assert_eq!(send(port, "GET", path, &token, "").0, 200, "{path}");
                }
                // The chat's key opens nothing else.
                assert_eq!(send(port, "POST", "/api/ui/selection", &chat, selection).0, 401);
                assert_eq!(send(port, "GET", "/api/browser/db", &chat, "").0, 401);
            }
        }
        services.stop_connector();
        let _ = std::fs::remove_file(&file);
    }

    fn parse_json_body(body: &str) -> serde_json::Value {
        serde_json::from_str(body)
            .unwrap_or_else(|e| panic!("expected JSON body ({e}): {body}"))
    }

    #[test]
    fn local_server_guards_hosts_origins_and_taskpane_cors() {
        let server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start local test server");
        let host = server
            .base_url()
            .strip_prefix("http://")
            .unwrap()
            .to_owned();

        let lookalike = request(
            &server,
            "GET /api/items HTTP/1.1\r\nHost: localhost.evil.example:23120\r\nConnection: close\r\n\r\n",
        );
        assert!(lookalike.starts_with("HTTP/1.1 403"), "{lookalike}");

        let foreign_origin = request(
            &server,
            &format!(
                "POST /api/items HTTP/1.1\r\nHost: {host}\r\nOrigin: http://127.0.0.1:3000\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        );
        assert!(
            foreign_origin.starts_with("HTTP/1.1 403"),
            "{foreign_origin}"
        );

        let evil_preflight = request(
            &server,
            &format!(
                "OPTIONS /api/items HTTP/1.1\r\nHost: {host}\r\nOrigin: https://docs.google.com\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(!evil_preflight
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));

        let taskpane_preflight = request(
            &server,
            &format!(
                "OPTIONS /api/items HTTP/1.1\r\nHost: {host}\r\nOrigin: https://localhost:44321\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(
            taskpane_preflight.starts_with("HTTP/1.1 204"),
            "{taskpane_preflight}"
        );
        assert!(taskpane_preflight
            .to_ascii_lowercase()
            .contains("access-control-allow-origin: https://localhost:44321"));

        for path in ["/connector/ping", "/better-bibtex/export/library"] {
            let response = request(
                &server,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\nSec-Fetch-Site: cross-site\r\nConnection: close\r\n\r\n"
                ),
            );
            assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        }

        let extension_get = request(
            &server,
            &format!(
                "GET /api/items HTTP/1.1\r\nHost: {host}\r\nOrigin: chrome-extension://fixture\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(!extension_get
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));
    }

    #[test]
    fn local_server_requires_access_token_for_api_writes_mcp_and_db_dump() {
        let server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start local test server");
        let host = server
            .base_url()
            .strip_prefix("http://")
            .unwrap()
            .to_owned();
        let token = server.access_token();
        assert!(token.len() >= 32);

        // Protected routes without a token or with a wrong token return 401.
        for (method, path, body) in [
            ("POST", "/api/items", Some(r#"{"data":{"itemType":"book","title":"NoAuth"}}"#)),
            ("POST", "/mcp", Some(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)),
            ("GET", "/api/browser/db", None),
            ("POST", "/api/ui/reveal", Some(r#"{"key":"ABCD1234"}"#)),
        ] {
            let (ct, payload) = match body {
                Some(b) => (format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()), b),
                None => (String::new(), ""),
            };
            let unauth = request(
                &server,
                &format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{ct}Connection: close\r\n\r\n{payload}"),
            );
            assert!(
                unauth.starts_with("HTTP/1.1 401"),
                "unauthenticated {method} {path} must return 401: {unauth}"
            );
            let wrong = request(
                &server,
                &format!(
                    "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer wrong-token-000000000000000000000000\r\n{ct}Connection: close\r\n\r\n{payload}"
                ),
            );
            assert!(
                wrong.starts_with("HTTP/1.1 401"),
                "wrong token on {method} {path} must return 401: {wrong}"
            );
        }

        // Valid Authorization: Bearer <token> and X-Zinc-Token pass.
        let mcp_body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let mcp_ok = request(
            &server,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{mcp_body}",
                mcp_body.len()
            ),
        );
        assert!(mcp_ok.starts_with("HTTP/1.1 200"), "{mcp_ok}");

        let db_ok = request(
            &server,
            &format!(
                "GET /api/browser/db HTTP/1.1\r\nHost: {host}\r\nX-Zinc-Token: {token}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(db_ok.starts_with("HTTP/1.1 200"), "{db_ok}");

        // Zotero-compatible routes stay open without the Zinc access token.
        let ping_ok = request(
            &server,
            &format!("GET /connector/ping HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        );
        assert!(ping_ok.starts_with("HTTP/1.1 200"), "{ping_ok}");

        let save_body = r#"{"items":[{"itemType":"book","title":"Zotero Connector Book"}]}"#;
        let save_ok = request(
            &server,
            &format!(
                "POST /connector/saveItems HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{save_body}",
                save_body.len()
            ),
        );
        assert!(save_ok.starts_with("HTTP/1.1 201"), "{save_ok}");

        let local_api_ok = request(
            &server,
            &format!(
                "GET /api/users/0/items HTTP/1.1\r\nHost: {host}\r\nZotero-API-Version: 3\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(local_api_ok.starts_with("HTTP/1.1 200"), "{local_api_ok}");
    }

    #[test]
    fn reject_request_guards_zotero_local_api_and_internal_routes() {
        let mk = |method: &str, path: &str, headers: &[(&str, &str)]| -> ApiRequest {
            let mut map = std::collections::BTreeMap::new();
            for &(k, v) in headers {
                map.insert(k.to_ascii_lowercase(), v.to_owned());
            }
            ApiRequest {
                method: method.to_owned(),
                path: path.to_owned(),
                query: std::collections::BTreeMap::new(),
                headers: map,
                body: None,
            }
        };

        // Zotero 10 Local API: loopback without Origin is allowed
        for path in ["/api/users/0/items", "/api/groups", "/api/groups/42/items"] {
            assert!(
                super::reject_request(&mk("GET", path, &[("Host", "127.0.0.1:23119")])).is_none(),
                "loopback GET {path} should be allowed"
            );
            // Extension GET is allowed
            assert!(
                super::reject_request(&mk(
                    "GET",
                    path,
                    &[
                        ("Host", "127.0.0.1:23119"),
                        ("Origin", "chrome-extension://myext"),
                    ],
                ))
                .is_none(),
                "chrome-extension GET {path} should be allowed"
            );
            assert!(
                super::reject_request(&mk(
                    "GET",
                    path,
                    &[
                        ("Host", "127.0.0.1:23119"),
                        ("Origin", "moz-extension://myext"),
                    ],
                ))
                .is_none(),
                "moz-extension GET {path} should be allowed"
            );
            // Cross-origin web page is rejected with 403
            let web = super::reject_request(&mk(
                "GET",
                path,
                &[
                    ("Host", "127.0.0.1:23119"),
                    ("Origin", "https://evil.example"),
                ],
            ))
            .expect("cross-origin web GET should be rejected");
            assert_eq!(web.status, 403);
            // Non-loopback host is rejected with 403
            let bad_host = super::reject_request(&mk("GET", path, &[("Host", "evil.example:23119")]))
                .expect("non-loopback host should be rejected");
            assert_eq!(bad_host.status, 403);
        }

        // Internal routes: loopback without Origin allowed; any Origin rejected
        assert!(
            super::reject_request(&mk("GET", "/api/internal/role", &[("Host", "127.0.0.1:23119")]))
                .is_none()
        );
        assert!(
            super::reject_request(&mk(
                "POST",
                "/api/internal/handoff",
                &[("Host", "127.0.0.1:23119")],
            ))
            .is_none()
        );
        assert_eq!(
            super::reject_request(&mk(
                "POST",
                "/api/internal/handoff",
                &[
                    ("Host", "127.0.0.1:23119"),
                    ("Origin", "https://localhost:44321"),
                ],
            ))
            .unwrap()
            .status,
            403
        );
        assert_eq!(
            super::reject_request(&mk(
                "GET",
                "/api/internal/role",
                &[
                    ("Host", "127.0.0.1:23119"),
                    ("Origin", "https://evil.example"),
                ],
            ))
            .unwrap()
            .status,
            403
        );
    }

    #[test]
    fn reader_routes_answer_only_the_server_itself() {
        let get = |path: &str, headers: &[(&str, &str)]| {
            let headers = headers
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            super::reject_request(&ApiRequest {
                method: "GET".to_owned(),
                path: path.to_owned(),
                query: Default::default(),
                headers,
                body: None,
            })
            .map(|response| response.status)
        };
        let host = ("host", "127.0.0.1:23120");
        for path in ["/reader/snapshot", "/reader/asset", "/reader/epub"] {
            // The web view's own navigation, then a subresource of the page it shows.
            assert_eq!(get(path, &[host, ("sec-fetch-site", "none")]), None);
            assert_eq!(
                get(
                    path,
                    &[
                        host,
                        ("sec-fetch-site", "same-origin"),
                        ("origin", "http://127.0.0.1:23120")
                    ]
                ),
                None
            );
            assert_eq!(get(path, &[host, ("sec-fetch-site", "cross-site")]), Some(403));
            assert_eq!(get(path, &[host, ("sec-fetch-site", "same-site")]), Some(403));
            assert_eq!(get(path, &[host, ("origin", "https://evil.example")]), Some(403));
            assert_eq!(get(path, &[("host", "evil.example:23120")]), Some(403));
        }
    }

    #[test]
    fn compat_080_clients_without_token_keep_working_or_get_clear_update_message() {
        let server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: None,
        })
        .expect("start local test server");
        let host = server
            .base_url()
            .strip_prefix("http://")
            .unwrap()
            .to_owned();

        // 1. 0.8.0 Word COM add-in (no Origin, no token)
        let (sel_status, _, _) = parse_http_response(&request(
            &server,
            &format!("GET /api/ui/selection HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        ));
        assert_eq!(sel_status, 200);

        let (lookup_status, _, _) = parse_http_response(&request(
            &server,
            &format!(
                "GET /api/references/lookup?doi=10.1000/x HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
            ),
        ));
        assert_ne!(lookup_status, 401);

        let (com_cite_status, com_cite_headers, com_cite_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/cite/document HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        ));
        assert_eq!(com_cite_status, 401);
        assert_eq!(
            com_cite_headers.get("www-authenticate").map(String::as_str),
            Some("Bearer realm=\"Zinc Local API\"")
        );
        let com_cite_json = parse_json_body(&com_cite_body);
        assert_eq!(com_cite_json["code"], "AUTH_REQUIRED");
        assert_eq!(com_cite_json["updateRequired"], true);
        assert_eq!(com_cite_json["client"], "word-addin");
        let com_cite_err = com_cite_json["error"].as_str().unwrap_or("");
        assert!(com_cite_err.contains("Word or LibreOffice add-in"), "{com_cite_err}");
        assert!(com_cite_err.contains("Settings > Integrations"), "{com_cite_err}");

        let reveal_payload = r#"{"key":"ABCD1234"}"#;
        let (com_reveal_status, com_reveal_headers, com_reveal_body) =
            parse_http_response(&request(
                &server,
                &format!(
                    "POST /api/ui/reveal HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reveal_payload}",
                    reveal_payload.len()
                ),
            ));
        assert_eq!(com_reveal_status, 401);
        assert_eq!(
            com_reveal_headers.get("www-authenticate").map(String::as_str),
            Some("Bearer realm=\"Zinc Local API\"")
        );
        let com_reveal_json = parse_json_body(&com_reveal_body);
        assert_eq!(com_reveal_json["code"], "AUTH_REQUIRED");
        assert_eq!(com_reveal_json["updateRequired"], true);
        let com_reveal_err = com_reveal_json["error"].as_str().unwrap_or("");
        assert!(com_reveal_err.contains("Word add-in"), "{com_reveal_err}");
        assert!(com_reveal_err.contains("Settings > Integrations"), "{com_reveal_err}");

        // 2. 0.8.0 Word Office.js taskpane (Origin: https://localhost:44321, no token)
        let (opt_status, opt_headers, _) = parse_http_response(&request(
            &server,
            &format!(
                "OPTIONS /api/cite/document HTTP/1.1\r\nHost: {host}\r\nOrigin: https://localhost:44321\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\nConnection: close\r\n\r\n"
            ),
        ));
        assert_eq!(opt_status, 204);
        assert_eq!(
            opt_headers.get("access-control-allow-origin").map(String::as_str),
            Some("https://localhost:44321")
        );
        assert_eq!(opt_headers.get("vary").map(String::as_str), Some("Origin"));

        let (ojs_cite_status, ojs_cite_headers, ojs_cite_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/cite/document HTTP/1.1\r\nHost: {host}\r\nOrigin: https://localhost:44321\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        ));
        assert_eq!(ojs_cite_status, 401);
        assert_eq!(
            ojs_cite_headers.get("access-control-allow-origin").map(String::as_str),
            Some("https://localhost:44321")
        );
        assert!(
            ojs_cite_headers
                .get("vary")
                .is_some_and(|v| v.contains("Origin")),
            "{ojs_cite_headers:?}"
        );
        assert_eq!(
            ojs_cite_headers.get("www-authenticate").map(String::as_str),
            Some("Bearer realm=\"Zinc Local API\"")
        );
        let ojs_cite_json = parse_json_body(&ojs_cite_body);
        assert_eq!(ojs_cite_json["code"], "AUTH_REQUIRED");
        assert_eq!(ojs_cite_json["updateRequired"], true);
        assert_eq!(ojs_cite_json["client"], "word-addin");
        let ojs_cite_err = ojs_cite_json["error"].as_str().unwrap_or("");
        assert!(ojs_cite_err.contains("Word or LibreOffice add-in"), "{ojs_cite_err}");
        assert!(ojs_cite_err.contains("Settings > Integrations"), "{ojs_cite_err}");

        let by_uri_payload = r#"{"uris":[]}"#;
        let (ojs_uri_status, ojs_uri_headers, ojs_uri_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/items/by-uri HTTP/1.1\r\nHost: {host}\r\nOrigin: https://localhost:44321\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{by_uri_payload}",
                by_uri_payload.len()
            ),
        ));
        assert_eq!(ojs_uri_status, 401);
        assert_eq!(
            ojs_uri_headers.get("access-control-allow-origin").map(String::as_str),
            Some("https://localhost:44321")
        );
        let ojs_uri_json = parse_json_body(&ojs_uri_body);
        assert_eq!(ojs_uri_json["code"], "AUTH_REQUIRED");
        assert_eq!(ojs_uri_json["client"], "word-addin");

        // 3. 0.8.0 LibreOffice extension (no Origin, no token)
        let (lo_sel_status, _, _) = parse_http_response(&request(
            &server,
            &format!("GET /api/ui/selection HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        ));
        assert_eq!(lo_sel_status, 200);

        let (lo_cite_status, _, lo_cite_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/cite/document/update HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        ));
        assert_eq!(lo_cite_status, 401);
        let lo_cite_json = parse_json_body(&lo_cite_body);
        assert_eq!(lo_cite_json["code"], "AUTH_REQUIRED");
        let lo_cite_err = lo_cite_json["error"].as_str().unwrap_or("");
        assert!(lo_cite_err.contains("Word or LibreOffice add-in"), "{lo_cite_err}");

        // 4. 0.8.0 Browser extension (Origin: chrome-extension://oldext080, no token)
        let ext_origin = "chrome-extension://oldext080";
        let (ext_ping_status, _, _) = parse_http_response(&request(
            &server,
            &format!(
                "GET /connector/ping HTTP/1.1\r\nHost: {host}\r\nOrigin: {ext_origin}\r\nConnection: close\r\n\r\n"
            ),
        ));
        assert_eq!(ext_ping_status, 200);

        let save_payload = r#"{"items":[{"itemType":"book","title":"Compat 0.8.0 Extension Save"}]}"#;
        let (ext_save_status, _, _) = parse_http_response(&request(
            &server,
            &format!(
                "POST /connector/saveItems HTTP/1.1\r\nHost: {host}\r\nOrigin: {ext_origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{save_payload}",
                save_payload.len()
            ),
        ));
        assert!(
            ext_save_status == 201 || ext_save_status == 200,
            "expected 201/200 for /connector/saveItems, got {ext_save_status}"
        );

        let (ext_cols_status, _, _) = parse_http_response(&request(
            &server,
            &format!(
                "GET /api/collections HTTP/1.1\r\nHost: {host}\r\nOrigin: {ext_origin}\r\nConnection: close\r\n\r\n"
            ),
        ));
        assert_eq!(ext_cols_status, 200);

        let add_url_payload = r#"{"url":"https://example.org/paper"}"#;
        let (ext_add_status, ext_add_headers, ext_add_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/add/url HTTP/1.1\r\nHost: {host}\r\nOrigin: {ext_origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{add_url_payload}",
                add_url_payload.len()
            ),
        ));
        assert_eq!(ext_add_status, 401);
        assert_eq!(
            ext_add_headers.get("www-authenticate").map(String::as_str),
            Some("Bearer realm=\"Zinc Local API\"")
        );
        let ext_add_json = parse_json_body(&ext_add_body);
        assert_eq!(ext_add_json["code"], "AUTH_REQUIRED");
        assert_eq!(ext_add_json["updateRequired"], true);
        assert_eq!(ext_add_json["client"], "browser-extension");
        let ext_add_err = ext_add_json["error"].as_str().unwrap_or("");
        assert!(ext_add_err.contains("browser extension"), "{ext_add_err}");

        let (ext_db_status, ext_db_headers, ext_db_body) = parse_http_response(&request(
            &server,
            &format!(
                "GET /api/browser/db HTTP/1.1\r\nHost: {host}\r\nOrigin: {ext_origin}\r\nConnection: close\r\n\r\n"
            ),
        ));
        assert_eq!(ext_db_status, 401);
        assert_eq!(
            ext_db_headers.get("www-authenticate").map(String::as_str),
            Some("Bearer realm=\"Zinc Local API\"")
        );
        let ext_db_json = parse_json_body(&ext_db_body);
        assert_eq!(ext_db_json["code"], "AUTH_REQUIRED");
        assert_eq!(ext_db_json["updateRequired"], true);
        assert_eq!(ext_db_json["client"], "browser-extension");
        let ext_db_err = ext_db_json["error"].as_str().unwrap_or("");
        assert!(ext_db_err.contains("browser extension"), "{ext_db_err}");

        // 5. 0.8.0 Native messaging host (no Origin, no token)
        let (host_sel_status, _, _) = parse_http_response(&request(
            &server,
            &format!("GET /api/ui/selection HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        ));
        assert_eq!(host_sel_status, 200);

        let (host_ping_status, _, _) = parse_http_response(&request(
            &server,
            &format!(
                "POST /connector/ping HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        ));
        assert_eq!(host_ping_status, 200);

        let (host_reveal_status, _, host_reveal_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/ui/reveal HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reveal_payload}",
                reveal_payload.len()
            ),
        ));
        assert_eq!(host_reveal_status, 401);
        let host_reveal_json = parse_json_body(&host_reveal_body);
        assert_eq!(host_reveal_json["code"], "AUTH_REQUIRED");
        assert_eq!(host_reveal_json["updateRequired"], true);
        assert_eq!(host_reveal_json["client"], "local-client");
        let host_reveal_err = host_reveal_json["error"].as_str().unwrap_or("");
        assert!(host_reveal_err.contains("connector host"), "{host_reveal_err}");
        assert!(host_reveal_err.contains("Settings > Integrations"), "{host_reveal_err}");

        // 6. 0.8.0 MCP client (no token)
        let mcp_payload = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let (mcp_status, mcp_headers, mcp_body) = parse_http_response(&request(
            &server,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{mcp_payload}",
                mcp_payload.len()
            ),
        ));
        assert_eq!(mcp_status, 401);
        assert_eq!(
            mcp_headers.get("www-authenticate").map(String::as_str),
            Some("Bearer realm=\"Zinc Local API\"")
        );
        let mcp_json = parse_json_body(&mcp_body);
        assert_eq!(mcp_json["code"], "AUTH_REQUIRED");
        assert_eq!(mcp_json["client"], "mcp");
        let mcp_err = mcp_json["error"].as_str().unwrap_or("");
        assert!(
            mcp_err.contains("Settings > AI > Other AI apps"),
            "{mcp_err}"
        );

        // 7. Foreign website (Origin: https://evil.example) -> 403 WITHOUT Access-Control-Allow-Origin
        let (evil_status, evil_headers, _) = parse_http_response(&request(
            &server,
            &format!(
                "POST /api/cite/document HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        ));
        assert_eq!(evil_status, 403);
        assert!(
            !evil_headers.contains_key("access-control-allow-origin"),
            "foreign origin 403 must not include Access-Control-Allow-Origin: {evil_headers:?}"
        );
    }
}
