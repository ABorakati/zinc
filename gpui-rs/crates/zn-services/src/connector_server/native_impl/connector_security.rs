use super::*;
use std::io::Read;
use tiny_http::{Request, Response, Server, StatusCode};
use zn_base::http::api_request_rejected;
use zn_base::types::{ApiRequest, ApiResponse};

const MAX_REQUEST_BODY_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) enum BodyReadError {
    Invalid,
    TooLarge,
}

pub(super) fn read_body(req: &mut Request) -> Result<Vec<u8>, BodyReadError> {
    let mut body = Vec::new();
    req.as_reader()
        .take(MAX_REQUEST_BODY_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| BodyReadError::Invalid)?;
    if body.len() as u64 > MAX_REQUEST_BODY_BYTES {
        return Err(BodyReadError::TooLarge);
    }
    Ok(body)
}

pub(super) fn respond_body_error(req: Request, error: BodyReadError) -> std::io::Result<()> {
    let (status, body) = match error {
        BodyReadError::Invalid => (400, b"{\"error\":\"invalid request body\"}".as_slice()),
        BodyReadError::TooLarge => (413, b"{\"error\":\"request body too large\"}".as_slice()),
    };
    req.respond(Response::from_data(body.to_vec()).with_status_code(StatusCode(status)))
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
    if is_internal_api_path(&req.path) {
        let has_origin = zn_base::http::header(req, "origin").is_some();
        let site = zn_base::http::header(req, "sec-fetch-site")
            .unwrap_or("")
            .to_ascii_lowercase();
        if has_origin || site == "cross-site" || site == "same-site" {
            return Some(zn_base::http::json_response(
                403,
                &serde_json::json!({ "error": "forbidden origin" }),
            ));
        }
    }
    None
}

pub(super) fn handle_cors_preflight(req: &ApiRequest) -> Option<ApiResponse> {
    zn_base::util::taskpane_cors::task_pane_preflight(req)
}

pub(super) fn attach_cors_headers(req: &ApiRequest, res: &mut ApiResponse) {
    let origin = zn_base::util::taskpane_cors::task_pane_origin(req);
    zn_base::util::taskpane_cors::apply_task_pane_cors(res, origin.as_deref());
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn retry_connector_port(
    preferred_port: u16,
    live_port: Arc<AtomicU16>,
    retry_server_slot: Arc<Mutex<Option<Arc<Server>>>>,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
    db_path: Option<String>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name(format!("zn-connector-port-retry-{preferred_port}"))
        .spawn(move || {
            let address = format!("127.0.0.1:{preferred_port}");
            while !stop.load(Ordering::Relaxed) {
                if let Ok(server) = Server::http(&address) {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let server = Arc::new(server);
                    {
                        let mut slot = retry_server_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        *slot = Some(Arc::clone(&server));
                    }
                    live_port.store(preferred_port, Ordering::SeqCst);
                    log::info!("zn-services: acquired preferred port {preferred_port}");
                    super::run_server_loop(
                        server,
                        stop,
                        events,
                        ui_selection,
                        sessions,
                        db_path,
                    );
                    return;
                }
                for _ in 0..5 {
                    if stop.load(Ordering::Relaxed) {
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
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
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
}
