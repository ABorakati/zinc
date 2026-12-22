//! Find Full Text through a library proxy, using a throwaway library and loopback HTTP only.
//!
//! The "proxy" is a loopback server. The proxy rule rewrites the publisher host to it, so no
//! test touches the internet. The open-access finder always finds nothing, so a PDF can only
//! arrive through the proxied landing page.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext};
use serde_json::json;
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::{USER_LIBRARY, library_of_item};
use zn_http_fetch::FullTextMatch;
use zn_http_fetch::proxies::{ProxyConfig, ProxyRule};
use zn_ui_state::{AppState, MenuAction};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

/// An article host the proxy rule covers, and one it does not.
const PROXIED_HOST: &str = "journals.example.test";
const OTHER_HOST: &str = "unlisted.example.test";

fn small_pdf() -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let catalog = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    let page = pdf.len();
    pdf.extend_from_slice(b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << >> >>\nendobj\n");
    let xref = pdf.len();
    write!(pdf, "xref\n0 4\n0000000000 65535 f \n{catalog:010} 00000 n \n{pages:010} 00000 n \n{page:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").unwrap();
    pdf
}

/// What the loopback library proxy answers for the article landing page.
#[derive(Clone, Copy)]
enum Landing {
    /// A landing page that names the PDF in `citation_pdf_url`.
    WithPdf,
    /// A sign-in form instead of the article.
    LoginForm,
    /// Accept the request but close the connection without an HTTP response.
    Disconnect,
}

struct Server {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn start(landing: Landing) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, halt) = (requests.clone(), stop.clone());
        let thread = thread::spawn(move || {
            // Bounded: the server always exits, even if a test panics before `finish`.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !halt.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => serve_one(stream, landing, &log),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("could not accept connection: {e}"),
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    /// Stop the server and return every request path it saw, in order.
    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve_one(mut stream: TcpStream, landing: Landing, log: &Mutex<Vec<String>>) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
    }
    log.lock().unwrap().push(path.clone());
    if matches!(landing, Landing::Disconnect) {
        return;
    }
    let pdf = small_pdf();
    let landing_html;
    let (content_type, body): (&str, &[u8]) = if path == format!("/{PROXIED_HOST}/paper.pdf") {
        ("application/pdf", &pdf)
    } else if path == format!("/{PROXIED_HOST}/article") {
        landing_html = match landing {
            Landing::WithPdf => format!(
                "<html><head><meta name=\"citation_pdf_url\" content=\"https://{PROXIED_HOST}/paper.pdf\"></head><body>Article</body></html>"
            ),
            Landing::LoginForm => "<html><body><form action=\"/login\" method=\"post\"><input type=\"text\" name=\"user\"><input type=\"password\" name=\"pass\"></form></body></html>".to_owned(),
            Landing::Disconnect => unreachable!("connection already closed"),
        };
        ("text/html; charset=utf-8", landing_html.as_bytes())
    } else {
        ("text/plain", b"not found")
    };
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
}

/// Save the proxy settings into the isolated config folder, before the app opens (so the
/// test also covers loading them at start-up).
///
/// The rule covers `PROXIED_HOST` only. `%h/%p` puts the publisher host and path after the
/// loopback address, so the app fetches `http://127.0.0.1:<port>/<host>/<path>`.
fn install_proxy(fixture: &TempLibraryFixture, port: u16) {
    let config = ProxyConfig {
        enabled: true,
        auto_detect: false,
        proxies: vec![ProxyRule {
            scheme: format!("http://127.0.0.1:{port}/%h/%p"),
            hosts: vec![PROXIED_HOST.to_owned()],
            auto_associate: false,
        }],
    };
    std::fs::create_dir_all(&fixture.appdata_dir).expect("create config folder");
    config
        .save(&fixture.appdata_dir)
        .expect("save proxy settings");
}

fn seed_article(db: &dyn SqlBackend, library_id: i64, doi: Option<&str>, url: &str) -> String {
    let mut item = json!({"itemType": "journalArticle", "title": "Proxied Article", "url": url});
    if let Some(doi) = doi {
        item["DOI"] = json!(doi);
    }
    let detail = create_item(
        db,
        item.as_object().unwrap(),
        Some(library_id),
        CreateItemOptions::default(),
    )
    .expect("create article");
    detail.data["key"].as_str().unwrap().to_owned()
}

fn open_state(cx: &mut TestAppContext, fixture: &TempLibraryFixture) -> Entity<AppState> {
    let mut state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).unwrap();
    // Open-access lookup finds nothing, so only the proxy can supply a PDF.
    state.fulltext_pdf_finder = Some(Arc::new(|_, _, _| Ok(FullTextMatch::default())));
    cx.update(|cx| cx.new(|_| state))
}

fn find(cx: &mut TestAppContext, state: &Entity<AppState>, key: &str) {
    state.update(cx, |st, cx| st.find_and_attach_pdf(key.to_owned(), cx));
    cx.run_until_parked();
}

fn last_toast(cx: &TestAppContext, state: &Entity<AppState>) -> String {
    cx.read(|cx| state.read(cx).toasts.last().unwrap().title.to_string())
}

fn child_count(fixture: &TempLibraryFixture, key: &str) -> usize {
    let db = fixture.open_db().unwrap();
    get_item_detail(&db, key).unwrap().unwrap().children.len()
}

#[gpui::test]
fn proxied_landing_downloads_and_attaches_the_verified_pdf(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("fulltext-proxy-ok").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = Server::start(Landing::WithPdf);
    install_proxy(&fixture, server.port);
    let key = seed_article(
        &fixture.open_db().unwrap(),
        USER_LIBRARY,
        None,
        &format!("https://{PROXIED_HOST}/article"),
    );
    let state = open_state(cx, &fixture);
    find(cx, &state, &key);

    let requests = server.finish();
    assert_eq!(
        requests,
        [
            format!("/{PROXIED_HOST}/article"),
            format!("/{PROXIED_HOST}/paper.pdf")
        ],
        "landing page then PDF, both through the proxy"
    );
    assert_eq!(last_toast(cx, &state), "PDF added");

    let db = fixture.open_db().unwrap();
    let detail = get_item_detail(&db, &key).unwrap().unwrap();
    assert_eq!(detail.children.len(), 1);
    let child_key = &detail.children[0].key;
    let attachment = get_item_detail(&db, child_key).unwrap().unwrap();
    assert_eq!(attachment.data["title"], "Full Text PDF");
    assert_eq!(attachment.data["contentType"], "application/pdf");
    assert_eq!(library_of_item(&db, child_key).unwrap(), Some(USER_LIBRARY));
    let path = fixture.dir.join("storage").join(child_key).join(
        attachment.data["filename"]
            .as_str()
            .expect("stored filename"),
    );
    assert_eq!(std::fs::read(path).unwrap(), small_pdf());
}

#[gpui::test]
fn sign_in_form_shows_a_toast_and_attaches_nothing(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("fulltext-proxy-login").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = Server::start(Landing::LoginForm);
    install_proxy(&fixture, server.port);
    let key = seed_article(
        &fixture.open_db().unwrap(),
        USER_LIBRARY,
        None,
        &format!("https://{PROXIED_HOST}/article"),
    );
    let state = open_state(cx, &fixture);
    find(cx, &state, &key);

    let port = server.port;
    let requests = server.finish();
    assert_eq!(requests.len(), 1, "only the landing page: {requests:?}");
    assert_eq!(requests, [format!("/{PROXIED_HOST}/article")]);
    assert_eq!(last_toast(cx, &state), "Library sign-in required");
    assert_eq!(child_count(&fixture, &key), 0);
    // The lookup opens no tab by itself.
    cx.read(|cx| assert!(state.read(cx).reader_tabs.is_empty()));

    // Choosing "Find PDF via library sign-in" opens one tab on the proxied article page.
    // No window or web view is created here, so only the app's own tab record is checked.
    state.update(cx, |st, cx| {
        st.run_menu_action(MenuAction::FindPdfViaLibrary(key.clone()), cx)
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let st = state.read(cx);
        assert_eq!(st.reader_tabs.len(), 1);
        let tab = &st.reader_tabs[0];
        assert_eq!(tab.item_key, key);
        assert_eq!(
            st.institutional_sign_in_url(&tab.id),
            Some(format!("http://127.0.0.1:{port}/{PROXIED_HOST}/article").as_str())
        );
    });
}

#[gpui::test]
fn item_without_a_matching_rule_never_uses_the_proxy(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("fulltext-proxy-none").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = Server::start(Landing::WithPdf);
    install_proxy(&fixture, server.port);
    // A DOI and a URL, but on a host the rule does not cover.
    let key = seed_article(
        &fixture.open_db().unwrap(),
        USER_LIBRARY,
        Some("10.1234/unlisted"),
        &format!("https://{OTHER_HOST}/article"),
    );
    let state = open_state(cx, &fixture);
    find(cx, &state, &key);

    let requests = server.finish();
    assert!(
        requests.is_empty(),
        "no proxied request expected: {requests:?}"
    );
    assert_eq!(last_toast(cx, &state), "No open-access PDF found");
    assert_eq!(child_count(&fixture, &key), 0);
}

#[gpui::test]
fn proxy_connection_failure_shows_a_library_toast(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("fulltext-proxy-down").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = Server::start(Landing::Disconnect);
    install_proxy(&fixture, server.port);
    let key = seed_article(
        &fixture.open_db().unwrap(),
        USER_LIBRARY,
        None,
        &format!("https://{PROXIED_HOST}/article"),
    );
    let state = open_state(cx, &fixture);
    find(cx, &state, &key);
    let requests = server.finish();
    assert!(!requests.is_empty());
    let path = format!("/{PROXIED_HOST}/article");
    assert!(requests.iter().all(|request| request == &path));

    assert_eq!(
        last_toast(cx, &state),
        "Could not check for a PDF through your library"
    );
    assert_eq!(child_count(&fixture, &key), 0);
}
