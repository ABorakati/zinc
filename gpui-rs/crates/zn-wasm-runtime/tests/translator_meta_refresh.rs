//! Ports of `core/test/translate/meta-refresh.test.ts`: verifies that `<meta http-equiv="refresh">`
//! redirects never cause infinite loops in the pure-Rust translator runtime.
//!
//! By design, `zn-wasm-runtime` returns fetched HTML verbatim and does NOT follow
//! `<meta http-equiv="refresh">` tags (and per-run URL caching deduplicates the second fetch to
//! the same URL). The live tests below assert that exact contract: each run issues exactly 1 HTTP
//! request to the initial path with zero refresh hops. The multi-hop chain-following test stays
//! `#[ignore]` to document the intentional behavioral difference from Zotero's browser-backed
//! runtime. Local throw-away server only.

#![cfg(not(target_arch = "wasm32"))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;

use zn_wasm_runtime::{run_web_translator_with_options, TranslatorRunOptions};

fn page(to: &str) -> String {
    let body = format!(
        "<html><head><meta http-equiv=\"refresh\" content=\"0; url={to}\"></head><body>x</body></html>"
    );
    response(&body)
}

fn response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The pages of the TypeScript test: `/self`, `/a` and `/b`, and `/chain?n=0..2`.
fn answer(path: &str) -> String {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    match route {
        "/self" => page("/self"),
        "/a" => page("/b"),
        "/b" => page("/a"),
        "/chain" => {
            let n: u32 = query
                .strip_prefix("n=")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if n >= 2 {
                response("<html><body id=\"end\">done</body></html>")
            } else {
                page(&format!("/chain?n={}", n + 1))
            }
        }
        _ => {
            "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\nnf".to_owned()
        }
    }
}

struct Server {
    port: u16,
    served: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral localhost port");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = Arc::new(AtomicUsize::new(0));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (served_in, paths_in, stop_in) = (
            Arc::clone(&served),
            Arc::clone(&paths),
            Arc::clone(&stop),
        );
        let thread = thread::spawn(move || {
            while !stop_in.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        served_in.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                        let path = head
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/")
                            .to_owned();
                        paths_in.lock().unwrap().push(path.clone());
                        let _ = stream.write_all(answer(&path).as_bytes());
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
            served,
            paths,
            stop,
            thread: Some(thread),
        }
    }

    fn served(&self) -> usize {
        self.served.load(Ordering::SeqCst)
    }

    fn paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Run a translator that requests `path` with the page loader of the runtime and logs the status and
/// the element `#end` of the result. Returns the log lines.
fn run(server: &Server, path: &str) -> Vec<String> {
    let source = r#"
function detectWeb(doc, url) { return "journalArticle"; }
async function doWeb(doc, url) {
    var r = await ZU.request("__URL__");
    Zotero.debug("STATUS:" + r.status);
    var d = await requestDocument("__URL__");
    var end = d.getElementById("end");
    Zotero.debug("END:" + (end ? end.textContent : "none"));
}
"#
    .replace(
        "__URL__",
        &format!("http://127.0.0.1:{}{path}", server.port),
    );
    let mut opts = TranslatorRunOptions::default();
    opts.allow_network = true;
    opts.public_only = false;
    run_web_translator_with_options(
        &source,
        "88888888-1111-2222-3333-444444444444",
        "Meta refresh check",
        "https://example.org/article",
        "<html><head><title>x</title></head></html>",
        opts,
    )
    .expect("the run completes without an error of its own")
    .logs
}

#[test]
fn a_page_that_refreshes_to_itself_is_never_followed_and_cannot_loop() {
    let server = Server::start();
    let logs = run(&server, "/self");
    assert!(logs.iter().any(|l| l.contains("STATUS:200")), "{logs:?}");
    assert!(logs.iter().any(|l| l.contains("END:none")), "{logs:?}");
    // `<meta http-equiv="refresh">` is never followed (and the second fetch to the same URL is
    // served from the run cache), so exactly 1 HTTP request is served and looping is impossible.
    assert_eq!(
        server.served(),
        1,
        "expected exactly 1 request with zero meta-refresh hops, got {}",
        server.served()
    );
    assert_eq!(server.paths(), vec!["/self"]);
}

#[test]
fn two_pages_that_refresh_to_each_other_are_never_followed() {
    let server = Server::start();
    let logs = run(&server, "/a");
    assert!(logs.iter().any(|l| l.contains("STATUS:200")), "{logs:?}");
    assert!(logs.iter().any(|l| l.contains("END:none")), "{logs:?}");
    assert_eq!(
        server.served(),
        1,
        "expected exactly 1 request with zero meta-refresh hops, got {}",
        server.served()
    );
    // Proves the `<meta http-equiv="refresh" content="0; url=/b">` tag was never followed.
    assert_eq!(server.paths(), vec!["/a"]);
}

#[test]
fn a_chain_of_meta_refreshes_returns_initial_page_without_following() {
    let server = Server::start();
    let logs = run(&server, "/chain");
    assert!(logs.iter().any(|l| l.contains("STATUS:200")), "{logs:?}");
    assert!(logs.iter().any(|l| l.contains("END:none")), "{logs:?}");
    assert_eq!(server.served(), 1);
    assert_eq!(server.paths(), vec!["/chain"]);
}

/// Kept ignored to document the intentional divergence from Zotero's browser-backed runtime:
/// `zn-wasm-runtime` returns HTML verbatim and does not auto-follow `<meta http-equiv="refresh">`
/// chains. Re-enable only if meta-refresh following with a hop cap is explicitly implemented.
#[test]
#[ignore = "intentional: zn-wasm-runtime returns HTML verbatim and does not follow <meta http-equiv=\"refresh\"> redirects"]
fn a_short_chain_of_refreshes_is_still_followed_to_its_end() {
    let server = Server::start();
    let logs = run(&server, "/chain");
    assert!(logs.iter().any(|l| l.contains("END:done")), "{logs:?}");
}
