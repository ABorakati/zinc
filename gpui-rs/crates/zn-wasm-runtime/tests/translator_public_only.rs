//! Ports of the "POST /api/translate/web with publicOnly" cases of `core/test/translate/public-only.test.ts` that
//! the translator runtime itself can answer: a public-only run refuses private and local addresses however they
//! are written, and a run without the option (the app's own) still reaches a local server.
//!
//! Local throw-away server only: any hit on it by a public-only run is a failure.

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

/// A translator that requests `__TARGET__` and logs what happened.
const REQUESTING_TRANSLATOR: &str = r#"
function detectWeb(doc, url) { return "journalArticle"; }
async function doWeb(doc, url) {
    try {
        await Zotero.HTTP.request("GET", "__TARGET__");
        Zotero.debug("REACHED");
    } catch (e) {
        Zotero.debug("CAUGHT:" + e.message);
    }
}
"#;

struct Fixture {
    port: u16,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral localhost port");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (hits_in, stop_in) = (Arc::clone(&hits), Arc::clone(&stop));
        let thread = thread::spawn(move || {
            while !stop_in.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        hits_in.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf);
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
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
            hits,
            stop,
            thread: Some(thread),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Run the requesting translator against `target` and return its log lines.
fn run(target: &str, public_only: bool) -> Vec<String> {
    let mut opts = TranslatorRunOptions::default();
    opts.allow_network = true;
    opts.public_only = public_only;
    let source = REQUESTING_TRANSLATOR.replace("__TARGET__", target);
    let result = run_web_translator_with_options(
        &source,
        "77777777-1111-2222-3333-444444444444",
        "Public only check",
        "https://example.org/article",
        "<html><head><title>x</title></head></html>",
        opts,
    )
    .expect("the run completes without an error of its own");
    result.logs
}

#[test]
fn a_public_only_run_never_reaches_a_private_address_however_it_is_named() {
    let server = Fixture::start();
    let port = server.port;
    for url in [
        format!("http://127.0.0.1:{port}/plain"),
        format!("http://localhost:{port}/plain"),
        format!("http://[::ffff:7f00:1]:{port}/plain"),
        format!("http://[::1]:{port}/plain"),
        format!("http://0x7f.1:{port}/plain"),
        format!("http://2130706433:{port}/plain"),
        format!("http://0177.0.0.1:{port}/plain"),
    ] {
        let logs = run(&url, true);
        assert!(
            logs.iter().any(|l| l.contains("CAUGHT:")),
            "the request to {url} must be refused, logs: {logs:?}"
        );
        assert!(
            !logs.iter().any(|l| l.contains("REACHED")),
            "{url} was reached, logs: {logs:?}"
        );
    }
    assert_eq!(
        server.hits(),
        0,
        "a public-only run must not hit a local server"
    );
}

#[test]
fn a_run_without_the_option_still_reaches_a_local_server() {
    let server = Fixture::start();
    let logs = run(&format!("http://127.0.0.1:{}/plain", server.port), false);
    assert!(
        logs.iter().any(|l| l.contains("REACHED")),
        "the app's own run must connect, logs: {logs:?}"
    );
    assert_eq!(server.hits(), 1);
}
