//! Session-scoped MCP transports for ACP agents.
//!
//! - [`LoopbackMcpServer`]: Ephemeral authenticated loopback HTTP endpoint bound
//!   strictly to `127.0.0.1:0` (OS-assigned port). Requires a per-session
//!   `Authorization: Bearer <SessionToken>` verified against [`ChatBroker`]
//!   before parsing JSON-RPC, enforces loopback `Host` and matching `Origin`
//!   (DNS-rebinding & CSRF defense), bounds header/body sizes and concurrency,
//!   uses `Connection: close` so revocation takes effect immediately, and never
//!   uses Zinc's general connector token.
//! - [`StdioSessionBridge`]: Revocation-aware pipe/stdio wrapper over
//!   [`ChatBroker::serve_session_reader_writer`] for agents that require stdio.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::broker::{BROKER_SERVER_NAME, ChatBroker};
use crate::error::BrokerError;
use crate::token::SessionToken;

/// MCP endpoint path served by [`LoopbackMcpServer`].
pub const MCP_ENDPOINT_PATH: &str = "/mcp";
/// Maximum HTTP header block size accepted from an untrusted loopback client.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Default read/write timeout per HTTP connection.
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Default maximum concurrent loopback HTTP requests.
const DEFAULT_MAX_CONNECTIONS: usize = 32;

/// Configuration for [`LoopbackMcpServer`].
#[derive(Clone)]
pub struct LoopbackTransportConfig {
    /// Per-socket read and write timeout.
    pub io_timeout: Duration,
    /// Maximum concurrent in-flight HTTP requests.
    pub max_connections: usize,
    /// Optional deterministic clock (`now_ms`) for testing TTL expiration.
    pub now_ms: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

impl Default for LoopbackTransportConfig {
    fn default() -> Self {
        Self {
            io_timeout: DEFAULT_IO_TIMEOUT,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            now_ms: None,
        }
    }
}

impl std::fmt::Debug for LoopbackTransportConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackTransportConfig")
            .field("io_timeout", &self.io_timeout)
            .field("max_connections", &self.max_connections)
            .finish()
    }
}

fn current_epoch_ms(clock: Option<&Arc<dyn Fn() -> u64 + Send + Sync>>) -> u64 {
    if let Some(f) = clock {
        return f();
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Ephemeral loopback HTTP MCP server bound to `127.0.0.1:0`.
pub struct LoopbackMcpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl LoopbackMcpServer {
    /// Bind an ephemeral loopback port and start accepting scoped MCP requests.
    pub fn start(
        broker: Arc<ChatBroker>,
        config: LoopbackTransportConfig,
    ) -> Result<Self, BrokerError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| BrokerError::Transport(format!("failed to bind loopback socket: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| BrokerError::Transport(format!("failed to read local_addr: {e}")))?;
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let stop_loop = Arc::clone(&stop);
        let max_conns = config.max_connections.max(1);

        let join = thread::Builder::new()
            .name("zn-chat-broker-http".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_loop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        if stop_loop.load(Ordering::Acquire) {
                            break;
                        }
                        continue;
                    };
                    if stop_loop.load(Ordering::Acquire) {
                        break;
                    }
                    let cur = active.fetch_add(1, Ordering::AcqRel);
                    if cur >= max_conns {
                        active.fetch_sub(1, Ordering::AcqRel);
                        let mut s = stream;
                        let _ = write_http_response(
                            &mut s,
                            503,
                            "Service Unavailable",
                            &[],
                            r#"{"jsonrpc":"2.0","error":{"code":-32000,"message":"broker busy"},"id":null}"#,
                        );
                        continue;
                    }
                    let broker = Arc::clone(&broker);
                    let active = Arc::clone(&active);
                    let cfg = config.clone();
                    let _ = thread::Builder::new()
                        .name("zn-chat-broker-req".to_owned())
                        .spawn(move || {
                            let _guard = ActiveConnGuard(active);
                            handle_connection(stream, &broker, &cfg);
                        });
                }
            })
            .map_err(|e| BrokerError::Transport(format!("failed to spawn loopback server: {e}")))?;

        Ok(Self {
            addr,
            stop,
            join: Mutex::new(Some(join)),
        })
    }

    /// Socket address (`127.0.0.1:<ephemeral-port>`).
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Full HTTP MCP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    pub fn endpoint_url(&self) -> String {
        format!("http://{}{MCP_ENDPOINT_PATH}", self.addr)
    }

    /// Build an ACP-compatible HTTP MCP server configuration descriptor for a
    /// single session token. Callers must keep the returned value scoped to
    /// that agent session and never log the Authorization header.
    pub fn acp_mcp_server_config(&self, token: &SessionToken) -> Value {
        json!({
            "type": "http",
            "name": BROKER_SERVER_NAME,
            "url": self.endpoint_url(),
            "headers": [
                {
                    "name": "Authorization",
                    "value": format!("Bearer {}", token.expose_secret())
                }
            ]
        })
    }

    /// Stop accepting new connections and join the listener thread.
    pub fn shutdown(&self) {
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        // Wake the blocking `accept()` on loopback cleanly.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(250));
        if let Ok(mut guard) = self.join.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
    }
}

impl Drop for LoopbackMcpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ActiveConnGuard(Arc<AtomicUsize>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ParsedHttpHead {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl ParsedHttpHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn handle_connection(
    mut stream: TcpStream,
    broker: &ChatBroker,
    cfg: &LoopbackTransportConfig,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(cfg.io_timeout));
    let _ = stream.set_write_timeout(Some(cfg.io_timeout));

    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);

    let head = match read_http_head(&mut reader) {
        Ok(Some(h)) => h,
        Ok(None) => return,
        Err((status, reason, msg)) => {
            let _ = write_jsonrpc_http_error(&mut stream, status, reason, &[], -32600, msg);
            return;
        }
    };

    // Strict DNS-rebinding & CSRF protection before inspecting auth or body.
    if let Err((status, reason, msg)) = check_loopback_origin(&head) {
        let _ = write_jsonrpc_http_error(&mut stream, status, reason, &[], -32003, msg);
        return;
    }

    // Reject unknown paths and query strings (tokens must never appear in URLs).
    if head.target != MCP_ENDPOINT_PATH {
        let _ = write_jsonrpc_http_error(&mut stream, 404, "Not Found", &[], -32601, "not found");
        return;
    }

    if head.method != "POST" {
        let _ = write_jsonrpc_http_error(
            &mut stream,
            405,
            "Method Not Allowed",
            &[("Allow", "POST")],
            -32601,
            "method not allowed",
        );
        return;
    }

    // Authenticate session bearer token BEFORE reading or parsing JSON-RPC body.
    let token = match extract_bearer_token(&head) {
        Ok(t) => t,
        Err(_) => {
            let _ = write_jsonrpc_http_error(
                &mut stream,
                401,
                "Unauthorized",
                &[("WWW-Authenticate", "Bearer")],
                -32001,
                "authentication failed",
            );
            return;
        }
    };
    let now_ms = current_epoch_ms(cfg.now_ms.as_ref());
    if let Err(err) = broker.authenticate_active_check(&token, now_ms) {
        let _ = write_jsonrpc_http_error(
            &mut stream,
            401,
            "Unauthorized",
            &[("WWW-Authenticate", "Bearer")],
            err.jsonrpc_code(),
            &err.to_string(),
        );
        return;
    }

    if head.header("transfer-encoding").is_some() {
        let _ = write_jsonrpc_http_error(
            &mut stream,
            400,
            "Bad Request",
            &[],
            -32600,
            "transfer-encoding not supported; send Content-Length",
        );
        return;
    }

    let content_len = match head.header("content-length") {
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                let _ = write_jsonrpc_http_error(
                    &mut stream,
                    400,
                    "Bad Request",
                    &[],
                    -32600,
                    "invalid Content-Length",
                );
                return;
            }
        },
        None => {
            let _ = write_jsonrpc_http_error(
                &mut stream,
                411,
                "Length Required",
                &[],
                -32600,
                "Content-Length required",
            );
            return;
        }
    };

    if content_len > broker.max_request_bytes() {
        let _ = write_jsonrpc_http_error(
            &mut stream,
            413,
            "Payload Too Large",
            &[],
            -32602,
            "request exceeds max_request_bytes",
        );
        return;
    }

    let mut body_bytes = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body_bytes).is_err() {
        let _ = write_jsonrpc_http_error(
            &mut stream,
            400,
            "Bad Request",
            &[],
            -32700,
            "incomplete request body",
        );
        return;
    }
    let Ok(body_str) = std::str::from_utf8(&body_bytes) else {
        let _ = write_jsonrpc_http_error(
            &mut stream,
            400,
            "Bad Request",
            &[],
            -32700,
            "request body must be valid UTF-8",
        );
        return;
    };

    match broker.handle_mcp_jsonrpc(&token, body_str, current_epoch_ms(cfg.now_ms.as_ref())) {
        Some(reply) => {
            let _ = write_http_response(&mut stream, 200, "OK", &[], &reply);
        }
        None => {
            let _ = write_http_response(&mut stream, 202, "Accepted", &[], "");
        }
    }
}

fn read_http_head<R: BufRead>(
    reader: &mut R,
) -> Result<Option<ParsedHttpHead>, (u16, &'static str, &'static str)> {
    let mut total_bytes = 0usize;
    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .map_err(|_| (400, "Bad Request", "failed reading request line"))?;
    if n == 0 {
        return Ok(None);
    }
    total_bytes += n;
    if total_bytes > MAX_HEADER_BYTES {
        return Err((431, "Request Header Fields Too Large", "headers too large"));
    }

    let line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = line.split_whitespace();
    let Some(method) = parts.next() else {
        return Err((400, "Bad Request", "missing method"));
    };
    let Some(target) = parts.next() else {
        return Err((400, "Bad Request", "missing request target"));
    };
    let Some(version) = parts.next() else {
        return Err((400, "Bad Request", "missing HTTP version"));
    };
    if parts.next().is_some() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err((400, "Bad Request", "unsupported HTTP version"));
    }

    let mut headers = Vec::new();
    let mut line_buf = String::new();
    loop {
        line_buf.clear();
        let n = reader
            .read_line(&mut line_buf)
            .map_err(|_| (400, "Bad Request", "failed reading header"))?;
        if n == 0 {
            return Err((400, "Bad Request", "unexpected EOF in headers"));
        }
        total_bytes += n;
        if total_bytes > MAX_HEADER_BYTES {
            return Err((431, "Request Header Fields Too Large", "headers too large"));
        }
        let hline = line_buf.trim_end_matches(['\r', '\n']);
        if hline.is_empty() {
            break;
        }
        let Some((name, val)) = hline.split_once(':') else {
            return Err((400, "Bad Request", "malformed header line"));
        };
        headers.push((name.trim().to_owned(), val.trim().to_owned()));
    }

    Ok(Some(ParsedHttpHead {
        method: method.to_owned(),
        target: target.to_owned(),
        headers,
    }))
}

fn is_loopback_name(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]" | "::1"
    )
}

fn hostname_of_host_header(host: &str) -> &str {
    if host.starts_with('[') {
        if let Some(end) = host.find(']') {
            &host[..=end]
        } else {
            host
        }
    } else {
        host.split(':').next().unwrap_or("")
    }
}

fn parse_origin_host(origin: &str) -> Option<(String, String)> {
    let (scheme, rest) = origin.split_once("://")?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "http" | "https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (hostname, port_opt) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host_part = &authority[..=close];
        let after = &authority[close + 1..];
        let port = if after.is_empty() {
            None
        } else {
            let p = after.strip_prefix(':')?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u16>().ok()?;
            Some(p)
        };
        (host_part.to_ascii_lowercase(), port)
    } else if let Some((h, p)) = authority.split_once(':') {
        if h.is_empty() || p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse::<u16>().ok()?;
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (authority.to_ascii_lowercase(), None)
    };
    let is_default_port = matches!(
        (scheme_lower.as_str(), port_opt),
        ("http", Some("80")) | ("https", Some("443"))
    );
    let host_norm = match port_opt {
        Some(p) if !is_default_port => format!("{hostname}:{p}"),
        _ => hostname.clone(),
    };
    Some((host_norm, hostname))
}

fn check_loopback_origin(head: &ParsedHttpHead) -> Result<(), (u16, &'static str, &'static str)> {
    if let Some(host) = head.header("host")
        && !is_loopback_name(hostname_of_host_header(host))
    {
        return Err((403, "Forbidden", "forbidden host"));
    }
    if let Some(origin) = head.header("origin") {
        let Some((origin_host, origin_hostname)) = parse_origin_host(origin) else {
            return Err((403, "Forbidden", "forbidden origin"));
        };
        let bracketed = format!("[{origin_hostname}]");
        if !is_loopback_name(&origin_hostname) && !is_loopback_name(&bracketed) {
            return Err((403, "Forbidden", "forbidden origin"));
        }
        if let Some(host) = head.header("host")
            && !origin_host.eq_ignore_ascii_case(host)
        {
            return Err((403, "Forbidden", "cross-origin requests are not allowed"));
        }
    }
    Ok(())
}

fn extract_bearer_token(head: &ParsedHttpHead) -> Result<SessionToken, BrokerError> {
    let auth = head
        .header("authorization")
        .ok_or(BrokerError::Unauthorized)?;
    let (scheme, rest) = auth
        .split_once(' ')
        .ok_or(BrokerError::Unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(BrokerError::Unauthorized);
    }
    SessionToken::from_raw(rest.trim())
}

fn write_jsonrpc_http_error(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    code: i64,
    message: &str,
) -> std::io::Result<()> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": { "code": code, "message": message },
    })
    .to_string();
    write_http_response(stream, status, reason, extra_headers, &body)
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> std::io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        header.push_str(k);
        header.push_str(": ");
        header.push_str(v);
        header.push_str("\r\n");
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body.as_bytes())?;
    }
    stream.flush()
}

/// Revocation-aware stdio/pipe bridge for ACP agents that require stdio MCP.
///
/// Serves newline-delimited MCP JSON-RPC frames over caller-supplied streams
/// while honoring a shared stop/revocation signal between frames.
pub struct StdioSessionBridge {
    stop: Arc<AtomicBool>,
}

impl StdioSessionBridge {
    /// Construct a new bridge with a fresh stop signal.
    pub fn new() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Clone the stop signal handle so host revocation can halt the loop.
    pub fn stop_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Signal the bridge to stop before processing the next frame.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Serve newline-delimited MCP JSON-RPC frames until EOF or [`Self::stop`].
    pub fn serve<R: BufRead, W: Write>(
        &self,
        broker: &ChatBroker,
        token: &SessionToken,
        mut reader: R,
        mut writer: W,
        now_ms_fn: impl Fn() -> u64,
    ) -> Result<(), BrokerError> {
        let mut line = String::new();
        loop {
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| BrokerError::Transport(e.to_string()))?;
            if n == 0 || self.stop.load(Ordering::Acquire) {
                break;
            }
            if let Some(reply) = broker.handle_mcp_jsonrpc(token, &line, now_ms_fn()) {
                writer
                    .write_all(reply.as_bytes())
                    .map_err(|e| BrokerError::Transport(e.to_string()))?;
                writer
                    .write_all(b"\n")
                    .map_err(|e| BrokerError::Transport(e.to_string()))?;
                writer
                    .flush()
                    .map_err(|e| BrokerError::Transport(e.to_string()))?;
            }
        }
        Ok(())
    }
}

impl Default for StdioSessionBridge {
    fn default() -> Self {
        Self::new()
    }
}
