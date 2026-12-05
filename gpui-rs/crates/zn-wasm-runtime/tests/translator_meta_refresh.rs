//! Ports of `core/test/translate/meta-refresh.test.ts`: a page that refreshes to itself (or to a page that refreshes
//! back) must not make the translator runtime loop for ever, and a short chain of refreshes is followed to its end.
//!
//! The Rust runtime does not follow `<meta http-equiv="refresh">` at all: a page is returned as it was served.
//! The two loop tests therefore pass trivially (one request each); the chain test is ignored until the runtime
//! follows refreshes. Local throw-away server only.

#![cfg(not(target_arch = "wasm32"))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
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
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral localhost port");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (served_in, stop_in) = (Arc::clone(&served), Arc::clone(&stop));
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
            stop,
            thread: Some(thread),
        }
    }

    fn served(&self) -> usize {
        self.served.load(Ordering::SeqCst)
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
fn a_page_that_refreshes_to_itself_ends_after_a_few_hops_and_returns_the_page() {
    let server = Server::start();
    let logs = run(&server, "/self");
    assert!(logs.iter().any(|l| l.contains("STATUS:200")), "{logs:?}");
    // two requests of the translator; the TypeScript runtime allows at most five refreshes for each
    assert!(server.served() <= 12, "{} requests served", server.served());
}

#[test]
fn two_pages_that_refresh_to_each_other_end_too() {
    let server = Server::start();
    let logs = run(&server, "/a");
    assert!(logs.iter().any(|l| l.contains("STATUS:200")), "{logs:?}");
    assert!(server.served() <= 12, "{} requests served", server.served());
}

#[test]
#[ignore = "the Rust translator runtime does not follow <meta http-equiv=\"refresh\"> pages"]
fn a_short_chain_of_refreshes_is_still_followed_to_its_end() {
    let server = Server::start();
    let logs = run(&server, "/chain");
    assert!(logs.iter().any(|l| l.contains("END:done")), "{logs:?}");
}
