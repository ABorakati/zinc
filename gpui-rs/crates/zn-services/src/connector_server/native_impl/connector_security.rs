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

pub(super) fn reject_request(req: &ApiRequest) -> Option<ApiResponse> {
    let api_rejected = api_request_rejected(req);
    let zport_rejected =
        if req.path.starts_with("/connector/") || req.path.starts_with("/better-bibtex/") {
            zn_zport::index::gate(req)
        } else {
            None
        };
    api_rejected.or(zport_rejected)
}

pub(super) fn handle_cors_preflight(req: &ApiRequest) -> Option<ApiResponse> {
    zn_base::util::taskpane_cors::task_pane_preflight(req)
}

pub(super) fn attach_cors_headers(req: &ApiRequest, res: &mut ApiResponse) {
    let origin = zn_base::util::taskpane_cors::task_pane_origin(req);
    zn_base::util::taskpane_cors::apply_task_pane_cors(res, origin.as_deref());
}

pub(crate) fn retry_connector_port(
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    ui_selection: Arc<UiSelectionState>,
    sessions: Arc<SessionManager>,
    db_path: Option<String>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("zn-connector-port-retry".to_owned())
        .spawn(move || {
            let address = format!("127.0.0.1:{}", DEFAULT_CONNECTOR_PORT);
            while !stop.load(Ordering::Relaxed) {
                if let Ok(server) = Server::http(&address) {
                    log::info!("zn-services: acquired connector port {DEFAULT_CONNECTOR_PORT}");
                    super::run_server_loop(
                        Arc::new(server),
                        stop,
                        events,
                        ui_selection,
                        sessions,
                        db_path,
                    );
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }
        })
        .expect("failed to spawn connector port retry thread")
}

#[cfg(test)]
mod tests {
    use super::super::super::{ConnectorServerConfig, ConnectorServerHandle};
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpStream};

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
}
