//! "Open in Zinc" for the browser extension (`connector-host/src/reveal.ts`).
//!
//! Calls `POST /api/ui/reveal` on the running Zinc app's loopback API (`127.0.0.1:<appPort>`).
//! When the app is not running, locates the launcher executable, starts it detached, and waits
//! up to `wait_ms` (default 40 s) for `/api/ui/selection` to answer before sending the reveal.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zn_core::connector::state::is_valid_key_token;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealBody {
    pub ok: bool,
    pub started: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealResult {
    pub status: u16,
    pub body: RevealBody,
}

pub struct RevealOptions<'a> {
    /// Executables to try when the app is not running (first that exists wins).
    pub candidates: Option<Vec<String>>,
    /// Start the app (default: detached spawn). Tests replace this.
    pub launch: Option<Box<dyn FnMut(&str) -> Result<(), String> + 'a>>,
    /// How long to wait for a started app's API in milliseconds (default 40_000).
    pub wait_ms: Option<u64>,
    /// File-existence predicate (default: `Path::new(p).exists()`).
    pub exists: Option<Box<dyn FnMut(&str) -> bool + 'a>>,
    /// Also open the item's PDF / EPUB / snapshot in the app's reader.
    pub open: bool,
    /// Specific attachment key to open in the app's reader when `open` is true.
    pub open_attachment: Option<String>,
    /// Explicit local API access token override (defaults to reading `<settings_dir>/api-token`).
    pub api_token: Option<String>,
}

impl Default for RevealOptions<'_> {
    fn default() -> Self {
        Self {
            candidates: None,
            launch: None,
            wait_ms: None,
            exists: None,
            open: false,
            open_attachment: None,
            api_token: None,
        }
    }
}

/// Where the installer puts the app (`ZN_LAUNCHER` first, then platform install folders).
pub fn launcher_candidates() -> Vec<String> {
    launcher_candidates_with(&|k| std::env::var(k).ok())
}

pub fn launcher_candidates_from_map(env: &BTreeMap<String, String>) -> Vec<String> {
    launcher_candidates_with(&|k| env.get(k).cloned())
}

pub fn launcher_candidates_with(env_get: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    launcher_candidates_for_os(std::env::consts::OS, env_get)
}

fn launcher_candidates_for_os(
    target_os: &str,
    env_get: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(launcher) = env_get("ZN_LAUNCHER").filter(|s| !s.is_empty()) {
        out.push(launcher);
    }
    if let Some(local) = env_get("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        // Velopack installs Zinc into %LOCALAPPDATA%\Zinc\current\zinc-gpui.exe.
        let velopack_exe: PathBuf = Path::new(&local)
            .join("Zinc")
            .join("current")
            .join("zinc-gpui.exe");
        out.push(velopack_exe.to_string_lossy().into_owned());
        for exe in ["zinc-gpui.exe", "zotero-next-gpui.exe"] {
            for dir in ["Zinc", "Zotero Next"] {
                let p: PathBuf = Path::new(&local)
                    .join("Programs")
                    .join(dir)
                    .join(exe);
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    match target_os {
        "macos" => {
            out.push("/Applications/Zinc.app/Contents/MacOS/zinc-gpui".to_owned());
            if let Some(home) = env_get("HOME").filter(|s| !s.is_empty()) {
                let user_app: PathBuf = Path::new(&home)
                    .join("Applications")
                    .join("Zinc.app")
                    .join("Contents")
                    .join("MacOS")
                    .join("zinc-gpui");
                out.push(user_app.to_string_lossy().into_owned());
            }
        }
        "linux" => {
            if let Some(home) = env_get("HOME").filter(|s| !s.is_empty()) {
                let appimage: PathBuf = Path::new(&home).join("AppImages").join("zinc.appimage");
                out.push(appimage.to_string_lossy().into_owned());
                let local_bin: PathBuf = Path::new(&home)
                    .join(".local")
                    .join("bin")
                    .join("zinc-gpui");
                out.push(local_bin.to_string_lossy().into_owned());
            }
            out.push("/usr/local/bin/zinc-gpui".to_owned());
            out.push("/usr/bin/zinc-gpui".to_owned());
        }
        _ => {}
    }
    out
}

/// Validate a launcher executable path before spawning: non-empty, no NUL bytes, no `-` option prefix.
pub fn validate_launcher_path(exe: &str) -> Result<(), String> {
    if exe.is_empty() || exe.contains('\0') {
        return Err("invalid launcher path".to_owned());
    }
    if exe.starts_with('-') {
        return Err("launcher path cannot start with '-'".to_owned());
    }
    Ok(())
}

fn default_launch(exe: &str) -> Result<(), String> {
    validate_launcher_path(exe)?;
    let mut cmd = Command::new(exe);
    if let Some(parent) = Path::new(exe).parent()
        && !parent.as_os_str().is_empty()
    {
        cmd.current_dir(parent);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn loopback_addr(app_port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], app_port))
}

fn is_headless_serve_role(app_port: u16) -> bool {
    let timeout = Duration::from_millis(400);
    let Ok(mut stream) = TcpStream::connect_timeout(&loopback_addr(app_port), timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /api/internal/role HTTP/1.1\r\nHost: 127.0.0.1:{app_port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut raw = Vec::new();
    let _ = stream.take(4096).read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let Some((_, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("role").and_then(Value::as_str).map(str::to_owned))
        .is_some_and(|r| matches!(r.as_str(), "daemon" | "serve"))
}

fn api_up(app_port: u16) -> bool {
    let timeout = Duration::from_millis(800);
    let Ok(mut stream) = TcpStream::connect_timeout(&loopback_addr(app_port), timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!(
        "GET /api/ui/selection HTTP/1.1\r\nHost: 127.0.0.1:{app_port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let up = match reader.read_line(&mut status_line) {
        Ok(n) if n > 0 => status_line.starts_with("HTTP/"),
        _ => false,
    };
    if !up {
        return false;
    }
    // A headless `--serve` daemon answers `/api/ui/selection` but has no GUI window;
    // return false so `reveal_in_app` launches the Desktop GUI binary.
    !is_headless_serve_role(app_port)
}

struct HttpReply {
    status: u16,
    reason: String,
    body: Vec<u8>,
}

/// Cap on peer-controlled response bodies (Content-Length, chunks, read-to-end).
const MAX_REPLY_BODY: usize = 1 << 20;

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let hex = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid chunked length: {hex}"))?;
        if chunk_len == 0 {
            // Drain trailing headers / final CRLF
            let mut trailer = String::new();
            while reader.read_line(&mut trailer).unwrap_or(0) > 0 {
                if trailer == "\r\n" || trailer == "\n" {
                    break;
                }
                trailer.clear();
            }
            break;
        }
        if chunk_len > MAX_REPLY_BODY || out.len() + chunk_len > MAX_REPLY_BODY {
            return Err("chunked response too large".to_owned());
        }
        let mut buf = vec![0u8; chunk_len];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        out.extend_from_slice(&buf);
        let mut crlf = String::new();
        let _ = reader.read_line(&mut crlf);
    }
    Ok(out)
}

fn post_reveal(
    app_port: u16,
    key: &str,
    open: bool,
    open_attachment: Option<&str>,
    api_token: Option<&str>,
) -> Result<HttpReply, String> {
    let timeout = Duration::from_millis(5000);
    let mut stream =
        TcpStream::connect_timeout(&loopback_addr(app_port), timeout).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let payload = if open {
        if let Some(att) = open_attachment.filter(|a| is_valid_key_token(a)) {
            json!({ "key": key, "open": true, "openAttachment": att })
        } else {
            json!({ "key": key, "open": true })
        }
    } else {
        json!({ "key": key })
    };
    let body_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let loaded = api_token
        .map(str::to_owned)
        .or_else(crate::token::load_api_token);
    let auth_header = loaded
        .as_deref()
        .filter(|t| crate::token::is_valid_token(t))
        .map(|t| format!("Authorization: Bearer {}\r\n", t.trim()))
        .unwrap_or_default();
    let req = format!(
        "POST /api/ui/reveal HTTP/1.1\r\nHost: 127.0.0.1:{app_port}\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(&body_bytes).map_err(|e| e.to_string())?;
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let read_n = reader
        .read_line(&mut status_line)
        .map_err(|e| e.to_string())?;
    if read_n == 0 {
        return Err("empty HTTP response from Zinc API".to_owned());
    }
    let mut parts = status_line.trim_end_matches(['\r', '\n']).splitn(3, ' ');
    let _proto = parts.next().unwrap_or("");
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;
    let reason = parts.next().unwrap_or("").to_owned();

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, val)) = line.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let val_trimmed = val.trim();
            if name_lower == "content-length" {
                content_length = val_trimmed.parse().ok();
            } else if name_lower == "transfer-encoding"
                && val_trimmed.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let body = if status == 204 || status == 304 {
        Vec::new()
    } else if chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(len) = content_length {
        if len > MAX_REPLY_BODY {
            return Err("response too large".to_owned());
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .by_ref()
            .take(MAX_REPLY_BODY as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        if buf.len() > MAX_REPLY_BODY {
            return Err("response too large".to_owned());
        }
        buf
    };

    Ok(HttpReply {
        status,
        reason,
        body,
    })
}

fn err_result(status: u16, started: bool, msg: impl Into<String>) -> RevealResult {
    RevealResult {
        status,
        body: RevealBody {
            ok: false,
            started,
            error: Some(msg.into()),
            seq: None,
            opened: None,
        },
    }
}

/// Ask the running Zinc app (starting it if needed) to reveal `key` (and optionally open its attachment).
pub fn reveal_in_app(
    app_port: u16,
    key: Option<&str>,
    mut opts: RevealOptions<'_>,
) -> RevealResult {
    let Some(key_str) = key.filter(|k| is_valid_key_token(k)) else {
        return err_result(400, false, "key required");
    };
    if app_port == 0 {
        return err_result(
            503,
            false,
            "the app lookup is turned off (ZNH_APP_PORT=0)",
        );
    }

    let mut started = false;
    if !api_up(app_port) {
        let candidates = opts.candidates.take().unwrap_or_else(launcher_candidates);
        let mut exists_fn = opts
            .exists
            .take()
            .unwrap_or_else(|| Box::new(|p: &str| Path::new(p).exists()));
        let Some(exe) = candidates.into_iter().find(|c| exists_fn(c)) else {
            return err_result(
                503,
                started,
                "Zinc is not running and its executable was not found (set ZN_LAUNCHER)",
            );
        };

        let mut launch_fn = opts
            .launch
            .take()
            .unwrap_or_else(|| Box::new(default_launch));
        if let Err(e) = launch_fn(&exe) {
            return err_result(500, started, format!("could not start Zinc: {e}"));
        }
        started = true;

        let wait_ms = opts.wait_ms.unwrap_or(40_000);
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        while Instant::now() < deadline && !api_up(app_port) {
            std::thread::sleep(Duration::from_millis(250));
        }
        if !api_up(app_port) {
            return err_result(
                504,
                started,
                "Zinc was started but its API did not answer in time",
            );
        }
    }

    match post_reveal(
        app_port,
        key_str,
        opts.open,
        opts.open_attachment.as_deref(),
        opts.api_token.as_deref(),
    ) {
        Ok(reply) => {
            let parsed: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
            if !(200..300).contains(&reply.status) {
                let err_msg = parsed
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or(reply.reason);
                return err_result(reply.status, started, err_msg);
            }
            let seq = parsed.get("seq").and_then(Value::as_u64);
            let opened = if opts.open {
                Some(
                    parsed
                        .get("opened")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                )
            } else {
                None
            };
            RevealResult {
                status: 200,
                body: RevealBody {
                    ok: true,
                    started,
                    error: None,
                    seq,
                    opened,
                },
            }
        }
        Err(e) => err_result(502, started, e),
    }
}

/// Convenience wrapper accepting a parsed JSON body `{ "key": ..., "open": ..., "openAttachment": ... }`.
pub fn reveal_in_app_json(
    app_port: u16,
    body: &Value,
    mut opts: RevealOptions<'_>,
) -> RevealResult {
    let key = body.get("key").and_then(Value::as_str);
    if body.get("open").and_then(Value::as_bool) == Some(true) {
        opts.open = true;
    }
    if let Some(att) = body
        .get("openAttachment")
        .or_else(|| body.get("open_attachment"))
        .and_then(Value::as_str)
        .filter(|a| is_valid_key_token(a))
    {
        opts.open_attachment = Some(att.to_owned());
    }
    reveal_in_app(app_port, key, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    use std::thread;

    struct MockApp {
        port: u16,
        reveals: Arc<Mutex<Vec<Value>>>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MockApp {
        fn start(missing: Vec<String>, opened_key: Option<String>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            Self::start_on(listener, missing, opened_key)
        }

        fn start_on(
            listener: TcpListener,
            missing: Vec<String>,
            opened_key: Option<String>,
        ) -> Self {
            Self::start_on_with_role(listener, missing, opened_key, None)
        }

        fn start_on_with_role(
            listener: TcpListener,
            missing: Vec<String>,
            opened_key: Option<String>,
            role: Option<&'static str>,
        ) -> Self {
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let reveals = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let r_clone = Arc::clone(&reveals);
            let s_clone = Arc::clone(&stop);

            let handle = thread::spawn(move || {
                while !s_clone.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut first = String::new();
                            if reader.read_line(&mut first).unwrap_or(0) == 0 {
                                continue;
                            }
                            let mut cl = 0usize;
                            loop {
                                let mut h = String::new();
                                if reader.read_line(&mut h).unwrap_or(0) == 0
                                    || h == "\r\n"
                                    || h == "\n"
                                {
                                    break;
                                }
                                if let Some((k, v)) = h.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("content-length")
                                {
                                    cl = v.trim().parse().unwrap_or(0);
                                }
                            }
                            let mut body = vec![0u8; cl];
                            if cl > 0 {
                                let _ = reader.read_exact(&mut body);
                            }

                            let (status, status_text, resp_json) =
                                if first.starts_with("GET /api/ui/selection ") {
                                    (
                                        200,
                                        "OK",
                                        json!({"selection": {"kind": "library"}, "rev": 1}),
                                    )
                                } else if let Some(role) = role
                                    && first.starts_with("GET /api/internal/role ")
                                {
                                    (200, "OK", json!({"role": role, "pid": 4242}))
                                } else if first.starts_with("POST /api/ui/reveal ") {
                                    let req_val: Value =
                                        serde_json::from_slice(&body).unwrap_or(Value::Null);
                                    let key = req_val["key"].as_str().unwrap_or("").to_owned();
                                    if missing.iter().any(|m| m == &key) {
                                        (404, "Not Found", json!({"error": "item not found"}))
                                    } else {
                                        let mut guard = r_clone.lock().unwrap();
                                        guard.push(req_val);
                                        let seq = guard.len();
                                        let mut out = json!({"ok": true, "rev": 2, "seq": seq});
                                        if let Some(ref ok_key) = opened_key {
                                            out["opened"] = json!(ok_key);
                                        }
                                        (200, "OK", out)
                                    }
                                } else {
                                    (404, "Not Found", json!({"error": "not found"}))
                                };

                            let resp_bytes = serde_json::to_vec(&resp_json).unwrap();
                            let raw = format!(
                                "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                resp_bytes.len()
                            );
                            let _ = stream.write_all(raw.as_bytes());
                            let _ = stream.write_all(&resp_bytes);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                port,
                reveals,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for MockApp {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn free_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    #[test]
    fn running_app_receives_reveal_and_optional_open() {
        let app = MockApp::start(vec![], None);
        let r = reveal_in_app(app.port, Some("ABCD2345"), RevealOptions::default());
        assert_eq!(r.status, 200);
        assert_eq!(
            serde_json::to_value(&r.body).unwrap(),
            json!({"ok": true, "started": false, "seq": 1})
        );
        assert_eq!(*app.reveals.lock().unwrap(), vec![json!({"key": "ABCD2345"})]);

        let app2 = MockApp::start(vec![], Some("PDFKEY01".into()));
        let r2 = reveal_in_app(
            app2.port,
            Some("ABCD2345"),
            RevealOptions {
                open: true,
                ..Default::default()
            },
        );
        assert_eq!(
            serde_json::to_value(&r2.body).unwrap(),
            json!({"ok": true, "started": false, "seq": 1, "opened": "PDFKEY01"})
        );
        assert_eq!(
            *app2.reveals.lock().unwrap(),
            vec![json!({"key": "ABCD2345", "open": true})]
        );
    }

    #[test]
    fn app_404_and_bad_keys_and_disabled_port() {
        let app = MockApp::start(vec!["NOPE0000".into()], None);
        let r = reveal_in_app(app.port, Some("NOPE0000"), RevealOptions::default());
        assert_eq!(r.status, 404);
        assert!(!r.body.ok);
        assert_eq!(r.body.error.as_deref(), Some("item not found"));

        assert_eq!(
            reveal_in_app(1, Some("../etc"), RevealOptions::default()).status,
            400
        );
        assert_eq!(
            reveal_in_app(1, None, RevealOptions::default()).status,
            400
        );
        assert_eq!(
            reveal_in_app_json(1, &json!({}), RevealOptions::default()).status,
            400
        );
        assert_eq!(
            reveal_in_app(0, Some("ABCD2345"), RevealOptions::default()).status,
            503
        );
    }

    #[test]
    fn app_not_running_not_installed_and_launch_paths() {
        let launched = Arc::new(Mutex::new(Vec::<String>::new()));
        let l_clone = Arc::clone(&launched);
        let r = reveal_in_app(
            free_port(),
            Some("ABCD2345"),
            RevealOptions {
                candidates: Some(vec!["C:/nowhere/zotero-next-gpui.exe".into()]),
                exists: Some(Box::new(|_| false)),
                launch: Some(Box::new(move |exe| {
                    l_clone.lock().unwrap().push(exe.to_owned());
                    Ok(())
                })),
                ..Default::default()
            },
        );
        assert_eq!(r.status, 503);
        assert!(launched.lock().unwrap().is_empty());

        // Started app answers in time
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let app_slot: Arc<Mutex<Option<MockApp>>> = Arc::new(Mutex::new(None));
        let app_clone = Arc::clone(&app_slot);
        let r2 = reveal_in_app(
            port,
            Some("ABCD2345"),
            RevealOptions {
                candidates: Some(vec!["C:/Zinc/zotero-next-gpui.exe".into()]),
                exists: Some(Box::new(|_| true)),
                launch: Some(Box::new(move |_| {
                    let slot = Arc::clone(&app_clone);
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(120));
                        if let Ok(l) = TcpListener::bind(("127.0.0.1", port)) {
                            *slot.lock().unwrap() = Some(MockApp::start_on(l, vec![], None));
                        }
                    });
                    Ok(())
                })),
                wait_ms: Some(4000),
                open: false,
                open_attachment: None,
                api_token: None,
            },
        );
        assert_eq!(r2.status, 200);
        assert!(r2.body.ok);
        assert!(r2.body.started);

        // Started app never answers -> 504
        let r3 = reveal_in_app(
            free_port(),
            Some("ABCD2345"),
            RevealOptions {
                candidates: Some(vec!["x.exe".into()]),
                exists: Some(Box::new(|_| true)),
                launch: Some(Box::new(|_| Ok(()))),
                wait_ms: Some(300),
                open: false,
                open_attachment: None,
                api_token: None,
            },
        );
        assert_eq!(r3.status, 504);
        assert!(r3.body.started);
    }

    #[test]
    fn headless_daemon_or_serve_role_launches_gui() {
        for role in ["daemon", "serve"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let app = MockApp::start_on_with_role(listener, vec![], None, Some(role));
            let launched = Arc::new(Mutex::new(Vec::<String>::new()));
            let l_clone = Arc::clone(&launched);
            let r = reveal_in_app(
                app.port,
                Some("ABCD2345"),
                RevealOptions {
                    candidates: Some(vec!["/opt/zinc/zinc-gpui".into()]),
                    exists: Some(Box::new(|_| true)),
                    launch: Some(Box::new(move |exe| {
                        l_clone.lock().unwrap().push(exe.to_owned());
                        Ok(())
                    })),
                    wait_ms: Some(300),
                    open: false,
                    open_attachment: None,
                    api_token: None,
                },
            );
            // The headless daemon never becomes a GUI, so the wait times out,
            // but the GUI launcher candidate must have been started.
            assert_eq!(r.status, 504, "role {role}");
            assert!(r.body.started, "role {role}");
            assert_eq!(
                *launched.lock().unwrap(),
                vec!["/opt/zinc/zinc-gpui".to_owned()],
                "role {role}"
            );
        }

        // A GUI role (anything else) is treated as up: no launch.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let app = MockApp::start_on_with_role(listener, vec![], None, Some("gui"));
        let launched = Arc::new(Mutex::new(Vec::<String>::new()));
        let l_clone = Arc::clone(&launched);
        let r = reveal_in_app(
            app.port,
            Some("ABCD2345"),
            RevealOptions {
                candidates: Some(vec!["/opt/zinc/zinc-gpui".into()]),
                exists: Some(Box::new(|_| true)),
                launch: Some(Box::new(move |exe| {
                    l_clone.lock().unwrap().push(exe.to_owned());
                    Ok(())
                })),
                ..Default::default()
            },
        );
        assert_eq!(r.status, 200);
        assert!(!r.body.started);
        assert!(launched.lock().unwrap().is_empty());
    }

    #[test]
    fn launcher_candidates_and_path_guards() {
        let mut env = BTreeMap::new();
        env.insert("ZN_LAUNCHER".into(), "C:/z.exe".into());
        env.insert("LOCALAPPDATA".into(), "C:/L".into());
        let expected_windows = vec![
            "C:/z.exe",
            "C:/L/Zinc/current/zinc-gpui.exe",
            "C:/L/Programs/Zinc/zinc-gpui.exe",
            "C:/L/Programs/Zotero Next/zinc-gpui.exe",
            "C:/L/Programs/Zinc/zotero-next-gpui.exe",
            "C:/L/Programs/Zotero Next/zotero-next-gpui.exe",
        ];

        let got_win: Vec<String> = launcher_candidates_for_os("windows", &|k| env.get(k).cloned())
            .into_iter()
            .map(|p| p.replace('\\', "/"))
            .collect();
        assert_eq!(got_win, expected_windows);

        let got_default: Vec<String> = launcher_candidates_from_map(&env)
            .into_iter()
            .map(|p| p.replace('\\', "/"))
            .collect();
        #[cfg(windows)]
        assert_eq!(got_default, expected_windows);
        #[cfg(not(windows))]
        assert_eq!(&got_default[..expected_windows.len()], &expected_windows[..]);

        let mut unix_env: BTreeMap<String, String> = BTreeMap::new();
        unix_env.insert("HOME".into(), "/Users/tester".into());
        let got_macos: Vec<String> =
            launcher_candidates_for_os("macos", &|k| unix_env.get(k).cloned())
                .into_iter()
                .map(|p| p.replace('\\', "/"))
                .collect();
        assert_eq!(
            got_macos,
            vec![
                "/Applications/Zinc.app/Contents/MacOS/zinc-gpui",
                "/Users/tester/Applications/Zinc.app/Contents/MacOS/zinc-gpui",
            ]
        );

        let got_linux: Vec<String> =
            launcher_candidates_for_os("linux", &|k| unix_env.get(k).cloned())
                .into_iter()
                .map(|p| p.replace('\\', "/"))
                .collect();
        assert_eq!(
            got_linux,
            vec![
                "/Users/tester/AppImages/zinc.appimage",
                "/Users/tester/.local/bin/zinc-gpui",
                "/usr/local/bin/zinc-gpui",
                "/usr/bin/zinc-gpui",
            ]
        );

        assert!(validate_launcher_path("").is_err());
        assert!(validate_launcher_path("bad\0.exe").is_err());
        assert!(validate_launcher_path("--option").is_err());
        assert!(validate_launcher_path("C:/Zinc/zinc-gpui.exe").is_ok());
        assert!(validate_launcher_path("C:/Zinc/zotero-next-gpui.exe").is_ok());
    }

    #[test]
    fn reveal_prioritizes_zinc_gpui_and_falls_back_to_legacy() {
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        env.insert("LOCALAPPDATA".into(), "C:/L".into());
        let candidates: Vec<String> =
            launcher_candidates_for_os("windows", &|k| env.get(k).cloned())
                .into_iter()
                .map(|p| p.replace('\\', "/"))
                .collect();

        // When both zinc-gpui.exe and zotero-next-gpui.exe exist, zinc-gpui.exe wins.
        let launched = Arc::new(Mutex::new(Vec::<String>::new()));
        let l_clone = Arc::clone(&launched);
        let r = reveal_in_app(
            free_port(),
            Some("ABCD2345"),
            RevealOptions {
                candidates: Some(candidates.clone()),
                exists: Some(Box::new(|p| {
                    p == "C:/L/Programs/Zinc/zinc-gpui.exe"
                        || p == "C:/L/Programs/Zinc/zotero-next-gpui.exe"
                })),
                launch: Some(Box::new(move |exe| {
                    l_clone.lock().unwrap().push(exe.to_owned());
                    Err("stop after selecting".into())
                })),
                ..Default::default()
            },
        );
        assert_eq!(r.status, 500);
        assert_eq!(
            *launched.lock().unwrap(),
            vec!["C:/L/Programs/Zinc/zinc-gpui.exe".to_owned()]
        );

        // When only legacy zotero-next-gpui.exe exists, it is still discovered and launched.
        let launched_legacy = Arc::new(Mutex::new(Vec::<String>::new()));
        let ll_clone = Arc::clone(&launched_legacy);
        let r_legacy = reveal_in_app(
            free_port(),
            Some("ABCD2345"),
            RevealOptions {
                candidates: Some(candidates),
                exists: Some(Box::new(|p| p == "C:/L/Programs/Zinc/zotero-next-gpui.exe")),
                launch: Some(Box::new(move |exe| {
                    ll_clone.lock().unwrap().push(exe.to_owned());
                    Err("stop after selecting".into())
                })),
                ..Default::default()
            },
        );
        assert_eq!(r_legacy.status, 500);
        assert_eq!(
            *launched_legacy.lock().unwrap(),
            vec!["C:/L/Programs/Zinc/zotero-next-gpui.exe".to_owned()]
        );
    }

    #[test]
    fn post_reveal_sends_bearer_token_header_when_configured() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let seen_bg = Arc::clone(&seen_auth);
        let server = thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap_or(0) == 0 {
                    continue;
                }
                let mut cl = 0usize;
                let mut auth = None;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            cl = v.trim().parse().unwrap_or(0);
                        } else if k.trim().eq_ignore_ascii_case("authorization") {
                            auth = Some(v.trim().to_owned());
                        }
                    }
                }
                let mut body = vec![0u8; cl];
                if cl > 0 {
                    let _ = reader.read_exact(&mut body);
                }
                let resp_json = if first.starts_with("GET /api/ui/selection ") {
                    json!({"selection": {"kind": "library"}, "rev": 1})
                } else if first.starts_with("GET /api/internal/role ") {
                    json!({"role": "app"})
                } else {
                    *seen_bg.lock().unwrap() = auth;
                    json!({"ok": true, "seq": 1})
                };
                let bytes = serde_json::to_vec(&resp_json).unwrap();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(raw.as_bytes());
                let _ = stream.write_all(&bytes);
            }
        });

        let tok = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let r = reveal_in_app(
            port,
            Some("ABCD2345"),
            RevealOptions {
                api_token: Some(tok.to_owned()),
                ..Default::default()
            },
        );
        server.join().unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(
            seen_auth.lock().unwrap().as_deref(),
            Some("Bearer abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
    }
}
